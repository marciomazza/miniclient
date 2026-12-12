//! `Element` actions as user input: trusted events, focus and Servo's native activation.
#![allow(clippy::unwrap_used)]

use crate::common;

use _miniclient::browser::Page;
use _miniclient::runtime::{EvalError, Wait};
use common::fetch_mock::{MockFetchBackend, blank_page, open};
use common::{decode_outcome, js_error};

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
    assert_eq!(seen, trusted(&types));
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
async fn click_on_a_checked_radio_fires_no_input_or_change() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' type='radio' checked>").await;
    record(&page, &["click", "input", "change"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["click:true"]);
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

const REVEALED_BY_HAS_HTML: &str = "<style>
      #target { display: none }
      div:has(.on) #target { display: block; margin: 50px }
    </style>
    <div><span id='flag'></span><input id='target'></div>";

/// Turns on the `:has()` rule that shows `#target`, whose hidden style a click has computed, with
/// no eval after it to refresh the style.
async fn reveal_target(page: &Page) {
    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();
    page.eval(
        "document.querySelector('#flag').className = 'on'; void 0".into(),
        Wait::None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn click_lands_inside_an_element_a_has_rule_just_revealed() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, REVEALED_BY_HAS_HTML).await;
    page.eval(
        "document.querySelector('#target')
           .addEventListener('click', e => window.at = [e.clientX, e.clientY]); void 0"
            .into(),
        Wait::None,
    )
    .await
    .unwrap();
    let target = page.find("#target", None).await.unwrap().unwrap();
    reveal_target(&page).await;

    target.click().await.unwrap();

    // An element with no box is clicked at the viewport's corner.
    let (x, y): (f64, f64) = eval(&page, "at").await;
    assert!(x > 50.0 && y > 50.0, "clicked at {x}, {y}");
}

#[tokio::test]
async fn fill_types_into_an_element_a_has_rule_just_revealed() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, REVEALED_BY_HAS_HTML).await;
    let target = page.find("#target", None).await.unwrap().unwrap();
    reveal_target(&page).await;

    target.fill("new").await.unwrap();

    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "new");
}

#[tokio::test]
async fn type_and_a_date_fill_focus_an_element_a_has_rule_just_revealed() {
    let mock = MockFetchBackend::new();
    let date_html = REVEALED_BY_HAS_HTML.replace("<input ", "<input type='date' ");
    for (html, value) in [(REVEALED_BY_HAS_HTML, "new"), (&date_html, "2026-12-11")] {
        let page = page_with(&mock, html).await;
        let target = page.find("#target", None).await.unwrap().unwrap();
        reveal_target(&page).await;

        if html == REVEALED_BY_HAS_HTML {
            target.r#type(value).await.unwrap();
        } else {
            target.fill(value).await.unwrap();
        }

        let seen: (String, String) = eval(
            &page,
            "[document.activeElement.id, document.querySelector('#target').value]",
        )
        .await;
        assert_eq!(seen, ("target".into(), value.into()), "{html}");
    }
}

#[tokio::test]
async fn fill_trims_the_white_space_a_script_trims() {
    let mock = MockFetchBackend::new();
    let html = "<input id='number' type='number'><input id='date' type='date'>";
    let page = page_with(&mock, html).await;
    let number = page.find("#number", None).await.unwrap().unwrap();
    let date = page.find("#date", None).await.unwrap().unwrap();

    // U+FEFF is white space to JavaScript, and U+0085 is not.
    number.fill("\u{FEFF}12").await.unwrap();
    date.fill("\u{FEFF}2026-12-11").await.unwrap();
    let value: String = eval(&page, "document.querySelector('#date').value").await;
    assert_eq!(value, "2026-12-11");
    let (_, message, _) = js_error(number.fill("\u{85}12").await.map(|()| None));
    assert_eq!(message, "Cannot type text into input[type=number]");
    let (_, message, _) = js_error(date.fill("\u{85}2026-12-12").await.map(|()| None));
    assert_eq!(message, "Malformed value");
}

#[tokio::test]
async fn fill_rejects_an_element_with_no_box() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' style='display: none'>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    let (name, message, _) = js_error(target.fill("x").await.map(|()| None));
    assert_eq!(
        (name.as_str(), message.as_str()),
        ("Error", "Element is not visible")
    );
}

