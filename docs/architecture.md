---
icon: lucide/layers
---

# Architecture

## Comparison to other tools

Browser automation tools — [Playwright](https://playwright.dev/),
[Selenium](https://www.selenium.dev/), [Puppeteer](https://pptr.dev/) — drive a real browser
(Chromium, Firefox, WebKit) over a devtools/wire protocol: real rendering, real JS engine, maximum
fidelity, but you pay for browser process startup, IPC round-trips, and often GPU/rendering work
your test might not need. This project instead embeds a browser engine, [Servo](https://servo.org),
in-process — no browser process, no protocol, nothing painted to a screen. Pages still get the real
DOM, CSS cascade, layout and JavaScript, so the common case (assert a request/DOM-swap/event loop
happened correctly) runs much faster, and behavior diverges only where Servo itself differs from
other browsers (see _Known limitations_).

## How this was made

### Test Methodology

Correctness is checked at three layers:

- **Servo's own WPT** — mini's patches to Servo run against Servo's web-platform-tests expectations
  (`just servo-wpt`).
- **htmx compat** — we test specifically for htmx's correct functioning in this environment,
  and further guarantee the correctness of the setup as a whole.
- **Crosscheck against a real browser** — stateful fuzzing exercises randomly generated pages and interactions, checking that DOM and request/response behave the same as in an actual browser.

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

**Servo's gaps are mini's gaps.** Some web features are missing or disabled in Servo.

**One Servo per process, so tests run sequentially.** Every `Page` is a `WebView` of the same
Servo, so pages share its cookie jar, `localStorage` and HTTP cache. A new `Page` empties all
three, for every page still open too. Run one test at a time per process; to run tests in
parallel, use separate processes.
