//! Pyo3-agnostic async core for the ergonomic DOM-query surface: `browser::Page` owns one page
//! of the engine in `runtime`, and the pyclass `Page` in `src/lib.rs` wraps it. Driven directly
//! by `cargo test`/`tokio::test`, no pyo3/GIL involved.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use servo::JSValue;
use tokio::sync::oneshot;

use crate::headed;
use crate::runtime::{self, Backend, EvalError, EvalOutcome, Wait};

/// Decodes the JSON text an eval outcome carries into `T` -- `None` (JS `null`/`undefined`)
/// decodes the same as a JSON `null` would.
fn decode<T: serde::de::DeserializeOwned>(json: Option<String>) -> Result<T, EvalError> {
    let json = json.unwrap_or_else(|| "null".to_string());
    serde_json::from_str(&json).map_err(|e| EvalError::Other(e.to_string()))
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).expect("a &str always serializes to JSON")
}

/// Wraps `code` in a strict-mode function bound to the element as `this`, throwing if the
/// element's gone (removed from the DOM, or of an earlier document). Binding a custom `this`
/// requires a function, so declarations inside never reach `globalThis` regardless -- unlike the
/// top-level scripts [`eval`] runs directly against `globalThis` with no wrapper
/// at all. Strict mode adds one more difference from that unwrapped case: an undeclared
/// assignment throws instead of silently creating a global.
fn element_js(handle: &str, code: &str) -> String {
    format!(
        "(function () {{\n  'use strict';\n  if (!this) throw new Error({});\n  return eval({});\n}}).call(window.webdriverElement({}));",
        json_str(&runtime::not_found_message(handle)),
        json_str(code.trim()),
        json_str(handle)
    )
}

/// The elements in the array the JS expression `found_js` answers, reached from `root`: the
/// element `handle`, or without one the document.
async fn elements(
    view: &runtime::Handle,
    handle: Option<&str>,
    found_js: &str,
) -> Result<Vec<Element>, EvalError> {
    let root_js = handle.map_or_else(
        || "document".to_string(),
        |handle| format!("window.webdriverElement({})", json_str(handle)),
    );
    // The elements cross as their WebDriver ids, which only the completion value itself can
    // carry, so a missing root and a selector error take its other shapes.
    let js = format!(
        "(() => {{
          const root = {root_js};
          if (!root) return null;
          try {{ return {found_js}; }} catch (error) {{ return error.message; }}
        }})()"
    );
    let found = view
        .send_evaluate(js)
        .await
        .unwrap_or_else(|_| Err(closed()))?;
    match found {
        JSValue::Null => Err(runtime::not_found(handle.unwrap_or_default())),
        JSValue::String(message) => Err(runtime::syntax_error(message)),
        JSValue::Array(found) => found
            .into_iter()
            .map(|found| match found {
                JSValue::Element(id) => Ok(Element::new(*view, id)),
                other => Err(EvalError::Other(format!("unexpected element {other:?}"))),
            })
            .collect(),
        other => Err(EvalError::Other(format!("unexpected elements {other:?}"))),
    }
}

/// Every element matching `selector` under the element `root`, or without one in the document,
/// whose `textContent` contains `text` when given.
async fn find_all(
    view: &runtime::Handle,
    root: Option<&str>,
    selector: &str,
    text: Option<&str>,
) -> Result<Vec<Element>, EvalError> {
    let Some(text) = text else {
        let ids = view
            .send_find(root.map(String::from), selector.into())
            .await
            .unwrap_or_else(|_| Err(closed()))?;
        return Ok(ids.into_iter().map(|id| Element::new(*view, id)).collect());
    };
    let found_js = format!(
        "Array.from(root.querySelectorAll({})).filter(m => m.textContent.includes({}))",
        json_str(selector),
        json_str(text)
    );
    elements(view, root, &found_js).await
}

// The caret an input keeps from earlier edits differs between engines, so typing into one not
// focused yet starts from a known place.
const FOCUS_AT_START_JS: &str = "
    const focused = this.getRootNode().activeElement === this;
    this.focus();
    if (!focused && this.localName === 'input') {
      // Inputs without a text selection, like email or number, throw here.
      try { this.setSelectionRange(0, 0); } catch {}
    }";

/// [`Wait::None`] backs the read-only queries, [`Wait::Promise`] the generic `eval` escape
/// hatches, and [`Wait::Settle`] every mutation and navigation.
async fn eval(view: &runtime::Handle, source: String, wait: Wait) -> EvalOutcome {
    view.send_eval(source, wait)
        .await
        .unwrap_or_else(|_| Err(closed()))
}

