//! Shared eval helpers for the integration tests. `Page::eval` hands back the JSON text of the
//! result; `eval_as`/`eval_promise` decode that straight into the Rust value a test asserts on, and
//! `eval_json` keeps the raw JSON text for tests that compare on JSON shape.

#![allow(dead_code)]

pub mod fetch_mock;
pub mod htmx_fetch_mock;

use std::collections::HashMap;

use _miniclient::browser::Browser;
pub use _miniclient::browser::Page;
use _miniclient::runtime::Backend;
use _miniclient::runtime::{EvalError, EvalOutcome, Wait};

/// A page at an empty document, its fetch backend a mock with no other route.
pub fn page() -> Page {
    mounted_page(HashMap::new())
}

/// Like [`page`], with `mounts` served ahead of the mock.
pub fn mounted_page(mounts: HashMap<String, std::path::PathBuf>) -> Page {
    block_on(fetch_mock::blank_page_with_mounts(
        mounts,
        &fetch_mock::MockFetchBackend::new(),
    ))
}

/// Drives a page future from a plain `#[test]`; inside a `#[tokio::test]`, `.await` it instead.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a current-thread runtime builds")
        .block_on(future)
}

/// Runs the scripts at `srcs` in order, each finished before the next starts.
#[allow(dead_code)]
pub fn load_scripts(page: &Page, srcs: &[&str]) {
    let srcs = serde_json::to_string(srcs).expect("URLs serialize");
    page.run_promise(&format!(
        "(async () => {{
           for (const src of {srcs})
             await new Promise((resolve, reject) => {{
               const script = document.createElement('script');
               script.src = src;
               script.onload = resolve;
               script.onerror = () => reject(new Error('failed to load ' + src));
               document.head.append(script);
             }});
         }})()"
    ));
}

/// Lets tests write `page.eval_as::<T>(src)` / `page.eval_promise::<T>(src)`. Each snippet is wrapped in a
/// block so its `let`/`const`/`class` bindings don't leak into the shared global scope — one
/// `Page` can run many snippets that all declare the same names. The block's completion value
/// is still returned, so keep the last line an expression.
pub trait EvalExt {
    fn eval_as<T: serde::de::DeserializeOwned>(&self, src: &str) -> T;
    fn eval_promise<T: serde::de::DeserializeOwned>(&self, src: &str) -> T;
    /// Raw JSON text of a successful eval (`None` for `undefined`/`null`).
    fn eval_json(&self, src: &str) -> Option<String>;
    fn eval_json_promise(&self, src: &str) -> Option<String>;
    /// An eval run only for its side effect; panics if it threw or was refused.
    fn run(&self, src: &str);
    /// Resolves a returned promise, but does not wait for unrelated page work.
    fn run_promise(&self, src: &str);
    /// The raw outcome, for tests that assert on the error variant.
    fn try_eval(&self, src: &str) -> EvalOutcome;
    fn try_eval_promise(&self, src: &str) -> EvalOutcome;
}

impl EvalExt for Page {
    fn eval_as<T: serde::de::DeserializeOwned>(&self, src: &str) -> T {
        decode(eval_blocking(self, src, Wait::None))
    }

    fn eval_promise<T: serde::de::DeserializeOwned>(&self, src: &str) -> T {
        decode(eval_blocking(self, src, Wait::Promise))
    }

    fn eval_json(&self, src: &str) -> Option<String> {
        json(eval_blocking(self, src, Wait::None))
    }

    fn eval_json_promise(&self, src: &str) -> Option<String> {
        json(eval_blocking(self, src, Wait::Promise))
    }

    fn run(&self, src: &str) {
        eval_blocking(self, src, Wait::None).expect("eval succeeded");
    }

    fn run_promise(&self, src: &str) {
        eval_blocking(self, src, Wait::Promise).expect("eval succeeded");
    }

    fn try_eval(&self, src: &str) -> EvalOutcome {
        eval_blocking(self, src, Wait::None)
    }

    fn try_eval_promise(&self, src: &str) -> EvalOutcome {
        eval_blocking(self, src, Wait::Promise)
    }
}

/// `(name, message, stack)` of the JS `Error` an eval surfaced.
pub fn js_error(outcome: EvalOutcome) -> (String, String, String) {
    match outcome {
        Err(EvalError::Js(error)) => (
            error.name.clone().unwrap_or_default(),
            error.message.clone().unwrap_or_default(),
            error.stack.clone().unwrap_or_default(),
        ),
        Err(EvalError::Other(message)) => panic!("expected a JS error, got a refusal: {message}"),
        Ok(value) => panic!("expected a JS error, got {value:?}"),
    }
}

/// The message of a marshal refusal -- what the `#[pyclass]` wrapper turns into `RuntimeError`.
pub fn refusal(outcome: EvalOutcome) -> String {
    match outcome {
        Err(EvalError::Other(message)) => message,
        Err(EvalError::Js(error)) => panic!("expected a refusal, got a JS {:?}", error.name),
        Ok(value) => panic!("expected a refusal, got {value:?}"),
    }
}

fn eval_blocking(page: &Page, src: &str, wait: Wait) -> EvalOutcome {
    block_on(page.eval(format!("{{ {src} }}"), wait))
}

/// The raw JSON text a successful eval produced (`None` for `undefined`/`null`).
fn json(outcome: EvalOutcome) -> Option<String> {
    match outcome {
        Ok(value) => value,
        Err(EvalError::Other(message)) => panic!("expected a value, got a refusal: {message}"),
        Err(EvalError::Js(error)) => panic!(
            "expected a value, got a JS {}: {}",
            error.name.clone().unwrap_or_default(),
            error.message.clone().unwrap_or_default()
        ),
    }
}

fn decode<T: serde::de::DeserializeOwned>(outcome: EvalOutcome) -> T {
    let raw = json(outcome).expect("eval returned undefined/null");
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("eval result did not decode ({e}): {raw}"))
}

/// Decodes an [`EvalOutcome`] a caller already has in hand (e.g. from `browser::Element::eval`),
/// as opposed to [`EvalExt`]'s methods which run the eval themselves.
pub fn decode_outcome<T: serde::de::DeserializeOwned>(outcome: EvalOutcome) -> T {
    decode(outcome)
}

async fn aeval_outcome(page: &Page, src: &str, wait: Wait) -> EvalOutcome {
    page.eval(format!("{{ {src} }}"), wait).await
}

/// Async counterparts of [`EvalExt`]'s methods, for use inside a `#[tokio::test]`, where
/// [`block_on`] would panic on the nested runtime.
pub async fn aeval_async<T: serde::de::DeserializeOwned>(page: &Page, src: &str) -> T {
    decode(aeval_outcome(page, src, Wait::Promise).await)
}

pub async fn arun_async(page: &Page, src: &str) {
    aeval_outcome(page, src, Wait::Promise)
        .await
        .expect("eval succeeded");
}

/// A page whose fetch backend is `backend`, opened at `url`, which `backend` must answer.
pub async fn page_at(
    mounts: HashMap<String, std::path::PathBuf>,
    backend: Backend,
    url: &str,
) -> Page {
    Browser::new(mounts, Some(backend), false, true)
        .new_page(url)
        .await
        .expect("the page loads")
}
