//! `[behavior] probe`: test hooks on the bridge with no model. `probe_look` is the list a text turn would show the
//! model; `probe_act` runs one tool call as the model's would run (the same reflexes, guards and hands) and answers
//! what the next turn would tell the model. A bench reads the truth itself and compares, so a fault of the eyes or the
//! hands shows in minutes, not after a model wandered for 200 steps (2026-12-21).

use super::{clicked, refusal, After, Agent};
use crate::ax::{self, Element};
use crate::config::CoordinateSpace;
use crate::control::Controller;
use crate::llm::ToolCall;
use crate::textmode::{self, Around};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The turn loop's longest wait for the screen to settle after an action (its default speed).
const SETTLE_MAX: Duration = Duration::from_millis(1500);
/// The call id of a probe's tool call.
const CALL_ID: &str = "probe";

impl Agent {
    pub(super) fn probe(&mut self, req: &Value) -> Value {
        if self.ctl.is_none() {
            match Controller::new(self.shared.clone()) {
                Ok(c) => self.ctl = Some(c),
                Err(e) => return json!({"error": format!("{e:#}. Grant Accessibility permission.")}),
            }
        }
        // No frame: a model point is a share of the screen, so a click by id maps there and back exactly.
        self.coord_space = CoordinateSpace::Normalized1000;
        match req.get("op").and_then(Value::as_str) {
            Some("probe_look") => self.probe_look(),
            Some("probe_act") => self.probe_act(req),
            op => json!({"error": format!("unknown probe op {op:?}")}),
        }
    }

    /// A turn's start: the list and the reflexes' lines, kept as the newest list (what `probe_act` ids refer to).
    fn probe_look(&mut self) -> Value {
        let on = self.cfg().behavior.reflexes;
        self.digits_told = false;
        let reflex = self.reflexes.look(on);
        let listed = self.listed_now();
        let window = ax::screen_key(None);
        self.around = Around::read(window.clone());
        let reply = look_reply(window.as_deref(), crate::apps::front().as_deref(), &listed, &reflex);
        self.listed = listed;
        self.listed_in = window;
        reply
    }

    /// One call as the turn loop runs it, then the next turn's view: its change line, the list, the reflexes' lines.
    fn probe_act(&mut self, req: &Value) -> Value {
        let Some(name) = req.get("tool").and_then(Value::as_str) else {
            return json!({"error": "give the tool, as {\"op\":\"probe_act\",\"tool\":\"click\",\"args\":{\"id\":3}}"});
        };
        let call = ToolCall { id: CALL_ID.into(), name: name.into(), args: req.get("args").cloned().unwrap_or_else(|| json!({})) };
        let on = self.cfg().behavior.reflexes;
        // As `run` does: the hands start where the pointer is, so the reflexes do not take it for the owner's hand.
        if let Some(c) = &self.ctl {
            let (x, y) = c.cursor();
            self.shared.set_agent_pos(x, y);
        }
        self.shared.stop.store(false, Ordering::SeqCst);
        self.shared.takeover.store(false, Ordering::SeqCst);
        self.feed.set_active(true);
        let t = Instant::now();
        let (result, after) = match crate::sentinel::before(&mut self.reflexes, &self.shared, &self.rx, &call, &self.listed) {
            Some((r, end)) => (r, if end { After::Finish } else { After::Interrupt }),
            None => self.execute(&call),
        };
        self.feed.wait_settled(t, SETTLE_MAX);
        self.feed.set_active(false);
        self.shared.set_status(crate::shared::Status::Idle);

        let reflex = self.reflexes.look(on);
        let listed = self.listed_now();
        let window = ax::screen_key(None);
        let around = Around::read(window.clone());
        let refused: Vec<&str> = refusal(&result).then_some(CALL_ID).into_iter().collect();
        let acted = clicked(std::slice::from_ref(&call), &refused, &self.listed);
        let changes = textmode::changes(&self.listed, &listed, &self.around, &around, acted, false);
        let left = self.listed_in.as_deref().filter(|w| window.as_deref() != Some(*w)).and_then(|w| textmode::left(w, &self.listed));
        let mut reply = look_reply(window.as_deref(), crate::apps::front().as_deref(), &listed, &reflex);
        reply["ok"] = json!(!refusal(&result) && after != After::Interrupt);
        reply["result"] = json!(result);
        reply["changes"] = json!(changes);
        reply["left"] = json!(left);
        self.listed = listed;
        self.listed_in = window;
        self.around = around;
        reply
    }
}

/// The list as the model reads it (`text`) and the same controls by id, with the front app and window.
fn look_reply(window: Option<&str>, app: Option<&str>, listed: &[Element], reflex: &[String]) -> Value {
    let controls: Vec<Value> = listed
        .iter()
        .take(textmode::MAX_LISTED)
        .enumerate()
        .map(|(i, e)| {
            json!({"id": i + 1, "role": e.role, "kind": e.describe(), "label": e.label,
                   "frame": [e.frame.0, e.frame.1, e.frame.2, e.frame.3]})
        })
        .collect();
    json!({"ok": true, "app": app, "window": window, "text": textmode::list(window, listed), "reflex": reflex, "controls": controls})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str, x: f64) -> Element {
        Element { role: role.into(), label: label.into(), frame: (x, 10.0, 40.0, 20.0) }
    }

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall { id: CALL_ID.into(), name: name.into(), args }
    }

    #[test]
    fn a_look_is_the_models_list_and_the_same_controls_by_id() {
        let listed = vec![el("AXButton", "Save", 0.0), el("AXCheckBox", "Remember me", 50.0)];
        let r = look_reply(Some("Chrome — Form"), Some("Google Chrome"), &listed, &[]);
        assert_eq!(r["text"], textmode::list(Some("Chrome — Form"), &listed));
        assert!(r["text"].as_str().unwrap().contains("[2] checkbox \u{201c}Remember me\u{201d}"), "{r}");
        assert_eq!(r["controls"][1]["id"], 2);
        assert_eq!(r["controls"][1]["role"], "AXCheckBox");
        assert_eq!(r["controls"][0]["label"], "Save");
        assert_eq!(r["app"], "Google Chrome");
    }

    #[test]
    fn only_a_click_that_ran_and_not_into_a_box_should_show_a_change() {
        let listed = vec![el("AXButton", "Save", 0.0), el("AXTextField", "Name", 50.0)];
        assert!(clicked(&[call("click", json!({"id": 1}))], &[], &listed));
        assert!(!clicked(&[call("click", json!({"id": 1}))], &[CALL_ID], &listed), "a refused click did nothing");
        assert!(!clicked(&[call("click", json!({"id": 2}))], &[], &listed), "a click into a box sets the caret");
        assert!(!clicked(&[call("type_text", json!({"text": "x"}))], &[], &listed));
        assert!(refusal("not clicked: plain text") && refusal("error: no control 9") && !refusal("clicked button"));
    }

    #[test]
    fn a_click_that_changed_nothing_is_said_and_one_that_did_names_it() {
        let old = vec![el("AXButton", "Count: 0", 0.0), el("AXButton", "Save", 50.0)];
        let same = Around::default();
        let none = textmode::changes(&old, &old, &same, &same, clicked(&[call("click", json!({"id": 1}))], &[], &old), false);
        assert_eq!(none.as_deref(), Some("Nothing on screen changed since your last action."));
        let new = vec![el("AXButton", "Count: 1", 0.0), el("AXButton", "Save", 50.0)];
        let some = textmode::changes(&old, &new, &same, &same, true, false).unwrap();
        assert!(some.contains("is now \u{201c}Count: 1\u{201d}"), "{some}");
    }
}
