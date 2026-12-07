//! The collaboration bridge: the changes this session makes, on their way to the page that
//! frames GridCraft.
//!
//! A session with an op sink sends every change it makes as an op
//! ([`gridcraft_engine::OpRecord`]). The page that frames GridCraft (`?host=parent`) passes
//! those ops on to the other machines it serves. The page is told about the changes the
//! collaboration cannot carry as well ([`gridcraft_engine::OpWarning`]), so it can send the
//! whole file again instead of an op that would leave the other machines with a different
//! workbook.
//!
//! The messages go to the parent page on the origin the app is served from, never to any
//! origin: the host crate admits only a same-origin parent, and a parent that navigated
//! elsewhere must not read the ops.
//!
//! The message building is kept apart from the posting, so what the page receives can be
//! checked without a browser.

use gridcraft_engine::{OpRecord, OpWarning};
use serde_json::{Value as Json, json};

/// The message that carries one op to the parent page.
pub fn op_message(op: &OpRecord) -> Json {
    json!({"type": "gridcraft:op", "op": op})
}

/// The message that tells the parent page about a change the collaboration cannot carry.
pub fn unsupported_message(warning: &OpWarning) -> Json {
    json!({"type": "gridcraft:unsupported", "id": warning.id, "reason": warning.reason})
}

/// The parent page the changes go to, and the origin it is on.
#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub struct OpTarget {
    parent: web_sys::Window,
    origin: String,
}

#[cfg(target_arch = "wasm32")]
impl OpTarget {
    /// The parent page `parent`, on `origin`.
    pub fn new(parent: web_sys::Window, origin: String) -> Self {
        Self { parent, origin }
    }

    /// Sends `message` to the parent page, on the origin the parent was found on. A message
    /// that cannot be sent is reported, never dropped silently: the page would wait for a
    /// change that never comes.
    pub fn post(&self, message: &Json) -> Result<(), String> {
        let payload = to_js(message).map_err(|e| format!("{e:?}"))?;
        self.parent.post_message(&payload, &self.origin).map_err(|e| format!("{e:?}"))
    }
}

/// Registers the sinks that send this session's changes to the parent page.
///
/// A session without them keeps its changes to itself, as it did before.
#[cfg(target_arch = "wasm32")]
pub fn connect(session: &mut gridcraft_engine::Session, target: OpTarget) {
    let ops = target.clone();
    let sink: gridcraft_engine::OpSink = Box::new(move |op| {
        let message = op_message(&op);
        // A message that cannot be sent is reported, never dropped silently: the page would
        // wait for a change that never comes, and the session has to know that it is behind.
        ops.post(&message).map_err(|e| {
            log::error!("couldn't send the op to the page: {e}");
            e
        })
    });
    session.set_op_sink(Some(sink));
    let warnings = target;
    let sink: gridcraft_engine::OpWarningSink = Box::new(move |warning| {
        let message = unsupported_message(&warning);
        if let Err(e) = warnings.post(&message) {
            log::error!("couldn't send the warning to the page: {e}");
        }
    });
    session.set_op_warning_sink(Some(sink));
}

/// A JSON value as the browser's own value, so the page reads the op as an object rather
/// than as text.
#[cfg(target_arch = "wasm32")]
fn to_js(value: &Json) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    Ok(match value {
        Json::Null => wasm_bindgen::JsValue::NULL,
        Json::Bool(b) => wasm_bindgen::JsValue::from_bool(*b),
        Json::Number(n) => wasm_bindgen::JsValue::from_f64(n.as_f64().unwrap_or(f64::NAN)),
        Json::String(s) => wasm_bindgen::JsValue::from_str(s),
        Json::Array(items) => {
            let array = js_sys::Array::new();
            for item in items {
                let _ = array.push(&to_js(item)?);
            }
            array.into()
        }
        Json::Object(fields) => {
            let object = js_sys::Object::new();
            for (key, item) in fields {
                js_sys::Reflect::set(&object, &wasm_bindgen::JsValue::from_str(key), &to_js(item)?)?;
            }
            object.into()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn op() -> OpRecord {
        OpRecord {
            seq: 3,
            id: "cell.set".into(),
            params: json!({"cell": "A1", "input": "hello", "sheet": "Sheet1"}),
            sheet: "Sheet1".into(),
            doc: Some(7),
        }
    }

    #[test]
    fn an_op_message_carries_the_op_and_says_what_it_is() {
        let message = op_message(&op());
        assert_eq!(message["type"], json!("gridcraft:op"), "the page tells the messages apart by their type");
        let op = &message["op"];
        assert_eq!(op["seq"], json!(3), "the op keeps the count the sending session gave it");
        assert_eq!(op["id"], json!("cell.set"));
        assert_eq!(op["sheet"], json!("Sheet1"));
        assert_eq!(op["doc"], json!(7), "the document the change was made in");
        assert_eq!(op["params"]["cell"], json!("A1"), "the parameters travel as they are");
        assert_eq!(op["params"]["input"], json!("hello"));
        assert_eq!(op["params"]["sheet"], json!("Sheet1"), "and name the sheet they work on");
    }

    #[test]
    fn an_op_for_a_session_without_a_document_says_so() {
        let mut op = op();
        op.doc = None;
        let message = op_message(&op);
        assert_eq!(message["op"]["doc"], Json::Null, "no document, no document to name");
        assert_eq!(message["op"]["id"], json!("cell.set"), "the rest of the op is unchanged");
    }

    #[test]
    fn a_warning_message_says_which_command_and_why() {
        let warning = OpWarning {
            id: "edit.paste".into(),
            reason: "`edit.paste` pastes what is on this machine's clipboard: the other machines need the whole file again.".into(),
        };
        let message = unsupported_message(&warning);
        assert_eq!(message["type"], json!("gridcraft:unsupported"));
        assert_eq!(message["id"], json!("edit.paste"), "the page knows which command it was");
        assert!(
            message["reason"].as_str().unwrap_or_default().contains("whole file"),
            "the page knows what to do about it: {message}"
        );
        assert!(message.get("op").is_none(), "a warning carries no op");
    }
}
