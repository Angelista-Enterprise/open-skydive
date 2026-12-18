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
//! needs the `input` group: [`EvdevInput::has_readers`] is false when no
//! keyboard or pointer reader could be started, and the scan thread keeps
//! looking for devices every [`RESCAN`] either way. It keeps only which of a
//! few keys (Escape, modifiers, letters, digits and F-keys, used for the
//! double-Escape stop and the hotkey) are held at this moment, plus the
//! takeover decisions the readers have made; no input is logged or stored,
//! and no text is reconstructed.

use super::TAKEOVER_DISTANCE;
use crate::control::linux::DEVICE_NAME;
use device_query::Keycode;
use evdev::{
    AbsoluteAxisCode, AbsInfo, Device, EventType, KeyCode, RelativeAxisCode, SynchronizationCode,
};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// The directory the kernel puts the input device nodes in.
const INPUT_DIR: &str = "/dev/input";
/// How long the motion window is: a deliberate nudge produces many motion
/// batches within this time; a single stray event does not.
const MOTION_WINDOW: Duration = Duration::from_millis(150);
/// How many motion batches within [`MOTION_WINDOW`] count as a takeover: a
/// deliberate nudge produces many batches within that time; a single stray
/// event does not.
const MOTION_BATCHES: usize = 3;
/// How long a touch may last and still be a tap: BTN_TOUCH down and up
/// within this time counts, a palm resting longer does not.
const TAP_WINDOW: Duration = Duration::from_millis(300);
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
    /// The takeover decisions the readers have made since start: every
    /// [`Decision::Takeover`] adds one, and the watcher in watch.rs acts on
    /// the ones that arrive while it is eligible to.
    takeovers: u64,
    /// How many reader threads are running right now;
    /// [`EvdevInput::has_readers`] reports it.
    readers: usize,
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

/// What one device's events decide about the user taking over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// The user is taking over: a button press, a tap, or enough motion.
    Takeover,
    /// Nothing yet.
    None,
}

/// One closed motion batch: everything between two SYN_REPORTs.
struct Batch {
    /// When the SYN_REPORT that closed it arrived.
    at: Instant,
    /// How far it moved, in takeover distances: for a relative pointer the
    /// raw |REL_X| + |REL_Y| sum; for an absolute one, each axis's change
    /// divided by that axis's threshold (see [`axis_threshold`]).
    distance: f64,
}

/// How a device's motion is measured.
#[derive(Clone, Copy)]
enum MotionMode {
    /// REL_X/REL_Y in raw units: the window's sum must exceed
    /// [`TAKEOVER_DISTANCE`] units over at least [`MOTION_BATCHES`] batches.
    Relative,
    /// ABS_X/ABS_Y, per axis: each axis's change is divided by its
    /// threshold — the raw distance scaled by the axis resolution, or 1% of
    /// the axis range when none is reported — and the window's sum must
    /// exceed 1 (a full threshold) over at least [`MOTION_BATCHES`] batches.
    Absolute {
        /// The X axis's threshold in raw units; infinite when the device has
        /// no X axis.
        x: f64,
        /// The Y axis's threshold in raw units.
        y: f64,
    },
    /// ABS_MT_POSITION_X/Y with one position reference and one tracking id
    /// per contact ([`ABS_MT_SLOT`], [`ABS_MT_TRACKING_ID`]), measured like
    /// [`MotionMode::Absolute`], and counted only while exactly one contact
    /// is down. A device is measured on one axis family only, so the same
    /// physical movement is never counted twice and a slot switch is not a
    /// jump.
    Multitouch {
        /// The X axis's threshold in raw units; infinite when the device has
        /// no multitouch X axis.
        x: f64,
        /// The Y axis's threshold in raw units.
        y: f64,
    },
}

/// The pure motion/touch state machine: fed one device's events with
/// timestamps, it decides when the user is taking over — a button press, a
/// tap, or enough motion within [`MOTION_WINDOW`]. It keeps no I/O and no
/// process state, so the decision is unit-testable: [`TakeoverMachine::feed`]
/// takes the event's own timestamp, so tests control time.
struct TakeoverMachine {
    /// How this device's motion is measured.
    mode: MotionMode,
    /// Batches closed by SYN_REPORT within [`MOTION_WINDOW`], oldest first.
    batches: Vec<Batch>,
    /// The open batch's distance so far, closed by the next SYN_REPORT.
    pending: f64,
    /// Whether the device advertises BTN_TOUCH, and whether a contact is
    /// down right now.
    has_touch: bool,
    touch_down: bool,
    /// When the current contact went down, for the tap window.
    touch_down_at: Option<Instant>,
    /// The last reported value of each ABS_X/ABS_Y position axis, to measure
    /// the change of the next event. Only used by [`MotionMode::Absolute`].
    last_x: Option<i32>,
    last_y: Option<i32>,
    /// The multitouch slot [`ABS_MT_SLOT`] last selected, for
    /// [`MotionMode::Multitouch`].
    slot: u32,
    /// The last reported position of each multitouch slot, keyed by slot:
    /// one reference per contact, so a slot switch is not a jump. Only used
    /// by [`MotionMode::Multitouch`].
    slots: HashMap<u32, (Option<i32>, Option<i32>)>,
    /// The tracking ids of the contacts that are down right now, keyed by
    /// slot: a slot is an active contact while its id is >= 0, and
    /// ABS_MT_TRACKING_ID -1 drops it. Only used by
    /// [`MotionMode::Multitouch`].
    tracking: HashMap<u32, i32>,
}

impl TakeoverMachine {
    /// A relative pointer (a mouse): raw |REL| sums, [`TAKEOVER_DISTANCE`]
    /// units per takeover.
    fn relative(has_touch: bool) -> Self {
        Self {
            mode: MotionMode::Relative,
            batches: Vec::new(),
            pending: 0.0,
            has_touch,
            touch_down: false,
            touch_down_at: None,
            last_x: None,
            last_y: None,
            slot: 0,
            slots: HashMap::new(),
            tracking: HashMap::new(),
        }
    }

    /// An absolute device (touchscreen, tablet) measured on ABS_X/ABS_Y,
    /// with the given per-axis thresholds in raw units.
    fn absolute(x: f64, y: f64, has_touch: bool) -> Self {
        Self {
            mode: MotionMode::Absolute { x, y },
            has_touch,
            ..Self::relative(has_touch)
        }
    }

