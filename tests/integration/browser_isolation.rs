//! Each page keeps its cookies, web storage and HTTP cache to itself, in Servo data threads of
//! its own, while other pages of the process are open.

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use _miniclient::browser::{Browser, Page};
use common::fetch_mock::MockFetchBackend;
use common::{aeval_async, arun_async};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{Referrer, RequestBuilder};
use net_traits::{FetchResponseMsg, NetworkError, ResourceThreads};
use servo::ServoUrl;
use servo_base::generic_channel;
use storage_traits::StorageThreads;
use storage_traits::webstorage_thread::WebStorageThreadMsg;

const URL: &str = "http://testserver/";
const CACHED: &str = "http://testserver/cached";

/// `document.cookie` of the page and of its iframe, then both web storages.
type SiteData = (String, String, Option<String>, Option<String>);

async fn site_data(page: &Page) -> SiteData {
    aeval_async(
        page,
        "[document.cookie, frames[0].document.cookie, localStorage.getItem('k'),
          sessionStorage.getItem('k')]",
    )
    .await
}

async fn fetch_text(page: &Page, url: &str) -> String {
    aeval_async(page, &format!("fetch('{url}').then(r => r.text())")).await
}

#[tokio::test]
async fn pages_open_at_once_keep_their_site_data_apart() {
    for preboot in [false, true] {
        let mock = MockFetchBackend::new();
        mock.html(URL, "<iframe src='/frame'></iframe>");
        mock.html("http://testserver/frame", "");
        mock.reply(
            "http://testserver/login",
            200,
            &[("set-cookie", "sid=secret; Path=/; HttpOnly")],
            b"",
        );
        mock.reply(CACHED, 200, &[("cache-control", "max-age=3600")], b"ok");
        mock.text("http://testserver/echo", "ok");
        let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot);
        let cached_hits = || mock.requests().iter().filter(|r| r.url == CACHED).count();

        let first = browser.new_page(URL).await.unwrap();
        arun_async(
            &first,
            "document.cookie = 'top=1'; frames[0].document.cookie = 'frame=1';
             localStorage.setItem('k', 'v'); sessionStorage.setItem('k', 'v')",
        )
        .await;
        fetch_text(&first, "/login").await;
        fetch_text(&first, CACHED).await;
        let kept = site_data(&first).await;
        assert_eq!(kept.0, "top=1; frame=1", "preboot: {preboot}");
        let first_requests = mock.requests().len();

        let second = browser.new_page(URL).await.unwrap();
        assert_eq!(
            site_data(&second).await,
            (String::new(), String::new(), None, None),
            "preboot: {preboot}"
        );
        fetch_text(&second, CACHED).await;
        assert_eq!(
            cached_hits(),
            2,
            "the second page's fetch reaches the backend"
        );
        let with_cookie: Vec<String> = mock.requests()[first_requests..]
            .iter()
            .filter(|r| r.header("cookie").is_some())
            .map(|r| r.url.clone())
            .collect();
        assert_eq!(with_cookie, [""; 0], "preboot: {preboot}");

        assert_eq!(site_data(&first).await, kept, "preboot: {preboot}");
        fetch_text(&first, CACHED).await;
        assert_eq!(cached_hits(), 2, "the first page still has its cache");
        fetch_text(&first, "/echo").await;
        let cookie = mock.last_request().header("cookie").map(str::to_owned);
        assert_eq!(
            cookie.as_deref(),
            Some("top=1; frame=1; sid=secret"),
            "preboot: {preboot}"
        );
    }
}

/// Asks the page's shared worker to fetch `url`, for the response text.
async fn shared_worker_fetch(page: &Page, url: &str) -> String {
    let js = format!(
        "new Promise(resolve => {{
           const {{ port }} = new SharedWorker('/shared.js');
           port.onmessage = event => resolve(event.data);
           port.postMessage('{url}');
         }})"
    );
    aeval_async(page, &js).await
}

