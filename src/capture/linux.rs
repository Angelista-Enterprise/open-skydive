//! The Linux capture backend: `grim` grabs on Hyprland.
//!
//! On Hyprland xcap's screenshot-portal capture takes seconds per frame and
//! returns a wrongly cropped, offset image; `grim -o <output> -t ppm -`
//! captures one monitor correctly at its physical size in a fraction of that.
//! [`grab`] runs it and [`parse_ppm`] turns its binary PPM (P6, 8-bit RGB)
//! into an RGBA image.

use anyhow::{Context, anyhow, bail};
use image::RgbaImage;
use std::io::Read;
use std::time::{Duration, Instant};

/// Whether this is Hyprland: `HYPRLAND_INSTANCE_SIGNATURE` set and non-empty.
/// grim and hyprctl are Hyprland tools here; other Wayland compositors keep
/// xcap's portal path.
pub fn hyprland() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty())
}

/// How long `grim` may take in total before it is killed.
const GRAB_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether `b` separates PPM header tokens (any whitespace).
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The next header token at `pos`, skipping whitespace and `#` comment lines
/// (a comment runs to the end of its line); `pos` ends past the token.
/// `None` at the end of the input. Tokens are never empty.
fn header_token<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    loop {
        while *pos < bytes.len() && is_space(bytes[*pos]) {
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return None;
        }
        if bytes[*pos] == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        break;
    }
    let start = *pos;
    while *pos < bytes.len() && !is_space(bytes[*pos]) {
        *pos += 1;
    }
    Some(&bytes[start..*pos])
}

/// A header token as a number.
fn number(tok: &[u8], what: &str) -> anyhow::Result<u32> {
    let s =
        std::str::from_utf8(tok).map_err(|_| anyhow!("PPM {what} is not valid UTF-8"))?;
    s.parse().map_err(|_| anyhow!("PPM {what} is not a number: {s:?}"))
}

/// Parse a binary PPM (P6, 8-bit RGB) into an RGBA image with alpha 255.
///
/// The header is four tokens — magic, width, height, maxval — separated by any
/// whitespace; `#` lines are comments up to the end of the line. Exactly one
/// whitespace byte follows maxval; then `width * height * 3` bytes of RGB,
/// top row first, each pixel red, green, blue.
///
/// # Errors
///
/// Returns an error if the magic is not `P6`, maxval is not 255, a header
/// token is missing or not a number, or the pixel data is short of
/// `width * height * 3` bytes.
pub fn parse_ppm(bytes: &[u8]) -> anyhow::Result<RgbaImage> {
    let mut pos = 0;
    let magic = header_token(bytes, &mut pos).context("PPM has no header")?;
    if magic != b"P6" {
        bail!(
            "not a binary PPM (P6): found {}",
            String::from_utf8_lossy(magic)
        );
    }
    let width = number(
        header_token(bytes, &mut pos).context("PPM header ends after the magic")?,
        "width",
    )?;
    let height = number(
        header_token(bytes, &mut pos).context("PPM header ends after the width")?,
        "height",
    )?;
    let maxval = number(
        header_token(bytes, &mut pos).context("PPM header ends after the height")?,
        "maxval",
    )?;
    if maxval != 255 {
        bail!("only 8-bit PPMs are supported (maxval {maxval})");
    }
    // Exactly one whitespace byte separates the header from the pixels.
    match bytes.get(pos) {
        None => bail!("PPM header ends at maxval; no pixel data follows"),
        Some(&b) if !is_space(b) => bail!("expected one whitespace byte after maxval"),
        Some(_) => pos += 1,
    }
    let need = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(3))
        .context("PPM dimensions are too large")?;
    if pos.checked_add(need).is_none_or(|end| end > bytes.len()) {
        bail!(
            "PPM pixel data is truncated: need {need} bytes, have {}",
            bytes.len().saturating_sub(pos)
        );
    }
    let mut rgba = Vec::with_capacity(need / 3 * 4);
    for px in bytes[pos..pos + need].as_chunks::<3>().0 {
        rgba.extend_from_slice(px);
        rgba.push(255);
    }
    RgbaImage::from_raw(width, height, rgba).context("PPM pixel data does not match the header")
}

/// Owns the grim child for [`grab`]: dropped before the child was reaped,
/// it kills and reaps it, so no early return leaves a process behind.
/// [`ReapGuard::disarm`] marks a child that was reaped anyway, and drop
/// then leaves it alone.
struct ReapGuard {
    child: std::process::Child,
    /// Set once the child was reaped: drop must not kill or wait again.
    reaped: bool,
}

