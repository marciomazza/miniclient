//! Pyo3-agnostic async core for the ergonomic DOM-query surface: `browser::Page` owns one page
//! of the engine in `runtime`, and the pyclass `Page` in `src/lib.rs` wraps it. Driven directly
//! by `cargo test`/`tokio::test`, no pyo3/GIL involved.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use servo::JSValue;
use tokio::sync::oneshot;
use url::Url;

use crate::headed;
use crate::runtime::{self, Backend, EvalError, EvalOutcome, Wait, closed};

fn json_str(s: &str) -> String {
    serde_json::to_string(s).expect("a &str always serializes to JSON")
}

/// A script that runs `code` with the element as `this`, throwing if the element is gone. The
/// strict-mode function that takes to bind keeps what `code` declares or assigns off `globalThis`.
fn element_js(handle: &str, code: &str) -> String {
    format!(
        "(function () {{\n  'use strict';\n  if (!this) throw new Error({});\n  return eval({});\n}}).call(window.webdriverElement({}));",
        json_str(&runtime::not_found_message(handle)),
        json_str(code.trim()),
        json_str(handle)
    )
}

/// Every element matching `selector` under the element `root`, or without one in the document,
/// whose `textContent` contains `text` when given.
async fn find_all(
    view: &runtime::Handle,
    root: Option<&str>,
    selector: &str,
    text: Option<&str>,
) -> Result<Vec<Element>, EvalError> {
    let ids = view
        .send_find(
            root.map(String::from),
            selector.into(),
            text.map(String::from),
        )
        .await
        .unwrap_or_else(|_| Err(closed()))?;
    Ok(ids.into_iter().map(|id| Element::new(*view, id)).collect())
}

async fn eval(view: &runtime::Handle, source: String, wait: Wait) -> EvalOutcome {
    view.send_eval(source, wait)
        .await
        .unwrap_or_else(|_| Err(closed()))
}

/// Holds still for `MINI_SLOWMO_MS` after a page action, so a run can be followed by eye.
async fn slowmo() -> Result<(), EvalError> {
    let duration = headed::slowmo().map_err(EvalError::Other)?;
    if !duration.is_zero() {
        runtime::pause(duration).await.map_err(|_| closed())?;
    }
    Ok(())
}

type Opening = oneshot::Receiver<Result<runtime::Handle, EvalError>>;

/// Where a page starts: `url`, resolved against [`runtime::BLANK_URL`].
fn first_url(url: &str) -> Result<Url, EvalError> {
    runtime::blank_url()
        .join(url)
        .map_err(|e| EvalError::Other(format!("invalid URL {url}: {e}")))
}

/// The page at `first`, as its only history entry: `blank`, booted ahead, taken there, or else
/// the `WebView` that `open` opens there. It keeps `context` open.
async fn page_at(
    blank: Option<runtime::Handle>,
    first: Url,
    context: Option<Arc<OpenContext>>,
    open: impl FnOnce(Url) -> Opening,
) -> Result<Page, EvalError> {
    let page = match blank {
        Some(view) => {
            let page = Page {
                view,
                context: Mutex::new(context),
            };
            // A prebooted page sits at the blank page, which the first document replaces.
            view.send_navigate(first.as_str(), true)
                .await
                .unwrap_or_else(|_| Err(closed()))?;
            page
        }
        None => Page {
            view: open(first).await.unwrap_or_else(|_| Err(closed()))?,
            context: Mutex::new(context),
        },
    };
    slowmo().await?;
    Ok(page)
}

/// Source of Pages. With `preboot`, it keeps one opening ahead at the blank page, so taking a
/// page rarely waits for a `WebView`; without it, every take opens one on the spot, straight at
/// its URL, saving that extra `WebView`.
pub struct Browser {
    /// Serves each URL prefix from a local directory, ahead of the backend.
    mounts: HashMap<String, PathBuf>,
    /// Answers every other request of every page; without one, pages reach mounts only.
    backend: Option<Backend>,
    preboot: bool,
    /// Whether settles fire short timers at once, advancing the page's clock to them.
    virtual_clock: bool,
    next: Mutex<Option<Opening>>,
    /// Every page opened outside a context, for `close`. Closing one already gone is a no-op.
    pages: Mutex<Vec<runtime::Handle>>,
    /// Every context opened, for `close`.
    contexts: Mutex<Vec<Weak<OpenContext>>>,
}

