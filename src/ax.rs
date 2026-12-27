//! What is on screen at a point, from the macOS Accessibility API: the
//! button, link or field there, its label and its frame. Used to check a
//! click before and after it happens ("is that really the Polish button?")
//! instead of trusting that any change on screen meant it worked.
//!
//! The matching logic is plain Rust and tested everywhere; the lookups are
//! macOS only and return nothing elsewhere.

/// One element of another app's interface.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Element {
    /// AXButton, AXLink, AXTextField, ...
    pub role: String,
    /// Its visible name: title, description, or placeholder.
    pub label: String,
    /// Screen points, top-left origin: x, y, width, height.
    pub frame: (f64, f64, f64, f64),
}

impl Element {
    pub fn center(&self) -> (f64, f64) {
        (self.frame.0 + self.frame.2 / 2.0, self.frame.1 + self.frame.3 / 2.0)
    }

    pub fn contains(&self, p: (f64, f64)) -> bool {
        p.0 >= self.frame.0
            && p.0 <= self.frame.0 + self.frame.2
            && p.1 >= self.frame.1
            && p.1 <= self.frame.1 + self.frame.3
    }

    /// "button “Polish”", for the model.
    pub fn describe(&self) -> String {
        if self.role == "AXUnseen" {
            return "nothing that looks like it on the newest frame".into();
        }
        let kind = match self.role.trim_start_matches("AX") {
            // A window's own buttons: their label is a help text ("this button also has an action to zoom the
            // window"), and a 35B clicked it as "the search field" (live, 2026-12-19). The kind alone names them.
            "CloseButton" => return "window close button".into(),
            "MinimizeButton" => return "window minimize button".into(),
            "ZoomButton" => return "window zoom button".into(),
            "FullScreenButton" => return "window full screen button".into(),
            "StaticText" => "text",
            "TextField" | "TextArea" | "ComboBox" => "text box",
            "SearchField" => "search field",
            "PopUpButton" | "MenuButton" => "menu button",
            "MenuItem" => "menu item",
            "MenuBarItem" => "menu",
            "CheckBox" => "checkbox",
            "RadioButton" => "option",
            "Button" => "button",
            "Link" => "link",
            "Image" => "image",
            "Tab" => "tab",
            "Cell" | "Row" => "row",
            // Located on the screenshot by the decider model.
            "Found" => "spot found on the screenshot as",
            _ => "element",
        };
        if self.label.is_empty() {
            format!("an unlabelled {kind}")
        } else {
            format!("{kind} \u{201c}{}\u{201d}", self.label)
        }
    }
}

/// Roles a click is meant for. A hit on text inside a button is a hit on
/// the button.
const ACTIONABLE: &[&str] = &[
    "AXButton", "AXLink", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "AXCheckBox", "AXRadioButton",
    "AXPopUpButton", "AXComboBox", "AXTextField", "AXTextArea", "AXTab", "AXDisclosureTriangle",
    "AXIncrementor", "AXSlider", "AXCell", "AXRow", "AXSearchField", "AXSwitch", "AXToggle",
    "AXCloseButton", "AXMinimizeButton", "AXZoomButton", "AXFullScreenButton",
];

/// Subroles that say what a control is better than its role (a button, a text field): an element with one is
/// known by it, as its `role`.
pub const SUBROLES: &[&str] = &["AXCloseButton", "AXMinimizeButton", "AXZoomButton", "AXFullScreenButton", "AXSearchField"];

pub fn actionable(role: &str) -> bool {
    ACTIONABLE.contains(&role)
}

/// How long a click that changed nothing marks its spot as dead.
pub const DEAD_FOR: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether two recent clicks that changed nothing landed near `p`.
pub fn dead_spot(spots: &[((i32, i32), std::time::Instant)], p: (i32, i32), now: std::time::Instant) -> bool {
    spots
        .iter()
        .filter(|(q, at)| now.duration_since(*at) < DEAD_FOR && ((q.0 - p.0) as f64).hypot((q.1 - p.1) as f64) <= 24.0)
        .count()
        >= 2
}

/// The card or icon that `caption` is the name under: an actionable
/// element at least 32 pt square, right above it (overlapping or at most
/// 16 pt up), spanning the caption's middle.
pub fn tile_above(caption: &Element, near: &[Element]) -> Option<Element> {
    let (cx, cy) = caption.center();
    let top = caption.frame.1;
    near.iter()
        .filter(|e| actionable(&e.role) && e.frame.2 >= 32.0 && e.frame.3 >= 32.0)
        .filter(|e| cx >= e.frame.0 && cx <= e.frame.0 + e.frame.2 && !e.contains((cx, cy)))
        .map(|e| (top - (e.frame.1 + e.frame.3), e))
        .filter(|(gap, e)| *gap <= 16.0 && *gap >= -e.frame.3 / 2.0)
        .min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
        .map(|(_, e)| e.clone())
}

/// Roles whose click is a plain press, safe to do through AXPress. Not
/// fields (they need the caret where the click is), cells, rows, sliders
/// or combo boxes (where the click lands matters).
const PRESSABLE: &[&str] = &[
    "AXButton", "AXLink", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "AXCheckBox", "AXRadioButton",
    "AXPopUpButton", "AXTab", "AXDisclosureTriangle", "AXSwitch", "AXToggle",
    "AXCloseButton", "AXMinimizeButton", "AXZoomButton", "AXFullScreenButton",
];

pub fn pressable(role: &str) -> bool {
    PRESSABLE.contains(&role)
}

/// Why a press that went out counts as not done: the app gave an error for it.
pub const REFUSED: &str = "the press was refused";

/// Said after a disabled control's label (and its state).
const DISABLED: &str = " (disabled)";
/// A state longer than this is part of a name with a colon in it (`Note: read this first`), not a state.
pub(crate) const STATE_MAX: usize = 30;

/// A control's label with its state, the one place a state goes into a label (`state_of` reads it back): `Size:
/// Medium` (a pop-up's chosen option), `Gift wrap: on`, `Express: selected`, `Pay (disabled)`, `Gift wrap: on
/// (disabled)`. Named only by its name, a Chrome `<select>` looked the same before and after a 35B picked an option
/// (bench 2026-12-21), and a checkbox looked the same on and off, so a 4-step task took 69 (2026-12-21). An unnamed
/// control stays unnamed; an unnamed pop-up (most AppKit ones) is its value alone, as before.
pub fn stated(name: &str, state: Option<&str>, enabled: bool) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut s = match state.map(str::trim).filter(|v| !v.is_empty() && *v != name) {
        Some(v) => format!("{name}: {v}"),
        None => name.to_string(),
    };
    if !enabled {
        s.push_str(DISABLED);
    }
    s
}

/// The name and the state of a label `stated` made: (`Gift wrap`, `on`), (`Pay`, `disabled`), (`Gift wrap`, `on,
/// disabled`); the state is empty when it has none. The name is the label's start.
pub fn state_of(label: &str) -> (&str, String) {
    let (rest, off) = label.strip_suffix(DISABLED).map_or((label, false), |r| (r, true));
    let (name, st) = rest.rsplit_once(": ").filter(|(_, s)| s.chars().count() <= STATE_MAX).unwrap_or((rest, ""));
    let st = match (st, off) {
        (s, false) => s.to_string(),
        ("", true) => "disabled".into(),
        (s, true) => format!("{s}, disabled"),
    };
    (name, st)
}

/// A control's whole name for the guard. Only what is surely a state goes off its end: “Step 3: Pay now” is no “Step 3”.
pub fn own_name(label: &str) -> &str {
    let label = label.strip_suffix(DISABLED).unwrap_or(label);
    let state = |s: &str| s.split(", ").all(|w| matches!(w, "on" | "off" | "mixed" | "selected" | "expanded" | "collapsed"));
    label.rsplit_once(": ").filter(|(_, s)| state(s)).map_or(label, |(name, _)| name)
}

/// A focused control's name for the send guards (`guard::Target`, `return_sends`): its name without its state, and
/// never what a text box holds. A box with no name is listed by what it holds (`mac::name`): its name is empty, so a
/// reminder that reads "Send the invoice" is not a message box. `held` is the box's value.
pub fn field_name<'a>(e: &'a Element, held: Option<&str>) -> &'a str {
    if !takes_text(&e.role) {
        return own_name(&e.label);
    }
    let label = e.label.strip_suffix(DISABLED).unwrap_or(&e.label);
    if let Some(name) = label.strip_suffix(FILLED).and_then(|n| n.strip_suffix(": ")) {
        return name;
    }
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace() && !matches!(c, '\u{23ce}' | '\u{2026}')).collect::<String>();
    // Empty: nothing of its label is a text in it. “Step 2: Security code: 3 digits” is no “Step 2”.
    if held.is_some_and(|h| squash(h).is_empty()) {
        return if label == "empty" { "" } else { own_name(label) };
    }
    let held = held.map(squash).unwrap_or_default();
    // “Message: BOX-484: ready” is the box “Message”: the name ends where what it holds begins, or the end of that. Read while it
    // is typed the two can differ: then the longest rest that `stated` puts there.
    let cuts = || label.match_indices(": ").map(|(at, _)| (&label[..at], &label[at + 2..]));
    let holds = |rest: &str| squash(rest) == held || rest.starts_with('\u{2026}') && held.ends_with(&squash(rest));
    let name = cuts().find(|(_, rest)| !held.is_empty() && holds(rest)).or_else(|| cuts().find(|(_, rest)| rest.chars().count() <= STATE_MAX)).map_or(label, |(name, _)| name);
    // All it holds, or its end after a cut (`…` first).
    let l = squash(&e.label);
    let by_what_it_holds = !l.is_empty() && (l == held || (e.label.starts_with('\u{2026}') && held.ends_with(&l)));
    if e.label == "empty" || by_what_it_holds { "" } else { name }
}

/// What the list says in place of the text in a box for a password or a code.
pub const FILLED: &str = "filled in";

/// The name that the list gives a box for a password or a code, which always says that it is one. None for any other box.
/// `secure`: macOS hides its text. A box with no name is `name`d by what it holds (`mac::name`). `asked`: whether the window
/// speaks of a password or a code; None when it is too big to know.
pub fn secret_name(name: &str, held: &str, secure: bool, asked: impl FnOnce() -> Option<bool>) -> Option<String> {
    use crate::guard::{asks_code, secret_box, some_code};
    let by_what_it_holds = name == "empty" || !held.is_empty() && (name == held || name.strip_prefix('\u{2026}').is_some_and(|end| held.ends_with(end)));
    let n = held.chars().count();
    // “482 913”, “abcd-efgh-ijkl”. “Code” can also be a line of a program.
    let code = (1..=24).contains(&n) && held.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-'));
    if by_what_it_holds || name.is_empty() {
        // A password that is shown, or a code. Not a sentence.
        let one = (1..=64).contains(&n) && (!held.contains(' ') || code && held.chars().all(|c| !c.is_alphabetic()));
        return if secure { Some("Password".into()) } else { (one && asked() != Some(false)).then(|| "Password or code".into()) };
    }
    if secret_box(name) || code && (some_code(name) || asks_code(name)) {
        return Some(name.into());
    }
    if secure {
        return Some(format!("{name} (password)"));
    }
    // One box for each digit. Not every number there: the owner reads “Quantity: 3” in the question about an order.
    let of_digit = |w: &str| matches!(w, "digit" | "cijfer" | "character" | "teken");
    let part = name.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(of_digit) || !name.chars().any(char::is_alphabetic);
    (part && code && asked() == Some(true)).then(|| name.into())
}

/// `label` with none of `secrets` in it: Chrome names a row of a table by all that stands in it, the text of a code box too.
pub fn without(label: &str, secrets: &[String]) -> String {
    let mut label = label.to_string();
    for s in secrets.iter().filter(|s| s.chars().count() >= 3) {
        // Whole words only: a password “test” is not in “latest”.
        let joined = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let mut from = 0;
        while let Some(at) = label[from..].find(s.as_str()).map(|i| from + i) {
            let end = at + s.len();
            if joined(label[..at].chars().next_back()) || joined(label[end..].chars().next()) {
                from = end;
            } else {
                label.replace_range(at..end, "\u{2026}");
                from = at + '\u{2026}'.len_utf8();
            }
        }
    }
    // One box for each digit: “7 3 9 1”, “7391”. Which box gave which one is not known here.
    let one = |w: &str| secrets.iter().any(|s| s.chars().count() == 1 && s == w);
    if secrets.iter().filter(|s| s.chars().count() == 1).count() < 4 {
        return label;
    }
    let mut out: Vec<String> = Vec::new();
    let mut run = 0;
    for w in label.split(' ') {
        run = if one(w) { run + 1 } else { 0 };
        out.push(if (4..=10).contains(&w.chars().count()) && w.chars().all(|c| one(&c.to_string())) { "\u{2026}".into() } else { w.into() });
        if run >= 4 {
            out.truncate(out.len() - if run == 4 { 4 } else { 2 });
            out.push("\u{2026}".into());
        }
    }
    out.join(" ")
}

/// Whether a text in the list stands for a password or a code that is there.
pub fn holds_secret(listed: &[Element]) -> bool {
    listed.iter().any(|e| takes_text(&e.role) && e.label.strip_suffix(DISABLED).unwrap_or(&e.label).ends_with(&format!(": {FILLED}")))
}

/// Whether the window asks for a password or a code. A long text can speak of one: that is no box for it.
pub fn asks_secret(listed: &[Element]) -> bool {
    holds_secret(listed) || listed.iter().any(|e| takes_text(&e.role) && e.role != "AXTextArea" && (crate::guard::secret_box(&e.label) || crate::guard::some_code(field_name(e, None))))
}

/// Whether a listed label says its control is disabled.
pub fn disabled(label: &str) -> bool {
    label.ends_with(DISABLED)
}

/// A control's state in the list's fixed words, from the attributes its role has (`num` reads one as a number, a
/// boolean as 0 or 1): a checkbox or switch `on`, `off` or `mixed`; a radio button (an option, an AppKit tab)
/// `selected`; a tab, row or cell `selected`; a disclosure triangle, or a button, link or row that opens something,
/// `expanded` or `collapsed`. None when it has none. Only the attributes the role needs are read: each is a call into
/// the app.
pub fn state_words(role: &str, num: impl Fn(&str) -> Option<i64>) -> Option<String> {
    let mut w = Vec::new();
    match role {
        "AXCheckBox" | "AXSwitch" | "AXToggle" => w.extend(num("AXValue").map(|v| match v {
            0 => "off",
            1 => "on",
            _ => "mixed",
        })),
        "AXRadioButton" => w.extend(num("AXValue").filter(|v| *v == 1).map(|_| "selected")),
        "AXDisclosureTriangle" => w.extend(num("AXValue").map(|v| if v == 0 { "collapsed" } else { "expanded" })),
        "AXTab" | "AXRow" | "AXCell" => w.extend(num("AXSelected").filter(|v| *v != 0).map(|_| "selected")),
        _ => {}
    }
    // Chrome answers AXExpanded false on every button and link of a page, so `collapsed` is said only where something
    // can open: a menu button, a row, a control with a pop-up (every web button read "collapsed", mini 2026-12-21).
    if matches!(role, "AXButton" | "AXMenuButton" | "AXLink" | "AXRow") {
        match num("AXExpanded") {
            Some(0) if matches!(role, "AXMenuButton" | "AXRow") || num("AXHasPopup").is_some_and(|v| v != 0) => w.push("collapsed"),
            Some(0) | None => {}
            Some(_) => w.push("expanded"),
        }
    }
    (!w.is_empty()).then(|| w.join(", "))
}

/// Whether two frames are the same element's (a point or two apart).
pub fn same_frame(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    (a.0 - b.0).abs() <= 2.0 && (a.1 - b.1).abs() <= 2.0 && (a.2 - b.2).abs() <= 2.0 && (a.3 - b.3).abs() <= 2.0
}

/// Something a click can be meant for: a control, or a small piece of text
/// or image (a label, an icon). Not a page, window or section, whose name
/// (a page title) says nothing about where the click went.
fn clickable(e: &Element) -> bool {
    actionable(&e.role) || (matches!(e.role.as_str(), "AXStaticText" | "AXImage") && e.frame.2 * e.frame.3 <= 400.0 * 120.0)
}

/// Words that describe the kind of thing, not which one.
const FILLER: &[&str] = &[
    "a", "an", "the", "on", "click", "clicking", "press", "tap", "select", "open", "button", "link", "icon",
    "tab", "menu", "item", "field", "box", "text", "option", "checkbox", "to", "of", "in", "at", "for", "my",
    "it", "this", "that", "and", "then", "into", "inside", "top", "bottom", "left", "right", "new",
];

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// The words that name the target: "Click the Polish button" → ["polish"].
pub fn target_words(target: &str) -> Vec<String> {
    words(target).into_iter().filter(|w| !FILLER.contains(&w.as_str())).collect()
}

/// How well an element's label names the target. A control's label is
/// often a short name and then a description ("see more, visually reveals
/// content which is already detected by screen readers"): its name is the
/// part before the first comma or semicolon.
pub fn label_score(role: &str, label: &str, target: &[String]) -> u32 {
    let s = score(label, target);
    if s > 0 || !actionable(role) {
        return s;
    }
    match label.split([',', ';', '(']).next() {
        Some(name) if name.len() < label.len() => score(name, target),
        _ => 0,
    }
}

/// How well a label names the target: 0 = not at all, higher is better.
pub fn score(label: &str, target: &[String]) -> u32 {
    if target.is_empty() {
        return 0;
    }
    let lw = words(label);
    if lw.is_empty() {
        return 0;
    }
    let has = |t: &String| {
        lw.iter().any(|w| {
            w == t || (t.len() >= 4 && w.starts_with(t.as_str())) || (w.len() >= 4 && t.starts_with(w.as_str()))
        })
    };
    let found = target.iter().filter(|t| has(t)).count();
    if found < target.len() {
        // Most of a long name ("Send email now") is still a match.
        if target.len() >= 3 && found * 3 >= target.len() * 2 {
            return 1;
        }
        return 0;
    }
    // Every target word is there; a label that is just those words wins.
    // A sentence that mentions the word is text, not the control.
    let extra = lw.len().saturating_sub(target.len()) as u32;
    if extra > 4 {
        return 0;
    }
    EXACT - extra
}

/// The score of a label that is exactly the target's words.
const EXACT: u32 = 10;

/// What to do about a click aimed at `p` and meant for `target`, given the
/// element under `p` and labelled elements near it.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Nothing to go on (no target named, or no accessibility info here).
    Unknown,
    /// The element under the point is the target.
    Hit(Element),
    /// The point is off; the target is nearby: click its centre instead.
    Moved { to: Element, from: Option<Element> },
    /// Under the point is something else, and nothing near it is named
    /// like the target.
    Wrong { under: Element },
}

/// How far from the aimed point a same-named element may be to move the
/// click there (screen points). Further away is likely a different one.
pub const SNAP: f64 = 160.0;

/// For a click that closes, deletes or leaves something, how far a slip
/// may be fixed. Many such buttons share one name (every tab has a
/// "Close"), and moving onto the wrong one can't be undone.
pub const RISKY_SNAP: f64 = 24.0;

/// Links that only show on keyboard focus ("Skip to main content"): in the
/// accessibility tree, at a place on screen, but not visible there.
pub fn hidden_helper(label: &str) -> bool {
    let l = label.trim().to_lowercase();
    ["skip to ", "skip navigation", "jump to ", "keyboard shortcuts"].iter().any(|p| l.starts_with(p))
}

/// Target words that close, delete or leave something.
pub fn risky(tw: &[String]) -> bool {
    const RISKY: &[&str] =
        &["close", "delete", "remove", "discard", "trash", "quit", "unfollow", "unsubscribe", "leave", "logout", "signout"];
    tw.iter().any(|w| RISKY.contains(&w.as_str())) || (tw.iter().any(|w| w == "sign") && tw.iter().any(|w| w == "out"))
}

