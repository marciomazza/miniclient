//! `browser::Page`/`browser::Element`'s mutation and navigation surface (goto/click/fill/
//! trigger/requestSubmit), driven directly by `tokio::test` -- same `MockFetchBackend` the
//! runtime-level navigation suite (`tests/navigation_trigger.rs`) uses, no pyo3/Python involved.
#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;

use std::sync::Arc;

use _miniclient::browser::Browser;
use _miniclient::runtime::Wait;
use common::fetch_mock::{MockFetchBackend, blank_page, open};
use common::{aeval_async, arun_async};

/// Reads back a value through a promise-resolving eval -- `common::EvalExt` can't be used
/// here, its `block_on` panics inside an async `tokio::test`.
async fn eval_str(page: &_miniclient::browser::Page, src: &str) -> String {
    let json = page
        .eval(format!("{{ {src} }}"), Wait::Promise)
        .await
        .expect("script must not error")
        .expect("script must not return undefined/null");
    serde_json::from_str(&json).expect("result decodes as a string")
}

#[tokio::test]
async fn url_follows_the_history_api_and_the_fragment_at_once() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    assert_eq!(page.url().await.unwrap(), "http://localhost/blank");

    for (change_js, expected) in [
        (
            "history.pushState({}, '', '/pushed')",
            "http://localhost/pushed",
        ),
        (
            "history.replaceState({}, '', '/replaced?q=1')",
            "http://localhost/replaced?q=1",
        ),
        (
            "location.hash = 'part'",
            "http://localhost/replaced?q=1#part",
        ),
    ] {
        page.eval(format!("{change_js}; void 0"), Wait::None)
            .await
            .unwrap();
        assert_eq!(page.url().await.unwrap(), expected, "{change_js}");
    }
}

#[tokio::test]
async fn url_read_while_a_navigation_swaps_documents_is_of_one_of_the_two() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/next", "<p>next</p>");
    let page = blank_page(&mock).await;

    page.eval("location.href = '/next'; void 0".into(), Wait::None)
        .await
        .unwrap();

    // The old document answers until the new one takes its place.
    let started = std::time::Instant::now();
    loop {
        let url = page.url().await.unwrap();
        if url == "http://localhost/next" {
            break;
        }
        assert_eq!(url, "http://localhost/blank");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }
}

#[tokio::test]
async fn goto_navigates() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/next", "<p id=\"a\">hello</p>");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/next").await.unwrap();
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/next"
    );
    let a = page.find("#a", None).await.unwrap().expect("must find #a");
    assert_eq!(a.text().await.unwrap(), "hello");
}

#[tokio::test]
async fn goto_lands_on_the_redirect_target_url() {
    let mock = MockFetchBackend::new();
    mock.redirect("http://localhost/login", "http://localhost/dash");
    mock.text("http://localhost/dash", "dashboard");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/login").await.unwrap();
    assert_eq!(page.url().await.unwrap(), "http://localhost/dash");
}

/// Unlike `goto()`, a navigation the page starts doesn't raise, as a Playwright `click()`
/// doesn't: the error document is its outcome.
#[tokio::test]
async fn failed_submit_navigation_commits_an_error_document() {
    // No route for /save -- the mock answers it with a connection-style error.
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<form method="post" action="http://localhost/save"></form>"#,
    )
    .await;

    let form = page.find("form", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();
    assert!(
        page.find("[data-mini-navigation-error]", None)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn click_dispatches_an_event_and_fill_sets_the_value() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<button id="btn" onclick="this.dataset.clicked = 'yes'">Go</button>
           <input id="inp">"#,
    )
    .await;

    let btn = page.find("#btn", None).await.unwrap().unwrap();
    btn.click().await.unwrap();
    assert_eq!(btn.attr("data-clicked").await.unwrap(), Some("yes".into()));

    let input = page.find("#inp", None).await.unwrap().unwrap();
    input.fill("hi there").await.unwrap();
    assert_eq!(
        eval_str(&page, "document.querySelector('#inp').value").await,
        "hi there"
    );
}