impl Browser {
    pub fn new(
        mounts: HashMap<String, PathBuf>,
        backend: Option<Backend>,
        preboot: bool,
        virtual_clock: bool,
    ) -> Self {
        let next = preboot
            .then(|| runtime::open(mounts.clone(), backend.clone(), None, None, virtual_clock));
        Self {
            mounts,
            backend,
            preboot,
            virtual_clock,
            next: Mutex::new(next),
            pages: Mutex::default(),
            contexts: Mutex::default(),
        }
    }

    /// The blank `WebView` booted ahead, with cookies, storage and HTTP cache of its own, once
    /// it has opened; the next one starts booting.
    async fn take_blank(&self) -> Result<Option<runtime::Handle>, EvalError> {
        let prebooted = {
            let mut next = self.next.lock().expect("preboot mutex poisoned");
            let prebooted = next.take();
            if self.preboot {
                *next = Some(runtime::open(
                    self.mounts.clone(),
                    self.backend.clone(),
                    None,
                    None,
                    self.virtual_clock,
                ));
            }
            prebooted
        };
        match prebooted {
            Some(opening) => opening.await.unwrap_or_else(|_| Err(closed())).map(Some),
            None => Ok(None),
        }
    }

    /// Opens a page at `url`, resolved against [`runtime::BLANK_URL`], as its only history
    /// entry. A new page starts with no cookies, storage or cached responses, in a context
    /// only it uses. Fails, closing the page, when its first document cannot load.
    pub async fn new_page(&self, url: &str) -> Result<Page, EvalError> {
        let first = first_url(url)?;
        let blank = self.take_blank().await?;
        let (mounts, backend) = (self.mounts.clone(), self.backend.clone());
        let virtual_clock = self.virtual_clock;
        let open = |first| runtime::open(mounts, backend, Some(first), None, virtual_clock);
        let page = page_at(blank, first, None, open).await?;
        self.pages
            .lock()
            .expect("pages mutex poisoned")
            .push(page.view);
        Ok(page)
    }

    /// Opens a context with no cookies, storage or cached responses. Its first page takes the
    /// `WebView` booted ahead.
    pub async fn new_context(&self) -> Result<Context, EvalError> {
        let blank = self.take_blank().await?;
        let opened = runtime::new_context(blank).await;
        let context = Arc::new(OpenContext {
            context: opened.unwrap_or_else(|_| Err(closed()))?,
            blank: Mutex::new(blank),
        });
        self.contexts
            .lock()
            .expect("contexts mutex poisoned")
            .push(Arc::downgrade(&context));
        Ok(Context {
            mounts: self.mounts.clone(),
            backend: self.backend.clone(),
            virtual_clock: self.virtual_clock,
            context,
        })
    }

    /// Closes every page and context this opened, blocking until they are gone. Their `Page`s
    /// and `Context`s stay usable, failing.
    pub fn close(&self) {
        let pages = std::mem::take(&mut *self.pages.lock().expect("pages mutex poisoned"));
        pages.into_iter().for_each(runtime::close);
        let contexts = std::mem::take(&mut *self.contexts.lock().expect("contexts mutex poisoned"));
        contexts
            .iter()
            .filter_map(Weak::upgrade)
            .for_each(|context| context.close());
        // Closes their windows now, not on the next pump, which may never come.
        headed::pump();
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let next = self.next.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(mut opening) = next.take() {
            // A page still opening is closed by the runtime once nobody can receive it.
            opening.close();
            if let Ok(Ok(view)) = opening.try_recv() {
                runtime::close(view);
            }
        }
    }
}

/// A context for as long as its `Context` lives or one of its `Page`s is open: the last of
/// them to go closes it.
struct OpenContext {
    context: runtime::Context,
    /// The blank `WebView` booted ahead, until the first page takes it.
    blank: Mutex<Option<runtime::Handle>>,
}

