//! The agent's side of `crate::answer`: the loop guard before an acting call, and its answer after, on a list
//! turn. Every acting call of a turn goes through these two (`stream_turn`), so there is one copy of the outcome.

use super::{Agent, After};
use crate::answer::{self, Hands, Seen};
use crate::ax;
use crate::llm::ToolCall;
use crate::textmode::Around;
use std::time::{Duration, Instant};

/// The longest wait for the screen to settle before an acting call is judged; the next turn's own settle then
/// returns at once. As the fastest tier's turn settle.
const ANSWER_SETTLE: Duration = Duration::from_millis(700);

/// How long an action that shows nothing yet gets before it is said to have done nothing.
const LATE: Duration = Duration::from_millis(500);

/// Added when what the owner said yes to shows no change: it can have paid or sent all the same.
pub(super) const ONCE: &str = "It went out once and no change is seen yet. Do not do it again: look at the screen first.";

pub(super) const NO_COPY: &str = "not run: that box holds a password or a code, and only the user copies one. Go on without it, or call done and say what is left for the user.";

struct Eyes<'a>(&'a mut Agent);

impl Hands for Eyes<'_> {
    fn look(&mut self) -> Seen {
        if let Some(t) = self.0.last_input_at {
            self.0.feed.wait_settled(t, ANSWER_SETTLE);
        }
        Seen { list: self.0.read_list().0, around: self.0.around() }
    }

    fn later(&mut self) -> Option<Seen> {
        std::thread::sleep(LATE);
        Some(self.look())
    }

    /// Only a control pressed through Accessibility that is still on top (never a covered one).
    fn pointer(&mut self) -> Option<()> {
        let (e, _) = self.0.last_press.as_ref()?;
        if !ax::on_top(e) {
            return None;
        }
        self.0.click_pressed_with_pointer()?.ok()?;
        self.0.last_input_at = Some(Instant::now());
        Some(())
    }
}

impl Agent {
    /// An acting call on a list turn, which gets an answer.
    fn answering(&self, call: &ToolCall) -> bool {
        answer::acting(&call.name) && self.seen.is_some() && !self.listed.is_empty() && ax::trusted()
    }

    /// Before an acting call: the loop guard's refusal, and the turn's end when it is the last one allowed.
    pub(super) fn loop_refusal(&mut self, call: &ToolCall) -> Option<(String, After)> {
        if !self.answering(call) {
            return None;
        }
        let (r, stop) = self.loops.check(&answer::key(call, &self.listed))?;
        self.log("loop", &format!("refused a repeat of {} {}", call.name, call.args));
        self.loop_stop = stop;
        Some((r, if stop { After::Interrupt } else { After::Continue }))
    }

    /// One tool call as a model's runs: the loop guard, the reflexes, the hands, then its answer. The turn loop and
    /// the probe (`agent/probe.rs`) both run a call through here, so the probe gets what a model gets.
    pub(super) fn act(&mut self, c: &ToolCall, chat_mode: bool) -> (String, After) {
        let (result, a) = self.run_call(c, chat_mode);
        // One answer for every acting call, run or refused, on a list turn.
        (self.answered(c, result), a)
    }