#[tokio::test]
async fn fill_rejects_text_in_a_number_input() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' type='number'>").await;
    let target = page.find("#target", None).await.unwrap().unwrap();

    for text in ["abc", "1e", "0x", "Infinity2", "inf", "nan"] {
        let (_, message, _) = js_error(target.fill(text).await.map(|()| None));
        assert_eq!(
            message, "Cannot type text into input[type=number]",
            "{text}"
        );
    }
    for number in [" 12.5 ", "-1e3", ".5", "0x1F", "-Infinity"] {
        target.fill(number).await.unwrap();
    }
}

#[tokio::test]
async fn fill_on_a_removed_element_fails() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.eval("this.remove()").await.unwrap();

    let (_, message, _) = js_error(target.fill("x").await.map(|()| None));
    assert!(message.starts_with("Element not found"), "{message}");
    let (_, message, _) = js_error(target.r#type("x").await.map(|()| None));
    assert!(message.starts_with("Element not found"), "{message}");
}

#[tokio::test]
async fn click_on_a_scrolled_page_lands_on_the_element() {
    let mock = MockFetchBackend::new();
    let page = page_with(
        &mock,
        "<div style='height: 3000px'></div><button id='target'>Go</button>",
    )
    .await;
    page.eval(
        "scrollTo(0, 2500);
         document.querySelector('#target').addEventListener('click', e =>
           window.hit = [document.elementFromPoint(e.clientX, e.clientY).id, scrollY]);
         void 0"
            .into(),
        Wait::None,
    )
    .await
    .unwrap();

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.click().await.unwrap();

    let hit: (String, f64) = eval(&page, "hit").await;
    assert_eq!(hit.0, "target");
    assert!(hit.1 > 0.0, "the page did not scroll");
}

fn trusted(types: &[&str]) -> Vec<String> {
    types.iter().map(|t| format!("{t}:true")).collect()
}

const FILL_EVENTS: [&str; 5] = ["focus", "beforeinput", "input", "change", "blur"];

#[tokio::test]
async fn fill_types_into_a_text_input_and_blurs_it() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' value='old'>").await;
    record(&page, &FILL_EVENTS).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.fill("new").await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, trusted(&FILL_EVENTS));
    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "new");
    let focused: String = eval(&page, "document.activeElement.tagName").await;
    assert_eq!(focused, "BODY");
}

#[tokio::test]
async fn fill_types_into_a_textarea_and_blurs_it() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<textarea id='target'>old</textarea>").await;
    record(&page, &FILL_EVENTS).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.fill("new\nlines").await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, trusted(&FILL_EVENTS));
    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "new\nlines");
}

#[tokio::test]
async fn fill_with_an_empty_value_deletes_the_text() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' value='old'>").await;
    record(&page, &["input", "change"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.fill("").await.unwrap();

    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "");
    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["input:true", "change:true"]);
}

#[tokio::test]
async fn a_textarea_commits_a_fill_only_once() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<textarea id='target'></textarea>").await;
    record(&page, &["change"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.fill("new").await.unwrap();
    target.eval("this.focus(); this.blur()").await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["change:true"]);
}

const TEXT_CONTROLS: [&str; 2] = ["<input id='target'>", "<textarea id='target'></textarea>"];

#[tokio::test]
async fn fill_with_an_empty_value_into_an_empty_control_fires_nothing() {
    let mock = MockFetchBackend::new();
    for html in TEXT_CONTROLS {
        let page = page_with(&mock, html).await;
        record(&page, &["input", "change"]).await;

        let target = page.find("#target", None).await.unwrap().unwrap();
        target.fill("").await.unwrap();

        let seen: Vec<String> = eval(&page, "seen").await;
        assert!(seen.is_empty(), "{html}: {seen:?}");
    }
}

#[tokio::test]
async fn fill_with_the_current_value_fires_input_but_no_change() {
    let mock = MockFetchBackend::new();
    for html in [
        "<input id='target' value='old'>",
        "<textarea id='target'>old</textarea>",
    ] {
        let page = page_with(&mock, html).await;
        record(&page, &["input", "change"]).await;

        let target = page.find("#target", None).await.unwrap().unwrap();
        target.fill("old").await.unwrap();

        let seen: Vec<String> = eval(&page, "seen").await;
        assert_eq!(seen, ["input:true"], "{html}");
    }
}

