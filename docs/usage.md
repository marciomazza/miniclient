---
icon: lucide/book-open
---

# Usage

The `Page` class simulates a browser page for testing.
It runs the [Servo](https://servo.org) browser engine in-process,
and lets you drive it from Python — load pages, query and interact with DOM elements, fill forms,
click and trigger events.
If the page includes htmx, it runs normally and htmx requests are awaited automatically.

## Creating a page

Every page comes from a `Browser`, opened at the URL of its first document:

```python
from miniclient.browser import Browser

browser = Browser()
page = browser.new_page("http://localhost/")
...
page.close()
browser.close()
```

`Page` can also be used as a context manager (`with browser.new_page(url) as page:`) to close it
on exit.

`Browser(...)` accepts:

- `httpx_transport` — an `httpx2.AsyncBaseTransport`, useful to test an ASGI/WSGI app in-process
  without an HTTP server (see below).
- `mounts` — a `dict[str, Path]` mapping a URL prefix to a local directory, so `<script>` tags can
  load local files (e.g. htmx itself or a bundle) without going through an HTTP request.
- `preboot` — `True` by default: the `Browser` keeps a blank `WebView` booted for the next
  `new_page()` or the first page of the next `new_context()`. `False` boots each page's `WebView`
  when it opens, which is slower but saves the memory of that spare `WebView`.
- `virtual_clock` — `True` by default: when a page has nothing left to settle but short timers
  and short CSS animations, its clock jumps ahead to them instead of the test waiting them out (see
  [the virtual clock](#the-virtual-clock)). `False` waits for them in real time.

The `Browser` boots the next page in the background, so opening a page per test is nearly free.
Every page has its own DOM and shares the `Browser`'s httpx client. A page from `new_page()` also
has its own cookies, web storage and HTTP cache, while the pages of a [context](#contexts) share
theirs. `close()` the `Browser` (or use it as a context manager) to close every page and context
it opened and its httpx client. With pytest:

```python
@pytest.fixture(scope="session")
def browser():
    with Browser(httpx_transport=WSGITransport(app=app)) as browser:
        yield browser

def test_home(browser):
    with browser.new_page("http://localhost/") as page:
        ...
```

### Contexts

A page from `browser.new_page()` is alone in a context of its own. To open pages that share
cookies, web storage and HTTP cache, as the tabs of one browser do, open them from the same
context:

```python
with browser.new_context() as context:
    page = context.new_page("http://localhost/")
    other = context.new_page("http://localhost/account")
```

No context sees what another one stored, so two contexts work as two users in one test. Here
`/login` sets a session cookie and `/` greets whoever is logged in:

```python
def test_two_users(browser):
    with browser.new_context() as alice, browser.new_context() as bob:
        page = alice.new_page("http://localhost/login?user=alice")
        other = bob.new_page("http://localhost/login?user=bob")
        page.goto("/")
        other.goto("/")
        assert page.find("h1").text == "Hello, alice"
        assert other.find("h1").text == "Hello, bob"
```

`close()` a context (or use it as a context manager) to close every page it opened. Left open, it
lasts until the context object and every page it opened are gone: a page by being closed or no
longer referenced, the context object by no longer being referenced. What contexts do not cover is
in [Known limitations](architecture.md#known-limitations).

### Async

`AsyncBrowser` takes the same arguments, and its `new_page()` and `new_context()` are coroutines:

```python
from miniclient.browser import AsyncBrowser

async with AsyncBrowser() as browser, await browser.new_page("http://localhost/") as page:
    ...
```

`new_context()` gives an `AsyncContext`, whose `new_page()` is a coroutine too. Close it with
`aclose()` or in an `async with`; it also has the `close()` and the `with` of a context, and all
four block until its pages are closed.

Every page's requests run on the event loop the `AsyncBrowser` was created in, so an ASGI app
reached through `httpx_transport` sees the loop its fixtures set up. Create it in the loop the
pages are used from: with pytest-asyncio, a session-scoped `AsyncBrowser` needs a session-scoped
loop (`loop_scope="session"`), while a function-scoped one fits the default per-test loop.

## Testing a WSGI/ASGI app in-process

You can test your WSGI/ASGI app directly (Django, Flask, FastAPI, etc)
with no HTTP server or network involved, by passing a `miniclient.wsgi.WSGITransport` to `Browser(...)`.

An example with [nanodjango](https://nanodjango.dev/)
_(and [`htmx.min.js`](https://four.htmx.org/docs#download) in the folder `"path/to/htmx/dist"`)_:

```python
from pathlib import Path

from miniclient.browser import Browser
from miniclient.wsgi import WSGITransport
from nanodjango import Django

app = Django()

@app.route("/")
def index(request):
    return """
    <html>
      <head>
        <script src="http://localhost/static/htmx.min.js"></script>
      </head>
      <body>
        <button hx-get="/hello" hx-target="#result">Say hi</button>
        <div id="result"></div>
      </body>
    </html>
    """

@app.route("/hello")
def hello(request):
    return "Hello from Django!"

with Browser(
    httpx_transport=WSGITransport(app=app.wsgi),
    mounts={"http://localhost/static/": Path("path/to/htmx/dist")},
) as browser, browser.new_page("/") as page:
    page.find("button").click()
    print(page.find("#result").text)  # prints "Hello from Django!"
```

For an ASGI app instead, pass an `httpx2.ASGITransport(app=app.asgi)` — see
[httpx's documentation](https://www.python-httpx.org/advanced/transports/#asgi-transport).

## Loading external scripts via `mounts`

Serve local files through `mounts` so a page and its `<script>` tags load them without a real
server:

```python
(tmp_path / "index.html").write_text('<script src="external-script.js"></script>')
browser = Browser(mounts={"http://localhost/ext/": tmp_path})
page = browser.new_page("http://localhost/ext/index.html")
```

## Loading pages

Load a page through a real request, as a browser would:

```python
# Fetch a URL, load the full document, and process htmx (real request via httpx_transport/network)
page.goto("http://localhost/page")
```

`new_page(url)` loads its first document the same way, and that document is the page's only
history entry, as in a new browser tab. A relative `url` resolves against `http://localhost/`.
Every `goto()` starts a fresh JavaScript realm; cookies and history carry over.

`new_page()` raises when its first document fails to load, closing the page. Like Playwright's,
`goto()` raises `JavaScriptError` when the request itself fails (connection
refused, unknown host), and returns normally for any HTTP status. The page is then left on an
error document holding a `data-mini-navigation-error` element. A navigation the page starts (a
link, a form submit) never raises: it lands on that same error document.

## Finding elements

Locate elements by CSS selector, returning `Element` wrappers:

```python
el = page.find("#msg")          # the first match, or None
items = page.find_all("li")     # a list of all matches, possibly empty
```

Pass `text` to also filter by contained text (a substring match against `textContent`):

```python
el = page.find("li", text="Buy milk")        # first <li> containing this text, or None
items = page.find_all("li", text="urgent")   # all <li>s containing this text
```

`Element` also exposes `find()`/`find_all()`, scoped to that element instead of the whole
document:

```python
row = page.find("#results li")
label = row.find(".label")                      # searches only within `row`
badges = row.find_all(".badge", text="new")
```

## Reading elements

`Element` exposes the usual ways to read content and attributes:

```python
el.html          # outerHTML — the element's tag plus its content
el.inner_html    # innerHTML — the element's content, without its own tag
el.text          # textContent — all text inside, with tags stripped
el.attr("href")  # value of the "href" attribute, or None if absent
el.parent        # the parent Element, or None if there is no parent
```

## Filling inputs

Fill an input as a user would:

```python
input = page.find("#input-id")
input.fill("new value")
```

On a text `<input>` or a `<textarea>`, `fill()` focuses it, selects its text and types the new
value over it with trusted `beforeinput` and `input` events, then moves the focus away, so the
browser fires `change`. On a `date`, `color`, `range` and the like, it sets the value and
dispatches `input` and `change`. Any other element, such as a checkbox or a `<select>`, raises.

`select_option()` picks the options of a `<select>` whose value or label matches, as
Playwright's does. One string or a list; the new options replace the selection, then it
dispatches `input` and `change` and returns the selected values. A single-choice `<select>` takes
the first match. A disabled `<select>`, a disabled option or one not found raises:

```python
page.find("#color").select_option("Blue")            # by value or label
page.find("#tags").select_option(["red", "green"])   # a multiple <select>
```

`type()` focuses the element and types the text key by key, with trusted `keydown`, `keypress`,
`input` and `keyup` events, keeping the focus there. An `<input>` not focused yet gets the text at
its start, as Playwright's `press_sequentially()` does:

```python
input.type("hello")
```

## Clicking and triggering events

`click()` acts as a user: it sends trusted pointer and mouse events to the element's center,
focuses it and runs the browser's own activation, such as checking a checkbox, following a link
or submitting a form. The events reach the element even when another one covers it.
`trigger()` dispatches any DOM event, untrusted (`isTrusted` is false):

```python
page.find("button").click()
page.find("div").trigger("my-event")  # any DOM event, e.g. for hx-trigger="my-event"
```

Both wait for the page to settle: no load pending, no `fetch()` or XHR in flight (e.g. from an
htmx request or another framework's async work) and no timer of up to 1 s pending. Longer timers
and intervals are not waited for.

### The virtual clock

A debounce, an htmx `delay:` or a fade would make every action wait out its timer or its CSS
animation. Instead, once a page has nothing pending but timers and finite CSS animations or
transitions, with at least one of up to 1 s (delay included), mini advances the page's clock to the
timer or the animation end due first and fires it at once, then settles again, as Playwright's
`clock.fast_forward()` does. The page sees the events it would see in a browser, in the same
order:

- timers fire by due time, the first scheduled first on a tie, and those due within the same
  millisecond in one task, as the engine runs timers due together; those they schedule take
  their turn, and a longer timer or an interval due earlier fires first;
- an animation's end event comes at the frame after the clock reaches its end, so a timer due at
  the same time fires first, as in a browser. A transition starts at the frame after the style
  change, so a `setTimeout` as long as it fires within a frame of its end, with the end event
  right after;
- `Date`, `Date.now()`, `performance.now()`, `requestAnimationFrame` times, event `timeStamp`s,
  `document.timeline` and CSS animations read the advanced clock, so a timer never finds less
  time gone by than its delay. The engine reads it itself, so the page sees its native functions,
  and so do the frames on the page's script thread, which Servo shares among same-site documents.
  `AbortSignal.timeout()` runs by it as `setTimeout` does, while the engine's own timers, such as
  an XHR's timeout or a meta refresh, keep real time;
- the clock never moves while a request or a load is pending, including an image or script the
  page added after its load: I/O stays in real time, and so do the keys of one `type()`, which no
  settle comes between.

One settle advances the clock by at most 30 s, the time it waits before failing, so a timer that
keeps rescheduling itself, or an animation restarted at each end, is waited out in real time from
there on, as without the virtual clock.
Intervals and infinite animations alone never make a settle wait, nor advance the clock.

The clock belongs to the page, not to its document: after a navigation `Date` goes on from where
it was, while `performance.now()` and `document.timeline` start again from zero. A page in a
window (`MINI_HEADED`) keeps real time, and so does a `Browser` created with
`virtual_clock=False`; a settle there still waits for short finite animations, in real time.

#### Limits of the virtual clock

- Only timers and animations of up to 1 s make a settle wait. Longer ones fire when the clock
  reaches them for a shorter one, or in real time.
- A frame's timers follow the page's clock without making a settle wait, and a frame's CSS
  animations neither make it wait nor advance it.
- A worker's `Date` follows the page's clock, while its `performance.now()` and timers keep real
  time.
- Resource timing entries are stamped in real time, so after an advance they lag behind
  `performance.now()`.
- Timers due within the same millisecond fire in one task, with no settle between them.
- Script in a realm with no page, such as the devtools debugger's, reads real time.
- A chain of `requestAnimationFrame` callbacks or of `postMessage` messages (as React's scheduler
  sends) does not make a settle wait: the clock may move past work the chain has yet to do.
- Images, scripts, stylesheets and frames hold the clock until the page has handled them, and
  `fetch()` and XHR until they end. Other loads, such as a font or a preload, hold it only until
  the fetch backend answers, and not at all when `mounts` serves them, so the page may handle them
  after the clock has moved on.
- A request that never ends, such as an `EventSource` or a long poll, holds the clock for as long
  as it is open, so timers wait in real time meanwhile.

## Submitting forms

`request_submit()` submits a `<form>` element:

```python
form = page.find("form")
form.request_submit()
```

If a script (e.g. htmx via `hx-post`, `hx-get`, ...) intercepts the submit, this waits for the
page to settle. If not, Servo submits the form as a browser does, and this waits for the
document the submission navigates to.
Clicking a `<button type="submit">` or `<input type="submit">` inside the form works the same
way, through `.click()`.

## Executing JavaScript

For anything not covered by `Page` / `Element`, evaluate JavaScript directly.

With sync `Page`, use `eval()`:

```python
title = page.eval("document.title")
```

`Element` has its own `eval()`, with `this` bound to that element:

```python
height = page.find("#panel").eval("this.scrollHeight")
```

On an `AsyncPage`, `eval()` (on the page and on elements) is a coroutine: `await` it. It also
awaits the result when the JavaScript returns a promise:

```python
async with await browser.new_page("http://localhost/") as page:
    title = await page.eval("document.title")
    status = await page.eval("fetch('/api/status').then(r => r.json())")
    data = await page.find("#panel").eval("this.loadData()")  # returns a promise
```

## Watching a test run

Pages run headless. To debug a test, two environment variables let you watch it without changing
its code:

- `MINI_HEADED=1` shows each page in a window of its own, closed with the page.
- `MINI_SLOWMO_MS=<n>` waits `n` ms after each page action (`new_page`, `goto`, `click`, `fill`,
  `type`, `select_option`, `trigger`, `request_submit`), so you can follow it by eye.

```console
MINI_HEADED=1 MINI_SLOWMO_MS=500 pytest -n0 tests/test_checkout.py
```

The windows only show the page: input goes to it from the test, never from them. They need the
`Browser` created on the main thread, which serves their events while its event loop runs, as
pytest does with `-n0` and in each `pytest-xdist` worker. With `MINI_HEADED`, `preboot` is off, so
no blank window waits for the next page.

A headed page keeps a browser's timing: it handles each input event at its next rendering
opportunity, up to 20 ms later, where a headless page handles it at once, and its settles wait
out short timers in real time instead of advancing [the virtual clock](#the-virtual-clock). A
`click()` takes up to 60 ms more there.

Servo's own logs stay off stderr. `MINI_LOG` logs to stderr, with a filter in `RUST_LOG`'s syntax
(e.g. `MINI_LOG=warn` or `MINI_LOG=script=debug`), unless the process has a logger of its own,
which then gets Servo's logs.
