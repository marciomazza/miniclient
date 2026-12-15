//! Each context keeps its cookies, web storage and HTTP cache to itself, in Servo data threads
//! of its own, while other contexts of the process are open. A page opened by the `Browser` is
//! alone in its context. Each page, in a context or not, has a clipboard of its own.

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use _miniclient::browser::{Browser, Context, Page};
use _miniclient::runtime::{CONTEXT_CLOSED, EvalError, Wait};
use common::fetch_mock::MockFetchBackend;
use common::{aeval_async, arun_async};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{Referrer, RequestBuilder};
use net_traits::{CoreResourceMsg, FetchResponseMsg, NetworkError, ResourceThreads};
use servo::ServoUrl;
use servo_base::generic_channel;
use storage_traits::StorageThreads;
use storage_traits::cache_storage::CacheStorageThreadMessage;
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::WebStorageThreadMsg;

const URL: &str = "http://testserver/";
const CACHED: &str = "http://testserver/cached";

/// A backend with a page holding a same-origin iframe, a login that sets an `HttpOnly` cookie
/// and a cacheable response.
fn site() -> MockFetchBackend {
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
    mock
}

/// How many requests for the cacheable response reached the backend.
fn cached_hits(mock: &MockFetchBackend) -> usize {
    mock.requests().iter().filter(|r| r.url == CACHED).count()
}

async fn fetch_text(page: &Page, url: &str) -> String {
    aeval_async(page, &format!("fetch('{url}').then(r => r.text())")).await
}

/// The `Cookie` header the backend gets from `page`.
async fn sent_cookie(page: &Page, mock: &MockFetchBackend) -> Option<String> {
    fetch_text(page, "/echo").await;
    mock.last_request().header("cookie").map(str::to_owned)
}

/// `document.cookie`, then the `k` of `localStorage` and of `sessionStorage`.
type Stored = (String, Option<String>, Option<String>);

async fn stored(page: &Page) -> Stored {
    let js = "[document.cookie, frames[0].document.cookie, localStorage.getItem('k'),
               sessionStorage.getItem('k')]";
    let (cookie, framed, local, session): (String, String, _, _) = aeval_async(page, js).await;
    assert_eq!(framed, cookie, "an iframe reads the cookies of its page");
    (cookie, local, session)
}

fn stored_as(cookie: &str, local: Option<&str>, session: Option<&str>) -> Stored {
    let owned = |value: Option<&str>| value.map(str::to_owned);
    (cookie.to_owned(), owned(local), owned(session))
}

/// Stores `value` everywhere a page can: its cookies and those of its iframe, both web
/// storages, the `HttpOnly` cookie and the HTTP cache.
async fn store(page: &Page, value: &str) {
    let js = format!(
        "document.cookie = 'top={value}'; frames[0].document.cookie = 'frame={value}';
         localStorage.setItem('k', '{value}'); sessionStorage.setItem('k', '{value}')"
    );
    arun_async(page, &js).await;
    fetch_text(page, "/login").await;
    fetch_text(page, CACHED).await;
}

/// Waits for `pending` to answer no, failing with `what` after 20 s.
async fn settled(what: &str, pending: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while pending() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn pages_open_at_once_keep_their_site_data_apart() {
    for preboot in [false, true] {
        let mock = site();
        let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot, true);

        let first = browser.new_page(URL).await.unwrap();
        store(&first, "1").await;
        let kept = stored_as("top=1; frame=1", Some("1"), Some("1"));
        assert_eq!(stored(&first).await, kept, "preboot: {preboot}");
        let first_requests = mock.requests().len();

        let second = browser.new_page(URL).await.unwrap();
        let empty = stored_as("", None, None);
        assert_eq!(stored(&second).await, empty, "preboot: {preboot}");
        fetch_text(&second, CACHED).await;
        assert_eq!(
            cached_hits(&mock),
            2,
            "the second page's fetch is not cached"
        );
        let with_cookie: Vec<String> = mock.requests()[first_requests..]
            .iter()
            .filter(|r| r.header("cookie").is_some())
            .map(|r| r.url.clone())
            .collect();
        assert_eq!(with_cookie, [""; 0], "preboot: {preboot}");

        assert_eq!(stored(&first).await, kept, "preboot: {preboot}");
        fetch_text(&first, CACHED).await;
        assert_eq!(cached_hits(&mock), 2, "the first page still has its cache");
        let cookie = sent_cookie(&first, &mock).await;
        assert_eq!(cookie.as_deref(), Some("top=1; frame=1; sid=secret"));
    }
}