#[tokio::test]
async fn typing_then_deleting_it_fires_no_change_on_blur() {
    let mock = MockFetchBackend::new();
    for html in TEXT_CONTROLS {
        let page = page_with(&mock, html).await;
        record(&page, &["input", "change"]).await;

        let target = page.find("#target", None).await.unwrap().unwrap();
        // U+E003 is WebDriver's Backspace.
        target.r#type("a\u{E003}").await.unwrap();
        target.eval("this.blur()").await.unwrap();

        let seen: Vec<String> = eval(&page, "seen").await;
        assert_eq!(seen, ["input:true", "input:true"], "{html}");
    }
}

#[tokio::test]
async fn a_focus_event_from_the_page_keeps_the_typed_change() {
    let mock = MockFetchBackend::new();
    for html in TEXT_CONTROLS {
        let page = page_with(&mock, html).await;
        record(&page, &["change"]).await;

        let target = page.find("#target", None).await.unwrap().unwrap();
        target.r#type("a").await.unwrap();
        target
            .eval("this.dispatchEvent(new FocusEvent('focus')); this.blur()")
            .await
            .unwrap();

        let seen: Vec<String> = eval(&page, "seen").await;
        assert_eq!(seen, ["change:true"], "{html}");
    }
}

#[tokio::test]
async fn fill_sets_a_date_or_color_and_dispatches_input_and_change() {
    let mock = MockFetchBackend::new();
    for (kind, value) in [("date", "2026-12-11"), ("color", "#336699")] {
        let html = format!("<input id='target' type='{kind}'>");
        let page = page_with(&mock, &html).await;
        record(&page, &["input", "change"]).await;

        let target = page.find("#target", None).await.unwrap().unwrap();
        target.fill(value).await.unwrap();

        let current: String = eval(&page, "document.querySelector('#target').value").await;
        assert_eq!(current, value);
        let seen: Vec<String> = eval(&page, "seen").await;
        assert_eq!(seen, ["input:false", "change:false"], "{kind}");
    }
}

#[tokio::test]
async fn fill_rejects_a_malformed_color() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target' type='color'>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    let (_, message, _) = js_error(target.fill("blue").await.map(|()| None));
    assert_eq!(message, "Malformed value");
}

#[tokio::test]
async fn an_action_the_page_refuses_still_waits_for_the_page_to_settle() {
    let mock = MockFetchBackend::new();
    let html = r#"<input id='target' type='color'
                    onfocus="setTimeout(() => this.dataset.settled = 1, 100)">"#;
    let page = page_with(&mock, html).await;
    let target = page.find("#target", None).await.unwrap().unwrap();

    let (_, message, _) = js_error(target.fill("blue").await.map(|()| None));

    assert_eq!(message, "Malformed value");
    assert_eq!(target.attr("data-settled").await.unwrap(), Some("1".into()));
}

#[tokio::test]
async fn fill_rejects_what_takes_no_text() {
    let mock = MockFetchBackend::new();
    let page = page_with(
        &mock,
        "<input id='box' type='checkbox'><select id='pick'><option>a</option></select>
         <input id='off' disabled>
         <fieldset disabled><input id='fenced'><textarea id='fenced-area'></textarea></fieldset>",
    )
    .await;

    for (selector, expected) in [
        ("#box", r#"Input of type "checkbox" cannot be filled"#),
        ("#pick", "Element is not an <input> or <textarea> element"),
        ("#off", "Element is not editable"),
        ("#fenced", "Element is not editable"),
        ("#fenced-area", "Element is not editable"),
    ] {
        let target = page.find(selector, None).await.unwrap().unwrap();
        let (_, message, _) = js_error(target.fill("x").await.map(|()| None));
        assert_eq!(message, expected, "{selector}");
    }
}

#[tokio::test]
async fn type_presses_a_trusted_key_per_character() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;
    record(&page, &["keydown", "keypress", "input", "keyup", "change"]).await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    target.r#type("bc").await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    let key = ["keydown", "keypress", "input", "keyup"];
    assert_eq!(seen, trusted(&key.repeat(2)));
    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "bc");
}

#[tokio::test]
async fn type_starts_at_the_beginning_of_an_unfocused_input() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;
    let target = page.find("#target", None).await.unwrap().unwrap();
    // fill leaves the caret at the end, then blurs.
    target.fill("bc").await.unwrap();

    target.r#type("a").await.unwrap();
    // Already focused, so the caret stays where typing left it.
    target.r#type("x").await.unwrap();

    let value: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(value, "axbc");
}

