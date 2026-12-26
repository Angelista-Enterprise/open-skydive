//! `open-skydive --bench-turn <SCREENSHOT> [--rounds N]`: how long one model turn
//! takes for different screen inputs, with no clicking. One screenshot from
//! disk is sent as the same request a real turn builds (the real tool list, a
//! short fixed system prompt, the task "Click the Save button.") to the
//! configured model, once per variant and round. Only OpenAI-compatible
//! servers are supported (usage and first token are read from the stream).

use crate::config::{Config, Provider};
use crate::llm::{endpoint, http_error, openai::OpenAiCompatible, read_sse, Message, Part, Request};
use anyhow::{bail, Context as _, Result};
use serde_json::Value;
use std::time::Instant;

const SYSTEM: &str = "You operate the user's computer by calling tools. Look at the screen and take the next action for the task. Reply with one tool call.";
const TASK: &str = "Task from the user: Click the Save button.";
const QUALITY: u8 = 70;

/// What one request cost.
#[derive(Default, Clone)]
struct Run {
    first_token_ms: Option<f64>,
    total_ms: f64,
    prompt_tokens: Option<f64>,
    completion_tokens: Option<f64>,
    /// The tool call the model made: name and arguments, as streamed.
    call: String,
}

/// Handle `--bench-turn`; `None` when absent so normal startup continues.
pub fn from_args(args: &[String]) -> Option<Result<()>> {
    let i = args.iter().position(|a| a == "--bench-turn")?;
    Some((|| {
        let path = args.get(i + 1).context("--bench-turn needs a screenshot path")?;
        let rounds = match args.iter().position(|a| a == "--rounds") {
            Some(r) => args.get(r + 1).and_then(|v| v.parse::<usize>().ok()).filter(|n| (1..=50).contains(n)).context("--rounds must be 1-50")?,
            None => 3,
        };
        let task = args.iter().position(|a| a == "--task").and_then(|t| args.get(t + 1)).map(|t| format!("Task from the user: {t}"));
        run(path, rounds, task.as_deref().unwrap_or(TASK), args.iter().any(|a| a == "--text"))
    })())
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

fn cell(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.0}"))
}

