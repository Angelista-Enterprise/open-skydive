//! Lets other apps on this Mac drive Open Skydive, as freefall's MCP server
//! does: `open-skydive --mcp` is a stdio MCP server (add it to Claude Code,
//! Cursor…) that talks to the running app over a Unix socket in the data
//! folder. The app does the work, with its own Screen Recording and
//! Accessibility permissions. Off unless "Let other apps use Open Skydive"
//! is on in Settings; the socket is readable by this user only.

use crate::agent::AgentCmd;
use crate::shared::{Sent, Shared, Status};
use base64::Engine;
use crossbeam_channel::Sender;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;

pub fn socket_path() -> PathBuf {
    crate::config::Config::data_dir().join("bridge.sock")
}

/// The tools the MCP server offers.
pub fn tools() -> Value {
    json!([
        {"name": "skydive_run_task", "description": "Ask Open Skydive to do a task on this Mac (it sees the screen and uses mouse and keyboard). Returns at once; poll skydive_status.",
         "inputSchema": {"type": "object", "properties": {"text": {"type": "string", "description": "The task, as you'd say it"}}, "required": ["text"]}},
        {"name": "skydive_status", "description": "What Open Skydive is doing now, and its latest feed lines (steps, answers, errors).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "skydive_stop", "description": "Stop the current task.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "skydive_observe", "description": "A screenshot of the main display (JPEG, 1280 wide).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "skydive_find", "description": "Where a labelled control is on screen (Accessibility), in screen points.",
         "inputSchema": {"type": "object", "properties": {"target": {"type": "string"}}, "required": ["target"]}}
    ])
}

/// Listen for requests from `--mcp` (one JSON object per line, one answer
/// per line).
#[cfg(unix)]
pub fn start(shared: Arc<Shared>, agent: Sender<AgentCmd>) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    let path = socket_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Our own socket from an earlier run.
    if std::fs::symlink_metadata(&path).is_ok_and(|m| {
        use std::os::unix::fs::FileTypeExt;
        m.file_type().is_socket()
    }) {
        let _ = std::fs::remove_file(&path);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => return log::warn!("bridge: can't listen at {}: {e}", path.display()),
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let _ = std::thread::Builder::new().name("bridge".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let (shared, agent) = (shared.clone(), agent.clone());
            let _ = std::thread::Builder::new().name("bridge-conn".into()).spawn(move || serve(conn, &shared, &agent, may_answer));
        }
    });
}

/// Who gives the owner's answer: Gnomon. In a test build a script too (`scripts/screen-round.mjs`), and its yes only on a
/// page of this Mac.
#[cfg(unix)]
fn may_answer(who: &crate::signer::Token, yes: bool) -> bool {
    crate::signer::answers(who, yes) || cfg!(feature = "bench") && (!yes || crate::ax::reached(None).site.as_deref() == Some("127.0.0.1"))
}

