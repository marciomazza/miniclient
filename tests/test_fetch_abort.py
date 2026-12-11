import asyncio
import threading
from wsgiref.types import StartResponse, WSGIEnvironment

import httpx2 as httpx
import pytest

from miniclient.browser import AsyncBrowser
from miniclient.fetch import _make_fetch_op, new_client
from miniclient.wsgi import WSGITransport

# The abort op runs on the page's own thread, so it can land before or during the request
# the loop is about to send.


class _Server(httpx.AsyncBaseTransport):
    def __init__(self) -> None:
        self.received = asyncio.Event()
        self.requests: list[httpx.Request] = []

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        self.received.set()
        await asyncio.Event().wait()  # never answers
        raise AssertionError("unreachable")


_REQUEST = {"id": "1", "method": "POST", "url": "http://t/"}


async def test_abort_before_the_request_starts_never_sends_it() -> None:
    server = _Server()
    fetch, abort = _make_fetch_op(new_client(server), asyncio.get_running_loop())
    abort("1")
    with pytest.raises(RuntimeError, match="fetch aborted"):
        await asyncio.wait_for(fetch(_REQUEST), 1)
    assert server.requests == []


async def test_abort_cancels_a_request_in_flight() -> None:
    server = _Server()
    fetch, abort = _make_fetch_op(new_client(server), asyncio.get_running_loop())
    task = asyncio.ensure_future(fetch(_REQUEST))
    await server.received.wait()
    abort("1")
    with pytest.raises(RuntimeError, match="fetch aborted"):
        await asyncio.wait_for(task, 1)


# Not awaited, so the abort comes from a later eval once the app has the request.
_START_ABORTABLE_JS = """globalThis.controller = new AbortController();
globalThis.outcome = fetch('/slow', {signal: controller.signal})
    .then(() => 'resolved', e => e.name);
0"""

_ABORT_JS = "controller.abort(); outcome"


def _wsgi_page(environ: WSGIEnvironment, start_response: StartResponse):
    start_response("200 OK", [("Content-Type", "text/html")])
    return [b"<html><body></body></html>"]


async def _asgi_page(scope, receive, send) -> None:
    await send({"type": "http.response.start", "status": 200, "headers": []})
    await send({"type": "http.response.body", "body": b"<html><body></body></html>"})


async def test_page_abort_cancels_the_asgi_app() -> None:
    started, cancelled = asyncio.Event(), asyncio.Event()

    async def app(scope, receive, send) -> None:
        if scope["path"] != "/slow":
            return await _asgi_page(scope, receive, send)
        started.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            cancelled.set()
            raise

    async with (
        AsyncBrowser(httpx_transport=httpx.ASGITransport(app=app)) as browser,
        await browser.new_page("http://testserver/") as page,
    ):
        await page.eval(_START_ABORTABLE_JS)
        await asyncio.wait_for(started.wait(), 5)
        assert await page.eval(_ABORT_JS) == "AbortError"
        await asyncio.wait_for(cancelled.wait(), 5)


async def test_page_abort_cancels_the_wait_on_a_wsgi_app() -> None:
    # A sync app cannot be interrupted mid-call, so the abort can only cancel the transport's
    # wait on it, leaving the app to finish into a dropped answer.
    started, release, answered = threading.Event(), threading.Event(), threading.Event()
    cancelled = asyncio.Event()

    def app(environ: WSGIEnvironment, start_response: StartResponse):
        if environ["PATH_INFO"] == "/slow":
            started.set()
            release.wait(5)
            answered.set()
        return _wsgi_page(environ, start_response)

    class Transport(WSGITransport):
        async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
            try:
                return await super().handle_async_request(request)
            except asyncio.CancelledError:
                cancelled.set()
                raise

    try:
        async with (
            AsyncBrowser(httpx_transport=Transport(app=app)) as browser,
            await browser.new_page("http://testserver/") as page,
        ):
            await page.eval(_START_ABORTABLE_JS)
            assert await asyncio.to_thread(started.wait, 5)
            assert await page.eval(_ABORT_JS) == "AbortError"
            await asyncio.wait_for(cancelled.wait(), 5)
            assert not answered.is_set()
    finally:
        release.set()
