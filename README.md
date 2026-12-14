# Open Skydive

Open Skydive turns what you type or say into actions on your computer. It watches a live feed of your screen, moves the mouse, clicks and types, and draws on the screen to show you what it is doing. It often starts while you are still talking.

It is open source, written in Rust, and works with any model: Hermes, Qwen-VL, Llama, GPT, Claude, Gemini, or anything else behind an OpenAI-compatible or Anthropic API, including models running on your own Mac.

> Open Skydive is an independent open-source project. It is not affiliated with, endorsed by, or connected to OpenAI. It was inspired by the public description of OpenAI's Skydive and shares no code, artwork or assets with it.

![The Open Skydive bar during a task](docs/bar.png)

## What it does

| | |
|---|---|
| **Words to actions** | Type into the bar or click the mic and talk. It clicks, types, scrolls, drags, presses shortcuts, and opens apps and links. |
| **Live screen feed** | A continuous capture stream (10 fps by default), not a screenshot loop. Each turn gets the newest frames plus the ones since the last turn, and it waits for the screen to settle after every action. |
| **Starts while you talk** | With early start on, speech is cut into phrases at each pause and sent as it arrives. The agent begins on the first phrase and folds later ones in as corrections. |
| **Low latency** | Model replies stream, and each tool call runs the moment it is complete, while the model is still writing the rest. |
| **On-screen overlay** | Circles, boxes, arrows, freehand paths, a spotlight and text labels, drawn over every app. Ask to be shown where to click instead of having it done for you. |
| **Your input wins** | Move the mouse and it pauses at once. Resume or stop from the bar. |
| **Review before anything final** | Sending messages, emptying the trash, permanent deletes, `sudo`, force pushes and similar actions get a countdown (3 seconds by default) with Cancel and Continue. A few destructive patterns are blocked outright. |
| **Three ways to stop** | The stop button, Escape twice, or the same shortcut that starts it. |
| **Speed tiers** | Default, and Fastest: smaller frames, one frame per turn, quicker settling, and an optional faster model. |
| **Customizable** | Overlay background, text and accent colors; mouse speed (slow, normal, fast, instant); review pause; hotkey. |
| **Weekly usage limit** | Optional cap on active hours per week, shown in settings. |
| **Private by default** | Images, video and audio are never written to disk. Only a text transcript is kept, and you can turn that off. |

## Quick start

You need macOS 12.3 or later and Rust 1.85 or later (`rustup`).

```sh
git clone <this repo> open-skydive && cd open-skydive
cargo run --release -- --demo      # look around the interface, no model needed
```