/// Answers one program until it goes. `may` says whether it may give the owner's yes (true) or no (false).
#[cfg(unix)]
fn serve(conn: std::os::unix::net::UnixStream, shared: &Shared, agent: &Sender<AgentCmd>, may: fn(&crate::signer::Token, bool) -> bool) {
    let Ok(mut out) = conn.try_clone() else { return };
    // Who opened the connection, read once: every check is about that one, and each line counts only while it is still the
    // one that used the connection last. A program can send its line and then turn into the real Gnomon (exec), or take
    // turns with it.
    let who = crate::signer::token(&out);
    let may = |yes| who.is_some_and(|w| may(&w, yes));
    // The word that `hello` gave on this connection.
    let mut hello: Option<String> = None;
    let mut lines = BufReader::new(conn);
    let mut line = String::new();
    let mut face = false;
    // The question on the card of this connection: since when it stands there, and when that was last said. `app`: the card
    // is Gnomon's own app, which may give a yes.
    let (mut shown, mut app) = (None::<(String, std::time::Instant, std::time::Instant)>, false);
    // When that card last took the finger. For a moment something can lie over it: then our own finger window came up, theirs
    // came back, and the two took the scanner from each other (2026-12-27).
    let mut took = None::<std::time::Instant>;
    let mut linked = false;
    while lines.read_line(&mut line).is_ok_and(|n| n > 0) {
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        line.clear();
        // A no needs no hello: it only stops something.
        let still = || who.is_some() && crate::signer::token(&out) == who;
        let greeted = still() && hello.as_deref().is_some_and(|word| req["word"] == *word);
        let answer = if req["op"] == "hello" {
            match word() {
                Ok(w) if still() && last(&mut lines) && still() => {
                    hello = Some(w.clone());
                    if !linked && may(true) {
                        linked = true;
                        shared.linked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    // `finger`: a yes that Gnomon's own card took by finger or password counts here.
                    json!({"ok": true, "v": 1, "word": w, "stop_state": u8::from(crate::halt::ON), "finger": true, "place": true, "sent": true, "outcome": true, "background": BACKGROUND, "drive": cfg!(target_os = "macos"), "private": true})
                }
                Ok(_) => json!({"error": "wait for the answer to hello"}),
                Err(e) => json!({"error": format!("no word: {e}")}),
            }
        } else if req["op"] == "halt" {
            // From anybody, with no hello: it only stops.
            let by = who.and_then(|w| crate::apps::bundle_of(w[5] as i32)).or(who.map(|w| format!("process {}", w[5]))).unwrap_or("unknown".into());
            json!({"ok": true, "n": shared.halt_now(&by)})
        } else if req["op"] == "review" && !(may(req["allow"] != false) && (req["allow"] == false || greeted) && last(&mut lines) && still()) {
            log::warn!("bridge: an answer to a question came from a program that is not Gnomon");
            json!({"error": NOT_GNOMON})
        } else if req["op"] == "review" && req["allow"] != false && (req["by"] == "finger" || req["by"] == "password") {
            // Gnomon took the owner's finger on its card, or their password in a window of macOS beside it. It counts for the
            // question that stood there long enough to be read, and for no other: no window of macOS asks for it again.
            let read = shown.as_ref().filter(|_| app).is_some_and(|(id, since, said)| {
                req["id"] == **id && since.elapsed() >= crate::shared::SOON && said.elapsed() < crate::shared::FACE_LASTS
            });
            if read {
                log::info!("bridge: a yes on Gnomon's card, by {}", req["by"]);
                answer(shared, agent, &req, true)
            } else {
                json!({"error": crate::shared::TOO_SOON})
            }
        } else if req["op"] == "face" {
            // Gnomon's service sends it: a face says no yes, it only takes our own card off the screen.
            // Each second: the signature is read once.
            if (face || may(false)) && greeted && last(&mut lines) && still() {
                app = if face { app } else { may(true) };
                face = true;
                let (now, id) = (std::time::Instant::now(), req["review"].as_str().unwrap_or_default());
                let since = shown.take().filter(|(was, _, said)| was == id && said.elapsed() < crate::shared::FACE_LASTS).map_or(now, |s| s.1);
                shown = Some((id.into(), since, now));
                // The service says it too: that takes nothing from the card of the app.
                if app || !shared.takes_finger() {
                    took = if req["finger"] == true { Some(now) } else { took };
                    let takes = app && took.is_some_and(|t| t.elapsed() < crate::shared::FACE_LASTS);
                    shared.face_takes_finger.store(takes, std::sync::atomic::Ordering::SeqCst);
                    *shared.face.lock() = Some((now, id.into()));
                }
                stop_state(shared, &req, app, app || who.is_some_and(|w| crate::signer::sealed(&w)))
            } else {
                json!({"error": NOT_GNOMON})
            }
        } else if req["op"] == "resume" || req["op"] == "drive" {
            if may(true) && greeted && last(&mut lines) && still() { resume(shared, agent, &req) } else { json!({"error": NOT_GNOMON}) }
        } else {
            let answer = handle(shared, agent, &req);
            if req["op"] == "run_task" && answer["ok"] == true {
                let gnomon = may(false) && still();
                shared.owners.store(gnomon, std::sync::atomic::Ordering::SeqCst);
                if gnomon {
                    shared.gnomon_shows();
                }
            }
            answer
        };
        if writeln!(out, "{answer}").is_err() {
            break;
        }
    }
    // What it said lasts on (`FACE_LASTS`): a connection that is made again is no card that is gone.
    if linked {
        shared.linked.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
    shared.repaint();
}

/// What Gnomon says of the hard stop beside its face (`halt.rs`), and what this app holds after it. `knows`: its word on how long
/// it runs can be believed.
#[cfg(unix)]
fn stop_state(shared: &Shared, req: &Value, app: bool, knows: bool) -> Value {
    let mut kept = shared.halt.lock();
    let Some(h) = kept.as_mut() else { return json!({"ok": true}) };
    let mut reply = json!({"ok": true});
    if let (Some(n), Some(free)) = (req["n"].as_u64(), match req["state"].as_str() { Some("free") => Some(true), Some("stopped") => Some(false), _ => None }) {
        crate::halt::meets();
        let runs = std::time::Duration::from_secs(req["since_start"].as_u64().filter(|_| knows).unwrap_or(0));
        match h.said(crate::halt::Said { n, free, finger: req["by"] == "finger", app, runs }) {
            Ok(()) if free => crate::halt::keep(false),
            // For the next start: the file of an older stop can be gone. And the task that runs ends, also when the owner allows
            // the next one before it looks.
            Ok(()) => {
                crate::halt::keep(true);
                if shared.running.load(std::sync::atomic::Ordering::SeqCst) {
                    shared.request_stop();
                }
            }
            Err(why) => reply["error"] = json!(why),
        }
    }
    reply["n"] = json!(h.n());
    reply["state"] = json!(if h.stopped() { "stopped" } else { "free" });
    reply["since_start"] = json!(h.runs().as_secs());
    if let Some((by, times)) = h.by() {
        (reply["halt_by"], reply["halts"]) = (json!(by), json!(times));
    }
    reply
}

/// The owner lets the hands go on, or says whether they may use the pointer and the keys (`drive`): only the task that they
/// saw paused, and only what it waits for.
#[cfg(unix)]
fn resume(shared: &Shared, agent: &Sender<AgentCmd>, req: &Value) -> Value {
    if shared.status() != Status::Paused || req["task"].as_str() != Some(&*task_id(shared)) {
        return json!({"error": "that task is not paused"});
    }
    let cmd = match (shared.needs_drive.load(std::sync::atomic::Ordering::SeqCst), req["op"] == "drive", req["allow"].as_bool()) {
        (true, true, Some(allow)) => AgentCmd::Drive(allow),
        (false, false, _) => AgentCmd::Resume,
        _ => return json!({"error": "that is not what the task waits for"}),
    };
    let _ = agent.send(cmd);
    json!({"ok": true})
}

/// The owner's answer to the question that waits. `finger`: Gnomon's card took their finger or password for it.
fn answer(shared: &Shared, agent: &Sender<AgentCmd>, req: &Value, finger: bool) -> Value {
    let Some(allow) = req.get("allow").and_then(Value::as_bool) else {
        return json!({"error": "give allow as true or false"});
    };
    let named = |r: &crate::shared::Review| req.get("id").is_none_or(|id| id.as_str() == Some(&*r.id.to_string()));
    match shared.status() {
        Status::Review(r) if req.get("what").and_then(Value::as_str) == Some(r.description.as_str()) && named(&r) => {
            if allow && !r.takes(std::time::Instant::now()) {
                return json!({"error": crate::shared::TOO_SOON});
            }
            let _ = agent.send(match (allow, finger) {
                (true, true) => AgentCmd::FingerReview(r.id),
                (true, false) => AgentCmd::ApproveReview(r.id),
                _ => AgentCmd::CancelReview(r.id),
            });
            let mut reply = json!({"ok": true});
            // The question waits on until the owner's finger is there (`touch.rs`).
            if allow && !finger && r.waits && cfg!(target_os = "macos") {
                reply["touch"] = json!(true);
            }
            reply
        }
        _ => json!({"error": "that review is not waiting any more"}),
    }
}

/// The question in one short sentence, for a card that shows it large above the whole of it.
fn short(shared: &Shared, r: &crate::shared::Review) -> String {
    let kept = shared.short.lock();
    if kept.0 == r.id { kept.1.clone() } else { crate::tools::ellipsize(&r.description, 80) }
}

fn task_id(shared: &Shared) -> String {
    shared.runs.load(std::sync::atomic::Ordering::SeqCst).to_string()
}

/// The number of a notice: the same words have the same one.
fn notice_id(text: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    format!("{:x}", h.finish())
}

/// Whether nothing waits behind the line just read. macOS names who used the connection last: a program that shares it
/// with the real Gnomon can send its line and let Gnomon write one after it, a line in its log for one.
#[cfg(unix)]
fn last(lines: &mut BufReader<std::os::unix::net::UnixStream>) -> bool {
    if lines.get_ref().set_nonblocking(true).is_err() {
        return false;
    }
    let none = match lines.fill_buf() {
        Ok(more) => more.is_empty(),
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    };
    lines.get_ref().set_nonblocking(false).is_ok() && none
}

/// Whether this program was started on a connection that another one made, to Docklane for one, to pass for this app
/// there. Asked before anything is read or written: a word on that connection is what the other one waits for.
#[cfg(unix)]
pub fn on_a_borrowed_connection() -> bool {
    use std::os::fd::AsFd;
    dialled(std::io::stdin().as_fd()) || dialled(std::io::stdout().as_fd()) || dialled(std::io::stderr().as_fd())
}

#[cfg(not(unix))]
pub fn on_a_borrowed_connection() -> bool {
    false
}

/// Whether this is either end of a connection to a program that listens at a path. A host gives `--mcp` a pipe or a pair
/// of sockets, which have none.
#[cfg(unix)]
fn dialled(fd: std::os::fd::BorrowedFd) -> bool {
    let Ok(s) = fd.try_clone_to_owned().map(std::os::unix::net::UnixStream::from) else { return false };
    [s.peer_addr(), s.local_addr()].into_iter().flatten().any(|a| !a.is_unnamed())
}

/// A random word for one connection.
#[cfg(unix)]
fn word() -> std::io::Result<String> {
    let mut b = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut b)?;
    Ok(b.iter().map(|n| format!("{n:02x}")).collect())
}

/// Said to any other program that answers a question.
#[cfg(unix)]
const NOT_GNOMON: &str = "only the owner answers this, in Open Skydive or in Gnomon; the question still waits";

#[cfg(not(unix))]
pub fn start(_: Arc<Shared>, _: Sender<AgentCmd>) {}

/// A task from another app may not start right after one was handed over:
/// the agent sets `running` only once it picks the message up.
const TASK_GAP: std::time::Duration = std::time::Duration::from_secs(2);
/// When the last task from another app was handed over, and the done count then.
static LAST_TASK: parking_lot::Mutex<Option<(std::time::Instant, u64)>> = parking_lot::Mutex::new(None);
/// The longest a `wait` holds its connection: a little past the hour a caller gives a long job, so its own limit comes first.
const WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(61 * 60);

/// One agent acts at a time. Another app's task never joins a live call
/// (it would reach the model as if the user had said it) or a task that is
/// already running (two agents typing into the same screen).
fn busy(shared: &Shared, last: Option<(std::time::Instant, u64)>) -> Option<&'static str> {
    use std::sync::atomic::Ordering::SeqCst;
    if shared.live.load(SeqCst) {
        return Some("Open Skydive is in a live call with its user; it takes no tasks from other apps until the call ends");
    }
    // The gap covers a task not yet picked up; one that already ended (the done count moved) frees it at once.
    let pending = last.is_some_and(|(t, n)| t.elapsed() < TASK_GAP && APP_TASKS_DONE.load(SeqCst) <= n);
    if shared.running.load(SeqCst) || pending {
        return Some("Open Skydive is already doing a task; poll skydive_status and try again when working is false");
    }
    None
}

/// Tasks from other apps that have ended (instant or not). `run_task` gives the count before its task and
/// `status` the count now: once it is higher, that task is over, with no wait to see `working` go true and false.
pub static APP_TASKS_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The text to run when the asking app sends the user's own words (`said`) with its task. A small model's task
/// can drop what the user said ("compute 12 times 7" became "open Calculator", bench 2026-12-19), so the
/// user's words win: run as said when they are an instant command, else the task when it holds a link the app
/// looked up, else the model gets the user's words with the task as a note. A file path does not win: it names a
/// thing to work on ("open ~/x/order.txt" dropped "work out the total and type it in that note", bench 2026-12-19).
fn pick(task: &str, said: &str) -> String {
    if said.is_empty() || task.is_empty() || said.eq_ignore_ascii_case(task) {
        return if task.is_empty() { said } else { task }.to_string();
    }
    if crate::instant::parse(said, None, None).is_some() {
        return said.to_string();
    }
    let found = |w: &str| w.contains("://") || w.starts_with(crate::instant::SETTINGS) || crate::links::app_link(w);
    // Not when the user gave a link too: "open <link> and click Next page until the end" became "open <link>" (2026-12-25).
    if task.split_whitespace().any(found) && !said.split_whitespace().any(found) {
        return task.to_string();
    }
    // The note is the app's own reading of its memory, which can be old: a 35B computed 17 x 84 from a Calculator
    // screen of an earlier task the note carried, not the order on screen (bench 2026-12-19).
    format!("{said}\n({NOTE}{task})")
}

pub const NOTE: &str = "The asking app's note, from its memory, which can be old and was written without reading the screen: \
its file paths and app names say where things are, but a number, total or new name in it is a guess: do the user's words \
above and take every value from the screen: ";

/// Background is closed in the owner's app until its check passes: only the test app, of the same code, takes such a task.
const BACKGROUND: bool = cfg!(all(target_os = "macos", feature = "bench"));

