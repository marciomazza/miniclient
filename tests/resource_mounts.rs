//! Resource mounts: `Browser(mounts=...)` serves local directories at URL prefixes, so a page's
//! `<script src>` and `fetch()` reach files without a server.
#![allow(clippy::unwrap_used)]

mod common;

use common::{EvalExt, load_scripts};

use _miniclient::runtime::Runtime;

#[test]
fn script_with_external_file_src_executed() {
    let dir = std::env::temp_dir().join(format!("miniclient-ext-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("external-script.js"), b"window.__ran = 1;").unwrap();
    let mounts = format!(
        r#"{{"http://localhost/ext/": {:?}}}"#,
        dir.to_str().unwrap()
    );
    let rt = Runtime::new(&mounts);
    load_scripts(&rt, &["http://localhost/ext/external-script.js"]);
    let ran = rt.eval::<bool>("window.__ran === 1");
    std::fs::remove_dir_all(&dir).ok();
    assert!(ran);
}

/// Writes `dir/name` with `contents`, mounted at `http://localhost/ext/`.
fn runtime_with_mounted_file(name: &str, contents: &str) -> Runtime {
    let dir = std::env::temp_dir().join(format!(
        "miniclient-mount-{}-{}",
        std::process::id(),
        name.replace(['.', '/'], "_")
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), contents.as_bytes()).unwrap();
    let mounts = format!(
        r#"{{"http://localhost/ext/": {:?}}}"#,
        dir.to_str().unwrap()
    );
    Runtime::new(&mounts)
}

fn mounted_fetch_status(rt: &Runtime, path: &str) -> u16 {
    rt.eval_promise::<u16>(&format!(
        "fetch('http://localhost/ext/{path}').then(r => r.status)"
    ))
}

#[test]
fn mounted_file_ignores_query_string() {
    let rt = runtime_with_mounted_file("query.js", "1;");
    assert_eq!(mounted_fetch_status(&rt, "query.js?v=3"), 200);
}

#[test]
fn mounted_file_name_is_percent_decoded() {
    let rt = runtime_with_mounted_file("my app.js", "1;");
    assert_eq!(mounted_fetch_status(&rt, "my%20app.js"), 200);
}

#[test]
fn mounted_path_cannot_escape_via_encoded_parent_segment() {
    let rt = runtime_with_mounted_file("inside.js", "1;");
    std::fs::write(
        std::env::temp_dir().join("miniclient-outside.txt"),
        "secret",
    )
    .unwrap();
    let status = mounted_fetch_status(&rt, "..%2Fminiclient-outside.txt");
    std::fs::remove_file(std::env::temp_dir().join("miniclient-outside.txt")).ok();
    assert_eq!(status, 404);
}

/// Mounts `prefix -> dir` for each pair, with `dir/file` written into the given dir. Any URL no
/// mount serves goes to a backend that fails it.
fn runtime_with_mounts(mounts: &[(&str, &str, &str)]) -> Runtime {
    let root = std::env::temp_dir().join(format!("miniclient-mounts-{}", std::process::id()));
    let entries: Vec<String> = mounts
        .iter()
        .map(|(prefix, dir, file)| {
            let dir = root.join(dir);
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"1;").unwrap();
            format!("{prefix:?}: {:?}", dir.to_str().unwrap())
        })
        .collect();
    let rt = Runtime::new(&format!("{{{}}}", entries.join(", ")));
    rt.handle()
        .send_install_fetch_backend(std::sync::Arc::new(
            common::fetch_mock::MockFetchBackend::new(),
        ))
        .blocking_recv()
        .expect("fetch backend installed");
    rt
}

fn fetch_status(rt: &Runtime, url: &str) -> u16 {
    rt.eval_promise::<u16>(&format!("fetch('{url}').then(r => r.status, () => 0)"))
}

#[test]
fn mount_prefix_matches_whole_path_segments() {
    let rt = runtime_with_mounts(&[("http://localhost/static", "segments", "foo/a.js")]);
    assert_eq!(fetch_status(&rt, "http://localhost/static/foo/a.js"), 200);
    assert_ne!(fetch_status(&rt, "http://localhost/staticfoo/a.js"), 200);
}

#[test]
fn nested_mount_wins_over_its_parent() {
    let rt = runtime_with_mounts(&[
        ("http://localhost/a/", "parent", "other.js"),
        ("http://localhost/a/b/", "nested", "x.js"),
    ]);
    assert_eq!(fetch_status(&rt, "http://localhost/a/b/x.js"), 200);
}
