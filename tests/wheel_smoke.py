"""Smoke test of an installed miniclient wheel: run it with `python -I` from a clean venv, so the
import resolves to the wheel and not to python/ in the repo. Takes the htmx.js directory."""

import sys
from pathlib import Path

import httpx2 as httpx

from miniclient.browser import Browser

_PAGE = (
    '<script src="http://localhost/vendor/htmx.js"></script>'
    '<div id="r"><button hx-get="/hi" hx-target="#r">go</button></div>'
)


def _handler(request: httpx.Request) -> httpx.Response:
    body = {"/": _PAGE, "/hi": "<b>hi</b>"}[request.url.path]
    return httpx.Response(200, html=body)


with Browser(
    httpx_transport=httpx.MockTransport(_handler),
    mounts={"http://localhost/vendor/": Path(sys.argv[1])},
) as browser:
    page = browser.new_page("http://localhost/")
    button = page.find("button")
    assert button is not None
    button.click()
    result = page.find("#r")
    assert result is not None
    assert result.inner_html == "<b>hi</b>", result.inner_html
