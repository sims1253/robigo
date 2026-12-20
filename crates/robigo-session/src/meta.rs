//! Shared front-end identity, build-commit marker, and GNU R version banner
//! used by `robigo`, `robigo-rt`, and `libR` (`robigo-libr`).

/// Identity of the binary invoking the CLI front end (`robigo` or `robigo-rt`).
#[derive(Clone, Copy, Debug)]
pub struct CliMeta {
    pub name: &'static str,
    pub version: &'static str,
    pub build_id: &'static str,
}

/// `robigo-rt-commit:<commit>\n`, then NULs, in 64 bytes (a 40-digit commit
/// fits; a longer value is cut). Embedded by each binary in a `#[used] static`
/// so `scripts/rt-builder.sh` can identify what built an `R_HOME` tree.
pub const fn build_commit(commit: &str) -> [u8; 64] {
    let mut out = [0u8; 64];
    let head = b"robigo-rt-commit:";
    let c = commit.as_bytes();
    let mut i = 0;
    while i < head.len() {
        out[i] = head[i];
        i += 1;
    }
    let mut j = 0;
    while j < c.len() && i < 63 {
        out[i] = c[j];
        i += 1;
        j += 1;
    }
    out[i] = b'\n';
    out
}

/// Target platform triple matching GNU R's `Platform:` banner line
/// (same config.guess rule as `robigo_rtbuiltins::version::platform()`).
#[cold]
#[inline(never)]
fn r_platform() -> std::borrow::Cow<'static, str> {
    if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            std::borrow::Cow::Borrowed("x86_64-pc-linux-gnu")
        } else {
            std::borrow::Cow::Owned(format!("{}-unknown-linux-gnu", std::env::consts::ARCH))
        }
    } else if cfg!(target_os = "macos") {
        std::borrow::Cow::Owned(format!("{}-apple-darwin", std::env::consts::ARCH))
    } else if cfg!(target_os = "windows") {
        std::borrow::Cow::Owned(format!("{}-w64-mingw32", std::env::consts::ARCH))
    } else {
        std::borrow::Cow::Owned(format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS))
    }
}

/// `R --version` (R: version.c:PrintVersion, shown with R_ShowMessage, which
/// adds the final newline). Matches GNU R 4.6.2. The embedding library's
/// `Rf_initialize_R` shows it for `--version` too.
#[cold]
#[inline(never)]
pub fn r_version_banner() -> String {
    let platform = r_platform();
    format!(
        "R version 4.6.2 (2026-10-29) -- \"Diversified Portfolio\"\n\
         Copyright (C) 2026 The R Foundation for Statistical Computing\n\
         Platform: {platform}\n\
         \n\
         R is free software and comes with ABSOLUTELY NO WARRANTY.\n\
         You are welcome to redistribute it under the terms of the\n\
         GNU General Public License versions 2 or 3.\n\
         For more information about these matters see\n\
         https://www.gnu.org/licenses/.\n\
         \n"
    )
}
