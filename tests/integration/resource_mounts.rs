//! Resource mounts: `Browser(mounts=...)` serves local directories at URL prefixes, so a page's
//! `<script src>` and `fetch()` reach files without a server.
#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;

use common::{EvalExt, load_scripts};

use _miniclient::browser::Page;

#[test]
fn script_with_external_file_src_executed() {
    let dir = std::env::temp_dir().join(format!("miniclient-ext-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("external-script.js"), b"window.__ran = 1;").unwrap();
    let page = common::mounted_page(HashMap::from([(
        "http://localhost/ext/".into(),
        dir.clone(),
    )]));
    load_scripts(&page, &["http://localhost/ext/external-script.js"]);
    let ran = page.eval_as::<bool>("window.__ran === 1");
    std::fs::remove_dir_all(&dir).ok();
    assert!(ran);
}

/// Writes `dir/name` with `contents`, mounted at `http://localhost/ext/`.
fn page_with_mounted_file(name: &str, contents: &str) -> Page {
    let dir = std::env::temp_dir().join(format!(
        "miniclient-mount-{}-{}",
        std::process::id(),
        name.replace(['.', '/'], "_")
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), contents.as_bytes()).unwrap();
    common::mounted_page(HashMap::from([("http://localhost/ext/".into(), dir)]))
}

fn mounted_fetch_status(page: &Page, path: &str) -> u16 {
    page.eval_promise::<u16>(&format!(
        "fetch('http://localhost/ext/{path}').then(r => r.status)"
    ))
}

#[test]
fn mounted_file_ignores_query_string() {
    let page = page_with_mounted_file("query.js", "1;");
    assert_eq!(mounted_fetch_status(&page, "query.js?v=3"), 200);
}

#[test]
fn mounted_file_name_is_percent_decoded() {
    let page = page_with_mounted_file("my app.js", "1;");
    assert_eq!(mounted_fetch_status(&page, "my%20app.js"), 200);
}

#[test]
fn mounted_path_cannot_escape_via_encoded_parent_segment() {
    let page = page_with_mounted_file("inside.js", "1;");
    std::fs::write(
        std::env::temp_dir().join("miniclient-outside.txt"),
        "secret",
    )
    .unwrap();
    let status = mounted_fetch_status(&page, "..%2Fminiclient-outside.txt");
    std::fs::remove_file(std::env::temp_dir().join("miniclient-outside.txt")).ok();
    assert_eq!(status, 404);
}

/// Mounts `prefix -> dir` for each pair, with `dir/file` written into the given dir. Any URL no
/// mount serves goes to a backend that fails it.
fn page_with_mounts(mounts: &[(&str, &str, &str)]) -> Page {
    let root = std::env::temp_dir().join(format!("miniclient-mounts-{}", std::process::id()));
    let entries = mounts
        .iter()
        .map(|(prefix, dir, file)| {
            let dir = root.join(dir);
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"1;").unwrap();
            (prefix.to_string(), dir)
        })
        .collect();
    common::mounted_page(entries)
}

fn fetch_status(page: &Page, url: &str) -> u16 {
    page.eval_promise::<u16>(&format!("fetch('{url}').then(r => r.status, () => 0)"))
}

#[test]
fn mount_prefix_matches_whole_path_segments() {
    let page = page_with_mounts(&[("http://localhost/static", "segments", "foo/a.js")]);
    assert_eq!(fetch_status(&page, "http://localhost/static/foo/a.js"), 200);
    assert_ne!(fetch_status(&page, "http://localhost/staticfoo/a.js"), 200);
}

#[test]
fn nested_mount_wins_over_its_parent() {
    let page = page_with_mounts(&[
        ("http://localhost/a/", "parent", "other.js"),
        ("http://localhost/a/b/", "nested", "x.js"),
    ]);
    assert_eq!(fetch_status(&page, "http://localhost/a/b/x.js"), 200);
}

/// A module's relative `import` resolves against the module's own URL, under the same mount.
#[test]
fn module_script_imports_relative_to_its_own_url() {
    let dir = std::env::temp_dir().join(format!("miniclient-rel-import-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("lib/helper.js"), b"export const value = 1;").unwrap();
    std::fs::write(
        dir.join("entry.js"),
        b"import { value } from './lib/helper.js'; window.__ran = value;",
    )
    .unwrap();
    let page = common::mounted_page(HashMap::from([(
        "http://localhost/ext/".into(),
        dir.clone(),
    )]));
    let ran = page.eval_promise::<i64>(
        "new Promise((resolve, reject) => {
           const script = document.createElement('script');
           script.type = 'module';
           script.src = 'http://localhost/ext/entry.js';
           script.onload = () => resolve(window.__ran);
           script.onerror = () => reject(new Error('module failed to load'));
           document.head.append(script);
         })",
    );
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(ran, 1);
}
