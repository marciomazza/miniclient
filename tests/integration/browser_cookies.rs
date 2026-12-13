//! Cookie handling over `fetch()` (Servo's cookie jar), driven
//! through `browser::Page`/`MockFetchBackend` -- no real WSGI app, httpx, or pyo3 involved.
//! The WSGI-specific case only exercised fetch-backend-agnostic `goto()`/`find()` plumbing,
//! already covered by `tests/integration/browser_navigation.rs`'s `goto_loads_head_and_body` et al.

use crate::common;

use std::collections::HashMap;

use std::sync::Arc;

use _miniclient::browser::Browser;
use common::aeval_async;
use common::fetch_mock::{BLANK_URL, MockFetchBackend, blank_page, open};

/// `document.cookie` set on one page must reach the `Cookie` request header of a subsequent
/// same-origin fetch (here, the next `goto()`'s own navigation fetch).
#[tokio::test]
async fn document_cookie_reaches_request_cookie_header() {
    let mock = MockFetchBackend::new();
    mock.html("http://testserver/", "<p id='cookie'></p>");
    let page = blank_page(&mock).await;

    page.goto("http://testserver/").await.unwrap();
    common::arun_async(&page, "document.cookie = 'sessionid=abc123; path=/'").await;

    page.goto("http://testserver/").await.unwrap();
    let cookie_header = mock
        .last_request()
        .header("cookie")
        .expect("cookie header must be sent")
        .to_string();
    assert!(cookie_header.contains("sessionid=abc123"));
}

/// Like a new browser context, a new page sees nothing an earlier page stored.
#[tokio::test]
async fn a_new_page_starts_without_cookies_or_web_storage() {
    let mock = MockFetchBackend::new();
    mock.html(BLANK_URL, "");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock)), false, true);
    let first = browser.new_page(BLANK_URL).await.unwrap();
    common::arun_async(
        &first,
        "document.cookie = 'sid=abc'; localStorage.setItem('k', 'v'); \
         sessionStorage.setItem('k', 'v')",
    )
    .await;
    drop(first);

    let second = browser.new_page(BLANK_URL).await.unwrap();
    let left: (String, Option<String>, Option<String>) = aeval_async(
        &second,
        "[document.cookie, localStorage.getItem('k'), sessionStorage.getItem('k')]",
    )
    .await;
    assert_eq!(left, (String::new(), None, None));
}

/// A `Set-Cookie` response header reaches `document.cookie` -- except an `HttpOnly` one, which
/// must still land in the jar (and so still reach the next request) but stay hidden from
/// script.
#[tokio::test]
async fn set_cookie_response_reaches_document_cookie_unless_http_only() {
    for (set_cookie_header, expected_document_cookie) in [
        ("sessionid=xyz789; Path=/", "sessionid=xyz789"),
        ("sessionid=httponlyval; Path=/; HttpOnly", ""),
    ] {
        let mock = MockFetchBackend::new();
        mock.reply(
            "http://testserver/login",
            200,
            &[
                ("content-type", "text/html"),
                ("set-cookie", set_cookie_header),
            ],
            b"<p id='cookie'></p>",
        );
        let page = blank_page(&mock).await;

        page.goto("http://testserver/login").await.unwrap();
        let document_cookie: String = aeval_async(&page, "document.cookie").await;
        assert_eq!(document_cookie, expected_document_cookie);
    }
}

/// A hop that answers a redirect + `Set-Cookie` (e.g. a login rotating the session) must still
/// land the cookie in the jar even though it never appears on the final response's headers.
#[tokio::test]
async fn cookie_set_on_a_followed_redirect_reaches_the_jar() {
    let mock = MockFetchBackend::new();
    mock.reply(
        "http://testserver/login",
        302,
        &[
            ("location", "http://testserver/echo"),
            ("set-cookie", "sessionid=rotated; Path=/"),
        ],
        b"",
    );
    mock.text("http://testserver/echo", "ok");
    let page = blank_page(&mock).await;

    page.goto("http://testserver/login").await.unwrap();
    let document_cookie: String = aeval_async(&page, "document.cookie").await;
    assert_eq!(document_cookie, "sessionid=rotated");
}

// `test_cookie_survives_auto_followed_redirect` stays pytest-only: it asserts that *httpx's
// own* internal redirect follow (`AsyncPage`'s real `httpx.AsyncClient`) reseeds the Cookie
// header on each hop from its jar (see `fetch.py`'s `_do_fetch` comment on
// `_redirect_headers`) -- behavior specific to that concrete `FetchBackend` implementation, not
// to the page or to the generic `FetchBackend` trait `MockFetchBackend` stands in
// for here. `MockFetchBackend` has no redirect-following HTTP client of its own to reseed.

/// `http://localhost` counts as a secure connection, as in Chrome, so a `Secure` cookie sticks.
#[tokio::test]
async fn secure_cookie_sticks_on_http_localhost() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(&page, &mock, "<p></p>").await;
    common::arun_async(&page, "document.cookie = 'a=1; Secure'").await;
    let document_cookie: String = aeval_async(&page, "document.cookie").await;
    assert_eq!(document_cookie, "a=1");
}

/// A cacheable response stays in Servo's HTTP cache within a page, as in a browser, but a new
/// page's request reaches the backend again: a mock from an earlier test must not answer it.
#[tokio::test]
async fn a_new_page_starts_with_an_empty_http_cache() {
    let url = "http://localhost/cached";
    let mock = MockFetchBackend::new();
    mock.html(BLANK_URL, "");
    mock.reply(url, 200, &[("cache-control", "max-age=3600")], b"ok");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false, true);
    let fetch_twice = format!("fetch('{url}').then(() => fetch('{url}')).then(r => r.text())");
    let hits = || mock.requests().iter().filter(|r| r.url == url).count();

    let first = browser.new_page(BLANK_URL).await.unwrap();
    let _: String = aeval_async(&first, &fetch_twice).await;
    assert_eq!(
        hits(),
        1,
        "the second fetch within a page comes from the cache"
    );
    drop(first);

    let second = browser.new_page(BLANK_URL).await.unwrap();
    let _: String = aeval_async(&second, &format!("fetch('{url}').then(r => r.text())")).await;
    assert_eq!(hits(), 2, "a new page's fetch reaches the backend");
}