/// Target words that only say "the box you type into" ("Search", "search
/// bar"): any text field under the point is that.
fn names_a_field(tw: &[String]) -> bool {
    const FIELD: &[&str] = &["search", "searchbar", "searchbox", "query", "find", "url", "address", "bar", "input", "type", "here"];
    tw.iter().all(|w| FIELD.contains(&w.as_str()))
}

pub fn decide(p: (f64, f64), target: &str, under: Option<Element>, nearby: &[Element]) -> Check {
    let tw = target_words(target);
    if tw.is_empty() {
        return match under {
            Some(e) if !e.label.is_empty() => Check::Hit(e),
            _ => Check::Unknown,
        };
    }
    if let Some(e) = &under
        && clickable(e)
        && label_score(&e.role, &e.label, &tw) > 0
    {
        return Check::Hit(e.clone());
    }
    if let Some(e) = &under
        && takes_text(&e.role)
        && names_a_field(&tw)
    {
        return Check::Hit(e.clone());
    }
    let helpers_ok = hidden_helper(target);
    let snap = if risky(&tw) { RISKY_SNAP } else { SNAP };
    let dist = |e: &Element| {
        if e.contains(p) {
            return 0.0;
        }
        let c = e.center();
        (c.0 - p.0).hypot(c.1 - p.1)
    };
    let scored: Vec<_> = nearby
        .iter()
        .filter(|e| clickable(e) && e.frame.2 >= 4.0 && e.frame.3 >= 4.0)
        // Hidden copies sit off screen (negative or far-out positions).
        .filter(|e| e.frame.0 + e.frame.2 > 0.0 && e.frame.1 + e.frame.3 > 0.0 && e.frame.0 < 20000.0 && e.frame.1 < 20000.0)
        .filter(|e| helpers_ok || !hidden_helper(&e.label))
        .map(|e| (label_score(&e.role, &e.label, &tw), dist(e), e))
        .filter(|(s, _, _)| *s > 0)
        .collect();
    // Close to the aim: the model was a little off. Best name, then nearest.
    let near = scored
        .iter()
        .filter(|(_, d, _)| *d <= snap)
        .max_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    // Anywhere in the window: the model's pointing can be hundreds of
    // points off while the name it gives is right. Only to the one element
    // named exactly that: "Show more" far from an aim at "more" is another.
    let anywhere = || {
        if snap < SNAP {
            return None;
        }
        let mut exact = scored.iter().filter(|(s, _, _)| *s == EXACT);
        match (exact.next(), exact.next()) {
            (Some(e), None) => Some(e),
            _ => None,
        }
    };
    if let Some((_, _, e)) = near.or_else(anywhere) {
        return Check::Moved { to: (*e).clone(), from: under };
    }
    match under {
        // An unlabelled or plain-text spot says little: the model may be
        // aiming at an icon the accessibility tree doesn't name.
        Some(e) if actionable(&e.role) && !e.label.is_empty() => Check::Wrong { under: e },
        _ => Check::Unknown,
    }
}

/// Whether a click on `asked`, a control of the list, would go to that one: its own name must be there, and no name that
/// only looks like it. “Archive order 900” was pressed for “Archive order 100”, which had scrolled away (2026-12-27).
pub fn is_asked(asked: &Element, check: &Check) -> bool {
    // The label of a menu button ends with what is chosen in it.
    let own = |e: &Element| if e.role == "AXPopUpButton" { state_of(&e.label).0.to_string() } else { own_name(&e.label).to_string() };
    let name = |e: &Element| crate::guard::untimed(&own(e)).trim().to_lowercase();
    let (there, moved) = match check {
        Check::Hit(e) => (e, false),
        Check::Moved { to, .. } => (to, true),
        // A text can lie in a link with a name of its own.
        Check::Wrong { .. } => return !pressable(&asked.role),
        Check::Unknown => return true,
    };
    let (want, is) = (name(asked), name(there));
    // The same button with a description after its name (“Archive, opens a window”; “Archive all” is another), or a text or a row
    // around it with all its words.
    let described = |long: &str, short: &str| !short.is_empty() && long.strip_prefix(short).is_some_and(|more| more.trim_start().starts_with([',', ';', '(']));
    let same = there.role == asked.role && same_frame(there.frame, asked.frame) && (described(&is, &want) || described(&want, &is));
    let words = target_words(&asked.label);
    let whole = label_score(&there.role, &there.label, &words) > 1;
    let around = !moved && if pressable(&asked.role) { whole && !pressable(&there.role) } else { whole || words.is_empty() };
    // A cell of the row that was asked for.
    let (a, t) = (asked.frame, there.frame);
    let inside = t.0 >= a.0 - 2.0 && t.1 >= a.1 - 2.0 && t.0 + t.2 <= a.0 + a.2 + 2.0 && t.1 + t.3 <= a.1 + a.3 + 2.0;
    let part = !moved && inside && !pressable(&asked.role) && !pressable(&there.role) && self::words(&is).iter().all(|w| self::words(&want).contains(w));
    !is.is_empty() && (is == want || same || around || part)
}

/// Whether an element's centre is on the main display (`size` in points,
/// origin top-left). Only that display is captured and controlled, so an
/// element named like the target but on another display is not the one
/// the model saw.
/// Every control in `elements` whose label matches `target` best, one per
/// control (a link and the text inside it count once), and whether that
/// best match is exact. Several means same-named controls ("View job" on
/// each job card): which one is meant needs the task or the model's aim.
pub fn best_named(target: &str, elements: &[Element]) -> (bool, Vec<Element>) {
    let tw = target_words(target);
    if tw.is_empty() {
        return (false, Vec::new());
    }
    let helpers_ok = hidden_helper(target);
    let scored: Vec<(u32, &Element)> = elements
        .iter()
        .filter(|e| clickable(e) && e.frame.2 >= 4.0 && e.frame.3 >= 4.0)
        .filter(|e| e.frame.0 + e.frame.2 > 0.0 && e.frame.1 + e.frame.3 > 0.0 && e.frame.0 < 20000.0 && e.frame.1 < 20000.0)
        .filter(|e| helpers_ok || !hidden_helper(&e.label))
        .map(|e| (label_score(&e.role, &e.label, &tw), e))
        .filter(|(s, _)| *s > 0)
        .collect();
    let Some(best) = scored.iter().map(|(s, _)| *s).max() else { return (false, Vec::new()) };
    let mut top: Vec<&Element> = scored.into_iter().filter(|(s, _)| *s == best).map(|(_, e)| e).collect();
    // Largest first, so a link is kept and the text inside it dropped.
    top.sort_by(|a, b| (b.frame.2 * b.frame.3).total_cmp(&(a.frame.2 * a.frame.3)));
    let mut kept: Vec<Element> = Vec::new();
    for e in top {
        if !kept.iter().any(|k| k.contains(e.center())) {
            kept.push(e.clone());
        }
    }
    // "the Share button", "the Search field": among same-named controls,
    // the kind the user named, if any is that kind.
    if kept.len() > 1
        && let Some(roles) = role_hint(target)
    {
        let only: Vec<Element> = kept.iter().filter(|e| roles.contains(&e.role.as_str())).cloned().collect();
        if !only.is_empty() {
            kept = only;
        }
    }
    // Reading order: rows (within 8 pt) top to bottom, then left to right.
    kept.sort_by(|a, b| {
        let row = |e: &Element| (e.frame.1 / 8.0).round() as i64;
        row(a).cmp(&row(b)).then(a.frame.0.total_cmp(&b.frame.0))
    });
    (best == EXACT, kept)
}

/// The kinds of control a target's own words name ("button", "link",
/// "field", "tab"…), from freefall's ROLE_WORDS.
pub fn role_hint(target: &str) -> Option<&'static [&'static str]> {
    const TEXT: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
    const BUTTON: &[&str] = &["AXButton", "AXMenuButton", "AXPopUpButton"];
    target.split(|c: char| !c.is_alphanumeric()).find_map(|w| match w.to_lowercase().as_str() {
        "field" | "box" | "input" | "textbox" | "searchbox" | "bar" => Some(TEXT),
        "button" => Some(BUTTON),
        "link" => Some(&["AXLink"][..]),
        "checkbox" => Some(&["AXCheckBox"][..]),
        "tab" => Some(&["AXTab", "AXRadioButton"][..]),
        "menu" => Some(&["AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem"][..]),
        _ => None,
    })
}

/// Same-named controls minus those covered by something else (an open
/// dialog, sheet or menu over the page: "Send" in the dialog, not the one
/// behind it), when at least one is on top; else all of them. From
/// freefall's layers, which put what is on top first.
pub fn uncovered(named: Vec<Element>, on_top: impl Fn(&Element) -> bool) -> Vec<Element> {
    if named.len() < 2 {
        return named;
    }
    let top: Vec<Element> = named.iter().filter(|e| on_top(e)).cloned().collect();
    if top.is_empty() { named } else { top }
}

/// Whether `e`'s label has every word of `target` ("APPLY FOR THIS ROLE"
/// for "Apply"), not just some of them.
pub fn names_all(e: &Element, target: &str) -> bool {
    label_score(&e.role, &e.label, &target_words(target)) > 1
}

/// Whether `label` itself carries the ordinal word in `target` ("Last name
/// (optional)" for "Last name"): then that control is meant, not a position.
pub fn label_says_ordinal(label: &str, target: &str) -> bool {
    let Some(word) = target.split_whitespace().find(|w| ordinal(&format!("{w} zebra")).is_some()) else { return false };
    let word = word.to_lowercase();
    label.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w == word)
}

/// "second View job", "the 3rd Reply", "last Like": the position asked
/// for (1-based, -1 for last) and the label without it. From freefall's
/// live/resolve.py.
pub fn ordinal(target: &str) -> Option<(i32, String)> {
    const ORDINALS: &[(&str, i32)] = &[
        ("first", 1), ("1st", 1), ("second", 2), ("2nd", 2), ("third", 3), ("3rd", 3), ("fourth", 4), ("4th", 4),
        ("fifth", 5), ("5th", 5), ("sixth", 6), ("6th", 6), ("seventh", 7), ("7th", 7), ("eighth", 8), ("8th", 8),
        ("ninth", 9), ("9th", 9), ("tenth", 10), ("10th", 10), ("last", -1),
    ];
    let words: Vec<&str> = target.split_whitespace().collect();
    let (i, n) = words.iter().enumerate().find_map(|(i, w)| {
        let w = w.to_lowercase();
        ORDINALS.iter().find(|(o, _)| *o == w).map(|(_, n)| (i, *n))
    })?;
    let rest: Vec<&str> = words
        .iter()
        .enumerate()
        .filter(|(j, w)| *j != i && !(*j + 1 == i && w.eq_ignore_ascii_case("the")) && !w.eq_ignore_ascii_case("one"))
        .map(|(_, w)| *w)
        .collect();
    let label = rest.join(" ");
    (!target_words(&label).is_empty()).then_some((n, label))
}

pub fn on_display(e: &Element, size: (f64, f64)) -> bool {
    let (x, y) = e.center();
    (0.0..size.0).contains(&x) && (0.0..size.1).contains(&y)
}

#[test]
fn only_what_is_wholly_out_of_view_is_scrolled_away() {
    let w = (0.0, 40.0, 1200.0, 700.0);
    let row = |y: f64| scrolled_away(w, (20.0, y, 300.0, 18.0));
    assert!(row(20.0) && row(740.0) && !row(30.0) && !row(400.0) && !row(730.0));
    // The page itself is longer than the window, and a holder with no size can have what is in view.
    assert!(!scrolled_away(w, (0.0, -900.0, 1200.0, 4000.0)) && !scrolled_away(w, (0.0, -900.0, 0.0, 0.0)));
}

/// Whether a page's element of frame `f` is wholly above or below the window `w`. One with no size says nothing of what
/// is in it.
pub fn scrolled_away(w: (f64, f64, f64, f64), f: (f64, f64, f64, f64)) -> bool {
    f.2 > 1.0 && f.3 > 1.0 && (f.1 + f.3 <= w.1 || f.1 >= w.1 + w.3)
}

/// Where typed text went, judged from the focused element afterwards.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    /// No way to tell (no accessibility info, or a password field).
    Unknown,
    /// The focused field now holds the text.
    Landed(Element),
    /// A field has focus but doesn't hold the text.
    Missing(Element),
    /// Nothing that takes text had focus: the keys went to the page or app.
    NoField(Option<Element>),
}

/// Roles that take typed text in some places and not in others: a web number field is an incrementor (so is a native
/// stepper, which takes none), a date or time field has a role of its own. Not a group: Chrome's own toolbar groups
/// pass the test below and the list filled with `text box “empty”` (probe 2026-12-21); an editable web region is a
/// text area in Chrome already.
const MAYBE_TEXT: &[&str] = &["AXIncrementor", "AXDateField", "AXTimeField"];

/// Whether a control of `role` takes typed text although its role is not a text box's: `edits` says whether it has the
/// text attributes (AXNumberOfCharacters) and a value that can be set: an editable text control. Either alone is not
/// enough: Chrome gives every group AXNumberOfCharacters (every page group read as `text box “empty”`, probe
/// 2026-12-21), and a native stepper's value can be set. Such a control is a text
/// box (`mac::role_of`). Chrome's number field was listed as `element “Quantity”` with no value, typing into it was
/// called "no text box in focus", and a 35B looped to the step limit (bench 2026-12-21).
pub fn as_text_box(role: &str, edits: impl FnOnce() -> bool) -> bool {
    MAYBE_TEXT.contains(&role) && edits()
}

/// `now` with the date or the time (`date`) that `text` says put in it, as people write one: `5 March 2027`, `March 5`,
/// `2027-03-05`, `5/3/2027` (in the Mac's order, `day_first`), `9:30`, `9:30 pm`. None when it says none.
pub fn when(text: &str, now: chrono::NaiveDateTime, date: bool, day_first: bool) -> Option<chrono::NaiveDateTime> {
    use chrono::{Datelike, NaiveDate, NaiveTime};
    let t = text.trim().replace(',', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if !date {
        let time = ["%H:%M", "%H:%M:%S", "%I:%M %p", "%I:%M%p"].iter().find_map(|f| NaiveTime::parse_from_str(&t, f).ok())?;
        return Some(now.date().and_time(time));
    }
    let numbers = if day_first { "%d/%m/%Y" } else { "%m/%d/%Y" };
    let with_year = format!("{t} {}", now.year());
    let read = |s: &str| ["%d %B %Y", "%B %d %Y", "%Y-%m-%d", numbers].iter().find_map(|f| NaiveDate::parse_from_str(s, f).ok());
    let day = read(&t.replace(['.', '-'], "/")).or_else(|| read(&t)).or_else(|| read(&with_year))?;
    // `5/3/27` is not the year 27.
    (day.year() >= 1000).then(|| day.and_time(now.time()))
}

/// The text that names the control at `frame` on its row: the nearest one to its left that ends in a colon (`Starts:`).
pub fn row_name(frame: (f64, f64, f64, f64), texts: &[Element]) -> Option<String> {
    let (x, y, _, h) = frame;
    let end = |t: &Element| t.frame.0 + t.frame.2;
    texts
        .iter()
        .filter(|t| t.label.len() > 1 && t.label.ends_with(':') && end(t) <= x + 4.0 && ((t.frame.1 + t.frame.3 / 2.0) - (y + h / 2.0)).abs() <= 8.0)
        .max_by(|a, b| end(a).total_cmp(&end(b)))
        .map(|t| t.label.trim_end_matches(':').trim().to_string())
}

/// Roles that take typed text.
pub fn takes_text(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
}

/// `focused`: the focused element after typing, its text value, and
/// whether it is a password field.
pub fn typed(focused: Option<(Element, Option<String>, bool)>, text: &str) -> Typed {
    let Some((e, value, secure)) = focused else { return Typed::Unknown };
    if !takes_text(&e.role) {
        return Typed::NoField(Some(e));
    }
    if secure {
        return Typed::Unknown;
    }
    let Some(value) = value else { return Typed::Unknown };
    // Compare words, not bytes: fields reflow spaces and line breaks, and
    // some (autocomplete, formatting) change the end. The last few words
    // typed must be there.
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let (v, t) = (norm(&value), norm(text));
    if t.is_empty() {
        return Typed::Landed(e);
    }
    let tail: Vec<&str> = t.split(' ').collect();
    let tail = tail[tail.len().saturating_sub(4)..].join(" ");
    if v.contains(&t) || v.contains(&tail) {
        Typed::Landed(e)
    } else {
        Typed::Missing(e)
    }
}

/// The attributes that make an app build its full Accessibility tree. Chromium and Electron build a page's tree only
/// when an assistive app asks: a fresh Chrome listed its toolbar and tabs and not one control of the page, and a 35B
/// wandered 150 steps (2026-12-21). The manual one first: the enhanced one can change window animation in some apps,
/// so it is asked only when a page still reads empty after the first ask.
pub const ASK_MANUAL: &str = "AXManualAccessibility";
pub const ASK_ENHANCED: &str = "AXEnhancedUserInterface";

/// What osd asked each app (by process id) for its full tree, so each ask is made once.
#[derive(Default)]
pub struct Asked(std::collections::BTreeMap<i32, u8>);

impl Asked {
    /// The attribute to set on app `pid` now, if any: the manual one the first time, the enhanced one once when its
    /// content is `still_empty` after that.
    pub fn next(&mut self, pid: i32, still_empty: bool) -> Option<&'static str> {
        let stage = self.0.entry(pid).or_default();
        let ask = match (*stage, still_empty) {
            (0, _) => ASK_MANUAL,
            (1, true) => ASK_ENHANCED,
            _ => return None,
        };
        *stage += 1;
        Some(ask)
    }
}

/// A content region smaller than this (points, each side) is a widget, not the window's content.
const MIN_CONTENT: f64 = 100.0;

/// A content region of a window: its frame, and whether it has children.
pub type Area = ((f64, f64, f64, f64), bool);

/// Whether a window's content cannot be read as controls: one of its content regions (an outermost web area: frame,
/// has children) of real size has no children, or holds none of the listed controls and texts. Then the list is only
/// the app around the content, and a model must not take it for the whole screen.
pub fn unreadable(areas: &[Area], listed: &[Element]) -> bool {
    areas.iter().any(|&(f, kids)| {
        let holds = |e: &Element| {
            let (x, y) = e.center();
            x >= f.0 && x <= f.0 + f.2 && y >= f.1 && y <= f.1 + f.3
        };
        f.2 >= MIN_CONTENT && f.3 >= MIN_CONTENT && (!kids || !listed.iter().any(holds))
    })
}

#[cfg(target_os = "macos")]
pub use mac::{
    app_at, apps_with_keys, board_labels, can_press, controls_near, element_at, focused, full_screen, held_in, insert, keyboard_in, labelled_near, main_size, over_front, windows_of, is_low, put, raise, real_pid_at, to_front, in_front, select_all, window_for,
    named_on_screen, on_top, press, reached, reaches, screen_key, search_shown, set_when, trusted, uncover, web_area, window_in_front, window_list, window_title,
};
#[cfg(not(target_os = "macos"))]
pub fn window_list() -> (Vec<Element>, bool) {
    (Vec::new(), false)
}
/// Where to take hold of `e` to drag it: its name or icon. The empty part of a row in a file list starts a selection
/// there, not a drag.
pub fn grip(e: &Element) -> (f64, f64) {
    let name = matches!(e.role.as_str(), "AXRow" | "AXCell").then(|| grip_in(e, &window_list().0));
    name.filter(|&p| reaches(e, p)).unwrap_or_else(|| spot(e))
}

/// Where a task in the background works: the process and the number of its window. Some(None): it has none yet.
pub type Task = Option<Option<(i32, u32)>>;

#[cfg(not(test))]
static TASK: std::sync::Mutex<Task> = std::sync::Mutex::new(None);
// Each test has its own thread and its own screen.
#[cfg(test)]
thread_local!(static TASK: std::sync::Mutex<Task> = const { std::sync::Mutex::new(None) });