#[tokio::test]
async fn trigger_dispatches_an_arbitrary_event_with_the_given_init() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<div id="outer"><div id="inner"></div></div>
           <script>
             document.getElementById('outer').addEventListener('bubbling-event', () => {
               document.getElementById('outer').dataset.seen = 'yes';
             });
           </script>"#,
    )
    .await;
    let outer = page.find("#outer", None).await.unwrap().unwrap();
    let inner = page.find("#inner", None).await.unwrap().unwrap();

    // Explicit `bubbles: false` must override `trigger`'s own default init -- the listener on
    // `outer` never sees it.
    inner
        .trigger(
            "bubbling-event",
            Some(&serde_json::json!({"bubbles": false})),
        )
        .await
        .unwrap();
    assert_eq!(outer.attr("data-seen").await.unwrap(), None);

    // No init given -- the default (`bubbles: true`) lets it reach `outer`.
    inner.trigger("bubbling-event", None).await.unwrap();
    assert_eq!(outer.attr("data-seen").await.unwrap(), Some("yes".into()));
}

#[tokio::test]
async fn request_submit_performs_the_forms_native_navigation() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/submitted?x=1", "<p id=\"done\">ok</p>");
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<form id="f" action="http://localhost/submitted" method="get">
             <input name="x" value="1">
           </form>"#,
    )
    .await;

    let form = page.find("#f", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();

    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/submitted?x=1"
    );
    assert!(page.find("#done", None).await.unwrap().is_some());
}

#[tokio::test]
async fn request_submit_post_sends_the_forms_encoded_body() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/action", "<body><p>done</p></body>");
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<form method="post" action="/action"><input name="x" value="42">
           <button type="submit" id="btn">go</button></form>"#,
    )
    .await;

    let form = page.find("form", None).await.unwrap().unwrap();
    assert_eq!(form.tag_name().await.unwrap(), "FORM");
    form.request_submit().await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.body, b"x=42");
    assert_eq!(
        request.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    let el = page.find("p", None).await.unwrap().unwrap();
    assert_eq!(el.text().await.unwrap(), "done");
}

#[tokio::test]
async fn submit_uses_the_submitters_form_overrides() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/delete", "deleted");
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<form action="/save" method="get"><input name="x" value="1">
           <button formaction="/delete" formmethod="post" formenctype="text/plain">del</button>
           </form>"#,
    )
    .await;

    let button = page.find("button", None).await.unwrap().unwrap();
    button.click().await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "http://localhost/delete");
    assert_eq!(request.body, b"x=1\r\n");
    assert_eq!(request.header("content-type"), Some("text/plain"));
}

