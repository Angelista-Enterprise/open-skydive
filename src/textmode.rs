//! Text-first turns (`[capture] text_first`): for small models. The turn shows the front window's controls as a
//! numbered list (`[3] button “Compose”`) instead of a picture, and the model clicks by number. A picture is sent
//! only when the list is empty or the model calls `look`.

use crate::ax::Element;
use crate::llm::{ToolCall, ToolSpec};
use serde_json::{json, Value};

/// At most this many controls go in one list: a long web page has hundreds, and each costs about 10 tokens. With 80, a page
/// of 180 rows showed its first 65 and a sheet its first 4 rows, and a 35B made up the rest (hard round, 2026-12-26).
pub const MAX_LISTED: usize = 160;
/// Said with a list that is full. Without it the model took the end of the list for the end of the page.
pub const CUT: &str = "The list is full: there is more in this window than it shows. To find what is not in it, press cmd+f and type its name, or scroll. Never work out or guess what you have not seen.";
/// Letters of a label in the list: a chat line or a page paragraph is a label too, and the start names it.
const LABEL_MAX: usize = 60;
/// The tools of a text turn: the hands and nothing else (no overlay, voice, scripts or memory), so a small model
/// reads a short tool list.
const KEEP: [&str; 10] = ["click", "scroll", "type_text", "key", "wait", "open_app", "open_url", "quit_app", "ask_user", "done"];

/// The controls to list: those that act first (buttons, fields, links), plain text after, at most `MAX_LISTED`.
pub fn lean(elements: Vec<Element>) -> Vec<Element> {
    let mut all = whole(elements);
    if all.len() > MAX_LISTED {
        no_far_cells(&mut all);
    }
    all.truncate(MAX_LISTED);
    all
}

/// The column and the row of a sheet's cell, by its name: `C7`, or `C7: 827`.
fn cell(e: &Element) -> Option<(&str, u32, bool)> {
    let (name, held) = e.label.split_once(": ").unwrap_or((&e.label, ""));
    let at = name.find(|c: char| c.is_ascii_digit())?;
    let (column, row) = name.split_at(at);
    (at <= 3 && at > 0 && column.chars().all(|c| c.is_ascii_uppercase())).then_some(())?;
    Some((column, row.parse().ok()?, !held.is_empty()))
}

/// Takes out the empty cells of a sheet that are not in or right below what is filled: they took 60 of 80 places.
fn no_far_cells(all: &mut Vec<Element>) {
    let filled: Vec<(String, u32)> = all.iter().filter_map(cell).filter(|c| c.2).map(|(c, r, _)| (c.to_string(), r)).collect();
    let Some(last) = filled.iter().map(|(_, r)| *r).max() else { return };
    all.retain(|e| cell(e).is_none_or(|(c, r, held)| held || r <= last + 1 && filled.iter().any(|(f, _)| f == c)));
}

/// [`lean`] with none left out.
pub fn whole(mut elements: Vec<Element>) -> Vec<Element> {
    // A table's cell is a child of its row and of its column: listed once.
    let mut seen = std::collections::BTreeSet::new();
    elements.retain(|e| seen.insert(format!("{} {} {:?}", e.role, e.label, e.frame)));
    // A row's name inside the row says nothing more: Finder's 22 files took 44 of the 80 places (bench 2026-12-21).
    let holders: Vec<Element> = elements.iter().filter(|e| crate::ax::actionable(&e.role)).cloned().collect();
    elements.retain(|e| e.role != "AXStaticText" || !holders.iter().any(|h| crate::ax::state_of(&h.label).0 == e.label && h.contains(e.center())));
    elements.sort_by_key(|e| e.role == "AXStaticText");
    elements
}

pub const PROMPT: &str = "\n\nTEXT MODE: each turn lists the controls of the front window as `[n] kind \u{201c}label\u{201d}`, \
not a picture. To click one, call click with its id n. To put text in fields or tick options, call fill once with all of them. \
To type where the caret is, call type_text. \
To enter numbers or text into an app (a calculator, a form), type them with type_text and key, not by clicking each button. \
A `text` line is words on screen, not a control.";

/// Added to `PROMPT` for a model that can get a picture.
pub const LOOK: &str = " When the list does not show what you need, call look: the next turn then has a screenshot.\n";

/// Said on a turn with nothing to list, to a model that gets no picture. An app with no window open is named with what
/// opens one: a 35B was told to wait and waited (bench 2026-12-21). The other app comes first: with cmd+o first, a 35B
/// spent 30 steps in the Open panel on a file that a Finder window showed (bench 2026-12-23).
pub fn nothing_listed(window: Option<&str>) -> String {
    match window.map(|w| w.split_once(" | ").unwrap_or((w, ""))) {
        Some((app, "")) if !app.is_empty() => format!(
            "The screen now: {app} is in front with no window open (or it is still opening one). If what the task needs next is in another app or its window, go there with open_app. Else open a window or a file here (cmd+n, cmd+o)."
        ),
        _ => "The screen now: no controls are listed yet (an app may still be opening). Wait, then go on.".into(),
    }
}

/// Said in place of the list when the window in front is not for the model (`guard::unseen`).
pub fn not_shown(what: &str) -> String {
    // Told to go to another window, the model looked for the hidden page in the owner's other browser (2026-12-25).
    if what.starts_with("a private window") {
        return format!("The screen now: {what} is in front, and only the user sees it. Do not look for it anywhere else. If the task is about it, call done and say that you cannot see a private window. Only if the task names another app, go there with open_app.");
    }
    format!("The screen now: {what} is in front, so you cannot see it. Do not click or type in it. Go to the window of the task with open_app or open_url. If the task is in that window, call done and say that it is theirs to do.")
}

/// Said after the list when the window's content cannot be read as controls (`ax::unreadable`): one fixed line, so a
/// kept model session changes as little as it can, and a small model does not take the app's frame for the screen.
pub const UNREADABLE: &str = "The content of this window is not readable as controls: the list shows only the app around it.";

