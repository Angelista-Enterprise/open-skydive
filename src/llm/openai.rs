//! OpenAI-compatible Chat Completions with streaming.
//!
//! Works with OpenAI, Ollama, vLLM, llama.cpp server, LM Studio, OpenRouter,
//! Groq, Together, Fireworks, DeepInfra, Nous Portal (Hermes), Gemini's
//! OpenAI endpoint and anything else that speaks the same API.

use super::tags::{TagEvent, TagParser};
use super::{
    endpoint, hermes_render_calls, hermes_render_result, hermes_tools_prompt, http_error, read_sse,
    uses_native_tools, ChatModel, Flow, Message, Part, Request, StreamEvent, ToolCall, Turn,
};
use crate::config::ModelConfig;
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub struct OpenAiCompatible {
    cfg: ModelConfig,
    http: reqwest::blocking::Client,
    prefix: RefCell<Option<Prefix>>,
}

impl OpenAiCompatible {
    pub fn new(cfg: ModelConfig) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs.max(10)))
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(300))
            .tcp_nodelay(true)
            .build()?;
        Ok(Self { cfg, http, prefix: RefCell::default() })
    }

    /// A model server on this Mac: it can be starting again.
    fn is_local(&self) -> bool {
        ["127.0.0.1", "localhost"].iter().any(|h| self.cfg.base_url.contains(h))
    }

    fn is_official_openai(&self) -> bool {
        self.cfg.base_url.contains("api.openai.com")
    }

    pub fn build_body(&self, req: &Request<'_>) -> Value {
        let native = uses_native_tools(&self.cfg);
        let mut system = req.system.to_string();
        if !native && !req.tools.is_empty() {
            system.push_str(&hermes_tools_prompt(req.tools));
        }
        let mut messages = vec![json!({"role": "system", "content": system})];
        // A request with frames sends every user message as parts, so a
        // message is the same bytes whether or not it carries the frames.
        let any_image = req.messages.iter().any(Message::has_images);
        for m in req.messages {
            match m {
                Message::User(parts) => push_user(&mut messages, user_message(parts, any_image)),
                Message::Assistant { text, calls } => {
                    if native {
                        messages.push(native_assistant(text, calls));
                    } else {
                        let t = hermes_render_calls(text, calls);
                        messages.push(json!({"role": "assistant",
                            "content": if t.is_empty() { "(no action)".to_string() } else { t }}));
                    }
                }
                Message::ToolResult { call_id, name, text } => {
                    if native {
                        messages.push(json!({"role": "tool", "tool_call_id": call_id, "content": text}));
                    } else {
                        // Hermes: tool responses come back in a "tool" role
                        // on most servers, but a user turn is the most
                        // portable; merge consecutive results.
                        let rendered = hermes_render_result(name, text);
                        push_or_merge_user_text(&mut messages, rendered);
                    }
                }
            }
        }
        let mut body = json!({
            "model": self.cfg.name,
            "messages": messages,
            "stream": true,
            // Ask for a final usage chunk; a server that rejects it gets a
            // retry without (see `stream`), one that ignores it just works.
            "stream_options": {"include_usage": true},
        });
        if self.is_official_openai() {
            body["max_completion_tokens"] = json!(self.cfg.max_tokens);
        } else {
            body["max_tokens"] = json!(self.cfg.max_tokens);
            if self.cfg.temperature >= 0.0 {
                body["temperature"] = json!(self.cfg.temperature);
            }
        }
        if let Some(key) = self.cfg.prompt_cache_key.as_deref().filter(|k| !k.is_empty()) {
            body["prompt_cache_key"] = json!(key);
        }
        // A local Qwen (OMLX, llama.cpp) thinks by default: 149 of 172 tokens on a one-line act, 2.3 s against 0.9 s
        // (2026-12-19). A computer-use turn picks one action; it needs no thinking.
        if self.is_local() {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        if native && !req.tools.is_empty() {
            body["tools"] = req
                .tools
                .iter()
                .map(|t| {
                    json!({"type": "function", "function": {
                        "name": t.name, "description": t.description, "parameters": t.parameters}})
                })
                .collect();
            body["tool_choice"] = req.force.map_or(json!("auto"), |name| json!({"type": "function", "function": {"name": name}}));
        }
        body
    }

    fn post(&self, body: &Value) -> reqwest::Result<reqwest::blocking::Response> {
        let mut rb = self
            .http
            .post(endpoint(&self.cfg.base_url, "chat/completions"))
            .header("Accept", "text/event-stream")
            .json(body);
        if let Some(key) = self.cfg.api_key() {
            rb = rb.bearer_auth(key);
        }
        if self.cfg.base_url.contains("openrouter.ai") {
            rb = rb
                .header("X-Title", "Open Skydive")
                .header("HTTP-Referer", "https://github.com/open-skydive/open-skydive");
        }
        rb.send()
    }
}

