//! Touch ID, or the Mac's password, after a yes. A program can click a button or send a line, but it has no finger.

use crossbeam_channel::Receiver;

/// The window of macOS that asks for the owner's finger. It closes when this is dropped.
pub struct Touch {
    said: Receiver<bool>,
    #[cfg(all(target_os = "macos", not(test)))]
    window: objc2::rc::Retained<objc2::runtime::NSObject>,
}

impl Touch {
    /// None while it waits. False: the owner closed it, or this Mac cannot ask.
    pub fn said(&self) -> Option<bool> {
        match self.said.try_recv() {
            Ok(yes) => Some(yes),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(_) => Some(false),
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
impl Drop for Touch {
    fn drop(&mut self) {
        // SAFETY: a live LAContext, whose `invalidate` takes and gives nothing.
        unsafe { objc2::msg_send![&*self.window, invalidate] }
    }
}

#[cfg(target_os = "macos")]
#[link(name = "LocalAuthentication", kind = "framework")]
unsafe extern "C" {}

/// Asks for it. macOS shows “Open Skydive is trying to” before `what`.
#[cfg(all(target_os = "macos", not(test)))]
pub fn ask(what: &str) -> Touch {
    use objc2::runtime::{Bool, NSObject};
    use objc2::{class, msg_send, rc::Retained};
    /// Touch ID, a watch that the owner paired, or the password. Never a click alone.
    const OWNER: isize = 2;
    let (tx, said) = crossbeam_channel::bounded(1);
    let reply = block2::RcBlock::new(move |yes: Bool, _why: *mut NSObject| {
        let _ = tx.try_send(yes.as_bool());
    });
    let what = objc2_foundation::NSString::from_str(&format!("do this: {what}"));
    // SAFETY: LAContext's own `new` and `evaluatePolicy:localizedReason:reply:`, with a block of the type it documents,
    // which it copies.
    let window: Retained<NSObject> = unsafe {
        let window: Retained<NSObject> = msg_send![class!(LAContext), new];
        // A test build runs with no one there (`scripts/screen-round.mjs`).
        if cfg!(feature = "bench") {
            reply.call((Bool::YES, std::ptr::null_mut()));
        } else {
            let _: () = msg_send![&*window, evaluatePolicy: OWNER, localizedReason: &*what, reply: &*reply];
        }
        window
    };
    Touch { said, window }
}

/// No such window there: the yes itself counts.
#[cfg(all(not(target_os = "macos"), not(test)))]
pub fn ask(_: &str) -> Touch {
    let (tx, said) = crossbeam_channel::bounded(1);
    let _ = tx.try_send(true);
    Touch { said }
}

#[cfg(test)]
pub use made_up::ask;

/// A finger for a test: what the next windows get.
#[cfg(test)]
pub mod made_up {
    use super::Touch;
    use std::cell::RefCell;

    thread_local!(static FINGERS: RefCell<(Vec<Option<bool>>, Vec<String>)> = const { RefCell::new((Vec::new(), Vec::new())) });

    /// In this order: a touch, a closed window, or nothing (None). After these each window gets a touch.
    pub fn fingers(next: &[Option<bool>]) {
        FINGERS.with_borrow_mut(|f| *f = (next.iter().rev().copied().collect(), Vec::new()));
    }

    /// What the windows since then asked.
    pub fn asked() -> Vec<String> {
        FINGERS.with_borrow(|f| f.1.clone())
    }

    pub fn ask(what: &str) -> Touch {
        let (tx, said) = crossbeam_channel::bounded(1);
        let finger = FINGERS.with_borrow_mut(|f| {
            f.1.push(what.into());
            f.0.pop().unwrap_or(Some(true))
        });
        match finger {
            Some(yes) => drop(tx.try_send(yes)),
            // It stays open: the sender lives on.
            None => std::mem::forget(tx),
        }
        Touch { said }
    }
}
