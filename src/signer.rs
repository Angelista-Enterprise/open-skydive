//! Who is at the other end of the bridge. Any program of this user can reach the socket, so the owner's answer to a
//! question counts only from Gnomon, signed by who signed this app.

#[cfg(target_os = "macos")]
pub use mac::gnomon;

#[cfg(all(unix, not(target_os = "macos")))]
pub fn gnomon(_: &std::os::unix::net::UnixStream) -> bool {
    false
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::Retained;
    use objc2_foundation::{NSData, NSDictionary, NSObject, NSString};
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::ptr::{from_ref, null};

    /// Gnomon, and its service, which brings an answer from the owner's phone.
    const GNOMON: &[&str] = &["dev.sundial-rust.gnomon", "dev.sundial-rust.runner"];

    type Ref = *const c_void;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: &'static NSString;
        fn SecCodeCopySelf(flags: u32, code: *mut Ref) -> i32;
        fn SecCodeCopyDesignatedRequirement(code: Ref, flags: u32, rule: *mut Ref) -> i32;
        fn SecCodeCopyGuestWithAttributes(host: Ref, attributes: Ref, flags: u32, code: *mut Ref) -> i32;
        fn SecCodeCheckValidity(code: Ref, flags: u32, rule: Ref) -> i32;
        fn SecRequirementCopyString(rule: Ref, flags: u32, text: *mut Ref) -> i32;
        fn SecRequirementCreateWithString(text: Ref, flags: u32, rule: *mut Ref) -> i32;
    }
    unsafe extern "C" {
        fn getsockopt(fd: i32, level: i32, name: i32, value: *mut c_void, len: *mut u32) -> i32;
    }

    pub fn gnomon(conn: &UnixStream) -> bool {
        own_rule().is_some_and(|own| GNOMON.iter().filter_map(|id| rule_for(&own, id)).any(|rule| fits(conn, &rule)))
    }

    /// This app's own signing rule with another id in it. None when it names no signer: such a build trusts no program.
    fn rule_for(own: &str, id: &str) -> Option<String> {
        let signer = own.strip_prefix("identifier \"")?.split_once("\" and ")?.1;
        Some(format!("identifier \"{id}\" and ({signer})"))
    }

    /// What a call gives back that its caller owns.
    fn made<T: objc2::Message>(call: impl FnOnce(*mut Ref) -> i32) -> Option<Retained<T>> {
        let mut out = null();
        // Each of these is a Core Foundation object, which is an Objective-C one too.
        if call(&mut out) == 0 { unsafe { Retained::from_raw(out.cast_mut().cast()) } } else { None }
    }

    fn at<T>(o: &T) -> Ref {
        from_ref(o).cast()
    }

    fn own_rule() -> Option<String> {
        unsafe {
            let me = made::<NSObject>(|out| SecCodeCopySelf(0, out))?;
            let rule = made::<NSObject>(|out| SecCodeCopyDesignatedRequirement(at(&*me), 0, out))?;
            Some(made::<NSString>(|out| SecRequirementCopyString(at(&*rule), 0, out))?.to_string())
        }
    }

    /// The program at the other end, by its audit token and not its pid: a pid can be another program's by now.
    fn peer(conn: &UnixStream) -> Option<Retained<NSObject>> {
        const SOL_LOCAL: i32 = 0;
        const LOCAL_PEERTOKEN: i32 = 6;
        let (mut token, mut len) = ([0u8; 32], 32);
        unsafe {
            let got = getsockopt(conn.as_raw_fd(), SOL_LOCAL, LOCAL_PEERTOKEN, token.as_mut_ptr().cast(), &mut len);
            let who = NSDictionary::from_slices(&[kSecGuestAttributeAudit], &[&*NSData::with_bytes(&token)]);
            if got == 0 && len == 32 { made(|out| SecCodeCopyGuestWithAttributes(null(), at(&*who), 0, out)) } else { None }
        }
    }

    /// Whether that program runs unchanged and is signed as `rule` says.
    fn fits(conn: &UnixStream, rule: &str) -> bool {
        let text = NSString::from_str(rule);
        let rule = made::<NSObject>(|out| unsafe { SecRequirementCreateWithString(at(&*text), 0, out) });
        peer(conn).zip(rule).is_some_and(|(code, rule)| unsafe { SecCodeCheckValidity(at(&*code), 0, at(&*rule)) == 0 })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_other_end_is_known_by_its_signature() {
            let path = std::env::temp_dir().join(format!("osd-signer-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let mut nc = std::process::Command::new("/usr/bin/nc").arg("-U").arg(&path).stdin(std::process::Stdio::piped()).spawn().unwrap();
            let (conn, _) = listener.accept().unwrap();
            assert!(fits(&conn, "identifier \"com.apple.nc\" and anchor apple"));
            // Another id, the right id with another signer, and no rule at all.
            let other_signer = "identifier \"com.apple.nc\" and certificate leaf[subject.CN] = \"Mira Bakker\"";
            for other in ["identifier \"dev.sundial-rust.gnomon\" and anchor apple", other_signer, "no rule", ""] {
                assert!(!fits(&conn, other), "{other}");
            }
            assert!(!gnomon(&conn));
            nc.kill().unwrap();
            nc.wait().unwrap();
            assert!(!fits(&conn, "identifier \"com.apple.nc\" and anchor apple"), "it is gone");
            std::fs::remove_file(&path).unwrap();
        }

        #[test]
        fn gnomon_has_the_signer_of_this_app() {
            let own = "identifier \"dev.openskydive.app\" and anchor apple generic and certificate leaf[subject.OU] = PUZZLEBOX";
            assert_eq!(rule_for(own, GNOMON[0]).unwrap(), "identifier \"dev.sundial-rust.gnomon\" and (anchor apple generic and certificate leaf[subject.OU] = PUZZLEBOX)");
            // A build with no signer, as of these tests, has only its own hash.
            for none in ["cdhash H\"00ff\"", "anchor apple generic or identifier \"x\"", ""] {
                assert!(rule_for(none, GNOMON[0]).is_none(), "{none}");
            }
            let own = own_rule();
            assert!(own.as_ref().is_none_or(|own| rule_for(own, GNOMON[0]).is_none()), "{own:?}");
        }
    }
}
