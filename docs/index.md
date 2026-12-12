---
icon: lucide/zap
---

# miniclient

A **Python test client that embeds the [Servo](https://servo.org) browser engine**
in-process, headless by default.<br>
It drives your web app as a user would, with real DOM, CSS, layout and JavaScript, and no
browser process.<br>
Designed to run [htmx](https://htmx.org) especially well.

_This project is under active development.
The API is experimental and might change.
We've got a lot of tests but things might break._

## Main Components

- **[httpx2](https://httpx2.pydantic.dev/)** for a fully featured HTTP client, with special support
  for testing WSGI/ASGI apps (Django, Flask, FastAPI).
- **[Servo](https://servo.org)**, embedded in-process, for the DOM, CSS, layout and JavaScript.
  No Node.js. No browser process. The page's requests go through httpx, so a WSGI/ASGI app can
  answer them in-process.

## htmx

- **[htmx](https://htmx.org)** integration is thoroughly tested.
  htmx's own test suite passes on it, extensions included, and most of the design was done to
  support it.

  _We currently support only htmx version 4_

## Why?

Testing against a real browser feels too slow. And mostly unnecessary.
