//! The Open Skydive window: a floating, always-on-top bar at the bottom of the
//! screen with a card above it for the live activity feed, reviews,
//! takeover and settings, plus the full-screen overlay.

pub mod chat;
pub mod icons;
#[cfg(target_os = "macos")]
mod macos;
pub mod markdown;
pub mod overlay;
pub mod settings;
pub mod theme;

use crate::agent::AgentCmd;
use crate::capture::LiveFeed;
use crate::config::{parse_hex_color, to_hex_color, Config, MouseSpeed, SpeedTier};
use crate::shared::{FeedKind, Shared, Status};
use crate::usage::Usage;
use crate::voice::Voice;
use crossbeam_channel::Sender;
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, Frame, Key, Layout, Margin, Painter, Pos2, Rect,
    Response, RichText, Sense, Shape, Stroke, Ui, Vec2, ViewportBuilder, ViewportCommand,
    ViewportId,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::{body, Palette};

const BAR_W: f32 = 620.0;
/// Window title of the bar (borderless, so never shown); the macOS tweaks
/// find the window by it.
const BAR_TITLE: &str = "Open Skydive Bar";
const BAR_H: f32 = 56.0;
/// Transparent room around the content for the drop shadow.
const MARGIN: f32 = 22.0;
pub(crate) const BOTTOM_GAP: f32 = 86.0;
/// A run of this many thoughts/actions (or more) folds into "N steps" once
/// the conversation has moved past it.
const FOLD_STEPS: usize = 4;
/// Starter prompts shown on an empty session.
const SUGGESTIONS: &[&str] = &[
    "What am I looking at?",
    "Show me where the settings are in this app",
    "Summarize this page",
    "Teach me a shortcut for what I'm doing",
];

pub fn run(
    shared: Arc<Shared>,
    agent: Sender<AgentCmd>,
    feed: Arc<LiveFeed>,
    usage: Arc<Usage>,
    open_chat: bool,
) -> eframe::Result {
    let screen = primary_screen_size();
    let size = vec2(BAR_W + 2.0 * MARGIN, BAR_H + 2.0 * MARGIN);
    let pos = pos2((screen.x - size.x) / 2.0, screen.y - size.y - BOTTOM_GAP);
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(BAR_TITLE)
            .with_app_id("open-skydive")
            .with_inner_size(size)
            .with_position(pos)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_has_shadow(false)
            .with_icon(Arc::new(icons::app_icon(256))),
        ..Default::default()
    };
    eframe::run_native(
        "Open Skydive",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, shared, agent, feed, usage, screen, open_chat)))),
    )
}

pub fn primary_screen_size() -> Vec2 {
    if let Ok(ms) = xcap::Monitor::all() {
        let m = ms
            .iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .or(ms.first());
        if let Some(m) = m
            && let (Ok(w), Ok(h)) = (m.width(), m.height()) {
                return vec2(w as f32, h as f32);
            }
    }
    vec2(1440.0, 900.0)
}

