//! That Servo's fetch rules (redirects, CORS, preflight, cookies, abort) run over the fetch
//! backend's requests and responses. The rules themselves are Servo's, covered by its WPT run.
//! The page is at `http://app.example.com/`.

mod common;

use common::EvalExt;
use common::fetch_mock::{MockFetchBackend, page_with_mock};
use serde_json::Value;

const SAME: &str = "http://app.example.com";
const OTHER: &str = "http://api.example.com";

/// What `fetch(url, init)` settles to: the response summary, or `rejected:<error name>`.
fn outcome(mock: &MockFetchBackend, url: &str, init: &str) -> Value {
    let page = page_with_mock(mock);
    page.eval_promise::<Value>(&format!(
        "fetch('{url}', {init}).then(
           r => ({{type: r.type, status: r.status, url: r.url, redirected: r.redirected}}),
           e => 'rejected:' + e.name,
         )"
    ))
}

#[test]
fn relative_urls_resolve_against_the_page() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/data", "here");
    let page = page_with_mock(&mock);
    assert_eq!(
        page.eval_promise::<String>("fetch('/data').then(r => r.text())"),
        "here"
    );
}

#[test]
fn redirect_follow_reports_the_chain() {
    let mock = MockFetchBackend::new();
    mock.redirect("http://app.example.com/old", "/new");
    mock.text("http://app.example.com/new", "moved");
    let seen = outcome(&mock, "/old", "{}");
    assert_eq!(seen["url"], "http://app.example.com/new");
    assert_eq!(seen["redirected"], true);
    assert_eq!(mock.requests().len(), 2, "one backend call per hop");
}

#[test]
fn cors_response_allowing_another_origin_rejects() {
    let mock = MockFetchBackend::new();
    mock.reply(
        &format!("{OTHER}/b"),
        200,
        &[("access-control-allow-origin", "https://x.test")],
        b"b",
    );
    assert_eq!(
        outcome(&mock, &format!("{OTHER}/b"), "{}"),
        "rejected:TypeError"
    );
}

#[test]
fn origin_is_sent_on_cross_origin_and_on_same_origin_writes_only() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/a", "a");
    mock.text("http://api.example.com/b", "b");
    outcome(&mock, "/a", "{}");
    assert_eq!(mock.last_request().header("origin"), None);
    outcome(&mock, "/a", "{method: 'POST', body: 'x'}");
    assert_eq!(mock.last_request().header("origin"), Some(SAME));
    outcome(&mock, &format!("{OTHER}/b"), "{}");
    assert_eq!(mock.last_request().header("origin"), Some(SAME));
}

#[test]
fn referer_is_the_page_unless_the_request_drops_it() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/a", "a");
    outcome(&mock, "/a", "{}");
    assert_eq!(
        mock.last_request().header("referer"),
        Some("http://app.example.com/")
    );
    outcome(&mock, "/a", "{referrer: ''}");
    assert_eq!(mock.last_request().header("referer"), None);
}

#[test]
fn a_custom_header_cross_origin_is_preflighted() {
    let mock = MockFetchBackend::new();
    mock.text("http://api.example.com/b", "b");
    outcome(
        &mock,
        "http://api.example.com/b",
        "{headers: {'X-Custom': '1'}}",
    );
    let methods: Vec<_> = mock.requests().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["OPTIONS", "GET"]);
    let preflight = &mock.requests()[0];
    assert_eq!(
        preflight.header("access-control-request-headers"),
        Some("x-custom")
    );
}

#[test]
fn credentials_decide_whether_cookies_travel() {
    let rt_cookie = |init: &str, url: &str| {
        let mock = MockFetchBackend::new();
        mock.reply(
            url,
            200,
            &[
                ("set-cookie", "s=1; Path=/"),
                ("access-control-allow-origin", "http://app.example.com"),
                ("access-control-allow-credentials", "true"),
            ],
            b"",
        );
        let page = page_with_mock(&mock);
        page.run("document.cookie = 'c=1; path=/'");
        let stored = page.eval_promise::<String>(&format!(
            "fetch('{url}', {init}).then(() => document.cookie)"
        ));
        (
            mock.last_request().header("cookie").map(str::to_owned),
            stored,
        )
    };
    let url = "http://app.example.com/a";
    assert_eq!(
        rt_cookie("{}", url),
        (Some("c=1".into()), "c=1; s=1".into())
    );
    assert_eq!(
        rt_cookie("{credentials: 'omit'}", url),
        (None, "c=1".into())
    );
}