fn closed() -> EvalError {
    EvalError::Other("the runtime is closed".into())
}

/// Holds still for `MINI_SLOWMO_MS` after a page action, so a run can be followed by eye.
async fn slowmo() -> Result<(), EvalError> {
    let duration = headed::slowmo().map_err(EvalError::Other)?;
    if !duration.is_zero() {
        runtime::pause(duration).await.map_err(|_| closed())?;
    }
    Ok(())
}

/// `dispatchEvent` needs the right constructor to see type-specific fields (e.g. `key` on a
/// `KeyboardEvent`); anything not listed here still works as a plain `Event`.
fn event_class(event_type: &str) -> &'static str {
    match event_type {
        "click" | "dblclick" | "mousedown" | "mouseup" | "mousemove" | "mouseover" | "mouseout"
        | "mouseenter" | "mouseleave" => "MouseEvent",
        "keydown" | "keyup" | "keypress" => "KeyboardEvent",
        "focus" | "blur" => "FocusEvent",
        "input" => "InputEvent",
        "submit" => "SubmitEvent",
        _ => "Event",
    }
}

/// Deliberately not run through `element_js`'s `this`-scoping: `__mini.withElement` derefs
/// `handle` itself, so wrapping it in a second, redundant lookup would just risk the two
/// disagreeing if the element is removed between them. `js`, when given, runs against the
/// element first (used by `fill` to set the value before dispatching).
fn dispatch_js(handle: &str, event: &str, event_init_js: &str, js: &str) -> String {
    format!(
        "__mini.withElement({handle}, el => {{\n  {js};\n  el.dispatchEvent(new {event_cls}({event}, {event_init_js}));\n}});",
        handle = json_str(handle),
        event_cls = event_class(event),
        event = json_str(event),
    )
}

/// Readies `this` for `fill(value)`, answering whether the value still has to be typed in:
/// a text control is left focused with its text selected; a date, color and the like are
/// set at once, as they take no typing.
const FILL_JS: &str = r#"function (value) {
  const settable = ['color', 'date', 'time', 'datetime-local', 'month', 'range', 'week'];
  const typeable = ['text', 'email', 'number', 'password', 'search', 'tel', 'url'];
  const isInput = this.tagName === 'INPUT';
  if (!isInput && this.tagName !== 'TEXTAREA')
    throw new Error('Element is not an <input> or <textarea> element');
  if (isInput && settable.includes(this.type)) {
    value = value.trim();
    this.focus();
    this.value = value;
    if (this.value !== value) throw new Error('Malformed value');
    this.dispatchEvent(new Event('input', {bubbles: true, composed: true}));
    this.dispatchEvent(new Event('change', {bubbles: true}));
    return false;
  }
  if (isInput && !typeable.includes(this.type))
    throw new Error(`Input of type "${this.type}" cannot be filled`);
  if (isInput && this.type === 'number' && isNaN(Number(value.trim())))
    throw new Error('Cannot type text into input[type=number]');
  if (this.disabled || this.readOnly) throw new Error('Element is not editable');
  // The engine edits only a rendered control.
  if (!this.getClientRects().length) throw new Error('Element is not visible');
  this.focus();
  if (isInput) this.select();
  else this.setSelectionRange(0, this.value.length);
  return true;
}"#;

/// The events are dispatched, not trusted: Servo fires trusted ones only from its own select
/// popup, which the embedder would have to open and answer.
const SELECT_OPTION_JS: &str = r#"function (wanted) {
  if (this.tagName !== 'SELECT') throw new Error('Element is not a <select> element');
  if (this.matches(':disabled')) throw new Error('Element is not enabled');
  let remaining = wanted;
  const picked = [];
  for (const option of this.options) {
    const matches = w => w === option.value || w === option.label;
    if (!remaining.some(matches)) continue;
    if (option.matches(':disabled')) throw new Error('Option being selected is not enabled');
    picked.push(option);
    remaining = this.multiple ? remaining.filter(w => !matches(w)) : [];
    if (!remaining.length) break;
  }
  if (remaining.length) throw new Error(`Options not found: ${remaining.join(', ')}`);
  this.selectedIndex = -1;
  for (const option of picked) option.selected = true;
  this.dispatchEvent(new Event('input', {bubbles: true, composed: true}));
  this.dispatchEvent(new Event('change', {bubbles: true}));
  return picked.map(option => option.value);
}"#;