pub struct App {
    shared: Arc<Shared>,
    agent: Sender<AgentCmd>,
    feed: Arc<LiveFeed>,
    usage: Arc<Usage>,
    voice: Voice,
    input: String,
    expanded: bool,
    settings_open: bool,
    focus_input: bool,
    screen: Vec2,
    requested_h: f32,
    last_warm: Option<Instant>,
    overlay: Arc<parking_lot::Mutex<overlay::OverlayState>>,
    started: Instant,
    /// `OPEN_SKYDIVE_SNAPSHOT=<dir>`: save PNGs of the bar and overlay after a
    /// moment, then quit (for docs and visual checks).
    snapshot: Option<std::path::PathBuf>,
    frames: u64,
    /// Sent messages, oldest first, for Up/Down recall in the input.
    history: Vec<String>,
    history_idx: Option<usize>,
    /// When the current task started (for the elapsed timer).
    task_started: Option<Instant>,
    /// The chat window (its own OS window, drawn as a deferred viewport).
    chat: Arc<parking_lot::Mutex<chat::ChatWindow>>,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Shared>,
        agent: Sender<AgentCmd>,
        feed: Arc<LiveFeed>,
        usage: Arc<Usage>,
        screen: Vec2,
        open_chat: bool,
    ) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply_visuals(&cc.egui_ctx);
        *shared.egui_ctx.lock() = Some(cc.egui_ctx.clone());
        shared.ui.lock().usage_hours_this_week = usage.hours_this_week();
        let voice = Voice::new(shared.clone(), agent.clone());
        let chat = Arc::new(parking_lot::Mutex::new(chat::ChatWindow::new(
            shared.clone(),
            agent.clone(),
            feed.clone(),
            open_chat,
        )));
        Self {
            shared,
            agent,
            feed,
            usage,
            voice,
            input: String::new(),
            expanded: true,
            // `OPEN_SKYDIVE_SNAPSHOT_VIEW=settings` opens on the settings panel
            // (for screenshots).
            settings_open: std::env::var("OPEN_SKYDIVE_SNAPSHOT_VIEW").as_deref() == Ok("settings"),
            focus_input: true,
            screen,
            requested_h: 0.0,
            last_warm: None,
            overlay: Arc::new(parking_lot::Mutex::new(overlay::OverlayState::default())),
            started: Instant::now(),
            snapshot: std::env::var_os("OPEN_SKYDIVE_SNAPSHOT").map(std::path::PathBuf::from),
            frames: 0,
            history: Vec::new(),
            history_idx: None,
            task_started: None,
            chat,
        }
    }

    fn open_chat(&mut self) {
        let mut c = self.chat.lock();
        c.open = true;
        c.focus_input();
        drop(c);
        let ctx = self.shared.egui_ctx.lock().clone();
        if let Some(ctx) = ctx {
            ctx.send_viewport_cmd_to(chat::viewport_id(), ViewportCommand::Focus);
        }
    }

    fn show_chat(&mut self, ctx: &egui::Context) {
        if !self.chat.lock().open {
            return;
        }
        let state = self.chat.clone();
        ctx.show_viewport_deferred(chat::viewport_id(), chat::ChatWindow::builder(self.screen), move |ui, _class| {
            state.lock().ui(ui);
        });
    }

    fn send(&self, cmd: AgentCmd) {
        let _ = self.agent.send(cmd);
    }

    fn submit(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input.clear();
        self.history_idx = None;
        if self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        self.expanded = true;
        self.settings_open = false;
        // "stop", "wait", "go ahead"… act instantly while working.
        if crate::intent::handle(&self.shared, &self.agent, &text) {
            return;
        }
        self.feed.warm(Duration::from_secs(15));
        self.send(AgentCmd::Message(text));
    }

    fn stop(&self) {
        self.shared.request_stop();
        self.send(AgentCmd::Stop);
    }

    fn warm_feed(&mut self) {
        if self.last_warm.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.feed.warm(Duration::from_secs(20));
            self.last_warm = Some(Instant::now());
        }
    }

    fn time(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        overlay::prune(&self.shared);
        if let Some(m) = ctx.input(|i| i.viewport().monitor_size)
            && m.x > 100.0 {
                self.screen = m;
            }

        // Hotkey: bring the bar forward and focus the input.
        let fired = std::mem::take(&mut self.shared.ui.lock().hotkey_fired);
        if fired {
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.focus_input = true;
        }

        let running = self.shared.running.load(Ordering::SeqCst);
        match (running, self.task_started) {
            (true, None) => self.task_started = Some(Instant::now()),
            (false, Some(_)) => self.task_started = None,
            _ => {}
        }
        // Esc with nothing running tucks the card away (Esc Esc while
        // running is the global stop, handled by the watcher).
        if !running && self.input.is_empty() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.expanded = false;
            self.settings_open = false;
        }

        // The chat window borrows the bar's microphone.
        let toggle = std::mem::take(&mut self.shared.ui.lock().mic_toggle);
        if toggle {
            self.voice.toggle();
            if self.voice.is_listening() && !self.shared.voice_to_chat.load(Ordering::SeqCst) {
                self.warm_feed();
            }
        }
        self.shared.ui.lock().listening = self.voice.is_listening();

        let pal = Palette::for_mode(ui.visuals().dark_mode);
        let resp = Frame::NONE.inner_margin(Margin::same(MARGIN as i8)).show(ui, |ui| {
            ui.set_width(BAR_W);
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            self.card(ui, &pal);
            self.bar(ui, &pal);
        });
        let content_h = resp.response.rect.height();
        self.fit_window(&ctx, content_h);
        self.show_overlay(&ctx);
        self.show_chat(&ctx);

        self.frames += 1;
        #[cfg(target_os = "macos")]
        if self.frames % 30 == 2 {
            macos::pin_windows(BAR_TITLE, "Open Skydive Overlay");
        }
        if let Some(dir) = self.snapshot.clone() {
            if self.frames == 150 {
                let path = dir.join("bar.png");
                ctx.request_screenshot(move |img| save_png(&img, &path));
                let path = dir.join("overlay.png");
                ctx.send_viewport_cmd_to(
                    ViewportId::from_hash_of("open-skydive-overlay"),
                    ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                        save_png(&img, &path)
                    })),
                );
                if self.chat.lock().open {
                    let path = dir.join("chat.png");
                    ctx.send_viewport_cmd_to(
                        chat::viewport_id(),
                        ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                            save_png(&img, &path)
                        })),
                    );
                }
            }
            if self.frames == 240 {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }

        let busy = overlay::is_animating(&self.shared)
            || self.voice.is_listening()
            || self.shared.status().is_active();
        ctx.request_repaint_after(if busy {
            Duration::from_millis(16)
        } else if running {
            // Keep the elapsed timer ticking.
            Duration::from_millis(250)
        } else {
            Duration::from_millis(500)
        });
    }
}

// ----------------------------------------------------------------------
// Window management
// ----------------------------------------------------------------------

impl App {
    /// Resize to the content, keeping the bottom edge where it is (the bar
    /// stays put while the card grows upwards).
    fn fit_window(&mut self, ctx: &egui::Context, content_h: f32) {
        let want = content_h.ceil().max(BAR_H + 2.0 * MARGIN);
        if (want - self.requested_h).abs() < 1.0 {
            return;
        }
        let outer = ctx.input(|i| i.viewport().outer_rect);
        if let Some(outer) = outer {
            let bottom = if self.requested_h > 0.0 {
                outer.min.y + self.requested_h
            } else {
                outer.max.y
            };
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(outer.min.x, bottom - want)));
        }
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(BAR_W + 2.0 * MARGIN, want)));
        self.requested_h = want;
        ctx.request_repaint();
    }

    fn show_overlay(&mut self, ctx: &egui::Context) {
        let screen = self.screen;
        let builder = ViewportBuilder::default()
            .with_title("Open Skydive Overlay")
            .with_position(pos2(0.0, 0.0))
            .with_inner_size(screen)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_mouse_passthrough(true)
            .with_has_shadow(false)
            .with_taskbar(false)
            .with_resizable(false)
            .with_active(false);
        let shared = self.shared.clone();
        let state = self.overlay.clone();
        // Deferred: the overlay repaints on its own schedule, independent
        // of the bar, and only animates while something is on screen.
        ctx.show_viewport_deferred(
            ViewportId::from_hash_of("open-skydive-overlay"),
            builder,
            move |ui, _class| {
                let origin = ui
                    .ctx()
                    .input(|i| i.viewport().outer_rect)
                    .map(|r| r.min)
                    .unwrap_or(Pos2::ZERO);
                let rect = ui.max_rect();
                let painter = ui.painter_at(rect.expand(4000.0));
                overlay::paint(&painter, origin, screen, &shared, &mut state.lock());
                ui.ctx().request_repaint_after(if overlay::is_animating(&shared) {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(250)
                });
            },
        );
    }
}

