// Renders the phone screenshots in docs/ from the real phone page (src/phone.html).
//
// The Mac screen in them is docs/src/phone-desktop.html, a made-up desktop: no
// real screen is captured. The page gets a stand-in WebSocket and is fed the
// same messages the app sends (a 01 JPEG frame and {"t":"state"} JSON), so what
// you see is the page exactly as it draws them.
//
//   node scripts/render-phone-shots.mjs        # needs Google Chrome; Node 22+
//
// Writes docs/phone-call.png, docs/phone-review.png, docs/phone-control.png
// and docs/phone.png (the three side by side, from docs/src/phone-strip.html).

import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const docs = join(root, "docs");
const CHROME = process.env.CHROME || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const PORT = 9341;
const sleep = ms => new Promise(r => setTimeout(r, ms));

const profile = mkdtempSync(join(tmpdir(), "phone-shots-"));
const chrome = spawn(CHROME, ["--headless=new", `--remote-debugging-port=${PORT}`, `--user-data-dir=${profile}`,
  "--hide-scrollbars", "--force-color-profile=srgb", "about:blank"], { stdio: "ignore" });

async function connect() {
  let targets = [];
  for (let i = 0; i < 50 && !targets.length; i++) {
    try { targets = (await (await fetch(`http://127.0.0.1:${PORT}/json`)).json()).filter(t => t.type === "page"); } catch {}
    if (!targets.length) await sleep(200);
  }
  if (!targets.length) throw new Error("Chrome did not start");
  const ws = new WebSocket(targets[0].webSocketDebuggerUrl);
  await new Promise(r => (ws.onopen = r));
  let id = 0;
  const waiting = new Map();
  ws.onmessage = e => { const m = JSON.parse(e.data); if (waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); } };
  const cdp = (method, params = {}) => new Promise((ok, fail) => {
    const i = ++id;
    waiting.set(i, m => (m.error ? fail(new Error(`${method}: ${m.error.message}`)) : ok(m.result)));
    ws.send(JSON.stringify({ id: i, method, params }));
  });
  const js = async expr => {
    const r = await cdp("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  };
  const shot = async (format, quality) => Buffer.from((await cdp("Page.captureScreenshot", { format, quality })).data, "base64");
  return { cdp, js, shot };
}

try {
  const { cdp, js, shot } = await connect();
  await cdp("Page.enable");

  // 1. The Mac screen: the made-up desktop, 1920 px wide like the phone's sharp copy.
  await cdp("Emulation.setDeviceMetricsOverride", { width: 1470, height: 956, deviceScaleFactor: 1920 / 1470, mobile: false });
  await cdp("Page.navigate", { url: pathToFileURL(join(docs, "src", "phone-desktop.html")).href });
  await sleep(1200);
  const frame = await shot("jpeg", 82);

  // 2. The phone page, on a 390 × 844 pt phone, with a stand-in socket.
  await cdp("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
  await cdp("Page.addScriptToEvaluateOnNewDocument", { source: `
    window.WebSocket = class { constructor() { this.readyState = 1; setTimeout(() => this.onopen && this.onopen(), 30); }
      send() {} close() {} };` });
  await cdp("Page.navigate", { url: pathToFileURL(join(root, "src", "phone.html")).href + "?k=demo" });
  await sleep(1200);
  await js(`(() => { const b = Uint8Array.from(atob(${JSON.stringify(frame.toString("base64"))}), c => c.charCodeAt(0));
    const m = new Uint8Array(b.length + 1); m[0] = 1; m.set(b, 1); showFrame(m.buffer); })()`);

  const ask = { k: "user", x: "Send the edited sunset photo to the design channel" };
  const state = extra => js(`onText(${JSON.stringify({ t: "state", status: "Working", working: true, live: false,
    phone_call: false, lid_ok: true, mic_in: 0, voice_out: 0, review: null, screen_age: 0, ...extra })})`);

  // In a call: the agent talks while it works in the chat app.
  await state({ live: true, phone_call: true, status: "Live call", feed: [
    { k: "system", x: "Call started from your phone" }, ask,
    { k: "action", x: "Attached sunset-edit.png in #design" },
    { k: "assistant", x: "The photo is attached in #design. I'm writing the message now." }] });
  await js(`inCall = true; document.body.classList.add("calling"); placeholder(); voiceLevel = 0.55;
    window.__talk = setInterval(() => { voiceUntil = performance.now() + 60000; }, 50);`);
  await sleep(900);
  writeFileSync(join(docs, "phone-call.png"), await shot("png"));

  // A review: the send waits for Approve / Cancel on the phone.
  await js(`clearInterval(window.__talk); voiceUntil = 0; voiceLevel = 0; inCall = false;
    document.body.classList.remove("calling"); placeholder();`);
  await state({ status: "Waiting for you", review: { what: "Send the message to #design", why: "It posts where the whole team will see it." },
    feed: [ask, { k: "action", x: "Attached sunset-edit.png" }, { k: "action", x: "Typed “Here's the edited photo”" },
      { k: "assistant", x: "Ready to send. Approve on your phone and I'll post it." }] });
  await sleep(500);
  writeFileSync(join(docs, "phone-review.png"), await shot("png"));

  // Control: taps click on the Mac, the box types on it, keys for the rest.
  await state({ status: "Ready", working: false, feed: [ask, { k: "assistant", x: "Sent to #design." }] });
  await js(`setControl(true); (() => { const t = document.getElementById("text"); t.value = "Thanks Maya!"; t.dispatchEvent(new Event("input")); })();`);
  await sleep(500);
  writeFileSync(join(docs, "phone-control.png"), await shot("png"));

  // The three side by side, for the README and the site.
  await cdp("Emulation.setDeviceMetricsOverride", { width: 1500, height: 1010, deviceScaleFactor: 1.5, mobile: false });
  await cdp("Page.navigate", { url: pathToFileURL(join(docs, "src", "phone-strip.html")).href });
  await sleep(1500);
  writeFileSync(join(docs, "phone.png"), await shot("png"));
  console.log("wrote docs/phone-call.png, docs/phone-review.png, docs/phone-control.png, docs/phone.png");
} finally {
  const exited = new Promise(r => chrome.once("exit", r));
  chrome.kill();
  await exited;
  rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