const SELECT_HTML: &str = "<select id='target'>
      <option value='r'>Red</option><option value='g' selected>Green</option>
      <option value='b'>Blue</option></select>
    <select id='many' multiple>
      <option value='r' selected>Red</option><option value='g'>Green</option>
      <option value='b'>Blue</option></select>";

#[tokio::test]
async fn select_option_picks_by_value_or_label_and_dispatches_input_and_change() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, SELECT_HTML).await;
    record(&page, &["input", "change"]).await;
    let target = page.find("#target", None).await.unwrap().unwrap();

    assert_eq!(target.select_option(&["b".into()]).await.unwrap(), ["b"]);
    assert_eq!(target.select_option(&["Red".into()]).await.unwrap(), ["r"]);

    let current: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(current, "r");
    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["input:false", "change:false"].repeat(2));
}

#[tokio::test]
async fn select_option_replaces_the_selection_of_a_multiple_select() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, SELECT_HTML).await;
    let many = page.find("#many", None).await.unwrap().unwrap();

    let picked = many
        .select_option(&["Blue".into(), "g".into()])
        .await
        .unwrap();

    assert_eq!(picked, ["g", "b"]);
    let selected: Vec<String> = eval(
        &page,
        "[...document.querySelector('#many').selectedOptions].map(o => o.value)",
    )
    .await;
    assert_eq!(selected, ["g", "b"]);
}

#[tokio::test]
async fn select_option_rejects_what_it_cannot_select() {
    let mock = MockFetchBackend::new();
    let html = format!(
        "{SELECT_HTML}<input id='text'>
         <select id='off' disabled><option>a</option></select>
         <select id='gray'><option>a</option><option disabled>b</option></select>
         <fieldset disabled><select id='fenced'><option>a</option></select></fieldset>
         <select id='grouped'><option>a</option><optgroup disabled><option>b</option></optgroup>
         </select>"
    );
    let page = page_with(&mock, &html).await;

    for (selector, value, expected) in [
        ("#text", "a", "Element is not a <select> element"),
        ("#target", "Purple", "Options not found: Purple"),
        ("#many", "Purple", "Options not found: Purple"),
        ("#off", "a", "Element is not enabled"),
        ("#gray", "b", "Option being selected is not enabled"),
        ("#fenced", "a", "Element is not enabled"),
        ("#grouped", "b", "Option being selected is not enabled"),
    ] {
        let target = page.find(selector, None).await.unwrap().unwrap();
        let (_, message, _) = js_error(target.select_option(&[value.into()]).await.map(|_| None));
        assert_eq!(message, expected, "{selector}");
    }
    let current: String = eval(&page, "document.querySelector('#target').value").await;
    assert_eq!(current, "g", "a failed select keeps the selection");
}

#[tokio::test]
async fn trigger_builds_the_event_class_its_type_calls_for() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;
    page.eval(
        "window.seen = [];
         for (const type of ['keydown', 'click', 'made-up']) {
           document.querySelector('#target').addEventListener(type, e =>
             seen.push([e.constructor.name, e.key ?? null, e.clientX ?? null, e.bubbles]));
         }"
        .into(),
        Wait::None,
    )
    .await
    .unwrap();
    let target = page.find("#target", None).await.unwrap().unwrap();

    let key = serde_json::json!({"key": "Enter"});
    target.trigger("keydown", Some(&key)).await.unwrap();
    let point = serde_json::json!({"clientX": 5, "bubbles": true});
    target.trigger("click", Some(&point)).await.unwrap();
    target.trigger("made-up", None).await.unwrap();

    let seen: Vec<(String, Option<String>, Option<f64>, bool)> = eval(&page, "seen").await;
    assert_eq!(
        seen,
        [
            ("KeyboardEvent".into(), Some("Enter".into()), None, false),
            ("MouseEvent".into(), None, Some(5.0), true),
            ("Event".into(), None, None, true),
        ]
    );
}

#[tokio::test]
async fn trigger_rejects_an_init_its_event_class_cannot_take() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;
    let target = page.find("#target", None).await.unwrap().unwrap();

    let init = serde_json::json!({"relatedTarget": 5});
    let (name, message, _) = js_error(target.trigger("click", Some(&init)).await.map(|()| None));
    let construct_js = "new MouseEvent('click', {relatedTarget: 5})";
    let (thrown, thrown_message, _) = js_error(page.eval(construct_js.into(), Wait::None).await);
    assert_eq!(thrown, "TypeError");
    assert_eq!((name, message), (thrown, thrown_message));
    assert_eq!(eval::<i32>(&page, "1 + 1").await, 2);
}

