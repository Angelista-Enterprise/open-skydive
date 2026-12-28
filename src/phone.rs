//! The phone page: this Mac's screen live on your phone, a live call with
//! the agent through the phone's microphone and speaker, and a chat box.
//!
//! The app serves one page and a WebSocket on 127.0.0.1 (and on the local
//! network if that is turned on). From anywhere, `tailscale serve` puts it
//! behind HTTPS on your tailnet; that HTTPS is what lets the phone's browser
//! use its microphone.
//!
//! Who gets in (Settings › Phone, `[phone] access`):
//! - `sign_in` (default): a phone signed in to the same Tailscale account as
//!   this Mac opens the plain link, no key. `tailscale serve` names the
//!   visitor in `Tailscale-User-Login` and drops any copy the visitor sent;
//!   the header is believed only on connections from this Mac itself (where
//!   `serve` connects from), never from the local network. Anyone else needs
//!   the secret key in the link (`?k=`), shown in Settings as a QR code.
//! - `sign_in_and_key`: the key always, and when Tailscale names the visitor,
//!   it must be this Mac's account.
//! - `key`: the key only.
//!
//! Anything else gets a 403 page that says what to do.
//!
//! On the socket:
//! - to the phone: binary `01` + JPEG (a screen frame); binary `02` + rate
//!   (u32 LE) + PCM16 mono (the model's voice); binary `03` + rate + PCM16
//!   mono (the Mac's own sound, while the page asks for it); text JSON `{"t":"state"…}`,
//!   `{"t":"flush"}` (drop queued voice: you talked over it), `{"t":"note"…}`.
//! - from the phone: binary `02` + PCM16 mono at 16 kHz (the microphone);
//!   JSON `{"t":"task","text"}`, `stop`, `approve`, `cancel`,
//!   `{"t":"call","on"}`, `{"t":"interrupt"}`, `{"t":"sound","on"}`, `{"t":"tap","x","y"}` (0..1 of the frame),
//!   `{"t":"scroll","dy"}`, `{"t":"type","text"}`, `{"t":"key","text"}`.
//!
//! One page at a time: a page that asks to take over (`?take=1`, sent when it
//! is opened or "Use here" is tapped) replaces the current one, which is
//! closed with code 4000 and waits for a tap; a replaced page that comes back
//! by itself is turned away (see `BOUNCE`).
//! The model's voice goes to the phone only during a call started there,
//! and taps, scrolls and typing are your input, so the agent pauses for them
//! as it does when you move the real mouse.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::agent::AgentCmd;
use crate::capture::LiveFeed;
use crate::config::PhoneAccess;
use crate::shared::{FeedKind, Shared, Status};

const PAGE: &str = include_str!("phone.html");
/// Screen frames a second sent to the phone, at most.
const FPS: f32 = 6.0;
/// How long audio takes to reach the phone's speaker, roughly.
const AUDIO_LATENCY: Duration = Duration::from_millis(150);
/// After the voice ends on the phone, how long its echo may still come back
/// up from the phone's microphone (the network delay both ways, and the room).
const PHONE_ECHO_TAIL: Duration = Duration::from_millis(600);
/// Microphone chunks dropped because they were the model's own voice.
static ECHO_HELD: AtomicU64 = AtomicU64::new(0);
/// Feed lines sent with each state.
const FEED_LINES: usize = 40;
/// Phone microphone rate.
const MIC_RATE: u32 = 16_000;

/// The newest phone page; older ones close.
static SESSION: AtomicU64 = AtomicU64::new(0);
/// Why a session ended when a newer page replaced it.
const TOOK_OVER: &str = "a newer phone page took over";
/// The WebSocket close code that tells a replaced page not to reconnect by
/// itself: two open pages would otherwise keep pushing each other off.
const TAKEN_OVER: u16 = 4000;
/// One page at a time. A page that comes back this soon after one was
/// replaced, without asking to take over (`?take=1`: a page just opened, or
/// "Use here" tapped), is the replaced page reconnecting on its own (pages
/// from before the close code reconnect regardless). It is turned away, and
/// each try starts the wait again, so it stays away while it keeps trying.
const BOUNCE: Duration = Duration::from_secs(3);
/// When a page was last replaced, or a replaced one last turned away.
static REPLACED_AT: Mutex<Option<Instant>> = Mutex::new(None);
static CONNECTED: AtomicBool = AtomicBool::new(false);
/// A live call started from the phone is on.
static PHONE_CALL: AtomicBool = AtomicBool::new(false);
static CALL_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// The current task came from the phone.
static PHONE_TASK: AtomicBool = AtomicBool::new(false);
/// Voice on its way to the phone.
static AUDIO: Mutex<Option<Sender<Out>>> = Mutex::new(None);
/// When the phone's speaker should be done with what it was sent.
static PLAY_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// What Settings shows.
static STATUS: Mutex<String> = Mutex::new(String::new());
/// Microphone audio from before the call was ready (up to `EARLY_MAX`).
static EARLY_MIC: Mutex<VecDeque<Vec<f32>>> = Mutex::new(VecDeque::new());
const EARLY_MAX: usize = MIC_RATE as usize * 5;
/// Call audio counters: microphone chunks in, voice chunks out.
static MIC_IN: AtomicU64 = AtomicU64::new(0);
static VOICE_OUT: AtomicU64 = AtomicU64::new(0);

enum Out {
    Audio(Vec<u8>),
    Flush,
}

/// The page wants the Mac's sound (its speaker button is on).
static SOUND_WANTED: AtomicBool = AtomicBool::new(false);

