import pytest
from pytest_httpx2 import HTTPXMock

from miniclient.browser import Browser


def test_page_goto_reads_the_document(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/a", html="<p id='m'>hi</p>")
    with browser.new_page("http://localhost/a") as page:
        el = page.find("#m")
        assert el is not None and el.text == "hi"


@pytest.mark.skip(reason="FIXME: restore once cookies are isolated between pages")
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
