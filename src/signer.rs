//! Who is at the other end of the bridge. Any program of this user can reach the socket, so the owner's answer to a
//! question counts only from Gnomon, signed by who signed this app. A yes counts only from Gnomon's own app, and only
//! when macOS lets no other program put code in it (the hardened runtime). Its service may pass on a no from the phone.
//! Each check is about a [`Token`] that was read once: two programs that share a connection can take turns on it, and a
//! token that is read again in the middle of a check can be the other one's.

/// A program as the kernel knows it (its audit token).
#[cfg(unix)]
pub type Token = [u32; 8];

#[cfg(target_os = "macos")]
pub use mac::{answers, docklane, sealed, token};

#[cfg(all(unix, not(target_os = "macos")))]
pub fn answers(_: &Token, _yes: bool) -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn sealed(_: &Token) -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn docklane(_: &Token) -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn token(_: &std::os::unix::net::UnixStream) -> Option<Token> {
    None
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Token;
    use objc2::rc::Retained;
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSObject, NSString};
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::ptr::{from_ref, null};

    const GNOMON: &str = "dev.sundial-rust.gnomon";
    const SERVICE: &str = "dev.sundial-rust.runner";
    const DOCKLANE: &str = "io.github.mertdurukan.docklane";

    type Ref = *const c_void;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: &'static NSString;
        static kSecCodeInfoCertificates: &'static NSString;
        fn SecCodeCopySigningInformation(code: Ref, flags: u32, info: *mut Ref) -> i32;
        fn SecCertificateCopyData(certificate: Ref) -> *mut NSData;
        fn SecCodeCopySelf(flags: u32, code: *mut Ref) -> i32;
        fn SecCodeCopyDesignatedRequirement(code: Ref, flags: u32, rule: *mut Ref) -> i32;
        fn SecCodeCopyGuestWithAttributes(host: Ref, attributes: Ref, flags: u32, code: *mut Ref) -> i32;
        fn SecCodeCheckValidity(code: Ref, flags: u32, rule: Ref) -> i32;
        fn SecRequirementCopyString(rule: Ref, flags: u32, text: *mut Ref) -> i32;
        fn SecRequirementCreateWithString(text: Ref, flags: u32, rule: *mut Ref) -> i32;
    }
    unsafe extern "C" {
        fn CC_SHA1(data: *const c_void, len: u32, out: *mut u8) -> *mut u8;
        fn getsockopt(fd: i32, level: i32, name: i32, value: *mut c_void, len: *mut u32) -> i32;
        fn csops_audittoken(pid: i32, op: u32, out: *mut c_void, size: usize, token: *const [u32; 8]) -> i32;
    }

    /// Whether that program may give the owner's yes, or their no.
    pub fn answers(who: &Token, yes: bool) -> bool {
        let Some((own, leaf)) = own_rule().zip(own_leaf()) else { return false };
        let is = |id| rule_for(&own, &leaf, id).is_some_and(|rule| fits(who, &rule));
        if yes { is(GNOMON) && state(who).is_some_and(closed) } else { is(GNOMON) || is(SERVICE) }
    }

    /// Whether macOS lets no other program put code in that one.
    pub fn sealed(who: &Token) -> bool {
        state(who).is_some_and(closed)
    }

    /// Whether that is the real Docklane: what it says of the open windows goes to the model.
    pub fn docklane(who: &Token) -> bool {
        let rule = own_rule().zip(own_leaf()).and_then(|(own, leaf)| rule_for(&own, &leaf, DOCKLANE));
        rule.is_some_and(|rule| fits(who, &rule)) && state(who).is_some_and(closed)
    }

    /// Whether a program with these code signing flags runs with the hardened runtime, with no debugger in it now or allowed.
    fn closed(flags: u32) -> bool {
        const VALID: u32 = 0x1;
        const DEBUG_ALLOWED: u32 = 0x4;
        const RUNTIME: u32 = 0x1_0000;
        const DEBUGGED: u32 = 0x1000_0000;
        flags & (VALID | RUNTIME | DEBUG_ALLOWED | DEBUGGED) == VALID | RUNTIME
    }

    /// The code signing flags that the kernel keeps of that program.
    fn state(token: &Token) -> Option<u32> {
        const STATUS: u32 = 0;
        let mut flags = 0u32;
        // The sixth number of an audit token is the pid; the call also looks at its last one, so a new program with
        // that pid does not count.
        let r = unsafe { csops_audittoken(token[5] as i32, STATUS, (&raw mut flags).cast(), 4, token) };
        (r == 0).then_some(flags)
    }

    /// This app's own signing rule with another id in it, and the very certificate (`leaf`) of this app: its own rule names
    /// the signer only, and another certificate can have that name. None when it names no signer: such a build trusts no
    /// program.
    fn rule_for(own: &str, leaf: &str, id: &str) -> Option<String> {
        let signer = own.strip_prefix("identifier \"")?.split_once("\" and ")?.1;
        Some(format!("identifier \"{id}\" and ({signer}) and certificate leaf = H\"{leaf}\""))
    }

    /// The SHA-1 of the certificate that signed this app, as a signing rule has it.
    fn own_leaf() -> Option<String> {
        leaf_of(&*made::<NSObject>(|out| unsafe { SecCodeCopySelf(0, out) })?)
    }

    fn leaf_of(code: &NSObject) -> Option<String> {
        const SIGNING: u32 = 2;
        unsafe {
            let info = made::<NSDictionary<NSString, NSObject>>(|out| SecCodeCopySigningInformation(at(code), SIGNING, out))?;
            let chain = info.objectForKey(kSecCodeInfoCertificates)?;
            // The signer's own certificate is the first one.
            let first = (*Retained::as_ptr(&chain).cast::<NSArray<NSObject>>()).firstObject()?;
            let data = Retained::from_raw(SecCertificateCopyData(at(&*first)))?.to_vec();
            let mut sha = [0u8; 20];
            CC_SHA1(data.as_ptr().cast(), data.len() as u32, sha.as_mut_ptr());
            Some(sha.iter().map(|b| format!("{b:02x}")).collect())
        }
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

    /// The audit token of the program at the other end, and not its pid: a pid can be another program's by now. It is
    /// another one too when the program turns into another (exec).
    pub fn token(conn: &UnixStream) -> Option<Token> {
        const SOL_LOCAL: i32 = 0;
        const LOCAL_PEERTOKEN: i32 = 6;
        let (mut token, mut len) = ([0u32; 8], 32);
        let got = unsafe { getsockopt(conn.as_raw_fd(), SOL_LOCAL, LOCAL_PEERTOKEN, token.as_mut_ptr().cast(), &mut len) };
        (got == 0 && len == 32).then_some(token)
    }

    fn peer(token: &Token) -> Option<Retained<NSObject>> {
        let token: Vec<u8> = token.iter().flat_map(|n| n.to_ne_bytes()).collect();
        unsafe {
            let who = NSDictionary::from_slices(&[kSecGuestAttributeAudit], &[&*NSData::with_bytes(&token)]);
            made(|out| SecCodeCopyGuestWithAttributes(null(), at(&*who), 0, out))
        }
    }

    /// Whether that program runs unchanged and is signed as `rule` says.
    fn fits(who: &Token, rule: &str) -> bool {
        let text = NSString::from_str(rule);
        let rule = made::<NSObject>(|out| unsafe { SecRequirementCreateWithString(at(&*text), 0, out) });
        peer(who).zip(rule).is_some_and(|(code, rule)| unsafe { SecCodeCheckValidity(at(&*code), 0, at(&*rule)) == 0 })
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
            let (open, _) = listener.accept().unwrap();
            let conn = token(&open).unwrap();
            assert!(fits(&conn, "identifier \"com.apple.nc\" and anchor apple"));
            // Another id, the right id with another signer, and no rule at all.
            let other_signer = "identifier \"com.apple.nc\" and certificate leaf[subject.CN] = \"Mira Bakker\"";
            for other in ["identifier \"dev.sundial-rust.gnomon\" and anchor apple", other_signer, "no rule", ""] {
                assert!(!fits(&conn, other), "{other}");
            }
            // The very certificate, read from the program itself, and one that differs in one place.
            let leaf = leaf_of(&peer(&conn).unwrap()).unwrap();
            let mut other = leaf.clone();
            other.replace_range(..1, if leaf.starts_with('0') { "1" } else { "0" });
            let rule = |leaf: &str| rule_for("identifier \"dev.openskydive.app\" and anchor apple", leaf, "com.apple.nc").unwrap();
            assert!(fits(&conn, &rule(&leaf)) && !fits(&conn, &rule(&other)), "{leaf}");
            assert!(!answers(&conn, true) && !answers(&conn, false) && !docklane(&conn));
            assert!(state(&conn).is_some_and(|f| f & 1 == 1), "the kernel knows it");
            nc.kill().unwrap();
            nc.wait().unwrap();
            assert!(!fits(&conn, "identifier \"com.apple.nc\" and anchor apple") && state(&conn).is_none(), "it is gone");
            std::fs::remove_file(&path).unwrap();
        }

        #[test]
        fn a_program_that_others_can_put_code_in_gives_no_yes() {
            assert!(closed(0x2201_0001), "signed with the hardened runtime");
            for open in [0x2200_0001, 0x2201_0005, 0x3201_0001, 0x2201_0000, 0] {
                assert!(!closed(open), "{open:#x}");
            }
            let (here, _there) = UnixStream::pair().unwrap();
            assert!(state(&token(&here).unwrap()).is_some_and(|f| !closed(f)), "a test has no hardened runtime");
        }

        /// After `scripts/bundle-macos.sh`: the signed app itself is the program at the other end (`--mcp`, no window).
        #[test]
        #[ignore]
        fn an_app_signed_by_the_bundle_script_is_closed() {
            let dir = std::env::temp_dir().join(format!("osd-closed-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let listener = std::os::unix::net::UnixListener::bind(dir.join("bridge.sock")).unwrap();
            let app = concat!(env!("CARGO_MANIFEST_DIR"), "/target/Open Skydive.app/Contents/MacOS/open-skydive");
            let mut mcp = std::process::Command::new(app).arg("--mcp").env("OPEN_SKYDIVE_DATA_DIR", &dir).stdin(std::process::Stdio::piped()).spawn().unwrap();
            let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"skydive_status"}}"#;
            std::io::Write::write_all(mcp.stdin.as_mut().unwrap(), format!("{call}\n").as_bytes()).unwrap();
            let (open, _) = listener.accept().unwrap();
            let conn = token(&open).unwrap();
            let flags = state(&conn).unwrap();
            let known = fits(&conn, "identifier \"dev.openskydive.app\" and anchor apple generic");
            mcp.kill().unwrap();
            mcp.wait().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(closed(flags) && known, "{flags:#x}");
        }

        #[test]
        fn gnomon_has_the_signer_of_this_app() {
            let own = "identifier \"dev.openskydive.app\" and anchor apple generic and certificate leaf[subject.OU] = PUZZLEBOX";
            let rule = "identifier \"dev.sundial-rust.gnomon\" and (anchor apple generic and certificate leaf[subject.OU] = PUZZLEBOX) and certificate leaf = H\"00ff\"";
            assert_eq!(rule_for(own, "00ff", GNOMON).unwrap(), rule);
            // A build with no signer, as of these tests, has only its own hash.
            for none in ["cdhash H\"00ff\"", "anchor apple generic or identifier \"x\"", ""] {
                assert!(rule_for(none, "00ff", GNOMON).is_none(), "{none}");
            }
            let own = own_rule();
            assert!(own.as_ref().is_none_or(|own| rule_for(own, "00ff", GNOMON).is_none()), "{own:?}");
        }
    }
}
