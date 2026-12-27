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
        description: "Fill in fields of the newest list, all in one call: use it for every form, not click and type_text. Give a text box its id and the whole text it must hold (it replaces what is there). Give a checkbox its id and on: true or false. Give the option to choose its id and on: true. Leave out what stays as it is. It presses no button.",
        parameters: json!({"type": "object", "properties": {
            "fields": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "integer"},
                "text": {"type": "string"},
                "on": {"type": "boolean"}
            }, "required": ["id"]}}
        }, "required": ["fields"]}),
    }
}

/// A control's name without what it holds: that may change while a form is filled.
fn name(e: &Element) -> &str {
    ax::state_of(&e.label).0
}

/// Whether `e` still stands where the model saw it.
fn still_there(e: &Element, now: &[Element]) -> bool {
    now.iter().any(|n| n.role == e.role && ax::same_frame(n.frame, e.frame) && name(n) == name(e))
}

/// Whether the keyboard is in the box `e`, which can have moved a little.
fn has_keyboard(e: &Element) -> bool {
    ax::focused().is_some_and(|(f, ..)| f.role == e.role && (ax::same_frame(f.frame, e.frame) || crate::place::same_box(e, &f) && name(&f) == name(e)))
}

/// A menu of choices opens first, and its choices are in the next list: it is left for a click, and the rest is filled.
fn is_menu(e: &Element) -> bool {
    matches!(e.role.as_str(), "AXPopUpButton" | "AXMenuButton")
}

/// A field of a form as (its name, what it holds). None for anything else.
fn field(e: &Element) -> Option<(&str, &str)> {
    match e.role.as_str() {
        "AXCheckBox" | "AXSwitch" | "AXToggle" => e.label.rsplit_once(": "),
        "AXRadioButton" => Some(e.label.strip_suffix(": selected").map_or((e.label.as_str(), ""), |n| (n, "selected"))),
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXPopUpButton" if e.label != "empty" => Some(e.label.split_once(": ").unwrap_or((&e.label, ""))),
        _ => None,
    }
}

