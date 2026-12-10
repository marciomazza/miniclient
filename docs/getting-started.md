---
icon: lucide/rocket
---

# Getting Started

## Installation

```bash
uv add miniclient
```

## Quick Tour

The API simulates a browser's user interaction with the `Page` class:

```python
from miniclient.browser import Browser

with Browser() as browser, browser.new_page("http://localhost:8000/") as page:
    page.find("#load-more").click()
    print(page.find("#results").text)
```

Filling in a form and submitting it works the same way, through `fill()` and `request_submit()`:

```python
from miniclient.browser import Browser

with Browser() as browser, browser.new_page("http://localhost:8000/signup") as page:
    page.find("input[name=name]").fill("Ada")
    page.find("input[name=email]").fill("ada@example.com")
    page.find("form").request_submit()
    print(page.find("#result").text)
```

For anything not covered by `Page` / `Element`, you can run arbitrary JavaScript directly
through `eval()`:

```python
from miniclient.browser import Browser

with Browser() as browser, browser.new_page("http://localhost:8000/") as page:
    page.eval("document.body.innerHTML = `<h1 id='greeting'>Hello</h1>`")
    print(page.eval("document.getElementById('greeting').textContent"))
    page.eval("document.getElementById('greeting').textContent = 'Hi!'")
    print(page.find("#greeting").text)
```

## Async usage

An `AsyncBrowser`, whose `new_page()` is a coroutine, is available for async codebases:

```python
from miniclient.browser import AsyncBrowser

async with AsyncBrowser() as browser, await browser.new_page("http://localhost:8000/") as page:
    await page.find("#load-more").click()
    print(page.find("#results").text)
```
