//! Text-first turns (`[capture] text_first`): for small models. The turn shows the front window's controls as a
//! numbered list (`[3] button “Compose”`) instead of a picture, and the model clicks by number. A picture is sent
//! only when the list is empty or the model calls `look`.

use crate::ax::Element;
use crate::llm::{ToolCall, ToolSpec};
use serde_json::{json, Value};

/// At most this many controls go in one list: a long web page has hundreds, and each costs about 10 tokens. A 4B
/// model picked a neighbour of the right control on a list of 150 (bench, 2026-12-19).
pub const MAX_LISTED: usize = 80;
/// Letters of a label in the list: a chat line or a page paragraph is a label too, and the start names it.
const LABEL_MAX: usize = 60;
/// The tools of a text turn: the hands and nothing else (no overlay, voice, scripts or memory), so a small model
/// reads a short tool list.
const KEEP: [&str; 10] = ["click", "scroll", "type_text", "key", "wait", "open_app", "open_url", "quit_app", "ask_user", "done"];

/// The controls to list: those that act first (buttons, fields, links), plain text after, at most `MAX_LISTED`.
pub fn lean(mut elements: Vec<Element>) -> Vec<Element> {
    // A table's cell is a child of its row and of its column: listed once.
    let mut seen = std::collections::BTreeSet::new();
    elements.retain(|e| seen.insert(format!("{} {} {:?}", e.role, e.label, e.frame)));
    elements.sort_by_key(|e| e.role == "AXStaticText");
    elements.truncate(MAX_LISTED);
    elements
}

pub const PROMPT: &str = "\n\nTEXT MODE: each turn lists the controls of the front window as `[n] kind \u{201c}label\u{201d}`, \
not a picture. To click one, call click with its id n. To type in a field, click its id, then call type_text. \
To enter numbers or text into an app (a calculator, a form), type them with type_text and key, not by clicking each button. \
When the list does not show what you need, call look: the next turn then has a screenshot.\n";

/// The turn's text: the window, then one line per control.
pub fn list(window: Option<&str>, elements: &[Element]) -> String {
    let mut out = format!("Front window: {}\nControls:\n", window.unwrap_or("unknown"));
    for (i, e) in elements.iter().take(MAX_LISTED).enumerate() {
        let mut e = e.clone();
        let n = e.label.chars().count();
        // A label already cut at its start (a text box keeps its end, where new text goes) keeps its end here too:
        // cut at both ends, a note's last line was never shown and a 35B made up a sum (bench 2026-12-19).
        if n > LABEL_MAX && e.label.starts_with('…') {
            e.label = format!("…{}", e.label.chars().skip(n - LABEL_MAX).collect::<String>());
        } else if let Some((cut, _)) = e.label.char_indices().nth(LABEL_MAX) {
            e.label = format!("{}…", &e.label[..cut]);
        }
        out.push_str(&format!("[{}] {}\n", i + 1, e.describe()));
    }
    out
}

/// Texts of a window kept when the model leaves it, and letters of each.
const LEFT_MAX: usize = 40;
const LEFT_LABEL_MAX: usize = 300;

/// What a window showed, as one line for the history, when the next turn is in another window. The list goes with
/// its turn: a 35B read a delivery date in Chrome, went to TextEdit, and typed a date it made up (bench 2026-12-19).
/// Only what it says (texts, rows, fields), not its buttons.
pub fn left(window: &str, elements: &[Element]) -> Option<String> {
    let mut seen = std::collections::BTreeSet::new();
    let texts: Vec<String> = elements
        .iter()
        .filter(|e| matches!(e.role.as_str(), "AXStaticText" | "AXRow" | "AXCell" | "AXTextArea" | "AXTextField"))
        .filter(|e| seen.insert(e.label.as_str()))
        .take(LEFT_MAX)
        .map(|e| e.label.chars().take(LEFT_LABEL_MAX).collect())
        .collect();
    (!texts.is_empty()).then(|| format!("You left {window}. What it showed then (its list is gone now): {}", texts.join(" | ")))
}

/// At most this many changes are said; more means a new screen, which the list itself shows.
const CHANGES_MAX: usize = 6;

