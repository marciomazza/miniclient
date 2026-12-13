//! `browser::Page`/`browser::Element` driving real htmx behavior end to end (goto, click,
//! custom triggers, form submission), backed by the vendored `htmx.js` served from a resource
//! mount and `MockFetchBackend` -- no pyo3/Python involved.
#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;

use std::path::PathBuf;

use _miniclient::browser::Page;
use common::fetch_mock::{MockFetchBackend, blank_page_with_mounts, open};

const VENDOR_HTMX_SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/htmx/src");
const HTMX_SCRIPT_TAG: &str = "<script src='http://localhost/vendor/htmx.js'></script>";

fn htmx_mounts() -> HashMap<String, PathBuf> {
    HashMap::from([("http://localhost/vendor/".into(), VENDOR_HTMX_SRC.into())])
}

/// A fresh `Page` that can reach the vendored `htmx.js` via a resource mount, with the given
/// mock fetch backend installed.
async fn htmx_page(mock: &MockFetchBackend) -> Page {
    blank_page_with_mounts(htmx_mounts(), mock).await
}

#[tokio::test]
async fn goto_processes_htmx() {
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/page",
        &format!(
            "<html><head>{HTMX_SCRIPT_TAG}</head><body>\
             <div id='out'><button hx-get='/frag' hx-target='#out' \
             hx-swap='innerHTML'>go</button></div></body></html>"
        ),
    );
    mock.html("http://localhost/frag", "<b>done</b>");
    let page = htmx_page(&mock).await;

    page.goto("http://localhost/page").await.unwrap();
    let btn = page.find("button", None).await.unwrap().unwrap();
    btn.click().await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.inner_html().await.unwrap(), "<b>done</b>");
}

#[tokio::test]
async fn element_click_triggers_hx_get() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/click-target", "<b>clicked</b>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <div id='out'><button hx-get='/click-target' hx-target='#out' \
         hx-swap='innerHTML'>click</button></div>"
        ),
    )
    .await;

    let btn = page.find("button", None).await.unwrap().unwrap();
    btn.click().await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.inner_html().await.unwrap(), "<b>clicked</b>");
}

#[tokio::test]
async fn element_trigger_fires_a_custom_hx_trigger_event() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/custom", "<i>custom</i>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <div id='out'><button hx-get='/custom' hx-trigger='my-event' \
         hx-target='#out' hx-swap='innerHTML'>go</button></div>"
        ),
    )
    .await;

    let btn = page.find("button", None).await.unwrap().unwrap();
    btn.trigger("my-event", None).await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.inner_html().await.unwrap(), "<i>custom</i>");
}

#[tokio::test]
async fn request_submit_triggers_an_hx_post_form() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/form-action", "<p>submitted</p>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <form id='f' hx-post='/form-action' hx-target='#result' hx-swap='innerHTML'>\
         <input name='x' value='1'>\
         <button type='submit' id='btn'>send</button></form>\
         <div id='result'></div>"
        ),
    )
    .await;

    let form = page.find("form", None).await.unwrap().unwrap();
    assert_eq!(form.tag_name().await.unwrap(), "FORM");
    form.request_submit().await.unwrap();
    let result = page.find("#result", None).await.unwrap().unwrap();
    assert_eq!(result.inner_html().await.unwrap(), "<p>submitted</p>");
}

async fn assert_submit_via_submitter_click(submitter_html: &str) {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/form-action", "<p>sent</p>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <form hx-post='/form-action' hx-target='#result' hx-swap='innerHTML'>\
         {submitter_html}</form><div id='result'></div>"
        ),
    )
    .await;

    let sub = page.find("#sub", None).await.unwrap().unwrap();
    sub.click().await.unwrap();
    let result = page.find("#result", None).await.unwrap().unwrap();
    assert_eq!(result.inner_html().await.unwrap(), "<p>sent</p>");
}

#[tokio::test]
async fn submit_via_input_submitter_click() {
    assert_submit_via_submitter_click(
        r#"<input type="text" name="q" value="search">
           <input type="submit" id="sub" value="go">"#,
    )
    .await;
}

#[tokio::test]
async fn submit_via_button_submitter_click() {
    assert_submit_via_submitter_click(
        r#"<input type="text" name="q" value="search">
           <button type="submit" id="sub">go</button>"#,
    )
    .await;
}

/// A live `hx-trigger="every ..."` poller elsewhere on the page must not make `click()` on an
/// unrelated element hang: the settle after it waits for requests in flight, never for timers.
#[tokio::test]
async fn click_is_not_blocked_by_an_unrelated_poller() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/poll", "<span id='poller'>tick</span>");
    mock.html("http://localhost/click-target", "<b>clicked</b>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <span id='poller' hx-get='/poll' hx-trigger='every 50ms' \
         hx-swap='outerHTML'></span>\
         <div id='out'><button hx-get='/click-target' hx-target='#out' \
         hx-swap='innerHTML'>click</button></div>"
        ),
    )
    .await;

    let btn = page.find("button", None).await.unwrap().unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), btn.click()).await;
    outcome
        .expect("click() hung instead of settling")
        .expect("click() must not error");
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.inner_html().await.unwrap(), "<b>clicked</b>");
}

#[tokio::test]
async fn hx_live_binds_an_element_swapped_in_out_of_band() {
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/page",
        &format!(
            r##"<html><head><meta name="htmx-config" content='{{"live":{{"bindPrefix":"hx:"}}}}'>
            {HTMX_SCRIPT_TAG}<script src="http://localhost/vendor/ext/hx-live.js"></script></head>
            <body><button hx-get="/frag" hx-target="#main">go</button><main id="main"></main>
            <header id="topo"><span hx:text="'live'">server</span></header></body></html>"##
        ),
    );
    mock.html("http://localhost/frag",
        r#"<header id="topo" hx-swap-oob="true" data-swapped><span hx:text="'live'">server</span></header><p>x</p>"#,
    );
    let page = htmx_page(&mock).await;
    page.goto("http://localhost/page").await.unwrap();

    page.find("button", None)
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();
    let span = page
        .find("#topo[data-swapped] span", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(span.text().await.unwrap(), "live");
}

#[tokio::test]
async fn fill_survives_a_swap_its_focus_starts() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/fragment", "<input id='new' autofocus>");
    let page = htmx_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(
            "{HTMX_SCRIPT_TAG}\
         <form hx-delete='/fragment' hx-target='this' hx-trigger='change'>\
         <input id='first'><textarea id='second'></textarea></form>"
        ),
    )
    .await;

    let first = page.find("#first", None).await.unwrap().unwrap();
    first.r#type("A").await.unwrap();
    // Focusing the second control fires the first one's change, whose swap replaces both.
    let second = page.find("#second", None).await.unwrap().unwrap();
    second.fill("text").await.unwrap();

    // The text never lands on the control that took the focus.
    let new = page.find("#new", None).await.unwrap().unwrap();
    assert_eq!(new.eval("this.value").await.unwrap(), Some("\"\"".into()));
    let deletes = mock
        .requests()
        .iter()
        .filter(|r| r.method == "DELETE")
        .count();
    assert_eq!(deletes, 1);
}
