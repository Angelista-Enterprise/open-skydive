//! Spoken replies using the OS speech synthesiser (macOS `say`, Linux
//! `espeak`/`spd-say`, Windows SAPI).
//!
//! `speak` cuts off whatever is playing; `queue` appends, so a streamed chat
//! reply can start speaking at its first sentence. `is_echo` lets the voice
//! input drop phrases that are only the microphone hearing the speakers.

use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct State {
    child: Option<Child>,
    queue: VecDeque<String>,
    voice: Option<String>,
    /// Everything said recently, for echo detection.
    recent: String,
    /// When the last utterance was started or seen still playing.
    last_active: Option<Instant>,
    worker: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    child: None,
    queue: VecDeque::new(),
    voice: None,
    recent: String::new(),
    last_active: None,
    worker: false,
});

/// How long after speech ends a heard phrase may still be its echo (the
/// segmenter needs a pause before it emits a phrase).
const ECHO_TAIL: Duration = Duration::from_millis(2500);

/// Speak `text` now, cutting off anything playing or queued.
pub fn speak(text: &str, voice: Option<&str>) {
    stop();
    {
        let mut st = STATE.lock();
        st.recent.clear();
    }
    queue(text, voice);
}

/// Speak `text` after whatever is already playing.
pub fn queue(text: &str, voice: Option<&str>) {
    let text = speakable(text);
    if text.trim().is_empty() {
        return;
    }
    let mut st = STATE.lock();
    st.voice = voice.map(str::to_string);
    if st.recent.len() > 4000 {
        st.recent.clear();
    }
    st.recent.push(' ');
    st.recent.push_str(&text);
    st.queue.push_back(text);
    st.last_active = Some(Instant::now());
    if !st.worker {
        st.worker = true;
        let _ = std::thread::Builder::new().name("speech".into()).spawn(worker);
    }
}

/// Stop speaking and drop anything queued.
pub fn stop() {
    let mut st = STATE.lock();
    st.queue.clear();
    if let Some(mut c) = st.child.take() {
        let _ = c.kill();
        let _ = c.wait();
        st.last_active = Some(Instant::now());
    }
}

/// True while something is playing or queued.
pub fn is_speaking() -> bool {
    let st = STATE.lock();
    st.child.is_some() || !st.queue.is_empty()
}

