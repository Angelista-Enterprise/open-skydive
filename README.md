<div align="center">

# Open Skydive

**Tell your computer what to do. Watch it happen.**

An open-source, real-time computer-use agent for macOS, written in Rust.<br>
Type or speak a request: it sees your screen, moves the mouse, clicks, types, and shows you what it is doing.

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![Platform: macOS](https://img.shields.io/badge/platform-macOS-lightgrey.svg)](#requirements)

<img src="docs/bar.png" alt="The Open Skydive panel and bar during a task" width="720">

</div>

## Highlights

- **Any model:** works with any OpenAI-compatible endpoint (OpenAI, Ollama, vLLM, LM Studio, OpenRouter and more) or Anthropic's Messages API, including models running on your own Mac.
- **Real time:** a continuous 10 fps screen feed, streamed model replies, and tool calls that run the moment they are complete.
- **Voice or text:** speak naturally; with early start on, the agent begins on your first phrase.
- **Shows its work:** circles, arrows, boxes and labels drawn over every app. Ask it to *show* you where to click instead of clicking.
- **You stay in control:** move the mouse and it pauses immediately. Sensitive actions such as sending messages or permanent deletes wait for your confirmation.
- **Private by default:** screenshots, video and audio are never written to disk.

<div align="center">
<img src="docs/overlay.png" alt="On-screen overlay: a caption, a highlighted panel, an arrow and a circled button" width="720">
<br><sub>The overlay guiding a user to “Add layer mask”.</sub>
</div>

## Requirements

- macOS 12.3 or later
- Rust 1.85 or later ([rustup.rs](https://rustup.rs))
- A model endpoint: a local server such as Ollama, or an API key for a hosted provider

## Quick start

```sh
git clone https://github.com/Rikinshah787/open-skydive.git
cd open-skydive

cargo run --release -- --demo   # tour the interface with a scripted session, no model needed
cargo run --release             # run for real (configure a model first, see below)
```

Press **⌘⇧Space** anywhere to show the bar.

### Install as a macOS app

```sh
scripts/make-signing-cert.sh    # optional: stable local signature so permissions survive rebuilds
scripts/bundle-macos.sh
cp -R "target/Open Skydive.app" /Applications/
```

Running as an app gives Open Skydive its own entries in System Settings instead of borrowing your terminal's permissions.

## Configure a model

Settings live in `~/Library/Application Support/open-skydive/config.toml`, which is created on first run (`open-skydive --config-path` prints its location). You can edit the settings in the app or start from an example:

| Example | Setup |
|---|---|
| [`ollama-local.toml`](examples/ollama-local.toml) | Fully local with Ollama. No API keys. |
| [`openai.toml`](examples/openai.toml) | OpenAI |
| [`anthropic.toml`](examples/anthropic.toml) | Anthropic Claude |
| [`openrouter.toml`](examples/openrouter.toml) | Any model on OpenRouter |
| [`lmstudio-vllm.toml`](examples/lmstudio-vllm.toml) | LM Studio, vLLM or llama.cpp server |
| [`hermes-with-eyes.toml`](examples/hermes-with-eyes.toml) | Text-only Hermes model paired with a vision model |
| [`local-whisper.toml`](examples/local-whisper.toml) | Voice through Groq or a local Whisper server |

To try a model without editing any files, set environment variables:

```sh
OPEN_SKYDIVE_BASE_URL=https://openrouter.ai/api/v1 \
OPEN_SKYDIVE_MODEL=qwen/qwen3-vl-235b-a22b-instruct \
OPEN_SKYDIVE_API_KEY=$OPENROUTER_API_KEY \
cargo run --release
```

## Usage

| | |
|---|---|
| Show the bar | **⌘⇧Space** |
| Speak | Click the mic and talk; pauses send what you have said so far |
| Add to a running task | Type or say it; the newest instruction wins |
| Take over | Move the mouse, then choose **Resume** or **Stop** |
| Stop | The stop button, **Esc Esc**, or **⌘⇧Space** |

Things to try:

- *“Open Safari and find the weather in Lisbon.”*
- *“Show me where to add a layer mask.”*
- *“Rename the screenshots on my desktop by date.”*

## Permissions

macOS asks the first time each permission is needed (**System Settings → Privacy & Security**):

| Permission | Why |
|---|---|
| Screen Recording | To see the screen |
| Accessibility | To move the mouse, click and type |
| Microphone | Voice input only |

## How it works

```
 microphone ─▶ voice ──phrases──┐
 keyboard   ─▶ bar UI ──text────┤
                                ▼
 screen ─▶ capture (live feed) ─▶ agent ──stream──▶ model (any provider)
                                  │  ▲     tool calls, each as it finishes
                                  │  └──────────────────┘
                                  ├─▶ guard   (allow / review / block)
                                  ├─▶ control (mouse, keyboard)
                                  └─▶ overlay (marks, captions, cursor)
 mouse/keys ─▶ watch (takeover, Esc Esc, hotkey) ─▶ stop / pause
```

| Module | Role |
|---|---|
| `capture.rs` | Continuous screen stream, frame history, settle detection |
| `agent.rs` | The agent loop: new input and frames in, streamed tool calls out |
| `llm/` | Streaming OpenAI-compatible and Anthropic clients |
| `tools.rs` · `guard.rs` | Tool definitions and safety checks on every action |
| `control.rs` · `watch.rs` | Mouse and keyboard output; takeover and hotkey detection |
| `voice.rs` | Microphone capture, phrase cutting, transcription |
| `ui/` | Bar, chat window, settings and full-screen overlay (`egui`) |

## Development

```sh
cargo test                              # unit and streaming tests (local fake server)
cargo clippy --all-targets
RUST_LOG=open_skydive=debug cargo run   # verbose logs
```

## Limitations

- Built and tested on macOS only; Linux and Windows are untested.
- Speech is transcribed phrase by phrase, so the agent reacts after each pause.
- Results depend heavily on the model: small local models handle simple tasks, while larger models are far more reliable.
- Safety checks are a safety net, not a guarantee. Watch what it does, especially at first.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

<sub>Open Skydive is an independent open-source project. It is not affiliated with or endorsed by OpenAI and shares no code or assets with any OpenAI product.</sub>
