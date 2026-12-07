//! Pure-Rust built-in base-package native implementations (`docs/g3.md` §10, §14.2 M8 L4).
//!
//! Intercepts `dyn.load` and `file.exists` for `<R_HOME>/library/<pkg>/libs[/<arch>]/<pkg>.so`
//! without `dlopen()`, registering the package's `DllInfo` and routines in-process.
//!
//! All registration and entry points are `#[cold]` so `--vanilla -e 1`
//! (`R_DEFAULT_PACKAGES=NULL`) faults zero extra `.text` pages and adds zero
//! startup instructions or allocations.

pub(crate) mod graphics;
pub(crate) mod grdevices;
pub(crate) mod grid;
pub mod methods;
pub(crate) mod stats;
pub(crate) mod stats_part2;
pub(crate) mod tools;
pub mod utils;

use crate::rdynload::DllInfo;
use robigo_rtcore::{Cx, Out, RResult, Root};
use std::path::Path;

/// Signature of a pure-Rust `.Call` or `.External`/`.External2` routine.
/// `args` holds the rooted positional arguments after `.NAME` (with any
/// `PACKAGE` argument already removed).
pub type RustNativeFn = fn(&mut Cx, Root<'_>, &[Root<'_>], Root<'_>, Out<'_>) -> RResult<()>;

/// One static routine registration entry for a built-in Rust base package.
#[derive(Clone, Copy)]
pub struct BuiltinEntry {
    pub name: &'static [u8],
    pub fun: RustNativeFn,
    pub num_args: i32,
}

/// Descriptor for a built-in pure-Rust base package DLL.
#[derive(Clone, Copy)]
pub struct BuiltinPackage {
    pub name: &'static str,
    pub call_entries: &'static [BuiltinEntry],
    pub ext_entries: &'static [BuiltinEntry],
    /// Optional cleanup hook invoked when `dyn.unload()` unloads this package.
    pub on_unload: Option<fn(&mut Cx)>,
}

/// All built-in pure-Rust base packages intercepted by `rdynload.rs`.
pub static BUILTIN_PACKAGES: &[BuiltinPackage] = &[methods::PACKAGE, utils::PACKAGE];

/// If `path` names a built-in base package's `.so` under `R_HOME/library/<pkg>/libs/`,
/// return its descriptor. Matches both raw `R_HOME` and canonicalized `R_HOME`
/// (since `library.dynam()` calls `normalizePath()`).
#[cold]
pub fn lookup_builtin_package(path: &str) -> Option<&'static BuiltinPackage> {
    let r_home = std::env::var("R_HOME").ok()?;
    if let Some(pkg) = match_under_r_home(path, &r_home) {
        return Some(pkg);
    }
    if let Ok(canon) = std::fs::canonicalize(&r_home)
        && let Some(canon_s) = canon.to_str()
        && canon_s != r_home
    {
        return match_under_r_home(path, canon_s);
    }
    None
}

#[cold]
fn match_under_r_home(path: &str, r_home: &str) -> Option<&'static BuiltinPackage> {
    let r_home = r_home.trim_end_matches('/');
    let rest = path.strip_prefix(r_home)?.strip_prefix("/library/")?;
    for pkg in BUILTIN_PACKAGES {
        if let Some(file) = rest.strip_prefix(pkg.name).and_then(|s| s.strip_prefix("/libs/"))
            && !file.contains('/')
            && file.strip_suffix(".so") == Some(pkg.name)
        {
            return Some(pkg);
        }
    }
    None
}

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
