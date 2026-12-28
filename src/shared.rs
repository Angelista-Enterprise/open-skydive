//! State shared between the UI thread, the agent thread, the input watcher
//! and the voice pipeline.

use crate::config::Config;
use parking_lot::{Mutex, RwLock};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Receives microphone audio (samples, rate) as it is recorded.
pub type MicTap = crossbeam_channel::Sender<(Vec<f32>, u32)>;

/// What the agent is doing right now. Drives the status orb, the bar text
/// and the overlay.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Idle,
    /// Recording the microphone.
    Listening,
    /// Waiting for the model.
    Thinking,
    /// Executing an action; the text describes it ("Clicking Save").
    Acting(String),
    /// Waiting for the user to review a sensitive action.
    Review(Review),
    /// The user moved the mouse; the agent yields until resumed.
    Paused,
}

impl Status {
    pub fn is_active(&self) -> bool {
        !matches!(self, Status::Idle | Status::Listening)
    }
}

/// The number of a new question to the owner: a yes carries it, so that a late one never answers the next question. It
/// goes on from the clock, so a new run of the app gives none a second time.
pub fn next_review() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_max(chrono::Utc::now().timestamp_millis().max(0) as u64, Ordering::SeqCst);
    LAST.fetch_add(1, Ordering::SeqCst) + 1
}

/// A yes this soon after a question began was meant for something else: no one has read it yet.
pub const SOON: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 1000 });
pub const TOO_SOON: &str = "That yes came before the question could be read. Read it, then answer again.";
/// Any program can play a "yes" aloud, and one can stand in for the phone.
pub const ON_THE_MAC: &str = "Say yes on the Mac: press Approve there. From here only a no counts.";

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    /// From [`next_review`].
    pub id: u64,
    /// No other question of this run of the app has the same words.
    pub description: String,
    pub reason: String,
    pub started: Instant,
    pub duration: Duration,
    /// It sends, posts, pays or deletes: no countdown, it waits for an OK.
    pub waits: bool,
}

