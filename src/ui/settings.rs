//! The Settings page of the chat window: everything in `config.toml`, edited
//! as a draft and applied with Save. API keys are never shown; a new key can
//! be pasted and is written to a private key file (`0600`) that the config
//! points to with `api_key_file`.

use super::theme::{body, Palette};
use super::{host_of, open_path, pill, section, segmented};
use crate::config::{
    parse_hex_color, to_hex_color, CoordinateSpace, Config, ModelConfig, MouseSpeed, Provider, SpeechEngine,
    SpeedTier, ToolProtocol,
};
use crate::shared::Shared;
use egui::{vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui};
use std::sync::Arc;

const COLUMN: f32 = 680.0;
const LABEL_W: f32 = 150.0;

#[derive(Default)]
enum Test {
    #[default]
    Idle,
    Running,
    Ok(usize),
    Failed(String),
}

pub struct SettingsPage {
    draft: Config,
    /// The config the draft started from (to tell edits from outside changes).
    baseline: String,
    status: Option<(String, bool)>,
    /// "Paste a new key" fields: main, fastest, eyes.
    new_key: [String; 3],
    tests: [Arc<parking_lot::Mutex<Test>>; 3],
}

fn snapshot(c: &Config) -> String {
    format!("{c:?}")
}

impl SettingsPage {
    pub fn new(shared: &Shared) -> Self {
        let draft = shared.config.read().clone();
        Self {
            baseline: snapshot(&draft),
            draft,
            status: None,
            new_key: Default::default(),
            tests: Default::default(),
        }
    }

    fn dirty(&self) -> bool {
        snapshot(&self.draft) != self.baseline
    }

