//! The page engine: one process-wide Servo on a thread of its own, one `WebView` per
//! [`Runtime`]. Servo is `!Send` and only advances while that thread spins it, so a `Runtime`
//! is a handle that sends commands there and receives the answers on channels.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use servo::{
    EventLoopWaker, JSValue, JavaScriptEvaluationError, LoadStatus, NavigationRequest,
    RenderingContext, Servo, ServoBuilder, SiteData, SoftwareRenderingContext, StorageType,
    UserContentManager, UserScript, WebResourceLoad, WebResourceResponse, WebView, WebViewBuilder,
    WebViewDelegate,
};
use tokio::sync::{Notify, mpsc, oneshot};
use url::Url;

use crate::ops::{self, FetchRequest};

/// What a script produced, as JSON text, or nothing at all for `undefined`/`null`.
pub type EvalOutcome = Result<Option<String>, EvalError>;

/// A synchronous Rust function page JS can call by name, see [`Runtime::send_register_rust_function`].
pub type RustCallable = dyn Fn(Vec<serde_json::Value>) -> serde_json::Value + Send + Sync;

/// The JS exception an eval raised, with the fields of the thrown `Error` when it was one.
#[derive(Debug)]
pub struct JsError {
    pub name: Option<String>,
    pub message: Option<String>,
    pub stack: Option<String>,
    /// `String(exception)`, for a thrown value that is not an `Error`.
    pub exception_message: String,
}

/// A JS `Error` keeps its own three field names all the way to Python; anything else that can
/// go wrong in an eval is just a message.
#[derive(Debug)]
pub enum EvalError {
    Js(Box<JsError>),
    Other(String),
}

/// How long an eval holds its answer back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Run and marshal the value as is.
    None,
    /// Also resolve a returned promise, but not unrelated pending page work -- a script may
    /// legitimately own a long-lived timer.
    Promise,
    /// Also wait until no load, request or short timer is pending. For page interactions: a
    /// click handler can fire a fetch it never returns (htmx's own dispatch does).
    Settle,
}

/// The location every `Runtime` boots at, before anything navigates it. Not `about:blank`:
/// resource mounts and relative URLs in `Page::load` content resolve against it.
pub const BLANK_URL: &str = "http://localhost/";

const BLANK_HTML: &str = "<!DOCTYPE html><html><head></head><body></body></html>";
const MINI_JS: &str = include_str!("mini.js");
const RUST_CALL_PATH: &str = "/__mini_rust/";
/// A page that never settles fails the eval instead of hanging the test suite.
const TIMEOUT: Duration = Duration::from_secs(30);

type Backend = Arc<dyn ops::FetchBackend + Send + Sync>;
type ViewId = u64;

enum Command {
    Open {
        mounts: Vec<(String, PathBuf)>,
        reply: std::sync::mpsc::Sender<ViewId>,
    },
    Eval {
        view: ViewId,
        source: String,
        wait: Wait,
        reply: oneshot::Sender<EvalOutcome>,
    },
    Navigate {
        view: ViewId,
        url: String,
        reply: oneshot::Sender<EvalOutcome>,
    },
    InstallFetchBackend {
        view: ViewId,
        backend: Backend,
        reply: oneshot::Sender<()>,
    },
    RegisterRustFunction {
        view: ViewId,
        name: String,
        callable: Arc<RustCallable>,
        reply: oneshot::Sender<EvalOutcome>,
    },
    ClearSiteData {
        reply: std::sync::mpsc::Sender<()>,
    },
    Close {
        view: ViewId,
        reply: std::sync::mpsc::Sender<()>,
    },
    Shutdown {
        reply: std::sync::mpsc::Sender<()>,
    },
}

/// The engine thread's command channel, started on first use. The thread lives as long as the
/// process.
fn commands() -> &'static mpsc::UnboundedSender<Command> {
    static COMMANDS: OnceLock<mpsc::UnboundedSender<Command>> = OnceLock::new();
    COMMANDS.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("servo".into())
            .spawn(move || run_engine(rx))
            .expect("failed to spawn the engine thread");
        // SAFETY: registers a plain `extern "C"` function with no captured state.
        unsafe { libc::atexit(shut_down) };
        tx
    })
}

