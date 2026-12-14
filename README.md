# Open Skydive

An open-source, real-time computer-use agent for macOS. Type or say what you want, and it sees your screen, moves the mouse, clicks, types and shows you where it is working. Written in Rust, it works with any model behind an OpenAI-compatible or Anthropic API, including models running locally.

![The Open Skydive bar during a task](docs/bar.png)

## Features

- **Words to actions:** type or speak a request; it clicks, types, scrolls, drags and presses shortcuts.
- **Live screen feed:** continuous capture (10 fps by default), not a screenshot loop.
- **Streaming replies:** each tool call runs as soon as it is complete.
- **On-screen overlay:** circles, arrows, boxes and labels show what it is doing, or where to click.
- **Your input wins:** moving the mouse pauses the agent immediately.
- **Review before risky actions:** sending messages, permanent deletes and similar actions wait for confirmation.
- **Any model:** OpenAI-compatible endpoints (OpenAI, Ollama, vLLM, LM Studio, OpenRouter and others) and Anthropic's Messages API.
- **Private by default:** screenshots, video and audio are not written to disk.

## Requirements

- macOS 12.3 or later
- Rust 1.85 or later ([rustup](https://rustup.rs))

## Quick start

```sh
git clone https://github.com/Rikinshah787/open-skydive.git
cd open-skydive
cargo run --release -- --demo    # explore the interface; no model needed
```

To run with a model, choose a config from [`examples/`](examples/) (see below), then:

```sh
cargo run --release
```

Press **⌘⇧Space** to show or hide the bar.

### Install as an app

```sh
scripts/bundle-macos.sh
cp -R "target/Open Skydive.app" /Applications/
```

The app gets its own entries in System Settings, so it does not inherit permissions from your terminal.

## Models

The configuration file is `~/Library/Application Support/open-skydive/config.toml`. Run `open-skydive --config-path` to print its location. Ready-made configurations:

| Example | Setup |
|---|---|
| [`ollama-local.toml`](examples/ollama-local.toml) | Fully local with Ollama |
| [`hermes-with-eyes.toml`](examples/hermes-with-eyes.toml) | Text-only Hermes model with a vision model for the screen |
| [`openai.toml`](examples/openai.toml) | OpenAI |
| [`anthropic.toml`](examples/anthropic.toml) | Anthropic Claude |
| [`openrouter.toml`](examples/openrouter.toml) | Any model on OpenRouter |
| [`lmstudio-vllm.toml`](examples/lmstudio-vllm.toml) | LM Studio, vLLM or llama.cpp server |
| [`local-whisper.toml`](examples/local-whisper.toml) | Voice input through a Whisper endpoint |

## Permissions

macOS asks for these the first time they are needed (**System Settings → Privacy & Security**):

- **Screen Recording:** to see the screen
- **Accessibility:** to move the mouse, click and type
- **Microphone:** only for voice input

## Development

```sh
cargo test       # includes streaming tests against a local fake server
cargo clippy
RUST_LOG=open_skydive=debug cargo run
```

Source layout: `capture.rs` (screen stream), `agent.rs` (the agent loop), `llm/` (model clients), `tools.rs` (tool definitions), `guard.rs` (action safety checks), `control.rs` (mouse and keyboard), `voice.rs` (microphone input), `ui/` (bar, panel and overlay).

## Limitations

- Built and tested on macOS only.
- Speech is transcribed phrase by phrase, so the agent reacts after each pause.
- Results depend heavily on the model. Smaller local models handle simple tasks; larger models are more reliable.
- Safety checks are a safety net, not a guarantee. Watch the agent, especially at first.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

---

Open Skydive is an independent open-source project. It is not affiliated with or endorsed by OpenAI and shares no code or assets with any OpenAI product.
