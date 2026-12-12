from __future__ import annotations

import asyncio
import copy
import logging
from collections.abc import Awaitable, Callable, MutableMapping
from http.cookiejar import DefaultCookiePolicy
from typing import Any

import httpx2 as httpx

_Message = MutableMapping[str, Any]
_Receive = Callable[[], Awaitable[_Message]]
_Send = Callable[[_Message], Awaitable[None]]
_ASGIApp = Callable[[_Message, _Receive, _Send], Awaitable[None]]

_logger = logging.getLogger(__name__)
# The loop holds tasks only weakly: an app left running after its client did would otherwise
# be collected mid-run.
_orphaned_apps: set[asyncio.Task] = set()


def new_client(transport: httpx.AsyncBaseTransport | None) -> httpx.AsyncClient:
    if isinstance(transport, httpx.ASGITransport):
        transport = copy.copy(transport)
        transport.app = _disconnect_on_cancel(transport.app)
    # One wire hop per call: redirects, cookies and credentials are the page's (Servo's)
    # job. httpx's own jar would otherwise overwrite the Cookie header the page decided on.
    client = httpx.AsyncClient(transport=transport)
    client.cookies.jar.set_policy(DefaultCookiePolicy(allowed_domains=[]))
    return client


def _reap_orphaned_app(task: asyncio.Task) -> None:
    _orphaned_apps.discard(task)
    if not task.cancelled() and (exc := task.exception()):
        _logger.error("Exception in ASGI application after the client left", exc_info=exc)


def _disconnect_on_cancel(app: _ASGIApp) -> _ASGIApp:
    # A cancelled request is a client that left. A real server (uvicorn) never cancels the app
    # for it: receive() answers http.disconnect, even over unread body, and whatever the app
    # answers is dropped. Shielding the app keeps a cancel from being injected into it.
    async def shielded_app(scope: _Message, receive: _Receive, send: _Send) -> None:
        closed = asyncio.Event()

        async def receive_until_closed() -> _Message:
            if not closed.is_set():
                received = asyncio.ensure_future(receive())
                closing = asyncio.ensure_future(closed.wait())
                try:
                    await asyncio.wait({received, closing}, return_when=asyncio.FIRST_COMPLETED)
                finally:
                    received.cancel()
                    closing.cancel()
                if not closed.is_set():
                    return received.result()
            return {"type": "http.disconnect"}

        async def send_until_closed(message: _Message) -> None:
            if not closed.is_set():
                await send(message)

        task = asyncio.ensure_future(app(scope, receive_until_closed, send_until_closed))
        try:
            await asyncio.shield(task)
        except asyncio.CancelledError:
            closed.set()
            _orphaned_apps.add(task)
            task.add_done_callback(_reap_orphaned_app)
            raise

    return shielded_app


def _clean_response_headers(r: httpx.Response) -> list[tuple[str, str]]:
    # httpx already transparently decompresses gzip/br/deflate but keeps the
    # original Content-Encoding/Content-Length headers, which would make a
    # consumer try to decode already-decoded bytes. Strip/fix them here so
    # callers never see a mismatch. Headers are pairs (not a dict) to preserve
    # repeated header names (e.g. multiple Set-Cookie), as tuples: the Rust side
    # extracts each pair as `(String, String)`, which rejects a list.
    headers = [
        (k, v)
        for k, v in r.headers.multi_items()
        if k.lower() not in ("content-encoding", "content-length")
    ]
    headers.append(("content-length", str(len(r.content))))
    return headers


def _response_dict(r: httpx.Response) -> dict:
    return {
        "status": r.status_code,
        "statusText": r.reason_phrase,
        "headers": _clean_response_headers(r),
        "body": r.content,
        "url": str(r.url),
    }


def _make_fetch_op(httpx_client: httpx.AsyncClient, loop: asyncio.AbstractEventLoop):
    # Tracks in-flight requests by the id JS generates per fetch, so an
    # AbortSignal/ClientRequest.destroy() can cancel the actual network I/O
    # instead of just discarding the eventual result.
    pending: dict[str, asyncio.Task] = {}
    # Aborts that reached the loop before their request did.
    aborted: set[str] = set()
    # __host_fetch_abort is a sync-bound op, invoked from this runtime's own
    # dedicated thread rather than this event loop's thread -- Task.cancel() isn't
    # thread-safe, so it must be scheduled back onto the loop that owns it.

    async def _do_fetch(req: dict) -> dict:
        body = req.get("body")
        content = bytes(body) if isinstance(body, (bytes, bytearray)) else None
        headers = req.get("headers", {})
        r = await httpx_client.request(
            req["method"],
            req["url"],
            headers=headers,
            content=content,
        )
        return _response_dict(r)

    async def _fetch_op_impl(req: dict) -> dict:
        request_id = req["id"]
        if request_id in aborted:
            aborted.discard(request_id)
            raise RuntimeError("fetch aborted")
        task = asyncio.ensure_future(_do_fetch(req))
        pending[request_id] = task
        try:
            return await task
        except asyncio.CancelledError:
            # Convert rather than re-raise: a bare CancelledError escaping this
            # coroutine would mark the *outer* task (the one pyo3-async-runtimes is
            # awaiting to resolve the JS promise) as cancelled too, since we
            # only meant to cancel our own child task above.
            raise RuntimeError("fetch aborted") from None
        finally:
            pending.pop(request_id, None)

    def _abort(request_id: str) -> None:
        if task := pending.get(request_id):
            task.cancel()
        else:
            aborted.add(request_id)

    def _fetch_abort_op(request_id: str) -> None:
        # The lookup runs on the loop too: the request may still be queued there.
        loop.call_soon_threadsafe(_abort, request_id)

    return _fetch_op_impl, _fetch_abort_op