/// `text`: only the text-mode row (a model that cannot read pictures).
fn run(path: &str, rounds: usize, task: &str, text: bool) -> Result<()> {
    let cfg = Config::load()?;
    let model = cfg.active_model().clone();
    if model.provider != Provider::Openai {
        bail!("--bench-turn supports OpenAI-compatible servers only");
    }
    let img = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(anyhow::Error::from)
        .and_then(|r| Ok(r.decode()?))
        .with_context(|| format!("reading {path}"))?
        .to_rgba8();
    let http = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(model.timeout_secs.max(60)))
        .tcp_nodelay(true)
        .build()?;
    let client = OpenAiCompatible::new(model.clone())?;
    let tools = crate::tools::specs();

    // (label, images sent, width)
    let mut variants: Vec<(&str, usize, Option<u32>)> =
        vec![("A 2 frames", 2, Some(1280)), ("B 1 frame", 1, Some(1280)), ("C 1 frame", 1, Some(960)), ("D 1 frame", 1, Some(768))];
    if text {
        variants.clear();
    }
    let elements = crate::textmode::lean(crate::ax::window_list().0);
    let mut skipped = None;
    if elements.is_empty() {
        skipped = Some("E skipped: no Accessibility elements for the front window (needs the permission, and a window; always empty off macOS)");
    } else {
        variants.push(("E text only", 0, None));
    }

    println!("model {} at {} ({rounds} rounds, median)", model.name, model.base_url);
    println!("{:<12} {:>6} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8}", "variant", "images", "width", "jpeg B", "prompt", "output", "ttft ms", "total ms");
    for (label, n, width) in variants {
        let mut parts = vec![Part::Text(task.into())];
        let (mut bytes, mut w) = (0, 0);
        if let Some(width) = width {
            let f = crate::capture::encode_frame(&img, width, QUALITY);
            (bytes, w) = (f.jpeg.len(), f.width);
            parts.push(Part::Text(format!("Live screen feed, {n} frame(s), oldest first:")));
            for _ in 0..n {
                parts.push(Part::Image(f.base64()));
            }
        } else {
            let elements = crate::textmode::lean(elements.clone());
            let list = crate::textmode::list(crate::ax::screen_key(None).as_deref(), &elements);
            if std::env::var_os("BENCH_SHOW_LIST").is_some() {
                eprintln!("{list}");
            }
            parts.push(Part::Text(list));
        }
        // The text row is a real text-mode turn: its tools and its prompt section.
        let (system, tools) = match width {
            Some(_) => (SYSTEM.to_string(), tools.clone()),
            None => (format!("{SYSTEM}{}\n", crate::textmode::PROMPT), crate::textmode::specs(tools.clone(), false)),
        };
        let messages = [Message::User(parts)];
        let mut body = client.build_body(&Request { system: &system, messages: &messages, tools: &tools, force: None });
        body["stream_options"] = serde_json::json!({"include_usage": true});
        let mut runs = Vec::new();
        for _ in 0..rounds {
            runs.push(one(&http, &model, &body)?);
        }
        let col = |f: fn(&Run) -> Option<f64>| median(runs.iter().filter_map(f).collect());
        println!(
            "{:<12} {:>6} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8}",
            label,
            n,
            if width.is_some() { w.to_string() } else { "-".into() },
            bytes,
            cell(col(|r| r.prompt_tokens)),
            cell(col(|r| r.completion_tokens)),
            cell(col(|r| r.first_token_ms)),
            cell(col(|r| Some(r.total_ms))),
        );
        for r in &runs {
            // The control a click by id means, read from the list.
            let id = r.call.split("\"id\":").nth(1).and_then(|s| s.trim().split(|c: char| !c.is_ascii_digit()).next()?.parse::<usize>().ok());
            let what = id.and_then(|i| elements.get(i.checked_sub(1)?)).map(|e| e.describe()).unwrap_or_default();
            println!("    call: {} {what}", r.call);
        }
    }
    if let Some(s) = skipped {
        println!("{s}");
        println!("accessibility trusted: {}; front window: {:?}", crate::ax::trusted(), crate::ax::screen_key(None));
    }
    Ok(())
}

/// One streamed request: time to the first token or tool call, total, usage.
fn one(http: &reqwest::blocking::Client, model: &crate::config::ModelConfig, body: &Value) -> Result<Run> {
    let started = Instant::now();
    let mut rb = http.post(endpoint(&model.base_url, "chat/completions")).header("Accept", "text/event-stream").json(body);
    if let Some(key) = model.api_key() {
        rb = rb.bearer_auth(key);
    }
    let resp = rb.send()?;
    if !resp.status().is_success() {
        return Err(http_error(resp));
    }
    let mut run = Run::default();
    read_sse(resp, |_, data| {
        if data == "[DONE]" {
            return Ok(false);
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return Ok(true) };
        let d = &v["choices"][0]["delta"];
        let spoke = ["content", "reasoning_content", "reasoning", "tool_calls"].iter().any(|k| d.get(k).is_some_and(|x| !x.is_null() && x != ""));
        if spoke && run.first_token_ms.is_none() {
            run.first_token_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        }
        let f = &d["tool_calls"][0]["function"];
        run.call.push_str(f["name"].as_str().unwrap_or_default());
        run.call.push_str(f["arguments"].as_str().unwrap_or_default());
        if let Some(t) = d["content"].as_str() {
            run.call.push_str(t);
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            run.prompt_tokens = u["prompt_tokens"].as_f64();
            run.completion_tokens = u["completion_tokens"].as_f64();
        }
        Ok(true)
    })?;
    run.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_flags() {
        assert_eq!(median(vec![5.0, 1.0, 3.0]), Some(3.0));
        assert_eq!(median(vec![]), None);
        assert!(from_args(&["--task".into()]).is_none());
        let bad = from_args(&["--bench-turn".into(), "x.png".into(), "--rounds".into(), "0".into()]).unwrap();
        assert!(bad.is_err());
    }
}
