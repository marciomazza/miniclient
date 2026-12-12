---
status: accepted
---

# One set of Servo data threads per context

A process has one Servo, whose resource and storage threads kept the cookies, HTTP cache and
web storage of every `WebView`. To start clean, a new page emptied that state for the whole
process, the pages still open included, so two users could not be signed in at once in one
test. Servo already chooses, for each script thread, the data threads it talks to: its private
browsing works that way, and `document.cookie`, iframes, workers and document loads all go
through them.

Decided to give each context data threads of its own: a resource thread and a group of storage
threads, started by the embedder with the factories Servo already has and handed to the
constellation with each `WebView`, whose script threads get them in place of the process-wide
ones. `Browser.new_context()` opens a context and a page from `Browser.new_page()` is alone in
one, as in Playwright. That one mechanism keeps apart cookies (`HttpOnly` ones and those of
iframes included), web storage and the HTTP cache, without touching how Servo's `net` and
`script` handle them.

The alternatives discarded:

- A partition key in the process-wide threads. The cookie and storage messages do not say which
  `WebView` sent them, so the key would go into the messages, their senders in `script` and their
  handlers in `net` and `storage`: many files that upstream changes often.
- One HTTP state per context inside the one resource thread. It saves a thread per context, but
  that thread builds its set of receivers once, so a new context means patching the main loop of
  `net`, and starting the threads of a context takes under a millisecond.
- A cookie jar per page in the embedder, with `document.cookie` served by a user script. It
  needs no patch, but covers cookies only, with gaps in iframes, and no storage.
- A synthetic origin per context. The page would see a host that is not its own.
- A process per context. It needs nothing new, but cannot put two users in one test.

The trade-offs accepted with it:

- The patch changes the constellation and the embedding API of Servo, and has to be merged
  again on every Servo update. It also changes the fetch thread in `shared/net/lib.rs`, which
  serves every resource thread and must outlive one that exits, and `storage` exports the
  factory of an in-memory group of storage threads.
- A context costs five threads and a temporary directory while it lives. They can only go after
  the last script thread of the context has ended: a script thread runs a little longer than its
  `WebView` and panics on a closed channel.
- What Servo routes by origin alone needs a check of its own in the constellation, which
  tells the data threads of the `WebView`s apart: `storage` events, `BroadcastChannel` and
  `SharedWorker`. Service workers and Servo's multiprocess mode, both off in mini, would
  not use the data threads of the context.
- IndexedDB would be kept apart the same way, but stays off until a test shows it.
