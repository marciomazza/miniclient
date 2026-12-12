/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use embedder_traits::MiniScriptCommand;
use js::context::JSContext;
use servo_base::id::PipelineId;
use webdriver::error::ErrorStatus;

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::node::Node;
use crate::event_loop::document_collection::DocumentCollection;
use crate::event_loop::webdriver_handlers::get_known_element;

/// Runs `command` on the document of `pipeline`. The embedder may have stopped waiting for the
/// answer, so one that reaches nobody is dropped.
pub(crate) fn handle(
    cx: &mut JSContext,
    documents: &DocumentCollection,
    pipeline: PipelineId,
    command: MiniScriptCommand,
) {
    match command {
        MiniScriptCommand::GetAttribute {
            element,
            name,
            reply,
        } => {
            let value = get_known_element(documents, pipeline, element).map(|element| {
                element
                    .GetAttribute(DOMString::from(name))
                    .map(String::from)
            });
            let _ = reply.send(value);
        },
        MiniScriptCommand::FindElementsWithText {
            selector,
            text,
            root,
            reply,
        } => {
            let found = find_elements_with_text(cx, documents, pipeline, selector, &text, root);
            let _ = reply.send(found);
        },
    }
}

fn find_elements_with_text(
    cx: &mut JSContext,
    documents: &DocumentCollection,
    pipeline: PipelineId,
    selector: String,
    text: &str,
    root: Option<String>,
) -> Result<Vec<String>, ErrorStatus> {
    let root = match root {
        Some(root) => DomRoot::upcast::<Node>(get_known_element(documents, pipeline, root)?),
        None => DomRoot::upcast::<Node>(
            documents
                .find_document(pipeline)
                .ok_or(ErrorStatus::NoSuchWindow)?,
        ),
    };
    let matches = root
        .query_selector_all(cx, DOMString::from(selector))
        .map_err(|_| ErrorStatus::InvalidSelector)?;
    Ok(matches
        .iter(cx)
        .filter(|node| {
            node.GetTextContent()
                .is_some_and(|content| content.contains(text))
        })
        .map(|node| node.unique_id(pipeline))
        .collect())
}
