from pytest_httpx2 import HTTPXMock

from miniclient.browser import Browser, Page


def test_page_goto_reads_the_document(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/a", html="<p id='m'>hi</p>")
    with Page(browser) as page:
        page.goto("http://localhost/a")
        el = page.find("#m")
        assert el is not None and el.text == "hi"


def test_pages_are_independent(browser: Browser, httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(url="http://localhost/one", html="<p id='m'>one</p>")
    httpx_mock.add_response(url="http://localhost/two", html="<p id='m'>two</p>")
    with Page(browser) as one, Page(browser) as two:
        one.goto("http://localhost/one")
        two.goto("http://localhost/two")
        one.eval("document.cookie = 'k=1'")
        el = one.find("#m")
        assert el is not None and el.text == "one"
        el = two.find("#m")
        assert el is not None and el.text == "two"
        assert two.eval("document.cookie") == ""


def test_page_script_globals_do_not_collide_with_the_runtime(
    browser: Browser, httpx_mock: HTTPXMock
) -> None:
    httpx_mock.add_response(url="http://localhost/b", html="<p id=next>after</p>")
    httpx_mock.add_response(
        url="http://localhost/a",
        html="""<div id=out>before</div><script>
            var win = 1; var dom = 1; var cookieJar = 1;
            function sessionEntries() {}
            document.getElementById("out").textContent = "ran";
            </script>""",
    )
    with Page(browser) as page:
        page.goto("http://localhost/a")
        el = page.find("#out")
        assert el is not None and el.text == "ran"
        page.eval("""location.assign("http://localhost/b")""")
        el = page.find("#next")
        assert el is not None and el.text == "after"