impl ReapGuard {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// The child was reaped: mark it so drop leaves it alone.
    fn disarm(&mut self) {
        self.reaped = true;
    }
}

impl Drop for ReapGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// One `grim` grab of the monitor named `output`, as an RGBA image at the
/// monitor's physical size.
///
/// Runs `grim -o <output> -t ppm -` and reads its PPM from stdout while grim
/// runs. No `-s` scale factor is passed: grim scales in software, and that
/// is slow on some scales (measured on a 4K monitor: 0.35 s per frame at
/// scale 1.5, against 0.04 s at full physical resolution). The image is
/// ~25 MB for a 4K monitor, far larger than a pipe buffer, so waiting for
/// the child to exit before reading would deadlock. The frames are scaled
/// down before they are encoded or shown (`encode_frame`), and input works
/// in logical points, not frame pixels.
///
/// # Errors
///
/// Returns an error if grim cannot be spawned, does not finish within
/// [`GRAB_TIMEOUT`] (the child is killed), exits non-zero (the message
/// includes grim's stderr), or writes something [`parse_ppm`] cannot parse.
pub fn grab(output: &str) -> anyhow::Result<RgbaImage> {
    let child = std::process::Command::new("grim")
        .args(["-o", output, "-t", "ppm", "-"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!(
                "grim is not installed; it is needed for screen capture on Hyprland"
            ),
            _ => anyhow!("could not run grim: {e}"),
        })?;
    // Owns the child until it is reaped: every early return below kills and
    // reaps it on the way out (see `ReapGuard`).
    let mut guard = ReapGuard::new(child);
    let mut stdout = guard
        .child
        .stdout
        .take()
        .context("grim's stdout is not piped")?;
    let mut stderr = guard
        .child
        .stderr
        .take()
        .context("grim's stderr is not piped")?;
    let deadline = Instant::now() + GRAB_TIMEOUT;
    // Read stdout and stderr on their own threads while grim runs (see
    // above): both fill a pipe buffer at 4K, and a full stderr would block
    // grim just as a full stdout would. The main side waits on each channel
    // for the rest of the limit; a child that runs out of it is killed and
    // reaped by the guard on the way out.
    let (stx, srx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let io = stdout.read_to_end(&mut buf);
        // A failed send means the caller gave up on the grab.
        let _ = stx.send((buf, io));
    });
    let (etx, erx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let io = stderr.read_to_string(&mut buf);
        let _ = etx.send((buf, io));
    });
    let (bytes, io) =
        match srx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(pair) => pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                bail!("grim timed out after {} s", GRAB_TIMEOUT.as_secs());
            }
            // The sender is dropped without sending only if the thread died.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("grim's output reader thread panicked")
            }
        };
    io.context("reading grim's output")?;
    //grim has closed its stdout and is on its way out: collect what it wrote
    // to stderr, within the same limit.
    let (stderr_text, _) =
        match erx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(pair) => pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                bail!("grim timed out after {} s", GRAB_TIMEOUT.as_secs());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("grim's output reader thread panicked")
            }
        };
    // Reap the child, within the same limit: it has closed its stdout, so
    // this is normally instant.
    let status = loop {
        match guard.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    bail!("grim timed out after {} s", GRAB_TIMEOUT.as_secs());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => bail!("waiting for grim: {e}"),
        }
    };
    guard.disarm();
    if !status.success() {
        bail!("grim failed: {}", stderr_text.trim());
    }
    parse_ppm(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x1 binary PPM with a comment line in the header: red, then blue.
    const PPM: &[u8] = b"P6\n# a comment\n2 1\n255\n\xFF\x00\x00\x00\x00\xFF";

    #[test]
    fn parses_a_binary_ppm_with_a_header_comment() {
        let img = parse_ppm(PPM).unwrap();
        assert_eq!(img.dimensions(), (2, 1));
        assert_eq!(img.get_pixel(0, 0), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(img.get_pixel(1, 0), &image::Rgba([0, 0, 255, 255]));
    }

    #[test]
    fn rejects_ascii_p3() {
        assert!(parse_ppm(b"P3\n2 1\n255\n1 2 3 4 5 6").is_err());
    }

    #[test]
    fn rejects_a_16bit_maxval() {
        assert!(parse_ppm(b"P6\n2 1\n65535\n\x00\x00\x00\x00\x00\x00").is_err());
    }

    #[test]
    fn rejects_truncated_pixel_data() {
        // The header says 6 bytes of pixels; only 3 follow.
        assert!(parse_ppm(b"P6\n2 1\n255\n\xFF\x00\x00").is_err());
    }

    /// Wait (up to 1 s) for the process with `pid` to leave /proc: a reaped
    /// process has no entry there, a zombie still does.
    fn assert_reaped(pid: u32) {
        let path = format!("/proc/{pid}");
        let proc = std::path::Path::new(&path);
        for _ in 0..100 {
            if !proc.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("process {pid} is still around after the guard dropped");
    }

    /// The guard kills and reaps a still-running child on drop, so a `grab`
    /// that fails partway never leaves a grim process behind.
    #[test]
    fn the_guard_kills_and_reaps_a_running_child() {
        let child = std::process::Command::new("sleep")
            .args(["5"])
            .spawn()
            .expect("could not spawn sleep");
        let pid = child.id();
        drop(ReapGuard::new(child));
        assert_reaped(pid);
    }

    /// A child that exited on its own is reaped, not left a zombie, when
    /// the guard drops.
    #[test]
    fn the_guard_reaps_a_child_that_already_exited() {
        let child = std::process::Command::new("true")
            .spawn()
            .expect("could not spawn true");
        let pid = child.id();
        drop(ReapGuard::new(child));
        assert_reaped(pid);
    }

    /// Hardware test: `grab_main` captures the input backend's target
    /// monitor at its physical size, with real (not flat) content, and the
    /// feed's per-frame work stays quick. Only reads the screen; needs
    /// Hyprland and grim.
    #[test]
    #[ignore = "captures the real screen with grim; needs Hyprland"]
    fn hardware_grabs_the_target_monitor() {
        let _serial = crate::control::linux::HARDWARE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let name = crate::control::linux::target_output().expect("no target monitor");
        // The target's physical size, from the same hyprctl output the input
        // backend reads.
        let out = std::process::Command::new("hyprctl")
            .args(["monitors", "-j"])
            .output()
            .expect("could not run hyprctl");
        assert!(out.status.success(), "hyprctl monitors failed");
        let monitors: Vec<serde_json::Value> =
            serde_json::from_slice(&out.stdout).expect("invalid hyprctl JSON");
        let monitor = monitors
            .iter()
            .find(|m| m["name"].as_str() == Some(name.as_str()))
            .unwrap_or_else(|| panic!("hyprctl lists no monitor named {name}"));
        let (width, height) = (
            monitor["width"].as_u64().expect("monitor has no width"),
            monitor["height"].as_u64().expect("monitor has no height"),
        );
        // A 90/270-degree rotation (transform 1/3/5/7) swaps the axes.
        let (w, h) = match monitor["transform"].as_i64().unwrap_or(0) {
            1 | 3 | 5 | 7 => (height as u32, width as u32),
            _ => (width as u32, height as u32),
        };

        for _ in 0..10 {
            let img = crate::capture::grab_main().expect("grab_main failed");
            assert_eq!(img.dimensions(), (w, h), "wrong size for {name}");
            // Not one flat colour: a few hundred samples, at least two
            // distinct pixel values.
            let stride = ((img.width() as usize) * (img.height() as usize) / 300).max(1);
            let mut seen = std::collections::HashSet::new();
            for px in img.pixels().step_by(stride) {
                seen.insert(px.0);
                if seen.len() >= 2 {
                    break;
                }
            }
            assert!(
                seen.len() >= 2,
                "the capture of {name} is one flat colour"
            );
        }

        // Timing only, never asserted: the feed's per-frame work, stage by
        // stage.
        let mut grab_ms = Vec::new();
        let mut encode_ms = Vec::new();
        for _ in 0..10 {
            let t = Instant::now();
            let img = crate::capture::grab_main().expect("grab_main failed");
            grab_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            let t = Instant::now();
            let _frame = crate::capture::encode_frame(&img, 1280, 80);
            encode_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let median = |mut ms: Vec<f64>| {
            ms.sort_by(f64::total_cmp);
            ms[ms.len() / 2]
        };
        eprintln!(
            "grab_main: median {:.1} ms, encode_frame: median {:.1} ms",
            median(grab_ms),
            median(encode_ms)
        );
    }
}