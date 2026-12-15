//! The page engine: one process-wide Servo on a thread of its own, one `WebView` per page.
//! Servo is `!Send` and only advances while that thread spins it, so a [`Handle`] sends
//! commands there and receives the answers on channels.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use keyboard_types::CompositionState;
use keyboard_types::webdriver::{Event as KeysEvent, send_keys};
use pyo3::Python;
use servo::{
    DataThreads, ErrorStatus, EventLoopWaker, ImeEvent, InputEvent, InputEventId, InputEventResult,
    JSValue, JavaScriptEvaluationError, KeyboardEvent, LoadStatus, MINI_CLOCK, MINI_HOOKS,
    MiniClock, MiniHooks, MiniScriptCommand, MouseButton, MouseButtonAction, MouseButtonEvent,
    MouseMoveEvent, NavigationRequest, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, Thrown, UrlRequest, UserContentManager, UserScript,
    WebDriverCommandMsg, WebDriverScriptCommand, WebResourceLoad, WebResourceResponse, WebView,
    WebViewBuilder, WebViewDelegate, WebViewId, WebViewPoint,
};
use servo_base::generic_channel::{self, GenericSender};
use servo_base::id::BrowsingContextId;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use url::Url;

use crate::headed::{self, PageWindow};
use crate::ops::{self, FetchRequest};

/// What a script produced, as JSON text, or nothing at all for `undefined`/`null`.
pub type EvalOutcome = Result<Option<String>, EvalError>;

/// A synchronous Rust function page JS can call by name, see `browser::Page::register_rust_function`.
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
    /// Also wait until no load, request or short timer is pending, for a script that starts work
    /// it does not return. Only the Rust API's `eval` takes it: the actions settle on their own.
    Settle,
}

/// The location every page boots at, before anything navigates it. Not `about:blank`: the
/// relative URL `new_page()` takes resolves against it.
pub const BLANK_URL: &str = "http://localhost/";

pub fn blank_url() -> Url {
    Url::parse(BLANK_URL).expect("BLANK_URL parses")
}

const BLANK_HTML: &str = "<!DOCTYPE html><html><head></head><body></body></html>";
const MINI_JS: &str = include_str!("mini.js");
/// A page that never settles fails the eval instead of hanging the test suite.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long a settle holds the page's clock, with work left, before it logs why.
const HOLD_NOTICE: Duration = Duration::from_secs(1);
/// How long a wait goes without a wake before it asks again anyway: a wake lost on some path
/// costs this, not `TIMEOUT`. An ask is well under a millisecond, so a page busy for long is
/// asked a few dozen times a second, while a lost wake still shows up in a timing test.
const RECHECK: Duration = Duration::from_millis(50);
/// Fails a wait its recheck ended, not a wake, so mini's own suites catch a path that forgets
/// to wake; elsewhere such a wait only logs at `debug`.
static STRICT_WAKES: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("MINI_STRICT_WAKES").is_some_and(|v| v == "1"));

pub type Backend = Arc<dyn ops::FetchBackend + Send + Sync>;
type ViewId = u64;
type ContextId = u64;

enum Command {
    Open {
        mounts: HashMap<String, PathBuf>,
        backend: Option<Backend>,
        url: Option<Url>,
        context: Option<ContextId>,
        virtual_clock: bool,
        reply: oneshot::Sender<Result<Handle, EvalError>>,
    },
    NewContext {
        first: Option<ViewId>,
        reply: oneshot::Sender<Result<Context, EvalError>>,
    },
    CloseContext {
        context: ContextId,
        reply: std::sync::mpsc::Sender<()>,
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
        replace: bool,
        reply: oneshot::Sender<EvalOutcome>,
    },
    Url {
        view: ViewId,
        reply: oneshot::Sender<Result<String, EvalError>>,
    },
    Find {
        view: ViewId,
        root: Option<String>,
        selector: String,
        text: Option<String>,
        reply: oneshot::Sender<Result<Vec<String>, EvalError>>,
    },
    Property {
        view: ViewId,
        element: String,
        name: &'static str,
        reply: oneshot::Sender<Result<JSValue, EvalError>>,
    },
    Attribute {
        view: ViewId,
        element: String,
        name: String,
        reply: oneshot::Sender<Result<Option<String>, EvalError>>,
    },
    Act {
        view: ViewId,
        element: String,
        action: Action,
        reply: oneshot::Sender<Result<Vec<String>, EvalError>>,
    },
    RegisterRustFunction {
        view: ViewId,
        name: String,
        callable: Arc<RustCallable>,
        reply: oneshot::Sender<EvalOutcome>,
    },
    /// A script command Servo drops unanswered.
    #[cfg(test)]
    DropScript {
        view: ViewId,
        reply: oneshot::Sender<EvalOutcome>,
    },
    Pause {
        duration: Duration,
        reply: oneshot::Sender<()>,
    },
    Close {
        view: ViewId,
        reply: std::sync::mpsc::Sender<()>,
    },
    Shutdown {
        reply: std::sync::mpsc::Sender<()>,
    },
}

/// What a page method does to an element.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    /// Move the mouse to the element's center, then press and release the primary button.
    Click,
    /// Type the text over the element's own, in one go as an IME commit does, then take the
    /// focus away, which commits the change; empty text presses Delete instead. A date, a
    /// color and the like take no typing, so get the value set at once.
    Fill(String),
    /// Focus the element, then press and release a key for each character of the text. An
    /// `<input>` not focused yet gets the text at its start.
    Type(String),
    /// Select the options of a `<select>` whose value or label is among these, replacing the
    /// selection, and dispatch `input` and `change`.
    SelectOptions(Vec<String>),
    /// Dispatch the event a script creates from the type and the init, which is JSON.
    Trigger { event: String, init: String },
    /// Submit a `<form>` as its `requestSubmit()` does.
    RequestSubmit,
}

const DELETE_KEY: &str = "\u{E017}";

/// The key presses typing `text`, as WebDriver's Element Send Keys produces them: its
/// private-use characters name keys, such as U+E017 for Delete.
fn keys(text: &str) -> Vec<InputEvent> {
    send_keys(text)
        .into_iter()
        .filter_map(|event| match event {
            KeysEvent::Keyboard(event) => Some(InputEvent::Keyboard(KeyboardEvent::new(event))),
            KeysEvent::Composition(event) => match event.state {
                CompositionState::Start => None,
                CompositionState::Update => {
                    Some(InputEvent::Ime(ImeEvent::Update(event.data, None)))
                }
                CompositionState::End => Some(InputEvent::Ime(ImeEvent::Commit(event.data))),
            },
        })
        .collect()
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
    /// The data threads of each open context, which the views opened in it share.
    contexts: RefCell<HashMap<ContextId, Arc<DataThreads>>>,
    next_context: Cell<ContextId>,
    /// The pages a closed context took along, until their `Page` closes them: they fail
    /// saying that the context is closed.
    closed_with_context: RefCell<HashSet<ViewId>>,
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
    #[cfg(target_os = "linux")]
    if let Err(message) = require_library(&[c"libEGL.so.1", c"libEGL.so"], "libegl1 libegl-mesa0") {
        // Leaving drops the command channel, so every call fails with this message.
        START_ERROR.set(message).ok();
        return;
    }
    local.block_on(&tokio, async move {
        ENGINE.with(|cell| *cell.borrow_mut() = Some(build_engine(Waker(notify.clone()))));
        // Mesa closes its EGL display in an exit handler it registers when the rendering context
        // is created. Exit handlers run in reverse order of registration, so the one registered
        // before the engine started would run after Mesa's, and Servo would free its surfaces on
        // a closed display and abort. Registering again here makes ours run first.
        // SAFETY: registers a plain `extern "C"` function with no captured state.
        unsafe { libc::atexit(shut_down) };
        let engine = engine();
        let mut tasks = tokio::task::JoinSet::new();
        let shutdown = loop {
            engine.servo.spin_event_loop();
            tokio::select! {
                command = rx.recv() => match command {
                    Some(Command::Shutdown { reply }) => break Some(reply),
                    Some(command) => {
                        tasks.spawn_local(handle(command));
                    }
                    None => break None,
                },
                Some(_) = tasks.join_next() => {}
                () = notify.notified() => {}
                // Delivers what Servo queued without calling the waker, if anything does: an
                // eval's answer only arrives while this loop spins, so no wait would end.
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            tokio::task::yield_now().await;
        };
        // A command still in flight, such as a prebooted page opening, holds the engine or a
        // page, and with them `Servo`: replying before it is gone lets the process exit while
        // Servo's threads still run.
        tasks.shutdown().await;
        // Dropping the last `Servo` handle shuts it down, waiting for its threads.
        engine.views.borrow_mut().clear();
        page_hooks().clear();
        engine.contexts.borrow_mut().clear();
        drop(engine);
        ENGINE.with(|cell| cell.borrow_mut().take());
        if let Some(reply) = shutdown {
            reply.send(()).ok();
        }
    });
}

/// Why the engine thread could not start, which every call answers instead of "closed".
static START_ERROR: OnceLock<String> = OnceLock::new();

/// Fails naming the packages to install when the dynamic loader finds none of `names`, the
/// ones Servo's rendering tries in turn, as it would otherwise panic deep inside surfman.
#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn require_library(names: &[&std::ffi::CStr], packages: &str) -> Result<(), String> {
    // SAFETY: each name is a valid C string; the handle stays open, as the engine loads the
    // same library next.
    if names
        .iter()
        .all(|name| unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY) }.is_null())
    {
        return Err(format!(
            "{} not found: install it (Debian/Ubuntu: apt-get install {packages})",
            names[0].to_string_lossy()
        ));
    }
    Ok(())
}

