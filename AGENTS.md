# IMPORTANT - strictly follow this

## Agent skills

### Coding standards

Commit messages and code in English; comment rules; naming
and quoting conventions for JS eval strings. See [docs/coding-standards.md](docs/coding-standards.md).
Prefer to write tests in rust as much as possible. Write python tests only for what touches the python layer.
Run Rust tests with `cargo nextest run`, including targeted test runs.

### Domain docs

Single-context: `CONTEXT.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## vendor/htmx

Vendored upstream code, untracked. Treat as read-only:

- Never edit it to fix bugs or add features — changes are lost on vendor update.
- Debugging edits (logs, instrumentation) are OK but must be reverted before finishing.
- Found a real bug in it? Report it, don't patch it.

# Architecture

This project is an integration-testing tool that embeds a browser engine, Servo. htmx (vendored)
is one of the workloads validated on it.

## Design principle: mini is a shared test dependency

mini is a library other projects' test suites run against — htmx's vendored suite is one
consumer, not the spec. An engine gap here silently changes behavior for every downstream
app too. Prefer spec-correct behavior over the minimum needed to turn mini's own suite green.

## Runtime stack

- **Servo** is the browser engine: DOM, style, layout and JS (SpiderMonkey).
  `servo/` is a flat checkout of `servo.rev` carrying mini's patches; read
  [docs/development.md#servo-checkout](docs/development.md#servo-checkout) before touching it,
  committing to it or pushing. One process-wide Servo runs on a thread of its own
  (`src/runtime.rs`), and each `Page` in `src/browser.rs` is one `WebView`.
- A `Context` in `src/browser.rs` is one set of Servo data threads: the pages it opens share
  cookies, storage and HTTP cache, and no other context sees them. A page opened by the
  `Browser` is alone in its context. A context stays open until closed, or until its `Context`
  and its pages are gone.
- `src/mini.js` is injected into every page as a user script, with what `eval()` runs through
  and the fetch and XHR wrappers settle counts. It reaches the engine through natives Servo
  defines for it (`servo/components/script/event_loop/mini_handlers.rs`), which read the page's
  timers and CSS animations and advance its virtual clock. The wake of a wait on the page, the
  Rust functions registered on it and the clock itself are mini's, reached through `MINI_HOOKS`
  and `MINI_CLOCK` (`servo/components/shared/embedder/mini.rs`) on the script thread of the
  page or of one of its workers.
- **Network**: each `WebView`'s `Delegate` (`src/runtime.rs`) answers every load, in order: the
  blank boot page, the `mounts`, then the fetch backend at Servo's
  HTTP layer, so Servo still applies redirects, CORS, cookies and Referer. Servo never opens a
  socket: without a backend the request fails. The Python fetch backend is `httpx`.
- **htmx** runs in the page like any other script.
- The Python `Page` class in `python/miniclient/browser.py` wraps `AsyncPage`, which is the
  pyo3 `Page` class (imported there as `NativePage` to avoid colliding with the facade's own
  name) — one window/document/frame, no tabs, mirroring what Playwright's own
  `Browser.newPage()` returns.
- The Python `Context` class wraps `AsyncContext`, the pyo3 `Context` class, the same way.

More details about htmx:
@vendor/htmx/src/skills/htmx-guidance.md

## DOM interaction

Page and element methods live in the Rust core, `src/browser.rs`; the Python classes only
forward to them. There is no direct API to DOM or htmx objects — they live inside the page's
JS realm. An `Element` names its node by the WebDriver id Servo gives it. Only `eval()` sends
JavaScript to the page; a method reaches it in one of three ways:

- A script command, run in Rust on the page's script thread, sent with
  `runtime::Handle::send_url`, `send_find`, `send_property` or `send_attribute`: `url`, `find`,
  `find_all` and the reads `text`, `html`, `inner_html`, `tag_name`, `parent` and `attr`. It
  is one of Servo's WebDriver commands where that means the same, else a `MiniScriptCommand`,
  which mini's Servo patch adds in `servo/components/shared/embedder/mini.rs`.
- An action, sent with `send_act`. `click`, `fill` and `type` deliver trusted user input
  through Servo's embedder input API, and `MiniScriptCommand`s do what surrounds the events:
  the point of the click, the checks, focus and selection of `fill` and `type`, the blur that
  ends a `fill`. A headless page handles each event at once, a headed one at its next rendering
  opportunity, as a browser does. `select_option`, `trigger` and `request_submit` are one
  `MiniScriptCommand` each. One that reads layout first restyles the document, as Servo does
  not invalidate `:has()`.
- JavaScript sent with `runtime::Handle::send_eval(source, Wait)`: the public `eval()` of a
  page or an element, with `Wait::Promise`.

The runtime itself sends one more script: the probe of `__mini.busy`, with which every method
that changes the page waits for it to settle. A test in `src/browser.rs` fails when a method
sends any other.

For naming and quoting conventions in these JS eval strings, see
[docs/coding-standards.md](docs/coding-standards.md).

# Build and release

See [docs/release.md](docs/release.md) — read it before building, bumping the version,
tagging, or releasing.

- The wheel ships no vendored source. Servo and the other MPL-2.0 crates it links are listed,
  with where to get their source, in `python/miniclient/MPL_NOTICE.md`; the other crates'
  licence texts are in `THIRD_PARTY_NOTICE.md` (`just notice` regenerates both). A new dep
  must be MIT/BSD/ISC/Apache, or MPL-2.0 listed in `MPL_NOTICE.md` with its source; a strong
  copyleft licence (GPL/LGPL/EPL) would require shipping the source, and the notice test fails
  on a crate with no other option.