#[tokio::test]
async fn a_shared_worker_keeps_to_the_site_data_of_its_page() {
    let mock = MockFetchBackend::new();
    mock.html(URL, "");
    mock.reply(
        "http://testserver/shared.js",
        200,
        &[("content-type", "text/javascript")],
        b"onconnect = ({ ports: [port] }) => {
            port.onmessage = async ({ data }) =>
              port.postMessage(await (await fetch(data)).text());
          }",
    );
    mock.reply(
        "http://testserver/login",
        200,
        &[("set-cookie", "sid=secret; Path=/")],
        b"",
    );
    mock.reply(CACHED, 200, &[("cache-control", "max-age=3600")], b"ok");
    mock.text("http://testserver/echo", "ok");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false);
    let cached_hits = || mock.requests().iter().filter(|r| r.url == CACHED).count();
    let cookie = || mock.last_request().header("cookie").map(str::to_owned);

    let first = browser.new_page(URL).await.unwrap();
    arun_async(&first, "document.cookie = 'top=1'").await;
    shared_worker_fetch(&first, "/echo").await;
    assert_eq!(cookie().as_deref(), Some("top=1"));
    shared_worker_fetch(&first, "/login").await;
    shared_worker_fetch(&first, CACHED).await;
    let cookies: String = aeval_async(&first, "document.cookie").await;
    assert_eq!(cookies, "top=1; sid=secret");
    fetch_text(&first, CACHED).await;
    assert_eq!(cached_hits(), 1, "the page shares its worker's cache");

    let second = browser.new_page(URL).await.unwrap();
    let cookies: String = aeval_async(&second, "document.cookie").await;
    assert_eq!(cookies, "");
    shared_worker_fetch(&second, "/echo").await;
    assert_eq!(cookie(), None);
    shared_worker_fetch(&second, CACHED).await;
    assert_eq!(
        cached_hits(),
        2,
        "the second worker's fetch reaches the backend"
    );
}

/// Nothing tests that pages keep their IndexedDB databases apart, as the test above does for
/// the rest, so the pref that turns IndexedDB on stays off.
#[tokio::test]
async fn indexeddb_stays_unavailable() {
    let mock = MockFetchBackend::new();
    mock.html(URL, "");
    let page = common::page_at(HashMap::new(), Arc::new(mock), URL).await;
    let kind: String = aeval_async(&page, "typeof indexedDB").await;
    assert_eq!(kind, "undefined");
}

/// A fetch still queued when its page's data threads exit finds them gone. The fetch thread
/// serves every page, so it must go on.
#[test]
fn a_fetch_for_exited_data_threads_does_not_stop_later_fetches() {
    let request = || {
        let url = ServoUrl::parse(URL).unwrap();
        let url = UrlWithBlobClaim::from_url_without_having_claimed_blob(url);
        RequestBuilder::new(None, url, Referrer::NoReferrer)
    };
    let (exited, _) = generic_channel::channel().unwrap();
    let (failed, failures) = std::sync::mpsc::channel();
    let fail = move |message| {
        if let FetchResponseMsg::ProcessResponseEOF(_, Err(error), _) = message {
            failed.send(error).unwrap();
        }
    };
    net_traits::fetch_async(&exited, request(), None, Box::new(fail));
    let (running, fetches) = generic_channel::channel().unwrap();
    net_traits::fetch_async(&running, request(), None, Box::new(|_| {}));
    assert!(fetches.try_recv_timeout(Duration::from_secs(10)).is_ok());
    let failure = failures.recv_timeout(Duration::from_secs(10));
    assert_eq!(failure, Ok(NetworkError::LoadCancelled));
}

/// The last to let go of the data threads may be Servo's constellation or the engine thread,
/// which a data thread that never answers must not hang, nor keep the other threads running.
#[test]
fn dropping_data_threads_tells_each_to_exit_and_waits_for_none_forever() {
    let (core, _core) = generic_channel::channel().unwrap();
    let (client, _client) = generic_channel::channel().unwrap();
    let (indexeddb, _indexeddb) = generic_channel::channel().unwrap();
    let (web, web_messages) = generic_channel::channel().unwrap();
    let (cache, _cache) = generic_channel::channel().unwrap();
    let threads = servo::DataThreads::new(
        ResourceThreads::new(core),
        StorageThreads::new(client, indexeddb, web, cache),
        Box::new(()),
    );
    let (dropped, drops) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(threads);
        dropped.send(())
    });
    let told = web_messages.try_recv_timeout(Duration::from_secs(2));
    assert!(matches!(told, Ok(WebStorageThreadMsg::Exit(_))));
    assert!(drops.recv_timeout(Duration::from_secs(20)).is_ok());
}

