# Open Skydive from your phone (design)

Status: proposal. Nothing here is built yet.

## The idea

Your laptop is closed, or its screen is dark, at home or in your bag. From your phone you:

1. **see the whole desktop live**, even with the lid closed;
2. **call the agent** and talk to it, the way a live call works at the Mac today, and it does the task while you watch;
3. **chat with it** in a chat box, either in an app you already have (Telegram) or in a page the Mac serves;
4. **step in**: approve or cancel a risky step, stop it, or tap and type on the screen yourself.

Setup should take one QR scan, with no account and no server of ours.

## What already exists

Most of the pieces are in the app today. The phone needs a new door into them.

| Need | Already there |
|---|---|
| Hand the agent a task, ask for status, stop it, take a screenshot | `bridge.rs`: `run_task`, `status`, `stop`, `observe` (a JSON request handler behind a Unix socket) |
| A live screen feed, already JPEG | `capture.rs`: `LiveFeed` (only runs while a session is active) |
| A live voice call with a realtime model | `realtime` and `voice.rs`, the live calls in `docs/live-calls.md` |
| Keep running with the lid closed | `awake.rs`: `caffeinate` while working, plus the opt-in `pmset disablesleep` switch |
| Pause before risky actions | `guard.rs` `Review`, and `Status::Review` in `shared.rs` |
| Your input always wins | `watch.rs`: takeover (the agent pauses when you move the mouse) |
| Hide other apps from what's sent out | Private mode, `capture::private::mask` |

## Three ways to reach the phone

These are layers. Each one builds on the one before.

### 1. Telegram bot: chat from anywhere (first to build)

The Mac runs a Telegram bot through long polling. It makes outbound HTTPS calls only, so it needs no open port, no shared Wi-Fi and no VPN. It works from anywhere the phone and the Mac both have internet.

- Text the bot a task; it replies in the chat with what it is doing (the same feed lines as `status`).
- Send a **voice note**; the Mac transcribes it with the speech path it already has and runs it as a task.
- `/screen` sends a screenshot. While a task runs, the bot sends one after each step, edited in place so the chat doesn't flood.
- Risky steps arrive as a message with **Approve / Cancel** buttons (Telegram inline keyboard). That is the `Review` pause, answered from the phone.
- `/stop` and `/pause` do what they say.
- You get notifications for free: "Done: applied to Acme", "Needs you: CAPTCHA".

Pairing: in Settings you paste a bot token from @BotFather. The app shows a QR code that opens `t.me/<bot>?start=<one-time code>`. The first chat that sends that code becomes the **only** chat the bot obeys, and every other chat is ignored.

The catch: screenshots and messages pass through Telegram's servers. Private mode is on by default for frames sent this way, and the settings switch says plainly that frames go through Telegram. Telegram bots can't take part in live voice calls, which is why layer 2 exists.

### 2. Phone page on your network: live screen and live call

The Mac serves a small web app (PWA) on the local network. You open it in Safari or Chrome and add it to the home screen. No App Store is involved, and it works on iPhone and Android.

- **Live screen:** JPEG frames from `LiveFeed` over a WebSocket, about 5–8 fps at 1280 wide, sent only when the screen changes. Later this can be H.264 (VideoToolbox) or WebRTC if JPEG proves too heavy.
- **Live call:** the phone's microphone streams to the Mac over the same WebSocket and feeds the existing realtime session through `mic_tap`. The model's voice plays back on the phone. This is the live call you have now, with the phone as microphone and speaker.
- **Chat box:** the feed (what you said, what it is doing, its answers) appears as a chat under the screen, with a text box to type tasks.
- **Controls:** Stop, Pause/Resume, Approve/Cancel on reviews.
- **Your hands:** a tap on the screen view clicks that point, a two-finger drag scrolls, and a keyboard button types. Phone input counts as a takeover, so the agent pauses exactly as it does when you move the real mouse.

Plumbing: `tungstenite` is already a dependency and can serve WebSockets. Add a small HTTP listener for the page itself, with the HTML embedded in the binary (`include_str!`). The Mac advertises itself on the LAN (`_skydive._tcp` over Bonjour) so the page finds it again after an IP change.

### 3. Away from home

