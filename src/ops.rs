use std::collections::HashMap;

use async_trait::async_trait;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};
use pyo3_async_runtimes::TaskLocals;

/// One request hop, in the dict shape `_fetch_op` accepts in `fetch.py`. `headers` is a plain
/// map, since nothing on the Python side needs duplicate request header names.
#[derive(Clone, Debug)]
pub struct FetchRequest {
    pub id: String,
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

/// What `_fetch_op` returns. `headers` is a list of pairs, since a response can carry the same
/// header name twice (e.g. `Set-Cookie`).
#[derive(Clone, Debug)]
pub struct FetchResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub url: String,
}

/// The transport the page's requests go to. Production installs `PythonFetchBackend` (httpx in
/// `fetch.py`); tests install an in-memory mock, so the fetch suites need no Python.
#[async_trait(?Send)]
pub trait FetchBackend: Send {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, String>;
    fn abort(&self, request_id: &str) -> Result<(), String>;
}

/// The Python callables plus the `TaskLocals` (event loop + context) `fetch` needs to await a
/// Python coroutine from the engine thread.
pub struct PythonFetchBackend {
    pub fetch: Py<PyAny>,
    pub fetch_locals: TaskLocals,
    pub fetch_abort: Py<PyAny>,
}

#[async_trait(?Send)]
impl FetchBackend for PythonFetchBackend {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, String> {
        let future = Python::attach(|py| -> PyResult<_> {
            let dict = fetch_request_to_pydict(py, &req)?;
            let coro = self.fetch.bind(py).call1((dict,))?;
            pyo3_async_runtimes::into_future_with_locals(&self.fetch_locals, coro)
        })
        .map_err(|e| e.to_string())?;
        let result = future.await.map_err(|e| e.to_string())?;
        Python::attach(|py| pyobj_to_fetch_response(result.bind(py))).map_err(|e| e.to_string())
    }

    fn abort(&self, request_id: &str) -> Result<(), String> {
        Python::attach(|py| self.fetch_abort.call1(py, (request_id.to_string(),)))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Lets the `Arc` a `Page` holds go wherever a `FetchBackend` is expected.
#[async_trait(?Send)]
impl FetchBackend for std::sync::Arc<dyn FetchBackend + Send + Sync> {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, String> {
        (**self).fetch(req).await
    }

    fn abort(&self, request_id: &str) -> Result<(), String> {
        (**self).abort(request_id)
    }
}

fn fetch_request_to_pydict<'py>(
    py: Python<'py>,
    req: &FetchRequest,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    dict.set_item("id", &req.id)?;
    dict.set_item("url", &req.url)?;
    dict.set_item("method", &req.method)?;
    let headers = PyDict::new(py);
    for (k, v) in &req.headers {
        headers.set_item(k, v)?;
    }
    dict.set_item("headers", headers)?;
    match &req.body {
        Some(body) => dict.set_item("body", PyBytes::new(py, body))?,
        None => dict.set_item("body", py.None())?,
    }
    Ok(dict)
}

fn pyobj_to_fetch_response(obj: &Bound<'_, PyAny>) -> PyResult<FetchResponse> {
    Ok(FetchResponse {
        status: obj.get_item("status")?.extract()?,
        status_text: obj.get_item("statusText")?.extract()?,
        headers: obj.get_item("headers")?.extract()?,
        body: obj.get_item("body")?.extract()?,
        url: obj.get_item("url")?.extract()?,
    })
}