fn build_engine(waker: Waker) -> Rc<Engine> {
    // Servo's TLS stack needs a provider even though every load is intercepted, so the
    // smallest one does; its lack of post-quantum key exchange never matters here.
    #[allow(deprecated)]
    let _ =
        rustls::crypto::CryptoProvider::install_default(rustls::crypto::ring::default_provider());
    let rendering: Rc<dyn RenderingContext> = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize::new(1280, 800)).unwrap_or_else(|error| {
            let hint = if cfg!(target_os = "linux") {
                ": it may lack an EGL driver (Debian/Ubuntu: apt-get install libegl-mesa0)"
            } else {
                ""
            };
            let message = format!("no software rendering context, {error:?}{hint}");
            // The panic drops the command channel, so every call fails with this message.
            START_ERROR.set(message.clone()).ok();
            panic!("{message}")
        }),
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
        // Off by default in Servo.
        dom_async_clipboard_enabled: true,
        // `ServoTestUtils.panic()`, for the tests that crash a page on purpose.
        dom_servo_helpers_enabled: cfg!(test),
        ..Default::default()
    };
    // Hard fail exits the whole process when any page crashes; mini fails that page instead.
    let opts = servo::Opts {
        hard_fail: false,
        ..Default::default()
    };
    let servo = ServoBuilder::default()
        .preferences(prefs)
        .opts(opts)
        .event_loop_waker(Box::new(waker))
        .build();
    forward_panics_to_servo(&servo);
    log_to_stderr_if_asked();
    install_hooks();
    let user_content = Rc::new(UserContentManager::new(&servo));
    user_content.add_script(Rc::new(UserScript::new(MINI_JS.into(), None)));
    Rc::new(Engine {
        servo,
        rendering,
        user_content,
        views: RefCell::default(),
        next_view: Cell::new(0),
        contexts: RefCell::default(),
        next_context: Cell::new(0),
        closed_with_context: RefCell::default(),
    })
}

/// Installs a panic hook that logs each panic as an error to Servo alone, not to the global
/// logger: Servo learns that a script thread panicked only from an error logged while it
/// unwinds, and the process may have a logger of its own.
fn forward_panics_to_servo(servo: &Servo) {
    let constellation = servo.constellation_logger();
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        // A panic Servo, or a Rust function's call, catches and recovers from is no crash.
        if !servo::should_panic_hook_suppress_termination() && !CALLING.get() {
            let reason = info.payload_as_str().unwrap_or("Box<dyn Any>");
            log::Log::log(
                &constellation,
                &log::Record::builder()
                    .level(log::Level::Error)
                    .args(format_args!("{reason}"))
                    .build(),
            );
        }
    }));
}

/// Logs to stderr only when `MINI_LOG` asks, in `RUST_LOG`'s syntax: Servo's own logs would
/// clutter the stderr of the tests run on mini. A logger the process already has stays.
fn log_to_stderr_if_asked() {
    if std::env::var_os("MINI_LOG").is_some() {
        let _ = env_logger::Builder::from_env(env_logger::Env::new().filter("MINI_LOG")).try_init();
    }
}

fn view(id: ViewId) -> Result<Rc<View>, EvalError> {
    let engine = engine();
    (engine.views.borrow().get(&id).cloned()).ok_or_else(|| {
        if engine.closed_with_context.borrow().contains(&id) {
            EvalError::Other(CONTEXT_CLOSED.into())
        } else {
            closed()
        }
    })
}

pub(crate) fn closed() -> EvalError {
    EvalError::Other(
        START_ERROR
            .get()
            .map_or("the runtime is closed", String::as_str)
            .into(),
    )
}

/// What a closed context answers, and so does each page it took along.
pub const CONTEXT_CLOSED: &str = "the context is closed";

fn js_error(name: &str, message: String) -> EvalError {
    EvalError::Js(Box::new(JsError {
        name: Some(name.into()),
        exception_message: format!("{name}: {message}"),
        message: Some(message),
        stack: None,
    }))
}

pub(crate) fn not_found_message(element: &str) -> String {
    format!("Element not found (handle {element})")
}

/// What a method of an element no longer in the page's document fails with.
fn not_found(element: &str) -> EvalError {
    js_error("Error", not_found_message(element))
}

/// What a script command's refusal means to who called a method of `element`, or of the page.
fn refusal(error: ErrorStatus, element: Option<&str>) -> EvalError {
    match (error, element) {
        (ErrorStatus::NoSuchElement | ErrorStatus::StaleElementReference, Some(element)) => {
            not_found(element)
        }
        // Only `RequestSubmit` refuses its element as an argument.
        (ErrorStatus::InvalidArgument, Some(element)) => js_error(
            "Error",
            format!("requestSubmit() only works on <form> elements (handle {element})"),
        ),
        (error, _) => EvalError::Other(format!("the page refused: {}", error.error_code())),
    }
}

/// What `querySelectorAll` throws for a selector that does not parse, with `message` as its own.
pub(crate) fn syntax_error(message: String) -> EvalError {
    js_error("SyntaxError", message)
}

/// Every script sent to a page, for the test that only the general eval sends any of its own.
/// Other tests of the process would add theirs: it holds with a process per test, as in nextest.
#[cfg(test)]
pub(crate) static SCRIPTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Gives headless pages the timing of a headed one, which tests cannot open. Never set back: it
/// holds with a process per test, as in nextest.
#[cfg(test)]
pub(crate) static HEADED_TIMING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Sends a page a script, recording it in [`SCRIPTS`]; only
/// [`View::call_with_loads_pending`] sends one otherwise, and records it too.
fn evaluate_javascript(
    webview: &WebView,
    script: &str,
    callback: impl FnOnce(Result<JSValue, JavaScriptEvaluationError>) + 'static,
) {
    #[cfg(test)]
    SCRIPTS.lock().expect("poisoned").push(script.into());
    webview.evaluate_javascript(script, callback);
}

