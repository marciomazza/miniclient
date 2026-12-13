import asyncio
import threading
from dataclasses import dataclass
from http.server import HTTPServer
from pathlib import Path
from typing import Literal
from urllib.parse import urlparse
from wsgiref.simple_server import WSGIRequestHandler, make_server
from wsgiref.types import WSGIApplication

import httpx2 as httpx
from playwright.async_api import Page, Request
from pydantic import BaseModel, field_validator

from miniclient._miniclient import Element
from miniclient.browser import AsyncBrowser, AsyncPage
from miniclient.wsgi import WSGITransport

_KEEP_REQUEST_HEADERS = {"content-type"}
_SKIP_RESPONSE_HEADERS = {"date", "server", "content-length"}
_HX_PREFIX = "hx-"

_JS_SERIALIZE = (Path(__file__).parent / "serialize_dom.js").read_text()

_ROOT = Path(__file__).parent.parent.parent
_VENDOR_HTMX_SRC = _ROOT / "vendor/htmx/src/htmx.js"
_HTMX_JS = _VENDOR_HTMX_SRC.read_bytes()


def _url_path_and_query(url: str) -> str:
    parsed = urlparse(url)
    return parsed.path + (f"?{parsed.query}" if parsed.query else "")


def _normalize_headers(headers: dict[str, str], keep: set[str]) -> dict[str, str]:
    result = {}
    for k, v in headers.items():
        key = k.lower()
        if key not in keep and not key.startswith(_HX_PREFIX):
            continue
        if key == "hx-current-url":
            v = _url_path_and_query(v)
        if key == "content-type":
            # Strip boundary parameter — multipart boundaries are random and never match
            v = v.split(";")[0].strip()
        result[key] = v
    return result


def _normalize_response_headers(headers: dict[str, str]) -> dict[str, str]:
    return {k.lower(): v for k, v in headers.items() if k.lower() not in _SKIP_RESPONSE_HEADERS}


class CapturedRequest(BaseModel):
    method: str
    path: str
    headers: dict[str, str]

    @field_validator("path", mode="before")
    @classmethod
    def _extract_path(cls, v) -> str:
        return _url_path_and_query(str(v))

    @field_validator("headers", mode="before")
    @classmethod
    def _normalize(cls, v) -> dict[str, str]:
        return _normalize_headers(dict(v), _KEEP_REQUEST_HEADERS)


class CapturedResponse(BaseModel):
    status: int
    headers: dict[str, str]

    @field_validator("headers", mode="before")
    @classmethod
    def _normalize(cls, v) -> dict[str, str]:
        return _normalize_response_headers(dict(v))


class _SilentHandler(WSGIRequestHandler):
    def log_message(self, format, *args): ...


@dataclass
class Talk:
    request: CapturedRequest | None = None
    response: CapturedResponse | None = None

    def reset(self):
        self.request = self.response = None


class _CapturingTransport(httpx.AsyncBaseTransport):
    """Wraps an async transport and records the last request/response into a Talk."""

    def __init__(self, wrapped: httpx.AsyncBaseTransport, talk: Talk) -> None:
        self._wrapped = wrapped
        self._talk = talk

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        # Only capture genuine htmx requests (hx-request header), matching
        # _hook_request_page's filter — native browser navigations (e.g. an
        # unintercepted form submit) also flow through this transport but
        # aren't htmx activity.
        is_htmx = bool(request.headers.get("hx-request"))
        if is_htmx:
            self._talk.request = CapturedRequest(
                method=request.method, path=str(request.url), headers=dict(request.headers)
            )
        response = await self._wrapped.handle_async_request(request)
        if is_htmx:
            self._talk.response = CapturedResponse(
                status=response.status_code, headers=dict(response.headers)
            )
        return response