/// Servo's threads must stop before the process tears down the statics they use, or exit
/// crashes.
extern "C" fn shut_down() {
    let (reply, rx) = std::sync::mpsc::channel();
    send(Command::Shutdown { reply });
    rx.recv_timeout(Duration::from_secs(5)).ok();
}

fn send(command: Command) {
    // Never fails: the engine thread drops its receiver only by panicking.
    commands().send(command).ok();
}

/// Woken by Servo, from any thread, when it has work for the embedder.
#[derive(Clone)]
struct Waker(Arc<Notify>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }
    fn wake(&self) {
        self.0.notify_one();
    }
}

struct Engine {
    servo: Servo,
    rendering: Rc<dyn RenderingContext>,
    user_content: Rc<UserContentManager>,
    views: RefCell<HashMap<ViewId, Rc<View>>>,
    next_view: Cell<ViewId>,
}

thread_local! {
    static ENGINE: RefCell<Option<Rc<Engine>>> = const { RefCell::new(None) };
}

fn engine() -> Rc<Engine> {
    ENGINE.with(|cell| {
        cell.borrow()
            .clone()
            .expect("only the engine thread reaches Servo, and only until it shuts down")
    })
}

fn run_engine(mut rx: mpsc::UnboundedReceiver<Command>) {
    let notify = Arc::new(Notify::new());
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the engine thread's tokio runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&tokio, async move {
        ENGINE.with(|cell| *cell.borrow_mut() = Some(build_engine(Waker(notify.clone()))));
        let engine = engine();
        let shutdown = loop {
            engine.servo.spin_event_loop();
            tokio::select! {
                command = rx.recv() => match command {
                    Some(Command::Shutdown { reply }) => break Some(reply),
                    Some(command) => {
                        tokio::task::spawn_local(handle(command));
                    }
                    None => break None,
                },
                () = notify.notified() => {}
                // Polled evals and settles make progress on their own timers.
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            tokio::task::yield_now().await;
        };
        // Dropping the last `Servo` handle shuts it down, waiting for its threads.
        engine.views.borrow_mut().clear();
        drop(engine);
        ENGINE.with(|cell| cell.borrow_mut().take());
        if let Some(reply) = shutdown {
            reply.send(()).ok();
        }
    });
}

fn build_engine(waker: Waker) -> Rc<Engine> {
    // Servo's TLS stack needs a provider even though every load is intercepted, so the
    // smallest one does; its lack of post-quantum key exchange never matters here.
    #[allow(deprecated)]
    let _ =
        rustls::crypto::CryptoProvider::install_default(rustls::crypto::ring::default_provider());
    let rendering: Rc<dyn RenderingContext> = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize::new(1280, 800))
            .expect("software rendering context"),
    );
    rendering
        .make_current()
        .expect("make rendering context current");
    let prefs = servo::Preferences {
        network_http_proxy_uri: String::new(),
        network_https_proxy_uri: String::new(),
        // Off by default in Servo; htmx's `intersect` trigger needs it.
        dom_intersection_observer_enabled: true,
        // Off by default in Servo; htmx injects its indicator CSS through it.
        dom_adoptedstylesheet_enabled: true,
        // Every engine ships `:has()`; Servo's Stylo still gates it behind a pref.
        layout_css_has_selector_enabled: true,
        // No test asks for a favicon it did not link, and the extra request pollutes request logs.
        dom_fallback_favicon_enabled: false,
        ..Default::default()
    };
    let servo = ServoBuilder::default()
        .preferences(prefs)
        .event_loop_waker(Box::new(waker))
        .build();
    let user_content = Rc::new(UserContentManager::new(&servo));
    user_content.add_script(Rc::new(UserScript::new(MINI_JS.into(), None)));
    Rc::new(Engine {
        servo,
        rendering,
        user_content,
        views: RefCell::default(),
        next_view: Cell::new(0),
    })
}

fn view(id: ViewId) -> Option<Rc<View>> {
    engine().views.borrow().get(&id).cloned()
}

fn closed() -> EvalError {
    EvalError::Other("the runtime is closed".into())
}