Then pick a model (see [Models](#models)) and run it:

```sh
cargo run --release
```

The bar appears at the bottom of the screen. Press **⌘⇧Space** from anywhere to summon it.

### Install as an app

```sh
scripts/bundle-macos.sh
cp -R "target/Open Skydive.app" /Applications/
```

The app has its own Dock icon and its own entries in System Settings, so it doesn't borrow your terminal's permissions.

### Permissions

macOS asks for these the first time they are needed. Grant them under **System Settings → Privacy & Security**:

- **Screen Recording**: to see the screen.
- **Accessibility**: to move the mouse, click and type.
- **Microphone**: only for voice.

If you run from a terminal, macOS grants these to the terminal app, not to Open Skydive.

## Models

The config file lives at `~/Library/Application Support/open-skydive/config.toml` (`open-skydive --config-path` prints it). It is created with defaults on first run. Ready-made configs are in [`examples/`](examples/):

| File | Setup |
|---|---|
| [`ollama-local.toml`](examples/ollama-local.toml) | Fully local with Ollama and Qwen3-VL. No keys. |
| [`hermes-with-eyes.toml`](examples/hermes-with-eyes.toml) | Hermes as the brain, a small vision model as its eyes. |
| [`openai.toml`](examples/openai.toml) | OpenAI, with a faster model for the Fastest tier. |
| [`anthropic.toml`](examples/anthropic.toml) | Anthropic Claude. |
| [`openrouter.toml`](examples/openrouter.toml) | Any model on OpenRouter. |
| [`lmstudio-vllm.toml`](examples/lmstudio-vllm.toml) | LM Studio, vLLM or llama.cpp's server. |
| [`local-whisper.toml`](examples/local-whisper.toml) | Voice through Groq or a local Whisper server. |

Copy one over your config, or paste in the sections you want. For a quick try without editing files, use environment variables:

```sh
OPEN_SKYDIVE_BASE_URL=https://openrouter.ai/api/v1 \
OPEN_SKYDIVE_MODEL=qwen/qwen3-vl-235b-a22b-instruct \
OPEN_SKYDIVE_API_KEY=$OPENROUTER_API_KEY \
cargo run --release
```

### How it works with any model

- **Two APIs.** `provider = "openai"` covers everything that speaks Chat Completions: OpenAI, Ollama, vLLM, llama.cpp, LM Studio, OpenRouter, Groq, Together, Nous Portal and Gemini's OpenAI endpoint. `provider = "anthropic"` uses the Messages API.
- **Two ways to call tools.** `tool_protocol = "native"` uses the server's function calling. `tool_protocol = "hermes"` describes the tools in the system prompt and reads `<tool_call>{...}</tool_call>` tags from plain text, the format Hermes models are trained on. That works with any model on any server. Tags are accepted in native mode too, and if a server rejects the `tools` parameter, Open Skydive switches to tags on its own.
- **Models that can't see.** Set `vision = false` and add an `[eyes]` model. Each turn the eyes model describes the screen with coordinates, and the text-only brain decides what to do. This is how Hermes drives the computer.
- **Coordinates.** `coordinate_space = "image"` for models that answer in pixels of the image they were sent (GPT, Claude). `"normalized1000"` for models that use a 0–1000 grid (Qwen-VL, UI-TARS).
- **Reasoning models.** `<think>` blocks and `reasoning_content` stream into the activity feed as thoughts.

### Voice

Voice uses any `/audio/transcriptions` endpoint: OpenAI, Groq, or a local Whisper server such as speaches. Set `speak_replies = true` to hear replies in the system voice. Turn voice off with `[voice] enabled = false`.

## Using it

| Action | How |
|---|---|
| Summon the bar, or stop | **⌘⇧Space** (change it with `[behavior] hotkey`) |
| Stop | The stop button, or **Esc Esc** |
| Take over | Move the mouse. Then press **Resume** or **Stop**. |
| Talk | Click the mic. Speak naturally; pauses send what you said so far. |
| Add to a running task | Type or say it. The newest instruction wins. |
| New session | **+** in the panel header |
| Settings | The sliders button in the bar |

Some things to try:

- "Open Safari and find the weather in Lisbon."
- "Show me where to add a layer mask." (it circles the button instead of clicking it)
- "Rename the screenshots on my desktop by date."
- "Reply to the last message from Sam saying I'll be ten minutes late." (pauses for review before sending)

## Configuration reference

```toml
[model]                # the model that decides what to do
provider = "openai"    # openai | anthropic
base_url = "http://localhost:11434/v1"
api_key_env = "OPENAI_API_KEY"   # or api_key = "..." directly
name = "qwen3-vl:8b"
vision = true          # false: send no images, use [eyes]
tool_protocol = "native"         # native | hermes
coordinate_space = "normalized1000"   # image | normalized1000
max_tokens = 1024
temperature = 0.2
timeout_secs = 120

# [fastest_model]      same fields, used on the Fastest tier
# [eyes]               same fields, describes the screen for text-only models

[voice]
enabled = true
base_url = "https://api.openai.com/v1"
model = "whisper-1"
early_start = true     # start on the first phrase
pause_seconds = 0.7    # silence that ends a phrase
silence_threshold = 0.012
speak_replies = false

[capture]
fps = 10
frames_per_turn = 2
image_width = 1280
jpeg_quality = 70

[behavior]
speed = "default"      # default | fastest
mouse_speed = "normal" # slow | normal | fast | instant
review_seconds = 3.0
max_turns = 200
hotkey = "cmd+shift+space"

[overlay]
background = "#0B1220E6"   # RRGGBB or RRGGBBAA
text = "#FFFFFF"
accent = "#3B82F6"
font_size = 18.0
annotation_seconds = 8.0

[usage]
weekly_limit_hours = 0.0   # 0 means no limit

[privacy]
save_transcripts = true
```

Overlay colors, mouse speed, speed tier, review pause and voice options can also be changed in the settings panel, which writes them back to this file.

## Architecture

```
 microphone ─▶ voice ──phrases──┐
 keyboard   ─▶ bar UI ──text────┤
                                ▼
 screen ─▶ capture (live feed) ─▶ agent ──stream──▶ model (any provider)
                                  │  ▲     tool calls, each as it finishes
                                  │  └──────────────────┘
                                  ├─▶ guard (allow / review / block)
                                  ├─▶ control (mouse, keys)
                                  └─▶ overlay (marks, captions, cursor)
 mouse/keys ─▶ watch (takeover, Esc Esc, hotkey) ─▶ stop / pause
```

| Module | Job |
|---|---|
| `capture.rs` | Continuous screen stream (`xcap`), JPEG encoding off the agent thread, frame history, settle detection. |
| `agent.rs` | The loop: build each turn from new speech or text and new frames, stream the reply, run calls as they arrive. |
| `llm/` | OpenAI-compatible and Anthropic streaming clients, the incremental Hermes tag parser. |
| `tools.rs` | The 15 tools and a forgiving parser for the many ways models phrase calls. |
| `guard.rs` | Safety checks on every action. |
| `control.rs` | Mouse and keyboard (`enigo`), with eased motion that stops the moment you take over. |
| `watch.rs` | Global input watcher: takeover, double Escape, hotkey. |
| `voice.rs` | Microphone, phrase cutting, ordered transcription. |
| `ui/` | The bar, the panel and the full-screen overlay (`egui`). |

## Limits, honestly

- Speech is transcribed phrase by phrase, not streamed as audio into the model, so it acts on what you said about one pause later.
- The model sees a few frames from the live stream per turn, not continuous video. How quickly it reacts depends mostly on the model. Local 7–8B models handle simple tasks; larger models are much more reliable.
- Review and blocking use patterns plus the model's own `sensitive` flag. They are a safety net, not a guarantee. Watch what it does, especially at first.
- Built and tested on macOS only. The code avoids macOS-only APIs outside `ui/macos.rs`, but Linux and Windows are untested.

## Development

```sh
cargo test       # includes streaming tests against a local fake server
cargo clippy
RUST_LOG=open_skydive=debug cargo run
OPEN_SKYDIVE_SNAPSHOT=/tmp/shots cargo run -- --demo   # saves PNGs of the UI
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