// ----------------------------------------------------------------------
// The bar
// ----------------------------------------------------------------------

impl App {
    fn bar(&mut self, ui: &mut Ui, pal: &Palette) {
        let status = self.shared.status();
        let running = self.shared.running.load(Ordering::SeqCst);
        let listening = self.voice.is_listening();

        Frame::NONE
            .fill(pal.surface)
            .stroke(Stroke::new(1.0, pal.surface_stroke))
            .corner_radius(CornerRadius::same((BAR_H / 2.0) as u8))
            .shadow(pal.shadow())
            .inner_margin(Margin::symmetric(10, 10))
            .show(ui, |ui| {
                ui.set_height(BAR_H - 20.0);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    self.orb_button(ui, pal, &status, listening);

                    let right_w = 32.0 + 32.0 + 36.0 + 36.0 + 4.0 * 6.0 + 2.0;
                    let field_w = (ui.available_width() - right_w).max(80.0);
                    if listening {
                        self.waveform(ui, pal, field_w);
                    } else {
                        self.input_field(ui, pal, field_w, &status, running);
                    }

                    // Chat window
                    let r = round_button(ui, 32.0, Color32::TRANSPARENT, pal.hover, |p, c| {
                        icons::chat_bubble(p, c, 20.0, pal.muted)
                    })
                    .on_hover_text("Open chat");
                    if r.clicked() {
                        self.open_chat();
                    }

                    // Settings
                    let r = round_button(ui, 32.0, Color32::TRANSPARENT, pal.hover, |p, c| {
                        icons::sliders(p, c, 20.0, pal.muted, pal.surface)
                    })
                    .on_hover_text("Settings");
                    if r.clicked() {
                        self.settings_open = !self.settings_open;
                        self.expanded = true;
                    }

                    // Microphone
                    let (fill, glyph) = if listening {
                        (pal.accent, Color32::WHITE)
                    } else {
                        (Color32::TRANSPARENT, pal.text)
                    };
                    let r = round_button(ui, 36.0, fill, pal.hover, |p, c| icons::mic(p, c, 20.0, glyph))
                        .on_hover_text(if listening { "Stop listening" } else { "Talk to Open Skydive" });
                    if r.clicked() {
                        self.shared.voice_to_chat.store(false, Ordering::SeqCst);
                        self.voice.toggle();
                        if self.voice.is_listening() {
                            self.warm_feed();
                            self.expanded = true;
                        }
                    }

                    // Send / Stop
                    let has_text = !self.input.trim().is_empty();
                    if running && !has_text {
                        let r = round_button(ui, 36.0, pal.primary, pal.primary, |p, c| {
                            icons::stop_square(p, c, 36.0, pal.on_primary)
                        })
                        .on_hover_text("Stop  (Esc Esc)");
                        if r.clicked() {
                            self.stop();
                        }
                    } else {
                        let fill = if has_text { pal.primary } else { pal.disabled };
                        let r = round_button(ui, 36.0, fill, fill, |p, c| {
                            icons::arrow_up(p, c, 20.0, pal.on_primary)
                        })
                        .on_hover_text(if running { "Send direction" } else { "Start" });
                        if r.clicked() && has_text {
                            self.submit();
                        }
                    }
                });
            });
    }

    fn orb_button(&mut self, ui: &mut Ui, pal: &Palette, status: &Status, listening: bool) {
        let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click_and_drag());
        if resp.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if resp.clicked() {
            self.expanded = !self.expanded;
        }
        let resp = resp.on_hover_text("Open Skydive · drag to move, click to show or hide activity");
        let _ = resp;
        let t = self.time();
        let level = self.shared.ui.lock().mic_levels.back().copied().unwrap_or(0.0);
        let (glow, core) = match status {
            Status::Idle if listening => ((level * 12.0).clamp(0.15, 1.0), theme::SKY),
            Status::Idle => (0.15, theme::SKY),
            Status::Listening => ((level * 12.0).clamp(0.15, 1.0), theme::SKY),
            Status::Thinking => (0.45 + 0.35 * (t * 4.0).sin(), theme::SKY),
            Status::Acting(_) => (0.85, theme::ACCENT),
            Status::Review(_) => (0.6, Color32::from_rgb(0xF5, 0x9E, 0x0B)),
            Status::Paused => (0.2, Color32::from_rgb(0xFB, 0xBF, 0x24)),
        };
        let p = ui.painter();
        icons::orb(p, rect.center(), 12.5, glow, core, pal.navy);
        if matches!(status, Status::Acting(_) | Status::Thinking) {
            // Spinning highlight.
            let n = 18;
            let a0 = t * 5.0;
            let pts: Vec<Pos2> = (0..=n)
                .map(|i| {
                    let a = a0 + 1.4 * i as f32 / n as f32;
                    rect.center() + vec2(a.cos(), a.sin()) * 16.5
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(2.0, pal.accent)));
        }
    }

    fn input_field(&mut self, ui: &mut Ui, pal: &Palette, width: f32, status: &Status, running: bool) {
        let t = self.time();
        let (hint, shimmer) = match status {
            Status::Idle | Status::Listening => ("Ask Open Skydive to do anything".to_string(), false),
            Status::Thinking => ("Thinking…".to_string(), true),
            Status::Acting(s) => (format!("{s}…"), true),
            Status::Review(_) => ("Waiting for your review…".to_string(), true),
            Status::Paused => ("Paused · you're in control".to_string(), false),
        };
        let hint_color = if shimmer {
            let k = 0.55 + 0.45 * (t * 3.0).sin().abs();
            pal.muted.gamma_multiply(k)
        } else {
            pal.faint
        };
        let edit = egui::TextEdit::singleline(&mut self.input)
            .hint_text(RichText::new(hint).color(hint_color).size(15.5))
            .frame(Frame::NONE)
            .desired_width(width)
            .font(body(15.5))
            .margin(Margin::symmetric(4, 8));
        let r = ui.add(edit);
        if self.focus_input {
            r.request_focus();
            self.focus_input = false;
        }
        if r.changed() {
            self.history_idx = None;
        }
        if r.has_focus() && !self.input.is_empty() {
            self.warm_feed();
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            self.submit();
            r.request_focus();
        }
        // Up/Down recall earlier messages (only from an empty field, or
        // while already browsing, so normal editing is never hijacked).
        if r.has_focus() && !self.history.is_empty() {
            let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
            let browsing = self.history_idx.is_some();
            let next = if up && (self.input.is_empty() || browsing) {
                Some(Some(self.history_idx.map_or(self.history.len() - 1, |i| i.saturating_sub(1))))
            } else if down && browsing {
                let i = self.history_idx.unwrap_or(0) + 1;
                Some((i < self.history.len()).then_some(i))
            } else {
                None
            };
            if let Some(idx) = next {
                self.history_idx = idx;
                self.input = idx.map(|i| self.history[i].clone()).unwrap_or_default();
                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                    let end = egui::text::CCursor::new(self.input.chars().count());
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                    st.store(ui.ctx(), r.id);
                }
            }
        }
        let _ = running;
    }

    fn waveform(&mut self, ui: &mut Ui, pal: &Palette, width: f32) {
        let (rect, _) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
        let (levels, transcript) = {
            let u = self.shared.ui.lock();
            (u.mic_levels.iter().copied().collect::<Vec<f32>>(), u.live_transcript.clone())
        };
        let p = ui.painter_at(rect);
        let bars = 40usize;
        let bw = 3.0;
        let gap = (rect.width() * 0.42 - bars as f32 * bw) / bars as f32;
        let x0 = rect.left() + 4.0;
        for i in 0..bars {
            let idx = levels.len().saturating_sub(bars) + i;
            let lv = levels.get(idx).copied().unwrap_or(0.0);
            let h = (2.0 + lv * 260.0).clamp(2.0, rect.height() - 8.0);
            let x = x0 + i as f32 * (bw + gap.max(1.5));
            p.rect_filled(
                Rect::from_center_size(pos2(x, rect.center().y), vec2(bw, h)),
                1.5,
                pal.accent.gamma_multiply(0.45 + (lv * 20.0).min(0.55)),
            );
        }
        let text = if transcript.is_empty() {
            "Listening…".to_string()
        } else {
            let chars: Vec<char> = transcript.chars().collect();
            let tail: String = chars[chars.len().saturating_sub(48)..].iter().collect();
            format!("…{tail}")
        };
        p.text(
            pos2(rect.left() + rect.width() * 0.46, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            body(14.0),
            pal.muted,
        );
    }
}