class CrossCheck:
    def __init__(
        self,
        browser: AsyncBrowser,
        page: Page,
        server: HTTPServer,
        port: int,
        client_talk: Talk,
        mode: Literal["htmx", "plain"] = "htmx",
    ) -> None:
        self.client_talk = client_talk
        self.page_talk = Talk()
        self._page_raw_request: Request | None = None
        self._browser = browser
        # Opened by the first `goto`, at the URL it is given.
        self._opened: AsyncPage | None = None
        self._page = page
        self._server = server
        self._port = port
        self._mode = mode

    @classmethod
    async def create(
        cls, wsgi_app: WSGIApplication, page: Page, mode: Literal["htmx", "plain"] = "htmx"
    ) -> "CrossCheck":
        def _wrapped_wsgi(environ, start_response):
            if environ["PATH_INFO"] == "/htmx.js":
                start_response(
                    "200 OK", [("Content-Type", "application/javascript; charset=utf-8")]
                )
                return [_HTMX_JS]
            return wsgi_app(environ, start_response)

        client_talk = Talk()
        capturing_transport = _CapturingTransport(WSGITransport(_wrapped_wsgi), client_talk)
        browser = AsyncBrowser(httpx_transport=capturing_transport)

        server = make_server("127.0.0.1", 0, _wrapped_wsgi, handler_class=_SilentHandler)
        port = server.server_address[1]
        threading.Thread(target=server.serve_forever, daemon=True).start()

        cc = cls(browser, page, server, port, client_talk, mode=mode)
        page.on("request", cc._hook_request_page)
        page.on("response", cc._hook_response_page)
        return cc

    # --- page event hooks (sync, called by Playwright internally) ---

    def _hook_request_page(self, request) -> None:
        if request.headers.get("hx-request"):
            self._page_raw_request = request
            self.page_talk.request = CapturedRequest(
                method=request.method, path=request.url, headers=dict(request.headers)
            )

    def _hook_response_page(self, response) -> None:
        if self._page_raw_request is None:
            return
        if response.request is self._page_raw_request:
            self.page_talk.response = CapturedResponse(
                status=response.status, headers=dict(response.headers)
            )
            self._page_raw_request = None

    def _reset_capture(self) -> None:
        self.client_talk.reset()
        self.page_talk.reset()
        self._page_raw_request = None

    def _server_url(self, path: str) -> str:
        return f"http://127.0.0.1:{self._port}{path}"

    # --- assertions ---

    def assert_same_talk(self) -> None:
        assert self.client_talk.request == self.page_talk.request, (
            f"Request mismatch:\n  client: {self.client_talk.request}\n"
            f"  page:   {self.page_talk.request}"
        )
        assert self.client_talk.response == self.page_talk.response, (
            f"Response mismatch:\n  client: {self.client_talk.response}\n"
            f"  page:   {self.page_talk.response}"
        )

    async def assert_same_dom(self) -> None:
        client_snapshot = await self._client.eval(f"f = {_JS_SERIALIZE}; f()")
        page_snapshot = await self._page.evaluate(_JS_SERIALIZE)
        assert client_snapshot == page_snapshot, (
            f"DOM mismatch:\n  client: {client_snapshot}\n  page: {page_snapshot}"
        )

    async def assert_same_same(self) -> None:
        self.assert_same_talk()
        await self.assert_same_dom()

    def has_element(self, selector: str) -> bool:
        return self.find(selector) is not None

    def find(self, selector: str) -> Element | None:
        return self._client.find(selector)

    # --- navigation / interaction ---

    @property
    def _client(self) -> AsyncPage:
        assert self._opened is not None, "goto() opens mini's page"
        return self._opened

    async def _client_goto(self, url: str) -> None:
        if self._opened is None:
            self._opened = await self._browser.new_page(url)
        else:
            await self._opened.goto(url)

    async def goto(self, path: str) -> None:
        await asyncio.gather(
            self._client_goto(f"http://testserver{path}"),
            self._page.goto(self._server_url(path), wait_until="domcontentloaded"),
        )
        await self.assert_same_dom()

    async def _page_click_navigate(self, selector: str) -> None:
        async with self._page.expect_navigation(wait_until="domcontentloaded", timeout=5000):
            await self._page.locator(selector).click()

    async def _assert_after_interaction(self) -> None:
        if self.client_talk.request is not None:
            await self._page.wait_for_function("() => window.__htmxSettled", timeout=5000)
            await self.assert_same_same()
        else:
            await self.assert_same_dom()

    async def click(self, selector: str, is_submit: bool = False) -> None:
        if self._mode == "plain" and is_submit:
            el = self._client.find(selector)
            assert el is not None, f"Element not found: {selector!r}"
            await asyncio.gather(
                el.click(),
                self._page_click_navigate(selector),
            )
            await self.assert_same_dom()
            return

        self._reset_capture()
        el = self._client.find(selector)
        assert el is not None, f"Element not found: {selector!r}"
        await self._page.evaluate("window.__htmxSettled = false;")
        await asyncio.gather(
            el.click(),
            self._page.locator(selector).click(),
        )
        if self.client_talk.request is not None:
            await self._assert_after_interaction()
        elif not is_submit:
            # No htmx request and no navigation expected: DOM should match.
            await self.assert_same_dom()
        # is_submit with no htmx request: htmx didn't intercept → native browser navigation
        # happened but hxclient doesn't replicate it; skip DOM comparison.

    async def fill(self, selector: str, value: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        self._reset_capture()
        await self._page.evaluate("window.__htmxSettled = false;")
        await el.fill(value)
        # XXX Playwright's fill focuses and writes in one task, so a request the focus starts
        # carries the new value; mini types after the focus, as a user does, and waits that
        # request out first. Its swap may take the element, and mini's fill ends with a blur.
        locator = self._page.locator(selector)
        await self._page.evaluate("window.__htmxWillRequest = false;")
        await locator.focus()
        if await self._page.evaluate("window.__htmxWillRequest"):
            await self._page.wait_for_function("() => window.__htmxSettled", timeout=5000)
        if await locator.count():
            await self._page.evaluate("window.__htmxSettled = window.__htmxWillRequest = false;")
            await locator.fill(value)
            await locator.blur()
            # With no request of its own, the blur leaves nothing to wait for.
            await self._page.evaluate("window.__htmxSettled ||= !window.__htmxWillRequest;")
        await self._assert_after_interaction()

    async def type(self, selector: str, value: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        self._reset_capture()
        await self._page.evaluate("window.__htmxSettled = false;")
        await el.type(value)
        await self._page.locator(selector).press_sequentially(value)
        await self._assert_after_interaction()

    async def select_option(self, selector: str, values: list[str]) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        self._reset_capture()
        await self._page.evaluate("window.__htmxSettled = false;")
        selected = await el.select_option(values)
        assert selected == await self._page.locator(selector).select_option(values)
        await self._assert_after_interaction()

    async def dispatch_event(self, selector: str, event: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        self._reset_capture()
        await self._page.evaluate("window.__htmxSettled = false;")
        await asyncio.gather(
            el.trigger(event),
            self._page.locator(selector).dispatch_event(event),
        )
        await self._assert_after_interaction()

    async def stop(self) -> None:
        self._page.remove_listener("request", self._hook_request_page)
        self._page.remove_listener("response", self._hook_response_page)
        self._server.shutdown()
        if self._opened is not None:
            self._opened.close()
        await self._browser.aclose()
