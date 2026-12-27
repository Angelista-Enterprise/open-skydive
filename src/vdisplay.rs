//! A virtual display for the closed lid.
//!
//! With the lid closed and no monitor plugged in, macOS turns the built-in
//! panel off and has no display left: nothing to capture, nowhere for windows
//! to be. So while the lid is closed (and the Mac kept awake), the app makes
//! a display in software, the way DeskPad and BetterDisplay do, with
//! CoreGraphics' `CGVirtualDisplay`. macOS moves the desktop onto it; the live
//! feed follows the main display, so the phone keeps seeing and clicking. It
//! goes away when the lid opens.
//!
//! `CGVirtualDisplay` is a private API: every class is looked up at run time,
//! and when it is missing (a future macOS) this just says so and does nothing.

#[cfg(target_os = "macos")]
mod mac {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSArray, NSSize, NSString};

    type Config = *mut std::ffi::c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayIsBuiltin(d: u32) -> bool;
        fn CGDisplayIsActive(d: u32) -> bool;
        fn CGDisplayIsAsleep(d: u32) -> bool;
        fn CGDisplayMirrorsDisplay(d: u32) -> u32;
        fn CGDisplayPixelsWide(d: u32) -> usize;
        fn CGBeginDisplayConfiguration(config: *mut Config) -> i32;
        fn CGConfigureDisplayMirrorOfDisplay(config: Config, d: u32, master: u32) -> i32;
        fn CGCompleteDisplayConfiguration(config: Config, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(config: Config) -> i32;
    }

    #[cfg(feature = "bench")]
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGConfigureDisplayOrigin(config: Config, d: u32, x: i32, y: i32) -> i32;
    }

    /// Undone by macOS when the app quits, even if it crashes: the built-in
    /// screen never stays stuck mirroring a display that no longer exists.
    const FOR_APP_ONLY: u32 = 0;

    fn online() -> Vec<u32> {
        let mut ids = [0u32; 16];
        let mut n = 0u32;
        if unsafe { CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
            return Vec::new();
        }
        ids[..n as usize].to_vec()
    }

    /// One line on every display, for the log: which is main, built in,
    /// active, asleep, and what each mirrors.
    pub fn report() -> String {
        let main = unsafe { CGMainDisplayID() };
        let list: Vec<String> = online()
            .into_iter()
            .map(|d| unsafe {
                let mut f = format!("{d}:{}px", CGDisplayPixelsWide(d));
                if d == main { f += ",main" }
                if CGDisplayIsBuiltin(d) { f += ",builtin" }
                if !CGDisplayIsActive(d) { f += ",inactive" }
                if CGDisplayIsAsleep(d) { f += ",asleep" }
                let m = CGDisplayMirrorsDisplay(d);
                if m != 0 { f += &format!(",mirrors {m}") }
                f
            })
            .collect();
        format!("displays [{}]", list.join(" "))
    }

    /// Make every built-in screen mirror `master` (or stop mirroring, with 0).
    fn mirror_builtin(master: u32) -> anyhow::Result<()> {
        unsafe {
            let mut cfg: Config = std::ptr::null_mut();
            if CGBeginDisplayConfiguration(&mut cfg) != 0 {
                anyhow::bail!("couldn't start a display change");
            }
            for d in online() {
                if CGDisplayIsBuiltin(d) && d != master {
                    let e = CGConfigureDisplayMirrorOfDisplay(cfg, d, master);
                    if e != 0 {
                        CGCancelDisplayConfiguration(cfg);
                        anyhow::bail!("macOS refused to mirror display {d} (error {e})");
                    }
                }
            }
            let e = CGCompleteDisplayConfiguration(cfg, FOR_APP_ONLY);
            if e != 0 {
                anyhow::bail!("macOS refused the display change (error {e})");
            }
        }
        Ok(())
    }

    unsafe extern "C" {
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut AnyObject;
    }

    /// A live virtual display; dropping it removes the display.
    pub struct VirtualDisplay {
        _display: Retained<AnyObject>,
        pub id: u32,
        /// The built-in screen mirrors this one (undone on drop).
        leading: bool,
    }

    // Only kept alive and released; CoreGraphics does its work on its own queue.
    unsafe impl Send for VirtualDisplay {}

    fn class(name: &std::ffi::CStr) -> anyhow::Result<&'static AnyClass> {
        AnyClass::get(name).ok_or_else(|| {
            anyhow::anyhow!("this macOS has no {} (virtual displays unavailable)", name.to_string_lossy())
        })
    }

    impl VirtualDisplay {
        /// A display of `width` x `height` points, drawn at 2x like a Retina panel.
        pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
            let (desc_c, disp_c, set_c, mode_c) = (
                class(c"CGVirtualDisplayDescriptor")?,
                class(c"CGVirtualDisplay")?,
                class(c"CGVirtualDisplaySettings")?,
                class(c"CGVirtualDisplayMode")?,
            );
            unsafe {
                let desc: Retained<AnyObject> = msg_send![desc_c, new];
                let queue = dispatch_get_global_queue(0, 0);
                let _: () = msg_send![&*desc, setDispatchQueue: queue];
                let _: () = msg_send![&*desc, setName: &*NSString::from_str("Open Skydive (lid closed)")];
                let _: () = msg_send![&*desc, setMaxPixelsWide: width * 2];
                let _: () = msg_send![&*desc, setMaxPixelsHigh: height * 2];
                // About a 15-inch panel: the size macOS reports, not the pixels.
                let mm = NSSize::new(330.0, 330.0 * height as f64 / width as f64);
                let _: () = msg_send![&*desc, setSizeInMillimeters: mm];
                let _: () = msg_send![&*desc, setVendorID: 0x5344u32];
                let _: () = msg_send![&*desc, setProductID: 0x4c44u32];
                let _: () = msg_send![&*desc, setSerialNum: 1u32];

                let display: Option<Retained<AnyObject>> =
                    msg_send![msg_send![disp_c, alloc], initWithDescriptor: &*desc];
                let display = display.ok_or_else(|| anyhow::anyhow!("macOS refused the virtual display"))?;

                let mode: Option<Retained<AnyObject>> = msg_send![
                    msg_send![mode_c, alloc],
                    initWithWidth: width, height: height, refreshRate: 60.0f64
                ];
                let mode = mode.ok_or_else(|| anyhow::anyhow!("macOS refused the display mode"))?;
                let settings: Retained<AnyObject> = msg_send![set_c, new];
                let _: () = msg_send![&*settings, setHiDPI: 1u32];
                let modes = NSArray::from_retained_slice(&[mode]);
                let _: () = msg_send![&*settings, setModes: &*modes];
                let ok: Bool = msg_send![&*display, applySettings: &*settings];
                if !ok.as_bool() {
                    anyhow::bail!("macOS refused the virtual display's settings");
                }
                let id: u32 = msg_send![&*display, displayID];
                log::info!("vdisplay: made display {id} ({width}x{height} points)");
                Ok(Self { _display: display, id, leading: false })
            }
        }
    }

    impl VirtualDisplay {
        /// Makes this the main display with the others to its right, on a Mac with no built-in screen: a test aid.
        #[cfg(feature = "bench")]
        pub fn lead(&self) -> anyhow::Result<()> {
            // SAFETY: the configuration is begun, and completed or cancelled, here.
            unsafe {
                let mut cfg: Config = std::ptr::null_mut();
                anyhow::ensure!(CGBeginDisplayConfiguration(&mut cfg) == 0, "couldn't start a display change");
                let mut x = CGDisplayPixelsWide(self.id) as i32;
                let mut e = CGConfigureDisplayOrigin(cfg, self.id, 0, 0);
                for d in online().into_iter().filter(|d| *d != self.id) {
                    e = e.max(CGConfigureDisplayOrigin(cfg, d, x, 0));
                    x += CGDisplayPixelsWide(d) as i32;
                }
                if e != 0 {
                    CGCancelDisplayConfiguration(cfg);
                    anyhow::bail!("macOS refused to move the displays (error {e})");
                }
                anyhow::ensure!(CGCompleteDisplayConfiguration(cfg, FOR_APP_ONLY) == 0, "macOS refused the display change");
            }
            Ok(())
        }

        /// Put the whole desktop on this display: the built-in screen mirrors
        /// it, so every window moves here at the same size, and this becomes
        /// the main display. With the lid closed the built-in panel is dark
        /// (or gone), so this is the screen that is drawn, captured and clicked.
        pub fn take_over(&mut self) -> anyhow::Result<()> {
            mirror_builtin(self.id)?;
            self.leading = true;
            Ok(())
        }
    }

    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            if self.leading && let Err(e) = mirror_builtin(0) {
                log::warn!("vdisplay: couldn't hand the desktop back: {e:#}");
            }
            log::info!("vdisplay: removing display {}", self.id);
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::{report, VirtualDisplay};