/// From now on every look goes to that window and no longer to the one in front, and the hands use no pointer and no key
/// (`Controller`). None: as always.
pub fn work_in_background(task: Task) {
    with_task(|t| *t = task);
}

pub fn background() -> Task {
    with_task(|t| *t)
}

fn with_task<T>(f: impl FnOnce(&mut Task) -> T) -> T {
    #[cfg(not(test))]
    return f(&mut TASK.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    TASK.with(|t| f(&mut t.lock().unwrap()))
}

/// Whether a window of another app than the one that the list was read from takes a click at (x, y). A row below the edge of
/// an Open panel has a place on the screen too: there is the window behind it.
pub fn strays(x: i32, y: i32) -> bool {
    let (Some(under), Some((_, front))) = (app_at(x, y), window_in_front()) else { return false };
    // The Open and Save panels of every app are drawn by a service of macOS.
    under != front && !under.starts_with(&format!("{front}.")) && !under.starts_with("com.apple.appkit.xpc.")
}

/// Where a click on `e` goes: its centre, else a part of it that something else does not cover. A system prompt lay
/// over the middle of Finder's rows and every click on one was refused (bench 2026-12-21).
pub fn spot(e: &Element) -> (f64, f64) {
    spot_in(e, |p| reaches(e, p)).unwrap_or(e.center())
}

/// The first point of `e` that is `free`: the centre, then its ends from the left (where a name starts), then above
/// and below the middle.
fn spot_in(e: &Element, free: impl Fn((f64, f64)) -> bool) -> Option<(f64, f64)> {
    let (x, y, w, h) = e.frame;
    let end = (w / 4.0).min(12.0);
    let at = |fx: f64, fy: f64| (x + w * fx, y + h * fy);
    let (mid, left, right) = (y + h / 2.0, x + end, x + w - end);
    let points = [e.center(), (left, mid), at(0.25, 0.5), at(0.75, 0.5), (right, mid), at(0.5, 0.2), at(0.5, 0.8)];
    points.into_iter().find(|&p| free(p))
}

fn grip_in(e: &Element, all: &[Element]) -> (f64, f64) {
    let name = state_of(&e.label).0;
    let inside = |t: &&Element| t.role != e.role && t.frame.2 < e.frame.2 && e.contains(t.center()) && state_of(&t.label).0 == name;
    // A name's box can be as wide as its column: the text starts at its left.
    all.iter().find(inside).map_or(e.center(), |t| (t.frame.0 + (t.frame.2 / 2.0).min(12.0), t.center().1))
}

#[cfg(target_os = "macos")]
pub use mac::front_modal;
#[cfg(not(target_os = "macos"))]
pub fn front_modal() -> Option<(String, Vec<Element>)> {
    None
}


/// Two named things on screen to check the model's aim against: short,
/// unique labels, on the display, not the target itself; the nearest to
/// the aim first, the second at least 150 pt from the first so they pin
/// both axes.
pub fn pick_landmarks(found: &[Element], aim: (f64, f64), target: &str, display: (f64, f64)) -> Vec<Element> {
    let tw = target_words(target);
    let ok = |e: &&Element| {
        let words = words(&e.label);
        !words.is_empty()
            && words.len() <= 4
            && e.label.chars().count() <= 32
            && e.frame.2 >= 8.0
            && e.frame.3 >= 8.0
            && on_display(e, display)
            && !hidden_helper(&e.label)
            && (tw.is_empty() || score(&e.label, &tw) == 0)
            && found.iter().filter(|o| o.label.eq_ignore_ascii_case(&e.label)).count() == 1
    };
    let mut c: Vec<&Element> = found.iter().filter(ok).collect();
    let d = |e: &Element, p: (f64, f64)| {
        let m = e.center();
        (m.0 - p.0).hypot(m.1 - p.1)
    };
    c.sort_by(|a, b| d(a, aim).total_cmp(&d(b, aim)));
    let Some(first) = c.first().copied() else { return Vec::new() };
    let second = c.iter().skip(1).find(|e| d(e, first.center()) >= 150.0).copied();
    std::iter::once(first).chain(second).cloned().collect()
}

/// The chess square a click target names ("c7", "Pawn at e7", "g8
/// knight"): (file, rank), counted from 0.
pub fn square_in(target: &str) -> Option<(usize, usize)> {
    target.split(|c: char| !c.is_alphanumeric()).find_map(|w| {
        let mut c = w.chars();
        let file = "abcdefgh".find(c.next()?.to_ascii_lowercase())?;
        let rank = c.next()?.to_digit(10)? as usize;
        (c.next().is_none() && (1..=8).contains(&rank)).then_some((file, rank - 1))
    })
}

/// Where a square is on a board whose edge labels (files a-h, ranks 1-8)
/// are among `labels`: the file label's x and the rank label's y. Works
/// whichever side the board is seen from. None unless all 16 labels are
/// there, each edge in a line, evenly spaced, and spaced alike both ways.
pub fn board_point(labels: &[Element], (file, rank): (usize, usize)) -> Option<(f64, f64)> {
    let files = board_edge(labels, "abcdefgh", true)?;
    let ranks = board_edge(labels, "12345678", false)?;
    let (a, b) = (((files[7] - files[0]) / 7.0).abs(), ((ranks[7] - ranks[0]) / 7.0).abs());
    if (a - b).abs() > 0.2 * a.max(b) {
        return None;
    }
    Some((*files.get(file)?, *ranks.get(rank)?))
}

/// One edge's label centres in symbol order: positions along the edge (x
/// for files, y for ranks), all on one line, evenly spaced.
fn board_edge(labels: &[Element], symbols: &str, files: bool) -> Option<[f64; 8]> {
    let syms: Vec<char> = symbols.chars().collect();
    let of = |ch: char| {
        labels.iter().filter(move |e| {
            let mut l = e.label.trim().chars();
            l.next().is_some_and(|c| c.to_ascii_lowercase() == ch) && l.next().is_none()
        })
    };
    // (along the edge, across it)
    let pos = |e: &Element| {
        let (x, y) = e.center();
        if files { (x, y) } else { (y, x) }
    };
    'first: for start in of(syms[0]) {
        let line = pos(start).1;
        let mut out = [0.0; 8];
        for (i, &ch) in syms.iter().enumerate() {
            let best = of(ch)
                .map(pos)
                .filter(|p| (p.1 - line).abs() <= 12.0)
                .min_by(|p, q| (p.1 - line).abs().total_cmp(&(q.1 - line).abs()));
            match best {
                Some(p) => out[i] = p.0,
                None => continue 'first,
            }
        }
        let step = (out[7] - out[0]) / 7.0;
        if step.abs() >= 12.0 && out.windows(2).all(|w| (w[1] - w[0] - step).abs() <= 0.2 * step.abs()) {
            return Some(out);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
pub fn element_at(_: f64, _: f64) -> Option<Element> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn controls_near(_: (f64, f64), _: f64) -> Vec<Element> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub fn labelled_near(_: (f64, f64), _: f64, _: &str) -> Vec<Element> {
    Vec::new()
}
#[cfg(not(target_os = "macos"))]
pub fn focused() -> Option<(Element, Option<String>, bool)> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn main_size() -> Option<(i32, i32)> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn held_in(_: &Element) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn trusted() -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn press(e: &Element) -> Result<(), &'static str> {
    if !pressable(&e.role) {
        return Err("not a button or link");
    }
    Err("not supported on this platform")
}
#[cfg(not(target_os = "macos"))]
pub fn on_top(_: &Element) -> bool {
    true
}
#[cfg(not(target_os = "macos"))]
pub fn reaches(_: &Element, _: (f64, f64)) -> bool {
    true
}
#[cfg(not(target_os = "macos"))]
pub fn uncover(_: &Element) -> Result<(), String> {
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub fn insert(_: &str) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn put(_: &str) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn select_all() -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn raise(_: i32, _: u32) {}
#[cfg(not(target_os = "macos"))]
pub fn to_front(_: i32) {}
#[cfg(not(target_os = "macos"))]
pub fn in_front(_: u32) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn windows_of(_: i32) -> Vec<u32> {
    Vec::new()
}
#[cfg(not(target_os = "macos"))]
pub fn is_low(_: u32) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn search_shown() -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn over_front(_: i32) -> (Vec<u32>, Option<u32>) {
    Default::default()
}
#[cfg(not(target_os = "macos"))]
pub fn real_pid_at(_: f64, _: f64) -> Option<i32> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn window_for(_: Option<u32>, _: Option<i32>) -> Option<(i32, u32)> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn keyboard_in(_: &Element) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn set_when(_: &str) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn named_on_screen(_: Option<(f64, f64)>) -> Vec<Element> {
    Vec::new()
}
#[cfg(not(target_os = "macos"))]
pub fn board_labels() -> Vec<Element> {
    Vec::new()
}
#[cfg(not(target_os = "macos"))]
pub fn screen_key(_: Option<(f64, f64)>) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn window_in_front() -> Option<(Option<u32>, String)> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn window_title(_: i32, _: u32) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn app_at(_: i32, _: i32) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn apps_with_keys() -> Vec<String> {
    Vec::new()
}
#[cfg(not(target_os = "macos"))]
pub fn web_area() -> Option<(f64, f64, f64, f64)> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn reached(_: Option<(f64, f64)>) -> crate::guard::Target {
    crate::guard::Target::default()
}
#[cfg(not(target_os = "macos"))]
pub fn can_press(_: &Element) -> bool {
    true
}
#[cfg(not(target_os = "macos"))]
pub fn full_screen() -> bool {
    false
}

/// A made-up screen for a test of the whole agent: the lookups answer from it, and nothing reads or changes the real one.
#[cfg(all(test, target_os = "macos"))]
pub mod made_up {
    use super::Element;
    use crate::guard::{self, Target};
    use std::cell::RefCell;

    #[derive(Clone, Default)]
    pub struct Screen {
        /// The app in front: its name, its bundle id, and its window's number and title.
        pub app: &'static str,
        pub bundle: &'static str,
        pub window: u32,
        pub title: String,
        pub focus: Option<(Element, Option<String>, bool)>,
        /// What is under every point.
        pub under: Option<Element>,
        /// The address of the web page in front, or that it cannot be read.
        pub page: Option<&'static str>,
        pub unread: bool,
        /// The button that Return presses in its dialog.
        pub default: &'static str,
        /// What a press through Accessibility gives. None: nothing is found to press.
        pub presses: Option<Result<(), &'static str>>,
        /// What the screen is after that press.
        pub then: Option<Box<Screen>>,
        /// Another window, not the one in front, that is under every point.
        pub beside: Option<Box<Screen>>,
        /// Its windows that lie over the one of the owner, for a task in the background.
        pub over: Vec<u32>,
        /// Its other windows on the screen, behind the one of the owner.
        pub under_it: Vec<u32>,
        /// The window that the owner has in front.
        pub theirs: Option<u32>,
        /// A text box without the keyboard.
        pub idle: Option<(Element, String)>,
        /// The other controls of the window.
        pub others: Vec<Element>,
        /// The text that is selected in the box with the keyboard.
        pub picked: String,
    }

    impl Screen {
        /// The window under every point.
        pub fn at_point(self) -> Screen {
            self.beside.clone().map_or(self, |b| *b)
        }

        pub fn reached(self, at: Option<(f64, f64)>) -> Target {
            let s = if at.is_some() { self.at_point() } else { self };
            // A box is where it is, with the keyboard or without it.
            let idle = s.idle.clone().map(|(e, held)| (e, Some(held), false));
            let boxed = at.and_then(|p| [&s.focus, &idle].into_iter().flatten().find(|(e, ..)| super::takes_text(&e.role) && e.contains(p)).cloned());
            let (e, held, _) = if at.is_some() { boxed.or(s.under.map(|e| (e, None, false))) } else { s.focus }.unwrap_or_default();
            Target {
                app: guard::known_as(Some(s.app.into()), Some(s.bundle.into())).unwrap_or_default(),
                screen: guard::screen(s.app, &s.title),
                window: Some(s.window),
                name: super::field_name(&e, held.as_deref()).into(),
                page: (s.page.is_some() || s.unread) && !e.label.starts_with("Address and search bar"),
                role: e.role,
                frame: e.frame,
                held,
                site: s.page.and_then(|u| crate::links::sites(u).into_iter().next()),
                unread: s.unread,
                default: s.default.into(),
                picked: if at.is_none() { s.picked } else { String::new() },
                ..Target::default()
            }
        }
    }

    thread_local!(static SCREEN: RefCell<Option<Screen>> = const { RefCell::new(None) });

    pub fn show(s: Screen) {
        SCREEN.set(Some(s));
    }

    pub fn screen() -> Option<Screen> {
        SCREEN.with_borrow(Clone::clone)
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{Element, actionable, label_score, target_words};
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::time::{Duration, Instant};

    type CFTypeRef = *const c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct CGSize {
        w: f64,
        h: f64,
    }

    const UTF8: u32 = 0x0800_0100;
    const AX_POINT: u32 = 1;
    const AX_SIZE: u32 = 2;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateSystemWide() -> CFTypeRef;
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementCopyElementAtPosition(e: CFTypeRef, x: f32, y: f32, out: *mut CFTypeRef) -> i32;
        fn AXUIElementCopyAttributeValue(e: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
        fn AXUIElementSetAttributeValue(e: CFTypeRef, attr: CFTypeRef, v: CFTypeRef) -> i32;
        fn AXUIElementIsAttributeSettable(e: CFTypeRef, attr: CFTypeRef, settable: *mut u8) -> i32;
        fn AXUIElementGetPid(e: CFTypeRef, pid: *mut i32) -> i32;
        fn AXUIElementSetMessagingTimeout(e: CFTypeRef, secs: f32) -> i32;
        fn AXUIElementPerformAction(e: CFTypeRef, action: CFTypeRef) -> i32;
        fn AXUIElementCopyActionNames(e: CFTypeRef, out: *mut CFTypeRef) -> i32;
        fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
        /// Not in Apple's headers; every window manager for the Mac uses it.
        fn _AXUIElementGetWindow(e: CFTypeRef, id: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGWindowListCopyWindowInfo(option: u32, window: u32) -> CFTypeRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFBooleanFalse: CFTypeRef;
        fn CFDateGetTypeID() -> usize;
        fn CFDateGetAbsoluteTime(d: CFTypeRef) -> f64;
        fn CFDateCreate(alloc: CFTypeRef, at: f64) -> CFTypeRef;
        fn CFLocaleCopyCurrent() -> CFTypeRef;
        fn CFDateFormatterCreate(alloc: CFTypeRef, locale: CFTypeRef, date: isize, time: isize) -> CFTypeRef;
        fn CFDateFormatterGetFormat(f: CFTypeRef) -> CFTypeRef;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(n: CFTypeRef, kind: isize, out: *mut c_void) -> bool;
        fn CFRelease(r: CFTypeRef);
        fn CFRetain(r: CFTypeRef) -> CFTypeRef;
        fn CFGetTypeID(r: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, enc: u32) -> CFTypeRef;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, len: isize, enc: u32) -> bool;
        fn CFStringGetLength(s: CFTypeRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFURLGetTypeID() -> usize;
        fn CFURLGetString(u: CFTypeRef) -> CFTypeRef;
    }

    /// An owned Core Foundation reference, released on drop.
    struct Owned(CFTypeRef);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) }
            }
        }
    }

    fn retained(r: CFTypeRef) -> Owned {
        Owned(unsafe { CFRetain(r) })
    }

    fn cfstr(s: &str) -> Owned {
        let c = CString::new(s).unwrap_or_default();
        Owned(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
    }

    fn string_of(r: CFTypeRef) -> Option<String> {
        if r.is_null() || unsafe { CFGetTypeID(r) != CFStringGetTypeID() } {
            return None;
        }
        // As long as the text: with a fixed 2 KB a box with a longer text read as empty.
        // SAFETY: `r` is a live CFString (checked above).
        let size = unsafe { CFStringGetMaximumSizeForEncoding(CFStringGetLength(r), UTF8) } + 1;
        let mut buf = vec![0 as c_char; size.max(1) as usize];
        if !unsafe { CFStringGetCString(r, buf.as_mut_ptr(), buf.len() as isize, UTF8) } {
            return None;
        }
        Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
    }

    /// Whether attribute `name` of `e` can be set (an editable value).
    fn settable(e: CFTypeRef, name: &str) -> bool {
        let key = cfstr(name);
        let mut out: u8 = 0;
        // SAFETY: `e` and `key` are live references; `out` outlives the call and takes one Boolean.
        unsafe { AXUIElementIsAttributeSettable(e, key.0, &mut out) == 0 && out != 0 }
    }

    /// A value as text: a string, or a number (a web number field's value is a number; 2.0 reads `2`).
    fn text_of(r: CFTypeRef) -> Option<String> {
        // SAFETY: reads the type of a live reference before reading it as a number.
        if r.is_null() || unsafe { CFGetTypeID(r) != CFNumberGetTypeID() } {
            return string_of(r);
        }
        let mut n: f64 = 0.0;
        // SAFETY: `r` is a CFNumber; kind 6 (kCFNumberFloat64Type) writes one f64 to `n`.
        unsafe { CFNumberGetValue(r, 6, &mut n as *mut f64 as *mut c_void) }.then(|| n.to_string())
    }

    fn attr(e: CFTypeRef, name: &str) -> Option<Owned> {
        let key = cfstr(name);
        let mut out: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(e, key.0, &mut out) };
        (err == 0 && !out.is_null()).then_some(Owned(out))
    }

    fn attr_string(e: CFTypeRef, name: &str) -> Option<String> {
        attr(e, name)
            .and_then(|v| string_of(v.0))
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
    }

    fn children(e: CFTypeRef) -> Vec<Owned> {
        let Some(kids) = attr(e, "AXChildren") else { return Vec::new() };
        if unsafe { CFGetTypeID(kids.0) != CFArrayGetTypeID() } {
            return Vec::new();
        }
        let n = unsafe { CFArrayGetCount(kids.0) }.min(500);
        (0..n)
            .map(|i| unsafe { CFArrayGetValueAtIndex(kids.0, i) })
            .filter(|k| !k.is_null())
            .map(retained)
            .collect()
    }

    fn frame(e: CFTypeRef) -> Option<(f64, f64, f64, f64)> {
        let pos = attr(e, "AXPosition")?;
        let size = attr(e, "AXSize")?;
        let mut p = CGPoint::default();
        let mut s = CGSize::default();
        let ok = unsafe {
            AXValueGetValue(pos.0, AX_POINT, &mut p as *mut CGPoint as *mut c_void)
                && AXValueGetValue(size.0, AX_SIZE, &mut s as *mut CGSize as *mut c_void)
        };
        ok.then_some((p.x, p.y, s.w, s.h))
    }

    /// A number or boolean attribute as a number (a boolean is 0 or 1).
    fn int_of(r: CFTypeRef) -> Option<i64> {
        // SAFETY: reads CoreFoundation constants and the type of a live reference; CFBoolean values are singletons.
        if r == unsafe { kCFBooleanTrue } {
            return Some(1);
        }
        if r == unsafe { kCFBooleanFalse } {
            return Some(0);
        }
        if r.is_null() || unsafe { CFGetTypeID(r) != CFNumberGetTypeID() } {
            return None;
        }
        let mut n: i64 = 0;
        // SAFETY: `r` is a CFNumber; kind 4 (kCFNumberSInt64Type) writes one i64 to `n`.
        unsafe { CFNumberGetValue(r, 4, &mut n as *mut i64 as *mut c_void) }.then_some(n)
    }

    /// What a control is called, with its state (`super::stated`): the list shows whether a checkbox is on, which
    /// option is chosen, and that a control is disabled.
    fn label(e: CFTypeRef, role: &str) -> String {
        super::without(&whole_label(e, role), &told(None))
    }

    /// What boxes for a password or a code held in the last 10 seconds, oldest first, and `new` with it. Only in memory.
    fn told(new: Option<&str>) -> Vec<String> {
        static HELD: std::sync::Mutex<Vec<(Instant, String)>> = std::sync::Mutex::new(Vec::new());
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|(at, _)| at.elapsed() < Duration::from_secs(10));
        if let Some(new) = new {
            // A digit can stand there two times; a longer one is kept once.
            if new.chars().count() > 1 {
                held.retain(|(_, h)| h != new);
            }
            if held.len() >= 200 {
                held.remove(0);
            }
            held.push((Instant::now(), new.into()));
        }
        held.iter().map(|(_, h)| h.clone()).collect()
    }

    fn whole_label(e: CFTypeRef, role: &str) -> String {
        let name = name(e, role);
        if name.is_empty() || !actionable(role) {
            return name;
        }
        let num = |n: &str| attr(e, n).and_then(|v| int_of(v.0));
        if let Some(name) = secret(e, role, &name) {
            return super::stated(&name, (!held(e).is_empty()).then_some(super::FILLED), num("AXEnabled") != Some(0));
        }
        let state = if role == "AXPopUpButton" {
            attr_string(e, "AXValue")
        } else if super::takes_text(role) {
            // A named box shows what it holds, its end when long: a model saw “Full name” and not the name already
            // in it (probe, 2026-12-21). A box listed by what it holds says it once (`stated` drops a state equal to
            // its name).
            let held = held(e);
            let n = held.chars().count();
            (n > 0 && !held.ends_with(name.trim_start_matches('\u{2026}'))).then(|| match n {
                ..=super::STATE_MAX => held.clone(),
                _ => format!("…{}", held.chars().skip(n + 1 - super::STATE_MAX).collect::<String>()),
            })
        } else {
            super::state_words(role, num)
        };
        super::stated(&name, state.as_deref(), num("AXEnabled") != Some(0))
    }

    /// `super::secret_name` of a text box.
    fn secret(e: CFTypeRef, role: &str, name: &str) -> Option<String> {
        if !super::takes_text(role) {
            return None;
        }
        let held = held(e);
        // Named by what it holds, or by nothing.
        let own = if name == "empty" || name == held { "" } else { name };
        let was = was_secure(e, own, secure(e)) && !(own.is_empty() && (held.is_empty() || held.contains(' ')));
        let as_listed = super::secret_name(name, &held, was, || asked(e))?;
        // Dots tell nothing, and a word in a box with no name can be any word.
        if !secure(e) && !held.is_empty() && (was || !own.is_empty() || held.chars().any(|c| c.is_ascii_digit())) {
            told(Some(&held));
        }
        Some(as_listed)
    }

    fn secure(e: CFTypeRef) -> bool {
        attr_string(e, "AXSubrole").as_deref() == Some("AXSecureTextField")
    }

    /// Whether that box of its window is a password field `now`, or was one: “Show password” makes it an ordinary box.
    fn was_secure(e: CFTypeRef, name: &str, now: bool) -> bool {
        static WAS: std::sync::Mutex<Vec<(u32, Option<String>, String)>> = std::sync::Mutex::new(Vec::new());
        let mut was = WAS.lock().unwrap_or_else(|e| e.into_inner());
        if !now && was.is_empty() {
            return false;
        }
        let win = attr(e, "AXWindow").or_else(|| attr(e, "AXTopLevelUIElement")).and_then(|w| window_id(w.0));
        let Some(win) = win else { return now };
        if !now && !was.iter().any(|(w, _, n)| *w == win && n == name) {
            return false;
        }
        // Another page in the window is another box.
        let page = page_of(e).and_then(|p| page_url(&p)).map(|u| u.split(['?', '#']).next().unwrap_or_default().to_string());
        let there = was.iter().any(|(w, p, n)| *w == win && *p == page && n == name);
        if now && !there {
            if was.len() >= 100 {
                was.remove(0);
            }
            was.push((win, page, name.into()));
        }
        now || there
    }

    /// Whether the window of `e` speaks of a password or a code. None: too big to look through. Kept for a moment: one walk
    /// through the window asks it for each box.
    fn asked(e: CFTypeRef) -> Option<bool> {
        static LAST: std::sync::Mutex<Option<(u32, Instant, Option<bool>)>> = std::sync::Mutex::new(None);
        let win = attr(e, "AXWindow").or_else(|| attr(e, "AXTopLevelUIElement"))?;
        let id = window_id(win.0);
        if let Some((of, at, said)) = *LAST.lock().unwrap_or_else(|e| e.into_inner())
            && Some(of) == id
            && at.elapsed() < Duration::from_millis(if said == Some(false) { 150 } else { 500 })
        {
            return said;
        }
        let end = Instant::now() + Duration::from_millis(120);
        let mut queue = std::collections::VecDeque::from([win]);
        let mut said = Some(false);
        while let Some(e) = queue.pop_front() {
            if Instant::now() > end {
                said = None;
                break;
            }
            let role = attr_string(e.0, "AXRole").unwrap_or_default();
            // Only a text, and never what a box holds: “Code” is a tab of a page too, and “Pin” a button.
            let text = if role == "AXStaticText" { attr_string(e.0, "AXValue") } else { None };
            if text.is_some_and(|t| crate::guard::speaks_of_code(&t)) {
                said = Some(true);
                break;
            }
            if !super::takes_text(&role) && !matches!(&*role, "AXLink" | "AXButton" | "AXRadioButton" | "AXToolbar" | "AXPopUpButton") {
                queue.extend(children(e.0));
            }
        }
        if let Some(id) = id {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, Instant::now(), said));
        }
        said
    }

    /// What is in `e`. Of a box for a password or a code nothing: a page can have its text there once more.
    fn inside(e: CFTypeRef, role: &str) -> Vec<Owned> {
        if super::takes_text(role) && secret(e, role, &name(e, role)).is_some() { Vec::new() } else { children(e) }
    }

    /// What a text box holds on one line. Line breaks stay visible as ⏎ (joined into one line, the model "fixed" a
    /// new line that was there). Raw, not attr_string: that joins the lines first, so no ⏎ was ever shown (proof run
    /// 2026-12-19).
    fn held(e: CFTypeRef) -> String {
        if let Some((at, date)) = date_field(e) {
            return said_when(at, date);
        }
        let held = attr(e, "AXValue").and_then(|v| text_of(v.0)).unwrap_or_default();
        crate::textmode::one_line(&held)
    }

    /// CoreFoundation counts seconds from 2001-01-01 UTC.
    const CF_EPOCH: i64 = 978_307_200;
    /// The year, month and day bits of AXDateTimeComponents (NSDatePicker's elements).
    const DATE_PARTS: i64 = 0xe0;

    /// A native date field's value in local time, and whether it takes a date (else a time). Calendar's Starts and
    /// Ends are two each; not listed at all, a 35B had no way to set an event's day (bench 2026-12-21).
    fn date_field(e: CFTypeRef) -> Option<(chrono::NaiveDateTime, bool)> {
        let parts = attr(e, "AXDateTimeComponents").and_then(|v| int_of(v.0))?;
        let v = attr(e, "AXValue")?;
        // SAFETY: reads the type of a live reference before reading it as a date.
        let at = unsafe { (CFGetTypeID(v.0) == CFDateGetTypeID()).then(|| CFDateGetAbsoluteTime(v.0)) }?;
        let at = chrono::DateTime::from_timestamp(at as i64 + CF_EPOCH, 0)?.with_timezone(&chrono::Local).naive_local();
        Some((at, parts & DATE_PARTS != 0))
    }

    fn said_when(at: chrono::NaiveDateTime, date: bool) -> String {
        at.format(if date { "%-d %B %Y" } else { "%H:%M" }).to_string()
    }

    /// Whether this Mac writes the day before the month.
    fn day_first() -> bool {
        // SAFETY: both create calls return owned references; the format string belongs to the formatter, which lives
        // until the end of the function. Style 1 is short, 0 is none.
        let (locale, f);
        let format = unsafe {
            locale = Owned(CFLocaleCopyCurrent());
            f = Owned(CFDateFormatterCreate(std::ptr::null(), locale.0, 1, 0));
            if f.0.is_null() { None } else { string_of(CFDateFormatterGetFormat(f.0)) }
        };
        format.is_none_or(|s| s.find('d') < s.find('M'))
    }

    /// Typing into the focused native date field: the date or time `text` says is set as its value (keys go to the
    /// part under the last click, so `5 March 2027` typed there is lost). What it holds then. None: not such a field,
    /// or no date in `text`.
    pub fn set_when(text: &str) -> Option<String> {
        let f = focused_element().filter(|f| !kept_out(f))?;
        let (now, date) = date_field(f.0)?;
        let at = super::when(text, now, date, day_first())?.and_local_timezone(chrono::Local).earliest()?;
        let key = cfstr("AXValue");
        // SAFETY: creates an owned date and sets it on a live element.
        unsafe {
            let v = Owned(CFDateCreate(std::ptr::null(), (at.timestamp() - CF_EPOCH) as f64));
            AXUIElementSetAttributeValue(f.0, key.0, v.0);
        }
        std::thread::sleep(Duration::from_millis(150));
        date_field(f.0).map(|(at, date)| said_when(at, date))
    }

    /// The name an unnamed control has on screen: its title element, or the text before it on its row (`Repeat:` before
    /// a pop-up that says only `Never`).
    fn titled(e: CFTypeRef) -> Option<String> {
        if let Some(s) = attr(e, "AXTitleUIElement").and_then(|t| attr_string(t.0, "AXValue").or_else(|| attr_string(t.0, "AXTitle"))) {
            return Some(s.trim_end_matches(':').trim().to_string()).filter(|s| !s.is_empty());
        }
        let at = frame(e)?;
        let mut holder = attr(e, "AXParent")?;
        let mut kids = children(holder.0);
        if kids.len() == 1 {
            holder = attr(holder.0, "AXParent")?;
            kids = children(holder.0);
        }
        let texts: Vec<Element> = kids
            .iter()
            .take(80)
            .filter(|k| attr_string(k.0, "AXRole").as_deref() == Some("AXStaticText"))
            .filter_map(|k| Some(Element { role: "AXStaticText".into(), label: attr_string(k.0, "AXValue")?, frame: frame(k.0)? }))
            .collect();
        super::row_name(at, &texts)
    }

    fn name(e: CFTypeRef, role: &str) -> String {
        if matches!(role, "AXCheckBox" | "AXPopUpButton" | "AXTextField" | "AXComboBox")
            && ["AXTitle", "AXDescription", "AXPlaceholderValue"].iter().all(|n| attr_string(e, n).is_none())
            && let Some(t) = titled(e)
        {
            return match date_field(e) {
                Some((_, true)) => format!("{t} date"),
                Some((_, false)) => format!("{t} time"),
                None => t,
            };
        }
        // A field's value is what was typed, not its name.
        let value = if matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField") {
            "AXPlaceholderValue"
        } else {
            "AXValue"
        };
        // What a button does can stand at the end of a long name, and the guard reads all of it.
        let most = if super::pressable(role) { 300 } else { 80 };
        // A text is what it says: Calculator's display is described as "Edit field", so the sum never showed in the
        // list and a 35B said 84 over a 7 (bench 2026-12-19).
        let order = if role == "AXStaticText" { [value, "AXTitle", "AXDescription", "AXHelp"] } else { ["AXTitle", "AXDescription", value, "AXHelp"] };
        for n in order {
            if let Some(s) = attr_string(e, n) {
                return crate::tools::ellipsize(&s, most);
            }
        }
        // A text box with no name is still a place to type (TextEdit's page, 2026-12-19: the model could not find
        // it and clicked the title bar): it is listed by what it holds.
        if value == "AXPlaceholderValue" {
            // The end is kept, not the start: new text goes there.
            let held = held(e);
            let n = held.chars().count();
            return match n {
                0 => "empty".into(),
                1..=80 => held,
                _ => format!("…{}", held.chars().skip(n - 80).collect::<String>()),
            };
        }
        // A web button often names itself only through its text inside.
        if actionable(role) {
            for k in children(e).iter().take(4) {
                // A cell with a box for a code in it.
                let of = role_of(k.0);
                if super::takes_text(&of) && secret(k.0, &of, &self::name(k.0, &of)).is_some() {
                    continue;
                }
                for a in ["AXValue", "AXTitle", "AXDescription"] {
                    if let Some(s) = attr_string(k.0, a) {
                        return crate::tools::ellipsize(&s, most);
                    }
                }
            }
        }
        String::new()
    }

    /// The role, or the subrole when that says more (`SUBROLES`): read on a button or text field only.
    fn role_of(e: CFTypeRef) -> String {
        let role = attr_string(e, "AXRole").unwrap_or_default();
        if matches!(role.as_str(), "AXButton" | "AXTextField")
            && let Some(sub) = attr_string(e, "AXSubrole").filter(|s| super::SUBROLES.contains(&s.as_str()))
        {
            return sub;
        }
        if role == "AXDateTimeArea" && settable(e, "AXValue") {
            return "AXTextField".into();
        }
        if super::as_text_box(&role, || attr(e, "AXNumberOfCharacters").is_some() && settable(e, "AXValue")) {
            return "AXTextField".into();
        }
        role
    }

    fn element(e: CFTypeRef) -> Option<Element> {
        let role = role_of(e);
        let frame = frame(e)?;
        Some(Element { label: label(e, &role), role, frame })
    }

    /// Asks app `pid` for its full tree when `Asked` says so (`super::ASK_MANUAL`). True when it asked now. An app
    /// that refuses the manual attribute is asked the enhanced one at once: Chrome refuses it (-10006) and builds no
    /// web area until asked, so its page never read as empty and the enhanced ask never came (mini, 2026-12-21).
    fn ask(pid: i32, still_empty: bool) -> bool {
        static ASKED: std::sync::Mutex<super::Asked> = std::sync::Mutex::new(super::Asked(std::collections::BTreeMap::new()));
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut name) = asked.next(pid, still_empty) else { return false };
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        loop {
            let key = cfstr(name);
            // SAFETY: `app` and `key` are live owned references; kCFBooleanTrue is a CoreFoundation constant. An app
            // that does not know the attribute returns an error, which changes nothing.
            let err = unsafe { AXUIElementSetAttributeValue(app.0, key.0, kCFBooleanTrue) };
            match (err != 0 && name == super::ASK_MANUAL).then(|| asked.next(pid, true)).flatten() {
                Some(next) => name = next,
                None => return true,
            }
        }
    }

    /// The first ask of an app (Chromium browsers and Electron apps build a page's tree only when asked). True when
    /// it asked now.
    fn wake(pid: i32) -> bool {
        ask(pid, false)
    }

    /// How long a page's tree may take to appear after an ask: read again every `REREAD` until then. A fresh Chrome
    /// built its web area within 2 s of the enhanced ask (mini, 2026-12-21); a native app with no web area pays this
    /// once per process.
    const TREE_WAIT: Duration = Duration::from_millis(1500);
    const REREAD: Duration = Duration::from_millis(100);

    /// Text mode's list: the front window's labelled controls and texts, and whether its content is unreadable as
    /// controls (`super::unreadable`). Right after an ask the window is read again for a short while until it reads;
    /// content still empty after the first ask gets the enhanced ask once, and the same short wait.
    pub fn window_list() -> (Vec<Element>, bool) {
        let pid = focused_app().map(|a| {
            let mut pid = 0;
            // SAFETY: `a` is a live owned AXUIElement; `pid` outlives the call.
            unsafe { AXUIElementGetPid(a.0, &mut pid) };
            pid
        });
        let pid = pid.filter(|p| *p > 0);
        let mut got = if pid.is_some_and(wake) {
            std::thread::sleep(Duration::from_millis(150));
            reread(read_window())
        } else {
            read_window()
        };
        if got.0.1 && pid.is_some_and(|p| ask(p, true)) {
            got = reread(read_window());
        }
        got.0
    }

    /// The list and whether it is unreadable, and whether the window has no content region (yet).
    fn read_window() -> ((Vec<Element>, bool), bool) {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return ((s.under.into_iter().chain(s.others).collect(), false), false);
        }
        let win = front_window();
        let areas = win.as_ref().map(content_areas).unwrap_or_default();
        let mut menus = Vec::new();
        let listed = scan(win, 300, |_| true, Some(&mut menus));
        // An open menu takes every click and key until it closes: only its items can be used now. Finder's 40 items
        // under its 60 rows were cut off at the list's end (bench 2026-12-21).
        for m in menus {
            let items = scan(Some(m), 300, |_| true, None);
            if items.iter().any(on_top) {
                return ((items, false), false);
            }
        }
        let unreadable = super::unreadable(&areas, &listed);
        ((listed, unreadable), areas.is_empty())
    }

    /// Right after an ask: reads again while the content is unreadable or has no region yet (an app builds its page's
    /// tree a moment after the ask), at most `TREE_WAIT`.
    fn reread(mut got: ((Vec<Element>, bool), bool)) -> ((Vec<Element>, bool), bool) {
        let end = Instant::now() + TREE_WAIT;
        while (got.0.1 || got.1) && Instant::now() < end {
            std::thread::sleep(REREAD);
            got = read_window();
        }
        got
    }

    /// The window's content regions: each outermost AXWebArea (not the frames inside a page), its frame and whether
    /// it has children. Breadth first, bounded like `web_area`.
    fn content_areas(win: &Owned) -> Vec<super::Area> {
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut queue = std::collections::VecDeque::from([retained(win.0)]);
        let (mut out, mut seen) = (Vec::new(), 0);
        while let Some(e) = queue.pop_front() {
            seen += 1;
            if seen > 1500 || Instant::now() > deadline {
                break;
            }
            let kids = children(e.0);
            if attr_string(e.0, "AXRole").as_deref() == Some("AXWebArea") {
                out.extend(frame(e.0).map(|f| (f, !kids.is_empty())));
                continue;
            }
            queue.extend(kids);
        }
        out
    }

    pub fn trusted() -> bool {
        #[cfg(test)]
        if super::made_up::screen().is_some() {
            return true;
        }
        unsafe { AXIsProcessTrusted() }
    }

    /// The element with keyboard focus: itself, its text, and whether it
    /// is a password field. None in a private window: what it says goes to the model.
    pub fn focused() -> Option<(Element, Option<String>, bool)> {
        if screen_key(None).is_some_and(|w| crate::guard::is_private(&w)) {
            return None;
        }
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.focus;
        }
        let app = focused_app()?;
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
            std::thread::sleep(Duration::from_millis(150));
        }
        Some(read(focused_element()?.0))
    }

    /// The control with the keyboard of the app to work in. Of a task in the background only in its own window: another
    /// window of that app is the owner's.
    fn focused_element() -> Option<Owned> {
        let e = attr(focused_app()?.0, "AXFocusedUIElement")?;
        match super::background() {
            None => Some(e),
            Some(task) => in_window(&e, task?.1).then_some(e),
        }
    }

    fn in_window(e: &Owned, id: u32) -> bool {
        attr(e.0, "AXWindow").and_then(|w| window_id(w.0)).or_else(|| window_id(e.0)) == Some(id)
    }

    /// Selects all of the text box with the keyboard, with no key.
    pub fn select_all() -> bool {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
        }
        const AX_RANGE: u32 = 4;
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.focus.is_some();
        }
        let Some(f) = focused_element().filter(|f| !kept_out(f) && super::takes_text(&role_of(f.0))) else { return false };
        let read = |n: &str| attr(f.0, n).and_then(|v| string_of(v.0)).unwrap_or_default();
        let Some(all) = attr(f.0, "AXValue").and_then(|v| string_of(v.0)) else { return false };
        let range = [0isize, all.encode_utf16().count() as isize];
        let key = cfstr("AXSelectedTextRange");
        // SAFETY: a CFRange is two of these numbers; the value is owned here, and `f` and `key` are live.
        unsafe {
            let v = Owned(AXValueCreate(AX_RANGE, range.as_ptr().cast()));
            AXUIElementSetAttributeValue(f.0, key.0, v.0);
        }
        std::thread::sleep(Duration::from_millis(50));
        read("AXSelectedText") == all
    }

    /// Puts `text` in the text box with the keyboard, in place of what is selected there, with no key and no clipboard. False:
    /// the box does not hold it after that.
    pub fn put(text: &str) -> bool {
        #[cfg(test)]
        if let Some(mut s) = super::made_up::screen() {
            let Some((_, held, _)) = &mut s.focus else { return false };
            held.get_or_insert_default().push_str(text);
            super::made_up::show(s);
            return true;
        }
        let Some(f) = focused_element().filter(|f| !kept_out(f) && super::takes_text(&role_of(f.0))) else { return false };
        if attr_string(f.0, "AXSubrole").as_deref() == Some("AXSecureTextField") {
            return false;
        }
        let read = |n: &str| attr(f.0, n).and_then(|v| string_of(v.0)).unwrap_or_default();
        let was = read("AXValue");
        let holds = || {
            (0..20).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                let now = read("AXValue");
                now.contains(text) && (now != was || was == text)
            })
        };
        // SAFETY: `f`, the key and the text are live owned references.
        let set = |n: &str, v: &str| settable(f.0, n) && unsafe { AXUIElementSetAttributeValue(f.0, cfstr(n).0, cfstr(v).0) } == 0;
        let picked = read("AXSelectedText");
        if set("AXSelectedText", text) && holds() {
            return true;
        }
        // The whole box, only when nothing else is in it: where the caret is cannot be known here.
        (was.trim().is_empty() || picked == was) && read("AXValue") == was && set("AXValue", text) && holds()
    }

    /// The process and the window that a task in the background gets: window `id`, or the main one of process `pid`. Never the one
    /// that the owner has in front: a text went into their own empty document (2026-12-27).
    pub fn window_for(id: Option<u32>, pid: Option<i32>) -> Option<(i32, u32)> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return Some((1, s.window)).filter(|t| s.theirs != Some(t.1));
        }
        let theirs = over_front(-1).1;
        if let Some(id) = id {
            return Some((owner(id)?, id)).filter(|_| theirs != Some(id));
        }
        // SAFETY: creates an owned AXUIElement for a process id; released on drop.
        let app = Owned(unsafe { AXUIElementCreateApplication(pid?) });
        let first = ["AXMainWindow", "AXFocusedWindow"].iter().filter_map(|n| attr(app.0, n));
        let real = |w: &Owned| role_of(w.0) == "AXWindow" && attr_string(w.0, "AXSubrole").as_deref() == Some("AXStandardWindow");
        let id = first.chain(children(app.0)).filter(real).filter_map(|w| window_id(w.0)).find(|id| theirs != Some(*id))?;
        Some((pid?, id))
    }

    /// The process whose window takes a click at the owner's pointer, whatever a task in the background works in.
    pub fn real_pid_at(x: f64, y: f64) -> Option<i32> {
        pid_there(x, y)
    }

    /// A control, its text, and whether it is a password field. Of a box for a password or a code the text is None,
    /// or empty.
    fn read(f: CFTypeRef) -> (Element, Option<String>, bool) {
        let e = element(f).unwrap_or_else(|| {
            let role = role_of(f);
            Element { label: label(f, &role), role, frame: (0.0, 0.0, 0.0, 0.0) }
        });
        if secret(f, &e.role, &name(f, &e.role)).is_some() {
            return (e, held(f).is_empty().then(String::new), secure(f));
        }
        // The raw value, whitespace kept for the caller to normalise.
        let when = date_field(f).map(|(at, date)| said_when(at, date));
        let value = when.or_else(|| attr(f, "AXValue").and_then(|v| if super::takes_text(&e.role) { text_of(v.0) } else { string_of(v.0) }));
        (e, value, false)
    }

    /// What the text box `target` holds, wherever the keyboard is.
    pub fn held_in(target: &Element) -> Option<String> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.idle.filter(|(e, _)| crate::place::same_box(target, e)).map(|(_, held)| held);
        }
        let (x, y) = target.center();
        let mut cur = hit(x, y)?;
        for _ in 0..6 {
            let (e, held, secure) = read(cur.0);
            if crate::place::same_box(target, &e) {
                return held.filter(|_| !secure);
            }
            cur = attr(cur.0, "AXParent")?;
        }
        None
    }

    /// Puts the keyboard in `target`, a text box of the front app, with no click: another window can lie over it.
    pub fn keyboard_in(target: &Element) -> bool {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.idle.is_some_and(|(e, _)| crate::place::same_box(target, &e));
        }
        let Some(app) = focused_app() else { return false };
        let (x, y) = target.center();
        // Asked of one app, not of the whole screen, it is what that app has there, whatever lies over it.
        let hit = if super::background().is_some() { raw_at(x, y) } else { hit_in(&app, x, y) };
        let Some(mut cur) = hit else { return false };
        for _ in 0..6 {
            if role_of(cur.0) == target.role && frame(cur.0).is_some_and(|f| super::same_frame(f, target.frame)) {
                let key = cfstr("AXFocused");
                // SAFETY: both are live owned references; kCFBooleanTrue is a CoreFoundation constant.
                if !settable(cur.0, "AXFocused") || unsafe { AXUIElementSetAttributeValue(cur.0, key.0, kCFBooleanTrue) } != 0 {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(100));
                return focused().is_some_and(|(now, ..)| crate::place::same_box(target, &now));
            }
            let Some(p) = attr(cur.0, "AXParent") else { return false };
            cur = p;
        }
        false
    }

    /// What an input goes to now: the control under a point, or the one with the keyboard. The last gate judges this
    /// (`Controller::gate`), so nothing here is kept from an earlier look.
    pub fn reached(at: Option<(f64, f64)>) -> crate::guard::Target {
        use crate::guard;
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.reached(at);
        }
        let pid = match at {
            Some((x, y)) => pid_at(x, y),
            None => focused_app().and_then(|a| pid_of(a.0)),
        };
        let Some(pid) = pid else { return guard::Target::default() };
        // SAFETY: a plain constructor; the new reference is owned.
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        let e = match at {
            // A window that lets clicks through can be over the one that takes them, and so can our own bar.
            Some((x, y)) => hit(x, y).filter(|h| pid_of(h.0) == Some(pid)).or_else(|| hit_in(&app, x, y)).map(|h| holder(&h)),
            None => {
                wake(pid);
                focused_element()
            }
        };
        let win = e.as_ref().and_then(|e| attr(e.0, "AXWindow").or_else(|| attr(e.0, "AXTopLevelUIElement")));
        let win = win.or_else(|| at.is_none().then(|| own_window(&app)).flatten());
        let (control, held, secure) = e.as_ref().map(|e| read(e.0)).unwrap_or_default();
        let held = held.filter(|_| super::takes_text(&control.role) && !secure);
        let picked = e.as_ref().filter(|_| at.is_none() && held.is_some()).and_then(|e| attr_string(e.0, "AXSelectedText")).unwrap_or_default();

        let name = attr_string(app.0, "AXTitle").unwrap_or_default();
        let browser = crate::apps::is_browser(&name);
        let inside = e.as_ref().and_then(|e| page_of(e.0));
        let page = inside.is_some();
        let url = inside.or_else(|| win.as_ref().filter(|_| browser).and_then(web_page_in)).and_then(|p| page_url(&p));
        let button = || {
            let sheet = win.as_ref().and_then(sheet_of);
            let dialog = e.as_ref().and_then(|e| attr(e.0, "AXTopLevelUIElement"));
            let button = [&dialog, &sheet, &win].into_iter().flatten().find_map(|w| attr(w.0, "AXDefaultButton"))?;
            Some(self::name(button.0, "AXButton"))
        };
        guard::Target {
            screen: guard::screen(&name, &win.as_ref().and_then(|w| attr_string(w.0, "AXTitle")).unwrap_or_default()),
            app: guard::known_as(Some(name), crate::apps::bundle_of(pid)).unwrap_or_default(),
            window: win.as_ref().and_then(|w| window_id(w.0)),
            name: super::field_name(&control, held.as_deref()).into(),
            // A button or a box outside the page is the browser's own.
            unread: browser && url.is_none() && (page || !actionable(&control.role)),
            site: url.and_then(|u| crate::links::sites(&u).into_iter().next()),
            page,
            bookmark: browser && !page && e.as_ref().is_some_and(|e| in_bookmarks(e.0)),
            default: at.is_none().then(button).flatten().unwrap_or_default(),
            role: control.role,
            frame: control.frame,
            held,
            picked,
            ..guard::Target::default()
        }
    }

    fn raw_at(x: f64, y: f64) -> Option<Owned> {
        #[cfg(test)]
        if super::made_up::screen().is_some() {
            return None;
        }
        // Asked of its app, it is what that app has there, whatever lies over it.
        if let Some(task) = super::background() {
            let (pid, id) = task?;
            return hit_in(&Owned(unsafe { AXUIElementCreateApplication(pid) }), x, y).filter(|h| in_window(h, id));
        }
        hit_in(&Owned(unsafe { AXUIElementCreateSystemWide() }), x, y)
    }

    /// The deepest element at the point in `whole`: an app, or the whole system.
    fn hit_in(whole: &Owned, x: f64, y: f64) -> Option<Owned> {
        unsafe { AXUIElementSetMessagingTimeout(whole.0, 0.25) };
        let mut out: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyElementAtPosition(whole.0, x as f32, y as f32, &mut out) };
        (err == 0 && !out.is_null()).then_some(Owned(out))
    }

    /// The deepest element at the point, waking a browser's page tree the
    /// first time.
    fn hit(x: f64, y: f64) -> Option<Owned> {
        let h = raw_at(x, y)?;
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(h.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
            // The page's tree is built on request: look again.
            std::thread::sleep(Duration::from_millis(150));
            return raw_at(x, y).or(Some(h));
        }
        Some(h)
    }

    fn actions(e: CFTypeRef) -> Vec<String> {
        let mut out: CFTypeRef = std::ptr::null();
        if unsafe { AXUIElementCopyActionNames(e, &mut out) } != 0 || out.is_null() {
            return Vec::new();
        }
        let list = Owned(out);
        if unsafe { CFGetTypeID(list.0) != CFArrayGetTypeID() } {
            return Vec::new();
        }
        let n = unsafe { CFArrayGetCount(list.0) }.min(32);
        (0..n).filter_map(|i| string_of(unsafe { CFArrayGetValueAtIndex(list.0, i) })).collect()
    }

    /// Press `target` (an element a click check confirmed) through
    /// Accessibility, without moving the pointer. Looks it up again where a
    /// click would go and presses only the element with the same role and frame.
    pub fn press(target: &Element) -> Result<(), &'static str> {
        if !super::pressable(&target.role) {
            return Err("not a button or link");
        }
        #[cfg(test)]
        if let Some(s) = super::made_up::screen()
            && let Some(done) = s.presses
        {
            if let Some(then) = s.then {
                super::made_up::show(*then);
            }
            return done;
        }
        let (cx, cy) = super::spot(target);
        let h = hit(cx, cy).ok_or("nothing there")?;
        if kept_out(&h) {
            return Err(crate::guard::KEPT_OUT);
        }
        let mut cur = retained(h.0);
        for _ in 0..5 {
            let role = role_of(cur.0);
            if role == target.role {
                if !frame(cur.0).is_some_and(|f| super::same_frame(f, target.frame)) {
                    return Err("a different element is there now");
                }
                if !actions(cur.0).iter().any(|a| a == "AXPress") {
                    return Err("it has no press action");
                }
                let name = cfstr("AXPress");
                return match unsafe { AXUIElementPerformAction(cur.0, name.0) } {
                    0 => Ok(()),
                    _ => Err(super::REFUSED),
                };
            }
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => break,
            }
        }
        Err("the element wasn't found again")
    }

    /// Whether `target` is what a click at its centre would reach, not
    /// covered by an open dialog, menu or popover. True when nothing can be
    /// read there (no reason to drop it).
    pub fn on_top(target: &Element) -> bool {
        reaches(target, target.center())
    }

    /// [`on_top`] for a click at `p`.
    pub fn reaches(target: &Element, p: (f64, f64)) -> bool {
        let Some(h) = hit(p.0, p.1) else { return true };
        // Our own bar or chat gives way to the click (`Agent::clear_way`).
        if pid_of(h.0) == Some(std::process::id() as i32) {
            return true;
        }
        let is_it = |e: CFTypeRef| role_of(e) == target.role && frame(e).is_some_and(|f| super::same_frame(f, target.frame));
        let mut cur = retained(h.0);
        for _ in 0..6 {
            if is_it(cur.0) {
                return true;
            }
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => break,
            }
        }
        // An app may answer with what holds the control: in the Open panel a hit on the search field gives the split
        // view around it (2026-12-22). What covers a control does not hold it. A page's own hit-test is exact.
        if in_page(h.0) {
            return false;
        }
        let at = |e: CFTypeRef| frame(e).is_some_and(|(x, y, w, h)| p.0 >= x && p.0 <= x + w && p.1 >= y && p.1 <= y + h);
        let mut level = vec![h];
        for _ in 0..4 {
            level = level.iter().flat_map(|e| children(e.0)).take(200).filter(|k| at(k.0)).collect();
            if level.iter().any(|k| is_it(k.0)) {
                return true;
            }
        }
        false
    }

    fn pid_of(e: CFTypeRef) -> Option<i32> {
        let mut pid = 0;
        // SAFETY: `e` is a live AXUIElement; `pid` outlives the call.
        (unsafe { AXUIElementGetPid(e, &mut pid) } == 0 && pid > 0).then_some(pid)
    }

    /// The process that owns window `id`.
    fn owner(id: u32) -> Option<i32> {
        /// kCGWindowListOptionIncludingWindow
        const ONLY_IT: u32 = 8;
        let key = cfstr("kCGWindowOwnerPID");
        // SAFETY: the list is owned here and outlives the dictionary and the number read from it.
        unsafe {
            let list = Owned(CGWindowListCopyWindowInfo(ONLY_IT, id));
            if list.0.is_null() || CFArrayGetCount(list.0) == 0 {
                return None;
            }
            int_of(CFDictionaryGetValue(CFArrayGetValueAtIndex(list.0, 0), key.0)).map(|p| p as i32)
        }
    }

    /// The bundle id of the app that takes a click at (x, y), as the window server decides it: a panel can lie over the
    /// front app, and a window can let clicks through. Open Skydive's own bar gives way to a click
    /// (`Agent::clear_way`), so what is under it counts.
    pub fn app_at(x: i32, y: i32) -> Option<String> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return Some(s.at_point().bundle.into());
        }
        crate::apps::bundle_of(pid_at(x as f64, y as f64)?)
    }

    fn pid_at(x: f64, y: f64) -> Option<i32> {
        match super::background() {
            Some(task) => task.map(|t| t.0),
            None => pid_there(x, y),
        }
    }

    /// The size in points of the display that is the main one now.
    pub fn main_size() -> Option<(i32, i32)> {
        // SAFETY: plain calls without pointers.
        let (w, h) = unsafe { (CGDisplayPixelsWide(CGMainDisplayID()), CGDisplayPixelsHigh(CGMainDisplayID())) };
        (w > 0 && h > 0).then_some((w as i32, h as i32))
    }

    fn pid_there(x: f64, y: f64) -> Option<i32> {
        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" {
            fn NSApplicationLoad() -> bool;
        }
        // SAFETY: plain calls without pointers.
        let high = unsafe { CGDisplayPixelsHigh(CGMainDisplayID()) } as f64;
        // AppKit counts from the bottom; the middle of the pixel.
        let p = objc2_foundation::NSPoint::new(x + 0.5, high - y - 0.5);
        // SAFETY: a class method that takes a point and a number and returns a number.
        let under = |w: isize| -> isize { unsafe { objc2::msg_send![objc2::class!(NSWindow), windowNumberAtPoint: p, belowWindowWithWindowNumber: w] } };
        let mut win = under(0);
        if win == 0 {
            // A process with no window of its own (a bench run) gets no answer before AppKit is loaded.
            // SAFETY: a plain call; it does nothing the second time.
            unsafe { NSApplicationLoad() };
            win = under(0);
        }
        // More windows than Open Skydive has.
        for _ in 0..32 {
            let pid = u32::try_from(win).ok().filter(|w| *w > 0).and_then(owner)?;
            if pid != std::process::id() as i32 {
                // The menu bar is the system's own window: there the icon under the point says whose it is.
                return if crate::apps::bundle_of(pid).is_some() { Some(pid) } else { pid_of(raw_at(x, y)?.0) };
            }
            win = under(win);
        }
        None
    }

    /// The bundle ids of the app that gets the keys. A panel can have them while another app is in front, so every
    /// source counts.
    pub fn apps_with_keys() -> Vec<String> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return vec![s.bundle.into()];
        }
        if let Some(task) = super::background() {
            return task.and_then(|t| crate::apps::bundle_of(t.0)).into_iter().collect();
        }
        // SAFETY: creates an owned system-wide element.
        let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
        // SAFETY: `sys` is a live owned element.
        unsafe { AXUIElementSetMessagingTimeout(sys.0, 0.25) };
        let has = |name: &str| attr(sys.0, name).and_then(|e| pid_of(e.0));
        let pids = [has("AXFocusedUIElement"), has("AXFocusedApplication"), crate::apps::front_pid()];
        pids.into_iter().flatten().filter_map(crate::apps::bundle_of).collect()
    }

    /// Whether `e` belongs to an app the hands keep out of.
    fn kept_out(e: &Owned) -> bool {
        pid_of(e.0).and_then(crate::apps::bundle_of).is_some_and(|b| crate::guard::kept_out(&b))
    }

    /// Makes `target`, a control of the front window, something a click can reach. A window of another app that lies
    /// over the front app's window is put behind it (the front app can have the keys while its window is behind); one
    /// that stays (a system prompt) leaves the parts it does not cover ([`super::spot`]). Err: what covers it, empty
    /// when that is not known.
    pub fn uncover(target: &Element) -> Result<(), String> {
        if on_top(target) {
            return Ok(());
        }
        // Nothing of the owner's windows is moved for a task in the background.
        if super::background().is_some() {
            return Err(String::new());
        }
        let (cx, cy) = target.center();
        let over = || hit(cx, cy).and_then(|h| pid_of(h.0));
        let front = focused_app().and_then(|a| pid_of(a.0));
        if over().is_some_and(|p| Some(p) != front)
            && let Some(w) = front_window()
        {
            let raise = cfstr("AXRaise");
            // SAFETY: both are live owned references; an element without the action returns an error.
            unsafe { AXUIElementPerformAction(w.0, raise.0) };
            std::thread::sleep(Duration::from_millis(200));
            log::info!("ax: raised the front window over another app's");
            if on_top(target) {
                return Ok(());
            }
        }
        if super::spot_in(target, |p| reaches(target, p)).is_some() {
            return Ok(());
        }
        Err(if over() == front {
            element_at(cx, cy).map(|e| e.describe()).unwrap_or_default()
        } else {
            // SAFETY: a plain constructor; the new reference is owned.
            let app = over().map(|p| Owned(unsafe { AXUIElementCreateApplication(p) }));
            let name = app.and_then(|a| attr_string(a.0, "AXTitle")).filter(|n| !n.is_empty());
            name.map(|n| format!("a window of {n}")).unwrap_or_default()
        })
    }

    /// Puts `text` at the caret of the focused native text area as one edit, so macOS does not change it on the way:
    /// typed by keys, `tape` on a new line became `Tape` (bench 2026-12-21). False when that is not possible or did
    /// nothing: then the keys type it.
    pub fn insert(text: &str) -> bool {
        let Some(f) = focused_element() else { return false };
        if kept_out(&f) || role_of(f.0) != "AXTextArea" || !settable(f.0, "AXSelectedText") || in_page(f.0) {
            return false;
        }
        let read = |n: &str| attr(f.0, n).and_then(|v| string_of(v.0));
        // None in a new, empty note: Notes gives no value until it holds something (mini, 2026-12-22).
        let was = read("AXValue");
        if read("AXSelectedText").as_deref() == Some(text) {
            return false;
        }
        let (key, new) = (cfstr("AXSelectedText"), cfstr(text));
        // SAFETY: `f`, `key` and `new` are live owned references.
        if unsafe { AXUIElementSetAttributeValue(f.0, key.0, new.0) } != 0 {
            return false;
        }
        // A late change, or one that cannot be read, must not be typed a second time by keys.
        (0..10).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            read("AXValue") != was
        }) || was.is_none()
    }

    /// The outermost web page that holds `e`: a frame in it can have another address.
    fn page_of(e: CFTypeRef) -> Option<Owned> {
        let (mut cur, mut page) = (retained(e), None);
        for _ in 0..200 {
            if attr_string(cur.0, "AXRole").as_deref() == Some("AXWebArea") {
                page = Some(retained(cur.0));
            }
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => break,
            }
        }
        page
    }

    /// Whether `e` is inside a web page.
    fn in_page(e: CFTypeRef) -> bool {
        let mut cur = retained(e);
        for _ in 0..40 {
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => return false,
            }
            if attr_string(cur.0, "AXRole").as_deref() == Some("AXWebArea") {
                return true;
            }
        }
        false
    }

    /// The clickable thing at (x, y) in screen points: the button, link or
    /// field containing the deepest element there, or that element.
    pub fn element_at(x: f64, y: f64) -> Option<Element> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.at_point().under;
        }
        element(holder(&hit(x, y)?).0)
    }

    /// Whether `e` stands in a browser's bar or menu of bookmarks, by the names of what holds it.
    fn in_bookmarks(e: CFTypeRef) -> bool {
        const NAMES: [&str; 6] = ["bookmark", "favorite", "favourite", "bladwijzer", "favoriet", "lesezeichen"];
        let mut cur = attr(e, "AXParent");
        for _ in 0..12 {
            let Some(p) = cur.filter(|p| !matches!(role_of(p.0).as_str(), "AXWindow" | "AXApplication")) else { return false };
            let named = |a: &str| attr_string(p.0, a).is_some_and(|t| NAMES.iter().any(|n| t.to_lowercase().contains(n)));
            if ["AXTitle", "AXDescription", "AXIdentifier"].into_iter().any(named) {
                return true;
            }
            cur = attr(p.0, "AXParent");
        }
        false
    }

    /// The button, link or field that holds `h`, or `h` itself.
    fn holder(h: &Owned) -> Owned {
        let mut cur = retained(h.0);
        for _ in 0..5 {
            if actionable(&role_of(cur.0)) {
                return cur;
            }
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => break,
            }
        }
        retained(h.0)
    }

    /// Elements within `radius` of `p` whose label names `target`, in the
    /// window under `p`. Bounded in time and size: a huge page is cut short
    /// rather than holding up the click.
    /// Every named control within `radius` of `p` in the window there.
    pub fn controls_near(p: (f64, f64), radius: f64) -> Vec<Element> {
        let win = hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")));
        win.as_ref().map(|w| search(w, p, radius, &[], 300)).unwrap_or_default()
    }

    pub fn labelled_near(p: (f64, f64), radius: f64, target: &str) -> Vec<Element> {
        let tw = target_words(target);
        if tw.is_empty() {
            return Vec::new();
        }
        let win = hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")));
        let mut out = win.as_ref().map(|w| search(w, p, radius, &tw, 400)).unwrap_or_default();
        // Nothing by that name around the aim: look through the whole front
        // window (where the model's point may not even be).
        if out.is_empty()
            && let Some(front) = front_window()
        {
            out = search(&front, p, f64::INFINITY, &tw, 700);
        }
        out
    }

    /// Labelled texts and controls in the front window (for aim checks).
    pub fn named_on_screen(at: Option<(f64, f64)>) -> Vec<Element> {
        scan(window_at(at), 300, |_| true, None)
    }

    /// One-character texts (a-h, 1-8): a board's edge labels, if any.
    pub fn board_labels() -> Vec<Element> {
        let one = |l: &str| {
            let mut c = l.chars();
            c.next().is_some_and(|c| "abcdefgh12345678".contains(c.to_ascii_lowercase())) && c.next().is_none()
        };
        scan(front_window(), 120, one, None)
    }

    /// Labelled controls and texts in the front window whose label passes
    /// `keep`, at most `cap` of them, within 400 ms. An app's own menus that are drawn go into `menus` (not a web
    /// page's: its menu is part of the page).
    fn scan(win: Option<Owned>, cap: usize, keep: impl Fn(&str) -> bool, mut menus: Option<&mut Vec<Owned>>) -> Vec<Element> {
        let Some(win) = win else { return Vec::new() };
        let deadline = Instant::now() + Duration::from_millis(400);
        let shown = frame(win.0);
        let mut out = Vec::new();
        let mut stack = vec![(retained(win.0), false)];
        let mut seen = 0;
        while let Some((e, in_page)) = stack.pop() {
            seen += 1;
            if seen > 6000 || Instant::now() > deadline || out.len() > cap {
                break;
            }
            let role = role_of(e.0);
            // What a page scrolled out of view takes no time and no place: on a list of 180 rows the walk ended before
            // the rows in view, and a 35B made up the one it looked for (hard round, 2026-12-26).
            let place = if in_page { frame(e.0) } else { None };
            if shown.zip(place).is_some_and(|(w, f)| super::scrolled_away(w, f)) {
                continue;
            }
            let in_page = in_page || role == "AXWebArea";
            if role == "AXMenu" && !in_page {
                // A closed submenu is in the tree with no size.
                if !frame(e.0).is_some_and(|f| f.2 > 1.0 && f.3 > 1.0) {
                    continue;
                }
                if let Some(m) = menus.as_deref_mut() {
                    m.push(retained(e.0));
                }
            }
            let kids = inside(e.0, &role);
            if (actionable(&role) || role == "AXStaticText")
                && let Some(frame) = place.or_else(|| frame(e.0))
            {
                // An item shown only while option is held (Always Open With) follows the one it replaces, at its place.
                let alternate = |last: &Element| role == "AXMenuItem" && last.role == role && super::same_frame(last.frame, frame);
                let l = label(e.0, &role);
                let l = l.trim();
                if !l.is_empty() && keep(l) && !out.last().is_some_and(alternate) {
                    out.push(Element { role, label: l.to_string(), frame });
                }
            }
            // Reversed onto the stack, so they come off in reading order (a table listed bottom row first).
            stack.extend(kids.into_iter().rev().map(|k| (k, in_page)));
        }
        // A row comes before the box in it.
        let secrets = told(None);
        for e in &mut out {
            e.label = super::without(&e.label, &secrets);
        }
        out
    }

    /// Whether a click on `target` can do something: it, or what holds it, is a control or has a press action.
    /// Plain text has neither: a 35B clicked "To exit full screen, press and hold" three times (live, 2026-12-19).
    /// True when nothing can be read there.
    pub fn can_press(target: &Element) -> bool {
        let (cx, cy) = target.center();
        let Some(h) = hit(cx, cy) else { return true };
        let mut cur = retained(h.0);
        for _ in 0..6 {
            let role = role_of(cur.0);
            if actionable(&role) || actions(cur.0).iter().any(|a| a == "AXPress") {
                return true;
            }
            if role == "AXWindow" {
                break;
            }
            match attr(cur.0, "AXParent") {
                Some(p) => cur = p,
                None => break,
            }
        }
        false
    }

    /// Whether the front window fills the screen in its own space (its green button or ctrl+cmd+f).
    pub fn full_screen() -> bool {
        let Some(w) = front_window() else { return false };
        attr(w.0, "AXFullScreen").is_some_and(|v| v.0 == unsafe { kCFBooleanTrue })
    }

    /// Which screen this is: the front app and its window's title. The
    /// model's aim, once checked, holds until this changes.
    /// The window under `at` (screen points), or the front app's.
    fn window_at(at: Option<(f64, f64)>) -> Option<Owned> {
        if let Some(p) = at
            && let Some(w) = hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")))
        {
            return Some(w);
        }
        front_window()
    }

    /// "App | window title" of the window under `at` (a click's point), else
    /// the front app's: what was in front (VS Code) is not always what is
    /// being clicked (Chrome beside it).
    pub fn screen_key(at: Option<(f64, f64)>) -> Option<String> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return Some(crate::guard::window_named(s.app, &s.title));
        }
        if let Some(w) = at.and_then(|p| window_at(Some(p))) {
            let app = attr(w.0, "AXParent");
            let name = app.and_then(|a| attr_string(a.0, "AXTitle")).unwrap_or_default();
            let title = attr_string(w.0, "AXTitle").unwrap_or_default();
            return Some(crate::guard::window_named(&name, &title));
        }
        let app = focused_app()?;
        let name = attr_string(app.0, "AXTitle").unwrap_or_default();
        let title = own_window(&app).and_then(|w| attr_string(w.0, "AXTitle")).unwrap_or_default();
        Some(crate::guard::window_named(&name, &title))
    }

    /// The number macOS gives a window, the one Docklane knows it by.
    fn window_id(e: CFTypeRef) -> Option<u32> {
        let mut id = 0;
        // SAFETY: `e` is a live AXUIElement; `id` outlives the call.
        (unsafe { _AXUIElementGetWindow(e, &mut id) } == 0 && id != 0).then_some(id)
    }

    /// The window `screen_key` names: its number, when macOS gives one, and the bundle id of its app.
    pub fn window_in_front() -> Option<(Option<u32>, String)> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return Some((Some(s.window), s.bundle.into()));
        }
        let app = focused_app()?;
        // A menu or a bubble can have the keyboard for a moment: Docklane does not know its number.
        let real = |w: &Owned| matches!(attr_string(w.0, "AXSubrole").as_deref(), Some("AXStandardWindow" | "AXDialog"));
        let win = match super::background() {
            Some(_) => front_window(),
            None => ["AXFocusedWindow", "AXMainWindow"].iter().find_map(|name| attr(app.0, name).filter(real)),
        };
        Some((win.and_then(|w| window_id(w.0)), crate::apps::bundle_of(pid_of(app.0)?)?))
    }

    /// The title window `id` has for a screen reader: there a browser says that it is private. None for a window that
    /// Accessibility does not list, such as one on another desktop.
    pub fn window_title(pid: i32, id: u32) -> Option<String> {
        // SAFETY: creates an owned AXUIElement for a process id; released on drop.
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        // SAFETY: `app` is a live owned AXUIElement.
        unsafe { AXUIElementSetMessagingTimeout(app.0, 0.25) };
        let win = children(app.0).into_iter().find(|w| window_id(w.0) == Some(id))?;
        attr_string(win.0, "AXTitle")
    }

    /// The windows of process `pid` that lie over the front window of the owner's app, menus and panels too, and that window.
    pub fn over_front(pid: i32) -> (Vec<u32>, Option<u32>) {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return (s.over, None);
        }
        let front = crate::apps::real_front_pid();
        let mut over = Vec::new();
        for (whose, layer, id) in shown() {
            if whose == pid && Some(pid) != front {
                over.push(id);
            } else if Some(whose) == front && layer == 0 {
                return (over, Some(id));
            }
        }
        (over, None)
    }

    /// The windows of process `pid` that are on the screen, wherever they lie.
    pub fn windows_of(pid: i32) -> Vec<u32> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return [s.over, s.under_it].concat();
        }
        shown().into_iter().filter(|w| w.0 == pid).map(|w| w.2).collect()
    }

    /// Whether window `id` is as low as a question of a page or a window that a page opens: a browser window is higher.
    pub fn is_low(id: u32) -> bool {
        /// kCGWindowListOptionIncludingWindow
        const ONLY_IT: u32 = 8;
        const LOW: i64 = 400;
        let (bounds, height) = (cfstr("kCGWindowBounds"), cfstr("Height"));
        // SAFETY: the list is owned here and outlives the dictionaries and the number read from it; each is checked for null.
        unsafe {
            let list = Owned(CGWindowListCopyWindowInfo(ONLY_IT, id));
            if list.0.is_null() || CFArrayGetCount(list.0) == 0 {
                return false;
            }
            let frame = CFDictionaryGetValue(CFArrayGetValueAtIndex(list.0, 0), bounds.0);
            !frame.is_null() && int_of(CFDictionaryGetValue(frame, height.0)).is_some_and(|h| h < LOW)
        }
    }

    /// Whether the search panel of macOS is on the screen.
    pub fn search_shown() -> bool {
        #[cfg(test)]
        if super::made_up::screen().is_some() {
            return false;
        }
        /// kCGStatusWindowLevel: its sign in the menu bar is always there.
        const MENU_BAR: i64 = 25;
        let panel = |&(pid, layer, _): &(i32, i64, u32)| {
            layer > 0 && layer != MENU_BAR && crate::apps::bundle_of(pid).is_some_and(|b| crate::guard::is_search(&b))
        };
        shown().iter().any(panel)
    }

    /// The windows on the screen from front to back: of which process, on which layer, and its number.
    fn shown() -> Vec<(i32, i64, u32)> {
        /// kCGWindowListOptionOnScreenOnly and kCGWindowListExcludeDesktopElements
        const SHOWN: u32 = 1 | 16;
        let (owner, layer, number) = (cfstr("kCGWindowOwnerPID"), cfstr("kCGWindowLayer"), cfstr("kCGWindowNumber"));
        // SAFETY: the list is owned here and outlives the dictionaries and the numbers read from it.
        unsafe {
            let list = Owned(CGWindowListCopyWindowInfo(SHOWN, 0));
            if list.0.is_null() {
                return Vec::new();
            }
            let get = |i, k: &Owned| int_of(CFDictionaryGetValue(CFArrayGetValueAtIndex(list.0, i), k.0)).unwrap_or_default();
            (0..CFArrayGetCount(list.0)).map(|i| (get(i, &owner) as i32, get(i, &layer), get(i, &number) as u32)).collect()
        }
    }

    /// Whether window `id` is the one that the owner has in front.
    pub fn in_front(id: u32) -> bool {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.theirs.is_none_or(|t| t == id);
        }
        over_front(-1).1 == Some(id)
    }

    /// Gives process `pid` the front, with its main window. By Accessibility: macOS did not do it when this app asked for it while
    /// it was not in front itself (2026-12-27).
    pub fn to_front(pid: i32) {
        // SAFETY: creates an owned AXUIElement for a process id; released on drop.
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        // SAFETY: all are live owned references; kCFBooleanTrue is a CoreFoundation constant.
        unsafe {
            AXUIElementSetMessagingTimeout(app.0, 0.25);
            AXUIElementSetAttributeValue(app.0, cfstr("AXFrontmost").0, kCFBooleanTrue);
            if let Some(w) = attr(app.0, "AXMainWindow") {
                AXUIElementPerformAction(w.0, cfstr("AXRaise").0);
            }
        }
    }

    /// Brings window `id` of process `pid` before the other windows of its app.
    pub fn raise(pid: i32, id: u32) {
        #[cfg(test)]
        if super::made_up::screen().is_some() {
            return;
        }
        // SAFETY: creates an owned AXUIElement for a process id; released on drop.
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        if let Some(w) = children(app.0).into_iter().find(|w| window_id(w.0) == Some(id)) {
            // SAFETY: both are live owned references; an element without the action returns an error.
            unsafe { AXUIElementPerformAction(w.0, cfstr("AXRaise").0) };
        }
    }

    /// The frame of the web page in the front window (its AXWebArea), in
    /// screen points: where a browser's viewport is.
    pub fn web_area() -> Option<(f64, f64, f64, f64)> {
        #[cfg(test)]
        if let Some(s) = super::made_up::screen() {
            return s.page.map(|_| (0.0, 80.0, 2000.0, 2000.0));
        }
        frame(web_page_in(&front_window()?)?.0).filter(|f| f.2 > 50.0 && f.3 > 50.0)
    }

    fn page_url(page: &Owned) -> Option<String> {
        let url = attr(page.0, "AXURL")?;
        // SAFETY: reads the type of a live reference before reading it as a URL; its string lives as long as `url`.
        unsafe { if CFGetTypeID(url.0) == CFURLGetTypeID() { string_of(CFURLGetString(url.0)) } else { string_of(url.0) } }
    }

    fn web_page_in(win: &Owned) -> Option<Owned> {
        let deadline = Instant::now() + Duration::from_millis(250);
        // Breadth first: the page sits a few levels down, under the toolbar.
        let mut queue = std::collections::VecDeque::from([retained(win.0)]);
        let mut seen = 0;
        while let Some(e) = queue.pop_front() {
            seen += 1;
            if seen > 1500 || Instant::now() > deadline {
                return None;
            }
            if attr_string(e.0, "AXRole").as_deref() == Some("AXWebArea") {
                return Some(e);
            }
            queue.extend(children(e.0));
        }
        None
    }

    fn sheet_of(win: &Owned) -> Option<Owned> {
        children(win.0).into_iter().find(|k| attr_string(k.0, "AXRole").as_deref() == Some("AXSheet"))
    }

    /// The dialog, sheet or alert in front, if any: its title and its labelled controls and texts (the list's own
    /// walk, inside it only).
    pub fn front_modal() -> Option<(String, Vec<Element>)> {
        let win = front_window()?;
        let sheet = sheet_of(&win);
        // SAFETY: reads a CoreFoundation constant; CFBoolean values are singletons, so the pointers compare.
        let modal = attr(win.0, "AXModal").is_some_and(|v| v.0 == unsafe { kCFBooleanTrue });
        let dialog = matches!(attr_string(win.0, "AXSubrole").as_deref(), Some("AXDialog" | "AXSystemDialog"));
        let front = match sheet {
            Some(s) => s,
            None if modal || dialog => win,
            None => return None,
        };
        let title = attr_string(front.0, "AXTitle").unwrap_or_default();
        Some((title, scan(Some(front), 20, |_| true, None)))
    }

    /// The app with focus. The system-wide question gives nothing to some processes (one started from a shell,
    /// 2026-12-19): then the app in front by its process id.
    /// Never Open Skydive itself: with its own bar in front the list read `Open Skydive Bar` with 0 controls (bench
    /// 2026-12-21). Then the app behind it, as the user sees it. Nor Gnomon or Docklane: the model took Gnomon's panel
    /// for a dialog over its page and tried all its buttons (2026-12-25).
    fn focused_app() -> Option<Owned> {
        #[cfg(test)]
        if super::made_up::screen().is_some() {
            return None;
        }
        if let Some(task) = super::background() {
            // SAFETY: creates an owned AXUIElement for a process id; released on drop.
            return task.map(|t| Owned(unsafe { AXUIElementCreateApplication(t.0) }));
        }
        let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
        unsafe { AXUIElementSetMessagingTimeout(sys.0, 0.25) };
        let app = attr(sys.0, "AXFocusedApplication").or_else(|| {
            let pid = crate::apps::front_pid().filter(|p| *p > 0)?;
            Some(Owned(unsafe { AXUIElementCreateApplication(pid) }))
        })?;
        let mut pid = 0;
        // SAFETY: `app` is a live owned AXUIElement; `pid` outlives the call.
        if unsafe { AXUIElementGetPid(app.0, &mut pid) } != 0 {
            return Some(app);
        }
        let ours = |p: i32| p as u32 == std::process::id() || crate::apps::bundle_of(p).is_some_and(|b| crate::guard::kept_out(&b));
        let behind = crate::apps::work_pid(pid, crate::apps::front_pid(), || crate::apps::behind_us().and_then(|n| crate::apps::pid_of(&n)), ours)?;
        if behind == pid {
            return Some(app);
        }
        // SAFETY: creates an owned AXUIElement for a process id; released on drop.
        Some(Owned(unsafe { AXUIElementCreateApplication(behind) }))
    }

    fn front_window() -> Option<Owned> {
        let app = focused_app()?;
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
            std::thread::sleep(Duration::from_millis(150));
        }
        own_window(&app)
    }

    /// The window of `app` to work in: the one with its keyboard, or that of the task in the background. None: it is closed.
    fn own_window(app: &Owned) -> Option<Owned> {
        match super::background() {
            Some(task) => children(app.0).into_iter().find(|w| window_id(w.0) == Some(task.map_or(0, |t| t.1))),
            None => attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow")),
        }
    }

    fn search(win: &Owned, p: (f64, f64), radius: f64, tw: &[String], ms: u64) -> Vec<Element> {
        let target = tw.join(" ");
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut out = Vec::new();
        let mut stack = vec![retained(win.0)];
        let mut seen = 0;
        while let Some(e) = stack.pop() {
            seen += 1;
            if seen > 8000 || Instant::now() > deadline {
                log::info!("ax: search for {target:?} cut short after {seen} elements");
                break;
            }
            let fr = frame(e.0);
            // A branch whose box is far from the point holds nothing near it.
            if let Some((x, y, w, h)) = fr
                && w > 1.0
                && h > 1.0
            {
                let dx = (x - p.0).max(p.0 - (x + w)).max(0.0);
                let dy = (y - p.1).max(p.1 - (y + h)).max(0.0);
                if dx.hypot(dy) > radius {
                    continue;
                }
            }
            let role = role_of(e.0);
            stack.extend(inside(e.0, &role));
            if (actionable(&role) || role == "AXStaticText" || role == "AXImage")
                && let Some(frame) = fr
            {
                let l = label(e.0, &role);
                // No target words: every named control (for the decider).
                let keep = if tw.is_empty() { actionable(&role) && !l.is_empty() } else { label_score(&role, &l, tw) > 0 };
                if keep {
                    out.push(Element { role, label: l, frame });
                }
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_long_text_is_read_whole() {
            let long = "BOX-484 \u{e9}\u{1f4e6}\n".repeat(400);
            assert_eq!(super::string_of(super::cfstr(&long).0), Some(long));
            assert_eq!(super::string_of(super::cfstr("").0).as_deref(), Some(""));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_named_controls_are_all_found_once_each() {
        let el = |role: &str, label: &str, frame| Element { role: role.into(), label: label.into(), frame };
        let cards = [
            el("AXLink", "View job", (860.0, 270.0, 70.0, 24.0)),
            el("AXStaticText", "View job", (866.0, 274.0, 58.0, 17.0)),
            el("AXLink", "View job", (860.0, 520.0, 70.0, 24.0)),
            el("AXButton", "Messaging, 0 new notifications", (878.0, 119.0, 80.0, 52.0)),
            el("AXLink", "View jobs in Phoenix", (40.0, 700.0, 160.0, 20.0)),
        ];
        let (exact, named) = best_named("View job", &cards);
        assert!(exact);
        assert_eq!(named.len(), 2, "{named:?}");
        assert_eq!(named[0].frame.1, 270.0);
        assert_eq!(named[1].frame.1, 520.0);
        let (exact, named) = best_named("Messaging", &cards);
        assert!(named.len() == 1 && named[0].role == "AXButton", "{exact} {named:?}");
        assert!(best_named("Quantum", &cards).1.is_empty());
    }

    #[test]
    fn a_date_or_time_is_read_as_people_write_it() {
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).and_then(|d| d.and_hms_opt(19, 0, 0)).unwrap();
        let day = |s: &str, day_first| when(s, now, true, day_first).map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        for s in ["5 March 2027", "March 5, 2027", "5 Mar 2027", "2027-03-05", "5/3/2027", "05-03-2027", "5 march 2027\n"] {
            assert_eq!(day(s, true).as_deref(), Some("2027-03-05 19:00"), "{s}");
        }
        assert_eq!(day("3/5/2027", false).as_deref(), Some("2027-03-05 19:00"));
        assert_eq!(day("5 March", true).as_deref(), Some("2026-03-05 19:00"));
        assert!(day("tomorrow", true).is_none() && day("5/3/27", true).is_none() && day("5", true).is_none());
        let time = |s: &str| when(s, now, false, true).map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        assert_eq!(time("9:30").as_deref(), Some("2026-12-22 09:30"));
        assert_eq!(time("9:30 PM").as_deref(), Some("2026-12-22 21:30"));
        assert!(time("5 March 2027").is_none());
    }

    #[test]
    fn an_unnamed_control_takes_the_text_before_it() {
        let texts = [
            el("AXStaticText", "Starts:", 10.0, 100.0, 50.0, 16.0),
            el("AXStaticText", "Repeat:", 10.0, 130.0, 50.0, 16.0),
            el("AXStaticText", "to", 150.0, 100.0, 10.0, 16.0),
        ];
        assert_eq!(row_name((70.0, 98.0, 60.0, 22.0), &texts).as_deref(), Some("Starts"));
        assert_eq!(row_name((170.0, 98.0, 60.0, 22.0), &texts).as_deref(), Some("Starts"), "the second field of the row");
        assert_eq!(row_name((70.0, 160.0, 60.0, 22.0), &texts), None);
        assert_eq!(row_name((0.0, 130.0, 8.0, 16.0), &texts), None, "a text after it is not its name");
    }

    #[test]
    fn a_row_is_dragged_by_its_name() {
        let row = el("AXRow", "a.txt: selected", 0.0, 100.0, 600.0, 20.0);
        let name = el("AXStaticText", "a.txt", 40.0, 102.0, 200.0, 16.0);
        let other = el("AXStaticText", "a.txt", 40.0, 140.0, 200.0, 16.0);
        assert_eq!(grip_in(&row, &[other.clone(), row.clone(), name]), (52.0, 110.0));
        assert_eq!(grip_in(&row, &[other, row.clone()]), row.center());
    }

    #[test]
    fn a_covered_middle_leaves_the_ends() {
        let row = el("AXCell", "a.txt", 100.0, 100.0, 400.0, 20.0);
        assert_eq!(spot_in(&row, |_| true), Some((300.0, 110.0)), "the centre when it is free");
        // A prompt over x 250 to 510: the left end, never a point under it.
        assert_eq!(spot_in(&row, |p| !(250.0..510.0).contains(&p.0)), Some((112.0, 110.0)));
        assert_eq!(spot_in(&row, |p| p.0 > 450.0), Some((488.0, 110.0)));
        assert_eq!(spot_in(&row, |_| false), None, "all of it covered");
    }

    #[test]
    fn ordinals_pick_by_reading_order() {
        assert_eq!(ordinal("second View job"), Some((2, "View job".into())));
        assert_eq!(ordinal("the 3rd Reply"), Some((3, "Reply".into())));
        assert_eq!(ordinal("last Like"), Some((-1, "Like".into())));
        assert_eq!(ordinal("Reply on the first one"), Some((1, "Reply on".into())));
        assert_eq!(ordinal("View job"), None);
        assert!(label_says_ordinal("Last name (optional)", "Last name"));
        assert!(label_says_ordinal("First name", "first name"));
        assert!(!label_says_ordinal("View job", "second View job"));
        assert!(!label_says_ordinal("Reply", "Reply"));
        assert_eq!(ordinal("first"), None);
        let el = |x: f64, y: f64| Element { role: "AXButton".into(), label: "Reply".into(), frame: (x, y, 50.0, 20.0) };
        // Same row a few points apart reads left to right.
        let (_, named) = best_named("Reply", &[el(300.0, 403.0), el(100.0, 400.0), el(100.0, 200.0)]);
        let xs: Vec<(f64, f64)> = named.iter().map(|e| (e.frame.0, e.frame.1)).collect();
        assert_eq!(xs, [(100.0, 200.0), (100.0, 400.0), (300.0, 403.0)]);
    }

    #[test]
    fn role_words_tell_same_named_controls_apart() {
        let el = |role: &str, y: f64| Element { role: role.into(), label: "Share".into(), frame: (100.0, y, 60.0, 20.0) };
        let page = [el("AXLink", 100.0), el("AXButton", 300.0)];
        let (_, named) = best_named("the Share button", &page);
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].role, "AXButton");
        let (_, named) = best_named("Share link", &page);
        assert_eq!(named[0].role, "AXLink");
        // No control of the named kind: keep them all.
        assert_eq!(best_named("Share tab", &page).1.len(), 2);
        assert_eq!(best_named("Share", &page).1.len(), 2);
        assert_eq!(role_hint("Inbox"), None);
    }

    #[test]
    fn controls_under_a_dialog_give_way() {
        let apply = Element { role: "AXButton".into(), label: "APPLY FOR THIS ROLE".into(), frame: (0.0, 0.0, 9.0, 9.0) };
        assert!(names_all(&apply, "Apply"));
        assert!(!names_all(&apply, "Apply now please"));
        let el = |y: f64| Element { role: "AXButton".into(), label: "Send".into(), frame: (100.0, y, 60.0, 20.0) };
        let (behind, dialog) = (el(100.0), el(300.0));
        let kept = uncovered(vec![behind.clone(), dialog.clone()], |e| e.frame.1 == 300.0);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0], dialog);
        // Nothing can be told: keep them all.
        assert_eq!(uncovered(vec![behind.clone(), dialog.clone()], |_| false).len(), 2);
        assert_eq!(uncovered(vec![behind.clone()], |_| false), [behind]);
    }

    use super::*;

    #[test]
    fn a_caption_under_a_card_clicks_the_card() {
        // From a live call: "Work" found on the screenshot under Chrome's
        // profile card (an AXButton "Google Chrome", 128 pt square); six
        // clicks on the text changed nothing.
        let card = Element { role: "AXButton".into(), label: "Google Chrome".into(), frame: (403.0, 414.0, 128.0, 128.0) };
        let caption = Element { role: "AXFound".into(), label: "Work".into(), frame: (402.0, 533.0, 142.0, 65.0) };
        assert_eq!(tile_above(&caption, std::slice::from_ref(&card)), Some(card.clone()));
        // A button far above, or beside, isn't its card.
        let high = Element { frame: (403.0, 300.0, 128.0, 128.0), ..card.clone() };
        assert_eq!(tile_above(&caption, &[high]), None);
        let beside = Element { frame: (600.0, 414.0, 128.0, 128.0), ..card.clone() };
        assert_eq!(tile_above(&caption, &[beside]), None);
        // Small things (a checkbox) aren't cards.
        let small = Element { frame: (460.0, 510.0, 20.0, 20.0), ..card };
        assert_eq!(tile_above(&caption, &[small]), None);
    }

    #[test]
    fn a_third_click_on_a_dead_spot_is_held() {
        let t = std::time::Instant::now();
        let mut spots = vec![((473, 566), t)];
        assert!(!dead_spot(&spots, (473, 566), t));
        spots.push(((480, 553), t));
        assert!(dead_spot(&spots, (471, 561), t), "same spot, aimed differently");
        assert!(!dead_spot(&spots, (470, 406), t), "somewhere else");
        assert!(!dead_spot(&spots, (473, 566), t + DEAD_FOR), "forgotten after a while");
    }


    #[test]
    fn only_plain_presses_go_through_accessibility() {
        for r in ["AXButton", "AXLink", "AXCheckBox", "AXTab", "AXMenuItem"] {
            assert!(pressable(r), "{r}");
        }
        // Where the click lands matters for these: keep the pointer.
        for r in ["AXTextField", "AXTextArea", "AXSearchField", "AXCell", "AXRow", "AXSlider", "AXComboBox", "AXFound", ""] {
            assert!(!pressable(r), "{r}");
        }
        assert!(same_frame((10.0, 10.0, 80.0, 24.0), (11.0, 9.0, 80.0, 25.0)));
        assert_eq!(stated("Size", Some("Medium"), true), "Size: Medium");
        assert_eq!(stated("Size", Some(" "), true), "Size");
        assert_eq!(stated("Medium", Some("Medium"), true), "Medium");
        assert!(!same_frame((10.0, 10.0, 80.0, 24.0), (10.0, 40.0, 80.0, 24.0)));
    }

    fn el(role: &str, label: &str, x: f64, y: f64, w: f64, h: f64) -> Element {
        Element { role: role.into(), label: label.into(), frame: (x, y, w, h) }
    }

    /// Chrome before its page tree is built: toolbar and tabs only, the page an empty web area (2026-12-21).
    fn chrome_frame() -> Vec<Element> {
        vec![el("AXButton", "Back", 10.0, 40.0, 30.0, 30.0), el("AXTextField", "Address and search bar", 100.0, 40.0, 900.0, 30.0), el("AXRadioButton", "New Tab", 20.0, 5.0, 200.0, 30.0)]
    }
    const PAGE: (f64, f64, f64, f64) = (0.0, 80.0, 1440.0, 800.0);

    /// A fake control's attributes, as `state_words` reads them.
    fn attrs<'a>(a: &'a [(&'a str, i64)]) -> impl Fn(&str) -> Option<i64> + 'a {
        move |n| a.iter().find(|(k, _)| *k == n).map(|(_, v)| *v)
    }

    #[test]
    fn each_state_has_its_fixed_words() {
        let s = |role, a: &[(&str, i64)]| state_words(role, attrs(a));
        assert_eq!(s("AXCheckBox", &[("AXValue", 1)]).as_deref(), Some("on"));
        assert_eq!(s("AXCheckBox", &[("AXValue", 0)]).as_deref(), Some("off"));
        assert_eq!(s("AXCheckBox", &[("AXValue", 2)]).as_deref(), Some("mixed"));
        assert_eq!(s("AXSwitch", &[("AXValue", 1)]).as_deref(), Some("on"));
        assert_eq!(s("AXRadioButton", &[("AXValue", 1)]).as_deref(), Some("selected"));
        assert_eq!(s("AXRadioButton", &[("AXValue", 0)]), None);
        assert_eq!(s("AXTab", &[("AXSelected", 1)]).as_deref(), Some("selected"));
        assert_eq!(s("AXRow", &[("AXSelected", 1), ("AXExpanded", 0)]).as_deref(), Some("selected, collapsed"));
        assert_eq!(s("AXDisclosureTriangle", &[("AXValue", 1)]).as_deref(), Some("expanded"));
        assert_eq!(s("AXButton", &[("AXExpanded", 1)]).as_deref(), Some("expanded"));
        assert_eq!(s("AXButton", &[("AXExpanded", 0)]), None, "a plain web button is not collapsed");
        assert_eq!(s("AXLink", &[("AXExpanded", 0), ("AXHasPopup", 1)]).as_deref(), Some("collapsed"));
        // A plain button, and an attribute its role does not use (a button's AXValue), say nothing.
        assert_eq!(s("AXButton", &[("AXValue", 1)]), None);
    }

    #[test]
    fn a_box_for_a_password_or_a_code_is_named_and_never_read_out() {
        let dots = "\u{2022}\u{2022}\u{2022}\u{2022}";
        for (name, held, secure, listed) in [
            ("Password", dots, true, "Password"),
            ("Password", "BoxLid7", false, "Password"),
            ("Verification code", "482913", false, "Verification code"),
            ("Step 2: Security code", "48", false, "Step 2: Security code"),
            ("Code", "482 913", false, "Code"),
            ("Backup codes", "abcd-efgh-ijkl", false, "Backup codes"),
            ("Bevestigingscode", "482913", false, "Bevestigingscode"),
            // The window speaks of a code.
            ("482913", "482913", false, "Password or code"),
            ("BoxLid7", "BoxLid7", false, "Password or code"),
            ("Digit 1 of 6", "4", false, "Digit 1 of 6"),
            ("Enter the 6 digits", "482913", false, "Enter the 6 digits"),
            ("Your key", dots, true, "Your key (password)"),
            (dots, dots, true, "Password"),
            ("empty", "", true, "Password"),
        ] {
            let got = secret_name(name, held, secure, || Some(true));
            assert_eq!(got.as_deref(), Some(listed));
            // It is asked about as a box for one, also when a step stands before its name.
            let e = Element { role: "AXTextField".into(), label: stated(listed, Some(FILLED), true), frame: Default::default() };
            assert!(asks_secret(std::slice::from_ref(&e)) && field_name(&e, None) == listed && field_name(&e, Some(held)) == listed, "{listed}");
        }
        let long = format!("\u{2026}{}", "the password is with Mira");
        for (name, held) in [("Name", "Mira"), ("empty", ""), ("the pin is 4829", "the pin is 4829"), (&*long, "Ask first: the password is with Mira"), ("Postal code", "1011AB"), ("Discount code", "BOX10"), ("Code", "let lid = 4;"), ("Secretary", "Mira")] {
            assert_eq!(secret_name(name, held, false, || Some(true)), None, "{name}");
        }
        // In a window that asks for none a number is a number. One too big to know: only a box with no name is not told.
        assert_eq!(secret_name("482913", "482913", false, || Some(false)), None);
        for said in [Some(true), Some(false), None] {
            assert_eq!(secret_name("Quantity", "3", false, || said).or(secret_name("Width", "2400", false, || said)), None);
        }
        assert!(secret_name("482913", "482913", false, || None).is_some());
    }

    #[test]
    fn a_code_is_taken_out_of_the_name_of_the_row_around_it() {
        let held = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(without("One 460 728", &held(&["460 728", "460 731"])), "One \u{2026}");
        let digits = held(&["7", "3", "9", "1"]);
        for (label, left) in [("Code 7 3 9 1", "Code \u{2026}"), ("Code 7 3 9 1 7 9 sent", "Code \u{2026} sent"), ("7391", "\u{2026}"), ("7 3 9", "7 3 9")] {
            assert_eq!(without(label, &digits), left);
        }
        assert_eq!(without("Box 7 of 9", &digits), "Box 7 of 9");
        assert_eq!(without("Week 14", &held(&["14"])), "Week 14", "too short to know");
        assert_eq!(without("The latest test, test 614", &held(&["test", "614"])), "The latest \u{2026}, \u{2026} \u{2026}");
    }

    #[test]
    fn a_state_goes_into_the_label_and_back_out() {
        assert_eq!(stated("Gift wrap", Some("on"), true), "Gift wrap: on");
        assert_eq!(stated("Pay", None, false), "Pay (disabled)");
        assert_eq!(stated("Gift wrap", Some("on"), false), "Gift wrap: on (disabled)");
        assert_eq!(stated("", Some("on"), true), "");
        assert_eq!(state_of("Gift wrap: on"), ("Gift wrap", "on".into()));
        assert_eq!(state_of("Pay (disabled)"), ("Pay", "disabled".into()));
        assert_eq!(state_of("Gift wrap: on (disabled)"), ("Gift wrap", "on, disabled".into()));
        assert_eq!(state_of("Compose"), ("Compose", String::new()));
        // A long tail after a colon is part of the name.
        let long = "Note: this offer ends when the last of the boxes is sold";
        assert_eq!(state_of(long), (long, String::new()));
        assert!(disabled("Pay (disabled)") && !disabled("Pay"));
    }

    #[test]
    fn an_empty_page_is_said_unreadable() {
        assert!(unreadable(&[(PAGE, false)], &chrome_frame()));
        // A page with children but none listed in it (built, nothing named) reads no better.
        assert!(unreadable(&[(PAGE, true)], &chrome_frame()));
    }

    #[test]
    fn a_read_page_or_a_plain_window_is_not() {
        let mut full = chrome_frame();
        full.push(el("AXLink", "Sign in", 600.0, 300.0, 80.0, 20.0));
        assert!(!unreadable(&[(PAGE, true)], &full));
        // A native app (no web area) and a tiny web widget say nothing.
        assert!(!unreadable(&[], &chrome_frame()));
        assert!(!unreadable(&[((500.0, 500.0, 40.0, 20.0), false)], &chrome_frame()));
    }

    #[test]
    fn each_app_is_asked_once_and_the_enhanced_ask_only_for_an_empty_page() {
        let mut asked = Asked::default();
        assert_eq!(asked.next(7, false), Some(ASK_MANUAL));
        assert_eq!(asked.next(7, false), None);
        assert_eq!(asked.next(7, true), Some(ASK_ENHANCED));
        assert_eq!(asked.next(7, true), None);
        assert_eq!(asked.next(8, true), Some(ASK_MANUAL));
    }

    #[test]
    fn target_names() {
        assert_eq!(target_words("Click the Polish button"), vec!["polish"]);
        assert_eq!(target_words("Compose"), vec!["compose"]);
        assert!(score("Polish", &target_words("Polish button")) > score("Polish and refine draft", &target_words("Polish")));
        assert!(score("Polish", &target_words("Click on Polish button")) > 0);
        assert_eq!(score("Describe your changes", &target_words("Polish button")), 0);
        // Found on the real screen: a sentence that mentions it.
        assert_eq!(score("If so, the new build will open Compose and click Polish without looping.", &target_words("Polish")), 0);
        assert!(score("Send (⌘Enter)", &target_words("Send button")) > 0);
    }

    /// The miss from the log: aimed at Polish, landed in the "Describe
    /// your changes" box beside it, reported "ok", and the model moved on.
    #[test]
    fn a_near_miss_moves_onto_the_named_button() {
        let polish = el("AXButton", "Polish", 455.0, 873.0, 60.0, 26.0);
        let field = el("AXTextField", "Describe your changes", 200.0, 873.0, 250.0, 26.0);
        let c = decide((448.0, 885.0), "Click on Polish button", Some(field.clone()), std::slice::from_ref(&polish));
        assert_eq!(c, Check::Moved { to: polish.clone(), from: Some(field) });
        let c = decide((480.0, 885.0), "Polish", Some(polish.clone()), std::slice::from_ref(&polish));
        assert_eq!(c, Check::Hit(polish));
    }

    /// From the 19:21 call: aimed at LinkedIn's search box ("I'm looking
    /// for…") for "Search", and the click was moved onto the hidden
    /// "Skip to search" link beside it.
    #[test]
    fn a_search_box_under_the_point_is_the_search() {
        let field = el("AXTextField", "I'm looking for…", 213.0, 128.0, 280.0, 34.0);
        let skip = el("AXButton", "Skip to search", 164.0, 127.0, 140.0, 32.0);
        let c = decide((373.0, 143.0), "Search", Some(field.clone()), &[skip.clone(), field.clone()]);
        assert_eq!(c, Check::Hit(field.clone()));
        assert_eq!(decide((373.0, 143.0), "search box", Some(field.clone()), std::slice::from_ref(&skip)), Check::Hit(field));
        // A skip link only shows on keyboard focus: never a place to move to.
        let blank = el("AXGroup", "", 0.0, 100.0, 1400.0, 80.0);
        assert_eq!(decide((373.0, 143.0), "Search", Some(blank), std::slice::from_ref(&skip)), Check::Unknown);
        // Unless that is what was asked for.
        assert!(matches!(decide((373.0, 143.0), "Skip to search", None, std::slice::from_ref(&skip)), Check::Moved { .. }));
    }

    /// From the 19:21 call: "Close" aimed 60 pt right of a Chrome tab's
    /// close button was moved onto it, twice, closing tabs. A small slip
    /// is still fixed; a big one isn't, for a click that closes or deletes.
    #[test]
    fn a_close_far_from_the_aim_is_not_taken() {
        let strip = el("AXGroup", "", 86.0, 32.0, 1384.0, 41.0);
        let close = el("AXButton", "Close", 1354.0, 39.0, 26.0, 26.0);
        assert_eq!(decide((1427.0, 72.0), "Close", Some(strip.clone()), std::slice::from_ref(&close)), Check::Unknown);
        assert_eq!(decide((1427.0, 72.0), "Delete", Some(strip.clone()), &[el("AXButton", "Delete", 1354.0, 39.0, 26.0, 26.0)]), Check::Unknown);
        let c = decide((1384.0, 56.0), "Close", Some(strip.clone()), std::slice::from_ref(&close));
        assert_eq!(c, Check::Moved { to: close, from: Some(strip) });
    }

    /// From the 19:22 aim check: hidden skip links were the landmarks, the
    /// model couldn't see them, and the next click went 250 pt off.
    #[test]
    fn hidden_links_are_not_landmarks() {
        let found = [
            el("AXLink", "Skip to main content", 211.0, 134.0, 140.0, 32.0),
            el("AXButton", "Keyboard shortcuts", 348.0, 134.0, 140.0, 32.0),
            el("AXLink", "Home", 600.0, 130.0, 40.0, 40.0),
            el("AXLink", "Jobs", 900.0, 130.0, 40.0, 40.0),
        ];
        let marks = pick_landmarks(&found, (447.0, 443.0), "Like", (1470.0, 956.0));
        let names: Vec<_> = marks.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(names, ["Home", "Jobs"]);
    }

    #[test]
    fn a_button_of_the_list_is_that_one_or_none() {
        let button = |label: &str, y: f64| el("AXButton", label, 100.0, y, 200.0, 30.0);
        for (asked, there) in [
            ("Show two alerts", "Show very late alert"),
            ("Approve 100", "Approve 900"),
            ("Archive order 100", "Archive order 900"),
            ("Send to Mira Bakker", "Send to Sam Bakker"),
            ("Turn off alarm 1", "Turn off alarm 2"),
            ("Step 3: Pay now", "Step 3: Pay later"),
            ("Archive order 10", "Archive order 100"),
            ("Archive order 100", "Archive order 10"),
            ("Mute", "Mute everyone"),
            ("+", "-"),
        ] {
            let (gone, other) = (button(asked, 100.0), button(there, 100.0));
            // At its place, and beside it.
            for (p, under) in [((200.0, 115.0), Some(other.clone())), ((200.0, 175.0), None)] {
                let check = decide(p, asked, under, std::slice::from_ref(&other));
                assert!(check == Check::Unknown || !is_asked(&gone, &check), "{asked}: {check:?}");
            }
            assert!(is_asked(&gone, &decide((200.0, 115.0), asked, Some(gone.clone()), &[])), "{asked}");
            // A little off: still that one.
            let near = decide((200.0, 155.0), asked, None, &[gone.clone(), button(there, 300.0)]);
            assert!(near == Check::Unknown || is_asked(&gone, &near), "{asked}: {near:?}");
        }
        // Its state changed, its name runs on, or the hit is a text of the same words.
        assert!(is_asked(&button("Gift wrap: off", 0.0), &Check::Hit(button("Gift wrap: on", 0.0))));
        assert!(is_asked(&button("Pay, 4:59 left", 0.0), &Check::Hit(button("Pay, 4:58 left", 0.0))));
        assert!(is_asked(&button("BOX-484", 0.0), &Check::Hit(button("BOX-484, opens a window", 0.0))));
        assert!(is_asked(&button("Archive BOX-484", 0.0), &Check::Hit(el("AXStaticText", "Archive BOX-484", 110.0, 5.0, 90.0, 20.0))));
        assert!(!is_asked(&button("Save", 0.0), &Check::Hit(button("Save as", 60.0))));
        // A text, a row or a picture of the list: another button is not pressed for it, the link around it is.
        for role in ["AXStaticText", "AXRow", "AXCell", "AXImage"] {
            let asked = el(role, "Archive order 100", 100.0, 100.0, 200.0, 30.0);
            let (other, around) = (button("Archive order 900", 100.0), el("AXLink", "Archive order 100, 3 boxes", 90.0, 90.0, 300.0, 50.0));
            for (p, under) in [((200.0, 115.0), Some(other.clone())), ((200.0, 175.0), None)] {
                let check = decide(p, &asked.label, under, std::slice::from_ref(&other));
                assert!(!is_asked(&asked, &check), "{role}: {check:?}");
            }
            assert!(is_asked(&asked, &Check::Hit(around)) && is_asked(&asked, &Check::Hit(asked.clone())), "{role}");
        }
        let row = el("AXRow", "Mira Bakker BOX-484 is ready 10:32", 100.0, 100.0, 400.0, 30.0);
        let cell = |text: &str, y: f64| Check::Hit(el("AXCell", text, 200.0, y, 200.0, 30.0));
        assert!(is_asked(&row, &cell("BOX-484 is ready 10:32", 100.0)));
        assert!(!is_asked(&row, &cell("BOX-485 is ready 10:32", 100.0)) && !is_asked(&row, &cell("BOX-484 is ready 10:32", 140.0)), "another row");
    }

    #[test]
    fn a_different_button_is_wrong() {
        let discard = el("AXButton", "Discard draft", 900.0, 880.0, 30.0, 30.0);
        let c = decide((910.0, 890.0), "Send", Some(discard.clone()), &[]);
        assert_eq!(c, Check::Wrong { under: discard });
    }

    #[test]
    fn no_information_is_not_a_verdict() {
        assert_eq!(decide((1.0, 1.0), "", None, &[]), Check::Unknown);
        assert_eq!(decide((1.0, 1.0), "Polish", None, &[]), Check::Unknown);
        let blank = el("AXGroup", "", 0.0, 0.0, 900.0, 900.0);
        assert_eq!(decide((1.0, 1.0), "Polish", Some(blank), &[]), Check::Unknown);
        // Found on the real screen: the page title named the target.
        let page = el("AXWebArea", "Polish fixture", 0.0, 119.0, 1470.0, 754.0);
        assert_eq!(decide((720.0, 450.0), "Polish", Some(page), &[]), Check::Unknown);
    }

    /// From the real model: asked to click Polish at (340, 494), it aimed
    /// at (722, 644), but named it right.
    #[test]
    fn a_far_miss_is_found_by_name() {
        let polish = el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0);
        let tab = el("AXRadioButton", "Polish fixture", 1268.0, 32.0, 126.0, 41.0);
        let c = decide((722.0, 644.0), "Polish", None, &[tab.clone(), polish.clone()]);
        assert_eq!(c, Check::Moved { to: polish, from: None });
        // A namesake near the aim beats a better name far away.
        let c = decide((1300.0, 50.0), "Polish", None, &[tab.clone(), el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0)]);
        assert_eq!(c, Check::Moved { to: tab, from: None });
    }

    #[test]
    fn only_the_main_display_counts() {
        let main = (1470.0, 956.0);
        assert!(on_display(&el("AXButton", "Polish", 314.0, 479.0, 53.0, 30.0), main));
        // A window on a second display to the right, and one above.
        assert!(!on_display(&el("AXButton", "Polish", 1800.0, 300.0, 53.0, 30.0), main));
        assert!(!on_display(&el("AXButton", "Polish", 300.0, -700.0, 53.0, 30.0), main));
        // Mostly on the main display, its edge past it: still reachable.
        assert!(on_display(&el("AXButton", "Polish", 1440.0, 300.0, 53.0, 30.0), main));
    }

    #[test]
    fn board_squares_are_found_by_their_name() {
        // bench/chess.html: 72 pt squares named "e2 white pawn", "e4".
        let sq = |name: &str, f: f64, r: f64| el("AXButton", name, 40.0 + 72.0 * f, 80.0 + 72.0 * (8.0 - r), 72.0, 72.0);
        let squares = vec![sq("e1 white king", 4.0, 1.0), sq("e2 white pawn", 4.0, 2.0), sq("e3", 4.0, 3.0), sq("e4", 4.0, 4.0), sq("d2 white pawn", 3.0, 2.0)];
        // Aim two squares off: the named square still wins over the one under the point.
        let under = Some(squares[3].clone());
        assert_eq!(decide((364.0, 404.0), "e2", under.clone(), &squares), Check::Moved { to: squares[1].clone(), from: under });
        assert_eq!(decide((364.0, 404.0), "e4", Some(squares[3].clone()), &squares), Check::Hit(squares[3].clone()));
        assert_eq!(decide((300.0, 300.0), "white pawn on e2", None, &squares), Check::Moved { to: squares[1].clone(), from: None });
    }

    #[test]
    fn a_common_word_far_away_is_another_element() {
        // LinkedIn: aim on the post's "…more"; other "more" buttons far below.
        let text = el("AXStaticText", "Staff Engineer, Payments, Core", 400.0, 560.0, 300.0, 20.0);
        let show = el("AXButton", "Show more", 1000.0, 745.0, 110.0, 28.0);
        let comments = el("AXButton", "See 4 more comments", 450.0, 805.0, 130.0, 24.0);
        let c = decide((561.0, 579.0), "more", Some(text.clone()), &[show.clone(), comments]);
        assert_eq!(c, Check::Unknown, "two far elements named like it: click where aimed, not 500 pt away");
        // One unique name far away is still found (the model's aim can be far off).
        assert_eq!(decide((561.0, 579.0), "Show more", Some(text.clone()), std::slice::from_ref(&show)), Check::Moved { to: show, from: Some(text) });
    }

    #[test]
    fn a_control_is_named_by_the_start_of_a_long_label() {
        let more = el("AXButton", "see more, visually reveals content which is already detected by screen readers", 690.0, 568.0, 40.0, 20.0);
        let text = el("AXStaticText", "Staff Engineer, Payments, Core", 400.0, 560.0, 285.0, 20.0);
        assert_eq!(decide((680.0, 579.0), "more", Some(text.clone()), std::slice::from_ref(&more)), Check::Moved { to: more, from: Some(text) });
        // Plain text with a long sentence still isn't a control.
        let para = el("AXStaticText", "see more, of the best rapid games played this week on the site", 0.0, 0.0, 400.0, 20.0);
        assert_eq!(label_score(&para.role, &para.label, &target_words("more")), 0);
    }

    /// Edge labels as chess.html draws them: files under the board, ranks
    /// to its left, each label spanning its 72 px square.
    fn chess_labels(black: bool) -> Vec<Element> {
        let mut v = Vec::new();
        for i in 0..8 {
            let file = if black { 7 - i } else { i };
            let rank = if black { i } else { 7 - i };
            let col = 40.0 + 72.0 * i as f64;
            let row = 80.0 + 72.0 * i as f64;
            v.push(el("AXStaticText", &"abcdefgh"[file..file + 1], col, 660.0, 72.0, 18.0));
            v.push(el("AXStaticText", &(rank + 1).to_string(), 16.0, row, 10.0, 72.0));
        }
        v
    }

    #[test]
    fn board_squares_come_from_the_edge_labels() {
        // In the probe, Gemini Live put 2 of 15 clicks on the right square of
        // a board seen from black's side, and named the right square in all of
        // them: the labels say where each square is, whichever way it faces.
        assert_eq!(square_in("c7"), Some((2, 6)));
        assert_eq!(square_in("Pawn at e7"), Some((4, 6)));
        assert_eq!(square_in("g8 knight"), Some((6, 7)));
        assert_eq!(square_in("Send"), None);
        assert_eq!(square_in("e10"), None);
        let white = chess_labels(false);
        assert_eq!(board_point(&white, (4, 1)), Some((364.0, 548.0)), "e2 from white's side");
        let black = chess_labels(true);
        assert_eq!(board_point(&black, (2, 6)), Some((436.0, 548.0)), "c7 from black's side");
        assert_eq!(board_point(&black, (0, 0)), Some((580.0, 116.0)), "a1 top right");
        // Labels drawn inside the squares, in a corner (as lichess does):
        // the point is still inside the right square.
        let inside: Vec<Element> = white
            .iter()
            .map(|e| {
                let mut e = e.clone();
                if e.label.chars().all(|c| c.is_ascii_digit()) {
                    e.frame = (600.0, e.frame.1 + 2.0, 12.0, 14.0);
                } else {
                    e.frame = (e.frame.0 + 58.0, 638.0, 10.0, 14.0);
                }
                e
            })
            .collect();
        let (x, y) = board_point(&inside, (4, 1)).unwrap();
        assert!((328.0..400.0).contains(&x) && (512.0..584.0).contains(&y), "inside e2: {x},{y}");
        // Not a board: a few stray letters, or labels out of line.
        let few: Vec<Element> = white.iter().filter(|e| !matches!(e.label.as_str(), "h" | "8")).cloned().collect();
        assert_eq!(board_point(&few, (4, 1)), None);
        let mut crooked = white.clone();
        crooked.iter_mut().find(|e| e.label == "d").unwrap().frame.0 += 50.0;
        assert_eq!(board_point(&crooked, (4, 1)), None);
        // Extra single letters elsewhere on the page don't confuse it.
        let mut noisy = black.clone();
        noisy.push(el("AXStaticText", "c", 900.0, 300.0, 8.0, 14.0));
        noisy.push(el("AXStaticText", "6", 700.0, 40.0, 8.0, 14.0));
        assert_eq!(board_point(&noisy, (2, 5)), Some((436.0, 476.0)), "c6 from black's side");
    }

    #[test]
    fn landmarks_are_short_unique_and_spread() {
        let display = (1470.0, 956.0);
        let found = vec![
            el("AXStaticText", "Chess benchmark", 40.0, 18.0, 230.0, 32.0),
            el("AXStaticText", "Moves", 660.0, 170.0, 60.0, 20.0),
            el("AXStaticText", "Your move (white)", 660.0, 80.0, 190.0, 26.0),
            el("AXStaticText", "clicks: 0  moves: 0  wasted clicks: 0 and a lot more words here", 660.0, 120.0, 400.0, 16.0),
            el("AXButton", "Play", 300.0, 20.0, 50.0, 20.0),
            el("AXButton", "Play", 300.0, 700.0, 50.0, 20.0),
            el("AXButton", "e4", 328.0, 296.0, 72.0, 72.0),
            el("AXStaticText", "Far away", 3000.0, 20.0, 50.0, 20.0),
        ];
        let l = pick_landmarks(&found, (680.0, 100.0), "e4", display);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].label, "Your move (white)", "nearest first");
        assert!(l[1].label == "Chess benchmark", "far enough from the first to pin both axes: {:?}", l[1]);
        // Not the target, not duplicated names, not long text, not off screen.
        let l = pick_landmarks(&found, (330.0, 300.0), "e4", display);
        assert!(l.iter().all(|e| e.label != "e4" && e.label != "Play" && !e.label.starts_with("clicks") && e.label != "Far away"));
        assert!(pick_landmarks(&[], (0.0, 0.0), "x", display).is_empty());
    }

    #[test]
    fn a_control_with_text_editing_is_a_text_box() {
        // Chrome's number field (an incrementor), a date or time field: by their text editing.
        for role in ["AXIncrementor", "AXDateField", "AXTimeField"] {
            assert!(as_text_box(role, || true), "{role}");
            assert!(!as_text_box(role, || false), "{role}: a native stepper takes no text");
        }
        // Other roles are what their role says, and are not asked: a group, a button.
        for role in ["AXGroup", "AXButton"] {
            assert!(!as_text_box(role, || panic!("not asked")), "{role}");
        }
    }

    #[test]
    fn off_screen_copies_are_ignored() {
        let hidden = el("AXButton", "Polish", -9999.0, -9999.0, 53.0, 30.0);
        assert_eq!(decide((300.0, 300.0), "Polish", None, &[hidden]), Check::Unknown);
    }

    #[test]
    fn typing_is_checked_against_the_focused_field() {
        let field = el("AXTextField", "Describe your changes", 40.0, 478.0, 268.0, 32.0);
        let page = el("AXWebArea", "Polish fixture", 0.0, 119.0, 1470.0, 754.0);
        assert_eq!(typed(Some((field.clone(), Some("make it friendlier".into()), false)), "make it friendlier"), Typed::Landed(field.clone()));
        // Typed into the middle of existing text, with a line break.
        assert_eq!(typed(Some((field.clone(), Some("Hi Dana,\nsee you  soon".into()), false)), "see you soon"), Typed::Landed(field.clone()));
        // The field kept its old text: the keys went elsewhere.
        assert_eq!(typed(Some((field.clone(), Some("".into()), false)), "make it friendlier"), Typed::Missing(field.clone()));
        // Nothing that takes text had focus.
        assert_eq!(typed(Some((page.clone(), None, false)), "hello"), Typed::NoField(Some(page)));
        // Passwords can't be read back.
        assert_eq!(typed(Some((field.clone(), Some("••••".into()), true)), "secret"), Typed::Unknown);
        assert_eq!(typed(None, "hello"), Typed::Unknown);
    }

    #[test]
    fn the_closest_of_two_is_chosen() {
        let a = el("AXButton", "Reply", 100.0, 100.0, 40.0, 20.0);
        let b = el("AXButton", "Reply", 200.0, 100.0, 40.0, 20.0);
        let c = decide((205.0, 140.0), "Reply", None, &[a, b.clone()]);
        assert_eq!(c, Check::Moved { to: b, from: None });
    }
}