/// The Mac's sound as a phone message: 3, the rate (u32 LE), then 16-bit samples.
#[cfg(any(target_os = "macos", test))]
fn sound_message(samples: &[f32], rate: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(5 + samples.len() * 2);
    b.push(3);
    b.extend(rate.to_le_bytes());
    for s in samples {
        b.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    b
}

pub fn connected() -> bool {
    CONNECTED.load(SeqCst)
}

pub fn status() -> String {
    STATUS.lock().clone()
}

/// A review should wait for the phone instead of counting down.
pub fn hold_reviews() -> bool {
    PHONE_TASK.load(SeqCst) && connected()
}

/// Send the model's voice to the phone, if the call is the phone's.
/// Returns false to play it on the Mac instead.
pub fn play(pcm: &[i16], rate: u32) -> bool {
    if !PHONE_CALL.load(SeqCst) {
        return false;
    }
    let Some(tx) = AUDIO.lock().clone() else { return false };
    let mut b = Vec::with_capacity(5 + pcm.len() * 2);
    b.push(2);
    b.extend(rate.to_le_bytes());
    for s in pcm {
        b.extend(s.to_le_bytes());
    }
    // A stuck connection drops the voice rather than blocking the call.
    if tx.try_send(Out::Audio(b)).is_ok() {
        VOICE_OUT.fetch_add(1, SeqCst);
    }
    let now = Instant::now();
    let dur = Duration::from_secs_f64(pcm.len() as f64 / rate.max(1) as f64);
    let mut until = PLAY_UNTIL.lock();
    let start = until.filter(|t| *t > now).unwrap_or(now + AUDIO_LATENCY);
    *until = Some(start + dur);
    true
}

/// Drop the voice queued on the phone (you talked over the model).
pub fn flush_audio() {
    if !PHONE_CALL.load(SeqCst) {
        return;
    }
    *PLAY_UNTIL.lock() = None;
    if let Some(tx) = AUDIO.lock().clone() {
        let _ = tx.try_send(Out::Flush);
    }
}

/// The phone is still playing the model's voice.
pub fn audio_playing() -> bool {
    PHONE_CALL.load(SeqCst) && PLAY_UNTIL.lock().is_some_and(|t| Instant::now() < t)
}

/// A new secret for the page link.
pub fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut out = String::new();
    for round in 0..3u64 {
        // RandomState is seeded from the OS's random source.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(round);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let mut n = h.finish();
        for _ in 0..8 {
            out.push(ALPHABET[(n % ALPHABET.len() as u64) as usize] as char);
            n /= ALPHABET.len() as u64;
        }
    }
    out
}

/// This Mac's name on the tailnet, as last looked up (see `watch_tailnet`).
static TAILNET: Mutex<Option<String>> = Mutex::new(None);
/// The Tailscale account this Mac is signed in to ("you@example.com"), as
/// last looked up. A phone signed in to the same one opens the page.
static OWNER: Mutex<Option<String>> = Mutex::new(None);

/// This Mac's name on the tailnet, for the phone link; None until Tailscale
/// answers. Cheap: Settings asks every frame.
pub fn tailnet() -> Option<String> {
    TAILNET.lock().clone()
}

/// Look the name up now and every 15 s after. Tailscale may start after the
/// app, or reconnect later; a single lookup at launch would leave the link on
/// the local address for good.
fn watch_tailnet() {
    let _ = std::thread::Builder::new().name("tailnet".into()).spawn(|| loop {
        let (name, owner) = tailscale_status().unwrap_or_default();
        let mut cur = TAILNET.lock();
        if *cur != name {
            match &name {
                Some(n) => log::info!("phone: Tailscale name {n}"),
                None => log::info!("phone: Tailscale isn't answering; the link is local only"),
            }
            *cur = name;
        }
        drop(cur);
        let mut cur = OWNER.lock();
        if cur.is_some() != owner.is_some() {
            log::info!(
                "phone: {}",
                if owner.is_some() { "a phone on the same Tailscale account opens the page" } else { "no Tailscale account known" }
            );
        }
        *cur = owner;
        drop(cur);
        std::thread::sleep(Duration::from_secs(15));
    });
}