fn thread_count() -> usize {
    #[cfg(target_os = "linux")]
    return std::fs::read_dir("/proc/self/task").unwrap().count();
    #[cfg(not(target_os = "linux"))]
    {
        let pid = std::process::id().to_string();
        let ps = std::process::Command::new("ps")
            .args(["-M", "-p", &pid])
            .output()
            .unwrap();
        String::from_utf8_lossy(&ps.stdout).lines().count() - 1
    }
}

/// A closed page's script and workers run a little longer: the data threads they talk to must
/// outlive them, then exit, taking their directory along.
#[tokio::test]
async fn closed_busy_pages_panic_no_thread_and_leave_nothing_behind() {
    const PAGES: usize = 30;
    let temp = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("isolation_leak");
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    // Before Servo starts, so that every temporary directory of it lands here.
    unsafe { std::env::set_var("TMPDIR", &temp) };
    let entries = || std::fs::read_dir(&temp).unwrap().count();

    let mock = MockFetchBackend::new();
    mock.html(
        "http://testserver/timer",
        // Busy half of the time, so that closing the pages catches some script mid-task.
        "<script>setInterval(() => {
           for (const end = Date.now() + 10; Date.now() < end; ) {
             document.cookie = 'a=' + Date.now();
             localStorage.setItem('k', Date.now());
           }
         }, 20)</script>",
    );
    mock.html(
        "http://testserver/worker",
        "<script>new Worker('/worker.js')</script>",
    );
    mock.reply(
        "http://testserver/worker.js",
        200,
        &[("content-type", "text/javascript")],
        // Always in the middle of a request, with no task of the page in between.
        b"for (;;) {
            const request = new XMLHttpRequest();
            request.open('GET', '/ping', false);
            request.send();
          }",
    );
    mock.html(
        "http://testserver/shared",
        "<script>new SharedWorker('/shared.js')</script>",
    );
    mock.reply(
        "http://testserver/shared.js",
        200,
        &[("content-type", "text/javascript")],
        b"(async () => { for (;;) await fetch('/shared-ping').catch(() => {}); })()",
    );
    mock.html(
        "http://testserver/connecting",
        // Still connecting to its worker when the page closes.
        "<script>setInterval(() => {
           for (let i = 0; i < 20; i++) new SharedWorker('/shared.js');
         }, 1)</script>",
    );
    mock.text("http://testserver/ping", "pong");
    mock.text("http://testserver/shared-ping", "pong");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false);
    let pings = || {
        mock.requests()
            .iter()
            .filter(|r| r.url.ends_with("ping"))
            .count()
    };
    let open_and_close = async |url: &str| {
        let pinged = pings();
        let page = browser.new_page(url).await.unwrap();
        // A worker starts after its page has loaded.
        let deadline = Instant::now() + Duration::from_secs(20);
        while !url.ends_with("timer") && pings() == pinged {
            assert!(
                Instant::now() < deadline,
                "the worker of {url} never fetched"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(page);
    };
    // The runtime installs its panic hook with the first page; this one goes on top of it.
    open_and_close("http://testserver/timer").await;
    static PANICS: AtomicUsize = AtomicUsize::new(0);
    let runtime_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.fetch_add(1, Ordering::Relaxed);
        runtime_hook(info);
    }));
    let settled = async |what: &str, grown: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while grown() {
            assert!(Instant::now() < deadline, "{what} of closed pages remain");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let open_and_close_each = async || {
        for path in ["timer", "worker", "shared", "connecting"] {
            open_and_close(&format!("http://testserver/{path}")).await;
        }
    };
    // Servo starts some of its threads on first use, so a few pages run before the baseline,
    // taken once the threads of those pages are gone.
    for _ in 0..3 {
        open_and_close_each().await;
    }
    let (mut threads, mut stable) = (thread_count(), 0);
    while stable < 20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = thread_count();
        stable = if now == threads { stable + 1 } else { 0 };
        threads = now;
    }
    let files = entries();

    for _ in 0..PAGES / 3 {
        open_and_close_each().await;
    }
    settled("threads", &|| thread_count() > threads).await;
    settled("temporary directories", &|| entries() > files).await;
    assert_eq!(PANICS.load(Ordering::Relaxed), 0);
}
