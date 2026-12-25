# Everything it does

The [README](../README.md) shows the main features. This page lists the rest, grouped by what they are for. Live calls have their own guide, [live-calls.md](live-calls.md), and so does the phone, [phone.md](phone.md).

## Clicking and typing

- **Every click is checked.** Each click names its target, and macOS Accessibility checks the point before the mouse moves. See [Checked clicks](live-calls.md#checked-clicks).
- **Unsure clicks go to a decision model.** With a [TypeSafe Jev](https://docs.typesafe.ai/introduction) key, a click the name rules are unsure of is settled in about 0.1 s: Jev picks the element meant, or finds the target on the screenshot when nothing there can be read. Recommended for the best accuracy. See [the decision model](live-calls.md#optional-a-decision-model-jev-for-unsure-clicks-and-done).
- **Aim check.** On a screen with no names to check against (such as a chess board), the model's aim is checked once first. See [The aim check](live-calls.md#the-aim-check).
- **Keeps your mouse.** A button or link that the click check confirms is pressed through Accessibility, so the pointer doesn't move (about 2 ms). Anything else, such as a text field, a canvas, a double or right click, or a second click on the same element, uses the pointer. Turn it off in Settings › Behavior.
- **Keys go to your app, not ours.** You type requests into Open Skydive, so it is often the app in front. Before any key or text (from the model or an instant command), the app you were in before comes back to the front. If it can't, nothing is typed and the model is told why.
- **Instant commands.** Short phrases run at once, with no model call: "scroll down" (or "a little", "a page", "3 times"), "page up", "open Slack" (an installed app, matched by name), "press cmd shift t", "open github.com" (a web address with a real domain), "click" / "double click" / "right click" (at the pointer), "type Hello there", "next tab", "previous tab", "zoom in", "undo", and in a browser "go back", "reload", "new tab", "close tab", "reopen closed tab", "address bar", "find" and "scroll to the top". After one, "again", "more" and "a little more" repeat it for 15 s. Anything longer, such as "scroll down to the comments", goes to the model. They don't run during a live call, where the model is already acting.

## When a call gets stuck

- **Advisor.** A stronger model is asked when the call is stuck. See [the advisor](live-calls.md#when-it-is-stuck-the-advisor).
- **Done is checked.** With the decision model, a `done` after a click that couldn't be confirmed, or one that changed nothing, waits for a look at the screen.
- **Lessons.** Past mistakes go into the next call's prompt. See [Learning from its mistakes](live-calls.md#learning-from-its-mistakes).

## Ways in

- **From your phone.** Turn on Settings › Phone, run `tailscale serve --bg 8787` once, and scan the QR code. The page shows your screen live (full screen, pinch to zoom), takes a voice call through the phone's microphone and speaker, has a chat box, clicks where you tap, and plays the Mac's sound. It works from anywhere over [Tailscale](https://tailscale.com), and with the lid closed. It is off each time the app starts. You can cancel a sensitive step on the phone, and approve it only on the Mac. See [phone.md](phone.md).
- **Telegram.** In the same section, pair a bot from @BotFather to text or voice-note tasks from anywhere. The bot answers with its steps, its replies and a screenshot when it's done, and lets you cancel a sensitive action; you approve it on the Mac. It is off each time the app starts. `/screen`, `/status`, `/stop`, `/new`. Only the paired chat is obeyed, and messages older than two minutes are not run. Messages and screenshots go through Telegram's servers; private mode applies. Voice notes need `ffmpeg`.
- **MCP server.** Other agents (Claude Code, Cursor) can give it tasks and see the screen with `open-skydive --mcp`, once turned on in Settings. See [mcp-server.md](mcp-server.md).
- **Guide mode.** Turn it on in Settings › Behavior to learn a task. Each step is circled on screen and said in one line, and you do it; nothing is clicked, typed or opened. It is skipped while a phone is connected, since no one is at the Mac to do the steps.

## Staying awake

- The Mac doesn't sleep while it works. An opt-in switch keeps it working with the lid closed; then, with no monitor plugged in, the desktop moves to a virtual display so it can still be seen and clicked. See [The lid closed](phone.md#the-lid-closed).

## Privacy and safety

- **Private mode.** In Settings › Privacy. Models see only the app in front and the menu bar; other apps' windows are blacked out in every frame sent out.
- **Links open only on the web.** `open_url` opens http, https and mailto links only. `file:`, `ssh:`, `smb:`, `javascript:` and other apps' schemes are refused, as are hosts with `user@` in them (`https://bank.com@evil.io`), so a page can't talk the model into launching another program.
- **Keys stay out of errors.** When a provider echoes a request back in an error (a `?key=` query, an `Authorization` header, a raw key), the app shows and logs `[redacted]` in its place. This covers every key it loaded and common token shapes (`sk-…`, `AIza…`, `Bearer …`, `user:pass@` in URLs).
- **Wait for your OK before it sends, posts, pays or deletes.** Clicking Send, Post, Buy, Delete and the like waits until you press Approve on the Mac. A spoken yes, the phone and the config file cannot approve it; a no counts from everywhere. The check reads the button the click really lands on, not only what the model calls it. Pressing Return in a message box, ⌘Return in any text box, and Reply, Comment or Share after it typed something count too; search and address bars don't.
- **Review before other risky steps.** Typing into a password, card-number, security-code or one-time-code field, judged from the field in focus, not from what the model says, pauses with a countdown. Destructive commands are blocked.
