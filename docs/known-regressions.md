# Known regressions

Where mini on Servo still behaves differently from Chrome driven by Playwright. The hypothesis
crosscheck (`pytest -m "cross or hypo" tests/crosscheck`, see [Development](development.md#testing))
compares the DOM and the htmx requests of both after each `click`, `fill`, `type`,
`select_option` and dispatched event; it passes on Servo. The entries below are what it does not
see, each with its cause.

## Install

- **On Linux, mini needs the system's EGL library**, `libEGL.so.1`, which the previous engine did
  not: without it every call fails naming the packages to install, `libegl1` and
  `libegl-mesa0` on Debian and Ubuntu. Cause: Servo renders through EGL and loads it at run
  time.

## Input events

- **Pointer boundary events come in another order.** Moving onto an element, Servo fires
  `pointerover`, `mouseover`, `pointerenter`, `mouseenter`; Chrome fires `pointerover` and
  `pointerenter` before `mouseover` and `mouseenter`. Cause: Servo dispatches each pointer event
  with its compatibility mouse event right after it. Pages that depend on the interleaving see a
  different order.
- **`select_option()` dispatches untrusted `input` and `change`**, as Playwright does, while a
  user's pick in Chrome fires trusted ones. Cause: Servo's trusted path is the select popup the
  embedder has to open and answer, and a `multiple` list box has no popup.
- **Two `click()` calls in a row on the same spot can make a double click.** The second one gets
  `detail` 2 and a `dblclick` when it lands within Servo's double-click timeout; Playwright always
  sends a click count of 1. Cause: Servo counts clicks from the timing of the input it receives.
- **`click()` reaches elements with no box**, such as `display: none`, which Playwright refuses.
  Cause: mini sends the events to the element itself, without a hit test.
- **`click()` misses elements inside an `<iframe>`.** Cause: the target is looked up only in the
  top-level document.

## Text input

- **`type()` sends key presses, not text.** Characters in U+E000 to U+F8FF become special keys and
  characters with no key go in as an IME composition; Playwright inserts the text. Cause: the
  keys come from WebDriver's key mapping.
- **`fill()` does not cover `contenteditable` or follow a `<label>` to its control**, as
  Playwright's does, and it ends with a blur, which Playwright's does not.

## Engine

- **Some web-platform-tests Servo fails pass in Chrome**: fetch and CORS edge cases, URL parsing
  through `<a>` and events forwarded from `<body>`. Cause: gaps in Servo itself, not in mini.
- **`querySelector(All)`, `matches` and `closest` throw `SyntaxError` on `:dir()`**, which
  Chrome matches against the `dir` attributes; in a stylesheet the rule is dropped. Cause:
  Servo's style engine does not parse `:dir()` yet.
- **Settle does not wait for an iframe's requests or timers**, and `find()` does not look
  inside iframes. Cause: mini asks only the top-level document.