// ----------------------------------------------------------------------
// The card above the bar
// ----------------------------------------------------------------------

impl App {
    fn card(&mut self, ui: &mut Ui, pal: &Palette) {
        let status = self.shared.status();
        let (has_feed, notices) = {
            let u = self.shared.ui.lock();
            (!u.feed.is_empty(), u.notices.clone())
        };
        let banner = matches!(status, Status::Review(_) | Status::Paused);
        // The chat window shows the conversation; the bar stays a bar.
        let chat_open = self.chat.lock().open;
        // A fresh session with nothing typed: offer a few starting points.
        let suggest = self.expanded
            && !chat_open
            && !has_feed
            && status == Status::Idle
            && self.input.is_empty()
            && !self.voice.is_listening();
        let show = self.settings_open
            || banner
            || !notices.is_empty()
            || suggest
            || (self.expanded && has_feed && !chat_open);
        let fade = ui.ctx().animate_bool_with_time(ui.scope_id().with("card-visible"), show, 0.16);
        if !show {
            return;
        }
        ui.scope(|ui| {
            ui.set_opacity(fade);
            Frame::NONE
                .fill(pal.surface)
                .stroke(Stroke::new(1.0, pal.surface_stroke))
                .corner_radius(CornerRadius::same(22))
                .shadow(pal.shadow())
                .inner_margin(Margin::symmetric(16, 14))
                .show(ui, |ui| {
                    ui.set_width(BAR_W - 32.0);
                    self.card_header(ui, pal, &status);
                    for n in &notices {
                        if notice(ui, pal, n) {
                            self.shared.ui.lock().notices.retain(|x| x != n);
                        }
                    }
                    match &status {
                        Status::Review(r) => self.review_banner(ui, pal, r),
                        Status::Paused => self.paused_banner(ui, pal),
                        _ => {}
                    }
                    if self.settings_open {
                        self.settings(ui, pal);
                    } else if self.expanded && has_feed && !chat_open {
                        self.activity(ui, pal);
                    } else if suggest {
                        self.suggestions(ui, pal);
                    }
                });
        });
    }

