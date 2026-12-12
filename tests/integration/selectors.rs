//! Selectors a browser accepts in `querySelectorAll` even where they can never match a node,
//! so a page using them gets an empty result, not a `SyntaxError`.

use crate::common;

use common::EvalExt;

const PAGE: &str = r##"
    document.body.innerHTML = `<div id="root">
      <section id="a">
        <p id="p1">one</p>
        <p id="p2">two</p>
        <ul><li>x</li><li>y</li><li></li></ul>
        <input id="i1">
      </section>
      <section id="b"><div id="e"></div><div id="e2"><!--c--></div><span id="s1"></span></section>
    </div>`;
"##;

/// `selector -> querySelectorAll(selector).length`, or the error's name if it threw.
fn counts(selectors: &[&str]) -> Vec<String> {
    let selectors = serde_json::to_string(selectors).expect("selectors serialize");
    common::page().eval_as(&format!(
        r##"{PAGE}
        document.getElementById("b").dir = "RTL";
        document.getElementById("e2").dir = "ltr";
        document.getElementById("e").dir = "auto";
        {selectors}.map((s) => {{
          try {{ return String(document.querySelectorAll(s).length); }}
          catch (e) {{ return e.name; }}
        }})"##
    ))
}

#[test]
fn pseudo_elements_and_unsupported_pseudo_classes_never_match() {
    let selectors = [
        "p::first-letter",
        ":visited",
        ":modal",
        ":popover-open",
        ":hover",
        "p::before",
        "::after",
        "p:before",
        "::backdrop",
        "p:not(:visited)",
    ];
    assert_eq!(
        counts(&selectors),
        ["0", "0", "0", "0", "0", "0", "0", "0", "0", "2"]
    );
}

#[test]
fn selectors_chrome_accepts_never_match() {
    let selectors = [
        "p::first-line",
        "::target-text",
        "::cue",
        "::cue(b)",
        "::cue-region",
        ":-webkit-autofill",
        "p:not(:-webkit-autofill)",
        "p:is([title=':-webkit-autofill'], :-webkit-autofill)",
        "::cue-region(#r)",
    ];
    assert_eq!(
        counts(&selectors),
        ["0", "0", "0", "0", "0", "0", "2", "0", "0"]
    );
}

#[test]
fn malformed_chrome_only_selectors_still_throw() {
    let selectors = [
        ":-webkit-autofill(",
        "p::first-line(",
        "::cue()",
        "::cue(!!)",
    ];
    assert_eq!(counts(&selectors), ["SyntaxError"; 4]);
}

#[test]
#[ignore = "Servo throws a SyntaxError on :dir(): parsing it needs a stylo patch"]
fn dir_follows_the_dir_attributes() {
    let selectors = [
        "#root :dir(ltr)",
        "#root :dir(rtl)",
        "p:not(:dir(ltr))",
        ":is(span, i):dir(rtl)",
        "div:DIR(foo)",
    ];
    assert_eq!(counts(&selectors), ["10", "2", "0", "1", "0"]);
}