#[tokio::test]
async fn pages_of_a_context_share_their_site_data() {
    for preboot in [false, true] {
        let mock = site();
        let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot, true);
        let context = browser.new_context().await.unwrap();

        let first = context.new_page(URL).await.unwrap();
        let empty = stored_as("", None, None);
        assert_eq!(stored(&first).await, empty, "preboot: {preboot}");
        store(&first, "1").await;

        let second = context.new_page(URL).await.unwrap();
        let shared = stored_as("top=1; frame=1", Some("1"), None);
        assert_eq!(stored(&second).await, shared, "preboot: {preboot}");
        let cookie = sent_cookie(&second, &mock).await;
        assert_eq!(cookie.as_deref(), Some("top=1; frame=1; sid=secret"));
        fetch_text(&second, CACHED).await;
        assert_eq!(cached_hits(&mock), 1, "the second page is served the cache");

        arun_async(
            &second,
            "document.cookie = 'top=2'; localStorage.setItem('k', '2')",
        )
        .await;
        let seen = stored_as("top=2; frame=1", Some("2"), Some("1"));
        assert_eq!(stored(&first).await, seen, "preboot: {preboot}");

        // What a context stored outlives its pages.
        drop((first, second));
        let third = context.new_page(URL).await.unwrap();
        let kept = stored_as("top=2; frame=1", Some("2"), None);
        assert_eq!(stored(&third).await, kept, "preboot: {preboot}");
    }
}

#[tokio::test]
async fn contexts_open_at_once_keep_their_site_data_apart() {
    for preboot in [false, true] {
        let mock = site();
        let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), preboot, true);
        let empty = stored_as("", None, None);

        let one = browser.new_context().await.unwrap();
        let first = one.new_page(URL).await.unwrap();
        store(&first, "1").await;
        let first_requests = mock.requests().len();

        let other = browser.new_context().await.unwrap();
        let second = other.new_page(URL).await.unwrap();
        assert_eq!(stored(&second).await, empty, "preboot: {preboot}");
        fetch_text(&second, CACHED).await;
        assert_eq!(cached_hits(&mock), 2, "the other context has no cache yet");
        let alone = browser.new_page(URL).await.unwrap();
        assert_eq!(stored(&alone).await, empty, "preboot: {preboot}");
        let with_cookie = mock.requests()[first_requests..]
            .iter()
            .filter(|r| r.header("cookie").is_some())
            .count();
        assert_eq!(with_cookie, 0, "preboot: {preboot}");

        let kept = stored_as("top=1; frame=1", Some("1"), None);
        let again = one.new_page(URL).await.unwrap();
        assert_eq!(stored(&again).await, kept, "preboot: {preboot}");
        fetch_text(&again, CACHED).await;
        assert_eq!(
            cached_hits(&mock),
            2,
            "the first context still has its cache"
        );
        let cookie = sent_cookie(&first, &mock).await;
        assert_eq!(cookie.as_deref(), Some("top=1; frame=1; sid=secret"));
    }
}