    /// A device measured on the multitouch position axes (a touchpad), with
    /// the given per-axis thresholds in raw units, one position reference
    /// and one tracking id per contact.
    fn multitouch(x: f64, y: f64, has_touch: bool) -> Self {
        Self {
            mode: MotionMode::Multitouch { x, y },
            has_touch,
            ..Self::relative(has_touch)
        }
    }

    /// Feeds one event and returns the decision it produces. `now` is the
    /// event's timestamp; every window is measured against it.
    fn feed(&mut self, ev_type: EventType, code: u16, value: i32, now: Instant) -> Decision {
        match ev_type {
            EventType::KEY => match KeyCode::new(code) {
                // A real button press: the user is taking over at once. The
                // release and any auto-repeat do not fire.
                KeyCode::BTN_LEFT | KeyCode::BTN_RIGHT | KeyCode::BTN_MIDDLE => {
                    if value == 1 {
                        Decision::Takeover
                    } else {
                        Decision::None
                    }
                }
                // Touch is not a press: a contact counts only when it moves
                // past the threshold or lifts as a tap.
                KeyCode::BTN_TOUCH => self.feed_touch(value, now),
                _ => Decision::None,
            },
            EventType::RELATIVE => {
                // A scroll wheel is not the pointer moving.
                if matches!(self.mode, MotionMode::Relative)
                    && (code == RelativeAxisCode::REL_X.0 || code == RelativeAxisCode::REL_Y.0)
                {
                    self.pending += value.unsigned_abs() as f64;
                }
                Decision::None
            }
            EventType::ABSOLUTE => {
                // A touchscreen reports the finger's position on ABS_X/ABS_Y
                // or on the multitouch axes: that is only motion while the
                // finger is actually down (BTN_TOUCH). A device without a
                // touch key reports a real pointer, which always counts. The
                // two axis families never share a reference: a device
                // measured on ABS_X/ABS_Y ignores the multitouch axes, and
                // one measured on the multitouch axes keeps one reference per
                // contact, so neither a mirrored ABS_X/ABS_Y report (the
                // kernel's single-pointer emulation jumps between contacts)
                // nor a slot switch counts as movement.
                let mode = self.mode;
                // The slot bookkeeping is not motion and happens whether or
                // not the touch key says a contact is down: a frame's
                // tracking id arrives before its BTN_TOUCH press.
                if matches!(mode, MotionMode::Multitouch { .. }) {
                    if code == AbsoluteAxisCode::ABS_MT_SLOT.0 {
                        self.slot = value as u32;
                    } else if code == AbsoluteAxisCode::ABS_MT_TRACKING_ID.0 {
                        self.feed_tracking(value);
                    }
                }
                let counts = matches!(mode, MotionMode::Absolute { .. } | MotionMode::Multitouch { .. })
                    && (!self.has_touch || self.touch_down);
                if counts {
                    match mode {
                        MotionMode::Absolute { x, y } => {
                            if code == AbsoluteAxisCode::ABS_X.0 {
                                self.pending += abs_change(&mut self.last_x, x, value);
                            } else if code == AbsoluteAxisCode::ABS_Y.0 {
                                self.pending += abs_change(&mut self.last_y, y, value);
                            }
                        }
                        MotionMode::Multitouch { x, y } => {
                            if code == AbsoluteAxisCode::ABS_MT_POSITION_X.0
                                || code == AbsoluteAxisCode::ABS_MT_POSITION_Y.0
                            {
                                let pos = self.slots.entry(self.slot).or_insert((None, None));
                                if code == AbsoluteAxisCode::ABS_MT_POSITION_X.0 {
                                    self.pending += abs_change(&mut pos.0, x, value);
                                } else {
                                    self.pending += abs_change(&mut pos.1, y, value);
                                }
                            }
                        }
                        MotionMode::Relative => {}
                    }
                }
                Decision::None
            }
            EventType::SYNCHRONIZATION if code == SynchronizationCode::SYN_REPORT.0 => {
                self.close_batch(now)
            }
            _ => Decision::None,
        }
    }

    /// BTN_TOUCH down and up. A contact counts only as a tap — down and up
    /// within [`TAP_WINDOW`] — or through the motion it produces; a palm
    /// resting on the pad, however long, is not one.
    fn feed_touch(&mut self, value: i32, now: Instant) -> Decision {
        match value {
            1 => {
                if !self.touch_down {
                    self.touch_down = true;
                    self.touch_down_at = Some(now);
                } else if self.touch_down_at.is_none() {
                    // A contact already down when the reader opened was
                    // seeded without a start time; this is its buffered
                    // press event, so the tap timer starts here. A contact
                    // that was genuinely held before the open emits no
                    // press event, so it stays untappable.
                    self.touch_down_at = Some(now);
                }
                Decision::None
            }
            0 if self.touch_down => {
                self.touch_down = false;
                let tap = self
                    .touch_down_at
                    .is_some_and(|at| now.duration_since(at) <= TAP_WINDOW);
                self.touch_down_at = None;
                // The position references and the contacts go with the
                // touch: a finger or palm set down again elsewhere must not
                // have the jump to its old position counted as movement.
                self.last_x = None;
                self.last_y = None;
                self.slots.clear();
                self.tracking.clear();
                if tap {
                    Decision::Takeover
                } else {
                    Decision::None
                }
            }
            // A repeat of a contact already down, or the release of one
            // already up.
            _ => Decision::None,
        }
    }

    /// ABS_MT_TRACKING_ID: -1 ends the contact in the current slot, a value
    /// of 0 or more starts a new one. A new contact gets a fresh entry with
    /// no position reference, so its first position only sets the reference
    /// — a contact replaced by another one elsewhere is not a jump.
    fn feed_tracking(&mut self, value: i32) {
        if value < 0 {
            self.tracking.remove(&self.slot);
            self.slots.remove(&self.slot);
        } else {
            self.tracking.insert(self.slot, value);
            self.slots.insert(self.slot, (None, None));
        }
    }

    /// How many contacts are down right now: the slots whose tracking id is
    /// non-negative.
    fn active_contacts(&self) -> usize {
        self.tracking.len()
    }