    /// Draw the page. Returns true when the user closes it.
    pub fn ui(&mut self, ui: &mut Ui, pal: &Palette, shared: &Shared) -> bool {
        // Changes made elsewhere (model picker, bar settings) flow in while
        // there are no unsaved edits here.
        let live = shared.config.read().clone();
        let live_s = snapshot(&live);
        if live_s != self.baseline && !self.dirty() {
            self.draft = live;
            self.baseline = live_s;
        }

        let mut close = false;
        let avail = ui.available_rect_before_wrap();
        let footer_h = 64.0;
        let body_rect = egui::Rect::from_min_max(avail.min, egui::pos2(avail.max.x, avail.max.y - footer_h));
        let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
        egui::ScrollArea::vertical()
            .id_salt("osk-settings-scroll")
            .auto_shrink([false, false])
            .show(&mut bui, |ui| {
                column(ui, |ui| {
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Settings").size(24.0).color(pal.text).variation("wght", 600.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if pill(ui, pal, "Done", false).on_hover_text("Close settings  ⌘,").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    self.model_section(ui, pal);
                    self.voice_section(ui, pal);
                    self.behavior_section(ui, pal);
                    self.overlay_section(ui, pal);
                    self.usage_section(ui, pal, shared);
                    ui.add_space(24.0);
                });
            });

        // Footer with Save / Revert, always visible.
        let frect = egui::Rect::from_min_max(egui::pos2(avail.min.x, avail.max.y - footer_h), avail.max);
        ui.painter().hline(frect.x_range(), frect.top(), Stroke::new(1.0, pal.surface_stroke.gamma_multiply(0.6)));
        let mut fui = ui.new_child(egui::UiBuilder::new().max_rect(frect.shrink2(vec2(0.0, 14.0))));
        column(&mut fui, |ui| {
            ui.horizontal(|ui| {
                let dirty = self.dirty();
                let save = ui.add_enabled(
                    dirty,
                    egui::Button::new(RichText::new("Save").size(13.5).color(if dirty { pal.on_primary } else { pal.muted }))
                        .fill(if dirty { pal.primary } else { pal.raised })
                        .corner_radius(CornerRadius::same(16))
                        .min_size(vec2(72.0, 30.0)),
                );
                if save.clicked() {
                    self.save(shared);
                }
                if ui
                    .add_enabled(
                        dirty,
                        egui::Button::new(RichText::new("Revert").size(13.5).color(pal.text))
                            .fill(pal.raised)
                            .stroke(Stroke::new(1.0, pal.surface_stroke))
                            .corner_radius(CornerRadius::same(16))
                            .min_size(vec2(72.0, 30.0)),
                    )
                    .clicked()
                {
                    self.draft = shared.config.read().clone();
                    self.baseline = snapshot(&self.draft);
                    self.status = Some(("Changes discarded.".into(), true));
                }
                match &self.status {
                    Some((msg, ok)) => {
                        ui.label(RichText::new(msg).size(12.5).color(if *ok { pal.muted } else { pal.danger }));
                    }
                    None if dirty => {
                        ui.label(RichText::new("Unsaved changes").size(12.5).color(pal.warn));
                    }
                    None => {}
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if pill(ui, pal, "Transcripts", false).clicked() {
                        open_path(&Config::data_dir().join("transcripts"));
                    }
                    if pill(ui, pal, "Open config file", false)
                        .on_hover_text(Config::path().display().to_string())
                        .clicked()
                    {
                        open_path(&Config::path());
                    }
                });
            });
        });
        if self.dirty() && self.status.as_ref().is_some_and(|(m, _)| m == "Saved.") {
            self.status = None;
        }
        close
    }

    fn save(&mut self, shared: &Shared) {
        if let Err(e) = validate(&self.draft) {
            self.status = Some((e, false));
            return;
        }
        match self.draft.save() {
            Ok(()) => {
                *shared.config.write() = self.draft.clone();
                self.baseline = snapshot(&self.draft);
                self.status = Some(("Saved.".into(), true));
                shared.repaint();
            }
            Err(e) => self.status = Some((format!("Couldn't save: {e:#}"), false)),
        }
    }

    // ------------------------------------------------------------------
    // Sections
    // ------------------------------------------------------------------

    fn model_section(&mut self, ui: &mut Ui, pal: &Palette) {
        section(ui, pal, "Model");
        card(ui, pal, |ui| {
            let (keys, tests) = (&mut self.new_key, &self.tests);
            let status = &mut self.status;
            model_fields(ui, pal, &mut self.draft.model, "main", &mut keys[0], &tests[0], status);
        });

        section(ui, pal, "Fastest model");
        card(ui, pal, |ui| {
            let mut on = self.draft.fastest_model.is_some();
            if ui
                .checkbox(&mut on, "Use a separate, faster model when Speed is set to Fastest")
                .changed()
            {
                self.draft.fastest_model = on.then(|| self.draft.model.clone());
            }
            if let Some(m) = self.draft.fastest_model.as_mut() {
                ui.add_space(4.0);
                model_fields(ui, pal, m, "fastest", &mut self.new_key[1], &self.tests[1], &mut self.status);
            }
        });

        section(ui, pal, "Eyes");
        card(ui, pal, |ui| {
            let mut on = self.draft.eyes.is_some();
            if ui
                .checkbox(&mut on, "Use a vision model to describe the screen (for text-only models like Hermes)")
                .changed()
            {
                self.draft.eyes = on.then(|| ModelConfig { vision: true, ..self.draft.model.clone() });
            }
            if self.draft.eyes.is_none() && !self.draft.model.vision {
                ui.label(
                    RichText::new("The main model can't see images, so it needs an eyes model to use the computer.")
                        .size(12.5)
                        .color(pal.warn),
                );
            }
            if let Some(m) = self.draft.eyes.as_mut() {
                ui.add_space(4.0);
                model_fields(ui, pal, m, "eyes", &mut self.new_key[2], &self.tests[2], &mut self.status);
            }
        });
    }

    fn voice_section(&mut self, ui: &mut Ui, pal: &Palette) {
        section(ui, pal, "Voice");
        let v = &mut self.draft.voice;
        card(ui, pal, |ui| {
            row(ui, pal, "Voice input", |ui| {
                ui.checkbox(&mut v.enabled, "Enabled");
            });
            row(ui, pal, "Speech to text", |ui| {
                segmented(
                    ui,
                    pal,
                    &mut v.engine,
                    &[
                        (SpeechEngine::System, "On this Mac", "The system recognizer, on the device. No key."),
                        (SpeechEngine::Api, "Server", "An OpenAI-compatible /audio/transcriptions server"),
                    ],
                );
            });
            row(ui, pal, "Language", |ui| {
                opt_text(ui, &mut v.language, "System language (e.g. en-US)", 220.0);
            });
            if v.engine == SpeechEngine::Api {
                row(ui, pal, "Server URL", |ui| {
                    text(ui, &mut v.base_url, "https://api.openai.com/v1", f32::INFINITY);
                });
                row(ui, pal, "Model", |ui| {
                    text(ui, &mut v.model, "whisper-1", 260.0);
                });
                row(ui, pal, "Key variable", |ui| {
                    text(ui, &mut v.api_key_env, "OPENAI_API_KEY", 260.0);
                });
                row(ui, pal, "Key file", |ui| {
                    opt_text(ui, &mut v.api_key_file, "~/.config/open-skydive/voice.key", f32::INFINITY);
                });
                row(ui, pal, "Key", |ui| {
                    ui.label(RichText::new(key_source(v.api_key.as_deref(), &v.api_key_env, v.api_key_file.as_deref())).size(12.5).color(pal.muted));
                });
            }
            row(ui, pal, "", |ui| {
                ui.checkbox(&mut v.early_start, "Start while I'm still talking");
            });
            row(ui, pal, "Pause ends phrase", |ui| {
                ui.add(egui::Slider::new(&mut v.pause_seconds, 0.2..=2.0).suffix(" s"));
            });
            row(ui, pal, "Silence level", |ui| {
                ui.add(egui::Slider::new(&mut v.silence_threshold, 0.001..=0.08).logarithmic(true))
                    .on_hover_text("Microphone level below which audio counts as silence. Raise it in a noisy room.");
            });
            row(ui, pal, "", |ui| {
                ui.checkbox(&mut v.speak_replies, "Read replies aloud");
            });
            if v.speak_replies {
                row(ui, pal, "Reply voice", |ui| {
                    opt_text(ui, &mut v.tts_voice, "System voice (e.g. Samantha)", 260.0);
                });
            }
        });
    }

    fn behavior_section(&mut self, ui: &mut Ui, pal: &Palette) {
        section(ui, pal, "Behavior");
        let b = &mut self.draft.behavior;
        card(ui, pal, |ui| {
            row(ui, pal, "Speed", |ui| {
                segmented(
                    ui,
                    pal,
                    &mut b.speed,
                    &[
                        (SpeedTier::Default, "Default", "Full-detail frames and the main model"),
                        (SpeedTier::Fastest, "Fastest", "Smaller frames, one frame per turn, and the fastest model if set"),
                    ],
                );
            });
            row(ui, pal, "Mouse speed", |ui| {
                let opts: Vec<(MouseSpeed, &str, &str)> = MouseSpeed::ALL.iter().map(|s| (*s, s.label(), "")).collect();
                segmented(ui, pal, &mut b.mouse_speed, &opts);
            });
            row(ui, pal, "Review pause", |ui| {
                ui.add(egui::Slider::new(&mut b.review_seconds, 0.0..=10.0).suffix(" s"))
                    .on_hover_text("Countdown before sending, deleting or paying. 0 turns it off.");
            });
            row(ui, pal, "Max steps per task", |ui| {
                ui.add(egui::DragValue::new(&mut b.max_turns).range(1..=2000));
            });
            row(ui, pal, "Shortcut", |ui| {
                text(ui, &mut b.hotkey, "cmd+shift+space", 200.0);
                ui.label(RichText::new("opens the bar or stops · applies after restart").size(12.0).color(pal.faint));
            });
            row(ui, pal, "", |ui| {
                ui.checkbox(&mut b.open_chat_on_launch, "Open the chat window when the app starts");
            });
        });
    }

    fn overlay_section(&mut self, ui: &mut Ui, pal: &Palette) {
        section(ui, pal, "Overlay");
        let o = &mut self.draft.overlay;
        card(ui, pal, |ui| {
            row(ui, pal, "Colors", |ui| {
                for (name, field) in [("Background", &mut o.background), ("Text", &mut o.text), ("Accent", &mut o.accent)] {
                    let c = parse_hex_color(field).unwrap_or([0, 0, 0, 255]);
                    let mut col = Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
                    if egui::color_picker::color_edit_button_srgba(ui, &mut col, egui::color_picker::Alpha::OnlyBlend).changed() {
                        *field = to_hex_color(col.to_srgba_unmultiplied());
                    }
                    ui.label(RichText::new(name).size(12.5).color(pal.muted));
                    ui.add_space(6.0);
                }
            });
            row(ui, pal, "Label size", |ui| {
                ui.add(egui::Slider::new(&mut o.font_size, 10.0..=32.0).suffix(" pt"));
            });
            row(ui, pal, "Marks stay for", |ui| {
                ui.add(egui::Slider::new(&mut o.annotation_seconds, 1.0..=60.0).suffix(" s"));
            });
        });
    }

    fn usage_section(&mut self, ui: &mut Ui, pal: &Palette, shared: &Shared) {
        section(ui, pal, "Usage & privacy");
        let hours = shared.ui.lock().usage_hours_this_week;
        let d = &mut self.draft;
        card(ui, pal, |ui| {
            row(ui, pal, "Weekly limit", |ui| {
                ui.add(egui::DragValue::new(&mut d.usage.weekly_limit_hours).range(0.0..=168.0).speed(0.25).suffix(" h"));
                ui.label(
                    RichText::new(if d.usage.weekly_limit_hours > 0.0 {
                        format!("{hours:.1} h used this week")
                    } else {
                        format!("no limit · {hours:.1} h used this week")
                    })
                    .size(12.5)
                    .color(pal.muted),
                );
            });
            row(ui, pal, "Transcripts", |ui| {
                ui.checkbox(&mut d.privacy.save_transcripts, "Keep text transcripts (needed for chat history)");
            });
            row(ui, pal, "", |ui| {
                ui.label(
                    RichText::new("Screenshots, video and audio are never saved.")
                        .size(12.0)
                        .color(pal.faint),
                );
            });
            row(ui, pal, "Config file", |ui| {
                ui.add(egui::Label::new(RichText::new(Config::path().display().to_string()).size(12.0).color(pal.faint)).truncate());
            });
        });
    }
}