#[tokio::test]
async fn request_submit_multipart_sends_the_selected_file_bytes() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/upload", "<body><p>done</p></body>");
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<form method="post" enctype="multipart/form-data" action="/upload">
           <input type="file" name="f"><input name='we"ird' value="v"></form>"#,
    )
    .await;
    // 0xff 0xfe is not valid UTF-8: a string round trip would mangle it.
    arun_async(
        &page,
        r#"const input = document.querySelector("input[type=file]");
           const file = new File([new Uint8Array([0x61, 0xff, 0xfe, 0x62])], "a.bin",
                                 { type: "application/x-test" });
           const dt = new DataTransfer();
           dt.items.add(file);
           input.files = dt.files;
           void 0;"#,
    )
    .await;

    let form = page.find("form", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.method, "POST");
    assert!(
        request
            .header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    let body = &request.body;
    let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    assert!(has(br#"name="f"; filename="a.bin""#));
    assert!(has(b"Content-Type: application/x-test"));
    assert!(has(b"\r\n\r\na\xff\xfeb\r\n"));
    assert!(has(br#"name="we%22ird""#));
}

/// Loads a form with a selected file `a.txt`, submits it and returns the mocked backend.
async fn submit_form_with_file(form_attrs: &str, url: &str) -> MockFetchBackend {
    let mock = MockFetchBackend::new();
    mock.text(url, "<body><p>done</p></body>");
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        &format!(r#"<form {form_attrs}><input type="file" name="f"></form>"#),
    )
    .await;
    arun_async(
        &page,
        r#"const input = document.querySelector("input[type=file]");
           const dt = new DataTransfer();
           dt.items.add(new File(["x"], "a.txt"));
           input.files = dt.files;
           void 0;"#,
    )
    .await;
    let form = page.find("form", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();
    mock
}

#[tokio::test]
async fn request_submit_urlencoded_sends_the_selected_filename() {
    let mock = submit_form_with_file(
        r#"method="post" action="/upload""#,
        "http://localhost/upload",
    )
    .await;
    assert_eq!(mock.last_request().body, b"f=a.txt");
}

#[tokio::test]
async fn request_submit_get_sends_the_selected_filename() {
    let mock = submit_form_with_file(
        r#"method="get" action="/upload""#,
        "http://localhost/upload?f=a.txt",
    )
    .await;
    assert_eq!(mock.last_request().url, "http://localhost/upload?f=a.txt");
}

#[tokio::test]
async fn request_submit_text_plain_sends_the_selected_filename() {
    let mock = submit_form_with_file(
        r#"method="post" enctype="text/plain" action="/upload""#,
        "http://localhost/upload",
    )
    .await;
    assert_eq!(mock.last_request().body, b"f=a.txt\r\n");
}

/// `click()`/`trigger()`/`fill()` wait for the page to settle, even for a plain (non-htmx)
/// `fetch()`-driven handler.
#[tokio::test]
async fn click_awaits_a_plain_fetch_settle() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/data", "done").delay(
        "http://localhost/data",
        std::time::Duration::from_millis(50),
    );
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<button id="btn">go</button>
           <div id="out"></div>
           <script>
               document.getElementById("btn").addEventListener("click", async () => {
                   const res = await fetch("/data");
                   document.getElementById("out").textContent = await res.text();
               });
           </script>"#,
    )
    .await;

    let btn = page.find("#btn", None).await.unwrap().unwrap();
    btn.click().await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.text().await.unwrap(), "done");
}

#[tokio::test]
async fn type_awaits_a_plain_fetch_settle() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/data", "done").delay(
        "http://localhost/data",
        std::time::Duration::from_millis(50),
    );
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<input id="q">
           <div id="out"></div>
           <script>
               document.getElementById("q").addEventListener("keyup", async () => {
                   const res = await fetch("/data");
                   document.getElementById("out").textContent = await res.text();
               });
           </script>"#,
    )
    .await;

    let q = page.find("#q", None).await.unwrap().unwrap();
    q.r#type("x").await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.text().await.unwrap(), "done");
}

#[tokio::test]
async fn click_awaits_an_xhr_settle() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/data", "done").delay(
        "http://localhost/data",
        std::time::Duration::from_millis(50),
    );
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<button id="btn">go</button>
           <div id="out"></div>
           <script>
               document.getElementById("btn").addEventListener("click", () => {
                   const xhr = new XMLHttpRequest();
                   xhr.onload = () => {
                       document.getElementById("out").textContent = xhr.responseText;
                   };
                   xhr.open("GET", "/data");
                   xhr.send();
               });
           </script>"#,
    )
    .await;

    let btn = page.find("#btn", None).await.unwrap().unwrap();
    btn.click().await.unwrap();
    let out = page.find("#out", None).await.unwrap().unwrap();
    assert_eq!(out.text().await.unwrap(), "done");
}

#[tokio::test]
async fn goto_loads_head_and_body() {
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/page",
        "<html><head><title>T</title></head><body><span id='s'>ok</span></body></html>",
    );
    let page = blank_page(&mock).await;

    page.goto("http://localhost/page").await.unwrap();
    assert_eq!(eval_str(&page, "document.title").await, "T");
    let s = page.find("#s", None).await.unwrap().unwrap();
    assert_eq!(s.inner_html().await.unwrap(), "ok");
}

