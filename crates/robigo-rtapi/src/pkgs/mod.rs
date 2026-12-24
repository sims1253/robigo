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
mod host;
pub mod methods;
pub(crate) mod parallel;
pub(crate) mod splines;
pub(crate) mod stats;
pub(crate) mod stats_part2;
pub(crate) mod tools;
pub mod utils;

use crate::rdynload::{DllInfo, Routine, Routines};
use robigo_rtcore::{Cx, Out, RResult, Root, Vector};
use std::ffi::c_void;

pub(crate) fn copy_vec<'g, T: robigo_rtcore::Elt<'g> + Copy>(v: Vector<'g, T>) -> Vec<T> {
    if !v.as_ref().is_altrep()
        && let Some(s) = v.as_slice()
    {
        s.to_vec()
    } else {
        (0..v.len()).map(|i| v.get(i)).collect()
    }
}

#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    parallel::install(cx);
}

/// Lazily install the `robigo-stdpkgs` host callbacks (`StdPkgsHost` and
/// `GraphicsHost`) when the first built-in native package is loaded, so
/// `R_DEFAULT_PACKAGES=NULL` startup never faults `.text.cold` pages from
/// `robigo_stdpkgs` or allocates host slots.
#[cold]
pub(crate) fn ensure_host_installed(cx: &mut Cx) {
    if !robigo_stdpkgs::host::is_host_installed(cx) {
        host::install(cx);
    }
}

#[cold]
pub(crate) fn call_def(name: &[u8], fun: *const c_void, num_args: i32) -> Routine {
    Routine { name: name.to_vec(), fun, num_args, types: None, rust_fn: None }
}

/// Signature of a pure-Rust `.Call` or `.External`/`.External2` routine.
/// `args` holds the rooted positional arguments after `.NAME` (with any
/// `PACKAGE` argument already removed).
pub type RustNativeFn = fn(&mut Cx, Root<'_>, &[Root<'_>], Root<'_>, Out<'_>) -> RResult<()>;

#[derive(Clone, Copy)]
pub struct BuiltinEntry {
    pub name: &'static [u8],
    pub fun: RustNativeFn,
    pub num_args: i32,
}

#[derive(Clone, Copy)]
pub struct BuiltinPackage {
    pub name: &'static str,
    pub call_entries: &'static [BuiltinEntry],
    pub ext_entries: &'static [BuiltinEntry],
    pub on_unload: Option<fn(&mut Cx)>,
}

pub(crate) struct BuiltinPkg {
    pub name: &'static str,
    pub init: fn(&mut Cx, &DllInfo) -> RResult<()>,
    pub unload: Option<fn(&mut Cx) -> RResult<()>>,
}

#[cold]
#[inline(never)]
fn init_rust_package(pkg: &BuiltinPackage, dll: &DllInfo) -> RResult<()> {
    debug_assert_eq!(dll.name, pkg.name);
    let to_routines = |entries: &[BuiltinEntry]| -> Routines {
        entries
            .iter()
            .map(|e| Routine {
                name: e.name.to_vec(),
                fun: e.fun as *const c_void,
                num_args: e.num_args,
                types: None,
                rust_fn: Some(e.fun),
            })
            .collect()
    };
    dll.set_builtin_tables(Box::default(), to_routines(pkg.call_entries), Box::default(), to_routines(pkg.ext_entries));
    Ok(())
}

#[cold]
fn init_methods(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    init_rust_package(&methods::PACKAGE, dll)
}

#[cold]
fn unload_methods(cx: &mut Cx) -> RResult<()> {
    if let Some(f) = methods::PACKAGE.on_unload {
        f(cx);
    }
    Ok(())
}

#[cold]
fn init_utils(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    init_rust_package(&utils::PACKAGE, dll)
}

#[cold]
fn unload_utils(cx: &mut Cx) -> RResult<()> {
    if let Some(f) = utils::PACKAGE.on_unload {
        f(cx);
    }
    Ok(())
}

pub(crate) static BUILTIN_PKGS: &[BuiltinPkg] = &[
    BuiltinPkg { name: "tools", init: tools::init, unload: None },
    BuiltinPkg { name: "utils", init: init_utils, unload: Some(unload_utils) },
    BuiltinPkg { name: "methods", init: init_methods, unload: Some(unload_methods) },
    BuiltinPkg { name: "graphics", init: graphics::init, unload: Some(graphics::unload) },
    BuiltinPkg { name: "grDevices", init: grdevices::init, unload: None },
    BuiltinPkg { name: "grid", init: grid::init, unload: None },
    BuiltinPkg { name: "splines", init: splines::init, unload: None },
    BuiltinPkg { name: "parallel", init: parallel::init, unload: None },
    BuiltinPkg { name: "stats", init: stats::init, unload: None },
];

#[cold]
pub(crate) fn find_builtin_pkg(name: &[u8]) -> Option<&'static BuiltinPkg> {
    BUILTIN_PKGS.iter().find(|p| p.name.as_bytes() == name)
}
