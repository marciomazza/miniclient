# IMPORTANT - strictly follow this

## Agent skills

### Coding standards

Commit messages and code in English; comment rules; naming
and quoting conventions for JS eval strings. See [docs/coding-standards.md](docs/coding-standards.md).
Prefer to write tests in rust as much as possible. Write python tests only for what touches the python layer.
Run Rust tests with `cargo nextest run`, including targeted test runs.

### Domain docs

Single-context: `CONTEXT.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## graphify

This project may have a local knowledge graph at graphify-out/ (god nodes, community structure, cross-file relationships).

Rules:

- ALWAYS: IF graphify-out/GRAPH_REPORT.md exists, read it before searching raw files or answering codebase questions — it's the primary map of the codebase.
- IF graphify-out/wiki/index.md exists, navigate it instead of reading raw files
- For cross-module "how does X relate to Y" questions, prefer `graphify query "<question>"`, `graphify path "<A>" "<B>"`, or `graphify explain "<concept>"` over grep — these traverse the graph's EXTRACTED + INFERRED edges instead of scanning files
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
- If `graphify-out-deps/graph.json` exists (not guaranteed in every checkout), it's a separate graph of external vendored deps.
  For questions about their internals, add `--graph graphify-out-deps/graph.json` to `query`/`explain`/`path`. Report: `graphify-out-deps/GRAPH_REPORT.md`.

## vendor/htmx

Vendored upstream code, untracked. Treat as read-only:

- Never edit it to fix bugs or add features — changes are lost on vendor update.
- Debugging edits (logs, instrumentation) are OK but must be reverted before finishing.
- Found a real bug in it? Report it, don't patch it.

# Architecture

This project is an integration-testing tool that simulates a browser environment with
JavaScript. htmx (vendored) is one of the workloads validated inside that simulated
environment.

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
- `src/mini.js` is injected into every page as a user script, with the helpers the evals use.
- **htmx** runs in the page like any other script. Every request the page makes reaches the
  fetch backend at Servo's network layer, so Servo still applies redirects, CORS, cookies and
  Referer. The Python fetch backend is `httpx`.
- The Python `Page` class in `python/miniclient/browser.py` wraps a `Page` pyo3 class (imported there as `RuntimePage` to avoid colliding with the facade's own name) — one window/document/frame, no tabs, mirroring what Playwright's own `Browser.newPage()` returns.

More details about htmx:
@vendor/htmx/src/skills/htmx-guidance.md

## DOM interaction

All DOM interaction (click, submit, dispatchEvent, query selectors, etc.) is done by evaluating
JavaScript inside the runtime via `runtime.eval()` / `runtime.eval_async()`. There is no direct
Python API to DOM or htmx objects — they live inside the page's JS realm.

When adding DOM interaction methods, implement them in Python using `runtime.eval()` /
`runtime.eval_async()` to execute JS against the page's `document`.

For naming and quoting conventions in these JS eval strings, see
[docs/coding-standards.md](docs/coding-standards.md).

# Build and release

See [docs/release.md](docs/release.md) — read it before building, bumping the version,
tagging, or releasing.

- The wheel ships no vendored source. Servo and the other MPL-2.0 crates it links are listed,
  with where to get their source, in `python/miniclient/MPL_NOTICE.md`; the other crates'
  licence texts are in `THIRD_PARTY_NOTICE.md` (`just notice` regenerates both). When adding a
  vendored dep, confirm its licence is MIT/BSD/ISC/Apache — a copyleft licence (GPL/LGPL/EPL)
  would require shipping the source; the notice test fails on a crate with no other option.
