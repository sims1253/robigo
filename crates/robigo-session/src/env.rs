//! Process-environment preparation shared across front ends (`robigo`,
//! `robigo-rt`, `robigo-libr`, and in-process tests).

use std::path::Path;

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
    let norm = |p: std::path::PathBuf| -> std::ffi::OsString {
        #[cfg(windows)]
        {
            let s = p.to_string_lossy();
            let stripped = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                s.into_owned()
            };
            std::ffi::OsString::from(stripped.replace('\\', "/"))
        }
        #[cfg(not(windows))]
        {
            p.into_os_string()
        }
    };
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
