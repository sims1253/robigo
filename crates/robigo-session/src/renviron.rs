//! Renviron.c's start-up reading of the `Renviron` files (L5): the system
//! one (`R_HOME/etc/Renviron`), then, unless `--no-environ` (`--vanilla`),
//! the site one (`R_ENVIRON`, else `R_HOME/etc/Renviron.site`) and the
//! user's (`R_ENVIRON_USER`, else `./.Renviron`, else `~/.Renviron`). Each
//! line `NAME=VALUE`, its `${VAR-default}` (`${VAR:-default}`) terms
//! expanded from the environment, is put in the environment. GNU R reads
//! them in `Rf_initialize_R`, before the locale and before R runs: its
//! warnings are `R_ShowMessage`'s, which this early reach stdout (as the
//! oracle shows; the console is not set up yet). robigo reads them in the
//! same place, before the isolate exists, so the writes are the process's
//! own `setenv`: each reader here is an `unsafe fn` whose caller vouches
//! that no other thread reads or writes the environment meanwhile.

use robigo_rtcore::clib::{os_bytes, os_from_bytes};
use std::ffi::CString;

const R_PATH_MAX: usize = 4096;

/// `getenv(name)`.
fn getenv(name: &[u8]) -> Option<Vec<u8>> {
    if name.contains(&0) || name.contains(&b'=') || name.is_empty() {
        return None;
    }
    robigo_inputs::var_os(&*os_from_bytes(name)).map(|v| os_bytes(v.as_os_str()).to_vec())
}

/// `setenv(name, value, 1)`; whether it worked.
///
/// # Safety
/// No other thread reads or writes the environment meanwhile.
#[allow(unsafe_code)]
unsafe fn setenv(name: &[u8], value: &[u8]) -> bool {
    let (Ok(n), Ok(v)) = (CString::new(name), CString::new(value)) else { return false };
    #[cfg(unix)]
    #[allow(unsafe_code)]
    #[allow(clippy::disallowed_methods)] // inputs: a write, recorded by note_env_written below on success
    // SAFETY: the caller's contract: nothing reads the environment at the
    // same time; both strings are NUL-terminated.
    let r = unsafe { libc::setenv(n.as_ptr(), v.as_ptr(), 1) == 0 };
    #[cfg(windows)]
    let r = {
        #[allow(unsafe_code)]
        unsafe extern "C" {
            fn _putenv_s(name: *const libc::c_char, value: *const libc::c_char) -> libc::c_int;
        }
        // SAFETY: caller's single-threaded startup contract; both strings are NUL-terminated.
        #[allow(unsafe_code)]
        let ok = unsafe { _putenv_s(n.as_ptr(), v.as_ptr()) == 0 };
        if ok {
            // SAFETY: caller's single-threaded startup contract; mirror to Win32 env block.
            #[allow(unsafe_code)]
            #[allow(clippy::disallowed_methods)] // inputs: recorded by note_env_written below
            unsafe {
                std::env::set_var(&*os_from_bytes(name), &*os_from_bytes(value));
            }
        }
        ok
    };
    #[cfg(not(any(unix, windows)))]
    let r = {
        let _ = (n, v);
        // SAFETY: the caller's contract: single-threaded startup.
        #[allow(unsafe_code)]
        unsafe {
            robigo_inputs::set_var(&*os_from_bytes(name), &*os_from_bytes(value));
        }
        true
    };
    if r {
        robigo_inputs::note_env_written(name);
    }
    r
}

/// `Renviron_warning` before R runs: `R_ShowMessage`, the message and a
/// newline, on stdout this early.
fn warn(msg: &[u8]) {
    use std::io::Write;
    let mut line = Vec::with_capacity(msg.len() + 1);
    line.extend_from_slice(msg);
    line.push(b'\n');
    let mut out = std::io::stdout();
    let _ = out.write_all(&line);
    let _ = out.flush();
}

/// `process_Renviron(filename)`: each line of the file put in the
/// environment; whether the file could be opened.
///
/// # Safety
/// No other thread reads or writes the environment meanwhile.
// R: Renviron.c:process_Renviron
#[allow(unsafe_code)]
pub unsafe fn process_renviron(filename: &[u8]) -> bool {
    // SAFETY: the caller's contract, for each `setenv`
    #[allow(unsafe_code)]
    read_renviron(filename, &mut |n, v| unsafe { setenv(n, v) })
}