    /// Closes the open batch (SYN_REPORT) and decides: enough motion within
    /// the window — at least [`MOTION_BATCHES`] batches totalling more than
    /// the threshold — is a takeover. The window is consumed on a decision,
    /// so one gesture cannot fire twice.
    fn close_batch(&mut self, now: Instant) -> Decision {
        // Motion counts only while exactly one contact is down: a palm
        // (several contacts) or a two-finger gesture is not pointer
        // movement. Discard the open batch before it is recorded.
        if matches!(self.mode, MotionMode::Multitouch { .. }) && self.active_contacts() != 1 {
            self.pending = 0.0;
        }
        if self.pending > 0.0 {
            self.batches.push(Batch {
                at: now,
                distance: self.pending,
            });
        }
        self.pending = 0.0;
        if let Some(cutoff) = now.checked_sub(MOTION_WINDOW) {
            self.batches.retain(|b| b.at > cutoff);
        }
        if self.batches.len() >= MOTION_BATCHES {
            let total: f64 = self.batches.iter().map(|b| b.distance).sum();
            let limit = match self.mode {
                MotionMode::Relative => TAKEOVER_DISTANCE as f64,
                MotionMode::Absolute { .. } | MotionMode::Multitouch { .. } => 1.0,
            };
            if total > limit {
                self.batches.clear();
                return Decision::Takeover;
            }
        }
        Decision::None
    }
}

/// The change of one absolute axis in takeover distances: the raw change
/// divided by the axis's threshold. The first event of an axis only sets the
/// reference — there is nothing to measure the change against yet. A
/// non-positive threshold (an unusable axis) never contributes.
fn abs_change(last: &mut Option<i32>, threshold: f64, value: i32) -> f64 {
    let change = match last {
        Some(prev) if threshold > 0.0 => value.abs_diff(*prev) as f64 / threshold,
        _ => 0.0,
    };
    *last = Some(value);
    change
}

/// How far one absolute axis must change, in raw units, to count as one
/// takeover distance: the kernel-reported resolution scales it (the same
/// physical movement needs `resolution` times the raw units, so the threshold
/// scales with it — 8 physical units), and with no resolution reported, a
/// change of more than 1% of the axis range counts. An axis with neither a
/// resolution nor a range is unusable: an infinite threshold keeps it from
/// ever counting as movement (a zero threshold would turn any change into
/// infinity, and a zero change into NaN).
fn axis_threshold(info: AbsInfo) -> f64 {
    if info.resolution() > 0 {
        TAKEOVER_DISTANCE as f64 * info.resolution() as f64
    } else {
        let range = info.maximum().abs_diff(info.minimum()) as f64;
        if range > 0.0 {
            range / 100.0
        } else {
            f64::INFINITY
        }
    }
}

/// Which axis family measures a device's motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotionFamily {
    /// REL_X/REL_Y: raw |REL| sums.
    Relative,
    /// ABS_X/ABS_Y: per-axis thresholds.
    Absolute,
    /// ABS_MT_POSITION_X/Y with ABS_MT_SLOT: one reference and one tracking
    /// id per contact. A device with the multitouch axes is measured on
    /// them even when it also has ABS_X/ABS_Y: those are the kernel's
    /// single-pointer emulation, and with several contacts down their
    /// position jumps from one contact to another.
    Multitouch,
}

/// Which family measures a device's motion, from what it advertises:
/// relative axes win; otherwise the multitouch positions when the device
/// has the multitouch position axes and a slot axis; otherwise
/// ABS_X/ABS_Y; otherwise the multitouch family — its axes are not there
/// to feed it, so nothing counts.
fn motion_family(has_rel: bool, has_abs_xy: bool, has_mt: bool) -> MotionFamily {
    if has_rel {
        MotionFamily::Relative
    } else if has_mt {
        MotionFamily::Multitouch
    } else if has_abs_xy {
        MotionFamily::Absolute
    } else {
        MotionFamily::Multitouch
    }
}

/// Builds the machine for one device from what it advertises: a device with
/// relative axes measures raw |REL| sums; otherwise [`motion_family`] picks
/// one position axis family — the multitouch positions (tracked per
/// contact) when the device has them, else ABS_X/ABS_Y — so the same
/// physical movement is never counted twice and a slot switch is not a
/// jump. The thresholds come from each axis's reported resolution, else its
/// range.
fn machine_for(dev: &Device) -> TakeoverMachine {
    let has_touch = dev
        .supported_keys()
        .is_some_and(|ks| ks.contains(KeyCode::BTN_TOUCH));
    let has_rel = dev.supported_relative_axes().is_some_and(|ax| {
        ax.contains(RelativeAxisCode::REL_X) || ax.contains(RelativeAxisCode::REL_Y)
    });
    let abs: Vec<(AbsoluteAxisCode, AbsInfo)> = match dev.get_absinfo() {
        Ok(info) => info.collect(),
        Err(_) => Vec::new(),
    };
    let info_of = |axis: AbsoluteAxisCode| {
        abs.iter()
            .find(|(code, _)| *code == axis)
            .map(|(_, info)| *info)
    };
    let threshold = |axis: AbsoluteAxisCode| info_of(axis).map(axis_threshold);
    let has_abs_xy =
        info_of(AbsoluteAxisCode::ABS_X).is_some() || info_of(AbsoluteAxisCode::ABS_Y).is_some();
    let has_mt = info_of(AbsoluteAxisCode::ABS_MT_POSITION_X).is_some()
        && info_of(AbsoluteAxisCode::ABS_MT_POSITION_Y).is_some()
        && info_of(AbsoluteAxisCode::ABS_MT_SLOT).is_some();
    // An axis the device does not have gets an infinite threshold: it never
    // contributes.
    match motion_family(has_rel, has_abs_xy, has_mt) {
        MotionFamily::Relative => TakeoverMachine::relative(has_touch),
        MotionFamily::Absolute => TakeoverMachine::absolute(
            threshold(AbsoluteAxisCode::ABS_X).unwrap_or(f64::INFINITY),
            threshold(AbsoluteAxisCode::ABS_Y).unwrap_or(f64::INFINITY),
            has_touch,
        ),
        MotionFamily::Multitouch => TakeoverMachine::multitouch(
            threshold(AbsoluteAxisCode::ABS_MT_POSITION_X).unwrap_or(f64::INFINITY),
            threshold(AbsoluteAxisCode::ABS_MT_POSITION_Y).unwrap_or(f64::INFINITY),
            has_touch,
        ),
    }
}

/// What one reader thread remembers about its own device between events.
struct DeviceFeed {
    /// This reader's id, keying its held keys in [`State::held_by`].
    id: u64,
    /// The keys this reader holds down, mirrored in [`State::held_by`]
    /// under this reader's id.
    held: Vec<Keycode>,
    /// The takeover decision machine for this device: motion, touch and
    /// buttons, nothing else.
    machine: TakeoverMachine,
}

