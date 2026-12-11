from wsgiref.types import StartResponse, WSGIEnvironment

import httpx2 as httpx
import pytest

from miniclient.browser import AsyncBrowser
from miniclient.wsgi import WSGITransport

_PAGE = b"<html><body></body></html>"

# The second chunk comes after a timer, so the body is still streaming when the request starts.
_POST_STREAM_JS = """fetch('/up', {method: 'POST', duplex: 'half', body: new ReadableStream({
    start(c) { c.enqueue(new TextEncoder().encode('one,')); },
    async pull(c) {
        await new Promise(r => setTimeout(r, 10));
        c.enqueue(new TextEncoder().encode('two'));
        c.close();
    },
})}).then(r => r.text())"""


def _wsgi_echo(environ: WSGIEnvironment, start_response: StartResponse):
    start_response("200 OK", [("Content-Type", "text/html")])
    if environ["REQUEST_METHOD"] == "POST":
        return [environ["wsgi.input"].read()]
    return [_PAGE]


async def _asgi_echo(scope, receive, send) -> None:
    body = b""
    while True:
        message = await receive()
        body += message.get("body", b"")
        if not message.get("more_body"):
            break
    await send({"type": "http.response.start", "status": 200, "headers": []})
    await send({"type": "http.response.body", "body": body if scope["method"] == "POST" else _PAGE})


@pytest.mark.parametrize(
    "transport",
    [lambda: WSGITransport(app=_wsgi_echo), lambda: httpx.ASGITransport(app=_asgi_echo)],
    ids=["wsgi", "asgi"],
)
async def test_readable_stream_body_reaches_the_app_whole(transport) -> None:
    async with (
        AsyncBrowser(httpx_transport=transport()) as browser,
        await browser.new_page("http://testserver/") as page,
    ):
        assert await page.eval(_POST_STREAM_JS) == "one,two"
