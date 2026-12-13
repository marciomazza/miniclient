/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ffi::CStr;
use std::sync::atomic::Ordering::Relaxed;

use embedder_traits::{MINI_HOOKS, MiniHooks, MiniScriptCommand, Thrown};
use html5ever::local_name;
use js::context::JSContext;
use js::conversions::{ConversionResult, FromJSValConvertible, ToJSValConvertible};
use js::error::throw_type_error;
use js::jsapi::{
    CallArgs, CurrentGlobalOrNull, JSContext as RawJSContext, JSObject, RTPCallerTypeToken,
    SetReduceMicrosecondTimePrecisionCallback,
};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use js::rust::wrappers2::{
    JS_ClearPendingException, JS_GetPendingException, JS_NewPlainObject, JS_ParseJSON,
};
use js::rust::{HandleValue, MutableHandleValue};
use script_bindings::codegen::GenericBindings::ShadowRootBinding::ShadowRootMethods;
use script_bindings::js::{JS_DefineProperty, JS_GetProperty, PropertyFlags};
use script_bindings::reflector::DomObject;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, WebViewId};
use servo_config::pref;
use style::animation::{AnimationState as StyloState, KeyframesIterationState};
use style::invalidation::element::restyle_hints::RestyleHint;
use stylo_atoms::Atom;
use time::Duration;
use webdriver::error::ErrorStatus;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::EventBinding::{EventInit, EventMethods};
use crate::dom::bindings::codegen::Bindings::EventTargetBinding::EventTargetMethods;
use crate::dom::bindings::codegen::Bindings::FocusEventBinding::{
    FocusEventInit, FocusEventMethods,
};
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLFormElementBinding::HTMLFormElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLInputElementBinding::HTMLInputElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLOptionElementBinding::HTMLOptionElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLOrSVGOrMathMLElementBinding::FocusOptions;
use crate::dom::bindings::codegen::Bindings::HTMLSelectElementBinding::HTMLSelectElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLTextAreaElementBinding::HTMLTextAreaElementMethods;
use crate::dom::bindings::codegen::Bindings::InputEventBinding::{
    InputEventInit, InputEventMethods,
};
use crate::dom::bindings::codegen::Bindings::KeyboardEventBinding::{
    KeyboardEventInit, KeyboardEventMethods,
};
use crate::dom::bindings::codegen::Bindings::MathMLElementBinding::MathMLElementMethods;
use crate::dom::bindings::codegen::Bindings::MouseEventBinding::{
    MouseEventInit, MouseEventMethods,
};
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGElementBinding::SVGElementMethods;
use crate::dom::bindings::codegen::Bindings::SubmitEventBinding::{
    SubmitEventInit, SubmitEventMethods,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, Fallible, throw_dom_exception};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::trace::RootedTraceableBox;
use crate::dom::element::Element;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::types::{
    Document, FocusEvent, HTMLFormElement, HTMLSelectElement, InputEvent, KeyboardEvent,
    MathMLElement, MouseEvent, SVGElement, SubmitEvent, Window,
};
use crate::event_loop::document_collection::DocumentCollection;
use crate::event_loop::script_thread::{ScriptThread, with_script_thread};
use crate::event_loop::webdriver_handlers::get_known_element;
use crate::realms::enter_auto_realm;