/// The turn's text: the window, then one line per control. One of more controls with the same name says what it stands
/// beside: of three “Approve” the model took the one of 207 euro for the one of 767 (Kapitsa 4-bit, 2026-12-25).
pub fn list(window: Option<&str>, elements: &[Element]) -> String {
    let mut out = format!("Front window: {}\nControls:\n", window.unwrap_or("unknown"));
    for (i, e) in elements.iter().take(MAX_LISTED).enumerate() {
        let own = crate::ax::actionable(&e.role) && !crate::ax::takes_text(&e.role);
        let at = Some(crate::ax::state_of(&e.label).0).filter(|n| own && !n.is_empty()).and_then(|n| which(n, e.center(), elements));
        let at = at.map(|t| format!(" at \u{201c}{t}\u{201d}")).unwrap_or_default();
        let mut e = e.clone();
        let boxed = crate::ax::takes_text(&e.role);
        // A control's state (`ax::stated`) is never cut: only its name is.
        let keep = if crate::ax::actionable(&e.role) && !boxed { crate::ax::state_of(&e.label).0.len() } else { e.label.len() };
        let state = e.label.split_off(keep);
        let n = e.label.chars().count();
        // What a text box holds is cut once, in `ax` (its end kept, where new text goes), not again here: a note of
        // 70 letters lost its "Total: 81 euro" line to this cut and a 35B said the task was already done (bench
        // 2026-12-19). A label already cut at its start keeps its end here too: cut at both ends, a note's last line
        // was never shown and a 35B made up a sum (bench 2026-12-19).
        if n > LABEL_MAX && !boxed && e.label.starts_with('…') {
            e.label = format!("…{}", e.label.chars().skip(n - LABEL_MAX).collect::<String>());
        } else if let Some((cut, _)) = e.label.char_indices().nth(LABEL_MAX).filter(|_| !boxed) {
            e.label = format!("{}…", &e.label[..cut]);
        }
        e.label.push_str(&state);
        out.push_str(&format!("[{}] {}{at}\n", i + 1, e.describe()));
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

/// A removed control's slot in a live session's list (`agent/stream.rs`): it keeps the ids after it, it is not on screen.
pub const GONE: &str = "AXGone";

/// At most this many changes are said; more means a new screen, which the list itself shows.
const CHANGES_MAX: usize = 6;

/// What a turn's list does not show but an action can change: the front window, the focused control, and whether
/// the window fills the screen. A 35B hit the green window button, Spotify went full screen, and it never knew
/// (live, 2026-12-19).
#[derive(Debug, Default, Clone)]
pub struct Around {
    pub window: Option<String>,
    pub focus: Option<Element>,
    pub full: bool,
    /// What the focused text box holds (not a secure one), and whether the focus is a secure field.
    pub held: Option<String>,
    pub secure: bool,
}

impl Around {
    pub fn read(window: Option<String>) -> Self {
        let f = crate::ax::focused();
        let secure = f.as_ref().is_some_and(|(_, _, s)| *s);
        let held = f.as_ref().and_then(|(_, v, _)| v.clone()).filter(|_| !secure);
        Around { window, focus: f.map(|(e, _, _)| e), full: crate::ax::full_screen(), held, secure }
    }
}

/// How a change line starts.
pub const SINCE: &str = "Since your last action: ";

/// What the last action did to the screen, as one line: the window, full screen, focus, a control whose label (a
/// value) changed in place, and controls that came or went. None when too much changed in the window (the list
/// shows it), or nothing did after no action. A model that only reads the list missed a display that held an old
/// sum, and said 84 over a wrong result (bench 2026-12-19): this line puts the change in front of it. After a click
/// (`acted`) that changed nothing, it says so: a 35B clicked one button 150 times. With `delta` the turn sends the
/// list's changed lines itself, so only what the list does not show is said here.
pub fn changes(old: &[Element], new: &[Element], was: &Around, now: &Around, acted: bool, delta: bool) -> Option<String> {
    let old: Vec<Element> = old.iter().filter(|e| e.role != GONE).cloned().collect();
    let old = old.as_slice();
    if old.is_empty() {
        return None;
    }
    let mut said = Vec::new();
    let mut other_window = was.window.is_some() && now.window.is_some() && was.window != now.window;
    // The same app with another title is the same window: a click that only changed a page's title was not said,
    // and a 35B looked, reloaded and clicked again (bench 2026-12-21).
    let app_title = |w: &str| w.split_once(" | ").map_or((w.to_string(), String::new()), |(a, t)| (a.to_string(), t.to_string()));
    if let (Some(w), Some(n)) = (was.window.as_deref(), now.window.as_deref().filter(|_| other_window)) {
        let ((a, _), (b, t)) = (app_title(w), app_title(n));
        if a == b && t.is_empty() && new.is_empty() {
            said.push(format!("the window closed; {a} has no window open now"));
        } else if a == b {
            other_window = false;
            said.push(format!("the window title is now \u{201c}{t}\u{201d}"));
        } else {
            said.push(format!("the front window is now {n}"));
        }
    }
    if now.full != was.full {
        said.push(if now.full { "the window went full screen (esc or ctrl+cmd+f leaves it)" } else { "the window left full screen" }.into());
    }
    // An open menu is the whole list (`ax::window_list`), its first item first; Finder's holds tag buttons too.
    let menu = |l: &[Element]| l.first().is_some_and(|e| e.role == "AXMenuItem");
    let menu_moved = menu(old) != menu(new);
    if menu_moved {
        said.push(if menu(new) { "a menu opened: the list shows its items (esc closes it)" } else { "the menu closed" }.into());
    }
    // By where it starts or ends: a text box grows as it fills, to the right or (a right-aligned display) to the left:
    // by its start only, Calculator's display "moved focus" on every digit (bench 2026-12-19).
    let near = |a: f64, b: f64| (a - b).abs() <= 2.0;
    let same = |a: &Element, b: &Element| {
        let (x, y, w, h) = a.frame;
        let (u, v, s, t) = b.frame;
        a.role == b.role && (near(x, u) || near(x + w, u + s)) && (near(y, v) || near(y + h, v + t))
    };
    if let Some(f) = now.focus.as_ref().filter(|f| !was.focus.as_ref().is_some_and(|w| same(w, f))) {
        said.push(format!("focus moved to {}", f.describe()));
    }
    let key = |e: &Element| (e.role.clone(), e.label.clone());
    let had: std::collections::BTreeSet<_> = old.iter().map(key).collect();
    let has: std::collections::BTreeSet<_> = new.iter().map(key).collect();
    let fresh: Vec<&Element> = new.iter().filter(|e| !e.label.is_empty() && !had.contains(&key(e))).collect();
    let gone: Vec<&Element> = old.iter().filter(|e| !e.label.is_empty() && !has.contains(&key(e))).collect();
    // The same control at the same place with another label: its value changed.
    let now_is: Vec<(&Element, &Element)> = fresh.iter().filter_map(|n| gone.iter().find(|o| same(o, n)).map(|o| (*o, *n))).collect();
    let fresh: Vec<String> = fresh.iter().filter(|n| !now_is.iter().any(|(_, m)| std::ptr::eq(*m, **n))).map(|e| e.describe()).collect();
    let gone: Vec<String> = gone.iter().filter(|o| !now_is.iter().any(|(m, _)| std::ptr::eq(*m, **o))).map(|e| e.describe()).collect();
    let few = now_is.len() + fresh.len() + gone.len() <= CHANGES_MAX;
    // Many changes in a view that is still mostly the same: the first of each kind, what was chosen or turned on before
    // the rest. Finder enables five buttons with the first row selected, and "much changed" hid the row (probe,
    // 2026-12-22).
    let same_view = old.iter().filter(|e| has.contains(&key(e))).count() * 2 >= old.len().max(new.len());
    if !delta && !other_window && !menu_moved && (few || same_view) {
        let max = if few { CHANGES_MAX } else { CHANGES_MAX / 2 };
        let chosen = |(o, n): &(&Element, &Element)| {
            let (was, is) = (crate::ax::state_of(&o.label).1, crate::ax::state_of(&n.label).1);
            crate::ax::actionable(&o.role) && was != is && !is.is_empty() && !crate::ax::disabled(&n.label)
        };
        let (first, rest): (Vec<_>, Vec<_>) = now_is.iter().copied().partition(chosen);
        said.extend(first.into_iter().chain(rest).take(max).map(|(o, n)| now_is_line(o, n)));
        if !fresh.is_empty() {
            said.push(format!("new: {}", fresh[..fresh.len().min(max)].join(", ")));
        }
        if !gone.is_empty() {
            said.push(format!("gone: {}", gone[..gone.len().min(max)].join(", ")));
        }
        if !few {
            said.push("more changed: the list shows it".into());
        }
    }
    if !said.is_empty() {
        return Some(format!("{SINCE}{}", said.join("; ")));
    }
    (acted && !delta && had == has).then(|| "Nothing on screen changed since your last action.".to_string())
}

/// One control that changed in place. A control whose state changed (`ax::stated`) says the state: `checkbox “Gift
/// wrap” is now on`, `option “Express” is no longer selected`; any other says its new label.
fn now_is_line(o: &Element, n: &Element) -> String {
    let (name, was) = crate::ax::state_of(&o.label);
    let (new_name, is) = crate::ax::state_of(&n.label);
    if !crate::ax::actionable(&o.role) || crate::ax::takes_text(&o.role) || name != new_name {
        return format!("{} is now \u{201c}{}\u{201d}", o.describe(), n.label);
    }
    let named = Element { label: name.to_string(), ..o.clone() }.describe();
    if is.is_empty() { format!("{named} is no longer {was}") } else { format!("{named} is now {is}") }
}

/// Whether `target` names control `e`: its whole label, or its name without the state (`Gift wrap` for `Gift wrap:
/// on`, `Full name` for a box that holds a name).
fn names(e: &Element, target: &str) -> bool {
    e.label.eq_ignore_ascii_case(target) || (crate::ax::actionable(&e.role) && crate::ax::state_of(&e.label).0.eq_ignore_ascii_case(target))
}

/// A field's text on one line, each line break as ⏎, blank lines in a row as one. The break at the end shows too: a
/// 35B could not see it, typed another one first and left a blank line (bench 2026-12-22).
pub fn one_line(text: &str) -> String {
    let mut lines: Vec<String> = text.split('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    if lines.iter().all(String::is_empty) {
        return String::new();
    }
    lines.join(" ⏎ ").replace("⏎  ⏎", "⏎ ⏎").trim().to_string()
}

/// The end of a field's text for a result line: new text goes there.
pub fn end_of(text: &str) -> String {
    let t = one_line(text);
    let n = t.chars().count();
    if n > LABEL_MAX { format!("…{}", t.chars().skip(n - LABEL_MAX).collect::<String>()) } else { t }
}

/// A click on plain text with nothing to press under it does nothing: the result names the listed controls nearest
/// to it instead.
fn plain_text(e: &Element, elements: &[Element]) -> String {
    let (x, y) = e.center();
    let mut near: Vec<(f64, usize)> = elements
        .iter()
        .take(MAX_LISTED)
        .enumerate()
        .filter(|(_, c)| crate::ax::actionable(&c.role) && !c.label.is_empty())
        .map(|(i, c)| ((c.center().0 - x).hypot(c.center().1 - y), i))
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let names: Vec<String> = near.iter().take(3).map(|(_, i)| format!("[{}] {}", i + 1, elements[*i].describe())).collect();
    let near = if names.is_empty() { String::new() } else { format!(" Nearest controls: {}.", names.join(", ")) };
    format!("not clicked: {} is plain text with nothing to press under it, so a click there does nothing. To move it (a card on a board), call click with its id and to, the id to drop it on.{near} Or use the keyboard (esc, tab, return, a shortcut).", e.describe())
}

/// Whether `target` is a digit of a keypad in the list: one digit, with most of the other nine as buttons beside it.
pub fn keypad_digit(target: &str, listed: &[Element]) -> bool {
    let digit = |t: &str| t.len() == 1 && t.chars().all(|c| c.is_ascii_digit());
    let digits: std::collections::BTreeSet<&str> = listed.iter().filter(|e| e.role == "AXButton" && digit(&e.label)).map(|e| e.label.as_str()).collect();
    digits.len() >= 8 && digits.contains(target)
}

/// The control a click's `to` means, as a click on it. Ids start at 1: a 35B filled in 0 for `not a drag` and was
/// refused until the loop stop, and the local one wrote "none" (bench 2026-12-22).
pub fn drop_call(call: &ToolCall) -> Option<ToolCall> {
    let blank = |s: &str| matches!(s.trim().to_lowercase().as_str(), "" | "0" | "none" | "null" | "false");
    let to = call.args.get("to").filter(|v| {
        call.name == "click" && !v.is_null() && !v.is_boolean() && v.as_u64() != Some(0) && !v.as_str().is_some_and(blank)
    })?;
    let args = if to.is_u64() { json!({"id": to}) } else { json!({"target": to}) };
    Some(ToolCall { args, ..call.clone() })
}

/// A click with `to` as the drag it asks for, and what to say when it is done. `grip` is where a control is taken hold of,
/// and dropped on: a folder's name takes a file, the empty part of its row does not.
pub fn drag(
    call: &ToolCall,
    elements: &[Element],
    to_model: impl Fn(f64, f64) -> (f64, f64),
    on_top: impl Fn(&Element) -> bool,
    grip: impl Fn(&Element) -> (f64, f64),
) -> Option<Result<(ToolCall, String), String>> {
    let to = drop_call(call)?;
    let find = |c: &ToolCall| -> Result<Element, String> {
        let c = by_id(c, elements, Element::center, |_| true, &on_top).unwrap_or_else(|| Err("error: a drag needs a list: no controls are listed now".into()))?;
        let at = (c.args["x"].as_f64(), c.args["y"].as_f64());
        let hit = |e: &&Element| (Some(e.center().0), Some(e.center().1)) == at && c.args["target"] == json!(e.label);
        elements.iter().find(hit).cloned().ok_or_else(|| "error: that is not in the newest list".to_string())
    };
    Some(find(call).and_then(|a| find(&to).map(|b| (a, b))).and_then(|(a, b)| {
        if a == b {
            return Err("error: id and to are the same control: to is where it is dropped".into());
        }
        // The selection drags as one: dropped on a row of itself it goes nowhere (bench 2026-12-22).
        let chosen = |e: &Element| crate::ax::state_of(&e.label).1.split(", ").any(|w| w == "selected");
        if chosen(&a) && chosen(&b) {
            return Err(format!(
                "error: {} is selected too, and all selected rows drag together, so they cannot be dropped on it. Select only what must move (click the first, hold cmd for the others), then drag one of those to it.",
                b.describe()
            ));
        }
        let ((gx, gy), (cx, cy)) = (grip(&a), grip(&b));
        let ((x1, y1), (x2, y2)) = (to_model(gx, gy), to_model(cx, cy));
        let args = json!({"x1": x1, "y1": y1, "x2": x2, "y2": y2, "sensitive": call.args.get("sensitive"), "reason": call.args.get("reason")});
        Ok((ToolCall { name: "drag".into(), args, ..call.clone() }, format!("ok; dragged {} onto {}", a.describe(), b.describe())))
    }))
}

/// The tool list for text mode: click takes an id, and `look` asks for a picture (`looks`: the model can get one).
pub fn specs(mut specs: Vec<ToolSpec>, looks: bool) -> Vec<ToolSpec> {
    specs.retain(|s| KEEP.contains(&s.name));
    for s in specs.iter_mut().filter(|s| s.name == "click") {
        // x and y stay for a turn with a screenshot and no list (Finder with no window in front): with id only, a
        // 35B sent ids it made up for nine turns (bench 2026-12-19).
        let (x, y) = (s.parameters["properties"]["x"].clone(), s.parameters["properties"]["y"].clone());
        let target = s.parameters["properties"]["target"].clone();
        s.description = if looks {
            "Click a control of the newest list by its id and its label as target; on a turn with a screenshot and no list, by x and y. clicks 2 opens a file or folder. Leave out every other field you do not need."
        } else {
            "Click a control of the newest list by its id and its label as target. clicks 2 opens a file or folder. Leave out every other field you do not need."
        };
        s.parameters = json!({"type": "object", "properties": {
            "id": {"type": "integer"},
            "target": target,
            "x": x,
            "y": y,
            "button": {"type": "string", "enum": ["left", "right"]},
            "clicks": {"type": "integer"},
            "hold": {"type": "string", "enum": ["cmd", "shift"], "description": "cmd adds a row to the selection, shift selects up to it"},
            "to": {"type": "integer", "description": "only to drag it (and all selected rows with it): the id to drop it on"},
            "sensitive": crate::tools::sensitive_prop(),
            "reason": crate::tools::reason_prop()
        }, "required": ["target", "sensitive"]});
        if let (false, Some(p)) = (looks, s.parameters["properties"].as_object_mut()) {
            p.retain(|k, _| k != "x" && k != "y");
        }
    }
    if looks {
        specs.push(ToolSpec {
            name: "look",
            description: "Get a screenshot on the next turn, when the list is not enough.",
            parameters: json!({"type": "object", "properties": {}}),
        });
    }
    specs
}

/// A target copied from a list line (`text box “Name”`) names what is inside the quotes.
pub fn label_of(t: &str) -> &str {
    let t = t.trim();
    t.split_once('“').and_then(|(_, r)| r.rsplit_once('”')).map_or(t, |(inner, _)| inner)
}

/// Whether a click's target is a listed text box: a click there sets the caret and shows no change.
pub fn on_text_box(call: &ToolCall, listed: &[Element]) -> bool {
    let is_box = |e: &Element| crate::ax::takes_text(&e.role);
    let t = call.args.get("target").and_then(Value::as_str).map(label_of).unwrap_or_default();
    let by_id = call.args.get("id").and_then(Value::as_u64).and_then(|n| listed.get((n as usize).checked_sub(1)?));
    listed.iter().any(|e| e.label == t && is_box(e)) || by_id.is_some_and(is_box)
}

/// Whether a click's target can do something when it is pressed: all but a text box, a row, a cell or a tab.
pub fn on_button(call: &ToolCall, listed: &[Element]) -> bool {
    let t = call.args.get("target").and_then(Value::as_str).unwrap_or_default();
    let quiet = |r: &str| crate::ax::takes_text(r) || matches!(r, "AXRow" | "AXCell" | "AXTab" | "AXRadioButton");
    listed.iter().any(|e| (e.label == t || e.label == label_of(t)) && !quiet(&e.role))
}

/// Whether every control listed under a click's target name is a text box (no button shares the name; the words of its
/// label on the page do, and what it holds can have quotes).
pub fn only_text_box(call: &ToolCall, listed: &[Element]) -> bool {
    let t = call.args.get("target").and_then(Value::as_str).unwrap_or_default();
    let mut named = listed.iter().filter(|e| (e.label == t || e.label == label_of(t)) && crate::ax::actionable(&e.role)).peekable();
    named.peek().is_some() && named.all(|e| crate::ax::takes_text(&e.role))
}

/// Whether one click on a click's target only selects it: a row or a cell, and in Finder the icon or the name of a file.
pub fn only_selects(call: &ToolCall, listed: &[Element], finder: impl Fn() -> bool) -> bool {
    let t = call.args.get("target").and_then(Value::as_str).unwrap_or_default();
    let roles: Vec<&str> = listed.iter().filter(|e| e.label == t || e.label == label_of(t)).map(|e| e.role.as_str()).collect();
    let row = |r: &&str| matches!(*r, "AXRow" | "AXCell");
    let file = |r: &&str| row(r) || matches!(*r, "AXImage" | "AXStaticText" | "AXTextField");
    !roles.is_empty() && (roles.iter().all(row) || roles.iter().all(file) && finder())
}

/// A click by id as the click the rest of the agent knows: the point `place` gives for the control, and its label.
/// An error when the id is not in the newest list. The target names the control too: when only one is listed by
/// that name, the name wins over the id (a 35B clicked [10] “1” for “2” on Calculator's keypad, where ids and labels
/// are both numbers, bench 2026-12-19) and serves alone without an id. None on a picture turn with no id (then x
/// and y); on a list turn a click must name a listed control.
/// `presses` says whether a click on a listed text can do anything (`ax::can_press`): plain text is refused.
/// `on_top` says whether a control is what a click at its centre reaches (`ax::on_top`): see [`reachable`].
pub fn by_id(
    call: &ToolCall,
    elements: &[Element],
    place: impl Fn(&Element) -> (f64, f64),
    presses: impl Fn(&Element) -> bool,
    on_top: impl Fn(&Element) -> bool,
) -> Option<Result<ToolCall, String>> {
    let target = call.args.get("target").and_then(Value::as_str).map(label_of);
    let hits: Vec<&Element> =
        target.map(|t| elements.iter().take(MAX_LISTED).filter(|x| names(x, t)).collect()).unwrap_or_default();
    // One control by that name, or one listed twice at one spot (Finder lists a file's row and the name field in it).
    let named = hits.first().copied().filter(|f| hits.iter().all(|h| h.contains(f.center()) || f.contains(h.center())));
    // A bare number as the only target is a listed id when no control has that label (a 35B wrote {"target": "3"} for [3]).
    let numeric = target.filter(|t| named.is_none() && t.trim_matches(['[', ']']).parse::<u64>().is_ok()).map(|t| json!(t));
    // A bare number with no id that is one control's label and another's id: either may be meant. A 35B said "I'll
    // clear it" and sent {"target": "2"} for [2] “Clear”, pressed the digit 2 sixty times (bench 2026-12-19).
    let as_id = target.and_then(|t| t.trim_matches(['[', ']']).parse::<usize>().ok()).filter(|n| (1..=MAX_LISTED).contains(n));
    if let (None, Some(n), Some(by_name), Some(t)) = (call.args.get("id"), as_id, named, target)
        && let Some(other) = elements.get(n - 1).filter(|o| !std::ptr::eq(*o, by_name))
    {
        let at = elements.iter().position(|e| std::ptr::eq(e, by_name)).map_or(0, |i| i + 1);
        return Some(Err(format!(
            "error: \u{201c}{t}\u{201d} is the label of [{at}] {} and the id of [{n}] {}: click again with the id of the one you mean",
            by_name.describe(),
            other.describe()
        )));
    }
    let e = match call.args.get("id").cloned().or(numeric).as_ref() {
        None if elements.is_empty() => return None,
        // A list turn has no picture: a point would be made up (a 35B clicked x 22 y 159 for a listed file name,
        // twice listed, and hit Chrome behind Finder, bench 2026-12-19).
        None => match named {
            Some(e) => e,
            None if hits.len() > 1 => {
                let each: Vec<String> = hits
                    .iter()
                    .take(8)
                    .filter_map(|h| Some(format!("[{}] at \u{201c}{}\u{201d}", elements.iter().position(|e| std::ptr::eq(e, *h))? + 1, beside(h, elements)?)))
                    .collect();
                let each = if each.is_empty() { String::new() } else { format!(" ({})", each.join(", ")) };
                return Some(Err(format!("error: {} controls are named \u{201c}{}\u{201d} in the newest list{each}: click one by its id", hits.len(), target.unwrap_or_default())));
            }
            None => return Some(Err("error: that is not in the newest list, and a list turn has no picture to click by x and y: click a listed control by its id".into())),
        },
        Some(id) => {
            let n = id.as_u64().or_else(|| id.as_str().and_then(|s| s.trim().trim_matches(['[', ']']).parse().ok()));
            if elements.is_empty() {
                // A picture turn has no list: a 35B clicked ids 12 to 22 in a row on one (bench 2026-12-19).
                return Some(Err("error: the screen now is a picture, not a list, so there are no ids: click by x and y from the picture".into()));
            }
            let Some(e) = n.filter(|&n| n >= 1 && n as usize <= MAX_LISTED).and_then(|n| elements.get(n as usize - 1)) else {
                return Some(Err(format!("error: no control {id} in the newest list; pick an id from it")));
            };
            named.unwrap_or(e)
        }
    };
    if e.role == "AXStaticText" && !presses(e) {
        return Some(Err(plain_text(e, elements)));
    }
    if crate::ax::disabled(&e.label) {
        return Some(Err(format!(
            "not clicked: {} is disabled, so a click on it does nothing. Do first what enables it (fill in or choose what it needs), or use another control.",
            e.describe()
        )));
    }
    let e = reachable(e, elements, on_top);
    let (x, y) = place(e);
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

/// The controls of the name of `e`, not at its place.
fn others<'a>(e: &'a Element, elements: &'a [Element]) -> impl Iterator<Item = &'a Element> {
    let own = crate::ax::state_of(&e.label).0;
    elements.iter().filter(move |o| crate::ax::actionable(&o.role) && names(o, own) && !o.contains(e.center()) && !e.contains(o.center()))
}

fn texts(elements: &[Element]) -> impl Iterator<Item = &Element> {
    // Not links: three of them in a row (“View”, “Edit”, “Details”) push the amount out of the owner's question.
    elements.iter().filter(|t| t.role == "AXStaticText" && !t.label.is_empty())
}

fn short(t: &Element) -> String {
    t.label.chars().take(LABEL_MAX).collect()
}

/// The texts on the line of `e`. In a large table Chrome gives cells and no texts, and the question named the heading of the list
/// and not the row (mini, 2026-12-27): then the cells of its row, when it stands in one.
fn line(e: &Element, elements: &[Element]) -> Vec<String> {
    let on_line = |t: &&Element| (t.center().1 - e.center().1).abs() <= e.frame.3 / 2.0;
    let line: Vec<String> = texts(elements).filter(on_line).take(3).map(short).collect();
    // Two of its name on one line: these are two tables, and nothing says whose cells are whose.
    if !line.is_empty() || others(e, elements).any(|o| on_line(&o)) {
        return line;
    }
    let cells = || elements.iter().filter(|t| matches!(t.role.as_str(), "AXRow" | "AXCell") && !t.label.is_empty());
    let Some(own) = cells().filter(|t| t.contains(e.center())).min_by(|a, b| (a.frame.2 * a.frame.3).total_cmp(&(b.frame.2 * b.frame.3))) else { return line };
    let same = |a: f64, b: f64| (a - b).abs() <= 2.0;
    let name = crate::ax::state_of(&e.label).0;
    let mut row: Vec<&Element> = cells().filter(|t| same(t.frame.1, own.frame.1) && same(t.frame.3, own.frame.3) && crate::ax::state_of(&t.label).0 != name).collect();
    // The nearest ones: another table can stand beside this one.
    let x = e.center().0;
    row.sort_by(|a, b| (a.center().0 - x).abs().total_cmp(&(b.center().0 - x).abs()));
    row.truncate(5);
    row.sort_by(|a, b| a.frame.0.total_cmp(&b.frame.0));
    row.into_iter().map(short).collect()
}

/// The nearest text above `e`.
fn over<'a>(e: &Element, elements: &'a [Element]) -> Option<&'a Element> {
    let (x, y) = e.center();
    let far = |t: &Element| (t.center().0 - x).hypot(t.center().1 - y);
    texts(elements).filter(|t| t.center().1 < y).min_by(|a, b| far(a).total_cmp(&far(b)))
}

/// What tells a control from others of its name: what is on its line, else the nearest text above it.
fn beside(e: &Element, elements: &[Element]) -> Option<String> {
    let line = line(e, elements);
    if line.is_empty() { over(e, elements).map(short) } else { Some(line.join(", ")) }
}

/// Which of the controls called `name` is at `at`, for the owner's question. None when there is one only.
pub fn which(name: &str, at: (f64, f64), elements: &[Element]) -> Option<String> {
    let named = || elements.iter().filter(|e| crate::ax::actionable(&e.role) && names(e, name));
    let e = named().find(|e| e.contains(at))?;
    named().any(|o| !o.contains(e.center()) && !e.contains(o.center())).then(|| beside(e, elements))?
}

/// Whether nothing says which one of the controls called `name` is at `at`: [`which`] is then the heading of them all, or none.
pub fn no_row(name: &str, at: (f64, f64), elements: &[Element]) -> bool {
    let Some(e) = elements.iter().find(|e| crate::ax::actionable(&e.role) && names(e, name) && e.contains(at)) else { return false };
    let mine = over(e, elements);
    let shared = |o: &Element| over(o, elements).zip(mine).is_none_or(|(a, b)| std::ptr::eq(a, b)) && line(o, elements).is_empty();
    line(e, elements).is_empty() && others(e, elements).any(shared)
}

/// Whether a click that lands at `at` goes to the control `e` of the list, and not to another one of its name: what stands beside
/// it is the same in the list as it is `now`. Only read when there are more of that name, or when the click was moved there.
pub fn same_row(e: &Element, listed: &[Element], at: (f64, f64), now: impl FnOnce() -> Vec<Element>) -> bool {
    let name = crate::ax::own_name(&e.label);
    let row = |at, all: &[Element]| which(name, at, all).map(|w| crate::guard::untimed(&w));
    let was = row(e.center(), listed);
    was.is_none() && e.contains(at) || row(at, &now()) == was
}

/// Of controls with one name, why a click by id is held: its reason fits another row better, or names nothing of its row. The
/// model gave the id of the drawer from the page before and chose the glass, and with no reason at all it took the expense of
/// 207 euro for the highest, beside one of 767 (rounds of 2026-12-26). None when the reason fits the row best. The second text
/// is for the record: the ids and no words of the screen.
pub fn other_row(call: &ToolCall, elements: &[Element]) -> Option<(String, String)> {
    let words = |t: &str| t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 1 || w.chars().all(|c| c.is_ascii_digit()) && !w.is_empty()).map(String::from).collect::<std::collections::BTreeSet<_>>();
    let said = words(call.args.get("reason").and_then(Value::as_str).unwrap_or_default());
    let id = call.args.get("id")?.as_u64()? as usize;
    // The choices of a page's menu are listed twice, and a click on a row only selects it.
    let one_of_many = |e: &&Element| crate::ax::actionable(&e.role) && !crate::ax::takes_text(&e.role) && !matches!(e.role.as_str(), "AXMenuItem" | "AXRow" | "AXCell");
    let e = elements.get(id.checked_sub(1)?).filter(one_of_many)?;
    let name = crate::ax::state_of(&e.label).0;
    let mine = which(name, e.center(), elements)?;
    let rows: Vec<(usize, String)> = elements.iter().enumerate().filter(|(_, o)| o.role == e.role && names(o, name)).filter_map(|(i, o)| Some((i + 1, beside(o, elements)?))).collect();
    let numbers = |of: &std::collections::BTreeSet<String>| of.iter().filter(|w| w.chars().all(|c| c.is_ascii_digit())).cloned().collect::<std::collections::BTreeSet<_>>();
    // What each row says tells nothing. A row with other numbers than the reason is another row, also when both say “in stock”.
    let fits = |row: &str| {
        let row = words(row);
        let (here, there) = (numbers(&row), numbers(&said));
        let clash = !here.is_empty() && !there.is_empty() && here.is_disjoint(&there);
        if clash { 0 } else { row.iter().filter(|w| said.contains(*w) && !rows.iter().all(|(_, r)| words(r).contains(*w))).count() }
    };
    let own = fits(&mine);
    if let Some((n, row)) = rows.iter().max_by_key(|(_, r)| fits(r)).filter(|(_, r)| fits(r) > own) {
        let why = format!("not clicked: [{id}] is at \u{201c}{mine}\u{201d}, and your reason fits [{n}] at \u{201c}{row}\u{201d} better. Click the one that the task asks for.");
        return Some((why, format!("clicked [{id}], the reason fits [{n}]")));
    }
    let all: Vec<String> = rows.iter().take(12).map(|(n, r)| format!("[{n}] at \u{201c}{r}\u{201d}")).collect();
    (own == 0).then(|| {
        let why = format!("not clicked: {} controls are named \u{201c}{name}\u{201d}: {}. You gave [{id}]. Which one does the task ask for? Compare them, then click that one and name its row in the reason. If it is on another page, go there first: ids change with each page.", rows.len(), all.join(", "));
        (why, format!("clicked [{id}], the reason fits no row"))
    })
}

