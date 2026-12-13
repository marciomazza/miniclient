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
/// fire logged as `[type, ms since go()]`, and `#spin`, which a `go` class spins forever.
const PAGE: &str = r#"<!doctype html><style>
    #t { transition: opacity 300ms linear; } #t.off { opacity: 0; }
    @keyframes k { to { opacity: 0 } } #a.go { animation: k 300ms linear forwards; }
    #spin.go { animation: k 1s linear infinite; } #long.go { animation: k 10s linear; }
    </style><div id=t>t</div><div id=a>a</div><div id=spin>s</div><div id=long>l</div><script>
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
    assert!(log.iter().all(|(_, ms)| *ms < 700.0), "{log:?}");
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

#[tokio::test]
async fn the_virtual_clock_runs_animations_to_their_end() {
    let page = page(true).await;

    let started = Instant::now();
    page.eval("go()".into(), Wait::Settle).await.unwrap();
    let elapsed = started.elapsed();

    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    let on_time = |(t, ms): &(String, f64)| !t.ends_with("end") || *ms >= 300.0;
    assert!(log.iter().all(on_time), "{log:?}");
    assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
}

// The transition starts at the frame after the style change, a little after the timer was set,
// so the timer fires first, as in a browser, with the transition at most a frame from its end.
#[tokio::test]
async fn a_timer_as_long_as_a_transition_fires_at_its_end() {
    let page = page(true).await;

    let started = Instant::now();
    page.eval(
        r#"go();
           setTimeout(() => log.push(["timer", Number(getComputedStyle(t).opacity)]), 300);"#
            .into(),
        Wait::Settle,
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();

    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    let at = |name: &str| log.iter().position(|(t, _)| t == name);
    let opacity = at("timer").map(|i| log[i].1);
    assert!(opacity.is_some_and(|v| v < 0.1), "{log:?}");
    assert!(at("timer") < at("transitionend"), "{log:?}");
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
}

#[tokio::test]
async fn an_infinite_animation_neither_holds_nor_runs_the_virtual_clock() {
    let page = page(true).await;

    let started = Instant::now();
    page.eval(
        "window.before = performance.now(); spin.classList.add('go')".into(),
        Wait::Settle,
    )
    .await
    .unwrap();

    assert!(started.elapsed() < Duration::from_millis(500));
    let gone: f64 = aeval_async(&page, "performance.now() - before").await;
    assert!(gone < 500.0, "{gone}");
}

#[tokio::test]
async fn the_timeline_and_the_page_clocks_advance_together() {
    let page = page(true).await;
    let read = "[document.timeline.currentTime, performance.now(), Date.now()]";
    let before: Vec<f64> = aeval_async(&page, read).await;

    page.eval("setTimeout(() => {}, 900)".into(), Wait::Settle)
        .await
        .unwrap();

    let after: Vec<f64> = aeval_async(&page, read).await;
    let gone: Vec<f64> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
    assert!(gone.iter().all(|&ms| ms >= 900.0), "{gone:?}");
    assert!(
        gone.iter().all(|&ms| (ms - gone[1]).abs() < 100.0),
        "{gone:?}"
    );
}

#[tokio::test]
async fn date_never_steps_back_across_a_navigation() {
    let page = page(true).await;
    page.eval("setTimeout(() => {}, 900)".into(), Wait::Settle)
        .await
        .unwrap();
    let before: f64 = aeval_async(&page, "Date.now()").await;

    page.goto(PAGE_URL).await.unwrap();

    let after: f64 = aeval_async(&page, "Date.now()").await;
    let since_origin: f64 = aeval_async(&page, "performance.now()").await;
    assert!(after >= before, "{before} {after}");
    assert!(since_origin < 900.0, "{since_origin}");
}

// Once a short animation has ended, a long one alone does not pull the clock to its end.
#[tokio::test]
async fn a_long_animation_does_not_pull_the_virtual_clock() {
    let page = page(true).await;

    page.eval("long.classList.add('go'); go()".into(), Wait::Settle)
        .await
        .unwrap();

    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    let gone: f64 = aeval_async(&page, "performance.now() - start").await;
    assert!(gone < 1000.0, "{gone}");
}

#[tokio::test]
async fn a_timeline_the_page_makes_runs_by_the_page_clock() {
    let page = page(true).await;
    page.eval("setTimeout(() => {}, 900)".into(), Wait::Settle)
        .await
        .unwrap();

    let skew: f64 = aeval_async(
        &page,
        "Math.abs(new DocumentTimeline().currentTime - document.timeline.currentTime)",
    )
    .await;
    assert!(skew < 100.0, "{skew}");
}

/// Polls `__mini.busy` with a `budget` of 100 ms as a settle does, answering how far the clock
/// ran ahead of real time meanwhile, in ms.
async fn advanced_by_settle_polls(page: &Page) -> f64 {
    let started = Instant::now();
    for poll in 0..300 {
        page.eval(format!("__mini.busy({}, 100)", poll == 0), Wait::None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let real = started.elapsed().as_secs_f64() * 1000.0;
    let virtual_: f64 = aeval_async(page, "Date.now() - begin").await;
    virtual_ - real
}

// Restarted at each end, a short animation holds every settle as a timer rescheduling itself does,
// so the clock runs ahead by the settle's budget at most, and in real time from there on.
#[tokio::test]
async fn a_settle_advances_animations_no_further_than_its_budget() {
    let page = page(true).await;
    page.eval(
        r#"window.begin = Date.now();
           const run = () => {
               a.style.animation = "none";
               a.offsetWidth;
               a.style.animation = "k 30ms linear";
           };
           a.addEventListener("animationend", run);
           run();"#
            .into(),
        Wait::None,
    )
    .await
    .unwrap();

    let advanced = advanced_by_settle_polls(&page).await;
    assert!((80.0..=150.0).contains(&advanced), "{advanced}");
}

// The clock never jumps past the budget, so an animation ending after it runs in real time.
#[tokio::test]
async fn an_animation_longer_than_the_budget_runs_in_real_time() {
    let page = page(true).await;
    page.eval("window.begin = Date.now(); go(); 0".into(), Wait::None)
        .await
        .unwrap();

    let advanced = advanced_by_settle_polls(&page).await;
    let log: Vec<(String, f64)> = aeval_async(&page, "log").await;
    assert_eq!(ended(&log), ["animationend", "transitionend"], "{log:?}");
    assert!(advanced.abs() < 50.0, "{advanced}");
}