/// This Mac's name on the tailnet ("mac.tail1234.ts.net") and the account it
/// is signed in to, if Tailscale runs.
fn tailscale_status() -> Option<(Option<String>, Option<String>)> {
    let cli = ["/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())?;
    let out = crate::apart::command(cli).args(["status", "--json"]).output().ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(read_status(&v))
}

/// The name and the account out of `tailscale status --json`.
fn read_status(v: &Value) -> (Option<String>, Option<String>) {
    let name = v["Self"]["DNSName"].as_str().map(|n| n.trim_end_matches('.')).filter(|n| !n.is_empty()).map(String::from);
    let owner = v["Self"]["UserID"]
        .as_u64()
        .and_then(|id| v["User"][id.to_string()]["LoginName"].as_str())
        .filter(|l| !l.is_empty())
        .map(String::from);
    (name, owner)
}

fn set_status(s: impl Into<String>) {
    *STATUS.lock() = s.into();
}

pub fn start(shared: Arc<Shared>, agent: Sender<AgentCmd>, feed: Arc<LiveFeed>) {
    watch_tailnet();
    let _ = std::thread::Builder::new().name("phone".into()).spawn(move || listen(shared, agent, feed));
}

fn listen(shared: Arc<Shared>, agent: Sender<AgentCmd>, feed: Arc<LiveFeed>) {
    let mut bound: Option<(TcpListener, (bool, u16))> = None;
    loop {
        let (on, want) = {
            let c = shared.config.read();
            (c.phone.enabled, (c.phone.on_network, c.phone.port))
        };
        if !on {
            if bound.take().is_some() {
                // Turning it off closes the open page too.
                SESSION.fetch_add(1, SeqCst);
                log::info!("phone: stopped");
            }
            set_status("Off");
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if bound.as_ref().map(|b| b.1) != Some(want) {
            bound = None;
            let host = if want.0 { "0.0.0.0" } else { "127.0.0.1" };
            match TcpListener::bind((host, want.1)).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
                Ok(l) => {
                    log::info!("phone: serving on {host}:{}", want.1);
                    set_status(format!("Serving on {host}:{}", want.1));
                    bound = Some((l, want));
                }
                Err(e) => {
                    log::warn!("phone: can't listen on {host}:{}: {e}", want.1);
                    set_status(format!("Can't use port {}: {e}", want.1));
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            }
        }
        let Some((listener, _)) = bound.as_ref() else { continue };
        match listener.accept() {
            Ok((stream, _)) => {
                let (shared, agent, feed) = (shared.clone(), agent.clone(), feed.clone());
                let _ = std::thread::Builder::new().name("phone-conn".into()).spawn(move || {
                    if let Err(e) = serve(stream, &shared, &agent, &feed) {
                        log::info!("phone: connection: {e:#}");
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                log::warn!("phone: accept: {e}");
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

struct Request {
    method: String,
    path: String,
    query: String,
    websocket: bool,
    /// `Tailscale-User-Login`, as it arrived. Only `tailscale serve` on this
    /// Mac can be believed about it (see `serve`).
    login: Option<String>,
    /// Bytes of the request head (to read off before answering by hand).
    head_len: usize,
}

fn parse_head(head: &str) -> Option<Request> {
    let end = head.find("\r\n\r\n")?;
    let mut lines = head[..end].lines();
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (mut websocket, mut login) = (false, None);
    for l in lines {
        let Some((name, value)) = l.split_once(':') else { continue };
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") && value.to_ascii_lowercase().contains("websocket") {
            websocket = true;
        } else if name.eq_ignore_ascii_case("tailscale-user-login") && !value.is_empty() {
            login = Some(value.to_string());
        }
    }
    Some(Request { method, path: path.to_string(), query: query.to_string(), websocket, login, head_len: end + 4 })
}

/// Why a request was turned away; each gets its own page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// Not signed in to Tailscale (or not through it), and no key.
    SignIn,
    /// Signed in to Tailscale, but not with this Mac's account.
    OtherAccount,
    /// The key is needed and missing or wrong.
    Key,
}

/// Who may open the page. `key_ok`: the link's key matched. `who`: the
/// account `tailscale serve` named, from a connection it made on this Mac.
/// `owner`: this Mac's own account, if known.
fn admit(access: PhoneAccess, key_ok: bool, who: Option<&str>, owner: Option<&str>) -> Result<(), Refused> {
    let mine = who.zip(owner).is_some_and(|(w, o)| w.eq_ignore_ascii_case(o));
    // Named by Tailscale, but not this Mac's account (or the Mac's own
    // account isn't known yet, so it can't be checked).
    let stranger = who.is_some() && !mine;
    let not_mine = if owner.is_some() { Refused::OtherAccount } else { Refused::SignIn };
    match access {
        PhoneAccess::SignIn if mine || key_ok => Ok(()),
        PhoneAccess::SignIn if stranger => Err(not_mine),
        PhoneAccess::SignIn => Err(Refused::SignIn),
        PhoneAccess::SignInAndKey if stranger => Err(not_mine),
        PhoneAccess::SignInAndKey | PhoneAccess::Key if key_ok => Ok(()),
        PhoneAccess::SignInAndKey | PhoneAccess::Key => Err(Refused::Key),
    }
}

/// The page a refused phone sees. Says nothing about whose Mac this is.
fn refused_page(why: Refused) -> String {
    let (title, text) = match why {
        Refused::SignIn => (
            "Sign in to Tailscale on this phone",
            "This page opens for the Tailscale account this Mac uses. Open the Tailscale app on this phone, \
             sign in with the same account and turn it on, then reload. Or scan the QR code in \
             Open Skydive → Settings → Phone.",
        ),
        Refused::OtherAccount => (
            "This phone uses another Tailscale account",
            "This page opens for the Tailscale account this Mac uses. Sign in to that account in the \
             Tailscale app on this phone, then reload. Or scan the QR code in Open Skydive → Settings → Phone.",
        ),
        Refused::Key => (
            "This link needs its key",
            "Scan the QR code in Open Skydive → Settings → Phone, or open the link copied from there.",
        ),
    };
    format!(
        "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>Open Skydive</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;\
         background:#0b0d12;color:#e8eaf0;font:16px/1.5 -apple-system,system-ui,sans-serif}}main{{max-width:22rem;\
         padding:2rem}}h1{{font-size:1.25rem;margin:0 0 .75rem}}p{{color:#a4aab8;margin:0 0 1.5rem}}button{{font:inherit;\
         padding:.7rem 1.4rem;border:0;border-radius:999px;background:#3b82f6;color:#fff}}</style></head><body><main>\
         <h1>{title}</h1><p>{text}</p><button onclick=\"location.reload()\">Reload</button></main></body></html>"
    )
}

fn respond(mut stream: TcpStream, code: &str, kind: &str, body: &str) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

fn serve(stream: TcpStream, shared: &Shared, agent: &Sender<AgentCmd>, feed: &LiveFeed) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    // Look at the request head without taking it: a WebSocket handshake
    // reads it again itself.
    let mut buf = [0u8; 4096];
    let mut req = None;
    for _ in 0..50 {
        let n = stream.peek(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        req = parse_head(&String::from_utf8_lossy(&buf[..n]));
        if req.is_some() || n == buf.len() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let Some(req) = req else { return respond(stream, "400 Bad Request", "text/plain", "bad request") };
    let (token, access) = {
        let c = shared.config.read();
        (c.phone.token.clone().unwrap_or_default(), c.phone.access)
    };
    let key_ok = !token.is_empty() && query_param(&req.query, "k").is_some_and(|k| same(k, &token));
    // `tailscale serve` connects from this Mac; a request from the local
    // network could carry any header it likes.
    let from_this_mac = stream.peer_addr().is_ok_and(|a| a.ip().is_loopback());
    let who = req.login.as_deref().filter(|_| from_this_mac);
    let owner = OWNER.lock().clone();
    if let Err(why) = admit(access, key_ok, who, owner.as_deref()) {
        log::info!("phone: refused a request ({why:?})");
        let mut s = stream;
        let _ = s.read(&mut vec![0; req.head_len]);
        return respond(s, "403 Forbidden", "text/html; charset=utf-8", &refused_page(why));
    }
    if req.websocket && req.path == "/ws" {
        let mut ws = tungstenite::accept(stream).map_err(|e| anyhow::anyhow!("handshake: {e}"))?;
        let take = query_param(&req.query, "take").is_some();
        if bounced_back(take, CONNECTED.load(SeqCst), &mut REPLACED_AT.lock(), Instant::now()) {
            let _ = ws.close(Some(taken_over()));
            let _ = ws.flush();
            return Ok(());
        }
        session(ws, shared, agent, feed);
        return Ok(());
    }
    let mut s = stream;
    let _ = s.read(&mut vec![0; req.head_len]);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => respond(s, "200 OK", "text/html; charset=utf-8", PAGE),
        _ => respond(s, "404 Not Found", "text/plain", "not found"),
    }
}

fn session(mut ws: WebSocket<TcpStream>, shared: &Shared, agent: &Sender<AgentCmd>, feed: &LiveFeed) {
    let id = SESSION.fetch_add(1, SeqCst) + 1;
    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(15)));
    let _ = ws.get_ref().set_write_timeout(Some(Duration::from_secs(5)));
    let _ = ws.get_ref().set_nodelay(true);
    let (tx, rx) = crossbeam_channel::bounded::<Out>(256);
    *AUDIO.lock() = Some(tx);
    // The Mac's sound has its own lane: music filling up can't hold back the voice.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let (sound_tx, sound_rx) = crossbeam_channel::bounded::<Vec<u8>>(48);
    SOUND_WANTED.store(false, SeqCst);
    // You zoom in on a phone to read: send it a sharper picture than the model's.
    feed.want_sharp(true);
    #[cfg(target_os = "macos")]
    let mut sound: Option<crate::macsound::MacSound> = None;
    #[cfg(target_os = "macos")]
    let mut sound_failed = false;
    CONNECTED.store(true, SeqCst);
    set_status("Phone connected");
    log::info!("phone: connected");
    shared.push_feed(FeedKind::System, "Phone connected: it sees the screen.");

    let gap = Duration::from_secs_f32(1.0 / FPS);
    let mut last_frame: Option<Instant> = None;
    let mut sent_frame_at = Instant::now() - gap;
    let mut last_state = String::new();
    let mut state_at = Instant::now() - Duration::from_secs(1);
    let mut was_running = false;
    let mut audio_log_at = Instant::now();
    let end = loop {
        if SESSION.load(SeqCst) != id {
            *REPLACED_AT.lock() = Some(Instant::now());
            break TOOK_OVER;
        }
        feed.warm(Duration::from_secs(3));
        match ws.read() {
            Ok(Message::Text(t)) => {
                if let Ok(v) = serde_json::from_str::<Value>(t.as_str())
                    && let Some(note) = command(&v, shared, agent, feed)
                {
                    let _ = ws.send(Message::text(json!({"t": "note", "text": note}).to_string()));
                }
            }
            Ok(Message::Binary(b)) => mic(&b, shared),
            Ok(Message::Close(_)) => break "closed",
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break "connection lost",
        }
        #[cfg(target_os = "macos")]
        {
            let want = SOUND_WANTED.load(SeqCst);
            if want && sound.is_none() && !sound_failed {
                let tx = sound_tx.clone();
                match crate::macsound::MacSound::start(move |x| {
                    // A slow phone loses a little music rather than lagging behind.
                    let _ = tx.try_send(sound_message(x, crate::macsound::RATE));
                }) {
                    Ok(s) => {
                        log::info!("phone: sending the Mac's sound");
                        sound = Some(s);
                    }
                    Err(e) => {
                        log::warn!("phone: no Mac sound: {e:#}");
                        sound_failed = true;
                        let _ = ws.send(Message::text(
                            json!({"t": "note", "text": format!("Can't send the Mac's sound: {e:#}")}).to_string(),
                        ));
                    }
                }
            } else if !want && sound.take().is_some() {
                log::info!("phone: stopped the Mac's sound");
            }
            if !want {
                sound_failed = false;
            }
        }
        let mut failed = false;
        while let Ok(b) = sound_rx.try_recv() {
            failed |= ws.send(Message::binary(b)).is_err();
        }
        while let Ok(out) = rx.try_recv() {
            let msg = match out {
                Out::Audio(b) => Message::binary(b),
                Out::Flush => Message::text(r#"{"t":"flush"}"#),
            };
            failed |= ws.send(msg).is_err();
        }
        // The sharp copy when there is one (private mode has none), else the model's frame.
        let newest = feed
            .latest_sharp()
            .map(|s| (s.jpeg, s.captured))
            .or_else(|| feed.latest().map(|f| (f.jpeg, f.captured)));
        if let Some((jpeg, captured)) = newest
            && last_frame != Some(captured)
            && sent_frame_at.elapsed() >= gap
        {
            let mut b = Vec::with_capacity(jpeg.len() + 1);
            b.push(1);
            b.extend_from_slice(&jpeg);
            failed |= ws.send(Message::binary(b)).is_err();
            last_frame = Some(captured);
            sent_frame_at = Instant::now();
        }
        // The call or the task ended.
        let running = shared.running.load(SeqCst);
        if was_running && !running {
            PHONE_TASK.store(false, SeqCst);
        }
        was_running = running;
        if PHONE_CALL.load(SeqCst)
            && !shared.live.load(SeqCst)
            && CALL_SINCE.lock().is_none_or(|t| t.elapsed() > Duration::from_secs(8))
        {
            PHONE_CALL.store(false, SeqCst);
        }
        if PHONE_CALL.load(SeqCst) && audio_log_at.elapsed() >= Duration::from_secs(5) {
            audio_log_at = Instant::now();
            log::info!(
                "phone: call audio: {} microphone chunks in ({} held back as echo), {} voice chunks out; screen last changed {:.1} s ago",
                MIC_IN.load(SeqCst),
                ECHO_HELD.load(SeqCst),
                VOICE_OUT.load(SeqCst),
                feed.latest().map(|f| f.captured.elapsed().as_secs_f32()).unwrap_or(-1.0)
            );
        }
        if state_at.elapsed() >= Duration::from_millis(250) {
            state_at = Instant::now();
            let mut st = state(shared);
            st["screen_age"] = json!(feed.latest().map(|f| f.captured.elapsed().as_secs()).unwrap_or(0));
            let s = st.to_string();
            if s != last_state {
                failed |= ws.send(Message::text(s.clone())).is_err();
                last_state = s;
            }
        }
        if failed {
            break "connection lost";
        }
    };
    log::info!("phone: {end}");
    if SESSION.load(SeqCst) == id {
        feed.want_sharp(false);
        *AUDIO.lock() = None;
        CONNECTED.store(false, SeqCst);
        PHONE_TASK.store(false, SeqCst);
        set_status("Waiting for the phone");
        if PHONE_CALL.swap(false, SeqCst) {
            // The phone was the microphone and the speaker.
            let _ = agent.send(AgentCmd::Live(false));
        }
        shared.push_feed(FeedKind::System, "Phone disconnected.");
    }
    let _ = ws.close((end == TOOK_OVER).then(taken_over));
    let _ = ws.flush();
}

fn taken_over() -> tungstenite::protocol::CloseFrame {
    tungstenite::protocol::CloseFrame {
        code: tungstenite::protocol::frame::coding::CloseCode::Library(TAKEN_OVER),
        reason: "taken over".into(),
    }
}

/// A page replaced moments ago is trying to come back by itself (see
/// `BOUNCE`) while another page is on. Turning it away starts the wait again.
/// With no page on, anyone may come in: a dropped page can't be locked out.
fn bounced_back(take: bool, someone_on: bool, replaced_at: &mut Option<Instant>, now: Instant) -> bool {
    let bounced = !take && someone_on && replaced_at.is_some_and(|t| now.saturating_duration_since(t) < BOUNCE);
    if bounced {
        *replaced_at = Some(now);
    }
    bounced
}

/// The phone's microphone, during its call.
/// The model's voice is playing on the phone, or just was: what the phone's
/// microphone hears now is mostly that voice coming back from its speaker.
/// Sent on, it would make the model think it was interrupted, and it would
/// stop mid-sentence. The Mac's own microphone holds back the same way.
fn echo_likely() -> bool {
    crate::speech::live_audible() || PLAY_UNTIL.lock().is_some_and(|t| Instant::now() < t + PHONE_ECHO_TAIL)
}

fn mic(b: &[u8], shared: &Shared) {
    if b.first() != Some(&2) || !PHONE_CALL.load(SeqCst) {
        return;
    }
    let samples: Vec<f32> = b[1..].as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s) as f32 / 32768.0).collect();
    MIC_IN.fetch_add(1, SeqCst);
    let mut early = EARLY_MIC.lock();
    match shared.mic_tap.lock().clone() {
        Some(_) if echo_likely() => {
            early.clear();
            ECHO_HELD.fetch_add(1, SeqCst);
        }
        Some(tap) => {
            // What was said while the call was coming up goes first.
            for held in early.drain(..) {
                let _ = tap.try_send((held, MIC_RATE));
            }
            let _ = tap.try_send((samples, MIC_RATE));
        }
        None => {
            // The call takes a moment to start: keep the first words.
            early.push_back(samples);
            while early.iter().map(Vec::len).sum::<usize>() > EARLY_MAX {
                early.pop_front();
            }
        }
    }
}

fn status_text(shared: &Shared) -> String {
    let working = shared.running.load(SeqCst);
    match shared.status() {
        Status::Idle | Status::Listening if !working => "Ready".into(),
        Status::Idle | Status::Listening => "Working".into(),
        Status::Thinking => "Thinking".into(),
        Status::Acting(a) => a,
        Status::Review(_) => "Waiting for you".into(),
        Status::Paused => "Paused: you're in control".into(),
    }
}

fn state(shared: &Shared) -> Value {
    let feed: Vec<Value> = {
        let ui = shared.ui.lock();
        let skip = ui.feed.len().saturating_sub(FEED_LINES);
        ui.feed
            .iter()
            .skip(skip)
            .map(|f| {
                let k = match f.kind {
                    FeedKind::User => "user",
                    FeedKind::Assistant => "assistant",
                    FeedKind::Thought => "thought",
                    FeedKind::Action => "action",
                    FeedKind::System => "system",
                    FeedKind::Error => "error",
                };
                json!({"k": k, "x": f.text})
            })
            .collect()
    };
    let review = match shared.status() {
        Status::Review(r) => json!({"id": r.id, "what": r.description, "why": r.reason, "waits": r.waits}),
        _ => Value::Null,
    };
    json!({
        "t": "state",
        "status": status_text(shared),
        "working": shared.running.load(SeqCst),
        "live": shared.live.load(SeqCst),
        "phone_call": PHONE_CALL.load(SeqCst),
        "lid_ok": crate::awake::lid_ready(),
        "mic_in": MIC_IN.load(SeqCst),
        "voice_out": VOICE_OUT.load(SeqCst),
        "review": review,
        "feed": feed,
    })
}

/// Run one command from the page. Returns a note to show there.
fn command(v: &Value, shared: &Shared, agent: &Sender<AgentCmd>, feed: &LiveFeed) -> Option<String> {
    let text = v["text"].as_str().unwrap_or("").trim().to_string();
    match v["t"].as_str()? {
        "tap" | "scroll" | "type" | "key" if shared.halted() => return Some(crate::halt::STOPPED.into()),
        "task" if !text.is_empty() => {
            // In a call, typed words go into the call (as if said); otherwise they start a task.
            if shared.live.load(SeqCst) {
                log::info!("phone: typed into the call");
                let _ = agent.send(AgentCmd::Message(text));
                return None;
            }
            log::info!("phone: task");
            PHONE_TASK.store(true, SeqCst);
            feed.warm(Duration::from_secs(15));
            let _ = agent.send(AgentCmd::Message(text));
        }
        "stop" => {
            log::info!("phone: stop");
            shared.request_stop();
            let _ = agent.send(AgentCmd::Stop);
        }
        // The page sends the number of the question it showed: a tap that comes late is not for the next one.
        t @ ("approve" | "cancel") => {
            let approve = t == "approve";
            let Some(id) = v["id"].as_u64() else { return Some("Reload this page, then answer again.".into()) };
            if approve && matches!(shared.status(), Status::Review(r) if r.waits) {
                return Some(crate::shared::ON_THE_MAC.into());
            }
            log::info!("phone: review {id} {}", if approve { "approved" } else { "cancelled" });
            let _ = agent.send(if approve { AgentCmd::ApproveReview(id) } else { AgentCmd::CancelReview(id) });
        }
        // Tapped the orb while the model talked: cut it off and listen.
        "interrupt" if PHONE_CALL.load(SeqCst) => {
            log::info!("phone: interrupted the voice");
            crate::speech::request_live_barge();
            flush_audio();
        }
        "sound" => {
            SOUND_WANTED.store(v["on"].as_bool().unwrap_or(false), SeqCst);
        }
        "call" => {
            let on = v["on"].as_bool().unwrap_or(false);
            if on {
                if shared.live.load(SeqCst) {
                    return Some("A call is already on at the Mac.".into());
                }
                if shared.running.load(SeqCst) {
                    return Some("Wait for the task to finish, or stop it, then call.".into());
                }
                log::info!("phone: call");
                *CALL_SINCE.lock() = Some(Instant::now());
                *PLAY_UNTIL.lock() = None;
                MIC_IN.store(0, SeqCst);
                ECHO_HELD.store(0, SeqCst);
                EARLY_MIC.lock().clear();
                VOICE_OUT.store(0, SeqCst);
                PHONE_CALL.store(true, SeqCst);
                let _ = agent.send(AgentCmd::Live(true));
            } else if PHONE_CALL.swap(false, SeqCst) {
                log::info!("phone: hang up");
                let _ = agent.send(AgentCmd::Live(false));
            }
        }
        "tap" => {
            let (x, y) = (v["x"].as_f64()?, v["y"].as_f64()?);
            if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                return None;
            }
            let mut e = enigo::Enigo::new(&enigo::Settings::default()).ok()?;
            let (w, h) = {
                use enigo::Mouse;
                e.main_display().unwrap_or((1440, 900))
            };
            let (px, py) = ((x * w as f64).round() as i32, (y * h as f64).round() as i32);
            if let Err(err) = crate::control::fast::click(&mut e, px, py, enigo::Button::Left, 1) {
                return Some(format!("Couldn't click: {err:#}"));
            }
            use enigo::Mouse;
            let at = e.location().ok();
            log::info!("phone: tap at ({px}, {py}) of {w}x{h}; pointer now {at:?}");
            if !crate::ax::trusted() {
                return Some("The Mac ignored the click: turn on Open Skydive in System Settings → Privacy & Security → Accessibility.".into());
            }
        }
        "scroll" => {
            use enigo::Mouse;
            let dy = v["dy"].as_i64()?.clamp(-20, 20) as i32;
            let mut e = enigo::Enigo::new(&enigo::Settings::default()).ok()?;
            let _ = e.scroll(dy, enigo::Axis::Vertical);
        }
        "type" if !text.is_empty() => {
            use enigo::Keyboard;
            log::info!("phone: typing");
            let mut e = enigo::Enigo::new(&enigo::Settings::default()).ok()?;
            if let Err(err) = e.text(&text) {
                return Some(format!("Couldn't type: {err}"));
            }
        }
        "key" => {
            use enigo::{Direction, Keyboard};
            let keys = match crate::control::parse_combo(&text) {
                Ok(k) => k,
                Err(err) => return Some(format!("{err:#}")),
            };
            let mut e = enigo::Enigo::new(&enigo::Settings::default()).ok()?;
            for k in &keys {
                let _ = e.key(*k, Direction::Press);
            }
            for k in keys.iter().rev() {
                let _ = e.key(*k, Direction::Release);
            }
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that touch the call flags take turns: they are process-wide.
    static CALL_FLAGS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    #[test]
    fn reads_the_request_head() {
        let r = parse_head("GET /ws?k=abc&x=1 HTTP/1.1\r\nHost: m\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("GET", "/ws"));
        assert_eq!(query_param(&r.query, "k"), Some("abc"));
        assert!(r.websocket);
        let r = parse_head("GET / HTTP/1.1\r\nHost: m\r\n\r\n").unwrap();
        assert!(!r.websocket);
        assert_eq!(query_param(&r.query, "k"), None);
        assert!(parse_head("GET / HTTP/1.1\r\nHost: m\r\n").is_none(), "head not complete yet");
    }

    #[test]
    fn reads_the_tailscale_login() {
        let r = parse_head("GET / HTTP/1.1\r\nHost: m\r\ntailscale-user-login:  you@example.com \r\n\r\n").unwrap();
        assert_eq!(r.login.as_deref(), Some("you@example.com"));
        let r = parse_head("GET / HTTP/1.1\r\nTailscale-User-Login:\r\nTailscale-User-Name: You\r\n\r\n").unwrap();
        assert_eq!(r.login, None, "empty, and the display name isn't the login");
    }

    #[test]
    fn reads_the_account_from_tailscale_status() {
        let v: Value = serde_json::from_str(
            r#"{"Self":{"DNSName":"mac.tail1.ts.net.","UserID":42},
                "User":{"42":{"ID":42,"LoginName":"you@example.com"},"7":{"ID":7,"LoginName":"other@example.com"}}}"#,
        )
        .unwrap();
        assert_eq!(read_status(&v), (Some("mac.tail1.ts.net".into()), Some("you@example.com".into())));
        let v: Value = serde_json::from_str(r#"{"Self":{"DNSName":""}}"#).unwrap();
        assert_eq!(read_status(&v), (None, None));
    }

    #[test]
    fn who_gets_in() {
        use PhoneAccess::*;
        let me = Some("you@example.com");
        let other = Some("friend@example.com");
        // Signed in to the same account: no key needed (any letter case).
        assert_eq!(admit(SignIn, false, Some("You@Example.com"), me), Ok(()));
        // Not through Tailscale, or another account: the key still works.
        assert_eq!(admit(SignIn, true, None, me), Ok(()));
        assert_eq!(admit(SignIn, true, other, me), Ok(()));
        assert_eq!(admit(SignIn, false, None, me), Err(Refused::SignIn));
        assert_eq!(admit(SignIn, false, other, me), Err(Refused::OtherAccount));
        // The Mac's own account isn't known yet: nobody gets in by sign-in.
        assert_eq!(admit(SignIn, false, me, None), Err(Refused::SignIn));
        // Both: the key, and not someone else's account even with it.
        assert_eq!(admit(SignInAndKey, true, me, me), Ok(()));
        assert_eq!(admit(SignInAndKey, true, None, me), Ok(()));
        assert_eq!(admit(SignInAndKey, false, me, me), Err(Refused::Key));
        assert_eq!(admit(SignInAndKey, true, other, me), Err(Refused::OtherAccount));
        assert_eq!(admit(SignInAndKey, true, other, None), Err(Refused::SignIn));
        // Key only: sign-in counts for nothing.
        assert_eq!(admit(Key, false, me, me), Err(Refused::Key));
        assert_eq!(admit(Key, true, other, me), Ok(()));
    }

    #[test]
    fn refused_pages_say_what_to_do_and_not_whose_mac() {
        for why in [Refused::SignIn, Refused::OtherAccount, Refused::Key] {
            let page = refused_page(why);
            assert!(page.starts_with("<!doctype html>") && page.contains("Settings → Phone"));
        }
        assert!(refused_page(Refused::SignIn).contains("Sign in to Tailscale"));
    }

    #[test]
    fn a_replaced_page_coming_back_by_itself_is_turned_away() {
        let t0 = Instant::now();
        let mut at = None;
        assert!(!bounced_back(false, true, &mut at, t0), "nothing replaced yet: an ordinary reconnect");
        at = Some(t0);
        assert!(bounced_back(false, true, &mut at, t0 + Duration::from_millis(1500)));
        // Each try starts the wait again, so a page retrying every 1.5 s stays away.
        assert!(bounced_back(false, true, &mut at, t0 + Duration::from_millis(4000)));
        assert!(!bounced_back(true, true, &mut at, t0 + Duration::from_millis(4500)), "a new page or Use here takes over");
        assert!(!bounced_back(false, false, &mut at, t0 + Duration::from_millis(5000)), "no page on: anyone comes in");
        assert!(!bounced_back(false, true, &mut at, t0 + Duration::from_secs(10)), "long after: an ordinary reconnect");
    }

    /// The commands here would do nothing on a screen either: each lacks what it needs.
    #[test]
    fn the_page_moves_nothing_after_a_hard_stop() {
        let shared = crate::shared::Shared::new(crate::config::Config::default());
        let feed = LiveFeed::start(shared.clone());
        let (agent, _rx) = crossbeam_channel::unbounded();
        *shared.halt.lock() = Some(crate::halt::Halt::new(false, true));
        for v in [json!({"t": "tap", "x": 2.0, "y": 2.0}), json!({"t": "scroll"}), json!({"t": "type"}), json!({"t": "key", "text": "no such key"})] {
            assert_eq!(command(&v, &shared, &agent, &feed).as_deref(), Some(crate::halt::STOPPED), "{v}");
        }
    }

    #[test]
    fn token_must_match_exactly() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
        assert!(!same("", "a"));
    }

    #[test]
    fn tokens_are_long_and_vary() {
        let a = new_token();
        assert_eq!(a.len(), 24);
        assert_ne!(a, new_token());
    }

    /// The server end to end: refused without the link, the page and the
    /// socket with it, state arrives, a task reaches the agent.
    #[cfg(target_os = "macos")]
    #[test]
    fn serves_the_page_and_takes_a_task() {
        let _turn = CALL_FLAGS.lock();
        let mut cfg = crate::config::Config::default();
        cfg.phone.token = Some("secret123".into());
        let shared = crate::shared::Shared::new(cfg);
        let feed = LiveFeed::start(shared.clone());
        let (agent, rx) = crossbeam_channel::unbounded();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = shared.clone();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (shared, agent, feed) = (state.clone(), agent.clone(), feed.clone());
                std::thread::spawn(move || serve(s, &shared, &agent, &feed));
            }
        });
        let get = |path: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        assert!(get("/").starts_with("HTTP/1.1 403"));
        assert!(get("/?k=wrong").starts_with("HTTP/1.1 403"));
        let page = get("/?k=secret123");
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("<title>Open Skydive</title>"));

        // Through `tailscale serve`: the Mac's own account needs no key.
        *OWNER.lock() = Some("you@example.com".into());
        let get_as = |path: &str, who: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\nTailscale-User-Login: {who}\r\n\r\n").unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        assert!(get_as("/", "you@example.com").starts_with("HTTP/1.1 200"));
        let other = get_as("/", "friend@example.com");
        assert!(other.starts_with("HTTP/1.1 403") && other.contains("another Tailscale account"));
        {
            use tungstenite::client::IntoClientRequest;
            let mut r = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
            r.headers_mut().insert("Tailscale-User-Login", "you@example.com".parse().unwrap());
            let (mut ws, _) = tungstenite::connect(r).expect("signed in: the socket opens without the key");
            ws.close(None).unwrap();
        }

        assert!(tungstenite::connect(format!("ws://127.0.0.1:{port}/ws?k=nope")).is_err());
        let (mut ws, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}/ws?k=secret123")).unwrap();
        let state = loop {
            if let Message::Text(t) = ws.read().unwrap() {
                break serde_json::from_str::<Value>(t.as_str()).unwrap();
            }
        };
        assert_eq!(state["t"], "state");
        assert_eq!(state["status"], "Ready");
        assert!(connected());
        ws.send(Message::text(r#"{"t":"task","text":"open Safari"}"#)).unwrap();
        match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            AgentCmd::Message(t) => assert_eq!(t, "open Safari"),
            _ => panic!("expected the task"),
        }
        assert!(hold_reviews(), "a task from the phone waits for it at a review");
        // The answer to a question carries its number; one with none is not passed on.
        for say in [r#"{"t":"approve"}"#, r#"{"t":"approve","id":41}"#, r#"{"t":"cancel","id":42}"#] {
            ws.send(Message::text(say)).unwrap();
        }
        assert!(matches!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), AgentCmd::ApproveReview(41)));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), AgentCmd::CancelReview(42)));
        // A yes to a send is given on the Mac: from here only a no gets through.
        let started = Instant::now() - Duration::from_secs(2);
        shared.set_status(Status::Review(crate::shared::Review { id: 43, description: String::new(), reason: String::new(), started, duration: Duration::ZERO, waits: true }));
        for say in [r#"{"t":"approve","id":43}"#, r#"{"t":"cancel","id":43}"#] {
            ws.send(Message::text(say)).unwrap();
        }
        assert!(matches!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), AgentCmd::CancelReview(43)));
        shared.set_status(Status::Idle);
        // A call: the agent is asked to start one, and microphone audio
        // (binary 02 + PCM16) is taken while it's on.
        ws.send(Message::text(r#"{"t":"call","on":true}"#)).unwrap();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), AgentCmd::Live(true)));
        let mut chunk = vec![2u8];
        chunk.extend(std::iter::repeat_n(0u8, 640));
        ws.send(Message::binary(chunk)).unwrap();
        ws.send(Message::text(r#"{"t":"0","1":2}"#)).unwrap();
        let t = Instant::now();
        while MIC_IN.load(SeqCst) == 0 && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(MIC_IN.load(SeqCst), 1, "binary audio counts, JSON text doesn't");
        ws.send(Message::text(r#"{"t":"call","on":false}"#)).unwrap();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), AgentCmd::Live(false)));
        // A second page takes over, and the first is told so, so it doesn't
        // reconnect and push the second one off in turn.
        let (ws2, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}/ws?k=secret123&take=1")).unwrap();
        let close_code = |ws: &mut WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>| loop {
            match ws.read() {
                Ok(Message::Close(f)) => break f.map(|f| f.code),
                Ok(_) => {}
                Err(e) => panic!("expected a close frame: {e}"),
            }
        };
        let taken = Some(tungstenite::protocol::frame::coding::CloseCode::Library(TAKEN_OVER));
        assert_eq!(close_code(&mut ws), taken);
        // The replaced page reconnecting by itself is turned away, and the
        // new one stays.
        let (mut back, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}/ws?k=secret123")).unwrap();
        assert_eq!(close_code(&mut back), taken);
        assert!(connected());
        let mut ws = ws2;
        ws.close(None).unwrap();
        let t = Instant::now();
        while connected() && t.elapsed() < Duration::from_secs(3) {
            let _ = ws.read();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!connected());
    }

    /// Needs Screen Recording for the process running the tests.
    #[ignore]
    #[test]
    fn streams_screen_frames() {
        let mut cfg = crate::config::Config::default();
        cfg.phone.token = Some("frames".into());
        let shared = crate::shared::Shared::new(cfg);
        let feed = LiveFeed::start(shared.clone());
        let (agent, _rx) = crossbeam_channel::unbounded();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let s = listener.incoming().flatten().next().unwrap();
            let _ = serve(s, &shared, &agent, &feed);
        });
        let (mut ws, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}/ws?k=frames")).unwrap();
        let t = Instant::now();
        let mut frames = 0;
        while t.elapsed() < Duration::from_secs(6) {
            if let Ok(Message::Binary(b)) = ws.read()
                && b[0] == 1
            {
                assert_eq!(&b[1..3], &[0xFF, 0xD8], "a JPEG");
                frames += 1;
                eprintln!("frame {frames}: {} KB at {:?}", b.len() / 1024, t.elapsed());
            }
        }
        assert!(frames >= 3, "got {frames} frames");
    }

    #[test]
    fn sound_messages_carry_rate_and_16_bit_samples() {
        let b = sound_message(&[0.0, 1.0, -1.0, 2.0], 48_000);
        assert_eq!(b[0], 3);
        assert_eq!(u32::from_le_bytes(b[1..5].try_into().unwrap()), 48_000);
        let s: Vec<i16> = b[5..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(s, [0, 32767, -32767, 32767], "louder than full scale is clipped");
    }

    /// While the model's voice plays on the phone, the phone's microphone
    /// hears that voice: it is held back, or the model cuts itself off.
    #[test]
    fn the_phone_microphone_waits_while_the_voice_plays() {
        let _turn = CALL_FLAGS.lock();
        let shared = crate::shared::Shared::new(crate::config::Config::default());
        let (tap, heard) = crossbeam_channel::unbounded();
        *shared.mic_tap.lock() = Some(tap);
        PHONE_CALL.store(true, SeqCst);
        let chunk = [2u8, 0, 1, 0, 2];
        *PLAY_UNTIL.lock() = Some(Instant::now() + Duration::from_secs(5));
        let held = ECHO_HELD.load(SeqCst);
        mic(&chunk, &shared);
        assert!(heard.try_recv().is_err(), "the model's own voice isn't sent back to it");
        assert_eq!(ECHO_HELD.load(SeqCst), held + 1);
        *PLAY_UNTIL.lock() = Some(Instant::now() - PHONE_ECHO_TAIL - Duration::from_millis(10));
        mic(&chunk, &shared);
        assert_eq!(heard.try_recv().unwrap().0.len(), 2, "after the voice (and its echo), it's heard");
        *PLAY_UNTIL.lock() = None;
        PHONE_CALL.store(false, SeqCst);
    }

    #[test]
    fn voice_stays_on_the_mac_without_a_phone_call() {
        let _turn = CALL_FLAGS.lock();
        PHONE_CALL.store(false, SeqCst);
        assert!(!play(&[0, 1, 2], 24_000));
        assert!(!audio_playing());
    }
}