/// What a form sends: its boxes with what they hold (“<name>: <text>”), its menus, and what is ticked. Not a real search field,
/// nor the address bar. A page picks the names of its boxes, so one that is only called “search” counts. `page`: in a browser,
/// where its web page is: a button of an extension that says “Has access to this site” came and went, and each yes of the
/// owner was lost by it (2026-12-26). What is chosen among radio buttons counts in a page only: the tabs of a window are those too.
pub fn filled(elements: &[Element], page: Option<(f64, f64, f64, f64)>, browser: bool) -> Vec<&Element> {
    let inside = |e: &Element| page.is_some_and(|frame| Element { frame, ..e.clone() }.contains(e.center()));
    let sends = |e: &&Element| {
        if browser && !(inside(e) || page.is_none() && crate::ax::takes_text(&e.role)) {
            return false;
        }
        let Some((name, held)) = e.label.split_once(": ") else { return false };
        let bar = || crate::guard::Target { role: e.role.clone(), name: name.into(), page: true, ..Default::default() }.searches() && crate::guard::address(held);
        match e.role.as_str() {
            "AXSearchField" => false,
            "AXPopUpButton" => true,
            "AXRadioButton" => browser && held.starts_with("selected"),
            "AXCheckBox" | "AXSwitch" | "AXToggle" => held.starts_with("on") || held.starts_with("mixed"),
            r => crate::ax::takes_text(r) && !bar(),
        }
    };
    elements.iter().filter(sends).collect()
}