/// What the last action did to the screen: the controls and texts of `new` that `old` did not have, as one line.
/// None when too much changed, or nothing did after no action. A model that only reads the list missed a display
/// that held an old sum, and said 84 over a wrong result (bench 2026-12-19): this line puts the change in front of
/// it. After a click (`acted`) that changed nothing, it says so: a 35B clicked one button 150 times.
pub fn changes(old: &[Element], new: &[Element], acted: bool) -> Option<String> {
    let key = |e: &Element| (e.role.clone(), e.label.clone());
    let had: std::collections::BTreeSet<_> = old.iter().map(key).collect();
    let fresh: Vec<String> = new.iter().filter(|e| !e.label.is_empty() && !had.contains(&key(e))).map(Element::describe).collect();
    if old.is_empty() || fresh.len() > CHANGES_MAX {
        return None;
    }
    if fresh.is_empty() {
        let same = acted && had == new.iter().map(key).collect();
        return same.then(|| "Nothing on screen changed since your last action.".to_string());
    }
    Some(format!("New on screen since your last action: {}", fresh.join(", ")))
}

/// The tool list for text mode: click takes an id, and `look` asks for a picture.
pub fn specs(mut specs: Vec<ToolSpec>) -> Vec<ToolSpec> {
    specs.retain(|s| KEEP.contains(&s.name));
    for s in specs.iter_mut().filter(|s| s.name == "click") {
        // x and y stay for a turn with a screenshot and no list (Finder with no window in front): with id only, a
        // 35B sent ids it made up for nine turns (bench 2026-12-19).
        let (x, y) = (s.parameters["properties"]["x"].clone(), s.parameters["properties"]["y"].clone());
        let target = s.parameters["properties"]["target"].clone();
        s.description = "Click a control of the newest list by its id and its label as target; on a turn with a screenshot and no list, by x and y. button right or clicks 2 when needed.";
        s.parameters = json!({"type": "object", "properties": {
            "id": {"type": "integer"},
            "target": target,
            "x": x,
            "y": y,
            "button": {"type": "string", "enum": ["left", "right"]},
            "clicks": {"type": "integer"},
            "sensitive": crate::tools::sensitive_prop(),
            "reason": crate::tools::reason_prop()
        }, "required": ["target"]});
    }
    specs.push(ToolSpec {
        name: "look",
        description: "Get a screenshot on the next turn, when the list is not enough.",
        parameters: json!({"type": "object", "properties": {}}),
    });
    specs
}

/// A target copied from a list line (`text box “Name”`) names what is inside the quotes.
pub fn label_of(t: &str) -> &str {
    let t = t.trim();
    t.split_once('“').and_then(|(_, r)| r.rsplit_once('”')).map_or(t, |(inner, _)| inner)
}

/// Whether a click's target is a listed text box: a click there sets the caret and shows no change.
pub fn on_text_box(call: &ToolCall, listed: &[Element]) -> bool {
    let is_box = |e: &Element| e.role.contains("TextArea") || e.role.contains("TextField");
    let t = call.args.get("target").and_then(Value::as_str).map(label_of).unwrap_or_default();
    let by_id = call.args.get("id").and_then(Value::as_u64).and_then(|n| listed.get((n as usize).checked_sub(1)?));
    listed.iter().any(|e| e.label == t && is_box(e)) || by_id.is_some_and(is_box)
}

