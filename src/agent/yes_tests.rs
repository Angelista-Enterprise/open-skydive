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
        ..Screen::default()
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
fn no_two_questions_have_the_same_words() {
    let (mut a, tx) = agent(slack());
    let mut words = Vec::new();
    // The third one is what a control named like a count would give; a countdown is a question too.
    for (what, waits) in [("Click Send", true), ("Click Send", false), ("Click Send (2)", true), ("Click Send", true), ("Click Post", true)] {
        let (_, asked) = with_owner(&mut a, &tx, Some(false), |a| a.review(what, "sends", waits));
        words.push(asked[0].description.clone());
        a.reset();
    }
    assert_eq!(words, ["Click Send", "Click Send (2)", "Click Send (2) (2)", "Click Send (3)", "Click Post"]);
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

/// Whether this step, on that screen, waits for a yes that does not come (and then sends nothing).
fn waits(on: &Screen, tool: &ToolCall) -> bool {
    let (mut a, tx) = agent(on.clone());
    let ((said, _), asked) = with_owner(&mut a, &tx, None, |a| a.execute_inner(tool));
    assert_eq!(asked.is_empty(), !hands(&a).is_empty(), "{tool:?}: {said}");
    asked.iter().any(|r| r.waits)
}

#[test]
fn a_key_that_sends_or_deletes_waits_for_a_yes_where_no_box_can_be_read() {
    let on = |app, bundle, focus| Screen { app, bundle, window: 7, title: "BOX-484".into(), focus, ..Screen::default() };
    let key = |k: &str| call("key", json!({"combo": k}));
    let typed = |t: &str| call("type_text", json!({"text": t}));
    let safari = |focus| on("Safari", "com.apple.Safari", focus);
    for step in [key("enter"), key("cmd+enter"), key("ctrl+enter"), typed("BOX-484 is done\n")] {
        assert!(waits(&safari(None), &step), "{step:?}");
    }
    let address = safari(boxed("AXTextField", "Address and search bar", ""));
    assert!(![key("enter"), key("cmd+enter"), typed("puzzlebox-studio\n")].iter().any(|s| waits(&address, s)));
    let notes = on("Notes", "com.apple.Notes", None);
    assert!(waits(&notes, &key("cmd+enter")) && ![key("enter"), key("cmd+backspace"), key("cmd+shift+d")].iter().any(|s| waits(&notes, s)));
    // By the bundle id: the names are the Dutch ones.
    assert!(waits(&on("Berichten", "com.apple.MobileSMS", boxed("AXTextField", "", "hi")), &key("enter")));
    assert!(waits(&on("Mail", "com.apple.mail", boxed("AXTextField", "Subject", "")), &key("cmd+shift+d")));
    assert!(waits(&on("Finder", "com.apple.finder", None), &key("cmd+backspace")));
}

#[test]
fn the_hands_do_nothing_in_an_app_or_page_of_the_owner_s_list() {
    let field = || boxed("AXTextField", "Name", "");
    let app = Screen { app: "WhatsApp", bundle: "net.whatsapp.WhatsApp", focus: field(), ..Screen::default() };
    let page = |page| Screen { app: "Safari", bundle: "com.apple.Safari", focus: field(), page: Some(page), ..Screen::default() };
    let steps = [call("type_text", json!({"text": "BOX-484"})), call("key", json!({"combo": "tab"})), call("click", json!({"x": 500, "y": 500}))];
    for on in [app, page("https://web.whatsapp.com/")] {
        for step in &steps {
            let (mut a, tx) = agent(on.clone());
            let ((said, _), asked) = with_owner(&mut a, &tx, Some(true), |a| a.execute_inner(step));
            assert!(said.starts_with("refused: the user never lets you touch WhatsApp") && asked.is_empty(), "{step:?}: {said}");
            assert!(hands(&a).is_empty(), "{step:?}: {:?}", hands(&a));
            a.shared.config.write().behavior.never_apps.clear();
            a.execute_inner(step);
            assert!(!hands(&a).is_empty(), "{step:?}: the owner emptied the list");
        }
        // A command that needs no model.
        let (mut a, _tx) = agent(on.clone());
        assert!(a.instant("type hello", true) && hands(&a).is_empty(), "{:?}", hands(&a));
        let last = a.shared.ui.lock().feed.back().map(|f| (f.kind, f.text.clone())).unwrap();
        assert!(last.0 == FeedKind::Error && last.1.contains("refused: "), "{last:?}");
    }
    let (mut a, _tx) = agent(page("https://en.wikipedia.org/wiki/WhatsApp?q=web.whatsapp.com"));
    a.execute_inner(&steps[0]);
    assert!(!hands(&a).is_empty(), "a page about it");

    let shown: Vec<docklane::Window> = serde_json::from_value(json!([{"id": 12, "pid": 7, "app": "WhatsApp", "title": "", "focused": false}])).unwrap();
    let installed = ["Notes".to_string(), "WhatsApp Business".to_string()];
    assert_eq!(["w12", "business", "Slack"].map(|n| app_meant(&shown, &installed, n)), ["WhatsApp", "WhatsApp Business", "Slack"]);
}

#[test]
fn a_bare_key_of_another_app_is_judged_with_an_exact_text_too() {
    let (mut a, tx) = agent(Screen { app: "Notes", bundle: "com.apple.Notes", focus: boxed("AXTextArea", "", ""), ..Screen::default() });
    let task = |task: &str, said: &str| AgentCmd::FromApp(place::ask(task, said, "the lid"), Some(place::Exact("the lid".into())));
    for (t, said, unsure) in [
        ("press enter", "", true),
        ("press cmd enter", "send it", true),
        ("click", "", true),
        ("put it in the note", "", false),
        ("press tab", "", false),
    ] {
        a.begin(&task(t, said));
        assert_eq!(a.unsure, unsure, "{t}");
    }
    a.begin(&task("press enter", ""));
    let ((said, _), asked) = with_owner(&mut a, &tx, None, |a| a.execute_inner(&call("key", json!({"combo": "enter"}))));
    assert!(said.starts_with("not run: ") && asked[0].waits && hands(&a).is_empty(), "{said}");
    // Without one the shortcut itself gives it to the model.
    let bare = AgentCmd::FromApp("press enter".into(), None);
    a.begin(&bare);
    assert!(!a.unsure);
    assert!(!a.instant("press enter", true));
    assert!(a.unsure);
    a.begin(&AgentCmd::Message("put it in".into()));
    assert!(!a.unsure);
}

#[test]
fn a_listed_row_or_tab_with_a_risky_word_is_clicked_with_no_question() {
    let el = |role: &str, label: &str, y: f64| ax::Element { role: role.into(), label: label.into(), frame: (10.0, y, 200.0, 20.0) };
    let clicks = |role: &str, label: &str| {
        let on = el(role, label, 10.0);
        let (mut a, tx) = agent(Screen { app: "Mail", bundle: "com.apple.mail", window: 3, under: Some(on.clone()), ..Screen::default() });
        a.listed = vec![on, el("AXButton", "Get Mail", 60.0)];
        let (_, asked) = with_owner(&mut a, &tx, None, |a| a.execute_inner(&call("click", json!({"id": 1, "target": label}))));
        assert_eq!(asked.is_empty(), !hands(&a).is_empty(), "{role} {label}");
        asked.is_empty()
    };
    assert!(clicks("AXRow", "Payment received") && clicks("AXRow", "Trash: selected") && clicks("AXRadioButton", "Deel 2"));
    assert!(!clicks("AXButton", "Send") && !clicks("AXButton", "Trash") && !clicks("AXGroup", "Versturen"));
}

#[test]
fn a_counter_in_the_title_does_not_cost_the_owner_s_yes() {
    let titled = |title: &str| {
        let (a, _tx) = agent(Screen { title: title.into(), ..slack() });
        a.sees()
    };
    assert_eq!(titled("(3) Inbox"), titled("(4) Inbox"));
    assert_eq!(titled("Inbox"), titled("Inbox (99+)"));
    assert_ne!(titled("Mira Bakker"), titled("puzzlebox-studio"));
    assert_ne!(titled("BOX (lid)"), titled("BOX (hinge)"));
    assert_eq!(uncounted("Slack | (2) BOX-484 (lid"), "Slack | BOX-484 (lid");
}

#[test]
fn text_of_an_earlier_task_counts_only_in_the_window_it_was_typed_in() {
    let page = |window| Screen { app: "Safari", bundle: "com.apple.Safari", window, focus: boxed("AXTextField", "Name", ""), ..Screen::default() };
    let (mut a, _tx) = agent(page(5));
    let new = |a: &mut Agent| a.begin(&AgentCmd::FromApp("click Reply".into(), None));
    new(&mut a);
    assert!(!a.posts_typed("Reply"), "nothing typed");
    a.execute_inner(&call("type_text", json!({"text": "BOX-484 is done"})));
    assert!(a.posts_typed("Reply"));
    show(page(6));
    assert!(a.posts_typed("Reply"), "one task, more windows: the button can be in a dialog");
    new(&mut a);
    assert!(!a.posts_typed("Reply"), "the next task, in another window");
    show(page(5));
    assert!(a.posts_typed("Reply"), "back where the draft waits");
}

#[test]
fn the_window_told_is_the_one_the_exact_text_is_in() {
    use crate::place::Placed;
    // The box holds the text already, so nothing is typed.
    let note = |window, held: &str| Screen { app: "Notes", bundle: "com.apple.Notes", window, focus: boxed("AXTextArea", "", held), ..Screen::default() };
    let (mut a, _tx) = agent(note(41, "the lid"));
    a.shared.works_in(Some((Some(7), "com.apple.Safari".into())));
    a.begin(&AgentCmd::FromApp("put it in the note".into(), Some(place::Exact("the lid".into()))));
    let (said, _) = a.execute_inner(&call("type_text", json!({"text": "EXACT_TEXT"})));
    let told = |a: &Agent| (a.shared.window.lock().clone(), *a.shared.placed.lock());
    let window = Some((Some(41), "com.apple.Notes".to_string()));
    assert!(said.starts_with("ok; ") && hands(&a).is_empty(), "{said}");
    assert_eq!(told(&a), (window.clone(), Some(Placed::Alone)));
    // The task goes on in another window: the turns after it change neither.
    show(note(52, "other notes"));
    a.note_window();
    assert_eq!(told(&a).0, window);
    // The model wrote more in the box, or cleared it.
    for (held, is) in [("the lid and the hinge", Placed::Among), ("", Placed::No)] {
        show(note(41, held));
        a.recheck_placed();
        assert_eq!(told(&a).1, Some(is), "{held}");
    }
    // The next task works where it works.
    a.begin(&AgentCmd::FromApp("open Safari".into(), None));
    show(note(52, ""));
    a.note_window();
    assert_eq!(told(&a).0, Some((Some(52), "com.apple.Notes".into())));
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
