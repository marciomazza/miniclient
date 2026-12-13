import gc
import time

import pytest
from pytest_httpx2 import HTTPXMock

from miniclient.browser import AsyncBrowser, AsyncContext, AsyncPage, Browser, Context, Page


def test_page_goto_reads_the_document(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/a", html="<p id='m'>hi</p>")
    with browser.new_page("http://localhost/a") as page:
        el = page.find("#m")
        assert el is not None and el.text == "hi"


def test_pages_are_independent(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/one", html="<p id='m'>one</p>")
    httpx_mock.add_response(url="http://localhost/two", html="<p id='m'>two</p>")
    with (
        browser.new_page("http://localhost/one") as one,
        browser.new_page("http://localhost/two") as two,
    ):
        one.eval("document.cookie = 'k=1'")
        el = one.find("#m")
        assert el is not None and el.text == "one"
        el = two.find("#m")
        assert el is not None and el.text == "two"
        assert two.eval("document.cookie") == ""


@pytest.mark.parametrize("virtual_clock", [True, False])
def test_virtual_clock_decides_whether_a_settle_waits_timers_out(
    httpx_mock: HTTPXMock, virtual_clock: bool
) -> None:
    httpx_mock.add_response(
        url="http://localhost/a",
        html="""<button onclick="setTimeout(() => this.textContent = 'done', 500)">b</button>""",
    )
    with (
        Browser(virtual_clock=virtual_clock) as browser,
        browser.new_page("http://localhost/a") as page,
    ):
        assert (button := page.find("button"))
        started = time.monotonic()
        button.click()
        waited = time.monotonic() - started >= 0.5
        assert button.text == "done"
        assert waited is not virtual_clock


def _serve_two_pages(httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/one", html="<p>one</p>")
    httpx_mock.add_response(url="http://localhost/two", html="<p>two</p>")


def test_pages_of_a_context_share_cookies(browser: Browser, httpx_mock: HTTPXMock) -> None:
    _serve_two_pages(httpx_mock)
    with browser.new_context() as context:
        assert isinstance(context, Context)
        one = context.new_page("http://localhost/one")
        assert isinstance(one, Page)
        one.eval("document.cookie = 'k=1'")
        two = context.new_page("http://localhost/two")
        assert two.eval("document.cookie") == "k=1"
    for page in one, two:
        with pytest.raises(RuntimeError, match="closed"):
            page.find("p")


def test_a_page_keeps_its_context_open(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/one", html="<p>one</p>")
    one = browser.new_context().new_page("http://localhost/one")
    gc.collect()
    assert one.eval("document.cookie = 'k=1'; document.cookie") == "k=1"


def test_a_closed_context_opens_no_page() -> None:
    browser = Browser()
    context, unused = browser.new_context(), browser.new_context()
    context.close()
    context.close()
    with pytest.raises(RuntimeError, match="the context is closed"):
        context.new_page("http://localhost/one")
    browser.close()
    with pytest.raises(RuntimeError, match="the context is closed"):
        unused.new_page("http://localhost/one")
    unused.close()


async def test_a_closed_async_context_opens_no_page() -> None:
    async with AsyncBrowser() as browser:
        context, unused = await browser.new_context(), await browser.new_context()
        await context.aclose()
        context.close()
        with pytest.raises(RuntimeError, match="the context is closed"):
            await context.new_page("http://localhost/one")
    with pytest.raises(RuntimeError, match="the context is closed"):
        await unused.new_page("http://localhost/one")
    with unused:
        pass


async def test_pages_of_an_async_context_share_cookies(httpx_mock: HTTPXMock) -> None:
    _serve_two_pages(httpx_mock)
    async with AsyncBrowser() as browser:
        async with await browser.new_context() as context:
            assert isinstance(context, AsyncContext)
            one = await context.new_page("http://localhost/one")
            assert isinstance(one, AsyncPage)
            await one.eval("document.cookie = 'k=1'")
            two = await context.new_page("http://localhost/two")
            assert await two.eval("document.cookie") == "k=1"
        for page in one, two:
            with pytest.raises(RuntimeError, match="closed"):
                page.find("p")
        httpx_mock.add_response(url="http://localhost/three", html="<p>three</p>")
        context = await browser.new_context()
        page = await context.new_page("http://localhost/three")
        await context.aclose()
        with pytest.raises(RuntimeError, match="closed"):
            page.find("p")
