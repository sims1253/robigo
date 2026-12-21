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

/// `R --version` (R: version.c:PrintVersion, shown with R_ShowMessage, which
/// adds the final newline). Reuses [`robigo_rtbuiltins::version`] as the single
/// source of truth for the release version, nickname, copyright, and platform
/// lines. The embedding library's `Rf_initialize_R` shows it for `--version`
/// too.
#[cold]
#[inline(never)]
pub fn r_version_banner() -> String {
    let head = robigo_rtbuiltins::version::print_version_part_1().unwrap_or_else(|| {
        let mut s = robigo_rtbuiltins::version::version_header_no_platform();
        s.push_str(&format!("Platform: {}-{}\n", std::env::consts::ARCH, std::env::consts::OS));
        s
    });
    format!(
        "{head}\n\
         R is free software and comes with ABSOLUTELY NO WARRANTY.\n\
         You are welcome to redistribute it under the terms of the\n\
         GNU General Public License versions 2 or 3.\n\
         For more information about these matters see\n\
         https://www.gnu.org/licenses/.\n\
         \n"
    )
}
