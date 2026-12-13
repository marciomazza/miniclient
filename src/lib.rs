use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

use crate::runtime::{EvalError, EvalOutcome, Wait};

pub mod browser;
mod headed;
pub mod ops;
pub mod runtime;

pyo3::create_exception!(
    _miniclient,
    JavaScriptError,
    pyo3::exceptions::PyException,
    "A JS exception, carrying the `name`, `message` and `stack` of the JS Error itself."
);

/// Turns an `EvalError` into the matching Python exception: a plain `RuntimeError`, or a
/// `JavaScriptError` carrying the JS exception's `name`/`message`/`stack`.
fn to_pyerr(py: Python<'_>, err: EvalError) -> PyErr {
    match err {
        EvalError::Other(message) => PyRuntimeError::new_err(message),
        EvalError::Js(error) => {
            let message = error.message.unwrap_or(error.exception_message);
            let err = JavaScriptError::new_err(message.clone());
            let value = err.value(py);
            // Best-effort: these attrs are informational, not worth failing eval() over.
            let _ = value.setattr("name", error.name.unwrap_or_else(|| "Error".into()));
            let _ = value.setattr("message", message);
            let _ = value.setattr("stack", error.stack);
            err
        }
    }
}

/// Turns what Servo's thread sent back into a Python value via `pythonize`, straight from
/// the parsed `serde_json::Value` rather than a `json.loads` text round-trip.
fn to_python(py: Python<'_>, outcome: EvalOutcome) -> PyResult<Py<PyAny>> {
    match outcome {
        Ok(None) => Ok(py.None()),
        Ok(Some(json)) => {
            let value: serde_json::Value =
                serde_json::from_str(&json).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            Ok(pythonize::pythonize(py, &value)?.unbind())
        }
        Err(err) => Err(to_pyerr(py, err)),
    }
}

/// Blocks the calling thread (off-GIL) until `fut` resolves, driven by the same tokio runtime
/// `pyo3-async-runtimes` already uses for every `async fn` pymethod -- backs the synchronous,
/// no-settle-wait ergonomic methods (`find`/`find_all`/`text`/`attr`/...), which never need the
/// Python event loop pumping concurrently the way a settle-wait does.
fn block_on<T: Send>(
    py: Python<'_>,
    fut: impl Future<Output = Result<T, EvalError>> + Send,
) -> PyResult<T> {
    py.detach(|| pyo3_async_runtimes::tokio::get_runtime().block_on(fut))
        .map_err(|e| to_pyerr(py, e))
}

/// Thin pyo3 wrapper around [`browser::Browser`]. `subclass` lets the Python `AsyncBrowser`
/// keep the httpx client its fetch callables use.
#[pyclass(module = "miniclient._miniclient", subclass)]
struct Browser(browser::Browser);

#[pymethods]
impl Browser {
    /// `fetch` must be a coroutine function: every page's requests await it on `event_loop`,
    /// and `fetch_abort` cancels one by id. `op_fetch_hop`'s bridge captures the caller's
    /// context along with the loop.
    #[new]
    #[pyo3(
        signature = (fetch, fetch_abort, event_loop, mounts=None, preboot=true, virtual_clock=true)
    )]
    fn new(
        py: Python<'_>,
        fetch: Py<PyAny>,
        fetch_abort: Py<PyAny>,
        event_loop: Bound<'_, PyAny>,
        mounts: Option<HashMap<String, PathBuf>>,
        preboot: bool,
        virtual_clock: bool,
    ) -> PyResult<Self> {
        let fetch_locals = pyo3_async_runtimes::TaskLocals::new(event_loop).copy_context(py)?;
        let backend = ops::PythonFetchBackend {
            fetch,
            fetch_locals,
            fetch_abort,
        };
        Ok(Self(browser::Browser::new(
            mounts.unwrap_or_default(),
            Some(std::sync::Arc::new(backend)),
            preboot,
            virtual_clock,
        )))
    }

    /// Open a page at `url`, its first document fetched like `goto`'s.
    async fn new_page(&self, url: String) -> PyResult<Page> {
        let page = self.0.new_page(&url).await;
        Python::attach(|py| page.map(Page).map_err(|e| to_pyerr(py, e)))
    }

    /// Open a context, whose pages share cookies, storage and HTTP cache.
    async fn new_context(&self) -> PyResult<Context> {
        let context = self.0.new_context().await;
        Python::attach(|py| context.map(Context).map_err(|e| to_pyerr(py, e)))
    }

    /// Close every page and context this opened. Detaches from the interpreter for the same
    /// reason as `Page.close`.
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.0.close());
    }
}