/// A failed fetch errors out of `goto()`, as Playwright's does, so a test stops at its cause. The
/// old document is already gone: the page is left on an error-state document.
#[tokio::test]
async fn goto_raises_and_commits_an_error_document_on_failed_navigation() {
    let mock = MockFetchBackend::new();
    // No route registered for /unreachable -- the mock answers every unregistered URL with an
    // error, same effect as a real connection failure.
    let page = blank_page(&mock).await;

    let err = page.goto("http://localhost/unreachable").await.unwrap_err();
    assert!(
        format!("{err:?}").contains("http://localhost/unreachable"),
        "{err:?}"
    );
    assert!(
        page.find("[data-mini-navigation-error]", None)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn goto_navigates_across_domains() {
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/start",
        "<html><body><p>start</p></body></html>",
    );
    mock.html(
        "http://example.com/other",
        "<html><body><p>other</p></body></html>",
    );
    let page = blank_page(&mock).await;

    page.goto("http://localhost/start").await.unwrap();
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/start"
    );
    assert_eq!(
        eval_str(&page, "document.baseURI").await,
        "http://localhost/start"
    );

    page.goto("http://example.com/other").await.unwrap();
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://example.com/other"
    );
    assert_eq!(
        eval_str(&page, "document.baseURI").await,
        "http://example.com/other"
    );
}

async fn assert_goto_resolves(initial_url: Option<&str>, relative_url: &str, expected_url: &str) {
    let mock = MockFetchBackend::new();
    if let Some(initial_url) = initial_url {
        mock.text(initial_url, "<html><body><p>start</p></body></html>");
    }
    mock.text(expected_url, "<html><body><p>target</p></body></html>");
    let page = blank_page(&mock).await;

    if let Some(initial_url) = initial_url {
        page.goto(initial_url).await.unwrap();
    }
    page.goto(relative_url).await.unwrap();
    assert_eq!(eval_str(&page, "location.href").await, expected_url);
}

#[tokio::test]
async fn goto_resolves_relative_to_current_page() {
    assert_goto_resolves(
        Some("http://localhost/start/page"),
        "other",
        "http://localhost/start/other",
    )
    .await;
}

#[tokio::test]
async fn goto_resolves_root_relative_after_a_prior_navigation() {
    assert_goto_resolves(
        Some("http://localhost/start/page"),
        "/",
        "http://localhost/",
    )
    .await;
}

#[tokio::test]
async fn goto_resolves_root_relative_with_no_prior_navigation() {
    assert_goto_resolves(None, "/", "http://localhost/").await;
}

/// A script's global writes and pending timers from one page must not survive navigation to
/// the next: `goto()` boots a brand new isolate, so `globalThis` starts from a clean baseline
/// rather than being reset in place.
#[tokio::test]
async fn goto_isolates_globals_and_timers_across_navigations() {
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/a",
        r#"<html><body><script>
            window.__foo = 1;
            setTimeout(() => { window.__leaked = true; }, 20);
        </script></body></html>"#,
    );
    mock.html("http://localhost/b", "<html><body><p>b</p></body></html>");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/a").await.unwrap();
    let foo: i64 = aeval_async(&page, "window.__foo").await;
    assert_eq!(foo, 1);

    page.goto("http://localhost/b").await.unwrap();
    assert_eq!(eval_str(&page, "typeof window.__foo").await, "undefined");

    // Give page A's pending timer a chance to fire; goto() must have cleared it.
    page.eval(
        "new Promise(resolve => setTimeout(resolve, 50))".into(),
        Wait::Promise,
    )
    .await
    .unwrap();
    assert_eq!(eval_str(&page, "typeof window.__leaked").await, "undefined");
}

