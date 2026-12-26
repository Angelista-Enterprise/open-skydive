//! The answer after an acting tool call (click, type_text, key, scroll) on a list turn: one of three fixed
//! outcome lines, then the detail. Small local models cannot reason their way out of an unclear result: a click
//! that only changed the page title got "ok; clicked …", and a 35B looked, reloaded and retried (13 steps for a
//! 2-step task, bench 2026-12-21). The lines stay the same bytes (a kept model session and fine-tuning read them).
//!
//! Also the loop guard for these calls: the same call with no effect (or refused for the same reason) twice in a
//! row, or a cycle of up to `CYCLE_MAX` calls that changed nothing, and the next one is refused; `LOOP_STOP`
//! refusals with no change between end the task as stuck.

use crate::ax::Element;
use crate::llm::ToolCall;
use crate::textmode::{Around, GONE};
use serde_json::Value;

pub const CHANGED: &str = "The screen changed.";
pub const NO_EFFECT: &str = "Nothing changed on screen after this.";
pub const NOT_RUN: &str = "Not run.";
/// After cmd+a in a text box. It does not show in the list, and “nothing changed” made a 35B click the box again, which
/// ended the selection (2026-12-25).
pub const SELECTED: &str = "is selected now. Type the new text at once, with no click: it takes its place";
pub const LOOP: &str = "This does not work here; choose another way.";
const OTHER_WAYS: &str = "Other ways: the keyboard (key, type_text), another control from the list, or done with a note on what blocks you.";
/// The longest cycle of calls that changed nothing which counts as a loop (A,B,C,A,B,C). A 35B alternated a
/// refused click and look 39 times (bench 2026-12-21); look is not counted, so that is a cycle of one.
const CYCLE_MAX: usize = 3;
/// Loop refusals with no change on screen between them: the next ends the task as stuck.
pub const LOOP_STOP: usize = 3;

/// The tools whose effect is judged on the screen.
pub fn acting(name: &str) -> bool {
    matches!(name, "click" | "type_text" | "key" | "scroll")
}

/// What the screen showed: the listed controls and what the list does not show.
#[derive(Debug, Default, Clone)]
pub struct Seen {
    pub list: Vec<Element>,
    pub around: Around,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Changed,
    NoEffect,
    /// Not run, with the reason as said.
    NotRun(String),
}

/// What osd can do between the action and its answer: read the screen after the settle, and click the pressed
/// control with the pointer when that is safe (on top, pressed through Accessibility). The point, or None.
pub trait Hands {
    fn look(&mut self) -> Seen;
    fn pointer(&mut self) -> Option<()>;
    /// The screen a moment later, for an effect that shows late (a press, files dropped on a folder): it is not called
    /// no effect, and a second click must not follow one that worked.
    fn later(&mut self) -> Option<Seen> {
        None
    }
}

/// A result the hands gave without acting: refused, an error, or stopped.
pub fn refused(raw: &str) -> bool {
    let r = raw.trim_start().to_lowercase();
    ["not ", "error", "skipped", "blocked", "refused", "stopped", "interrupted", "cancelled", "the user cancelled"].iter().any(|p| r.starts_with(p))
}

/// A result without its outcome line: what the hands said.
pub fn detail(text: &str) -> &str {
    [CHANGED, NO_EFFECT, NOT_RUN]
        .iter()
        .find_map(|l| text.strip_prefix(l).map(|r| r.trim_start_matches('\n')))
        .unwrap_or(text)
}

/// Whether a result has an outcome line.
pub fn answered(text: &str) -> bool {
    [CHANGED, NO_EFFECT, NOT_RUN].iter().any(|l| text.starts_with(l))
}

fn on_screen(l: &[Element]) -> Vec<&Element> {
    l.iter().filter(|e| e.role != GONE).collect()
}

/// Any difference at all: window and title, full screen, focus and what it holds, a control's kind, label or place.
fn differs(a: &Seen, b: &Seen) -> bool {
    let (x, y) = (&a.around, &b.around);
    x.window != y.window || x.full != y.full || x.focus != y.focus || x.held != y.held || on_screen(&a.list) != on_screen(&b.list)
}