fn native_assistant(text: &str, calls: &[ToolCall]) -> Value {
    let mut msg = json!({"role": "assistant"});
    msg["content"] = if text.is_empty() { Value::Null } else { json!(text) };
    if !calls.is_empty() {
        msg["tool_calls"] = calls
            .iter()
            .map(|c| {
                json!({"id": c.id, "type": "function", "function": {
                    "name": c.name, "arguments": c.args.to_string()}})
            })
            .collect();
    }
    if msg["content"].is_null() && calls.is_empty() {
        msg["content"] = json!("(no action)");
    }
    msg
}

/// The longest wait for a model server on this Mac that starts again (Kapitsa takes about 12 s).
const RESTART: Duration = Duration::from_secs(60);

struct Prefix {
    token: String,
    body: Value,
}

impl Prefix {
    fn append(&self, body: &Value) -> Option<Value> {
        let old = self.body.as_object()?;
        let new = body.as_object()?;
        if old.len() != new.len() || old.iter().any(|(k, v)| k != "messages" && new.get(k) != Some(v)) {
            return None;
        }
        let messages = body["messages"].as_array()?;
        let suffix = messages.strip_prefix(self.body["messages"].as_array()?.as_slice())?;
        if suffix.is_empty() || suffix.iter().any(|m| !matches!(m["role"].as_str(), Some("tool" | "user")) || !m["content"].is_string()) {
            return None;
        }
        Some(json!({"skydive_append": self.token, "changes": suffix}))
    }
}

fn user_message(parts: &[Part], as_parts: bool) -> Value {
    if !as_parts {
        let text: Vec<&str> = parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.as_str()),
                Part::Image(_) => None,
            })
            .collect();
        return json!({"role": "user", "content": text.join("\n")});
    }
    let content: Vec<Value> = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => json!({"type": "text", "text": t}),
            Part::Image(b64) => json!({"type": "image_url", "image_url": {
                "url": format!("data:image/jpeg;base64,{b64}"), "detail": "high"}}),
        })
        .collect();
    json!({"role": "user", "content": content})
}

fn push_or_merge_user_text(messages: &mut Vec<Value>, text: String) {
    push_user(messages, json!({"role": "user", "content": text}));
}

/// Append a user message, merging it into the previous one if that is also
/// a user message: many chat templates (llama.cpp, Hermes, Mistral) reject
/// two user turns in a row.
fn push_user(messages: &mut Vec<Value>, msg: Value) {
    let Some(last) = messages.last_mut() else {
        messages.push(msg);
        return;
    };
    if last["role"] != "user" {
        messages.push(msg);
        return;
    }
    match (last["content"].as_str(), msg["content"].as_str()) {
        (Some(a), Some(b)) => {
            last["content"] = json!(format!("{a}\n{b}"));
        }
        _ => {
            let as_parts = |c: &Value| -> Vec<Value> {
                match c {
                    Value::String(s) => vec![json!({"type": "text", "text": s})],
                    Value::Array(a) => a.clone(),
                    _ => vec![],
                }
            };
            let mut parts = as_parts(&last["content"]);
            parts.extend(as_parts(&msg["content"]));
            last["content"] = Value::Array(parts);
        }
    }
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
    emitted: bool,
}

fn finish_call(p: &mut PartialCall, idx: u64) -> Option<ToolCall> {
    if p.emitted || p.name.is_empty() {
        return None;
    }
    p.emitted = true;
    let args = if p.args.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&p.args).unwrap_or_else(|e| {
            log::warn!("bad tool arguments ({e}): {}", p.args);
            Value::Null
        })
    };
    Some(ToolCall {
        id: if p.id.is_empty() { format!("call_{idx}") } else { p.id.clone() },
        name: p.name.clone(),
        args,
    })
}