/// `history.back()` and `forward()` reach the pages of earlier full navigations.
#[tokio::test]
async fn history_back_and_forward_span_full_navigations() {
    let mock = MockFetchBackend::new();
    // history.back()/forward() may re-fetch each URL, so the same route must answer again.
    mock.html("http://localhost/a", "<html><body><p>a</p></body></html>");
    mock.html("http://localhost/b", "<html><body><p>b</p></body></html>");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/a").await.unwrap();
    page.goto("http://localhost/b").await.unwrap();
    assert_eq!(eval_str(&page, "location.href").await, "http://localhost/b");
    let length: i64 = aeval_async(&page, "history.length").await;
    assert!(length > 1);

    arun_async(&page, "history.back()").await;
    assert_eq!(eval_str(&page, "location.href").await, "http://localhost/a");

    arun_async(&page, "history.forward()").await;
    assert_eq!(eval_str(&page, "location.href").await, "http://localhost/b");
}

/// `goto()`'s self-fetched document can itself carry a `type="module" src="...">` script,
/// backed by a resource mount rather than the mock's in-memory routes.
#[tokio::test]
async fn goto_executes_a_module_script_from_a_resource_mount() {
    let dir = std::env::temp_dir().join(format!("miniclient-goto-module-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("entry.js"), b"window.__ran = 1;").unwrap();
    let mock = MockFetchBackend::new();
    mock.html(
        "http://localhost/",
        r#"<script type="module" src="http://localhost/ext/entry.js"></script>"#,
    );
    let page = Browser::new(
        HashMap::from([("http://localhost/ext/".into(), dir.clone())]),
        Some(Arc::new(mock.clone())),
        false,
        true,
    )
    .new_page("http://localhost/")
    .await
    .unwrap();
    let ran: i64 = aeval_async(&page, "window.__ran").await;
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(ran, 1);
}

/// A hash change queues a timer-driven `hashchange` dispatch; `goto()` right after must not
/// leave the native settle-wait stuck waiting on it.
#[tokio::test]
async fn goto_after_hash_change_does_not_hang() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/a", "<p>/a</p>");
    mock.html("http://localhost/b", "<p>/b</p>");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/a").await.unwrap();
    page.eval("location.hash = '#x'".into(), Wait::Promise)
        .await
        .expect("script must not error");

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        page.goto("http://localhost/b"),
    )
    .await;
    outcome
        .expect("goto() hung instead of settling")
        .expect("goto() must not error");

    assert_eq!(eval_str(&page, "location.href").await, "http://localhost/b");
}

/// A new page's URL is its only history entry, like a new tab's, prebooted or not.
#[tokio::test]
async fn a_new_page_starts_with_its_url_as_the_only_history_entry() {
    for preboot in [false, true] {
        let mock = MockFetchBackend::new();
        mock.html("http://localhost/a", "<p>a</p>");
        let page = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot, true)
            .new_page("http://localhost/a")
            .await
            .unwrap();
        assert_eq!(eval_str(&page, "location.href").await, "http://localhost/a");
        let length: i64 = aeval_async(&page, "history.length").await;
        assert_eq!(length, 1, "preboot: {preboot}");
    }
}

/// The first document comes from the fetch backend, like any later one.
#[tokio::test]
async fn a_new_page_fetches_its_url_through_the_backend() {
    for preboot in [false, true] {
        let mock = MockFetchBackend::new();
        mock.html("http://localhost/a", "<p>a</p>");
        let _page = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot, true)
            .new_page("http://localhost/a")
            .await
            .unwrap();
        let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(urls, ["http://localhost/a"], "preboot: {preboot}");
    }
}

#[tokio::test]
async fn a_new_page_raises_when_its_first_document_fails_to_load() {
    for preboot in [false, true] {
        // No route for /boom -- the mock answers it with a connection-style error.
        let mock = MockFetchBackend::new();
        let opened = Browser::new(HashMap::new(), Some(Arc::new(mock)), preboot, true)
            .new_page("http://localhost/boom")
            .await;
        assert!(opened.is_err(), "preboot: {preboot}");
    }
}

