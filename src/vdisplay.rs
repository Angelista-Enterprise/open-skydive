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

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {}

    unsafe extern "C" {
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut AnyObject;
    }

    /// A live virtual display; dropping it removes the display.
    pub struct VirtualDisplay {
        _display: Retained<AnyObject>,
        pub id: u32,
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
                Ok(Self { _display: display, id })
            }
        }
    }

    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            log::info!("vdisplay: removing display {}", self.id);
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::VirtualDisplay;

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
}
