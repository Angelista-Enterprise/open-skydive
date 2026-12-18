//! Move the bar window under Hyprland.
//!
//! Wayland does not let an app move its own window, so winit's
//! `ViewportCommand::OuterPosition` does nothing on Hyprland and the
//! compositor centres the floating bar on the monitor. This module runs
//! `hyprctl dispatch movewindowpixel` on a background thread instead, so the
//! UI thread is never blocked. Positions are relative to the target monitor;
//! the worker thread reads the monitor's origin itself, not the caller.

use super::BAR_TITLE;

/// The `hyprctl` arguments moving the bar so its top-left is at the global
/// layout position `x`, `y`: the position is absolute (`exact`), the window
/// matched by its title.
fn move_args(x: i32, y: i32) -> [String; 3] {
    [
        "dispatch".to_string(),
        "movewindowpixel".to_string(),
        format!("exact {x} {y},title:^({BAR_TITLE})$"),
    ]
}

/// Move the bar so its top-left is at (`x`, `y`) relative to the target
/// monitor's top-left.
///
/// Does nothing when `HYPRLAND_INSTANCE_SIGNATURE` is unset or empty (not a
/// Hyprland session). The monitor origin is read on a lazily started
/// background thread, which also runs the `hyprctl` call, so the caller is
/// never blocked: positions sent in quick succession collapse to the newest
/// one, a global position equal to the last applied one is skipped (a monitor
/// change still moves the window), and errors are ignored.
pub fn move_bar(x: f32, y: f32) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none_or(|v| v.is_empty()) {
        return;
    }
    static SENDER: std::sync::OnceLock<std::sync::mpsc::Sender<(f32, f32)>> =
        std::sync::OnceLock::new();
    let tx = SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(f32, f32)>();
        std::thread::spawn(move || {
            let mut last: Option<(i32, i32)> = None;
            while let Ok(mut newest) = rx.recv() {
                // Keep draining so only the newest position is applied.
                while let Ok(p) = rx.try_recv() {
                    newest = p;
                }
                let Some((ox, oy)) = crate::control::linux::target_origin() else {
                    continue;
                };
                let global = (
                    (ox + newest.0 as f64).round() as i32,
                    (oy + newest.1 as f64).round() as i32,
                );
                if last == Some(global) {
                    continue;
                }
                last = Some(global);
                let (x, y) = global;
                let _ = std::process::Command::new("hyprctl")
                    .args(move_args(x, y))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        });
        tx
    });
    let _ = tx.send((x, y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_args_formats_the_dispatch() {
        assert_eq!(
            move_args(3728, 1245),
            [
                "dispatch",
                "movewindowpixel",
                "exact 3728 1245,title:^(Open Skydive Bar)$",
            ]
        );
    }
}