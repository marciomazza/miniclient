/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use embedder_traits::MiniScriptCommand;
use html5ever::local_name;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::ShadowRootBinding::ShadowRootMethods;
use servo_base::id::PipelineId;
use servo_config::pref;
use style::invalidation::element::restyle_hints::RestyleHint;
use stylo_atoms::Atom;
use webdriver::error::ErrorStatus;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::EventTargetBinding::EventTargetMethods;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLInputElementBinding::HTMLInputElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLOrSVGOrMathMLElementBinding::FocusOptions;
use crate::dom::bindings::codegen::Bindings::HTMLTextAreaElementBinding::HTMLTextAreaElementMethods;
use crate::dom::bindings::codegen::Bindings::MathMLElementBinding::MathMLElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::types::{MathMLElement, SVGElement};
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
        MiniScriptCommand::GetCenter { element, reply } => {
            let center = get_known_element(documents, pipeline, element).map(|element| {
                restyle_for_has(&element);
                let rect = element.upcast::<Node>().border_box(cx).unwrap_or_default();
                let center = |start: app_units::Au, length: app_units::Au| {
                    (start.to_f64_px() + length.to_f64_px() / 2.0) as f32
                };
                (
                    center(rect.origin.x, rect.size.width),
                    center(rect.origin.y, rect.size.height),
                )
            });
            let _ = reply.send(center);
        },
        MiniScriptCommand::PrepareFill {
            element,
            value,
            reply,
        } => {
            let typing = get_known_element(documents, pipeline, element)
                .map(|element| prepare_fill(cx, &element, &value));
            let _ = reply.send(typing);
        },
        MiniScriptCommand::FocusAtStart { element, reply } => {
            let done = get_known_element(documents, pipeline, element).map(|element| {
                restyle_for_has(&element);
                let active = match element.upcast::<Node>().containing_shadow_root() {
                    Some(shadow_root) => shadow_root.GetActiveElement(),
                    None => element.owner_document().GetActiveElement(),
                };
                let options = FocusOptions {
                    preventScroll: false,
                };
                if let Some(element) = element.downcast::<HTMLElement>() {
                    element.Focus(cx, &options);
                } else if let Some(element) = element.downcast::<SVGElement>() {
                    element.Focus(cx, &options);
                } else if let Some(element) = element.downcast::<MathMLElement>() {
                    element.Focus(cx, &options);
                }
                if active.as_deref() != Some(&*element) &&
                    let Some(input) = element.downcast::<HTMLInputElement>()
                {
                    // An input with no text selection, like email or number, refuses.
                    let _ = input.SetSelectionRange(0, 0, None);
                }
            });
            let _ = reply.send(done);
        },
        MiniScriptCommand::Blur { element, reply } => {
            let done = get_known_element(documents, pipeline, element).map(|element| {
                if let Some(element) = element.downcast::<HTMLElement>() {
                    element.Blur(cx);
                }
            });
            let _ = reply.send(done);
        },
    }
}

/// Stylo does not invalidate `:has()` after a DOM change, so a style or layout read of
/// `element`'s document first asks for every element to be restyled.
fn restyle_for_has(element: &Element) {
    let document = element.owner_document();
    if pref!(layout_css_has_selector_enabled) &&
        let Some(root) = document.GetDocumentElement()
    {
        document
            .ensure_pending_restyle(&root)
            .hint
            .insert(RestyleHint::restyle_subtree());
    }
}

/// Dispatches the event a script creates with `new Event(type_, {bubbles: true, composed})`.
fn dispatch(cx: &mut JSContext, target: &Element, type_: Atom, composed: bool) {
    let event = Event::new(
        cx,
        &target.global(),
        type_,
        EventBubbles::Bubbles,
        EventCancelable::NotCancelable,
    );
    event.set_composed(composed);
    let _ = target.upcast::<EventTarget>().DispatchEvent(cx, &event);
}

/// What JavaScript's `text.trim()` answers: its white space has U+FEFF, and not U+0085.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}'))
}

/// Whether JavaScript's `Number(text)` is a number.
fn is_number(text: &str) -> bool {
    let text = js_trim(text);
    let digits = |digits: &str, radix| {
        !digits.is_empty() && digits.chars().all(|digit| digit.is_digit(radix))
    };
    match text
        .get(..2)
        .map(|prefix| prefix.to_ascii_lowercase())
        .as_deref()
    {
        Some("0x") => return digits(&text[2..], 16),
        Some("0o") => return digits(&text[2..], 8),
        Some("0b") => return digits(&text[2..], 2),
        _ => {},
    }
    // Rust also parses spellings of infinity and NaN that JavaScript does not.
    text.is_empty() ||
        matches!(text, "Infinity" | "+Infinity" | "-Infinity") ||
        (text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b".eE+-".contains(&byte)) &&
            text.parse::<f64>().is_ok())
}

fn prepare_fill(cx: &mut JSContext, element: &Element, value: &str) -> Result<bool, String> {
    let input = element.downcast::<HTMLInputElement>();
    let textarea = element.downcast::<HTMLTextAreaElement>();
    let Some(html_element) = element
        .downcast::<HTMLElement>()
        .filter(|_| input.is_some() || textarea.is_some())
    else {
        return Err("Element is not an <input> or <textarea> element".into());
    };
    let focus = FocusOptions {
        preventScroll: false,
    };
    restyle_for_has(element);
    if let Some(input) = input {
        let type_ = String::from(input.Type());
        if [
            "color",
            "date",
            "time",
            "datetime-local",
            "month",
            "range",
            "week",
        ]
        .contains(&type_.as_str())
        {
            let value = js_trim(value);
            html_element.Focus(cx, &focus);
            let _ = input.SetValue(cx, value.into());
            if input.Value() != value {
                return Err("Malformed value".into());
            }
            dispatch(cx, element, Atom::from("input"), true);
            dispatch(cx, element, Atom::from("change"), false);
            return Ok(false);
        }
        if ![
            "text", "email", "number", "password", "search", "tel", "url",
        ]
        .contains(&type_.as_str())
        {
            return Err(format!(r#"Input of type "{type_}" cannot be filled"#));
        }
        if type_ == "number" && !is_number(value) {
            return Err("Cannot type text into input[type=number]".into());
        }
    }
    if element.is_actually_disabled() || element.has_attribute(&local_name!("readonly")) {
        return Err("Element is not editable".into());
    }
    // The engine edits only a rendered control.
    if element.upcast::<Node>().border_boxes(cx).is_empty() {
        return Err("Element is not visible".into());
    }
    html_element.Focus(cx, &focus);
    if let Some(input) = input {
        input.Select(cx);
    } else if let Some(textarea) = textarea {
        let end = textarea.Value().str().encode_utf16().count() as u32;
        let _ = textarea.SetSelectionRange(0, end, None);
    }
    Ok(true)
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