#[test]
fn blob_file_and_form_data_bodies_keep_their_bytes() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/up", "ok");
    let page = page_with_mock(&mock);
    page.eval_promise::<String>(
        "fetch('/up', {method: 'POST', body: new Blob(['abc'], {type: 'text/x-t'})}).then(r => r.text())",
    );
    let blob = mock.last_request();
    assert_eq!(
        (blob.body.as_slice(), blob.header("content-type")),
        (&b"abc"[..], Some("text/x-t"))
    );

    page.eval_promise::<String>(
        "(() => { const f = new FormData(); f.append('k', 'v');
           f.append('up', new File(['bytes'], 'f.txt', {type: 'text/plain'}));
           return fetch('/up', {method: 'POST', body: f}).then(r => r.text()); })()",
    );
    let form = mock.last_request();
    let text = String::from_utf8_lossy(&form.body);
    assert!(
        form.header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    assert!(
        text.contains("name=\"k\"")
            && text.contains("filename=\"f.txt\"")
            && text.contains("bytes"),
        "{text}"
    );
}

/// A POST init whose `ReadableStream` body yields its second chunk only after a timer.
const STREAM_POST_INIT: &str = "{method: 'POST', duplex: 'half', body: new ReadableStream({
       start(c) { c.enqueue(new TextEncoder().encode('one,')); },
       async pull(c) {
         await new Promise(r => setTimeout(r, 10));
         c.enqueue(new TextEncoder().encode('two'));
         c.close();
       },
     })}";

#[test]
fn readable_stream_body_reaches_the_backend_whole() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/up", "ok");
    let page = page_with_mock(&mock);
    page.eval_promise::<String>(&format!(
        "fetch('/up', {STREAM_POST_INIT}).then(r => r.text())"
    ));
    assert_eq!(mock.last_request().body, b"one,two");
}

#[test]
fn readable_stream_body_that_errors_fails_the_fetch_unsent() {
    let mock = MockFetchBackend::new();
    mock.text("http://app.example.com/up", "ok");
    assert_eq!(
        outcome(
            &mock,
            "/up",
            "{method: 'POST', duplex: 'half', body: new ReadableStream({
               pull(c) { c.error(new Error('broken')); },
             })}"
        ),
        "rejected:TypeError"
    );
    assert!(mock.requests().is_empty());
}

#[test]
fn readable_stream_body_cannot_follow_a_307() {
    // The stream is gone once sent, so fetch cannot replay it to the new location.
    let mock = MockFetchBackend::new();
    mock.reply(
        "http://app.example.com/old",
        307,
        &[("location", "/new")],
        b"",
    );
    mock.text("http://app.example.com/new", "ok");
    assert_eq!(
        outcome(&mock, "/old", STREAM_POST_INIT),
        "rejected:TypeError"
    );
}

#[test]
fn abort_between_redirect_hops_rejects() {
    let mock = MockFetchBackend::new();
    mock.redirect("http://app.example.com/old", "/slow");
    mock.hang("http://app.example.com/slow");
    let page = page_with_mock(&mock);
    let name = page.eval_promise::<String>(
        "(async () => {
           const c = new AbortController();
           const p = fetch('/old', {signal: c.signal}).then(() => 'resolved', e => e.name);
           await new Promise(r => setTimeout(r, 20));
           c.abort();
           return await p;
         })()",
    );
    assert_eq!(name, "AbortError");
    assert_eq!(
        mock.aborted().len(),
        1,
        "the second hop was cancelled on the wire"
    );
}
