//! Keeping the Mac awake while the agent works, and (when the user turns it
//! on) with the lid closed.
//!
//! - While a task or a live call runs, `caffeinate` holds off idle, display
//!   and system sleep, and lets go a little after the work ends. It is tied
//!   to this process (`-w`), so it can't outlive the app.
//! - A closed lid sleeps the Mac whatever any app holds, unless sleep is
//!   turned off system-wide (`pmset disablesleep 1`). That needs an admin
//!   password, so it is only ever done from the settings switch, by the
//!   user, with macOS asking for the password.

use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::shared::Shared;

/// How long to stay awake after the work ends (a follow-up often comes).
pub const GRACE: Duration = Duration::from_secs(60);

/// Whether to hold the Mac awake: while working, and for `GRACE` after.
pub fn want(enabled: bool, working: bool, idle_since: Option<Instant>, now: Instant) -> bool {
    enabled && (working || idle_since.is_some_and(|t| now.duration_since(t) < GRACE))
}

/// `pmset -g` says system sleep is off (the lid can close and it works on).
pub fn sleep_disabled(pmset: &str) -> bool {
    pmset.lines().any(|l| {
        let mut w = l.split_whitespace();
        w.next() == Some("SleepDisabled") && w.next() == Some("1")
    })
}

/// `ioreg` says the lid is closed.
pub fn clamshell_closed(ioreg: &str) -> Option<bool> {
    let line = ioreg.lines().find(|l| l.contains("\"AppleClamshellState\""))?;
    Some(line.trim_end().ends_with("Yes"))
}

/// One line for `--display-probe`: the lid, the displays macOS reports, and
/// what a capture of the main one gives (size and mean brightness, so a
/// black frame shows as a low mean).
pub fn display_report() -> String {
    let ioreg = Command::new("/usr/sbin/ioreg").args(["-r", "-k", "AppleClamshellState", "-d", "4"]).output();
    let lid = match ioreg.ok().and_then(|o| clamshell_closed(&String::from_utf8_lossy(&o.stdout))) {
        Some(true) => "closed",
        Some(false) => "open",
        None => "?",
    };
    let displays = match xcap::Monitor::all() {
        Ok(ms) => ms
            .iter()
            .map(|m| {
                format!(
                    "{}{} {}x{}{}",
                    m.name().unwrap_or_default(),
                    if m.is_builtin().unwrap_or(false) { " (built-in)" } else { "" },
                    m.width().unwrap_or(0),
                    m.height().unwrap_or(0),
                    if m.is_primary().unwrap_or(false) { " main" } else { "" },
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
        Err(e) => format!("error: {e}"),
    };
    let capture = match crate::capture::LiveFeed::primary_monitor().and_then(|m| Ok(m.capture_image()?)) {
        Ok(img) => {
            let (mut sum, mut n) = (0u64, 0u64);
            for p in img.pixels().step_by(97) {
                sum += (p[0] as u64 * 30 + p[1] as u64 * 59 + p[2] as u64 * 11) / 100;
                n += 1;
            }
            format!("{}x{} mean={}", img.width(), img.height(), sum / n.max(1))
        }
        Err(e) => format!("failed: {e:#}"),
    };
    format!(
        "{} lid={lid} sleep_off={} displays=[{displays}] capture={capture}",
        chrono::Local::now().format("%H:%M:%S"),
        lid_mode()
    )
}

/// Whether the Mac keeps running with the lid closed right now.
pub fn lid_mode() -> bool {
    Command::new("/usr/bin/pmset")
        .arg("-g")
        .output()
        .map(|o| sleep_disabled(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false)
}

/// Turn system sleep off (on = true) or back on. macOS asks the user for an
/// admin password; cancelling it is an error.
pub fn set_lid_mode(on: bool) -> anyhow::Result<()> {
    let script = format!(
        "do shell script \"/usr/bin/pmset -a disablesleep {}\" with administrator privileges",
        if on { 1 } else { 0 }
    );
    let out = Command::new("/usr/bin/osascript").args(["-e", &script]).output()?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    log::info!("awake: system sleep {}", if on { "off (lid can close)" } else { "back on" });
    Ok(())
}

struct Hold(Option<Child>);

impl Hold {
    fn set(&mut self, on: bool) {
        match (on, self.0.is_some()) {
            (true, false) => {
                // -d display, -i idle, -s system (on power); -w: ends with us.
                let pid = std::process::id().to_string();
                match Command::new("/usr/bin/caffeinate").args(["-d", "-i", "-s", "-w", &pid]).spawn() {
                    Ok(c) => {
                        log::info!("awake: holding the Mac awake while working");
                        self.0 = Some(c);
                    }
                    Err(e) => log::warn!("awake: caffeinate failed: {e}"),
                }
            }
            (false, true) => {
                if let Some(mut c) = self.0.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                log::info!("awake: let go");
            }
            _ => {}
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Watch for work and hold the Mac awake during it.
pub fn start(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("awake".into())
        .spawn(move || {
            let mut hold = Hold(None);
            let mut idle_since: Option<Instant> = None;
            loop {
                // A phone watching the screen counts as work: the Mac mustn't sleep under it.
                let working = shared.running.load(Ordering::Relaxed)
                    || shared.live.load(Ordering::Relaxed)
                    || crate::phone::connected();
                let now = Instant::now();
                if working {
                    idle_since = None;
                } else if hold.0.is_some() && idle_since.is_none() {
                    idle_since = Some(now);
                }
                let enabled = shared.config.read().behavior.stay_awake;
                hold.set(want(enabled, working, idle_since, now));
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_lid() {
        assert_eq!(clamshell_closed("  | \"AppleClamshellState\" = Yes\n"), Some(true));
        assert_eq!(clamshell_closed("  | \"AppleClamshellState\" = No\n"), Some(false));
        assert_eq!(clamshell_closed("nothing"), None);
    }

    #[test]
    fn awake_while_working_and_a_minute_after() {
        let t = Instant::now();
        assert!(want(true, true, None, t));
        assert!(!want(true, false, None, t));
        assert!(want(true, false, Some(t), t + Duration::from_secs(30)));
        assert!(!want(true, false, Some(t), t + GRACE));
        // Turned off in settings: never.
        assert!(!want(false, true, None, t));
    }

    /// Really holds: `pmset -g assertions` lists caffeinate while held.
    /// `cargo test --release awake_holds -- --ignored`
    #[test]
    #[ignore]
    fn awake_holds() {
        let held = || {
            let o = Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
            let me = std::process::id().to_string();
            String::from_utf8_lossy(&o.stdout).lines().any(|l| l.contains("caffeinate") && l.contains(&me))
        };
        let mut h = Hold(None);
        h.set(true);
        std::thread::sleep(Duration::from_millis(500));
        assert!(held(), "caffeinate not listed while held");
        h.set(false);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!held(), "still held after letting go");
    }

    #[test]
    fn lid_mode_is_read_from_pmset() {
        let on = "System-wide power settings:\n SleepDisabled\t\t1\nCurrently in use:\n sleep 1\n";
        let off = "System-wide power settings:\n SleepDisabled\t\t0\n";
        assert!(sleep_disabled(on));
        assert!(!sleep_disabled(off));
        assert!(!sleep_disabled(""));
    }
}
