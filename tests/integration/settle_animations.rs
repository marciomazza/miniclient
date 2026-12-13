//! CSS transitions and animations in a headless page: their events, and what a settle waits for.
#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use _miniclient::browser::{Browser, Page};
use _miniclient::runtime::Wait;
use common::aeval_async;
use common::fetch_mock::{MockFetchBackend, PAGE_URL};

/// A 300 ms transition on `#t` and animation on `#a`, started by `go()`, with every event they
/// fire logged as `[type, ms since go()]`.
const PAGE: &str = r#"<!doctype html><style>
    #t { transition: opacity 300ms linear; } #t.off { opacity: 0; }
    @keyframes k { to { opacity: 0 } } #a.go { animation: k 300ms linear forwards; }
    #spin.go { animation: k 1s linear infinite; }
    </style><div id=t>t</div><div id=a>a</div><div id=spin>s</div><script>
    window.log = [];
    let start;
    window.go = () => {
        start = performance.now();
        t.classList.add("off");
        a.classList.add("go");
    };
    for (const type of ["transitionstart", "transitionend", "animationstart", "animationend"])
        document.addEventListener(
            type, () => log.push([type, Math.round(performance.now() - start)]), true);
    </script>"#;

async fn page(virtual_clock: bool) -> Page {
    let mock = MockFetchBackend::new();
    mock.html(PAGE_URL, PAGE);
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock)), false, virtual_clock);
    browser.new_page(PAGE_URL).await.unwrap()
}

fn ended(log: &[(String, f64)]) -> Vec<&str> {
    let mut types: Vec<&str> = log
        .iter()
        .map(|(t, _)| t.as_str())
        .filter(|t| t.ends_with("end"))
        .collect();
    types.sort();
    types
}

#[tokio::test]
async fn end_events_fire_in_an_idle_page() {
    let page = page(false).await;
    page.eval("go()".into(), Wait::None).await.unwrap();

    tokio::time::sleep(Duration::from_millis(1000)).await;

    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    assert!(
        log.iter().all(|(_, ms)| *ms < 700.0),
        "the end events came late: {log:?}"
    );
}

#[tokio::test]
async fn a_settle_waits_for_the_end_of_the_animations_its_action_started() {
    let page = page(false).await;

    let started = Instant::now();
    page.eval("go()".into(), Wait::Settle).await.unwrap();
    let elapsed = started.elapsed();

    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
}

#[tokio::test]
async fn an_infinite_animation_does_not_hold_the_settle() {
    let page = page(false).await;

    let started = Instant::now();
    page.eval("spin.classList.add('go')".into(), Wait::Settle)
        .await
        .unwrap();

    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
}