async fn handle(command: Command) {
    match command {
        Command::Open { mounts, reply } => {
            let id = open(mounts).await;
            reply.send(id).ok();
        }
        Command::Eval {
            view: id,
            source,
            wait,
            reply,
        } => {
            let outcome = match view(id) {
                Some(view) => view.eval(source, wait).await,
                None => Err(closed()),
            };
            reply.send(outcome).ok();
        }
        Command::Navigate {
            view: id,
            url,
            reply,
        } => {
            let outcome = match view(id) {
                Some(view) => view.navigate(&url).await,
                None => Err(closed()),
            };
            reply.send(outcome).ok();
        }
        Command::InstallFetchBackend {
            view: id,
            backend,
            reply,
        } => {
            if let Some(view) = view(id) {
                *view.delegate.backend.borrow_mut() = Some(backend);
            }
            reply.send(()).ok();
        }
        Command::RegisterRustFunction {
            view: id,
            name,
            callable,
            reply,
        } => {
            let outcome = match view(id) {
                Some(view) => {
                    view.delegate
                        .rust_functions
                        .borrow_mut()
                        .insert(name.clone(), callable);
                    view.eval(bind_rust_js(&name), Wait::None).await
                }
                None => Err(closed()),
            };
            reply.send(outcome).ok();
        }
        Command::ClearSiteData { reply } => {
            let engine = engine();
            let manager = engine.servo.site_data_manager();
            manager.clear_cookies(None);
            let sites: Vec<String> = manager
                .site_data(StorageType::Local)
                .iter()
                .map(SiteData::name)
                .collect();
            let sites: Vec<&str> = sites.iter().map(String::as_str).collect();
            manager.clear_site_data(&sites, StorageType::Local);
            reply.send(()).ok();
        }
        Command::Shutdown { .. } => unreachable!("the engine loop handles Shutdown itself"),
        Command::Close { view: id, reply } => {
            // Dropping the last `WebView` handle closes it in Servo.
            engine().views.borrow_mut().remove(&id);
            reply.send(()).ok();
        }
    }
}

fn bind_rust_js(name: &str) -> String {
    format!("__mini.bindRust({})", json(name))
}

fn json(s: &str) -> String {
    serde_json::to_string(s).expect("a &str always serializes to JSON")
}

async fn open(mounts: Vec<(String, PathBuf)>) -> ViewId {
    let engine = engine();
    let delegate = Rc::new(Delegate {
        mounts,
        backend: RefCell::default(),
        rust_functions: RefCell::default(),
        blank: Cell::new(true),
        loads_completed: Cell::new(0),
        loads_expected: Cell::new(0),
        navigation_error: RefCell::default(),
        next_request: Cell::new(0),
    });
    let webview = WebViewBuilder::new(&engine.servo, engine.rendering.clone())
        .delegate(delegate.clone())
        .user_content_manager(engine.user_content.clone())
        .build();
    let view = Rc::new(View { webview, delegate });
    let id = engine.next_view.get();
    engine.next_view.set(id + 1);
    engine.views.borrow_mut().insert(id, view.clone());
    // A load issued before the initial about:blank completes is lost.
    let deadline = Instant::now() + TIMEOUT;
    while view.webview.load_status() != LoadStatus::Complete && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    view.delegate.expect_load();
    view.webview
        .load(Url::parse(BLANK_URL).expect("BLANK_URL parses"));
    if let Err(e) = view.settle_loads().await {
        panic!("the blank page did not load: {e:?}");
    }
    id
}

struct View {
    webview: WebView,
    delegate: Rc<Delegate>,
}

/// What `__mini.run`/`__mini.take` answer, as JSON.
enum Answer {
    Done(EvalOutcome),
    Pending(u64),
    Wait,
}

impl View {
    fn loading(&self) -> bool {
        self.webview.load_status() != LoadStatus::Complete
            || self.delegate.loads_completed.get() < self.delegate.loads_expected.get()
    }