/// Applies one kernel event: keys update the reader's held-key bookkeeping;
/// motion, touch and buttons go to the takeover machine, and every
/// [`Decision::Takeover`] it makes is recorded as one more takeover in the
/// shared state. The only clock it reads is the `now` it passes on.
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
            if matches!(
                key,
                KeyCode::BTN_LEFT | KeyCode::BTN_RIGHT | KeyCode::BTN_MIDDLE | KeyCode::BTN_TOUCH
            ) {
                // Buttons and touch are the machine's decision, not keys:
                // they never enter the held list.
                if dev.machine.feed(ev_type, code, value, now) == Decision::Takeover {
                    state.takeovers += 1;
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
        EventType::RELATIVE | EventType::ABSOLUTE | EventType::SYNCHRONIZATION => {
            let takeover = dev.machine.feed(ev_type, code, value, now) == Decision::Takeover;
            if takeover {
                state.takeovers += 1;
            }
        }
        _ => {}
    }
}

/// Takes a reader's held keys out of the shared state when its device goes
/// away; keys other readers hold stay.
fn release_reader(state: &mut State, id: u64) {
    state.held_by.remove(&id);
    state.readers = state.readers.saturating_sub(1);
}

/// A handle to the running readers; poll it for the user's input.
pub struct EvdevInput {
    state: Arc<Mutex<State>>,
}

impl EvdevInput {
    /// Starts the readers: one synchronous scan now, then one every
    /// [`RESCAN`]. The scan thread runs even when the first scan found no
    /// device — reading `/dev/input/event*` needs the `input` group, and a
    /// device plugged in later is picked up without a restart — so
    /// [`EvdevInput::has_readers`] tells the caller whether any reader is
    /// running now.
    pub fn start() -> EvdevInput {
        let state = Arc::new(Mutex::new(State::default()));
        let paths = Arc::new(Mutex::new(HashSet::new()));
        let rejected = Arc::new(Mutex::new(HashMap::new()));
        scan(&state, &paths, &rejected);
        let st = Arc::clone(&state);
        let pa = Arc::clone(&paths);
        let re = Arc::clone(&rejected);
        if std::thread::Builder::new()
            .name("evdev-scan".into())
            .spawn(move || loop {
                std::thread::sleep(RESCAN);
                scan(&st, &pa, &re);
            })
            .is_err()
        {
            // The readers already running keep working; only replugged
            // devices would go unnoticed.
            log::warn!("cannot spawn the evdev scan thread");
        }
        EvdevInput { state }
    }

    /// The keys held down on any user device right now.
    pub fn keys(&self) -> Vec<Keycode> {
        self.lock().keys()
    }

    /// Whether any reader thread is running right now. False after start
    /// when no keyboard or pointer could be read (no `input` group, no
    /// devices): the scan thread keeps looking, so a device that appears
    /// later is picked up without a restart.
    pub fn has_readers(&self) -> bool {
        self.lock().readers > 0
    }

    /// How many takeover decisions the readers have made since start: motion
    /// past the threshold, taps and button presses. The watcher in watch.rs
    /// acts on the ones that arrive while it is eligible to.
    pub fn takeovers(&self) -> u64 {
        self.lock().takeovers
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
///
/// Only paths that are neither being read nor already rejected are opened:
/// [`evdev::enumerate`] opens every `event*` node on every pass, and
/// reopening a suspended touchpad (i2c-hid) wakes it from runtime suspend. A
/// node that was opened and turned out not to be the agent's own keyboard or
/// pointer is remembered in `rejected` by its inode, so it is not reopened on
/// every pass; a replug (a new inode) is examined again. A device that cannot
/// be opened (no permission yet) is retried on the next pass, not cached.
fn scan(
    state: &Arc<Mutex<State>>,
    paths: &Arc<Mutex<HashSet<PathBuf>>>,
    rejected: &Arc<Mutex<HashMap<PathBuf, u64>>>,
) -> usize {
    let mut spawned = 0;
    let Ok(dir) = std::fs::read_dir(INPUT_DIR) else {
        return 0;
    };
    let mut present: HashSet<PathBuf> = HashSet::new();
    for entry in dir.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.starts_with("event") {
            continue;
        }
        let path = entry.path();
        present.insert(path.clone());
        if paths.lock().unwrap_or_else(|e| e.into_inner()).contains(&path) {
            continue;
        }
        // The node's identity right now: a stat, not an open, so it does not
        // wake a suspended device.
        let ino = entry.metadata().map(|m| m.ino()).ok();
        if let Some(ino) = ino
            && rejected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&path)
                == Some(&ino)
        {
            continue;
        }
        // Opening the device is the expensive part — and it wakes a
        // suspended touchpad — so it happens only here, for a path that is
        // not being read and not already rejected.
        let dev = match Device::open(&path) {
            Ok(dev) => dev,
            Err(e) => {
                log::debug!("cannot open {}: {e}", path.display());
                continue;
            }
        };
        // The agent's own mouse and keyboard: never the user's.
        if dev.name() == Some(DEVICE_NAME) {
            if let Some(ino) = ino {
                rejected.lock().unwrap_or_else(|e| e.into_inner()).insert(path, ino);
            }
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
            if let Some(ino) = ino {
                rejected.lock().unwrap_or_else(|e| e.into_inner()).insert(path, ino);
            }
            continue;
        }
        // Claim the path before spawning, so the next scan does not open it
        // twice; the reader gives it back if the device errors.
        paths.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone());
        state.lock().unwrap_or_else(|e| e.into_inner()).readers += 1;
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
                state.lock().unwrap_or_else(|e| e.into_inner()).readers -= 1;
                paths.lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
                log::warn!("cannot spawn the evdev reader for {}: {e}", path.display());
            }
        }
    }
    // Forget nodes that are gone, so a path reused by a new device is
    // examined fresh.
    rejected
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|path, _| present.contains(path));
    spawned
}

/// The reader's clock: it starts at "now" and advances by the kernel's own
/// deltas between event timestamps, so a stalled reader or a backlog of
/// buffered events cannot fold seconds of real time into one motion window,
/// or stretch a long hold into a tap. A timestamp that goes backwards (a
/// wall-clock step) advances the clock by nothing.
struct EventClock {
    at: Instant,
    prev: Option<SystemTime>,
}

impl EventClock {
    fn new() -> Self {
        Self {
            at: Instant::now(),
            prev: None,
        }
    }

