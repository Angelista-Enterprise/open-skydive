//! Reflexes in code (`[behavior] reflexes`): checks right before an action runs, with no model call.
//!
//! * The owner's own mouse or keyboard wins: an action is not run while they use the Mac, the hands hold until
//!   they are quiet, and the next turn looks again.
//! * An action chosen on a screen that has changed since (another window in front, the control gone from its
//!   spot) is not run.
//! * A dialog, sheet or alert in front is named first in the turn.
//!
//! Owner input is told from our own by time, not by source: every input we post ends with
//! [`own_input_done`], and only input the HID system saw after that (plus [`OWN_SETTLE`]) is the owner's. That
//! holds whether or not the HID state counts our synthetic events (enigo posts at the HID tap).

use crate::ax::{self, Element};
use crate::llm::ToolCall;
use crate::shared::{FeedKind, Shared, Status};
use crate::watch::TAKEOVER_DISTANCE;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The owner has been still this long: the hands go on.
pub const QUIET: Duration = Duration::from_millis(1200);
/// The owner busy this long with no quiet stretch ends the task. Half an hour: a long job waits while they work and
/// then goes on (30 s ended it, owner's wish 2026-12-23); a stop or a message still ends the hold at once.
pub const HOLD_CAP: Duration = Duration::from_secs(30 * 60);
/// Our own posted input may still land this long after we posted it (watch.rs waits 120 ms for the same).
pub const OWN_SETTLE: Duration = Duration::from_millis(150);
/// How often the hold reads the input state.
const HOLD_POLL: Duration = Duration::from_millis(50);
/// The tools that use the mouse, the keyboard or the front app.
const HANDS: [&str; 10] = ["click", "move_mouse", "drag", "scroll", "type_text", "key", "reflex", "open_app", "open_url", "quit_app"];

