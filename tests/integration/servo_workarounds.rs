//! Regression tests for the Servo prefs and patches mini relies on. Each asserts the web-facing
//! behaviour, so it keeps passing whether that behaviour comes from a pref, a patch or upstream,
//! save for races pages only hit by chance, driven through Servo's own functions.

use crate::common;

use common::fetch_mock::{MockFetchBackend, blank_page, open};
use common::{EvalExt, Page, page};
use serde_json::json;
use servo_base::generic_channel;
use servo_base::id::{PipelineNamespace, PipelineNamespaceId, PipelineNamespaceRequest};
use std::time::Duration;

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
fn logging_a_dom_object_with_a_cyclic_expando_keeps_the_page_alive() {
    let page = page();
    // A failed stringify must leave no exception pending: the DOM error `abort()` raises in the
    // same task would trip over it. A node never reaches the stringify, hence a non-node object.
    page.run(
        "const controller = new AbortController();
         controller.self = controller;
         console.log(controller);
         new AbortController().abort();",
    );
    assert_eq!(page.eval_as::<i32>("1 + 1"), 2);
}

#[test]
#[ignore = "run by logged_nodes_read_as_chrome_describes_them"]
fn log_nodes_to_stderr() {
    let page = page();
    // The cyclic expando, like the one htmx sets on every element it processes, would make
    // JSON.stringify throw.
    page.run(
        r#"document.body.innerHTML = '<button id=save class="btn primary"></button>';
         const elt = document.getElementById('save');
         elt._htmx = {elt};
         const controller = new AbortController();
         controller.self = controller;
         console.error('failed', elt, {elt, detail: 1}, document.createElement('svg:rect'),
                       new Text('t'), document.implementation.createDocumentType('html', '', ''),
                       controller);"#,
    );
    // A round trip after the log lets the console message reach the embedder first.
    assert_eq!(page.eval_as::<i32>("1 + 1"), 2);
}

/// The embedder only writes console messages to stderr, so a child process logs and this test
/// reads its stderr.
#[test]
fn logged_nodes_read_as_chrome_describes_them() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "servo_workarounds::log_nodes_to_stderr",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            r#"[console.Error] failed button#save.btn.primary {"elt": button#save.btn.primary, "detail": 1} svg:rect #text <!DOCTYPE html> <error converting DOM object to string>"#
        ),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_page_without_an_icon_link_requests_no_favicon() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(&page, &mock, "<p>no icon</p>").await;
    // The fallback favicon is fetched once the load completes, so give it a round trip to land.
    page.eval("1".into(), _miniclient::runtime::Wait::Promise)
        .await
        .unwrap();
    let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
    assert!(
        !urls.iter().any(|url| url.ends_with("/favicon.ico")),
        "{urls:?}"
    );
}

/// Each `:has()` case sets up its page, reads it once so the initial style is computed, then
/// mutates in one eval and reads in the next, as a test does through mini's API.
fn read_after_change(page: &Page, html: &str, mutate: &str, read: &str) -> String {
    page.run(&format!("document.body.innerHTML = {}", json!(html)));
    let _: String = page.eval_as(read);
    page.run(mutate);
    page.eval_as(read)
}

#[test]
fn has_selector_restyles_after_a_mutation() {
    let page = page();
    let color = "getComputedStyle(document.getElementById('p')).color";
    for (html, mutate) in [
        (
            "<style>.p:has(.on) { color: rgb(1, 2, 3) }</style>\
             <div id=p class=p><span id=c></span></div>",
            "document.getElementById('c').className = 'on'",
        ),
        (
            "<style>.p:has([data-k=v]) { color: rgb(1, 2, 3) }</style>\
             <div id=p class=p><p><span id=c></span></p></div>",
            "document.getElementById('c').dataset.k = 'v'",
        ),
        (
            "<style>.p:has(+ .sib) { color: rgb(1, 2, 3) }</style><div id=p class=p></div>",
            "document.getElementById('p').after(Object.assign(document.createElement('i'), \
             {className: 'sib'}))",
        ),
        (
            "<style>.p:has(> input:checked) { color: rgb(1, 2, 3) }</style>\
             <div id=p class=p><input id=c type=checkbox></div>",
            "document.getElementById('c').checked = true",
        ),
        (
            "<style>.p:not(:has(.off)) { color: rgb(1, 2, 3) }</style>\
             <div id=p class=p><span id=c class=off></span></div>",
            "document.getElementById('c').className = ''",
        ),
        (
            "<style>.p:has(:target) { color: rgb(1, 2, 3) }</style>\
             <div id=p class=p><span id=c></span></div>",
            "location.hash = 'c'",
        ),
    ] {
        assert_eq!(
            read_after_change(&page, html, mutate, color),
            "rgb(1, 2, 3)",
            "{mutate}"
        );
    }
}

#[test]
fn has_selector_restyles_visibility_after_a_click() {
    let page = page();
    let visible = "String(document.getElementById('t').getClientRects().length > 0)";
    let html = "<style>.p:has(:checked) .t { display: none }</style>\
                <div class=p><input id=c type=checkbox><span id=t class=t>x</span></div>";
    let click = "document.getElementById('c').dispatchEvent(\
                 new MouseEvent('click', {bubbles: true, cancelable: true}))";
    assert_eq!(read_after_change(&page, html, click, visible), "false");
}

#[test]
fn has_selector_restyle_runs_only_after_a_change_with_a_has_rule() {
    let page = page();
    // The forced restyle swaps `document.adoptedStyleSheets` in and back out; count those writes.
    page.run(
        "globalThis.restyles = 0;
         const adopted = Object.getOwnPropertyDescriptor(Document.prototype, 'adoptedStyleSheets');
         Object.defineProperty(document, 'adoptedStyleSheets', {
           get() { return adopted.get.call(this); },
           set(value) { restyles++; adopted.set.call(this, value); },
         });
         document.body.innerHTML = '<div id=p class=p><span id=c></span></div>'",
    );
    let restyles_after = |mutate: &str| -> u32 {
        page.run(&format!("{mutate}; restyles = 0"));
        page.eval_as("restyles")
    };
    let toggle = "document.getElementById('c').classList.toggle('on')";
    assert_eq!(restyles_after(toggle), 0, "no :has() rule");
    page.run(
        "document.head.append(Object.assign(document.createElement('style'),
           {textContent: '.p:has(.on) { color: rgb(1, 2, 3) }'}))",
    );
    assert_eq!(restyles_after(toggle), 2, "a change with a :has() rule");
    assert_eq!(restyles_after("void 0"), 0, "no change");
}

/// A starting worker asks the constellation for a pipeline namespace while the constellation,
/// spawning a script thread, sets where those requests go; if either waits on the other, the
/// constellation stops and no page loads again.
#[test]
fn a_starting_worker_never_blocks_the_constellation_spawning_a_script_thread() {
    let (requests, constellation) = generic_channel::channel().unwrap();
    PipelineNamespace::set_installer_sender(requests.clone());
    std::thread::spawn(move || {
        let PipelineNamespaceRequest(reply) = constellation.recv().unwrap();
        // As `ScriptThread::create` does on the constellation's thread, before it answers.
        PipelineNamespace::set_installer_sender(requests);
        reply.send(PipelineNamespaceId(1)).unwrap();
    });
    let (installed, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        PipelineNamespace::auto_install();
        installed.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(5))
        .expect("the worker and the constellation wait on each other");
}