    /// [`Self::act`] for cmd+a in a box: with no answer, which would wait for a change that never shows.
    pub(super) fn select_all(&mut self, c: &ToolCall) -> (String, After) {
        let ran = self.run_call(c, false);
        // The text that comes next takes the place of what is selected. An app that does not say so gets as long as before.
        let end = Instant::now() + Duration::from_secs(1);
        let selected = || {
            let to = ax::reached(None);
            to.held.is_some_and(|h| h.trim() == to.picked.trim())
        };
        std::thread::sleep(Duration::from_millis(60));
        while !selected() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(30));
        }
        ran
    }

    fn run_call(&mut self, c: &ToolCall, chat_mode: bool) -> (String, After) {
        if let Some(r) = self.loop_refusal(c) {
            r
        } else if let Some(no) = self.private_in_front(c) {
            (no, After::Continue)
        } else if let Some((r, end)) = crate::sentinel::before(&mut self.reflexes, &self.shared, &self.rx, c, &self.listed) {
            (r, if end { After::Finish } else { After::Interrupt })
        } else if chat_mode && self.shared.halted() {
            (crate::halt::STOPPED.into(), After::Interrupt)
        } else if chat_mode {
            self.execute_extension(c).unwrap_or_else(|| (format!("error: {} is not available in chat mode", c.name), After::Continue))
        } else {
            self.execute(c)
        }
    }

    /// Whether `call` would copy a password or a code: in another box the model could read it.
    pub(super) fn copies_a_secret(&self, call: &ToolCall) -> bool {
        use crate::control::pressed;
        use crate::tools::Action;
        let there = || ax::focused().is_some_and(|(e, ..)| ax::holds_secret(&[e]));
        if call.name == "click" {
            let id = call.args["id"].as_u64().and_then(|n| self.listed.get((n as usize).checked_sub(1)?));
            let name = id.map_or_else(|| call.args["target"].as_str().unwrap_or_default(), |e| &e.label).to_lowercase();
            let copies = name.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "copy" | "cut") || w.starts_with("kopi") || w.starts_with("knip"));
            // A button beside the box copies it with the keyboard somewhere else.
            return copies && (ax::holds_secret(&self.listed) || there());
        }
        // ctrl+k cuts too, and ctrl+y puts it back. A key can come as a text (`guard::means_a_key`).
        let takes = |keys: &str| pressed(keys.trim()).is_some_and(|p| ["cmd+c", "cmd+x", "ctrl+k"].iter().any(|k| pressed(k).as_ref() == Some(&p)));
        let keys = match crate::tools::parse(call).map(|p| p.action) {
            Ok(Action::Key { combo }) => combo,
            Ok(Action::Type { text, .. }) if text.contains('+') => text,
            _ => return false,
        };
        takes(&keys) && there()
    }

    /// Why `call` does not run while a private window is in front: only the end of the task, a question to the owner, and an
    /// app or an address that the task names do. A model that could not see the page searched Gnomon's memory for it 20
    /// times and then opened another browser of the owner (2026-12-25). The second try ends the task.
    pub(super) fn private_in_front(&mut self, call: &ToolCall) -> Option<String> {
        if !ax::screen_key(None).is_some_and(|w| crate::guard::is_private(&w)) {
            return None;
        }
        let arg = |k: &str| call.args.get(k).and_then(serde_json::Value::as_str).unwrap_or_default().to_lowercase();
        let said = self.repeats.said.to_lowercase();
        let goes = match call.name.as_str() {
            "done" | "ask_user" | "say" => true,
            "open_app" => crate::docklane::named(&self.kept.windows, &arg("name")).is_some() || ax::target_words(&arg("name")).iter().any(|w| said.contains(w)),
            "open_url" => crate::links::sites(&arg("url")).iter().flat_map(|s| s.split('.')).any(|w| w.len() > 3 && said.contains(w)),
            _ => false,
        };
        if goes {
            return None;
        }
        self.kept.private_tries += 1;
        Some("not run: a private window is in front, and only the user sees it. Do not look for it anywhere else. Call done now and say that you cannot see a private window. Go on only when the task names another app: then open_app with that name.".into())
    }

    /// After an acting call ran or was refused: its answer, with one of the three outcome lines.
    pub(super) fn answered(&mut self, call: &ToolCall, raw: String) -> String {
        if !self.answering(call) || answer::answered(&raw) {
            return raw;
        }
        let before = self.seen.clone().unwrap_or_default();
        let (o, mut text, after) = answer::answer(&raw, &before, &mut Eyes(self), call.name == "type_text");
        if self.confirmed && o == answer::Outcome::NoEffect {
            text = format!("{text}\n{ONCE}");
            self.want_look = !super::blind(&self.shared.config.read());
        }
        if let Some(a) = after {
            self.seen = Some(a);
        }
        // The owner's own input is not the model's repeat.
        if !crate::sentinel::owner_held(&raw) {
            self.loops.record(answer::key(call, &self.listed), o);
        }
        text
    }

    /// What is in front when the model may not see it ([`crate::guard::unseen`]).
    pub(super) fn unseen(&self) -> Option<String> {
        let window = ax::screen_key(None)?;
        // Docklane's tiles name every window, private ones too, and Gnomon's panel asks the owner.
        if crate::apps::front_bundle().is_some_and(|b| crate::guard::kept_out(&b) || crate::guard::locked(&b)) {
            return Some(format!("an app that only the user uses ({})", window.split(" | ").next().unwrap_or_default()));
        }
        // A panel: it has the keyboard while another app is in front.
        if ax::apps_with_keys().iter().any(|b| crate::guard::is_search(b)) {
            return Some("the search of macOS, which only the user uses".into());
        }
        crate::guard::unseen(&window, &ax::reached(None), &self.shared.config.read().behavior.never_apps)
    }

    /// What is around the list, with nothing of a window that the model may not read.
    pub(super) fn around(&self) -> Around {
        match self.unseen() {
            Some(what) => Around { window: Some(format!("{what} | not shown")), ..Default::default() },
            None => Around::read(ax::screen_key(None)),
        }
    }

    /// The controls text mode lists: the front window's, on the main display (a control off it, on another display
    /// or scrolled away, cannot be clicked: live, 2026-12-19, a click at y -112), the acting ones first; and whether
    /// the window's content is not readable as controls (a page whose tree was not built: said, not hidden).
    pub(super) fn read_list(&self) -> (Vec<ax::Element>, bool) {
        if self.unseen().is_some() {
            return Default::default();
        }
        let (w, h) = self.ctl.as_ref().map(|c| c.screen_size()).unwrap_or((1440, 900));
        let (mut listed, unreadable) = ax::window_list();
        if ax::asks_secret(&listed) {
            self.shared.private.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        listed.retain(|e| ax::on_display(e, (w as f64, h as f64)));
        (crate::textmode::lean(listed), unreadable)
    }
}
