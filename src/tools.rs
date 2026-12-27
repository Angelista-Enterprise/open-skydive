//! The actions the model can take, their JSON schemas, and parsing of tool
//! calls into typed [`Action`]s.

use crate::llm::{ToolCall, ToolSpec};
use crate::reflex::{ReflexAction, ReflexSpec};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum AnnotateKind {
    Circle,
    Box,
    Arrow,
    Draw,
    Spotlight,
    Text,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `at` is where the model aimed; without it the click goes by `target`'s name.
    /// `hold`: a key kept pressed during it (`cmd`, `shift`, ...).
    Click { at: Option<(f64, f64)>, button: String, clicks: u32, target: Option<String>, hold: Option<String> },
    /// Hover. Like a click, `target` names what to hover; the point is
    /// moved onto it when off, and it alone is enough.
    Move { at: Option<(f64, f64)>, target: Option<String> },
    Drag { x1: f64, y1: f64, x2: f64, y2: f64 },
    Scroll { x: f64, y: f64, dx: i32, dy: i32 },
    Type { text: String },
    Key { combo: String },
    Wait { seconds: f64 },
    OpenApp { name: String },
    /// `app`: the browser to open it in; None picks one (see the agent).
    OpenUrl { url: String, app: Option<String> },
    QuitApp { name: String },
    /// A new email with these fields filled in; `client` "mail" for Apple
    /// Mail, otherwise Gmail in the browser. Never sends.
    ComposeEmail { to: String, subject: String, body: String, client: Option<String> },
    /// Build a model from a Blender Python script and open it (see `blender`).
    BlenderScript { code: String, title: Option<String> },
    Annotate {
        kind: AnnotateKind,
        /// Model-space coordinates: x,y (,x2,y2) or a point list for Draw.
        points: Vec<(f64, f64)>,
        radius: Option<f64>,
        label: Option<String>,
        seconds: Option<f64>,
    },
    ClearOverlay,
    SetOverlayStyle { background: Option<String>, text: Option<String>, accent: Option<String> },
    Say { text: String },
    Done { summary: String, finished: bool },
    AskUser { question: String },
    /// Save what the user asked to be remembered, for every later session.
    Remember { note: String },
    /// Hand a fast perception→action loop to local code (see `reflex`).
    Reflex(ReflexSpec),
}

/// An action plus the model's own judgement of whether it needs review.
#[derive(Debug, Clone)]
pub struct Planned {
    pub action: Action,
    pub sensitive: bool,
    pub reason: Option<String>,
}

impl Action {
    /// Short present-tense description for the bar and overlay.
    pub fn describe(&self) -> String {
        match self {
            Action::Click { button, clicks, target, .. } => {
                let verb = match (button.as_str(), clicks) {
                    ("right", _) => "Right-clicking",
                    (_, 2) => "Double-clicking",
                    (_, 3) => "Triple-clicking",
                    _ => "Clicking",
                };
                match target {
                    Some(t) => format!("{verb} \u{201c}{}\u{201d}", ellipsize(t, 40)),
                    None => verb.into(),
                }
            }
            Action::Move { .. } => "Moving".into(),
            Action::Drag { .. } => "Dragging".into(),
            Action::Scroll { dy, .. } => if *dy > 0 { "Scrolling up".into() } else { "Scrolling down".into() },
            Action::Type { text } => format!("Typing \u{201c}{}\u{201d}", ellipsize(text, 40)),
            Action::Key { combo } => format!("Pressing {combo}"),
            Action::Wait { seconds } => format!("Waiting {seconds:.1}s"),
            Action::OpenApp { name } => format!("Opening {name}"),
            Action::OpenUrl { url, .. } => format!("Opening {}", ellipsize(url, 48)),
            Action::QuitApp { name } => format!("Quitting {name}"),
            Action::ComposeEmail { to, .. } => format!("Writing an email to {to}"),
            Action::BlenderScript { title, .. } => match title {
                Some(t) => format!("Building \u{201c}{}\u{201d} in Blender", ellipsize(t, 40)),
                None => "Building in Blender".into(),
            },
            Action::Annotate { kind, .. } => match kind {
                AnnotateKind::Circle => "Circling".into(),
                AnnotateKind::Box => "Highlighting".into(),
                AnnotateKind::Arrow => "Pointing".into(),
                AnnotateKind::Draw => "Drawing".into(),
                AnnotateKind::Spotlight => "Spotlighting".into(),
                AnnotateKind::Text => "Annotating".into(),
            },
            Action::ClearOverlay => "Clearing annotations".into(),
            Action::SetOverlayStyle { .. } => "Restyling overlay".into(),
            Action::Say { .. } => "Replying".into(),
            Action::Done { .. } => "Done".into(),
            Action::AskUser { .. } => "Asking you".into(),
            Action::Remember { .. } => "Remembering".into(),
            Action::Reflex(spec) => spec.describe(),
        }
    }

