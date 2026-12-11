import asyncio
import json

import httpx2 as httpx
import pytest
from hypothesis import HealthCheck, given, settings, strategies as st
from playwright.async_api import Page

from crosscheck.crosscheck import _JS_SERIALIZE
from crosscheck.strategies import st_html_form, st_select_values, st_some_text_maybe_empty
from miniclient._miniclient import Element
from miniclient.browser import AsyncBrowser, AsyncPage

pytestmark = pytest.mark.cross


def _wrap(form_html: str) -> str:
    return f"<html><head></head><body>\n{form_html}\n<div id='result'></div>\n</body></html>"


class DomCheck:
    """Compares DOM state between mini and a real browser after each interaction.

    No network, no WSGI server, no htmx — HTML is injected directly.
    """

    def __init__(self, browser: AsyncBrowser, client: AsyncPage, page: Page) -> None:
        self._browser = browser
        self._client = client
        self._page = page

    @classmethod
    async def create(cls, html: str, page: Page) -> "DomCheck":
        blank = httpx.MockTransport(lambda _: httpx.Response(200, html=""))
        browser = AsyncBrowser(httpx_transport=blank)
        client = await browser.new_page("http://localhost/")
        # Set innerHTML directly without htmx.process so that neither side adds
        # htmx-specific attributes (e.g. data-htmx-powered) during setup.
        await client.eval(f"document.documentElement.innerHTML = {json.dumps(html)}")
        await page.set_content(html, wait_until="domcontentloaded")
        return cls(browser, client, page)

    def find(self, selector: str) -> Element | None:
        return self._client.find(selector)

    async def fill(self, selector: str, value: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        await el.fill(value)
        # mini's fill ends with a blur, which fires change; Playwright's leaves the focus.
        locator = self._page.locator(selector)
        await locator.fill(value)
        await locator.blur()

    async def type(self, selector: str, value: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        await el.type(value)
        await self._page.locator(selector).press_sequentially(value)

    async def select_option(self, selector: str, values: list[str]) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        selected = await el.select_option(values)
        assert selected == await self._page.locator(selector).select_option(values)

    async def click(self, selector: str) -> None:
        el = self._client.find(selector)
        if el is None:
            raise LookupError(f"No element matches {selector!r}")
        await asyncio.gather(
            el.click(),
            self._page.locator(selector).click(),
        )

    async def assert_same_dom(self) -> None:
        client = await self._client.eval(f"f = {_JS_SERIALIZE}; f()")
        page = await self._page.evaluate(_JS_SERIALIZE)
        assert client == page

    async def aclose(self) -> None:
        self._client.close()
        await self._browser.aclose()


@given(form=st_html_form(), data=st.data())
@settings(
    max_examples=20,
    deadline=None,
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.function_scoped_fixture],
)
async def test_dom_stateful(page: Page, form, data):
    dc = await DomCheck.create(_wrap(form.html), page)
    await dc.assert_same_dom()
    try:
        n_steps = data.draw(st.integers(0, 5))
        for _ in range(n_steps):
            interactable = {
                k: v for k, v in form.ids_by_interaction.items() if k in ("fill", "click", "select")
            }
            if not interactable:
                break
            kind = data.draw(st.sampled_from(list(interactable.keys())))
            el_id = data.draw(st.sampled_from(interactable[kind]))
            selector = f"#{el_id}"
            if kind == "fill":
                value = data.draw(st_some_text_maybe_empty)
                if data.draw(st.booleans()):
                    await dc.type(selector, value)
                else:
                    await dc.fill(selector, value)
            elif kind == "select":
                select = dc.find(selector)
                await dc.select_option(selector, data.draw(st_select_values(select)))
            else:
                await dc.click(selector)
            await dc.assert_same_dom()
    finally:
        await dc.aclose()
        del dc
        import gc

        gc.collect()
