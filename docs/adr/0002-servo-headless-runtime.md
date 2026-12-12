---
status: accepted
---

# Servo headless as mini's runtime

mini simulated the browser with jsdom running inside deno_core/V8, plus polyfills for the Node
modules jsdom needs. Every gap in that JS DOM silently changed behaviour for every downstream
suite, and the DOM's semantics lived in JS, out of reach of native code. Servo headless runs
the same public `Browser`/`Page`/`Element`/`AsyncPage` API on a spec-following DOM, CSS and
fetch implemented in Rust, faster in the proof of concept.

Decided to replace the runtime with Servo headless, built with layout, in a new major version.
The trade-offs accepted with it:

- Only one Servo instance can exist per process, so every `Page` shares cookies, storage and
  the HTTP cache, as tabs of one browser do. Isolating that state between pages is left for
  later. [ADR 0003](0003-servo-data-threads-per-context.md) has since done it, per context.
- Requests are handed to the fetch backend at the point where Servo would call its HTTP
  client, after its own CORS, redirect, header and cookie handling. No sockets are involved,
  and mini stops reimplementing fetch.
- Servo forbids AI-generated contributions, so mini's patches are not sent upstream: they live
  in this repository, on a flat checkout of a pinned Servo commit, and moving that pin is an
  ongoing cost.
- Known gaps ship as [documented regressions](../known-regressions.md) rather than polyfills.