    async fn settle_loads(&self) -> Result<(), EvalError> {
        let deadline = Instant::now() + TIMEOUT;
        while self.loading() {
            if Instant::now() > deadline {
                return Err(EvalError::Other("the page did not finish loading".into()));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    }

    /// Runs `script` and answers its completion value. A document a navigation is replacing
    /// has no script to run in, so that waits for the new one.
    async fn js(&self, script: &str) -> Result<JSValue, EvalError> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let (tx, rx) = oneshot::channel();
            self.webview.evaluate_javascript(script, move |result| {
                tx.send(result).ok();
            });
            match rx.await.map_err(|_| closed())? {
                Ok(value) => return Ok(value),
                Err(
                    JavaScriptEvaluationError::WebViewNotReady
                    | JavaScriptEvaluationError::DocumentNotFound,
                ) if Instant::now() < deadline => self.settle_loads().await?,
                Err(e) => return Err(EvalError::Other(format!("evaluation failed: {e:?}"))),
            }
        }
    }

    async fn ask(&self, script: &str) -> Result<Answer, EvalError> {
        let JSValue::String(text) = self.js(script).await? else {
            return Err(EvalError::Other(format!("unexpected answer to {script}")));
        };
        let answer: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| EvalError::Other(e.to_string()))?;
        Ok(
            if let Some(id) = answer.get("pending").and_then(|v| v.as_u64()) {
                Answer::Pending(id)
            } else if answer.get("wait").is_some() {
                Answer::Wait
            } else if answer.get("gone").is_some() {
                // The document holding the promise was replaced, and its value with it.
                Answer::Done(Ok(None))
            } else if let Some(ok) = answer.get("ok") {
                Answer::Done(Ok(ok.as_str().map(String::from)))
            } else if let Some(refusal) = answer.get("refusal") {
                Answer::Done(Err(EvalError::Other(
                    refusal.as_str().unwrap_or_default().to_string(),
                )))
            } else {
                let error = &answer["error"];
                let field = |name: &str| error.get(name).and_then(|v| v.as_str()).map(String::from);
                Answer::Done(Err(EvalError::Js(Box::new(JsError {
                    name: field("name"),
                    message: field("message"),
                    stack: field("stack"),
                    exception_message: field("text").unwrap_or_default(),
                }))))
            },
        )
    }

    async fn eval(&self, source: String, wait: Wait) -> EvalOutcome {
        let script = format!("__mini.run({}, {})", json(&source), wait != Wait::None);
        let deadline = Instant::now() + TIMEOUT;
        let mut answer = self.ask(&script).await?;
        // shortcut: polls the parked promise every millisecond; a callback from page JS would
        // answer sooner, if eval latency ever matters.
        let outcome = loop {
            let id = match answer {
                Answer::Done(outcome) => break outcome,
                Answer::Pending(id) => id,
                Answer::Wait => unreachable!("only `take` answers Wait"),
            };
            loop {
                if Instant::now() > deadline {
                    return Err(EvalError::Other("the eval's promise never settled".into()));
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
                match self.ask(&format!("__mini.take({id})")).await? {
                    Answer::Wait => {}
                    other => {
                        answer = other;
                        break;
                    }
                }
            }
        };
        if wait == Wait::Settle {
            self.settle().await?;
        }
        outcome
    }

    /// Waits until every load has completed and the page has no request in flight and no short
    /// timer pending. The busy check is itself an eval, so it runs after any task the caller's
    /// action queued; a navigation that task started is already expected by then.
    async fn settle(&self) -> Result<(), EvalError> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.settle_loads().await?;
            let busy = self.js("globalThis.__mini ? __mini.busy() : 0").await?;
            if matches!(busy, JSValue::Number(n) if n == 0.0) && !self.loading() {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(EvalError::Other(
                    "requests or timers kept the page busy".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn navigate(&self, url: &str) -> EvalOutcome {
        let base = self.webview.url();
        let url = match base.as_ref() {
            Some(base) => base.join(url),
            None => Url::parse(url),
        }
        .map_err(|e| EvalError::Other(format!("invalid URL {url}: {e}")))?;
        self.settle_loads().await?;
        self.delegate.navigation_error.take();
        self.delegate.expect_load();
        self.webview.load(url);
        self.settle().await?;
        match self.delegate.navigation_error.take() {
            Some(error) => Err(EvalError::Other(error)),
            None => Ok(None),
        }
    }
}

/// Answers every load of its `WebView` -- the blank boot page, Rust calls, resource mounts and
/// the fetch backend, in that order -- and counts document loads, which a settle waits on.
struct Delegate {
    mounts: Vec<(String, PathBuf)>,
    backend: RefCell<Option<Backend>>,
    rust_functions: RefCell<HashMap<String, Arc<RustCallable>>>,
    /// Until the boot load is answered.
    blank: Cell<bool>,
    loads_completed: Cell<u64>,
    loads_expected: Cell<u64>,
    /// Why the last main-frame load failed, for `navigate` to raise.
    navigation_error: RefCell<Option<String>>,
    next_request: Cell<u64>,
}

impl Delegate {
    fn expect_load(&self) {
        self.loads_expected.set(self.loads_completed.get() + 1);
    }
}

impl WebViewDelegate for Delegate {
    fn load_web_resource(&self, webview: WebView, load: WebResourceLoad) {
        let request = load.request();
        let url = request.url.as_url().clone();
        if self.blank.get() && request.is_for_main_frame && url.as_str() == BLANK_URL {
            self.blank.set(false);
            return respond(
                load,
                &url,
                200,
                &[("content-type", "text/html")],
                BLANK_HTML.into(),
            );
        }
        if let Some(name) = url.path().strip_prefix(RUST_CALL_PATH) {
            let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
            let callable = self.rust_functions.borrow().get(name.as_ref()).cloned();
            let args: Vec<serde_json::Value> = request
                .body
                .as_deref()
                .and_then(|body| serde_json::from_slice(body).ok())
                .unwrap_or_default();
            let Some(callable) = callable else {
                return respond(load, &url, 404, &[], Vec::new());
            };
            let result = callable(args).to_string();
            return respond(
                load,
                &url,
                200,
                &[("content-type", "application/json")],
                result.into_bytes(),
            );
        }
        if let Some((status, content_type, body)) = mounted(&self.mounts, &url) {
            let headers: &[(&str, &str)] = match content_type {
                Some(content_type) => &[("content-type", content_type)],
                None => &[],
            };
            return respond(load, &url, status, headers, body);
        }
        let Some(backend) = self.backend.borrow().clone() else {
            // Never the live network: a page without a backend reaches mounts only.
            return self.fail(load, &url, "no fetch backend installed".into());
        };
        let id = self.next_request.get();
        self.next_request.set(id + 1);
        let id = format!("{}-{id}", webview.id());
        let request = FetchRequest {
            id,
            url: url.to_string(),
            method: request.method.to_string(),
            headers: request_headers(&request.headers),
            body: request.body.clone(),
        };
        let delegate = engine()
            .views
            .borrow()
            .values()
            .find(|v| v.webview == webview)
            .map(|v| v.delegate.clone());
        tokio::task::spawn_local(async move {
            let id = request.id.clone();
            let outcome = tokio::select! {
                outcome = backend.fetch(request) => outcome,
                () = load.cancelled() => {
                    if let Err(error) = backend.abort(&id) {
                        eprintln!("[mini] aborting {url}: {error}");
                    }
                    return;
                }
            };
            match (outcome, delegate) {
                (Ok(response), _) => {
                    let headers: Vec<(&str, &str)> = response
                        .headers
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    respond(
                        load,
                        &url,
                        response.status,
                        &headers,
                        response.body.unwrap_or_default(),
                    );
                }
                (Err(error), Some(delegate)) => delegate.fail(load, &url, error),
                (Err(_), None) => load.intercept(WebResourceResponse::new(url)).cancel(),
            }
        });
    }

    /// Page-initiated navigations (form submits, `location` changes, link clicks).
    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        self.expect_load();
        request.allow();
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        // The initial about:blank completes on its own, racing the boot load it precedes.
        if status != LoadStatus::Complete || webview.url().is_none_or(|url| url.scheme() == "about")
        {
            return;
        }
        self.loads_completed.set(self.loads_completed.get() + 1);
        // A new document starts without the Rust functions the old one had bound.
        let names: Vec<String> = self.rust_functions.borrow().keys().cloned().collect();
        if !names.is_empty() {
            let script = names
                .iter()
                .map(|name| bind_rust_js(name))
                .collect::<Vec<_>>()
                .join(";");
            webview.evaluate_javascript(&script, |_| {});
        }
    }

    fn show_console_message(
        &self,
        _webview: WebView,
        level: servo::ConsoleLogLevel,
        message: String,
    ) {
        if matches!(
            level,
            servo::ConsoleLogLevel::Error | servo::ConsoleLogLevel::Warn
        ) {
            eprintln!("[console.{level:?}] {message}");
        }
    }
}

impl Delegate {
    /// A failed document load commits an error document, so a navigation the page started has
    /// an outcome to find; a failed subresource is a network error.
    fn fail(&self, load: WebResourceLoad, url: &Url, error: String) {
        if !load.request().is_for_main_frame {
            return load
                .intercept(WebResourceResponse::new(url.clone()))
                .cancel();
        }
        let html = format!(
            "<pre data-mini-navigation-error>{}</pre>",
            error
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        *self.navigation_error.borrow_mut() = Some(format!("navigation to {url} failed: {error}"));
        respond(
            load,
            url,
            200,
            &[("content-type", "text/html")],
            html.into_bytes(),
        );
    }
}

fn respond(load: WebResourceLoad, url: &Url, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        // An HTTP parser drops the whitespace around a field value; the backend's may not have.
        let v = v.trim_matches([' ', '\t']);
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(*k), HeaderValue::try_from(v)) {
            map.append(k, v);
        }
    }
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let reason = status.canonical_reason().unwrap_or("").as_bytes().to_vec();
    let mut intercepted = load.intercept(
        WebResourceResponse::new(url.clone())
            .headers(map)
            .status_code(status)
            .status_message(reason),
    );
    intercepted.send_body_data(body);
    intercepted.finish();
}

/// Servo's request headers, repeated names joined as one value.
fn request_headers(headers: &HeaderMap) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, v) in headers {
        let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
        map.entry(k.to_string())
            .and_modify(|existing| {
                existing.push_str(", ");
                existing.push_str(&v);
            })
            .or_insert(v);
    }
    map
}