static OWN_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Called when we finish posting input (the controller's busy guard).
pub fn own_input_done() {
    *OWN_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// How long ago the HID system last saw each kind of input.
#[derive(Clone, Copy, Debug)]
pub struct Idle {
    pub keys: Duration,
    /// Mouse buttons and scrolling.
    pub buttons: Duration,
    /// The buttons alone.
    pub clicks: Duration,
    pub motion: Duration,
}

/// Whether the owner used the mouse or keyboard within the last `since` (since our own last input or the turn's
/// look, whichever is newer). Pointer motion counts only `moved` farther than the takeover distance from where
/// the hands left it, so a jitter does not.
pub fn owner_acted(since: Duration, idle: Idle, moved: f64) -> bool {
    let Some(window) = since.checked_sub(OWN_SETTLE) else { return false };
    idle.keys < window || idle.buttons < window || (idle.motion < window && moved > TAKEOVER_DISTANCE as f64)
}

#[derive(Debug, PartialEq)]
pub enum HoldStep {
    Wait,
    Quiet,
    GiveUp,
}

/// Holding while the owner works: quiet once no key, button or real motion for [`QUIET`].
pub struct Hold {
    started: Instant,
    last_active: Instant,
    last_poll: Instant,
    anchor: (f64, f64),
}

impl Hold {
    pub fn new(now: Instant, cursor: (f64, f64)) -> Self {
        Self { started: now, last_active: now, last_poll: now, anchor: cursor }
    }

    pub fn step(&mut self, now: Instant, idle: Idle, cursor: (f64, f64)) -> HoldStep {
        let since_poll = now.duration_since(self.last_poll);
        self.last_poll = now;
        let pressed = idle.keys < since_poll || idle.buttons < since_poll;
        let moved = (cursor.0 - self.anchor.0).hypot(cursor.1 - self.anchor.1) > TAKEOVER_DISTANCE as f64;
        if pressed || moved {
            self.last_active = now;
            self.anchor = cursor;
        }
        if now.duration_since(self.last_active) >= QUIET {
            HoldStep::Quiet
        } else if now.duration_since(self.started) >= HOLD_CAP {
            HoldStep::GiveUp
        } else {
            HoldStep::Wait
        }
    }
}

/// Same app, and a title that is the same or only grew or shrank at its end ("Untitled" to "Untitled, Edited").
pub fn same_window(seen: &str, now: &str) -> bool {
    let (a, t) = seen.split_once(" | ").unwrap_or((seen, ""));
    let (b, u) = now.split_once(" | ").unwrap_or((now, ""));
    a == b && (t.starts_with(u) || u.starts_with(t))
}

/// The result of a click or typing whose screen changed since the model chose it, if it did. `target`: what covers the
/// control when a click cannot reach it (empty when not known).
pub fn changed_line(seen: Option<&str>, now: Option<&str>, target: Result<(), String>) -> Option<String> {
    let moved = seen.zip(now).is_some_and(|(s, n)| !same_window(s, n));
    let now = || now.map(|n| n.replace(" | ", ", ").trim_end_matches(", ").to_string()).unwrap_or_else(|| "unknown".into());
    if moved {
        return Some(format!("not run: the screen changed since you chose this (now: {})", now()));
    }
    // Same window: the control moved or something is over it. "The screen changed" sent a 35B back to the same
    // covered option of an open menu 100 times (bench 2026-12-21).
    target.err().map(|by| {
        let by = if by.is_empty() { "an open menu, list or dialog may be over it".to_string() } else { format!("at its place is {by}") };
        format!("not run: that control is covered or moved (now: {}): {by}; pick from what is open, or press esc to close it", now())
    })
}

/// The first line of a turn with a dialog in front: its title (or first text) and its buttons.
pub fn modal_line(title: &str, inside: &[Element]) -> String {
    let text = inside.iter().find(|e| e.role == "AXStaticText").map(|e| e.label.as_str());
    let name = Some(title).filter(|t| !t.is_empty()).or(text).unwrap_or("untitled");
    let buttons: Vec<String> = inside.iter().filter(|e| e.role == "AXButton").map(|e| format!("\u{201c}{}\u{201d}", e.label)).collect();
    let buttons = if buttons.is_empty() { "none listed".into() } else { buttons.join(", ") };
    format!("A dialog is open in front: \u{201c}{name}\u{201d}, buttons {buttons}. Deal with it first.")
}

/// What the model was shown this turn.
#[derive(Default)]
pub struct Reflexes {
    on: bool,
    seen_at: Option<Instant>,
    seen_window: Option<String>,
    note: Option<String>,
}

impl Reflexes {
    /// At the start of a turn: remember the screen the model is shown; the lines to put before it.
    pub fn look(&mut self, on: bool) -> Vec<String> {
        self.on = on;
        if !on {
            return Vec::new();
        }
        self.seen_at = Some(Instant::now());
        self.seen_window = ax::screen_key(None);
        let modal = ax::front_modal().map(|(title, inside)| modal_line(&title, &inside));
        modal.into_iter().chain(self.note.take()).collect()
    }
}

/// Right before `call` runs: a result instead of running it, and whether the task ends, or None to run it.
pub fn before<T>(r: &mut Reflexes, shared: &Shared, waiting: &crossbeam_channel::Receiver<T>, call: &ToolCall, listed: &[Element]) -> Option<(String, bool)> {
    if !HANDS.contains(&call.name.as_str()) {
        return None;
    }
    // The owner's hands in its app pause it by themselves (`watch.rs`).
    if ax::background().is_some() {
        return locked().then(|| hold(r, shared, waiting));
    }
    if !r.on {
        return None;
    }
    let own = *OWN_AT.lock().unwrap_or_else(|e| e.into_inner());
    let since = own.into_iter().chain(r.seen_at).max().map(|t| t.elapsed()).unwrap_or_default();
    let (ax_, ay) = shared.agent_pos();
    let moved = io::cursor().map_or(0.0, |(x, y)| (x - ax_ as f64).hypot(y - ay as f64));
    if owner_acted(since, io::idle(), moved) {
        return Some(hold(r, shared, waiting));
    }
    if !matches!(call.name.as_str(), "click" | "type_text") {
        return None;
    }
    // Another window in front is said as such: nothing of the one it covers is raised.
    let now = ax::screen_key(None);
    if let Some(l) = changed_line(r.seen_window.as_deref(), now.as_deref(), Ok(())) {
        return Some((l, false));
    }
    if let Some(e) = click_target(call, listed).filter(|e| call.name == "click" && ax::takes_text(&e.role) && under_ours(e))
        && ax::keyboard_in(&e)
    {
        return Some((format!("ok; clicked {} (with no pointer: a window of the user lies over it)", e.describe()), false));
    }
    let drop = crate::textmode::drop_call(call).and_then(|c| click_target(&c, listed));
    let there = click_target(call, listed).into_iter().chain(drop).try_for_each(|e| ax::uncover(&e));
    changed_line(r.seen_window.as_deref(), now.as_deref(), there).map(|l| (l, false))
}

/// Whether a click on `e` would land in Gnomon or Docklane: Gnomon's card lay over a page's box, and each click on it was
/// refused for 45 s (2026-12-25).
fn under_ours(e: &Element) -> bool {
    let (x, y) = ax::spot(e);
    ax::app_at(x.round() as i32, y.round() as i32).is_some_and(|b| crate::guard::kept_out(&b))
}

/// The listed control a click by id or listed name means.
fn click_target(call: &ToolCall, listed: &[Element]) -> Option<Element> {
    let c = crate::textmode::by_id(call, listed, Element::center, |_| true, ax::on_top)?.ok()?;
    let at = (c.args.get("x")?.as_f64()?, c.args.get("y")?.as_f64()?);
    let label = c.args.get("target")?.as_str()?;
    listed.iter().find(|e| e.center() == at && e.label == label).cloned()
}

/// A result of `hold`: the owner's input, not the model's choice, kept the action from running.
pub fn owner_held(result: &str) -> bool {
    result.starts_with("not run: the owner")
}

/// The lock screen or a password window is in front: a task in the background waits for it too.
fn locked() -> bool {
    !cfg!(test) && crate::apps::real_front_bundle().is_some_and(|b| crate::guard::locked(&b) || b == "com.apple.loginwindow")
}

/// Whether the owner used the app of a task in the background within the last `since`. In another app they do what they want.
// ponytail: by the app and not by its window, so their other window of the same browser counts too.
pub fn owner_in_its_app(since: Duration) -> bool {
    let Some(Some((pid, _))) = ax::background() else { return false };
    let front = || crate::apps::real_front_pid() == Some(pid);
    let under = || io::cursor().and_then(|(x, y)| ax::real_pid_at(x, y)) == Some(pid);
    in_its_app(since, io::idle(), front, under)
}

/// A key goes to the app in front, a click or a scroll to the one under the pointer. A pointer that only passes is no input.
fn in_its_app(since: Duration, idle: Idle, front: impl FnOnce() -> bool, under: impl FnOnce() -> bool) -> bool {
    idle.keys < since && front() || idle.buttons < since && under()
}

/// How long after a step what comes to the front is taken for its doing, whatever it is.
const COMES_UP: Duration = Duration::from_secs(3);
/// How long after the last step of a task that ended its app is watched on. A page can open something by a clock of its own.
const COMES_LATE: Duration = Duration::from_secs(60);
/// How long after its app has the front an alert can still come on the screen: 50 to 170 ms on the mini (2026-12-27).
const SHOWS: Duration = Duration::from_millis(600);
/// Between two looks, and between a key and what macOS says of it.
const MOMENT: Duration = Duration::from_millis(150);
/// A click or a key of the owner this short before says that they went there themselves.
const WENT: Duration = Duration::from_millis(1000);

/// Watches who has the front while a task works in the background. A page brings its browser to the front by itself, for an alert
/// or a new tab, also some time after the press: then the owner's app gets it back, and the letters they type with it.
#[derive(Default)]
pub struct Front {
    /// The app of the task, for some seconds after its end too.
    pid: Option<i32>,
    theirs: Option<i32>,
    /// When the app of the task came to the front, while it is not known who did it: how long after its last step, and whether it
    /// can be a link that the owner clicked.
    came: Option<(Instant, Duration, bool)>,
    /// The keys with which the owner changes apps or desktops: whether they are down, and when they were last.
    switching: bool,
    held: Option<Instant>,
    /// The search of macOS was on the screen last: from there the owner opens an app too.
    searched: Option<Instant>,
    /// The owner's last click, and whether it was in the app that they have in front.
    clicked: Option<(Instant, bool)>,
    /// Return was down last: a line in a terminal or a search can open a page there, as a link does.
    returned: Option<Instant>,
    looked: Option<Instant>,
    /// The windows of the task's app on the screen, the oldest look first.
    windows: std::collections::VecDeque<(Instant, Vec<u32>)>,
}

impl Front {
    /// True: the task's app came up by itself, and it is not there any more.
    pub fn step(&mut self, shared: &Shared) -> bool {
        // Command+Tab until Command is up again, and Control with an arrow. Not Command+S: that is work in their own app (mini,
        // 2026-12-27).
        self.switching = io::held() && (self.switching || io::switch_held());
        let held = self.switching;
        let ago = |t: Option<Instant>| t.map_or(Duration::MAX, |t| t.elapsed());
        let stepped = ago(*shared.stepped.lock());
        match ax::background() {
            Some(task) => self.pid = task.map(|t| t.0),
            None if stepped < COMES_LATE => {}
            None => *self = Self::default(),
        }
        let Some(pid) = self.pid else { return false };
        let front = crate::apps::real_front_pid();
        let clicks = io::idle().clicks;
        if clicks < ago(self.looked) {
            let at = io::cursor().and_then(|(x, y)| ax::real_pid_at(x, y));
            let theirs = self.theirs.or(front);
            self.clicked = Instant::now().checked_sub(clicks).map(|t| (t, at.is_some() && at == theirs));
        }
        self.looked = Some(Instant::now());
        if held {
            self.held = Some(Instant::now());
        }
        if io::return_held() {
            self.returned = Some(Instant::now());
        }
        if held || self.clicked.is_some_and(|(t, own)| !own && t.elapsed() < WENT) {
            *shared.owner_went.lock() = Some(Instant::now());
        }
        if front != Some(pid) {
            (self.theirs, self.came) = (front, None);
            if self.windows.back().is_none_or(|(t, _)| t.elapsed() > Duration::from_millis(100)) {
                self.windows.push_back((Instant::now(), ax::windows_of(pid)));
                if self.windows.len() > 4 {
                    self.windows.pop_front();
                }
                if ax::search_shown() {
                    self.searched = Some(Instant::now());
                }
            }
            return false;
        }
        // Once: when the owner stays in it, it is theirs.
        let Some(theirs) = self.theirs else { return false };
        let clicked = self.clicked.map_or((Duration::MAX, true), |(t, own)| (t.elapsed(), own));
        let keys = io::idle().keys;
        // Return, and no key after it.
        let returned = Some(ago(self.returned)).filter(|r| *r <= keys.saturating_add(MOMENT)).unwrap_or(Duration::MAX);
        // As it was then: a click ages while this looks on.
        let own = returned.min(if clicked.1 { clicked.0 } else { Duration::MAX });
        let (came, stepped, link) = *self.came.get_or_insert_with(|| (Instant::now(), stepped, a_link(own, stepped)));
        // An alert or a new window: not in the oldest look, for it can be there a moment before its app has the front.
        let new: Option<Vec<u32>> = self.windows.front().map(|(_, was)| ax::windows_of(pid).into_iter().filter(|w| !was.contains(w)).collect());
        let opened = new.filter(|new| !new.is_empty()).map(|new| new.into_iter().any(ax::is_low));
        // They typed in their own app until now, also after their last click, and did not go through the search: they type on.
        let typing = returned == Duration::MAX && keys < (WENT + came.elapsed()).min(clicked.0) && ago(self.held).min(ago(self.searched)) > Duration::from_secs(10);
        // From the search they go there themselves, as with Command+Tab and with a click elsewhere.
        // Not a click that was meant for their own text and met what came over it.
        let missed = !clicked.1 && (too_soon(clicked.0, came.elapsed()) || opened == Some(true));
        let went = ago(self.held).min(ago(self.searched)).min(if clicked.1 || missed { Duration::MAX } else { clicked.0 });
        match by_itself(went, typing, link, opened, stepped) {
            // After a click in their own text the first letters come later than an alert (mini, 2026-12-27).
            None if came.elapsed() < if link || missed { COMES_UP } else { SHOWS } => return false,
            Some(true) => {}
            _ => {
                self.theirs = None;
                self.windows.clear();
                return false;
            }
        }
        self.theirs = None;
        self.windows.clear();
        let back = crate::apps::give_back(theirs);
        log::info!("the app of the task in the background came to the front; given back: {back}");
        shared.came_up.store(true, Ordering::SeqCst);
        true
    }
}

/// Whether a click, `clicked` ago, came so soon after what came up `came` ago that nobody can have seen it: all 30 letters after it
/// went to the page (mini, 2026-12-27).
fn too_soon(clicked: Duration, came: Duration) -> bool {
    const SEEN: Duration = Duration::from_millis(250);
    came.checked_sub(clicked).is_some_and(|after| after < SEEN)
}

/// Whether a click or a Return in the owner's own app, that long ago, can be a link that opens in the app of the task: that takes
/// some seconds at most. Not when the task made a step after it: then the step is the reason.
fn a_link(clicked: Duration, stepped: Duration) -> bool {
    clicked < COMES_UP && clicked < stepped
}

/// Whether the app of the task came to the front by the task's doing, and not by the owner. None: nothing says it yet.
/// - `went`: how long ago they did what brings an app up: a click in the Dock or on its window, a key with Command or Control.
/// - `typing`: they type on in their own app, also after their last click there.
/// - `link`: [`a_link`]. It opens a tab or a browser window.
/// - `opened`: a window came, and whether it is low: a question of the page, which no link and no other program opens.
/// - `stepped`: late after a step only that says it. The owner can come by a way that gives no sign (a swipe), and another program
///   can open a browser window for them: it was pushed away from them 9 of 9 times (mini, 2026-12-27).
fn by_itself(went: Duration, typing: bool, link: bool, opened: Option<bool>, stepped: Duration) -> Option<bool> {
    if went <= WENT {
        return Some(false);
    }
    (typing || opened == Some(true) || !link && stepped < COMES_UP).then_some(true)
}

/// Waits until the owner makes a pause in their typing and clicking: what a press opens takes no letter then, and no click of
/// theirs looks like the reason of it. As long as it takes, and the status says so (`waits_for`).
pub fn typing_pause(shared: &Shared) {
    if !cfg!(test) {
        // A click counts longer: it can open something in their own app too.
        until_a_pause(shared, || io::idle().keys.min(io::idle().clicks / 2));
    }
}

fn until_a_pause(shared: &Shared, idle: impl Fn() -> Duration) {
    const PAUSE: Duration = Duration::from_millis(500);
    let began = Instant::now();
    while idle() < PAUSE && !shared.stop_requested() && !shared.takeover.load(Ordering::SeqCst) {
        if began.elapsed() > Duration::from_secs(1) && !shared.waits_for_typing.swap(true, Ordering::SeqCst) {
            shared.push_feed(FeedKind::System, "Waiting for a pause in your typing.");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    shared.waits_for_typing.store(false, Ordering::SeqCst);
}

const WAITS: &str = "You are using the Mac: waiting until you stop.";

fn hold<T>(r: &mut Reflexes, shared: &Shared, waiting: &crossbeam_channel::Receiver<T>) -> (String, bool) {
    shared.set_status(Status::Paused);
    // Once in a task: they know that they use the Mac.
    let told = shared.ui.lock().feed.iter().rev().take_while(|f| f.kind != FeedKind::User).any(|f| f.text == WAITS);
    if !told {
        shared.push_feed(FeedKind::System, WAITS);
    }
    let mut h = Hold::new(Instant::now(), io::cursor().unwrap_or_default());
    // A stop or a message ends the hold at once: the turn loop reads it next.
    while !shared.stop_requested() && waiting.is_empty() {
        std::thread::sleep(HOLD_POLL);
        if ax::background().is_some() {
            if locked() {
                continue;
            }
            break;
        }
        match h.step(Instant::now(), io::idle(), io::cursor().unwrap_or_default()) {
            HoldStep::Wait => {}
            HoldStep::Quiet => break,
            HoldStep::GiveUp => {
                shared.push_feed(FeedKind::Error, "Stopped: you kept using the mouse and keyboard.");
                *shared.ended.lock() = Some("error");
                return ("not run: the owner kept using the mouse or keyboard, so the task ended".into(), true);
            }
        }
    }
    if let Some((x, y)) = io::cursor() {
        shared.set_agent_pos(x as i32, y as i32);
    }
    r.note = Some("The owner used the mouse or keyboard, so your last action was not run. The screen below is new: look at it again before you go on.".into());
    ("not run: the owner is using the mouse or keyboard".into(), false)
}

/// Whether the owner pressed a key or a button within the last second.
pub fn busy_hands() -> bool {
    let idle = io::idle();
    // The tests have made-up screens, and the owner's own hands.
    !cfg!(test) && idle.keys.min(idle.buttons) < Duration::from_secs(1)
}

#[cfg(target_os = "macos")]
mod io {
    use super::Idle;
    use std::ffi::c_void;
    use std::time::Duration;

    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
        fn CGEventSourceFlagsState(state: i32) -> u64;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }
    /// kCGEventSourceStateHIDSystemState: the hardware's own event state.
    const HID_SYSTEM: i32 = 1;

    fn since(kinds: &[u32]) -> Duration {
        // SAFETY: a plain CoreGraphics query with no pointers.
        let secs = kinds.iter().map(|&k| unsafe { CGEventSourceSecondsSinceLastEventType(HID_SYSTEM, k) }).fold(f64::INFINITY, f64::min);
        Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX)
    }

    pub fn idle() -> Idle {
        Idle {
            // key down, modifier change
            keys: since(&[10, 12]),
            // left, right, other button down; scroll wheel
            buttons: since(&[1, 3, 25, 22]),
            clicks: since(&[1, 3, 25]),
            // moved; left, right, other dragged
            motion: since(&[5, 6, 7, 27]),
        }
    }

    /// kCGEventFlagMaskControl and kCGEventFlagMaskCommand
    const CONTROL: u64 = 0x4_0000;
    const COMMAND: u64 = 0x10_0000;

    /// Whether Command or Control is down.
    pub fn held() -> bool {
        // SAFETY: a plain CoreGraphics query with no pointers.
        unsafe { CGEventSourceFlagsState(HID_SYSTEM) & (CONTROL | COMMAND) != 0 }
    }

    fn down(keys: &[u16]) -> bool {
        // SAFETY: a plain CoreGraphics query with no pointers.
        keys.iter().any(|k| unsafe { CGEventSourceKeyState(HID_SYSTEM, *k) })
    }

    /// Whether Return or Enter is down: kVK_Return and kVK_ANSI_KeypadEnter.
    pub fn return_held() -> bool {
        down(&[36, 76])
    }

    /// Whether Command+Tab is down, or Control with an arrow: kVK_Tab, and kVK_LeftArrow to kVK_UpArrow. Command with an arrow goes
    /// to the end of a line.
    pub fn switch_held() -> bool {
        // SAFETY: a plain CoreGraphics query with no pointers.
        let flags = unsafe { CGEventSourceFlagsState(HID_SYSTEM) };
        flags & COMMAND != 0 && down(&[48]) || flags & CONTROL != 0 && down(&[123, 124, 125, 126])
    }

    /// The pointer, in screen points.
    pub fn cursor() -> Option<(f64, f64)> {
        // SAFETY: a null source is allowed; the event is checked for null and released after reading its location.
        unsafe {
            let e = CGEventCreate(std::ptr::null());
            if e.is_null() {
                return None;
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            Some((p.x, p.y))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod io {
    use super::Idle;
    use std::time::Duration;

    pub fn idle() -> Idle {
        Idle { keys: Duration::MAX, buttons: Duration::MAX, clicks: Duration::MAX, motion: Duration::MAX }
    }

    pub fn held() -> bool {
        false
    }

    pub fn return_held() -> bool {
        false
    }

    pub fn switch_held() -> bool {
        false
    }

    pub fn cursor() -> Option<(f64, f64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn the_owner_is_told_once_in_a_task_that_it_waits() {
        let shared = Shared::new(crate::config::Config::default());
        // A message that waits ends each hold at once.
        let (tx, rx) = crossbeam_channel::unbounded();
        tx.send(()).unwrap();
        for _ in 0..2 {
            shared.push_feed(FeedKind::User, "Put BOX-484 in the list");
            hold(&mut Reflexes::default(), &shared, &rx);
            hold(&mut Reflexes::default(), &shared, &rx);
        }
        assert_eq!(shared.ui.lock().feed.iter().filter(|f| f.text == WAITS).count(), 2, "one in each task");
    }

    #[test]
    fn a_press_waits_for_a_pause_in_the_typing_and_says_so() {
        let shared = Shared::new(crate::config::Config::default());
        let (began, told) = (Instant::now(), std::cell::Cell::new(false));
        until_a_pause(&shared, || {
            told.set(told.get() || shared.waits_for_typing.load(Ordering::SeqCst));
            if began.elapsed() < MS(1300) { MS(100) } else { MS(500) }
        });
        assert!(began.elapsed() >= MS(1300) && told.get() && !shared.waits_for_typing.load(Ordering::SeqCst));
        // A stop ends it, however long they type.
        shared.request_stop();
        until_a_pause(&shared, || MS(100));
    }

    #[test]
    fn only_what_the_task_s_last_step_brought_up_is_pushed_back() {
        let (long, now) = (Duration::MAX, MS(30));
        let (question, window) = (Some(true), Some(false));
        for (went, typing, clicked, opened, stepped, is, what) in [
            (long, false, long, None, MS(1200), Some(true), "a new tab after a step"),
            (long, false, long, question, MS(17000), Some(true), "an alert that comes late"),
            (long, false, long, window, MS(17000), None, "another program opens a browser window for the owner"),
            (long, true, long, window, MS(17000), Some(true), "a browser window that comes late while they type"),
            (long, true, long, None, MS(17000), Some(true), "it comes late while they type, and its window is not seen yet"),
            (long, false, long, None, MS(4500), None, "a swipe, or an alert that is not seen yet"),
            (now, true, long, question, now, Some(false), "a click in the Dock, Command+Tab or the search of macOS"),
            (long, false, MS(300), question, MS(4500), Some(true), "an alert just after a click in their own text"),
            (long, false, MS(1300), None, now, Some(true), "a click in their own text, then a press"),
            (long, false, MS(1900), window, MS(5000), None, "a link in their own app opens a new window there"),
            (long, false, MS(300), None, MS(2500), None, "a link in their own app, or a late tab just after a click"),
            (long, true, MS(900), None, MS(3100), Some(true), "that tab, and they type on after the click"),
        ] {
            assert_eq!(by_itself(went, typing, a_link(clicked, stepped), opened, stepped), is, "{what}");
        }
    }

    #[test]
    fn a_click_that_nobody_can_have_meant_for_the_page_is_no_sign() {
        assert!(too_soon(MS(100), MS(150)) && too_soon(MS(500), MS(700)), "just after it came");
        assert!(!too_soon(MS(100), MS(600)), "they saw it and clicked on it");
        assert!(!too_soon(MS(160), MS(150)) && !too_soon(Duration::MAX, MS(150)), "before it came: in the Dock, or none");
    }

    #[test]
    fn only_input_in_its_own_app_pauses_a_task_in_the_background() {
        let at = |keys, buttons, front: bool, under: bool| in_its_app(MS(100), idle(keys, buttons, 0), || front, || under);
        assert!(at(20, 9000, true, false), "a key in it");
        assert!(at(9000, 20, false, true), "a click or a scroll on it");
        assert!(!at(20, 9000, false, true), "a key in another app, with the pointer over its window");
        assert!(!at(9000, 20, true, false), "a click on Gnomon's card while it is in front");
        assert!(!at(9000, 9000, true, true), "the pointer only passes");
    }

    fn idle(keys: u64, buttons: u64, motion: u64) -> Idle {
        Idle { keys: MS(keys), buttons: MS(buttons), clicks: MS(buttons), motion: MS(motion) }
    }

    fn el(role: &str, label: &str) -> Element {
        Element { role: role.into(), label: label.into(), frame: (0.0, 0.0, 10.0, 10.0) }
    }

    #[test]
    fn owner_input_counts_only_after_our_own_has_landed() {
        // Our last input 2 s ago: a key 500 ms ago is the owner's.
        assert!(owner_acted(MS(2000), idle(500, 9000, 9000), 0.0));
        // A key 1.95 s ago is within the settle margin of our own input: ours.
        assert!(!owner_acted(MS(2000), idle(1950, 9000, 9000), 0.0));
        // Before our input: not since.
        assert!(!owner_acted(MS(2000), idle(3000, 3000, 3000), 50.0));
        assert!(owner_acted(MS(2000), idle(9000, 100, 9000), 0.0), "a click or a scroll");
        assert!(!owner_acted(MS(100), idle(0, 0, 0), 50.0), "nothing counts inside the settle margin");
    }

    #[test]
    fn small_mouse_jitter_is_not_the_owner() {
        assert!(!owner_acted(MS(2000), idle(9000, 9000, 100), 3.0));
        assert!(owner_acted(MS(2000), idle(9000, 9000, 100), 40.0));
    }

    #[test]
    fn hold_ends_after_a_quiet_stretch_and_activity_restarts_it() {
        let t0 = Instant::now();
        let mut h = Hold::new(t0, (100.0, 100.0));
        let still = idle(60_000, 60_000, 60_000);
        assert_eq!(h.step(t0 + MS(600), still, (100.0, 100.0)), HoldStep::Wait);
        // A key since the last poll: active again.
        assert_eq!(h.step(t0 + MS(1000), idle(100, 60_000, 60_000), (100.0, 100.0)), HoldStep::Wait);
        assert_eq!(h.step(t0 + MS(2100), still, (100.0, 100.0)), HoldStep::Wait, "1.1 s since the key");
        // A jitter of 2 points does not restart it.
        assert_eq!(h.step(t0 + MS(2250), idle(60_000, 60_000, 10), (102.0, 101.0)), HoldStep::Quiet);
    }

    #[test]
    fn hold_gives_up_when_the_owner_never_stops() {
        let t0 = Instant::now();
        let mut h = Hold::new(t0, (0.0, 0.0));
        let mut x = 0.0;
        let mut last = HoldStep::Wait;
        let mut t = t0;
        while last == HoldStep::Wait {
            t += MS(500);
            x += 50.0;
            last = h.step(t, idle(60_000, 60_000, 10), (x, 0.0));
        }
        assert_eq!(last, HoldStep::GiveUp);
        assert!(t.duration_since(t0) >= HOLD_CAP);
    }

    #[test]
    fn a_title_that_grows_is_the_same_window() {
        assert!(same_window("TextEdit | Untitled", "TextEdit | Untitled \u{2014} Edited"));
        assert!(same_window("Calculator | ", "Calculator | "));
        assert!(!same_window("TextEdit | Untitled", "TextEdit | Notes"));
        assert!(!same_window("TextEdit | Untitled", "Safari | Untitled"));
    }

    #[test]
    fn a_changed_screen_names_what_is_in_front_now() {
        assert_eq!(changed_line(Some("Notes | A"), Some("Notes | A"), Ok(())), None);
        assert_eq!(changed_line(None, Some("Notes | A"), Ok(())), None, "nothing seen: no check");
        assert_eq!(
            changed_line(Some("Notes | A"), Some("Safari | Inbox"), Ok(())).as_deref(),
            Some("not run: the screen changed since you chose this (now: Safari, Inbox)")
        );
        let covered = |by: &str| changed_line(Some("Calculator | "), Some("Calculator | "), Err(by.into())).unwrap();
        assert!(covered("").starts_with("not run: that control is covered or moved (now: Calculator): an open menu"));
        assert!(covered("the window TextEdit, note").contains("at its place is the window TextEdit, note;"));
    }

    #[test]
    fn the_dialog_line_names_it_and_its_buttons() {
        let inside = [el("AXStaticText", "Save changes?"), el("AXButton", "Cancel"), el("AXButton", "Save")];
        assert_eq!(
            modal_line("", &inside),
            "A dialog is open in front: \u{201c}Save changes?\u{201d}, buttons \u{201c}Cancel\u{201d}, \u{201c}Save\u{201d}. Deal with it first."
        );
        assert!(modal_line("Print", &[]).starts_with("A dialog is open in front: \u{201c}Print\u{201d}, buttons none listed."));
    }

    #[test]
    fn a_click_by_id_means_that_listed_control() {
        let mut a = el("AXButton", "One");
        a.frame = (0.0, 0.0, 10.0, 10.0);
        let mut b = el("AXButton", "Two");
        b.frame = (20.0, 0.0, 10.0, 10.0);
        let call = ToolCall { id: "c".into(), name: "click".into(), args: serde_json::json!({"id": 2, "target": "Two"}) };
        assert_eq!(click_target(&call, &[a.clone(), b.clone()]), Some(b));
        let by_point = ToolCall { id: "c".into(), name: "click".into(), args: serde_json::json!({"x": 5, "y": 5}) };
        assert_eq!(click_target(&by_point, &[]), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_text_box_under_gnomons_card_gets_the_keyboard_and_a_button_there_gets_nothing() {
        use crate::ax::made_up::{show, Screen};
        let shared = Shared::new(crate::config::Config::default());
        let (_tx, rx) = crossbeam_channel::unbounded::<()>();
        let (note, send) = (el("AXTextArea", "Note"), Element { frame: (50.0, 0.0, 10.0, 10.0), ..el("AXButton", "Send") });
        let click = |id: usize, over: &'static str| {
            let beside = Some(Box::new(Screen { bundle: over, ..Screen::default() }));
            show(Screen { app: "Safari", bundle: "com.apple.Safari", idle: Some((note.clone(), String::new())), beside, ..Screen::default() });
            let call = ToolCall { id: "c".into(), name: "click".into(), args: serde_json::json!({"id": id}) };
            let mut on = Reflexes { on: true, seen_at: Some(Instant::now()), ..Default::default() };
            before(&mut on, &shared, &rx, &call, &[note.clone(), send.clone()]).map(|(said, _)| said).unwrap_or_default()
        };
        const GNOMON: &str = "dev.sundial-rust.gnomon";
        assert!(click(1, GNOMON).starts_with("ok; clicked text box"), "{}", click(1, GNOMON));
        assert!(!click(2, GNOMON).starts_with("ok") && !click(1, "com.apple.Safari").starts_with("ok"));
    }

    #[test]
    fn off_or_not_a_hand_runs_as_before() {
        let shared = Shared::new(crate::config::Config::default());
        let (_tx, rx) = crossbeam_channel::unbounded::<()>();
        let call = ToolCall { id: "c".into(), name: "click".into(), args: serde_json::json!({}) };
        assert_eq!(before(&mut Reflexes::default(), &shared, &rx, &call, &[]), None);
        let mut on = Reflexes { on: true, seen_at: Some(Instant::now()), ..Default::default() };
        let say = ToolCall { name: "done".into(), ..call };
        assert_eq!(before(&mut on, &shared, &rx, &say, &[]), None);
    }
}
