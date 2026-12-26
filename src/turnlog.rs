//! What a real agent turn sends to the model and where its time goes: one
//! JSON line per model call in `turns.jsonl` (data folder, rotated at 5 MB),
//! and in a bench build with `OPEN_SKYDIVE_DUMP_TURNS=1` the exact request body of each
//! call in `turn-dumps/` (images replaced by their size; the last 300 are kept).

use crate::llm::{Message, Part, ToolSpec, Usage};
use serde::Serialize;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const KEEP_DUMPS: usize = 300;
static TURN: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Serialize)]
pub struct Row {
    pub at: f64,
    /// Model call number since the app started.
    pub turn: u64,
    pub model: String,
    pub system_prompt_chars: usize,
    /// Same hash twice in a row means the prompt did not change (cache can hit).
    pub system_hash: String,
    pub tool_specs_chars: usize,
    pub mcp_tool_count: usize,
    pub skills_chars: usize,
    pub history_messages: usize,
    pub history_text_chars: usize,
    pub images_sent: usize,
    pub image_bytes: usize,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub reasoning_chars: usize,
    pub ms_settle: u64,
    pub ms_capture: u64,
    pub ms_ttft: Option<u64>,
    pub ms_total_model: u64,
    pub ms_act: u64,
    pub tool_calls: Vec<String>,
}

impl Row {
    /// Fill in what the request holds.
    pub fn request(model: &str, system: &str, specs: &[ToolSpec], messages: &[Message]) -> Self {
        let mut r = Row { at: crate::timings::now(), turn: TURN.fetch_add(1, Ordering::Relaxed) + 1, ..Row::default() };
        r.model = model.to_string();
        r.system_prompt_chars = system.chars().count();
        let mut h = DefaultHasher::new();
        system.hash(&mut h);
        r.system_hash = format!("{:016x}", h.finish());
        r.tool_specs_chars = specs
            .iter()
            .map(|t| serde_json::json!({"name": t.name, "description": t.description, "parameters": t.parameters}).to_string().len())
            .sum();
        r.history_messages = messages.len();
        for m in messages {
            match m {
                Message::User(parts) => {
                    for p in parts {
                        match p {
                            Part::Text(t) => r.history_text_chars += t.chars().count(),
                            Part::Image(b) => {
                                r.images_sent += 1;
                                r.image_bytes += b.len();
                            }
                        }
                    }
                }
                Message::Assistant { text, calls } => {
                    r.history_text_chars += text.chars().count() + calls.iter().map(|c| c.args.to_string().len()).sum::<usize>()
                }
                Message::ToolResult { text, .. } => r.history_text_chars += text.chars().count(),
            }
        }
        r
    }

    pub fn usage(&mut self, u: &Usage) {
        self.prompt_tokens = u.prompt_tokens;
        self.cached_tokens = u.cached_tokens;
        self.completion_tokens = u.completion_tokens;
        self.reasoning_tokens = u.reasoning_tokens;
        self.reasoning_chars = u.reasoning_chars;
        self.ms_ttft = u.ttft_ms;
        self.ms_total_model = u.total_ms;
    }

    pub fn line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Writes its row when it goes out of scope, so every way out of a turn logs.
pub struct Rec(pub Row);

impl Drop for Rec {
    fn drop(&mut self) {
        if !cfg!(test) {
            crate::timings::append(&crate::config::Config::data_dir().join("turns.jsonl"), &self.0.line());
        }
    }
}

/// A copy of a request body with every base64 image replaced by its size.
pub fn strip_images(v: &Value) -> Value {
    match v {
        Value::String(s) if s.starts_with("data:") => Value::String(format!("<image {} bytes>", s.len())),
        Value::Array(a) => Value::Array(a.iter().map(strip_images).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), strip_images(x))).collect()),
        x => x.clone(),
    }
}

/// With `OPEN_SKYDIVE_DUMP_TURNS=1`, write the request body (no image data). It holds what is on the screen, so never in
/// the owner's own app.
pub fn dump(body: &Value) {
    if cfg!(feature = "bench") && std::env::var("OPEN_SKYDIVE_DUMP_TURNS").is_ok_and(|v| v == "1") {
        dump_to(&crate::config::Config::data_dir().join("turn-dumps"), body);
    }
}

fn dump_to(dir: &Path, body: &Value) {
    let _ = std::fs::create_dir_all(dir);
    let n = (crate::timings::now() * 1000.0) as u64;
    let text = serde_json::to_string_pretty(&strip_images(body)).unwrap_or_default();
    if let Err(e) = std::fs::write(dir.join(format!("{n}.json")), text) {
        return log::warn!("turn dump: {e}");
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort_by_key(|p| p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0));
    for old in files.iter().take(files.len().saturating_sub(KEEP_DUMPS)) {
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_is_read_from_the_final_chunk() {
        let mut u = Usage::default();
        u.absorb(&json!({"choices": [{"delta": {"content": "hi"}}]}));
        assert_eq!(u, Usage::default());
        u.absorb(&json!({"choices": [], "usage": {"prompt_tokens": 900, "completion_tokens": 40,
            "prompt_tokens_details": {"cached_tokens": 850}, "completion_tokens_details": {"reasoning_tokens": 25}}}));
        assert_eq!((u.prompt_tokens, u.cached_tokens, u.completion_tokens, u.reasoning_tokens), (Some(900), Some(850), Some(40), Some(25)));
        let mut l = Usage::default();
        l.absorb(&json!({"usage": {"prompt_tokens": 10, "completion_tokens": 2}, "timings": {"cache_n": 7}}));
        assert_eq!((l.cached_tokens, l.reasoning_tokens), (Some(7), None));
    }

    #[test]
    fn dump_never_holds_image_data() {
        let b64 = "A".repeat(5000);
        let body = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "hi"},
            {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}]}]});
        let s = strip_images(&body).to_string();
        assert!(!s.contains(&b64[..100]) && s.contains("<image 5023 bytes>") && s.contains("hi"), "{s}");
        let dir = std::env::temp_dir().join(format!("osd-dump-{}", std::process::id()));
        for i in 0..KEEP_DUMPS + 5 {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{i}.json")), "{}").unwrap();
        }
        dump_to(&dir, &body);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEEP_DUMPS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_line_has_the_measured_fields() {
        let specs = [ToolSpec { name: "click", description: "Click", parameters: json!({"type": "object"}) }];
        let msgs = [
            Message::User(vec![Part::Text("task".into()), Part::Image("QUJD".into())]),
            Message::Assistant { text: "ok".into(), calls: vec![] },
        ];
        let mut r = Row::request("qwen", "system prompt", &specs, &msgs);
        r.usage(&Usage { prompt_tokens: Some(900), cached_tokens: Some(0), completion_tokens: Some(30), reasoning_tokens: None, reasoning_chars: 12, ttft_ms: Some(700), total_ms: 1500 });
        r.ms_settle = 400;
        r.ms_act = 120;
        r.tool_calls = vec!["click".into()];
        let line = r.line();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["system_prompt_chars"], 13);
        assert_eq!((v["images_sent"].as_u64(), v["image_bytes"].as_u64(), v["history_messages"].as_u64()), (Some(1), Some(4), Some(2)));
        assert_eq!((v["history_text_chars"].as_u64(), v["ms_ttft"].as_u64(), v["tool_calls"][0].as_str()), (Some(6), Some(700), Some("click")));
        assert_eq!(v["system_hash"].as_str().unwrap().len(), 16);
        println!("{line}");
    }
}