/// [`process_renviron`] with each `NAME=VALUE` given to `set` (`setenv`;
/// a test's own store), whose result is whether it worked.
fn read_renviron(filename: &[u8], set: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> bool {
    robigo_rtbuiltins::renviron::read_renviron(filename, &getenv, set, &mut warn)
}

/// `process_system_Renviron`: `R_HOME/etc/Renviron`, which must be there.
///
/// # Safety
/// As for [`process_renviron`].
// R: Renviron.c:process_system_Renviron
#[allow(unsafe_code)]
pub unsafe fn process_system_renviron(home: &std::path::Path) {
    let mut f = os_bytes(home.as_os_str()).to_vec();
    f.extend_from_slice(b"/etc/Renviron");
    if f.len() + 1 > R_PATH_MAX {
        warn(b"path to system Renviron is too long: skipping");
        return;
    }
    // SAFETY: the caller's contract
    #[allow(unsafe_code)]
    if !unsafe { process_renviron(&f) } {
        warn(b"cannot find system Renviron");
    }
}

/// `process_site_Renviron`: `R_ENVIRON` (when set; empty reads nothing),
/// else `R_HOME/etc/Renviron.site`.
///
/// # Safety
/// As for [`process_renviron`].
// R: Renviron.c:process_site_Renviron
#[allow(unsafe_code)]
pub unsafe fn process_site_renviron(home: &std::path::Path) {
    if let Some(p) = getenv(b"R_ENVIRON") {
        if !p.is_empty() {
            // SAFETY: the caller's contract
            #[allow(unsafe_code)]
            unsafe {
                process_renviron(&p);
            }
        }
        return;
    }
    let mut f = os_bytes(home.as_os_str()).to_vec();
    f.extend_from_slice(b"/etc/Renviron.site");
    if f.len() + 1 > R_PATH_MAX {
        warn(b"path to Renviron.site is too long: skipping");
        return;
    }
    // SAFETY: the caller's contract
    #[allow(unsafe_code)]
    unsafe {
        process_renviron(&f);
    }
}

/// `process_user_Renviron`: `R_ENVIRON_USER` (when set; empty reads
/// nothing; `~` expanded as `R_ExpandFileName` does before R runs), else
/// `./.Renviron`, else `~/.Renviron`.
///
/// # Safety
/// As for [`process_renviron`].
// R: Renviron.c:process_user_Renviron
#[allow(unsafe_code)]
pub unsafe fn process_user_renviron() {
    if let Some(s) = getenv(b"R_ENVIRON_USER") {
        if !s.is_empty() {
            // SAFETY: the caller's contract
            #[allow(unsafe_code)]
            unsafe {
                process_renviron(&expand_tilde(&s));
            }
        }
        return;
    }
    // SAFETY: the caller's contract
    #[allow(unsafe_code)]
    if unsafe { process_renviron(b".Renviron") } {
        return;
    }
    // SAFETY: the caller's contract
    #[allow(unsafe_code)]
    unsafe {
        process_renviron(&expand_tilde(b"~/.Renviron"));
    }
}

/// `R_ExpandFileName` as it is before R runs (no readline yet: the unix
/// version): `~` and `~/...` from `HOME` (else the password database),
/// `~user/...` from the password database, anything else as it is.
// R: sys-unix.c:R_ExpandFileName_unix
fn expand_tilde(s: &[u8]) -> Vec<u8> {
    if s.first() != Some(&b'~') {
        return s.to_vec();
    }
    let end = s.iter().position(|&b| b == b'/').unwrap_or(s.len());
    let user = &s[1..end];
    let home = if user.is_empty() {
        robigo_inputs::var_os("HOME")
            .map(|h| h.into_encoded_bytes())
            .filter(|h| !h.is_empty())
            .or_else(|| robigo_rtcore::clib::passwd_home(None))
    } else {
        robigo_rtcore::clib::passwd_home(Some(user))
    };
    match home {
        Some(mut h) => {
            h.extend_from_slice(&s[end..]);
            h
        }
        None => s.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtbuiltins::renviron::{BUF_SIZE, findterm, putenv_value, rmspace};

    #[test]
    fn terms_and_values_are_renviron_c_s() {
        assert_eq!(rmspace(b"  a b \t\n"), b"a b");
        assert_eq!(putenv_value(b"'a b'"), b"a b");
        assert_eq!(putenv_value(br#""x\"y""#), br#"x"y"#);
        assert_eq!(putenv_value(br"a\\b\c"), br"a\bc");
        assert_eq!(putenv_value(b"'custom-browser'"), b"custom-browser");
        assert_eq!(putenv_value(b"\"my browser\" --new"), b"my browser --new");
        assert_eq!(putenv_value(b"tex\\ me"), b"tex me");
        assert_eq!(putenv_value(b"it's"), b"its");
        assert_eq!(putenv_value(b"'a\\'b'"), b"a'b");
        assert_eq!(findterm(b"${ROBIGO_RENVIRON_UNSET_X-${ROBIGO_RENVIRON_UNSET_Y-'d'}}/z", &getenv), b"'d'/z");
        assert_eq!(findterm(b"${ROBIGO_RENVIRON_UNSET_X:-v}", &getenv), b"v");
        assert_eq!(findterm(b"${}x", &getenv), b"x");
        assert_eq!(findterm(b"no terms", &getenv), b"no terms");
    }

    #[test]
    fn a_line_at_fgets_limit_is_too_long() {
        let dir = robigo_inputs::temp_dir()
            .join(format!("robigo-renviron-{}", robigo_inputs::pid(robigo_inputs::Why::blocks("test temp dir"))));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("long");
        let mut set: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut sink = |n: &[u8], v: &[u8]| {
            set.push((n.to_vec(), v.to_vec()));
            true
        };
        let mut long = b"ROBIGO_RENVIRON_LONG=".to_vec();
        long.resize(BUF_SIZE - 1, b'a');
        std::fs::write(&f, &long).unwrap();
        assert!(read_renviron(os_bytes(f.as_os_str()), &mut sink));
        let mut short = b"ROBIGO_RENVIRON_SHORT=".to_vec();
        short.resize(BUF_SIZE - 2, b'a');
        std::fs::write(&f, &short).unwrap();
        assert!(read_renviron(os_bytes(f.as_os_str()), &mut sink));
        assert_eq!(
            set,
            [(b"ROBIGO_RENVIRON_SHORT".to_vec(), vec![b'a'; BUF_SIZE - 2 - 22])],
            "the long line ignored, the short one set"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
