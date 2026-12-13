//! The settle's virtual clock: a page left with nothing but short timers to wait for has its
//! clock advanced to each timer's due time instead of the test sleeping through it.
#![allow(clippy::unwrap_used)]

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use _miniclient::browser::{Browser, Page};
use _miniclient::runtime::Wait;
use common::aeval_async;
use common::fetch_mock::{MockFetchBackend, PAGE_URL, blank_page, open};

/// Schedules timers through `at(name, ms, then)`, each logging its name when it fires, with
/// whether `performance.now()` and `Date.now()` have moved on by at least its delay.
const LOG_JS: &str = "
    window.log = [];
    window.at = (name, ms, then) => {
        const perf = performance.now(), date = Date.now();
        return setTimeout(() => {
            const late = performance.now() - perf >= ms && Date.now() - date >= ms;
            log.push(late ? name : `${name} early`);
            then?.();
        }, ms);
    };";

/// Runs `script` after [`LOG_JS`] and waits for the page to settle, answering how long that
/// took and what the timers logged.
async fn settle(page: &Page, script: &str) -> (Duration, Vec<String>) {
    let started = Instant::now();
    page.eval(format!("{LOG_JS} {script}"), Wait::Settle)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    (elapsed, aeval_async(page, "log").await)
}

#[tokio::test]
async fn settle_fires_short_timers_in_due_order_without_sleeping_through_them() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;

    let (elapsed, log) = settle(
        &page,
        r#"at("c", 900); at("a", 300, () => at("b", 400)); at("now", 0);"#,
    )
    .await;

    assert_eq!(log, ["now", "a", "b", "c"]);
    assert!(elapsed < Duration::from_millis(600), "{elapsed:?}");
}

// A timer too long for the settle to wait for still fires before a short one due after it.
#[tokio::test]
async fn settle_keeps_long_timers_in_order_with_the_short_ones() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;

    let (_, log) = settle(
        &page,
        r#"let short;
           at("long", 1050, () => clearTimeout(short));
           at("first", 100, () => { short = at("short", 1000); });"#,
    )
    .await;

    assert_eq!(log, ["first", "long"]);
}

#[tokio::test]
async fn settle_holds_the_clock_while_a_request_is_in_flight() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/data", "done")
        .delay("http://localhost/data", Duration::from_millis(300));
    let page = blank_page(&mock).await;

    let (_, log) = settle(
        &page,
        r#"fetch("/data").then((r) => r.text()).then(() => log.push("fetched"));
           at("timer", 900);"#,
    )
    .await;

    assert_eq!(log, ["fetched", "timer"]);
}

#[tokio::test]
async fn a_typed_debounce_fires_once_after_the_last_key() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    open(
        &page,
        &mock,
        r#"<input id="q">
           <script>
               window.fired = [];
               let debounce;
               q.addEventListener("input", () => {
                   clearTimeout(debounce);
                   debounce = setTimeout(() => fired.push(q.value), 100);
               });
           </script>"#,
    )
    .await;

    let q = page.find("#q", None).await.unwrap().unwrap();
    q.r#type("abc").await.unwrap();

    let fired: Vec<String> = aeval_async(&page, "fired").await;
    assert_eq!(fired, ["abc"]);
}

#[tokio::test]
async fn a_browser_without_the_virtual_clock_waits_timers_out() {
    let mock = MockFetchBackend::new();
    mock.html(PAGE_URL, "");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock)), false, false);
    let page = browser.new_page(PAGE_URL).await.unwrap();

    let (elapsed, log) = settle(&page, r#"at("a", 300);"#).await;

    assert_eq!(log, ["a"]);
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
}

// Timeouts and intervals share one id pool, so each clear function cancels either kind.
#[tokio::test]
async fn either_clear_function_cancels_either_kind_of_timer() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;

    let (_, log) = settle(
        &page,
        r#"clearInterval(at("timeout", 100));
           clearTimeout(setInterval(() => log.push("interval"), 50));
           at("kept", 200);"#,
    )
    .await;

    assert_eq!(log, ["kept"]);
}

// A settle does not stop for intervals, but those due before the timer it fires run first.
#[tokio::test]
async fn intervals_fire_in_due_order_with_the_timers_fast_forwarded() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;

    let (elapsed, log) = settle(
        &page,
        r#"let ticks = 0;
           setInterval(() => ticks++, 100);
           at("timeout", 500, () => log.push(String(ticks)));"#,
    )
    .await;

    assert_eq!(log, ["timeout", "4"]);
    assert!(elapsed < Duration::from_millis(400), "{elapsed:?}");
}

// A timer delay is a WebIDL long, never negative, so the engine orders these as equal.
#[tokio::test]
async fn timer_delays_are_truncated_and_clamped_as_the_engine_does() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;

    let (_, log) = settle(
        &page,
        r#"setTimeout(() => log.push("b"), 10.9);
           setTimeout(() => log.push("a"), 10.2);
           setTimeout(() => log.push("negative"), -5);
           setTimeout(() => log.push("text"), "x");"#,
    )
    .await;

    assert_eq!(log, ["negative", "text", "b", "a"]);
}

#[tokio::test]
async fn frame_and_event_times_follow_the_advanced_clock() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    settle(&page, r#"window.start = performance.now(); at("a", 500);"#).await;

    let elapsed: Vec<f64> = aeval_async(
        &page,
        r#"new Promise((resolve) => requestAnimationFrame((time) =>
               resolve([time - start, new Event("x").timeStamp - start])))"#,
    )
    .await;

    assert!(elapsed.iter().all(|&ms| ms >= 500.0), "{elapsed:?}");
}

// Waiting timers out in real time, the image would load first.
#[tokio::test]
async fn settle_holds_the_clock_while_a_subresource_loads() {
    let mock = MockFetchBackend::new();
    mock.text("http://localhost/slow.png", "")
        .delay("http://localhost/slow.png", Duration::from_millis(300));
    let page = blank_page(&mock).await;

    let (_, log) = settle(
        &page,
        r#"const img = document.createElement("img");
           img.onload = img.onerror = () => log.push("image");
           img.src = "/slow.png";
           document.body.append(img);
           at("timer", 600);"#,
    )
    .await;

    assert_eq!(log, ["image", "timer"]);
}

// A timeout rescheduling itself forever would otherwise run the clock on for as long as the
// settle polls.
#[tokio::test]
async fn a_settle_advances_the_clock_no_further_than_its_budget() {
    let mock = MockFetchBackend::new();
    let page = blank_page(&mock).await;
    page.eval(
        "window.start = Date.now(); const tick = () => setTimeout(tick, 10); tick();".into(),
        Wait::None,
    )
    .await
    .unwrap();

    let started = Instant::now();
    for poll in 0..300 {
        page.eval(format!("__mini.busy({}, 100)", poll == 0), Wait::None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let real = started.elapsed().as_secs_f64() * 1000.0;
    let virtual_: f64 = aeval_async(&page, "Date.now() - start").await;

    let advanced = virtual_ - real;
    assert!((90.0..=150.0).contains(&advanced), "{advanced}");
}