    fn suggestions(&mut self, ui: &mut Ui, pal: &Palette) {
        let hotkey = pretty_hotkey(&self.shared.config.read().behavior.hotkey);
        ui.label(
            RichText::new(format!(
                "I can see your screen and use the mouse and keyboard. Move the mouse any time to take over. {hotkey} brings me back."
            ))
            .size(13.0)
            .color(pal.muted),
        );
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for s in SUGGESTIONS {
                if pill(ui, pal, s, false).clicked() {
                    self.input = s.to_string();
                    self.focus_input = true;
                }
            }
        });
    }

    fn card_header(&mut self, ui: &mut Ui, pal: &Palette, status: &Status) {
        ui.horizontal(|ui| {
            let title = if self.settings_open { "Settings" } else { "Open Skydive" };
            let r = ui.add(
                egui::Label::new(RichText::new(title).strong().size(13.5).color(pal.text))
                    .selectable(false)
                    .sense(Sense::click_and_drag()),
            );
            if r.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }
            let tier = self.shared.config.read().behavior.speed;
            if tier == SpeedTier::Fastest {
                chip(ui, pal, "Fastest");
            }
            let t = self.time();
            let (state, dot) = match status {
                Status::Idle => ("", pal.faint),
                Status::Listening => ("Listening", pal.accent),
                Status::Thinking => ("Thinking", pal.accent.gamma_multiply(0.55 + 0.45 * (t * 4.0).sin().abs())),
                Status::Acting(_) => ("Working", pal.accent),
                Status::Review(_) => ("Needs review", pal.warn),
                Status::Paused => ("Paused", pal.warn),
            };
            if !state.is_empty() {
                let (d, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
                ui.painter().circle_filled(d.center(), 3.5, dot);
                let mut s = state.to_string();
                if let Some(t0) = self.task_started {
                    s.push_str(" · ");
                    s.push_str(&fmt_elapsed(t0.elapsed()));
                }
                ui.label(RichText::new(s).size(12.5).color(pal.muted));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let r = round_button(ui, 26.0, Color32::TRANSPARENT, pal.hover, |p, c| {
                    icons::chevron(p, c, 16.0, pal.muted, false)
                })
                .on_hover_text("Hide  (Esc)");
                if r.clicked() {
                    self.expanded = false;
                    self.settings_open = false;
                    self.shared.ui.lock().notices.clear();
                }
                if !self.settings_open {
                    let r = round_button(ui, 26.0, Color32::TRANSPARENT, pal.hover, |p, c| {
                        icons::plus(p, c, 16.0, pal.muted)
                    })
                    .on_hover_text("New session");
                    if r.clicked() {
                        if self.shared.running.load(Ordering::SeqCst) {
                            self.stop();
                        }
                        self.send(AgentCmd::NewSession);
                    }
                }
            });
        });
        ui.add_space(2.0);
    }

    fn review_banner(&mut self, ui: &mut Ui, pal: &Palette, r: &crate::shared::Review) {
        Frame::NONE
            .fill(pal.warn_soft)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Review before Open Skydive continues").strong().size(13.5));
                        ui.label(RichText::new(&r.reason).size(13.0).color(pal.text));
                        let secs = r.remaining().as_secs_f32().ceil();
                        ui.label(
                            RichText::new(format!("Continuing in {secs:.0}s · Esc Esc to stop"))
                                .size(12.0)
                                .color(pal.muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if pill(ui, pal, "Continue", true).clicked() {
                            self.send(AgentCmd::ApproveReview);
                        }
                        if pill(ui, pal, "Cancel", false).clicked() {
                            self.send(AgentCmd::CancelReview);
                        }
                    });
                });
                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                ui.painter().rect_filled(bar, 2.0, pal.warn.gamma_multiply(0.25));
                let mut done = bar;
                done.set_width(bar.width() * (1.0 - r.progress()));
                ui.painter().rect_filled(done, 2.0, pal.warn);
            });
    }

    fn paused_banner(&mut self, ui: &mut Ui, pal: &Palette) {
        Frame::NONE
            .fill(pal.accent_soft)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("You're in control").strong().size(13.5));
                        ui.label(
                            RichText::new("Open Skydive paused when you moved the mouse. Type to redirect it, or resume.")
                                .size(12.5)
                                .color(pal.muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if pill(ui, pal, "Resume", true).clicked() {
                            self.send(AgentCmd::Resume);
                        }
                        if pill(ui, pal, "Stop", false).clicked() {
                            self.stop();
                        }
                    });
                });
            });
    }

    fn activity(&mut self, ui: &mut Ui, pal: &Palette) {
        let items: Vec<crate::shared::FeedItem> = {
            let u = self.shared.ui.lock();
            u.feed.iter().rev().take(80).rev().cloned().collect()
        };
        let running = self.shared.running.load(Ordering::SeqCst);
        let kinds: Vec<FeedKind> = items.iter().map(|i| i.kind).collect();
        let groups = group_feed(&kinds);
        let last_user = items
            .iter()
            .rev()
            .find(|i| i.kind == FeedKind::User)
            .map(|i| i.text.clone());
        let mut retry: Option<String> = None;
        let t = self.time();
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .stick_to_bottom(true)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                let n = groups.len();
                for (gi, g) in groups.iter().enumerate() {
                    let is_last = gi + 1 == n;
                    let slice = &items[g.clone()];
                    if is_steps(slice[0].kind) {
                        let live = is_last && running;
                        let foldable = !is_last && slice.len() >= FOLD_STEPS;
                        steps(ui, pal, slice, live, foldable, t);
                    } else {
                        let it = &slice[0];
                        let can_retry =
                            is_last && !running && it.kind == FeedKind::Error && last_user.is_some();
                        if feed_item(ui, pal, it, can_retry) {
                            retry = last_user.clone();
                        }
                    }
                }
            });
        if let Some(text) = retry {
            self.feed.warm(Duration::from_secs(15));
            self.send(AgentCmd::Message(text));
        }
    }

    fn settings(&mut self, ui: &mut Ui, pal: &Palette) {
        let mut cfg: Config = self.shared.config.read().clone();
        let before = format!("{cfg:?}");
        let label_w = 120.0;
        let row = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui)| {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(vec2(label_w, 24.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_min_size(vec2(label_w, 24.0));
                    ui.label(RichText::new(label).size(13.0).color(pal.muted));
                });
                add(ui);
            });
        };

        section(ui, pal, "Behavior");
        row(ui, "Mouse speed", &mut |ui| {
            let opts: Vec<(MouseSpeed, &str, &str)> = MouseSpeed::ALL.iter().map(|s| (*s, s.label(), "")).collect();
            segmented(ui, pal, &mut cfg.behavior.mouse_speed, &opts);
        });
        row(ui, "Speed", &mut |ui| {
            segmented(
                ui,
                pal,
                &mut cfg.behavior.speed,
                &[
                    (SpeedTier::Default, "Default", "Full-detail frames and the main model"),
                    (
                        SpeedTier::Fastest,
                        "Fastest",
                        "Smaller frames, one frame per turn, quicker settling, and the [fastest_model] if set",
                    ),
                ],
            );
        });
        row(ui, "Review pause", &mut |ui| {
            ui.add(egui::Slider::new(&mut cfg.behavior.review_seconds, 0.0..=10.0).suffix(" s"))
                .on_hover_text("How long to wait before a sensitive action (sending, deleting, paying). 0 turns it off.");
        });

        section(ui, pal, "Voice");
        row(ui, "", &mut |ui| {
            ui.checkbox(&mut cfg.voice.early_start, "Start while I'm still talking");
            ui.checkbox(&mut cfg.voice.speak_replies, "Read replies aloud");
        });

        section(ui, pal, "Overlay");
        row(ui, "Colors", &mut |ui| {
            for (name, field) in [
                ("Background", &mut cfg.overlay.background),
                ("Text", &mut cfg.overlay.text),
                ("Accent", &mut cfg.overlay.accent),
            ] {
                let c = parse_hex_color(field).unwrap_or([0, 0, 0, 255]);
                let mut col = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
                if egui::color_picker::color_edit_button_srgba(ui, &mut col, egui::color_picker::Alpha::OnlyBlend)
                    .changed()
                {
                    *field = to_hex_color(col.to_srgba_unmultiplied());
                }
                ui.label(RichText::new(name).size(12.5).color(pal.muted));
                ui.add_space(4.0);
            }
        });

        section(ui, pal, "Model & usage");
        let m = cfg.active_model().clone();
        let eyes = cfg.eyes.as_ref().filter(|_| !m.vision).map(|e| e.name.clone());
        row(ui, "Model", &mut |ui| {
            let mut s = format!("{} · {}", m.name, host_of(&m.base_url));
            if let Some(e) = &eyes {
                s.push_str(&format!(" · eyes: {e}"));
            }
            ui.add(egui::Label::new(RichText::new(s).size(12.5).color(pal.text)).truncate());
        });
        let hours = self.usage.hours_this_week();
        let limit = cfg.usage.weekly_limit_hours;
        row(ui, "This week", &mut |ui| {
            if limit > 0.0 {
                let frac = (hours / limit).clamp(0.0, 1.0);
                let (bar, _) = ui.allocate_exact_size(vec2(120.0, 6.0), Sense::hover());
                ui.painter().rect_filled(bar, 3.0, pal.raised);
                let mut done = bar;
                done.set_width(bar.width() * frac);
                ui.painter().rect_filled(done, 3.0, if frac > 0.9 { pal.warn } else { pal.accent });
                ui.label(RichText::new(format!("{hours:.1} of {limit:.0} h")).size(12.5));
            } else {
                ui.label(RichText::new(format!("{hours:.1} h active")).size(12.5));
            }
        });
        let hotkey = pretty_hotkey(&cfg.behavior.hotkey);
        row(ui, "Shortcuts", &mut |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (k, what) in [(hotkey.as_str(), "open / stop"), ("Esc Esc", "stop"), ("↑", "last message")] {
                    keycap(ui, pal, k);
                    ui.label(RichText::new(what).size(12.0).color(pal.muted));
                    ui.add_space(6.0);
                }
            });
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(label_w + 8.0);
            if pill(ui, pal, "Edit config file", false).clicked() {
                open_path(&Config::path());
            }
            if pill(ui, pal, "Transcripts", false).clicked() {
                open_path(&Config::data_dir().join("transcripts"));
            }
        });

        if format!("{cfg:?}") != before {
            if let Err(e) = cfg.save() {
                log::warn!("saving config: {e:#}");
            }
            *self.shared.config.write() = cfg;
        }
    }
}