// ----------------------------------------------------------------------
// Model fields (main, fastest and eyes share them)
// ----------------------------------------------------------------------

fn model_fields(
    ui: &mut Ui,
    pal: &Palette,
    m: &mut ModelConfig,
    salt: &str,
    new_key: &mut String,
    test: &Arc<parking_lot::Mutex<Test>>,
    status: &mut Option<(String, bool)>,
) {
    ui.push_id(salt, |ui| {
        row(ui, pal, "API", |ui| {
            segmented(
                ui,
                pal,
                &mut m.provider,
                &[
                    (Provider::Openai, "OpenAI-compatible", "OpenAI, Ollama, vLLM, LM Studio, OpenRouter, Nebius, Groq, …"),
                    (Provider::Anthropic, "Anthropic", "Anthropic Messages API"),
                ],
            );
        });
        row(ui, pal, "Server URL", |ui| {
            text(ui, &mut m.base_url, "https://api.example.com/v1", f32::INFINITY);
        });
        row(ui, pal, "Model", |ui| {
            text(ui, &mut m.name, "model id", f32::INFINITY);
        });
        row(ui, pal, "", |ui| {
            ui.checkbox(&mut m.vision, "Can see images");
        });
        row(ui, pal, "Tool calls", |ui| {
            segmented(
                ui,
                pal,
                &mut m.tool_protocol,
                &[
                    (ToolProtocol::Native, "Native", "The server's function calling"),
                    (ToolProtocol::Hermes, "Hermes tags", "<tool_call> tags in text; works with any model"),
                ],
            );
        });
        row(ui, pal, "Coordinates", |ui| {
            segmented(
                ui,
                pal,
                &mut m.coordinate_space,
                &[
                    (CoordinateSpace::Image, "Pixels", "Pixels of the image the model was sent (GPT, Claude, Kimi)"),
                    (CoordinateSpace::Normalized1000, "0–1000 grid", "Qwen-VL, UI-TARS"),
                ],
            );
        });
        row(ui, pal, "Limits", |ui| {
            ui.label(RichText::new("max tokens").size(12.5).color(pal.muted));
            ui.add(egui::DragValue::new(&mut m.max_tokens).range(64..=65_536).speed(16));
            ui.add_space(8.0);
            ui.label(RichText::new("temperature").size(12.5).color(pal.muted));
            ui.add(egui::DragValue::new(&mut m.temperature).range(0.0..=2.0).speed(0.01).max_decimals(2));
            ui.add_space(8.0);
            ui.label(RichText::new("timeout").size(12.5).color(pal.muted));
            ui.add(egui::DragValue::new(&mut m.timeout_secs).range(5..=900).suffix(" s"));
        });

        // Keys: where the key comes from, never the key itself.
        row(ui, pal, "API key", |ui| {
            let src = key_source(m.api_key.as_deref(), &m.api_key_env, m.api_key_file.as_deref());
            ui.label(RichText::new(src).size(12.5).color(pal.muted));
        });
        row(ui, pal, "Key variable", |ui| {
            text(ui, &mut m.api_key_env, "OPENAI_API_KEY", 260.0);
        });
        row(ui, pal, "Key file", |ui| {
            opt_text(ui, &mut m.api_key_file, "~/.config/open-skydive/provider.key", f32::INFINITY);
        });
        row(ui, pal, "New key", |ui| {
            ui.add(
                egui::TextEdit::singleline(new_key)
                    .password(true)
                    .hint_text("Paste a new key")
                    .desired_width(260.0),
            );
            if ui.add_enabled(!new_key.trim().is_empty(), egui::Button::new("Save key")).clicked() {
                match write_key_file(&m.base_url, new_key.trim()) {
                    Ok(display) => {
                        m.api_key_file = Some(display.clone());
                        m.api_key = None;
                        *status = Some((format!("Key written to {display}. Press Save to use it."), true));
                    }
                    Err(e) => *status = Some((format!("Couldn't write the key: {e:#}"), false)),
                }
                new_key.clear();
            }
        });
        row(ui, pal, "", |ui| {
            let running = matches!(*test.lock(), Test::Running);
            if ui.add_enabled(!running, egui::Button::new("Test connection")).clicked() {
                *test.lock() = Test::Running;
                let cfg = m.clone();
                let slot = test.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let r = crate::llm::list_models(&cfg);
                    *slot.lock() = match r {
                        Ok(list) => Test::Ok(list.len()),
                        Err(e) => Test::Failed(format!("{e:#}")),
                    };
                    ctx.request_repaint();
                });
            }
            match &*test.lock() {
                Test::Idle => {}
                Test::Running => {
                    ui.spinner();
                }
                Test::Ok(n) => {
                    ui.label(RichText::new(format!("Connected · {n} models")).size(12.5).color(pal.accent_text));
                }
                Test::Failed(e) => {
                    ui.add(egui::Label::new(RichText::new(e).size(12.0).color(pal.danger)).wrap());
                }
            }
        });
    });
}