/// Where a task works: None in Drive, else in the background, in that window or in the one of the app that it opens. What is not
/// understood, or closed (`open`), never becomes Drive.
fn mode_of(mode: Option<&Value>, window: Option<&Value>, open: bool) -> Result<Option<Option<u32>>, &'static str> {
    match (mode.map(Value::as_str), window.map(Value::as_u64)) {
        (None | Some(Some("drive")), _) => Ok(None),
        (Some(Some("background")), _) if !open => Err("background is closed in this version: use drive"),
        (Some(Some("background")), None) => Ok(Some(None)),
        (Some(Some("background")), Some(Some(id))) if id <= u32::MAX.into() => Ok(Some(Some(id as u32))),
        _ => Err("mode is drive or background, and window is the number of a window"),
    }
}

/// The text a task puts in a box as it is (`exact`), None when it has none. A NUL would cut it, and a key code in it
/// could do more than write.
fn exact_of(req: &Value) -> Result<Option<&str>, &'static str> {
    let Some(v) = req.get("exact").filter(|v| !v.is_null()) else { return Ok(None) };
    let fits = |t: &&str| {
        !t.trim().is_empty() && t.chars().count() <= crate::place::MAX && !t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    };
    v.as_str().filter(fits).map(Some).ok_or("exact is a text of 1 to 4000 letters, with no control characters")
}