/// Thin pyo3 wrapper around [`browser::Context`]. The Python facade exports it as
/// `AsyncContext`.
#[pyclass(module = "miniclient._miniclient")]
struct Context(browser::Context);

#[pymethods]
impl Context {
    /// Open a page at `url` that shares cookies, storage and HTTP cache with the other pages
    /// of this context.
    async fn new_page(&self, url: String) -> PyResult<Page> {
        let page = self.0.new_page(&url).await;
        Python::attach(|py| page.map(Page).map_err(|e| to_pyerr(py, e)))
    }

    /// Close every page this opened. Detaches from the interpreter for the same reason as
    /// `Page.close`.
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.0.close());
    }

    /// `close`, for the code that awaits it.
    async fn aclose(&self) {
        Python::attach(|py| self.close(py));
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(&self, py: Python<'_>, _exc: Py<PyAny>, _value: Py<PyAny>, _tb: Py<PyAny>) {
        self.close(py);
    }

    async fn __aenter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    async fn __aexit__(&self, _exc: Py<PyAny>, _value: Py<PyAny>, _tb: Py<PyAny>) {
        self.aclose().await;
    }
}

/// Thin pyo3 wrapper around [`browser::Page`], delegating every ergonomic method straight to
/// it. JS values cross as JSON in both directions: `undefined` and `null` both arrive as
/// `None`, and anything JSON cannot carry raises. The Python facade exports it as `AsyncPage`.
#[pyclass(module = "miniclient._miniclient")]
struct Page(browser::Page);

#[pymethods]
impl Page {
    /// The current document URL (`location.href`).
    async fn url(&self) -> PyResult<String> {
        let outcome = self.0.url().await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(&self, py: Python<'_>, _exc: Py<PyAny>, _value: Py<PyAny>, _tb: Py<PyAny>) {
        self.close(py);
    }

    async fn __aenter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    async fn __aexit__(&self, _exc: Py<PyAny>, _value: Py<PyAny>, _tb: Py<PyAny>) {
        Python::attach(|py| self.close(py));
    }

    /// Evaluate `source` as a classic top-level script and await its result, a promise
    /// included, leaving Python's loop free to serve what it waits on. No settle: only page
    /// interactions wait for unrelated timers and requests.
    async fn eval(&self, source: String) -> PyResult<Py<PyAny>> {
        let outcome = self.0.eval(source, Wait::Promise).await;
        Python::attach(|py| to_python(py, outcome))
    }

    /// Return the first element matching `selector`, or `None` -- no-settle-wait, since a plain
    /// query never has anything to wait on.
    #[pyo3(signature = (selector, text=None))]
    fn find(
        &self,
        py: Python<'_>,
        selector: &str,
        text: Option<&str>,
    ) -> PyResult<Option<Element>> {
        block_on(py, self.0.find(selector, text)).map(|found| found.map(Element))
    }

    /// Like [`find`](Self::find), but returns every match.
    #[pyo3(signature = (selector, text=None))]
    fn find_all(
        &self,
        py: Python<'_>,
        selector: &str,
        text: Option<&str>,
    ) -> PyResult<Vec<Element>> {
        block_on(py, self.0.find_all(selector, text))
            .map(|found| found.into_iter().map(Element).collect())
    }

    /// Navigate to `url`, fetching and loading the document.
    async fn goto(&self, url: String) -> PyResult<()> {
        let outcome = self.0.goto(&url).await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Detaches from the interpreter while waiting, same as `eval`: `close()` blocks until the
    /// engine thread has dropped the page, and that can need the GIL back to drop the Python
    /// fetch backend or finish an in-flight fetch -- holding the GIL here could deadlock.
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.0.close());
    }
}

/// Thin pyo3 wrapper around [`browser::Element`], delegating every ergonomic method straight to
/// it. Used directly as the async-facing element type -- the Python facade's sync `Element`
/// wraps an instance of it instead of subclassing it.
#[pyclass(module = "miniclient._miniclient")]
struct Element(browser::Element);

