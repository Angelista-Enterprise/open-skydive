//! `fill`: many fields of a form in one call. A small local model does one action a turn whatever the prompt says, so a
//! form of 11 fields took it 26 turns (hard round, 2026-12-26). Each field runs as the click, cmd+a and type_text that the
//! model would have called, through the same gates (`Agent::act`). It fills boxes and ticks options: it presses no button.

use super::{Agent, After};
use crate::ax::{self, Element};
use crate::llm::{ToolCall, ToolSpec};
use serde_json::{json, Value};

pub const NAME: &str = "fill";

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME,
        description: "Fill in fields of the newest list, all in one call: use it for every form, not click and type_text. Give each text box its id and the whole text it must hold (it replaces what is there); give a checkbox or an option only its id, to switch it. It presses no button.",
        parameters: json!({"type": "object", "properties": {
            "fields": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "integer"},
                "text": {"type": "string"}
            }, "required": ["id"]}}
        }, "required": ["fields"]}),
    }
}

/// Whether `e` still stands where the model saw it, by its name and place (what a box or an option holds may change).
fn still_there(e: &Element, now: &[Element]) -> bool {
    let name = |e: &Element| ax::state_of(&e.label).0.to_string();
    now.iter().any(|n| n.role == e.role && ax::same_frame(n.frame, e.frame) && name(n) == name(e))
}

/// The calls of each field, with the field. An error when one of them is no field: then nothing runs.
fn steps(call: &ToolCall, listed: &[Element]) -> Result<Vec<(Element, Vec<ToolCall>)>, String> {
    // A small model gives the list as text now and then.
    let fields = match &call.args["fields"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    let fields = fields.as_array().filter(|f| !f.is_empty()).ok_or("error: give fields, a list of {id, text}")?;
    let one = |name: &str, args: Value| ToolCall { name: name.into(), args, ..call.clone() };
    fields
        .iter()
        .map(|f| {
            let id = f["id"].as_u64().or_else(|| f["id"].as_str()?.trim().trim_matches(['[', ']']).parse().ok());
            let e = id.and_then(|n| listed.get((n as usize).checked_sub(1)?)).ok_or_else(|| format!("error: no control {} in the newest list; nothing was filled", f["id"]))?;
            let click = one("click", json!({"id": id, "target": e.label, "sensitive": false}));
            let text = match &f["text"] {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            let calls = match (e.role.as_str(), text) {
                (r, Some(t)) if ax::takes_text(r) => {
                    let all = one("key", json!({"combo": "cmd+a", "sensitive": false}));
                    vec![click, all, one("type_text", json!({"text": t, "sensitive": false}))]
                }
                (r, None) if ax::takes_text(r) => return Err(format!("error: {} needs a text; nothing was filled", e.describe())),
                ("AXCheckBox" | "AXSwitch" | "AXToggle" | "AXRadioButton", _) => vec![click],
                _ => return Err(format!("error: {} is no text box, checkbox or option: use click for it; nothing was filled", e.describe())),
            };
            Ok((e.clone(), calls))
        })
        .collect()
}

impl Agent {
    /// Field by field. After a refusal, a no, a question to the owner, a stop or a page that moved the rest does not run: it
    /// was planned before that.
    pub(super) fn fill(&mut self, call: &ToolCall) -> (String, After) {
        let fields = match steps(call, &self.listed) {
            Ok(f) => f,
            Err(e) => return (e, After::Continue),
        };
        let count = fields.len();
        let mut said = Vec::new();
        for (n, (field, calls)) in fields.into_iter().enumerate() {
            let name = field.describe();
            if self.shared.stop_requested() {
                return ("stopped".into(), After::Interrupt);
            }
            // Each call before this one read the screen again (`answered`).
            if n > 0 && !self.seen.as_ref().is_some_and(|s| still_there(&field, &s.list)) {
                said.push(format!("The page moved: {name} and what comes after it is not filled yet. Use the newest list for it."));
                return (said.join("\n"), After::Continue);
            }
            for c in calls {
                let (r, after) = self.act(&c, false);
                let refused = crate::answer::refused(crate::answer::detail(&r)) || r.starts_with(crate::answer::NOT_RUN);
                if refused || self.confirmed || after != After::Continue {
                    said.push(format!("{name}: {r}"));
                    if n + 1 < count {
                        said.push(format!("The {} fields after it are not filled yet.", count - n - 1));
                    }
                    return (said.join("\n"), after);
                }
            }
            said.push(format!("filled {name}"));
        }
        (format!("ok; {}. The next list shows what they hold.", said.join("; ")), After::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str) -> Element {
        Element { role: role.into(), label: label.into(), frame: (10.0, 10.0, 20.0, 10.0) }
    }

    fn plan(fields: Value) -> Result<Vec<Vec<String>>, String> {
        let listed = [el("AXTextField", "Width"), el("AXCheckBox", "Gift wrap: off"), el("AXButton", "Send")];
        let call = ToolCall { id: "c".into(), name: NAME.into(), args: json!({"fields": fields}) };
        steps(&call, &listed).map(|f| f.into_iter().map(|(_, c)| c.into_iter().map(|c| c.name).collect()).collect())
    }

    #[test]
    fn a_field_that_moved_is_not_the_same_place() {
        let at = |label: &str, y: f64| Element { frame: (10.0, y, 200.0, 20.0), ..el("AXTextField", label) };
        assert!(still_there(&at("Width", 50.0), &[at("Name: Tulip", 20.0), at("Width", 50.0)]));
        // A row came in above it: another field stands there now.
        assert!(!still_there(&at("Width", 50.0), &[at("Name: Tulip", 50.0), at("Width", 80.0)]));
        assert!(!still_there(&at("Width", 50.0), &[]));
    }

    #[test]
    fn a_form_is_boxes_and_options_and_never_a_button() {
        let typed = ["click", "key", "type_text"].map(String::from).to_vec();
        assert_eq!(plan(json!([{"id": 1, "text": 240}, {"id": 2}])).unwrap(), [typed.clone(), vec!["click".into()]]);
        assert_eq!(plan(json!("[{\"id\": \"1\", \"text\": \"a\"}]")).unwrap(), [typed]);
        // One bad field and none of them runs.
        for bad in [json!([{"id": 1, "text": "a"}, {"id": 3}]), json!([{"id": 9}]), json!([{"id": 0}]), json!([{"id": 1}]), json!([]), json!(null)] {
            assert!(plan(bad.clone()).unwrap_err().starts_with("error: "), "{bad}");
        }
    }
}
