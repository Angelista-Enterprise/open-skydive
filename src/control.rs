//! Mouse and keyboard control.
//!
//! Movement is animated with an ease-in-out curve at the configured speed so
//! you can follow what Open Skydive is doing; every intermediate step checks for
//! a stop or a takeover, so it yields to you within one frame.

use crate::config::MouseSpeed;
use crate::guard::{Input, Target, Verdict};
use crate::shared::Shared;
use crate::{ax, guard};
use anyhow::{anyhow, bail, Result};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub(crate) mod linux;

/// Between a held key and the click it goes with.
const HOLD_LEAD: Duration = Duration::from_millis(30);
/// A drag's pointer path: this many steps, one each tick (about 0.4 s), then the pause over the target.
const DRAG_STEPS: u32 = 30;
const DRAG_TICK: Duration = Duration::from_millis(12);
const DROP_PAUSE: Duration = Duration::from_millis(250);
/// Gnomon's sheet takes the mouse only once the pointer is over its card: time for that before the last look at whose
/// window it is.
const ARRIVED: Duration = Duration::from_millis(40);
/// A terminal shows typed text a little later: the owner is asked about what stands there by then.
const SHOWN: Duration = Duration::from_millis(500);
/// A "Reply" or "Comment" this soon after the agent typed posts what it typed.
const TYPED_POSTS_WITHIN: Duration = Duration::from_secs(600);

pub struct Controller {
    backend: Backend,
    shared: Arc<Shared>,
    /// Screen size and when it was read: asked for on every action, so
    /// cached (displays rarely change mid-task).
    screen: std::cell::Cell<Option<((i32, i32), Instant)>>,
    /// The app under a point, and the apps that may have the keyboard (`ax`, or a test's own).
    app_at: fn(i32, i32) -> Option<String>,
    apps_with_keys: fn() -> Vec<String>,
    pub know: Known,
}

/// What the last gate ([`Controller::gate`]) takes into account besides what an input goes to.
#[derive(Default)]
pub struct Known {
    /// Why the next press, key or drop is asked about whatever it goes to: the model flagged it.
    pub flag: Option<String>,
    /// What the model calls the control it clicks.
    pub said: String,
    /// The app that was at the place of a click when it began: the click goes to that one or nowhere.
    pub at: Option<String>,
    /// What the owner said yes to: the next input goes there or nowhere.
    pub pass: Option<Target>,
    /// The task in the user's words: an address that it names is theirs (`guard::carries`).
    pub task: String,
    /// When the agent last typed, in which window of which app, and whether the task that runs did it.
    typed: Option<(Instant, Option<u32>, String)>,
    in_task: bool,
    /// What it typed last, for a box that cannot be read.
    pub wrote: String,
    /// All that it typed in this task.
    mine: Vec<String>,
    /// The window with a page that could not be read and that the owner said yes to.
    cleared: Option<(Option<u32>, String)>,
}

impl Known {
    /// Another task begins: what the owner said yes to in the last one is over.
    pub fn new_task(&mut self) {
        (self.in_task, self.cleared) = (false, None);
        self.wrote.clear();
        self.mine.clear();
    }

    /// The agent types `text` now.
    pub fn writes(&mut self, text: &str) {
        self.wrote = text.to_string();
        self.mine.extend(Some(text.trim().to_string()).filter(|t| !t.is_empty()));
    }

    /// Whether `held` is nothing but what the agent typed in this task.
    pub fn all_mine(&self, held: &str) -> bool {
        self.mine.iter().fold(held.to_string(), |left, own| left.replace(own, "")).trim().is_empty()
    }

    /// Whether the task that runs typed something.
    pub fn typed(&self) -> bool {
        self.in_task
    }

    /// Another step begins.
    pub fn new_step(&mut self) {
        (self.flag, self.pass, self.at) = (None, None, None);
        self.said.clear();
    }

    /// The owner said yes to an input that goes `to` there.
    pub fn allow(&mut self, to: Target) {
        if to.unread {
            self.cleared = Some((to.window, to.screen.clone()));
        }
        self.pass = Some(Target { unread: false, ..to });
    }
}

/// The input backend: enigo everywhere, plus a uinput virtual device on Linux
/// Wayland, where enigo cannot drive native windows. The uinput variant is a
/// handle to the process-wide device shared by every Controller; Enigo is the
/// large variant, hence the allow.
#[allow(clippy::large_enum_variant)]
enum Backend {
    Enigo(Enigo),
    #[cfg(target_os = "linux")]
    Uinput(std::sync::Arc<std::sync::Mutex<linux::Uinput>>),
    /// Where the pointer is, and what was sent.
    #[cfg(test)]
    Fake((i32, i32), Vec<String>),
}

/// The tests run on the Mac that the owner works on: none of them reaches its pointer, its keys, its apps or its voice.
pub const NOT_IN_A_TEST: &str = "not in a test";

/// Raised when the user stops or takes over mid-action.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "interrupted by the user")
    }
}
impl std::error::Error for Interrupted {}

/// An input that the last gate holds back: it needs the owner's yes.
#[derive(Debug)]
pub struct Ask {
    /// The question, in the words of what is really there.
    pub what: String,
    pub why: String,
    /// The button or key that sends the text of one box, when it is sure to do that and nothing else.
    pub sends: Option<String>,
    /// Where it goes: a point, or the keyboard.
    pub at: Option<(i32, i32)>,
    pub to: Target,
}

impl std::fmt::Display for Ask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stopped: what is there now needs the owner's OK first ({}). Do that one with click, so that they are asked.", self.why)
    }
}
impl std::error::Error for Ask {}

/// The size of the main display `now`, and without one the `last` that was good.
fn sized(now: Option<(i32, i32)>, last: Option<(i32, i32)>) -> (i32, i32) {
    now.filter(|(w, h)| *w > 0 && *h > 0).or(last).unwrap_or((1440, 900))
}

struct BusyGuard<'a>(&'a Shared);
impl<'a> BusyGuard<'a> {
    fn new(s: &'a Shared) -> Self {
        s.agent_busy.store(true, Ordering::SeqCst);
        s.agent_acted.store(true, Ordering::SeqCst);
        s.agent_input_seq.fetch_add(1, Ordering::SeqCst);
        Self(s)
    }
}
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        // The watcher allows a settling window after this (see watch.rs),
        // so the tail of our own motion isn't mistaken for the user's.
        self.0.agent_busy.store(false, Ordering::SeqCst);
        crate::sentinel::own_input_done();
    }
}

impl Controller {
    pub fn new(shared: Arc<Shared>) -> Result<Self> {
        let backend = Self::make_backend()?;
        Ok(Self {
            backend,
            shared,
            screen: std::cell::Cell::new(None),
            app_at: ax::app_at,
            apps_with_keys: ax::apps_with_keys,
            know: Known::default(),
        })
    }

    /// On Linux Wayland, prefer the uinput virtual device (enigo cannot drive
    /// native Wayland windows there); `OPEN_SKYDIVE_INPUT=enigo` forces enigo.
    #[cfg(target_os = "linux")]
    fn make_backend() -> Result<Backend> {
        let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
        let force_enigo = std::env::var("OPEN_SKYDIVE_INPUT").is_ok_and(|v| v == "enigo");
        if !wayland.is_empty() && !force_enigo {
            match linux::shared() {
                Ok(dev) => {
                    log::info!("input backend: uinput virtual device");
                    return Ok(Backend::Uinput(dev));
                }
                Err(e) => {
                    log::warn!("uinput backend unavailable ({e}); falling back to enigo");
                }
            }
        }
        Ok(Backend::Enigo(Self::new_enigo()?))
    }