const DEFAULT_EVENT_INIT_JS: &str = "{bubbles: true, cancelable: true}";

type Opening = oneshot::Receiver<Result<runtime::Handle, EvalError>>;

/// Source of Pages. With `preboot`, it keeps one opening ahead at the blank page, so taking a
/// page rarely waits for a `WebView`; without it, every take opens one on the spot, straight at
/// its URL, saving that extra `WebView`.
pub struct Browser {
    /// Serves each URL prefix from a local directory, ahead of the backend.
    mounts: HashMap<String, PathBuf>,
    /// Answers every other request of every page; without one, pages reach mounts only.
    backend: Option<Backend>,
    preboot: bool,
    next: Mutex<Option<Opening>>,
    /// Every page opened, for `close`. Closing one already gone is a no-op.
    pages: Mutex<Vec<runtime::Handle>>,
}

impl Browser {
    pub fn new(mounts: HashMap<String, PathBuf>, backend: Option<Backend>, preboot: bool) -> Self {
        let next = preboot.then(|| runtime::open(mounts.clone(), backend.clone(), None));
        Self {
            mounts,
            backend,
            preboot,
            next: Mutex::new(next),
            pages: Mutex::default(),
        }
    }

    /// Opens a page at `url`, resolved against [`runtime::BLANK_URL`], as its only history
    /// entry. A new page starts with no cookies, storage or cached responses, like a new browser
    /// context. Fails, closing the page, when its first document cannot load.
    pub async fn new_page(&self, url: &str) -> Result<Page, EvalError> {
        let first = runtime::blank_url()
            .join(url)
            .map_err(|e| EvalError::Other(format!("invalid URL {url}: {e}")))?;
        runtime::clear_site_data();
        let prebooted = {
            let mut next = self.next.lock().expect("preboot mutex poisoned");
            let prebooted = next.take();
            if self.preboot {
                *next = Some(runtime::open(
                    self.mounts.clone(),
                    self.backend.clone(),
                    None,
                ));
            }
            prebooted
        };
        let replace_blank = prebooted.is_some();
        let opening = prebooted.unwrap_or_else(|| {
            runtime::open(
                self.mounts.clone(),
                self.backend.clone(),
                Some(first.clone()),
            )
        });
        let view = opening.await.unwrap_or_else(|_| Err(closed()))?;
        let page = Page { view };
        // A prebooted page sits at the blank page, which the first document replaces.
        if replace_blank {
            page.view
                .send_navigate(first.as_str(), true)
                .await
                .unwrap_or_else(|_| Err(closed()))?;
        }
        self.pages
            .lock()
            .expect("pages mutex poisoned")
            .push(page.view);
        slowmo().await?;
        Ok(page)
    }

