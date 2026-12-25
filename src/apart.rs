//! Starts another program with none of this app's permissions. macOS gives a child the Screen Recording and
//! Accessibility of the app that started it, and any program of this user can change a helper's files (a Python in
//! ~/.cache, a server in the config, ~/.zprofile). So such a child is started through this app's own binary
//! (`--apart PROGRAM ARGS`), which becomes the program with nothing of ours.

use std::ffi::OsStr;
use std::process::Command;

pub const ARG: &str = "--apart";

/// [`Command::new`] for a program whose files are not the system's own.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(all(target_os = "macos", not(test)))]
    if let Ok(me) = std::env::current_exe() {
        let mut c = Command::new(me);
        c.arg(ARG).arg(program);
        return c;
    }
    Command::new(program)
}

/// Becomes the program in `args`, answerable for itself. Comes back only when that failed: then it does not run at all.
#[cfg(target_os = "macos")]
pub fn become_it(args: impl Iterator<Item = std::ffi::OsString>) -> anyhow::Error {
    use std::ffi::{c_char, c_int, c_short, c_void, CString};
    use std::os::unix::ffi::OsStringExt;
    use std::ptr::{null, null_mut};
    unsafe extern "C" {
        static environ: *const *const c_char;
        fn responsibility_spawnattrs_setdisclaim(attr: *mut *mut c_void, on: c_int) -> c_int;
        fn posix_spawnattr_init(attr: *mut *mut c_void) -> c_int;
        fn posix_spawnattr_setflags(attr: *mut *mut c_void, flags: c_short) -> c_int;
        fn posix_spawnattr_setsigdefault(attr: *mut *mut c_void, signals: *const u32) -> c_int;
        fn posix_spawnp(pid: *mut c_int, file: *const c_char, actions: *const c_void, attr: *const *mut c_void, argv: *const *const c_char, env: *const *const c_char) -> c_int;
    }
    const SETSIGDEF: c_short = 0x04;
    const SETEXEC: c_short = 0x40;
    // Rust ignores it, and a program keeps what is ignored.
    const SIGPIPE: u32 = 1 << 12;
    let args: Vec<CString> = args.filter_map(|a| CString::new(a.into_vec()).ok()).collect();
    let Some(program) = args.first() else { return anyhow::anyhow!("{ARG} needs a program") };
    let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).chain([null()]).collect();
    let mut attr = null_mut();
    // SAFETY: `attr` is made first and lives to the end, and the lists end with a null.
    let failed = unsafe {
        [
            posix_spawnattr_init(&mut attr),
            posix_spawnattr_setflags(&mut attr, SETEXEC | SETSIGDEF),
            posix_spawnattr_setsigdefault(&mut attr, &SIGPIPE),
            responsibility_spawnattrs_setdisclaim(&mut attr, 1),
        ]
        .into_iter()
        .find(|e| *e != 0)
        .unwrap_or_else(|| posix_spawnp(null_mut(), program.as_ptr(), null(), &attr, argv.as_ptr(), environ))
    };
    anyhow::anyhow!("{program:?} did not start: {}", std::io::Error::from_raw_os_error(failed))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn a_program_started_apart_answers_for_itself() {
        if std::env::var_os("OSD_TEST_APART").is_some() {
            panic!("{:#}", super::become_it(["/bin/cat".into()].into_iter()));
        }
        unsafe extern "C" {
            fn responsibility_get_pid_responsible_for_pid(pid: i32) -> i32;
        }
        let answers = |pid: u32| unsafe { responsibility_get_pid_responsible_for_pid(pid as i32) } == pid as i32;
        let cat = |c: &mut Command| c.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let mut plain = cat(&mut Command::new("/bin/cat"));
        let me = std::env::current_exe().unwrap();
        let mut apart = cat(Command::new(me).args(["--exact", "apart::tests::a_program_started_apart_answers_for_itself"]).env("OSD_TEST_APART", "1"));
        let began = Instant::now();
        while !answers(apart.id()) && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let (by_itself, by_us) = (answers(apart.id()), answers(plain.id()));
        for c in [&mut plain, &mut apart] {
            c.kill().unwrap();
            c.wait().unwrap();
        }
        assert!(by_itself && !by_us, "apart: {by_itself}, plain: {by_us}");
    }
}
