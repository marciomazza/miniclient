/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! What the mini embedder asks of a page's script thread where no WebDriver command means the
//! same. An element is named by its WebDriver id, and refused as WebDriver refuses it. A command
//! runs in the top-level browsing context only, never in a frame.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSender;
use servo_base::id::WebViewId;
pub use webdriver::error::ErrorStatus;

/// A value a script threw: the `name` and `message` it has as strings, and what `String(value)`
/// answers.
#[derive(Debug, Deserialize, Serialize)]
pub struct Thrown {
    pub name: Option<String>,
    pub message: Option<String>,
    pub text: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum MiniScriptCommand {
    /// The URL of the document. WebDriver's command answers "about:blank" where there is none.
    GetUrl {
        reply: GenericSender<Result<String, ErrorStatus>>,
    },
    /// Calls `function`, the source of a JS function, with whether the document still has a
    /// load blocker, in one task so none can add one in between. Answers that flag and the
    /// number the call returns. An image, script, stylesheet or frame blocks until the task
    /// handling its response has run, so the flag still holds after the document's load event.
    CallWithLoadsPending {
        function: String,
        reply: GenericSender<Result<(bool, f64), ErrorStatus>>,
    },
    /// What `getAttribute(name)` answers on `element`.
    GetAttribute {
        element: String,
        name: String,
        reply: GenericSender<Result<Option<String>, ErrorStatus>>,
    },
    /// The elements matching `selector` whose `textContent` contains `text`, in document
    /// order: the descendants of the element `root`, or without one the whole document's.
    FindElementsWithText {
        selector: String,
        text: String,
        root: Option<String>,
        reply: GenericSender<Result<Vec<String>, ErrorStatus>>,
    },
    /// The center of `element`'s border box, relative to the viewport.
    GetCenter {
        element: String,
        reply: GenericSender<Result<(f32, f32), ErrorStatus>>,
    },
    /// Readies `element` for `value`, answering whether it still has to be typed in, or why the
    /// element cannot take it. A text control is left focused with its text selected; a date, a
    /// color and the like get the value at once, with `input` and `change` as a script fires them.
    PrepareFill {
        element: String,
        value: String,
        reply: GenericSender<Result<Result<bool, String>, ErrorStatus>>,
    },
    /// Focuses `element`. An `<input>` that was not focused gets its caret at the start.
    FocusAtStart {
        element: String,
        reply: GenericSender<Result<(), ErrorStatus>>,
    },
    /// Takes the focus from `element`.
    Blur {
        element: String,
        reply: GenericSender<Result<(), ErrorStatus>>,
    },
    /// Selects the options of the `<select>` `element` whose value or label is in `values`,
    /// replacing the selection, with the `input` and `change` events a script would dispatch.
    /// Answers the values selected, or why none could be.
    SelectOptions {
        element: String,
        values: Vec<String>,
        reply: GenericSender<Result<Result<Vec<String>, String>, ErrorStatus>>,
    },
    /// Dispatches at `element` the event a script creates with `new Class(event, init)`, of the
    /// class the event's type calls for, with `init` as JSON. Answers what that throws.
    DispatchEvent {
        element: String,
        event: String,
        init: String,
        reply: GenericSender<Result<Result<(), Thrown>, ErrorStatus>>,
    },
    /// What `requestSubmit()` does on `element`, an invalid argument unless a `<form>`. Answers
    /// what it throws.
    RequestSubmit {
        element: String,
        reply: GenericSender<Result<Result<(), Thrown>, ErrorStatus>>,
    },
}

/// What the mini script of a page reaches in the embedder, synchronously on the page's script
/// thread. Each call names the page by its `WebViewId`.
pub struct MiniHooks {
    /// The page made progress the embedder may be waiting on.
    pub notify: Box<dyn Fn(WebViewId) + Send + Sync>,
    /// Calls the page's function `name` with JSON `args`, answering JSON, or the message of the
    /// error the script's call throws.
    pub call: Box<dyn Fn(WebViewId, &str, &str) -> Result<String, String> + Send + Sync>,
    /// The names `call` takes for the page.
    pub names: Box<dyn Fn(WebViewId) -> Vec<String> + Send + Sync>,
}

/// Installed once by the embedder, before its first page.
/// shortcut: a process-wide hook reaches the embedder only while Servo runs in one process;
/// with multiprocess on, script runs elsewhere and would need an `EmbedderMsg` instead.
pub static MINI_HOOKS: OnceLock<MiniHooks> = OnceLock::new();

/// The virtual clock the embedder keeps for each page, which its pages run in real time without.
pub struct MiniClock {
    /// The ms the page's virtual clock runs ahead of real time, which its script advances. Every
    /// document of the page shares it, so the time they read never steps back across a navigation.
    pub clock: Box<dyn Fn(WebViewId) -> Option<Arc<AtomicU64>> + Send + Sync>,
}

/// Installed once by the embedder, as [`MINI_HOOKS`] is.
pub static MINI_CLOCK: OnceLock<MiniClock> = OnceLock::new();