/// Where a key would come from, in words. Never includes the key.
fn key_source(inline: Option<&str>, env: &str, file: Option<&str>) -> String {
    if inline.is_some_and(|k| !k.is_empty()) {
        return "Stored in the config file".into();
    }
    if !env.is_empty() && std::env::var(env).is_ok_and(|k| !k.trim().is_empty()) {
        return format!("From the {env} environment variable");
    }
    if let Some(f) = file.filter(|f| !f.trim().is_empty()) {
        let path = crate::config::expand_home(f);
        return match std::fs::read_to_string(&path) {
            Ok(k) if !k.trim().is_empty() => format!("From {f}"),
            Ok(_) => format!("{f} is empty"),
            Err(_) => format!("{f} not found"),
        };
    }
    "No key (fine for local servers)".into()
}

/// Write a key to `~/.config/open-skydive/<host>.key`, readable only by the
/// user. Returns the path as written in the config (with `~`).
fn write_key_file(base_url: &str, key: &str) -> anyhow::Result<String> {
    let host: String = host_of(base_url)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' })
        .collect();
    let host = if host.trim_matches(['-', '.']).is_empty() { "provider".to_string() } else { host };
    let name = format!("{host}.key");
    let dir = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home folder"))?.join(".config/open-skydive");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&name);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    std::io::Write::write_all(&mut f, key.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(format!("~/.config/open-skydive/{name}"))
}

