import re

import pytest
from hypothesis import HealthCheck, Verbosity, given, settings, strategies as st
from playwright.async_api import Page

from crosscheck.crosscheck import CrossCheck
from crosscheck.strategies import (
    st_html_form,
    st_plain_html_form,
    st_select_values,
    st_some_text_maybe_empty,
    st_wsgi_app,
)

pytestmark = pytest.mark.cross


@pytest.mark.parametrize(
    "form_strategy,mode",
    [(st_html_form, "htmx"), (st_plain_html_form, "plain")],
)
@given(data=st.data())
@settings(
    max_examples=20,
    deadline=None,
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.function_scoped_fixture],
    verbosity=Verbosity.debug,
)
async def test_form_stateful(page: Page, data, form_strategy, mode):
    app, form = data.draw(st_wsgi_app(form_strategy))
    cc = await CrossCheck.create(app, page, mode=mode)
    try:
        await cc.goto("/")
        ids = form.ids_by_interaction
        swaps_on_change = re.search(r"hx-trigger='[^']*change", form.html) is not None
        typed = False

        n_steps = data.draw(st.integers(0, 5))
        for _ in range(n_steps):
            available = {}
            for k in ("fill", "click", "submit", "select"):
                if ids.get(k):
                    existing = [eid for eid in ids[k] if cc.has_element(f"#{eid}")]
                    if existing:
                        available[k] = existing
            # The mousedown of a click commits what was typed, and the swap that change
            # brings races the mouseup for the submit button, in Chromium as well.
            if typed and swaps_on_change:
                available.pop("submit", None)
            if not available:
                break
            kind = data.draw(st.sampled_from(list(available.keys())))
            el_id = data.draw(st.sampled_from(available[kind]))
            selector = f"#{el_id}"
            typed = False
            if kind == "fill":
                text = data.draw(st_some_text_maybe_empty)
                if data.draw(st.booleans()):
                    typed = True
                    await cc.type(selector, text)
                else:
                    await cc.fill(selector, text)
            elif kind == "select":
                await cc.select_option(selector, data.draw(st_select_values(cc.find(selector))))
            else:
                await cc.click(selector, is_submit=(kind == "submit"))
            if kind == "submit":
                break
    finally:
        await cc.stop()
