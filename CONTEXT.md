# mini

A library that embeds the Servo browser engine in-process, headless by default, specifically
adapted for integration testing. htmx is one workload validated on it, not a project dependency.

## Language

**Page**:
The user-facing handle to one browser window/document/frame — no tabs, mirrors
Playwright's `Browser.newPage()`. Underneath, one Servo `WebView`.
Always belongs to one `Context`, which it keeps open: the `Context` that opened it, or one of
its own when the `Browser` opened it.

**Context**:
The owner of the cookies, web storage and HTTP cache that the `Page`s it opens share, as the
tabs of one browser do, and that no other `Context` sees. Mirrors Playwright's `BrowserContext`.
Created by a `Browser`, and open until closed or until it and its `Page`s are gone. Underneath,
one set of Servo data threads.
_Avoid_: session, profile, browsing context (in Servo and the HTML spec that is one frame).

**Browser**:
The owner of the transport and resource mounts every `Page` uses, and the one that creates
`Context`s and opens a `Page` in a `Context` of its own. It keeps a blank `WebView` booted ahead
of time, with data threads of its own, for the next such `Page` or the first `Page` of the next
`Context`. Not a window itself: it never navigates or evaluates. Closing it closes every `Page`
and `Context` it opened.

**Element**:
A reference to a single DOM node of the `Page` that produced it. Form methods such as
`request_submit()` live on it too, and raise on the wrong kind of node.
_Avoid_: node, handle (a handle is the internal id an `Element` carries, not the object
itself), FormElement (there is no such type).

**eval**:
Runs arbitrary JavaScript in the page and returns its result, automatically awaiting a
returned Promise. The caller never chooses between a sync and an async variant of eval.

**settle**:
The point where the page has no load pending, no fetch or XHR in flight (body read included)
and no timer of up to 1 s pending, and the tasks the action already queued have run. Longer
timers and intervals count as background work and are not waited for. Ergonomic methods that
interact with the page wait for settle, not just for their own promise, since a handler can
fire further work (e.g. a fetch) that outlives its own promise chain.