#[tokio::test]
async fn closing_a_context_closes_its_pages_and_drops_what_it_stored() {
    for preboot in [false, true] {
        let browser = Browser::new(HashMap::new(), Some(Arc::new(site())), preboot, true);
        let closed = async |page: &Page| match page.find("body", None).await {
            Err(EvalError::Other(message)) => message == CONTEXT_CLOSED,
            _ => false,
        };
        let refusal = async |context: &Context| match context.new_page(URL).await {
            Err(EvalError::Other(message)) => message,
            _ => panic!("a closed context opened a page"),
        };

        let context = browser.new_context().await.unwrap();
        let (first, second) = (
            context.new_page(URL).await.unwrap(),
            context.new_page(URL).await.unwrap(),
        );
        store(&first, "1").await;
        context.close();
        assert!(closed(&first).await && closed(&second).await);
        assert_eq!(refusal(&context).await, CONTEXT_CLOSED);
        context.close();

        // A page keeps its context open, with nothing of the closed one in it.
        let page = (browser.new_context().await.unwrap())
            .new_page(URL)
            .await
            .unwrap();
        let empty = stored_as("", None, None);
        assert_eq!(stored(&page).await, empty, "preboot: {preboot}");

        let open = browser.new_context().await.unwrap();
        let unused = browser.new_context().await.unwrap();
        let other = open.new_page(URL).await.unwrap();
        browser.close();
        assert!(closed(&page).await && closed(&other).await);
        assert_eq!(refusal(&open).await, CONTEXT_CLOSED);
        assert_eq!(refusal(&unused).await, CONTEXT_CLOSED);
    }
}

/// Closing a page or its context ends an eval waiting on it at once, not at its timeout.
#[tokio::test]
async fn closing_a_page_or_its_context_ends_its_waits() {
    let browser = Browser::new(HashMap::new(), Some(Arc::new(site())), false, true);
    let context = browser.new_context().await.unwrap();
    let alone = browser.new_page(URL).await.unwrap();
    let in_context = context.new_page(URL).await.unwrap();
    let never = || "new Promise(() => {})".to_string();
    let started = Instant::now();
    let (outcome, ()) = tokio::join!(alone.eval(never(), Wait::Promise), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        alone.close();
    });
    assert!(matches!(outcome, Err(EvalError::Other(_))), "{outcome:?}");
    let (outcome, ()) = tokio::join!(in_context.eval(never(), Wait::Promise), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        context.close();
    });
    assert!(
        matches!(&outcome, Err(EvalError::Other(message)) if message == CONTEXT_CLOSED),
        "{outcome:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A navigation or a page opening, still loading as its context closes, fails as the context
/// does, not as if the runtime had gone.
#[tokio::test]
async fn commands_in_flight_as_the_context_closes_say_so() {
    let mock = site();
    const HANG: &str = "http://testserver/hang";
    mock.hang(HANG);
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock)), false, true);
    for opening in [false, true] {
        let context = browser.new_context().await.unwrap();
        let page = context.new_page(URL).await.unwrap();
        let (outcome, ()) = tokio::join!(
            async {
                if opening {
                    context.new_page(HANG).await.map(drop)
                } else {
                    page.goto(HANG).await
                }
            },
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                context.close();
            }
        );
        assert!(
            matches!(&outcome, Err(EvalError::Other(message)) if message == CONTEXT_CLOSED),
            "opening: {opening}, {outcome:?}"
        );
    }
}

/// An iframe of another site runs in a script thread of its own, on the data threads of its
/// page all the same.
#[tokio::test]
async fn an_iframe_of_another_site_keeps_to_the_cookies_of_its_context() {
    const OTHER: &str = "http://other.test/";
    const SEEN: &str = "http://other.test/seen";
    let mock = MockFetchBackend::new();
    mock.html(URL, "<iframe src='http://other.test/frame'></iframe>");
    mock.html(OTHER, "");
    mock.html(
        "http://other.test/frame",
        "<script>fetch('/seen', { headers: { 'x-document-cookie': document.cookie } })</script>",
    );
    mock.text(SEEN, "ok");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false, true);
    let contexts = [
        browser.new_context().await.unwrap(),
        browser.new_context().await.unwrap(),
    ];
    for (user, context) in contexts.iter().enumerate() {
        let page = context.new_page(OTHER).await.unwrap();
        arun_async(&page, &format!("document.cookie = 'user={user}'")).await;
    }

    for (user, context) in contexts.iter().enumerate() {
        let seen = || mock.requests().into_iter().filter(|r| r.url == SEEN);
        let before = seen().count();
        let _page = context.new_page(URL).await.unwrap();
        settled("the iframe never fetched", || seen().count() == before).await;
        let request = seen().next_back().unwrap();
        let cookie = format!("user={user}");
        assert_eq!(request.header("x-document-cookie"), Some(cookie.as_str()));
        assert_eq!(request.header("cookie"), Some(cookie.as_str()));
    }
}