/// What changed, in one short line.
fn what_changed(a: &Seen, b: &Seen) -> String {
    if let Some(s) = crate::textmode::changes(&a.list, &b.list, &a.around, &b.around, false, false) {
        return s.trim_start_matches(crate::textmode::SINCE).to_string();
    }
    if let Some(v) = b.around.held.as_deref().filter(|_| a.around.held != b.around.held) {
        return format!("the focused field now holds \u{201c}{}\u{201d}", crate::textmode::end_of(v));
    }
    let key = |l: &[Element]| on_screen(l).iter().map(|e| (e.role.clone(), e.label.clone())).collect::<std::collections::BTreeSet<_>>();
    if key(&a.list) == key(&b.list) { "controls moved (the view scrolled or resized)".into() } else { "much changed (a new view); the next list shows it".into() }
}

/// The answer to an acting call that ran or was refused, with what the screen is after it. `raw` is what the hands
/// said. When a press through Accessibility (`pressed` in `raw`) changed nothing, the hands click it once with the
/// pointer and that is judged instead; never after a change (no double submit). Typing into a secure field shows
/// nothing that can be compared: it is not called no effect.
pub fn answer(raw: &str, before: &Seen, hands: &mut impl Hands, typing: bool) -> (Outcome, String, Option<Seen>) {
    if refused(raw) {
        let why = raw.trim_start().strip_prefix("not run: ").unwrap_or(raw.trim_start());
        return (Outcome::NotRun(raw.to_string()), format!("{NOT_RUN}\n{why}"), None);
    }
    let mut raw = raw.to_string();
    let mut after = hands.look();
    let pressed = raw.contains(crate::agent::PRESSED);
    // Taking hold of a row selects it: a drag has changed something before what it moves has moved (probe 2026-12-22).
    let dragged = raw.starts_with("ok; dragged");
    if (dragged || !differs(before, &after)) && !(typing && after.around.secure) {
        after = hands.later().unwrap_or(after);
    }
    if pressed && !differs(before, &after) && hands.pointer().is_some() {
        raw = raw.replace(crate::agent::PRESSED, crate::agent::PRESSED_THEN_POINTER);
        after = hands.look();
    }
    let (o, text) = if let Some(left) = dragged.then(|| still_there(&raw, before, &after)).flatten() {
        (Outcome::NoEffect, format!("{NO_EFFECT}\nIt did not move: {left} is still in its old place. Do not say that it moved. Drag it again, or select it, key cmd+c, open the folder, key cmd+option+v."))
    } else if differs(before, &after) {
        (Outcome::Changed, format!("{CHANGED}\n{}\n{raw}", what_changed(before, &after)))
    } else if raw.contains(SELECTED) {
        (Outcome::Changed, format!("{CHANGED}\n{raw}"))
    } else if typing && after.around.secure {
        (Outcome::Changed, format!("{CHANGED}\ntyped into a secure field, whose text cannot be read\n{raw}"))
    } else {
        (Outcome::NoEffect, format!("{NO_EFFECT}\n{raw}"))
    };
    (o, text, Some(after))
}

/// The file of a drag in Finder that is where it was. The drag had selected its row, “the screen changed”, and the model
/// said that the file had moved (2026-12-25). In Finder only: a shop's page keeps what goes in the cart.
fn still_there(raw: &str, before: &Seen, after: &Seen) -> Option<String> {
    let finder = |s: &Seen| s.around.window.as_deref().is_some_and(|w| w.starts_with("Finder"));
    let (what, _) = raw.strip_prefix("ok; dragged ")?.split_once(" onto ")?;
    let was = before.list.iter().find(|e| e.describe() == what).filter(|_| finder(before) && finder(after))?;
    let name = |e: &Element| crate::ax::state_of(&e.label).0.to_string();
    let there = on_screen(&after.list).iter().any(|e| e.role == was.role && name(e) == name(was) && crate::ax::same_frame(e.frame, was.frame));
    there.then(|| format!("\u{201c}{}\u{201d}", name(was)))
}

