//! Process-environment preparation shared across front ends (`robigo`,
//! `robigo-rt`, `robigo-libr`, and in-process tests).

use std::path::{Path, PathBuf};

/// Strip Win32 `\\?\` / `\\?\UNC\` verbatim prefixes emitted by
/// `std::fs::canonicalize` / `std::path::absolute` on Windows so MSYS2 `sh`,
/// `make`, and GNU R's `R CMD` tools receive normal drive/UNC paths.
/// Operates on wide code units so non-UTF-8 WTF-16 paths are preserved losslessly.
pub fn strip_win_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        const UNC_PREFIX: &[u16] = &[
            b'\\' as u16,
            b'\\' as u16,
            b'?' as u16,
            b'\\' as u16,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            b'\\' as u16,
        ];
        const VERBATIM_PREFIX: &[u16] = &[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
        let wide: Vec<u16> = p.as_os_str().encode_wide().collect();
        if let Some(rest) = wide.strip_prefix(UNC_PREFIX) {
            let mut out = Vec::with_capacity(2 + rest.len());
            out.push(b'\\' as u16);
            out.push(b'\\' as u16);
            out.extend_from_slice(rest);
            return PathBuf::from(std::ffi::OsString::from_wide(&out));
        }
        if let Some(rest) = wide.strip_prefix(VERBATIM_PREFIX) {
            return PathBuf::from(std::ffi::OsString::from_wide(rest));
        }
    }
    p
}

/// Normalize backslashes to forward slashes in a Windows path losslessly over
/// WTF-16 wide code units (no-op on non-Windows).
pub fn win_forward_slashes(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        let fwd: Vec<u16> =
            p.as_os_str().encode_wide().map(|c| if c == u16::from(b'\\') { u16::from(b'/') } else { c }).collect();
        PathBuf::from(std::ffi::OsString::from_wide(&fwd))
    }
    #[cfg(not(windows))]
    {
        p
    }
}

/// The front end's `R_HOME` exported (m2m3-plan F7b), as GNU R's `R` script
/// exports its own `R_HOME_DIR` with `R_SHARE_DIR`, `R_INCLUDE_DIR` and
/// `R_DOC_DIR` under it: always the tree's.
///
/// # Safety
/// No other thread reads or writes the environment meanwhile, directly or
/// through libc (`getenv` in a library's code, `tzset`, `setlocale`): the
/// caller accounts for every other thread of the process (the binary: the
/// first thing its `main` does, before any thread exists).
// R: scripts/R.sh.in
#[allow(unsafe_code)]
pub unsafe fn export_r_home(home: &Path) {
    let norm = |p: PathBuf| win_forward_slashes(strip_win_verbatim(p)).into_os_string();
    let vars = [
        ("R_HOME", norm(home.to_path_buf())),
        ("R_SHARE_DIR", norm(home.join("share"))),
        ("R_INCLUDE_DIR", norm(home.join("include"))),
        ("R_DOC_DIR", norm(home.join("doc"))),
    ];
    for (var, value) in vars {
        // SAFETY: the caller's contract.
        #[allow(unsafe_code)]
        unsafe {
            robigo_inputs::set_var(var, value);
        }
    }
}

/// The environment the start reads, prepared as the binary's front end
/// prepares it for a start from a made `home` (a tree with base's files
/// and `etc/Renviron`): `R_HOME` and its directories ([`export_r_home`]),
/// then `Rf_initialize_R`'s system Renviron and, unless `--no-environ`
/// (`environ` false), the site and the user's (`crate::renviron`).
///
/// # Safety
/// As for [`export_r_home`].
#[allow(unsafe_code)]
pub unsafe fn prepare_env(home: &Path, environ: bool) {
    // SAFETY: the caller's contract, for each call.
    #[allow(unsafe_code)]
    unsafe {
        export_r_home(home);
        crate::renviron::process_system_renviron(home);
        if environ {
            crate::renviron::process_site_renviron(home);
            crate::renviron::process_user_renviron();
        }
    }
}
