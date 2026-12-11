//! `<script src>`/`<link rel=stylesheet>` fetching through `browser::Page`'s own
//! `FetchBackend` -- driven by `MockFetchBackend`, no pyo3/Python involved.
//!
//! All requests target the page's own origin (`http://localhost/`), so no CORS rule decides
//! the outcome; those rules are Servo's, not something this suite is testing.

use crate::common;

use _miniclient::browser::Page;
use common::aeval_async;
use common::fetch_mock::{MockFetchBackend, blank_page, open};

async fn page_with_mock(mock: &MockFetchBackend) -> Page {
    blank_page(mock).await
}

async fn assert_script_src_loads(attr_setup_js: &str) {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/x.js", "window.__ran = 1;");
    let page = page_with_mock(&mock).await;
    let ran: i64 = aeval_async(
        &page,
        &format!(
            r#"
            new Promise((resolve, reject) => {{
              const script = document.createElement('script');
              {attr_setup_js};
              script.src = 'http://localhost/x.js';
              script.onload = () => resolve(window.__ran);
              script.onerror = () => reject(new Error('script failed to load'));
              document.head.appendChild(script);
            }});
            "#
        ),
    )
    .await;
    assert_eq!(ran, 1, "{attr_setup_js}");
}

#[tokio::test]
async fn async_script_src_real_network_executes() {
    assert_script_src_loads("script.async = true;").await;
}

#[tokio::test]
async fn defer_script_src_real_network_executes() {
    assert_script_src_loads("script.defer = true;").await;
}

#[tokio::test]
async fn classic_script_src_real_network_executes() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/classic.js", "window.__ran = 1;");
    let page = page_with_mock(&mock).await;
    let ran: i64 = aeval_async(
        &page,
        r#"
        new Promise((resolve, reject) => {
          const script = document.createElement('script');
          script.src = 'http://localhost/classic.js';
          script.onload = () => resolve(window.__ran);
          script.onerror = () => reject(new Error('script failed to load'));
          document.head.appendChild(script);
        });
        "#,
    )
    .await;
    assert_eq!(ran, 1);
}

async fn assert_script_src_errors_on_404(script_setup_js: &str) {
    let mock = MockFetchBackend::new();
    mock.status("http://localhost/missing.js", 404);
    let page = page_with_mock(&mock).await;
    let outcome: String = aeval_async(
        &page,
        &format!(
            r#"
            new Promise(resolve => {{
              const script = document.createElement('script');
              {script_setup_js}
              script.src = 'http://localhost/missing.js';
              script.onload = () => resolve('loaded');
              script.onerror = () => resolve('errored');
              document.head.appendChild(script);
            }});
            "#
        ),
    )
    .await;
    assert_eq!(outcome, "errored");
}

#[tokio::test]
async fn script_src_non_ok_status_fires_error_not_exception() {
    assert_script_src_errors_on_404("script.async = true;").await;
}

#[tokio::test]
async fn classic_script_src_non_ok_status_fires_error_not_exception() {
    assert_script_src_errors_on_404("").await;
}

async fn assert_script_src_follows_redirect(script_setup_js: &str) {
    let mock = MockFetchBackend::new();
    mock.redirect("http://localhost/old.js", "http://localhost/new.js");
    mock.text("http://localhost/new.js", "window.__ran = 'redirected';");
    let page = page_with_mock(&mock).await;
    let ran: String = aeval_async(
        &page,
        &format!(
            r#"
            new Promise((resolve, reject) => {{
              const script = document.createElement('script');
              {script_setup_js}
              script.src = 'http://localhost/old.js';
              script.onload = () => resolve(window.__ran);
              script.onerror = () => reject(new Error('script failed to load'));
              document.head.appendChild(script);
            }});
            "#
        ),
    )
    .await;
    assert_eq!(ran, "redirected");
}

#[tokio::test]
async fn script_src_follows_redirect() {
    assert_script_src_follows_redirect("script.async = true;").await;
}

#[tokio::test]
async fn classic_script_src_follows_redirect() {
    assert_script_src_follows_redirect("").await;
}

/// No route registered for the stylesheet -- the mock errors the fetch exactly as an
/// unreachable host would on a real network.
#[tokio::test]
async fn unmocked_stylesheet_fires_error_not_exception() {
    let mock = MockFetchBackend::new();
    let page = page_with_mock(&mock).await;
    let outcome: String = aeval_async(
        &page,
        r#"
        new Promise(resolve => {
          const link = document.createElement('link');
          link.rel = 'stylesheet';
          link.href = 'http://localhost/unmocked.css';
          link.onload = () => resolve('loaded');
          link.onerror = () => resolve('errored');
          document.head.appendChild(link);
        });
        "#,
    )
    .await;
    assert_eq!(outcome, "errored");
}

/// Serves `body` at `url` as CSS: a standards-mode page drops a sheet of any other type.
fn css(mock: &MockFetchBackend, url: &str, body: &str) {
    mock.reply(url, 200, &[("content-type", "text/css")], body.as_bytes());
}

#[tokio::test]
async fn link_stylesheet_applies_until_its_link_is_removed() {
    let mock = MockFetchBackend::new();
    css(&mock, "http://localhost/a.css", "p { color: rgb(1, 2, 3) }");
    let page = page_with_mock(&mock).await;
    open(
        &page,
        &mock,
        r#"<!doctype html><link rel=stylesheet href="/a.css"><p>x</p>"#,
    )
    .await;
    let colors: Vec<String> = aeval_async(
        &page,
        r#"const color = () => getComputedStyle(document.querySelector("p")).color;
        [color(), (document.querySelector("link").remove(), color())]"#,
    )
    .await;
    assert_eq!(colors, ["rgb(1, 2, 3)", "rgb(0, 0, 0)"]);
}

#[tokio::test]
async fn nested_import_resolves_against_its_own_sheet() {
    let mock = MockFetchBackend::new();
    css(
        &mock,
        "http://localhost/a.css",
        r#"@import "css/b.css"; p { color: red }"#,
    );
    css(
        &mock,
        "http://localhost/css/b.css",
        "@import url(c.css) screen; p { color: blue; background-color: green }",
    );
    css(
        &mock,
        "http://localhost/css/c.css",
        "p { color: rgb(0, 0, 3); width: 1px }",
    );
    let page = page_with_mock(&mock).await;
    open(
        &page,
        &mock,
        r#"<!doctype html><link rel=stylesheet href="/a.css"><p>x</p>"#,
    )
    .await;
    let colors_and_width: Vec<String> = aeval_async(
        &page,
        r#"["color", "background-color", "width"].map(
            (p) => getComputedStyle(document.querySelector("p")).getPropertyValue(p))"#,
    )
    .await;
    // Rules after an `@import` win over the imported ones.
    assert_eq!(
        colors_and_width,
        ["rgb(255, 0, 0)", "rgb(0, 128, 0)", "1px"]
    );
}
