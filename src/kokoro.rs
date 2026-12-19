//! Kokoro, the voice Gnomon speaks with, on this Mac: Gnomon's own helper (`kokoro-say.py`, MLX Kokoro-82M), started
//! once and kept. One JSON line per sentence in (`{"id","text","voice"}`), one back when its WAV is written
//! (`{"id","path"}`). The helper is Gnomon's: `OPEN_SKYDIVE_KOKORO_SCRIPT`, else Gnomon.app's copy in ~/Applications;
//! its Python `OPEN_SKYDIVE_KOKORO_PYTHON`, else `~/.cache/kokoro-read/venv/bin/python3` (Gnomon's default too).

use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Gnomon's voice: the same name it asks Kokoro for.
const VOICE: &str = "af_heart";

struct Helper {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

static HELPER: Mutex<Option<Helper>> = Mutex::new(None);

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn start() -> Result<Helper> {
    let script = std::env::var_os("OPEN_SKYDIVE_KOKORO_SCRIPT")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Applications/Gnomon.app/Contents/Resources/kokoro-say.py"));
    let python = std::env::var_os("OPEN_SKYDIVE_KOKORO_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache/kokoro-read/venv/bin/python3"));
    if !script.exists() || !python.exists() {
        bail!("no Kokoro helper ({} with {})", script.display(), python.display());
    }
    let dir = std::env::temp_dir().join("open-skydive-kokoro");
    let mut child = Command::new(&python)
        .arg(&script)
        .arg(&dir)
        .env("HF_HUB_DISABLE_IMPLICIT_TOKEN", "1")
        .env("HF_HUB_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start Kokoro")?;
    let input = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
    let mut output = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?);
    // The first load (about 3 s) ends with {"ready": true}.
    let mut line = String::new();
    loop {
        line.clear();
        if output.read_line(&mut line)? == 0 {
            bail!("Kokoro stopped while it loaded");
        }
        if line.contains("\"ready\"") {
            log::info!("kokoro: ready");
            return Ok(Helper { child, input, output });
        }
    }
}

/// Load Kokoro in the background at start, so the first reply does not wait about 3 s for it.
pub fn warm() {
    let _ = std::thread::Builder::new().name("kokoro-warm".into()).spawn(|| {
        let mut slot = HELPER.lock();
        if slot.is_none() {
            match start() {
                Ok(h) => *slot = Some(h),
                Err(e) => log::warn!("kokoro: {e:#}; the system voice speaks"),
            }
        }
    });
}

/// `text` as a WAV file in Gnomon's voice (or `voice`, a Kokoro voice name). One sentence at a time: the helper is
/// one process, so renders wait on each other.
pub fn render(text: &str, voice: Option<&str>) -> Result<PathBuf> {
    let mut slot = HELPER.lock();
    if slot.as_mut().is_none_or(|h| !matches!(h.child.try_wait(), Ok(None))) {
        *slot = Some(start()?);
    }
    let h = slot.as_mut().ok_or_else(|| anyhow!("no Kokoro"))?;
    let voice = voice.filter(|v| v.contains('_')).unwrap_or(VOICE);
    let id = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos());
    let req = serde_json::json!({"id": id, "text": text, "voice": voice});
    let sent = writeln!(h.input, "{req}").and_then(|_| h.input.flush());
    if let Err(e) = sent {
        *slot = None;
        bail!("Kokoro did not take the line: {e}");
    }
    let mut line = String::new();
    loop {
        line.clear();
        if h.output.read_line(&mut line)? == 0 {
            *slot = None;
            bail!("Kokoro stopped");
        }
        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
        if v["id"] != id.as_str() {
            continue;
        }
        return match v["path"].as_str() {
            Some(p) => Ok(PathBuf::from(p)),
            None => Err(anyhow!("Kokoro: {}", v["error"].as_str().unwrap_or("no audio"))),
        };
    }
}

#[cfg(test)]
mod tests {
    /// Needs Gnomon's helper on this Mac: `cargo test kokoro -- --ignored`.
    #[test]
    #[ignore]
    fn renders_two_sentences_in_one_helper() {
        let t = std::time::Instant::now();
        let a = super::render("Opening Calculator.", None).unwrap();
        let first = t.elapsed();
        let b = super::render("Done.", Some("Samantha")).unwrap();
        eprintln!("kokoro: first {first:?} (load included), second {:?}", t.elapsed() - first);
        assert!(a.exists() && b.exists());
    }
}
