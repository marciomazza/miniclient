from __future__ import annotations

import asyncio
import weakref
from pathlib import Path
from typing import Any, Self, cast

import httpx2 as httpx

from miniclient._miniclient import (
    CONTEXT_CLOSED,
    Browser as NativeBrowser,
    Context as NativeContext,
    Element as NativeElement,
    Page as NativePage,
    pump_windows,
    serve_windows,
)
from miniclient.fetch import _make_fetch_op, new_client

# Every native `Page` and `Context` method is already async-facing; the facade adds nothing to
# them.
AsyncPage = NativePage
AsyncContext = NativeContext


class AsyncBrowser(NativeBrowser):
    """Opens `AsyncPage`s that share one transport and one set of mounts, keeping one blank page
    booted in the background so opening a page doesn't wait for it. `preboot=False` opens each
    page on the spot instead, saving that extra page. `virtual_clock=False` makes the pages'
    settles wait their short timers out in real time instead of advancing the page's clock.

    `new_page()` opens a page with cookies, storage and HTTP cache of its own; the pages opened
    by one `new_context()` share theirs.

    Every page's requests run on the event loop this is created in, so an ASGI app the transport
    serves sees the loop its fixtures set up -- create it in the loop the pages are used from.
    """

    _httpx_client: httpx.AsyncClient

    def __new__(
        cls,
        httpx_transport: httpx.AsyncBaseTransport | None = None,
        mounts: dict[str, Path] | None = None,
        preboot: bool = True,
        virtual_clock: bool = True,
    ) -> Self:
        return cls._on_loop(
            asyncio.get_running_loop(), httpx_transport, mounts, preboot, virtual_clock
        )

    @classmethod
    def _on_loop(
        cls,
        loop: asyncio.AbstractEventLoop,
        httpx_transport: httpx.AsyncBaseTransport | None,
        mounts: dict[str, Path] | None,
        preboot: bool,
        virtual_clock: bool,
    ) -> Self:
        client = new_client(httpx_transport)
        fetch_op, fetch_abort_op = _make_fetch_op(client, loop)
        headed = serve_windows()
        if headed and loop not in _pumped_loops:
            _pumped_loops.add(loop)
            loop.call_soon(_pump_windows, loop)
        # A prebooted page would show an extra, blank window.
        preboot = preboot and not headed
        self = cast(
            Self,
            super().__new__(cls, fetch_op, fetch_abort_op, loop, mounts, preboot, virtual_clock),
        )
        self._httpx_client = client
        return self

    async def aclose(self) -> None:
        """Closes every page and context this opened, then the httpx client their requests go
        through."""
        self.close()
        await self._httpx_client.aclose()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.aclose()


_pumped_loops: weakref.WeakSet[asyncio.AbstractEventLoop] = weakref.WeakSet()


def _pump_windows(loop: asyncio.AbstractEventLoop) -> None:
    """Serves the `MINI_HEADED` windows from the loop's thread, while the loop runs."""
    pump_windows()
    loop.call_later(0.01, _pump_windows, loop)


# --- Synchronous facade ---
#
# Browser owns a private event loop on the caller's own thread, which drives the native
# async-facing calls (eval, fill, click, ...) through `loop.run_until_complete()` and runs
# every page's requests while it does. No separate thread: asyncio can't nest
# `run_until_complete` on a thread that already has a running loop, so Browser.__init__
# checks for that and raises up front instead of letting the violation surface later as a
# cryptic RuntimeError. Async callers should use AsyncBrowser instead.
#
# The native Page/Element have no thread affinity: every call crosses over a channel to the
# one thread Servo runs on, so this has nothing to do with which thread drives the loop above.


class Element:
    """Synchronous facade over a native `Element`: queries pass straight through (the
    native getters are already synchronous), interactions run their native coroutine to
    completion on the owning `Page`'s loop.
    """

    def __init__(self, element: NativeElement, loop: asyncio.AbstractEventLoop) -> None:
        self._element = element
        self._loop = loop

    # --- Queries ---

    @property
    def html(self) -> str:
        """Return outerHTML of the element."""
        return self._element.html

    @property
    def inner_html(self) -> str:
        """Return innerHTML of the element."""
        return self._element.inner_html

    @property
    def text(self) -> str:
        """Return textContent of the element."""
        return self._element.text

    @property
    def tag_name(self) -> str:
        """Return the element's tag name, e.g. `"DIV"`."""
        return self._element.tag_name

    def attr(self, name: str) -> str | None:
        """Return an attribute value, or None if absent."""
        return self._element.attr(name)

    @property
    def parent(self) -> Element | None:
        """Return the parent element, or None if it has no parent (e.g.
        it's the root <html> element, or has been removed from the DOM).
        """
        return _wrap(self._element.parent, self._loop)

    def find(self, selector: str, text: str | None = None) -> Element | None:
        """Return the first matching descendant, or None if not found.

        If text is given, only consider elements whose textContent contains it.
        """
        return _wrap(self._element.find(selector, text), self._loop)

    def find_all(self, selector: str, text: str | None = None) -> list[Element]:
        """Return all matching descendants.

        If text is given, only include elements whose textContent contains it.
        """
        return [Element(native, self._loop) for native in self._element.find_all(selector, text)]

    # --- Form / Input ---

    def fill(self, value: str) -> None:
        """Fill the element as a user would, and wait for the page to settle.

        A text input or textarea gets the text typed in with trusted events, then loses focus,
        which fires `change`. A date, color and the like get the value set, then `input` and
        `change`. Anything else raises.
        """
        self._loop.run_until_complete(self._element.fill(value))

    def type(self, value: str) -> None:
        """Focus the element, type the text key by key, and wait for the page to settle.

        An `<input>` not focused yet gets the text at its start, as in Playwright.
        """
        self._loop.run_until_complete(self._element.type(value))

    def select_option(self, value: str | list[str]) -> list[str]:
        """Select the `<select>` options whose value or label matches, and wait for the page to
        settle. Returns the selected values.

        The new options replace the selection, then `input` and `change` are dispatched. A
        single-choice select takes the first match. Raises if the element is not an enabled
        `<select>` or an option is missing or disabled.
        """
        values = [value] if isinstance(value, str) else value
        return self._loop.run_until_complete(self._element.select_option(values))

    # --- Interactions ---

    def click(self) -> None:
        """Click as a user would, with trusted events, and wait for the page to settle."""
        self._loop.run_until_complete(self._element.click())

    def trigger(self, event: str, event_init: dict[str, Any] | None = None) -> None:
        """Dispatch a DOM event and wait for the page to settle."""
        self._loop.run_until_complete(self._element.trigger(event, event_init))

    def request_submit(self) -> None:
        """Submit this `<form>` element and wait for it to settle.

        If a script (e.g. htmx) intercepts the submit, waits for the page to settle.
        Otherwise, waits for the document Servo's own form submission navigates to.
        """
        self._loop.run_until_complete(self._element.request_submit())

    def eval(self, code: str) -> object:
        """Evaluate JavaScript with `this` bound to this element, returning the result."""
        return self._loop.run_until_complete(self._element.eval(code))