impl OpenContext {
    fn close(&self) {
        // The runtime closes it with the context, and is the one to tell the next page so.
        self.blank.lock().expect("blank mutex poisoned").take();
        runtime::close_context(self.context);
        // Closes their windows now, not on the next pump, which may never come.
        headed::pump();
    }
}

impl Drop for OpenContext {
    fn drop(&mut self) {
        self.close();
    }
}

/// Source of Pages that share cookies, web storage and HTTP cache, like the tabs of a browser,
/// and see none of another context. Its pages keep it open after this is dropped.
pub struct Context {
    mounts: HashMap<String, PathBuf>,
    backend: Option<Backend>,
    virtual_clock: bool,
    context: Arc<OpenContext>,
}

impl Context {
    /// Opens a page at `url` like [`Browser::new_page`], but sharing what the other pages of
    /// this context stored.
    pub async fn new_page(&self, url: &str) -> Result<Page, EvalError> {
        let first = first_url(url)?;
        let blank = (self.context.blank.lock())
            .expect("blank mutex poisoned")
            .take();
        let (mounts, backend) = (self.mounts.clone(), self.backend.clone());
        let (context, virtual_clock) = (self.context.context, self.virtual_clock);
        let open =
            |first| runtime::open(mounts, backend, Some(first), Some(context), virtual_clock);
        page_at(blank, first, Some(self.context.clone()), open).await
    }

    /// Closes every page this opened, blocking until they are gone. Their `Page`s stay usable,
    /// failing, and so does this, which opens no more pages. Closing twice is harmless.
    pub fn close(&self) {
        self.context.close();
    }
}

/// One page: a `WebView` on the engine thread, closed when this is dropped.
pub struct Page {
    view: runtime::Handle,
    /// Kept open by this page until it closes, when it was opened in a context.
    context: Mutex<Option<Arc<OpenContext>>>,
}

impl Page {
    /// Cannot return before the page is gone. Closing twice is harmless.
    pub fn close(&self) {
        runtime::close(self.view);
        let context = self.context.lock().expect("context mutex poisoned").take();
        // The last of a context to go closes it, which blocks: not under the lock.
        drop(context);
        headed::pump();
    }

    /// Evaluate `source` as a top-level script against `globalThis`.
    pub async fn eval(&self, source: String, wait: Wait) -> EvalOutcome {
        eval(&self.view, source, wait).await
    }

    /// The URL of the current document, as `location.href` reads it.
    pub async fn url(&self) -> Result<String, EvalError> {
        self.view.send_url().await.unwrap_or_else(|_| Err(closed()))
    }

    /// Return the first element matching `selector`, or `None` if nothing matches. `text`, when
    /// given, further restricts matches to elements whose `textContent` contains it.
    pub async fn find(
        &self,
        selector: &str,
        text: Option<&str>,
    ) -> Result<Option<Element>, EvalError> {
        let found = find_all(&self.view, None, selector, text).await?;
        Ok(found.into_iter().next())
    }

    /// Return every element matching `selector` (optionally filtered by `text`, see [`find`]).
    pub async fn find_all(
        &self,
        selector: &str,
        text: Option<&str>,
    ) -> Result<Vec<Element>, EvalError> {
        find_all(&self.view, None, selector, text).await
    }

    /// Binds the global `name` to `callable`, in this document and every one that replaces it.
    /// A call runs on the page's script thread, holding that page, and no other, until it returns.
    /// One that panics throws an `OperationError` with the panic's message to the calling script.
    /// A frame's document gets none of these globals.
    pub async fn register_rust_function(
        &self,
        name: String,
        callable: Arc<runtime::RustCallable>,
    ) -> EvalOutcome {
        self.view
            .send_register_rust_function(name, callable)
            .await
            .unwrap_or_else(|_| Err(closed()))
    }

    /// Fetch and load the document at `url`, resolved against the current one. Cookies and
    /// history carry over; elements found before then stop working.
    pub async fn goto(&self, url: &str) -> Result<(), EvalError> {
        self.view
            .send_navigate(url, false)
            .await
            .unwrap_or_else(|_| Err(closed()))?;
        slowmo().await
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.close();
    }
}

/// Holds a copy of its page's [`runtime::Handle`], not the [`Page`] itself, so it never keeps
/// the page open and stays usable, failing, after the page is closed or dropped.
pub struct Element {
    /// The WebDriver id Servo gave the node.
    handle: String,
    view: runtime::Handle,
}