// ----------------------------------------------------------------------
// Small widgets
// ----------------------------------------------------------------------

fn round_button(
    ui: &mut Ui,
    size: f32,
    fill: Color32,
    hover_fill: Color32,
    paint: impl FnOnce(&Painter, Pos2),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let p = ui.painter();
    let f = if resp.hovered() && hover_fill != fill {
        if fill == Color32::TRANSPARENT {
            hover_fill
        } else {
            fill.gamma_multiply(0.85)
        }
    } else {
        fill
    };
    if f != Color32::TRANSPARENT {
        p.circle_filled(rect.center(), size / 2.0, f);
    }
    paint(p, rect.center());
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn pill(ui: &mut Ui, pal: &Palette, text: &str, primary: bool) -> Response {
    let (fill, color) = if primary {
        (pal.primary, pal.on_primary)
    } else {
        (pal.raised, pal.text)
    };
    let b = egui::Button::new(RichText::new(text).size(13.0).color(color))
        .fill(fill)
        .corner_radius(CornerRadius::same(16))
        .stroke(if primary { Stroke::NONE } else { Stroke::new(1.0, pal.surface_stroke) });
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn chip(ui: &mut Ui, pal: &Palette, text: &str) {
    Frame::NONE
        .fill(pal.accent_soft)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(pal.accent_text));
        });
}