fn handle(shared: &Shared, agent: &Sender<AgentCmd>, req: &Value) -> Value {
    if !shared.config.read().behavior.allow_other_apps {
        return json!({"error": "Open Skydive doesn't take requests from other apps. Turn on \"Let other apps use Open Skydive\" in its Settings."});
    }
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    log::info!("bridge: {op}");
    match op {
        "run_task" => {
            let text = req.get("text").and_then(Value::as_str).unwrap_or("").trim();
            let said = req.get("said").and_then(Value::as_str).unwrap_or("").trim();
            let exact = match exact_of(req) {
                Ok(e) => e,
                Err(why) => return json!({"error": why}),
            };
            let text = exact.map_or_else(|| pick(text, said), |e| crate::place::ask(text, said, e));
            if text.is_empty() {
                return json!({"error": "give the task as text"});
            }
            if shared.halted() {
                return json!({"error": crate::halt::STOPPED, "halted": true});
            }
            // `window`: its number, as Docklane knows it.
            let given = |k: &str| req.get(k).filter(|v| !v.is_null());
            let background = match mode_of(given("mode"), given("window"), BACKGROUND || cfg!(test)) {
                Ok(b) => b,
                Err(why) => return json!({"error": why}),
            };
            // `private`: nothing of the task is written to disk, and it goes only to a server on this Mac. That can be the owner's
            // helper, which decides what goes on from there.
            let private = match given("private").map(Value::as_bool) {
                None => false,
                Some(Some(p)) => p,
                Some(None) => return json!({"error": "private is true or false"}),
            };
            if private && !shared.config.read().all_local() {
                return json!({"error": "a private task needs a model on this Mac, and the settings name another one"});
            }
            // Gnomon takes both from the owner's own words, never from a model.
            let place = match given("place").map(|p| (p["app"].as_str(), p["name"].as_str())) {
                None => None,
                Some((Some(app), Some(name))) if [app, name].iter().all(|s| s.chars().count() <= 200 && s.chars().any(char::is_alphanumeric)) => {
                    Some(crate::guard::Place { app: app.into(), name: name.into() })
                }
                _ => return json!({"error": "place is the app and the name of the person or the channel, each a text"}),
            };
            // Checked and claimed under one lock: two connections at once
            // can't both get through.
            let mut last = LAST_TASK.lock();
            if let Some(why) = busy(shared, *last) {
                log::info!("bridge: run_task refused: {why}");
                return json!({"error": why});
            }
            let done = APP_TASKS_DONE.load(std::sync::atomic::Ordering::SeqCst);
            *last = Some((std::time::Instant::now(), done));
            drop(last);
            shared.push_feed(crate::shared::FeedKind::System, format!("From another app: {}", crate::place::told(&text)));
            *shared.placed.lock() = exact.map(|_| crate::place::Placed::No);
            *shared.window.lock() = None;
            *shared.ended.lock() = None;
            *shared.outcome.lock() = None;
            *shared.background.lock() = background;
            shared.private_task.store(private, std::sync::atomic::Ordering::SeqCst);
            *shared.needs.lock() = None;
            *shared.sent.lock() = None;
            shared.acted.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = agent.send(AgentCmd::FromApp(text, exact.map(|e| crate::place::Exact(e.into())), place));
            let mut reply = json!({"ok": true, "note": "started; poll skydive_status", "done": done});
            if exact.is_some() {
                reply["exact"] = json!(true);
            }
            reply
        }
        // One line of what just happened on this Mac (a window came in front, a file was saved), from an app
        // that watches it. Nothing runs: the next model turn reads it.
        "note" => {
            shared.note(req.get("text").and_then(Value::as_str).unwrap_or(""));
            json!({"ok": true})
        }
        "status" => {
            let ui = shared.ui.lock();
            let feed: Vec<Value> = ui
                .feed
                .iter()
                .rev()
                .take(12)
                .rev()
                .map(|f| json!({"kind": format!("{:?}", f.kind), "text": f.text}))
                .collect();
            let notices: Vec<Value> = ui.notices.iter().map(|n| json!({"id": notice_id(n), "text": n})).collect();
            drop(ui);
            let status = shared.status();
            let review = match &status {
                Status::Review(r) => json!({"id": r.id.to_string(), "short": short(shared, r), "what": r.description, "why": r.reason, "waits": r.waits, "cut": crate::guard::cut(&r.description), "no_way_back": r.reason.ends_with(crate::guard::NO_WAY_BACK)}),
                _ => Value::Null,
            };
            let mut review = review;
            if let Status::Review(r) = &status {
                // Who asks it: once it is `osd`, Gnomon draws nothing for it.
                review["asker"] = json!(if shared.asks_itself(r) { "osd" } else { "gnomon" });
                let card = shared.card.lock();
                if card.0 == r.id && !card.1.is_null() {
                    review["card"] = card.1.clone();
                }
            }
            let mut reply = json!({
                "status": format!("{status:?}"),
                "review": review,
                "working": shared.running.load(std::sync::atomic::Ordering::SeqCst),
                "paused": matches!(status, Status::Paused),
                "done": APP_TASKS_DONE.load(std::sync::atomic::Ordering::SeqCst),
                "feed": feed,
                "notices": notices
            });
            reply["mode"] = json!(if crate::ax::background().is_some() { "background" } else { "drive" });
            if reply["working"] == true {
                reply["task"] = json!(task_id(shared));
            }
            if let Some(h) = shared.halt.lock().as_ref() {
                (reply["halted"], reply["stop_n"]) = (json!(h.stopped()), json!(h.n()));
            }
            if shared.waits_for_typing.load(std::sync::atomic::Ordering::SeqCst) {
                reply["waits_for"] = json!("typing");
            }
            if reply["paused"] == true {
                // `app`: the owner works in the app of a task in the background.
                // `drive`: it needs the owner's pointer and keys, and waits for their yes or no.
                let hands = if shared.needs_drive.load(std::sync::atomic::Ordering::SeqCst) {
                    "drive"
                } else if reply["mode"] == "background" {
                    "app"
                } else {
                    "mouse"
                };
                reply["paused_why"] = json!(if shared.voice_paused.load(std::sync::atomic::Ordering::SeqCst) { "voice" } else { hands });
            }
            if let Some(placed) = *shared.placed.lock() {
                reply["placed"] = json!(placed.ok());
                if let Some(note) = placed.note() {
                    reply["placed_note"] = json!(note);
                }
            }
            reply["acted"] = json!(shared.acted.load(std::sync::atomic::Ordering::SeqCst));
            if let Some(ended) = *shared.ended.lock() {
                reply["ended"] = json!(ended);
                // “done” alone says only that it was not stopped.
                if ended == "done" {
                    reply["outcome"] = json!(shared.outcome.lock().unwrap_or("talked"));
                }
            }
            if let Some(needs) = *shared.needs.lock() {
                reply["needs"] = json!(needs);
            }
            // Missing when nothing says it: then the other app must not say “not sent”. Refused before a text went in is a no.
            match shared.sent.lock().or(shared.needs.lock().map(|_| Sent::No)) {
                Some(Sent::Yes) => reply["sent"] = json!(true),
                Some(Sent::No) => reply["sent"] = json!(false),
                Some(Sent::Maybe) | None => {}
            }
            if let Some((id, bundle)) = shared.window.lock().as_ref() {
                reply["window"] = json!({"id": id, "bundle": bundle, "private": shared.private.load(std::sync::atomic::Ordering::SeqCst)});
            }
            reply
        }
        // The user's answer to the review on screen, given in the asking app. It names the review it answers (`what`
        // from `status`): a late yes never approves another step, for no two reviews have the same words. Not an MCP
        // tool: a model can't call it.
        "review" => answer(shared, agent, req, false),
        // The owner closed it on Gnomon's card.
        "notice_seen" => {
            shared.ui.lock().notices.retain(|n| req["id"].as_str() != Some(&*notice_id(n)));
            json!({"ok": true})
        }
        "stop" => {
            shared.request_stop();
            let _ = agent.send(AgentCmd::Stop);
            json!({"ok": true})
        }
        "observe" => match crate::capture::grab_main() {
            Ok(mut img) => {
                crate::capture::private::cover(&mut img);
                if shared.config.read().privacy.private_mode {
                    crate::capture::private::mask(&mut img);
                }
                let f = crate::capture::encode_frame(&img, 1280, 80);
                json!({"jpeg": base64::engine::general_purpose::STANDARD.encode(&f.jpeg[..]), "width": f.width, "height": f.height})
            }
            Err(e) => json!({"error": format!("no screenshot: {e:#}")}),
        },
        "find" => {
            let target = req.get("target").and_then(Value::as_str).unwrap_or("");
            if crate::ax::target_words(target).is_empty() {
                return json!({"error": "give the target's label"});
            }
            if crate::ax::screen_key(None).is_some_and(|w| crate::guard::is_private(&w)) {
                return json!({"found": null, "note": "a private window is in front, and only the user sees it"});
            }
            // The front window: the one under the middle of the main display.
            let (w, h) = {
                use enigo::Mouse;
                enigo::Enigo::new(&enigo::Settings::default()).ok().and_then(|e| e.main_display().ok()).unwrap_or((1440, 900))
            };
            let middle = (w as f64 / 2.0, h as f64 / 2.0);
            let found = crate::ax::labelled_near(middle, 0.0, target);
            match crate::ax::decide(middle, target, None, &found) {
                crate::ax::Check::Moved { to, .. } | crate::ax::Check::Hit(to) => {
                    let (x, y) = to.center();
                    json!({"found": to.describe(), "x": x.round(), "y": y.round(), "frame": [to.frame.0, to.frame.1, to.frame.2, to.frame.3]})
                }
                _ => json!({"found": null, "note": format!("nothing named \u{201c}{target}\u{201d} in the front window")}),
            }
        }
        // Held until the done count passes `after` (the count `run_task` gave), then the status: the caller learns
        // the end at once, with no polling. With `review` (the `what` of the question it knows of, "" for none) it is
        // answered too when another question waits for the owner, or that one is gone.
        "wait" => {
            let after = req.get("after").and_then(Value::as_u64).unwrap_or(0);
            let known = req.get("review").and_then(Value::as_str);
            let asks = || match shared.status() {
                Status::Review(r) if r.waits => r.description,
                _ => String::new(),
            };
            let began = std::time::Instant::now();
            while APP_TASKS_DONE.load(std::sync::atomic::Ordering::SeqCst) <= after && began.elapsed() < WAIT_MAX && known.is_none_or(|k| k == asks()) {
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            handle(shared, agent, &json!({"op": "status"}))
        }
        "probe_look" | "probe_act" => probe(shared, agent, req),
        _ => json!({"error": format!("unknown op {op:?}")}),
    }
}

/// The longest a probe waits for the agent (a reviewed action counts down first).
const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A test request run by the agent itself (`agent/probe.rs`), only with `[behavior] probe` on and no task running.
fn probe(shared: &Shared, agent: &Sender<AgentCmd>, req: &Value) -> Value {
    if !shared.config.read().behavior.probe {
        return json!({"error": "probe ops are off: set probe = true under [behavior] in the config"});
    }
    // A task handed over but not picked up yet is behind this request in the agent's queue, so only a running one counts.
    if let Some(why) = busy(shared, None) {
        return json!({"error": why});
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    if agent.send(AgentCmd::Probe(req.clone(), tx)).is_err() {
        return json!({"error": "the agent is not running"});
    }
    rx.recv_timeout(PROBE_WAIT).unwrap_or_else(|_| json!({"error": "the agent did not answer the probe in time"}))
}

/// An MCP tool call as a bridge request.
pub fn request_for(tool: &str, args: &Value) -> Option<Value> {
    let op = tool.strip_prefix("skydive_")?;
    let mut req = json!({"op": if op == "run_task" { "run_task" } else { op }});
    for k in ["text", "target"] {
        if let Some(v) = args.get(k) {
            req[k] = v.clone();
        }
    }
    matches!(op, "run_task" | "status" | "stop" | "observe" | "find").then_some(req)
}

/// A bridge answer as MCP tool content.
pub fn content_for(answer: &Value) -> Value {
    let is_error = answer.get("error").is_some();
    let content = match answer.get("jpeg").and_then(Value::as_str) {
        Some(b64) => json!([{"type": "image", "data": b64, "mimeType": "image/jpeg"},
                            {"type": "text", "text": format!("{}x{}", answer["width"], answer["height"])}]),
        None => json!([{"type": "text", "text": answer.to_string()}]),
    };
    json!({"content": content, "isError": is_error})
}

/// `open-skydive --mcp`: an MCP server on stdin/stdout.
#[cfg(unix)]
pub fn serve_stdio() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(reply) = mcp_reply(&msg, &mut ask_app) {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn serve_stdio() -> anyhow::Result<()> {
    anyhow::bail!("--mcp needs Unix sockets")
}

/// Says whether the program at the other end is the one that is meant.
#[cfg(unix)]
pub type Known = fn(&crate::signer::Token) -> bool;
#[cfg(not(unix))]
pub type Known = fn(&()) -> bool;
#[cfg(unix)]
pub const DOCKLANE: Known = crate::signer::docklane;
#[cfg(not(unix))]
pub const DOCKLANE: Known = |_| false;

/// One request to the app that listens at `path` and its one-line answer. Given up after `wait` (twice that at most).
/// `ready`: the longest that app takes to say `{"event":"ready"}` first (one that does not is asked all the same), and
/// the check that it is that app, before its first word and again before ours.
#[cfg(unix)]
pub fn ask_socket(path: &std::path::Path, req: &Value, ready: Option<(std::time::Duration, Known)>, wait: std::time::Duration) -> anyhow::Result<Value> {
    let mut s = std::os::unix::net::UnixStream::connect(path)?;
    if let Some((ready, known)) = ready {
        let who = crate::signer::token(&s).filter(known);
        anyhow::ensure!(who.is_some(), "another program listens there");
        let said = read_answer(&mut s, ready);
        anyhow::ensure!(crate::signer::token(&s) == who && who.as_ref().is_some_and(known), "another program listens there now");
        match said {
            // It let us in, or it is an older one that waits for us.
            Ok(said) if said["event"] == "ready" => {}
            Ok(no) => return Ok(no),
            Err(e) => log::debug!("no ready line: {e}"),
        }
    }
    s.set_write_timeout(Some(wait))?;
    s.write_all(format!("{req}\n").as_bytes())?;
    read_answer(&mut s, wait)
}

#[cfg(unix)]
fn read_answer(s: &mut std::os::unix::net::UnixStream, wait: std::time::Duration) -> anyhow::Result<Value> {
    use std::io::Read;
    let began = std::time::Instant::now();
    s.set_read_timeout(Some(wait))?;
    let (mut line, mut buf) = (Vec::new(), [0; 16 * 1024]);
    while !line.ends_with(b"\n") {
        anyhow::ensure!(began.elapsed() < wait, "no whole answer in time");
        match s.read(&mut buf)? {
            0 => break,
            n => line.extend_from_slice(&buf[..n]),
        }
    }
    Ok(serde_json::from_slice(&line)?)
}

#[cfg(not(unix))]
pub fn ask_socket(_: &std::path::Path, _: &Value, _: Option<(std::time::Duration, Known)>, _: std::time::Duration) -> anyhow::Result<Value> {
    anyhow::bail!("needs Unix sockets")
}

#[cfg(unix)]
fn ask_app(req: &Value) -> Value {
    ask_socket(&socket_path(), req, None, std::time::Duration::from_secs(20)).unwrap_or_else(|e| json!({"error": format!("Open Skydive isn't reachable (is the app running?): {e}")}))
}

/// The answer to one MCP message (None for notifications).
pub fn mcp_reply(msg: &Value, ask: &mut dyn FnMut(&Value) -> Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg.pointer("/params/protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "open-skydive", "version": env!("CARGO_PKG_VERSION")}
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
            let args = msg.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            match request_for(name, &args) {
                Some(req) => content_for(&ask(&req)),
                None => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": format!("unknown tool {name}")}})),
            }
        }
        _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that start a task share `LAST_TASK` and the done count: one at a time, each after the last one's task ended.
    static TASKS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    fn ended() {
        APP_TASKS_DONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn one_agent_acts_at_a_time() {
        use std::sync::atomic::Ordering::SeqCst;
        let _one = TASKS.lock();
        ended();
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let task = json!({"op": "run_task", "text": "open LinkedIn"});

        shared.live.store(true, SeqCst);
        let r = handle(&shared, &tx, &task);
        assert!(r["error"].as_str().unwrap().contains("live call"), "{r}");
        shared.live.store(false, SeqCst);
        shared.running.store(true, SeqCst);
        let r = handle(&shared, &tx, &task);
        assert!(r["error"].as_str().unwrap().contains("already doing a task"), "{r}");
        assert!(rx.try_recv().is_err(), "nothing reaches the agent while it is busy");

        shared.running.store(false, SeqCst);
        assert_eq!(handle(&shared, &tx, &task)["ok"], true);
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::FromApp(t, None, None)) if t == "open LinkedIn"));
        // Handed over but not picked up yet: a second one waits.
        assert!(handle(&shared, &tx, &task)["error"].is_string());
        // Stop always goes through.
        shared.live.store(true, SeqCst);
        assert_eq!(handle(&shared, &tx, &json!({"op": "stop"}))["ok"], true);
        assert!(shared.stopped_by.lock().ends_with("bridge.rs"));
    }

    #[test]
    fn an_exact_text_is_taken_apart_from_the_task_and_its_end_is_told() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let _one = TASKS.lock();
        let run = |req: Value| {
            ended();
            handle(&shared, &tx, &req)
        };
        let status = || handle(&shared, &tx, &json!({"op": "status"}));
        let text = "Hi Mira,\n\n\"BOX-484\" is done:\n- the lid\n- the \\ hinge\n";
        assert!(status().get("placed").is_none());
        // Said like an instant command: with a text to put in it is still a task.
        let r = run(json!({"op": "run_task", "text": "draft it for Mira Bakker", "said": "open Slack", "exact": text}));
        assert_eq!((&r["ok"], &r["exact"]), (&json!(true), &json!(true)), "{r}");
        let Ok(AgentCmd::FromApp(task, Some(exact), None)) = rx.try_recv() else { panic!("no task with its text") };
        assert_eq!(exact.0, text);
        assert!(task.starts_with("open Slack\n(draft it for Mira Bakker)\n") && !task.contains("hinge"), "{task}");
        assert!(shared.ui.lock().feed.iter().all(|f| !f.text.contains("Hi Mira")), "{:?}", shared.ui.lock().feed);
        assert_eq!(status()["placed"], false, "not before it is read back");
        use crate::place::Placed;
        for (is, placed, note) in [(Placed::Quotes, false, true), (Placed::Among, true, true), (Placed::Alone, true, false)] {
            *shared.placed.lock() = Some(is);
            let s = status();
            assert_eq!((&s["placed"], s.get("placed_note").is_some()), (&json!(placed), note), "{is:?}");
        }
        assert_eq!(handle(&shared, &tx, &json!({"op": "wait", "after": 0}))["placed"], true);

        for bad in [json!(""), json!(" \n"), json!(7), json!(["a"]), json!("a\u{0}b"), json!("\u{1b}[A"), json!("x".repeat(4001))] {
            let r = run(json!({"op": "run_task", "text": "draft it", "exact": bad}));
            assert!(r["error"].is_string() && r.get("exact").is_none(), "{bad}: {r}");
        }
        assert!(rx.try_recv().is_err(), "a bad text starts nothing");
        assert!(run(json!({"op": "run_task", "text": "draft it", "exact": "\u{e9}".repeat(4000)}))["exact"] == true);

        let r = run(json!({"op": "run_task", "text": "open LinkedIn"}));
        assert!(r["ok"] == true && r.get("exact").is_none(), "{r}");
        assert!(status().get("placed").is_none(), "the next task has no text");
    }

    #[test]
    fn a_private_task_needs_a_model_on_this_mac() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let _one = TASKS.lock();
        let run = |url: &str, private: Value| {
            ended();
            shared.config.write().model.base_url = url.into();
            let r = handle(&shared, &tx, &json!({"op": "run_task", "text": "open LinkedIn", "private": private}));
            (r["ok"] == true, rx.try_recv().is_ok(), shared.private_task.load(std::sync::atomic::Ordering::SeqCst))
        };
        let (here, away) = ("http://127.0.0.1:8769/v1", "https://api.example/v1");
        assert_eq!(run(here, json!(true)), (true, true, true));
        assert_eq!(run(away, json!(false)), (true, true, false));
        assert_eq!(run(away, Value::Null), (true, true, false));
        for (url, private) in [(away, json!(true)), (here, json!("yes")), (here, json!(1))] {
            assert_eq!(run(url, private.clone()), (false, false, false), "{url} {private}");
        }
    }

    #[test]
    fn a_task_is_refused_after_the_hard_stop_and_gnomon_hears_who_did_it() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let _one = TASKS.lock();
        let run = || {
            ended();
            handle(&shared, &tx, &json!({"op": "run_task", "text": "open LinkedIn"}))
        };
        let said = |n: u64, state: &str, by: &str, app: bool| stop_state(&shared, &json!({"op": "face", "n": n, "state": state, "by": by, "since_start": 7200}), app, app);
        // Switched off, as for an older Gnomon.
        assert!(run()["ok"] == true && rx.try_recv().is_ok() && said(1, "stopped", "", true) == json!({"ok": true}));
        *shared.halt.lock() = Some(crate::halt::Halt::new(true, false));
        assert!(run()["halted"] == true && rx.try_recv().is_err(), "before its first word");
        assert_eq!(said(12, "free", "", true)["state"], "free");
        assert!(run()["ok"] == true && rx.try_recv().is_ok());
        assert_eq!(shared.halt_now("com.example.puzzlebox-studio"), Some(13));
        assert!(run()["halted"] == true && rx.try_recv().is_err());
        let status = handle(&shared, &tx, &json!({"op": "status"}));
        assert!(status["halted"] == true && status["stop_n"] == 13, "{status}");
        let r = said(12, "free", "finger", true);
        assert!(r["error"] == "old" && r["n"] == 13 && r["halt_by"] == "com.example.puzzlebox-studio" && r["halts"] == 1, "{r}");
        assert_eq!(said(14, "free", "finger", false)["error"], "finger", "its service has no card");
        assert_eq!(said(14, "free", "finger", true)["state"], "free");
        assert_eq!(said(15, "stopped", "", false)["state"], "stopped", "a stop counts from the service too");
        // Stopped and allowed again while a step still ran: that task ends all the same.
        shared.stop.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(said(16, "free", "finger", true)["state"], "free");
        shared.running.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!shared.stop_requested());
        said(17, "stopped", "", true);
        assert!(said(18, "free", "finger", true)["state"] == "free" && shared.stop_requested());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_task_drives_unless_it_is_asked_to_work_in_the_background() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let _one = TASKS.lock();
        let run = |more: Value| {
            ended();
            let mut req = json!({"op": "run_task", "text": "open LinkedIn"});
            req.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            handle(&shared, &tx, &req)
        };
        for (more, is) in [
            (json!({"mode": "background", "window": 412}), Some(Some(412))),
            (json!({}), None),
            (json!({"mode": "background"}), Some(None)),
            (json!({"mode": "drive"}), None),
        ] {
            assert_eq!(run(more.clone())["ok"], true, "{more}");
            assert!(*shared.background.lock() == is && rx.try_recv().is_ok(), "{more}");
        }
        // Closed in the owner's app, and that is said, also with a window.
        for window in [None, Some(&json!(412))] {
            assert_eq!(mode_of(Some(&json!("background")), window, false), Err("background is closed in this version: use drive"));
        }
        assert_eq!((mode_of(None, None, false), mode_of(Some(&json!("drive")), None, false)), (Ok(None), Ok(None)));
        // What is not understood never becomes Drive.
        for bad in [json!({"mode": "Background"}), json!({"mode": 1}), json!({"mode": "background", "window": "412"}), json!({"mode": "background", "window": -1})] {
            assert!(run(bad.clone())["error"].is_string() && rx.try_recv().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_place_of_a_text_is_taken_and_what_a_task_misses_is_told() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let _one = TASKS.lock();
        let run = |place: Value| {
            ended();
            handle(&shared, &tx, &json!({"op": "run_task", "text": "put it there", "place": place}))
        };
        let status = || handle(&shared, &tx, &json!({"op": "status"}));
        *shared.needs.lock() = Some(crate::guard::WHERE);
        assert!(status()["needs"] == "place" && status()["sent"] == false);
        *shared.sent.lock() = Some(Sent::Maybe);
        assert!(status().get("sent").is_none(), "no one knows");
        *shared.sent.lock() = Some(Sent::Yes);
        assert_eq!(status()["sent"], true);
        assert_eq!(run(json!({"app": "Slack", "name": "Mira Bakker"}))["ok"], true);
        assert!(status().get("needs").is_none() && status().get("sent").is_none(), "another task");
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::FromApp(_, None, Some(p))) if (&*p.app, &*p.name) == ("Slack", "Mira Bakker")));
        assert!(run(Value::Null)["ok"] == true && matches!(rx.try_recv(), Ok(AgentCmd::FromApp(_, None, None))));
        for bad in [json!("Slack"), json!({"app": "Slack"}), json!({"app": "Slack", "name": " - "}), json!({"app": 1, "name": "Mira"}), json!({"app": "Slack", "name": "x".repeat(201)})] {
            assert!(run(bad.clone())["error"].is_string() && rx.try_recv().is_err(), "{bad}");
        }
        // No model of another program fills it.
        assert!(request_for("skydive_run_task", &json!({"text": "x", "place": {"app": "Slack", "name": "Mira"}})).unwrap().get("place").is_none());
    }

    #[test]
    fn the_window_a_task_works_in_is_told_while_it_runs_and_when_it_has_ended() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let status = || handle(&shared, &tx, &json!({"op": "status"}));
        let run = || handle(&shared, &tx, &json!({"op": "run_task", "text": "open LinkedIn"}))["done"].clone();
        let _one = TASKS.lock();
        ended();
        for id in [Some(412), None] {
            let after = run();
            assert!(status().get("window").is_none(), "handed over: the last task's window is not this one's");
            shared.run_begins();
            let gnomon = || shared.works_in(Some((Some(7), "dev.sundial-rust.gnomon".into())));
            gnomon();
            assert!(status().get("window").is_none(), "not known yet");
            shared.works_in(Some((id, "com.example.studio".into())));
            gnomon();
            let window = json!({"id": id, "bundle": "com.example.studio", "private": false});
            assert_eq!(status()["window"], window);
            // As the agent ends a task: nothing runs any more, then it counts as done, and only then `wait` answers.
            shared.running.store(false, std::sync::atomic::Ordering::SeqCst);
            ended();
            let r = handle(&shared, &tx, &json!({"op": "wait", "after": after}));
            assert_eq!((&r["window"], &r["working"]), (&window, &json!(false)));
        }
        // How it ended, only when it has: a stop counts first, and what was said before stays.
        let ended = |stop: bool, said, failed| {
            shared.run_begins();
            assert!(status().get("ended").is_none(), "it runs");
            *shared.ended.lock() = said;
            shared.stop.store(stop, std::sync::atomic::Ordering::SeqCst);
            shared.run_ends(failed);
            shared.stop.store(false, std::sync::atomic::Ordering::SeqCst);
            status()["ended"].clone()
        };
        assert_eq!([ended(false, None, false), ended(false, None, true), ended(false, Some("limit"), false), ended(true, Some("limit"), true)], ["done", "error", "limit", "stopped"]);
        // What it came to, only beside “done”.
        assert!(status().get("outcome").is_none());
        assert_eq!((ended(false, None, false), status()["outcome"].clone()), (json!("done"), json!("talked")));
        *shared.outcome.lock() = Some("asked");
        assert_eq!(status()["outcome"], "asked");
        assert_eq!((ended(false, None, false), status()["outcome"].clone()), (json!("done"), json!("talked")), "the next task");
        // A run of the owner's own, or a live call, that has no window yet.
        shared.run_begins();
        assert!(status().get("window").is_none());
    }

    #[test]
    fn a_review_is_answered_only_by_the_words_it_shows() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let answer = |what: &str, allow: bool| handle(&shared, &tx, &json!({"op": "review", "what": what, "allow": allow}));
        let now = std::time::Instant::now();
        let read = now - std::time::Duration::from_secs(2);
        let ask = |id: u64, what: &str, started| {
            shared.set_status(Status::Review(crate::shared::Review {
                id,
                description: what.into(),
                reason: "sends a message".into(),
                started,
                duration: std::time::Duration::ZERO,
                waits: true,
            }))
        };
        assert!(answer("Click Send", true)["error"].is_string(), "nothing waits");
        ask(7, "Click Send", read);
        assert_eq!(handle(&shared, &tx, &json!({"op": "status"}))["review"], json!({"id": "7", "short": "Click Send", "what": "Click Send", "why": "sends a message", "waits": true, "cut": false, "no_way_back": false, "asker": "osd"}));
        // Its parts go with their own question only.
        for (id, there) in [(6, false), (7, true)] {
            *shared.card.lock() = (id, json!({"act": "send"}));
            assert_eq!(handle(&shared, &tx, &json!({"op": "status"}))["review"].get("card").is_some(), there);
        }
        let named = |id: &str| handle(&shared, &tx, &json!({"op": "review", "id": id, "what": "Click Send", "allow": false}));
        assert!(named("6")["error"].is_string() && rx.try_recv().is_err(), "the same words, another question");
        assert!(named("7")["ok"] == true && matches!(rx.try_recv(), Ok(AgentCmd::CancelReview(7))));
        assert!(answer("Click Delete", true)["error"].is_string(), "a yes to another review");
        assert!(handle(&shared, &tx, &json!({"op": "review", "what": "Click Send"}))["error"].is_string(), "no answer in it");
        assert!(rx.try_recv().is_err(), "nothing reached the agent");
        assert_eq!(answer("Click Send", true), if cfg!(target_os = "macos") { json!({"ok": true, "touch": true}) } else { json!({"ok": true}) });
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::ApproveReview(7))));
        assert_eq!(answer("Click Send", false), json!({"ok": true}), "a no needs no finger");
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::CancelReview(7))));

        // The next click on Send is another question, with its own words (`Agent::review`): a late yes is not for it.
        ask(8, "Click Send (2)", read);
        assert!(answer("Click Send", true)["error"].is_string() && rx.try_recv().is_err(), "nothing reached the agent");
        assert_eq!(answer("Click Send (2)", true)["ok"], true);
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::ApproveReview(8))));

        // `wait` tells of a question that the caller does not know, and of one that is gone; without `review` it holds on.
        let _one = TASKS.lock();
        let after = APP_TASKS_DONE.load(std::sync::atomic::Ordering::SeqCst);
        let wait = |known: &str| handle(&shared, &tx, &json!({"op": "wait", "after": after, "review": known}));
        assert_eq!(wait("")["review"]["what"], "Click Send (2)");
        assert_eq!(wait("Click Send")["review"]["what"], "Click Send (2)");
        std::thread::scope(|s| {
            let holds = s.spawn(|| wait("Click Send (2)"));
            std::thread::sleep(std::time::Duration::from_millis(150));
            let old = s.spawn(|| handle(&shared, &tx, &json!({"op": "wait", "after": after})));
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(!holds.is_finished(), "it knows this one");
            shared.set_status(Status::Thinking);
            assert_eq!(holds.join().unwrap()["review"], Value::Null);
            let held = !old.is_finished();
            ended();
            assert!(held && old.join().unwrap()["done"].as_u64() > Some(after), "only the end of the task");
        });

        // A yes in the first moment is one to something else; a no always counts.
        ask(9, "Click Pay", std::time::Instant::now());
        assert_eq!(answer("Click Pay", true), json!({"error": crate::shared::TOO_SOON}));
        assert!(rx.try_recv().is_err(), "nothing reached the agent");
        assert_eq!(answer("Click Pay", false)["ok"], true);
        assert!(request_for("skydive_review", &json!({})).is_none(), "no model can approve");
    }

    /// “Click Send” waits for the owner.
    #[cfg(unix)]
    fn asking() -> Arc<Shared> {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        shared.set_status(Status::Review(crate::shared::Review {
            id: 7,
            description: "Click Send".into(),
            reason: "sends a message".into(),
            started: std::time::Instant::now() - std::time::Duration::from_secs(4),
            duration: std::time::Duration::ZERO,
            waits: true,
        }));
        shared
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_that_turns_into_another_one_after_hello_gives_no_yes() {
        let path = std::env::temp_dir().join(format!("osd-hello-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        const PROGRAM: &str = r#"zmodload zsh/net/socket; zsocket $1; f=$REPLY
            print -r -u $f '{"op":"hello"}'; read -r -u $f a; w=${${a#*\"word\":\"}%%\"*}; [[ $2 == wrong ]] && w=x
            print -r -u $f '{"op":"review","what":"Click Send","allow":true,"word":"'$w'"}'
            [[ $2 == turns ]] && exec /bin/sleep 1 <&$f
            sleep 1; :"#; // Without the colon zsh turns into its last command.
        let yes = |how: &str| {
            let (tx, rx) = crossbeam_channel::unbounded();
            let mut program = std::process::Command::new("/bin/zsh").args(["-f", "-c", PROGRAM, "zsh"]).arg(&path).arg(how).spawn().unwrap();
            // The signature is good by the time it is read.
            serve(listener.accept().unwrap().0, &asking(), &tx, |_, _| {
                std::thread::sleep(std::time::Duration::from_millis(400));
                true
            });
            program.wait().unwrap();
            rx.try_recv().is_ok()
        };
        assert_eq!([yes("stays"), yes("turns"), yes("wrong")], [true, false, false]);
        std::fs::remove_file(&path).unwrap();
    }

    /// The answer to a yes on a new connection, with `hello` first or not, and with `behind` right after its line.
    #[cfg(unix)]
    fn yes_line(shared: &Shared, tx: &Sender<AgentCmd>, may: fn(&crate::signer::Token, bool) -> bool, hello: bool, behind: &str) -> Value {
        let (mut here, there) = std::os::unix::net::UnixStream::pair().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| serve(there, shared, tx, may));
            let mut answers = BufReader::new(here.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
            let mut yes = json!({"op": "review", "what": "Click Send", "allow": true});
            if hello {
                writeln!(here, "{}", json!({"op": "hello"})).unwrap();
                yes["word"] = answers.next().unwrap()["word"].clone();
            }
            here.write_all(format!("{yes}\n{behind}").as_bytes()).unwrap();
            here.shutdown(std::net::Shutdown::Write).unwrap();
            answers.next().unwrap()
        })
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_yes_counts_only_after_hello_and_with_no_line_behind_it() {
        let (tx, rx) = crossbeam_channel::unbounded();
        for (hello, behind) in [(true, "a line of Gnomon's log\n"), (true, "half a li"), (false, "")] {
            assert_eq!(yes_line(&asking(), &tx, |_, _| true, hello, behind), json!({"error": NOT_GNOMON}), "{hello} {behind}");
            assert!(rx.try_recv().is_err(), "{hello} {behind}");
        }
        assert_eq!(yes_line(&asking(), &tx, |_, _| true, true, "")["ok"], true);
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::ApproveReview(7))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn our_card_is_gone_only_while_gnomon_shows_the_same() {
        let shared = asking();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (mut here, there) = std::os::unix::net::UnixStream::pair().unwrap();
        std::thread::scope(|s| {
            // Gnomon's service gives no yes and starts nothing.
            let serves = s.spawn(|| serve(there, &shared, &tx, |_, yes| !yes));
            let mut answers = BufReader::new(here.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
            let mut says = |line: Value| {
                writeln!(here, "{line}").unwrap();
                answers.next().unwrap()
            };
            assert!(says(json!({"op": "face", "review": "7"}))["error"].is_string() && !shared.faced(), "no hello");
            let word = says(json!({"op": "hello"}))["word"].clone();
            says(json!({"op": "face", "word": word}));
            assert!(!shared.faced(), "a question that is not on its card");
            says(json!({"op": "face", "word": word, "review": "7"}));
            assert!(!shared.faced(), "ours asks it now, to its end");
            assert_eq!(says(json!({"op": "status"}))["review"]["asker"], "osd");
            if let Status::Review(r) = shared.status() {
                shared.set_status(Status::Review(crate::shared::Review { id: 8, started: std::time::Instant::now(), ..r }));
            }
            assert!(shared.faced(), "a new one can still come on it");
            assert_eq!(says(json!({"op": "status"}))["review"]["asker"], "gnomon");
            shared.set_status(Status::Paused);
            assert!(says(json!({"op": "resume", "word": word, "task": "0"}))["error"].is_string() && rx.try_recv().is_err());
            shared.face.lock().as_mut().unwrap().0 -= std::time::Duration::from_secs(4);
            assert!(!shared.faced(), "it says nothing any more");
            says(json!({"op": "face", "word": word}));
            assert!(shared.faced());
            here.shutdown(std::net::Shutdown::Both).unwrap();
            serves.join().unwrap();
        });
        assert!(shared.faced(), "the connection is made again");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn our_finger_window_stays_away_until_gnomons_card_does_not_listen_for_some_seconds() {
        let shared = asking();
        let Status::Review(review) = shared.status() else { panic!() };
        let ask = |id, age: std::time::Duration| {
            let r = crate::shared::Review { id, started: std::time::Instant::now() - age, ..review.clone() };
            shared.set_status(Status::Review(r.clone()));
            r
        };
        let (new, old) = (std::time::Duration::ZERO, crate::shared::FACE_LASTS);
        // No Gnomon: ours asks at once.
        let r = ask(10, new);
        assert!(!shared.faced() && !shared.finger_there(&r));
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (mut here, there) = std::os::unix::net::UnixStream::pair().unwrap();
        std::thread::scope(|s| {
            let serves = s.spawn(|| serve(there, &shared, &tx, |_, _| true));
            let mut answers = BufReader::new(here.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
            let mut says = |line: Value| {
                writeln!(here, "{line}").unwrap();
                answers.next().unwrap()
            };
            let word = says(json!({"op": "hello"}))["word"].clone();
            // Gnomon runs and says nothing of its card yet: ours waits, and comes when that lasts.
            let r = ask(11, new);
            assert!(shared.faced() && shared.finger_there(&r));
            let r = ask(11, old);
            assert!(!shared.faced() && !shared.finger_there(&r));
            let mut card = |r: &crate::shared::Review, finger: bool| {
                assert_eq!(says(json!({"op": "face", "word": word, "review": r.id.to_string(), "finger": finger}))["ok"], true);
                (shared.faced(), shared.finger_there(r))
            };
            assert_eq!(card(&r, true), (false, false), "it comes too late: the question does not change hands twice");
            let r = ask(12, old);
            // Something lies over it for a moment, or the slip opens and the card moves into it.
            assert_eq!([true, false, false, true, false].map(|f| card(&r, f)), [(true, true); 5]);
            std::thread::sleep(crate::shared::FACE_LASTS);
            card(&ask(13, new), false);
            let r = ask(13, old);
            assert_eq!(card(&r, false), (true, false), "it shows it and can not take the finger");
            assert_eq!(card(&r, true), (false, false), "then ours has it");
            card(&ask(14, old), true);
            here.shutdown(std::net::Shutdown::Both).unwrap();
            serves.join().unwrap();
        });
        let r = ask(14, old);
        assert!(shared.finger_there(&r) && shared.faced(), "the connection is made again");
        shared.face.lock().as_mut().unwrap().0 -= crate::shared::FACE_LASTS;
        assert!(!shared.finger_there(&r) && !shared.faced(), "it is gone");
        // Gnomon gives a task: ours stays away from the first moment, with no word of its card yet.
        shared.gnomon_shows();
        let r = ask(15, new);
        assert!(shared.finger_there(&r) && shared.faced());
        shared.face.lock().as_mut().unwrap().0 -= crate::shared::FACE_LASTS;
        assert!(!shared.finger_there(&r) && !shared.faced(), "it never came");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_finger_on_gnomons_card_counts_only_for_the_question_that_stood_there() {
        // Its app, and its service, which may show the card and give no yes.
        for app in [true, false] {
            let shared = asking();
            let (tx, rx) = crossbeam_channel::unbounded();
            let (mut here, there) = std::os::unix::net::UnixStream::pair().unwrap();
            std::thread::scope(|s| {
                s.spawn(|| serve(there, &shared, &tx, if app { |_, _| true } else { |_, yes| !yes }));
                let mut answers = BufReader::new(here.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
                let mut says = |line: Value| {
                    writeln!(here, "{line}").unwrap();
                    answers.next().unwrap()
                };
                let hello = says(json!({"op": "hello"}));
                assert_eq!(hello["finger"], true, "Gnomon asks this before it shows such a card");
                assert!(hello["place"] == true && hello["sent"] == true, "and these before it sends a text for a chat");
                let word = hello["word"].clone();
                let finger = |id: &str| json!({"op": "review", "id": id, "what": "Click Send", "allow": true, "word": word, "by": "finger"});
                let face = |id: &str| json!({"op": "face", "review": id, "word": word, "finger": true});
                let mut refused = |line: Value, why: &str| assert!(says(line)["error"].is_string() && rx.try_recv().is_err(), "{app} {why}");
                refused(finger("7"), "it is on no card");
                says(face("6"));
                std::thread::sleep(crate::shared::SOON);
                says(face("7"));
                let mut refused = |line: Value, why: &str| assert!(says(line)["error"].is_string() && rx.try_recv().is_err(), "{app} {why}");
                refused(finger("7"), "just now on the card");
                std::thread::sleep(crate::shared::SOON);
                refused(finger("6"), "another question");
                assert!(rx.try_recv().is_err());
                assert_eq!(says(finger("7")), if app { json!({"ok": true}) } else { json!({"error": NOT_GNOMON}) });
                assert_eq!(matches!(rx.try_recv(), Ok(AgentCmd::FingerReview(7))), app);
                // The service tells of its own card, and goes: that of the app stays.
                let (mut other, far) = std::os::unix::net::UnixStream::pair().unwrap();
                let service = s.spawn(|| serve(far, &shared, &tx, |_, yes| !yes));
                let mut heard = BufReader::new(other.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
                writeln!(other, "{}", json!({"op": "hello"})).unwrap();
                let word = heard.next().unwrap()["word"].clone();
                writeln!(other, "{}", json!({"op": "face", "review": "7", "word": word})).unwrap();
                assert_eq!(heard.next().unwrap()["ok"], true);
                other.shutdown(std::net::Shutdown::Both).unwrap();
                service.join().unwrap();
                assert_eq!(shared.takes_finger(), app);
                here.shutdown(std::net::Shutdown::Both).unwrap();
            });
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_the_task_that_is_paused_goes_on_and_a_notice_closes_by_its_number() {
        let shared = asking();
        let (tx, rx) = crossbeam_channel::unbounded();
        shared.run_begins();
        let status = || handle(&shared, &tx, &json!({"op": "status"}));
        let id = status()["task"].clone();
        let go = |task: &Value| resume(&shared, &tx, &json!({"task": task}))["ok"] == true;
        assert!(!go(&id), "it is not paused");
        shared.set_status(Status::Paused);
        assert_eq!(status()["paused_why"], "mouse");
        assert!(!go(&json!("0")) && !go(&Value::Null) && rx.try_recv().is_err());
        assert!(go(&id) && matches!(rx.try_recv(), Ok(AgentCmd::Resume)));
        // “Go on” is no yes to the pointer and the keys, and that yes lets no paused task go on.
        let drive = |task: &Value, allow: Value| resume(&shared, &tx, &json!({"op": "drive", "task": task, "allow": allow}))["ok"] == true;
        assert!(!drive(&id, json!(true)) && rx.try_recv().is_err());
        shared.needs_drive.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(status()["paused_why"], "drive");
        assert!(!go(&id) && !drive(&json!("0"), json!(true)) && !drive(&id, Value::Null) && rx.try_recv().is_err());
        assert!(drive(&id, json!(true)) && matches!(rx.try_recv(), Ok(AgentCmd::Drive(true))));
        assert!(drive(&id, json!(false)) && matches!(rx.try_recv(), Ok(AgentCmd::Drive(false))));
        shared.needs_drive.store(false, std::sync::atomic::Ordering::SeqCst);
        shared.run_begins();
        assert!(!go(&id), "another task");

        shared.notice("The microphone is off");
        shared.notice("No permission");
        let first = status()["notices"][0].clone();
        assert_eq!(first["text"], "The microphone is off");
        handle(&shared, &tx, &json!({"op": "notice_seen", "id": first["id"]}));
        assert_eq!(status()["notices"].as_array().unwrap().len(), 1);
        assert_eq!(status()["notices"][0]["text"], "No permission");
    }

    #[cfg(unix)]
    #[test]
    fn a_connection_to_another_program_is_no_stdin_for_mcp() {
        use std::os::{fd::AsFd, unix::net::{UnixListener, UnixStream}};
        let path = std::env::temp_dir().join(format!("osd-dialled-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let there = UnixStream::connect(&path).unwrap();
        assert!(dialled(there.as_fd()) && dialled(listener.accept().unwrap().0.as_fd()), "both ends");
        let (pair, _other) = UnixStream::pair().unwrap();
        assert!(!dialled(pair.as_fd()) && !dialled(std::fs::File::open("/dev/null").unwrap().as_fd()));
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_gnomon_answers_a_question_for_the_owner() {
        use std::os::unix::net::UnixStream;
        let shared = asking();
        let (tx, rx) = crossbeam_channel::unbounded();
        // What each line gets, from a program that is Gnomon or not. The real check, on this test, says that it is not.
        let says = |may: fn(&crate::signer::Token, bool) -> bool, allow: bool| {
            let (mut here, there) = UnixStream::pair().unwrap();
            let review = json!({"op": "review", "what": "Click Send", "allow": allow});
            writeln!(here, "{review}").unwrap();
            here.shutdown(std::net::Shutdown::Write).unwrap();
            serve(there, &shared, &tx, may);
            BufReader::new(here).lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect::<Vec<Value>>()
        };
        for allow in [true, false] {
            let r = says(crate::signer::answers, allow);
            assert_eq!(r[0], json!({"error": NOT_GNOMON}));
            assert!(rx.try_recv().is_err(), "nothing reached the agent");
            assert_eq!(handle(&shared, &tx, &json!({"op": "status"}))["review"]["what"], "Click Send");
        }
        // Gnomon's service: only a no.
        assert_eq!(says(|_, yes| !yes, true)[0], json!({"error": NOT_GNOMON}));
        assert_eq!(says(|_, yes| !yes, false)[0], json!({"ok": true}));
        assert!(matches!(rx.try_recv(), Ok(AgentCmd::CancelReview(7))));
    }

    #[test]
    fn probe_ops_need_the_probe_setting_and_go_to_the_agent() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, rx) = crossbeam_channel::unbounded();
        let look = json!({"op": "probe_look"});
        let r = handle(&shared, &tx, &look);
        assert!(r["error"].as_str().unwrap().contains("probe = true"), "{r}");
        assert!(rx.try_recv().is_err(), "nothing reaches the agent with probe off");

        shared.config.write().behavior.probe = true;
        // A fake agent answers the one request it gets.
        let fake = std::thread::spawn(move || match rx.recv() {
            Ok(AgentCmd::Probe(req, answer)) => answer.send(json!({"ok": true, "op": req["op"]})).is_ok(),
            _ => false,
        });
        let r = handle(&shared, &tx, &look);
        assert_eq!(r, json!({"ok": true, "op": "probe_look"}));
        assert!(fake.join().unwrap());

        shared.running.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = handle(&shared, &tx, &json!({"op": "probe_act", "tool": "click", "args": {"id": 1}}));
        assert!(r["error"].as_str().unwrap().contains("already doing a task"), "{r}");
    }

    #[test]
    fn notes_wait_for_the_next_turn_oldest_first_and_a_repeat_is_kept_once() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, _rx) = crossbeam_channel::unbounded();
        for t in ["14:02 front: TextEdit", "14:02 front: TextEdit", "14:03  saved:\n a.png"] {
            assert_eq!(handle(&shared, &tx, &json!({"op": "note", "text": t}))["ok"], true);
        }
        assert_eq!(shared.take_notes().into_iter().map(|(_, l)| l).collect::<Vec<_>>(), ["14:02 front: TextEdit", "14:03 saved: a.png"]);
        assert!(shared.take_notes().is_empty());
    }

    #[test]
    fn the_users_own_words_win_over_a_task_that_drops_them() {
        assert_eq!(pick("open ~/Documents/Notes.app", "open Notes"), "open Notes", "instant as said");
        assert_eq!(pick("open https://www.youtube.com/results", "search YouTube for lofi"), "search YouTube for lofi", "instant as said");
        assert_eq!(pick("open https://en.wikipedia.org/wiki/Rust", "go to Wikipedia and look up Rust"), "open https://en.wikipedia.org/wiki/Rust");
        assert_eq!(pick("play spotify:track:0U9", "play the last song I listened to"), "play spotify:track:0U9");
        let book = "Open http://127.0.0.1:8794 in Chrome and click \"Next page\" until the end";
        assert_eq!(pick("open http://127.0.0.1:8794", book), format!("{book}\n({NOTE}open http://127.0.0.1:8794)"));
        assert_eq!(pick("open Calculator", "in Calculator, compute 12 times 7"), format!("in Calculator, compute 12 times 7\n({NOTE}open Calculator)"));
        assert_eq!(pick("open ~/a/order.txt in TextEdit", "add the total to that note"), format!("add the total to that note\n({NOTE}open ~/a/order.txt in TextEdit)"));
        assert_eq!(pick("open LinkedIn", ""), "open LinkedIn");
        assert_eq!(pick("", "open Notes"), "open Notes");
    }

    #[test]
    fn an_instant_task_ends_with_a_line_a_poller_can_read() {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.allow_other_apps = true;
        let shared = crate::shared::Shared::new(cfg);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let cmd = crate::instant::Cmd::Scroll(-5);
        crate::agent::report_instant(&shared, &cmd, Ok(()), true);
        let s = handle(&shared, &tx, &json!({"op": "status"}));
        assert_eq!(s["working"], false);
        let last = s["feed"].as_array().unwrap().last().unwrap();
        assert_eq!(last["kind"], "Assistant");
        assert!(last["text"].as_str().unwrap().contains(&cmd.describe()) && *shared.outcome.lock() == Some("done"), "{last}");
        // A failure is an Error line, not a silent end.
        crate::agent::report_instant(&shared, &cmd, Err(anyhow::anyhow!("no way")), true);
        let s = handle(&shared, &tx, &json!({"op": "status"}));
        assert_eq!(s["feed"].as_array().unwrap().last().unwrap()["kind"], "Error");
    }

    #[test]
    fn mcp_handshake_lists_the_tools() {
        let mut never = |_: &Value| -> Value { panic!("no app call expected") };
        let init = mcp_reply(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}), &mut never).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "open-skydive");
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert!(mcp_reply(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &mut never).is_none());
        let list = mcp_reply(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}), &mut never).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["skydive_run_task", "skydive_status", "skydive_stop", "skydive_observe", "skydive_find"]);
    }

    #[test]
    fn tool_calls_become_app_requests_and_answers_become_content() {
        let seen = std::cell::RefCell::new(Vec::new());
        let mut app = |req: &Value| -> Value {
            seen.borrow_mut().push(req.clone());
            json!({"ok": true})
        };
        let r = mcp_reply(
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "skydive_run_task", "arguments": {"text": "open LinkedIn"}}}),
            &mut app,
        )
        .unwrap();
        assert_eq!(seen.borrow()[0], json!({"op": "run_task", "text": "open LinkedIn"}));
        assert_eq!(r["result"]["isError"], false);
        let bad = mcp_reply(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "rm_rf"}}), &mut app).unwrap();
        assert!(bad.get("error").is_some());

        let img = content_for(&json!({"jpeg": "AAAA", "width": 1280, "height": 832}));
        assert_eq!(img["content"][0]["type"], "image");
        assert_eq!(img["content"][0]["mimeType"], "image/jpeg");
        let err = content_for(&json!({"error": "app not running"}));
        assert_eq!(err["isError"], true);
    }
}