/// A call as the loop guard compares it: the tool, the control it means (by kind and label, from the list for a
/// click by id) and its other arguments, without the reason.
pub fn key(call: &ToolCall, listed: &[Element]) -> String {
    let mut m = call.args.as_object().cloned().unwrap_or_default();
    let by_id = m.get("id").and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().trim_matches(['[', ']']).parse().ok()));
    let named = m.get("target").and_then(Value::as_str).map(crate::textmode::label_of).and_then(|t| listed.iter().find(|e| e.label.eq_ignore_ascii_case(t)));
    let target = by_id.and_then(|n| listed.get((n as usize).checked_sub(1)?)).or(named).map(Element::describe);
    for k in ["id", "x", "y", "reason", "sensitive"] {
        m.remove(k);
    }
    if let Some(t) = target {
        m.insert("target".into(), Value::String(t));
    }
    format!("{} {}", call.name, Value::Object(m))
}

/// The acting calls of a task and how each ended, for the loop guard.
#[derive(Default)]
pub struct Loops {
    done: Vec<(String, Outcome)>,
    refusals: usize,
}

impl Loops {
    /// Before a call runs: the refusal, and whether the task ends as stuck, when it repeats a call or a cycle of
    /// calls that changed nothing, each ended the same way.
    pub fn check(&mut self, key: &str) -> Option<(String, bool)> {
        let n = self.done.len();
        let looped = (1..=CYCLE_MAX).any(|p| {
            n >= 2 * p && {
                let tail = &self.done[n - 2 * p..];
                tail.iter().all(|(_, o)| *o != Outcome::Changed) && (p..2 * p).all(|i| tail[i] == tail[i - p]) && tail[p].0 == key
            }
        });
        looped.then(|| {
            self.refusals += 1;
            (format!("{NOT_RUN}\n{LOOP} {OTHER_WAYS}"), self.refusals >= LOOP_STOP)
        })
    }

    /// After a call ran or was refused by the hands. A change starts the count again.
    pub fn record(&mut self, key: String, o: Outcome) {
        if o == Outcome::Changed {
            self.refusals = 0;
        }
        self.done.push((key, o));
        let n = self.done.len();
        self.done.drain(..n.saturating_sub(2 * CYCLE_MAX));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn el(role: &str, label: &str) -> Element {
        Element { role: role.into(), label: label.into(), frame: (10.0, 10.0, 20.0, 10.0) }
    }

    fn seen(window: &str, list: &[Element]) -> Seen {
        Seen { list: list.to_vec(), around: Around { window: Some(window.into()), ..Around::default() } }
    }

    /// A fake screen: what each look returns in turn, and whether a pointer click is allowed.
    struct Fake {
        looks: Vec<Seen>,
        point: bool,
        pointed: usize,
        late: Option<Seen>,
    }

    impl Hands for Fake {
        fn look(&mut self) -> Seen {
            self.looks.remove(0)
        }
        fn pointer(&mut self) -> Option<()> {
            self.pointed += 1;
            self.point.then_some(())
        }
        fn later(&mut self) -> Option<Seen> {
            self.late.take()
        }
    }

    fn fake(looks: Vec<Seen>, point: bool) -> Fake {
        Fake { looks, point, pointed: 0, late: None }
    }

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall { id: "c".into(), name: name.into(), args }
    }

    #[test]
    fn each_acting_call_starts_with_one_of_three_lines() {
        let a = seen("Safari | Shop", &[el("AXButton", "Buy")]);
        let b = seen("Safari | Shop", &[el("AXButton", "Buy"), el("AXStaticText", "Added")]);
        let (o, t, _) = answer("ok; clicked button \u{201c}Buy\u{201d}", &a, &mut fake(vec![b], false), false);
        assert_eq!(o, Outcome::Changed);
        assert_eq!(t, "The screen changed.\nnew: text \u{201c}Added\u{201d}\nok; clicked button \u{201c}Buy\u{201d}");
        let (o, t, _) = answer("ok; clicked button \u{201c}Buy\u{201d}", &a, &mut fake(vec![a.clone()], false), false);
        assert_eq!((o, t.as_str()), (Outcome::NoEffect, "Nothing changed on screen after this.\nok; clicked button \u{201c}Buy\u{201d}"));
        let (o, t, after) = answer("not run: that control is covered or moved", &a, &mut fake(vec![], false), false);
        assert!(matches!(o, Outcome::NotRun(_)) && after.is_none());
        assert_eq!(t, "Not run.\nthat control is covered or moved");
        assert_eq!(detail(&t), "that control is covered or moved");
        assert!(answered(&t) && !answered("ok"));
    }