fn validate(c: &Config) -> Result<(), String> {
    let mut models = vec![("Model", &c.model)];
    if let Some(m) = &c.fastest_model {
        models.push(("Fastest model", m));
    }
    if let Some(m) = &c.eyes {
        models.push(("Eyes", m));
    }
    for (what, m) in models {
        if !(m.base_url.starts_with("http://") || m.base_url.starts_with("https://")) {
            return Err(format!("{what}: the server URL must start with http:// or https://"));
        }
        if m.name.trim().is_empty() {
            return Err(format!("{what}: enter a model name"));
        }
    }
    if c.voice.enabled && c.voice.engine == SpeechEngine::Api && !c.voice.base_url.starts_with("http") {
        return Err("Voice: the server URL must start with http:// or https://".into());
    }
    for (name, v) in [("background", &c.overlay.background), ("text", &c.overlay.text), ("accent", &c.overlay.accent)] {
        if parse_hex_color(v).is_none() {
            return Err(format!("Overlay {name} color must look like #RRGGBB or #RRGGBBAA"));
        }
    }
    if crate::watch::Hotkey::parse(&c.behavior.hotkey).is_none() {
        return Err("Shortcut: use a form like cmd+shift+space".into());
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Layout helpers
// ----------------------------------------------------------------------

fn column(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let avail = ui.available_width();
    let w = avail.min(COLUMN);
    let pad = ((avail - w) / 2.0).max(20.0);
    ui.horizontal_top(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width(w.min(avail - 2.0 * pad));
            add(ui);
        });
    });
}

