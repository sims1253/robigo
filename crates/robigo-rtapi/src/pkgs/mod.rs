//! Pure-Rust built-in base-package native implementations (`docs/g3.md` §10, §14.2 M8 L4).
//!
//! Intercepts `dyn.load` and `file.exists` for `<R_HOME>/library/<pkg>/libs[/<arch>]/<pkg>.so`
//! without `dlopen()`, registering the package's `DllInfo` and routines in-process.

pub(crate) mod graphics;
pub(crate) mod grdevices;
pub(crate) mod grid;
pub(crate) mod stats;
pub(crate) mod stats_part2;
pub(crate) mod tools;

use crate::rdynload::DllInfo;
use robigo_rtcore::Cx;
use std::path::Path;

/// Check whether `path` refers to `<R_HOME>/library/grDevices/libs[/<arch>]/grDevices.so`.
pub(crate) fn is_builtin_dll_path(_cx: &Cx, path: &str) -> Option<&'static str> {
    let p = Path::new(path);
    let file_name = p.file_name()?.to_str()?;
    let pkg = match file_name {
        "grDevices.so" => "grDevices",
        _ => return None,
    };
    let r_home = std::path::PathBuf::from(std::env::var_os("R_HOME")?);
    let libs_dir = r_home.join("library").join(pkg).join("libs");
    let parent = p.parent()?;
    // Match `<R_HOME>/library/<pkg>/libs/<pkg>.so` or `<R_HOME>/library/<pkg>/libs/<arch>/<pkg>.so`
    let matches_direct = parent == libs_dir
        || parent.canonicalize().ok().is_some_and(|cp| libs_dir.canonicalize().ok().is_some_and(|cl| cp == cl));
    if matches_direct {
        return Some(pkg);
    }
    if let Some(grandparent) = parent.parent() {
        let matches_arch = grandparent == libs_dir
            || grandparent
                .canonicalize()
                .ok()
                .is_some_and(|cg| libs_dir.canonicalize().ok().is_some_and(|cl| cg == cl));
        if matches_arch {
            return Some(pkg);
        }
    }
    None
}

/// `file.exists` hook installed on `Cx::ext`: returns `true` for built-in base-package
/// `.so` paths under `<R_HOME>/library/<pkg>/libs` even when no `.so` exists on disk.
pub(crate) fn builtin_dll_exists(cx: &Cx, path_bytes: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(path_bytes) else {
        return false;
    };
    is_builtin_dll_path(cx, s).is_some()
}

/// Initialize a built-in package's `DllInfo` (replacing `dlopen` + `R_init_<pkg>`).
pub(crate) fn init_builtin_dll(cx: &mut Cx, pkg: &str, info: &DllInfo) {
    if pkg == "grDevices" {
        grdevices::init_dll(cx, info);
    }
}