const SHARED_WORKER_JS: &[u8] = b"let connections = 0;
onconnect = ({ ports: [port] }) => {
  port.postMessage(++connections);
  port.onmessage = async ({ data }) => port.postMessage(await (await fetch(data)).text());
};";

/// Connects the page to the shared worker, for how many connections that made, and asks it to
/// fetch `url`.
async fn shared_worker_fetch(page: &Page, url: &str) -> u32 {
    let js = format!(
        "new Promise(resolve => {{
           const {{ port }} = new SharedWorker('/shared.js');
           port.onmessage = ({{ data: connections }}) => {{
             port.onmessage = () => resolve(connections);
             port.postMessage('{url}');
           }};
         }})"
    );
    aeval_async(page, &js).await
}

#[tokio::test]
async fn a_shared_worker_keeps_to_the_site_data_of_its_context() {
    let mock = site();
    let headers = [("content-type", "text/javascript")];
    mock.reply(
        "http://testserver/shared.js",
        200,
        &headers,
        SHARED_WORKER_JS,
    );
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false, true);
    let cookie = || mock.last_request().header("cookie").map(str::to_owned);

    let context = browser.new_context().await.unwrap();
    let first = context.new_page(URL).await.unwrap();
    arun_async(&first, "document.cookie = 'top=1'").await;
    assert_eq!(shared_worker_fetch(&first, "/echo").await, 1);
    assert_eq!(cookie().as_deref(), Some("top=1"));
    shared_worker_fetch(&first, "/login").await;
    shared_worker_fetch(&first, CACHED).await;
    let cookie_of_page = sent_cookie(&first, &mock).await;
    assert_eq!(cookie_of_page.as_deref(), Some("top=1; sid=secret"));
    fetch_text(&first, CACHED).await;
    assert_eq!(cached_hits(&mock), 1, "the page shares its worker's cache");

    let same = context.new_page(URL).await.unwrap();
    assert_eq!(
        shared_worker_fetch(&same, "/echo").await,
        4,
        "a page of the same context connects to the same worker"
    );
    assert_eq!(cookie().as_deref(), Some("top=1; sid=secret"));

    let second = browser.new_page(URL).await.unwrap();
    assert_eq!(shared_worker_fetch(&second, "/echo").await, 1);
    assert_eq!(cookie(), None);
    shared_worker_fetch(&second, CACHED).await;
    assert_eq!(cached_hits(&mock), 2, "the second worker has no cache yet");
}

/// Records the `storage` events of the page and what the `BroadcastChannel` "c" brings it.
const LISTEN_JS: &str = "window.heard = [];
addEventListener('storage', ({ key, newValue }) => heard.push(`storage ${key}=${newValue}`));
window.channel = new BroadcastChannel('c');
channel.addEventListener('message', ({ data }) => heard.push(`message ${data}`));";

/// What `page` heard, once it heard `count` things or some time has passed.
async fn heard(page: &Page, count: usize) -> Vec<String> {
    let js = format!(
        "new Promise(resolve => {{
           const started = Date.now();
           const check = () => heard.length >= {count} || Date.now() - started > 300
             ? resolve([...heard].sort()) : setTimeout(check, 5);
           check();
         }})"
    );
    aeval_async(page, &js).await
}