#[tokio::test]
async fn goto_raises_and_commits_an_error_document_when_the_fetch_fails() {
    let mock = MockFetchBackend::new();
    // No route for /boom -- the mock answers it with a connection-style error.
    let page = blank_page(&mock).await;

    page.goto("http://localhost/boom").await.unwrap_err();
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/boom"
    );
    assert!(
        page.find("[data-mini-navigation-error]", None)
            .await
            .unwrap()
            .is_some()
    );
}

/// Cookies and history carry over a `goto`, a relative URL resolves against the page left
/// behind, and elements found before it stop working.
#[tokio::test]
async fn goto_carries_cookies_and_history_over() {
    let mock = MockFetchBackend::new();
    for path in ["a", "b", "c"] {
        mock.html(
            &format!("http://localhost/dir/{path}"),
            &format!("<p>{path}</p>"),
        );
    }
    let page = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), true, true)
        .new_page("http://localhost/dir/a")
        .await
        .unwrap();

    arun_async(&page, "document.cookie = 'sid=abc; path=/'").await;
    let p = page.find("p", None).await.unwrap().expect("must find <p>");
    page.goto("b").await.unwrap();
    assert!(p.text().await.is_err());
    page.goto("c").await.unwrap();

    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/dir/c"
    );
    assert_eq!(eval_str(&page, "document.cookie").await, "sid=abc");
    let length: i64 = aeval_async(&page, "history.length").await;
    assert_eq!(length, 3);
    arun_async(&page, "history.back()").await;
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/dir/b"
    );
}

/// A completed fetch commits its body whatever the status, as a browser's top-level navigation
/// does -- only a failed fetch gets the error document.
#[tokio::test]
async fn goto_commits_the_body_of_a_non_2xx_response() {
    let mock = MockFetchBackend::new();
    mock.reply("http://localhost/next", 301, &[], b"<body>moved</body>");
    let page = blank_page(&mock).await;

    page.goto("http://localhost/next").await.unwrap();

    assert_eq!(eval_str(&page, "document.body.textContent").await, "moved");
    assert!(
        page.find("[data-mini-navigation-error]", None)
            .await
            .unwrap()
            .is_none()
    );
}

/// Traverses the history by `delta` and reads the URL and state once `popstate` fires.
async fn traverse(page: &_miniclient::browser::Page, delta: i32) -> String {
    eval_str(
        page,
        &format!(
            "new Promise(resolve => {{
                addEventListener('popstate', () => resolve(location.pathname + location.hash
                    + ' ' + JSON.stringify(history.state)), {{once: true}});
                history.go({delta});
            }})"
        ),
    )
    .await
}

/// A fragment navigation's entry starts without state; going back restores the earlier one.
#[tokio::test]
async fn a_fragment_navigation_starts_an_entry_without_state() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/start", "<p>start</p>");
    let page = common::page_at(
        HashMap::new(),
        Arc::new(mock.clone()),
        "http://localhost/start",
    )
    .await;

    arun_async(
        &page,
        "history.replaceState({a: 1}, '', '/a'); location.hash = '#x'",
    )
    .await;
    assert_eq!(
        eval_str(&page, "JSON.stringify(history.state)").await,
        "null"
    );

    assert_eq!(traverse(&page, -1).await, r#"/a {"a":1}"#);
    assert_eq!(traverse(&page, 1).await, "/a#x null");
}