- **No Wi-Fi around:** turn on your phone's hotspot and let the laptop join it. The phone and the Mac are then on their own small network, and layer 2 works as is. This is the "one network we stay connected on" idea, and it needs no code.
- **Different networks (home Mac, you outside):** Tailscale on both devices gives a private network across the internet, and the layer 2 page works over it. It needs no relay server, and the traffic is encrypted end to end.
- **Our own relay server:** not planned. It means hosting, accounts, and someone else's screen passing through our machine.

## Seeing the desktop with the lid closed

This is the hardest part, and it needs a spike before anything is promised.

- **Lid open, screen dark** ("curtain"): keep the display awake (`caffeinate -d`, already done) and set the brightness to zero. The laptop looks off, but the desktop is still drawn, so capture and clicks work. This should work today.
- **Lid closed, no external monitor:** macOS turns the built-in panel off, and as far as macOS knows, no display remains. That leaves nothing to capture, and windows may move. `pmset disablesleep` keeps the Mac running but doesn't bring a display back. Two fixes:
  - **Virtual display:** create a headless display in software (`CGVirtualDisplay`, the private API that DeskPad and BetterDisplay use). The desktop lives on it with the lid closed, and we capture that. It needs no hardware, but it relies on a private API that can break with macOS updates.
  - **HDMI dummy plug:** an adapter that costs a few dollars and makes the Mac believe a monitor is attached. It is certain to work and needs no code. Document it as the fallback.
- **Lock screen:** if the Mac locks when the lid closes or the display sleeps, the agent is stuck at the login screen, and the phone just shows it. We won't bypass the lock. Setup tells you to set "Require password after screen is off" to a time you are comfortable with, and makes clear what that costs (below).

Spike checklist (run on this Mac before building the rest):
1. Brightness at 0 with `caffeinate -d`: does `LiveFeed` still get frames, and do clicks land?
2. Lid closed with `disablesleep 1`: what do `primary_monitor()` and `capture_image()` return?
3. Lid closed with a `CGVirtualDisplay` created: do capture and the Accessibility clicks in `ax.rs` work on it?
4. Lid closed with a dummy plug: same questions.

## Safety

This is remote control of your whole computer, so the bar is high.

- **Off by default.** Each layer has its own switch, like "Let other apps use Open Skydive".
- **Pairing only from the Mac.** A QR code on the Mac's screen holds a one-time code and the Mac's key fingerprint. Paired devices are listed in Settings and can be removed one by one.
- **Encryption.** Telegram is covered by Telegram. On the LAN, a page served over plain HTTP could be swapped by anyone else on the Wi-Fi, which matters on café Wi-Fi. Options: (a) HTTPS with a self-signed certificate that the QR pins; iOS warns about it once. (b) Recommend the hotspot or Tailscale whenever you are off your home Wi-Fi. (c) A native app later that pins the key properly. This needs a decision (see below).
- **Same guards as at the Mac.** `guard.rs` still blocks and reviews. Reviews wait for your answer on the phone instead of timing out into "do it", and every remote command shows in the feed ("From phone: …").
- **Someone at the laptop.** With the screen dark and unlocked, anyone who opens it gets your session. If local keyboard or mouse input appears while you are remote, the agent pauses, the phone gets an alert, and an optional switch locks the Mac at once.
- **Private mode** applies to frames sent to the phone.

## Build order

| Phase | What | Rough size |
|---|---|---|
| 0 | Lid-closed spike (the checklist above) | 1 day |
| 1 | Telegram bot: text and voice-note tasks, step screenshots, Approve/Cancel, /stop, pairing | 2–3 days |
| 2 | LAN page: live screen, chat box, stop, review buttons, QR pairing | 3–4 days |
| 3 | Live call from the phone (mic up, voice down) and tap/type control | 3–4 days |
| 4 | Lid-closed virtual display (if the spike says yes), local-input alert and lock | 2–3 days |
| 5 | Native iPhone app (push, key pinning, background audio) | later |

## Decisions needed

1. **Telegram first?** It is the fastest way to talk to the agent from anywhere, at the cost of screenshots passing through Telegram. WhatsApp's business API needs a Meta business account, which is too heavy. Discord or Slack bots would follow the same pattern.
2. **Lid closed: virtual display, dummy plug, or both?**
3. **LAN encryption:** a self-signed certificate with one warning, or Tailscale/hotspot only until a native app exists?
4. **Phone typing a task during a live call:** should it join the call (as a phrase), or wait until the call ends, as `bridge.rs` makes other apps wait today?