/// The file a resource mount serves for `url`: `(status, content type, body)`, or `None` when
/// no mount covers it. A mount covers whole path segments, and the most specific one wins.
fn mounted(
    mounts: &[(String, PathBuf)],
    url: &Url,
) -> Option<(u16, Option<&'static str>, Vec<u8>)> {
    let target = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let (prefix, dir) = mounts
        .iter()
        .filter(|(prefix, _)| {
            target.starts_with(prefix.as_str())
                && (prefix.ends_with('/')
                    || matches!(target.as_bytes().get(prefix.len()), None | Some(b'/')))
        })
        .max_by_key(|(prefix, _)| prefix.len())?;
    let not_found = Some((404, None, Vec::new()));
    let Ok(rel) = percent_encoding::percent_decode_str(&target[prefix.len()..]).decode_utf8()
    else {
        return not_found;
    };
    // Decoding can reveal `..` that URL normalization could not see (`%2e%2e%2f`).
    if rel.split('/').any(|segment| segment == "..") {
        return not_found;
    }
    let path = dir.join(rel.trim_start_matches('/'));
    match std::fs::read(&path) {
        Ok(body) => Some((200, Some(content_type_for(&path)), body)),
        Err(_) => not_found,
    }
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("html") => "text/html",
        _ => "application/octet-stream",
    }
}

