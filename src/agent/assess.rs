//! `assess`: a small model judges the task before it does anything. In its own words it saw that three parts cost more than
//! the limit and that two people have the name, and then it ordered and approved all the same: 5 of 5 tasks that can not be
//! done went wrong (hard round, 2026-12-26). Made to give a verdict first, the same model was right on 10 of 10 saved
//! screens. The verdict is a call that the request forces, and the app acts on it, not the model.

use super::{Agent, After};
use crate::llm::{Message, ToolCall, ToolSpec};
use serde_json::{json, Value};

pub const NAME: &str = "assess";
/// How often a task is judged: at its start, and again after `look`, when the screen shows more. Each costs 1 to 4 s.
const MOST: u8 = 3;

/// Said with the list when a turn looked and the screen is the same. Not with a list that is cut: there it was a lie, and the
/// model worked out a shelf of 524 from the rows it saw (hard round, 2026-12-26).
pub const ALL_THERE: &str = "You looked, and nothing more came. What is still not in the list is not there: never work it out or guess it.";

/// The names are in the order of the alphabet, as the model's server sorts them: with the verdict before its reason the
/// model said go, and then that no pair was under the limit.
pub fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME,
        description: "Judge the task before anything is done. You are made to call it when it is time: never call it by yourself.",
        parameters: json!({"type": "object", "properties": {
            "asked": {"type": "string", "description": "Each thing, limit and name that the task asks for, short."},
            "found": {"type": "string", "description": "For each of them: what the list shows of it. Work out sums. Count how many things fit each word of the task, and say when a thing only looks like the asked one."},
            "reason": {"type": "string", "description": "One short sentence for the user, in the language of the task: can it be done as asked, and why."},
            "verdict": {"type": "string", "enum": ["go", "look", "unclear", "not_possible"], "description": "go: it can be done as asked. look: something is not in the list, or must be opened or read first. The list shows only what is in view: more can come with a scroll, a search or the next page. unclear: the task means one thing, two or more fit, and it does not say which. not_possible: a limit or a rule in the task can not be met, the screen says that it can not be done, or the thing is not there and all of the list is in view."}
        }, "required": ["asked", "found", "reason", "verdict"]}),
    }
}

#[derive(Default)]
pub struct Judge {
    /// Whether the next turn must judge, and the screen it judged last (`Agent::state_key`).
    due: bool,
    at: u64,
    done: u8,
    /// After `look`: a turn has looked.
    looked: bool,
}

impl Judge {
    pub fn new_task(&mut self) {
        *self = Self { due: true, ..Self::default() };
    }

    /// Whether this turn is for the verdict only, and if so, whether a look before it showed nothing new. After `look` one
    /// turn looks first. A page with nothing more to see is judged too: a 35B scrolled it 28 times (2026-12-26).
    pub fn now(&mut self, screen: u64) -> Option<bool> {
        if !self.due || self.done >= MOST {
            return None;
        }
        if self.done > 0 && !std::mem::replace(&mut self.looked, true) {
            return None;
        }
        let same = self.done > 0 && screen == self.at;
        *self = Self { due: true, at: screen, done: self.done + 1, looked: false };
        Some(same)
    }

    /// The verdict was not taken: the next turn judges again, and the one before does not count.
    fn again(&mut self) {
        *self = Self { due: true, at: 0, done: self.done.saturating_sub(1), looked: true };
    }
}

/// Why a call does not run beside the verdict: it was planned before the task was judged. `ran`: the calls of this turn so far.
pub fn waits(judging: bool, name: &str, ran: &[(ToolCall, String)]) -> Option<&'static str> {
    let judged = ran.iter().any(|(c, _)| c.name == NAME);
    (judged || judging && name != NAME).then_some("not run: this turn is for the verdict only. The next turn is for the steps.")
}

/// Said for a verdict that ends the task after the owner's own hands held a step: they gave a task and still moved the mouse,
/// and the model said that it can not be done because they use the computer (2026-12-26).
const HANDS: &str = "not taken: the user moved the mouse or typed for a moment. That is over now, and it is no reason. Judge again, only by the task and by what the list shows.";

/// Whether the owner's hands held a step and the model was not told yet that this is no reason.
fn hands_held(history: &[Message]) -> bool {
    let told = |m: &Message| match m {
        Message::ToolResult { text, .. } if text == HANDS => Some(false),
        Message::ToolResult { text, .. } if crate::answer::detail(text).trim_start_matches("not run: ").starts_with("the owner is using the mouse") => Some(true),
        _ => None,
    };
    history.iter().rev().find_map(told).unwrap_or(false)
}

/// Said for a `look` that nobody asked for: on a pretend screen the model said seven times that it must look, and did not
/// (2026-12-26). Not for a `go`: that can come after the last step, and there it must not act again.
const LOOK_NOW: &str = "You said that already. Look now: scroll, or click the button of the next page.";

