---
icon: lucide/layers
---

# Architecture

## Comparison to other tools

Browser automation tools — [Playwright](https://playwright.dev/),
[Selenium](https://www.selenium.dev/), [Puppeteer](https://pptr.dev/) — drive a real browser
(Chromium, Firefox, WebKit) over a devtools/wire protocol: maximum fidelity, but you pay for a
browser process, IPC round-trips, and a network hop to reach your app. This project instead
embeds a browser engine, [Servo](https://servo.org), in-process: no browser process, no
protocol, and it renders offscreen, with no window unless you ask for one. Pages still get the
real DOM, CSS cascade, layout and JavaScript.

Behavior diverges from other browsers where:

- Servo itself differs from them (see _Known limitations_ and
  [Known regressions](known-regressions.md));
- mini patches Servo, in `servo/`: the hook that hands each request to the fetch backend, the
  script commands its page and element methods run instead of JavaScript, the data threads that
  give each context its own cookies, storage and HTTP cache, the input a headless page handles
  at once instead of at its next rendering opportunity, and a few fixes, each with a regression
  test;
- `mini.js`, injected into every page, wraps `fetch`, `XMLHttpRequest` and the timers to know
  when the page has settled, and the page's clocks to advance them to its short timers instead
  of waiting them out;
- every request goes to the fetch backend (httpx) or a `mounts` directory, never to Servo's
  own network stack.

## How this was made

### Test Methodology

Correctness is checked at two layers of the test suite:

- **htmx compat** — we test specifically for htmx's correct functioning in this environment,
  and further guarantee the correctness of the setup as a whole.
- **Crosscheck against a real browser** — stateful fuzzing exercises randomly generated pages
  and interactions, checking that DOM and request/response behave the same as in an actual
  browser.

On top of those, a Servo patch is checked by hand against Servo's own web-platform-tests, in the
directories it can affect (`just servo-wpt`, see [Development](development.md#wpt-conformance)).
It is not part of the test suite. Neither is the crosscheck by default: it runs on demand
(`pytest -m "cross or hypo"`).

#### htmx compat

htmx's own original test suite — including its extensions — runs directly inside this runtime: one
Rust test per group of Mocha JS files, with a small explicit skip-list for timing-sensitive cases.
This anchors behavior to the upstream's own definition of correctness.

#### Hypothesis crosscheck against a real browser

We use [Hypothesis](https://hypothesis.readthedocs.io) for property based testing.

Hypothesis drives stateful fuzzing that goes further than any hand-written tests. It generates
random HTML — form controls, htmx-attributed elements, whole "rich pages" mixing both, wired to a
test app — and draws random sequences of interactions (fill, click, dispatch_event) against those
generated pages. After every step, a `CrossCheck` harness replays the same interaction against both
this project's `Page` (Servo) and a real Chromium page via Playwright, asserting identical DOM
snapshots and HTTP request/response parameters. Any divergence, however deep in a randomly generated
interaction sequence, fails the test and Hypothesis shrinks it to a minimal reproduction. This
process catches subtle DOM/protocol fidelity gaps between Servo and Chromium that no simple test
suite would think to check.

## Known limitations

**No Node.js.** Page JS gets the browser APIs only: no `require()`, no `node:*` modules, no
_package.json_ lookup. A [Vite](https://vite.dev/) production bundle, or any browser-targeted
build, runs as is.

**Servo's gaps are mini's gaps.** Some web features are missing or disabled in Servo. mini
turns on `:has()`, `IntersectionObserver` and `document.adoptedStyleSheets`, which Servo keeps
behind prefs. `hidden="until-found"` is reflected, but find-in-page never reveals it.

**One Servo per process.** Every `Page` is a `WebView` of the same Servo. The pages of a
`Context` share a cookie jar, web storage and HTTP cache, kept in Servo data threads started for
that context, and a page opened by the `Browser` is alone in its context. A context never sees
what another one stored, open at the same time or not, and `storage` events, `BroadcastChannel`
messages and a `SharedWorker` reach the pages of their context only. To run tests in parallel,
use separate processes (e.g. `pytest -n auto`).

**A context lives until it is closed or let go.** It costs five threads and a temporary directory
until then. One never closed goes on for as long as the context object or a page of it that was
not closed is still referenced, and when the last of them goes its threads get up to 5 s to exit.

**What contexts do not cover.** IndexedDB is unavailable (`indexedDB` is undefined), and so are
service workers: Servo keeps both behind prefs that mini leaves off, and a service worker would
not use the data threads of its context. Servo's multiprocess mode is not supported, as it does
not keep those threads running for a script process.
