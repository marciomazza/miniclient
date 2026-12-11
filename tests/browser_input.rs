//! `Element` actions as user input: trusted events, focus and Servo's native activation.
#![allow(clippy::unwrap_used)]

mod common;

use _miniclient::browser::Page;
use _miniclient::runtime::Wait;
use common::decode_outcome;
use common::fetch_mock::{MockFetchBackend, blank_page, open};

async fn page_with(mock: &MockFetchBackend, html: &str) -> Page {
    let page = blank_page(mock).await;
    open(&page, mock, html).await;
    page
}

async fn eval<T: serde::de::DeserializeOwned>(page: &Page, src: &str) -> T {
    decode_outcome(page.eval(format!("{{ {src} }}"), Wait::None).await)
}

/// Records every event in `types` reaching `#target`, as `type:isTrusted`, in `window.seen`.
const RECORD_JS: &str = "
    window.seen = [];
    for (const type of TYPES) {
      document.querySelector('#target').addEventListener(type, e => seen.push(`${e.type}:${e.isTrusted}`));
    }";

async fn record(page: &Page, types: &[&str]) {
    let js = RECORD_JS.replace("TYPES", &serde_json::to_string(types).unwrap());
    page.eval(js, Wait::None).await.unwrap();
}

#[tokio::test]
async fn click_produces_the_trusted_pointer_and_mouse_sequence() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<button id='target'>Go</button>").await;
    // Servo fires each boundary pair, pointer then mouse, before the enter pair; Chrome fires
    // pointerover and pointerenter before mouseover.
    let types = [
        "pointerover",
        "mouseover",
        "pointerenter",
        "mouseenter",
        "pointermove",
        "mousemove",
        "pointerdown",
        "mousedown",
        "focus",
        "pointerup",
        "mouseup",
        "click",
    ];
    record(&page, &types).await;

    page.find("#target", None)
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    let expected: Vec<String> = types.iter().map(|t| format!("{t}:true")).collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn trigger_stays_an_untrusted_dispatch() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<button id='target'>Go</button>").await;
    record(&page, &["click", "mousedown"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.trigger("click", None).await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["click:false"]);
}

#[tokio::test]
async fn click_focuses_the_element() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    let focused: String = eval(&page, "document.activeElement.id").await;
    assert_eq!(focused, "target");
}

#[tokio::test]
async fn click_toggles_a_checkbox_with_trusted_input_and_change() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' type='checkbox'>").await;
    record(&page, &["input", "change"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    let checked: bool = eval(&page, "document.querySelector('#target').checked").await;
    assert!(checked);
    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["input:true", "change:true"]);
}

#[tokio::test]
async fn click_on_a_label_activates_its_control() {
    let mock = MockFetchBackend::new();
    let page = page_with(
        &mock,
        "<label for='box'>Accept</label><input id='box' type='checkbox'>",
    )
    .await;

    let label = page.find("label", None).await.unwrap().unwrap();
    label.click().await.unwrap();

    let checked: bool = eval(&page, "document.querySelector('#box').checked").await;
    assert!(checked);
}

#[tokio::test]
async fn click_on_a_link_follows_it() {
    let mock = MockFetchBackend::new();
    mock.html("http://localhost/next", "<p id='arrived'>next</p>");
    let page = page_with(&mock, "<a href='/next'>Next</a>").await;

    let link = page.find("a", None).await.unwrap().unwrap();
    link.click().await.unwrap();

    assert!(page.find("#arrived", None).await.unwrap().is_some());
}

#[tokio::test]
async fn click_on_a_submit_button_submits_its_form() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/save", "saved");
    let page = page_with(
        &mock,
        "<form action='/save' method='post'><input name='x' value='1'>
         <button name='go' value='yes'>Save</button></form>",
    )
    .await;

    let button = page.find("button", None).await.unwrap().unwrap();
    button.click().await.unwrap();

    let request = mock.last_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, "http://localhost/save");
    assert_eq!(request.body, b"x=1&go=yes");
}

#[tokio::test]
async fn click_reaches_an_element_covered_by_another() {
    let mock = MockFetchBackend::new();
    let page = page_with(
        &mock,
        "<button id='target'>Go</button>
         <div id='cover' style='position: fixed; inset: 0; background: white'></div>",
    )
    .await;
    page.eval(
        "window.clicked = [];
         for (const el of document.querySelectorAll('button, #cover')) {
           el.addEventListener('click', e => clicked.push(e.currentTarget.id));
         }"
        .into(),
        Wait::None,
    )
    .await
    .unwrap();

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    let clicked: Vec<String> = eval(&page, "clicked").await;
    assert_eq!(clicked, ["target"]);
}

#[tokio::test]
async fn click_on_a_hidden_element_still_reaches_it() {
    let mock = MockFetchBackend::new();
    let page = page_with(
        &mock,
        "<button id='target' style='display: none' onclick='this.dataset.clicked = 1'>Go</button>",
    )
    .await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    assert_eq!(target.attr("data-clicked").await.unwrap(), Some("1".into()));
}

#[tokio::test]
async fn click_on_a_removed_element_fails() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<button id='target'>Go</button>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.eval("this.remove()").await.unwrap();

    assert!(target.click().await.is_err());
}