/// Has the conversion of an event's init throw `VALUE`, through a member the init inherits.
const THROW_JS: &str = "Object.defineProperty(Object.prototype, 'bubbles', {
    configurable: true,
    get() { throw VALUE; },
});";

#[tokio::test]
async fn trigger_reports_a_thrown_value_as_an_eval_does() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<input id='target'>").await;
    let target = page.find("#target", None).await.unwrap().unwrap();

    let moody_js = "Object.defineProperty(new Error('m'), 'name', {
        get() { throw new Error('inner'); },
    })";
    for (value_js, name, message, text) in [
        ("42", None, None, "42"),
        ("{ message: 'm' }", None, Some("m"), "[object Object]"),
        (
            "new RangeError('m')",
            Some("RangeError"),
            Some("m"),
            "RangeError: m",
        ),
        (moody_js, None, Some("m"), "uncaught exception"),
        (
            "{ toString() { throw 1; } }",
            None,
            None,
            "uncaught exception",
        ),
    ] {
        let throw_js = THROW_JS.replace("VALUE", &format!("({value_js})"));
        page.eval(throw_js, Wait::None).await.unwrap();
        let init = serde_json::json!({});
        let Err(EvalError::Js(error)) = target.trigger("x", Some(&init)).await else {
            panic!("{value_js} must fail the trigger");
        };
        let thrown = (error.name.as_deref(), error.message.as_deref());
        assert_eq!(thrown, (name, message), "{value_js}");
        assert_eq!(error.exception_message, text, "{value_js}");
        assert_eq!(eval::<i32>(&page, "1 + 1").await, 2, "{value_js}");
    }
}

const FORM_HTML: &str = "<form action='/save' method='post'><input name='x' required></form>";

/// Records the `invalid` and `submit` events of the form of [`FORM_HTML`] in `window.seen`.
async fn record_submission(page: &Page, on_submit_js: &str) {
    let js = format!(
        "window.seen = [];
         document.querySelector('input').addEventListener('invalid', () => seen.push('invalid'));
         document.querySelector('form').addEventListener('submit', event => {{
           seen.push(`${{event.constructor.name}}:${{event.isTrusted}}`);
           {on_submit_js}
         }});"
    );
    page.eval(js, Wait::None).await.unwrap();
}

#[tokio::test]
async fn request_submit_on_an_invalid_form_fires_invalid_and_does_not_submit() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, FORM_HTML).await;
    record_submission(&page, "").await;
    let requests = mock.requests().len();

    let form = page.find("form", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["invalid"]);
    assert_eq!(mock.requests().len(), requests);
}

#[tokio::test]
async fn request_submit_stopped_by_prevent_default_does_not_navigate() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, FORM_HTML).await;
    record_submission(&page, "event.preventDefault();").await;
    let requests = mock.requests().len();
    page.find("input", None)
        .await
        .unwrap()
        .unwrap()
        .fill("1")
        .await
        .unwrap();

    let form = page.find("form", None).await.unwrap().unwrap();
    form.request_submit().await.unwrap();

    let seen: Vec<String> = eval(&page, "seen").await;
    assert_eq!(seen, ["SubmitEvent:true"]);
    assert_eq!(mock.requests().len(), requests);
}

#[tokio::test]
async fn request_submit_rejects_what_is_not_a_form() {
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<div id='target'></div>").await;

    let target = page.find("#target", None).await.unwrap().unwrap();
    let (name, message, _) = js_error(target.request_submit().await.map(|()| None));
    assert_eq!(name, "Error");
    assert!(
        message.starts_with("requestSubmit() only works on <form> elements (handle "),
        "{message}"
    );
}

#[tokio::test]
async fn slowmo_holds_each_action_back() {
    // SAFETY: nextest runs each test in a process of its own, and Servo's threads start only
    // with the first page.
    unsafe { std::env::set_var("MINI_SLOWMO_MS", "300") };
    let mock = MockFetchBackend::new();
    let page = page_with(&mock, "<button id='target'>Go</button>").await;
    let button = page.find("#target", None).await.unwrap().unwrap();

    let started = std::time::Instant::now();
    button.click().await.unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(300));
}