/// A cheap, clonable handle onto a [`Runtime`]'s page, usable after the `Runtime` itself is
/// dropped or closed: `browser::Element` keeps one. Its evals then fail instead of panicking.
#[derive(Clone)]
pub struct Handle {
    view: ViewId,
}

impl Handle {
    /// Same contract as [`Runtime::send_eval`].
    pub fn send_eval(&self, source: String, wait: Wait) -> oneshot::Receiver<EvalOutcome> {
        let (reply, rx) = oneshot::channel();
        send(Command::Eval {
            view: self.view,
            source,
            wait,
            reply,
        });
        rx
    }

    /// Loads `url`, resolved against the current document, and waits for the page to settle.
    pub fn send_navigate(&self, url: &str) -> oneshot::Receiver<EvalOutcome> {
        let (reply, rx) = oneshot::channel();
        send(Command::Navigate {
            view: self.view,
            url: url.to_string(),
            reply,
        });
        rx
    }
}

/// One page: a `WebView` on the engine thread, booted at [`BLANK_URL`].
pub struct Runtime {
    view: ViewId,
    // A Mutex, not an AtomicBool: `close()` holds it until the page is gone, so a concurrent
    // second `close()` blocks too instead of returning early.
    open: Mutex<bool>,
}

impl Runtime {
    /// `resource_mounts_json` is an already-encoded `{url_prefix: directory}` object.
    pub fn new(resource_mounts_json: &str) -> Self {
        let mounts: HashMap<String, PathBuf> =
            serde_json::from_str(resource_mounts_json).expect("mounts are a JSON object");
        let (reply, rx) = std::sync::mpsc::channel();
        send(Command::Open {
            mounts: mounts.into_iter().collect(),
            reply,
        });
        let view = rx.recv().expect("the engine thread died opening a page");
        Self {
            view,
            open: Mutex::new(true),
        }
    }

