//! `[behavior] probe`: test hooks on the bridge with no model. `probe_look` is the list a text turn would show the
//! model; `probe_act` runs one tool call as the model's would run (`Agent::act`: the same loop guard, reflexes, hands
//! and answer) and answers what the next turn would tell the model. A bench reads the truth itself and compares, so a
//! fault of the eyes or the hands shows in minutes, not after a model wandered for 200 steps (2026-12-21).

use super::{clicked, refusal, After, Agent};
use crate::answer::{self, Seen};
use crate::ax::{self, Element};
use crate::config::{BehaviorConfig, CoordinateSpace, Unattended};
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
            Some("probe_look") => {
                // A look starts a check of its own, as a task does: an earlier check's calls are not this one's loop.
                self.loops = Default::default();
                self.loop_stop = false;
                self.digits_told = false;
                self.probe_view()
            }
            Some("probe_act") => self.probe_act(req),
            op => json!({"error": format!("unknown probe op {op:?}")}),
        }
    }

    /// A turn's start as `turns` builds it: the reflexes' lines and the list, kept as the newest list (what the next
    /// call's ids refer to) and as the screen its answer compares with.
    fn probe_view(&mut self) -> Value {
        let reflex = self.reflexes.look(self.cfg().behavior.reflexes);
        let (listed, unreadable) = self.read_list();
        let window = ax::screen_key(None);
        let around = Around::read(window.clone());
        self.seen = Some(Seen { list: listed.clone(), around: around.clone() });
        let reply = look_reply(window.as_deref(), crate::apps::front().as_deref(), &listed, unreadable, &reflex);
        self.listed = listed;
        self.listed_in = window;
        self.around = around;
        reply
    }

    /// One call as the turn loop runs it, then the next turn's view: the call's answer, a change line where the turn
    /// loop gives one (a call with no outcome line), the list, the reflexes' lines.
    fn probe_act(&mut self, req: &Value) -> Value {
        let Some(name) = req.get("tool").and_then(Value::as_str) else {
            return json!({"error": "give the tool, as {\"op\":\"probe_act\",\"tool\":\"click\",\"args\":{\"id\":3}}"});
        };
        let call = ToolCall { id: CALL_ID.into(), name: name.into(), args: req.get("args").cloned().unwrap_or_else(|| json!({})) };
        // As `run` does: the hands start where the pointer is, so the reflexes do not take it for the owner's hand.
        if let Some(c) = &self.ctl {
            let (x, y) = c.cursor();
            self.shared.set_agent_pos(x, y);
        }
        self.shared.stop.store(false, Ordering::SeqCst);
        self.shared.takeover.store(false, Ordering::SeqCst);
        self.feed.set_active(true);
        let t = Instant::now();
        let (before, before_around, before_in) = (self.listed.clone(), self.around.clone(), self.listed_in.clone());
        // `"behavior": {"unattended": "deny", "owner_wait_secs": 5}`: a check of the owner's-OK wait sets them for this
        // call only.
        let set = req.get("behavior");
        let saved = self.cfg().behavior.clone();
        if let Some(b) = set {
            for_one_call(&mut self.shared.config.write().behavior, b);
        }
        let (result, after) = self.act(&call, false);
        if set.is_some() {
            let mut c = self.shared.config.write();
            (c.behavior.unattended, c.behavior.owner_wait_secs) = (saved.unattended, saved.owner_wait_secs);
        }
        self.feed.wait_settled(t, SETTLE_MAX);
        self.feed.set_active(false);
        self.shared.set_status(crate::shared::Status::Idle);

        let mut reply = self.probe_view();
        let not_run = result.starts_with(answer::NOT_RUN) || refusal(&result);
        let changes = (!answer::answered(&result))
            .then(|| {
                let refused: Vec<&str> = not_run.then_some(CALL_ID).into_iter().collect();
                let acted = clicked(std::slice::from_ref(&call), &refused, &before);
                textmode::changes(&before, &self.listed, &before_around, &self.around, acted, false)
            })
            .flatten();
        let left = before_in.as_deref().filter(|w| self.listed_in.as_deref() != Some(*w)).and_then(|w| textmode::left(w, &before));
        reply["ok"] = json!(!not_run && after != After::Interrupt);
        reply["result"] = json!(result);
        reply["changes"] = json!(changes);
        reply["left"] = json!(left);
        reply
    }
}

/// What a probe asks for its own call. Never `allow`: a program does not say yes for the owner.
fn for_one_call(behavior: &mut BehaviorConfig, set: &Value) {
    if let Some(u) = set.get("unattended").and_then(|v| serde_json::from_value(v.clone()).ok()).filter(|u| *u != Unattended::Allow) {
        behavior.unattended = u;
    }
    if let Some(s) = set.get("owner_wait_secs").and_then(Value::as_f64) {
        behavior.owner_wait_secs = s as f32;
    }
}

/// The list as the model reads it (`text`, with the line for a window whose content is not readable as controls) and
/// the same controls by id, each with its name and state as `ax::state_of` reads them from the label, with the front
/// app and window.
fn look_reply(window: Option<&str>, app: Option<&str>, listed: &[Element], unreadable: bool, reflex: &[String]) -> Value {
    let controls: Vec<Value> = listed
        .iter()
        .take(textmode::MAX_LISTED)
        .enumerate()
        .map(|(i, e)| {
            let (name, state) = ax::state_of(&e.label);
            json!({"id": i + 1, "role": e.role, "kind": e.describe(), "label": e.label, "name": name, "state": state,
                   "frame": [e.frame.0, e.frame.1, e.frame.2, e.frame.3]})
        })
        .collect();
    let mut text = textmode::list(window, listed);
    if unreadable {
        text = format!("{text}\n{}", textmode::UNREADABLE);
    }
    json!({"ok": true, "app": app, "window": window, "text": text, "unreadable": unreadable, "reflex": reflex, "controls": controls})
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
        let listed = vec![el("AXButton", "Save", 0.0), el("AXCheckBox", &ax::stated("Remember me", Some("on"), true), 50.0)];
        let r = look_reply(Some("Chrome — Form"), Some("Google Chrome"), &listed, false, &[]);
        assert_eq!(r["text"], textmode::list(Some("Chrome — Form"), &listed));
        assert!(r["text"].as_str().unwrap().contains("[2] checkbox \u{201c}Remember me: on\u{201d}"), "{r}");
        assert_eq!((r["controls"][1]["name"].as_str(), r["controls"][1]["state"].as_str()), (Some("Remember me"), Some("on")));
        let u = look_reply(None, None, &listed, true, &[]);
        assert!(u["text"].as_str().unwrap().ends_with(textmode::UNREADABLE), "{u}");
        assert_eq!(r["controls"][1]["id"], 2);
        assert_eq!(r["controls"][1]["role"], "AXCheckBox");
        assert_eq!(r["controls"][0]["label"], "Save");
        assert_eq!(r["app"], "Google Chrome");
    }

    #[test]
    fn a_probe_never_says_yes_for_the_owner() {
        let set = |v: Value| {
            let mut b = BehaviorConfig::default();
            for_one_call(&mut b, &v);
            (b.unattended, b.owner_wait_secs)
        };
        let (ask, wait) = set(json!({}));
        assert_eq!(set(json!({"unattended": "deny", "owner_wait_secs": 5})), (Unattended::Deny, 5.0));
        assert_eq!(set(json!({"unattended": "allow"})), (ask, wait));
        assert_eq!(ask, Unattended::Ask);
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
        assert!(some.contains("\u{201c}Count\u{201d} is now 1"), "{some}");
    }
}