impl Element {
    fn new(view: runtime::Handle, handle: String) -> Self {
        Self { handle, view }
    }

    /// Generic escape-hatch eval, `this` bound to this element -- backs the Python facade's
    /// `Element.eval()`. Waits for a returned promise, but not for the event loop to drain.
    pub async fn eval(&self, code: &str) -> EvalOutcome {
        eval(&self.view, element_js(&self.handle, code), Wait::Promise).await
    }

    async fn property(&self, name: &'static str) -> Result<JSValue, EvalError> {
        self.view
            .send_property(self.handle.clone(), name)
            .await
            .unwrap_or_else(|_| Err(closed()))
    }

    async fn string_property(&self, name: &'static str) -> Result<String, EvalError> {
        match self.property(name).await? {
            JSValue::String(value) => Ok(value),
            other => Err(EvalError::Other(format!("unexpected {name} {other:?}"))),
        }
    }

    pub async fn text(&self) -> Result<String, EvalError> {
        self.string_property("textContent").await
    }

    pub async fn inner_html(&self) -> Result<String, EvalError> {
        self.string_property("innerHTML").await
    }

    pub async fn html(&self) -> Result<String, EvalError> {
        self.string_property("outerHTML").await
    }

    pub async fn tag_name(&self) -> Result<String, EvalError> {
        self.string_property("tagName").await
    }

    pub async fn attr(&self, name: &str) -> Result<Option<String>, EvalError> {
        self.view
            .send_attribute(self.handle.clone(), name.into())
            .await
            .unwrap_or_else(|_| Err(closed()))
    }

    /// The parent element, or `None` if it has none (e.g. the root `<html>` element, or it's
    /// been removed from the DOM).
    pub async fn parent(&self) -> Result<Option<Element>, EvalError> {
        match self.property("parentElement").await? {
            JSValue::Element(id) => Ok(Some(Element::new(self.view, id))),
            JSValue::Null => Ok(None),
            other => Err(EvalError::Other(format!("unexpected parent {other:?}"))),
        }
    }

    /// Like [`Page::find`], scoped to this element's descendants.
    pub async fn find(
        &self,
        selector: &str,
        text: Option<&str>,
    ) -> Result<Option<Element>, EvalError> {
        let found = find_all(&self.view, Some(&self.handle), selector, text).await?;
        Ok(found.into_iter().next())
    }

    /// Like [`Page::find_all`], scoped to this element's descendants.
    pub async fn find_all(
        &self,
        selector: &str,
        text: Option<&str>,
    ) -> Result<Vec<Element>, EvalError> {
        find_all(&self.view, Some(&self.handle), selector, text).await
    }

    /// Dispatch a DOM event and wait for the page to settle. The event is of the class its type
    /// calls for, such as `KeyboardEvent` for `keydown`, so `event_init` reaches the fields of
    /// that class; it defaults to `{bubbles: true, cancelable: true}` when `None`.
    pub async fn trigger(
        &self,
        event: &str,
        event_init: Option<&serde_json::Value>,
    ) -> Result<(), EvalError> {
        let init = match event_init {
            Some(init) => init.to_string(),
            None => r#"{"bubbles": true, "cancelable": true}"#.into(),
        };
        let event = event.into();
        self.act(runtime::Action::Trigger { event, init }).await?;
        slowmo().await
    }

    /// Click the element's center as a user would, with trusted pointer and mouse events,
    /// focus and native activation, and wait for the page to settle. The events go to this
    /// element even when another covers it.
    pub async fn click(&self) -> Result<(), EvalError> {
        self.act(runtime::Action::Click).await?;
        slowmo().await
    }

    /// Fill the element as a user would and wait for the page to settle: text is typed over
    /// the selected text with trusted events, then the blur makes the engine fire `change`;
    /// a date, color and the like take no typing, so get the value set at once.
    pub async fn fill(&self, value: &str) -> Result<(), EvalError> {
        self.act(runtime::Action::Fill(value.into())).await?;
        slowmo().await
    }

