import asyncio
import gc
import sys
import threading
import time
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


async def _read_body(receive) -> None:
    while (await receive()).get("more_body"):
        pass


async def test_page_abort_reaches_the_asgi_app_as_a_disconnect() -> None:
    started, finished = asyncio.Event(), asyncio.Event()
    message_after_body: list[str] = []

    async def app(scope, receive, send) -> None:
        if scope["path"] != "/slow":
            return await _asgi_page(scope, receive, send)
        await _read_body(receive)
        started.set()
        message_after_body.append((await receive())["type"])
        await _asgi_page(scope, receive, send)
        finished.set()

    async with (
        AsyncBrowser(httpx_transport=httpx.ASGITransport(app=app)) as browser,
        await browser.new_page("http://testserver/") as page,
    ):
        await page.eval(_START_ABORTABLE_JS)
        await asyncio.wait_for(started.wait(), 5)
        assert await page.eval(_ABORT_JS) == "AbortError"
        await asyncio.wait_for(finished.wait(), 5)
        assert message_after_body == ["http.disconnect"]


async def test_closing_a_page_releases_the_gil_the_engine_thread_waits_for() -> None:
    async with AsyncBrowser(httpx_transport=httpx.ASGITransport(app=_asgi_page)) as browser:
        page = await browser.new_page("http://testserver/")
        pending = asyncio.ensure_future(page.eval("new Promise(r => setTimeout(r, 100))"))
        await asyncio.sleep(0.02)  # the eval is now parked in the page
        closing = page.__aexit__(None, None, None)
        interval = sys.getswitchinterval()
        sys.setswitchinterval(60)
        try:
            # Holds the GIL while the eval finishes, so the engine thread is waiting for it,
            # to wake `pending`, when the close command arrives. Nothing in between may let
            # go of the GIL, as code that coverage sees for the first time would.
            deadline = time.monotonic() + 0.3
            while time.monotonic() < deadline:
                pass
            try:
                closing.send(None)
            except StopIteration:
                pass
        finally:
            sys.setswitchinterval(interval)
        await pending


async def test_page_abort_lets_a_wsgi_app_run_to_the_end() -> None:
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
            release.set()
            assert await asyncio.to_thread(answered.wait, 5)
    finally:
        release.set()


async def test_an_asgi_app_failing_after_the_abort_is_logged(
    caplog: pytest.LogCaptureFixture,
) -> None:
    started, failed = asyncio.Event(), asyncio.Event()

    async def app(scope, receive, send) -> None:
        await _read_body(receive)
        started.set()
        await receive()
        failed.set()
        raise ValueError("late failure")

    fetch, abort = _make_fetch_op(
        new_client(httpx.ASGITransport(app=app)), asyncio.get_running_loop()
    )
    task = asyncio.ensure_future(fetch(_REQUEST))
    await asyncio.wait_for(started.wait(), 5)
    abort("1")
    with pytest.raises(RuntimeError, match="fetch aborted"):
        await asyncio.wait_for(task, 1)
    await asyncio.wait_for(failed.wait(), 5)
    await asyncio.sleep(0)  # lets the failed app's done callback run
    assert "late failure" in caplog.text


async def test_an_asgi_app_cancelling_its_own_receive_leaves_no_task_behind() -> None:
    # Frameworks cancel their disconnect listener once the response is out.
    async def app(scope, receive, send) -> None:
        await _read_body(receive)
        listener = asyncio.ensure_future(receive())
        await asyncio.sleep(0)
        listener.cancel()
        await _asgi_page(scope, receive, send)

    loop = asyncio.get_running_loop()
    reports: list[dict] = []
    loop.set_exception_handler(lambda _, context: reports.append(context))
    fetch, _ = _make_fetch_op(new_client(httpx.ASGITransport(app=app)), loop)
    await asyncio.wait_for(fetch(_REQUEST), 5)
    gc.collect()  # a leaked pending task is only reported once collected
    assert reports == []