    /// Whether this action touches the mouse/keyboard (and so must yield to
    /// the user and wait for the screen to react).
    pub fn is_input(&self) -> bool {
        matches!(
            self,
            Action::Click { .. }
                | Action::Move { .. }
                | Action::Drag { .. }
                | Action::Scroll { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::OpenApp { .. }
                | Action::OpenUrl { .. }
                | Action::QuitApp { .. }
                | Action::ComposeEmail { .. }
                | Action::BlenderScript { .. }
        ) || matches!(self, Action::Reflex(s) if s.action != ReflexAction::Move)
    }
}

pub fn ellipsize(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ⏎ ");
    if s.chars().count() <= max {
        s
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

pub(crate) fn sensitive_prop() -> Value {
    json!({"type": "boolean", "description": "true if it sends, posts, submits, pays, buys, shares or deletes"})
}

pub(crate) fn reason_prop() -> Value {
    json!({"type": "string", "description": "if sensitive"})
}

fn xy() -> Value {
    json!({"type": "number"})
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "click",
            description: "Click at (x, y), the middle of the element in the newest frame; name it in `target`. Chess: target is the square (\"e2\"), read from the board's labels; a move is two clicks.",
            parameters: json!({"type": "object", "properties": {
                "x": xy(), "y": xy(),
                "target": {"type": "string", "description": "On-screen label, e.g. 'Compose'"},
                "button": {"type": "string", "enum": ["left", "right", "middle"]},
                "clicks": {"type": "integer", "description": "2 double, 3 triple"},
                "sensitive": sensitive_prop(),
                "reason": reason_prop()
            }, "required": ["x", "y", "target", "sensitive"]}),
        },
        ToolSpec {
            name: "move_mouse",
            description: "Hover without clicking. Name it in `target`; (x, y) is optional when it has a name.",
            parameters: json!({"type": "object", "properties": {"x": xy(), "y": xy(),
                "target": {"type": "string"}}}),
        },
        ToolSpec {
            name: "drag",
            description: "Press at (x1, y1), drag to (x2, y2), release.",
            parameters: json!({"type": "object", "properties": {
                "x1": xy(), "y1": xy(), "x2": xy(), "y2": xy()}, "required": ["x1", "y1", "x2", "y2"]}),
        },
        ToolSpec {
            name: "scroll",
            description: "Scroll at (x, y) in notches (3-10 typical): dy > 0 up, dy < 0 down. In a voice call, keep: true keeps scrolling (dy notches per 0.1 s) until the user speaks or you act.",
            parameters: json!({"type": "object", "properties": {
                "x": xy(), "y": xy(), "dx": {"type": "integer"}, "dy": {"type": "integer"},
                "keep": {"type": "boolean"}}, "required": ["x", "y", "dy"]}),
        },
        ToolSpec {
            name: "type_text",
            description: "Type into the focused field. \\n is Enter.",
            parameters: json!({"type": "object", "properties": {
                "text": {"type": "string"},
                "sensitive": sensitive_prop(),
                "reason": reason_prop()}, "required": ["text", "sensitive"]}),
        },
        ToolSpec {
            name: "key",
            description: "Press a key or shortcut, e.g. 'enter', 'cmd+c', 'ctrl+l'.",
            parameters: json!({"type": "object", "properties": {
                "combo": {"type": "string"},
                "sensitive": sensitive_prop(),
                "reason": reason_prop()}, "required": ["combo", "sensitive"]}),
        },
        ToolSpec {
            name: "wait",
            description: "Wait for the screen to change; the live feed keeps running.",
            parameters: json!({"type": "object", "properties": {"seconds": {"type": "number"}}, "required": ["seconds"]}),
        },
        ToolSpec {
            name: "open_app",
            description: "Open or front an app by name, e.g. \"Brave Browser\". The result says which app is in front; don't repeat it.",
            parameters: json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
        },
        ToolSpec {
            name: "open_url",
            description: "Open a web page in the browser in front. Give app only when the user named a browser.",
            parameters: json!({"type": "object", "properties": {
                "url": {"type": "string"},
                "app": {"type": "string"}
            }, "required": ["url"]}),
        },
        ToolSpec {
            name: "compose_email",
            description: "Open an email with To, Subject and body filled in; use it, not Compose. It never sends: check the draft, send only if asked, with sensitive: true.",
            parameters: json!({"type": "object", "properties": {
                "to": {"type": "string", "description": "Comma-separated"},
                "subject": {"type": "string"},
                "body": {"type": "string"},
                "client": {"type": "string", "enum": ["gmail", "mail"]}
            }, "required": ["to"]}),
        },
        ToolSpec {
            name: "blender_script",
            description: "Build or change a 3D model in Blender with one complete bpy script (runs in a background Blender from an empty scene, then opens in Material Preview). Metres, z is up. Name every object, give each a Principled BSDF material. Only bpy, bmesh, math, mathutils, random, colorsys; no files, no bpy.ops.wm. On an error (you get the traceback) or for a change, resend the whole script. For a character, use_skill \"blender\" first.",
            parameters: json!({"type": "object", "properties": {
                "code": {"type": "string"},
                "title": {"type": "string"}
            }, "required": ["code"]}),
        },
        ToolSpec {
            name: "quit_app",
            description: "Quit an app by name. Use this, not cmd+q, which quits whatever is in front.",
            parameters: json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
        },
        ToolSpec {
            name: "annotate",
            description: "Draw on the overlay, without clicking. kind: circle (x,y,radius), box/arrow/spotlight (x,y to x2,y2), draw (points), text (label at x,y).",
            parameters: json!({"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["circle", "box", "arrow", "spotlight", "draw", "text"]},
                "x": xy(), "y": xy(), "x2": xy(), "y2": xy(),
                "radius": {"type": "number"},
                "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}},
                "label": {"type": "string"},
                "seconds": {"type": "number"}
            }, "required": ["kind"]}),
        },
        ToolSpec {
            name: "clear_overlay",
            description: "Remove all annotations.",
            parameters: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: "set_overlay_style",
            description: "Change overlay colours on request (hex like #1E293B).",
            parameters: json!({"type": "object", "properties": {
                "background": {"type": "string"}, "text": {"type": "string"}, "accent": {"type": "string"}}}),
        },
        ToolSpec {
            name: "say",
            description: "Show a short message on screen (spoken if voice replies are on): answers, explanations, progress.",
            parameters: json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}),
        },
        ToolSpec {
            name: "ask_user",
            description: "Ask the user a question and wait (only when you cannot proceed).",
            parameters: json!({"type": "object", "properties": {"question": {"type": "string"}}, "required": ["question"]}),
        },
        ToolSpec {
            name: "remember",
            description: "Save what the user asks you to remember, for later sessions, as an instruction to yourself naming the app or site. Only when asked; never say you noted something without calling this.",
            parameters: json!({"type": "object", "properties": {"note": {"type": "string"}}, "required": ["note"]}),
        },
        ToolSpec {
            name: "reflex",
            description: "Fast local loop (up to 120 fps, no model round trip): acts once on each new blob of the target colour (default action click, 30 s max, up to 120), returns hits and avg reaction ms. For games, 'click X whenever it appears'. Blocks until done.",
            parameters: json!({"type": "object", "properties": {
                "target": {"type": "string", "description": "Hex colour, e.g. #4f9cff"},
                "tolerance": {"type": "integer", "description": "RGB, 0-255 (default 40)"},
                "region": {"type": "array", "items": {"type": "number"}, "description": "[x, y, w, h]; smaller is faster"},
                "min_size": {"type": "number"},
                "action": {"type": "string", "enum": ["click", "double_click", "move"]},
                "seconds": {"type": "number"},
                "max_hits": {"type": "integer"},
                "stop_when_absent_seconds": {"type": "number", "description": "Stop when no target for this long"}
            }, "required": ["target"]}),
        },
        ToolSpec {
            name: "done",
            description: "End the task; one-sentence summary.",
            parameters: json!({"type": "object", "properties": {
                "finished": {"type": "boolean", "description": "All of the task is done, or its question answered"},
                "summary": {"type": "string"}
            }, "required": ["finished", "summary"]}),
        },
    ]
}