    #[cfg(not(target_os = "linux"))]
    fn make_backend() -> Result<Backend> {
        Ok(Backend::Enigo(Self::new_enigo()?))
    }

    fn new_enigo() -> Result<Enigo> {
        anyhow::ensure!(!cfg!(test), NOT_IN_A_TEST);
        let settings = Settings {
            release_keys_when_dropped: true,
            open_prompt_to_get_permissions: true,
            ..Settings::default()
        };
        Enigo::new(&settings).map_err(|e| anyhow!("input control unavailable: {e}"))
    }

    /// Main display size in points (the coordinate space of all actions).
    pub fn screen_size(&self) -> (i32, i32) {
        if let Some((size, at)) = self.screen.get()
            && at.elapsed() < Duration::from_secs(2)
        {
            return size;
        }
        let size = match &self.backend {
            // enigo keeps the display that was there when it began. After a cable or a screen that slept that one is 0 by 0,
            // and no control was on the screen any more, for as long as the app ran (mini, 2026-12-27).
            Backend::Enigo(enigo) => sized(ax::main_size().or_else(|| enigo.main_display().ok()), self.screen.get().map(|(size, _)| size)),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .screen_size(),
            #[cfg(test)]
            Backend::Fake(..) => (1440, 900),
        };
        self.screen.set(Some((size, Instant::now())));
        size
    }

    pub fn cursor(&self) -> (i32, i32) {
        match &self.backend {
            // It counts from the bottom of that display.
            Backend::Enigo(enigo) => {
                let (x, y) = enigo.location().unwrap_or((0, 0));
                let off = ax::main_size().zip(enigo.main_display().ok()).map_or(0, |(now, then)| now.1 - then.1);
                (x, y + off)
            }
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u.lock().unwrap_or_else(|e| e.into_inner()).cursor(),
            #[cfg(test)]
            Backend::Fake(at, _) => *at,
        }
    }

    fn check(&self) -> Result<()> {
        if self.shared.halted() {
            bail!(crate::halt::STOPPED);
        }
        if self.shared.stop_requested() || self.shared.takeover.load(Ordering::SeqCst) {
            return Err(Interrupted.into());
        }
        Ok(())
    }

    /// Whether the hands may act at (x, y): never on Docklane, Gnomon or an app of the owner's list (`guard::refusal`).
    fn free_at(&self, x: i32, y: i32) -> Result<()> {
        self.free((self.app_at)(x, y))
    }

    fn free(&self, apps: impl IntoIterator<Item = String>) -> Result<()> {
        let never = &self.shared.config.read().behavior.never_apps;
        if let Some(why) = apps.into_iter().find_map(|b| guard::refusal(&b, never)) {
            log::warn!("control: stopped at an app the hands keep out of");
            bail!("{why}");
        }
        Ok(())
    }

    /// Moves to (x, y) to press or scroll there: what is under it counts when the pointer is there ([`Self::gate`]).
    fn arrive(&mut self, x: i32, y: i32) -> Result<(i32, i32)> {
        self.move_to(x, y)?;
        std::thread::sleep(ARRIVED);
        Ok(self.clamp(x, y))
    }

    /// What an input goes to now: the control at a point, or what has the keyboard.
    fn reach(&self, at: Option<(i32, i32)>) -> Target {
        let mut to = ax::reached(at.map(|(x, y)| (x as f64, y as f64)));
        let k = &self.know;
        to.typed = k.typed.as_ref().is_some_and(|(t, window, app)| t.elapsed() < TYPED_POSTS_WITHIN && (k.in_task || *window == to.window && *app == to.app));
        for own in &k.mine {
            to.picked = to.picked.replace(own, "");
        }
        to.unread &= !k.cleared.as_ref().is_some_and(|(window, screen)| *window == to.window && *screen == to.screen);
        to
    }

    /// [`Self::reach`] as the owner is asked about it: with the text that a click on “Send” sends.
    pub fn look(&self, at: Option<(i32, i32)>) -> Target {
        let mut to = self.reach(at);
        if at.is_some() {
            let keys = ax::reached(None);
            // Not what stands in the address bar: no button of a page sends that (2026-12-27).
            to.held = keys.held.filter(|_| keys.window == to.window && (keys.page || !to.page || !crate::apps::is_browser(&to.app)));
        }
        if to.held.is_none() && to.typed {
            to.wrote = self.know.wrote.clone();
        }
        to
    }

    /// [`Self::look`] with all that a yes is about: what stands beside the control, what the boxes of its window hold, and
    /// the price. It is read for the question, after the yes and as the input goes out, and all three must be the same.
    pub fn look_whole(&self, at: Option<(i32, i32)>) -> Target {
        let mut to = self.look(at);
        let all = crate::textmode::whole(ax::window_list().0);
        // The list shows the end of a long text only.
        let long = |e: &ax::Element| {
            let (name, held) = e.label.split_once(": ")?;
            held.starts_with('…').then(|| ax::held_in(e)).flatten().map(|h| format!("{name}: {h}"))
        };
        let browser = to.page || crate::apps::is_browser(&to.app);
        let page = browser.then(ax::web_area).flatten();
        to.form = crate::textmode::filled(&all, page, browser).into_iter().map(|e| long(e).unwrap_or_else(|| e.label.clone())).collect();
        // An order went out with no colour, and its question did not say so (Engine's round, 2026-12-26).
        if let Some(page) = page.filter(|_| !to.form.is_empty()) {
            // A menu with nothing chosen can give no value at all. So does a button that opens a menu, as “More actions” beside
            // a message: there it is no part of what is sent.
            let form = to.form.len() > 1 || !(to.sends_typed() || guard::sends_text(&to.name));
            let empty = |e: &&ax::Element| ax::held_in(e).map_or(form && e.role == "AXPopUpButton", |held| held.trim().is_empty());
            to.form.extend(crate::textmode::blank(&all, page).take(8).filter(empty).map(|e| format!("{}: empty", e.label)));
            to.form.extend(crate::textmode::unchosen(&all, page));
        }
        // The list moved while the owner read the question, and their yes for the row of Mira Bakker went to the one of
        // Sam de Wit: the same name at the same place (2026-12-26). A key presses the button that has the keyboard.
        if !to.name.is_empty() && !guard::text_entry(&to.role) {
            let (x, y, w, h) = to.frame;
            let point = at.map_or((x + w / 2.0, y + h / 2.0), |(x, y)| (x.into(), y.into()));
            to.no_row = crate::textmode::no_row(&to.name, point, &all);
            to.beside = crate::textmode::which(&to.name, point, &all).or_else(|| guard::pays(&to.name).then(|| crate::textmode::price(point, &all)).flatten());
        }
        to
    }

    /// The rule for an input that goes out now: Err when it never goes, else what it goes to and why it needs a yes.
    fn judge(&self, input: Input, at: Option<(i32, i32)>) -> Result<(Target, Option<String>)> {
        self.check()?;
        match at {
            Some((x, y)) => self.free_at(x, y)?,
            None => self.free((self.apps_with_keys)()).map_err(|e| if e.to_string() == guard::KEPT_OUT { anyhow!(guard::KEYS_OUT) } else { e })?,
        }
        let to = self.reach(at);
        self.placed(input, at, &to)?;
        // The menu of an editor pastes into its terminal.
        if matches!(input, Input::Press(_)) && guard::pastes(&to.name) && (to.terminal() || ax::reached(None).terminal()) {
            bail!(guard::NO_PASTE);
        }
        let b = &self.shared.config.read().behavior;
        match guard::last_look(input, &to, &b.never_apps, b.confirm_sends) {
            Verdict::Block(why) => bail!("{why}"),
            Verdict::Confirm(why) | Verdict::Review(why) => Ok((to, Some(why))),
            Verdict::Allow => {
                let why = if b.confirm_sends { self.says_yes_to(input, at, &to).or_else(|| self.goes_to(input, &to)) } else { None };
                Ok((to, why))
            }
        }
    }