    /// Queues a script and hands back the channel its result will arrive on, so the caller
    /// decides whether to block on it or await it.
    pub fn send_eval(&self, source: String, wait: Wait) -> oneshot::Receiver<EvalOutcome> {
        self.handle().send_eval(source, wait)
    }

    pub fn handle(&self) -> Handle {
        Handle { view: self.view }
    }

    /// Binds the global `name` to `callable`, in this document and every one that replaces it.
    pub fn send_register_rust_function(
        &self,
        name: String,
        callable: Arc<RustCallable>,
    ) -> oneshot::Receiver<EvalOutcome> {
        let (reply, rx) = oneshot::channel();
        send(Command::RegisterRustFunction {
            view: self.view,
            name,
            callable,
            reply,
        });
        rx
    }

    /// Sends every later request of this page to `backend`.
    pub fn send_install_fetch_backend(&self, backend: Backend) -> oneshot::Receiver<()> {
        let (reply, rx) = oneshot::channel();
        send(Command::InstallFetchBackend {
            view: self.view,
            backend,
            reply,
        });
        rx
    }

    /// Empties the cookie jar and `localStorage`; `sessionStorage` already belongs to the WebView.
    // shortcut: Servo keeps this storage for every WebView, so this clears the other pages' too;
    // upgrade when Servo partitions storage per WebView.
    pub fn clear_site_data(&self) {
        let (reply, rx) = std::sync::mpsc::channel();
        send(Command::ClearSiteData { reply });
        rx.recv().ok();
    }

    /// Cannot return before the page is gone.
    pub fn close(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::replace(&mut *open, false) {
            return;
        }
        let (reply, rx) = std::sync::mpsc::channel();
        send(Command::Close {
            view: self.view,
            reply,
        });
        rx.recv().ok();
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::{Runtime, Wait};

    #[test]
    fn constructs_and_closes_concurrently() {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..3 {
                        Runtime::new("{}").close();
                    }
                    // The last one closes via Drop instead.
                    Runtime::new("{}");
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    // htmx's own 60s per-request timeout is cleared the instant the response arrives; a
    // cleared timer must not keep a settle waiting.
    #[test]
    fn clearing_a_long_timeout_does_not_pin_settle() {
        let rt = Runtime::new("{}");
        rt.send_eval(
            "const id = setTimeout(() => {}, 60000); clearTimeout(id); void 0;".into(),
            Wait::None,
        )
        .blocking_recv()
        .expect("channel must not drop")
        .expect("script must not error");

        let started = std::time::Instant::now();
        rt.send_eval("Promise.resolve(1)".into(), Wait::Settle)
            .blocking_recv()
            .expect("channel must not drop")
            .expect("settled eval must not error");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn promise_wait_ignores_an_unowned_long_timer() {
        let rt = Runtime::new("{}");
        rt.send_eval("setTimeout(() => {}, 60000); void 0;".into(), Wait::None)
            .blocking_recv()
            .expect("channel must not drop")
            .expect("script must not error");

        let started = std::time::Instant::now();
        rt.send_eval("Promise.resolve(1)".into(), Wait::Promise)
            .blocking_recv()
            .expect("channel must not drop")
            .expect("eval must not error");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