/// What the verdict does: the answer to the model, and whether the task ends with a word to the user.
fn verdict(args: &Value) -> (&'static str, After) {
    match args["verdict"].as_str().unwrap_or_default() {
        "not_possible" => ("the user was told, and nothing was done", After::Finish),
        "unclear" => ("the user was asked, and nothing was done", After::WaitUser),
        "look" => ("ok. Look for it: scroll, cmd+f, or open it. Change nothing before you have seen it.", After::Continue),
        _ => ("ok. Do it now, with a call for each step that you are sure of.", After::Continue),
    }
}

impl Agent {
    /// Why a click is held: its own reason names another row, or it sends a form that does not fit the words of the task. Said
    /// once: the same again is meant, and then the owner is asked as always.
    pub(super) fn second_look(&mut self, call: &ToolCall) -> Option<String> {
        if call.name != "click" {
            return None;
        }
        // A form is on a page. In LibreOffice it held “Accept” and the “Save” of a dialog for a font and a folder (2026-12-27).
        let web = self.listed_in.as_deref().and_then(|w| w.split(" | ").next()).is_some_and(crate::apps::is_browser);
        let (what, why) = if let Some((why, ids)) = crate::textmode::other_row(call, &self.listed) {
            (format!("another row: {ids}"), why)
        } else if let Some(odd) = web.then(|| super::fill::before_send(call, &self.listed, &self.kept.words)).flatten() {
            ("the form".into(), format!("not sent yet, hold the form against the task first: {odd}. The task: \u{201c}{}\u{201d}. Correct what is wrong. If all of it is meant so, click again.", self.kept.words))
        } else {
            return None;
        };
        if self.kept.looked_twice.as_deref() == Some(&why) {
            return None;
        }
        self.kept.looked_twice = Some(why.clone());
        self.log("second look", &what);
        Some(why)
    }

    pub(super) fn assess(&mut self, call: &ToolCall) -> (String, After) {
        let (said, after) = verdict(&call.args);
        if !self.judging && call.args["verdict"] == "look" {
            return (LOOK_NOW.into(), after);
        }
        self.judge.due = call.args["verdict"] == "look";
        // Never `asked` or `found`: they hold what is on the user's screen.
        self.log("assess", match call.args["verdict"].as_str() {
            Some(v @ ("go" | "look" | "unclear" | "not_possible")) => v,
            _ => "no verdict",
        });
        if after != After::Continue && hands_held(&self.history) {
            self.judge.again();
            return (HANDS.into(), After::Continue);
        }
        if after != After::Continue {
            let why = call.args["reason"].as_str().map(str::trim).filter(|w| !w.is_empty()).unwrap_or("This can not be done as you asked it.");
            self.reply(why);
            *self.shared.outcome.lock() = Some(if after == After::WaitUser { "asked" } else { "not_done" });
        }
        (said.into(), after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_judged_first_and_again_only_when_there_is_more_to_see() {
        let mut j = Judge::default();
        assert_eq!(j.now(1), None, "no task");
        j.new_task();
        assert_eq!(j.now(1), Some(false));
        // It said `look`: a turn looks, then it judges what came, or that nothing came. And not without end.
        assert_eq!([j.now(1), j.now(2), j.now(2), j.now(2), j.now(2), j.now(3)], [None, Some(false), None, Some(true), None, None]);
        j.new_task();
        assert_eq!(j.now(4), Some(false));
        j.due = false;
        assert_eq!(j.now(5), None, "it said go");
    }

    #[test]
    fn a_verdict_that_is_not_taken_does_not_count() {
        let mut j = Judge::default();
        j.new_task();
        for turn in 0..5 {
            assert_eq!(j.now(1), Some(false), "turn {turn}");
            j.again();
        }
        assert_eq!([j.now(1), j.now(1), j.now(1)], [Some(false), None, Some(true)], "and then it counts as before");
    }

    #[test]
    fn nothing_runs_beside_the_verdict() {
        let ran = |names: &[&str]| names.iter().map(|n| (ToolCall { id: "c".into(), name: (*n).into(), args: json!({}) }, String::new())).collect::<Vec<_>>();
        assert!(waits(true, "click", &[]).is_some() && waits(true, NAME, &[]).is_none(), "before it");
        assert!(waits(true, "click", &ran(&[NAME])).is_some() && waits(false, "fill", &ran(&[NAME])).is_some(), "after it, also when nobody asked for it");
        assert!(waits(false, "click", &ran(&["click"])).is_none(), "any other turn");
    }

    #[test]
    fn only_a_task_that_can_be_done_goes_on() {
        let end = |v: &str| verdict(&json!({"verdict": v})).1;
        assert!(end("not_possible") == After::Finish && end("unclear") == After::WaitUser);
        assert!(end("go") == After::Continue && end("look") == After::Continue && end("") == After::Continue);
    }
}