    /// Err when a text of another app's task would go in a private app where the owner did not send it, and for all that
    /// comes after it in that task.
    fn placed(&self, input: Input, at: Option<(i32, i32)>, to: &Target) -> Result<()> {
        let Some(place) = self.shared.place.lock().clone() else { return Ok(()) };
        // “Paste” of a menu goes to the box with the keyboard.
        let paste = matches!(input, Input::Press(_)) && guard::pastes(&to.name);
        let (input, at, to) = if paste { (Input::Key("cmd+v"), None, &self.reach(None)) } else { (input, at, to) };
        let mut to = to.clone();
        // The owner's yes to a page that cannot be read says not where a text goes.
        if self.know.cleared.is_some() {
            to.unread = ax::reached(at.map(|(x, y)| (x as f64, y as f64))).unread;
        }
        // A box with no name goes by what it holds, and that changes while it is typed.
        let name = to.name.trim_matches(['\u{2026}', ' ']);
        if !name.is_empty() && self.know.wrote.contains(name) {
            to.name.clear();
        }
        let apps = at.map_or_else(self.apps_with_keys, |(x, y)| (self.app_at)(x, y).into_iter().collect());
        let mut needs = self.shared.needs.lock();
        if needs.is_none() {
            *needs = guard::misplaced(input, &to, &apps, place.as_ref());
        }
        if needs.is_some() { Err(anyhow!(guard::NOWHERE)) } else { Ok(()) }
    }

    /// Why a “Yes” waits: the words above it say that it deletes, sends or pays.
    fn says_yes_to(&self, input: Input, at: Option<(i32, i32)>, to: &Target) -> Option<String> {
        let key = if let Input::Key(k) = input { pressed(k).map(|(_, k)| k) } else { None };
        let own = (matches!(input, Input::Press(_)) || matches!(key, Some(Key::Return | Key::Space))) && !guard::text_entry(&to.role) && guard::says_yes(&to.name);
        // Return presses the default button, whatever has the keyboard.
        let default = key == Some(Key::Return) && to.role != "AXTextArea" && guard::says_yes(&to.default);
        if !own && !default {
            return None;
        }
        let all = ax::window_list().0;
        let name = if own { &to.name } else { &to.default };
        let (x, y, w, h) = to.frame;
        let point = if own {
            Some(at.map_or((x + w / 2.0, y + h / 2.0), |(x, y)| (x.into(), y.into())))
        } else {
            // Two of that name: any of them can be the one, so all texts count.
            let mut named = all.iter().filter(|e| e.role == "AXButton" && ax::own_name(&e.label) == name);
            named.next().filter(|_| named.next().is_none()).map(ax::Element::center)
        };
        let texts = point.map_or_else(|| all.iter().filter(|e| e.role == "AXStaticText").map(|e| e.label.as_str()).collect(), |p| crate::textmode::above(p, &all));
        let risky = texts.into_iter().find(|t| guard::risky_words(t))?;
        Some(format!("Click “{}” under “{}”", name.trim(), crate::tools::ellipsize(risky, 120)))
    }

    /// Why Return in the address bar of a browser waits: the rule for `open_url`.
    fn goes_to(&self, input: Input, to: &Target) -> Option<String> {
        let enter = matches!(input, Input::Key(k) if pressed(k).is_some_and(|(_, k)| k == Key::Return));
        if !enter || to.page || self.know.task.is_empty() || !guard::text_entry(&to.role) || !crate::apps::is_browser(&to.app) {
            return None;
        }
        let text = to.held.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(&self.know.wrote);
        guard::address(text).then(|| guard::carries(text, &self.know.task))?
    }

    /// The one last gate. Every input passes it just before it goes out, whoever asks for it and by whatever way: it goes,
    /// it is held back until the owner says yes ([`Ask`]), or it never goes. Ok(true): the owner said yes to it, so it
    /// goes out once and is not tried a second time in another way.
    fn gate(&mut self, input: Input, at: Option<(i32, i32)>) -> Result<bool> {
        let (to, rule) = self.judge(input, at)?;
        let does = matches!(input, Input::Press(_) | Input::Drop | Input::Key(_));
        let why = rule.or(self.know.flag.take_if(|_| does));
        let pass = self.know.pass.take_if(|_| !matches!(input, Input::Over));
        let asks = why.is_some() || pass.is_some();
        if asks {
            if pass.is_none() && to.terminal() {
                std::thread::sleep(SHOWN);
            }
            let to = self.look_whole(at);
            // The whole window took a while to read: once more what is there now.
            if pass.as_ref() != Some(&to) || !self.reach(at).still(&to) {
                return Err(Ask { what: to.question(input), why: why.unwrap_or_default(), sends: to.sends_by_name(input), at, to }.into());
            }
        }
        if types(input) && !to.searches() {
            (self.know.typed, self.know.in_task) = (Some((Instant::now(), to.window, to.app)), true);
        }
        if !matches!(input, Input::Over) {
            self.shared.acted.store(true, Ordering::SeqCst);
        }
        Ok(asks)
    }

    fn speed(&self) -> MouseSpeed {
        self.shared.config.read().behavior.mouse_speed
    }

    fn clamp(&self, x: i32, y: i32) -> (i32, i32) {
        let (w, h) = self.screen_size();
        (x.clamp(0, (w - 1).max(0)), y.clamp(0, (h - 1).max(0)))
    }

    // Backend dispatch: every direct call into the input backend goes through
    // one of these, so the public API above does not change with the backend.
    // They take the `backend` field by reference rather than `&mut self`,
    // because the callers hold a BusyGuard, which borrows `self.shared`.

    /// The one lock of a task in the background: the pointer and the keys are the owner's. Each input passes here last.
    fn drives() -> Result<()> {
        if ax::background().is_some() {
            bail!(guard::NEEDS_DRIVE);
        }
        Ok(())
    }

    fn raw_move(backend: &mut Backend, x: i32, y: i32) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => enigo
                .move_mouse(x, y, Coordinate::Abs)
                .map_err(|e| anyhow!("move: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .move_to(x, y),
            #[cfg(test)]
            Backend::Fake(at, _) => {
                *at = (x, y);
                Ok(())
            }
        }
    }

