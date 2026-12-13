# miniclient

[![CI](https://github.com/marciomazza/miniclient/actions/workflows/ci.yml/badge.svg)](https://github.com/marciomazza/miniclient/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/marciomazza/miniclient/graph/badge.svg)](https://codecov.io/gh/marciomazza/miniclient)
[![Docs](https://github.com/marciomazza/miniclient/actions/workflows/docs.yml/badge.svg)](https://marciomazza.github.io/miniclient/)
[![PyPI](https://img.shields.io/pypi/v/miniclient)](https://pypi.org/project/miniclient/)
[![Python versions](https://img.shields.io/pypi/pyversions/miniclient)](https://pypi.org/project/miniclient/)
[![License](https://img.shields.io/github/license/marciomazza/miniclient)](LICENSE)

A Python test client that embeds the [Servo](https://servo.org) browser engine in-process,
headless by default, to drive your web app as a user would: real DOM, CSS, layout and
JavaScript, with no browser process. The page's requests go through httpx, so your WSGI/ASGI
app can answer them in-process. Designed to run [htmx](https://htmx.org)
especially well.

## Install

```bash
uv add miniclient
```

On Linux, Servo loads the system's EGL library at run time. A bare image (a slim container, a
CI runner) may not have it, and mini then fails saying so:
`apt-get install libegl1 libegl-mesa0`.

## Example

The snippet below opens a page, submits a search form, clicks a "load more" button and reads
the results back, with the page's own JavaScript (htmx, for example) running in Servo.

```python
from miniclient.browser import Browser

with Browser() as browser, browser.new_page("http://localhost:8000/") as page:
    page.find("input[name=q]").fill("htmx")
    page.find("form").request_submit()
    page.find("#load-more").click()
    print(len(page.find_all("#results li")), "results")
    print(page.find("#results li:first-child").text)
```

Check the full documentation: <https://marciomazza.github.io/miniclient/>
