//! `browser::Page`/`browser::Element`'s read-only query surface and `eval()`'s completion-value
//! and global-scope semantics -- driven directly by `tokio::test`, no pyo3/Python involved.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use crate::common;

use _miniclient::browser::Page;
use _miniclient::runtime::{EvalError, Wait};
use common::fetch_mock::{MockFetchBackend, blank_page, open};
use common::{decode_outcome, js_error};

/// A fresh `Page` showing a document that holds `html`.
async fn page_with(html: &str) -> Page {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(&page, &mock, html).await;
    page
}

#[tokio::test]
async fn body_holds_the_document() {
    let page = page_with("<p id='msg'>hello</p>").await;
    let body = page.find("body", None).await.unwrap().unwrap();
    assert_eq!(body.inner_html().await.unwrap(), r#"<p id="msg">hello</p>"#);
}

#[tokio::test]
async fn find_returns_none_for_missing() {
    let page = page_with("<p>hi</p>").await;
    assert!(page.find("#does-not-exist", None).await.unwrap().is_none());
}

#[tokio::test]
async fn element_outer_html_and_text_content() {
    let page = page_with("<div id='d'><span>inner</span> text</div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    assert_eq!(
        d.html().await.unwrap(),
        r#"<div id="d"><span>inner</span> text</div>"#
    );
    assert_eq!(d.text().await.unwrap(), "inner text");
}

#[tokio::test]
async fn element_eval_returns_completion_value_of_last_statement() {
    let page = page_with("<div id='d'></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let v: i64 = decode_outcome(d.eval("1; 2; 3").await);
    assert_eq!(v, 3);
}

#[tokio::test]
async fn element_eval_awaits_a_promise() {
    let page = page_with("<div id='d'></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let id: String = decode_outcome(d.eval("Promise.resolve(this.id)").await);
    assert_eq!(id, "d");
}

#[tokio::test]
async fn page_eval_returns_completion_value_and_awaits_a_promise() {
    let page = blank_page(&MockFetchBackend::new()).await;
    let v: i64 = decode_outcome(page.eval("1; 2; 3".into(), Wait::Promise).await);
    assert_eq!(v, 3);
    let v: i64 = decode_outcome(
        page.eval("1; Promise.resolve(3)".into(), Wait::Promise)
            .await,
    );
    assert_eq!(v, 3);
}

#[tokio::test]
async fn page_eval_declarations_persist_on_global_scope() {
    let page = blank_page(&MockFetchBackend::new()).await;
    page.eval("var x = 1".into(), Wait::Promise).await.unwrap();
    let x: i64 = decode_outcome(page.eval("x".into(), Wait::Promise).await);
    assert_eq!(x, 1);
}

#[tokio::test]
async fn page_eval_allows_implicit_global_assignment() {
    let page = blank_page(&MockFetchBackend::new()).await;
    page.eval("undeclaredGlobal = 1".into(), Wait::Promise)
        .await
        .unwrap();
    let v: i64 = decode_outcome(page.eval("undeclaredGlobal".into(), Wait::Promise).await);
    assert_eq!(v, 1);
}

/// Unlike the top-level `Page::eval()`, `Element::eval()` runs inside a strict-mode function
/// (see `browser::element_js`), so an undeclared assignment throws instead of creating a global.
#[tokio::test]
async fn element_eval_blocks_implicit_global_assignment() {
    let page = page_with("<div id='d'></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let err = d.eval("undeclaredGlobal = 1").await.unwrap_err();
    assert!(format!("{err:?}").contains("undeclaredGlobal"));
}

#[tokio::test]
async fn element_parent_walks_up_the_tree() {
    let page = page_with("<div id='d'><span id='s'>hi</span></div>").await;
    let s = page.find("#s", None).await.unwrap().unwrap();
    let parent = s.parent().await.unwrap().expect("span has a parent");
    assert_eq!(parent.attr("id").await.unwrap(), Some("d".to_string()));
}

/// `<html>`'s parent is the document node, not an `Element`, so `parentElement` is `null`.
#[tokio::test]
async fn element_parent_is_none_for_root_html_element() {
    let page = blank_page(&MockFetchBackend::new()).await;
    let html = page.find("html", None).await.unwrap().unwrap();
    assert!(html.parent().await.unwrap().is_none());
}

#[tokio::test]
async fn find_all_returns_every_match_in_order() {
    let page = page_with("<ul><li>a</li><li>b</li><li>c</li></ul>").await;
    let items = page.find_all("li", None).await.unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].text().await.unwrap(), "a");
    assert_eq!(items[1].text().await.unwrap(), "b");
    assert_eq!(items[2].text().await.unwrap(), "c");
}

#[tokio::test]
async fn find_all_is_empty_for_no_matches() {
    let page = page_with("<div>no items</div>").await;
    assert!(page.find_all("li", None).await.unwrap().is_empty());
}

#[tokio::test]
async fn find_with_text_filters_matches() {
    let page = page_with("<ul><li>apple</li><li>banana</li><li>apricot</li></ul>").await;

    // No filter: first match wins.
    let el = page.find("li", None).await.unwrap().unwrap();
    assert_eq!(el.text().await.unwrap(), "apple");

    // Substring matches multiple: first one wins.
    let el = page.find("li", Some("ap")).await.unwrap().unwrap();
    assert_eq!(el.text().await.unwrap(), "apple");

    // Substring matches a single, non-first element.
    let el = page.find("li", Some("banana")).await.unwrap().unwrap();
    assert_eq!(el.text().await.unwrap(), "banana");

    // Substring matches nothing.
    assert!(page.find("li", Some("xyz")).await.unwrap().is_none());
}

#[tokio::test]
async fn find_all_with_text_filters_every_match() {
    let page = page_with("<ul><li>apple</li><li>banana</li><li>apricot</li></ul>").await;

    let all = page.find_all("li", None).await.unwrap();
    let texts: Vec<String> = collect_texts(&all).await;
    assert_eq!(texts, vec!["apple", "banana", "apricot"]);

    let some = page.find_all("li", Some("ap")).await.unwrap();
    let texts: Vec<String> = collect_texts(&some).await;
    assert_eq!(texts, vec!["apple", "apricot"]);

    assert!(page.find_all("li", Some("xyz")).await.unwrap().is_empty());
}

#[tokio::test]
async fn find_all_with_text_answers_in_document_order_within_its_root() {
    let html = "<p>a1</p><div id='d'><p>a2</p><span><p>a3</p></span><p>b</p></div><p>a4</p>";
    let page = page_with(html).await;
    let d = page.find("#d", None).await.unwrap().unwrap();

    let all = page.find_all("p", Some("a")).await.unwrap();
    assert_eq!(collect_texts(&all).await, vec!["a1", "a2", "a3", "a4"]);
    let inside = d.find_all("p", Some("a")).await.unwrap();
    assert_eq!(collect_texts(&inside).await, vec!["a2", "a3"]);
    let first = d.find("p", Some("a")).await.unwrap().unwrap();
    assert_eq!(first.text().await.unwrap(), "a2");
}

#[tokio::test]
async fn attr_is_the_attribute_as_written() {
    let page = page_with("<input id='a' disabled=''><input id='b' disabled='x'>").await;
    let a = page.find("#a", None).await.unwrap().unwrap();
    let b = page.find("#b", None).await.unwrap().unwrap();

    assert_eq!(a.attr("disabled").await.unwrap().as_deref(), Some(""));
    assert_eq!(b.attr("disabled").await.unwrap().as_deref(), Some("x"));
    assert_eq!(a.attr("readonly").await.unwrap(), None);
}

async fn collect_texts(els: &[_miniclient::browser::Element]) -> Vec<String> {
    let mut out = Vec::with_capacity(els.len());
    for el in els {
        out.push(el.text().await.unwrap());
    }
    out
}

#[tokio::test]
async fn element_find_returns_descendant_scoped_to_itself() {
    let page = page_with("<div id='d'><p id='msg'>hello</p></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let el = d.find("#msg", None).await.unwrap().unwrap();
    assert_eq!(el.inner_html().await.unwrap(), "hello");
}

#[tokio::test]
async fn element_find_ignores_matches_outside_itself() {
    let page = page_with("<div id='d'><p class='x'>inside</p></div><p class='x'>outside</p>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let items = d.find_all(".x", None).await.unwrap();
    assert_eq!(collect_texts(&items).await, vec!["inside"]);
}

#[tokio::test]
async fn element_find_returns_none_for_missing() {
    let page = page_with("<div id='d'><p>hi</p></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    assert!(d.find("#does-not-exist", None).await.unwrap().is_none());
}

#[tokio::test]
async fn element_find_all_scoped_returns_elements_in_order() {
    let page = page_with("<ul id='list'><li>a</li><li>b</li></ul>").await;
    let ul = page.find("#list", None).await.unwrap().unwrap();
    let items = ul.find_all("li", None).await.unwrap();
    assert_eq!(collect_texts(&items).await, vec!["a", "b"]);
}

#[tokio::test]
async fn element_find_returns_a_form_element() {
    let page = page_with("<div id='d'><form id='f'></form></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    let form = d.find("form", None).await.unwrap().unwrap();
    assert_eq!(form.tag_name().await.unwrap(), "FORM");
}

fn assert_not_found<T>(outcome: Result<T, EvalError>) {
    let (name, message, _) = js_error(outcome.map(|_| None));
    assert_eq!(name, "Error");
    assert!(
        message.starts_with("Element not found (handle "),
        "{message}"
    );
}

#[tokio::test]
async fn element_removed_from_the_document_is_not_found() {
    let page = page_with("<div id='d'><p>hi</p></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    page.eval("document.getElementById('d').remove()".into(), Wait::None)
        .await
        .unwrap();

    assert_not_found(d.find("p", None).await);
    assert_not_found(d.find_all("p", None).await);
    assert_not_found(d.find("p", Some("hi")).await);
    assert_not_found(d.find_all("p", Some("hi")).await);
    assert_not_found(d.attr("id").await);
    assert_not_found(d.text().await);
    assert_not_found(d.tag_name().await);
    assert_not_found(d.inner_html().await);
    assert_not_found(d.html().await);
    assert_not_found(d.parent().await);
    assert_not_found(d.click().await);
}

#[tokio::test]
async fn element_of_an_earlier_document_is_not_found() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(&page, &mock, "<p>one</p>").await;
    let p = page.find("p", None).await.unwrap().unwrap();
    open(&page, &mock, "<p>two</p>").await;

    assert_not_found(p.find("b", None).await);
    assert_not_found(p.text().await);
}

fn assert_syntax_error<T>(outcome: Result<T, EvalError>) {
    let (name, message, _) = js_error(outcome.map(|_| None));
    assert_eq!(name, "SyntaxError");
    assert_eq!(message, "'p[' is an invalid selector");
}

#[tokio::test]
async fn invalid_selector_is_a_syntax_error() {
    let page = page_with("<div id='d'></div>").await;
    let d = page.find("#d", None).await.unwrap().unwrap();

    assert_syntax_error(page.find("p[", None).await);
    assert_syntax_error(page.find_all("p[", None).await);
    assert_syntax_error(page.find("p[", Some("hi")).await);
    assert_syntax_error(d.find("p[", None).await);
    assert_syntax_error(d.find_all("p[", None).await);
    assert_syntax_error(d.find_all("p[", Some("hi")).await);
}

#[tokio::test]
async fn find_in_a_document_without_a_root_matches_nothing() {
    let page = page_with("<p>hi</p>").await;
    page.eval("document.documentElement.remove()".into(), Wait::None)
        .await
        .unwrap();

    assert!(page.find("p", None).await.unwrap().is_none());
    assert!(page.find_all("p", None).await.unwrap().is_empty());
    assert!(page.find_all("p", Some("hi")).await.unwrap().is_empty());
}

/// The engine thread answers the request behind a registered function, so a query must not hold
/// it while the page answers.
#[tokio::test]
async fn query_answers_while_the_page_calls_a_rust_function() {
    let page = page_with("<p>hi</p>").await;
    let nap = |_| {
        std::thread::sleep(Duration::from_millis(10));
        serde_json::Value::Null
    };
    page.register_rust_function("nap".into(), Arc::new(nap))
        .await
        .unwrap();

    let calls = page.eval("for (let i = 0; i < 20; i++) nap();".into(), Wait::None);
    let found = page.find("p", None);
    let (calls, found) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(calls, found)
    })
    .await
    .expect("the query and the page must not wait on each other");

    calls.unwrap();
    assert!(found.unwrap().is_some());
}

#[tokio::test]
async fn closing_a_page_with_a_query_pending_leaves_other_pages_working() {
    let mock = MockFetchBackend::new();
    mock.hang("http://localhost/hang");
    let busy = blank_page(&mock).await;
    let other = blank_page(&mock).await;
    let body = busy.find("body", None).await.unwrap().unwrap();

    let request_js =
        "{ const xhr = new XMLHttpRequest(); xhr.open('GET', '/hang', false); xhr.send(); }";
    let blocked = busy.eval(request_js.into(), Wait::None);
    let pending = busy.find("body", None);
    let pending_text = busy.find("body", Some("hi"));
    let pending_attr = body.attr("id");
    let close = async {
        // The page is inside the request by now, with the query queued behind it.
        mock.wait_hanging(1);
        busy.close();
    };
    // Any call may fail or have answered just before the page closed.
    let _ = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(blocked, pending, pending_text, pending_attr, close)
    })
    .await
    .expect("a closed page answers its pending calls");

    assert!(other.find("body", None).await.unwrap().is_some());
    let fresh = blank_page(&mock).await;
    assert!(fresh.find("body", None).await.unwrap().is_some());
}

#[tokio::test]
async fn tag_name_is_upper_case_for_html_only() {
    let page = page_with("<svg><linearGradient></linearGradient></svg>").await;
    let svg = page.find("svg", None).await.unwrap().unwrap();
    let gradient = svg.find("linearGradient", None).await.unwrap().unwrap();
    let body = svg.parent().await.unwrap().unwrap();

    assert_eq!(body.tag_name().await.unwrap(), "BODY");
    assert_eq!(svg.tag_name().await.unwrap(), "svg");
    assert_eq!(gradient.tag_name().await.unwrap(), "linearGradient");
}

#[tokio::test]
async fn text_is_the_text_content_not_the_rendered_text() {
    let html =
        "<div id='d' style='display: none'>a<script>var x;</script><style>p {}</style>b</div>";
    let page = page_with(html).await;
    let d = page.find("#d", None).await.unwrap().unwrap();
    assert_eq!(d.text().await.unwrap(), "avar x;p {}b");
}