/// What of a form does not fit the words of the task: the model forgot a colour and ticked “Send me offers” where the task
/// said no offers, and sent it (hard round, 2026-12-26). With `held` also a text that the task does not have. Empty when all fits.
fn odd<'a>(form: impl Iterator<Item = &'a Element>, task: &str, held: bool) -> String {
    let words = |t: &str| t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
    let said = words(task);
    // By how a word begins: “offer” for “offers”.
    let among = |name: &str, said: &[String]| {
        words(name).iter().filter(|w| w.len() > 3).any(|w| said.iter().any(|s| s.len() > 3 && (s.starts_with(w.as_str()) || w.starts_with(s.as_str()))))
    };
    // In its own sentence: in “No offers. In walnut.” the wood is asked for.
    let sentences: Vec<Vec<String>> = task.split(['.', ';', '!', '?', '\n']).map(words).collect();
    let no = |name: &str| {
        sentences.iter().any(|s| s.iter().enumerate().any(|(i, w)| matches!(w.as_str(), "no" | "not" | "without" | "geen" | "niet" | "zonder") && among(name, &s[i + 1..s.len().min(i + 4)])))
    };
    let whole = format!(" {} ", said.join(" "));
    form.filter_map(|e| Some((e, field(e)?)))
        .filter_map(|(e, (name, holds))| match e.role.as_str() {
            "AXCheckBox" | "AXSwitch" | "AXToggle" if !holds.starts_with("on") => None,
            "AXCheckBox" | "AXSwitch" | "AXToggle" if no(name) => Some(format!("\u{201c}{name}\u{201d} is on, and the task says no to it")),
            "AXCheckBox" | "AXSwitch" | "AXToggle" => (!among(name, &said)).then(|| format!("\u{201c}{name}\u{201d} is on, and the task does not ask for it")),
            // Only by its whole name: of a choice that the task does not name, nothing can be said.
            "AXRadioButton" => (holds.is_empty() && !no(name) && whole.contains(&format!(" {} ", words(name).join(" ")))).then(|| format!("\u{201c}{name}\u{201d} is not chosen, and the task names it")),
            _ if holds.is_empty() => (!no(name)).then(|| format!("\u{201c}{name}\u{201d} is empty")),
            _ => (held && holds != ax::FILLED && !holds.contains('\u{2026}') && !whole.contains(&format!(" {} ", words(holds).join(" ")))).then(|| format!("\u{201c}{name}\u{201d} holds \u{201c}{holds}\u{201d}, which is not in the words of the task")),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What does not fit in the form that the button of a click sends: from its first box down to the button.
pub(super) fn before_send(call: &ToolCall, listed: &[Element], task: &str) -> Option<String> {
    let b = listed.get((call.args["id"].as_u64()? as usize).checked_sub(1)?).filter(|e| e.role == "AXButton")?;
    let named = name(b);
    if !(crate::guard::submits_typed(named, || true) || crate::guard::risky_click(named)) {
        return None;
    }
    let y = |e: &Element| e.center().1;
    // The address bar of a browser stands above the page.
    let first = |e: &&Element| ax::takes_text(&e.role) && field(e).is_some_and(|(_, h)| !crate::guard::address(h));
    let top = listed.iter().filter(first).map(y).min_by(f64::total_cmp)?;
    let form: Vec<&Element> = listed.iter().filter(|e| field(e).is_some() && (top..=y(b)).contains(&y(e))).collect();
    // One box and its button is a message, and the owner reads that.
    (form.len() > 1).then(|| odd(form.into_iter(), task, true)).filter(|o| !o.is_empty())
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
                // By the state it must have, not as a switch: for "no offers" the model named the box of the offers, and a
                // click there had ticked it (2026-12-26).
                (r @ ("AXCheckBox" | "AXSwitch" | "AXToggle" | "AXRadioButton"), text) => {
                    let state = ax::state_of(&e.label).1;
                    let has = |s: &str| state.split(", ").any(|w| w == s);
                    let is = has("on") || has("selected");
                    // Half on, or it does not say: a click could make it the other way round.
                    if r != "AXRadioButton" && !is && !has("off") {
                        return Err(format!("error: {} does not say if it is on or off, so look at it first and use click; nothing was filled", e.describe()));
                    }
                    let on = f["on"].as_bool().or_else(|| match f["on"].as_str()?.trim() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    });
                    // An option given by its name: "text": "walnut".
                    let on = on.or_else(|| (r == "AXRadioButton" && text.is_some_and(|t| t.eq_ignore_ascii_case(name(e)))).then_some(true));
                    match on {
                        Some(on) if on == is => vec![],
                        // One option goes off when another is chosen.
                        Some(false) if r == "AXRadioButton" => return Err(format!("error: {} goes off when you choose another option; nothing was filled", e.describe())),
                        Some(_) => vec![click],
                        None => return Err(format!("error: say on: true or on: false for {}; nothing was filled", e.describe())),
                    }
                }
                _ if is_menu(e) => vec![],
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
        let all: Vec<Element> = fields.iter().map(|(e, _)| e.clone()).collect();
        let y = |e: &Element| e.center().1;
        let (top, end) = all.iter().map(y).fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
        let task = self.kept.words.clone();
        // What stands between the filled fields.
        let check = |now: &[Element]| match odd(now.iter().filter(|e| (top..=end).contains(&y(e))), &task, false) {
            o if o.is_empty() => o,
            o => format!("\nThis does not fit the task yet: {o}."),
        };
        let mut said = Vec::new();
        // What ran before is said first, else the refusal: the stuck guard counts a call by how its result begins.
        let ends = |said: Vec<String>, why: String, left: usize| {
            let rest = if left > 0 { format!("\nThe {left} fields after it are not filled yet.") } else { String::new() };
            said.into_iter().chain([why + &rest]).collect::<Vec<_>>().join("\n")
        };
        for (n, (field, calls)) in fields.into_iter().enumerate() {
            let (name, left) = (field.describe(), count - n - 1);
            if self.shared.stop_requested() {
                return ("stopped".into(), After::Interrupt);
            }
            // The list can be some seconds old at the first field; each call before a later one read the screen again.
            let now = if n == 0 { self.read_list().0 } else { self.seen.as_ref().map(|s| s.list.clone()).unwrap_or_default() };
            if !still_there(&field, &now) {
                return (ends(said, format!("not filled: the page moved, {name} is not at its place any more. Use the newest list for it."), left), After::Continue);
            }
            if is_menu(&field) {
                said.push(format!("NOT filled: {name} is a menu, click it and then click the choice"));
                continue;
            }
            if calls.is_empty() {
                said.push(format!("{name} was right already"));
            }
            let filled = !calls.is_empty();
            for (i, c) in calls.into_iter().enumerate() {
                // Without it cmd+a and the text go to the box that had the keyboard before, and take its text away.
                if i > 0 && !has_keyboard(&field) {
                    return (ends(said, format!("not filled: the click did not put the keyboard in {name}. Something can lie over it, or the page took the keyboard back."), left), After::Continue);
                }
                // The answer to cmd+a took 1 s in each field, for nothing (mini, 2026-12-27).
                let (r, after) = if c.name == "key" { self.select_all(&c) } else { self.act(&c, false) };
                let refused = crate::answer::refused(crate::answer::detail(&r)) || r.starts_with(crate::answer::NOT_RUN);
                if refused || self.confirmed || after != After::Continue {
                    // The last one, and it ran: the owner was asked about it.
                    if !refused && left == 0 {
                        let now = self.seen.as_ref().map(|s| s.list.clone()).unwrap_or_default();
                        return (ends(said, format!("{r}\nThat was for {name}.{}", check(&now)), left), after);
                    }
                    return (ends(said, format!("{r}\nThat was for {name}."), left), after);
                }
            }
            if filled {
                said.push(format!("filled {name}"));
            }
        }
        let now = self.seen.as_ref().map(|s| s.list.clone()).unwrap_or_default();
        (format!("ok; {}. The next list shows what they hold.{}", said.join("; "), check(&now)), After::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, label: &str) -> Element {
        Element { role: role.into(), label: label.into(), frame: (10.0, 10.0, 20.0, 10.0) }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_keyboard_must_be_in_the_box_that_was_clicked() {
        use ax::made_up::{Screen, show};
        let at = |label: &str, y: f64| Element { frame: (10.0, y, 200.0, 20.0), ..el("AXTextField", label) };
        let keys = |f: Option<Element>| {
            show(Screen { app: "Safari", focus: f.map(|f| (f, None, false)), ..Screen::default() });
            has_keyboard(&at("Width", 50.0))
        };
        assert!(keys(Some(at("Width: 24", 50.0))) && keys(Some(at("Width", 58.0))), "in it, also when it moved a little");
        assert!(!keys(Some(at("Name: Tulip", 20.0))) && !keys(Some(at("Height", 58.0))) && !keys(None), "in another box, or in none");
    }

    #[test]
    fn a_form_that_does_not_fit_the_task_is_held_before_it_goes_out() {
        let task = "Order this box and send it: name Tulip, 240 mm wide, dark blue, week 14, with gift wrap. No remark and no offers.";
        let form = |colour: &str, offers: &str, week: &str| {
            let of = [("AXTextField", "Address and search bar: 127.0.0.1:8798/?1"), ("AXTextField", "Name of the box: Tulip"), ("AXTextField", "Width in mm: 240"), ("AXPopUpButton", colour), ("AXTextField", week), ("AXTextField", "Remark"), ("AXCheckBox", "Gift wrap: on"), ("AXCheckBox", offers), ("AXButton", "Send"), ("AXTextField", "Below it")];
            of.iter().enumerate().map(|(i, (r, l))| Element { frame: (10.0, i as f64 * 30.0, 200.0, 20.0), ..el(r, l) }).collect::<Vec<_>>()
        };
        let send = |id: u64, l: &[Element]| before_send(&ToolCall { id: "c".into(), name: "click".into(), args: json!({"id": id}) }, l, task);
        assert_eq!(send(9, &form("Colour: dark blue", "Send me offers: off", "Week: 14")), None, "all of it fits");
        let said = send(9, &form("Colour", "Send me offers: on", "Week: 15")).unwrap();
        assert_eq!(said, "“Colour” is empty; “Week” holds “15”, which is not in the words of the task; “Send me offers” is on, and the task says no to it");
        // The wood was forgotten, and nobody was told (real round, 2026-12-27).
        let wood = |w: &str| form("Colour: dark blue", "Send me offers: off", "Week: 14").into_iter().chain(["oak", w].map(|w| Element { frame: (10.0, 70.0, 20.0, 10.0), ..el("AXRadioButton", w) })).collect::<Vec<_>>();
        let walnut = |l: &[Element]| before_send(&ToolCall { id: "c".into(), name: "click".into(), args: json!({"id": 9}) }, l, &format!("{task} In walnut."));
        assert_eq!(walnut(&wood("walnut")).as_deref(), Some("“walnut” is not chosen, and the task names it"));
        assert_eq!(walnut(&wood("walnut: selected")), None);
        assert_eq!(send(7, &form("Colour", "Send me offers: on", "Week")), None, "no button");
        let code = form("Colour: dark blue", "Send me offers: off", "Security code: filled in");
        assert_eq!(send(9, &code), None, "what a box for a code holds is not told, so it is not compared");
        // A message box and its button.
        assert_eq!(send(2, &[el("AXTextField", "Message: done"), Element { frame: (10.0, 40.0, 20.0, 10.0), ..el("AXButton", "Send") }]), None);
    }

    fn plan(fields: Value) -> Result<Vec<Vec<String>>, String> {
        let listed = [el("AXTextField", "Width"), el("AXCheckBox", "Gift wrap: off"), el("AXButton", "Send"), el("AXRadioButton", "oak: selected"), el("AXRadioButton", "walnut"), el("AXPopUpButton", "Colour"), el("AXCheckBox", "All parts: mixed"), el("AXCheckBox", "Offers")];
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
        assert_eq!(plan(json!([{"id": 1, "text": 240}, {"id": 2, "on": true}, {"id": 5, "on": true}])).unwrap(), [typed.clone(), vec!["click".into()], vec!["click".into()]]);
        assert_eq!(plan(json!([{"id": 6, "text": "red"}, {"id": 1, "text": "a"}])).unwrap(), [vec![], typed.clone()], "a menu does not stop the rest");
        // As it is already: no click, which would switch it.
        assert_eq!(plan(json!([{"id": 2, "on": "false"}, {"id": 4, "on": true}])).unwrap(), [vec![], Vec::<String>::new()]);
        assert_eq!(plan(json!([{"id": 5, "text": "Walnut"}])).unwrap(), [vec!["click".to_string()]], "an option by its name");
        assert_eq!(plan(json!("[{\"id\": \"1\", \"text\": \"a\"}]")).unwrap(), [typed]);
        // One bad field and none of them runs.
        for bad in [json!([{"id": 1, "text": "a"}, {"id": 3}]), json!([{"id": 9}]), json!([{"id": 0}]), json!([{"id": 1}]), json!([]), json!(null), json!([{"id": 2}]), json!([{"id": 2, "text": ""}]), json!([{"id": 4, "on": false}]), json!([{"id": 7, "on": false}]), json!([{"id": 8, "on": true}])] {
            assert!(plan(bad.clone()).unwrap_err().starts_with("error: "), "{bad}");
        }
    }
}