    /// Closes every page this opened, blocking until they are gone. Their `Page`s stay usable,
    /// failing.
    pub fn close(&self) {
        let pages = std::mem::take(&mut *self.pages.lock().expect("pages mutex poisoned"));
        pages.into_iter().for_each(runtime::close);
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

/// One page: a `WebView` on the engine thread, closed when this is dropped.
pub struct Page {
    view: runtime::Handle,
}

impl Page {
    /// Cannot return before the page is gone. Closing twice is harmless.
    pub fn close(&self) {
        runtime::close(self.view);
        headed::pump();
    }

    /// Evaluate `source` as a top-level script against `globalThis`.
    pub async fn eval(&self, source: String, wait: Wait) -> EvalOutcome {
        eval(&self.view, source, wait).await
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

    async fn read(&self, code: &str) -> EvalOutcome {
        eval(&self.view, element_js(&self.handle, code), Wait::None).await
    }

    /// Generic escape-hatch eval, `this` bound to this element -- backs the Python facade's
    /// `Element.eval()`. Unlike [`read`](Self::read), waits for a returned promise, but not for
    /// the event loop to drain.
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
        decode(
            self.read(&format!("this.getAttribute({})", json_str(name)))
                .await?,
        )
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

    /// Dispatch a DOM event and wait for the page to settle. `event_init` defaults to
    /// `{bubbles: true, cancelable: true}` when `None`.
    pub async fn trigger(
        &self,
        event: &str,
        event_init: Option<&serde_json::Value>,
    ) -> Result<(), EvalError> {
        let event_init_js = match event_init {
            Some(init) => init.to_string(),
            None => DEFAULT_EVENT_INIT_JS.to_string(),
        };
        let js = dispatch_js(&self.handle, event, &event_init_js, "");
        eval(&self.view, js, Wait::Settle).await?;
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
        let js = format!("({FILL_JS}).call(this, {})", json_str(value));
        let needs_input: bool =
            decode(eval(&self.view, element_js(&self.handle, &js), Wait::Settle).await?)?;
        if needs_input {
            self.act(runtime::Action::InsertText(value.into())).await?;
            // A handler may have replaced the element, which then has nothing to commit.
            let blur_js = format!("__mini.deref({})?.blur()", json_str(&self.handle));
            eval(&self.view, blur_js, Wait::Settle).await?;
        }
        slowmo().await
    }

    /// Focus the element and type `value` into it key by key, with trusted keyboard events,
    /// and wait for the page to settle. Characters with no key of their own go in as an IME
    /// composition. An `<input>` not focused yet gets the text at its start, as in Playwright.
    pub async fn r#type(&self, value: &str) -> Result<(), EvalError> {
        self.read(FOCUS_AT_START_JS).await?;
        self.act(runtime::Action::Type(value.into())).await?;
        slowmo().await
    }

    /// Select the options of this `<select>` whose value or label is in `values`, replacing the
    /// selection, then dispatch `input` and `change` and wait for the page to settle. Returns
    /// the selected values.
    pub async fn select_option(&self, values: &[String]) -> Result<Vec<String>, EvalError> {
        let js = format!(
            "({SELECT_OPTION_JS}).call(this, {})",
            serde_json::json!(values)
        );
        let selected =
            decode(eval(&self.view, element_js(&self.handle, &js), Wait::Settle).await?)?;
        slowmo().await?;
        Ok(selected)
    }

    async fn act(&self, action: runtime::Action) -> Result<(), EvalError> {
        self.view
            .send_act(self.handle.clone(), action)
            .await
            .unwrap_or_else(|_| Err(closed()))?;
        Ok(())
    }

    /// Submit this `<form>` element and wait for it to settle -- native navigation if
    /// unintercepted, or just a settle-wait if a script (e.g. htmx) intercepts the submit.
    /// Callable on any `Element` here: `__mini.submit` itself rejects a non-`<form>` handle, so
    /// there's no need for this core to split out its own `FormElement` to enforce that.
    pub async fn request_submit(&self) -> Result<(), EvalError> {
        eval(
            &self.view,
            format!("__mini.submit({})", json_str(&self.handle)),
            Wait::Settle,
        )
        .await?;
        slowmo().await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use std::sync::atomic::Ordering;

    use super::{Browser, Page};
    use crate::ops::{FetchBackend, FetchRequest, FetchResponse};
    use crate::runtime::{EVALUATIONS, Wait};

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
        Browser::new(HashMap::new(), Some(Arc::new(Empty)), false)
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

    #[tokio::test]
    async fn find_without_text_sends_no_javascript() {
        let page = empty_page().await;
        page.eval(
            r#"document.body.innerHTML = '<div id="d"><p>a</p><p>b</p></div>';"#.into(),
            Wait::None,
        )
        .await
        .unwrap();
        let sent = EVALUATIONS.load(Ordering::Relaxed);

        let d = page.find("#d", None).await.unwrap().unwrap();
        assert_eq!(page.find_all("p", None).await.unwrap().len(), 2);
        assert!(d.find("p", None).await.unwrap().is_some());
        assert_eq!(d.find_all("p", None).await.unwrap().len(), 2);

        assert_eq!(EVALUATIONS.load(Ordering::Relaxed), sent);
    }

    #[tokio::test]
    async fn reads_send_no_javascript() {
        let page = empty_page().await;
        page.eval("document.body.innerHTML = '<p>hi</p>';".into(), Wait::None)
            .await
            .unwrap();
        let p = page.find("p", None).await.unwrap().unwrap();
        let sent = EVALUATIONS.load(Ordering::Relaxed);

        assert_eq!(p.tag_name().await.unwrap(), "P");
        assert_eq!(p.text().await.unwrap(), "hi");
        assert_eq!(p.inner_html().await.unwrap(), "hi");
        assert_eq!(p.html().await.unwrap(), "<p>hi</p>");
        assert!(p.parent().await.unwrap().is_some());

        assert_eq!(EVALUATIONS.load(Ordering::Relaxed), sent);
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

    /// [`Wait::None`] (backing read-only methods like `text`) never waits for the event loop to
    /// drain; [`Wait::Settle`] (backing mutations and navigation) always does.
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