#[pymethods]
impl Element {
    /// `this.textContent`.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<String> {
        block_on(py, self.0.text())
    }

    /// `this.innerHTML`.
    #[getter]
    fn inner_html(&self, py: Python<'_>) -> PyResult<String> {
        block_on(py, self.0.inner_html())
    }

    /// `this.outerHTML`.
    #[getter]
    fn html(&self, py: Python<'_>) -> PyResult<String> {
        block_on(py, self.0.html())
    }

    /// `this.tagName`.
    #[getter]
    fn tag_name(&self, py: Python<'_>) -> PyResult<String> {
        block_on(py, self.0.tag_name())
    }

    /// `this.getAttribute(name)`, or `None` if absent.
    fn attr(&self, py: Python<'_>, name: &str) -> PyResult<Option<String>> {
        block_on(py, self.0.attr(name))
    }

    /// The parent element, or `None` if it has none.
    #[getter]
    fn parent(&self, py: Python<'_>) -> PyResult<Option<Element>> {
        block_on(py, self.0.parent()).map(|found| found.map(Element))
    }

    /// Return the first descendant matching `selector`, or `None`.
    #[pyo3(signature = (selector, text=None))]
    fn find(
        &self,
        py: Python<'_>,
        selector: &str,
        text: Option<&str>,
    ) -> PyResult<Option<Element>> {
        block_on(py, self.0.find(selector, text)).map(|found| found.map(Element))
    }

    /// Like [`find`](Self::find), but returns every match.
    #[pyo3(signature = (selector, text=None))]
    fn find_all(
        &self,
        py: Python<'_>,
        selector: &str,
        text: Option<&str>,
    ) -> PyResult<Vec<Element>> {
        block_on(py, self.0.find_all(selector, text))
            .map(|found| found.into_iter().map(Element).collect())
    }

    /// Click the element as a user would, with trusted events, and wait for the page to settle.
    async fn click(&self) -> PyResult<()> {
        let outcome = self.0.click().await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Fill the element as a user would, with trusted events for text, and wait for the page
    /// to settle.
    async fn fill(&self, value: String) -> PyResult<()> {
        let outcome = self.0.fill(&value).await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Select the `<select>` options whose value or label is in `values`, dispatch `input` and
    /// `change`, and wait for the page to settle. Returns the selected values.
    async fn select_option(&self, values: Vec<String>) -> PyResult<Vec<String>> {
        let outcome = self.0.select_option(&values).await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Focus the element and type `value` key by key with trusted keyboard events, and wait for
    /// the page to settle.
    #[pyo3(name = "type")]
    async fn r#type(&self, value: String) -> PyResult<()> {
        let outcome = self.0.r#type(&value).await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Dispatch a DOM event and wait for the page to settle. `event_init` defaults to
    /// `{bubbles: true, cancelable: true}` when `None`.
    #[pyo3(signature = (event, event_init=None))]
    async fn trigger(&self, event: String, event_init: Option<Py<PyAny>>) -> PyResult<()> {
        let event_init = match event_init {
            Some(obj) => {
                let value =
                    Python::attach(|py| pythonize::depythonize::<serde_json::Value>(obj.bind(py)))?;
                Some(value)
            }
            None => None,
        };
        let outcome = self.0.trigger(&event, event_init.as_ref()).await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Submit this `<form>` element and wait for it to settle.
    async fn request_submit(&self) -> PyResult<()> {
        let outcome = self.0.request_submit().await;
        Python::attach(|py| outcome.map_err(|e| to_pyerr(py, e)))
    }

    /// Generic escape-hatch eval, `this` bound to this element -- same semantics as
    /// [`Page::eval`], scoped to the element.
    async fn eval(&self, source: String) -> PyResult<Py<PyAny>> {
        let outcome = self.0.eval(&source).await;
        Python::attach(|py| to_python(py, outcome))
    }
}

/// Make this thread, the main one, serve the windows `MINI_HEADED` asks for; answers whether it
/// does. It must then call `pump_windows` every few milliseconds.
#[pyfunction]
fn serve_windows() -> PyResult<bool> {
    headed::serve().map_err(PyRuntimeError::new_err)
}

/// Open the windows pages asked for, close those of closed pages and serve the rest's events.
#[pyfunction]
fn pump_windows() {
    headed::pump();
}

#[pymodule]
fn _miniclient(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("JavaScriptError", m.py().get_type::<JavaScriptError>())?;
    m.add("CONTEXT_CLOSED", runtime::CONTEXT_CLOSED)?;
    m.add_function(wrap_pyfunction!(serve_windows, m)?)?;
    m.add_function(wrap_pyfunction!(pump_windows, m)?)?;
    m.add_class::<Page>()?;
    m.add_class::<Browser>()?;
    m.add_class::<Context>()?;
    m.add_class::<Element>()
}