    /// The stamped time of one event with kernel timestamp `ts`.
    fn advance(&mut self, ts: SystemTime) -> Instant {
        if let Some(prev) = self.prev {
            // duration_since is an Err when the clock stepped backwards; a
            // backwards step then advances the stamp by nothing.
            if let Ok(delta) = ts.duration_since(prev) {
                self.at += delta;
            }
        }
        self.prev = Some(ts);
        self.at
    }
}

/// Reads one device until it really goes away — an unplug, or the device
/// erroring — then takes its held keys out of the shared state and gives its
/// path back (so a replug is picked up again). A read interrupted by a
/// signal, or momentarily unable to deliver data, is retried.
fn read_device(
    path: PathBuf,
    mut dev: Device,
    id: u64,
    state: Arc<Mutex<State>>,
    paths: Arc<Mutex<HashSet<PathBuf>>>,
) {
    let mut feed = DeviceFeed {
        id,
        held: Vec::new(),
        machine: machine_for(&dev),
    };
    // Keys already held when the reader opens — it adopted the device
    // mid-press — are seeded, so their releases are not lost. A contact
    // already down counts for its motion, but its lift cannot be a tap: the
    // press was not seen, so its duration is unknown.
    if let Ok(keys) = dev.get_key_state() {
        for key in keys.iter() {
            if key == KeyCode::BTN_TOUCH {
                feed.machine.touch_down = true;
                continue;
            }
            if let Some(k) = keycode_of(key) && !feed.held.contains(&k) {
                feed.held.push(k);
            }
        }
    }
    if !feed.held.is_empty() {
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held_by
            .insert(id, feed.held.clone());
    }
    // The name is cached from when the device was opened; no input content
    // is logged.
    let name = dev.name().unwrap_or("unknown device").to_string();
    // The machine's windows are measured on the kernel's own event times, not
    // on when this thread happens to process them.
    let mut clock = EventClock::new();
    loop {
        let events = match dev.fetch_events() {
            Ok(events) => events,
            // A signal or a momentary lack of data: the device is fine, try
            // again. Anything else — ENODEV when it is unplugged, or a real
            // error — ends the reader; the scan thread re-adopts it within
            // [`RESCAN`].
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                continue;
            }
            Err(e) => {
                log::info!("evdev reader stopped for {name}: {e}");
                break;
            }
        };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        for ev in events {
            let now = clock.advance(ev.timestamp());
            apply_event(&mut st, &mut feed, ev.event_type(), ev.code(), ev.value(), now);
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

    /// A relative machine without touch: a mouse.
    fn mouse() -> TakeoverMachine {
        TakeoverMachine::relative(false)
    }

    /// An absolute touchpad machine: 1% of a 4000-unit axis range.
    fn touchpad() -> TakeoverMachine {
        TakeoverMachine::absolute(40.0, 40.0, true)
    }

    /// A Magic-Trackpad-like machine: the real device advertises
    /// ABS_X/ABS_Y (the kernel's single-pointer emulation) and the
    /// multitouch position axes with slots, so it is measured on the
    /// multitouch axes, with the thresholds its reported resolutions give —
    /// 8 * 47 raw units on X, 8 * 44 on Y.
    fn magic_trackpad() -> TakeoverMachine {
        assert_eq!(motion_family(false, true, true), MotionFamily::Multitouch);
        TakeoverMachine::multitouch(8.0 * 47.0, 8.0 * 44.0, true)
    }

    fn rel(m: &mut TakeoverMachine, axis: RelativeAxisCode, value: i32, now: Instant) {
        m.feed(EventType::RELATIVE, axis.0, value, now);
    }

    fn abs(m: &mut TakeoverMachine, axis: AbsoluteAxisCode, value: i32, now: Instant) {
        m.feed(EventType::ABSOLUTE, axis.0, value, now);
    }

    fn key(m: &mut TakeoverMachine, code: KeyCode, value: i32, now: Instant) -> Decision {
        m.feed(EventType::KEY, code.0, value, now)
    }

    fn syn(m: &mut TakeoverMachine, now: Instant) -> Decision {
        m.feed(
            EventType::SYNCHRONIZATION,
            SynchronizationCode::SYN_REPORT.0,
            0,
            now,
        )
    }

    /// A reader's bookkeeping for tests: its own id, no held keys, a relative
    /// machine.
    fn device(id: u64) -> DeviceFeed {
        DeviceFeed {
            id,
            held: Vec::new(),
            machine: TakeoverMachine::relative(false),
        }
    }

    fn press(state: &mut State, dev: &mut DeviceFeed, code: KeyCode, value: i32, now: Instant) {
        apply_event(state, dev, EventType::KEY, code.0, value, now);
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
    fn jitter_below_the_threshold_is_not_a_takeover() {
        let now = Instant::now();
        let mut m = mouse();
        // A desk bump: three batches, but only 6 units in total.
        for _ in 0..3 {
            rel(&mut m, RelativeAxisCode::REL_X, 2, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
        // A single stray event, alone in the window: not enough batches.
        let later = now + Duration::from_millis(500);
        rel(&mut m, RelativeAxisCode::REL_Y, 100, later);
        assert_eq!(syn(&mut m, later), Decision::None);
    }

    #[test]
    fn three_batches_over_the_distance_fire_a_takeover() {
        let now = Instant::now();
        let mut m = mouse();
        rel(&mut m, RelativeAxisCode::REL_X, 3, now);
        assert_eq!(syn(&mut m, now), Decision::None); // 3 units, 1 batch
        rel(&mut m, RelativeAxisCode::REL_Y, 3, now);
        assert_eq!(syn(&mut m, now), Decision::None); // 6 units, 2 batches
        rel(&mut m, RelativeAxisCode::REL_X, 3, now);
        assert_eq!(syn(&mut m, now), Decision::Takeover); // 9 > 8, 3 batches
        // The window is consumed: one more batch alone does not fire again.
        rel(&mut m, RelativeAxisCode::REL_X, 100, now);
        assert_eq!(syn(&mut m, now), Decision::None);
    }

    #[test]
    fn resting_touch_without_movement_is_not_a_takeover() {
        let t0 = Instant::now();
        let mut m = touchpad();
        // A palm rests on the pad: the contact is down, and the sensor
        // jitters a unit or two per report — far below the threshold.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        let mut x = 100;
        for i in 0..30 {
            let now = t0 + Duration::from_millis(i * 20);
            x += if i % 2 == 0 { 1 } else { -1 };
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
        // Lifted after a second and a half: not a tap either.
        let lift = t0 + Duration::from_millis(1500);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 0, lift), Decision::None);
    }

    #[test]
    fn a_touch_lifted_within_the_tap_window_is_a_takeover() {
        let t0 = Instant::now();
        let mut m = touchpad();
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        // A tap: down and up within 300 ms — the boundary counts.
        assert_eq!(
            key(&mut m, KeyCode::BTN_TOUCH, 0, t0 + Duration::from_millis(300)),
            Decision::Takeover
        );
        // A hold longer than the tap window, lifted: not a tap.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        assert_eq!(
            key(&mut m, KeyCode::BTN_TOUCH, 0, t0 + Duration::from_millis(301)),
            Decision::None
        );
        // A repeat of a contact already down decides nothing.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        // And the release of a contact already up does not.
        let mut up = touchpad();
        assert_eq!(key(&mut up, KeyCode::BTN_TOUCH, 0, t0), Decision::None);
    }

    #[test]
    fn button_presses_fire_at_once() {
        let now = Instant::now();
        let mut m = mouse();
        for code in [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE] {
            assert_eq!(key(&mut m, code, 1, now), Decision::Takeover, "{code:?}");
            // The release and any auto-repeat do not fire.
            assert_eq!(key(&mut m, code, 0, now), Decision::None);
            assert_eq!(key(&mut m, code, 2, now), Decision::None);
        }
        // Other buttons are not the pointer's.
        assert_eq!(key(&mut m, KeyCode::BTN_SIDE, 1, now), Decision::None);
        // And touch is not a press: see the tap tests.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, now), Decision::None);
    }

    #[test]
    fn absolute_motion_is_measured_against_the_axis_threshold() {
        let t0 = Instant::now();
        // A touchpad reporting a 4000-unit axis: the threshold is 40 units.
        let mut m = TakeoverMachine::absolute(40.0, 40.0, true);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        // The first position only sets the reference.
        abs(&mut m, AbsoluteAxisCode::ABS_X, 100, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        // Three batches of 20 units each: 60/40 = 1.5 > 1.
        for (i, x) in [120, 140, 160].into_iter().enumerate() {
            let now = t0 + Duration::from_millis(20 + i as u64 * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected);
        }
    }

    #[test]
    fn resolution_scales_the_absolute_threshold() {
        let t0 = Instant::now();
        // A tablet reporting 100 units per millimetre: one takeover distance
        // is 8 mm = 800 raw units.
        let mut m = TakeoverMachine::absolute(800.0, 800.0, true);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_X, 0, t0);
        // 3 mm steps: 900 units over three batches — over the 800-unit bar.
        for (i, x) in [300, 600, 900].into_iter().enumerate() {
            let now = t0 + Duration::from_millis(20 + i as u64 * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected);
        }
    }

    #[test]
    fn axis_threshold_scales_by_resolution_or_range() {
        // A reported resolution scales the distance: 8 physical units, i.e.
        // 8 * resolution raw units.
        let res = AbsInfo::new(0, 0, 20000, 0, 0, 100);
        assert_eq!(axis_threshold(res), 800.0);
        // No resolution: more than 1% of the axis range.
        let range = AbsInfo::new(0, 0, 4096, 0, 0, 0);
        assert_eq!(axis_threshold(range), 40.96);
        // Neither resolution nor range (min == max): the axis is unusable,
        // so it never counts as movement instead of dividing by zero.
        let zero = AbsInfo::new(0, 7, 7, 0, 0, 0);
        assert_eq!(axis_threshold(zero), f64::INFINITY);
    }

    #[test]
    fn motion_family_picks_one_axis_family() {
        // A mouse: relative axes win over everything.
        assert_eq!(motion_family(true, false, false), MotionFamily::Relative);
        assert_eq!(motion_family(true, true, true), MotionFamily::Relative);
        // The Magic Trackpad: it has ABS_X/ABS_Y and the multitouch axes,
        // and is measured on the multitouch axes — its ABS_X/ABS_Y are the
        // kernel's single-pointer emulation, which jumps between contacts.
        assert_eq!(motion_family(false, true, true), MotionFamily::Multitouch);
        // A touchpad with only the multitouch axes.
        assert_eq!(motion_family(false, false, true), MotionFamily::Multitouch);
        // A touchscreen without slots: ABS_X/ABS_Y, as before.
        assert_eq!(motion_family(false, true, false), MotionFamily::Absolute);
        // Neither family advertised: the multitouch machine, whose axes are
        // not there to feed it.
        assert_eq!(motion_family(false, false, false), MotionFamily::Multitouch);
    }

    #[test]
    fn batches_outside_the_window_do_not_count() {
        let now = Instant::now();
        let mut m = mouse();
        // An old batch, far outside the 150 ms window.
        let old = now
            .checked_sub(Duration::from_millis(500))
            .expect("uptime is more than 500 ms");
        rel(&mut m, RelativeAxisCode::REL_X, 100, old);
        assert_eq!(syn(&mut m, old), Decision::None);
        // Two fresh batches on top of it: the window holds only the fresh
        // ones, so two batches are not yet enough.
        for _ in 0..2 {
            rel(&mut m, RelativeAxisCode::REL_X, 100, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
        // The third fresh batch closes it: 3 batches in the window, 300 > 8.
        rel(&mut m, RelativeAxisCode::REL_X, 100, now);
        assert_eq!(syn(&mut m, now), Decision::Takeover);
    }

    #[test]
    fn scroll_does_not_count_as_motion() {
        let now = Instant::now();
        let mut m = mouse();
        for _ in 0..5 {
            rel(&mut m, RelativeAxisCode::REL_WHEEL, 3, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
    }

    #[test]
    fn absolute_axes_need_the_touch_down() {
        let now = Instant::now();
        // A touchscreen with the finger up: not motion.
        let mut m = touchpad();
        for x in [100, 120, 140, 160] {
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
        // Finger down: the same movement counts.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, now), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_X, 100, now);
        assert_eq!(syn(&mut m, now), Decision::None); // the reference only
        for (i, x) in [120, 140, 160].into_iter().enumerate() {
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected);
        }
        // Finger up again — after the tap window, so not a tap: movement is
        // ignored once more.
        let later = now + Duration::from_millis(400);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 0, later), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_Y, 200, later);
        assert_eq!(syn(&mut m, later), Decision::None);
    }

    #[test]
    fn devices_without_a_touch_key_always_count() {
        let now = Instant::now();
        // A device without a touch key reports a real pointer: its absolute
        // motion always counts.
        let mut m = TakeoverMachine::absolute(40.0, 40.0, false);
        abs(&mut m, AbsoluteAxisCode::ABS_X, 50, now);
        assert_eq!(syn(&mut m, now), Decision::None);
        for (i, x) in [70, 90, 110].into_iter().enumerate() {
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected);
        }
    }

    #[test]
    fn multitouch_axes_count_like_abs_axes() {
        let now = Instant::now();
        // A touchpad that reports only the multitouch axes: the same rule as
        // ABS_X/ABS_Y — only while the contact is down.
        let mut m = TakeoverMachine::multitouch(40.0, 40.0, true);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 100, now);
        assert_eq!(syn(&mut m, now), Decision::None);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, now), Decision::None);
        // The contact declares itself: one active contact, so its motion
        // counts.
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, now);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 7, now);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 100, now);
        assert_eq!(syn(&mut m, now), Decision::None); // the reference only
        for (i, x) in [120, 140, 160].into_iter().enumerate() {
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected);
        }
    }

    #[test]
    fn slot_switches_are_not_movement() {
        let t0 = Instant::now();
        // A protocol-B touchpad with two contacts: a resting palm on slot 0
        // and a loosely resting finger on slot 1. Neither moves past the
        // threshold, so switching between the slots must not be counted as
        // movement — the old shared reference saw the jump between the two
        // positions as motion on every report.
        let mut m = TakeoverMachine::multitouch(40.0, 40.0, true);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        // Each contact declares itself and establishes its own reference,
        // far apart.
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 7, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 100, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 8, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 900, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        // Alternating between the two contacts, holding each position: the
        // per-slot references do not move, so nothing accumulates.
        for i in 1..12 {
            let now = t0 + Duration::from_millis(i * 20);
            let slot = (i % 2) as i32;
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, slot, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, if slot == 0 { 100 } else { 900 }, now);
            assert_eq!(syn(&mut m, now), Decision::None, "slot switch at {i}");
        }
        // One of the two lifts; the remaining contact's real movement still
        // fires once it passes the threshold over enough batches.
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, t0 + Duration::from_millis(300));
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, -1, t0 + Duration::from_millis(300));
        for (i, x) in [140, 180, 220].into_iter().enumerate() {
            let now = t0 + Duration::from_millis(400 + i as u64 * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 2 {
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected, "slot movement at {i}");
        }
    }

    #[test]
    fn a_resting_palm_is_not_a_takeover() {
        let t0 = Instant::now();
        let mut m = magic_trackpad();
        // A palm rests on the pad: BTN_TOUCH down and two contacts.
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 10, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 11, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 2000, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        // Over two seconds the kernel's emulated ABS_X/ABS_Y jump between
        // the two contacts' positions, while each contact's own position
        // drifts a couple of units — well under the threshold. Neither is
        // pointer movement: a palm is several contacts.
        for i in 1..100 {
            let now = t0 + Duration::from_millis(i * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, if i % 2 == 0 { 2 } else { -2 }, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 2000 + if i % 2 == 0 { -2 } else { 2 }, now);
            abs(&mut m, AbsoluteAxisCode::ABS_X, if i % 2 == 0 { 0 } else { 2000 }, now);
            abs(&mut m, AbsoluteAxisCode::ABS_Y, if i % 2 == 0 { 0 } else { 2000 }, now);
            assert_eq!(syn(&mut m, now), Decision::None, "palm at {i}");
        }
        // Lifted after two seconds: not a tap either.
        let lift = t0 + Duration::from_millis(2000);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 0, lift), Decision::None);
    }

    #[test]
    fn a_replaced_contact_is_not_a_jump() {
        let t0 = Instant::now();
        let mut m = magic_trackpad();
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 10, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 0, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        // The contact slides a couple of units per report: no takeover.
        let mut x = 0;
        for i in 1..20 {
            let now = t0 + Duration::from_millis(i * 20);
            x += 2;
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x, now);
            assert_eq!(syn(&mut m, now), Decision::None, "slide at {i}");
        }
        // The contact is replaced by a new one 3000 units away in the same
        // slot: the new contact has no position reference, so its first
        // position only sets the reference — the jump to where the old
        // contact was is not movement.
        let replace = t0 + Duration::from_millis(500);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, -1, replace);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 11, replace);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 3000, replace);
        assert_eq!(syn(&mut m, replace), Decision::None);
        // The new contact rests, jitters a unit or two as sensors do: still
        // no takeover.
        for i in 1..20 {
            let now = replace + Duration::from_millis(i * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 3000 + if i % 2 == 0 { 1 } else { -1 }, now);
            assert_eq!(syn(&mut m, now), Decision::None, "still at {i}");
        }
    }

    #[test]
    fn one_finger_moving_quickly_is_a_takeover() {
        let t0 = Instant::now();
        let mut m = magic_trackpad();
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 10, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 0, t0);
        assert_eq!(syn(&mut m, t0), Decision::None); // the reference only
        // One contact moving 600 raw units over five batches within
        // 150 ms: over the 8 * 47 = 376-unit X threshold, one contact
        // down, so it counts.
        let mut x = 0;
        for i in 0..5 {
            let now = t0 + Duration::from_millis(10 + i as u64 * 30);
            x += 120;
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x, now);
            let decision = syn(&mut m, now);
            let expected = if i == 3 {
                // Four batches, 480/376 = 1.28 > 1.
                Decision::Takeover
            } else {
                Decision::None
            };
            assert_eq!(decision, expected, "finger at {i}");
        }
    }

    #[test]
    fn two_fingers_moving_together_are_not_a_takeover() {
        let t0 = Instant::now();
        let mut m = magic_trackpad();
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 10, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 0, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_TRACKING_ID, 11, t0);
        abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, 300, t0);
        assert_eq!(syn(&mut m, t0), Decision::None);
        // Two contacts moving together the way the one finger did: 600 raw
        // units between them over five batches within 150 ms — a
        // two-finger gesture is not a pointer move.
        let mut x0 = 0;
        let mut x1 = 300;
        for i in 0..5 {
            let now = t0 + Duration::from_millis(10 + i as u64 * 30);
            x0 += 60;
            x1 += 60;
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 0, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x0, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_SLOT, 1, now);
            abs(&mut m, AbsoluteAxisCode::ABS_MT_POSITION_X, x1, now);
            assert_eq!(syn(&mut m, now), Decision::None, "two fingers at {i}");
        }
    }

    #[test]
    fn a_seeded_contact_whose_press_was_buffered_can_still_be_a_tap() {
        // The reader adopted the device mid-press: get_key_state() seeded the
        // contact down without a start time, and the press event was still
        // buffered. When it arrives it arms the tap timer, so a quick lift is
        // a tap.
        let t0 = Instant::now();
        let mut m = TakeoverMachine::relative(false);
        m.touch_down = true; // as seeded from get_key_state()
        assert_eq!(m.touch_down_at, None);
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 1, t0), Decision::None);
        assert_eq!(m.touch_down_at, Some(t0));
        assert_eq!(
            key(&mut m, KeyCode::BTN_TOUCH, 0, t0 + Duration::from_millis(200)),
            Decision::Takeover
        );
    }

    #[test]
    fn a_pre_held_contact_with_no_press_event_is_not_a_tap() {
        // The contact was genuinely held before the reader opened and emits
        // no press event, so its lift must not be a tap however quick.
        let t0 = Instant::now();
        let mut m = TakeoverMachine::relative(false);
        m.touch_down = true;
        assert_eq!(key(&mut m, KeyCode::BTN_TOUCH, 0, t0 + Duration::from_millis(50)), Decision::None);
    }

    #[test]
    fn a_zero_range_axis_never_triggers_a_takeover() {
        let now = Instant::now();
        // min == max and no resolution: an unusable axis. A large apparent
        // change must contribute nothing, not +inf.
        let mut m = TakeoverMachine::absolute(f64::INFINITY, f64::INFINITY, false);
        for (i, x) in [0, 1000, 2000, 3000, 4000].into_iter().enumerate() {
            let now = now + Duration::from_millis(i as u64 * 20);
            abs(&mut m, AbsoluteAxisCode::ABS_X, x, now);
            assert_eq!(syn(&mut m, now), Decision::None);
        }
    }

    #[test]
    fn event_clock_advances_by_kernel_time_not_processing_time() {
        let mut clock = EventClock::new();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        // The first event anchors the clock.
        let t0 = clock.advance(base);
        // 200 ms of kernel time later.
        let t1 = clock.advance(base + Duration::from_millis(200));
        assert_eq!(t1.duration_since(t0), Duration::from_millis(200));
        // One more second of kernel time: the stamp advances by the kernel's
        // delta, not by how much wall time the reader spent processing.
        let t2 = clock.advance(base + Duration::from_millis(1200));
        assert_eq!(t2.duration_since(t1), Duration::from_secs(1));
        // A timestamp that goes backwards (a wall-clock step) does not move it.
        let t3 = clock.advance(base + Duration::from_millis(1100));
        assert_eq!(t3, t2);
    }

    #[test]
    fn keys_track_press_and_release() {
        let now = Instant::now();
        let mut state = State::default();
        let mut dev = device(1);
        press(&mut state, &mut dev, KeyCode::KEY_A, 1, now);
        assert_eq!(state.keys(), vec![Keycode::A]);
        assert_eq!(dev.held, vec![Keycode::A]);
        // Auto-repeat changes nothing.
        press(&mut state, &mut dev, KeyCode::KEY_A, 2, now);
        assert_eq!(state.keys(), vec![Keycode::A]);
        press(&mut state, &mut dev, KeyCode::KEY_A, 0, now);
        assert!(state.keys().is_empty());
        assert!(dev.held.is_empty());
        // Keys watch.rs does not know never enter the list.
        press(&mut state, &mut dev, KeyCode::KEY_VOLUMEUP, 1, now);
        assert!(state.keys().is_empty());
        // The same key from two devices is listed once.
        let mut other = device(2);
        press(&mut state, &mut dev, KeyCode::KEY_B, 1, now);
        press(&mut state, &mut other, KeyCode::KEY_B, 1, now);
        assert_eq!(state.keys(), vec![Keycode::B]);
    }

    #[test]
    fn held_keys_are_per_reader() {
        let now = Instant::now();
        let mut state = State::default();
        let mut d1 = device(1);
        let mut d2 = device(2);
        // The same key down on two keyboards: listed once.
        press(&mut state, &mut d1, KeyCode::KEY_LEFTSHIFT, 1, now);
        press(&mut state, &mut d2, KeyCode::KEY_LEFTSHIFT, 1, now);
        assert_eq!(state.keys(), vec![Keycode::LShift]);
        // Releasing on one keeps it while the other still holds it.
        press(&mut state, &mut d1, KeyCode::KEY_LEFTSHIFT, 0, now);
        assert_eq!(state.keys(), vec![Keycode::LShift]);
        press(&mut state, &mut d2, KeyCode::KEY_LEFTSHIFT, 0, now);
        assert!(state.keys().is_empty());
        // An unplug takes only that reader's entry out.
        press(&mut state, &mut d1, KeyCode::KEY_A, 1, now);
        press(&mut state, &mut d2, KeyCode::KEY_A, 1, now);
        release_reader(&mut state, d1.id);
        assert_eq!(state.keys(), vec![Keycode::A]);
        release_reader(&mut state, d2.id);
        assert!(state.keys().is_empty());
    }

    #[test]
    fn accessors_read_the_shared_state() {
        let input = EvdevInput {
            state: Arc::new(Mutex::new(State {
                held_by: HashMap::from([(0, vec![Keycode::Space])]),
                takeovers: 3,
                readers: 2,
            })),
        };
        assert_eq!(input.keys(), vec![Keycode::Space]);
        assert_eq!(input.takeovers(), 3);
        assert!(input.has_readers());
        let idle = EvdevInput {
            state: Arc::new(Mutex::new(State::default())),
        };
        assert!(idle.keys().is_empty());
        assert_eq!(idle.takeovers(), 0);
        assert!(!idle.has_readers());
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
        let input = EvdevInput::start();
        assert!(input.has_readers(), "no input devices readable");
        std::thread::sleep(Duration::from_millis(300));

        // 4. The agent's own motion must not count.
        for i in 0..5 {
            let (x, y) = if i % 2 == 0 { (400, 400) } else { (410, 400) };
            agent.move_to(x, y).expect("agent move failed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let agent_takeovers = input.takeovers();
        eprintln!("agent takeovers: {agent_takeovers}");

        // 5. Let the window empty, then the user's motion must count: five
        //    batches of 2 units each are 10 > 8 units over 3+ batches.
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
        let user_takeovers = input.takeovers();
        eprintln!("user takeovers: {user_takeovers}");

        // 6. No clicks, keys or scrolls in this test: they would reach
        //    whatever window has focus.
        assert_eq!(agent_takeovers, 0, "the agent's own device must not count");
        assert!(
            user_takeovers >= 1,
            "the user's motion must count: {user_takeovers}"
        );
    }
}