#[tokio::test]
async fn storage_events_and_broadcasts_reach_only_the_pages_of_their_context() {
    let browser = Browser::new(HashMap::new(), Some(Arc::new(site())), false, true);
    let context = browser.new_context().await.unwrap();
    let first = context.new_page(URL).await.unwrap();
    let same = context.new_page(URL).await.unwrap();
    let other_context = browser.new_context().await.unwrap();
    let other = other_context.new_page(URL).await.unwrap();
    let alone = browser.new_page(URL).await.unwrap();
    for page in [&first, &same, &other, &alone] {
        arun_async(page, LISTEN_JS).await;
    }
    let tell =
        |value: u8| format!("localStorage.setItem('k', '{value}'); channel.postMessage('{value}')");
    const NOTHING: [&str; 0] = [];

    arun_async(&first, &tell(1)).await;
    assert_eq!(heard(&same, 2).await, ["message 1", "storage k=1"]);
    assert_eq!(heard(&other, 1).await, NOTHING);
    assert_eq!(heard(&alone, 1).await, NOTHING);

    arun_async(&alone, &tell(2)).await;
    arun_async(&other, &tell(3)).await;
    assert_eq!(heard(&first, 1).await, NOTHING);
    assert_eq!(heard(&same, 3).await, ["message 1", "storage k=1"]);
    assert_eq!(heard(&other, 1).await, NOTHING);
    assert_eq!(heard(&alone, 1).await, NOTHING);
}

/// Nothing tests that pages keep their IndexedDB databases apart, as the tests above do for
/// cookies, web storage and the HTTP cache, so the pref that turns IndexedDB on stays off.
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
    let (core, core_messages) = generic_channel::channel().unwrap();
    let (client, client_messages) = generic_channel::channel().unwrap();
    let (indexeddb, indexeddb_messages) = generic_channel::channel().unwrap();
    let (web, web_messages) = generic_channel::channel().unwrap();
    let (cache, cache_messages) = generic_channel::channel().unwrap();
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
    let soon = Duration::from_secs(2);
    let told = core_messages.try_recv_timeout(soon);
    assert!(matches!(told, Ok(CoreResourceMsg::Exit(_))));
    let told = client_messages.try_recv_timeout(soon);
    assert!(matches!(told, Ok(ClientStorageThreadMessage::Exit(_))));
    let told = indexeddb_messages.try_recv_timeout(soon);
    let exit = |message| matches!(message, IndexedDBThreadMsg::Sync(SyncOperation::Exit(_)));
    assert!(told.is_ok_and(exit));
    let told = web_messages.try_recv_timeout(soon);
    assert!(matches!(told, Ok(WebStorageThreadMsg::Exit(_))));
    let told = cache_messages.try_recv_timeout(soon);
    assert!(matches!(told, Ok(CacheStorageThreadMessage::Exit(_))));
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
    // Each opens and closes six pages.
    const ROUNDS: usize = 10;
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
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock.clone())), false, true);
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
        let waiting = || !url.ends_with("timer") && pings() == pinged;
        settled(&format!("the worker of {url} never fetched"), waiting).await;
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
    let open_and_close_each = async || {
        for path in ["timer", "worker", "shared", "connecting"] {
            open_and_close(&format!("http://testserver/{path}")).await;
        }
        // Two pages on the same data threads, which go with the last of them and the context.
        let context = browser.new_context().await.unwrap();
        let first = context.new_page("http://testserver/shared").await.unwrap();
        let _second = context.new_page("http://testserver/timer").await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(first);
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

    for _ in 0..ROUNDS {
        open_and_close_each().await;
    }
    let grown = || thread_count() > threads;
    settled("threads of closed pages remain", grown).await;
    let grown = || entries() > files;
    settled("temporary directories of closed pages remain", grown).await;
    assert_eq!(PANICS.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn each_page_has_a_clipboard_of_its_own() {
    // A secure origin: `navigator.clipboard` is `[SecureContext]`.
    let url = "http://localhost/";
    let mock = MockFetchBackend::new();
    mock.html(url, "");
    let browser = Browser::new(HashMap::new(), Some(Arc::new(mock)), false, true);
    let context = browser.new_context().await.unwrap();
    let first = context.new_page(url).await.unwrap();
    let of_the_context = context.new_page(url).await.unwrap();
    let alone = browser.new_page(url).await.unwrap();

    arun_async(&first, "navigator.clipboard.writeText('copied')").await;
    let read_js = "navigator.clipboard.readText()";
    assert_eq!(aeval_async::<String>(&first, read_js).await, "copied");
    assert_eq!(aeval_async::<String>(&of_the_context, read_js).await, "");
    assert_eq!(aeval_async::<String>(&alone, read_js).await, "");
}