impl ChatModel for OpenAiCompatible {
    fn stream(
        &self,
        req: &Request<'_>,
        on_event: &mut dyn FnMut(StreamEvent<'_>) -> Flow,
    ) -> Result<Turn> {
        let mut body = self.build_body(req);
        crate::turnlog::dump(&body);
        let started = Instant::now();
        let delta = self.prefix.take().and_then(|p| p.append(&body));
        let first = delta.as_ref().unwrap_or(&body);
        let mut resp = self.post(first);
        // Not there yet, or it went away before a word of an answer: nothing of this turn has run, so the same request goes again.
        while self.is_local() && started.elapsed() < RESTART && match &resp {
            Ok(r) => matches!(r.status().as_u16(), 502 | 503),
            Err(e) => e.is_connect() || e.is_request() && !e.is_timeout(),
        } {
            log::info!("the model server does not answer yet");
            if on_event(StreamEvent::Thinking("")) == Flow::Abort {
                return Ok(Turn { aborted: true, ..Turn::default() });
            }
            std::thread::sleep(Duration::from_millis(500));
            resp = self.post(first);
        }
        let mut resp = resp?;
        if delta.is_some() && matches!(resp.status().as_u16(), 400 | 404 | 409 | 422) {
            resp = self.post(&body)?;
        }
        if resp.status().is_client_error()
            && let Some(o) = body.as_object_mut()
            && o.remove("stream_options").is_some()
        {
            resp = self.post(&body)?;
        }
        if !resp.status().is_success() {
            return Err(http_error(resp));
        }
        let prefix = resp.headers().get("x-skydive-prefix").and_then(|h| h.to_str().ok()).map(str::to_owned);
        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("event-stream"));

        let mut turn = Turn::default();
        let mut tags = TagParser::new();
        let mut partial: BTreeMap<u64, PartialCall> = BTreeMap::new();
        let mut aborted = false;
        let mut whole = false;

        // Handles one parsed chunk (a streamed delta, or a whole message for
        // servers that ignore `stream`).
        let mut handle = |v: &Value,
                          turn: &mut Turn,
                          tags: &mut TagParser,
                          partial: &mut BTreeMap<u64, PartialCall>|
         -> Flow {
            let choice = &v["choices"][0];
            let delta = if choice.get("delta").is_some() { &choice["delta"] } else { &choice["message"] };
            let mut flow = Flow::Continue;
            turn.usage.absorb(v);
            if turn.usage.ttft_ms.is_none()
                && ["content", "reasoning_content", "reasoning", "tool_calls"]
                    .iter()
                    .any(|k| delta.get(k).is_some_and(|x| !x.is_null() && x != ""))
            {
                turn.usage.ttft_ms = Some(started.elapsed().as_millis() as u64);
            }
            for key in ["reasoning_content", "reasoning"] {
                if let Some(r) = delta.get(key).and_then(|r| r.as_str())
                    && !r.is_empty() {
                        turn.usage.reasoning_chars += r.len();
                        if on_event(StreamEvent::Thinking(r)) == Flow::Abort {
                            flow = Flow::Abort;
                        }
                    }
            }
            if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                tags.feed(content, &mut |e| match e {
                    TagEvent::Text(t) => {
                        turn.text.push_str(&t);
                        if on_event(StreamEvent::Text(&t)) == Flow::Abort {
                            flow = Flow::Abort;
                        }
                    }
                    TagEvent::Thinking(t) => {
                        turn.usage.reasoning_chars += t.len();
                        if on_event(StreamEvent::Thinking(&t)) == Flow::Abort {
                            flow = Flow::Abort;
                        }
                    }
                    TagEvent::Call(c) => {
                        if flow == Flow::Continue {
                            turn.calls.push(c.clone());
                            if on_event(StreamEvent::Call(c)) == Flow::Abort {
                                flow = Flow::Abort;
                            }
                        }
                    }
                });
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|i| i.as_u64()).unwrap_or(partial.len() as u64);
                    // A new index means every earlier call is complete:
                    // run it now instead of waiting for the end.
                    let earlier: Vec<u64> = partial.keys().copied().filter(|k| *k < idx).collect();
                    for k in earlier {
                        if let Some(c) = partial.get_mut(&k).and_then(|p| finish_call(p, k))
                            && flow == Flow::Continue {
                                turn.calls.push(c.clone());
                                if on_event(StreamEvent::Call(c)) == Flow::Abort {
                                    flow = Flow::Abort;
                                }
                            }
                    }
                    let p = partial.entry(idx).or_default();
                    if let Some(id) = tc.get("id").and_then(|i| i.as_str())
                        && !id.is_empty() {
                            p.id = id.to_string();
                        }
                    let f = &tc["function"];
                    if let Some(n) = f.get("name").and_then(|n| n.as_str()) {
                        p.name.push_str(n);
                    }
                    match f.get("arguments") {
                        Some(Value::String(a)) => p.args.push_str(a),
                        Some(obj @ Value::Object(_)) => p.args = obj.to_string(),
                        _ => {}
                    }
                }
            }
            flow
        };

        if is_sse {
            read_sse(resp, |_, data| {
                if data == "[DONE]" {
                    whole = true;
                    return Ok(false);
                }
                let v: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(_) => return Ok(true),
                };
                if let Some(err) = v.get("error") {
                    bail!("model error: {}", err.get("message").unwrap_or(err));
                }
                whole |= v["choices"][0]["finish_reason"].is_string();
                if handle(&v, &mut turn, &mut tags, &mut partial) == Flow::Abort {
                    aborted = true;
                    return Ok(false);
                }
                Ok(true)
            })?;
            // The server died in the middle: half an answer is none.
            if !whole && !aborted {
                bail!("the model server stopped in the middle of its answer");
            }
        } else {
            let v: Value = resp.json()?;
            if handle(&v, &mut turn, &mut tags, &mut partial) == Flow::Abort {
                aborted = true;
            }
        }

        if !aborted {
            let keys: Vec<u64> = partial.keys().copied().collect();
            for k in keys {
                if let Some(c) = partial.get_mut(&k).and_then(|p| finish_call(p, k)) {
                    turn.calls.push(c.clone());
                    if on_event(StreamEvent::Call(c)) == Flow::Abort {
                        aborted = true;
                        break;
                    }
                }
            }
        }
        if !aborted {
            let mut late = Vec::new();
            tags.finish(&mut |e| match e {
                TagEvent::Text(t) => {
                    turn.text.push_str(&t);
                    on_event(StreamEvent::Text(&t));
                }
                TagEvent::Thinking(t) => {
                    on_event(StreamEvent::Thinking(&t));
                }
                TagEvent::Call(c) => late.push(c),
            });
            for c in late {
                turn.calls.push(c.clone());
                if on_event(StreamEvent::Call(c)) == Flow::Abort {
                    aborted = true;
                    break;
                }
            }
        }
        if let Some(token) = prefix
            && !aborted && turn.text.is_empty() && turn.calls.len() == 1
            && let Some(messages) = body["messages"].as_array_mut()
        {
            messages.push(native_assistant(&turn.text, &turn.calls));
            self.prefix.replace(Some(Prefix { token, body }));
        }
        turn.aborted = aborted;
        turn.usage.total_ms = started.elapsed().as_millis() as u64;
        Ok(turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToolProtocol;
    use crate::llm::ToolSpec;

    fn tools() -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "click",
            description: "click",
            parameters: json!({"type": "object", "properties": {}}),
        }]
    }

    #[test]
    fn only_append_to_an_exact_prefix() {
        let body = json!({"model":"m","tools":[],"messages":[{"role":"system","content":"rules"}]});
        let prefix = Prefix { token: "turn".into(), body: body.clone() };
        assert!(prefix.append(&body).is_none());
        let mut next = body;
        let result = json!({"role":"tool","content":"clicked"});
        next["messages"].as_array_mut().unwrap().push(result.clone());
        assert_eq!(prefix.append(&next), Some(json!({"skydive_append":"turn","changes":[result]})));
        next["tools"] = json!([{}]);
        assert!(prefix.append(&next).is_none());
        next["tools"] = json!([]);
        next["messages"][0]["content"] = json!("edited");
        assert!(prefix.append(&next).is_none());
    }

    #[test]
    fn native_body_has_tools_and_tool_messages() {
        let m = OpenAiCompatible::new(ModelConfig::default()).unwrap();
        let msgs = vec![
            Message::user_text("do it"),
            Message::Assistant {
                text: String::new(),
                calls: vec![ToolCall { id: "c1".into(), name: "click".into(), args: json!({"x": 1}) }],
            },
            Message::ToolResult { call_id: "c1".into(), name: "click".into(), text: "ok".into() },
        ];
        let t = tools();
        let body = m.build_body(&Request { system: "sys", messages: &msgs, tools: &t, force: None });
        assert_eq!(body["tool_choice"], "auto");
        let forced = m.build_body(&Request { system: "sys", messages: &msgs, tools: &t, force: Some("click") });
        assert_eq!(forced["tool_choice"]["function"]["name"], "click");
        assert_eq!(forced["tools"], body["tools"], "the server's cache of the list holds");
        assert_eq!(body["tools"][0]["function"]["name"], "click");
        assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["arguments"], "{\"x\":1}");
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn hermes_body_puts_tools_in_prompt() {
        let cfg = ModelConfig { tool_protocol: ToolProtocol::Hermes, ..ModelConfig::default() };
        let m = OpenAiCompatible::new(cfg).unwrap();
        let msgs = vec![
            Message::user_text("do it"),
            Message::Assistant {
                text: "ok".into(),
                calls: vec![ToolCall { id: "c1".into(), name: "click".into(), args: json!({}) }],
            },
            Message::ToolResult { call_id: "c1".into(), name: "click".into(), text: "done".into() },
            Message::user_text("next frame"),
        ];
        let t = tools();
        let body = m.build_body(&Request { system: "sys", messages: &msgs, tools: &t, force: None });
        assert!(body.get("tools").is_none());
        let sys = body["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("<tools>") && sys.contains("\"click\""));
        let asst = body["messages"][2]["content"].as_str().unwrap();
        assert!(asst.contains("<tool_call>"));
        let user = body["messages"][3]["content"].as_str().unwrap();
        assert!(user.contains("<tool_response>") && user.contains("next frame"));
    }
}