impl Review {
    /// "3s" while counting down; "OK?" when it waits for the user.
    pub fn short(&self) -> String {
        if self.waits { "OK?".into() } else { format!("{:.0}s", self.remaining().as_secs_f32().ceil()) }
    }
    /// The line under the card.
    pub fn hint(&self) -> String {
        if self.waits {
            "Waiting for your OK".into()
        } else {
            format!("Continuing in {:.0}s", self.remaining().as_secs_f32().ceil())
        }
    }
    /// The approve button's word.
    pub fn go(&self) -> &'static str {
        if self.waits { "Approve" } else { "Continue" }
    }
    /// Whether a yes given `at` that moment is one to this question. A no always is.
    pub fn takes(&self, at: Instant) -> bool {
        !self.waits || at.saturating_duration_since(self.started) >= SOON
    }
    pub fn remaining(&self) -> Duration {
        self.duration.saturating_sub(self.started.elapsed())
    }
    pub fn progress(&self) -> f32 {
        if self.waits {
            return 0.0;
        }
        if self.duration.is_zero() {
            return 1.0;
        }
        (self.started.elapsed().as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    User,
    Assistant,
    /// The model's short note about what it sees / is about to do.
    Thought,
    Action,
    System,
    Error,
}

#[derive(Debug, Clone)]
pub struct FeedItem {
    pub kind: FeedKind,
    pub text: String,
    pub at: Instant,
}

/// Things drawn on the transparent overlay above the screen.
/// Coordinates are screen points (top-left origin of the main display).
#[derive(Debug, Clone)]
pub enum Mark {
    Circle { x: f32, y: f32, r: f32 },
    Box { x: f32, y: f32, w: f32, h: f32 },
    Arrow { x1: f32, y1: f32, x2: f32, y2: f32 },
    /// Freehand drawing.
    Path { points: Vec<(f32, f32)> },
    /// Dims the screen except for this rectangle.
    Spotlight { x: f32, y: f32, w: f32, h: f32 },
    Text { x: f32, y: f32 },
}

#[derive(Debug, Clone)]
pub struct Annotation {
    pub mark: Mark,
    pub label: Option<String>,
    pub created: Instant,
    pub ttl: Duration,
}

#[derive(Debug, Clone)]
pub struct Caption {
    pub text: String,
    pub created: Instant,
    pub ttl: Duration,
}

/// A click ripple at a point, for visual feedback.
#[derive(Debug, Clone, Copy)]
pub struct Ripple {
    pub x: f32,
    pub y: f32,
    pub created: Instant,
}

#[derive(Debug, Default)]
pub struct UiState {
    pub feed: VecDeque<FeedItem>,
    pub annotations: Vec<Annotation>,
    pub captions: Vec<Caption>,
    pub ripples: Vec<Ripple>,
    /// Partial transcript while listening.
    pub live_transcript: String,
    /// Words being recognised right now (live, before the phrase ends).
    pub live_partial: String,
    /// Microphone levels for the waveform, newest last.
    pub mic_levels: VecDeque<f32>,
    /// Last weekly usage figure, for the settings panel.
    pub usage_hours_this_week: f32,
    /// Set by the watcher when the hotkey fires; consumed by the UI.
    pub hotkey_fired: bool,
    /// Missing permissions etc. shown once in the bar.
    pub notices: Vec<String>,
    /// The transcript file of the open conversation (once it has one).
    pub session_path: Option<std::path::PathBuf>,
    /// The chat window asks the bar (which owns the microphone) to toggle it.
    pub mic_toggle: bool,
    /// The microphone is on (mirrored by the bar for the chat window).
    pub listening: bool,
    /// A live call ended without the user hanging up: turn the microphone
    /// off rather than let phrases go quietly to the turn-based agent.
    pub mic_off: bool,
    /// Where the chat window is on screen (points), when it's open. It is
    /// hidden from the model's screen capture, so the agent must not click
    /// into it by mistake.
    pub chat_rect: Option<egui::Rect>,
    /// The agent is about to click where the chat window is: the UI sends
    /// the window behind the others and clears this.
    pub lower_chat: bool,
    /// Where the floating bar/orb window is on screen (points). It is also
    /// hidden from the model's capture.
    pub bar_rect: Option<egui::Rect>,
    /// Until then the bar lets clicks through to the app below it.
    pub bar_click_through_until: Option<std::time::Instant>,
    /// The bar currently lets clicks through (set by the UI once applied).
    pub bar_click_through: bool,
}

pub struct Shared {
    pub status: Mutex<Status>,
    pub ui: Mutex<UiState>,
    pub config: RwLock<Config>,
    /// The agent has a task it is working on (even while paused).
    pub running: AtomicBool,
    /// Stop requested (stop button, double Escape, hotkey).
    pub stop: AtomicBool,
    /// The user took the mouse.
    pub takeover: AtomicBool,
    /// A chat-only reply (no computer use) is streaming.
    pub chatting: AtomicBool,
    /// Voice phrases go to chat mode (started from the chat window with
    /// "Use computer" off) instead of the agent.
    pub voice_to_chat: AtomicBool,
    /// The pause came from a spoken/typed "wait", not from the mouse.
    pub voice_paused: AtomicBool,
    /// The agent is driving the mouse/keyboard right now; the watcher
    /// ignores input during this window.
    pub agent_busy: AtomicBool,
    /// When the hands last pressed Escape ([`Shared::own_escape`]).
    escaped: Mutex<Option<Instant>>,
    /// The agent has used the mouse/keyboard in this task (reset by the
    /// watcher when the task ends).
    pub agent_acted: AtomicBool,
    /// Counts the agent's inputs, so a watcher polling slower than a fast
    /// click still notices that one happened.
    pub agent_input_seq: std::sync::atomic::AtomicU64,
    /// The microphone hears the user mid-phrase right now.
    pub user_speaking: AtomicBool,
    /// Phrases cut from the microphone and not yet transcribed and sent.
    pub phrases_in_flight: std::sync::atomic::AtomicU32,
    /// When the last computer-use task ended: follow-up speech right after
    /// it ("and then open LinkedIn") continues it.
    pub last_task_end: Mutex<Option<std::time::Instant>>,
    /// What the user last asked for, in their words (for the click decider).
    pub request: Mutex<String>,
    /// Raw microphone audio for a realtime model session (audio goes
    /// straight to the model). Never stored.
    pub mic_tap: Mutex<Option<MicTap>>,
    /// A live realtime-model session is running.
    pub live: AtomicBool,
    /// Where the agent last put the cursor (screen points).
    pub agent_x: AtomicI32,
    pub agent_y: AtomicI32,
    /// Whether the agent cursor glyph should be drawn.
    pub agent_cursor_visible: AtomicBool,
    pub egui_ctx: Mutex<Option<egui::Context>>,
    /// `--demo`: scripted UI, the watcher must not treat it as a session.
    pub demo: AtomicBool,
    /// What happened on this Mac since the last model turn, one short line each, as another app (Sundial) told
    /// it over the bridge (`note`): the next turn reads them, so the model already knows what the user was doing.
    pub notes: Mutex<std::collections::VecDeque<(std::time::Instant, String)>>,
    /// How the exact text of the last task from another app stands in its box, read back; None when it had none.
    pub placed: Mutex<Option<crate::place::Placed>>,
    /// The window the task that runs, or the last one, works in: its number, when macOS gives one, and the bundle id of
    /// its app.
    pub window: Mutex<Option<(Option<u32>, String)>>,
    /// That task was in a private window or app, or names one (`guard::unwritten`): nothing of it is written down, here or
    /// by the other app.
    pub private: AtomicBool,
    /// The task of another app is private from its first word: the app that gave it says so.
    pub private_task: AtomicBool,
    /// How the last task ended, for the app that gave it: `done`, `stopped`, `limit` or `error`. None while one runs.
    pub ended: Mutex<Option<&'static str>>,
    /// What a task that was not stopped came to: `done`, `not_done`, or `asked` when it asks something back. None: it ended with
    /// words only. “Unclear” ended as done, and Gnomon said that three things were opened (2026-12-27).
    pub outcome: Mutex<Option<&'static str>>,
    /// Whether a step of that task went out, or it is not sure that none did: a press, a text, an address, a tool that changes
    /// something. Set just before it goes. Without one the same task can run again with no harm.
    pub acted: AtomicBool,
    /// Where the text of the task that runs goes, when another app gave it: None inside, the owner did not say where. None
    /// outside: the owner gave it here, so their own words rule it.
    pub place: Mutex<Option<Option<crate::guard::Place>>>,
    /// Why that task ended before a text went in a private app (`guard::misplaced`). Nothing of it goes out after that.
    pub needs: Mutex<Option<&'static str>>,
    /// What became of the text that a step of that task sends. None: no such step came.
    pub sent: Mutex<Option<Sent>>,
    /// The source file that asked for the last stop: `src/bridge.rs` is another app, `src/watch.rs` Esc or the mouse.
    pub stopped_by: Mutex<&'static str>,
    /// When Gnomon last said that its card is on the screen, and the question that stands on it (`face` on the bridge).
    pub face: Mutex<Option<(Instant, String)>>,
    /// Whether that card takes the owner's finger itself: then no window of macOS opens for it.
    pub face_takes_finger: AtomicBool,
    /// How many connections of Gnomon's own app are open, after their `hello`.
    pub linked: AtomicUsize,
    /// The question that our own card asks, for Gnomon's did not. It stays ours to its end.
    pub asks: AtomicU64,
    /// The next task of another app works in the background: in this window, or in the one of the app that it opens.
    pub background: Mutex<Option<Option<u32>>>,
    /// When that task pressed or wrote something last, and whether its app came to the front by itself after that: the owner's
    /// app got the front back.
    pub stepped: Mutex<Option<Instant>>,
    /// When the owner last went to another app by themselves: a click outside the one in front, or Command or Control.
    pub owner_went: Mutex<Option<Instant>>,
    pub came_up: AtomicBool,
    /// Its next press waits for a pause in the owner's typing.
    pub waits_for_typing: AtomicBool,
    /// That task waits for the owner: it needs their pointer and keys to go on.
    pub needs_drive: AtomicBool,
    /// The question that waits, by its number, in one short sentence for the card.
    pub short: Mutex<(u64, String)>,
    /// The same question in its parts, for a card that shows the text to send and little else. Null: only the whole question
    /// says all of it.
    pub card: Mutex<(u64, serde_json::Value)>,
    /// The hard stop. None: it is switched off (`halt::ON`).
    pub halt: Mutex<Option<crate::halt::Halt>>,
    /// How many runs began: the number of the one that runs.
    pub runs: AtomicU64,
    /// The task came from the owner: typed or said here, or through Gnomon. For any other program's task the finger window
    /// does not open by itself: their finger can be on its way to something else.
    pub owners: AtomicBool,
}

/// What became of a text that waited for the owner's yes, for the app that gave the task. A wrong “no” makes the owner send it
/// twice, so a later one never takes the place of an earlier one in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sent {
    /// The owner said no, or it was held back.
    No,
    /// The owner said yes to a step, and nothing says if it sent the text.
    Maybe,
    /// The press went out, and the box of the text is empty.
    Yes,
}