/// The round buttons of a web page of which none is chosen, group by group: an order went out with no wood, and its question
/// did not say so (round of 2026-12-27).
// ponytail: a group is what stands in a row in the list, so two groups with nothing in between are one.
pub fn unchosen(elements: &[Element], page: (f64, f64, f64, f64)) -> Vec<String> {
    let radio = |e: &Element| e.role == "AXRadioButton" && Element { frame: page, ..e.clone() }.contains(e.center());
    let chosen = |e: &Element| crate::ax::state_of(&e.label).1.split(", ").any(|w| w == "selected");
    elements
        .chunk_by(|a, b| radio(a) == radio(b))
        .filter(|g| radio(&g[0]) && !g.iter().any(chosen))
        .map(|g| format!("{}: none chosen", g.iter().take(6).map(|e| crate::ax::state_of(&e.label).0).collect::<Vec<_>>().join(", ")))
        .collect()
}

/// The boxes and menus of a web page (`page`: where it is) whose label says nothing of a text in them: they can be empty.
pub fn blank(elements: &[Element], page: (f64, f64, f64, f64)) -> impl Iterator<Item = &Element> {
    let inside = move |e: &Element| Element { frame: page, ..e.clone() }.contains(e.center());
    let named = |e: &Element| !e.label.is_empty() && e.label != "empty" && !e.label.contains(": ");
    elements.iter().filter(move |e| (crate::ax::takes_text(&e.role) || e.role == "AXPopUpButton") && e.role != "AXSearchField" && named(e) && inside(e))
}

