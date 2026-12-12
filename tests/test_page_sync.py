import gc

import pytest
from conftest import HTMX_SCRIPT_TAG
from pytest_httpx2 import HTTPXMock

from miniclient.browser import Browser, Element

# ---------------------------------------------------------------------------
# Bridge relays calls/results correctly.
#
# JS-generation correctness (query selectors, attribute handling, htmx
# settle logic, ...) is already covered exhaustively by cargo test
# (tests/integration/browser_queries.rs, tests/integration/browser_navigation.rs,
# tests/integration/browser_htmx.rs) against
# browser::Page/Element, and by test_htmx_integration.py against AsyncPage. These only check
# that going through the sync facade's run_until_complete bridge doesn't change the result —
# so one broad test per bridge "shape" (plain queries/mutations, htmx interactions) rather than
# one test per method.
# ---------------------------------------------------------------------------


def test_marshalling_smoke(browser: Browser, httpx_mock: HTTPXMock) -> None:
    """Marshalling smoke test only: url/goto/find/find_all/attr/parent/fill each return the right
    Python shape (Element | None, list[Element], str | None) across the pyo3 boundary. The
    query/mutation behavior itself is already covered natively by
    tests/integration/browser_queries.rs and tests/integration/browser_navigation.rs against
    browser::Page/Element."""
    httpx_mock.add_response(
        url="http://localhost/page",
        html="<span id='s' data-x='1'>ok</span><input id='inp' value='old'><ul><li>a</li></ul>",
    )
    page = browser.new_page("http://localhost/page")
    assert page.url == "http://localhost/page"

    el = page.find("#s")
    assert isinstance(el, Element)
    assert el.attr("data-x") == "1"
    assert el.attr("missing") is None
    assert el.parent and el.parent.find("#inp") is not None
    assert page.find("#does-not-exist") is None

    inp = page.find("#inp")
    assert inp is not None
    inp.fill("new")

    assert [i.text for i in page.find_all("li")] == ["a"]


def test_select_option_takes_one_value_or_a_list(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(
        url="http://localhost/page",
        html="<select id='pick' multiple><option value='r'>Red</option><option>g</option></select>",
    )
    page = browser.new_page("http://localhost/page")
    assert (pick := page.find("#pick"))

    assert pick.select_option("Red") == ["r"]
    assert pick.select_option(["g", "r"]) == ["r", "g"]


def test_click_and_form_submit_via_htmx(htmx_browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/click-target", html="<b>clicked</b>")
    httpx_mock.add_response(url="http://localhost/form-action", html="<p>submitted</p>")
    httpx_mock.add_response(
        url="http://localhost/page",
        html=f"""\
        {HTMX_SCRIPT_TAG}
        <div id="out">
        <button hx-get="/click-target" hx-target="#out" hx-swap="innerHTML">click</button>
        </div>
        <form id="f" hx-post="/form-action" hx-target="#result" hx-swap="innerHTML">
        <input name="x" value="1">
        <button type="submit">send</button>
        </form>
        <div id="result"></div>
    """,
    )
    htmx_page = htmx_browser.new_page("http://localhost/page")
    btn = htmx_page.find("button")
    assert btn is not None
    btn.click()
    out = htmx_page.find("#out")
    assert out and out.inner_html == "<b>clicked</b>"

    form = htmx_page.find("form")
    assert form is not None and form.tag_name == "FORM"
    form.request_submit()
    result = htmx_page.find("#result")
    assert result and result.inner_html == "<p>submitted</p>"


# ---------------------------------------------------------------------------
# Sync-specific behavior — no AsyncPage equivalent to mirror.
# ---------------------------------------------------------------------------


def test_page_context_manager_closes(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/", html="<p>hi</p>")
    with browser.new_page("http://localhost/") as b:
        assert b.find("p") is not None
    with pytest.raises(RuntimeError, match="closed"):
        b.find("p")


# ---------------------------------------------------------------------------
# Page GC lifecycle (regression)
#
# A page has no thread affinity (the engine runs on its own thread and takes
# commands over a channel — see src/runtime.rs), and close() is idempotent,
# so dropping it from anywhere is safe by construction. These guard that a
# Page/Element still held past close(), or never closed at all, tears down
# silently instead of raising.
# ---------------------------------------------------------------------------


def test_gc_regression_held_element(browser: Browser, httpx_mock: HTTPXMock) -> None:
    # Element kept alive past Page.close() must not raise when
    # it's eventually garbage collected.
    httpx_mock.add_response(url="http://localhost/", html="<button id='x'>hi</button>")
    with browser.new_page("http://localhost/") as b:
        el = b.find("#x")
        assert el is not None
    del el
    gc.collect()


def test_gc_regression_never_closed(browser: Browser, httpx_mock: HTTPXMock) -> None:
    # A Page that is never explicitly closed must still clean up silently
    # via __del__ when it's dropped.
    httpx_mock.add_response(url="http://localhost/", html="<button id='x'>hi</button>")
    b = browser.new_page("http://localhost/")
    el = b.find("#x")
    assert el is not None
    el.click()
    del b, el
    gc.collect()


async def test_browser_rejects_running_event_loop() -> None:
    # Browser drives its own event loop on the caller's thread; it can't nest
    # inside one that's already running (e.g. this test coroutine's own loop).
    with pytest.raises(RuntimeError, match="running event loop"):
        Browser()


def test_goto_after_hash_change_does_not_hang(browser: Browser, httpx_mock: HTTPXMock) -> None:
    """The hash change queues a timer; goto()'s timer sweep must not leave it counted as live."""
    for path in ("/a", "/b"):
        httpx_mock.add_response(url=f"http://localhost{path}", html=f"<p>{path}</p>")
    page = browser.new_page("http://localhost/a")
    page.eval("location.hash = '#x'")
    page.goto("http://localhost/b")
    assert page.eval("location.href") == "http://localhost/b"
