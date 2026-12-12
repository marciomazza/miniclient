//! In-memory `FetchBackend` for the ported fetch suites -- no sockets, no HTTP crate, no
//! Python. Routes are keyed by exact URL (like `httpx_mock.add_response(url=...)`); every
//! request is recorded for assertions; a `hang` route stays pending until `abort()` ends it,
//! mirroring `fetch.py`'s in-flight `pending` map.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use _miniclient::browser::Page;
use _miniclient::ops::{FetchBackend, FetchRequest, FetchResponse};
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::oneshot;

#[derive(Clone)]
enum Route {
    Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Hang,
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// Case-insensitive header lookup -- `Headers` lowercases names per spec, but assert on
    /// intent, not that quirk.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json_body(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

#[derive(Default)]
struct Inner {
    routes: Mutex<HashMap<String, Route>>,
    requests: Mutex<Vec<RecordedRequest>>,
    inflight: Mutex<HashMap<String, oneshot::Sender<()>>>,
    aborted: Mutex<Vec<String>>,
    delays: Mutex<HashMap<String, std::time::Duration>>,
}

#[derive(Clone, Default)]
pub struct MockFetchBackend(Arc<Inner>);

impl MockFetchBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn route(&self, url: &str, route: Route) -> &Self {
        self.0
            .routes
            .lock()
            .expect("mock lock poisoned")
            .insert(url.to_string(), route);
        self
    }

    pub fn reply(&self, url: &str, status: u16, headers: &[(&str, &str)], body: &[u8]) -> &Self {
        self.route(
            url,
            Route::Reply {
                status,
                headers: headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                body: body.to_vec(),
            },
        )
    }

    pub fn html(&self, url: &str, body: &str) -> &Self {
        self.reply(url, 200, &[("content-type", "text/html")], body.as_bytes())
    }

    pub fn text(&self, url: &str, body: &str) -> &Self {
        self.reply(url, 200, &[("content-type", "text/plain")], body.as_bytes())
    }

    pub fn json(&self, url: &str, body: Value) -> &Self {
        self.reply(
            url,
            200,
            &[("content-type", "application/json")],
            body.to_string().as_bytes(),
        )
    }

    pub fn status(&self, url: &str, status: u16) -> &Self {
        self.reply(url, status, &[], b"")
    }

    pub fn redirect(&self, url: &str, location: &str) -> &Self {
        self.reply(url, 302, &[("location", location)], b"")
    }

    /// The answer to the CORS preflight (`OPTIONS`) of `url`, apart from its actual response.
    pub fn preflight(&self, url: &str, headers: &[(&str, &str)]) -> &Self {
        self.reply(&format!("OPTIONS {url}"), 204, headers, b"")
    }

    /// Holds the reply to `url` for `delay`, longer than the page's own zero timers take.
    pub fn delay(&self, url: &str, delay: std::time::Duration) -> &Self {
        self.0
            .delays
            .lock()
            .expect("mock lock poisoned")
            .insert(url.to_string(), delay);
        self
    }

    pub fn hang(&self, url: &str) -> &Self {
        self.route(url, Route::Hang)
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.0.requests.lock().expect("mock lock poisoned").clone()
    }

    pub fn last_request(&self) -> RecordedRequest {
        self.0
            .requests
            .lock()
            .expect("mock lock poisoned")
            .last()
            .cloned()
            .expect("a request was made")
    }

    /// Blocks until `count` requests wait on `hang` routes, so a test aborts a request only once
    /// it has reached the backend.
    pub fn wait_hanging(&self, count: usize) {
        self.wait_until("requests on hang routes", count, |inner| {
            inner.inflight.lock().expect("mock lock poisoned").len()
        });
    }

    /// Blocks until `count` hanging requests were aborted: the abort reaches the backend on the
    /// engine thread, after the fetch has already rejected or the page has closed.
    pub fn wait_aborted(&self, count: usize) {
        self.wait_until("aborted requests", count, |inner| {
            inner.aborted.lock().expect("mock lock poisoned").len()
        });
    }