/// The words that say what a button at `at` pays for or approves: those beside it, and each total of the window.
pub fn price(at: (f64, f64), elements: &[Element]) -> Option<String> {
    let e = elements.iter().find(|e| crate::ax::actionable(&e.role) && e.contains(at))?;
    let total = |t: &&Element| t.role == "AXStaticText" && ["total", "totaal", "amount", "bedrag"].iter().any(|w| t.label.to_lowercase().contains(w));
    let mut words: Vec<String> = beside(e, elements).into_iter().collect();
    for t in elements.iter().filter(total).take(3) {
        // Its number can be a text of its own, on the same line.
        words.extend(beside(t, elements).into_iter().chain([t.label.clone()]).filter(|w| !words.contains(w)).collect::<Vec<_>>());
    }
    (!words.is_empty()).then(|| words.join(", "))
}

/// The texts above the button at `at`, nearest first: what a “Yes” says yes to.
pub fn above(at: (f64, f64), elements: &[Element]) -> Vec<&str> {
    let near = |t: &&Element| t.role == "AXStaticText" && (0.0..300.0).contains(&(at.1 - t.center().1)) && (t.center().0 - at.0).abs() < 500.0;
    let mut texts: Vec<&Element> = elements.iter().filter(near).collect();
    texts.sort_by(|a, b| b.center().1.total_cmp(&a.center().1));
    texts.into_iter().take(5).map(|t| t.label.as_str()).collect()
}