    fn raw_button(backend: &mut Backend, button: Button, direction: Direction) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => enigo
                .button(button, direction)
                .map_err(|e| anyhow!("button: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => {
                let mut dev = u.lock().unwrap_or_else(|e| e.into_inner());
                match direction {
                    Direction::Press => dev.button(button, true),
                    Direction::Release => dev.button(button, false),
                    Direction::Click => {
                        dev.button(button, true)?;
                        dev.button(button, false)
                    }
                }
            }
            #[cfg(test)]
            Backend::Fake(at, sent) => {
                sent.push(format!("{direction:?} {at:?}"));
                Ok(())
            }
        }
    }

    fn raw_click(
        backend: &mut Backend,
        x: i32,
        y: i32,
        button: Button,
        count: u32,
    ) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => fast::click(enigo, x, y, button, count),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .click(x, y, button, count),
            #[cfg(test)]
            Backend::Fake(_, sent) => {
                sent.push(format!("click {:?}{}", (x, y), " again".repeat(count as usize - 1)));
                Ok(())
            }
        }
    }

    fn raw_scroll(backend: &mut Backend, dx: i32, dy: i32) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => {
                if dy != 0 {
                    enigo
                        .scroll(dy, Axis::Vertical)
                        .map_err(|e| anyhow!("scroll: {e}"))?;
                }
                if dx != 0 {
                    enigo
                        .scroll(dx, Axis::Horizontal)
                        .map_err(|e| anyhow!("scroll: {e}"))?;
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .scroll(dx, dy),
            #[cfg(test)]
            Backend::Fake(_, sent) => {
                sent.push(format!("scroll {:?}", (dx, dy)));
                Ok(())
            }
        }
    }

    fn raw_key(backend: &mut Backend, key: Key, direction: Direction) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => enigo
                .key(key, direction)
                .map_err(|e| anyhow!("key: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => {
                let mut dev = u.lock().unwrap_or_else(|e| e.into_inner());
                match direction {
                    Direction::Press => dev.key(key, true),
                    Direction::Release => dev.key(key, false),
                    Direction::Click => {
                        dev.key(key, true)?;
                        dev.key(key, false)
                    }
                }
            }
            #[cfg(test)]
            Backend::Fake(_, sent) => {
                sent.push(format!("{key:?} {direction:?}"));
                Ok(())
            }
        }
    }

    fn raw_text(backend: &mut Backend, text: &str) -> Result<()> {
        Self::drives()?;
        match backend {
            Backend::Enigo(enigo) => enigo.text(text).map_err(|e| anyhow!("type: {e}")),
            #[cfg(target_os = "linux")]
            Backend::Uinput(u) => u
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .text(text),
            #[cfg(test)]
            Backend::Fake(_, sent) => {
                sent.push(text.into());
                Ok(())
            }
        }
    }

    pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        self.check()?;
        let (x, y) = self.clamp(x, y);
        self.free_at(x, y)?;
        let _busy = BusyGuard::new(&self.shared);
        let (sx, sy) = self.cursor();
        let dist = (((x - sx) as f32).powi(2) + ((y - sy) as f32).powi(2)).sqrt();
        let base = self.speed().move_millis() as f32;
        // Short hops are quicker than long sweeps.
        let millis = if base == 0.0 {
            0.0
        } else {
            (base * (0.35 + 0.65 * (dist / 900.0).min(1.0))).max(16.0)
        };
        if millis > 0.0 && dist > 2.0 {
            let start = Instant::now();
            let total = Duration::from_secs_f32(millis / 1000.0);
            loop {
                let t = (start.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.0);
                let e = ease_in_out(t);
                let cx = sx as f32 + (x - sx) as f32 * e;
                let cy = sy as f32 + (y - sy) as f32 * e;
                Self::raw_move(&mut self.backend, cx.round() as i32, cy.round() as i32)?;
                self.shared.set_agent_pos(cx.round() as i32, cy.round() as i32);
                if t >= 1.0 {
                    break;
                }
                if self.shared.stop_requested() {
                    return Err(Interrupted.into());
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        Self::raw_move(&mut self.backend, x, y)?;
        self.shared.set_agent_pos(x, y);
        self.shared.repaint();
        Ok(())
    }

    /// A click with a key kept pressed (cmd adds a row to a selection, shift extends it), or a plain one.
    pub fn click_holding(&mut self, x: i32, y: i32, button: Button, count: u32, hold: Option<&str>) -> Result<()> {
        let key = hold.map(name_to_key).transpose()?;
        if key.is_some_and(|k| !MODIFIERS.contains(&k)) {
            bail!("only cmd, ctrl, alt or shift can be held during a click");
        }
        let (x, y) = self.arrive(x, y)?;
        if button == Button::Middle && self.reach(Some((x, y))).terminal() {
            bail!(guard::NO_PASTE);
        }
        let count = self.gate_click(x, y, count)?;
        // Not by what is in front: when a panel closes, the app behind it can be in front as well.
        if self.know.at.take().is_some_and(|was| (self.app_at)(x, y).is_some_and(|now| now != was)) {
            bail!(guard::STRAYS);
        }
        let _busy = BusyGuard::new(&self.shared);
        if let Some(key) = key {
            Self::raw_key(&mut self.backend, key, Direction::Press)?;
            // The click takes the held keys from the window server: let the key arrive first.
            std::thread::sleep(HOLD_LEAD);
        }
        // Events that carry their own position and click count: a plain
        // button press goes where the OS thinks the cursor is (it can lag
        // the move) and is counted as a double-click when it follows the
        // previous click within the double-click time, wherever that was.
        let r = Self::raw_click(&mut self.backend, x, y, button, count);
        if let Some(key) = key {
            std::thread::sleep(HOLD_LEAD);
            Self::raw_key(&mut self.backend, key, Direction::Release)?;
        }
        r
    }

    pub fn click(&mut self, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        self.click_holding(x, y, button, count, None)
    }

    /// The gate for `count` clicks at (x, y), and how many of them go out: one yes is one press.
    fn gate_click(&mut self, x: i32, y: i32, count: u32) -> Result<u32> {
        let said = self.know.said.clone();
        Ok(if self.gate(Input::Press(&said), Some((x, y)))? { 1 } else { count.clamp(1, 3) })
    }

    /// Presses `e` through Accessibility, without moving the pointer. The inner error: it was not pressed, and why.
    pub fn press(&mut self, e: &ax::Element) -> Result<Result<(), &'static str>> {
        let (x, y) = ax::spot(e);
        let pass = self.know.pass.clone();
        self.gate_click(x.round() as i32, y.round() as i32, 1)?;
        let once = pass.is_some() || guard::risky_on(&e.role, ax::state_of(&e.label).0);
        Ok(match ax::press(e) {
            // The press went out and the app gave an error. It can have worked, so it is not done again with the pointer.
            Err(ax::REFUSED) if once => Ok(()),
            Err(why) => {
                self.know.pass = pass;
                Err(why)
            }
            Ok(()) => Ok(()),
        })
    }

    /// Reflex-speed click: jump straight to (x, y) and click there, with no
    /// easing and no reliance on the OS having caught up with the cursor
    /// move (on macOS the button events carry the position themselves and a
    /// fresh click count, so rapid clicks on different targets never turn
    /// into double-clicks). Still yields to a stop or takeover.
    pub fn click_at(&mut self, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        let (x, y) = self.clamp(x, y);
        // Found by its colour: in a game nothing there has a name.
        self.know.said = "the reflex target".into();
        let count = self.gate_click(x, y, count)?;
        let _busy = BusyGuard::new(&self.shared);
        self.shared.set_agent_pos(x, y);
        Self::raw_click(&mut self.backend, x, y, button, count)
    }

    /// Reflex-speed hover: jump straight to (x, y).
    pub fn move_instant(&mut self, x: i32, y: i32) -> Result<()> {
        let (x, y) = self.clamp(x, y);
        self.gate(Input::Over, Some((x, y)))?;
        let _busy = BusyGuard::new(&self.shared);
        self.shared.set_agent_pos(x, y);
        Self::raw_move(&mut self.backend, x, y)
    }

    /// A new enigo when the display is another one than when it began: its button goes down and up at a height that it counts
    /// from that display, so a drop would land somewhere else than where the gate looked. Never with the button down.
    fn renew(&mut self) -> Result<()> {
        if let Backend::Enigo(enigo) = &self.backend
            && let Some(now) = ax::main_size()
            && enigo.main_display().ok() != Some(now)
        {
            log::info!("control: another display, a new input");
            self.backend = Self::make_backend()?;
        }
        Ok(())
    }

    pub fn drag(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        self.renew()?;
        let to = self.clamp(to.0, to.1);
        self.free_at(from.0, from.1)?;
        // A file that is dropped on a chat or a page is shared. In the Dock the gate asks for the Trash by its name.
        let over = (self.app_at)(to.0, to.1);
        if over.as_deref() != Some("com.apple.dock") && (self.app_at)(from.0, from.1) != over {
            self.know.flag.get_or_insert_with(|| "Drop it in another app, which can share it".into());
        }
        // The owner is asked before the drag: with the button down they could not answer.
        let asked = self.gate(Input::Drop, Some(to))?;
        let agreed = self.look(Some(to));
        let from = self.arrive(from.0, from.1)?;
        self.gate(Input::Over, Some(from))?;
        {
            let _busy = BusyGuard::new(&self.shared);
            Self::raw_button(&mut self.backend, Button::Left, Direction::Press)?;
        }
        std::thread::sleep(Duration::from_millis(60));
        let r = self.drag_path(from, to);
        // The target shows that it takes the drop before the button is let go.
        std::thread::sleep(DROP_PAUSE);
        let end = self.cursor();
        let free = self.judge(Input::Drop, Some(end)).and_then(|(now, why)| {
            if now.still(&agreed) || !asked && why.is_none() {
                return Ok(());
            }
            let to = self.look_whole(Some(end));
            Err(Ask { what: to.question(Input::Drop), why: why.unwrap_or_default(), sends: None, at: Some(end), to }.into())
        });
        let _busy = BusyGuard::new(&self.shared);
        // The button must come up somewhere: not there, so where the drag began.
        if free.is_err() {
            let _ = Self::raw_move(&mut self.backend, from.0, from.1);
        }
        Self::raw_button(&mut self.backend, Button::Left, Direction::Release)?;
        r.and(free)
    }

    /// The pointer from `from` to `to` in small steps whatever the mouse speed is: an app starts a drag only after
    /// several drag events, and one jump gives it one.
    fn drag_path(&mut self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        for i in 1..=DRAG_STEPS {
            self.check()?;
            let t = ease_in_out(i as f32 / DRAG_STEPS as f32);
            let at = |a: i32, b: i32| (a as f32 + (b - a) as f32 * t).round() as i32;
            let (x, y) = (at(from.0, to.0), at(from.1, to.1));
            let _busy = BusyGuard::new(&self.shared);
            Self::raw_move(&mut self.backend, x, y)?;
            self.shared.set_agent_pos(x, y);
            std::thread::sleep(DRAG_TICK);
        }
        Ok(())
    }

    pub fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<()> {
        let at = self.arrive(x, y)?;
        self.gate(Input::Over, Some(at))?;
        let _busy = BusyGuard::new(&self.shared);
        Self::raw_scroll(&mut self.backend, dx, dy)
    }

    /// Type text, in chunks so a stop takes effect quickly.
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        let mut rest = text;
        while !rest.is_empty() {
            self.type_next(&mut rest)?;
        }
        Ok(())
    }

    /// `text` through Accessibility: as one edit at the caret (`ax::insert`), or as the value of a date field
    /// (`ax::set_when`). None: the keys have to type it.
    pub fn enter<T>(&mut self, text: &str, by: impl FnOnce(&str) -> Option<T>) -> Result<Option<T>> {
        self.gate(Input::Text(text), None)?;
        Ok(by(text))
    }

    /// Puts the keyboard of the app in a text box of a task in the background. False: it did not take it.
    pub fn focus(&mut self, e: &ax::Element) -> Result<bool> {
        let (x, y) = ax::spot(e);
        self.gate_click(x.round() as i32, y.round() as i32, 1)?;
        Ok(ax::keyboard_in(e))
    }

    /// Selects all of the box with the keyboard, for a task in the background.
    pub fn select_all(&mut self) -> Result<bool> {
        self.gate(Input::Key("cmd+a"), None)?;
        Ok(ax::select_all())
    }

    /// Types the next piece of `rest` and takes it off: the text up to a line break or a tab, or that one key. Each
    /// passes the gate: a line break can send, and both can bring the keyboard somewhere else.
    pub fn type_next(&mut self, rest: &mut &str) -> Result<()> {
        // Short input goes one key at a time: Calculator read only the first of "12*7=" sent as one event and
        // showed 1 (bench 2026-12-19). Long text keeps the fast path.
        const PER_KEY_MAX: usize = 40;
        let per_key = rest.chars().count() <= PER_KEY_MAX;
        let chunk = match self.speed() {
            MouseSpeed::Slow => 4,
            MouseSpeed::Normal => 24,
            MouseSpeed::Fast | MouseSpeed::Instant => 200,
        };
        let first = rest.chars().next().unwrap_or_default();
        let end = if first.is_control() { first.len_utf8() } else { rest.find(char::is_control).unwrap_or(rest.len()) };
        let (piece, after) = rest.split_at(end.min(rest.len()));
        match first {
            '\r' if after.starts_with('\n') => {}
            '\n' | '\r' => self.key_combo("enter")?,
            c if c.is_control() && c != '\t' => {}
            _ => {
                self.gate(Input::Text(piece), None)?;
                let chars: Vec<char> = piece.chars().collect();
                for part in chars.chunks(chunk) {
                    self.check()?;
                    self.free((self.apps_with_keys)())?;
                    // Another chat can come in front between two parts of a long text.
                    if self.shared.place.lock().is_some() {
                        self.placed(Input::Text(piece), None, &self.reach(None))?;
                    }
                    let _busy = BusyGuard::new(&self.shared);
                    if per_key {
                        for c in part {
                            Self::raw_text(&mut self.backend, c.encode_utf8(&mut [0; 4]))?;
                        }
                    } else {
                        Self::raw_text(&mut self.backend, &part.iter().collect::<String>())?;
                    }
                }
            }
        }
        *rest = after;
        Ok(())
    }

    /// Press a key combination such as `cmd+shift+t`, `enter`, `ctrl+c`.
    pub fn key_combo(&mut self, combo: &str) -> Result<()> {
        if answers_gnomon(combo) {
            bail!(guard::KEPT_OUT);
        }
        let keys = layout_free(parse_combo(combo)?);
        self.gate(Input::Key(combo), None)?;
        let _busy = BusyGuard::new(&self.shared);
        if keys.contains(&Key::Escape) {
            self.shared.own_escape();
        }
        if cfg!(target_os = "macos")
            && let Some(Key::Unicode(c)) = keys.iter().find(|k| matches!(k, Key::Unicode(_)))
        {
            // Not on the ANSI table: a lone character is typed as text (no
            // layout lookup); with modifiers it cannot be pressed safely.
            if keys.len() == 1 {
                return Self::raw_text(&mut self.backend, &c.to_string());
            }
            bail!("cannot press {combo:?}: {c:?} is not on a US keyboard");
        }
        let (mods, main) = keys.split_at(keys.len() - 1);
        for (i, m) in mods.iter().enumerate() {
            if let Err(e) = Self::raw_key(&mut self.backend, *m, Direction::Press) {
                // Release the modifiers pressed so far, in reverse order,
                // ignoring release errors, then report the failure.
                for held in mods[..i].iter().rev() {
                    let _ = Self::raw_key(&mut self.backend, *held, Direction::Release);
                }
                return Err(e);
            }
        }
        let r = Self::raw_key(&mut self.backend, main[0], Direction::Click);
        for m in mods.iter().rev() {
            let _ = Self::raw_key(&mut self.backend, *m, Direction::Release);
        }
        r?;
        Ok(())
    }
}