#[cfg(test)]
mod tests {
    /// Makes a virtual display for a moment and checks macOS treats it as a
    /// real one: listed, and captured. It briefly adds a screen to the
    /// desktop, so it is run by hand.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn makes_a_display_that_can_be_captured() {
        let before = xcap::Monitor::all().unwrap().len();
        let vd = super::VirtualDisplay::new(1280, 800).expect("virtual display");
        let mut found = None;
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            found = xcap::Monitor::all().unwrap().into_iter().find(|m| m.id().ok() == Some(vd.id));
            if found.is_some() {
                break;
            }
        }
        let m = found.expect("the virtual display is listed");
        assert_eq!(m.width().unwrap(), 1280);
        let img = m.capture_image().expect("captured");
        assert!(img.width() >= 1280, "captured {}x{}", img.width(), img.height());
        drop(vd);
        let mut gone = false;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if xcap::Monitor::all().unwrap().len() == before {
                gone = true;
                break;
            }
        }
        assert!(gone, "removed again");
    }

    /// The lid-closed handover, with the lid open: the built-in screen
    /// mirrors the virtual one, which becomes main and shows the desktop's
    /// windows; then everything goes back. The screen flickers while it runs.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn takes_over_the_desktop_and_gives_it_back() {
        use std::time::Duration;
        let main_before = xcap::Monitor::all().unwrap().into_iter().find(|m| m.is_primary().unwrap_or(false)).unwrap().id().unwrap();
        eprintln!("before: {}", super::report());
        let sp = "/private/tmp/claude-501/s/544125623584/scratchpad";
        crate::capture::LiveFeed::primary_monitor().unwrap().capture_image().unwrap().save(format!("{sp}/vd-before.png")).ok();
        let mut vd = super::VirtualDisplay::new(1470, 956).expect("virtual display");
        std::thread::sleep(Duration::from_secs(2));
        vd.take_over().expect("take over");
        std::thread::sleep(Duration::from_secs(3));
        eprintln!("taken over: {}", super::report());
        let main = crate::capture::LiveFeed::primary_monitor().unwrap();
        eprintln!("capture would use display {}", main.id().unwrap());
        main.capture_image().expect("captured").save(format!("{sp}/vd-takeover.png")).ok();
        std::thread::sleep(Duration::from_secs(4));
        main.capture_image().expect("captured").save(format!("{sp}/vd-takeover-later.png")).ok();
        let id = vd.id;
        drop(vd);
        std::thread::sleep(Duration::from_secs(3));
        eprintln!("after: {}", super::report());
        assert_eq!(main.id().unwrap(), id, "the virtual display became the one captured");
        let main_after = xcap::Monitor::all().unwrap().into_iter().find(|m| m.is_primary().unwrap_or(false)).unwrap().id().unwrap();
        assert_eq!(main_after, main_before, "the built-in screen is main again");
    }
}