/// `replaceState` replaces the current entry even with older entries of the same page behind
/// it, so traversing back to it finds the replacement.
#[tokio::test]
async fn replace_state_replaces_the_current_entry_behind_older_ones() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/start", "<p>start</p>");
    let page = common::page_at(
        HashMap::new(),
        Arc::new(mock.clone()),
        "http://localhost/start",
    )
    .await;

    arun_async(
        &page,
        "history.pushState({n: 1}, '', '/one');
         history.pushState({n: 2}, '', '/two');
         history.pushState({n: 3}, '', '/three');
         history.replaceState({n: 4}, '', '/replaced')",
    )
    .await;

    assert_eq!(traverse(&page, -1).await, r#"/two {"n":2}"#);
    assert_eq!(traverse(&page, 1).await, r#"/replaced {"n":4}"#);
    assert_eq!(traverse(&page, -3).await, "/start null");
    assert_eq!(traverse(&page, 1).await, r#"/one {"n":1}"#);
}

/// A state holding an `ImageData` keeps it across back and forward, as the serialized bytes
/// alone don't carry it.
#[tokio::test]
async fn a_state_with_image_data_survives_back_and_forward() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/start", "<canvas></canvas>");
    let page = common::page_at(
        HashMap::new(),
        Arc::new(mock.clone()),
        "http://localhost/start",
    )
    .await;

    arun_async(
        &page,
        "const img = document.querySelector('canvas').getContext('2d').createImageData(2, 3);
         history.pushState({img}, '', '/one');
         history.pushState({img, n: 2}, '', '/two')",
    )
    .await;

    let image_size = "history.state.img.width + 'x' + history.state.img.height";
    assert_eq!(traverse(&page, -1).await, r#"/one {"img":{}}"#);
    assert_eq!(eval_str(&page, image_size).await, "2x3");
    assert_eq!(traverse(&page, 1).await, r#"/two {"img":{},"n":2}"#);
    assert_eq!(eval_str(&page, image_size).await, "2x3");
}

/// Runs `src` and waits for what it started, a navigation included, to settle.
async fn settle(page: &_miniclient::browser::Page, src: &str) {
    page.eval(src.into(), Wait::Settle)
        .await
        .expect("script must not error");
}

/// A navigation a script starts lands whether it runs at the top of an eval or after an await.
#[tokio::test]
async fn a_script_assigning_location_navigates_the_page() {
    for script in [
        "location.href = '/next'",
        "(async () => { await Promise.resolve(); location.assign('/next'); })()",
    ] {
        let mock = MockFetchBackend::new();
        mock.html("http://localhost/next", "<p id='arrived'>next</p>");
        let page = blank_page(&mock).await;
        arun_async(&page, "document.cookie = 'sid=1'").await;

        settle(&page, script).await;
        assert_eq!(
            eval_str(&page, "location.href").await,
            "http://localhost/next",
            "{script}"
        );
        assert!(
            page.find("#arrived", None).await.unwrap().is_some(),
            "{script}"
        );
        let length: i64 = aeval_async(&page, "history.length").await;
        assert_eq!(length, 2, "{script}");
        assert_eq!(
            eval_str(&page, "document.cookie").await,
            "sid=1",
            "{script}"
        );
        let cookie = mock.last_request().header("cookie").map(str::to_string);
        assert_eq!(cookie.as_deref(), Some("sid=1"), "{script}");
    }
}

/// An eval still waiting on its promise when the page navigates away answers nothing, however
/// early its next poll reaches the new document.
#[tokio::test]
async fn an_eval_pending_across_a_navigation_answers_nothing() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/a", "<p>a</p>");
    mock.html("http://localhost/b", "<p>b</p>");
    let page = blank_page(&mock).await;

    // The window is a few scheduler ticks wide, so one navigation rarely lands in it.
    for round in 0..50 {
        let path = if round % 2 == 0 { "/a" } else { "/b" };
        let outcome = page
            .eval(
                format!("new Promise(() => location.assign('{path}'))"),
                Wait::Settle,
            )
            .await;
        assert_eq!(outcome.expect("script must not error"), None, "{round}");
        assert_eq!(eval_str(&page, "location.pathname").await, path, "{round}");
    }
}

#[tokio::test]
async fn location_replace_does_not_grow_history() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/next", "<p>next</p>");
    let page = blank_page(&mock).await;
    arun_async(&page, "history.pushState({}, '', '/prev')").await;

    settle(&page, "location.replace('/next')").await;
    assert_eq!(
        eval_str(&page, "location.href").await,
        "http://localhost/next"
    );
    let length: i64 = aeval_async(&page, "history.length").await;
    assert_eq!(length, 2);
}