def _wrap(native: NativeElement | None, loop: asyncio.AbstractEventLoop) -> Element | None:
    return Element(native, loop) if native is not None else None


class Page:
    """Synchronous facade over AsyncPage, driven by its `Browser`'s event loop (see the
    "Synchronous facade" note above). `Browser.new_page()` opens one.
    """

    def __init__(self, page: AsyncPage, loop: asyncio.AbstractEventLoop) -> None:
        self._async = page
        self._loop = loop

    def eval(self, code: str) -> object:
        """Evaluate arbitrary JavaScript and return the result.

        The result is the completion value of the last statement, same as a script.
        Declarations (`var`/`function`) attach to `globalThis` and persist across calls.
        """
        return self._loop.run_until_complete(self._async.eval(code))

    @property
    def url(self) -> str:
        """The current document URL (`location.href`)."""
        return self._loop.run_until_complete(self._async.url())

    def find(self, selector: str, text: str | None = None) -> Element | None:
        """Return the first matching element, or None if not found."""
        return _wrap(self._async.find(selector, text), self._loop)

    def find_all(self, selector: str, text: str | None = None) -> list[Element]:
        """Return all matching elements."""
        return [Element(native, self._loop) for native in self._async.find_all(selector, text)]

    def goto(self, url: str) -> None:
        """Fetch url, load the full document, and process htmx."""
        self._loop.run_until_complete(self._async.goto(url))

    def close(self) -> None:
        self._async.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def __del__(self) -> None:
        # Safety net for a Page that was never explicitly closed — best
        # effort, since __del__ ordering/timing at interpreter shutdown isn't
        # guaranteed. Never let cleanup itself raise from a finalizer.
        try:
            self.close()
        except Exception:  # pragma: no cover
            pass


class Context:
    """Synchronous facade over AsyncContext, driven by its `Browser`'s event loop.
    `Browser.new_context()` opens one. Its pages share cookies, storage and HTTP cache, and no
    other context sees them. It stays open until closed, or until it and its pages are gone.
    """

    def __init__(self, context: AsyncContext, loop: asyncio.AbstractEventLoop) -> None:
        self._async = context
        self._loop = loop

    def new_page(self, url: str) -> Page:
        """Open a page at `url`, fetching and loading its document as `goto()` does."""
        if self._loop.is_closed():
            raise RuntimeError(CONTEXT_CLOSED)
        return Page(self._loop.run_until_complete(self._async.new_page(url)), self._loop)

    def close(self) -> None:
        """Closes every page this opened. Closing twice is harmless."""
        self._async.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


class Browser:
    """Opens `Page`s that share one transport and one set of mounts; see `AsyncBrowser`, which
    this drives on an event loop of its own.

    Must not be constructed from a thread that already has a running event loop (e.g. inside
    `async def` code) -- use AsyncBrowser there instead.
    """

    def __init__(
        self,
        httpx_transport: httpx.AsyncBaseTransport | None = None,
        mounts: dict[str, Path] | None = None,
        preboot: bool = True,
        virtual_clock: bool = True,
    ) -> None:
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            pass
        else:
            raise RuntimeError(
                "Browser() can't be used on a thread with a running event loop "
                "(e.g. inside `async def` code) — use AsyncBrowser instead."
            )
        self._loop = asyncio.new_event_loop()
        self._async = AsyncBrowser._on_loop(
            self._loop, httpx_transport, mounts, preboot, virtual_clock
        )

    def new_page(self, url: str) -> Page:
        """Open a page at `url`, fetching and loading its document as `goto()` does."""
        return Page(self._loop.run_until_complete(self._async.new_page(url)), self._loop)

    def new_context(self) -> Context:
        """Open a context, whose pages share cookies, storage and HTTP cache."""
        return Context(self._loop.run_until_complete(self._async.new_context()), self._loop)

    def close(self) -> None:
        if self._loop.is_closed():
            return
        try:
            self._loop.run_until_complete(self._async.aclose())
        finally:
            self._loop.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()
