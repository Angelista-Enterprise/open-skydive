# Your Mac on your phone

Open Skydive serves a page for your phone. Open it from anywhere and you get:

- **Your Mac's screen, live.** Tap it for full screen, then pinch or double-tap to zoom in and read.
- **A live call with the agent.** Talk through the phone's microphone and hear the agent through its speaker, with captions. It sees the screen and acts while you talk.
- **A chat box.** Type a task and send it. During a call, what you type goes into the call.
- **Control.** Tap the hand, then tap the screen to click on the Mac, type into the Mac, or press keys such as Return, Esc or ⌘Tab.
- **The Mac's sound.** Songs and videos playing on the Mac play on the phone.
- **The lid can stay closed.** The Mac keeps working, and the phone keeps showing its desktop.

It is one web page and needs no app: add it to your Home Screen and it opens like one. To send tasks through a chat app instead, see [Telegram](#telegram) below.

## Set it up (once)

1. **Install [Tailscale](https://tailscale.com/download) on the Mac and on the phone**, and sign in to the same account on both. Tailscale is a private network between your own devices. It works from anywhere, not only on your Wi-Fi, and it gives the page the HTTPS link that phones require before they allow the microphone.
2. **In Open Skydive, open Settings › Phone** and turn on *Show this Mac's screen on my phone, with a live call*. Click **Save**. It is off again when the app closes: a file that any program can write must not open your screen.
3. **Once, in Terminal:**

   ```sh
   tailscale serve --bg 8787
   ```

   This makes the page reachable at `https://<your-mac>.<tailnet>.ts.net`, for your own devices only. It stays on across restarts.
4. **Scan the QR code in Settings › Phone** with the phone's camera, then **Share › Add to Home Screen** in Safari.

### Who can open it

Settings › Phone › *Who can open it* has three choices:

| Choice | The link | Who gets in |
|---|---|---|
| **Tailscale sign-in** (default) | `https://<your-mac>.<tailnet>.ts.net/`, no key | A phone signed in to Tailscale with the **same account as the Mac**. Anyone else needs the key link (**Copy key link**). |
| **Sign-in and key** | `…ts.net/?k=<key>` | The key link, always; and through Tailscale it must also be the Mac's own account. Someone else's account is turned away even with the key. |
| **Key only** | `…ts.net/?k=<key>` | Anyone with the key link (how it worked before). |

With sign-in, the QR code and the home-screen icon keep working with no key in them. A phone that isn't signed in, or uses a different account, gets a page that asks it to sign in to Tailscale and reload.

How it knows: `tailscale serve` tells the app which Tailscale account each visitor is signed in to (the `Tailscale-User-Login` header) and removes any copy of that header a visitor sends. The app believes it only on connections from the Mac itself, which is where `serve` connects from, and compares it with the account `tailscale status` reports for this Mac. Devices with a tag, people you shared the Mac with, and Funnel visitors don't match, so they need the key.

The key is a secret: anyone who has the key link and can reach the Mac can see your screen and click on it, so keep it to yourself. **New key** in Settings makes a fresh one, and links with the old key stop working.

**Without Tailscale:** *Also on this Wi-Fi without Tailscale* serves the page on your local network as plain HTTP. The screen, chat and control work, but phones won't allow the microphone without HTTPS, so there are no calls. Anyone on the same Wi-Fi can read the traffic.

## Using the page

**One page at a time.** The page you open last is the one connected; the one before it stops and shows *Open on another page or phone* with a **Use here** button, which takes the Mac back. A replaced page never reconnects by itself, so an old tab or home-screen icon can't push the current page off.

**The screen.** The tag shows *Live*, or *Still for N s* when nothing has changed for a while. The buttons in the corner:

| Button | Does |
|---|---|
| 🔊 | Plays the Mac's sound on the phone. Tap it again to stop. |
| ✋ | Control: your taps click on the Mac (shown in full screen). |
| ⤢ | Full screen. Turn the phone sideways for the biggest picture. |

In full screen, pinch to zoom, drag to move around, and double-tap a spot to zoom in on it (double-tap again to zoom back out). With ✋ on, a tap clicks the spot you tapped, at any zoom.

While a phone is watching, the app sends it a sharper picture (1920 pixels wide) than the one the model sees, so small text can be read once zoomed in. In private mode the phone gets the masked picture the model gets, not the sharp one.

**The chat.** Type in the box and tap the arrow, or the keyboard's Send key. Outside a call this starts a task. With ✋ on (outside a call), the text is typed on the Mac instead, and the key row below the screen sends Return, Backspace, Tab, Esc, ⌘A, ⌘C, ⌘V, ⌘Tab and scrolls.

**The call.** Tap the green button and allow the microphone. The orb grows with whoever is talking, and the captions show the last thing said.

- **Mute**, **End**, **Control** (✋) and **Stop task** sit under the orb. The text box stays above them: what you type there goes into the call.
- **Cutting in.** While the agent talks, its voice comes out of the phone's speaker and back into the phone's microphone. Sent on, that echo would make the agent think it had been interrupted, and it would stop mid-sentence. So the phone's microphone is held back while the agent's voice plays, plus about 0.6 s after it ends. **Tap the orb** to cut the agent off; it stops at once and listens.
- **Headphones** (AirPods or wired) keep the agent's voice out of the microphone and make the call clearer.

**Reviews.** Before a sensitive step (sending a message, a purchase, a permanent delete), a card shows what waits, and you can **Cancel** it. You approve it on the Mac. For a task started from the phone, other reviews wait for your answer rather than counting down, since you may not be looking.

**Guide mode** (Settings › Behavior) is skipped while a phone is connected. Guide mode circles each step for you to do at the Mac; from the phone there is no one at the Mac to do it, so the agent does the steps itself.

## The lid closed

A closed lid normally puts a Mac to sleep, whatever any app does. Two things keep it working:

1. **Settings › Behavior › Keep working with the lid closed** turns system sleep off (`pmset -a disablesleep 1`). macOS asks for your admin password. The Mac then doesn't sleep at all, even closed in a bag, until you turn this off, so keep it on power. If this is off, the phone page says so.
2. **A virtual display.** With the lid closed and no monitor plugged in, macOS has no screen left to draw on. So when the lid closes while a phone is connected (or a task or call is running), the app adds a display in software the size of the built-in one and hands it the desktop: the built-in screen mirrors it, so every window moves onto it at the same size, along with the menu bar and the Dock. The phone and the agent follow it. When the lid opens, everything moves back.

The display change is made so that macOS undoes it if the app quits or crashes, so the built-in screen can't be left mirroring a display that no longer exists. The virtual display uses a private macOS API (`CGVirtualDisplay`, as DeskPad and BetterDisplay do). If a future macOS removes it, the log says so, and an HDMI dummy plug does the same job.

**The lock screen.** If the Mac locks when its display turns off (System Settings › Lock Screen), the phone will show the lock screen after that delay, and the agent can't get past it. Set the delay to what you are comfortable with.

## The Mac's sound

Tap 🔊 on the screen card. The Mac's sound (any app) is captured with ScreenCaptureKit and streamed as 48 kHz mono, about 100 KB a second. It uses the Screen Recording permission the app already has.

- The agent's own voice is left out: it reaches the phone on its own path, and would otherwise play twice.
- The Mac's speakers keep playing. Turn the Mac's volume down if you want the sound only on the phone.
- The page asks iOS to play even when the ringer switch is on silent. After reloading the page, tap anywhere once before sound plays (iOS starts audio only after a tap).
- During a call, music from the phone's speaker reaches its microphone and the agent may hear it. Use headphones.

## Privacy and security

- **Off by default.** Nothing listens until you turn the page on in Settings.
- **Not public.** The page listens on `127.0.0.1`, and `tailscale serve` passes it on to your tailnet only: `tailscale serve status` says *(tailnet only)*. A device that isn't signed in to your Tailscale network can't reach the address at all. Only `tailscale funnel` would publish it to the internet; don't run it for this port (and if you did, visitors would still need the key, since Funnel names no account).
- **Your Tailscale account, or a secret key.** By default the page opens for a phone signed in to the Mac's own Tailscale account, and otherwise only with the secret key in the link (see [Who can open it](#who-can-open-it)). Anything else gets a 403 and is logged. **New key** revokes the old one.
- **What travels:** screen pictures, your microphone and the agent's voice between the Mac and the phone, end-to-end encrypted by Tailscale. During a call, the microphone audio and screen frames also go to the realtime model's provider, as in any live call.
- **Private mode** (Settings › Privacy) applies to the phone too: other apps' windows are blacked out.

## Telegram

To send tasks through a chat app instead of the page, turn on *Take tasks from my phone through Telegram* in Settings › Phone with a bot token from @BotFather, then send the bot the pairing code shown there. Text or voice-note a task; the bot replies with its steps, its answers and a screenshot when it's done, and lets you cancel a sensitive step; you approve it on the Mac. It is off again when the app closes. Commands: `/screen`, `/status`, `/stop`, `/new`. Only the paired chat is obeyed, and messages older than two minutes are not run. Messages and screenshots go through Telegram's servers. Voice notes need `ffmpeg`.

## When something is wrong

| You see | What to do |
|---|---|
| "Sign in to Tailscale on this phone" | Open the Tailscale app on the phone, sign in with the Mac's account and turn it on, then tap **Reload**. Or use the key link (**Copy key link** in Settings). |
| "This phone uses another Tailscale account" | Switch the Tailscale app on the phone to the Mac's account, or use the key link. |
| "This link needs its key" | The key is missing, wrong or old. Click **Save** in Settings, then scan the QR code again. |
| "Server can't be found" | The phone isn't on your tailnet: open Tailscale on the phone and turn it on. |
| 502 Bad Gateway | The phone page is off in Settings, or Open Skydive isn't running. |
| The link in Settings starts with `http://127.0.0.1` | Tailscale isn't answering. Start it; the link switches to the Tailscale one within 15 s. |
| "The call needs the HTTPS link" | You opened the local link. Use the `https://…ts.net` one. |
| *Open on another page or phone* | Another page took over (the newest one wins). Tap **Use here** to take it back, or close this page. |
| The status flips between *Reconnecting…* and *Ready* | Two pages opened before this version are fighting. Reload the one you want: it takes over and the other is turned away. |
| The agent's voice stops early | Tap the orb to cut in on purpose; for clearer calls, use headphones. |
| No sound from the Mac | Tap 🔊, then tap anywhere once. |
| The screen freezes when the lid closes | Turn on *Keep working with the lid closed*, and keep the phone connected while closing the lid. |

**The log.** The app writes a log when started with its output redirected:

```sh
open -a "Open Skydive" --stdout ~/Library/Logs/OpenSkydive/open-skydive.log \
  --stderr ~/Library/Logs/OpenSkydive/open-skydive.log --env RUST_LOG=open_skydive=info
```

Lines worth looking for:

- `phone: call audio: N microphone chunks in (M held back as echo), K voice chunks out`, every 5 s during a call;
- `awake: lid closed, desktop moved to a virtual display`, followed by the state of every display;
- `live feed: the main display changed, following it`;
- `phone: sending the Mac's sound`;
- `phone: Tailscale name …`.

Two test aids help with displays:

- `open-skydive --display-probe [SECONDS]` prints the lid state, the displays and what a capture returns every 2 s (close the lid while it runs).
- `open-skydive --takeover-probe [DIR]` hands the desktop to a virtual display with the lid open, then back, and saves what capture saw in `DIR`. Run it through the app (`open -a "Open Skydive" --args --takeover-probe DIR`) so it has the Screen Recording permission.

## How it works

| File | Part |
|---|---|
| `src/phone.rs` | The page server and the WebSocket session: frames, state, the call's audio, the commands. |
| `src/phone.html` | The page (built into the app). |
| `src/macsound.rs` | The Mac's sound through ScreenCaptureKit. |
| `src/vdisplay.rs` | The virtual display and the desktop handover. |
| `src/awake.rs` | Keeping the Mac awake; watching the lid. |
| `src/capture.rs` | The live feed, which follows the main display; the phone's sharp copy. |
| `src/telegram.rs` | The Telegram bot. |

The page and the Mac talk over one WebSocket (`/ws`, with `?k=<key>` when the link has one, and `take=1` when the page was just opened or **Use here** was tapped):

- **To the phone:**
  - binary `01` + JPEG: a screen picture, at most 6 a second and only when the screen changed;
  - binary `02` + sample rate (u32, little-endian) + PCM16 mono: the agent's voice;
  - binary `03` + sample rate + PCM16 mono: the Mac's sound;
  - text JSON `{"t":"state",…}` (status, review, chat, call state) four times a second when it changes, `{"t":"flush"}` (drop the queued voice), `{"t":"note","text"}`.
- **From the phone:**
  - binary `02` + PCM16 mono at 16 kHz: the microphone;
  - text JSON: `{"t":"task","text"}`, `stop`, `approve`, `cancel`, `{"t":"call","on"}`, `{"t":"interrupt"}`, `{"t":"sound","on"}`, `{"t":"tap","x","y"}` (0..1 of the picture), `{"t":"scroll","dy"}`, `{"t":"type","text"}`, `{"t":"key","text"}`.

One page at a time: a page asking to take over replaces the current one, which is closed with code `4000` and waits for **Use here** instead of reconnecting. A connection without `take=1` that arrives within 3 s of a replacement while another page is on is the replaced page coming back by itself, and is closed with `4000` too (each try restarts the 3 s). With no page on, any page gets in. Taps, scrolls and typing from the phone are your input, so the agent pauses for them as it does when you move the real mouse.