/// A click by id as the click the rest of the agent knows: the control's centre (through `to_model`) and its label.
/// An error when the id is not in the newest list. The target names the control too: when only one is listed by
/// that name, the name wins over the id (a 35B clicked [10] “1” for “2” on Calculator's keypad, where ids and labels
/// are both numbers, bench 2026-12-19) and serves alone without an id. None on a picture turn with no id (then x
/// and y); on a list turn a click must name a listed control.
pub fn by_id(
    call: &ToolCall,
    elements: &[Element],
    to_model: impl Fn(f64, f64) -> (f64, f64),
) -> Option<Result<ToolCall, String>> {
    let target = call.args.get("target").and_then(Value::as_str).map(label_of);
    let hits: Vec<&Element> =
        target.map(|t| elements.iter().take(MAX_LISTED).filter(|x| x.label.eq_ignore_ascii_case(t)).collect()).unwrap_or_default();
    // One control by that name, or one listed twice at one spot (Finder lists a file's row and the name field in it).
    let named = hits.first().copied().filter(|f| hits.iter().all(|h| h.contains(f.center()) || f.contains(h.center())));
    // A bare number as the only target is a listed id when no control has that label (a 35B wrote {"target": "3"} for [3]).
    let numeric = target.filter(|t| named.is_none() && t.trim_matches(['[', ']']).parse::<u64>().is_ok()).map(|t| json!(t));
    let e = match call.args.get("id").cloned().or(numeric).as_ref() {
        None if elements.is_empty() => return None,
        // A list turn has no picture: a point would be made up (a 35B clicked x 22 y 159 for a listed file name,
        // twice listed, and hit Chrome behind Finder, bench 2026-12-19).
        None => match named {
            Some(e) => e,
            None if hits.len() > 1 => {
                return Some(Err(format!("error: {} controls are named \u{201c}{}\u{201d} in the newest list: click one by its id", hits.len(), target.unwrap_or_default())))
            }
            None => return Some(Err("error: that is not in the newest list, and a list turn has no picture to click by x and y: click a listed control by its id, or call look for a picture".into())),
        },
        Some(id) => {
            let n = id.as_u64().or_else(|| id.as_str().and_then(|s| s.trim().trim_matches(['[', ']']).parse().ok()));
            if elements.is_empty() {
                // A picture turn has no list: a 35B clicked ids 12 to 22 in a row on one (bench 2026-12-19).
                return Some(Err("error: the screen now is a picture, not a list, so there are no ids: click by x and y from the picture".into()));
            }
            let Some(e) = n.filter(|&n| n >= 1 && n as usize <= MAX_LISTED).and_then(|n| elements.get(n as usize - 1)) else {
                return Some(Err(format!("error: no control {id} in the newest list; pick an id from it, or call look")));
            };
            named.unwrap_or(e)
        }
    };
    let (cx, cy) = e.center();
    let (x, y) = to_model(cx, cy);
    let mut args = match &call.args {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    args.remove("id");
    args.insert("x".into(), json!(x));
    args.insert("y".into(), json!(y));
    args.insert("target".into(), json!(e.label));
    Some(Ok(ToolCall { args: Value::Object(args), ..call.clone() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str, x: f64) -> Element {
        Element { role: role.into(), label: label.into(), frame: (x, 10.0, 20.0, 10.0) }
    }

    fn call(args: Value) -> ToolCall {
        ToolCall { id: "c".into(), name: "click".into(), args }
    }

    #[test]
    fn the_list_numbers_each_control_from_one() {
        let l = list(Some("Mail | Inbox"), &[el("AXButton", "Compose", 0.0), el("AXTextField", "Search", 50.0)]);
        assert_eq!(l, "Front window: Mail | Inbox\nControls:\n[1] button \u{201c}Compose\u{201d}\n[2] text box \u{201c}Search\u{201d}\n");
    }

    #[test]
    fn a_click_by_id_becomes_a_click_at_the_centre_with_the_label() {
        let els = [el("AXButton", "Compose", 0.0), el("AXButton", "Send", 100.0)];
        let got = by_id(&call(json!({"id": 2, "clicks": 2})), &els, |x, y| (x / 2.0, y / 2.0)).unwrap().unwrap();
        assert_eq!(got.args, json!({"x": 55.0, "y": 7.5, "target": "Send", "clicks": 2}));
        let as_text = by_id(&call(json!({"id": "[1]"})), &els, |x, y| (x, y)).unwrap().unwrap();
        assert_eq!(as_text.args["target"], "Compose");
    }

    #[test]
    fn an_unknown_id_is_an_error_and_no_id_is_left_alone() {
        let els = [el("AXButton", "Compose", 0.0)];
        assert!(by_id(&call(json!({"id": 0})), &els, |x, y| (x, y)).unwrap().is_err());
        assert!(by_id(&call(json!({"id": 9})), &els, |x, y| (x, y)).unwrap().is_err());
        assert!(by_id(&call(json!({"id": 1})), &[], |x, y| (x, y)).unwrap().unwrap_err().contains("picture"));
        assert!(by_id(&call(json!({"x": 1, "y": 2})), &[], |x, y| (x, y)).is_none(), "a picture turn clicks by x and y");
        assert!(by_id(&call(json!({"x": 1, "y": 2, "target": "Send"})), &els, |x, y| (x, y)).unwrap().is_err(), "a list turn has no picture");
    }

    #[test]
    fn the_label_wins_over_a_slipped_id() {
        let els = [el("AXButton", "1", 0.0), el("AXButton", "2", 100.0), el("AXButton", "Go", 200.0), el("AXButton", "Go", 300.0)];
        let got = |args| by_id(&call(args), &els, |x, y| (x, y)).unwrap().unwrap().args["target"].clone();
        assert_eq!(got(json!({"id": 1, "target": "2"})), "2");
        assert_eq!(got(json!({"id": 1, "target": "Go"})), "1", "two named Go: the id stays");
        assert_eq!(got(json!({"id": 1, "target": "Stop"})), "1");
        assert_eq!(got(json!({"target": "2"})), "2", "a listed name alone is enough");
        assert!(by_id(&call(json!({"target": "Go"})), &els, |x, y| (x, y)).unwrap().unwrap_err().contains("2 controls"));
        assert_eq!(got(json!({"target": "3"})), "Go", "a number no control is labelled is its id");
        assert_eq!(got(json!({"target": "[4] button “2”"})), "2", "a copied list line names its label");
        assert!(by_id(&call(json!({"target": "9"})), &els, |x, y| (x, y)).unwrap().is_err());
    }

    #[test]
    fn a_name_listed_twice_at_one_spot_is_one_control() {
        let els = [el("AXRow", "note.txt", 0.0), el("AXTextField", "note.txt", 5.0)];
        let got = by_id(&call(json!({"target": "note.txt", "x": 22, "y": 159})), &els, |x, y| (x, y)).unwrap().unwrap();
        assert_eq!(got.args["x"], json!(10.0));
    }

    #[test]
    fn a_window_left_keeps_what_it_said_once() {
        let els = [el("AXButton", "Back", 0.0), el("AXRow", "BOX-1", 0.0), el("AXRow", "1 March", 0.0), el("AXRow", "BOX-1", 0.0)];
        assert_eq!(left("Chrome | Deliveries", &els).unwrap(), "You left Chrome | Deliveries. What it showed then (its list is gone now): BOX-1 | 1 March");
        assert!(left("x", &els[..1]).is_none());
        assert_eq!(lean(els.to_vec()).len(), 3, "the same cell twice is listed once");
    }

    #[test]
    fn a_click_into_a_text_box_is_known() {
        let els = [el("AXButton", "Go", 0.0), el("AXTextArea", "Order for 12 boxes", 100.0)];
        assert!(on_text_box(&call(json!({"target": "text box “Order for 12 boxes”"})), &els));
        assert!(on_text_box(&call(json!({"id": 2})), &els));
        assert!(!on_text_box(&call(json!({"target": "Go"})), &els));
    }

    #[test]
    fn text_mode_clicks_by_id_and_can_look() {
        let s = specs(crate::tools::specs());
        let click = s.iter().find(|s| s.name == "click").unwrap();
        assert!(click.parameters["properties"]["id"].is_object() && click.parameters["properties"]["x"].is_object());
        assert!(s.iter().any(|s| s.name == "look"));
        assert!(!s.iter().any(|s| s.name == "annotate" || s.name == "blender_script"));
    }

    #[test]
    fn what_an_action_changed_is_said_in_one_line() {
        let old = [el("AXButton", "Equals", 0.0), el("AXStaticText", "11 x 12", 0.0)];
        let new = [el("AXButton", "Equals", 0.0), el("AXStaticText", "924", 0.0)];
        assert!(changes(&old, &new, true).unwrap().ends_with("924\u{201d}"));
        assert!(changes(&old, &old, false).is_none() && changes(&[], &new, true).is_none());
        assert_eq!(changes(&old, &old, true).unwrap(), "Nothing on screen changed since your last action.");
        assert!(changes(&old, &old[..1], true).is_none(), "something went away: not nothing");
        let many: Vec<Element> = (0..9).map(|i| el("AXButton", &format!("b{i}"), 0.0)).collect();
        assert!(changes(&old, &many, true).is_none(), "a new screen is not a change line");
    }

    #[test]
    fn controls_come_before_text_and_long_labels_are_cut() {
        let got = lean(vec![el("AXStaticText", "hi", 0.0), el("AXButton", "Send", 0.0)]);
        assert_eq!(got[0].label, "Send");
        let l = list(None, &[el("AXStaticText", &"a".repeat(90), 0.0)]);
        assert!(l.contains(&format!("{}…", "a".repeat(60))) && !l.contains(&"a".repeat(61)));
        let l = list(None, &[el("AXTextArea", &format!("…{}Total: 9", "a".repeat(80)), 0.0)]);
        assert!(l.contains("Total: 9\u{201d}"), "an end-kept label keeps its end: {l}");
    }
}