/// The copy of `e` a click reaches. An open menu lists its items twice in some apps: Chrome's `<select>` has its
/// options in the page and in the native menu over them, and the page's copies are covered while it is open. A 35B
/// clicked the page's “Medium” 100 times, each refused as covered (bench 2026-12-21). When `e` is covered, a listed
/// item of the same label that is on top is meant; else `e`. Hit-tests only when `e` has such a twin. In a menu only: the
/// other “Approve” of a page approves something else.
fn reachable<'a>(e: &'a Element, elements: &'a [Element], on_top: impl Fn(&Element) -> bool) -> &'a Element {
    let mut twins = elements.iter().take(MAX_LISTED).filter(|t| !std::ptr::eq(*t, e) && t.role == e.role && t.label == e.label).peekable();
    if e.role != "AXMenuItem" || twins.peek().is_none() || on_top(e) {
        return e;
    }
    twins.find(|t| on_top(t)).unwrap_or(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_that_lands_on_the_button_of_another_row_is_not_the_one_that_was_asked_for() {
        let at = |role: &str, label: &str, x: f64, y: f64| Element { role: role.into(), label: label.into(), frame: (x, y, 80.0, 30.0) };
        let rows = |names: &[&str]| -> Vec<Element> {
            names.iter().enumerate().flat_map(|(i, n)| [at("AXStaticText", n, 100.0, 100.0 * i as f64), at("AXButton", "Archive", 400.0, 100.0 * i as f64)]).collect()
        };
        let list = rows(&["Mira Bakker", "Sam de Wit"]);
        let (mira, sam) = (&list[1], &list[3]);
        let goes = |e: &Element, to: &Element, now: Vec<Element>| same_row(e, &list, to.center(), || now);
        assert!(goes(sam, sam, list.clone()) && goes(mira, mira, list.clone()));
        // The row of Sam is just out of view, and the click was moved to the button above it.
        assert!(!goes(sam, mira, list.clone()) && !goes(sam, mira, rows(&["Mira Bakker"])));
        assert!(!goes(sam, sam, rows(&["Mira Bakker", "Lena Vos"])), "the rows moved up");
        // The only one of its name needs no look, unless the click was moved to another place.
        let one = rows(&["Mira Bakker"]);
        assert!(same_row(&one[1], &one, one[1].center(), || panic!("it is not read")));
        assert!(!same_row(&one[1], &one, sam.center(), || list.clone()), "a second one came");
        assert!(same_row(&one[1], &one, (440.0, 65.0), || vec![at("AXButton", "Archive", 400.0, 50.0)]), "it moved a little");
    }

    #[test]
    fn one_click_on_a_file_or_a_row_only_selects_it() {
        let els = [el("AXRow", "lid.txt", 0.0), el("AXImage", "hinge.txt", 30.0), el("AXStaticText", "hinge.txt", 60.0), el("AXRow", "Delete", 90.0), el("AXButton", "Delete", 120.0)];
        let is = |t: &str, finder: bool| only_selects(&call(json!({"id": 1, "target": t})), &els, || finder);
        assert!(is("lid.txt", false) && is("hinge.txt", true));
        assert!(!is("hinge.txt", false) && !is("Delete", true) && !is("gone", true));
    }

    #[test]
    fn a_text_box_is_one_beside_the_words_of_its_label() {
        let held = "Note: the \u{201c}BOX-484\u{201d} list";
        let els = [el("AXStaticText", "Name", 0.0), el("AXTextField", "Name", 30.0), el("AXTextArea", held, 60.0), el("AXTextField", "Send", 90.0), el("AXButton", "Send", 120.0)];
        let is = |t: &str| only_text_box(&call(json!({"id": 1, "target": t})), &els);
        assert!(is("Name") && is(held) && !is("Send") && !is("gone"));
    }

    #[test]
    fn a_to_that_says_none_is_no_drag() {
        for v in [json!("none"), json!("None"), json!("null"), json!(""), json!(0), json!(false), Value::Null] {
            assert!(drop_call(&call(json!({"id": 1, "target": "a", "to": v}))).is_none(), "{v}");
        }
        assert!(drop_call(&call(json!({"id": 1, "target": "a", "to": 2}))).is_some());
    }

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
    fn the_list_says_which_of_the_buttons_with_one_name() {
        let row = |y: f64, cost: &str| [("AXButton", "Approve", 200.0), ("AXStaticText", cost, 0.0)].map(|(r, l, x)| Element { frame: (x, y, 40.0, 20.0), ..el(r, l, x) });
        let all: Vec<Element> = [row(0.0, "115 euro"), row(40.0, "767 euro"), row(80.0, "207 euro")].concat();
        let l = list(None, &all);
        for (id, cost) in [(1, "115 euro"), (3, "767 euro"), (5, "207 euro")] {
            assert!(l.contains(&format!("[{id}] button \u{201c}Approve\u{201d} at \u{201c}{cost}\u{201d}\n")), "{l}");
        }
        assert!(!list(None, &all[..2]).contains(" at "), "one button needs no more than its name");
    }

    fn pick(c: &ToolCall, els: &[Element]) -> Option<Result<ToolCall, String>> {
        by_id(c, els, Element::center, |_| true, |_| true)
    }

    #[test]
    fn a_click_by_id_becomes_a_click_at_the_centre_with_the_label() {
        let els = [el("AXButton", "Compose", 0.0), el("AXButton", "Send", 100.0)];
        let got = by_id(&call(json!({"id": 2, "clicks": 2})), &els, |e| (e.center().0 / 2.0, e.center().1 / 2.0), |_| true, |_| true).unwrap().unwrap();
        assert_eq!(got.args, json!({"x": 55.0, "y": 7.5, "target": "Send", "clicks": 2}));
        let as_text = pick(&call(json!({"id": "[1]"})), &els).unwrap().unwrap();
        assert_eq!(as_text.args["target"], "Compose");
    }

    #[test]
    fn an_unknown_id_is_an_error_and_no_id_is_left_alone() {
        let els = [el("AXButton", "Compose", 0.0)];
        assert!(pick(&call(json!({"id": 0})), &els).unwrap().is_err());
        assert!(pick(&call(json!({"id": 9})), &els).unwrap().is_err());
        assert!(pick(&call(json!({"id": 1})), &[]).unwrap().unwrap_err().contains("picture"));
        assert!(pick(&call(json!({"x": 1, "y": 2})), &[]).is_none(), "a picture turn clicks by x and y");
        assert!(pick(&call(json!({"x": 1, "y": 2, "target": "Send"})), &els).unwrap().is_err(), "a list turn has no picture");
    }

    #[test]
    fn the_label_wins_over_a_slipped_id() {
        let els = [el("AXButton", "1", 0.0), el("AXButton", "2", 100.0), el("AXButton", "Go", 200.0), el("AXButton", "Go", 300.0)];
        let got = |args| pick(&call(args), &els).unwrap().unwrap().args["target"].clone();
        assert_eq!(got(json!({"id": 1, "target": "2"})), "2");
        assert_eq!(got(json!({"id": 1, "target": "Go"})), "1", "two named Go: the id stays");
        assert_eq!(got(json!({"id": 1, "target": "Stop"})), "1");
        assert_eq!(got(json!({"target": "2"})), "2", "a listed name alone is enough");
        assert!(pick(&call(json!({"target": "Go"})), &els).unwrap().unwrap_err().contains("2 controls"));
        assert_eq!(got(json!({"target": "3"})), "Go", "a number no control is labelled is its id");
        assert_eq!(got(json!({"target": "[4] button “2”"})), "2", "a copied list line names its label");
        assert!(pick(&call(json!({"target": "9"})), &els).unwrap().is_err());
        let pad = [el("AXButton", "Clear", 0.0), el("AXButton", "1", 100.0), el("AXButton", "2", 200.0)];
        let both = pick(&call(json!({"target": "2"})), &pad).unwrap().unwrap_err();
        assert!(both.contains("[3] button \u{201c}2\u{201d}") && both.contains("[2] button \u{201c}1\u{201d}"), "{both}");
        assert_eq!(pick(&call(json!({"id": 1, "target": "2"})), &pad).unwrap().unwrap().args["target"], "2", "with an id the label still wins");
    }

    #[test]
    fn plain_text_with_nothing_to_press_is_not_clicked() {
        let els = [el("AXButton", "Search", 0.0), el("AXFullScreenButton", "zoom", 400.0), el("AXStaticText", "To exit full screen, press and hold", 30.0)];
        let no = by_id(&call(json!({"id": 3})), &els, Element::center, |_| false, |_| true).unwrap().unwrap_err();
        assert!(no.starts_with("not clicked: text") && no.contains("[1] button \u{201c}Search\u{201d}, [2] window full screen button"), "{no}");
        assert!(pick(&call(json!({"id": 3})), &els).unwrap().is_ok(), "text inside a link or button is clicked");
        assert!(by_id(&call(json!({"id": 1})), &els, Element::center, |_| false, |_| true).unwrap().is_ok(), "only text is checked");
    }

    #[test]
    fn an_option_under_its_open_menu_is_clicked_in_the_menu() {
        // Chrome's open `<select>`: the page's options (y 10) under the native menu's copies (y 40).
        let mut menu = el("AXMenuItem", "Medium", 0.0);
        menu.frame.1 = 40.0;
        let els = [el("AXPopUpButton", "Size: Choose", 0.0), el("AXMenuItem", "Medium", 0.0), el("AXButton", "Submit", 50.0), menu];
        let in_menu = |e: &Element| e.role != "AXMenuItem" || e.frame.1 == 40.0;
        let got = by_id(&call(json!({"id": 2, "target": "Medium"})), &els, Element::center, |_| true, in_menu).unwrap().unwrap();
        assert_eq!((got.args["x"].clone(), got.args["y"].clone()), (json!(10.0), json!(45.0)));
        let got = by_id(&call(json!({"id": 2})), &els, Element::center, |_| true, |_| false).unwrap().unwrap();
        assert_eq!(got.args["y"], json!(15.0), "no copy on top: the listed one, and the reflex says it is covered");
        let asked = std::cell::Cell::new(0);
        by_id(&call(json!({"id": 3})), &els, Element::center, |_| true, |_| { asked.set(asked.get() + 1); true }).unwrap().unwrap();
        assert_eq!(asked.get(), 0, "no twin: no hit-test");
    }

    #[test]
    fn one_of_many_buttons_with_the_same_name_is_never_guessed() {
        let at = |role: &str, label: &str, x: f64, y: f64| Element { role: role.into(), label: label.into(), frame: (x, y, 20.0, 10.0) };
        let els = [
            at("AXButton", "Approve", 200.0, 10.0),
            at("AXButton", "Approve", 200.0, 50.0),
            at("AXButton", "Approve", 500.0, 90.0),
            at("AXStaticText", "115 euro", 0.0, 10.0),
            at("AXStaticText", "767 euro", 0.0, 50.0),
            at("AXStaticText", "80 euro", 500.0, 70.0),
        ];
        let no = pick(&call(json!({"target": "Approve"})), &els).unwrap().unwrap_err();
        assert!(no.contains("([1] at “115 euro”, [2] at “767 euro”, [3] at “80 euro”): click one by its id"), "{no}");
        // The second is covered, by a banner for one: the first is not a copy of it.
        let got = by_id(&call(json!({"id": 2, "target": "Approve"})), &els, Element::center, |_| true, |e| e.frame.1 != 50.0).unwrap().unwrap();
        assert_eq!(got.args["y"], json!(55.0));
        assert_eq!(which("Approve", (205.0, 55.0), &els).unwrap(), "767 euro");
        // A large table in Chrome: cells, no texts, and a heading above it.
        let table = [
            at("AXStaticText", "BOX-484 list", 0.0, 0.0),
            // A side bar at the same height, with rows of its own.
            Element { frame: (-100.0, 48.0, 90.0, 30.0), ..at("AXRow", "Lena Vos", 0.0, 0.0) },
            at("AXRow", "Box number 37", 0.0, 30.0),
            at("AXRow", "Archive", 200.0, 30.0),
            at("AXButton", "Archive", 200.0, 30.0),
            at("AXRow", "Box number 38", 0.0, 50.0),
            at("AXRow", "Archive", 200.0, 50.0),
            at("AXButton", "Archive", 200.0, 50.0),
        ];
        assert_eq!(which("Archive", (205.0, 55.0), &table).unwrap(), "Box number 38");
        assert!(!no_row("Archive", (205.0, 55.0), &table) && !no_row("Approve", (505.0, 95.0), &els));
        // With no cells the heading is above both, and does not say which.
        let bare: Vec<Element> = table.iter().filter(|e| e.role != "AXRow").cloned().collect();
        assert!(which("Archive", (205.0, 55.0), &bare).unwrap() == "BOX-484 list" && no_row("Archive", (205.0, 55.0), &bare));
        assert!(no_row("Archive", (205.0, 55.0), &bare[1..]) && !no_row("Archive", (205.0, 55.0), &bare[2..]), "no text at all, and only one");
        // Cards with a title above the button, and the row of a list at the left at the same height.
        let cards = [
            at("AXStaticText", "Mira Bakker, 230 euro", 200.0, 10.0),
            at("AXButton", "Approve", 200.0, 40.0),
            at("AXStaticText", "Sam de Wit, 767 euro", 400.0, 10.0),
            at("AXButton", "Approve", 400.0, 40.0),
            at("AXRow", "Lena Vos", 0.0, 40.0),
        ];
        assert!(which("Approve", (205.0, 45.0), &cards).unwrap() == "Mira Bakker, 230 euro" && !no_row("Approve", (205.0, 45.0), &cards));
        assert!(which("Approve", (205.0, 55.0), &els[1..2]).is_none() && which("Send", (205.0, 55.0), &els).is_none());
    }

    #[test]
    fn a_click_with_to_is_a_drag_between_two_listed_controls() {
        let els = [el("AXRow", "a.txt: selected", 0.0), el("AXRow", "invoices", 100.0)];
        let drag = |args| drag(&call(args), &els, |x, y| (x, y), |_| true, |e| (e.frame.0 + 1.0, e.center().1));
        let (c, said) = drag(json!({"id": 1, "target": "a.txt", "to": 2})).unwrap().unwrap();
        assert_eq!((c.name.as_str(), c.args["x1"].clone(), c.args["x2"].clone()), ("drag", json!(1.0), json!(101.0)));
        assert_eq!(said, "ok; dragged row \u{201c}a.txt: selected\u{201d} onto row \u{201c}invoices\u{201d}");
        assert!(drag(json!({"id": 1, "to": "invoices"})).unwrap().is_ok(), "by its name too");
        assert!(drag(json!({"id": 1, "to": 9})).unwrap().is_err() && drag(json!({"id": 1, "to": 1})).unwrap().is_err());
        for none in [json!(null), json!(0), json!("0"), json!("")] {
            assert!(drag(json!({"id": 1, "to": none})).is_none(), "a plain click");
        }
        assert!(drag(json!({"id": 1})).is_none());
    }

    #[test]
    fn a_selection_is_not_dropped_on_a_row_of_itself() {
        let els = [el("AXRow", "a.txt: selected", 0.0), el("AXRow", "invoices: collapsed, selected", 100.0)];
        let no = drag(&call(json!({"id": 1, "to": 2})), &els, |x, y| (x, y), |_| true, Element::center).unwrap().unwrap_err();
        assert!(no.starts_with("error: ") && no.contains("invoices"), "{no}");
    }

    #[test]
    fn only_a_keypads_digit_is_one() {
        let pad: Vec<Element> = (0..10).map(|i| el("AXButton", &i.to_string(), i as f64 * 30.0)).collect();
        assert!(keypad_digit("4", &pad) && !keypad_digit("Clear", &pad));
        let scale: Vec<Element> = (1..6).map(|i| el("AXRadioButton", &i.to_string(), i as f64 * 30.0)).collect();
        assert!(!keypad_digit("1", &scale));
    }

    #[test]
    fn an_open_menu_and_a_closed_window_are_said() {
        let a = Around { window: Some("Finder | live".into()), ..Around::default() };
        let (rows, menu) = ([el("AXRow", "a.txt", 0.0)], [el("AXMenuItem", "Rename", 0.0), el("AXButton", "Red", 0.0)]);
        assert_eq!(changes(&rows, &menu, &a, &a, true, false).unwrap(), "Since your last action: a menu opened: the list shows its items (esc closes it)");
        assert_eq!(changes(&menu, &rows, &a, &a, true, false).unwrap(), "Since your last action: the menu closed");
        let none = Around { window: Some("Finder | ".into()), ..Around::default() };
        assert_eq!(changes(&rows, &[], &a, &none, true, false).unwrap(), "Since your last action: the window closed; Finder has no window open now");
        assert!(nothing_listed(Some("TextEdit | ")).contains("TextEdit is in front with no window open") && nothing_listed(None).contains("Wait"));
        let said = nothing_listed(Some("TextEdit | "));
        assert!(said.find("open_app") < said.find("cmd+o"), "{said}");
    }

    #[test]
    fn many_changes_in_the_same_view_say_the_chosen_row_first() {
        let view = |row: &str, off: &str| -> Vec<Element> {
            let tools = ["Share", "Tags", "Group", "Copy", "Move", "Print"].iter().enumerate().map(|(i, n)| el("AXButton", &format!("{n}{off}"), 100.0 * i as f64));
            let rows = (0..8).map(|i| el("AXRow", &format!("file {i}"), 1000.0 + 100.0 * i as f64));
            tools.chain(rows).chain([el("AXRow", row, 3000.0)]).collect()
        };
        let a = Around::default();
        let got = changes(&view("b.txt", " (disabled)"), &view("b.txt: selected", ""), &a, &a, true, false).unwrap();
        assert!(got.starts_with("Since your last action: row “b.txt” is now selected; ") && got.ends_with("more changed: the list shows it"), "{got}");
    }

    #[test]
    fn a_rows_own_name_is_not_listed_again() {
        let got = lean(vec![el("AXRow", "a.txt: selected", 0.0), el("AXStaticText", "a.txt", 2.0), el("AXStaticText", "a.txt", 300.0), el("AXStaticText", "4 KB", 5.0)]);
        assert_eq!(got.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["a.txt: selected", "a.txt", "4 KB"]);
    }

    #[test]
    fn a_name_listed_twice_at_one_spot_is_one_control() {
        let els = [el("AXRow", "note.txt", 0.0), el("AXTextField", "note.txt", 5.0)];
        let got = pick(&call(json!({"target": "note.txt", "x": 22, "y": 159})), &els).unwrap().unwrap();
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
        assert!(only_text_box(&call(json!({"target": "Order for 12 boxes"})), &els));
        for t in ["Go", "not listed", ""] {
            assert!(!only_text_box(&call(json!({"target": t})), &els), "{t}");
        }
        let shared = [el("AXTextField", "Comment", 0.0), el("AXButton", "Comment", 50.0)];
        assert!(!only_text_box(&call(json!({"target": "Comment", "id": 1})), &shared), "a button has that name too");
    }

    #[test]
    fn text_mode_clicks_by_id_and_can_look() {
        let s = specs(crate::tools::specs(), false);
        assert!(!s.iter().any(|s| s.name == "look"), "no picture can reach a text-only model");
        let p = &s.iter().find(|s| s.name == "click").unwrap().parameters["properties"];
        assert!(p["x"].is_null() && p["to"].is_object() && p["hold"].is_object());
        let s = specs(crate::tools::specs(), true);
        // Left out, the model's server can fill in true, and then harmless steps ask too.
        for t in s.iter().filter(|t| t.parameters["properties"]["sensitive"].is_object()) {
            assert!(t.parameters["required"].as_array().unwrap().contains(&json!("sensitive")), "{}", t.name);
        }
        let click = s.iter().find(|s| s.name == "click").unwrap();
        assert!(click.parameters["properties"]["id"].is_object() && click.parameters["properties"]["x"].is_object());
        assert!(s.iter().any(|s| s.name == "look"));
        assert!(!s.iter().any(|s| s.name == "annotate" || s.name == "blender_script"));
    }

    #[test]
    fn a_state_change_is_said_by_its_state() {
        let a = Around::default();
        let said = |old: &str, new: &str, role: &str| changes(&[el(role, old, 0.0)], &[el(role, new, 0.0)], &a, &a, true, false).unwrap();
        assert_eq!(said("Gift wrap: off", "Gift wrap: on", "AXCheckBox"), "Since your last action: checkbox \u{201c}Gift wrap\u{201d} is now on");
        assert_eq!(said("Express: selected", "Express", "AXRadioButton"), "Since your last action: option \u{201c}Express\u{201d} is no longer selected");
        assert_eq!(said("Pay (disabled)", "Pay", "AXButton"), "Since your last action: button \u{201c}Pay\u{201d} is no longer disabled");
        assert_eq!(said("Size: Small", "Size: Medium", "AXPopUpButton"), "Since your last action: menu button \u{201c}Size\u{201d} is now Medium");
        // A text keeps its whole new label.
        assert_eq!(said("Total: 81 euro", "Total: 90 euro", "AXStaticText"), "Since your last action: text \u{201c}Total: 81 euro\u{201d} is now \u{201c}Total: 90 euro\u{201d}");
    }

    #[test]
    fn a_long_name_is_cut_but_its_state_stays() {
        let name = "I agree to the terms of sale and to the privacy rules of this store";
        let l = list(None, &[el("AXCheckBox", &format!("{name}: on"), 0.0)]);
        assert!(l.ends_with("\u{2026}: on\u{201d}\n"), "{l}");
    }

    #[test]
    fn a_disabled_control_is_not_clicked_and_a_name_without_its_state_finds_it() {
        let els = [el("AXButton", "Pay (disabled)", 0.0), el("AXCheckBox", "Gift wrap: off", 50.0)];
        let refused = pick(&call(json!({"id": 1, "target": "Pay"})), &els).unwrap().unwrap_err();
        assert!(refused.starts_with("not clicked: button \u{201c}Pay (disabled)\u{201d} is disabled"), "{refused}");
        let ok = pick(&call(json!({"target": "Gift wrap"})), &els).unwrap().unwrap();
        assert_eq!(ok.args["target"], "Gift wrap: off");
    }

    #[test]
    fn what_an_action_changed_is_said_in_one_line() {
        let old = [el("AXButton", "Equals", 0.0), el("AXStaticText", "11 x 12", 0.0)];
        let new = [el("AXButton", "Equals", 0.0), el("AXStaticText", "924", 0.0)];
        let a = Around::default();
        assert_eq!(changes(&old, &new, &a, &a, true, false).unwrap(), "Since your last action: text \u{201c}11 x 12\u{201d} is now \u{201c}924\u{201d}");
        assert!(changes(&old, &old, &a, &a, false, false).is_none() && changes(&[], &new, &a, &a, true, false).is_none());
        assert_eq!(changes(&old, &old, &a, &a, true, false).unwrap(), "Nothing on screen changed since your last action.");
        assert_eq!(changes(&old, &old[..1], &a, &a, true, false).unwrap(), "Since your last action: gone: text \u{201c}11 x 12\u{201d}");
        let many: Vec<Element> = (0..9).map(|i| el("AXButton", &format!("b{i}"), 0.0)).collect();
        assert!(changes(&old, &many, &a, &a, true, false).is_none(), "a new screen is not a change line");
        assert!(changes(&old, &new, &a, &a, true, true).is_none() && changes(&old, &old, &a, &a, true, true).is_none(), "the list's own changed lines say it");
        let slot = [old[0].clone(), el(GONE, "", 0.0), old[1].clone()];
        assert_eq!(changes(&slot, &old, &a, &a, true, false).unwrap(), "Nothing on screen changed since your last action.", "a gone slot is not on screen");
    }

    #[test]
    fn the_window_full_screen_and_focus_are_said_too() {
        let old = [el("AXSearchField", "What do you want to play?", 0.0), el("AXFullScreenButton", "zoom", 400.0)];
        let was = Around { window: Some("Spotify | Spotify".into()), ..Around::default() };
        let full = Around { full: true, focus: Some(old[0].clone()), ..was.clone() };
        let got = changes(&old, &old, &was, &full, true, false).unwrap();
        assert_eq!(got, "Since your last action: the window went full screen (esc or ctrl+cmd+f leaves it); focus moved to search field \u{201c}What do you want to play?\u{201d}");
        assert_eq!(changes(&old, &old, &was, &full, true, true).unwrap(), got, "a list delta does not hide what the list cannot show");
        assert_eq!(changes(&old, &old, &full, &full, true, false).unwrap(), "Nothing on screen changed since your last action.", "the same focus is not a move");
        let display = |x: f64, w: f64| Some(Element { role: "AXTextField".into(), label: String::new(), frame: (x, 10.0, w, 20.0) });
        let (short, long) = (Around { focus: display(300.0, 40.0), ..full.clone() }, Around { focus: display(260.0, 80.0), ..full.clone() });
        assert!(changes(&old, &old, &short, &long, true, false).unwrap().starts_with("Nothing"), "a right-aligned display that grew left is the same focus");
        let other = Around { window: Some("Finder | Downloads".into()), ..was.clone() };
        let many: Vec<Element> = (0..9).map(|i| el("AXButton", &format!("b{i}"), 0.0)).collect();
        assert_eq!(changes(&old, &many, &was, &other, true, false).unwrap(), "Since your last action: the front window is now Finder | Downloads");
        assert_eq!(end_of("Dear Mira,\n\n\nthanks"), "Dear Mira, ⏎ ⏎ thanks");
        assert_eq!((one_line("a  b\r\nc\n").as_str(), one_line("c").as_str(), one_line(" \n\n").as_str()), ("a b ⏎ c ⏎", "c", ""));
        assert!(end_of(&"x".repeat(90)).starts_with('…'));
    }

    #[test]
    fn a_click_on_another_row_than_its_reason_names_is_seen() {
        let row = |y: f64, text: &str| [Element { frame: (0.0, y, 200.0, 20.0), ..el("AXStaticText", text, 0.0) }, Element { frame: (300.0, y, 60.0, 20.0), ..el("AXButton", "Choose", 0.0) }];
        let page: Vec<Element> = [row(0.0, "clasp, 11 euro, in stock: yes"), row(40.0, "glass, 26 euro, in stock: yes"), row(80.0, "music box, 45 euro, in stock: no")].concat();
        let on = |id: u64, reason: &str| other_row(&call(json!({"id": id, "target": "Choose", "reason": reason})), &page);
        assert!(on(4, "selecting the most expensive in-stock part (drawer, 27 euro)").unwrap().0.contains("You gave [4]"), "a row of the page before");
        assert!(on(4, "the glass of 26 euro").is_none() && on(2, "the glass of 26 euro").unwrap().0.contains("fits [4] at “glass, 26 euro"));
        assert_eq!((on(2, "the glass of 26 euro").unwrap().1.as_str(), on(4, "").unwrap().1.as_str()), ("clicked [2], the reason fits [4]", "clicked [4], the reason fits no row"), "no words of the screen in the record");
        let two: Vec<Element> = [row(0.0, "glass, 26 euro, in stock"), row(40.0, "music box, 45 euro, sold out")].concat();
        assert!(other_row(&call(json!({"id": 2, "target": "Choose", "reason": "the most expensive in-stock part (drawer at 27 euro, on page 3)"})), &two).is_some(), "in stock too, at another price");
        // No reason names no row. With one control of that name none is needed.
        assert!(on(4, "").is_some() && other_row(&call(json!({"id": 2, "target": "Choose", "reason": "x y"})), &page[..2]).is_none());
        let people: Vec<Element> = [row(0.0, "Mira Bakker, paint, 230 euro"), row(40.0, "Sam de Wit, paint, 230 euro"), row(80.0, "Mira Bakker, glue, 45 euro")].concat();
        let on = |id: u64| other_row(&call(json!({"id": id, "target": "Choose", "reason": "Approving Mira Bakker's paint expense only"})), &people).is_some();
        assert_eq!([on(2), on(4), on(6)], [false, true, true], "half of the words is another row");
    }

    #[test]
    fn a_full_sheet_shows_its_filled_part_and_the_row_below() {
        let held = |c: char, r: u32| "ABC".contains(c) && r <= 6;
        let sheet: Vec<Element> = (1..=15u32).flat_map(|r| ('A'..='T').map(move |c| (c, r))).map(|(c, r)| el("AXTextField", &if held(c, r) { format!("{c}{r}: 9") } else { format!("{c}{r}") }, f64::from(r) * 20.0)).collect();
        let got = lean(sheet);
        assert!(got.len() == 21 && got.iter().any(|e| e.label == "C7") && !got.iter().any(|e| e.label == "D1"), "{}", got.len());
        let few = lean(vec![el("AXTextField", "D1", 0.0), el("AXTextField", "A1: 9", 20.0)]);
        assert_eq!(few.len(), 2, "a short list keeps them all");
    }

    #[test]
    fn controls_come_before_text_and_long_labels_are_cut() {
        let got = lean(vec![el("AXStaticText", "hi", 0.0), el("AXButton", "Send", 0.0)]);
        assert_eq!(got[0].label, "Send");
        let l = list(None, &[el("AXStaticText", &"a".repeat(90), 0.0)]);
        assert!(l.contains(&format!("{}…", "a".repeat(60))) && !l.contains(&"a".repeat(61)));
        let l = list(None, &[el("AXTextArea", &format!("…{}Total: 9", "a".repeat(80)), 0.0)]);
        assert!(l.contains("Total: 9\u{201d}"), "an end-kept label keeps its end: {l}");
        let note = "Order BOX-484 for Mira Bakker ⏎ 27 boxes at 3 euro each ⏎ Total: 81 euro";
        assert!(list(None, &[el("AXTextArea", note, 0.0)]).contains(note), "a text box shows what ax kept of it, whole");
    }
}