/// Whether `input` puts text in: letters, a letter key, or a paste.
pub fn types(input: Input) -> bool {
    match input {
        Input::Text(t) => !t.is_empty(),
        Input::Key(combo) => pressed(combo).is_some_and(|(held, key)| {
            let command = held.contains(&Key::Meta) || held.contains(&Key::Control);
            matches!(key, Key::Unicode(c) if !command || c == 'v')
        }),
        _ => false,
    }
}

/// Direct, unanimated clicks for the reflex engine.
pub(crate) mod fast {
    use anyhow::{anyhow, Result};
    use enigo::{Button, Enigo};

    #[cfg(target_os = "macos")]
    pub fn click(_enigo: &mut Enigo, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        use std::ffi::c_void;
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGPoint {
            x: f64,
            y: f64,
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreateMouseEvent(source: *const c_void, kind: u32, at: CGPoint, button: u32) -> *mut c_void;
            fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
            fn CGEventPost(tap: u32, event: *mut c_void);
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(cf: *const c_void);
        }
        const MOUSE_MOVED: u32 = 5;
        const CLICK_STATE: u32 = 1; // kCGMouseEventClickState
        const HID_TAP: u32 = 0; // kCGHIDEventTap
        let (down, up, cg_button) = match button {
            Button::Right => (3, 4, 1),
            Button::Middle => (25, 26, 2),
            _ => (1, 2, 0),
        };
        let at = CGPoint { x: x as f64, y: y as f64 };
        let post = |kind: u32, state: i64| -> Result<()> {
            // SAFETY: plain CoreGraphics C calls; a null source is allowed,
            // the event is checked for null and released after posting.
            unsafe {
                let ev = CGEventCreateMouseEvent(std::ptr::null(), kind, at, cg_button);
                if ev.is_null() {
                    return Err(anyhow!("click: could not create a mouse event"));
                }
                if state > 0 {
                    CGEventSetIntegerValueField(ev, CLICK_STATE, state);
                }
                CGEventPost(HID_TAP, ev);
                CFRelease(ev);
            }
            Ok(())
        };
        post(MOUSE_MOVED, 0)?;
        for n in 1..=count as i64 {
            post(down, n)?;
            post(up, n)?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn click(enigo: &mut Enigo, x: i32, y: i32, button: Button, count: u32) -> Result<()> {
        use enigo::{Coordinate, Direction, Mouse};
        enigo
            .move_mouse(x, y, Coordinate::Abs)
            .map_err(|e| anyhow!("move: {e}"))?;
        for _ in 0..count {
            enigo
                .button(button, Direction::Click)
                .map_err(|e| anyhow!("click: {e}"))?;
        }
        Ok(())
    }
}

fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

const MODIFIERS: [Key; 4] = [Key::Meta, Key::Control, Key::Alt, Key::Shift];

/// Parse `cmd+shift+t` style combos. The last key is the one pressed; the
/// others are held, and only a modifier can be: to hold a key is to press it.
pub fn parse_combo(combo: &str) -> Result<Vec<Key>> {
    if combo.is_empty() {
        bail!("empty key combo");
    }
    let parts: Vec<String> = combo
        .split(['+', '-'])
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    // "cmd+-" / "ctrl++" style combos lose the key in the split above.
    let parts = if parts.is_empty() || combo.ends_with("++") || combo.ends_with("+-") {
        let mut p = parts;
        p.push(combo.chars().last().unwrap_or('+').to_string());
        p
    } else {
        parts
    };
    let keys = parts.iter().map(|p| name_to_key(p)).collect::<Result<Vec<Key>>>()?;
    if keys.iter().rev().skip(1).any(|k| !MODIFIERS.contains(k)) {
        bail!("cannot press {combo:?}: only cmd, ctrl, alt and shift can be held");
    }
    Ok(keys)
}

/// What `combo` presses, however it is spelled: the modifiers held, each once and in one order, and the key. The guard
/// judges this and never the text. None when it cannot be read; then it is not pressed.
pub fn pressed(combo: &str) -> Option<(Vec<Key>, Key)> {
    let keys = parse_combo(combo).ok()?;
    let (key, held) = keys.split_last()?;
    Some((MODIFIERS.into_iter().filter(|m| held.contains(m)).collect(), *key))
}

/// Option+Space: Gnomon takes it in every app, and while its question waits this key says yes.
pub fn answers_gnomon(combo: &str) -> bool {
    pressed(combo).is_some_and(|(held, key)| key == Key::Space && held.contains(&Key::Alt))
}

/// enigo turns `Key::Unicode` into a key code by asking the keyboard layout
/// (TSMGetInputSourceProperty), which macOS only allows on the main thread:
/// from the agent thread it aborts the app. Use fixed ANSI key codes instead,
/// adding Shift for shifted characters.
#[cfg(target_os = "macos")]
fn layout_free(keys: Vec<Key>) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::with_capacity(keys.len() + 1);
    let n = keys.len();
    for (i, k) in keys.into_iter().enumerate() {
        match k {
            Key::Unicode(c) => match ansi_keycode(c) {
                Some((code, shift)) => {
                    if shift && i + 1 == n && !out.contains(&Key::Shift) {
                        out.push(Key::Shift);
                    }
                    out.push(Key::Other(code as u32));
                }
                None => out.push(Key::Unicode(c)),
            },
            other => out.push(other),
        }
    }
    out
}

#[cfg(not(target_os = "macos"))]
fn layout_free(keys: Vec<Key>) -> Vec<Key> {
    keys
}

/// US ANSI virtual key code for a character, and whether it needs Shift.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ansi_keycode(c: char) -> Option<(u16, bool)> {
    const PLAIN: &[(char, u16)] = &[
        ('a', 0x00), ('s', 0x01), ('d', 0x02), ('f', 0x03), ('h', 0x04), ('g', 0x05),
        ('z', 0x06), ('x', 0x07), ('c', 0x08), ('v', 0x09), ('b', 0x0B), ('q', 0x0C),
        ('w', 0x0D), ('e', 0x0E), ('r', 0x0F), ('y', 0x10), ('t', 0x11), ('1', 0x12),
        ('2', 0x13), ('3', 0x14), ('4', 0x15), ('6', 0x16), ('5', 0x17), ('=', 0x18),
        ('9', 0x19), ('7', 0x1A), ('-', 0x1B), ('8', 0x1C), ('0', 0x1D), (']', 0x1E),
        ('o', 0x1F), ('u', 0x20), ('[', 0x21), ('i', 0x22), ('p', 0x23), ('l', 0x25),
        ('j', 0x26), ('\'', 0x27), ('k', 0x28), (';', 0x29), ('\\', 0x2A), (',', 0x2B),
        ('/', 0x2C), ('n', 0x2D), ('m', 0x2E), ('.', 0x2F), ('`', 0x32), (' ', 0x31),
    ];
    const SHIFTED: &[(char, char)] = &[
        ('!', '1'), ('@', '2'), ('#', '3'), ('$', '4'), ('%', '5'), ('^', '6'),
        ('&', '7'), ('*', '8'), ('(', '9'), (')', '0'), ('_', '-'), ('+', '='),
        ('{', '['), ('}', ']'), ('|', '\\'), (':', ';'), ('"', '\''), ('<', ','),
        ('>', '.'), ('?', '/'), ('~', '`'),
    ];
    let find = |ch: char| PLAIN.iter().find(|(k, _)| *k == ch).map(|(_, v)| *v);
    if let Some(code) = find(c) {
        return Some((code, false));
    }
    if c.is_ascii_uppercase() {
        return find(c.to_ascii_lowercase()).map(|code| (code, true));
    }
    SHIFTED
        .iter()
        .find(|(k, _)| *k == c)
        .and_then(|(_, base)| find(*base))
        .map(|code| (code, true))
}