async fn handle(command: Command) {
    match command {
        Command::Open {
            mounts,
            backend,
            url,
            context,
            virtual_clock,
            reply,
        } => {
            let opened = open_view(mounts, backend, url, context, virtual_clock).await;
            // Nobody is left to close a page whose opener gave up waiting.
            if let Err(Ok(handle)) = reply.send(opened) {
                remove_view(handle.view);
            }
        }
        Command::NewContext { first, reply } => {
            let engine = engine();
            let id = engine.next_context.get();
            let created = match first {
                Some(first) => view(first).map(|view| {
                    view.context.set(Some(id));
                    view.data_threads.clone()
                }),
                None => Ok(engine.servo.new_data_threads()),
            };
            let created = created.map(|data_threads| {
                engine.next_context.set(id + 1);
                engine.contexts.borrow_mut().insert(id, data_threads);
                Context { id }
            });
            // Nobody is left to close a context whose opener gave up waiting.
            if reply.send(created).is_err() {
                remove_context(id);
            }
        }
        Command::CloseContext { context, reply } => {
            remove_context(context);
            reply.send(()).ok();
        }
        Command::Eval {
            view: id,
            source,
            wait,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.eval(source, wait)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Navigate {
            view: id,
            url,
            replace,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.navigate(&url, replace)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Url { view: id, reply } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.url()).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Find {
            view: id,
            root,
            selector,
            text,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.find(root, selector, text)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Property {
            view: id,
            element,
            name,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.property(element, name)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Attribute {
            view: id,
            element,
            name,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.attribute(element, name)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::Act {
            view: id,
            element,
            action,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                view.unless_gone(view.act(element, action)).await
            }
            .await;
            reply.send(outcome).ok();
        }
        Command::RegisterRustFunction {
            view: id,
            name,
            callable,
            reply,
        } => {
            let outcome = async {
                let view = view(id)?;
                (view.delegate.hooks.functions.lock())
                    .expect("no panic while the functions are touched")
                    .insert(name.clone(), callable);
                view.unless_gone(view.eval(bind_rust_js(&name), Wait::None))
                    .await
            }
            .await;
            reply.send(outcome).ok();
        }
        #[cfg(test)]
        Command::DropScript { view: id, reply } => {
            let outcome = async { view(id)?.script_command::<()>(drop).await.map(|_| None) }.await;
            reply.send(outcome).ok();
        }
        Command::Pause { duration, reply } => {
            tokio::time::sleep(duration).await;
            reply.send(()).ok();
        }
        Command::Shutdown { .. } => unreachable!("the engine loop handles Shutdown itself"),
        Command::Close { view: id, reply } => {
            remove_view(id);
            engine().closed_with_context.borrow_mut().remove(&id);
            reply.send(()).ok();
        }
    }
}

/// Closes a page and aborts its fetches still in flight. Dropping the last `WebView` handle
/// closes it in Servo.
fn remove_view(id: ViewId) {
    if let Some(view) = engine().views.borrow_mut().remove(&id) {
        page_hooks().remove(&view.webview.id());
        view.delegate.closed.send_replace(true);
    }
}

/// Closes a context and the pages open in it. Their data threads exit once Servo lets go of
/// them, after the last script thread of those pages has ended.
fn remove_context(id: ContextId) {
    let engine = engine();
    // shortcut: with no page left, the data threads exit here, holding the engine thread for
    // milliseconds, hand them to another thread when closing contexts shows up in a profile.
    engine.contexts.borrow_mut().remove(&id);
    let views = engine.views.borrow();
    let open: Vec<ViewId> = (views.iter())
        .filter(|(_, view)| view.context.get() == Some(id))
        .map(|(id, _)| *id)
        .collect();
    drop(views);
    engine.closed_with_context.borrow_mut().extend(&open);
    open.into_iter().for_each(remove_view);
}

fn bind_rust_js(name: &str) -> String {
    format!("__mini.bindRust({})", json(name))
}

fn json(s: &str) -> String {
    serde_json::to_string(s).expect("a &str always serializes to JSON")
}

/// Opens a `WebView` whose first document is `url`, or the blank page when there is none, in
/// `context` or else with cookies, storage and HTTP cache of its own. A failed first load closes
/// it again.
async fn open_view(
    mounts: HashMap<String, PathBuf>,
    backend: Option<Backend>,
    url: Option<Url>,
    context: Option<ContextId>,
    virtual_clock: bool,
) -> Result<Handle, EvalError> {
    let engine = engine();
    let window = match headed::request_window() {
        Some(opening) => Some(
            tokio::time::timeout(TIMEOUT, opening)
                .await
                .map_err(|_| EvalError::Other("no thread opened the page's window".into()))?
                .map_err(|_| closed())?
                .into_window()
                .map_err(|e| EvalError::Other(format!("the page's window did not open: {e}")))?,
        ),
        None => None,
    };
    let rendering = window.as_ref().map_or_else(
        || engine.rendering.clone(),
        |window| window.rendering.clone(),
    );
    // Nothing awaits from here until the view is among the open ones, or closing the context
    // in between would leave it open.
    let data_threads = match context {
        Some(id) => (engine.contexts.borrow().get(&id).cloned())
            .ok_or_else(|| EvalError::Other(CONTEXT_CLOSED.into()))?,
        None => engine.servo.new_data_threads(),
    };
    let delegate = Rc::new_cyclic(|me| Delegate {
        me: me.clone(),
        window_rendering: window.as_ref().map(|window| window.rendering.clone()),
        mounts,
        backend,
        boot_load_pending: Cell::new(url.is_none()),
        loads_completed: Cell::new(0),
        backend_loads: Cell::new(0),
        // The first load, which the builder starts.
        loads_expected: Cell::new(1),
        navigation_error: RefCell::default(),
        next_request: Cell::new(0),
        inputs_handled: RefCell::default(),
        hooks: Arc::default(),
        closed: watch::Sender::new(false),
        crashed: watch::Sender::new(None),
    });
    let mut builder = WebViewBuilder::new(&engine.servo, rendering)
        .delegate(delegate.clone())
        .clipboard_delegate(Rc::new(Clipboard::default()))
        .user_content_manager(engine.user_content.clone())
        .data_threads(data_threads.clone())
        // Opening straight at the first URL keeps about:blank out of history.
        .url(url.unwrap_or_else(blank_url));
    if let Some(window) = &window {
        builder = builder.hidpi_scale_factor(euclid::Scale::new(window.scale));
    }
    let webview = builder.build();
    // Before the engine thread answers the first load, so its document finds the hooks.
    page_hooks().insert(webview.id(), delegate.hooks.clone());
    if window.is_some() {
        webview.show();
    }
    let id = engine.next_view.get();
    engine.next_view.set(id + 1);
    let view = Rc::new(View {
        id,
        webview,
        delegate,
        window,
        context: Cell::new(context),
        data_threads,
        virtual_clock,
    });
    engine.views.borrow_mut().insert(id, view.clone());
    if let Err(e) = view.unless_gone(view.finish_navigation()).await {
        remove_view(id);
        return Err(e);
    }
    Ok(Handle { view: id })
}

struct View {
    id: ViewId,
    webview: WebView,
    delegate: Rc<Delegate>,
    /// Kept by the view, not its delegate, which Servo may hold on to after the page closes.
    window: Option<PageWindow>,
    /// The context that closes this view with it; a view with data threads of its own has none.
    context: Cell<Option<ContextId>>,
    data_threads: Arc<DataThreads>,
    /// Whether a settle left with only short timers pending advances the page's clock to them.
    virtual_clock: bool,
}

/// What `__mini.run`/`__mini.take` answer, as JSON.
enum Answer {
    Done(EvalOutcome),
    Pending(u64),
    Wait,
}

impl View {
    /// Asks `ready` again each time the page makes progress, and at least every `RECHECK`,
    /// until it answers, failing with `what` after `TIMEOUT`.
    async fn wait_until<T>(
        &self,
        what: &str,
        mut ready: impl AsyncFnMut() -> Result<Option<T>, EvalError>,
    ) -> Result<T, EvalError> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        let mut progressed = self.delegate.hooks.progress.subscribe();
        let mut rechecked = false;
        loop {
            // A wake sent after the recheck, as late as while `ready` gives the answer, counts.
            rechecked &= !progressed.has_changed().unwrap_or(true);
            // Before asking, so progress made while `ready` awaits is not missed.
            progressed.mark_unchanged();
            if let Some(value) = ready().await? {
                if rechecked && !progressed.has_changed().unwrap_or(true) {
                    let unwoken =
                        format!("[mini] no wake ended this wait, its recheck did: {what}");
                    if *STRICT_WAKES {
                        return Err(EvalError::Other(unwoken));
                    }
                    log::debug!("{unwoken}");
                }
                return Ok(value);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(EvalError::Other(what.into()));
            }
            let recheck = (now + RECHECK).min(deadline);
            // The delegate keeps the sender while `self` lives; were it gone, `changed` would
            // answer at once, and the loop would spin.
            match tokio::time::timeout_at(recheck, progressed.changed()).await {
                Ok(Ok(())) => rechecked = false,
                Ok(Err(_)) => tokio::time::sleep_until(recheck).await,
                Err(_) => rechecked = true,
            }
        }
    }

    /// Runs `work` unless the page crashes or closes first, which fails everything at once.
    async fn unless_gone<T>(
        &self,
        work: impl Future<Output = Result<T, EvalError>>,
    ) -> Result<T, EvalError> {
        let mut crashed = self.delegate.crashed.subscribe();
        let mut gone = self.delegate.closed.subscribe();
        tokio::select! {
            biased;
            // The senders live in the delegate, which outlives this view.
            _ = crashed.wait_for(Option::is_some) => {
                let reason = self.delegate.crashed.borrow().clone().unwrap_or_default();
                Err(EvalError::Other(format!("the page crashed: {reason}")))
            }
            // This command holds the page's `WebView`, which keeps it open in Servo, so a wait
            // on it would otherwise run to its timeout.
            _ = gone.wait_for(|gone| *gone) => Err(view(self.id).err().unwrap_or_else(closed)),
            outcome = work => outcome,
        }
    }

    fn loading(&self) -> bool {
        self.webview.load_status() != LoadStatus::Complete
            || self.delegate.loads_completed.get() < self.delegate.loads_expected.get()
            // The script thread reports a load complete before the constellation has made the
            // first document active, and an eval sent in between fails.
            || self.webview.url().is_none()
    }

    async fn settle_loads(&self) -> Result<(), EvalError> {
        self.wait_until("the page did not finish loading", async || {
            Ok((!self.loading()).then_some(()))
        })
        .await
    }

    /// Runs `script` and answers its completion value. A document a navigation is replacing
    /// has no script to run in, so that waits for the new one.
    async fn evaluate(&self, script: &str) -> Result<JSValue, EvalError> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let (tx, rx) = oneshot::channel();
            evaluate_javascript(&self.webview, script, move |result| {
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

    /// Runs a `__mini.run`/`__mini.take` call and reads the [`Answer`] it returns.
    async fn evaluate_answer(&self, script: &str) -> Result<Answer, EvalError> {
        // A new document takes evals before its `<head>` is parsed, which is when Servo runs
        // the user script that defines `__mini`.
        let guarded = format!("globalThis.__mini ? {script} : null");
        let text = self
            .wait_until(
                "the document never ran mini's user script",
                async || match self.evaluate(&guarded).await? {
                    JSValue::String(text) => Ok(Some(text)),
                    JSValue::Null => Ok(None),
                    _ => Err(EvalError::Other(format!("unexpected answer to {script}"))),
                },
            )
            .await?;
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
        let mut pending = None;
        let outcome = self
            .wait_until("the eval's promise never settled", async || {
                let call = match pending {
                    None => script.clone(),
                    Some(id) => format!("__mini.take({id})"),
                };
                Ok(match self.evaluate_answer(&call).await? {
                    Answer::Done(outcome) => Some(outcome),
                    Answer::Pending(id) => {
                        pending = Some(id);
                        None
                    }
                    Answer::Wait => {
                        assert!(pending.is_some(), "only `take` answers Wait");
                        None
                    }
                })
            })
            .await?;
        if wait == Wait::Settle {
            self.settle().await?;
        }
        outcome
    }

    /// Waits until every load has completed and the page has no request in flight and no short
    /// timer pending. `busy` answers 0 only after the tasks the caller's action queued have run,
    /// so a navigation one of them started is already expected by then.
    async fn settle(&self) -> Result<(), EvalError> {
        let mut fresh = true;
        // Waiting timers out in real time fails after `TIMEOUT`, so a page needing more virtual
        // time than that is as stuck, and from there on its timers are waited out again.
        let budget = if self.virtual_clock && !self.browser_timing() {
            TIMEOUT.as_millis()
        } else {
            0
        };
        // When the clock first stood still with work left, and whether that has been logged.
        let mut held_since = None;
        let mut logged = false;
        self.wait_until("requests or timers kept the page busy", async || {
            self.settle_loads().await?;
            // A subresource the page added after its load may still be on its way, or answered
            // but not yet handled by the page, as an image whose `onerror` has yet to run. The
            // page's own load blockers are read in the task that decides, so none slips between.
            let by_backend = budget > 0 && self.delegate.backend_loads.get() > 0;
            let advance = if by_backend { 0 } else { budget };
            let (blocked, busy) = self
                .call_with_loads_pending(&format!(
                    "(blocked) => globalThis.__mini \
                     ? __mini.busy({fresh}, blocked ? 0 : {advance}) : 0"
                ))
                .await?;
            fresh = false;
            if (by_backend || advance > 0 && blocked) && busy > 0.0 {
                let since = *held_since.get_or_insert_with(Instant::now);
                if !logged && since.elapsed() > HOLD_NOTICE {
                    logged = true;
                    let reason = if by_backend {
                        "the fetch backend has a request to answer"
                    } else {
                        "the document has loads pending"
                    };
                    log::debug!(
                        "[mini] a settle has held the page's clock for over {HOLD_NOTICE:?}, so its \
                         timers wait in real time: {reason}"
                    );
                }
            } else {
                held_since = None;
            }
            Ok((busy == 0.0 && !self.loading()).then_some(()))
        })
        .await
    }

    async fn navigate(&self, url: &str, replace: bool) -> EvalOutcome {
        let base = self.webview.url();
        let url = match base.as_ref() {
            Some(base) => base.join(url),
            None => Url::parse(url),
        }
        .map_err(|e| EvalError::Other(format!("invalid URL {url}: {e}")))?;
        self.settle_loads().await?;
        self.delegate.navigation_error.take();
        self.delegate.expect_load();
        let request = UrlRequest::new(url);
        self.webview
            .load_request(if replace { request.replace() } else { request });
        self.finish_navigation().await?;
        Ok(None)
    }

    /// Waits for the answer to the script command `send` sends with the reply channel it is
    /// given. A document a navigation is replacing has none to give, so that waits for the
    /// new one; a page with no load pending fails with why it gave none.
    async fn script_command<T>(
        &self,
        send: impl Fn(GenericSender<Result<T, ErrorStatus>>),
    ) -> Result<Result<T, ErrorStatus>, EvalError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + Send + 'static,
    {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let loading = self.loading();
            let (sender, receiver) = generic_channel::channel().ok_or_else(closed)?;
            send(sender);
            let (tx, rx) = oneshot::channel();
            // A thread of its own receives the answer. This one serves the requests the
            // page may be blocked on, and Servo panics answering a WebDriver command whose
            // receiver was dropped early, as by a timeout here.
            std::thread::spawn(move || {
                tx.send(receiver.recv().ok()).ok();
            });
            let cause = match tokio::time::timeout_at(deadline, rx).await {
                Err(_) => return Err(EvalError::Other("the page did not answer".into())),
                Ok(Ok(Some(Err(ErrorStatus::NoSuchWindow)))) => "it has no document",
                Ok(Ok(None) | Err(_)) => "Servo dropped the command",
                Ok(Ok(Some(answer))) => return Ok(answer),
            };
            // Servo also drops the command of a page that is gone.
            if *self.delegate.closed.borrow() {
                return Err(closed());
            }
            // The engine may not have heard yet of the navigation that took the document away.
            // Only a command Servo dropped gets here, so no answer the page gives waits on this.
            tokio::time::sleep(Duration::from_millis(1)).await;
            if !(loading || self.loading())
                || tokio::time::timeout_at(deadline, self.settle_loads())
                    .await
                    .is_err()
            {
                return Err(EvalError::Other(format!(
                    "the page did not answer: {cause}"
                )));
            }
        }
    }

    fn send_webdriver(&self, command: WebDriverScriptCommand) {
        engine()
            .servo
            .execute_webdriver_command(WebDriverCommandMsg::ScriptCommand(
                BrowsingContextId::from(self.webview.id()),
                command,
            ));
    }

    /// The URL of the current document. A page between documents has none, which WebDriver's
    /// own command answers as "about:blank".
    async fn url(&self) -> Result<String, EvalError> {
        self.script_command(|reply| {
            self.webview
                .run_mini_script_command(MiniScriptCommand::GetUrl { reply })
        })
        .await?
        .map_err(|error| refusal(error, None))
    }

    /// Calls the JS function `function` with whether a subresource still delays the document's
    /// load event, answering that and the number it returns.
    async fn call_with_loads_pending(&self, function: &str) -> Result<(bool, f64), EvalError> {
        #[cfg(test)]
        SCRIPTS.lock().expect("poisoned").push(function.into());
        self.script_command(|reply| {
            self.webview
                .run_mini_script_command(MiniScriptCommand::CallWithLoadsPending {
                    function: function.to_owned(),
                    reply,
                })
        })
        .await?
        .map_err(|error| refusal(error, None))
    }

    /// The WebDriver ids of the elements matching `selector` whose `textContent` contains
    /// `text`, when given, in document order: the descendants of the element `root`, or without
    /// one the whole document's.
    async fn find(
        &self,
        root: Option<String>,
        selector: String,
        text: Option<String>,
    ) -> Result<Vec<String>, EvalError> {
        let found = self
            .script_command(|reply| {
                let selector = selector.clone();
                match (text.clone(), root.clone()) {
                    // No WebDriver command filters by text.
                    (Some(text), root) => self.webview.run_mini_script_command(
                        MiniScriptCommand::FindElementsWithText {
                            selector,
                            text,
                            root,
                            reply,
                        },
                    ),
                    (None, Some(root)) => {
                        self.send_webdriver(WebDriverScriptCommand::FindElementElementsCSSSelector(
                            selector, root, reply,
                        ))
                    }
                    (None, None) => self.send_webdriver(
                        WebDriverScriptCommand::FindElementsCSSSelector(selector, reply),
                    ),
                }
            })
            .await?;
        found.or_else(|error| match (error, root) {
            // WebDriver refuses a document with no root element, where nothing can match.
            (ErrorStatus::NoSuchElement, None) => Ok(Vec::new()),
            (ErrorStatus::InvalidSelector, _) => {
                Err(syntax_error(format!("'{selector}' is an invalid selector")))
            }
            (error, root) => Err(refusal(error, root.as_deref())),
        })
    }

    /// What the JS property `name` of the element with WebDriver id `element` holds.
    async fn property(&self, element: String, name: &'static str) -> Result<JSValue, EvalError> {
        self.script_command(|reply| {
            self.send_webdriver(WebDriverScriptCommand::GetElementProperty(
                element.clone(),
                name.into(),
                reply,
            ))
        })
        .await?
        .map_err(|error| refusal(error, Some(&element)))
    }

    /// What the mini script command `command` builds answers for the element with WebDriver id
    /// `element`.
    async fn element_command<T>(
        &self,
        element: &str,
        command: impl Fn(String, GenericSender<Result<T, ErrorStatus>>) -> MiniScriptCommand,
    ) -> Result<T, EvalError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + Send + 'static,
    {
        self.script_command(|reply| {
            self.webview
                .run_mini_script_command(command(element.to_owned(), reply))
        })
        .await?
        .map_err(|error| refusal(error, Some(element)))
    }

    /// What `getAttribute(name)` answers on the element with WebDriver id `element`. WebDriver's
    /// own command answers "true" for a boolean attribute instead.
    async fn attribute(&self, element: String, name: String) -> Result<Option<String>, EvalError> {
        self.element_command(&element, |element, reply| MiniScriptCommand::GetAttribute {
            element,
            name: name.clone(),
            reply,
        })
        .await
    }

    /// Delivers `action` to the element with WebDriver id `element`, its input events straight
    /// to it without hit testing, and waits for the page to settle. Answers the values
    /// `Action::SelectOptions` selected, and nothing for any other action.
    async fn act(&self, element: String, action: Action) -> Result<Vec<String>, EvalError> {
        let outcome = self.deliver(element, action).await;
        // An action may change the page before it is refused: a fill focuses the element first.
        if matches!(outcome, Err(EvalError::Js(_))) {
            self.settle().await?;
        }
        outcome
    }

    async fn deliver(&self, element: String, action: Action) -> Result<Vec<String>, EvalError> {
        let refused = |message| js_error("Error", message);
        let thrown = |thrown: Thrown| {
            EvalError::Js(Box::new(JsError {
                name: thrown.name,
                message: thrown.message,
                stack: None,
                exception_message: thrown.text,
            }))
        };
        match action {
            Action::Click => {
                let (x, y) = self
                    .element_command(&element, |element, reply| MiniScriptCommand::GetCenter {
                        element,
                        reply,
                    })
                    .await?;
                let point = WebViewPoint::Page(euclid::Point2D::new(x, y));
                let button = |action| {
                    InputEvent::MouseButton(MouseButtonEvent::new(
                        action,
                        MouseButton::Primary,
                        point,
                    ))
                };
                let events = vec![
                    InputEvent::MouseMove(MouseMoveEvent::new(point)),
                    button(MouseButtonAction::Down),
                    button(MouseButtonAction::Up),
                ];
                self.input(events, &element).await?;
            }
            Action::Fill(value) => {
                let typing = self
                    .element_command(&element, |element, reply| MiniScriptCommand::PrepareFill {
                        element,
                        value: value.clone(),
                        reply,
                    })
                    .await?
                    .map_err(refused)?;
                // XXX Unlike Playwright's fill, which focuses and writes in one task, the typing
                // is user input in tasks of its own: a request the focus starts leaves without
                // the new value, as it does when a user types in a browser.
                self.settle().await?;
                // The focus may start a swap that replaces the element, where a browser has
                // typed by then: nothing is left to fill, and what took the focus is not it.
                let replaced = match self.attribute(element.clone(), String::new()).await {
                    Err(EvalError::Js(_)) => true,
                    attached => attached.map(|_| false)?,
                };
                if typing && !replaced {
                    let events = match value.is_empty() {
                        true => keys(DELETE_KEY),
                        false => vec![InputEvent::Ime(ImeEvent::Commit(value))],
                    };
                    self.input(events, &element).await?;
                    let blurred = self
                        .script_command(|reply| {
                            self.webview
                                .run_mini_script_command(MiniScriptCommand::Blur {
                                    element: element.clone(),
                                    reply,
                                })
                        })
                        .await?;
                    match blurred {
                        // A handler may have replaced the element, which then has nothing to
                        // commit.
                        Ok(())
                        | Err(ErrorStatus::NoSuchElement | ErrorStatus::StaleElementReference) => {}
                        Err(error) => return Err(refusal(error, None)),
                    }
                    self.settle().await?;
                }
            }
            Action::Type(text) => {
                self.element_command(&element, |element, reply| MiniScriptCommand::FocusAtStart {
                    element,
                    reply,
                })
                .await?;
                self.input(keys(&text), &element).await?;
            }
            Action::SelectOptions(values) => {
                let selected = self
                    .element_command(&element, |element, reply| {
                        MiniScriptCommand::SelectOptions {
                            element,
                            values: values.clone(),
                            reply,
                        }
                    })
                    .await?
                    .map_err(refused)?;
                self.settle().await?;
                return Ok(selected);
            }
            Action::Trigger { event, init } => {
                self.element_command(&element, |element, reply| {
                    MiniScriptCommand::DispatchEvent {
                        element,
                        event: event.clone(),
                        init: init.clone(),
                        reply,
                    }
                })
                .await?
                .map_err(thrown)?;
                self.settle().await?;
            }
            Action::RequestSubmit => {
                self.element_command(&element, |element, reply| {
                    MiniScriptCommand::RequestSubmit { element, reply }
                })
                .await?
                .map_err(thrown)?;
                self.settle().await?;
            }
        }
        Ok(Vec::new())
    }

    /// Sends `events` to the element with WebDriver id `target` and waits for the page to settle.
    /// One at a time, as a user's presses come apart: the page runs the tasks one queues, such
    /// as the `input` a key press fires, before the next arrives.
    async fn input(&self, events: Vec<InputEvent>, target: &str) -> Result<(), EvalError> {
        for event in events {
            self.send_input(vec![event], target).await?;
        }
        self.settle().await
    }

    /// Whether the page keeps a browser's timing, input held for the next rendering
    /// opportunity and timers waited out, as a headed page does, to be followed by eye.
    fn browser_timing(&self) -> bool {
        #[cfg(test)]
        if HEADED_TIMING.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        self.window.is_some()
    }

    /// Sends `events` to the element with WebDriver id `target` and waits until Servo has
    /// handled them all.
    async fn send_input(&self, events: Vec<InputEvent>, target: &str) -> Result<(), EvalError> {
        let ids: Vec<InputEventId> = events
            .into_iter()
            .map(|event| {
                self.webview.notify_input_event_on_element(
                    event,
                    target.to_owned(),
                    !self.browser_timing(),
                )
            })
            .collect();
        let outcome = self
            .wait_until("the page never handled the input", async || {
                let handled = self.delegate.inputs_handled.borrow();
                Ok(ids.iter().all(|id| handled.contains(id)).then_some(()))
            })
            .await;
        let mut handled = self.delegate.inputs_handled.borrow_mut();
        ids.iter().for_each(|id| {
            handled.remove(id);
        });
        outcome
    }

    /// Waits for the navigation under way to settle, failing if its document load failed.
    async fn finish_navigation(&self) -> Result<(), EvalError> {
        self.settle().await?;
        match self.delegate.navigation_error.take() {
            Some(error) => Err(EvalError::Other(error)),
            None => Ok(()),
        }
    }
}

/// What a page's `mini.js` reaches through `MINI_HOOKS`, on the page's own script thread.
#[derive(Default)]
struct PageHooks {
    /// Signalled by whatever a [`View::wait_until`] may be waiting for: a load status, a handled
    /// input, the backend answering its last request, the page saying it went idle, settled an
    /// eval's promise or ran mini's script.
    progress: watch::Sender<()>,
    /// The Rust functions each document of the page gets as globals.
    functions: Mutex<HashMap<String, Arc<RustCallable>>>,
    /// How many ms settles have run the page's clock ahead of real time. A global of the page
    /// keeps it from its first read of the time, so one still running after the page closed
    /// reads the last time, not real time.
    clock: Arc<AtomicU64>,
}

/// The hooks of each open page.
fn page_hooks() -> std::sync::MutexGuard<'static, HashMap<WebViewId, Arc<PageHooks>>> {
    static PAGE_HOOKS: LazyLock<Mutex<HashMap<WebViewId, Arc<PageHooks>>>> =
        LazyLock::new(Mutex::default);
    PAGE_HOOKS
        .lock()
        .expect("no panic while the page hooks are touched")
}

fn hooks_of(page: WebViewId) -> Option<Arc<PageHooks>> {
    page_hooks().get(&page).cloned()
}

thread_local! {
    /// Set while a Rust function runs, whose panic fails only the page's call.
    static CALLING: Cell<bool> = const { Cell::new(false) };
}

/// A Rust function runs on the calling page's script thread, so a slow one holds that page only.
fn install_hooks() {
    MINI_HOOKS.get_or_init(|| MiniHooks {
        notify: Box::new(|page| {
            if let Some(hooks) = hooks_of(page) {
                hooks.progress.send_replace(());
            }
        }),
        call: Box::new(|page, name, args| {
            let callable = hooks_of(page).and_then(|hooks| {
                let functions = hooks.functions.lock();
                (functions.expect("no panic while the functions are touched"))
                    .get(name)
                    .cloned()
            });
            let callable = callable.ok_or_else(|| format!("no Rust function {name}"))?;
            let args = serde_json::from_str(args).unwrap_or_default();
            CALLING.set(true);
            let answer = std::panic::catch_unwind(AssertUnwindSafe(|| callable(args)));
            CALLING.set(false);
            answer.map(|answer| answer.to_string()).map_err(|panic| {
                let message = (panic.downcast_ref::<&str>().copied())
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
                format!(
                    "Rust function {name} panicked: {}",
                    message.unwrap_or("Box<dyn Any>")
                )
            })
        }),
        names: Box::new(|page| {
            let Some(hooks) = hooks_of(page) else {
                return Vec::new();
            };
            let functions = hooks.functions.lock();
            let functions = functions.expect("no panic while the functions are touched");
            functions.keys().cloned().collect()
        }),
    });
    MINI_CLOCK.get_or_init(|| MiniClock {
        clock: Box::new(|page| hooks_of(page).map(|hooks| hooks.clock.clone())),
    });
}

/// A page's clipboard, in memory: Servo's default one is a single string for every page of the
/// process, or the system's with Servo's `clipboard` feature.
#[derive(Default)]
struct Clipboard(RefCell<String>);

impl servo::ClipboardDelegate for Clipboard {
    fn clear(&self, _webview: WebView) {
        self.0.borrow_mut().clear();
    }

    fn get_text(&self, _webview: WebView, request: servo::StringRequest) {
        request.success(self.0.borrow().clone());
    }

    fn set_text(&self, _webview: WebView, new_contents: String) {
        *self.0.borrow_mut() = new_contents;
    }
}

/// Answers every load of its `WebView` -- the blank boot page, resource mounts and the fetch
/// backend, in that order -- and counts document loads, which a settle waits on.
struct Delegate {
    /// Itself, for the fetch tasks that outlive a `load_web_resource` call.
    me: Weak<Delegate>,
    /// What the page's window shows, in a headed run.
    window_rendering: Option<Rc<dyn RenderingContext>>,
    mounts: HashMap<String, PathBuf>,
    backend: Option<Backend>,
    boot_load_pending: Cell<bool>,
    loads_completed: Cell<u64>,
    loads_expected: Cell<u64>,
    /// Requests the fetch backend has yet to answer.
    backend_loads: Cell<u64>,
    /// Why the last main-frame load failed, for `navigate` to raise.
    navigation_error: RefCell<Option<String>>,
    next_request: Cell<u64>,
    /// Input events Servo has finished with, until the action that sent them takes them back.
    inputs_handled: RefCell<HashSet<InputEventId>>,
    hooks: Arc<PageHooks>,
    /// Wakes the page's fetches in flight when it closes, so none outlives it.
    closed: watch::Sender<bool>,
    /// Why the page's script thread panicked, once it has.
    crashed: watch::Sender<Option<String>>,
}

impl Delegate {
    fn expect_load(&self) {
        self.loads_expected.set(self.loads_completed.get() + 1);
    }
}

impl WebViewDelegate for Delegate {
    fn notify_new_frame_ready(&self, webview: WebView) {
        match &self.window_rendering {
            Some(rendering) => {
                webview.paint();
                rendering.present();
            }
            // Frames start when one is painted, and animations tick at each start.
            None => webview.skip_paint(),
        }
    }

    fn load_web_resource(&self, webview: WebView, load: WebResourceLoad) {
        let request = load.request();
        let url = request.url.as_url().clone();
        if self.boot_load_pending.get() && request.is_for_main_frame && url.as_str() == BLANK_URL {
            self.boot_load_pending.set(false);
            return respond(load, &url, Reply::ok("text/html", BLANK_HTML));
        }
        if let Some(reply) = mounted(&self.mounts, &url) {
            return respond(load, &url, reply);
        }
        let Some(backend) = self.backend.clone() else {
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
        let delegate = self.me.clone();
        // Subscribed before the task first runs, so a close in between is not missed.
        let mut closed = self.closed.subscribe();
        self.backend_loads.set(self.backend_loads.get() + 1);
        tokio::task::spawn_local(async move {
            let counted = delegate.clone();
            let answer = async move {
                let id = request.id.clone();
                let gone = async {
                    tokio::select! {
                        () = load.cancelled() => {}
                        _ = closed.wait_for(|closed| *closed) => {}
                    }
                };
                let outcome = tokio::select! {
                    outcome = backend.fetch(request) => outcome,
                    () = gone => {
                        if let Err(error) = backend.abort(&id) {
                            eprintln!("[mini] aborting {url}: {error}");
                        }
                        return;
                    }
                };
                match (outcome, delegate.upgrade()) {
                    (Ok(response), _) => {
                        let reply = Reply {
                            status: response.status,
                            headers: response
                                .headers
                                .iter()
                                .map(|(k, v)| (k.as_str(), v.as_str()))
                                .collect(),
                            body: response.body.unwrap_or_default(),
                        };
                        respond(load, &url, reply);
                    }
                    (Err(error), Some(delegate)) => delegate.fail(load, &url, error),
                    (Err(_), None) => load.intercept(WebResourceResponse::new(url)).cancel(),
                }
            };
            answer.await;
            if let Some(delegate) = counted.upgrade() {
                let left = delegate.backend_loads.get() - 1;
                delegate.backend_loads.set(left);
                // A settle holds its clock still while any is pending.
                if left == 0 {
                    delegate.hooks.progress.send_replace(());
                }
            }
        });
    }

    /// Page-initiated navigations (form submits, `location` changes, link clicks).
    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        self.expect_load();
        request.allow();
    }

    fn notify_load_status_changed(&self, _webview: WebView, status: LoadStatus) {
        self.hooks.progress.send_replace(());
        if status == LoadStatus::Complete {
            self.loads_completed.set(self.loads_completed.get() + 1);
        }
    }

    fn notify_input_event_handled(
        &self,
        _webview: WebView,
        id: InputEventId,
        _result: InputEventResult,
    ) {
        self.inputs_handled.borrow_mut().insert(id);
        self.hooks.progress.send_replace(());
    }

    fn notify_crashed(&self, _webview: WebView, reason: String, _backtrace: Option<String>) {
        self.crashed.send_replace(Some(reason));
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
        respond(load, url, Reply::ok("text/html", html));
    }
}

/// What a load is answered with.
struct Reply<'a> {
    status: u16,
    headers: Vec<(&'a str, &'a str)>,
    body: Vec<u8>,
}

impl Reply<'static> {
    fn ok(content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Reply {
            status: 200,
            headers: vec![("content-type", content_type)],
            body: body.into(),
        }
    }

    fn status(status: u16) -> Self {
        Reply {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

fn respond(
    load: WebResourceLoad,
    url: &Url,
    Reply {
        status,
        headers,
        body,
    }: Reply,
) {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        // An HTTP parser drops the whitespace around a field value; the backend's may not have.
        let v = v.trim_matches([' ', '\t']);
        if let (Ok(k), Ok(v)) = (HeaderName::try_from(k), HeaderValue::try_from(v)) {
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

/// The file a resource mount serves for `url`, or `None` when no mount covers it. A mount covers whole path segments, and the most specific one wins.
fn mounted(mounts: &HashMap<String, PathBuf>, url: &Url) -> Option<Reply<'static>> {
    let target = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let (prefix, dir) = mounts
        .iter()
        .filter(|(prefix, _)| {
            target.starts_with(prefix.as_str())
                && (prefix.ends_with('/')
                    || matches!(target.as_bytes().get(prefix.len()), None | Some(b'/')))
        })
        .max_by_key(|(prefix, _)| prefix.len())?;
    let not_found = || Some(Reply::status(404));
    let Ok(rel) = percent_encoding::percent_decode_str(&target[prefix.len()..]).decode_utf8()
    else {
        return not_found();
    };
    // Decoding can reveal `..` that URL normalization could not see (`%2e%2e%2f`).
    if rel.split('/').any(|segment| segment == "..") {
        return not_found();
    }
    let path = dir.join(rel.trim_start_matches('/'));
    match std::fs::read(&path) {
        Ok(body) => Some(Reply::ok(content_type_for(&path), body)),
        Err(_) => not_found(),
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

/// Points at one page without owning it, so it stays usable after the page is closed: its
/// commands then fail instead of panicking. `browser::Page` owns the page, and
/// `browser::Element` keeps one of these.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Handle {
    view: ViewId,
}

/// Points at one context without owning it, as [`Handle`] does at a page: once the context is
/// closed, opening a page in it fails. `browser::Context` and its pages own the context.
#[derive(Clone, Copy)]
pub(crate) struct Context {
    id: ContextId,
}

/// Starts opening a `WebView` at `url`, or at [`BLANK_URL`] without one; its handle arrives
/// once the first document has settled. It shares cookies, storage and HTTP cache with the
/// other pages of `context`, and without one has its own. Nothing closes it on drop: that is
/// the job of whoever owns the page, see [`close`]. Dropping the receiver before the handle
/// arrives closes it.
pub(crate) fn open(
    mounts: HashMap<String, PathBuf>,
    backend: Option<Backend>,
    url: Option<Url>,
    context: Option<Context>,
    virtual_clock: bool,
) -> oneshot::Receiver<Result<Handle, EvalError>> {
    let (reply, rx) = oneshot::channel();
    send(Command::Open {
        mounts,
        backend,
        url,
        context: context.map(|context| context.id),
        virtual_clock,
        reply,
    });
    rx
}

/// Starts a context around the cookies, storage and HTTP cache of the page `first`, which
/// becomes its first page, or around new ones without it.
pub(crate) fn new_context(first: Option<Handle>) -> oneshot::Receiver<Result<Context, EvalError>> {
    let (reply, rx) = oneshot::channel();
    send(Command::NewContext {
        first: first.map(|first| first.view),
        reply,
    });
    rx
}

/// Closes `context` and the pages open in it, blocking until they are gone. A context already
/// gone is a no-op.
pub(crate) fn close_context(context: Context) {
    let (reply, rx) = std::sync::mpsc::channel();
    send(Command::CloseContext {
        context: context.id,
        reply,
    });
    await_reply(rx);
}

/// Waits `duration` on the engine thread, which keeps every page, and its window, running.
pub(crate) fn pause(duration: Duration) -> oneshot::Receiver<()> {
    let (reply, rx) = oneshot::channel();
    send(Command::Pause { duration, reply });
    rx
}

impl Handle {
    pub(crate) fn send_eval(&self, source: String, wait: Wait) -> oneshot::Receiver<EvalOutcome> {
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
    /// `replace` swaps the current history entry for it instead of pushing one.
    pub(crate) fn send_navigate(&self, url: &str, replace: bool) -> oneshot::Receiver<EvalOutcome> {
        let (reply, rx) = oneshot::channel();
        send(Command::Navigate {
            view: self.view,
            url: url.to_string(),
            replace,
            reply,
        });
        rx
    }

    /// The URL of the current document.
    pub(crate) fn send_url(&self) -> oneshot::Receiver<Result<String, EvalError>> {
        let (reply, rx) = oneshot::channel();
        send(Command::Url {
            view: self.view,
            reply,
        });
        rx
    }

    /// The WebDriver ids of the elements matching `selector` whose `textContent` contains
    /// `text`, when given, in document order: the descendants of the element `root`, or without
    /// one the whole document's.
    pub(crate) fn send_find(
        &self,
        root: Option<String>,
        selector: String,
        text: Option<String>,
    ) -> oneshot::Receiver<Result<Vec<String>, EvalError>> {
        let (reply, rx) = oneshot::channel();
        send(Command::Find {
            view: self.view,
            root,
            selector,
            text,
            reply,
        });
        rx
    }

    /// What `getAttribute(name)` answers on the element with WebDriver id `element`.
    pub(crate) fn send_attribute(
        &self,
        element: String,
        name: String,
    ) -> oneshot::Receiver<Result<Option<String>, EvalError>> {
        let (reply, rx) = oneshot::channel();
        send(Command::Attribute {
            view: self.view,
            element,
            name,
            reply,
        });
        rx
    }

    /// What the JS property `name` of the element with WebDriver id `element` holds.
    pub(crate) fn send_property(
        &self,
        element: String,
        name: &'static str,
    ) -> oneshot::Receiver<Result<JSValue, EvalError>> {
        let (reply, rx) = oneshot::channel();
        send(Command::Property {
            view: self.view,
            element,
            name,
            reply,
        });
        rx
    }

    /// Delivers `action` to the element with WebDriver id `element`, and waits for the page to
    /// settle. Answers the values `Action::SelectOptions` selected, and nothing for any other.
    pub(crate) fn send_act(
        &self,
        element: String,
        action: Action,
    ) -> oneshot::Receiver<Result<Vec<String>, EvalError>> {
        let (reply, rx) = oneshot::channel();
        send(Command::Act {
            view: self.view,
            element,
            action,
            reply,
        });
        rx
    }

    /// Binds the global `name` to `callable`, in this document and every one that replaces it.
    pub(crate) fn send_register_rust_function(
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
}

/// Blocks until the engine thread replies, with the GIL released: the engine thread may need it
/// first, to wake a Python awaiter, and would never get to the command while the caller holds it.
fn await_reply(rx: std::sync::mpsc::Receiver<()>) {
    let mut rx = Some(rx);
    // Not entered without an interpreter, as in the Rust tests: there is no GIL to release.
    Python::try_attach(|py| {
        let rx = rx.take().expect("taken only here");
        py.detach(move || rx.recv().ok());
    });
    if let Some(rx) = rx {
        rx.recv().ok();
    }
}

/// Closes the page `view` points at, blocking until it is gone. A page already gone is a no-op.
/// Not a `Handle` method: only the page's owner may close it, never an element pointing at it.
pub(crate) fn close(view: Handle) {
    let (reply, rx) = std::sync::mpsc::channel();
    send(Command::Close {
        view: view.view,
        reply,
    });
    await_reply(rx);
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{EvalError, Handle, Wait, close, open};
    use crate::ops::{FetchBackend, FetchRequest, FetchResponse};

    #[cfg(unix)]
    #[test]
    fn a_missing_library_names_the_packages_to_install() {
        let message = super::require_library(&[c"libmini-missing.so.1"], "mini-missing");
        assert_eq!(
            message.unwrap_err(),
            "libmini-missing.so.1 not found: install it \
             (Debian/Ubuntu: apt-get install mini-missing)"
        );
    }

    #[test]
    fn a_view_whose_first_load_fails_is_closed() {
        let url = url::Url::parse("http://localhost/missing").unwrap();
        // Without a backend or mounts, the first document cannot load.
        assert!(
            open(HashMap::new(), None, Some(url), None, true)
                .blocking_recv()
                .unwrap()
                .is_err()
        );
        // Views are numbered in opening order, so the failed one is just before the next.
        let next = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        let failed = Handle {
            view: next.view - 1,
        };
        let outcome = failed
            .send_eval("1".into(), Wait::None)
            .blocking_recv()
            .unwrap();
        assert!(matches!(outcome, Err(EvalError::Other(m)) if m.contains("closed")));
        close(next);
    }

    // htmx's own 60s per-request timeout is cleared the instant the response arrives; a
    // cleared timer must not keep a settle waiting.
    #[test]
    fn clearing_a_long_timeout_does_not_pin_settle() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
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
        close(rt);
    }

    #[test]
    fn a_script_command_dropped_by_an_idle_page_fails_at_once_with_the_cause() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        let (reply, rx) = tokio::sync::oneshot::channel();
        let started = std::time::Instant::now();
        super::send(super::Command::DropScript {
            view: rt.view,
            reply,
        });
        let outcome = rx.blocking_recv().unwrap();
        assert!(
            matches!(&outcome, Err(EvalError::Other(m)) if m.contains("dropped")),
            "{outcome:?}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        close(rt);
    }

    /// Never answers a request.
    struct Hanging;

    #[async_trait::async_trait(?Send)]
    impl FetchBackend for Hanging {
        async fn fetch(&self, _request: FetchRequest) -> Result<FetchResponse, String> {
            std::future::pending().await
        }

        fn abort(&self, _request_id: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    #[ignore = "takes the whole timeout: only a load that never ends keeps a command waiting"]
    fn a_script_command_dropped_while_a_load_hangs_fails_with_the_cause() {
        let rt = open(
            HashMap::new(),
            Some(std::sync::Arc::new(Hanging)),
            None,
            None,
            true,
        )
        .blocking_recv()
        .unwrap()
        .unwrap();
        let _navigation = rt.send_navigate("/slow", false);
        let (reply, rx) = tokio::sync::oneshot::channel();
        super::send(super::Command::DropScript {
            view: rt.view,
            reply,
        });
        let outcome = rx.blocking_recv().unwrap();
        assert!(
            matches!(&outcome, Err(EvalError::Other(m)) if m.contains("dropped")),
            "{outcome:?}"
        );
        close(rt);
    }

    // No time bound: Servo symbolizes a backtrace before it reports a crash, seconds on a busy
    // CPU, while a missed crash would end in a timeout error, not this one.
    fn assert_crashed(outcome: super::EvalOutcome) {
        assert!(
            matches!(&outcome, Err(EvalError::Other(m))
                if m.contains("crashed") && m.contains("explicit panic from script")),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_script_thread_panic_fails_the_eval_and_kills_the_page() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        assert_crashed(
            rt.send_eval("ServoTestUtils.panic()".into(), Wait::None)
                .blocking_recv()
                .unwrap(),
        );
        assert_crashed(
            rt.send_eval("1".into(), Wait::None)
                .blocking_recv()
                .unwrap(),
        );
        assert_crashed(rt.send_navigate("/", false).blocking_recv().unwrap());
        close(rt);
    }

    struct HostLogger;

    impl log::Log for HostLogger {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, _: &log::Record) {}
        fn flush(&self) {}
    }

    #[test]
    fn a_logger_the_process_already_has_still_sees_crashes_reported() {
        log::set_logger(&HostLogger).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        assert_crashed(
            rt.send_eval("ServoTestUtils.panic()".into(), Wait::None)
                .blocking_recv()
                .unwrap(),
        );
        close(rt);
    }

    #[test]
    fn servo_logs_nowhere_by_default() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        close(rt);
        assert!(
            log::set_logger(&HostLogger).is_ok(),
            "a logger is installed: is MINI_LOG set?"
        );
    }

    #[test]
    fn a_script_thread_panic_fails_a_page_still_opening() {
        let dir = std::env::temp_dir().join(format!("mini-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("crash.html"),
            "<script>ServoTestUtils.panic()</script>",
        )
        .unwrap();
        let mounts = HashMap::from([("http://localhost/".to_string(), dir.clone())]);
        let url = url::Url::parse("http://localhost/crash.html").unwrap();
        let opened = open(mounts, None, Some(url), None, true)
            .blocking_recv()
            .unwrap();
        std::fs::remove_dir_all(dir).ok();
        assert_crashed(opened.map(|_| None));
    }

    #[test]
    fn a_script_thread_panic_fails_a_settle_under_way() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
        assert_crashed(
            rt.send_eval(
                "setTimeout(() => ServoTestUtils.panic(), 50); void 0;".into(),
                Wait::Settle,
            )
            .blocking_recv()
            .unwrap(),
        );
        close(rt);
    }

    #[test]
    fn promise_wait_ignores_an_unowned_long_timer() {
        let rt = open(HashMap::new(), None, None, None, true)
            .blocking_recv()
            .unwrap()
            .unwrap();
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
        close(rt);
    }
}