fn card(ui: &mut Ui, pal: &Palette, add: impl FnOnce(&mut Ui)) {
    Frame::NONE
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.surface_stroke))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
    ui.add_space(6.0);
}

fn row(ui: &mut Ui, pal: &Palette, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(LABEL_W, 26.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_size(vec2(LABEL_W, 26.0));
            ui.label(RichText::new(label).size(13.0).color(pal.muted));
        });
        add(ui);
    });
}

fn text(ui: &mut Ui, value: &mut String, hint: &str, width: f32) {
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint.to_string())
            .font(body(13.5))
            .desired_width(width)
            .margin(Margin::symmetric(8, 5)),
    );
}

fn opt_text(ui: &mut Ui, value: &mut Option<String>, hint: &str, width: f32) {
    let mut s = value.clone().unwrap_or_default();
    text(ui, &mut s, hint, width);
    *value = (!s.trim().is_empty()).then_some(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_source_never_leaks_key() {
        let s = key_source(Some("sk-secret"), "X", None);
        assert!(!s.contains("sk-secret"));
        assert_eq!(key_source(None, "OPEN_SKYDIVE_TEST_UNSET_VAR", None), "No key (fine for local servers)");
    }

    #[test]
    fn validation() {
        let mut c = Config::default();
        assert!(validate(&c).is_ok());
        c.model.base_url = "localhost:1234".into();
        assert!(validate(&c).is_err());
        c.model.base_url = "http://localhost:1234/v1".into();
        c.overlay.accent = "blue".into();
        assert!(validate(&c).is_err());
    }
}
