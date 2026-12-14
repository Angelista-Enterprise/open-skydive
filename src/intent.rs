//! Instant spoken (or typed) control while Open Skydive is working: "stop",
//! "wait", "go ahead", "yes, send it". These are recognised on the device and
//! acted on immediately, without a round trip to the model, so they feel as
//! natural as talking to a person. Anything longer ("stop the timer",
//! "wait, use the other file") is not a command and goes to the model as
//! new direction.

use crate::agent::AgentCmd;
use crate::shared::{FeedKind, Shared, Status};
use crossbeam_channel::Sender;
use std::sync::atomic::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Stop,
    Pause,
    Resume,
    Yes,
    No,
}

const STOP: &[&str] = &[
    "stop", "stop it", "stop that", "stop now", "cancel", "cancel that", "cancel it",
    "never mind", "nevermind", "forget it", "abort", "quit", "quit it", "enough", "that's enough",
    "thats enough", "halt", "stop working", "stop everything", "kill it", "shut it down",
];
const PAUSE: &[&str] = &[
    "wait", "pause", "hold on", "hold up", "hang on", "one sec", "one second", "one moment",
    "just a sec", "just a second", "wait a sec", "wait a second", "wait a minute", "wait a moment",
    "hold on a sec", "hold on a second", "hang on a sec", "hang on a second", "hold it",
    "give me a sec", "give me a second", "freeze",
];
const RESUME: &[&str] = &[
    "continue", "go on", "go ahead", "keep going", "carry on", "resume", "proceed", "go",
    "you can continue", "keep at it", "back to it", "all good",
];
const YES: &[&str] = &[
    "yes", "yeah", "yep", "yup", "sure", "do it", "send it", "send", "confirm", "go ahead",
    "yes send it", "yes do it", "approve", "looks good", "that's fine", "thats fine", "correct",
];
const NO: &[&str] = &[
    "no", "nope", "don't", "dont", "don't send", "dont send", "don't do it", "dont do it",
    "no don't", "no dont", "not yet", "cancel", "stop", "no stop",
];

/// Words people put around a command that don't change it.
const FILLER: &[&str] = &[
    "ok", "okay", "hey", "um", "uh", "oh", "so", "please", "now", "right", "skydive",
    "open", "actually", "just", "alright", "hmm", "and", "thanks",
];

/// Lowercase, strip punctuation, collapse repeats ("stop stop" → "stop"),
/// and drop filler words at either end.
pub fn normalize(text: &str) -> String {
    let cleaned: String = text
        .to_lowercase()
        .replace('\u{2019}', "'")
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' || c == ' ' { c } else { ' ' })
        .collect();
    let mut words: Vec<&str> = Vec::new();
    for w in cleaned.split_whitespace() {
        if words.last() != Some(&w) {
            words.push(w);
        }
    }
    let known = |w: &[&str]| {
        let s = w.join(" ");
        [STOP, PAUSE, RESUME, YES, NO].iter().any(|l| l.contains(&s.as_str()))
    };
    while words.len() > 1 && FILLER.contains(&words[0]) && !known(&words) {
        words.remove(0);
    }
    while words.len() > 1 && FILLER.contains(&words[words.len() - 1]) && !known(&words) {
        words.pop();
    }
    words.join(" ")
}

/// What a short utterance means, given what Open Skydive is doing.
/// `reviewing`: a sensitive action is waiting for approval.
pub fn classify(text: &str, reviewing: bool, paused: bool) -> Option<Intent> {
    let t = normalize(text);
    if t.is_empty() || t.split_whitespace().count() > 5 {
        return None;
    }
    let is = |list: &[&str]| list.contains(&t.as_str());
    if reviewing {
        if is(NO) {
            return Some(Intent::No);
        }
        if is(YES) {
            return Some(Intent::Yes);
        }
    }
    if is(STOP) {
        return Some(Intent::Stop);
    }
    if is(PAUSE) {
        return Some(Intent::Pause);
    }
    if paused && (is(RESUME) || is(YES)) {
        return Some(Intent::Resume);
    }
    None
}

/// Act on `text` if it is a control command for the current task or reply.
/// Returns true when it was handled (and must not be sent to the model).
pub fn handle(shared: &Shared, agent: &Sender<AgentCmd>, text: &str) -> bool {
    let running = shared.running.load(Ordering::SeqCst);
    let chatting = shared.chatting.load(Ordering::SeqCst);
    if !running && !chatting {
        return false;
    }
    let status = shared.status();
    let reviewing = matches!(status, Status::Review(_));
    let paused = matches!(status, Status::Paused);
    let Some(intent) = classify(text, reviewing, paused) else { return false };
    log::info!("command {intent:?} from {text:?}");
    crate::speech::stop();
    match intent {
        Intent::Stop => {
            shared.request_stop();
            let _ = agent.send(AgentCmd::Stop);
        }
        Intent::Pause if running => {
            shared.voice_paused.store(true, Ordering::SeqCst);
            shared.takeover.store(true, Ordering::SeqCst);
            shared.set_status(Status::Paused);
        }
        Intent::Pause => {
            // A chat reply can't be paused; stop it instead.
            shared.request_stop();
            let _ = agent.send(AgentCmd::Stop);
        }
        Intent::Resume => {
            let _ = agent.send(AgentCmd::Resume);
        }
        Intent::Yes => {
            let _ = agent.send(AgentCmd::ApproveReview);
        }
        Intent::No => {
            let _ = agent.send(AgentCmd::CancelReview);
        }
    }
    shared.push_feed(FeedKind::User, text.trim().to_string());
    shared.repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_stops() {
        for s in ["Stop.", "stop stop stop", "Okay, stop!", "Never mind.", "hey stop please", "Cancel that.", "Stop it now"] {
            assert_eq!(classify(s, false, false), Some(Intent::Stop), "{s}");
        }
    }

    #[test]
    fn pauses_and_resumes() {
        assert_eq!(classify("Wait, wait.", false, false), Some(Intent::Pause));
        assert_eq!(classify("Hold on a sec", false, false), Some(Intent::Pause));
        assert_eq!(classify("hang on", false, false), Some(Intent::Pause));
        assert_eq!(classify("Okay, go ahead.", false, true), Some(Intent::Resume));
        assert_eq!(classify("go ahead", false, false), None); // not paused: not a command
        assert_eq!(classify("All good", false, true), Some(Intent::Resume));
    }

    #[test]
    fn reviews() {
        assert_eq!(classify("Yes, send it.", true, false), Some(Intent::Yes));
        assert_eq!(classify("No, don\u{2019}t.", true, false), Some(Intent::No));
        assert_eq!(classify("stop", true, false), Some(Intent::No));
        assert_eq!(classify("yes", false, false), None);
    }

    #[test]
    fn real_requests_are_not_commands() {
        for s in [
            "stop the timer",
            "wait for the page to load then click login",
            "cancel my 3pm meeting",
            "open safari",
            "Open Skydive",
        ] {
            assert_eq!(classify(s, false, false), None, "{s}");
        }
    }
}
