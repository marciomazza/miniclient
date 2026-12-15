# Changelog

The main changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

A new major version: the page engine is now [Servo](https://servo.org), replacing deno_core
(V8), jsdom and Stylo. The `Browser`/`Page`/`Element`/`AsyncPage` API stays, apart from the
breaking changes below.

Web-platform behaviour now comes from Servo: what earlier entries say about selectors, events,
CSS, forms or the DOM described the previous engine and may no longer hold. Known differences
from Chrome are in [Known regressions](docs/known-regressions.md); any other is a bug.

### Breaking

- Mocks that serve HTML must say so: use `html=` instead of `text=` (e.g. in
  `httpx_mock.add_response`). Servo shows a `text/plain` response as text, as a browser does.
- `Page.load(html)` is gone. Serve the HTML from the app or the fetch backend and call `goto()`,
  so the page gets its own window as in a browser.
- `fill()` on a text input or `<textarea>` types the value with trusted `beforeinput` and `input`
  events, then blurs the element, so the browser fires `change` after `input`.
- `request_submit()` on a form no script intercepts uses Servo's own form submission and
  navigation, and waits for the document it lands on.
- `click()` sends trusted pointer and mouse events and runs the browser's own activation
  (checkbox, `<label>`, link, submit button). `type()` types key by key with trusted keyboard
  events and keeps the focus.

### Changed

- Pages get real layout, and form-associated custom elements work again.
- The `JavaScriptError` a `Page` or `Element` method other than `eval()` raises has `stack` set
  to `None`, and "Element not found (handle …)" names the element by an opaque id, no longer a
  number.
- `fill()` on an `<input>` or `<textarea>` inside a `<fieldset disabled>` fails with "Element is
  not editable".
- On Linux, mini needs the system's `libEGL.so.1` (`apt-get install libegl1 libegl-mesa0`);
  without it every call fails saying which packages to install.

### Added

- `Browser.new_context()` opens a `Context`, like Playwright's `BrowserContext`: the pages its
  `new_page()` opens share cookies, web storage and HTTP cache, and no other context sees them.
  A page from `Browser.new_page()` stays alone in a context of its own. On an `AsyncBrowser` it
  is a coroutine that gives an `AsyncContext`. `storage` events and `BroadcastChannel` messages
  stay in their context too. IndexedDB is unavailable.
- `XMLHttpRequest` works, and `<script type="module">` runs as a real module.
- `Element.select_option()` picks the options of a `<select>` by value or label, as Playwright's
  does, and dispatches `input` and `change`.
- `MINI_HEADED=1` shows each page in a window, and `MINI_SLOWMO_MS=<n>` pauses after each page
  action, to watch a test run. A page in a window keeps a browser's input timing, while a
  headless one handles input at once instead of at its next rendering opportunity.
- A settle waits for the end of the short finite CSS animations and transitions on the page, and
  a headless page dispatches their end events on time without the test touching it.
- A virtual clock in the settle: a page left with only short timers or finite CSS animations
  pending (a debounce, an htmx `delay:`, a fade) has its clock advanced to them and fires them in
  order, instead of each action waiting them out. The engine's own `Date`, `performance.now()`,
  frame and event times, timers, CSS animations and `document.timeline` follow it, in the frames
  on the page's script thread too, as does `AbortSignal.timeout()`, and `Date` in workers; `Date`
  never steps back across a navigation. A worker's timers and the engine's own, such as an XHR
  timeout, keep real time.
  `Browser(virtual_clock=False)` turns it off, and a page in a window keeps real time.
- `navigator.clipboard.writeText()` and `readText()` work on a secure origin such as
  `http://localhost`. Each page has a clipboard of its own, in memory, for every copy and paste
  on it, keyboard and `execCommand` ones included; the system's is never touched.
- The engine's own logs stay off stderr unless `MINI_LOG` asks for them, in `RUST_LOG`'s
  syntax (e.g. `MINI_LOG=warn`); `RUST_LOG` no longer does. A process that installed a logger
  of its own keeps it, and Servo's logs go to it.
- The wheel carries `THIRD_PARTY_NOTICE.md` with the licence texts of the non-MPL crates it
  links, and `MPL_NOTICE.md` lists the Servo crates with a link to their exact source.

### Known regressions

Where mini on Servo still differs from Chrome is listed in
[Known regressions](docs/known-regressions.md): input event order and trust, `type()` and
`fill()` against Playwright's, iframes, and the web-platform-tests Servo still fails.

Only visual, for information: Servo lacks container queries, most `-webkit-*` properties,
`@starting-style`, `appearance`, `mask`, `subgrid` and SVG `<image>`.

## [0.3.1]

### Added

- Wheels for Linux aarch64 (e.g. Docker on Apple Silicon).

### Fixed

- `form.elements.<name>` resolves controls by name again.

### Removed

- The form-associated custom elements polyfill (`ElementInternals.setFormValue()`, `.form`, and
  those elements in `form.elements` and `FormData`), until jsdom implements it
  ([jsdom#3831](https://github.com/jsdom/jsdom/issues/3831)).

## [0.3.0]

### Added

- `Browser`: shares a transport and mounts across Pages and keeps one blank runtime booted in the
  background, so a new `Page` skips the startup cost. `preboot=False` turns that off to save
  memory.
- `document.adoptedStyleSheets`, pseudo-element styles through `getComputedStyle(el, "::before")`,
  and `element.style.zoom`.
- The wheel carries `MPL_NOTICE.md` for the MPL-2.0 crates it links (stylo, selectors,
  cssparser, ...).
- mini now runs against the web-platform-tests from jsdom's checkout: a default set, an extended
  set and a CSS and CSSOM set (23,335 of 26,717 subtests pass), each failing on any regression
  from its recorded baseline (`just test-wpt`, `test-wpt-extended`, `test-wpt-css`).

### Changed

- Python 3.15 is now required: 3.14 is no longer supported, and wheels are built only for 3.15.
- `httpx2` is now accepted at any 2.x (`>=2.0,<3`), not only `~=2.6.0`.
- `Page` and `AsyncPage` now take a `Browser` (`Page(browser)`) instead of `httpx_transport` and
  `mounts`, which move to `Browser(...)`.
- Every `goto()` after a page's first takes a prebooted runtime from its `Browser` instead of
  booting one, carrying cookies and history over. Elements found before it stop working.
- V8 now starts with `--no-opt --no-regexp-tier-up --min-semi-space-size=16
  --initial-old-space-size=128`, which cuts CPU ~15% and wall ~6% on a real e2e suite.
  `MINICLIENT_V8_FLAGS` replaces them; set it to an empty string for stock V8.
- `miniclient.page` is now `miniclient.browser`; update imports (`from miniclient.browser import
  Page`). No alias is left behind.
- A page's first `goto()` reuses its blank realm instead of booting a second isolate, and leaves
  `history.length` at 1.
- The native `Page` no longer takes a `url`: every page boots blank at `http://localhost/`.
- The startup snapshot also warms stylesheet parsing, selectors and computed style, cutting the
  cold first `getComputedStyle`/`cssRules` read in every new `Page`.
- `querySelector(All)`, `matches` and `closest` parse selectors as stylesheets do, so names the
  style engine does not know now throw `SyntaxError`: `:blank`, `:buffering`, `:current`,
  `:future`, `:has-slotted`, `:heading`, `:muted`, `:past`, `:paused`, `:picture-in-picture`,
  `:playing`, `:seeking`, `:stalled` and `:volume-locked`, as do undeclared namespace prefixes
  such as `svg|rect`. `:default` and `:focus-visible` now apply in stylesheets too.
- Every selector query now matches natively, validity and value pseudo-classes included. Two
  answers change to match browsers: `:valid` skips a read-only `<textarea>`, and `:in-range` skips
  an input whose `min` does not parse and that has no `max`. `:dir()` follows `dir` attributes,
  counting `auto` as `ltr`. `:-webkit-*()` functions such as `:-webkit-any()` throw
  `SyntaxError`, as in Firefox.
- `:valid`, `:invalid`, `:out-of-range`, `:placeholder-shown` and `:indeterminate` now apply in
  stylesheets too. `:in-range` rules are still dropped.
- `goto()` raises `JavaScriptError` when its request fails, as Playwright's does, instead of
  returning on an error document.
- CSS runs on stylo, Servo's style engine: the cascade, `getComputedStyle`, `element.style`,
  `CSSStyleSheet` and its rules, and `CSS.supports`. `getComputedStyle` returns computed values,
  as browsers do (`2em` reads as `32px`), where it used to echo the specified ones.
  `<link rel=stylesheet>` and `@import` sheets now apply to the cascade.
- jsdom's CSS code and dom-selector left the bundle: it shrinks from 3.16 to 2.23 MB and the
  development snapshot from 17.3 to 12.6 MB.
- A `<link rel=stylesheet>` whose `href` changes aborts its pending fetch: the older response no
  longer installs its sheet or fires `load`/`error`, and no longer holds up later resource loads.
- `<link disabled>` is not fetched. Removing `disabled` fetches it, and setting it again removes
  the sheet from `document.styleSheets` and the cascade. (`link.disabled`, the IDL property, is
  still not reflected; use the attribute.)
- A stylesheet's pending @import no longer holds up later resource loads after its link changes
  href, is emptied, removed or disabled.
- Emptying, removing or invalidating a link's href now drops its stylesheet, as in browsers.

### Fixed

- `goto()` and form submits that get redirected land on the final URL.
- A submit button's `formaction`, `formmethod` and `formenctype` now override the form's.
- Submitting a `<form method="dialog">` closes its dialog instead of navigating.
- `WSGITransport` now calls the response body's `close()`.
- `clearImmediate()` cancels a pending `setImmediate()` callback.
- A `fetch` aborted before its request starts is never sent.
- A malformed response from the Python fetch backend fails the request instead of losing its
  headers.
- A resource mount matches whole path segments, and a nested mount wins over its parent.
- An unhandled `AbortError` that failed the page's eval when a subresource request was aborted
  before its response headers arrived.

## [0.2.5]

### Removed

- `Runtime.register_function()`, the JS-callback-into-Python mechanism it was built on
  (`op_call_python`), and the `_miniclient.pyi` stub for it. Its only caller was the old
  `HttpxFetchMock`, now replaced by a Rust-native fetch mock.

### Changed

- happy-dom now comes from our new fork (<https://github.com/marciomazza/happy-dom/tree/join>),
  based on happy-dom 20.14.0. Most fixes and improvements previously applied as monkeypatches
  were moved there.

### Performance

Cumulative ~44% fewer V8-isolate ticks than 0.2.4, from the changes below.

- The generic method-wrapping trampoline (variadic receiver + `...args` spread) that
  patched happy-dom methods is gone — it was the single largest JS hotspot. Fixes now live
  in the fork, and the few remaining mini-specific wrappers are fixed-arity.
- `dispatchEvent`'s `globalThis.event` mirror was the next-largest hotspot — the per-dispatch
  wrapper re-entered itself once per propagation phase. `globalThis.event` is now a plain
  get/set accessor onto the value the happy-dom fork keeps set during dispatch.
- Parsed CSS stylesheets are cached by text across navigations, instead of being re-parsed
  for every fresh `Window`.
- On navigation, `globalThis` keys are overwritten in place instead of deleted and
  redefined, which had forced V8 into dictionary mode.
- `fetch()` response bodies now reach JS as an `ArrayBuffer` instead of being unpacked into a
  JavaScript `Array`. The bytes are moved in directly, so a full per-byte copy is dropped on
  every page load and htmx swap.

## [0.2.4]

### Changed

- Web platform APIs now come from `deno_web` (WHATWG implementations) instead of
  hand-rolled or vendored polyfills: `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`,
  `atob`/`btoa`, `performance` (real monotonic clock, working marks/measures/observers) and
  `ReadableStream`/`WritableStream`/`TransformStream`. Better spec conformance — `URL` now
  propagates `searchParams` mutations back to `href` and serialises spaces as `+`.
- happy-dom updated to 20.13.0.
- The wheel now ships only the vendored licences, not the vendored source (the bundle and
  the snapshot already inline it).

### Removed

- The custom V8 snapshot API: `Runtime.default_snapshot()`, the `v8_snapshot=` parameter on
  `Page`/`AsyncPage`/`open_runtime()`, and `snapshot=` on `Runtime.new`. The default
  snapshot is now fixed; editing a bundled JS file requires a maturin rebuild.

### Fixed

- `crypto.getRandomValues()` and `crypto.randomUUID()` were backed by `Math.random()` — not
  cryptographically random. They now use OS CSPRNG native ops (`getrandom`, uuid v4).

### Performance

- htmx / hx-live `hx-on` scan: the per-`process()` XPath walk over every element and
  attribute name is replaced by a DOM-layer attribute-name index (~1.2s / ~10% of a sample suite).
- happy-dom's parsed-selector cache is now process-wide instead of discarded on every
  navigation, so `goto()` / form submit / `hx-boost` no longer re-parse every selector and
  CSS rule.
- The `innerHTML` post-parse fixup (`<option selected>` and radio-group bugs) is skipped
  unless the fragment actually contains those elements.

### Added

- `MINICLIENT_V8_FLAGS` env var to pass flags to V8 for opt-in profiling.
- `HAPPYDOM_BUNDLE_SOURCEMAP` env var for sourcemap-enabled bundle builds.

## [0.2.3]

### Fixed

- Constructing a `Runtime` from an installed wheel panicked (`failed to read
.../python/miniclient/js/bootstrap.js: No such file or directory`): the crate read
  `bootstrap.js` at runtime from the build machine's `CARGO_MANIFEST_DIR`. It is now embedded
  at compile time.

## [0.2.2]

### Fixed

- `Set-Cookie` on an intermediate redirect hop (e.g. a login/session rotation answering
  `302` + `Set-Cookie`) never reached happy-dom's cookie jar: only the final response's
  headers were forwarded, so every later request in the page went out with the stale cookie.
  Each hop's `Set-Cookie` is now replayed ahead of the final headers.

## [0.2.1]

### Fixed

- `goto()` hung for 30s on any page linking an external `<script type="module">` or
  `<script defer src>`: `__zzz_finish_load()` waited on the script's `load` event, which now
  fires _during_ navigation, before the listener is attached. It drains the scripts' in-flight
  tasks via `window.happyDOM.waitUntilComplete()` instead.
- The default V8 snapshot is now built at compile time and embedded in the extension, instead
  of being assembled on first use. An installed wheel previously called `create_snapshot` at
  runtime, which made `deno_core` read `deno_web`'s ESM sources from the build machine's Cargo
  registry (`/root/.cargo/...`) and panic with `PermissionDenied`. Building from a checkout
  still assembles the snapshot live so local JS edits are picked up.

### Changed

- `miniclient.runtime.production_snapshot()` renamed to `default_snapshot()`.

## [0.2.0]

### Changed

- The JavaScript runtime is now a Rust extension compiled into the wheel, built directly on
  `deno_core` — the external `jsrun` dependency is gone. Timers (`setTimeout`/`setInterval`/…)
  are reimplemented on tokio, filesystem reads are native Rust ops instead of Python callbacks
  (`fetch` still goes through Python), and the console is deno_web's circular-safe inspector.
  The V8 snapshot is now built and cached by us, with a DOM warmup pass (mutation + event
  dispatch pre-exercised).
- The package now lives in `python/miniclient/` and is built with **maturin** instead of
  hatchling. Linux wheels build on `manylinux_2_28`; CI and release pin Node 24.
- happy-dom pinned to 20.11.8.
- `Page.eval()`/`eval_async()` now run in their own strict-mode scope with `this` bound to
  `globalThis`, so `var`/function declarations no longer leak between evals. The result is
  still the completion value of the last statement.

### Added

- `AsyncPage.eval()`/`eval_async()` and `Element.eval()`/`AsyncElement.eval_async()` are now
  public, instead of reaching through `.runtime` or the private `Element._eval`. `Element.eval`
  binds `this` to the element.
- `Runtime.eval()`/`eval_async()` with a strict JSON-only value contract, raising
  `JavaScriptError` on JS-side errors.
- `Runtime.register_function()` to expose a Python callable to JS, with name and callable
  safety checks (rejects `__proto__`, async callables, async generators, …).

### Fixed

- Response headers were silently dropped on every `fetch()`.
- Reentrant `eval`/`eval_async` could deadlock the isolate command loop.
- Pending self-init timers were not flushed after page load/navigation.
- Worked around a `deno_core` pkey/threading segfault
  ([denoland/deno_core#952](https://github.com/denoland/deno_core/issues/952)): V8 Memory
  Protection Keys are disabled process-wide, and a lifecycle mutex serializes isolate
  construction and teardown so they never overlap.
- Worked around a snapshot-corruption crash from combining `Deno.core.loadExtScript()` with
  deno_core's warmup pass, by running warmup in a single pass.
- happy-dom: `hidden` is now reflected as an enumerated attribute; `insertAdjacentHTML` gets a
  proper parsing context.

## [0.1.3]

### Changed

- The happy-dom bundle baked into the V8 snapshot is now minified (2.2MB -> 0.9MB),
  shrinking both snapshot build time and the resulting snapshot size.

### Fixed

- `Element._eval()` dropped every statement after the first in a `;`-separated
  expression (its `return` wrapper exited early). Now runs via indirect `eval()`,
  returning the last statement's value like a normal script.
- Cookies were dropped on the auto-followed leg of a redirect (e.g. POST -> 302 -> GET).
  `fetch`/`fetch_sync` now reseed httpx's cookie jar from happy-dom's before every
  request, so redirect hops carry the right cookies too.
- `fetch()` ignored `AbortSignal`/`init.signal` entirely, so aborting a request (e.g.
  htmx's `htmx:abort`) never touched the underlying call: the response still arrived and
  got processed as if nothing happened. `fetch()` and the `node:http` `ClientRequest`
  polyfill now cancel the in-flight httpx call on abort/`destroy()`.

## [0.1.2]

### Added

- `Element`/`AsyncElement.type(value)`: sets an input/textarea's value and dispatches a real
  `input` event, unlike `fill()` which only dispatches `change` — needed to drive
  `hx-trigger="input"`-based UI.

### Fixed

- `click()`/`trigger()` events weren't `cancelable`, so a page's own `preventDefault()` (e.g.
  htmx) couldn't stop happy-dom's native default action from also firing and replacing the window.

## [0.1.1]

### Fixed

- Fixed bundle staleness check (for dev) breaking the wheel.
- Fixed an intermittent segfault under heavy `Runtime()` construction/close churn
  (e.g. the htmx test suite), caused by a race in jsrun's isolate teardown.
  Our solution is a workaround and the real fix belongs upstream in jsrun.

## [0.1.0]

### Added

- `Page`/`AsyncPage.url` property for `location.href`.

### Changed

- Renamed `Browser`/`AsyncBrowser` to `Page`/`AsyncPage` (module `miniclient.browser` is now
  `miniclient.page`), matching happy-dom's and playwright vocabulary.
- POST form submissions with no explicit `enctype` are now sent as
  `application/x-www-form-urlencoded`, matching real browsers, instead of always as
  `multipart/form-data`.
- `goto()`/`load()` now drive real happy-dom navigation instead of simulating it via
  `document.write()`. Consequence: htmx (and any other page script) is now page-scoped like a
  real browser, not persistent across navigations — this fixes event listeners and
  `hx-trigger="every ...s"` polling timers accumulating across repeated `goto()`/`load()` calls
  within a test.
- `Page` now runs on a same-thread event loop instead of a dedicated background thread:
  `eval()` \~7x faster, `find()` \~4x faster, `click()` \~15-20% faster.
- `click()`/`trigger()`/`fill()`/`requestSubmit()` now wait for the page to settle (any pending
  timers/fetches) instead of specifically waiting for htmx to settle, so they behave the same on
  htmx pages, other-framework pages, and plain pages.
- Upgraded happy-dom to 20.11.1.
- Performance: happy-dom is now baked into the V8 snapshot instead of imported per `Runtime`,
  dropping `open_runtime()` from \~110ms to \~16-18ms.

### Fixed

- `AsyncPage.load()` now waits for a synthesized `DOMContentLoaded` event (happy-dom never fires
  one on its own), so app code gated behind that event now runs on initial load.
- `AsyncPage.__enter__` now fails fast if used before the page is built.
- Fixed `Element.find()`/`find_all()`/`.parent` being statically typed as returning `AsyncElement`
  even for sync `Element` instances.
- Fixed `attachInternals` errors being silently swallowed instead of propagating.
- Fixed module scripts (`<script type="module" src>`) never executing.
- Polyfilled `globalThis.crypto`, fixing app code that calls `crypto.getRandomValues()` during
  module evaluation (e.g. TinyMCE).
- Fixed several happy-dom bugs affecting DOM/htmx behavior: `Event.timeStamp` reading a
  user-mocked `performance.now`, form `reset()` ignoring `<select multiple>`, `location.hash`
  clobbering `history.state`, missing `Document.parseHTMLUnsafe`, a colon-attribute/plain-name
  sibling corruption bug, missing `:required`/`:invalid`/`:valid` pseudo-classes and `:disabled`
  fieldset propagation, form/select proxy identity loss when moved in the DOM, form-associated
  custom elements missing from `HTMLFormElement.elements`, and a `MutationObserver` GC bug
  affecting libraries like Alpine.js.
- Fixed `ReadableStream` backpressure and streaming-decode bugs affecting SSE and multipart
  streaming response bodies.
- Fixed `AsyncPage.aclose()` skipping `close()` for pages built without an injected `runtime=`
  (e.g. via `mounts=`), which silently bypassed any `close()` override/instrumentation and left
  `close()` alone unable to tear down the pooled httpx client for such pages.

## [0.0.10]

- Added `Element`/`AsyncElement.parent` property.
- Fixed the `:checked` pseudo-class to also match a selected `<option>`, not just
  checked `<input>` elements, per spec.
- `Element`/`AsyncElement.fill()` now dispatches a `change` event and waits for htmx to
  settle, matching `click()`/`trigger()`. Previously it only set `.value` directly, so
  htmx's default `change` trigger (and any `hx-trigger` listening for it) never fired.
- Fixed `HTMLSelectElement.value` not invalidating happy-dom's `:checked` query cache,
  causing stale results for `:checked` selectors evaluated before a selection change.

## [0.0.9]

- Fixed a regression crash during script evaluation caused by missing
  Symbol-keyed `Window`/`BrowserWindow` prototype methods on `globalThis`

## [0.0.8]

- `Browser`/`AsyncBrowser` `find()`/`find_all()` now accept an optional `text` argument to filter
  matches by contained text (a substring match against `textContent`).
- `Element`/`AsyncElement` now expose `find()` and `find_all()`, scoped to the
  element instead of the whole document.
- The bootstrap global wiring now follows the `@happy-dom/global-registrator`
  pattern, making `window === globalThis` and improving compatibility with
  browser globals and `fetch` mocks.

## [0.0.7]

- `Browser`/`AsyncBrowser` DOM actions that trigger an htmx request (`click`, `submit`, ...) now
  wait for scripts and resources loaded during the swap to finish, not just the request itself.
- `Browser`/`AsyncBrowser` now reuse a single `httpx.AsyncClient` for every request (async and
  sync fetch alike) for the life of the browser, instead of opening a new client per call. Fixes
  an `AttributeError` from sync fetch when a custom async-only `httpx_transport` (like
  `WSGITransport`) is used, and unifies cookies/connection pooling/redirects across sync and
  async requests.

## [0.0.6]

- `Browser/AsyncBrowser.goto()` now follows redirects.
- Removed the `url` parameter from `Browser`/`AsyncBrowser` constructors; use `goto()` to navigate.

## [0.0.5]

- Cookies are now sent/stored through `fetch()`, using happy-dom's own cookie jar
  (so `HttpOnly` session cookies, e.g. Django's `sessionid`, work correctly).
- `Element.html`, `.innerHTML` and `.text` are now properties instead of methods.

## [0.0.4]

Initial release.

- A minimal python http client for testing that runs JavaScript
  inside a V8 Isolate with happy-dom, especially tested for `htmx`.
- DOM interaction (load, query, click, submit, dispatch events) via JS evaluated
  in the runtime.
- happy-dom patched/polyfilled to fix divergences from real browser behavior.
