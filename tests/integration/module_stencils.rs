//! The process-wide cache of parsed external modules. Its counter and bound are process-wide:
//! nextest runs each test in a process of its own.
#![allow(clippy::unwrap_used)]

use crate::common;

use _miniclient::browser::Page;
use common::aeval_async;
use common::fetch_mock::{MockFetchBackend, blank_page, open};
use script::mini_module_stencils;

/// Serves `body` as the JavaScript at `url`.
fn serve(mock: &MockFetchBackend, url: &str, body: &str) {
    mock.reply(
        url,
        200,
        &[("content-type", "text/javascript")],
        body.as_bytes(),
    );
}

/// `body` padded with a comment to `bytes` of source.
fn padded(body: &str, bytes: usize) -> String {
    format!("{body}\n//{}", "x".repeat(bytes - body.len() - 3))
}

async fn load(page: &Page, mock: &MockFetchBackend, url: &str) {
    open(
        page,
        mock,
        &format!(r#"<script type="module" src="{url}"></script>"#),
    )
    .await;
}

const COUNTING_JS: &str = "let runs = 0; runs += 1; window.__runs = runs;";

#[tokio::test]
async fn pages_sharing_an_external_module_parse_it_once() {
    const MODULE: &str = "http://localhost/parsed-once.js";
    let mock = MockFetchBackend::new();
    serve(&mock, MODULE, COUNTING_JS);
    let first = blank_page(&mock).await;
    let second = blank_page(&mock).await;
    let before = mini_module_stencils::parses();
    for page in [&first, &second, &first] {
        load(page, &mock, MODULE).await;
    }
    assert_eq!(mini_module_stencils::parses() - before, 1);
}

/// Module state starts afresh on every page, though they share one parse.
#[tokio::test]
async fn pages_sharing_an_external_module_run_their_own_instance() {
    const MODULE: &str = "http://localhost/own-instance.js";
    let mock = MockFetchBackend::new();
    serve(&mock, MODULE, COUNTING_JS);
    let first = blank_page(&mock).await;
    let second = blank_page(&mock).await;
    for page in [&first, &second, &first] {
        load(page, &mock, MODULE).await;
        let runs: i64 = aeval_async(page, "window.__runs").await;
        assert_eq!(runs, 1);
    }
}

#[tokio::test]
async fn a_new_source_at_a_cached_module_url_is_parsed_anew() {
    const MODULE: &str = "http://localhost/new-source.js";
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    serve(&mock, MODULE, "window.__version = 1;");
    load(&page, &mock, MODULE).await;

    serve(&mock, MODULE, "window.__version = 2;");
    let before = mini_module_stencils::parses();
    load(&page, &mock, MODULE).await;
    let version: i64 = aeval_async(&page, "window.__version").await;
    assert_eq!(version, 2);
    assert_eq!(mini_module_stencils::parses() - before, 1);
}

/// Each module costs its source twice plus its stencil: 10 KB of source fits a 30 KB bound
/// once, not twice.
#[tokio::test]
async fn the_module_cache_evicts_the_least_recently_used_module_beyond_its_bound() {
    const FIRST: &str = "http://localhost/evicted-first.js";
    const SECOND: &str = "http://localhost/evicted-second.js";
    mini_module_stencils::set_max_bytes(30_000);
    let mock = MockFetchBackend::new();
    serve(&mock, FIRST, &padded("window.__first = 1;", 10_000));
    serve(&mock, SECOND, &padded("window.__second = 1;", 10_000));
    let page = blank_page(&mock).await;
    let before = mini_module_stencils::parses();
    for url in [FIRST, SECOND, SECOND, FIRST] {
        load(&page, &mock, url).await;
    }
    // The second load of SECOND hits; FIRST went to make room for it.
    assert_eq!(mini_module_stencils::parses() - before, 3);
}

#[tokio::test]
async fn a_module_beyond_the_cache_bound_is_parsed_on_every_load() {
    const MODULE: &str = "http://localhost/oversize.js";
    mini_module_stencils::set_max_bytes(30_000);
    let mock = MockFetchBackend::new();
    serve(&mock, MODULE, &padded(COUNTING_JS, 20_000));
    let page = blank_page(&mock).await;
    let before = mini_module_stencils::parses();
    for _ in 0..2 {
        load(&page, &mock, MODULE).await;
        let runs: i64 = aeval_async(&page, "window.__runs").await;
        assert_eq!(runs, 1);
    }
    assert_eq!(mini_module_stencils::parses() - before, 2);
}

/// Script threads instantiating one fresh module at once each run it; its source is long enough
/// for SpiderMonkey to queue its compression.
#[tokio::test]
async fn pages_loading_one_module_at_once_each_run_it() {
    const MODULE: &str = "http://localhost/at-once.js";
    let mock = MockFetchBackend::new();
    serve(&mock, MODULE, &padded(COUNTING_JS, 64_000));
    let pages = [
        blank_page(&mock).await,
        blank_page(&mock).await,
        blank_page(&mock).await,
        blank_page(&mock).await,
        blank_page(&mock).await,
        blank_page(&mock).await,
    ];
    let [a, b, c, d, e, f] = &pages;
    tokio::join!(
        load(a, &mock, MODULE),
        load(b, &mock, MODULE),
        load(c, &mock, MODULE),
        load(d, &mock, MODULE),
        load(e, &mock, MODULE),
        load(f, &mock, MODULE),
    );
    for page in &pages {
        let runs: i64 = aeval_async(page, "window.__runs").await;
        assert_eq!(runs, 1);
    }
}