/// A dismissible warning (missing permission etc.). Returns true when closed.
fn notice(ui: &mut Ui, pal: &Palette, text: &str) -> bool {
    let mut closed = false;
    Frame::NONE
        .fill(pal.warn_soft)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                closed = round_button(ui, 20.0, Color32::TRANSPARENT, pal.hover, |p, c| {
                    icons::close(p, c, 16.0, pal.muted)
                })
                .on_hover_text("Dismiss")
                .clicked();
                ui.with_layout(Layout::left_to_right(Align::TOP), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(pal.text)).wrap());
                });
            });
        });
    closed
}

/// A segmented control: one rounded track, the chosen option raised.
/// Returns true when the value changed.
fn segmented<T: PartialEq + Copy>(ui: &mut Ui, pal: &Palette, value: &mut T, options: &[(T, &str, &str)]) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(pal.raised)
        .stroke(Stroke::new(1.0, pal.surface_stroke))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (v, label, tip) in options {
                let selected = *value == *v;
                let galley = ui.painter().layout_no_wrap(label.to_string(), body(12.5), pal.text);
                let size = vec2(galley.size().x + 20.0, 24.0);
                let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
                let p = ui.painter();
                if selected {
                    p.rect_filled(rect.translate(vec2(0.0, 1.0)), 8.0, Color32::from_black_alpha(14));
                    p.rect_filled(rect, 8.0, pal.surface);
                } else if resp.hovered() {
                    p.rect_filled(rect, 8.0, pal.hover);
                }
                p.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    *label,
                    body(12.5),
                    if selected { pal.text } else { pal.muted },
                );
                if !tip.is_empty() {
                    resp = resp.on_hover_text(*tip);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !selected {
                    *value = *v;
                    changed = true;
                }
            }
        });
    changed
}

fn keycap(ui: &mut Ui, pal: &Palette, key: &str) {
    Frame::NONE
        .fill(pal.raised)
        .stroke(Stroke::new(1.0, pal.surface_stroke))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(5, 0))
        .show(ui, |ui| {
            ui.label(RichText::new(key).size(11.5).color(pal.text));
        });
}

fn section(ui: &mut Ui, pal: &Palette, title: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title.to_uppercase()).size(10.5).strong().color(pal.faint));
}

fn is_steps(k: FeedKind) -> bool {
    matches!(k, FeedKind::Thought | FeedKind::Action)
}

/// Split the feed into blocks: each run of thoughts/actions becomes one
/// "steps" block; every other item stands alone.
fn group_feed(kinds: &[FeedKind]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, k) in kinds.iter().enumerate() {
        match out.last_mut() {
            Some(r) if is_steps(*k) && is_steps(kinds[r.start]) => r.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// A run of the agent's thoughts and actions as a compact timeline: a thin
/// rail with a dot per thought and a pointer per action. Older long runs
/// fold into a one-line summary; the live step pulses.
fn steps(ui: &mut Ui, pal: &Palette, items: &[crate::shared::FeedItem], live: bool, foldable: bool, t: f32) {
    let id = ui.scope_id().with(("steps", items[0].text.as_str(), items.len()));
    let mut open = !foldable || ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if foldable {
        let actions = items.iter().filter(|i| i.kind == FeedKind::Action).count();
        let summary = format!(
            "{} step{} · {}",
            actions.max(1),
            if actions == 1 { "" } else { "s" },
            items.last().map(|i| i.text.trim()).unwrap_or_default()
        );
        let r = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (g, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                let c = g.center();
                let st = Stroke::new(1.6, pal.muted);
                let pts = if open {
                    vec![c + vec2(-3.5, -1.8), c + vec2(0.0, 1.8), c + vec2(3.5, -1.8)]
                } else {
                    vec![c + vec2(-1.8, -3.5), c + vec2(1.8, 0.0), c + vec2(-1.8, 3.5)]
                };
                ui.painter().add(Shape::line(pts, st));
                ui.add(
                    egui::Label::new(RichText::new(summary).size(12.5).color(pal.muted))
                        .truncate()
                        .selectable(false),
                );
            })
            .response
            .interact(Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if open { "Hide steps" } else { "Show steps" });
        if r.clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_temp(id, open));
        }
        if !open {
            return;
        }
    }

    // Reserve a slot before the rows so the rail is painted beneath the marks.
    let rail = ui.painter().add(Shape::Noop);
    let mut marks: Vec<Pos2> = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let current = live && i + 1 == items.len();
        ui.with_layout(Layout::left_to_right(Align::TOP), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (g, _) = ui.allocate_exact_size(vec2(14.0, 17.0), Sense::hover());
            let c = g.center();
            marks.push(c);
            let p = ui.painter();
            if current {
                let k = 0.5 + 0.5 * (t * 4.0).sin();
                p.circle_filled(c, 6.5 + 2.0 * k, pal.accent.gamma_multiply(0.16 + 0.12 * k));
            }
            let color = if it.kind == FeedKind::Action {
                p.circle_filled(c, 7.0, pal.surface);
                icons::pointer(p, c - vec2(4.5, 4.5), 10.0, pal.accent, None);
                pal.accent_text
            } else {
                p.circle_filled(c, 4.5, pal.surface);
                p.circle_filled(c, 3.0, if current { pal.accent } else { pal.faint });
                pal.muted
            };
            ui.add(egui::Label::new(RichText::new(it.text.trim()).size(13.0).color(color)).wrap());
        });
    }
    if marks.len() > 1 {
        let (a, b) = (marks[0], marks[marks.len() - 1]);
        ui.painter().set(rail, Shape::line_segment([a, b], Stroke::new(1.5, pal.surface_stroke.gamma_multiply(1.6))));
    }
}