fn worker() {
    loop {
        let next = {
            let mut st = STATE.lock();
            // Reap a finished utterance.
            if let Some(c) = st.child.as_mut() {
                match c.try_wait() {
                    Ok(None) => {
                        st.last_active = Some(Instant::now());
                        None
                    }
                    _ => {
                        st.child = None;
                        st.last_active = Some(Instant::now());
                        st.queue.pop_front().map(|t| (t, st.voice.clone()))
                    }
                }
            } else {
                st.queue.pop_front().map(|t| (t, st.voice.clone()))
            }
        };
        if let Some((text, voice)) = next {
            match spawn(&text, voice.as_deref()) {
                Ok(c) => {
                    let mut st = STATE.lock();
                    st.child = Some(c);
                    st.last_active = Some(Instant::now());
                }
                Err(e) => log::warn!("text-to-speech unavailable: {e}"),
            }
        }
        let idle = {
            let mut st = STATE.lock();
            let idle = st.child.is_none() && st.queue.is_empty();
            if idle {
                st.worker = false;
            }
            idle
        };
        if idle {
            return;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Whether a phrase the microphone heard is just the agent's own voice.
pub fn is_echo(heard: &str) -> bool {
    let st = STATE.lock();
    let active = st.child.is_some()
        || !st.queue.is_empty()
        || st.last_active.is_some_and(|t| t.elapsed() < ECHO_TAIL);
    if !active || st.recent.is_empty() {
        return false;
    }
    echo_of(heard, &st.recent)
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Most of the heard words appear in what was said.
fn echo_of(heard: &str, said: &str) -> bool {
    let heard = words(heard);
    if heard.is_empty() {
        return false;
    }
    let said: HashSet<String> = words(said).into_iter().collect();
    let hits = heard.iter().filter(|w| said.contains(*w)).count();
    // One- or two-word commands ("stop", "wait") need every word said by the
    // agent to count as echo; longer phrases need most of them.
    if heard.len() <= 2 {
        hits == heard.len()
    } else {
        hits as f32 / heard.len() as f32 >= 0.6
    }
}

/// Text fit to read aloud: markdown marks, code blocks, links and tables
/// removed. Prefix-stable, so it can be applied to a growing stream.
pub fn speakable(md: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in md.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let t = t.trim_start_matches('#').trim_start_matches('>').trim_start();
        let t = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
            .unwrap_or(t);
        if t.starts_with('|') {
            // Table rows: read the cells, skip the --- separator.
            if t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\n')) {
                continue;
            }
        }
        let mut chars = t.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' | '_' | '`' | '#' | '~' => {}
                '|' => out.push_str(", "),
                '[' => {
                    // [label](url) → label
                    let mut label = String::new();
                    for d in chars.by_ref() {
                        if d == ']' {
                            break;
                        }
                        label.push(d);
                    }
                    out.push_str(&label);
                    if chars.peek() == Some(&'(') {
                        for d in chars.by_ref() {
                            if d == ')' {
                                break;
                            }
                        }
                    }
                }
                _ => out.push(c),
            }
        }
    }
    out
}

/// Split off complete sentences from `text[from..]`. Returns the byte index
/// up to which text was consumed.
pub fn sentence_end(text: &str, from: usize) -> Option<usize> {
    let rest = text.get(from..)?;
    let mut end = None;
    let bytes = rest.as_bytes();
    for (i, c) in rest.char_indices() {
        let boundary = match c {
            '\n' => true,
            '.' | '!' | '?' | ':' | ';' => bytes.get(i + 1).is_some_and(|b| *b == b' ' || *b == b'\n'),
            _ => false,
        };
        if boundary {
            end = Some(from + i + c.len_utf8());
            // Speak in reasonable pieces: stop at the first boundary past
            // ~40 characters so speech starts quickly.
            if i >= 40 {
                break;
            }
        }
    }
    end
}

#[cfg(target_os = "macos")]
fn spawn(text: &str, voice: Option<&str>) -> std::io::Result<Child> {
    let mut cmd = Command::new("say");
    if let Some(v) = voice {
        cmd.args(["-v", v]);
    }
    cmd.arg("--").arg(text).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

#[cfg(target_os = "linux")]
fn spawn(text: &str, voice: Option<&str>) -> std::io::Result<Child> {
    let mut cmd = Command::new("espeak");
    if let Some(v) = voice {
        cmd.args(["-v", v]);
    }
    cmd.arg(text)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("spd-say")
                .arg("--wait")
                .arg(text)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
}

#[cfg(target_os = "windows")]
fn spawn(text: &str, _voice: Option<&str>) -> std::io::Result<Child> {
    let escaped = text.replace('\'', "''");
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "Add-Type -AssemblyName System.Speech; \
                 (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak('{escaped}')"
            ),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn spawn(_text: &str, _voice: Option<&str>) -> std::io::Result<Child> {
    Err(std::io::Error::other("no speech synthesiser on this platform"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markdown() {
        let md = "# Title\n\nThis is **bold** and `code`, see [docs](https://x.y).\n\n```rust\nfn main() {}\n```\n- one\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        let s = speakable(md);
        assert!(s.contains("Title"));
        assert!(s.contains("This is bold and code, see docs."));
        assert!(!s.contains("fn main"));
        assert!(!s.contains("https"));
        assert!(!s.contains('*'));
        assert!(s.contains("one"));
        assert!(!s.contains("---"));
    }

    #[test]
    fn echo_detection() {
        let said = "You're looking at a Rust project open in Visual Studio Code.";
        assert!(echo_of("looking at a rust project", said));
        assert!(!echo_of("stop", said));
        assert!(!echo_of("open safari and search for flights", said));
        assert!(echo_of("visual studio code", said));
    }

    #[test]
    fn sentences() {
        let t = "Hi. This is a longer sentence that goes on for a while. And more";
        let e = sentence_end(t, 0).unwrap();
        assert_eq!(&t[..e], "Hi. This is a longer sentence that goes on for a while.");
        assert_eq!(sentence_end(t, e), None);
        assert_eq!(sentence_end("version 1.2 is", 0), None);
    }
}