fn name_to_key(name: &str) -> Result<Key> {
    let k = match name {
        "cmd" | "command" | "meta" | "super" | "win" | "windows" => Key::Meta,
        "ctrl" | "control" => Key::Control,
        "alt" | "option" | "opt" => Key::Alt,
        "shift" => Key::Shift,
        "enter" | "return" => Key::Return,
        "esc" | "escape" => Key::Escape,
        "tab" => Key::Tab,
        "space" | "spacebar" | " " => Key::Space,
        "backspace" => Key::Backspace,
        "delete" | "del" | "forwarddelete" => Key::Delete,
        "up" | "uparrow" | "arrowup" => Key::UpArrow,
        "down" | "downarrow" | "arrowdown" => Key::DownArrow,
        "left" | "leftarrow" | "arrowleft" => Key::LeftArrow,
        "right" | "rightarrow" | "arrowright" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "capslock" => Key::CapsLock,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        "plus" => Key::Unicode('+'),
        "minus" => Key::Unicode('-'),
        s if s.chars().count() == 1 && !s.contains(char::is_control) => Key::Unicode(s.chars().next().unwrap_or(' ')),
        other => bail!("unknown key {other:?}"),
    };
    Ok(k)
}

pub fn button_from(name: &str) -> Button {
    match name.to_lowercase().as_str() {
        "right" => Button::Right,
        "middle" => Button::Middle,
        _ => Button::Left,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_display_that_is_gone_has_the_size_it_had() {
        assert_eq!(sized(Some((1920, 1080)), Some((1440, 900))), (1920, 1080));
        for none in [None, Some((0, 0)), Some((1920, 0))] {
            assert_eq!((sized(none, Some((1920, 1080))), sized(none, None)), ((1920, 1080), (1440, 900)));
        }
    }

    #[test]
    fn parses_common_combos() {
        assert_eq!(parse_combo("cmd+c").unwrap(), vec![Key::Meta, Key::Unicode('c')]);
        assert_eq!(
            parse_combo("Ctrl+Shift+T").unwrap(),
            vec![Key::Control, Key::Shift, Key::Unicode('t')]
        );
        assert_eq!(parse_combo("enter").unwrap(), vec![Key::Return]);
        assert_eq!(ansi_keycode('c'), Some((0x08, false)));
        assert_eq!(ansi_keycode('T'), Some((0x11, true)));
        assert_eq!(ansi_keycode('+'), Some((0x18, true)));
        assert_eq!(ansi_keycode('é'), None);
        assert_eq!(parse_combo("cmd+plus").unwrap(), vec![Key::Meta, Key::Unicode('+')]);
        assert!(parse_combo("cmd+nonsense").is_err());
        assert_eq!(parse_combo(" ").unwrap(), vec![Key::Space]);
        // Only a modifier is held: a held Return or Space would be pressed too, before the key it is judged by.
        for combo in ["enter+a", "space+tab", "cmd+enter+shift", "\n"] {
            assert!(parse_combo(combo).is_err(), "{combo:?}");
        }
    }

    const DOCKLANE: &str = "io.github.mertdurukan.docklane";
    const GNOMON: &str = "dev.sundial-rust.gnomon";

    /// A controller that sends nothing: it writes down what it would send.
    pub(crate) fn fake(app_at: fn(i32, i32) -> Option<String>, apps_with_keys: fn() -> Vec<String>) -> Controller {
        let mut cfg = crate::config::Config::default();
        cfg.behavior.mouse_speed = MouseSpeed::Instant;
        let backend = Backend::Fake((700, 500), Vec::new());
        #[cfg(target_os = "macos")]
        if ax::made_up::screen().is_none() {
            ax::made_up::show(ax::made_up::Screen::default());
        }
        Controller { backend, shared: Shared::new(cfg), screen: std::cell::Cell::new(None), app_at, apps_with_keys, know: Known { said: "BOX-484".into(), ..Known::default() } }
    }

    /// One in front of the made-up screen, with an agent's own settings.
    #[cfg(target_os = "macos")]
    pub(crate) fn fake_for(shared: Arc<Shared>) -> Controller {
        Controller { shared, ..fake(ax::app_at, ax::apps_with_keys) }
    }

    pub(crate) fn sent(c: &Controller) -> &[String] {
        match &c.backend {
            Backend::Fake(_, sent) => sent,
            _ => &[],
        }
    }

    /// Docklane is on the left 100 points, Gnomon's card on the right 100, the owner's work between them.
    fn left_and_right(x: i32, _: i32) -> Option<String> {
        Some(if x < 100 { DOCKLANE } else if x >= 1340 { GNOMON } else { "com.example.puzzlebox-studio" }.into())
    }

    #[test]
    fn no_test_gets_the_real_hands() {
        assert!(Controller::new(Shared::new(crate::config::Config::default())).is_err());
        assert!(!crate::apps::activate("Finder"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_long_text_stops_when_another_chat_comes_in_front() {
        use ax::made_up::{show, Screen};
        thread_local!(static LOOKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        fn chat(title: &str) -> Screen {
            let message = ax::Element { role: "AXTextArea".into(), label: "Message".into(), frame: (0.0, 0.0, 10.0, 10.0) };
            Screen { app: "Slack", bundle: "com.tinyspeck.slackmacgap", title: title.into(), focus: Some((message, None, false)), ..Screen::default() }
        }
        // Four looks before the first part of the text, then the other chat.
        fn keys() -> Vec<String> {
            LOOKS.set(LOOKS.get() + 1);
            if LOOKS.get() == 5 {
                show(chat("Sam de Wit"));
            }
            vec!["com.tinyspeck.slackmacgap".into()]
        }
        show(chat("Mira Bakker"));
        let mut c = fake(ax::app_at, keys);
        *c.shared.place.lock() = Some(Some(guard::Place { app: "Slack".into(), name: "Mira Bakker".into() }));
        assert_eq!(c.type_text(&"b".repeat(500)).unwrap_err().to_string(), guard::NOWHERE);
        assert_eq!((sent(&c).len(), *c.shared.needs.lock()), (1, Some(guard::WHERE)), "{:?}", sent(&c));
    }

    /// Lines with a colon in a chat, and the box is read again before each one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_text_with_colons_goes_whole_to_the_chat_it_is_for() {
        use ax::made_up::{show, Screen};
        let on = |held: &str| {
            let label = ax::stated("Message to Mira Bakker", Some(held), true);
            let message = ax::Element { role: "AXTextArea".into(), label, frame: (0.0, 0.0, 10.0, 10.0) };
            Screen { app: "Slack", bundle: "com.tinyspeck.slackmacgap", title: "general".into(), focus: Some((message, Some(held.into()), false)), ..Screen::default() }
        };
        show(on(""));
        let mut c = fake_for(Shared::new(crate::config::Config::default()));
        *c.shared.place.lock() = Some(Some(guard::Place { app: "Slack".into(), name: "Mira Bakker".into() }));
        for (held, line) in [("", "BOX-484: ready"), ("BOX-484: ready", "BOX-485: late"), ("BOX-485: late", "all")] {
            show(on(held));
            c.type_text(line).unwrap_or_else(|e| panic!("{held:?}: {e}"));
        }
        assert!(c.shared.needs.lock().is_none());
    }

    #[test]
    fn no_click_drag_or_scroll_lands_on_docklane_or_gnomon() {
        type Act = fn(&mut Controller, i32) -> Result<()>;
        let acts: [(&str, Act); 8] = [
            ("click", |c, x| c.click(x, 300, Button::Left, 1)),
            ("click with a key", |c, x| c.click_holding(x, 300, Button::Left, 1, Some("cmd"))),
            ("reflex click", |c, x| c.click_at(x, 300, Button::Left, 2)),
            ("drag from", |c, x| c.drag((x, 300), (600, 300))),
            ("drag to", |c, x| c.drag((600, 300), (x, 300))),
            ("scroll", |c, x| c.scroll(x, 300, 0, 3)),
            ("hover", |c, x| c.move_to(x, 300)),
            ("reflex hover", |c, x| c.move_instant(x, 300)),
        ];
        for (name, act) in acts {
            for x in [50, 1400] {
                let mut c = fake(left_and_right, Vec::new);
                assert_eq!(act(&mut c, x).map_err(|e| e.to_string()), Err(guard::KEPT_OUT.into()), "{name} at {x}");
                assert!(sent(&c).is_empty(), "{name} at {x} sent {:?}", sent(&c));
            }
            let mut c = fake(left_and_right, Vec::new);
            act(&mut c, 400).unwrap_or_else(|e| panic!("{name} on the owner's work: {e}"));
            assert!(name.contains("hover") || !sent(&c).is_empty(), "{name} on the owner's work does its work");
        }
    }

    #[test]
    fn nothing_goes_to_an_app_of_the_owner_s_list() {
        const APP: &str = "net.whatsapp.WhatsApp";
        let mut c = fake(|x, _| (x < 100).then(|| APP.into()), || vec![APP.into()]);
        let all = |c: &mut Controller| [c.click(50, 300, Button::Left, 1), c.scroll(50, 300, 0, 3), c.type_text("hello"), c.key_combo("cmd+n")];
        assert!(all(&mut c).iter().all(|r| r.as_ref().is_err_and(|e| e.to_string().contains("never lets you touch WhatsApp"))));
        assert!(sent(&c).is_empty(), "{:?}", sent(&c));
        c.shared.config.write().behavior.never_apps.clear();
        assert!(all(&mut c).iter().all(Result::is_err) && sent(&c).is_empty(), "no setting opens this one");
        // Another app is the owner's to put on it and to take off.
        const NOTES: &str = "com.apple.Notes";
        let mut c = fake(|_, _| Some(NOTES.into()), || vec![NOTES.into()]);
        c.shared.config.write().behavior.never_apps.push("Notes".into());
        assert!(all(&mut c).iter().all(Result::is_err) && sent(&c).is_empty());
        c.shared.config.write().behavior.never_apps.clear();
        assert!(all(&mut c).iter().all(Result::is_ok));
    }

    #[test]
    fn a_window_that_comes_under_the_pointer_later_gets_no_click_and_no_drop() {
        thread_local!(static LOOKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        fn at(n: u32) -> bool {
            LOOKS.set(LOOKS.get() + 1);
            LOOKS.get() > n
        }
        // Free when the pointer sets off, Gnomon's when it is there.
        let mut c = fake(|_, _| at(1).then(|| GNOMON.into()), Vec::new);
        assert!(c.click(400, 300, Button::Left, 1).is_err());
        assert!(sent(&c).is_empty());
        // A tile comes up at the end of a drag: both ends and the start were free before.
        LOOKS.set(0);
        let mut c = fake(|_, _| at(6).then(|| DOCKLANE.into()), Vec::new);
        assert!(c.drag((400, 300), (600, 300)).is_err());
        assert_eq!(sent(&c), ["Press (400, 300)", "Release (400, 300)"]);
    }

    #[test]
    fn a_drop_in_another_app_waits_and_one_in_the_same_app_does_not() {
        let apps = |x: i32, _: i32| Some(if x < 500 { "com.apple.finder" } else { "com.tinyspeck.slackmacgap" }.to_string());
        let mut c = fake(apps, Vec::new);
        let no = c.drag((400, 300), (600, 300)).unwrap_err();
        assert!(no.is::<Ask>() && no.to_string().contains("another app") && sent(&c).is_empty(), "{no}");
        let mut c = fake(apps, Vec::new);
        c.drag((400, 300), (450, 300)).unwrap();
        assert!(!sent(&c).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_drop_on_something_else_than_was_judged_goes_back_to_its_start() {
        use ax::made_up::{show, Screen};
        thread_local!(static LOOKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        fn on(name: &str) -> Screen {
            Screen { app: "Dock", under: Some(ax::Element { role: "AXDockItem".into(), label: name.into(), ..Default::default() }), ..Screen::default() }
        }
        // The Dock moves while the pointer is on its way.
        let look = |_: i32, _: i32| {
            LOOKS.set(LOOKS.get() + 1);
            if LOOKS.get() == 7 {
                show(on("Trash"));
            }
            None
        };
        show(on("Downloads"));
        let mut c = fake(look, Vec::new);
        assert!(c.drag((400, 300), (600, 300)).unwrap_err().is::<Ask>());
        assert_eq!(sent(&c), ["Press (400, 300)", "Release (400, 300)"]);
    }

    #[test]
    fn no_text_or_key_goes_to_docklane_or_gnomon() {
        let nowhere = |_: i32, _: i32| None;
        // Gnomon's sheet has the keyboard while another app is in front.
        for keys in [(|| vec![GNOMON.into(), "com.apple.TextEdit".into()]) as fn() -> Vec<String>, || vec![DOCKLANE.into()]] {
            let mut c = fake(nowhere, keys);
            assert!(c.type_text("yes").is_err() && c.key_combo("enter").is_err() && c.key_combo("cmd+v").is_err());
            assert_eq!(c.key_combo("tab").unwrap_err().to_string(), guard::KEYS_OUT, "it says what gives the keyboard back");
            assert!(sent(&c).is_empty(), "{:?}", sent(&c));
        }
        let mut c = fake(nowhere, || vec!["com.apple.TextEdit".into()]);
        c.type_text("ok").unwrap();
        c.key_combo("cmd+c").unwrap();
        assert!(!c.shared.escape_is_ours());
        c.key_combo("esc").unwrap();
        assert!(c.shared.escape_is_ours(), "the watcher does not take it for the owner's");
        let free = sent(&c).len();
        // Gnomon hears this one in every app.
        for combo in ["option+space", "alt-space", "Opt + Space", "alt+alt+space", "alt+space+enter", "space+alt", "shift-alt-spacebar"] {
            assert!(c.key_combo(combo).is_err(), "{combo}");
        }
        // A key held during a click is pressed too, and no one judged it.
        for hold in ["enter", "space"] {
            assert!(c.click_holding(400, 300, Button::Left, 1, Some(hold)).is_err(), "{hold}");
        }
        assert!(free > 0 && sent(&c).len() == free);
    }

    #[test]
    fn easing_is_monotonic_and_bounded() {
        let mut prev = 0.0;
        for i in 0..=100 {
            let v = ease_in_out(i as f32 / 100.0);
            assert!(v >= prev - 1e-6 && (0.0..=1.0).contains(&v));
            prev = v;
        }
    }
}