/// Gnomon says this often enough that its card is there; after so long a silence our own window is back.
pub const FACE_LASTS: Duration = Duration::from_secs(3);

/// At most this many waiting notes: the oldest go first (a long idle stretch must not fill a turn).
const NOTES_LIMIT: usize = 40;
/// Letters of one note.
const NOTE_MAX: usize = 400;

const FEED_LIMIT: usize = 200;

impl Shared {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(Status::Idle),
            ui: Mutex::new(UiState::default()),
            config: RwLock::new(config),
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            takeover: AtomicBool::new(false),
            chatting: AtomicBool::new(false),
            voice_to_chat: AtomicBool::new(false),
            voice_paused: AtomicBool::new(false),
            agent_busy: AtomicBool::new(false),
            escaped: Mutex::new(None),
            agent_acted: AtomicBool::new(false),
            agent_input_seq: std::sync::atomic::AtomicU64::new(0),
            user_speaking: AtomicBool::new(false),
            phrases_in_flight: std::sync::atomic::AtomicU32::new(0),
            last_task_end: Mutex::new(None),
            request: Mutex::new(String::new()),
            mic_tap: Mutex::new(None),
            live: AtomicBool::new(false),
            agent_x: AtomicI32::new(0),
            agent_y: AtomicI32::new(0),
            agent_cursor_visible: AtomicBool::new(false),
            egui_ctx: Mutex::new(None),
            demo: AtomicBool::new(false),
            notes: Mutex::new(Default::default()),
            placed: Mutex::new(None),
            window: Mutex::new(None),
            private: AtomicBool::new(false),
            ended: Mutex::new(None),
            outcome: Mutex::new(None),
            place: Mutex::new(None),
            needs: Mutex::new(None),
            sent: Mutex::new(None),
            stopped_by: Mutex::new(""),
            face: Mutex::new(None),
            face_takes_finger: AtomicBool::new(false),
            linked: AtomicUsize::new(0),
            asks: AtomicU64::new(0),
            private_task: AtomicBool::new(false),
            acted: AtomicBool::new(false),
            background: Mutex::new(None),
            stepped: Mutex::new(None),
            owner_went: Mutex::new(None),
            came_up: AtomicBool::new(false),
            waits_for_typing: AtomicBool::new(false),
            needs_drive: AtomicBool::new(false),
            short: Mutex::new((0, String::new())),
            card: Mutex::default(),
            halt: Mutex::new(None),
            runs: AtomicU64::new(0),
            owners: AtomicBool::new(true),
        })
    }

    /// Keep one line for the next turn; the same line twice in a row is kept once.
    pub fn note(&self, line: &str) {
        let line: String = line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(NOTE_MAX).collect();
        let mut notes = self.notes.lock();
        if line.is_empty() || notes.back().is_some_and(|(_, l)| *l == line) {
            return;
        }
        if notes.len() == NOTES_LIMIT {
            notes.pop_front();
        }
        notes.push_back((std::time::Instant::now(), line));
    }

    /// The waiting notes, oldest first, each with when it came (a live session tags a note by it); none wait after this.
    pub fn take_notes(&self) -> Vec<(std::time::Instant, String)> {
        self.notes.lock().drain(..).collect()
    }

    /// For a task of another app: what became of its text now.
    pub fn went(&self, now: Sent) {
        if self.place.lock().is_some() {
            let mut sent = self.sent.lock();
            *sent = (*sent).max(Some(now));
        }
    }

    pub fn repaint(&self) {
        if let Some(ctx) = self.egui_ctx.lock().as_ref() {
            ctx.request_repaint();
            ctx.request_repaint_of(egui::ViewportId::from_hash_of(crate::ui::chat::VIEWPORT));
        }
    }

    pub fn set_status(&self, s: Status) {
        *self.status.lock() = s;
        self.repaint();
    }

    pub fn status(&self) -> Status {
        self.status.lock().clone()
    }

    pub fn push_feed(&self, kind: FeedKind, text: impl Into<String>) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        let mut ui = self.ui.lock();
        ui.feed.push_back(FeedItem {
            kind,
            text,
            at: Instant::now(),
        });
        while ui.feed.len() > FEED_LIMIT {
            ui.feed.pop_front();
        }
        drop(ui);
        self.repaint();
    }

    /// Append streamed text to the last item if it has the same kind and is
    /// recent, otherwise start a new item.
    pub fn stream_feed(&self, kind: FeedKind, delta: &str) {
        let mut ui = self.ui.lock();
        match ui.feed.back_mut() {
            Some(last) if last.kind == kind && last.at.elapsed() < Duration::from_secs(30) => {
                last.text.push_str(delta);
            }
            _ => ui.feed.push_back(FeedItem {
                kind,
                text: delta.trim_start().to_string(),
                at: Instant::now(),
            }),
        }
        drop(ui);
        self.repaint();
    }

    /// A task is over: what was said of its end before stays, a stop of the user counts first.
    pub fn run_ends(&self, failed: bool) {
        let mut ended = self.ended.lock();
        if self.stop_requested() {
            *ended = Some("stopped");
        }
        ended.get_or_insert(if failed { "error" } else { "done" });
    }

    /// The hands press Escape now: for a moment an Escape is not the owner's.
    pub fn own_escape(&self) {
        *self.escaped.lock() = Some(Instant::now());
    }
    pub fn escape_is_ours(&self) -> bool {
        self.escaped.lock().is_some_and(|t| t.elapsed() < Duration::from_millis(250))
    }

    #[track_caller]
    pub fn request_stop(&self) {
        if !self.stop.swap(true, Ordering::SeqCst) {
            *self.stopped_by.lock() = std::panic::Location::caller().file();
        }
        self.repaint();
    }

    /// Whether nothing may be pressed, typed or opened until the owner allows it again.
    pub fn halted(&self) -> bool {
        self.halt.lock().as_ref().is_some_and(crate::halt::Halt::stopped)
    }

    /// The hard stop, by whoever asks for it: the task ends too. Its number; None when it is switched off, and then only the task
    /// ends.
    #[track_caller]
    pub fn halt_now(&self, by: &str) -> Option<u64> {
        let n = self.halt.lock().as_mut().map(|h| {
            crate::halt::keep(true);
            h.stop(by)
        });
        if self.running.load(Ordering::SeqCst) {
            self.request_stop();
        }
        if n.is_some() {
            log::warn!("hard stop by {by}");
            self.push_feed(FeedKind::System, "Stopped. Nothing runs until you allow it again.");
        }
        n
    }

    /// A run starts: the window of the one before is not its own. A run that ended keeps its last one, for the app that
    /// waited for it.
    pub fn run_begins(&self) {
        *self.window.lock() = None;
        *self.ended.lock() = None;
        *self.outcome.lock() = None;
        self.acted.store(false, Ordering::SeqCst);
        self.private.store(false, Ordering::SeqCst);
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
    }

    /// Whether Gnomon shows all that our own card would: then ours is not drawn.
    pub fn faced(&self) -> bool {
        let status = self.status();
        if let Status::Review(r) = &status { !self.asks_itself(r) } else { self.card().is_some() }
    }

    /// The question that Gnomon's card shows (“” for none), while it says that it is there.
    fn card(&self) -> Option<String> {
        self.face.lock().as_ref().filter(|(at, _)| at.elapsed() < FACE_LASTS).map(|(_, id)| id.clone())
    }

    /// Whether our own card asks this question. While Gnomon runs it is Gnomon's to ask, from its first moment: ours came up
    /// before it, and then the two took the scanner from each other (2026-12-27). Ours comes when it does not stand on
    /// Gnomon's card within [`FACE_LASTS`], or no more for so long, and then keeps the question.
    pub fn asks_itself(&self, r: &Review) -> bool {
        let card = self.card();
        let there = card.is_some() || self.linked.load(Ordering::SeqCst) > 0;
        let gnomons = card.is_some_and(|id| id == r.id.to_string()) || there && r.started.elapsed() < FACE_LASTS;
        self.keeps(r, gnomons)
    }

    fn keeps(&self, r: &Review, gnomons: bool) -> bool {
        if !gnomons {
            self.asks.store(r.id, Ordering::SeqCst);
        }
        self.asks.load(Ordering::SeqCst) == r.id
    }

    /// Gnomon gave the task, so its card comes: from the first moment ours is not drawn, and our finger window stays away. When
    /// it says nothing for [`FACE_LASTS`], ours comes.
    pub fn gnomon_shows(&self) {
        *self.face.lock() = Some((Instant::now(), String::new()));
        self.face_takes_finger.store(true, Ordering::SeqCst);
    }

    /// Whether a card of Gnomon's app that takes the finger is on the screen.
    pub fn takes_finger(&self) -> bool {
        self.face_takes_finger.load(Ordering::SeqCst) && self.face.lock().as_ref().is_some_and(|(at, _)| at.elapsed() < FACE_LASTS)
    }

    /// Whether our own finger window stays away: Gnomon's card asks this question and takes the finger for it, or it is so new
    /// that it can still do so.
    pub fn finger_there(&self, review: &Review) -> bool {
        !self.asks_itself(review) && !self.keeps(review, self.takes_finger() || review.started.elapsed() < FACE_LASTS)
    }

    /// The task works in `window` now. Gnomon's sheet or Docklane's panel can have the keyboard for a moment (a task
    /// starts there); the hands never work in one, so the window before it stays.
    pub fn works_in(&self, window: Option<(Option<u32>, String)>) {
        if !window.as_ref().is_some_and(|(_, app)| crate::guard::kept_out(app)) {
            *self.window.lock() = window;
        }
    }

    /// A task ends too when Gnomon's word is gone for some seconds, with no line that says so.
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.running.load(Ordering::SeqCst) && self.halted()
    }

    /// A computer-use task ended within `secs` seconds.
    pub fn task_ended_within(&self, secs: f32) -> bool {
        self.last_task_end.lock().is_some_and(|t| t.elapsed().as_secs_f32() < secs)
    }

    pub fn set_agent_pos(&self, x: i32, y: i32) {
        self.agent_x.store(x, Ordering::SeqCst);
        self.agent_y.store(y, Ordering::SeqCst);
    }

    pub fn agent_pos(&self) -> (i32, i32) {
        (
            self.agent_x.load(Ordering::SeqCst),
            self.agent_y.load(Ordering::SeqCst),
        )
    }

    pub fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        log::warn!("{text}");
        let mut ui = self.ui.lock();
        if !ui.notices.contains(&text) {
            ui.notices.push(text);
        }
    }
}
