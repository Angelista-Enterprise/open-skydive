//! The owner's yes, through the agent itself: a made-up screen (`ax::made_up`), hands that send nothing, and an owner on
//! another thread who answers the questions.

use super::*;
use crate::ax::made_up::{show, Screen};
use crate::control::tests::{fake, sent};
use serde_json::json;
use std::sync::atomic::AtomicBool;

fn boxed(role: &str, label: &str, held: &str) -> Option<(ax::Element, Option<String>, bool)> {
    Some((ax::Element { role: role.into(), label: label.into(), frame: (100.0, 100.0, 400.0, 40.0) }, Some(held.into()), false))
}

fn slack() -> Screen {
    Screen {
        app: "Slack",
        bundle: "com.tinyspeck.slackmacgap",
        window: 12,
        title: "Mira Bakker".into(),
        focus: boxed("AXTextArea", "Message to Mira Bakker", ""),
        under: None,
    }
}

/// An agent in front of `on`, and where the owner's words go in.
fn agent(on: Screen) -> (Agent, Sender<AgentCmd>) {
    show(on);
    let mut cfg = Config::default();
    cfg.privacy.save_transcripts = false;
    cfg.behavior.review_seconds = 0.1;
    cfg.behavior.owner_wait_secs = 1.0;
    let shared = Shared::new(cfg);
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut a = Agent::new(shared.clone(), LiveFeed::start(shared), Arc::new(Usage::load()), rx);
    a.ctl = Some(fake(|_, _| None, Vec::new));
    (a, tx)
}

/// Runs `act` while the owner says `yes` to each question that waits (None: says nothing). What it gave, and the
/// questions, the countdowns too.
fn with_owner<T>(a: &mut Agent, tx: &Sender<AgentCmd>, yes: Option<bool>, act: impl FnOnce(&mut Agent) -> T) -> (T, Vec<Review>) {
    let (shared, tx, over) = (a.shared.clone(), tx.clone(), Arc::new(AtomicBool::new(false)));
    let ends = over.clone();
    let owner = std::thread::spawn(move || {
        let mut seen: Vec<Review> = Vec::new();
        while !ends.load(Ordering::SeqCst) {
            if let Status::Review(r) = shared.status()
                && seen.last().is_none_or(|l| l.id != r.id)
            {
                if let Some(yes) = yes.filter(|_| r.waits) {
                    tx.send(if yes { AgentCmd::ApproveReview(r.id) } else { AgentCmd::CancelReview(r.id) }).unwrap();
                }
                seen.push(r);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        seen
    });
    let got = act(a);
    over.store(true, Ordering::SeqCst);
    (got, owner.join().unwrap())
}

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall { id: "c".into(), name: name.into(), args }
}

fn hands(a: &Agent) -> Vec<String> {
    a.ctl.as_ref().map(|c| sent(c).to_vec()).unwrap_or_default()
}

#[test]
fn a_countdown_is_no_yes_and_the_sending_after_it_still_asks() {
    // “shutdown” counts down as a command; then the line break sends it to Mira.
    let text = call("type_text", json!({"text": "The server shutdown is at 18:00\n"}));
    let (mut a, tx) = agent(slack());
    let ((said, _), asked) = with_owner(&mut a, &tx, None, |a| a.execute_inner(&text));
    assert!(said.starts_with("not run: "), "{said}");
    assert_eq!(asked.iter().map(|r| r.waits).collect::<Vec<_>>(), [false, true], "a countdown, then the question");
    assert!(hands(&a).is_empty() && !a.confirmed, "{:?}", hands(&a));

    // A yes to the question itself: typed and sent, and not asked a third time.
    let (mut a, tx) = agent(slack());
    let ((said, _), asked) = with_owner(&mut a, &tx, Some(true), |a| a.execute_inner(&text));
    assert!(said.contains("pressed Return") && asked.len() == 2 && a.confirmed, "{said} {asked:?}");
}

#[test]
fn one_yes_is_enough_for_a_step_that_the_model_flagged() {
    let (mut a, tx) = agent(slack());
    let text = call("type_text", json!({"text": "BOX-484 is done\n", "sensitive": true, "reason": "Send it to Mira"}));
    let ((said, _), asked) = with_owner(&mut a, &tx, Some(true), |a| a.execute_inner(&text));
    assert!(said.contains("pressed Return") && asked.len() == 1 && asked[0].waits, "{said} {asked:?}");
}

#[test]
fn a_review_takes_only_the_answer_with_its_own_number() {
    let (mut a, tx) = agent(slack());
    let click = "Click \u{201c}Send\u{201d}";
    let (first, asked) = with_owner(&mut a, &tx, Some(true), |a| a.review(click, click, true));
    assert_eq!(first, ReviewOutcome::Approved);
    // Yes said twice, and once more as the next question with the same words comes up.
    for _ in 0..2 {
        tx.send(AgentCmd::ApproveReview(asked[0].id)).unwrap();
    }
    let (second, next) = with_owner(&mut a, &tx, None, |a| a.review(click, click, true));
    assert!(matches!(second, ReviewOutcome::NoOwner(_)) && next[0].id != asked[0].id, "{second:?}");
    // A late no is not for it either, and nothing of this waits for the next task.
    tx.send(AgentCmd::CancelReview(asked[0].id)).unwrap();
    assert_eq!(with_owner(&mut a, &tx, Some(true), |a| a.review(click, click, true)).0, ReviewOutcome::Approved);
    assert!(a.later.is_empty() && a.rx.is_empty());
}

#[test]
fn a_review_says_whether_the_owner_said_yes() {
    let (mut a, tx) = agent(slack());
    assert_eq!(a.review("Type", "Shut down the computer", false), ReviewOutcome::Passed, "the countdown ended");
    a.shared.config.write().behavior.review_seconds = 5.0;
    let (shared, yes) = (a.shared.clone(), tx.clone());
    let press = std::thread::spawn(move || {
        while !matches!(shared.status(), Status::Review(_)) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let Status::Review(r) = shared.status() else { return };
        yes.send(AgentCmd::ApproveReview(r.id)).unwrap();
    });
    assert_eq!(a.review("Type", "Shut down the computer", false), ReviewOutcome::Passed, "Continue, before it ended");
    press.join().unwrap();
    assert_eq!(with_owner(&mut a, &tx, Some(false), |a| a.review("Click", "Send", true)).0, ReviewOutcome::Cancelled);
    a.shared.config.write().behavior.unattended = crate::config::Unattended::Allow;
    assert_eq!(a.review("Click", "Send", true), ReviewOutcome::Passed);
}

#[test]
fn a_tool_that_sends_or_deletes_waits_for_a_yes() {
    let tool = |name: &str| mcp::McpTool {
        server: "chat".into(),
        name: name.into(),
        exposed: "chat__t",
        description: String::new(),
        schema: json!({"type": "object", "properties": {}}),
    };
    let (mut a, tx) = agent(slack());
    for name in ["send_message", "deleteFile"] {
        let (no, asked) = with_owner(&mut a, &tx, None, |a| a.review_tool(&tool(name), &json!({}), name));
        assert!(no.is_some_and(|(said, _)| said.starts_with("not run: ")) && asked[0].waits, "{name}");
        let (no, _) = with_owner(&mut a, &tx, Some(true), |a| a.review_tool(&tool(name), &json!({}), name));
        assert!(no.is_none(), "{name}");
    }
    assert!(a.review_tool(&tool("list_channels"), &json!({}), "list").is_none());
}