/// One stand-alone feed entry. Returns true when its "Try again" button
/// was pressed (only offered on a trailing error).
fn feed_item(ui: &mut Ui, pal: &Palette, it: &crate::shared::FeedItem, can_retry: bool) -> bool {
    let mut retry = false;
    match it.kind {
        FeedKind::User => {
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                Frame::NONE
                    .fill(pal.user_bubble)
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::symmetric(13, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(BAR_W * 0.68);
                        ui.label(RichText::new(&it.text).size(14.0).color(pal.text));
                    });
            });
        }
        FeedKind::Assistant => {
            ui.label(RichText::new(it.text.trim()).size(14.0).color(pal.text));
        }
        FeedKind::System => {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(it.text.trim()).size(12.0).color(pal.faint));
            });
        }
        FeedKind::Error => {
            Frame::NONE
                .fill(pal.danger_soft)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    // Size to the text: a right-to-left layout here would
                    // take the whole available height.
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        let (g, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                        ui.painter().circle_filled(g.center(), 7.5, pal.danger);
                        ui.painter().text(g.center(), egui::Align2::CENTER_CENTER, "!", body(11.0), Color32::WHITE);
                        let text_w = ui.available_width() - if can_retry { 96.0 } else { 0.0 };
                        ui.allocate_ui(vec2(text_w.max(80.0), 0.0), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(it.text.trim()).size(12.5).color(pal.text)).wrap(),
                            );
                        });
                        if can_retry {
                            retry = pill(ui, pal, "Try again", false).clicked();
                        }
                    });
                });
        }
        FeedKind::Thought | FeedKind::Action => {
            // Normally drawn by `steps`.
            ui.label(RichText::new(it.text.trim()).size(13.0).color(pal.muted));
        }
    }
    retry
}

fn fmt_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn save_png(img: &egui::ColorImage, path: &std::path::Path) {
    let [w, h] = img.resolution();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for c in img.pixels() {
        rgba.extend_from_slice(&c.to_srgba_unmultiplied());
    }
    match image::RgbaImage::from_raw(w as u32, h as u32, rgba) {
        Some(im) => match im.save(path) {
            Ok(()) => log::info!("saved {}", path.display()),
            Err(e) => log::warn!("saving {}: {e}", path.display()),
        },
        None => log::warn!("bad screenshot size"),
    }
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

fn pretty_hotkey(s: &str) -> String {
    let mac = cfg!(target_os = "macos");
    s.split('+')
        .map(|p| match p.trim().to_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" if mac => "⌘".to_string(),
            "shift" if mac => "⇧".to_string(),
            "alt" | "option" | "opt" if mac => "⌥".to_string(),
            "ctrl" | "control" if mac => "⌃".to_string(),
            "space" => "Space".to_string(),
            other => {
                let mut c = other.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join(if mac { "" } else { "+" })
}

fn open_path(path: &std::path::Path) {
    if path.extension().is_none() {
        let _ = std::fs::create_dir_all(path);
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let r = std::process::Command::new("xdg-open").arg(path).spawn();
    if let Err(e) = r {
        log::warn!("could not open {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_labels() {
        if cfg!(target_os = "macos") {
            assert_eq!(pretty_hotkey("cmd+shift+space"), "⌘⇧Space");
        } else {
            assert_eq!(pretty_hotkey("ctrl+shift+space"), "Ctrl+Shift+Space");
        }
        assert_eq!(host_of("http://localhost:11434/v1"), "localhost:11434");
    }

    #[test]
    fn feed_groups_runs_of_steps() {
        use FeedKind::*;
        let kinds = [User, Thought, Action, Action, Assistant, User, Thought, Error, Action];
        let g = group_feed(&kinds);
        assert_eq!(g, vec![0..1, 1..4, 4..5, 5..6, 6..7, 7..8, 8..9]);
        assert!(group_feed(&[]).is_empty());
    }

    #[test]
    fn elapsed_labels() {
        assert_eq!(fmt_elapsed(Duration::from_secs(7)), "0:07");
        assert_eq!(fmt_elapsed(Duration::from_secs(125)), "2:05");
        assert_eq!(fmt_elapsed(Duration::from_secs(3725)), "1:02:05");
    }
}
