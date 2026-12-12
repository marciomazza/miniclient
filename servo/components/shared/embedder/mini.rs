/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! What the mini embedder asks of a page's script thread where no WebDriver command means the
//! same. An element is named by its WebDriver id, and refused as WebDriver refuses it. A command
//! runs in the top-level browsing context only, never in a frame.

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSender;
pub use webdriver::error::ErrorStatus;

#[derive(Debug, Deserialize, Serialize)]
pub enum MiniScriptCommand {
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
}