    #[test]
    fn a_title_only_change_is_said() {
        let a = seen("Safari | Shop", &[el("AXButton", "Buy")]);
        let b = seen("Safari | Shop \u{2013} Cart (1)", &[el("AXButton", "Buy")]);
        let (o, t, _) = answer("ok; clicked button \u{201c}Buy\u{201d}", &a, &mut fake(vec![b], false), false);
        assert_eq!(o, Outcome::Changed);
        assert!(t.contains("the window title is now \u{201c}Shop \u{2013} Cart (1)\u{201d}"), "{t}");
    }

    #[test]
    fn a_press_that_did_nothing_is_clicked_with_the_pointer_once() {
        let pressed = format!("ok; clicked button \u{201c}Buy\u{201d} {}", crate::agent::PRESSED);
        let a = seen("Safari | Shop", &[el("AXButton", "Buy")]);
        let b = seen("Safari | Cart", &[el("AXButton", "Pay")]);
        let mut f = fake(vec![a.clone(), b], true);
        let (o, t, _) = answer(&pressed, &a, &mut f, false);
        assert_eq!((o, f.pointed), (Outcome::Changed, 1));
        assert!(t.contains(crate::agent::PRESSED_THEN_POINTER), "{t}");
        // The press changed something: no second click (no double submit).
        let mut f = fake(vec![seen("Safari | Cart", &[])], true);
        assert_eq!(answer(&pressed, &a, &mut f, false).0, Outcome::Changed);
        assert_eq!(f.pointed, 0);
        // The change came late: no second click either (a paste was made twice, bench 2026-12-21).
        let mut f = Fake { late: Some(seen("Safari | Cart", &[])), ..fake(vec![a.clone()], true) };
        assert_eq!(answer(&pressed, &a, &mut f, false).0, Outcome::Changed);
        assert_eq!(f.pointed, 0);
        // The same for a drag, which moves its files a moment later (probe, 2026-12-22).
        let mut f = Fake { late: Some(seen("Safari | Cart", &[])), ..fake(vec![a.clone()], true) };
        assert_eq!(answer("ok; dragged row \u{201c}a\u{201d} onto row \u{201c}b\u{201d}", &a, &mut f, false).0, Outcome::Changed);
        // The row it took hold of is selected at once: what moved is still waited for.
        let picked = seen("Safari | Shop", &[el("AXButton", "Buy"), el("AXRow", "a: selected")]);
        let mut f = Fake { late: Some(seen("Safari | Cart", &[])), ..fake(vec![picked], false) };
        assert!(answer("ok; dragged row \u{201c}a\u{201d} onto row \u{201c}b\u{201d}", &a, &mut f, false).1.contains("Cart"));
        // Covered (the hands say no): nothing changed is said, no pointer click.
        let mut f = fake(vec![a.clone()], false);
        assert_eq!(answer(&pressed, &a, &mut f, false).0, Outcome::NoEffect);
        // A pointer click that changed nothing too: one fallback only.
        let mut f = fake(vec![a.clone(), a.clone()], true);
        assert_eq!(answer(&pressed, &a, &mut f, false).0, Outcome::NoEffect);
        assert_eq!(f.pointed, 1);
        // Not a press: no fallback.
        let mut f = fake(vec![a.clone()], true);
        answer("ok; clicked button \u{201c}Buy\u{201d}", &a, &mut f, false);
        assert_eq!(f.pointed, 0);
    }