    fn wait_until(&self, what: &str, count: usize, current: impl Fn(&Inner) -> usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while current(&self.0) < count {
            assert!(
                std::time::Instant::now() < deadline,
                "expected {count} {what}, got {}",
                current(&self.0)
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub fn aborted(&self) -> Vec<String> {
        self.0.aborted.lock().expect("mock lock poisoned").clone()
    }
}

#[async_trait(?Send)]
impl FetchBackend for MockFetchBackend {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, String> {
        self.0
            .requests
            .lock()
            .expect("mock lock poisoned")
            .push(RecordedRequest {
                url: req.url.clone(),
                method: req.method.clone(),
                headers: req.headers.clone(),
                body: req.body.as_deref().unwrap_or_default().to_vec(),
            });

        let route = {
            let routes = self.0.routes.lock().expect("mock lock poisoned");
            let preflight = format!("OPTIONS {}", req.url);
            routes
                .get(&preflight)
                .filter(|_| req.method == "OPTIONS")
                .or_else(|| routes.get(&req.url))
                .cloned()
        }
        .ok_or_else(|| format!("mock: no route for {}", req.url))?;
        let delay = self
            .0
            .delays
            .lock()
            .expect("mock lock poisoned")
            .get(&req.url)
            .copied();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        match route {
            Route::Hang => {
                let (tx, rx) = oneshot::channel();
                self.0
                    .inflight
                    .lock()
                    .expect("mock lock poisoned")
                    .insert(req.id.clone(), tx);
                // Wakes with an error the moment abort() drops the sender.
                let _ = rx.await;
                Err("mock: request aborted".to_string())
            }
            Route::Reply {
                status,
                mut headers,
                body,
            } => {
                // A server open to any origin unless a route says otherwise, so tests of fetch
                // mechanics don't depend on the page's own origin.
                let preflight = req.method == "OPTIONS";
                for (name, default) in [
                    ("access-control-allow-origin", "*"),
                    ("access-control-allow-methods", "*"),
                    ("access-control-allow-headers", "*, authorization"),
                ] {
                    // Only the origin applies to every response; the others answer preflights.
                    let applies = preflight || name.ends_with("origin");
                    if applies && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
                        headers.push((name.into(), default.into()));
                    }
                }
                Ok(FetchResponse {
                    status,
                    status_text: String::new(),
                    headers,
                    body: Some(body),
                    url: req.url,
                })
            }
        }
    }

    fn abort(&self, request_id: &str) -> Result<(), String> {
        // Dropping the sender wakes the pending `rx.await` in `fetch`, if it is still polled.
        let hanging = self
            .0
            .inflight
            .lock()
            .expect("mock lock poisoned")
            .remove(request_id);
        if hanging.is_some() {
            self.0
                .aborted
                .lock()
                .expect("mock lock poisoned")
                .push(request_id.to_string());
        }
        Ok(())
    }
}

/// Where [`page_with_mock`] puts its page. Not localhost: a localhost page counts as secure,
/// so mixed-content rules would block its fetches to other `http://` hosts.
pub const APP_URL: &str = "http://app.example.com/";

/// A page with the mock as its fetch backend, showing an empty page at [`APP_URL`].
pub fn page_with_mock(mock: &MockFetchBackend) -> Page {
    super::block_on(empty_page_at(HashMap::new(), mock, APP_URL))
}

/// Where [`blank_page`] starts: away from the URLs tests route, so it never shadows one.
pub const BLANK_URL: &str = "http://localhost/blank";

/// A page whose fetch backend is `mock`, at an empty document, for tests where how the page got
/// its first document does not matter.
pub async fn blank_page(mock: &MockFetchBackend) -> Page {
    empty_page_at(HashMap::new(), mock, BLANK_URL).await
}

/// Like [`blank_page`], with `mounts` served ahead of the mock.
pub async fn blank_page_with_mounts(
    mounts: HashMap<String, std::path::PathBuf>,
    mock: &MockFetchBackend,
) -> Page {
    empty_page_at(mounts, mock, BLANK_URL).await
}

async fn empty_page_at(
    mounts: HashMap<String, std::path::PathBuf>,
    mock: &MockFetchBackend,
    url: &str,
) -> Page {
    mock.html(url, "");
    let page = super::page_at(mounts, Arc::new(mock.clone()), url).await;
    // Tests count the requests their page makes, not the one that loaded it.
    mock.0.requests.lock().expect("mock lock poisoned").clear();
    page
}

/// Where [`open`] serves its document: the blank page's own URL, so relative URLs in `html`
/// resolve as they would on it.
pub const PAGE_URL: &str = "http://localhost/";

/// Navigates `page`, whose fetch backend is `mock`, to a document holding `html`.
pub async fn open(page: &Page, mock: &MockFetchBackend, html: &str) {
    mock.html(PAGE_URL, html);
    page.goto(PAGE_URL).await.expect("the page loads");
}
