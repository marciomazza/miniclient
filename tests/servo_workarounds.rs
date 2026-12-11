//! Regression tests for the Servo prefs and patches mini relies on. Each asserts the web-facing
//! behaviour, so it keeps passing whether that behaviour comes from a pref, a patch or upstream.

mod common;

use common::{EvalExt, page};
use serde_json::json;

#[test]
fn intersection_observer_reports_a_visible_element() {
    let page = page();
    let intersecting: bool = page.eval_promise(
        "const target = document.body.appendChild(document.createElement('div'));
         target.textContent = 'seen';
         new Promise(resolve =>
           new IntersectionObserver(entries => resolve(entries[0].isIntersecting))
             .observe(target))",
    );
    assert!(intersecting);
}

#[test]
fn adopted_style_sheets_apply_to_the_document() {
    let page = page();
    let color: String = page.eval_as(
        "const sheet = new CSSStyleSheet();
         sheet.replaceSync('p { color: rgb(1, 2, 3) }');
         document.adoptedStyleSheets = [sheet];
         const p = document.body.appendChild(document.createElement('p'));
         getComputedStyle(p).color",
    );
    assert_eq!(color, "rgb(1, 2, 3)");
}

#[test]
fn has_selector_matches_in_queries_and_in_styles() {
    let page = page();
    let (id, color): (String, String) = page.eval_as(
        "document.body.innerHTML =
           '<style>div:has(> span) { color: rgb(1, 2, 3) }</style>' +
           '<div id=plain></div><div id=parent><span></span></div>';
         const parent = document.getElementById('parent');
         [document.querySelector('div:has(> span)').id, getComputedStyle(parent).color]",
    );
    assert_eq!(id, "parent");
    assert_eq!(color, "rgb(1, 2, 3)");
}

#[test]
fn hidden_getter_reflects_until_found_true_and_false() {
    let page = page();
    for (attribute, want) in [
        ("null", json!(false)),
        ("''", json!(true)),
        ("'until-found'", json!("until-found")),
        ("'UNTIL-FOUND'", json!("until-found")),
        ("'other'", json!(true)),
    ] {
        let hidden: serde_json::Value = page.eval_as(&format!(
            "const div = document.createElement('div');
             const attribute = {attribute};
             if (attribute !== null) div.setAttribute('hidden', attribute);
             div.hidden"
        ));
        assert_eq!(hidden, want, "{attribute}");
    }
}

#[test]
fn hidden_setter_writes_the_attribute_the_spec_names() {
    let page = page();
    // Raw JSON text of `getAttribute`, `None` when the attribute is absent.
    for (value, attribute) in [
        ("true", Some(r#""""#)),
        ("false", None),
        ("'until-found'", Some(r#""until-found""#)),
        ("'Until-Found'", Some(r#""until-found""#)),
        ("''", None),
        ("'x'", Some(r#""""#)),
        ("null", None),
        ("undefined", None),
        ("0", None),
        ("-0", None),
        ("NaN", None),
        ("1", Some(r#""""#)),
    ] {
        let written = page.eval_json(&format!(
            "const div = document.createElement('div');
             div.setAttribute('hidden', 'stale');
             div.hidden = {value};
             div.getAttribute('hidden')"
        ));
        assert_eq!(written.as_deref(), attribute, "{value}");
    }
}

#[test]
fn logging_an_element_with_a_cyclic_expando_keeps_the_page_alive() {
    let page = page();
    // A failed stringify must leave no exception pending: the DOM error `abort()` raises in the
    // same task would trip over it.
    page.run(
        "const div = document.createElement('div');
         div.self = div;
         console.log(div);
         new AbortController().abort();",
    );
    assert_eq!(page.eval_as::<i32>("1 + 1"), 2);
}
