//! The Linux takeover reader: the user's real mouse and keyboard, read
//! straight from the kernel input devices.
//!
//! The `device_query` crate watch.rs uses everywhere else only works under
//! X11; on Wayland it sees nothing. Reading `/dev/input/event*` with evdev
//! works under any compositor. The agent's own input goes through the uinput
//! virtual device named [`DEVICE_NAME`] (see `crate::control::linux`);
//! skipping that device by name leaves only the user's devices here.
//!
//! Privacy: this reads every keyboard and pointer through the kernel, which
//! needs the `input` group: [`EvdevInput::start`] returns `None` when no
//! keyboard or pointer reader could be started. It keeps only which of a few
//! keys (Escape, modifiers, letters, digits and F-keys, used for the
//! double-Escape stop and the hotkey) are held at this moment, plus motion
//! and click counts; no input is logged or stored, and no text is
//! reconstructed.

use crate::control::linux::DEVICE_NAME;
use device_query::Keycode;
use evdev::{
    AbsoluteAxisCode, Device, EventType, KeyCode, RelativeAxisCode, SynchronizationCode,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a motion batch counts as recent.
const MOTION_WINDOW: Duration = Duration::from_secs(1);
/// How often the scan thread looks for newly plugged (or replugged) devices.
const RESCAN: Duration = Duration::from_secs(2);
/// Hands out the ids that key each reader's held keys in [`State::held_by`].
static READER_IDS: AtomicU64 = AtomicU64::new(0);

/// The keys watch.rs looks for: the hotkey's modifiers and main keys, and
/// Escape for the double-Escape stop. Everything else — media keys, function
/// keys past F12, mouse buttons — maps to `None`.
pub fn keycode_of(code: KeyCode) -> Option<Keycode> {
    Some(match code {
        KeyCode::KEY_ESC => Keycode::Escape,
        KeyCode::KEY_LEFTCTRL => Keycode::LControl,
        KeyCode::KEY_RIGHTCTRL => Keycode::RControl,
        KeyCode::KEY_LEFTSHIFT => Keycode::LShift,
        KeyCode::KEY_RIGHTSHIFT => Keycode::RShift,
        KeyCode::KEY_LEFTALT => Keycode::LAlt,
        KeyCode::KEY_RIGHTALT => Keycode::RAlt,
        KeyCode::KEY_LEFTMETA => Keycode::LMeta,
        KeyCode::KEY_RIGHTMETA => Keycode::RMeta,
        KeyCode::KEY_A => Keycode::A,
        KeyCode::KEY_B => Keycode::B,
        KeyCode::KEY_C => Keycode::C,
        KeyCode::KEY_D => Keycode::D,
        KeyCode::KEY_E => Keycode::E,
        KeyCode::KEY_F => Keycode::F,
        KeyCode::KEY_G => Keycode::G,
        KeyCode::KEY_H => Keycode::H,
        KeyCode::KEY_I => Keycode::I,
        KeyCode::KEY_J => Keycode::J,
        KeyCode::KEY_K => Keycode::K,
        KeyCode::KEY_L => Keycode::L,
        KeyCode::KEY_M => Keycode::M,
        KeyCode::KEY_N => Keycode::N,
        KeyCode::KEY_O => Keycode::O,
        KeyCode::KEY_P => Keycode::P,
        KeyCode::KEY_Q => Keycode::Q,
        KeyCode::KEY_R => Keycode::R,
        KeyCode::KEY_S => Keycode::S,
        KeyCode::KEY_T => Keycode::T,
        KeyCode::KEY_U => Keycode::U,
        KeyCode::KEY_V => Keycode::V,
        KeyCode::KEY_W => Keycode::W,
        KeyCode::KEY_X => Keycode::X,
        KeyCode::KEY_Y => Keycode::Y,
        KeyCode::KEY_Z => Keycode::Z,
        KeyCode::KEY_0 => Keycode::Key0,
        KeyCode::KEY_1 => Keycode::Key1,
        KeyCode::KEY_2 => Keycode::Key2,
        KeyCode::KEY_3 => Keycode::Key3,
        KeyCode::KEY_4 => Keycode::Key4,
        KeyCode::KEY_5 => Keycode::Key5,
        KeyCode::KEY_6 => Keycode::Key6,
        KeyCode::KEY_7 => Keycode::Key7,
        KeyCode::KEY_8 => Keycode::Key8,
        KeyCode::KEY_9 => Keycode::Key9,
        KeyCode::KEY_SPACE => Keycode::Space,
        KeyCode::KEY_ENTER => Keycode::Enter,
        KeyCode::KEY_TAB => Keycode::Tab,
        KeyCode::KEY_F1 => Keycode::F1,
        KeyCode::KEY_F2 => Keycode::F2,
        KeyCode::KEY_F3 => Keycode::F3,
        KeyCode::KEY_F4 => Keycode::F4,
        KeyCode::KEY_F5 => Keycode::F5,
        KeyCode::KEY_F6 => Keycode::F6,
        KeyCode::KEY_F7 => Keycode::F7,
        KeyCode::KEY_F8 => Keycode::F8,
        KeyCode::KEY_F9 => Keycode::F9,
        KeyCode::KEY_F10 => Keycode::F10,
        KeyCode::KEY_F11 => Keycode::F11,
        KeyCode::KEY_F12 => Keycode::F12,
        _ => return None,
    })
}

/// What every reader thread shares.
#[derive(Default)]
struct State {
    /// The keys each reader holds down, by reader id: a release on one
    /// device must not drop a key another still holds, so [`State::keys`]
    /// unions the per-reader sets.
    held_by: HashMap<u64, Vec<Keycode>>,
    /// When each user motion batch happened, pruned to [`MOTION_WINDOW`].
    motions: Vec<Instant>,
    /// Mouse-button presses and touch contacts since start.
    clicks: u64,
}

impl State {
    /// The keys held down on any user device, without duplicates.
    fn keys(&self) -> Vec<Keycode> {
        let mut out: Vec<Keycode> = Vec::new();
        for held in self.held_by.values() {
            for k in held {
                if !out.contains(k) {
                    out.push(*k);
                }
            }
        }
        out
    }
}

/// What one reader thread remembers about its own device between events.
#[derive(Default)]
struct DeviceFeed {
    /// This reader's id, keying its held keys in [`State::held_by`].
    id: u64,
    /// Whether the device advertises a BTN_TOUCH key (checked once, when it
    /// is opened).
    has_touch: bool,
    /// Whether BTN_TOUCH is currently down on this device.
    touch_down: bool,
    /// Whether the current batch (everything since the last SYN_REPORT)
    /// holds a user motion.
    moved: bool,
    /// The keys this reader holds down, mirrored in [`State::held_by`]
    /// under this reader's id.
    held: Vec<Keycode>,
}

/// Applies one kernel event to the shared state and the reading device's
/// bookkeeping. The only clock it reads is the `now` it records when a
/// SYN_REPORT closes a motion batch.
fn apply_event(
    state: &mut State,
    dev: &mut DeviceFeed,
    ev_type: EventType,
    code: u16,
    value: i32,
    now: Instant,
) {
    match ev_type {
        EventType::KEY => {
            let key = KeyCode::new(code);
            if key == KeyCode::BTN_LEFT || key == KeyCode::BTN_RIGHT || key == KeyCode::BTN_MIDDLE
            {
                // Only the press counts; the release and any repeat do not.
                if value == 1 {
                    state.clicks += 1;
                }
                return;
            }
            if key == KeyCode::BTN_TOUCH {
                match value {
                    1 => {
                        dev.touch_down = true;
                        // Tap-to-click is made by libinput above the
                        // kernel: a tap emits no BTN_LEFT at this level,
                        // but the contact is the user taking over.
                        state.clicks += 1;
                    }
                    0 => dev.touch_down = false,
                    _ => {}
                }
                return;
            }
            if let Some(k) = keycode_of(key) {
                match value {
                    1 => {
                        if !dev.held.contains(&k) {
                            dev.held.push(k);
                        }
                        let held = state.held_by.entry(dev.id).or_default();
                        if !held.contains(&k) {
                            held.push(k);
                        }
                    }
                    0 => {
                        dev.held.retain(|x| *x != k);
                        if let Some(held) = state.held_by.get_mut(&dev.id) {
                            held.retain(|x| *x != k);
                        }
                    }
                    // 2 is the auto-repeat of a held key: nothing changes.
                    _ => {}
                }
            }
        }
        EventType::RELATIVE => {
            // A scroll wheel is not the pointer moving.
            if value != 0
                && (code == RelativeAxisCode::REL_X.0 || code == RelativeAxisCode::REL_Y.0)
            {
                dev.moved = true;
            }
        }
        EventType::ABSOLUTE => {
            // A touchscreen reports the finger's position on ABS_X/ABS_Y or
            // on the multitouch axes (some touchpads report only those):
            // that is only a takeover while the finger is actually down
            // (BTN_TOUCH). A device without a touch key reports a real
            // pointer, which always counts.
            let is_xy = code == AbsoluteAxisCode::ABS_X.0
                || code == AbsoluteAxisCode::ABS_Y.0
                || code == AbsoluteAxisCode::ABS_MT_POSITION_X.0
                || code == AbsoluteAxisCode::ABS_MT_POSITION_Y.0;
            if is_xy && (!dev.has_touch || dev.touch_down) {
                dev.moved = true;
            }
        }
        EventType::SYNCHRONIZATION
            if code == SynchronizationCode::SYN_REPORT.0 && dev.moved =>
        {
            dev.moved = false;
            push_motion(state, now);
        }
        _ => {}
    }
}

/// Records one motion batch, pruning [`State::motions`] to [`MOTION_WINDOW`].
fn push_motion(state: &mut State, now: Instant) {
    state.motions.push(now);
    if let Some(cutoff) = now.checked_sub(MOTION_WINDOW) {
        state.motions.retain(|t| *t > cutoff);
    }
}

/// Takes a reader's held keys out of the shared state when its device goes
/// away; keys other readers hold stay.
fn release_reader(state: &mut State, id: u64) {
    state.held_by.remove(&id);
}

/// A handle to the running readers; poll it for the user's input.
pub struct EvdevInput {
    state: Arc<Mutex<State>>,
}

impl EvdevInput {
    /// Starts the readers: one synchronous scan now, then one every
    /// [`RESCAN`]. Returns `None` when no keyboard or pointer reader could
    /// be started — reading `/dev/input/event*` needs the `input` group,
    /// and [`evdev::enumerate`] only yields devices that open successfully.
    pub fn start() -> Option<EvdevInput> {
        let state = Arc::new(Mutex::new(State::default()));
        let paths = Arc::new(Mutex::new(HashSet::new()));
        if scan(&state, &paths) == 0 {
            return None;
        }
        let st = Arc::clone(&state);
        let pa = Arc::clone(&paths);
        if std::thread::Builder::new()
            .name("evdev-scan".into())
            .spawn(move || loop {
                std::thread::sleep(RESCAN);
                scan(&st, &pa);
            })
            .is_err()
        {
            // The readers already running keep working; only replugged
            // devices would go unnoticed.
            log::warn!("cannot spawn the evdev scan thread");
        }
        Some(EvdevInput { state })
    }

    /// The keys held down on any user device right now.
    pub fn keys(&self) -> Vec<Keycode> {
        self.lock().keys()
    }

    /// How many mouse-button presses and touch contacts the user has made
    /// since start.
    pub fn clicks(&self) -> u64 {
        self.lock().clicks
    }

    /// How many motion batches happened in the last `window`.
    #[cfg(test)]
    pub fn motions_within(&self, window: Duration) -> usize {
        let st = self.lock();
        let cutoff = Instant::now().checked_sub(window);
        st.motions
            .iter()
            .filter(|t| cutoff.is_some_and(|c| **t > c))
            .count()
    }

    /// How many motion batches happened after `since` and in the last
    /// `window`.
    pub fn motions_since(&self, since: Instant, window: Duration) -> usize {
        let st = self.lock();
        let cutoff = Instant::now().checked_sub(window);
        st.motions
            .iter()
            .filter(|t| **t > since && cutoff.is_some_and(|c| **t > c))
            .count()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Whether a device's capabilities look like a keyboard or a pointer, the
/// only devices whose input watch.rs reads: a keyboard has the keys users
/// type with (Escape or a letter), a pointer has a relative X axis, a left
/// button or touch. Everything else — power buttons, the video bus,
/// joysticks and gamepads (an absolute X axis with no touch and no left
/// button), accelerometers — is skipped.
fn is_keyboard_or_pointer(
    has_esc_or_a: bool,
    has_rel_x: bool,
    has_btn_left: bool,
    has_btn_touch: bool,
) -> bool {
    has_esc_or_a || has_rel_x || has_btn_left || has_btn_touch
}

/// One pass over `/dev/input`: for every keyboard or pointer device that is
/// not being read yet, spawn a reader thread for it. Returns how many
/// readers were spawned.
fn scan(state: &Arc<Mutex<State>>, paths: &Arc<Mutex<HashSet<PathBuf>>>) -> usize {
    let mut spawned = 0;
    for (path, dev) in evdev::enumerate() {
        if paths.lock().unwrap_or_else(|e| e.into_inner()).contains(&path) {
            continue;
        }
        // The agent's own mouse and keyboard: never the user's.
        if dev.name() == Some(DEVICE_NAME) {
            continue;
        }
        let keys = dev.supported_keys();
        let has_esc_or_a =
            keys.is_some_and(|ks| ks.contains(KeyCode::KEY_ESC) || ks.contains(KeyCode::KEY_A));
        let has_btn_left = keys.is_some_and(|ks| ks.contains(KeyCode::BTN_LEFT));
        let has_btn_touch = keys.is_some_and(|ks| ks.contains(KeyCode::BTN_TOUCH));
        let has_rel_x = dev
            .supported_relative_axes()
            .is_some_and(|ax| ax.contains(RelativeAxisCode::REL_X));
        if !is_keyboard_or_pointer(has_esc_or_a, has_rel_x, has_btn_left, has_btn_touch) {
            continue;
        }
        // Claim the path before spawning, so the next scan does not open it
        // twice; the reader gives it back if the device errors.
        paths.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone());
        let id = READER_IDS.fetch_add(1, Ordering::SeqCst) + 1;
        let st = Arc::clone(state);
        let pa = Arc::clone(paths);
        let thread_path = path.clone();
        match std::thread::Builder::new()
            .name("evdev-read".into())
            .spawn(move || read_device(thread_path, dev, id, st, pa))
        {
            Ok(_) => spawned += 1,
            Err(e) => {
                // Give the path back so a later scan can try again.
                paths.lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
                log::warn!("cannot spawn the evdev reader for {}: {e}", path.display());
            }
        }
    }
    spawned
}

/// Reads one device until it errors — an unplug, or the device going away —
/// then takes its held keys out of the shared state and gives its path back
/// (so a replug is picked up again).
fn read_device(
    path: PathBuf,
    mut dev: Device,
    id: u64,
    state: Arc<Mutex<State>>,
    paths: Arc<Mutex<HashSet<PathBuf>>>,
) {
    let has_touch = dev
        .supported_keys()
        .is_some_and(|ks| ks.contains(KeyCode::BTN_TOUCH));
    let mut feed = DeviceFeed {
        id,
        has_touch,
        ..DeviceFeed::default()
    };
    // The name is cached from when the device was opened; no input content
    // is logged.
    let name = dev.name().unwrap_or("unknown device").to_string();
    loop {
        let events = match dev.fetch_events() {
            Ok(events) => events,
            Err(e) => {
                log::info!("evdev reader stopped for {name}: {e}");
                break;
            }
        };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        for ev in events {
            apply_event(
                &mut st,
                &mut feed,
                ev.event_type(),
                ev.code(),
                ev.value(),
                Instant::now(),
            );
        }
    }
    // The keys go out before the path is given back: a replacement reader
    // for the same path must never be spawned before cleanup is done.
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        release_reader(&mut st, id);
    }
    paths.lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(state: &mut State, dev: &mut DeviceFeed, code: KeyCode, value: i32, now: Instant) {
        apply_event(state, dev, EventType::KEY, code.0, value, now);
    }

    fn syn(state: &mut State, dev: &mut DeviceFeed, now: Instant) {
        apply_event(
            state,
            dev,
            EventType::SYNCHRONIZATION,
            SynchronizationCode::SYN_REPORT.0,
            0,
            now,
        );
    }

    #[test]
    fn keycode_of_maps_special_keys() {
        assert_eq!(keycode_of(KeyCode::KEY_ESC), Some(Keycode::Escape));
        assert_eq!(keycode_of(KeyCode::KEY_LEFTCTRL), Some(Keycode::LControl));
        assert_eq!(keycode_of(KeyCode::KEY_RIGHTCTRL), Some(Keycode::RControl));
        assert_eq!(keycode_of(KeyCode::KEY_LEFTSHIFT), Some(Keycode::LShift));
        assert_eq!(keycode_of(KeyCode::KEY_RIGHTSHIFT), Some(Keycode::RShift));
        assert_eq!(keycode_of(KeyCode::KEY_LEFTALT), Some(Keycode::LAlt));
        assert_eq!(keycode_of(KeyCode::KEY_RIGHTALT), Some(Keycode::RAlt));
        assert_eq!(keycode_of(KeyCode::KEY_LEFTMETA), Some(Keycode::LMeta));
        assert_eq!(keycode_of(KeyCode::KEY_RIGHTMETA), Some(Keycode::RMeta));
        assert_eq!(keycode_of(KeyCode::KEY_SPACE), Some(Keycode::Space));
        assert_eq!(keycode_of(KeyCode::KEY_ENTER), Some(Keycode::Enter));
        assert_eq!(keycode_of(KeyCode::KEY_TAB), Some(Keycode::Tab));
        assert_eq!(keycode_of(KeyCode::KEY_VOLUMEUP), None);
    }

    #[test]
    fn keycode_of_maps_every_letter() {
        for (code, name) in [
            (KeyCode::KEY_Q, "Q"),
            (KeyCode::KEY_W, "W"),
            (KeyCode::KEY_E, "E"),
            (KeyCode::KEY_R, "R"),
            (KeyCode::KEY_T, "T"),
            (KeyCode::KEY_Y, "Y"),
            (KeyCode::KEY_U, "U"),
            (KeyCode::KEY_I, "I"),
            (KeyCode::KEY_O, "O"),
            (KeyCode::KEY_P, "P"),
            (KeyCode::KEY_A, "A"),
            (KeyCode::KEY_S, "S"),
            (KeyCode::KEY_D, "D"),
            (KeyCode::KEY_F, "F"),
            (KeyCode::KEY_G, "G"),
            (KeyCode::KEY_H, "H"),
            (KeyCode::KEY_J, "J"),
            (KeyCode::KEY_K, "K"),
            (KeyCode::KEY_L, "L"),
            (KeyCode::KEY_Z, "Z"),
            (KeyCode::KEY_X, "X"),
            (KeyCode::KEY_C, "C"),
            (KeyCode::KEY_V, "V"),
            (KeyCode::KEY_B, "B"),
            (KeyCode::KEY_N, "N"),
            (KeyCode::KEY_M, "M"),
        ] {
            assert_eq!(keycode_of(code), Some(name.parse().unwrap()));
        }
    }

    #[test]
    fn keycode_of_maps_digits_and_function_keys() {
        assert_eq!(keycode_of(KeyCode::KEY_0), Some(Keycode::Key0));
        // KEY_1..KEY_9 are the consecutive codes 2..10.
        for n in 1..=9 {
            let code = KeyCode::new(KeyCode::KEY_1.code() + (n - 1) as u16);
            assert_eq!(keycode_of(code), Some(format!("Key{n}").parse().unwrap()));
        }
        assert_eq!(keycode_of(KeyCode::KEY_F1), Some(Keycode::F1));
        // KEY_F1..KEY_F10 are the consecutive codes 59..68.
        for n in 2..=10 {
            let code = KeyCode::new(KeyCode::KEY_F1.code() + (n - 1) as u16);
            assert_eq!(keycode_of(code), Some(format!("F{n}").parse().unwrap()));
        }
        assert_eq!(keycode_of(KeyCode::KEY_F11), Some(Keycode::F11));
        assert_eq!(keycode_of(KeyCode::KEY_F12), Some(Keycode::F12));
    }

    #[test]
    fn relative_motion_counts_as_one_batch() {
        let now = Instant::now();
        let mut state = State::default();
        let mut dev = DeviceFeed::default();
        apply_event(&mut state, &mut dev, EventType::RELATIVE, RelativeAxisCode::REL_X.0, 5, now);
        apply_event(
            &mut state,
            &mut dev,
            EventType::RELATIVE,
            RelativeAxisCode::REL_Y.0,
            -3,
            now,
        );
        // A zero movement adds nothing to a batch that already moved.
        apply_event(
            &mut state,
            &mut dev,
            EventType::RELATIVE,
            RelativeAxisCode::REL_X.0,
            0,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
        // The next batch without movement adds nothing.
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
    }

    #[test]
    fn scroll_does_not_count_as_motion() {
        let now = Instant::now();
        let mut state = State::default();
        let mut dev = DeviceFeed::default();
        apply_event(
            &mut state,
            &mut dev,
            EventType::RELATIVE,
            RelativeAxisCode::REL_WHEEL.0,
            3,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 0);
    }

    #[test]
    fn absolute_axis_needs_the_touch_down() {
        let now = Instant::now();
        // A touchscreen with the finger up: not a takeover.
        let mut state = State::default();
        let mut dev = DeviceFeed {
            has_touch: true,
            ..DeviceFeed::default()
        };
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_X.0,
            100,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 0);
        // Finger down: it counts.
        key(&mut state, &mut dev, KeyCode::BTN_TOUCH, 1, now);
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_X.0,
            120,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
        // Finger up again: nothing.
        key(&mut state, &mut dev, KeyCode::BTN_TOUCH, 0, now);
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_Y.0,
            200,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
        // A device without a touch key reports a real pointer: always counts.
        let mut plain = State::default();
        let mut plain_dev = DeviceFeed::default();
        apply_event(
            &mut plain,
            &mut plain_dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_X.0,
            50,
            now,
        );
        syn(&mut plain, &mut plain_dev, now);
        assert_eq!(plain.motions.len(), 1);
    }

    #[test]
    fn keys_track_press_and_release() {
        let now = Instant::now();
        let mut state = State::default();
        let mut dev = DeviceFeed::default();
        key(&mut state, &mut dev, KeyCode::KEY_A, 1, now);
        assert_eq!(state.keys(), vec![Keycode::A]);
        assert_eq!(dev.held, vec![Keycode::A]);
        // Auto-repeat changes nothing.
        key(&mut state, &mut dev, KeyCode::KEY_A, 2, now);
        assert_eq!(state.keys(), vec![Keycode::A]);
        key(&mut state, &mut dev, KeyCode::KEY_A, 0, now);
        assert!(state.keys().is_empty());
        assert!(dev.held.is_empty());
        // Keys watch.rs does not know never enter the list.
        key(&mut state, &mut dev, KeyCode::KEY_VOLUMEUP, 1, now);
        assert!(state.keys().is_empty());
        // The same key from two devices is listed once.
        let mut other = DeviceFeed::default();
        key(&mut state, &mut dev, KeyCode::KEY_B, 1, now);
        key(&mut state, &mut other, KeyCode::KEY_B, 1, now);
        assert_eq!(state.keys(), vec![Keycode::B]);
    }

    #[test]
    fn clicks_count_presses_only() {
        let now = Instant::now();
        let mut state = State::default();
        let mut dev = DeviceFeed::default();
        key(&mut state, &mut dev, KeyCode::BTN_LEFT, 1, now);
        key(&mut state, &mut dev, KeyCode::BTN_RIGHT, 1, now);
        key(&mut state, &mut dev, KeyCode::BTN_MIDDLE, 1, now);
        assert_eq!(state.clicks, 3);
        key(&mut state, &mut dev, KeyCode::BTN_LEFT, 0, now);
        key(&mut state, &mut dev, KeyCode::BTN_LEFT, 2, now);
        assert_eq!(state.clicks, 3);
        // Buttons are not keys.
        assert!(state.keys().is_empty());
    }

    #[test]
    fn motions_are_pruned_to_the_window() {
        let now = Instant::now();
        let old = now
            .checked_sub(Duration::from_secs(2))
            .expect("uptime is more than 2 s");
        let mut state = State {
            motions: vec![old],
            ..State::default()
        };
        let mut dev = DeviceFeed::default();
        apply_event(
            &mut state,
            &mut dev,
            EventType::RELATIVE,
            RelativeAxisCode::REL_X.0,
            1,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
    }

    #[test]
    fn accessors_read_the_shared_state() {
        let now = Instant::now();
        let old = now
            .checked_sub(Duration::from_secs(2))
            .expect("uptime is more than 2 s");
        let input = EvdevInput {
            state: Arc::new(Mutex::new(State {
                held_by: HashMap::from([(0, vec![Keycode::Space])]),
                clicks: 7,
                motions: vec![now, old],
            })),
        };
        assert_eq!(input.keys(), vec![Keycode::Space]);
        assert_eq!(input.clicks(), 7);
        assert_eq!(input.motions_within(Duration::from_secs(1)), 1);
        assert_eq!(input.motions_within(Duration::from_secs(3)), 2);
    }

    #[test]
    fn motions_since_filters_by_both_bounds() {
        let now = Instant::now();
        let old = now
            .checked_sub(Duration::from_secs(2))
            .expect("uptime is more than 2 s");
        let mid = now
            .checked_sub(Duration::from_millis(100))
            .expect("uptime is more than 2 s");
        let input = EvdevInput {
            state: Arc::new(Mutex::new(State {
                held_by: HashMap::new(),
                clicks: 0,
                motions: vec![old, mid, now],
            })),
        };
        // Only batches newer than both `since` and the window count.
        assert_eq!(input.motions_since(old, Duration::from_millis(500)), 2);
        assert_eq!(input.motions_since(mid, Duration::from_millis(500)), 1);
    }

    #[test]
    fn multitouch_axes_and_taps_count() {
        let now = Instant::now();
        // Some touchpads report only the multitouch axes: the same rule as
        // ABS_X/ABS_Y — only while the contact is down.
        let mut state = State::default();
        let mut dev = DeviceFeed {
            has_touch: true,
            ..DeviceFeed::default()
        };
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_MT_POSITION_X.0,
            100,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 0);
        // The contact itself is a click (a tap emits no BTN_LEFT at this
        // level), and with the finger down the axes count.
        apply_event(&mut state, &mut dev, EventType::KEY, KeyCode::BTN_TOUCH.0, 1, now);
        assert_eq!(state.clicks, 1);
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_MT_POSITION_Y.0,
            200,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
        // Lifting the finger: nothing more, and the repeat of a contact is
        // not another click.
        apply_event(&mut state, &mut dev, EventType::KEY, KeyCode::BTN_TOUCH.0, 0, now);
        apply_event(&mut state, &mut dev, EventType::KEY, KeyCode::BTN_TOUCH.0, 2, now);
        apply_event(
            &mut state,
            &mut dev,
            EventType::ABSOLUTE,
            AbsoluteAxisCode::ABS_MT_POSITION_X.0,
            150,
            now,
        );
        syn(&mut state, &mut dev, now);
        assert_eq!(state.motions.len(), 1);
        assert_eq!(state.clicks, 1);
    }

    #[test]
    fn held_keys_are_per_reader() {
        let now = Instant::now();
        let mut state = State::default();
        let mut d1 = DeviceFeed {
            id: 1,
            ..DeviceFeed::default()
        };
        let mut d2 = DeviceFeed {
            id: 2,
            ..DeviceFeed::default()
        };
        // The same key down on two keyboards: listed once.
        key(&mut state, &mut d1, KeyCode::KEY_LEFTSHIFT, 1, now);
        key(&mut state, &mut d2, KeyCode::KEY_LEFTSHIFT, 1, now);
        assert_eq!(state.keys(), vec![Keycode::LShift]);
        // Releasing on one keeps it while the other still holds it.
        key(&mut state, &mut d1, KeyCode::KEY_LEFTSHIFT, 0, now);
        assert_eq!(state.keys(), vec![Keycode::LShift]);
        key(&mut state, &mut d2, KeyCode::KEY_LEFTSHIFT, 0, now);
        assert!(state.keys().is_empty());
        // An unplug takes only that reader's entry out.
        key(&mut state, &mut d1, KeyCode::KEY_A, 1, now);
        key(&mut state, &mut d2, KeyCode::KEY_A, 1, now);
        release_reader(&mut state, d1.id);
        assert_eq!(state.keys(), vec![Keycode::A]);
        release_reader(&mut state, d2.id);
        assert!(state.keys().is_empty());
    }

    #[test]
    fn only_keyboards_and_pointers_are_read() {
        let (esc_or_a, rel_x, left, touch) = (false, false, false, false);
        // A keyboard: Escape or a letter among its keys.
        assert!(is_keyboard_or_pointer(true, rel_x, left, touch));
        // A pointer: a relative X axis, a left button or touch.
        assert!(is_keyboard_or_pointer(esc_or_a, true, left, touch));
        assert!(is_keyboard_or_pointer(esc_or_a, rel_x, true, touch));
        assert!(is_keyboard_or_pointer(esc_or_a, rel_x, left, true));
        // Skipped: a power button or video-bus device (no flags at all),
        // and a gamepad — its ABS_X is not REL_X and it has no touch and no
        // left button, so again no flag is set.
        assert!(!is_keyboard_or_pointer(esc_or_a, rel_x, left, touch));
    }

    #[test]
    #[ignore = "creates virtual input devices and moves the real pointer; needs /dev/uinput and the input group"]
    fn hardware_sees_the_user_but_not_the_agent() {
        let _serial = crate::control::linux::HARDWARE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use evdev::uinput::VirtualDevice;
        use evdev::{AttributeSet, InputEvent};

        // 1. The fake "user" mouse exists before the reader starts, so the
        //    first synchronous scan finds it.
        let mut rels: AttributeSet<RelativeAxisCode> = AttributeSet::new();
        rels.insert(RelativeAxisCode::REL_X);
        rels.insert(RelativeAxisCode::REL_Y);
        let mut btns: AttributeSet<KeyCode> = AttributeSet::new();
        btns.insert(KeyCode::BTN_LEFT);
        let mut user_mouse = VirtualDevice::builder()
            .expect("cannot open /dev/uinput")
            .name("open-skydive test user mouse")
            .with_relative_axes(&rels)
            .expect("cannot register the relative axes")
            .with_keys(&btns)
            .expect("cannot register the keys")
            .build()
            .expect("cannot build the test device");
        std::thread::sleep(Duration::from_millis(300));

        // 2. The agent's own device: named DEVICE_NAME, so the reader skips it.
        let mut agent = crate::control::linux::Uinput::new()
            .expect("cannot create the agent's uinput device");

        // 3. Start the reader; let its threads block on their devices.
        let input = EvdevInput::start().expect("no input devices readable");
        std::thread::sleep(Duration::from_millis(300));

        // 4. The agent's own motion must not count.
        for i in 0..5 {
            let (x, y) = if i % 2 == 0 { (400, 400) } else { (410, 400) };
            agent.move_to(x, y).expect("agent move failed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let agent_motions = input.motions_within(Duration::from_millis(500));
        eprintln!("agent motions within 500 ms: {agent_motions}");

        // 5. Let the window empty, then the user's motion must count.
        std::thread::sleep(Duration::from_millis(600));
        for i in 0..5 {
            let dx = if i % 2 == 0 { 2 } else { -2 };
            user_mouse
                .emit(&[InputEvent::new(
                    EventType::RELATIVE.0,
                    RelativeAxisCode::REL_X.0,
                    dx,
                )])
                .expect("emit failed");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(50));
        let user_motions = input.motions_within(Duration::from_millis(500));
        eprintln!("user motions within 500 ms: {user_motions}");

        // 6. No clicks, keys or scrolls in this test: they would reach
        //    whatever window has focus.
        assert_eq!(agent_motions, 0, "the agent's own device must not count");
        assert!(
            user_motions >= 5,
            "the user's motion must count: {user_motions}"
        );
    }
}