fn num(v: &Value, k: &str) -> Option<f64> {
    match v.get(k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn req_num(v: &Value, k: &str) -> Result<f64> {
    num(v, k).ok_or_else(|| anyhow!("missing number '{k}'"))
}

/// A number counts as its text: Qwen's call format has no types, so a local server hands `95` over as a number, and a
/// 35B was refused 20 times for typing it (bench 2026-12-22).
fn string(v: &Value, k: &str) -> Option<String> {
    match v.get(k)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn req_str(v: &Value, k: &str) -> Result<String> {
    string(v, k).ok_or_else(|| anyhow!("missing string '{k}'"))
}

/// Some models send `"coordinate": [x, y]` or `"point": [x, y]` instead of
/// x/y. Normalise into x/y.
fn normalise_args(args: &Value) -> Value {
    let mut a = if args.is_object() { args.clone() } else { json!({}) };
    for key in ["coordinate", "coordinates", "point", "position", "start"] {
        if let Some(arr) = a.get(key).and_then(|v| v.as_array()).cloned()
            && arr.len() >= 2 && a.get("x").is_none() {
                a["x"] = arr[0].clone();
                a["y"] = arr[1].clone();
            }
    }
    for key in ["end", "to", "end_coordinate"] {
        if let Some(arr) = a.get(key).and_then(|v| v.as_array()).cloned()
            && arr.len() >= 2 && a.get("x2").is_none() {
                a["x2"] = arr[0].clone();
                a["y2"] = arr[1].clone();
            }
    }
    a
}

/// Arguments of the `reflex` tool. The region stays in model coordinates;
/// the agent maps it to the screen.
fn parse_reflex(a: &Value) -> Result<ReflexSpec> {
    let colour = string(a, "target")
        .or_else(|| string(a, "color"))
        .or_else(|| string(a, "colour"))
        .ok_or_else(|| anyhow!("missing string 'target' (hex colour like #4f9cff)"))?;
    let target = crate::reflex::parse_hex(&colour)
        .ok_or_else(|| anyhow!("'target' must be a hex colour like #4f9cff, got {colour:?}"))?;
    let region = match a.get("region") {
        Some(Value::Array(v)) if v.len() >= 4 => {
            let n: Vec<f64> = v.iter().take(4).filter_map(|x| x.as_f64()).collect();
            if n.len() < 4 || n[2] <= 0.0 || n[3] <= 0.0 {
                return Err(anyhow!("'region' must be [x, y, width, height] with positive size"));
            }
            Some((n[0], n[1], n[2], n[3]))
        }
        Some(Value::Object(_)) => {
            let r = &a["region"];
            let (w, h) = (req_num(r, "width").or(req_num(r, "w"))?, req_num(r, "height").or(req_num(r, "h"))?);
            if w <= 0.0 || h <= 0.0 {
                return Err(anyhow!("'region' must have a positive width and height"));
            }
            Some((req_num(r, "x")?, req_num(r, "y")?, w, h))
        }
        None | Some(Value::Null) => None,
        Some(_) => return Err(anyhow!("'region' must be [x, y, width, height]")),
    };
    let action_name = string(a, "action").unwrap_or_else(|| "click".into());
    let action = ReflexAction::parse(&action_name)
        .ok_or_else(|| anyhow!("'action' must be click, double_click or move, got {action_name:?}"))?;
    Ok(ReflexSpec {
        target,
        tolerance: num(a, "tolerance").unwrap_or(40.0).clamp(0.0, 255.0) as u8,
        region,
        min_size: num(a, "min_size").unwrap_or(6.0).clamp(1.0, 2000.0).round() as u32,
        action,
        seconds: num(a, "seconds").unwrap_or(30.0).clamp(0.1, crate::reflex::MAX_SECONDS),
        max_hits: num(a, "max_hits").filter(|n| *n >= 1.0).map(|n| n.round() as u32),
        stop_when_absent_seconds: num(a, "stop_when_absent_seconds").filter(|s| *s > 0.0),
    })
}

/// Most wheel notches one scroll call may move.
pub const MAX_NOTCHES: i32 = 50;
/// Roughly what a notch moves in a browser, for amounts given in pixels.
const PX_PER_NOTCH: f64 = 40.0;
/// Pixel amounts go at most this far in one call (about a screenful): the
/// model sends 800-1500 "pixels" at a time and overshoots what it looks for.
const MAX_PIXEL_NOTCHES: i32 = 12;

/// A scroll amount in wheel notches. The tool asks for notches (3-10), but
/// models sometimes send pixels: from a live call, dy -500 and -800 (500
/// notches flew to the end of the LinkedIn feed). Past `MAX_NOTCHES` the
/// amount is read as pixels, and capped either way.
pub fn notches(v: f64) -> i32 {
    let n = if v.abs() > MAX_NOTCHES as f64 {
        let n = (v / PX_PER_NOTCH).round().clamp(-MAX_PIXEL_NOTCHES as f64, MAX_PIXEL_NOTCHES as f64);
        log::info!("scroll: {v} read as pixels: {n} notches");
        n
    } else {
        v.round()
    };
    (n as i32).clamp(-MAX_NOTCHES, MAX_NOTCHES)
}

pub fn parse(call: &ToolCall) -> Result<Planned> {
    let a = normalise_args(&call.args);
    let sensitive = a.get("sensitive").and_then(|s| s.as_bool()).unwrap_or(false);
    let reason = string(&a, "reason");
    let name = call.name.to_lowercase();
    let action = match name.as_str() {
        "click" | "left_click" | "double_click" | "right_click" | "triple_click" => {
            let target = string(&a, "target").filter(|t| !t.trim().is_empty());
            let at = match (num(&a, "x"), num(&a, "y")) {
                (Some(x), Some(y)) => Some((x, y)),
                _ if target.is_some() => None,
                _ => return Err(anyhow!("click needs x and y, or a target to click by name")),
            };
            Action::Click {
            at,
            button: match name.as_str() {
                "right_click" => "right".into(),
                _ => string(&a, "button").unwrap_or_else(|| "left".into()),
            },
            clicks: match name.as_str() {
                "double_click" => 2,
                "triple_click" => 3,
                // A 35B wrote {"double_click": "True"} nine times and got single clicks (bench 2026-12-19).
                _ if a.get("double_click").is_some_and(|v| v.as_bool() == Some(true) || v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true"))) => 2,
                _ => num(&a, "clicks").map(|c| c.clamp(1.0, 3.0) as u32).unwrap_or(1),
            },
            target,
            hold: string(&a, "hold").map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty() && h != "none"),
        }
        }
        "move_mouse" | "move" | "hover" | "mouse_move" => {
            let target = string(&a, "target").filter(|t| !t.trim().is_empty());
            let at = match (num(&a, "x"), num(&a, "y")) {
                (Some(x), Some(y)) => Some((x, y)),
                _ if target.is_some() => None,
                _ => return Err(anyhow!("move_mouse needs x and y, or a target to hover by name")),
            };
            Action::Move { at, target }
        }
        "drag" | "left_click_drag" => Action::Drag {
            x1: num(&a, "x1").or(num(&a, "x")).ok_or_else(|| anyhow!("missing x1"))?,
            y1: num(&a, "y1").or(num(&a, "y")).ok_or_else(|| anyhow!("missing y1"))?,
            x2: req_num(&a, "x2")?,
            y2: req_num(&a, "y2")?,
        },
        "scroll" => Action::Scroll {
            x: req_num(&a, "x")?,
            y: req_num(&a, "y")?,
            dx: notches(num(&a, "dx").unwrap_or(0.0)),
            dy: notches(num(&a, "dy").unwrap_or(0.0)),
        },
        "type_text" | "type" | "write" => Action::Type { text: req_str(&a, "text")? },
        "key" | "press" | "hotkey" | "key_press" => Action::Key {
            combo: string(&a, "combo")
                .or_else(|| string(&a, "key"))
                .or_else(|| string(&a, "keys"))
                .or_else(|| {
                    a.get("keys").and_then(|k| k.as_array()).map(|arr| {
                        arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("+")
                    })
                })
                .ok_or_else(|| anyhow!("missing 'combo'"))
                // "cmd+" pressed cmd alone, five times, and each said ok (bench 2026-12-19).
                .and_then(|c| match c.trim() {
                    t if t.is_empty() || (t.ends_with('+') && !t.ends_with("++")) => {
                        Err(anyhow!("the combo {c:?} names no key after its modifiers, such as cmd+ArrowDown"))
                    }
                    _ => Ok(c),
                })?,
        },
        "wait" | "sleep" => Action::Wait { seconds: num(&a, "seconds").unwrap_or(1.0).clamp(0.0, 30.0) },
        "open_app" | "launch" | "open_application" => Action::OpenApp {
            name: string(&a, "name").or_else(|| string(&a, "app")).ok_or_else(|| anyhow!("missing 'name'"))?,
        },
        "open_url" | "navigate" | "open" => Action::OpenUrl {
            url: req_str(&a, "url")?,
            app: string(&a, "app").or_else(|| string(&a, "browser")).filter(|s| !s.trim().is_empty()),
        },
        "compose_email" | "write_email" | "draft_email" => Action::ComposeEmail {
            to: string(&a, "to").or_else(|| string(&a, "recipient")).ok_or_else(|| anyhow!("missing 'to'"))?,
            subject: string(&a, "subject").unwrap_or_default(),
            body: string(&a, "body").unwrap_or_default(),
            client: string(&a, "client").filter(|s| !s.trim().is_empty()),
        },
        "blender_script" | "blender_python" | "run_blender" => Action::BlenderScript {
            code: string(&a, "code").or_else(|| string(&a, "script")).ok_or_else(|| anyhow!("missing 'code'"))?,
            title: string(&a, "title").or_else(|| string(&a, "name")).filter(|s| !s.trim().is_empty()),
        },
        "quit_app" | "close_app" | "quit" => Action::QuitApp {
            name: string(&a, "name").or_else(|| string(&a, "app")).ok_or_else(|| anyhow!("missing 'name'"))?,
        },
        "annotate" | "draw" => {
            let kind = match string(&a, "kind").unwrap_or_else(|| "circle".into()).as_str() {
                "box" | "rect" | "rectangle" | "highlight" => AnnotateKind::Box,
                "arrow" => AnnotateKind::Arrow,
                "draw" | "path" | "freehand" => AnnotateKind::Draw,
                "spotlight" => AnnotateKind::Spotlight,
                "text" | "label" => AnnotateKind::Text,
                _ => AnnotateKind::Circle,
            };
            let mut points = Vec::new();
            if let Some(arr) = a.get("points").and_then(|p| p.as_array()) {
                for p in arr {
                    if let Some(pa) = p.as_array()
                        && pa.len() >= 2
                            && let (Some(x), Some(y)) = (pa[0].as_f64(), pa[1].as_f64()) {
                                points.push((x, y));
                            }
                }
            }
            if points.is_empty() {
                points.push((req_num(&a, "x")?, req_num(&a, "y")?));
                if let (Some(x2), Some(y2)) = (num(&a, "x2"), num(&a, "y2")) {
                    points.push((x2, y2));
                }
            }
            Action::Annotate {
                kind,
                points,
                radius: num(&a, "radius"),
                label: string(&a, "label").or_else(|| string(&a, "text")),
                seconds: num(&a, "seconds"),
            }
        }
        "clear_overlay" | "clear" => Action::ClearOverlay,
        "set_overlay_style" => Action::SetOverlayStyle {
            background: string(&a, "background"),
            text: string(&a, "text"),
            accent: string(&a, "accent"),
        },
        "say" | "reply" | "respond" | "message" => Action::Say {
            text: string(&a, "text").or_else(|| string(&a, "message")).ok_or_else(|| anyhow!("missing 'text'"))?,
        },
        "ask_user" | "ask" => Action::AskUser {
            question: string(&a, "question").or_else(|| string(&a, "text")).ok_or_else(|| anyhow!("missing 'question'"))?,
        },
        "remember" | "note" | "save_note" | "memorize" => Action::Remember {
            note: string(&a, "note").or_else(|| string(&a, "text")).ok_or_else(|| anyhow!("missing 'note'"))?,
        },
        "reflex" | "react" | "auto_click" | "watch_and_click" => Action::Reflex(parse_reflex(&a)?),
        "done" | "finish" | "complete" | "task_complete" => Action::Done {
            summary: string(&a, "summary").or_else(|| string(&a, "text")).unwrap_or_default(),
            // A model that leaves it out says nothing of it; any other word than true is no yes.
            finished: a.get("finished").is_none_or(|v| v.as_bool() == Some(true) || v.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))),
        },
        other => return Err(anyhow!("unknown tool '{other}'")),
    };
    Ok(Planned { action, sensitive, reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_amounts_in_pixels_are_turned_into_notches() {
        assert_eq!(notches(-5.0), -5);
        assert_eq!(notches(10.0), 10);
        assert_eq!(notches(50.0), 50);
        // From a live call: pixels, not notches.
        assert_eq!(notches(-500.0), -12);
        assert_eq!(notches(-800.0), -12);
        assert_eq!(notches(-200.0), -5);
        assert_eq!(notches(-10000.0), -MAX_PIXEL_NOTCHES);
        let p = parse(&call("scroll", json!({"x": 500, "y": 500, "dy": -800}))).unwrap();
        assert!(matches!(p.action, Action::Scroll { dy: -12, .. }), "{:?}", p.action);
    }

    #[test]
    fn a_number_is_typed_and_pressed_as_its_text() {
        let p = parse(&call("type_text", json!({"text": 95}))).unwrap();
        assert!(matches!(&p.action, Action::Type { text } if text == "95"), "{:?}", p.action);
        let p = parse(&call("key", json!({"combo": 9}))).unwrap();
        assert!(matches!(&p.action, Action::Key { combo } if combo == "9"), "{:?}", p.action);
        assert!(parse(&call("type_text", json!({}))).is_err());
    }

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall { id: "1".into(), name: name.into(), args }
    }

    /// The built-in tool list is sent on every turn: keep it small.
    #[test]
    fn built_in_specs_stay_lean() {
        let size = |t: &ToolSpec| json!({"name": t.name, "description": t.description, "parameters": t.parameters}).to_string().len();
        let all = specs();
        for t in &all {
            eprintln!("{:>5} {}", size(t), t.name);
        }
        let total: usize = all.iter().map(size).sum();
        eprintln!("built-in specs: {total} chars");
        assert!(total < 6900, "built-in tool specs grew to {total} chars");
    }

    #[test]
    fn what_the_user_asks_to_keep_can_be_saved() {
        // In a real call the user said "note it down" and the model answered
        // "I've noted it down" with no way to do so.
        assert!(specs().iter().any(|s| s.name == "remember"));
        let p = parse(&call("remember", json!({"note": "On LinkedIn, hover over more before clicking it."}))).unwrap();
        assert!(matches!(p.action, Action::Remember { ref note } if note.starts_with("On LinkedIn")));
        assert!(!p.action.is_input(), "saving a note doesn't touch the screen");
        assert!(parse(&call("remember", json!({}))).is_err());
    }

    #[test]
    fn a_click_always_asks_for_a_point() {
        // A name alone fails wherever the app names nothing (boards,
        // canvases): in the chess probe 31% of clicks came without a point.
        let click = specs().into_iter().find(|s| s.name == "click").unwrap();
        let req: Vec<&str> = click.parameters["required"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert!(req.contains(&"x") && req.contains(&"y") && req.contains(&"target"));
        assert!(!click.description.contains("give just `target`"));
        // A name-only click from an older prompt still parses.
        assert!(parse(&call("click", json!({"target": "Send"}))).is_ok());
    }

    #[test]
    fn hover_by_name() {
        let p = parse(&call("move_mouse", json!({"target": "File"}))).expect("a hover can be given by name alone");
        assert!(matches!(p.action, Action::Move { at: None, target: Some(ref t) } if t == "File"));
        let p = parse(&call("move_mouse", json!({"x": 10, "y": 20, "target": "Edit"}))).unwrap();
        assert!(matches!(p.action, Action::Move { at: Some((10.0, 20.0)), target: Some(_) }));
        assert!(parse(&call("move_mouse", json!({}))).is_err());
    }

    #[test]
    fn parses_click_variants() {
        let p = parse(&call("click", json!({"x": 10, "y": "20", "sensitive": true, "reason": "Send"}))).unwrap();
        assert_eq!(p.action, Action::Click { at: Some((10.0, 20.0)), button: "left".into(), clicks: 1, target: None, hold: None });
        assert!(p.sensitive);
        let p = parse(&call("double_click", json!({"coordinate": [5, 6]}))).unwrap();
        assert_eq!(p.action, Action::Click { at: Some((5.0, 6.0)), button: "left".into(), clicks: 2, target: None, hold: None });
        let p = parse(&call("click", json!({"x": 1, "y": 2, "target": "Polish"}))).unwrap();
        assert_eq!(p.action, Action::Click { at: Some((1.0, 2.0)), button: "left".into(), clicks: 1, target: Some("Polish".into()), hold: None });
        let p = parse(&call("click", json!({"x": 1, "y": 2, "target": "b.txt", "hold": "Cmd"}))).unwrap();
        assert!(matches!(p.action, Action::Click { hold: Some(ref h), .. } if h == "cmd"), "a held key");
        let p = parse(&call("click", json!({"x": 1, "y": 2, "double_click": "True"}))).unwrap();
        assert!(matches!(p.action, Action::Click { clicks: 2, .. }), "a double_click flag is two clicks");
        assert!(parse(&call("key", json!({"combo": "cmd+"}))).is_err(), "a combo with no key");
        assert!(parse(&call("key", json!({"combo": "cmd++"}))).is_ok(), "cmd and the plus key");
    }

    #[test]
    fn a_click_can_be_by_name_only() {
        let p = parse(&call("click", json!({"target": "Compose"}))).unwrap();
        assert_eq!(p.action, Action::Click { at: None, button: "left".into(), clicks: 1, target: Some("Compose".into()), hold: None });
        assert!(parse(&call("click", json!({}))).is_err(), "no point and no name: nothing to click");
    }

    #[test]
    fn parses_browser_and_quit() {
        let p = parse(&call("open_url", json!({"url": "x.com", "app": "Brave Browser"}))).unwrap();
        assert_eq!(p.action, Action::OpenUrl { url: "x.com".into(), app: Some("Brave Browser".into()) });
        let p = parse(&call("open_url", json!({"url": "x.com", "app": " "}))).unwrap();
        assert_eq!(p.action, Action::OpenUrl { url: "x.com".into(), app: None });
        let p = parse(&call("compose_email", json!({"to": "a@b.com", "subject": "Hi"}))).unwrap();
        assert_eq!(
            p.action,
            Action::ComposeEmail { to: "a@b.com".into(), subject: "Hi".into(), body: String::new(), client: None }
        );
        let p = parse(&call("quit_app", json!({"name": "Safari"}))).unwrap();
        assert_eq!(p.action, Action::QuitApp { name: "Safari".into() });
        assert!(specs().iter().any(|s| s.name == "quit_app"));
    }

    #[test]
    fn parses_keys_from_arrays() {
        let p = parse(&call("hotkey", json!({"keys": ["cmd", "shift", "t"]}))).unwrap();
        assert_eq!(p.action, Action::Key { combo: "cmd+shift+t".into() });
    }

    #[test]
    fn parses_annotations() {
        let p = parse(&call("annotate", json!({"kind": "arrow", "x": 1, "y": 2, "x2": 3, "y2": 4, "label": "here"}))).unwrap();
        match p.action {
            Action::Annotate { kind, points, label, .. } => {
                assert_eq!(kind, AnnotateKind::Arrow);
                assert_eq!(points, vec![(1.0, 2.0), (3.0, 4.0)]);
                assert_eq!(label.as_deref(), Some("here"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_and_missing() {
        assert!(parse(&call("teleport", json!({}))).is_err());
        assert!(parse(&call("click", json!({"x": 1}))).is_err());
    }

    #[test]
    fn parses_reflex() {
        let spec = ReflexSpec {
            target: [0x4f, 0x9c, 0xff],
            tolerance: 30,
            region: None,
            min_size: 8,
            action: ReflexAction::DoubleClick,
            seconds: crate::reflex::MAX_SECONDS,
            max_hits: Some(5),
            stop_when_absent_seconds: Some(1.5),
        };
        // Non-numbers in the region array are rejected.
        assert!(parse(&call("reflex", json!({"target": "#4f9cff", "region": [10, 20, 300, "200"]}))).is_err());
        let p = parse(&call(
            "reflex",
            json!({"target": "#4F9CFF", "tolerance": 30, "region": [10, 20, 300, 200], "min_size": 8,
                   "action": "double_click", "seconds": 500, "max_hits": 5, "stop_when_absent_seconds": 1.5}),
        ))
        .unwrap();
        assert_eq!(p.action, Action::Reflex(ReflexSpec { region: Some((10.0, 20.0, 300.0, 200.0)), ..spec }));
        assert!(p.action.is_input());

        // Defaults; object regions; move is not click-sensitive input.
        let p = parse(&call("reflex", json!({"color": "4af", "action": "move", "region": {"x": 1, "y": 2, "w": 3, "h": 4}}))).unwrap();
        match &p.action {
            Action::Reflex(s) => {
                assert_eq!(s.target, [0x44, 0xaa, 0xff]);
                assert_eq!((s.tolerance, s.min_size, s.seconds), (40, 6, 30.0));
                assert_eq!(s.region, Some((1.0, 2.0, 3.0, 4.0)));
                assert_eq!((s.max_hits, s.stop_when_absent_seconds), (None, None));
            }
            other => panic!("{other:?}"),
        }
        assert!(!p.action.is_input());
        assert!(p.action.describe().starts_with("Reflex: move to #44aaff"));

        assert!(parse(&call("reflex", json!({}))).is_err());
        assert!(parse(&call("reflex", json!({"target": "blue"}))).is_err());
        assert!(parse(&call("reflex", json!({"target": "#fff", "action": "drag"}))).is_err());
        assert!(parse(&call("reflex", json!({"target": "#fff", "region": [0, 0, 0, 10]}))).is_err());
    }

    #[test]
    fn every_spec_has_object_schema() {
        for s in specs() {
            assert_eq!(s.parameters["type"], "object", "{}", s.name);
        }
    }
}