    /// Focus the element and type `value` into it key by key, with trusted keyboard events,
    /// and wait for the page to settle. Characters with no key of their own go in as an IME
    /// composition. An `<input>` not focused yet gets the text at its start, as in Playwright.
    pub async fn r#type(&self, value: &str) -> Result<(), EvalError> {
        self.act(runtime::Action::Type(value.into())).await?;
        slowmo().await
    }

    /// Select the options of this `<select>` whose value or label is in `values`, replacing the
    /// selection, and wait for the page to settle. Returns the selected values. Its `input` and
    /// `change` are not trusted: Servo fires trusted ones only from its own select popup.
    pub async fn select_option(&self, values: &[String]) -> Result<Vec<String>, EvalError> {
        let selected = self
            .act(runtime::Action::SelectOptions(values.into()))
            .await?;
        slowmo().await?;
        Ok(selected)
    }

    async fn act(&self, action: runtime::Action) -> Result<Vec<String>, EvalError> {
        self.view
            .send_act(self.handle.clone(), action)
            .await
            .unwrap_or_else(|_| Err(closed()))
    }

    /// Submit this `<form>` element and wait for it to settle -- native navigation if
    /// unintercepted, or just a settle-wait if a script (e.g. htmx) intercepts the submit.
    /// Fails on an element that is not a `<form>`.
    pub async fn request_submit(&self) -> Result<(), EvalError> {
        self.act(runtime::Action::RequestSubmit).await?;
        slowmo().await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::{Browser, JSValue, Opening, Page, first_url, page_at};
    use crate::ops::{FetchBackend, FetchRequest, FetchResponse};
    use crate::runtime::{CONTEXT_CLOSED, EvalError, SCRIPTS, Wait};

    /// Answers every request with an empty HTML document.
    struct Empty;

    #[async_trait::async_trait(?Send)]
    impl FetchBackend for Empty {
        async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, String> {
            Ok(FetchResponse {
                status: 200,
                status_text: String::new(),
                headers: vec![("content-type".into(), "text/html".into())],
                body: Some(Vec::new()),
                url: req.url,
            })
        }

        fn abort(&self, _request_id: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn browser() -> Browser {
        Browser::new(HashMap::new(), Some(Arc::new(Empty)), false, true)
    }

    async fn empty_page() -> Page {
        browser().new_page("/").await.unwrap()
    }

    #[test]
    fn opens_and_closes_concurrently() {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    let browser = browser();
                    for _ in 0..3 {
                        rt.block_on(browser.new_page("/")).unwrap().close();
                    }
                    // The last one closes via Drop instead.
                    rt.block_on(browser.new_page("/")).unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    /// The fastest of nine clicks on the button of a page with nothing else to do: a loaded
    /// machine only adds time, while a click held for rendering opportunities is never fast.
    async fn fastest_click() -> std::time::Duration {
        let page = empty_page().await;
        page.eval(
            "document.body.innerHTML = '<button>b</button>';".into(),
            Wait::None,
        )
        .await
        .unwrap();
        let button = page.find("button", None).await.unwrap().unwrap();
        let mut fastest = std::time::Duration::MAX;
        for _ in 0..9 {
            let started = std::time::Instant::now();
            button.click().await.unwrap();
            fastest = fastest.min(started.elapsed());
        }
        fastest
    }

    // Servo would hold each of the click's three events for its next rendering opportunity,
    // 20 ms apart, as mini sends them one at a time.
    #[tokio::test]
    async fn a_headless_click_does_not_wait_for_rendering_opportunities() {
        let fastest = fastest_click().await;
        assert!(
            fastest < std::time::Duration::from_millis(20),
            "{fastest:?}"
        );
    }

    #[tokio::test]
    async fn a_headed_click_keeps_a_browsers_timing() {
        crate::runtime::HEADED_TIMING.store(true, std::sync::atomic::Ordering::Relaxed);
        let fastest = fastest_click().await;
        assert!(
            fastest >= std::time::Duration::from_millis(20),
            "{fastest:?}"
        );
    }

    #[tokio::test]
    async fn a_headed_page_waits_timers_out() {
        crate::runtime::HEADED_TIMING.store(true, std::sync::atomic::Ordering::Relaxed);
        let page = empty_page().await;
        let started = std::time::Instant::now();
        page.eval("setTimeout(() => {}, 300)".into(), Wait::Settle)
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= std::time::Duration::from_millis(300),
            "{elapsed:?}"
        );
    }

    #[tokio::test]
    async fn find_locates_an_element_and_reads_it_back() {
        let page = empty_page().await;
        page.eval(
            r#"document.body.innerHTML = '<p id="a">hello <b>world</b></p>';"#.into(),
            Wait::None,
        )
        .await
        .expect("script must not error");

        let p = page.find("#a", None).await.unwrap().expect("must find #a");
        assert_eq!(p.text().await.unwrap(), "hello world");
        assert_eq!(p.inner_html().await.unwrap(), "hello <b>world</b>");
        assert_eq!(p.attr("id").await.unwrap(), Some("a".to_string()));
        assert_eq!(p.attr("missing").await.unwrap(), None);

        assert!(page.find("#nope", None).await.unwrap().is_none());
    }

    /// The general eval, of the page or of an element, and its wait for a promise.
    const EVAL: [&str; 2] = [
        "globalThis.__mini ? __mini.run(",
        "globalThis.__mini ? __mini.take(",
    ];
    /// The eval of a script that returns no promise.
    const RUN: [&str; 1] = ["globalThis.__mini ? __mini.run("];
    /// The settle probe. Wrappers injected into the page count its requests and timers, which
    /// Servo's fetch, XHR and timer code would have to be patched to count in Rust.
    const PROBE: &str = "(blocked) => globalThis.__mini ? __mini.busy(";
    /// The binding of a registered Rust function at registration, which goes through the eval.
    const BIND_NOW: &str = r#"globalThis.__mini ? __mini.run("__mini.bindRust("#;

    /// Awaits `call`, failing unless the scripts it sent the page start with each of `expected`
    /// and with nothing else.
    async fn sending<T>(
        method: &str,
        expected: &[&str],
        call: impl Future<Output = Result<T, EvalError>>,
    ) -> T {
        SCRIPTS.lock().unwrap().clear();
        let value = call.await.unwrap();
        let scripts = SCRIPTS.lock().unwrap();
        for script in scripts.iter() {
            let known = expected.iter().any(|origin| script.starts_with(origin));
            assert!(known, "{method} sent {script}");
        }
        for origin in expected {
            let sent = scripts.iter().any(|script| script.starts_with(origin));
            assert!(sent, "{method} sent no {origin}");
        }
        value
    }

    /// The public methods this file declares on `Page` and `Element`.
    fn declared() -> Vec<String> {
        let mut owner = None;
        let mut methods = Vec::new();
        for line in include_str!("browser.rs").lines() {
            if let Some(header) = line.strip_prefix("impl ") {
                owner = ["Page", "Element"]
                    .into_iter()
                    .find(|name| header == format!("{name} {{"));
            } else if line == "}" {
                owner = None;
            } else if let (Some(owner), Some(method)) = (owner, line.strip_prefix("    pub ")) {
                let method = method
                    .trim_start_matches("async ")
                    .trim_start_matches("fn ");
                let name = method.split('(').next().unwrap();
                methods.push(format!("{owner}::{name}"));
            }
        }
        methods.sort();
        methods
    }

    #[tokio::test]
    async fn only_the_general_eval_sends_javascript_of_its_own() {
        let senders = include_str!("runtime.rs").matches(".evaluate_javascript(");
        assert_eq!(senders.count(), 1, "a script that `SCRIPTS` would miss");
        let browser = browser();
        let page = sending("Browser::new_page", &[PROBE], browser.new_page("/")).await;
        let mut exercised = Vec::new();
        let mut on = |method: &'static str| {
            exercised.push(method.to_string());
            method
        };

        let callable = Arc::new(|_| serde_json::Value::Null);
        let bound = page.register_rust_function("host".into(), callable);
        sending(on("Page::register_rust_function"), &[BIND_NOW], bound).await;
        sending(on("Page::goto"), &[PROBE], page.goto("/next")).await;
        let url = sending(on("Page::url"), &[], page.url()).await;
        assert_eq!(url, "http://localhost/next");
        let html_js = r#"document.body.innerHTML = '<p id="p">a</p><button>go</button>' +
            '<input id="text"><input id="date" type="date">' +
            '<select><option>a</option><option>b</option></select>' +
            '<form onsubmit="event.preventDefault(); this.dataset.asked = host()"></form>'"#;
        sending(
            on("Page::eval"),
            &RUN,
            page.eval(html_js.into(), Wait::None),
        )
        .await;

        let body = sending(on("Page::find"), &[], page.find("body", None)).await;
        let body = body.unwrap();
        let found = sending(on("Page::find_all"), &[], page.find_all("p", Some("a"))).await;
        assert_eq!(found.len(), 1);
        let p = sending(on("Element::find"), &[], body.find("p", Some("a"))).await;
        let p = p.unwrap();
        let found = sending(on("Element::find_all"), &[], body.find_all("input", None)).await;
        let [text, date] = found.try_into().ok().unwrap();
        let find = async |selector| Ok(page.find(selector, None).await?.unwrap());
        let button = sending("Page::find", &[], find("button")).await;
        let select = sending("Page::find", &[], find("select")).await;
        let form = sending("Page::find", &[], find("form")).await;

        let width_js = "Promise.resolve(this.offsetWidth)";
        let width = sending(on("Element::eval"), &EVAL, p.eval(width_js)).await;
        assert!(width.is_some());
        assert_eq!(sending(on("Element::text"), &[], p.text()).await, "a");
        assert_eq!(
            sending(on("Element::inner_html"), &[], p.inner_html()).await,
            "a"
        );
        let html = sending(on("Element::html"), &[], p.html()).await;
        assert_eq!(html, r#"<p id="p">a</p>"#);
        assert_eq!(
            sending(on("Element::tag_name"), &[], p.tag_name()).await,
            "P"
        );
        let id = sending(on("Element::attr"), &[], p.attr("id")).await;
        assert_eq!(id.as_deref(), Some("p"));
        let parent = sending(on("Element::parent"), &[], p.parent()).await;
        assert!(parent.is_some());

        sending(on("Element::click"), &[PROBE], button.click()).await;
        sending(on("Element::fill"), &[PROBE], text.fill("bc")).await;
        sending(on("Element::fill"), &[PROBE], date.fill("2026-12-11")).await;
        sending(on("Element::r#type"), &[PROBE], text.r#type("a")).await;
        let picked = [String::from("b")];
        let selecting = select.select_option(&picked);
        let selected = sending(on("Element::select_option"), &[PROBE], selecting).await;
        assert_eq!(selected, picked);
        let triggering = select.trigger("change", None);
        sending(on("Element::trigger"), &[PROBE], triggering).await;
        let submitting = form.request_submit();
        sending(on("Element::request_submit"), &[PROBE], submitting).await;
        let value = text.property("value").await.unwrap();
        assert_eq!(value, JSValue::String("abc".into()));
        assert_eq!(
            form.attr("data-asked").await.unwrap().as_deref(),
            Some("null")
        );

        SCRIPTS.lock().unwrap().clear();
        page.close();
        exercised.push("Page::close".into());
        assert!(SCRIPTS.lock().unwrap().is_empty());

        exercised.sort();
        exercised.dedup();
        assert_eq!(exercised, declared());
    }

    #[tokio::test]
    async fn find_with_text_filters_matches() {
        let page = empty_page().await;
        page.eval(
            "document.body.innerHTML = '<p>no</p><p>yes match</p>';".into(),
            Wait::None,
        )
        .await
        .unwrap();

        let p = page.find("p", Some("match")).await.unwrap().unwrap();
        assert_eq!(p.text().await.unwrap(), "yes match");

        let all = page.find_all("p", None).await.unwrap();
        assert_eq!(all.len(), 2);
        let filtered = page.find_all("p", Some("match")).await.unwrap();
        assert_eq!(filtered.len(), 1);
    }

    #[tokio::test]
    async fn parent_and_nested_find_walk_the_tree() {
        let page = empty_page().await;
        page.eval(
            r#"document.body.innerHTML = '<div id="outer"><span>child</span></div>';"#.into(),
            Wait::None,
        )
        .await
        .unwrap();

        let span = page.find("span", None).await.unwrap().unwrap();
        let parent = span.parent().await.unwrap().expect("span has a parent");
        assert_eq!(parent.attr("id").await.unwrap(), Some("outer".to_string()));

        let found_from_outer = parent.find("span", None).await.unwrap();
        assert!(found_from_outer.is_some());

        let body = parent.parent().await.unwrap().unwrap();
        let html = body.parent().await.unwrap().unwrap();
        assert!(
            html.parent().await.unwrap().is_none(),
            "<html> has no parent"
        );
    }

    #[tokio::test]
    async fn element_outlives_a_closed_page_without_panicking() {
        let page = empty_page().await;
        page.eval("document.body.innerHTML = '<p>hi</p>';".into(), Wait::None)
            .await
            .unwrap();
        let p = page.find("p", None).await.unwrap().unwrap();
        page.close();

        assert!(p.text().await.is_err());
    }

    #[tokio::test]
    async fn closing_the_browser_closes_its_pages() {
        let browser = browser();
        let page = browser.new_page("/").await.unwrap();
        browser.close();

        assert!(page.find("body", None).await.is_err());
    }

    #[tokio::test]
    async fn the_first_page_of_a_context_takes_the_webview_booted_ahead() {
        let browser = Browser::new(HashMap::new(), Some(Arc::new(Empty)), true, true);
        let context = browser.new_context().await.unwrap();
        let blank = (context.context.blank.lock().unwrap()).expect("a WebView booted ahead");

        let first = context.new_page("/").await.unwrap();
        assert!(first.view == blank);
        let second = context.new_page("/").await.unwrap();
        assert!(second.view != blank);
    }

    #[tokio::test]
    async fn a_closed_page_lets_go_of_its_context() {
        let context = browser().new_context().await.unwrap();
        let page = context.new_page("/").await.unwrap();
        let open = Arc::downgrade(&context.context);
        drop(context);
        assert!(open.upgrade().is_some());

        page.close();
        assert!(open.upgrade().is_none());
    }

    #[tokio::test]
    async fn a_page_taken_as_its_context_closes_fails_as_the_context_does() {
        let browser = Browser::new(HashMap::new(), Some(Arc::new(Empty)), true, true);
        let context = browser.new_context().await.unwrap();
        let blank = context.context.blank.lock().unwrap().take();
        context.close();

        let open = |_| -> Opening { unreachable!("the page booted ahead is the one taken") };
        let opened = page_at(blank, first_url("/").unwrap(), None, open).await;
        let Err(EvalError::Other(message)) = opened else {
            panic!("a closed context opened a page");
        };
        assert_eq!(message, CONTEXT_CLOSED);
    }

    /// `Element` copies its page's handle rather than borrowing from `Page` (see the
    /// struct's own doc comment), so dropping the `Page` outright -- not just closing it --
    /// must tear the element's later access down silently too.
    #[tokio::test]
    async fn element_outlives_a_dropped_page_without_panicking() {
        let page = empty_page().await;
        page.eval("document.body.innerHTML = '<p>hi</p>';".into(), Wait::None)
            .await
            .unwrap();
        let p = page.find("p", None).await.unwrap().unwrap();
        drop(page);

        assert!(p.text().await.is_err());
    }

    /// [`Wait::None`] never waits for the event loop to drain; [`Wait::Settle`] always does.
    /// A pending short timer distinguishes them: only the settle-waiting path observes its
    /// effect. Long enough that the page, which runs on its own, cannot fire it first.
    #[tokio::test]
    async fn no_wait_does_not_drain_while_settle_does() {
        let page = empty_page().await;
        page.eval(
            "window.__ran = 0; setTimeout(() => { window.__ran = 1; }, 200);".into(),
            Wait::None,
        )
        .await
        .unwrap();

        // No settle-wait, so it answers before the timer fires.
        let before = page
            .eval("window.__ran".to_string(), Wait::None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before, "0");

        // Settle waits out the still-pending timer after its own (unrelated, non-promise)
        // script.
        page.eval("1".to_string(), Wait::Settle).await.unwrap();
        let after = page
            .eval("window.__ran".to_string(), Wait::None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after, "1");
    }
}