/// Runs `command` on the document of `pipeline`. The embedder may have stopped waiting for the
/// answer, so one that reaches nobody is dropped.
pub(crate) fn handle(
    cx: &mut JSContext,
    documents: &DocumentCollection,
    pipeline: PipelineId,
    command: MiniScriptCommand,
) {
    match command {
        MiniScriptCommand::GetUrl { reply } => {
            let url = documents
                .find_document(pipeline)
                .map(|document| document.url().into_string())
                .ok_or(ErrorStatus::NoSuchWindow);
            let _ = reply.send(url);
        },
        MiniScriptCommand::CallWithLoadsPending { function, reply } => {
            let answer = documents
                .find_document(pipeline)
                .ok_or(ErrorStatus::NoSuchWindow)
                .and_then(|document| {
                    let blocked = document.loader().is_blocked();
                    let window = document.window();
                    let mut realm = enter_auto_realm(cx, &*window);
                    let cx = &mut realm.current_realm();
                    rooted!(&in(cx) let mut value = UndefinedValue());
                    window
                        .as_global_scope()
                        .evaluate_js_on_global(
                            cx,
                            format!("({function})({blocked})").into(),
                            "",
                            None,
                            Some(value.handle_mut()),
                        )
                        .ok()
                        .filter(|()| value.is_number())
                        .map(|()| (blocked, value.to_number()))
                        .ok_or(ErrorStatus::JavascriptError)
                });
            let _ = reply.send(answer);
        },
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
        MiniScriptCommand::SelectOptions {
            element,
            values,
            reply,
        } => {
            let selected = get_known_element(documents, pipeline, element)
                .map(|element| select_options(cx, &element, values));
            let _ = reply.send(selected);
        },
        MiniScriptCommand::DispatchEvent {
            element,
            event,
            init,
            reply,
        } => {
            let done = get_known_element(documents, pipeline, element)
                .map(|element| dispatch_event(cx, &element, &event, &init));
            let _ = reply.send(done);
        },
        MiniScriptCommand::RequestSubmit { element, reply } => {
            let done = get_known_element(documents, pipeline, element).and_then(|form| {
                let form = form
                    .downcast::<HTMLFormElement>()
                    .ok_or(ErrorStatus::InvalidArgument)?;
                Ok(form.RequestSubmit(cx, None).map_err(|error| {
                    let window = form.owner_window();
                    let mut realm = enter_auto_realm(cx, &*window);
                    thrown(&mut realm.current_realm(), window.upcast(), error)
                }))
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

fn select_options(
    cx: &mut JSContext,
    element: &Element,
    mut remaining: Vec<String>,
) -> Result<Vec<String>, String> {
    let Some(select) = element.downcast::<HTMLSelectElement>() else {
        return Err("Element is not a <select> element".into());
    };
    if element.is_actually_disabled() {
        return Err("Element is not enabled".into());
    }
    let multiple = element.has_attribute(&local_name!("multiple"));
    let mut picked = Vec::new();
    for option in select.list_of_options(cx.no_gc()) {
        let (value, label) = (option.Value(), option.Label());
        let matches = |wanted: &String| value == *wanted || label == *wanted;
        if !remaining.iter().any(matches) {
            continue;
        }
        if option.upcast::<Element>().is_actually_disabled() {
            return Err("Option being selected is not enabled".into());
        }
        picked.push(DomRoot::from_ref(&**option));
        // A select that takes one option keeps the first that matches.
        remaining.retain(|wanted| multiple && !matches(wanted));
        if remaining.is_empty() {
            break;
        }
    }
    if !remaining.is_empty() {
        return Err(format!("Options not found: {}", remaining.join(", ")));
    }
    select.SetSelectedIndex(cx, -1);
    for option in &picked {
        option.SetSelected(cx, true);
    }
    // Not trusted: the engine fires trusted ones only from its own select popup.
    dispatch(cx, element, Atom::from("input"), true);
    dispatch(cx, element, Atom::from("change"), false);
    Ok(picked
        .iter()
        .map(|option| String::from(option.Value()))
        .collect())
}

/// What `String(value)` answers, or nothing where that throws.
#[expect(unsafe_code)]
fn string(cx: &mut JSContext, value: HandleValue) -> Option<String> {
    let text = match USVString::from_jsval(cx, value, ()) {
        Ok(ConversionResult::Success(USVString(text))) => Some(text),
        _ => None,
    };
    // SAFETY: Clearing is sound with or without an exception pending.
    unsafe { JS_ClearPendingException(cx) };
    text
}

/// The member `name` of `value`, if a string. A getter that throws leaves nothing pending.
#[expect(unsafe_code)]
fn string_member(cx: &mut JSContext, value: HandleValue, name: &CStr) -> Option<String> {
    if !value.is_object() {
        return None;
    }
    rooted!(&in(cx) let object = value.to_object());
    rooted!(&in(cx) let mut member = UndefinedValue());
    let read = JS_GetProperty(cx, object.handle(), name, member.handle_mut());
    // SAFETY: Clearing is sound with or without an exception pending.
    unsafe { JS_ClearPendingException(cx) };
    (read && member.is_string())
        .then(|| string(cx, member.handle()))
        .flatten()
}

/// The exception pending in the realm of `cx`, which this clears.
#[expect(unsafe_code)]
fn take_exception(cx: &mut JSContext) -> Thrown {
    rooted!(&in(cx) let mut exception = UndefinedValue());
    // SAFETY: `cx` is in the realm the exception was thrown in.
    let pending = unsafe {
        let pending = JS_GetPendingException(cx, exception.handle_mut());
        JS_ClearPendingException(cx);
        pending
    };
    Thrown {
        name: string_member(cx, exception.handle(), c"name"),
        message: string_member(cx, exception.handle(), c"message"),
        text: pending
            .then(|| string(cx, exception.handle()))
            .flatten()
            .unwrap_or_else(|| "uncaught exception".into()),
    }
}

/// What a script gets thrown for `error`.
fn thrown(cx: &mut JSContext, global: &GlobalScope, error: Error) -> Thrown {
    throw_dom_exception(cx, global, error);
    take_exception(cx)
}

/// The dictionary `value` converts to, as the argument of a constructor does.
fn dictionary<T: FromJSValConvertible<Config = ()>>(
    cx: &mut JSContext,
    value: HandleValue,
) -> Result<T, Thrown> {
    match T::from_jsval(cx, value, ()) {
        Ok(ConversionResult::Success(dictionary)) => Ok(dictionary),
        Ok(ConversionResult::Failure(message)) => {
            let message = message.to_string_lossy();
            Err(Thrown {
                name: Some("TypeError".into()),
                text: format!("TypeError: {message}"),
                message: Some(message.into_owned()),
            })
        },
        Err(()) => Err(take_exception(cx)),
    }
}

#[expect(unsafe_code)]
fn dispatch_event(
    cx: &mut JSContext,
    element: &Element,
    type_: &str,
    init: &str,
) -> Result<(), Thrown> {
    let window = element.owner_window();
    let mut realm = enter_auto_realm(cx, &*window);
    let cx = &mut realm.current_realm();
    let json: Vec<u16> = init.encode_utf16().collect();
    rooted!(&in(cx) let mut init = UndefinedValue());
    // SAFETY: `json` outlives the call, which reads that many code units of it.
    if !unsafe { JS_ParseJSON(cx, json.as_ptr(), json.len() as u32, init.handle_mut()) } {
        return Err(take_exception(cx));
    }
    let init = init.handle();
    let name = DOMString::from(type_);
    // A constructor sees the members of its own class only, such as `key` on a keyboard event.
    let event: Fallible<DomRoot<Event>> = match type_ {
        "click" | "dblclick" | "mousedown" | "mouseup" | "mousemove" | "mouseover" |
        "mouseout" | "mouseenter" | "mouseleave" => {
            let init: RootedTraceableBox<MouseEventInit> = dictionary(cx, init)?;
            MouseEvent::Constructor(cx, &window, None, name, &init).map(DomRoot::upcast)
        },
        "keydown" | "keyup" | "keypress" => {
            let init: RootedTraceableBox<KeyboardEventInit> = dictionary(cx, init)?;
            KeyboardEvent::Constructor(cx, &window, None, name, &init).map(DomRoot::upcast)
        },
        "focus" | "blur" => {
            let init: RootedTraceableBox<FocusEventInit> = dictionary(cx, init)?;
            FocusEvent::Constructor(cx, &window, None, name, &init).map(DomRoot::upcast)
        },
        "input" => {
            let init: RootedTraceableBox<InputEventInit> = dictionary(cx, init)?;
            InputEvent::Constructor(cx, &window, None, name, &init).map(DomRoot::upcast)
        },
        "submit" => {
            let init: RootedTraceableBox<SubmitEventInit> = dictionary(cx, init)?;
            Ok(DomRoot::upcast(SubmitEvent::Constructor(
                cx, &window, None, name, &init,
            )))
        },
        _ => {
            let init: EventInit = dictionary(cx, init)?;
            Event::Constructor(cx, window.upcast(), None, name, &init)
        },
    };
    let event = event.map_err(|error| thrown(cx, window.upcast(), error))?;
    let _ = element.upcast::<EventTarget>().DispatchEvent(cx, &event);
    Ok(())
}

/// Gives the user scripts about to run the global `__miniNative`, mini's natives, which its script
/// takes off the global before the page's own run. On failure the global stays unset, with no
/// exception left pending.
#[expect(unsafe_code)]
pub(crate) fn define_native(cx: &mut JSContext, global: &GlobalScope) {
    if MINI_HOOKS.get().is_none() {
        return;
    }
    // SAFETY: `cx` is in the realm of `global`, where the object is created.
    rooted!(&in(cx) let native = unsafe { JS_NewPlainObject(cx) });
    let functions: [(&CStr, fn(&mut JSContext) -> *mut JSObject); 6] = [
        (c"notify", |cx| {
            crate::native_raw_obj_fn!(cx, notify, c"notify", 0, 0)
        }),
        (c"call", |cx| {
            crate::native_raw_obj_fn!(cx, call, c"call", 2, 0)
        }),
        (c"names", |cx| {
            crate::native_raw_obj_fn!(cx, names, c"names", 0, 0)
        }),
        (c"animations", |cx| {
            crate::native_raw_obj_fn!(cx, animations, c"animations", 1, 0)
        }),
        (c"timers", |cx| {
            crate::native_raw_obj_fn!(cx, timers, c"timers", 1, 0)
        }),
        (c"advanceClock", |cx| {
            crate::native_raw_obj_fn!(cx, advance_clock, c"advanceClock", 2, 0)
        }),
    ];
    // Each function is rooted before the next allocation, which may collect garbage.
    let defined = !native.is_null() &&
        functions.into_iter().all(|(name, new)| {
            let function = new(cx);
            rooted!(&in(cx) let value = ObjectValue(function));
            JS_DefineProperty(
                cx,
                native.handle(),
                name,
                value.handle(),
                PropertyFlags::empty(),
            )
        }) &&
        {
            rooted!(&in(cx) let value = ObjectValue(native.get()));
            let flags = PropertyFlags::CONFIGURABLE | PropertyFlags::WRITABLE;
            let global = global.reflector().get_jsobject();
            JS_DefineProperty(cx, global, c"__miniNative", value.handle(), flags)
        };
    if !defined {
        // SAFETY: Clearing is sound with or without an exception pending.
        unsafe { JS_ClearPendingException(cx) };
    }
}

/// The embedder's hooks and the page whose script runs in `global`, or none for a frame's
/// document unless `frames`.
fn hooks(global: &GlobalScope, frames: bool) -> Option<(&'static MiniHooks, WebViewId)> {
    let top_level = global
        .downcast::<Window>()
        .is_some_and(Window::is_top_level);
    if !(frames || top_level) {
        return None;
    }
    Some((MINI_HOOKS.get()?, global.webview_id()?))
}

fn notify(_cx: &mut JSContext, args: CallArgs) -> bool {
    let global = GlobalScope::current();
    if let Some((hooks, page)) = global.and_then(|global| hooks(&global, true)) {
        (hooks.notify)(page);
    }
    args.rval().set(UndefinedValue());
    true
}

/// Wakes the waits on the page `global` belongs to, for progress that fires no event to wake
/// them, such as the end of a CSS image load.
pub(crate) fn wake(global: &GlobalScope) {
    if let Some((hooks, page)) = hooks(global, true) {
        (hooks.notify)(page);
    }
}

/// Throws for a native called outside a window, where mini's script never calls it.
fn not_in_a_window(cx: &mut JSContext) -> bool {
    throw_type_error(cx, c"mini's natives run in a window only");
    false
}

/// Rust functions serve the top-level document only, as a frame may be another site's.
#[expect(unsafe_code)]
fn call(cx: &mut JSContext, args: CallArgs) -> bool {
    // SAFETY: the arguments and return value are rooted by the call.
    let (name, json, rval) = unsafe {
        (
            HandleValue::from_raw(args.get(0)),
            HandleValue::from_raw(args.get(1)),
            MutableHandleValue::from_raw(args.rval()),
        )
    };
    let Some(global) = GlobalScope::current() else {
        return not_in_a_window(cx);
    };
    let answer = match (hooks(&global, false), string(cx, name), string(cx, json)) {
        (Some((hooks, page)), Some(name), Some(json)) => (hooks.call)(page, &name, &json),
        (None, ..) => Err("this document has no Rust functions".into()),
        _ => Err("a Rust call takes a name and JSON arguments".into()),
    };
    match answer {
        Ok(answer) => {
            answer.to_jsval(cx, rval);
            true
        },
        Err(message) => {
            throw_dom_exception(cx, &global, Error::Operation(Some(message)));
            false
        },
    }
}

#[expect(unsafe_code)]
fn names(cx: &mut JSContext, args: CallArgs) -> bool {
    let global = GlobalScope::current();
    let names = match global.and_then(|global| hooks(&global, false)) {
        Some((hooks, page)) => (hooks.names)(page),
        None => Vec::new(),
    };
    // SAFETY: the return value is rooted by the call.
    names.to_jsval(cx, unsafe { MutableHandleValue::from_raw(args.rval()) });
    true
}

/// Answers `[held, next, events]` for the calling document, in ms like `short`: its finite CSS
/// animations and transitions of at most `short` with delay, the time until the first one ends or
/// -1, and its pending animation events. Flushes style, and may ask for a rendering update.
#[expect(unsafe_code)]
fn animations(cx: &mut JSContext, args: CallArgs) -> bool {
    // SAFETY: the argument and return value are rooted by the call.
    let (short, rval) = unsafe {
        (
            HandleValue::from_raw(args.get(0)),
            MutableHandleValue::from_raw(args.rval()),
        )
    };
    let short = if short.is_number() {
        short.to_number() / 1000.
    } else {
        0.
    };
    let Some(window) = calling_window() else {
        return not_in_a_window(cx);
    };
    let window = &*window;
    let document = window.Document();
    let timeline = document.Timeline();
    // Style changes not yet applied may start transitions or animations. They start at the
    // timeline's time, so it is brought to the present first, as the next frame would.
    if document.restyle_reason(cx.no_gc()).needs_restyle() {
        update_timeline(&document);
        window.reflow_for_non_flushing_update_the_rendering_queries(cx);
    }
    let now = timeline.now(window).as_seconds_f64();
    let manager = document.animation_manager();
    let mut held = 0.;
    let mut next = f64::INFINITY;
    let mut finite = |end: f64, length: f64| {
        next = next.min(end - now);
        if length <= short {
            held += 1.;
        }
    };
    for set in manager.sets().sets.read().values() {
        for animation in &set.animations {
            let KeyframesIterationState::Finite(current, max) = animation.iteration_state else {
                continue;
            };
            if matches!(animation.state, StyloState::Pending | StyloState::Running) {
                let end = animation.started_at + animation.duration * (max - current);
                finite(end, animation.delay + animation.duration * max);
            }
        }
        for transition in &set.transitions {
            if matches!(transition.state, StyloState::Pending | StyloState::Running) {
                let duration = transition.property_animation.duration;
                finite(
                    transition.start_time + duration,
                    transition.delay + duration,
                );
            }
        }
    }
    let next = if next.is_finite() {
        (next * 1000.).max(0.)
    } else {
        -1.
    };
    let events = manager.pending_event_count() as f64;
    render_soon_for_events(&document);
    vec![held, next, events].to_jsval(cx, rval);
    true
}

/// Answers `[held, next, hurried]` for the calling document's JS timers, in ms like `short`: its
/// timeouts of at most `short`, the time until its first timer is due or -1, and how many timers
/// a clock advance made due are yet to run. A frame's timers follow the clock without weighing in.
#[expect(unsafe_code)]
fn timers(cx: &mut JSContext, args: CallArgs) -> bool {
    // SAFETY: the argument and return value are rooted by the call.
    let (short, rval) = unsafe {
        (
            HandleValue::from_raw(args.get(0)),
            MutableHandleValue::from_raw(args.rval()),
        )
    };
    let Some(window) = calling_window() else {
        return not_in_a_window(cx);
    };
    let short = if short.is_number() {
        short.to_number()
    } else {
        0.
    };
    let short = std::time::Duration::try_from_secs_f64(short.max(0.) / 1000.)
        .unwrap_or(std::time::Duration::MAX);
    let (held, next, hurried) = window.with_timers(|timers| timers.mini_summary(short));
    let next = next.map_or(-1., |next| next.as_secs_f64() * 1000.);
    vec![held as f64, next, hurried as f64].to_jsval(cx, rval);
    true
}

/// The fully active documents of `window`'s page that run on this thread, frames included, by
/// when their first JS timer is due.
fn page_documents(window: &Window) -> Vec<DomRoot<Document>> {
    let page = window.webview_id();
    let ids = with_script_thread(|thread| thread.get_fully_active_document_ids());
    let mut documents: Vec<_> = ids
        .into_iter()
        .filter_map(ScriptThread::find_document)
        .filter(|document| document.window().webview_id() == page)
        .collect();
    documents.sort_by_cached_key(|document| {
        let (_, next, _) =
            (document.window()).with_timers(|timers| timers.mini_summary(Default::default()));
        next.unwrap_or(std::time::Duration::MAX)
    });
    documents
}

/// How far the virtual clock of the page `global` belongs to runs ahead of real time. Its frames
/// and workers share it.
pub(crate) fn page_clock(global: &GlobalScope) -> Duration {
    global.mini_clock().map_or(Duration::ZERO, |clock| {
        Duration::milliseconds(clock.load(Relaxed) as i64)
    })
}

/// What the page clock gained since `global`'s document began, which its `performance.now()`
/// and event times count along with real time. A worker keeps real time there.
pub(crate) fn clock_gained(global: &GlobalScope) -> Duration {
    match global.is::<Window>() {
        true => page_clock(global) - clock_origin(global),
        false => Duration::ZERO,
    }
}

/// How far the page clock had run ahead when `global`'s document began, which its
/// `performance.timeOrigin` counts so that it plus `performance.now()` keeps up with `Date`.
pub(crate) fn clock_origin(global: &GlobalScope) -> Duration {
    global
        .downcast::<Window>()
        .map_or(Duration::ZERO, |window| {
            window.Document().Timeline().clock_origin()
        })
}

/// The current high resolution time of `global`, on the clock its `performance.now()` reads.
pub(crate) fn now(global: &GlobalScope) -> CrossProcessInstant {
    CrossProcessInstant::now() + clock_gained(global)
}

/// Has `Date` read the page's virtual clock in every realm, from the first page on.
#[expect(unsafe_code)]
pub(crate) fn install_date_clock() {
    // SAFETY: every realm gets a caller type as it is created, as the callback requires. A panic
    // in the callback aborts the process, as it cannot unwind into SpiderMonkey.
    unsafe { SetReduceMicrosecondTimePrecisionCallback(Some(date_now)) };
}

/// Gives `Date` the virtual clock of its page. SpiderMonkey calls this for each read of the
/// current time, in the realm reading it.
#[expect(unsafe_code)]
unsafe extern "C" fn date_now(now: f64, _: RTPCallerTypeToken, cx: *mut RawJSContext) -> f64 {
    // SAFETY: SpiderMonkey passes the context the `Date` runs in.
    let global = unsafe { CurrentGlobalOrNull(cx) };
    if global.is_null() {
        return now;
    }
    // SAFETY: a realm's global is a live global object.
    let global = unsafe { GlobalScope::from_object(global) };
    now + page_clock(&global).whole_microseconds() as f64
}

/// Runs the page's virtual clock ahead by whole `ms`, from its top-level document only, and
/// brings that document's animations along at once, as Servo's own testing clock does. Their
/// events wait for the next frame, or only for this task to end when `render` is true.
#[expect(unsafe_code)]
fn advance_clock(cx: &mut JSContext, args: CallArgs) -> bool {
    // SAFETY: the arguments are rooted by the call.
    let (ms, render) = unsafe {
        (
            HandleValue::from_raw(args.get(0)),
            HandleValue::from_raw(args.get(1)),
        )
    };
    let Some(window) = calling_window() else {
        return not_in_a_window(cx);
    };
    let ms = if ms.is_number() { ms.to_number() } else { 0. };
    if let Some(clock) = window
        .as_global_scope()
        .mini_clock()
        .filter(|_| window.is_top_level()) &&
        ms.is_finite()
    {
        let ms = ms.max(0.) as u64;
        clock.fetch_add(ms, Relaxed);
        // Same-site frames run on this thread, so their timers follow too, due ones in due order.
        let by = std::time::Duration::from_millis(ms);
        for document in page_documents(&window) {
            document
                .window()
                .with_timers(|timers| timers.mini_advance(by));
        }
        let document = window.Document();
        update_timeline(&document);
        let now = document.current_animation_timeline_value();
        (document.animation_manager()).update_for_new_timeline_value(&window, now);
        document.maybe_mark_animating_nodes_as_dirty(cx.no_gc());
        if render.is_boolean() && render.to_boolean() {
            render_soon_for_events(&document);
        }
    }
    args.rval().set(UndefinedValue());
    true
}

/// The calling window, which every function mini's script calls runs in.
fn calling_window() -> Option<DomRoot<Window>> {
    DomRoot::downcast(GlobalScope::current()?)
}

/// Brings `document`'s timeline to the present, as the next frame would, unless Servo's testing
/// clock drives it.
fn update_timeline(document: &Document) {
    if !pref!(layout_animations_test_enabled) {
        document.Timeline().update(document.window());
    }
}

/// Has the rendering updated right after the current task, not at the next frame, when that
/// dispatches animation events a settle waits on.
fn render_soon_for_events(document: &Document) {
    if document.animation_manager().pending_event_count() > 0 {
        with_script_thread(|script_thread| script_thread.set_needs_rendering_update());
    }
}
