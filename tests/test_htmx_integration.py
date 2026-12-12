from collections.abc import AsyncIterator
from pathlib import Path

import pytest
import pytest_asyncio
from conftest import HTMX_RESOURCE_MOUNT, HTMX_SCRIPT_TAG
from pytest_httpx2 import HTTPXMock

from miniclient.browser import AsyncBrowser

_PAGE = HTMX_SCRIPT_TAG + '<div id="r"><button hx-get="/hi" hx-target="#r">go</button></div>'

# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------


@pytest_asyncio.fixture
async def htmx_browser() -> AsyncIterator[AsyncBrowser]:
    """Its pages can reach the vendored htmx.js; created in the test's own loop."""
    mounts = {url: Path(directory) for url, directory in HTMX_RESOURCE_MOUNT.items()}
    async with AsyncBrowser(mounts=mounts) as browser:
        yield browser


# ---------------------------------------------------------------------------
# AsyncPage as context manager -- pyo3/Python facade's own `with`/`async with` protocol, not
# reachable through browser::Page/Element (cargo test coverage of the underlying htmx/click/
# goto behavior lives in tests/integration/browser_htmx.rs and
# tests/integration/browser_navigation.rs).
# ---------------------------------------------------------------------------


async def test_page_context_manager(httpx_mock: HTTPXMock, htmx_browser: AsyncBrowser) -> None:
    httpx_mock.add_response(url="http://localhost/hi", html="<b>hi</b>")
    httpx_mock.add_response(url="http://localhost/", html=_PAGE)
    with await htmx_browser.new_page("http://localhost/") as b:
        btn = b.find("button")
        assert btn is not None
        await btn.click()
        result = b.find("#r")
        assert result is not None
        assert result.inner_html == "<b>hi</b>"


async def test_page_async_context_manager(
    httpx_mock: HTTPXMock, htmx_browser: AsyncBrowser
) -> None:
    httpx_mock.add_response(url="http://localhost/hi", html="<b>hi</b>")
    httpx_mock.add_response(url="http://localhost/", html=_PAGE)
    async with await htmx_browser.new_page("http://localhost/") as b:
        btn = b.find("button")
        assert btn is not None
        await btn.click()
        result = b.find("#r")
        assert result is not None
        assert result.inner_html == "<b>hi</b>"
    with pytest.raises(RuntimeError, match="closed"):
        b.find("button")


async def test_closing_the_browser_closes_its_pages(httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/", html="<p>hi</p>")
    async with AsyncBrowser() as browser:
        page = await browser.new_page("http://localhost/")
    with pytest.raises(RuntimeError, match="closed"):
        page.find("p")