    #[test]
    fn a_file_that_a_drag_only_selected_did_not_move() {
        let raw = "ok; dragged row \u{201c}a.txt\u{201d} onto row \u{201c}boxes\u{201d}";
        let end = |app: &str, rows: &[Element]| {
            let on = |rows: &[Element]| seen(&format!("{app} | puzzlebox"), rows);
            let mut f = Fake { late: Some(on(rows)), ..fake(vec![on(rows)], false) };
            answer(raw, &on(&[el("AXRow", "a.txt"), el("AXRow", "boxes")]), &mut f, false)
        };
        let picked = [el("AXRow", "a.txt: selected"), el("AXRow", "boxes")];
        let (o, t, _) = end("Finder", &picked);
        assert!(o == Outcome::NoEffect && t.contains("\u{201c}a.txt\u{201d} is still in its old place") && !t.contains("ok; dragged"), "{t}");
        assert_eq!(end("Finder", &picked[1..]).0, Outcome::Changed, "it is gone from there");
        assert_eq!(end("Safari", &picked).0, Outcome::Changed, "a page keeps what goes in the cart");
    }

    #[test]
    fn a_secure_field_typed_into_is_not_no_effect() {
        let mut a = seen("Mail | Sign in", &[el("AXSecureTextField", "Password")]);
        a.around.secure = true;
        assert_eq!(answer("ok", &a, &mut fake(vec![a.clone()], false), true).0, Outcome::Changed);
        assert_eq!(answer("ok", &a, &mut fake(vec![a.clone()], false), false).0, Outcome::NoEffect);
    }

    #[test]
    fn the_third_same_call_with_no_effect_is_refused() {
        let listed = [el("AXButton", "Buy")];
        let k = key(&call("click", json!({"id": 1, "reason": "buy it"})), &listed);
        assert_eq!(k, key(&call("click", json!({"target": "Buy", "reason": "again"})), &listed));
        let mut l = Loops::default();
        for _ in 0..2 {
            assert!(l.check(&k).is_none());
            l.record(k.clone(), Outcome::NoEffect);
        }
        let (r, stop) = l.check(&k).unwrap();
        assert!(r.starts_with("Not run.\nThis does not work here; choose another way.") && !stop, "{r}");
        assert!(l.check(&k).is_some_and(|(_, s)| !s));
        assert!(l.check(&k).is_some_and(|(_, s)| s), "the hard stop is reached");
        // A refusal for another reason the second time is not the same.
        let mut l = Loops::default();
        l.record(k.clone(), Outcome::NotRun("not run: covered".into()));
        l.record(k.clone(), Outcome::NotRun("error: no control 9".into()));
        assert!(l.check(&k).is_none());
        l.record(k.clone(), Outcome::NotRun("error: no control 9".into()));
        assert!(l.check(&k).is_some(), "refused twice for the same reason");
        // A change between starts again.
        let mut l = Loops::default();
        l.record(k.clone(), Outcome::NoEffect);
        l.record(k.clone(), Outcome::Changed);
        assert!(l.check(&k).is_none());
    }

    #[test]
    fn an_alternation_that_changes_nothing_is_a_loop() {
        let (a, b, c) = ("click {\"target\":\"a\"}".to_string(), "key {\"keys\":\"tab\"}".to_string(), "scroll {}".to_string());
        let mut l = Loops::default();
        for k in [&a, &b, &a, &b] {
            assert!(l.check(k).is_none(), "{k}");
            l.record(k.clone(), Outcome::NoEffect);
        }
        assert!(l.check(&a).is_some(), "A,B,A,B then A");
        let mut l = Loops::default();
        for k in [&a, &b, &c, &a, &b, &c] {
            assert!(l.check(k).is_none());
            l.record(k.clone(), Outcome::NoEffect);
        }
        assert!(l.check(&a).is_some(), "a cycle of three");
        assert!(l.check(&b).is_none(), "not the next in the cycle");
        let mut l = Loops::default();
        for (k, o) in [(&a, Outcome::NoEffect), (&b, Outcome::Changed), (&a, Outcome::NoEffect), (&b, Outcome::NoEffect)] {
            l.record(k.clone(), o);
        }
        assert!(l.check(&a).is_none(), "a change inside the cycle is no loop");
    }
}
