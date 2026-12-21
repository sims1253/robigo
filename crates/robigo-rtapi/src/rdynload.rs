//! Rdynload.c: one isolate's table of loaded shared objects (`LoadedDLL`,
//! base first, as `InitDynload` makes it), the routines registered in them
//! (`R_init_base`'s, registration.c, and a package's `R_init_<pkg>` through
//! `R_registerRoutines`), `dyn.load` and `dyn.unload` with GNU R's `dlopen`
//! flags, symbol lookup (`R_FindSymbol`, `R_dlsym`: registered routines
//! first, then `dlsym` when the object allows dynamic lookup) and the R
//! objects that describe them: `getLoadedDLLs()`, `getRegisteredRoutines`
//! and `getSymbolInfo` (`getNativeSymbolInfo`).
//!
//! As GNU R does (`DLLInfoEptrs`), each object's `DLLInfoReference` is made
//! once and kept rooted while the object is loaded, and the weak list
//! `SymbolEptrs` holds the other external pointers handed out for it (its
//! handle's, its routines'): `dyn.unload` clears them all before it frees
//! the record, so a reference kept past the unload reads a null address.
//! A record is boxed: its address, which C holds as `DllInfo *` and the
//! references hold, does not move while it is loaded.

use crate::errors::not_yet;
use robigo_rt::prims::{Inline, Kind, PrimDef};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, NeedGc, Out, RResult, RSym, Ref, Root, Sexp, View};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// Rdynload.c's `MaxNumDLLs` default (`R_MAX_NUM_DLLS` unset, a large
/// enough file descriptor limit).
const MAX_NUM_DLLS: usize = 614;

/// GNU R's `NativeSymbolType` (R_ext/Rdynload.h).
#[derive(Clone, Copy, PartialEq, Eq, Debug, robigo_rtcore::Persist)]
#[repr(C)]
pub enum SymType {
    Any = 0,
    C = 1,
    Call = 2,
    Fortran = 3,
    External = 4,
}

/// A registered routine (`Rf_DotCSymbol`, `Rf_DotCallSymbol`, ...): its
/// name, address and declared number of arguments (-1: any).
#[derive(Clone, Debug)]
pub struct Routine {
    pub name: Vec<u8>,
    pub fun: *const c_void,
    pub num_args: i32,
    pub types: Option<Box<[u32]>>,
    /// Non-`None` for pure-Rust built-in base-package routines (`pkgs/`),
    /// dispatched directly by `dotcode.rs` without C FFI.
    pub rust_fn: Option<crate::pkgs::RustNativeFn>,
}

/// One interface's routines, as `R_registerRoutines` copied them.
pub type Routines = Box<[Routine]>;

/// The registered routines, by interface (`CSymbols`, `CallSymbols`,
/// `FortranSymbols`, `ExternalSymbols`).
#[derive(Default, Debug)]
struct Tables {
    c: Routines,
    call: Routines,
    fortran: Routines,
    external: Routines,
}

/// One loaded shared object: GNU R's `DllInfo`. C sees it as the opaque
/// `DllInfo *` (`R_ext/Rdynload.h`) that `R_init_<pkg>` gets: what C sets
/// through it (`R_registerRoutines`, `R_useDynamicSymbols`,
/// `R_forceSymbols`) is held in cells.
#[derive(Debug)]
pub struct DllInfo {
    /// The object's name: its file name without `.so`.
    pub name: String,
    /// The full path it was loaded from.
    pub path: String,
    /// `dlopen`'s handle (null for base).
    pub handle: *mut c_void,
    /// `useDynamicLookup`: routines are found by `dlsym` too.
    dynamic_lookup: Cell<bool>,
    /// `forceSymbols`: its routines are not found by name alone.
    force_symbols: Cell<bool>,
    /// Optional unload hook for built-in pure-Rust packages (`pkgs/`).
    on_unload: Option<fn(&mut Cx) -> RResult<()>>,
    tables: RefCell<Tables>,
    /// The tables a later `R_registerRoutines` replaced: GNU R leaks them,
    /// and a lookup's result may still point into one; they go with the
    /// record.
    retired: RefCell<Vec<Tables>>,
    /// Its `DLLInfoReference`, made once and rooted while it is loaded
    /// (GNU R's `DLLInfoEptrs`): every `DLLInfo` of it shares the object.
    eref: OnceCell<robigo_rtcore::Global>,
}

impl DllInfo {
    fn new(name: String, path: String, handle: *mut c_void, dynamic_lookup: bool, force_symbols: bool) -> DllInfo {
        DllInfo {
            name,
            path,
            handle,
            dynamic_lookup: Cell::new(dynamic_lookup),
            force_symbols: Cell::new(force_symbols),
            on_unload: None,
            tables: Default::default(),
            retired: Default::default(),
            eref: Default::default(),
        }
    }

    /// `useDynamicLookup`.
    pub fn dynamic_lookup(&self) -> bool {
        self.dynamic_lookup.get()
    }

    /// `forceSymbols`.
    pub fn force_symbols(&self) -> bool {
        self.force_symbols.get()
    }
    /// Populate routines for a built-in pure-Rust base package (`R_registerRoutines`,
    /// `R_useDynamicSymbols(dll, FALSE)`, `R_forceSymbols(dll, TRUE)`).
    #[cold]
    pub(crate) fn set_builtin_tables(&self, c: Routines, call: Routines, fortran: Routines, external: Routines) {
        self.dynamic_lookup.set(false);
        self.force_symbols.set(true);
        *self.tables.borrow_mut() = Tables { c, call, fortran, external };
    }

    /// The routines registered for interface `t` (none for `Any`). The
    /// elements stay where they are while the record is loaded: a lookup
    /// keeps their addresses.
    fn routines(&self, t: SymType) -> std::cell::Ref<'_, [Routine]> {
        std::cell::Ref::map(self.tables.borrow(), |tb| match t {
            SymType::C => &*tb.c,
            SymType::Call => &*tb.call,
            SymType::Fortran => &*tb.fortran,
            SymType::External => &*tb.external,
            SymType::Any => &[],
        })
    }
}
/// An isolate's loaded objects (`LoadedDLL`, `CountDLL`), in load order,
/// the weak list of the references handed out for them, and the `.Call`
/// routines found in them by name.
struct Dlls {
    /// Boxed: C and the `DLLInfoReference`s hold a record's address, which
    /// must not move when the list grows.
    #[allow(clippy::vec_box)]
    list: RefCell<Vec<Box<DllInfo>>>,
    /// `SymbolEptrs`: a cons whose cdr is the list of weak references, each
    /// keyed by an external pointer handed out (a handle's, a routine's)
    /// with the `DLLInfoReference` of its object as value.
    symbol_eptrs: robigo_rtcore::Global,
    /// `R_registerSymbolEptr`'s `cleancount`.
    clean_count: Cell<u32>,
    /// `R_FindSymbol`'s `.Call` results by (name, `PACKAGE`): what the
    /// search over `list` returns, so cleared whenever `list` changes. (GNU
    /// R caches only on Windows, `CACHE_DLL_SYM`; elsewhere every `.Call`
    /// searches. Cached or not, the routine found is the same.)
    #[allow(clippy::type_complexity)]
    found: RefCell<std::collections::HashMap<Vec<u8>, Vec<(Option<String>, usize, Found)>, robigo_heap::BuildFx>>,
    /// Per-isolate `R_RegisterCCallable` / `R_GetCCallable` registry:
    /// `(package, name) -> (DL_FUNC, is_builtin)`.
    ccallables: RefCell<std::collections::HashMap<(String, String), (*const c_void, bool)>>,
    /// Raw `R_HOME` captured at isolate boot (no `canonicalize` syscall at startup)
    /// so built-in DLL resolution continues to work even if user code calls `Sys.unsetenv("R_HOME")`
    /// or overrides `R_HOME` at runtime.
    boot_r_home: Option<std::ffi::OsString>,
}
robigo_rtcore::impl_rebuilt_ext!(Dlls);

/// Persisted metadata for one loaded built-in DLL (`DllInfo`).
#[derive(robigo_rtcore::Persist)]
pub(crate) struct DllEntrySnap {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) dynamic_lookup: bool,
    pub(crate) force_symbols: bool,
    pub(crate) eref: Option<Sexp>,
}

/// Persisted logical identity of one rebuilt `rdynload` external pointer.
#[derive(robigo_rtcore::Persist)]
pub(crate) enum DllExtPtrSnap {
    DllHandle { sexp: Sexp, dll_idx: u32 },
    RegisteredSymbol { sexp: Sexp, dll_idx: u32, sym_type: SymType, routine_idx: u32 },
    NativeSymbol { sexp: Sexp, dll_idx: u32, sym_type: SymType, routine_idx: u32 },
}

/// Snapshot of `Dlls` rebuilt at start-image load (Stage-2 rebuild contract).
#[derive(robigo_rtcore::Persist)]
pub(crate) struct DllSnapshot {
    pub(crate) dlls: Vec<DllEntrySnap>,
    pub(crate) eptrs: Vec<DllExtPtrSnap>,
}

/// Global-table indices owned by `Dlls` (`symbol_eptrs` and `eref`s) that are
/// rebuilt on image load and excluded from `Globals` persistence/diffing.
pub(crate) fn rebuilt_global_indices(cx: &Cx) -> Vec<u32> {
    let Some(d) = cx.ext::<Dlls>() else { return Vec::new() };
    let mut out = vec![cx.global_index(&d.symbol_eptrs)];
    for info in d.list.borrow().iter() {
        if let Some(g) = info.eref.get() {
            out.push(cx.global_index(g));
        }
    }
    out
}

/// Inspect `Dlls` and build `(DllSnapshot, RebuiltAdmit, excluded_globals)`
/// for start-image capture. Allows `"base"` plus any built-in pure-Rust
/// package in [`crate::pkgs::BUILTIN_PKGS`]; refuses any external/dlopen'd
/// DLL, `(embedding)`, retired routine tables, non-builtin `R_RegisterCCallable`,
/// or unrecognized external pointer in `SymbolEptrs`.
pub(crate) fn prepare_snapshot(
    cx: &Cx,
) -> Result<(DllSnapshot, robigo_heap::image::RebuiltAdmit, Vec<u32>), &'static str> {
    let d = dlls(cx);
    if d.ccallables.borrow().values().any(|&(_, is_builtin)| !is_builtin) {
        return Err("non-builtin R_RegisterCCallable entries present");
    }
    let list = d.list.borrow();
    if list.is_empty() || list[0].name != "base" || !list[0].handle.is_null() || !list[0].retired.borrow().is_empty() {
        return Err("base DLL missing or modified before boundary");
    }
    for info in &list[1..] {
        if !info.handle.is_null()
            || !info.retired.borrow().is_empty()
            || crate::pkgs::find_builtin_pkg(info.name.as_bytes()).is_none()
        {
            return Err("non-builtin DLL loaded before boundary");
        }
    }

    let mut admit = robigo_heap::image::RebuiltAdmit::default();
    let mut exclude_globals = vec![cx.global_index(&d.symbol_eptrs)];
    let mut dll_entries = Vec::with_capacity(list.len());
    let mut einfo_to_dll: Vec<(usize, u32)> = Vec::new();
    for (idx, info) in list.iter().enumerate() {
        let eref_sexp = info.eref.get().map(|g| {
            exclude_globals.push(cx.global_index(g));
            let s = g.bind(cx).sexp();
            admit.extptrs.insert(s.addr());
            einfo_to_dll.push((s.addr(), idx as u32));
            s
        });
        dll_entries.push(DllEntrySnap {
            name: info.name.clone(),
            path: info.path.clone(),
            dynamic_lookup: info.dynamic_lookup(),
            force_symbols: info.force_symbols(),
            eref: eref_sexp,
        });
    }

    let nil = cx.nil().sexp();
    let mut eptrs = Vec::new();
    // address-key: scoped to this non-allocating `&Cx` snapshot pass (no GC or move can occur)
    let mut known_regs = std::collections::HashSet::new();
    // address-key: scoped to this non-allocating `&Cx` snapshot pass (no GC or move can occur)
    let mut seen_eptr_addrs = std::collections::HashSet::new();

    // Walk `SymbolEptrs` pairlist (`head.cdr()`) to collect all `SymbolEptrs`
    // weakrefs and classify every registered DLLHandle / RegisteredNativeSymbol
    // / NativeSymbol external pointer.
    let head = d.symbol_eptrs.bind(cx).sexp();
    // SAFETY: `SymbolEptrs` is a pairlist of live WEAKREFSXPs rooted by `d.symbol_eptrs`.
    unsafe {
        let mut cur = head.cdr();
        while cur != nil {
            let w = cur.car();
            if w.typ() == WEAKREFSXP {
                admit.weakrefs.insert(w.addr());
                let (key, val) = weak_key_value(w);
                if key != nil && key.typ() == EXTPTRSXP && seen_eptr_addrs.insert(key.addr()) {
                    let tag = key.tag();
                    let tag_bytes = if tag.typ() == SYMSXP { tag.sym_name_bytes() } else { b"" };
                    let dll_idx = einfo_to_dll
                        .iter()
                        .find(|&&(addr, _)| addr == val.addr())
                        .map(|&(_, i)| i)
                        .ok_or("SymbolEptrs entry references unknown DLLInfoReference")?;
                    let addr = key.car().as_ptr();
                    match tag_bytes {
                        b"DLLHandle" => {
                            if !addr.is_null() {
                                admit.extptrs.insert(key.addr());
                            }
                            eptrs.push(DllExtPtrSnap::DllHandle { sexp: key, dll_idx });
                        }
                        b"registered native symbol" => {
                            if addr.is_null() {
                                return Err("null RegisteredNativeSymbol in SymbolEptrs");
                            }
                            let found = &*addr.cast::<Found>();
                            let found_dll_idx = list
                                .iter()
                                .position(|b| std::ptr::eq(&**b, found.dll))
                                .ok_or("RegisteredNativeSymbol references unknown DllInfo")?
                                as u32;
                            let info = &list[found_dll_idx as usize];
                            let routines = info.routines(found.ty);
                            let routine_idx = routines
                                .iter()
                                .position(|r| std::ptr::eq(r, found.routine))
                                .ok_or("RegisteredNativeSymbol references unknown routine")?
                                as u32;
                            admit.extptrs.insert(key.addr());
                            known_regs.insert(key.addr());
                            eptrs.push(DllExtPtrSnap::RegisteredSymbol {
                                sexp: key,
                                dll_idx: found_dll_idx,
                                sym_type: found.ty,
                                routine_idx,
                            });
                        }
                        b"native symbol" => {
                            let info = &list[dll_idx as usize];
                            let mut matched = None;
                            for ty in [SymType::Call, SymType::Fortran, SymType::C, SymType::External] {
                                if let Some(ri) = info.routines(ty).iter().position(|r| r.fun == addr.cast()) {
                                    matched = Some((ty, ri as u32));
                                    break;
                                }
                            }
                            let (sym_type, routine_idx) = matched.ok_or("NativeSymbol references unknown routine")?;
                            admit.extptrs.insert(key.addr());
                            eptrs.push(DllExtPtrSnap::NativeSymbol { sexp: key, dll_idx, sym_type, routine_idx });
                        }
                        _ => return Err("unknown external pointer tag in SymbolEptrs"),
                    }
                }
            }
            cur = cur.cdr();
        }
    }

    // Admit ONLY `free_registered_symbol` C-finalizer weakrefs belonging to our
    // known `RegisteredNativeSymbol` extptrs (or already-dead ones). Any other
    // weakref in `Core::weak_refs` stays un-admitted and will cause
    // `Core::write_image_with_rebuilt` to refuse with `Refusal::WeakReference`.
    // Note: `MakeCFinalizer` stores the function pointer in a `RAWSXP` of
    // `size_of::<usize>()` native-endian bytes (`memory.rs:c_finalizer`).
    let free_fn_bytes = (free_registered_symbol as *const () as usize).to_ne_bytes();
    for w in cx.weak_refs_raw() {
        if admit.weakrefs.contains(&w.addr()) {
            continue;
        }
        // SAFETY: `w` is a live WEAKREFSXP from `Core::weak_refs`.
        let is_reg_fin = unsafe {
            let d = w.std_data().cast::<Sexp>();
            let key = *d;
            let fin = *d.add(2);
            let fin_matches = fin.typ() == RAWSXP
                && fin.std_len() as usize == free_fn_bytes.len()
                && std::slice::from_raw_parts(fin.std_data(), free_fn_bytes.len()) == free_fn_bytes;
            let key_is_reg = key == nil
                || known_regs.contains(&key.addr())
                || (key.typ() == EXTPTRSXP
                    && key.tag().typ() == SYMSXP
                    && key.tag().sym_name_bytes() == b"registered native symbol");
            fin_matches && key_is_reg
        };
        if is_reg_fin {
            admit.weakrefs.insert(w.addr());
        }
    }

    Ok((DllSnapshot { dlls: dll_entries, eptrs }, admit, exclude_globals))
}

/// Detach `SymbolEptrs`'s pairlist in a forked snapshot child BEFORE
/// `freeze_boot_heap() + collect()` so the rebuilt-on-load `SymbolEptrs` cons
/// cells and `WEAKREFSXP`s are not frozen into `Core::frozen` and included in
/// the start image.
pub(crate) fn detach_symbol_eptrs_for_child(cx: &mut Cx) {
    cx.scope(|cx, s| {
        let head = s.root(cx, dlls(cx).symbol_eptrs.bind(cx));
        let nil = s.root(cx, cx.nil());
        cx.set_cdr(head, nil);
    });
}

/// Rebuild `Dlls`, re-initialize every persisted built-in package DLL in load
/// order (populating routine tables, built-in `R_RegisterCCallable`s, and
/// `grDevices`/`graphics` callbacks), patch every persisted `DLLInfoReference`,
/// `DLLHandle`, `RegisteredNativeSymbol`, and `NativeSymbol` external pointer,
/// and re-register their C finalizers and `SymbolEptrs` weak references on a
/// loaded start image.
pub(crate) fn restore_after_load(cx: &mut Cx, snap: DllSnapshot) -> Result<(), robigo_rtcore::PersistError> {
    // Re-install the fresh `"base"` DLL table, hooks, and replay `define_builtins`.
    install(cx);
    if snap.dlls.len() > 1 {
        crate::pkgs::ensure_host_installed(cx);
    }

    if snap.dlls.first().is_none_or(|e| e.name != "base") {
        return Err(robigo_rtcore::PersistError::Invalid("missing base DLL in snapshot"));
    }

    if snap.dlls.len() > 1 {
        crate::pkgs::ensure_host_installed(cx);
    }

    // Re-register every additional built-in package DLL in exact load order.
    for entry in &snap.dlls[1..] {
        let pkg = crate::pkgs::find_builtin_pkg(entry.name.as_bytes())
            .ok_or(robigo_rtcore::PersistError::Invalid("unknown built-in DLL in snapshot"))?;
        let rec: *const DllInfo = {
            let mut info = DllInfo::new(entry.name.clone(), entry.path.clone(), std::ptr::null_mut(), false, true);
            info.on_unload = pkg.unload;
            let mut list = dlls(cx).list.borrow_mut();
            list.push(Box::new(info));
            &**list.last().unwrap()
        };
        // SAFETY: `rec` points to the boxed `DllInfo` just pushed into `Dlls::list`
        // and stays pinned while `(pkg.init)` runs (no borrow of `list` is held).
        (pkg.init)(cx, unsafe { &*rec }).map_err(|e| {
            eprintln!("robigo start-image: built-in DLL '{}' init failed on restore: {e:?}", entry.name);
            robigo_rtcore::PersistError::Invalid("built-in DLL init failed on restore")
        })?;
    }

    let einfo_sexps: Vec<Option<Sexp>> = {
        let d = dlls(cx);
        let list = d.list.borrow();
        if snap.dlls.len() != list.len() {
            return Err(robigo_rtcore::PersistError::Invalid("DLL count mismatch on restore"));
        }
        let mut einfo_out = Vec::with_capacity(snap.dlls.len());
        for (entry, info) in snap.dlls.iter().zip(list.iter()) {
            if entry.name != info.name {
                return Err(robigo_rtcore::PersistError::Invalid("DLL name mismatch on restore"));
            }
            info.dynamic_lookup.set(entry.dynamic_lookup);
            info.force_symbols.set(entry.force_symbols);
            if let Some(e) = entry.eref {
                let ptr = (&**info as *const DllInfo).cast_mut().cast::<u8>();
                // SAFETY: `e` is a live relocated EXTPTRSXP in the loaded heap.
                unsafe { e.set_extptr_addr(ptr) };
                // SAFETY: `e` is a live object of this isolate.
                let g = cx.global(unsafe { Ref::from_sexp(e, cx) });
                let _ = info.eref.set(g);
            }
            einfo_out.push(entry.eref);
        }
        einfo_out
    };

    for item in snap.eptrs {
        match item {
            DllExtPtrSnap::DllHandle { sexp, dll_idx } => {
                let (handle, einfo) = {
                    let list = dlls(cx).list.borrow();
                    let info = list
                        .get(dll_idx as usize)
                        .ok_or(robigo_rtcore::PersistError::Invalid("dll_idx out of range"))?;
                    (info.handle, einfo_sexps[dll_idx as usize])
                };
                // SAFETY: `sexp` is a live relocated EXTPTRSXP in the loaded heap.
                unsafe { sexp.set_extptr_addr(handle.cast()) };
                if let Some(ei) = einfo {
                    cx.scope(|cx, s| {
                        // SAFETY: `sexp` is a live relocated object of this isolate.
                        let kr = s.root(cx, unsafe { Ref::from_sexp(sexp, cx) });
                        // SAFETY: `ei` is a live relocated object of this isolate.
                        let vr = s.root(cx, unsafe { Ref::from_sexp(ei, cx) });
                        register_symbol_eptr(cx, kr, vr)
                    })
                    .map_err(|_| robigo_rtcore::PersistError::Invalid("failed to register DLLHandle weakref"))?;
                }
            }
            DllExtPtrSnap::RegisteredSymbol { sexp, dll_idx, sym_type, routine_idx } => {
                let (found, einfo) = {
                    let list = dlls(cx).list.borrow();
                    let info = list
                        .get(dll_idx as usize)
                        .ok_or(robigo_rtcore::PersistError::Invalid("dll_idx out of range"))?;
                    let routines = info.routines(sym_type);
                    let r = routines
                        .get(routine_idx as usize)
                        .ok_or(robigo_rtcore::PersistError::Invalid("routine_idx out of range"))?;
                    (
                        Found { ty: sym_type, routine: r as *const Routine, dll: &**info as *const DllInfo },
                        einfo_sexps[dll_idx as usize],
                    )
                };
                let boxed = Box::into_raw(Box::new(found));
                // SAFETY: `sexp` is a live relocated EXTPTRSXP in the loaded heap.
                unsafe { sexp.set_extptr_addr(boxed.cast()) };
                cx.scope(|cx, s| {
                    // SAFETY: live object of this isolate.
                    let kr = s.root(cx, unsafe { Ref::from_sexp(sexp, cx) });
                    crate::memory::register_c_finalizer(cx, kr, free_registered_symbol as *const c_void, DLL_TABLE)?;
                    if let Some(ei) = einfo {
                        // SAFETY: live object of this isolate.
                        let vr = s.root(cx, unsafe { Ref::from_sexp(ei, cx) });
                        register_symbol_eptr(cx, kr, vr)?;
                    }
                    Ok(())
                })
                .map_err(|_: robigo_rtcore::RError| {
                    robigo_rtcore::PersistError::Invalid("failed to register RegisteredNativeSymbol finalizer")
                })?;
            }
            DllExtPtrSnap::NativeSymbol { sexp, dll_idx, sym_type, routine_idx } => {
                let (fun, einfo) = {
                    let list = dlls(cx).list.borrow();
                    let info = list
                        .get(dll_idx as usize)
                        .ok_or(robigo_rtcore::PersistError::Invalid("dll_idx out of range"))?;
                    let routines = info.routines(sym_type);
                    let r = routines
                        .get(routine_idx as usize)
                        .ok_or(robigo_rtcore::PersistError::Invalid("routine_idx out of range"))?;
                    (r.fun, einfo_sexps[dll_idx as usize])
                };
                // SAFETY: `sexp` is a live relocated EXTPTRSXP in the loaded heap.
                unsafe { sexp.set_extptr_addr(fun.cast_mut().cast()) };
                if let Some(ei) = einfo {
                    cx.scope(|cx, s| {
                        // SAFETY: `sexp` is a live relocated object of this isolate.
                        let kr = s.root(cx, unsafe { Ref::from_sexp(sexp, cx) });
                        // SAFETY: `ei` is a live relocated object of this isolate.
                        let vr = s.root(cx, unsafe { Ref::from_sexp(ei, cx) });
                        register_symbol_eptr(cx, kr, vr)
                    })
                    .map_err(|_| robigo_rtcore::PersistError::Invalid("failed to register NativeSymbol weakref"))?;
                }
            }
        }
    }
    Ok(())
}

/// Logical identity of a `rdynload` external pointer for `ROBIGO_START_IMAGE=verify`.
#[derive(PartialEq, Eq)]
enum LogicalDllExtPtr {
    DllInfo(String),
    DllHandle(String),
    RegisteredSymbol(String, SymType, Vec<u8>),
    NativeSymbol(String, SymType, Vec<u8>),
}

fn classify_extptr(cx: &Cx, x: Sexp) -> Option<LogicalDllExtPtr> {
    let d = cx.ext::<Dlls>()?;
    let list = d.list.borrow();
    // SAFETY: `x` is a live EXTPTRSXP of `cx`'s isolate.
    unsafe {
        if x.typ() != EXTPTRSXP {
            return None;
        }
        let tag = x.tag();
        let tag_bytes = if tag.typ() == SYMSXP { tag.sym_name_bytes() } else { b"" };
        let addr = x.car().as_ptr();
        match tag_bytes {
            b"DLLInfo" => {
                let info = list.iter().find(|b| std::ptr::eq(&***b as *const DllInfo, addr.cast::<DllInfo>()))?;
                Some(LogicalDllExtPtr::DllInfo(info.name.clone()))
            }
            b"DLLHandle" => {
                let info = list.iter().find(|b| b.handle == addr.cast())?;
                Some(LogicalDllExtPtr::DllHandle(info.name.clone()))
            }
            b"registered native symbol" => {
                if addr.is_null() {
                    return None;
                }
                let found = &*addr.cast::<Found>();
                let info = list.iter().find(|b| std::ptr::eq(&***b as *const DllInfo, found.dll))?;
                let r = info.routines(found.ty).iter().find(|r| std::ptr::eq(*r, found.routine))?.name.clone();
                Some(LogicalDllExtPtr::RegisteredSymbol(info.name.clone(), found.ty, r))
            }
            b"native symbol" => {
                for info in list.iter() {
                    for ty in [SymType::Call, SymType::Fortran, SymType::C, SymType::External] {
                        if let Some(r) = info.routines(ty).iter().find(|r| r.fun == addr.cast()) {
                            return Some(LogicalDllExtPtr::NativeSymbol(info.name.clone(), ty, r.name.clone()));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }
}

/// Compare two non-null, non-epoch, non-binary `EXTPTRSXP`s across isolates
/// `cx_a` and `cx_b` by logical `rdynload` identity (`ROBIGO_START_IMAGE=verify`).
pub(crate) fn extptr_logical_eq(cx_a: &Cx, a: Sexp, cx_b: &Cx, b: Sexp) -> bool {
    let la = classify_extptr(cx_a, a);
    let lb = classify_extptr(cx_b, b);
    la.is_some() && la == lb
}

/// Register a C-callable function pointer for a built-in package (`R_RegisterCCallable`).
#[cold]
pub(crate) fn register_ccallable(cx: &Cx, pkg: &str, name: &str, fptr: *const c_void) {
    dlls(cx).ccallables.borrow_mut().insert((pkg.to_owned(), name.to_owned()), (fptr, true));
}

/// Whether built-in package `name` is currently loaded in `Dlls`.
pub(crate) fn has_builtin_dll(cx: &Cx, name: &str) -> bool {
    cx.ext::<Dlls>().is_some_and(|d| d.list.borrow().iter().any(|i| i.handle.is_null() && i.name == name))
}

/// Sorted list of registered `(package, name)` C-callable keys (for `verify`).
pub(crate) fn ccallable_names(cx: &Cx) -> Vec<(String, String)> {
    let Some(d) = cx.ext::<Dlls>() else { return Vec::new() };
    let mut out: Vec<(String, String)> = d.ccallables.borrow().keys().cloned().collect();
    out.sort();
    out
}

/// `R_registerSymbolEptr`'s `MAXCOUNT`.
const MAX_COUNT: u32 = 10;

fn dlls(cx: &Cx) -> &Dlls {
    cx.ext::<Dlls>().expect("robigo-rtapi: install() was not called")
}

/// The isolate's table of loaded objects: (name, path) in load order.
pub fn loaded_dlls(cx: &Cx) -> Vec<(String, String)> {
    cx.ext::<Dlls>()
        .map_or_else(Vec::new, |d| d.list.borrow().iter().map(|i| (i.name.clone(), i.path.clone())).collect())
}

/// Typed native-DLL hook layer (`robigo-rtapi`) for
/// [`robigo_rtcore::HooksBuilder::with_native_dll`].
pub const fn native_dll_hooks() -> robigo_rtcore::NativeDllHooks {
    robigo_rtcore::NativeDllHooks { has_native_symbol: has_symbol, is_builtin_dll }
}

/// The table with base in it, its routines registered (`InitDynload`,
/// `R_init_base`), and Rdynload.c's builtins bound.
// R: Rdynload.c:InitDynload, registration.c:R_init_base
pub(crate) fn install(cx: &mut Cx) {
    let call = |name: &[u8], fun: *const c_void, num_args| Routine {
        name: name.to_vec(),
        fun,
        num_args,
        types: None,
        rust_fn: None,
    };
    // R_registerRoutines sets useDynamicLookup from the handle; R_init_base's
    // R_useDynamicSymbols(dll, FALSE) and R_forceSymbols(dll, TRUE)
    let base = DllInfo::new("base".into(), "base".into(), std::ptr::null_mut(), false, true);
    *base.tables.borrow_mut() = Tables {
        c: Box::default(),
        // registration.c's callMethods
        call: Box::new([
            call(b"R_addTaskCallback", robigo_rtapi_base_R_addTaskCallback as *const c_void, 4),
            call(b"R_getTaskCallbackNames", robigo_rtapi_base_R_getTaskCallbackNames as *const c_void, 0),
            call(b"R_removeTaskCallback", robigo_rtapi_base_R_removeTaskCallback as *const c_void, 1),
        ]),
        // registration.c's fortranMethods (LINPACK)
        fortran: Box::new([
            call(b"dqrcf", crate::linpack::dqrcf_ as *const c_void, 8),
            call(b"dqrdc2", crate::linpack::dqrdc2_ as *const c_void, 9),
            call(b"dqrqty", crate::linpack::dqrqty_ as *const c_void, 7),
            call(b"dqrqy", crate::linpack::dqrqy_ as *const c_void, 7),
            call(b"dqrrsd", crate::linpack::dqrrsd_ as *const c_void, 7),
            call(b"dqrxb", crate::linpack::dqrxb_ as *const c_void, 7),
            call(b"dtrco", base_fortran_dtrco as *const c_void, 6),
        ]),
        external: Box::default(),
    };
    // SymbolEptrs = CONS(R_NilValue, R_NilValue), preserved
    let symbol_eptrs = cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.build(o, |cx| cx.cons(cx.nil(), cx.nil())).expect("robigo-rtapi: allocating the DLL table's symbol list");
        cx.global(r.bind(cx))
    });
    let boot_r_home = robigo_inputs::var_os("R_HOME").filter(|h| !h.is_empty());
    cx.set_ext(Dlls {
        list: RefCell::new(vec![Box::new(base)]),
        symbol_eptrs,
        clean_count: Cell::new(MAX_COUNT),
        found: Default::default(),
        ccallables: Default::default(),
        boot_r_home,
    });
    cx.set_ext(robigo_rt::inspect::InspectSubtreeHook(crate::altrep::robigo_rtapi_inspect_subtree));
    crate::pkgs::install(cx);
    robigo_session::SessionHooks::empty().with_native_dll(native_dll_hooks()).install(cx);
    robigo_rt::define_builtins(
        cx,
        &[
            // names.c: {"dyn.load", do_dynload, 0, 111, 4, ...}
            PrimDef { name: "dyn.load", kind: Kind::Builtin(do_dynload, Inline::None), eval: 111, arity: 4 },
            // names.c: {"dyn.unload", do_dynunload, 0, 111, 1, ...}
            PrimDef { name: "dyn.unload", kind: Kind::Builtin(do_dynunload, Inline::None), eval: 111, arity: 1 },
            // names.c: {"getRegisteredRoutines", do_getRegisteredRoutines, 0, 11, 1, ...}
            PrimDef {
                name: "getRegisteredRoutines",
                kind: Kind::Builtin(do_get_registered_routines, Inline::None),
                eval: 11,
                arity: 1,
            },
            // names.c: {"getLoadedDLLs", do_getDllTable, 0, 11, 0, ...}
            PrimDef { name: "getLoadedDLLs", kind: Kind::Builtin(do_get_dll_table, Inline::None), eval: 11, arity: 0 },
            // names.c: {"getSymbolInfo", do_getSymbolInfo, 0, 11, 3, ...}
            PrimDef {
                name: "getSymbolInfo",
                kind: Kind::Builtin(do_get_symbol_info, Inline::None),
                eval: 11,
                arity: 3,
            },
        ],
    );
}

// --- base's routines ----------------------------------------------------
//
// R_init_base registers main.c's task-callback entries for `.Call` and
// LINPACK's QR routines (`dqrdc2`, `dqrcf`, `dqrqty`, `dqrqy`, `dqrrsd`,
// `dqrxb`, `dtrco`) for `.Fortran`. Task callbacks are not yet implemented
// and raise "not implemented" when called; the LINPACK routines delegate to
// `robigo_numerics::linpack`.

crate::entry_internal! {
    /// main.c's `R_addTaskCallback(f, data, useData, name)`, as base
    /// registers it for `.Call`.
    // R: main.c:R_addTaskCallback
    [4] fn robigo_rtapi_base_R_addTaskCallback(f: Sexp, data: Sexp, use_data: Sexp, name: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::task_callbacks::add_task_callback(cx, f, data, use_data, name, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// main.c's `R_getTaskCallbackNames()`.
    // R: main.c:R_getTaskCallbackNames
    [0] fn robigo_rtapi_base_R_getTaskCallbackNames() -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::task_callbacks::get_task_callback_names(cx, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// main.c's `R_removeTaskCallback(which)`.
    // R: main.c:R_removeTaskCallback
    [1] fn robigo_rtapi_base_R_removeTaskCallback(which: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::task_callbacks::remove_task_callback(cx, which, o)?;
        Ok(r.bind(cx).sexp())
    }
}

crate::entry! {
    /// `R_RegisterCCallable(package, name, fptr)`.
    // R: Rdynload.c:R_RegisterCCallable
    [3] fn R_RegisterCCallable(package: *const c_char, name: *const c_char, fptr: *const c_void) -> () => |cx, _s| {
        crate::memory::safepoint(cx)?;
        // SAFETY: C's contract: NUL-terminated strings.
        let (pkg, sym) = unsafe {
            (
                CStr::from_ptr(package).to_string_lossy().into_owned(),
                CStr::from_ptr(name).to_string_lossy().into_owned(),
            )
        };
        dlls(cx).ccallables.borrow_mut().insert((pkg, sym), (fptr, false));
        Ok(())
    }

    /// `R_GetCCallable(package, name)`: hits in the registry allocate nothing
    /// (L8 allocation parity).
    // R: Rdynload.c:R_GetCCallable
    [2] fn R_GetCCallable(package: *const c_char, name: *const c_char) -> *mut c_void => |cx, _s| {
        // SAFETY: C's contract: NUL-terminated strings.
        let (pkg, sym) = unsafe {
            (
                CStr::from_ptr(package).to_string_lossy().into_owned(),
                CStr::from_ptr(name).to_string_lossy().into_owned(),
            )
        };
        let found = dlls(cx).ccallables.borrow().get(&(pkg.clone(), sym.clone())).map(|&(f, _)| f);
        match found {
            Some(f) => Ok(f.cast_mut()),
            None => {
                crate::memory::safepoint(cx)?;
                Err(cx.error(&format!("function '{sym}' not provided by package '{pkg}'")))
            }
        }
    }

    /// `R_FindSymbol(name, pkg, symbol)`.
    // R: Rdynload.c:R_FindSymbol
    [3] fn R_FindSymbol(name: *const c_char, pkg: *const c_char, symbol: *mut c_void) -> *mut c_void => |cx, _s| {
        if name.is_null() {
            return Ok(std::ptr::null_mut());
        }
        // SAFETY: C's contract: NUL-terminated strings (`pkg` may be NULL or "").
        let name_b = unsafe { CStr::from_ptr(name) }.to_bytes();
        let pkg_s = if pkg.is_null() {
            ""
        } else {
            // SAFETY: non-null NUL-terminated C string.
            unsafe { CStr::from_ptr(pkg) }.to_str().unwrap_or("")
        };
        let Some(d) = cx.ext::<Dlls>() else { return Ok(std::ptr::null_mut()) };
        let list = d.list.borrow();
        let mut found = Found::of(SymType::Any);
        let p = find_symbol_in(&list, name_b, pkg_s, &mut found);
        if !p.is_null() && !symbol.is_null() {
            // SAFETY: GNU R's contract fills the caller's `R_RegisteredNativeSymbol`
            // (`Found` is `#[repr(C)]` matching its layout).
            unsafe { symbol.cast::<Found>().write(found) };
        }
        Ok(p.cast_mut())
    }
}

// ---- LINPACK Fortran routines registered by base (appl/*.f) ----------------

#[inline]
fn flen(n: std::ffi::c_int) -> usize {
    if n <= 0 { 0 } else { n as usize }
}

/// # Safety
/// Caller must pass a valid pointer for `len` elements when `len > 0`.
#[inline]
unsafe fn fslice<'a, T>(p: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: caller upholds validity for `len` elements.
        unsafe { std::slice::from_raw_parts(p, len) }
    }
}

/// # Safety
/// Caller must pass a valid mutable pointer for `len` elements when `len > 0`.
#[inline]
unsafe fn fslice_mut<'a, T>(p: *mut T, len: usize) -> &'a mut [T] {
    if len == 0 {
        &mut []
    } else {
        // SAFETY: caller upholds validity for `len` elements.
        unsafe { std::slice::from_raw_parts_mut(p, len) }
    }
}

/// # Safety
/// Caller must pass valid Fortran-ABI pointers matching `appl/dtrco.f`.
// R: appl/dtrco.f
pub(crate) unsafe extern "C" fn base_fortran_dtrco(
    t: *const f64,
    ldt: *const std::ffi::c_int,
    n: *const std::ffi::c_int,
    rcond: *mut f64,
    z: *mut f64,
    job: *const std::ffi::c_int,
) {
    // SAFETY: caller upholds Fortran ABI pointer validity; guard against
    // invalid dimensions or null pointers instead of panicking across FFI.
    unsafe {
        if ldt.is_null() || n.is_null() || rcond.is_null() || job.is_null() {
            return;
        }
        let (ldt, n) = (flen(*ldt), flen(*n));
        let Some(tlen) = ldt.checked_mul(n) else {
            *rcond = 0.0;
            return;
        };
        if ldt < n || (tlen > 0 && t.is_null()) || (n > 0 && z.is_null()) {
            *rcond = 0.0;
            return;
        }
        *rcond = robigo_numerics::linpack::dtrco(fslice(t, tlen), ldt, n, fslice_mut(z, n), *job);
    }
}

// --- symbol lookup ------------------------------------------------------

/// What a lookup found (GNU R's `R_RegisteredNativeSymbol`): the routine's
/// interface (`Any` when found by `dlsym`), the registered routine, and the
/// object it is in.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Found {
    pub ty: SymType,
    /// The registered routine (`symbol.c`, ...), or null.
    pub routine: *const Routine,
    /// The object (`dll`), or null.
    pub dll: *const DllInfo,
}

impl Found {
    pub(crate) fn of(ty: SymType) -> Found {
        Found { ty, routine: std::ptr::null(), dll: std::ptr::null() }
    }
}

/// `R_getDLLRegisteredSymbol(info, name, symbol)`: the routine `name`
/// registered in `info` for the interface `symbol.ty` (any interface for
/// `Any`, in GNU R's order .C, .Call, .Fortran, .External).
// R: Rdynload.c:R_getDLLRegisteredSymbol, Rf_lookupRegistered*Symbol
fn registered_symbol(info: &DllInfo, name: &[u8], symbol: &mut Found) -> *const c_void {
    for t in [SymType::C, SymType::Call, SymType::Fortran, SymType::External] {
        if symbol.ty != SymType::Any && symbol.ty != t {
            continue;
        }
        if let Some(r) = info.routines(t).iter().find(|r| r.name == name) {
            // (the element stays put while the record is loaded)
            *symbol = Found { ty: t, routine: r, dll: info };
            return r.fun;
        }
    }
    std::ptr::null()
}

/// `R_dlsym(info, name, symbol)`: a registered routine, else (when `info`
/// allows dynamic lookup) `dlsym`'s, with Fortran's trailing underscore
/// (HAVE_F77_UNDERSCORE; ELF symbols have no leading one).
// R: Rdynload.c:R_dlsym, unix/dynload.c:R_local_dlsym
fn dlsym(info: &DllInfo, name: &[u8], symbol: &mut Found) -> *const c_void {
    let f = registered_symbol(info, name, symbol);
    if !f.is_null() {
        return f;
    }
    if !info.dynamic_lookup() || info.handle.is_null() {
        return std::ptr::null();
    }
    let sym = |buf: &[u8]| -> *const c_void {
        let Ok(c) = CString::new(buf) else { return std::ptr::null() };
        // SAFETY: a live handle and a symbol name.
        unsafe { raw_dlsym(info.handle, c.as_ptr()) }.cast_const()
    };
    let mut buf = name.to_vec();
    if symbol.ty == SymType::Fortran {
        buf.push(b'_');
    }
    let mut f = sym(&buf);
    if f.is_null() && symbol.ty == SymType::Any {
        buf.push(b'_');
        f = sym(&buf);
    }
    if !f.is_null() {
        symbol.dll = info;
    }
    f
}

/// `R_FindSymbol(name, pkg, symbol)`: the newest loaded object (only the one
/// named `pkg` when it is not empty) that has `name`, skipping objects that
/// force symbols.
// R: Rdynload.c:R_FindSymbol
fn find_symbol_in(list: &[Box<DllInfo>], name: &[u8], pkg: &str, symbol: &mut Found) -> *const c_void {
    let all = pkg.is_empty();
    for info in list.iter().rev() {
        let named = !all && pkg == info.name;
        if (all || named) && !info.force_symbols() {
            let f = dlsym(info, name, symbol);
            if !f.is_null() {
                symbol.dll = &**info;
                return f;
            }
        }
        if named {
            return std::ptr::null();
        }
    }
    std::ptr::null()
}

/// `R_FindSymbol(name, "", NULL) != NULL`: the isolate's `has_native_symbol`
/// hook (RNG.c's `user_unif_rand`, `user_norm_rand`).
// R: Rdynload.c:R_FindSymbol
fn has_symbol(cx: &Cx, name: &[u8]) -> bool {
    let Some(d) = cx.ext::<Dlls>() else { return false };
    let mut symbol = Found::of(SymType::Any);
    !find_symbol_in(&d.list.borrow(), name, "", &mut symbol).is_null()
}

/// Match `path` against `<libs_dir>[/<arch>]/<pkg>.(so|dll)`.
/// Rejects `.` / `..` / multi-segment sub-paths so traversal paths never match.
#[cold]
fn matches_builtin_under_libs(libs: &std::path::Path, pkg: &str, path: &[u8]) -> bool {
    let libs_bytes = robigo_rtcore::clib::os_bytes(libs.as_os_str());
    let norm = |b: &[u8]| -> Vec<u8> {
        #[cfg(windows)]
        {
            let mut v: Vec<u8> = b.iter().map(|&c| if c == b'\\' { b'/' } else { c }).collect();
            if v.len() >= 6 && v.starts_with(b"//?/") && v[5] == b':' {
                v.drain(..4);
            }
            if v.len() >= 2 && v[1] == b':' {
                v[0] = v[0].to_ascii_lowercase();
            }
            v
        }
        #[cfg(not(windows))]
        {
            b.to_vec()
        }
    };
    let libs_norm = norm(libs_bytes);
    let path_norm = norm(path);
    let Some(rest) = path_norm.strip_prefix(libs_norm.as_slice()) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(b"/") else {
        return false;
    };
    let stripped_ext = if cfg!(windows) {
        rest.strip_suffix(b".dll").or_else(|| rest.strip_suffix(b".DLL")).or_else(|| rest.strip_suffix(b".so"))
    } else {
        rest.strip_suffix(b".so")
    };
    let Some(prefix) = stripped_ext.and_then(|s| s.strip_suffix(pkg.as_bytes())) else {
        return false;
    };
    if prefix.is_empty() {
        return true;
    }
    // Sub-arch layout: `<arch>/<pkg>.(so|dll)` (single non-dot component, no '/')
    if let Some(arch) = prefix.strip_suffix(b"/") {
        return !arch.is_empty() && arch != b"." && arch != b".." && !arch.contains(&b'/');
    }
    false
}

/// Match `path` against `<base>/library/<pkg>/libs[/<arch>]/<pkg>.(so|dll)`,
/// trying the zero-syscall lexical path first and falling back to
/// `canonicalize(<base>/library/<pkg>/libs)` on a lexical miss so symlinks
/// anywhere below `R_HOME` resolve without stale caching.
#[cold]
fn matches_builtin_root(base: &std::path::Path, pkg: &str, path: &[u8]) -> bool {
    let libs = base.join("library").join(pkg).join("libs");
    if matches_builtin_under_libs(&libs, pkg, path) {
        return true;
    }
    robigo_inputs::canonicalize(&libs)
        .ok()
        .is_some_and(|canon| canon != libs && matches_builtin_under_libs(&canon, pkg, path))
}

/// If `path` names a built-in pure-Rust base package's virtual `.so`/`.dll` under
/// `<R_HOME>/library/<pkg>/libs[/<arch>]/<pkg>.(so|dll)`, return its unified descriptor.
/// Always keeps the boot tree eligible (even if user code unsets or overrides
/// `R_HOME`), and restricts any runtime `R_HOME` override to an installed package
/// layout (`<R_HOME>/library/<pkg>/DESCRIPTION` exists).
#[cold]
#[inline(never)]
fn lookup_builtin_pkg(cx: &Cx, path: &[u8]) -> Option<&'static crate::pkgs::BuiltinPkg> {
    let slash = if cfg!(windows) {
        path.iter().rposition(|&b| b == b'/' || b == b'\\')?
    } else {
        path.iter().rposition(|&b| b == b'/')?
    };
    let fname = &path[slash + 1..];
    let stem = if cfg!(windows) {
        fname.strip_suffix(b".dll").or_else(|| fname.strip_suffix(b".DLL")).or_else(|| fname.strip_suffix(b".so"))?
    } else {
        fname.strip_suffix(b".so")?
    };
    let pkg = crate::pkgs::find_builtin_pkg(stem)?;

    let boot_r_home = cx.ext::<Dlls>().and_then(|d| d.boot_r_home.as_ref());
    // 1. Always check the boot tree first (lexical fast path, then canonical `libs/`).
    if let Some(boot_raw) = boot_r_home
        && matches_builtin_root(std::path::Path::new(boot_raw), pkg.name, path)
    {
        return Some(pkg);
    }

    // 2. Also check a runtime `R_HOME` override (if different from boot) ONLY when
    //    that tree actually has the package installed (`library/<pkg>/DESCRIPTION`).
    let env_raw = robigo_inputs::var_os("R_HOME").filter(|h| !h.is_empty())?;
    if boot_r_home == Some(&env_raw) {
        return None;
    }
    let env_path = std::path::Path::new(&env_raw);
    if matches_builtin_root(env_path, pkg.name, path)
        && robigo_inputs::is_file(env_path.join("library").join(pkg.name).join("DESCRIPTION"))
    {
        return Some(pkg);
    }
    None
}

/// Whether `path` names a built-in pure-Rust base package DLL (`pkgs/`), so
/// `file.exists()` in `library.dynam()` succeeds even when the `.so`/`.dll` file
/// is absent from `R_HOME/library/<pkg>/libs/`.
///
/// Suffix-gated before any env/fs checks so non-DLL paths pay zero overhead.
#[inline]
fn is_builtin_dll(cx: &Cx, path: &[u8]) -> bool {
    let has_ext = if cfg!(windows) {
        path.ends_with(b".dll") || path.ends_with(b".DLL") || path.ends_with(b".so")
    } else {
        path.ends_with(b".so")
    };
    has_ext && lookup_builtin_pkg(cx, path).is_some()
}

/// Result of checking whether a resolved native symbol targets an in-process
/// pure-Rust built-in base-package routine (`pkgs/`).
pub(crate) enum RustDispatch {
    /// Target is a built-in pure-Rust routine matching the requested interface
    /// and declared arity (no `name` allocation on the happy path).
    Call(crate::pkgs::RustNativeFn),
    /// Target is a built-in pure-Rust routine whose declared arity did not match
    /// the call's argument count.
    WrongArity(i32, Vec<u8>),
    /// Target is a built-in pure-Rust routine from a different interface
    /// (e.g. a `.Call` raw `NativeSymbol` passed to `.External` or `.C`);
    /// must never fall through to C FFI.
    WrongInterface,
    /// Target is a regular C/Fortran native routine.
    Foreign,
}

/// Resolve a pure-Rust built-in routine for `.Call` / `.External` / `.C` /
/// `.Fortran`, ensuring a built-in Rust function pointer can never fall through
/// to C FFI even via a raw `NativeSymbol` external pointer, and checking its
/// declared arity without cloning `r.name` on the happy path.
pub(crate) fn resolve_rust_fn(
    cx: &Cx,
    symbol: &Found,
    fun: *const c_void,
    ty: SymType,
    nargs: Option<usize>,
) -> RustDispatch {
    let dispatch = |r: &Routine, r_ty: SymType| -> RustDispatch {
        match r.rust_fn {
            Some(f) if r_ty == ty => {
                if let Some(n) = nargs
                    && r.num_args > -1
                    && r.num_args as usize != n
                {
                    return RustDispatch::WrongArity(r.num_args, r.name.clone());
                }
                RustDispatch::Call(f)
            }
            Some(_) => RustDispatch::WrongInterface,
            None => RustDispatch::Foreign,
        }
    };
    if !symbol.routine.is_null() {
        // SAFETY: `symbol.routine` points into a loaded `DllInfo`'s routine table.
        return dispatch(unsafe { &*symbol.routine }, symbol.ty);
    }
    // Slow path: raw `NativeSymbol` external pointer (withRegistrationInfo = FALSE).
    let Some(d) = cx.ext::<Dlls>() else { return RustDispatch::Foreign };
    let list = d.list.borrow();
    for info in list.iter().rev() {
        if info.handle.is_null() && info.name != "base" {
            for t in [SymType::Call, SymType::External, SymType::C, SymType::Fortran] {
                if let Some(r) = info.routines(t).iter().find(|r| r.fun == fun)
                    && r.rust_fn.is_some()
                {
                    return dispatch(r, t);
                }
            }
        }
    }
    RustDispatch::Foreign
}

/// Compute the exact `call_indirect` argument count on `wasm32` for a built-in
/// routine invoked through a raw `NativeSymbol` (`withRegistrationInfo = FALSE`).
/// WebAssembly traps on any arity mismatch, whereas native C ABIs ignore extra
/// trailing arguments; this errors cleanly when `nargs` is fewer than the
/// registered `num_args` (cloning the name only on that error path) and passes
/// `num_args` otherwise.
#[cfg(target_arch = "wasm32")]
pub(crate) fn wasm_call_nargs(
    cx: &mut Cx,
    call: Root<'_>,
    fun: *const c_void,
    ty: SymType,
    nargs: usize,
) -> RResult<usize> {
    // The block ends the `Dlls` reference and `RefCell` borrow (both tied to
    // `cx`) before the `&mut Cx` `error_call` in the match below. `found`
    // encodes: no matching routine (`None`), a match with enough arguments
    // (`Some(Ok)`), or too few (`Some(Err)`, the only path that clones `name`).
    let found = {
        let Some(d) = cx.ext::<Dlls>() else { return Ok(nargs) };
        let list = d.list.borrow();
        let mut res = None;
        for info in list.iter().rev() {
            if info.handle.is_null()
                && let Some(r) = info.routines(ty).iter().find(|r| r.fun == fun)
            {
                if r.num_args > -1 {
                    let want = r.num_args as usize;
                    res = Some(if nargs < want { Err((r.num_args, r.name.clone())) } else { Ok(want) });
                }
                break;
            }
        }
        res
    };
    match found {
        Some(Ok(want)) => Ok(want),
        Some(Err((want, name))) => Err(cx.error_call(
            Some(call),
            &format!(
                "Incorrect number of arguments ({nargs}), expecting {want} for '{}'",
                String::from_utf8_lossy(&name)
            ),
        )),
        None => Ok(nargs),
    }
}

/// `R_FindSymbol(name, pkg, &symbol)` for `resolveNativeRoutine`: the
/// routine `name` for interface `ty` in the loaded objects (`pkg`:
/// `PACKAGE`, if given), and what the lookup found. `.Call`'s results are
/// cached (`Dlls::found`).
// R: Rdynload.c:R_FindSymbol, dotcode.c:resolveNativeRoutine
pub(crate) fn find_symbol(cx: &Cx, name: &[u8], pkg: Option<&str>, ty: SymType) -> Option<(*const c_void, Found)> {
    let d = cx.ext::<Dlls>()?;
    let cached = ty == SymType::Call;
    // (a hit allocates nothing)
    if cached
        && let Some(v) = d.found.borrow().get(name)
        && let Some(&(_, f, found)) = v.iter().find(|(p, _, _)| p.as_deref() == pkg)
    {
        return Some((f as *const c_void, found));
    }
    let mut symbol = Found::of(ty);
    let f = find_symbol_in(&d.list.borrow(), name, pkg.unwrap_or(""), &mut symbol);
    if f.is_null() {
        return None;
    }
    if cached {
        d.found.borrow_mut().entry(name.to_vec()).or_default().push((pkg.map(str::to_owned), f as usize, symbol));
    }
    Some((f, symbol))
}

/// `R_FindNativeSymbolFromDLL`'s lookup in the object a "DLLInfo" names:
/// `addr` is its `DLLInfoReference`'s address (`VECTOR_ELT(obj, 4)`).
// R: dotcode.c:R_FindNativeSymbolFromDLL
pub(crate) fn find_symbol_in_dll(
    cx: &mut Cx,
    addr: *mut c_void,
    name: &[u8],
    ty: SymType,
) -> RResult<Option<(*const c_void, Found)>> {
    if addr.is_null() {
        return Err(cx.error("NULL value for DLLInfoReference when looking for DLL"));
    }
    let info = match dll_of(cx, addr) {
        Some(p) => p,
        None => return Err(not_yet(cx, "a DllInfo reference to an object that is not loaded")),
    };
    // SAFETY: a record of the table (dll_of), not freed while this runs.
    let info = unsafe { &*info };
    if info.force_symbols() {
        return Err(cx.error("DLL requires the use of native symbols"));
    }
    let mut symbol = Found::of(ty);
    let f = dlsym(info, name, &mut symbol);
    Ok((!f.is_null()).then_some((f, symbol)))
}

/// The record a `DLLInfoReference`'s address names, if it is one of the
/// table's (`dyn.unload` clears the references of a record it frees; an
/// address C code made up is refused rather than read).
fn dll_of(cx: &Cx, addr: *mut c_void) -> Option<*const DllInfo> {
    let list = dlls(cx).list.borrow();
    list.iter().map(|b| &**b as *const DllInfo).find(|&p| p == addr.cast_const().cast())
}

// --- the R objects ------------------------------------------------------

/// A character vector of length one (`mkString`).
fn str1<'g>(cx: &'g Cx, b: &[u8]) -> Result<Ref<'g>, NeedGc> {
    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
    v.set(0, cx.mk_char(b, robigo_rtcore::Encoding::Native)?);
    Ok(v.finish().into())
}

/// A character vector of `names`.
fn strs<'g>(cx: &'g Cx, names: &[&[u8]]) -> Result<Ref<'g>, NeedGc> {
    let mut v = cx.alloc_vector::<Char<'_>>(names.len())?;
    for (i, n) in names.iter().enumerate() {
        v.set(i, cx.mk_char(n, robigo_rtcore::Encoding::Native)?);
    }
    Ok(v.finish().into())
}

/// The DLL table's objects a start makes (`getLoadedDLLs()`, the
/// registered routines' `NativeSymbolInfo`s and their weak references):
/// pointers into the records `R_registerRoutines` copied and the dynamic
/// linker's handles, which an image of the start makes again by loading
/// the same DLLs (`dlopen` and `R_init_<pkg>`, each recorded).
const DLL_TABLE: robigo_inputs::Why = robigo_inputs::Why::rebuilt(
    "the DLL table (getLoadedDLLs(), NativeSymbolInfo)",
    "made again by loading the same DLLs (dlopen, R_init_<pkg>)",
);

/// `R_MakeExternalPtr(p, install(tag), R_NilValue)` with class `class`.
fn extptr<'g>(cx: &'g Cx, p: *mut c_void, tag: &[u8], class: &[u8]) -> Result<Ref<'g>, NeedGc> {
    let nil = cx.nil().sexp();
    let t = cx.install(tag)?.as_ref().sexp();
    let class = str1(cx, class)?;
    let attrs = cx.cons_tagged(class, cx.nil(), cx.sym(RSym::Class))?;
    // SAFETY: live objects of this heap; an EXTPTRSXP's car is its address
    // (untraced); the fresh object takes its attributes without a barrier.
    unsafe {
        let x = cx.alloc_node_raw(EXTPTRSXP, nil, nil, t)?;
        x.set_extptr_addr_for(p.cast(), DLL_TABLE);
        x.set_attrib(attrs.sexp());
        x.set_object(true);
        Ok(Ref::from_sexp(x, cx))
    }
}

/// A list of `elts`, its attributes `attrs` (tag, value) in that order, an
/// object when one of them is the class.
fn list_with<'g>(cx: &'g Cx, elts: &[Ref<'g>], attrs: &[(RSym, Ref<'g>)]) -> Result<Ref<'g>, NeedGc> {
    let mut l = cx.alloc_vector::<Ref<'_>>(elts.len())?;
    for (i, &e) in elts.iter().enumerate() {
        l.set(i, e);
    }
    let mut a = cx.nil();
    for &(tag, v) in attrs.iter().rev() {
        a = cx.cons_tagged(v, a, cx.sym(tag))?;
    }
    l.set_attrib(a);
    if attrs.iter().any(|(t, _)| *t == RSym::Class) {
        l.set_object(true);
    }
    Ok(l.finish().into())
}

/// `Rf_MakeDLLInfo(info)`: a list `name`, `path`, `dynamicLookup`, `handle`
/// (class "DLLHandle"), `info` (class "DLLInfoReference") and
/// `forceSymbols`, of class "DLLInfo".
// R: Rdynload.c:Rf_MakeDLLInfo, Rf_makeDllObject, Rf_makeDllInfoReference
fn dll_info<'g>(cx: &'g Cx, info: &DllInfo, made: &mut Made) -> Result<Ref<'g>, NeedGc> {
    let ehandle = extptr(cx, info.handle, b"DLLHandle", b"DLLHandle")?;
    // R: Rdynload.c:Rf_makeDllInfoReference (DLLInfoEptrs)
    let einfo = match info.eref.get() {
        Some(g) => g.bind(cx),
        None => {
            let e = extptr(cx, (info as *const DllInfo).cast_mut().cast(), b"DLLInfo", b"DLLInfoReference")?;
            // (a build retried after a collection reuses it)
            let _ = info.eref.set(cx.global(e));
            e
        }
    };
    // R_registerSymbolEptr(ehandle, einfo), once the build is done
    made.eptrs.push((ehandle.sexp(), einfo.sexp()));
    let elts = [
        str1(cx, info.name.as_bytes())?,
        str1(cx, info.path.as_bytes())?,
        cx.logical_value(info.dynamic_lookup() as i32),
        ehandle,
        einfo,
        cx.logical_value(info.force_symbols() as i32),
    ];
    let names = strs(cx, &[b"name", b"path", b"dynamicLookup", b"handle", b"info", b"forceSymbols"])?;
    let class = str1(cx, b"DLLInfo")?;
    list_with(cx, &elts, &[(RSym::Names, names), (RSym::Class, class)])
}

/// The address of a `RegisteredNativeSymbol`: GNU R's malloc'd copy of the
/// lookup's result, freed by the reference's C finalizer.
// R: Rdynload.c:freeRegisteredNativeSymbolCopy
extern "C" fn free_registered_symbol(r: Sexp) {
    // SAFETY: the collector runs this once, on the external pointer
    // `registered_symbol_ref` made, whose address is a `Box<Found>` (or null).
    unsafe {
        let p = r.car().as_ptr().cast::<Found>();
        if !p.is_null() {
            drop(Box::from_raw(p));
        }
    }
}

/// `createRSymbolObject(sname, f, symbol, withRegistrationInfo)`: a list
/// `name`, `address`, `dll` and, for a registered routine, `numParameters`,
/// of class "NativeSymbolInfo" (after "CallRoutine", ... for a registered
/// one). Its address is a "RegisteredNativeSymbol" holding a copy of
/// `symbol` when registration information is asked for, else a
/// "NativeSymbol" holding `f`. `copy` is that copy's address, once
/// allocated (the C finalizer is registered after the object is built).
// R: Rdynload.c:createRSymbolObject, Rf_MakeNativeSymbolRef,
// Rf_MakeRegisteredNativeSymbol
fn symbol_object<'g>(
    cx: &'g Cx,
    sname: Option<Ref<'g>>,
    f: *const c_void,
    symbol: &Found,
    copy: Option<*mut Found>,
    made: &mut Made,
) -> Result<Ref<'g>, NeedGc> {
    let registered = symbol.ty != SymType::Any;
    let sname = match sname {
        Some(s) => s,
        // SAFETY: a lookup's routine is an element of a loaded record.
        None => str1(cx, &unsafe { &*symbol.routine }.name)?,
    };
    let address = match copy {
        Some(p) => {
            let e = extptr(cx, p.cast(), b"registered native symbol", b"RegisteredNativeSymbol")?;
            made.regs.push(e.sexp());
            e
        }
        None => extptr(cx, f.cast_mut(), b"native symbol", b"NativeSymbol")?,
    };
    let dll = if symbol.dll.is_null() {
        cx.nil()
    } else {
        // SAFETY: as above: the record is loaded.
        let rinfo = dll_info(cx, unsafe { &*symbol.dll }, made)?;
        // R_registerSymbolEptr(eaddress, einfo), once the build is done
        let einfo = rinfo.as_vector::<Ref<'_>>().unwrap().get(4);
        made.eptrs.push((address.sexp(), einfo.sexp()));
        rinfo
    };
    let mut elts = vec![sname, address, dll];
    let mut names: Vec<&[u8]> = vec![b"name", b"address", b"dll"];
    let mut class: Vec<&[u8]> = vec![b"NativeSymbolInfo"];
    if registered {
        let class_name: &[u8] = match symbol.ty {
            SymType::C => b"CRoutine",
            SymType::Call => b"CallRoutine",
            SymType::Fortran => b"FortranRoutine",
            SymType::External => b"ExternalRoutine",
            SymType::Any => unreachable!(),
        };
        // SAFETY: as above: the record is loaded.
        let n = if symbol.routine.is_null() { -1 } else { unsafe { &*symbol.routine }.num_args };
        elts.push(cx.alloc_copy(&[n])?.finish().into());
        names.push(b"numParameters");
        class.insert(0, class_name);
    }
    let class = strs(cx, &class)?;
    let names = strs(cx, &names)?;
    list_with(cx, &elts, &[(RSym::Class, class), (RSym::Names, names)])
}

/// `R_getRoutineSymbols(type, info)`: the routines of one interface, a list
/// of class "NativeRoutineList".
// R: Rdynload.c:R_getRoutineSymbols
fn routine_list<'g>(cx: &'g Cx, info: &DllInfo, t: SymType, made: &mut Made) -> Result<Ref<'g>, NeedGc> {
    // the routines' addresses first: building runs no C, but holds no
    // borrow of the table while it allocates
    let routines: Vec<*const Routine> = info.routines(t).iter().map(|r| r as *const Routine).collect();
    let mut elts = Vec::with_capacity(routines.len());
    if !routines.is_empty() {
        // Hoist immutable strings, tags, and the shared DLLInfoReference out of
        // the per-routine loop while keeping a fresh DLLHandle + DLLInfo per
        // routine so mutating one routine's handle attributes cannot alias
        // another's.
        let einfo = match info.eref.get() {
            Some(g) => g.bind(cx),
            None => {
                let e = extptr(cx, (info as *const DllInfo).cast_mut().cast(), b"DLLInfo", b"DLLInfoReference")?;
                let _ = info.eref.set(cx.global(e));
                e
            }
        };
        let dll_name = str1(cx, info.name.as_bytes())?;
        let dll_path = str1(cx, info.path.as_bytes())?;
        let dll_dyn = cx.logical_value(info.dynamic_lookup() as i32);
        let dll_force = cx.logical_value(info.force_symbols() as i32);
        let dll_names = strs(cx, &[b"name", b"path", b"dynamicLookup", b"handle", b"info", b"forceSymbols"])?;
        let dll_class = str1(cx, b"DLLInfo")?;
        let handle_tag = cx.install(b"DLLHandle")?.as_ref().sexp();
        let handle_class = str1(cx, b"DLLHandle")?;
        let reg_tag = cx.install(b"registered native symbol")?.as_ref().sexp();
        let reg_class = str1(cx, b"RegisteredNativeSymbol")?;
        let class_name: &[u8] = match t {
            SymType::C => b"CRoutine",
            SymType::Call => b"CallRoutine",
            SymType::Fortran => b"FortranRoutine",
            SymType::External => b"ExternalRoutine",
            SymType::Any => unreachable!(),
        };
        let sym_class = strs(cx, &[class_name, b"NativeSymbolInfo"])?;
        let sym_names = strs(cx, &[b"name", b"address", b"dll", b"numParameters"])?;
        let nil = cx.nil().sexp();
        let class_sym = cx.sym(RSym::Class);
        for r in routines {
            let symbol = Found { ty: t, routine: r, dll: info };
            let copy = made.next(symbol);
            // SAFETY: an element of the loaded record's table.
            let rref = unsafe { &*r };
            let sname = str1(cx, &rref.name)?;
            let e_attrs = cx.cons_tagged(reg_class, cx.nil(), class_sym)?;
            // SAFETY: live objects of this heap; fresh EXTPTRSXP takes its attrs without a barrier.
            let address = unsafe {
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, nil, reg_tag)?;
                x.set_extptr_addr_for(copy.cast(), DLL_TABLE);
                x.set_attrib(e_attrs.sexp());
                x.set_object(true);
                Ref::from_sexp(x, cx)
            };
            made.regs.push(address.sexp());
            made.eptrs.push((address.sexp(), einfo.sexp()));
            let h_attrs = cx.cons_tagged(handle_class, cx.nil(), class_sym)?;
            // SAFETY: as above; each routine gets its own DLLHandle EXTPTRSXP.
            let ehandle = unsafe {
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, nil, handle_tag)?;
                x.set_extptr_addr_for(info.handle.cast(), DLL_TABLE);
                x.set_attrib(h_attrs.sexp());
                x.set_object(true);
                Ref::from_sexp(x, cx)
            };
            made.eptrs.push((ehandle.sexp(), einfo.sexp()));
            let rinfo = list_with(
                cx,
                &[dll_name, dll_path, dll_dyn, ehandle, einfo, dll_force],
                &[(RSym::Names, dll_names), (RSym::Class, dll_class)],
            )?;
            let n_params: Ref<'_> = cx.alloc_copy(&[rref.num_args])?.finish().into();
            elts.push(list_with(
                cx,
                &[sname, address, rinfo, n_params],
                &[(RSym::Class, sym_class), (RSym::Names, sym_names)],
            )?);
        }
    }
    let class = str1(cx, b"NativeRoutineList")?;
    list_with(cx, &elts, &[(RSym::Class, class)])
}

/// What a build hands out that needs work once it is done: the copies
/// "RegisteredNativeSymbol" references hold, the references made in the
/// build's last (successful) run, and the external pointers to enter in
/// `SymbolEptrs`, each with its object's `DLLInfoReference`. A run that
/// needs a collection is retried from the start: its copies are reused in
/// order.
#[derive(Default)]
struct Made {
    all: Vec<*mut Found>,
    used: usize,
    regs: Vec<Sexp>,
    eptrs: Vec<(Sexp, Sexp)>,
}

impl Made {
    fn start(&mut self) {
        self.used = 0;
        self.regs.clear();
        self.eptrs.clear();
    }
    fn next(&mut self, symbol: Found) -> *mut Found {
        if self.used == self.all.len() {
            self.all.push(Box::into_raw(Box::new(symbol)));
        }
        let p = self.all[self.used];
        // SAFETY: a box of ours, not yet handed to a reference.
        unsafe { *p = symbol };
        self.used += 1;
        p
    }
    /// Register each made reference's finalizer, free the copies no
    /// reference took, and enter the external pointers in `SymbolEptrs`.
    fn finish(mut self, cx: &mut Cx, regs: &[Root<'_>], eptrs: &[(Root<'_>, Root<'_>)]) -> RResult<()> {
        for p in self.all.drain(self.used..) {
            // SAFETY: ours, never handed out.
            drop(unsafe { Box::from_raw(p) });
        }
        // the rest belong to the references now: their finalizers free them
        // (one whose registration fails below is leaked, never freed twice)
        self.all.clear();
        for &r in regs {
            crate::memory::register_c_finalizer(cx, r, free_registered_symbol as *const c_void, DLL_TABLE)?;
        }
        for &(e, i) in eptrs {
            register_symbol_eptr(cx, e, i)?;
        }
        Ok(())
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        // a build that failed: no reference holds a copy
        for p in self.all.drain(..) {
            // SAFETY: ours; `finish` forgot the ones references took.
            drop(unsafe { Box::from_raw(p) });
        }
    }
}

/// Build `f`'s result into `out`, then do what [`Made::finish`] does for
/// what it handed out.
fn build_made(
    cx: &mut Cx,
    out: Out<'_>,
    mut f: impl for<'g> FnMut(&'g Cx, &mut Made) -> Result<Ref<'g>, NeedGc>,
) -> RResult<()> {
    let mut made = Made::default();
    cx.scope(|cx, s| {
        let res = s.out(cx);
        let r = res.root();
        cx.build(res, |cx| {
            made.start();
            f(cx, &mut made)
        })?;
        // root what the result holds while the work allocates
        let held = |cx: &mut Cx, x: Sexp| {
            // SAFETY: an object of the result just built, rooted by `r`, and
            // nothing has collected since.
            s.root(cx, unsafe { Ref::from_sexp(x, cx) })
        };
        let regs: Vec<Root<'_>> = std::mem::take(&mut made.regs).into_iter().map(|x| held(cx, x)).collect();
        let eptrs: Vec<(Root<'_>, Root<'_>)> =
            std::mem::take(&mut made.eptrs).into_iter().map(|(e, i)| (held(cx, e), held(cx, i))).collect();
        std::mem::take(&mut made).finish(cx, &regs, &eptrs)?;
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

/// A weak reference's key and value (`WEAKREF_KEY`, `WEAKREF_VALUE`).
///
/// # Safety
/// `w` is a live WEAKREFSXP of this isolate.
unsafe fn weak_key_value(w: Sexp) -> (Sexp, Sexp) {
    // SAFETY: the caller's contract: a weak reference's elements 0 and 1.
    unsafe {
        let d = w.std_data().cast::<Sexp>();
        (*d, *d.add(1))
    }
}

/// `R_registerSymbolEptr(eptr, einfo)`: every `MAX_COUNT`-th call drops the
/// entries whose key is gone, then a weak reference keyed by `eptr` with
/// `einfo` as value goes at the head of `SymbolEptrs`.
// R: Rdynload.c:R_registerSymbolEptr
fn register_symbol_eptr(cx: &mut Cx, eptr: Root<'_>, einfo: Root<'_>) -> RResult<()> {
    let d = dlls(cx);
    let c = d.clean_count.get() - 1;
    if c == 0 {
        d.clean_count.set(MAX_COUNT);
        let nil = cx.nil().sexp();
        let head = d.symbol_eptrs.bind(cx).sexp();
        cx.scope(|cx, s| {
            // (nothing below allocates: the words stay put)
            // SAFETY: SymbolEptrs is a pairlist of weak references.
            unsafe {
                let mut last = head;
                let mut next = head.cdr();
                while next != nil {
                    if weak_key_value(next.car()).0 == nil {
                        let l = s.root(cx, Ref::from_sexp(last, cx));
                        let rest = s.root(cx, Ref::from_sexp(next.cdr(), cx));
                        cx.set_cdr(l, rest);
                    } else {
                        last = next;
                    }
                    next = next.cdr();
                }
            }
        });
    } else {
        d.clean_count.set(c);
    }
    cx.scope(|cx, s| {
        let nil = s.root(cx, cx.nil());
        let w = crate::memory::new_weak_ref(cx, s, eptr, einfo, nil, false, DLL_TABLE)?;
        // SAFETY: the fresh reference, rooted by the collector's list.
        let w = s.root(cx, unsafe { Ref::from_sexp(w, cx) });
        let head = s.root(cx, dlls(cx).symbol_eptrs.bind(cx));
        let rest = s.root(cx, head.bind(cx).as_cons().unwrap().cdr());
        let o = s.out(cx);
        let cell = o.root();
        cx.build(o, |cx| cx.cons(w.bind(cx), rest.bind(cx)))?;
        cx.set_cdr(head, cell);
        Ok(())
    })
}

/// `.Internal(getLoadedDLLs())`: a list of the loaded objects' "DLLInfo",
/// named by their names, of class "DLLInfoList".
// R: Rdynload.c:do_getDllTable, R_getDllTable
fn do_get_dll_table(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prims::check_arity(cx, call, args.len(), "getLoadedDLLs", 0, true)?;
    build_made(cx, out, |cx, made| {
        let list = dlls(cx).list.borrow();
        let elts = list.iter().map(|i| dll_info(cx, i, made)).collect::<Result<Vec<_>, _>>()?;
        let names: Vec<&[u8]> = list.iter().map(|i| i.name.as_bytes()).collect();
        let class = str1(cx, b"DLLInfoList")?;
        let names = strs(cx, &names)?;
        list_with(cx, &elts, &[(RSym::Class, class), (RSym::Names, names)])
    })
}

/// The address of a `DLLInfoReference` (`R_ExternalPtrAddr`), checked as
/// `R_getRegisteredRoutines` and `R_getSymbolInfo` check it.
fn dll_reference(cx: &mut Cx, addr: *mut c_void) -> RResult<*const DllInfo> {
    if addr.is_null() {
        return Err(cx.error("NULL value passed for DllInfo"));
    }
    match dll_of(cx, addr) {
        Some(p) => Ok(p),
        None => Err(not_yet(cx, "a DllInfo reference to an object that is not loaded")),
    }
}

/// `.Internal(getRegisteredRoutines(dll))`: the routines registered in the
/// object `dll` refers to, a list `.C`, `.Call`, `.Fortran`, `.External`.
// R: Rdynload.c:do_getRegisteredRoutines, R_getRegisteredRoutines
fn do_get_registered_routines(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    robigo_rt::prims::check_arity(cx, call, args.len(), "getRegisteredRoutines", 1, true)?;
    let dll = args.get(cx, 0);
    // GNU R tests `TYPEOF(dll) != EXTPTRSXP && R_ExternalPtrTag(dll) !=
    // install("DLLInfo")`: the tag is read only when `dll` is not an
    // external pointer, so R_ExternalPtrTag's own check raises
    if dll.sexptype() != EXTPTRSXP {
        let t = robigo_rtbuiltins::util::sexptype2char(dll.sexptype());
        return Err(cx.error(&format!("R_ExternalPtrTag: argument of type {t} is not an external pointer")));
    }
    let View::ExtPtr(e) = dll.view() else { unreachable!("an external pointer") };
    let addr = e.addr();
    let info = dll_reference(cx, addr)?;
    build_made(cx, out, |cx, made| {
        // SAFETY: a record of the table (dll_reference), loaded while this
        // runs.
        let info = unsafe { &*info };
        let elts = [
            routine_list(cx, info, SymType::C, made)?,
            routine_list(cx, info, SymType::Call, made)?,
            routine_list(cx, info, SymType::Fortran, made)?,
            routine_list(cx, info, SymType::External, made)?,
        ];
        let names = strs(cx, &[b".C", b".Call", b".Fortran", b".External"])?;
        list_with(cx, &elts, &[(RSym::Names, names)])
    })
}

/// `translateCharFP(s)`: `s` in the native encoding, or the message of its
/// error.
// R: sysutils.c:translateCharFP
fn translate_fp(cx: &Cx, s: Char<'_>) -> Result<Vec<u8>, String> {
    robigo_rtbuiltins::text::to_native_fp(robigo_rtbuiltins::coerce::text(s), cx.locale()).map(|b| b.into_owned())
}

/// `.Internal(getSymbolInfo(name, package, withRegistrationInfo))`: the
/// routine `name` (in `package`, a name or a `DLLInfoReference`; any loaded
/// object when it is empty), as `createRSymbolObject` describes it, or NULL.
// R: Rdynload.c:do_getSymbolInfo, R_getSymbolInfo
fn do_get_symbol_info(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prims::check_arity(cx, call, args.len(), "getSymbolInfo", 3, true)?;
    let sname = args.get(cx, 0);
    let name = match sname.as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => translate_fp(cx, v.get(0)),
        _ => return Err(cx.error("invalid 'name' argument")),
    };
    let name = match name {
        Ok(n) => n,
        Err(m) => return Err(cx.error(&m)),
    };
    let spackage = args.get(cx, 1);
    let mut symbol = Found::of(SymType::Any);
    // `length(spackage)`: a name or a reference here
    let f = if spackage.sexptype() == NILSXP || spackage.len() == Some(0) {
        find_symbol_in(&dlls(cx).list.borrow(), &name, "", &mut symbol)
    } else if let Some(v) = spackage.as_vector::<Char<'_>>() {
        let pkg = match translate_fp(cx, v.get(0)) {
            Ok(p) => p,
            Err(m) => return Err(cx.error(&m)),
        };
        let pkg = String::from_utf8_lossy(&pkg).into_owned();
        find_symbol_in(&dlls(cx).list.borrow(), &name, &pkg, &mut symbol)
    } else if let View::ExtPtr(e) = spackage.view()
        && e.tag().as_sym().is_some_and(|t| t.name_bytes() == b"DLLInfo")
    {
        let addr = e.addr();
        let info = dll_reference(cx, addr)?;
        // SAFETY: a record of the table (dll_reference), loaded while this
        // runs.
        dlsym(unsafe { &*info }, &name, &mut symbol)
    } else {
        return Err(cx.error("must pass package name or DllInfo reference"));
    };
    if f.is_null() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    // asBool2(withRegistrationInfo, R_NilValue)
    let with_reg = {
        let x = args.get(cx, 2);
        let (v, n) = robigo_rtbuiltins::util::as_logical_n(cx, x);
        if robigo_rtbuiltins::util::is_vector_atomic(x) && n > 1 {
            return Err(cx.error_call(None, &format!("'length = {n}' in coercion to 'logical(1)'")));
        }
        if v == robigo_heap::NA_LOGICAL {
            return Err(cx.error_call(None, "NA in coercion to boolean"));
        }
        v != 0
    };
    let sname = args.root(0);
    build_made(cx, out, |cx, made| {
        let copy = (with_reg && !symbol.routine.is_null() && !symbol.dll.is_null()).then(|| made.next(symbol));
        symbol_object(cx, Some(sname.bind(cx)), f, &symbol, copy, made)
    })
}

// --- dyn.load -----------------------------------------------------------

/// The first element of a character vector of length one, as bytes.
fn string1(cx: &Cx, x: Ref<'_>) -> Option<Vec<u8>> {
    let v = x.as_vector::<Char<'_>>()?;
    (!v.is_empty() && v.get(0) != cx.na_string()).then(|| v.get(0).bytes().to_vec())
}

/// GNU R's `GetFullDLLPath`: a relative path is the working directory's;
/// `~` is expanded.
// R: unix/dynload.c:getFullDLLPath, gnuwin32/dynload.c:getFullDLLPath
fn full_dll_path(cx: &mut Cx, call: Root<'_>, path: &str) -> RResult<String> {
    if let Some(rest) = path.strip_prefix('~') {
        let home = robigo_inputs::var("HOME").unwrap_or_default();
        return Ok(format!("{home}{rest}"));
    }
    let is_abs =
        path.starts_with('/') || (cfg!(windows) && (path.starts_with('\\') || path.as_bytes().get(1) == Some(&b':')));
    if is_abs {
        return Ok(path.to_owned());
    }
    match robigo_inputs::current_dir() {
        Ok(d) => {
            #[cfg(windows)]
            let dir = d.to_string_lossy().replace('\\', "/");
            #[cfg(not(windows))]
            let dir = d.display().to_string();
            Ok(format!("{dir}/{path}"))
        }
        Err(_) => Err(cx.error_call(Some(call), "cannot get working directory!")),
    }
}

/// Platform `dlsym` / `GetProcAddress`.
#[cfg(unix)]
unsafe fn raw_dlsym(handle: *mut c_void, name: *const libc::c_char) -> *mut c_void {
    // SAFETY: caller guarantees `handle` is live and `name` is NUL-terminated.
    unsafe { libc::dlsym(handle, name) }
}

#[cfg(windows)]
unsafe fn raw_dlsym(handle: *mut c_void, name: *const libc::c_char) -> *mut c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const libc::c_char) -> *mut c_void;
    }
    // SAFETY: caller guarantees `handle` is a live HMODULE and `name` is NUL-terminated.
    unsafe { GetProcAddress(handle, name) }
}

#[cfg(not(any(unix, windows)))]
unsafe fn raw_dlsym(_handle: *mut c_void, _name: *const libc::c_char) -> *mut c_void {
    std::ptr::null_mut()
}

/// Platform `dlerror` / Win32 `FormatMessageA`.
#[cfg(unix)]
fn last_dl_error() -> String {
    // SAFETY: `dlerror` returns the thread's last dynamic loader error string.
    let e = unsafe { libc::dlerror() };
    if e.is_null() {
        String::new()
    } else {
        // SAFETY: non-null NUL-terminated C string from `dlerror`.
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    }
}

#[cfg(windows)]
fn last_dl_error() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
        fn FormatMessageA(
            dwFlags: u32,
            lpSource: *const c_void,
            dwMessageId: u32,
            dwLanguageId: u32,
            lpBuffer: *mut libc::c_char,
            nSize: u32,
            Arguments: *const c_void,
        ) -> u32;
    }
    const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x0000_1000;
    const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0000_0200;
    let mut buf = [0u8; 512];
    // SAFETY: `GetLastError` and `FormatMessageA` write at most `buf.len()` bytes into `buf`.
    unsafe {
        let code = GetLastError();
        let n = FormatMessageA(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            code,
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            std::ptr::null(),
        ) as usize;
        if n == 0 {
            return format!("LoadLibrary failure (Windows error {code})");
        }
        String::from_utf8_lossy(&buf[..n]).trim().to_owned()
    }
}

#[cfg(not(any(unix, windows)))]
fn last_dl_error() -> String {
    "robigo: 'dyn.load' of external shared libraries is not implemented yet on this platform".to_owned()
}

/// C trampoline for `dlopen` (Unix) or `LoadLibraryExA` (Windows) called through `Cx::call_c`.
#[cfg(unix)]
unsafe extern "C" fn dlopen_trampoline(path: *const libc::c_char, flags: libc::c_int) -> *mut c_void {
    // SAFETY: `path` is a NUL-terminated C string pointer.
    robigo_inputs::dlopen(unsafe { std::ffi::CStr::from_ptr(path) }, flags)
}

#[cfg(windows)]
unsafe extern "C" fn dlopen_trampoline(path: *const libc::c_char, flags: libc::c_int) -> *mut c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExA(lpLibFileName: *const libc::c_char, hFile: *mut c_void, dwFlags: u32) -> *mut c_void;
        fn LoadLibraryA(lpLibFileName: *const libc::c_char) -> *mut c_void;
    }
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    // SAFETY: `path` is a NUL-terminated C string pointer.
    let s = unsafe { std::ffi::CStr::from_ptr(path) };
    let _ = flags;
    if s.to_bytes().contains(&b'\\') {
        // SAFETY: `path` has backslashes so `LOAD_WITH_ALTERED_SEARCH_PATH` is valid.
        unsafe { LoadLibraryExA(path, std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) }
    } else {
        // SAFETY: valid NUL-terminated DLL name.
        unsafe { LoadLibraryA(path) }
    }
}

#[cfg(not(any(unix, windows)))]
unsafe extern "C" fn dlopen_trampoline(_path: *const libc::c_char, _flags: libc::c_int) -> *mut c_void {
    std::ptr::null_mut()
}

/// C trampoline for `dlclose` (Unix) or `FreeLibrary` (Windows) called through `Cx::call_c`.
#[cfg(unix)]
unsafe extern "C" fn dlclose_trampoline(handle: *mut c_void) -> libc::c_int {
    // SAFETY: `handle` is a live handle returned by `dlopen`.
    unsafe { libc::dlclose(handle) }
}

#[cfg(windows)]
unsafe extern "C" fn dlclose_trampoline(handle: *mut c_void) -> libc::c_int {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FreeLibrary(hLibModule: *mut c_void) -> i32;
    }
    // SAFETY: `handle` is a live HMODULE returned by `LoadLibrary`.
    let ok = unsafe { FreeLibrary(handle) };
    if ok != 0 { 0 } else { -1 }
}

#[cfg(not(any(unix, windows)))]
unsafe extern "C" fn dlclose_trampoline(_handle: *mut c_void) -> libc::c_int {
    -1
}

/// Load a shared object into `LoadedDLLs` and run its `R_init_<name>` routine.
// R: Rdynload.c:AddDLL
#[cold]
#[inline(never)]
pub(crate) fn add_dll(cx: &mut Cx, path: &str, local: bool, now: bool) -> RResult<Result<*const DllInfo, String>> {
    /// What the table says to do with `path`.
    enum Plan {
        /// A record is in the list: at this index if loaded already, or
        /// `usize::MAX` for a built-in package's record just pushed.
        Listed(usize),
        /// AddDLL refuses the path with this message.
        Refused(String),
        /// Open this object with dlopen.
        Open { cpath: CString, flags: libc::c_int },
    }
    let builtin_pkg = lookup_builtin_pkg(cx, path.as_bytes());
    let plan = {
        let d = dlls(cx);
        d.found.borrow_mut().clear();
        let mut list = d.list.borrow_mut();
        // a path loaded already moves to the end of the list
        if let Some(k) = list.iter().position(|i| i.path == path) {
            let info = list.remove(k);
            list.push(info);
            Plan::Listed(list.len() - 1)
        } else if list.len() == MAX_NUM_DLLS {
            Plan::Refused("`maximal number of DLLs reached...".to_owned())
        } else if let Some(pkg) = builtin_pkg {
            let mut info = DllInfo::new(pkg.name.to_owned(), path.to_owned(), std::ptr::null_mut(), false, true);
            info.on_unload = pkg.unload;
            list.push(Box::new(info));
            Plan::Listed(usize::MAX)
        } else {
            // R: unix/dynload.c:computeDLOpenFlag / gnuwin32/dynload.c
            #[cfg(unix)]
            let flags = {
                let mut f = if local { libc::RTLD_LOCAL } else { libc::RTLD_GLOBAL };
                f |= if now { libc::RTLD_NOW } else { libc::RTLD_LAZY };
                f
            };
            #[cfg(not(unix))]
            let flags: libc::c_int = {
                let _ = (local, now);
                0
            };
            #[cfg(windows)]
            let load_path = path.replace('/', "\\");
            #[cfg(not(windows))]
            let load_path = path;
            match CString::new(load_path) {
                Ok(cpath) => Plan::Open { cpath, flags },
                Err(_) => Plan::Refused("embedded nul in the path".to_owned()),
            }
        }
    };
    let loaded = match plan {
        Plan::Listed(k) => Ok(k),
        Plan::Refused(m) => Err(m),
        Plan::Open { cpath, flags } => {
            // SAFETY: a NUL-terminated path. The library's initializers run
            // inside `dlopen` as GNU R runs them: inside a native entry so
            // C++ static initializers may call R C API exports (`Rf_install`,
            // `Rf_allocVector`, `Rf_mkChar`, `R_PreserveObject`, as `dplyr`
            // does), with `loader::with_loader` priming lazy caches and
            // tracking loader depth, and with `ENV` held shared via
            // `clib::with_env_shared` outside the unwind landing so a jump
            // still releases `ENV` and `loader_depth` (though a longjmp or
            // C++ exception out of an initializer remains as undefined in
            // glibc as in GNU R). `R_init_<pkg>` runs after, outside the lock.
            let h = match robigo_rtcore::loader::with_loader(cx, |cx| {
                robigo_rtcore::clib::with_env_shared_for(cx, |cx| {
                    // SAFETY: NUL-terminated path and valid `dlopen` flags.
                    unsafe {
                        cx.call_c(
                            dlopen_trampoline as unsafe extern "C" fn(*const libc::c_char, libc::c_int) -> *mut c_void,
                            [cpath.as_ptr() as usize, flags as usize],
                            0,
                        )
                    }
                })
            })? {
                robigo_rtcore::Native6::Word(w) => w as *mut c_void,
                _ => unreachable!(),
            };
            if h.is_null() {
                Err(last_dl_error())
            } else {
                // R_RegisterDLL: the basename without SHLIB_EXT
                let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
                let stripped = if cfg!(windows) {
                    base.strip_suffix(".dll").or_else(|| base.strip_suffix(".DLL")).or_else(|| base.strip_suffix(".so"))
                } else {
                    base.strip_suffix(".so")
                };
                let name = stripped.filter(|n| !n.is_empty()).unwrap_or(base).to_owned();
                // R_RegisterDLL: old-style dynamic lookup until the
                // object's R_init_<name> says otherwise
                dlls(cx).list.borrow_mut().push(Box::new(DllInfo::new(name, path.to_owned(), h, true, false)));
                Ok(usize::MAX)
            }
        }
    };
    let k = match loaded {
        Ok(k) => k,
        Err(m) => return Ok(Err(m)),
    };
    // the record AddDLL returns: boxed, so its address stays while loaded
    let rec: *const DllInfo = {
        let l = dlls(cx).list.borrow();
        &**l.last().unwrap()
    };
    if k == usize::MAX {
        // a new object: its R_init_<name>, or with `.` as `_` (a package
        // name's `.` is not valid in a symbol), called with the record
        // SAFETY: the record just pushed, loaded.
        let (name, h) = unsafe { ((*rec).name.clone(), (*rec).handle) };
        if h.is_null() {
            if let Some(pkg) = builtin_pkg {
                crate::pkgs::ensure_host_installed(cx);
                // SAFETY: built-in pure-Rust package record just pushed, loaded.
                if let Err(err) = (pkg.init)(cx, unsafe { &*rec }) {
                    let mut l = dlls(cx).list.borrow_mut();
                    if let Some(pos) = l.iter().position(|i| std::ptr::eq(&**i, rec)) {
                        l.remove(pos);
                    }
                    return Err(err);
                }
            }
        } else {
            let init = |n: &str| -> *mut c_void {
                let Ok(s) = CString::new(format!("R_init_{n}")) else { return std::ptr::null_mut() };
                // SAFETY: a live handle and a symbol name.
                unsafe { raw_dlsym(h, s.as_ptr()) }
            };
            let mut f = init(&name);
            if f.is_null() {
                f = init(&name.replace('.', "_"));
            }
            if !f.is_null() {
                // SAFETY: GNU R's contract for R_init_<name>: `void f(DllInfo *)`,
                // a word argument returning nothing. GNU R calls it directly,
                // with no context: a hidden record.
                unsafe { cx.call_native6(f, [rec as usize], 0, robigo_rtcore::Ret6::Void) }?;
            }
        }
    }
    Ok(Ok(rec))
}

fn do_dynload(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prims::check_arity(cx, call, args.len(), "dyn.load", 4, true)?;
    let Some(x) = string1(cx, args.get(cx, 0)) else {
        return Err(cx.error("character argument expected"));
    };
    let local = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 1));
    let now = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    let path = full_dll_path(cx, call, &String::from_utf8_lossy(&x))?;
    let rec = match add_dll(cx, &path, local != 0, now != 0)? {
        Ok(rec) => rec,
        Err(m) => return Err(cx.error(&format!("unable to load shared object '{path}':\n  {m}"))),
    };
    // SAFETY: loaded: R_init_<name> runs C that may load or unload others,
    // not this one (GNU R reads `info` the same way after the call).
    build_made(cx, out, |cx, made| dll_info(cx, unsafe { &*rec }, made))
}

/// `R_callDLLUnload(info)`: the object's `R_unload_<name>`, as `R_dlsym`
/// finds it (registered routines first; `dlsym` only when the object
/// allows dynamic lookup), called with the record.
// R: Rdynload.c:R_callDLLUnload
fn call_dll_unload(cx: &mut Cx, rec: *const DllInfo) -> RResult<()> {
    // SAFETY: a loaded record (the caller's).
    let info = unsafe { &*rec };
    if info.handle.is_null() {
        return match info.on_unload {
            Some(f) => f(cx),
            None => Ok(()),
        };
    }
    let mut symbol = Found::of(SymType::Any);
    let f = dlsym(info, format!("R_unload_{}", info.name).as_bytes(), &mut symbol);
    if !f.is_null() {
        // SAFETY: as R_init_<name>'s call in do_dynload.
        unsafe { cx.call_native6(f, [rec as usize], 0, robigo_rtcore::Ret6::Void) }?;
    }
    Ok(())
}

/// `DeleteDLL(path)`: the object loaded from `path` unloaded (its
/// `R_unload_<name>` called, its ALTREP classes reset, the library closed)
/// and its record freed, after every reference handed out for it is
/// cleared (`DLLInfoEptrs`, `SymbolEptrs`). False if no object was loaded
/// from `path`.
// R: Rdynload.c:DeleteDLL
fn delete_dll(cx: &mut Cx, path: &str) -> RResult<bool> {
    let rec: *const DllInfo = {
        let l = dlls(cx).list.borrow();
        match l.iter().find(|i| i.path == path) {
            Some(i) => &**i,
            None => return Ok(false),
        }
    };
    // Intern the tag symbol before any mutating unload step so once `info`
    // is removed from `list` and `dlclose`d, pointer clearing is infallible.
    let registered = cx.scope(|cx, s| -> RResult<Sexp> {
        let o = s.out(cx);
        let r = o.root();
        cx.build(o, |cx| Ok(cx.install(b"registered native symbol")?.into()))?;
        Ok(r.bind(cx).sexp())
    })?;
    // R: Rdynload.c:DeleteDLL resets ALTREP classes before calling R_unload_<name>.
    crate::altrep::reinit_classes(cx, rec.cast_mut().cast())?;
    call_dll_unload(cx, rec)?;
    // no cached lookup may name the record once it goes (`R_unload_<name>`
    // may have looked routines up by name)
    dlls(cx).found.borrow_mut().clear();
    // the record leaves the table now (`R_unload_<name>` may have changed
    // it: found again by address)
    let mut info = {
        let mut l = dlls(cx).list.borrow_mut();
        match l.iter().position(|i| std::ptr::eq(&**i, rec)) {
            Some(k) => l.remove(k),
            None => return Ok(true),
        }
    };
    let close_res = if !info.handle.is_null() {
        // the library's finalizers run as its initializers did (`add_dll`):
        // inside a native entry so destructors can call `R_ReleaseObject` etc.,
        // with `loader::with_loader` and `ENV` held shared outside the landing.
        let h = info.handle;
        Some(robigo_rtcore::loader::with_loader(cx, |cx| {
            robigo_rtcore::clib::with_env_shared_for(cx, |cx| {
                // SAFETY: the handle `dlopen` gave this record, closed once.
                unsafe {
                    cx.call_c(dlclose_trampoline as unsafe extern "C" fn(*mut c_void) -> libc::c_int, [h as usize], 0)
                }
            })
        }))
    } else {
        None
    };
    // zero the pointers to the record and its handle: its DLLInfoReference,
    // then each reference SymbolEptrs holds for it (infallible; no allocations)
    let e = info.eref.get().map(|g| g.bind(cx).sexp());
    if let Some(e) = e {
        let nil = cx.nil().sexp();
        let head = dlls(cx).symbol_eptrs.bind(cx).sexp();
        cx.scope(|cx, s| {
            // (nothing below allocates: the words stay put)
            // SAFETY: e and the list's keys are external pointers (their
            // addresses untraced words); SymbolEptrs is a pairlist of weak
            // references.
            unsafe {
                e.set_extptr_addr(std::ptr::null_mut());
                let mut last = head;
                let mut next = head.cdr();
                while next != nil {
                    let (p, v) = weak_key_value(next.car());
                    if v == e {
                        let l = s.root(cx, Ref::from_sexp(last, cx));
                        let rest = s.root(cx, Ref::from_sexp(next.cdr(), cx));
                        cx.set_cdr(l, rest);
                        if p.typ() == EXTPTRSXP && !p.car().as_ptr().is_null() {
                            if p.tag() == registered {
                                // freeRegisteredNativeSymbolCopy
                                drop(Box::from_raw(p.car().as_ptr().cast::<Found>()));
                            }
                            p.set_extptr_addr(std::ptr::null_mut());
                        }
                    } else {
                        last = next;
                    }
                    next = next.cdr();
                }
            }
        });
    }
    // the record goes, and its DLLInfoReference's root (DLLInfoEptrs' slot)
    if let Some(g) = info.eref.take() {
        cx.release_global(g);
    }
    drop(info);
    if let Some(res) = close_res {
        res?;
    }
    Ok(true)
}

/// `.Internal(dyn.unload(x))`.
// R: Rdynload.c:do_dynunload
fn do_dynunload(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prims::check_arity(cx, call, args.len(), "dyn.unload", 1, true)?;
    let Some(x) = string1(cx, args.get(cx, 0)) else {
        return Err(cx.error("character argument expected"));
    };
    let path = full_dll_path(cx, call, &String::from_utf8_lossy(&x))?;
    if !delete_dll(cx, &path)? {
        return Err(cx.error(&format!("shared object '{path}' was not loaded")));
    }
    out.set(cx, cx.nil());
    Ok(())
}

// --- the registration API (R_ext/Rdynload.h) ----------------------------

/// `R_CMethodDef` and `R_FortranMethodDef` (`R_ext/Rdynload.h`): GNU R's
/// layout, checked here and against GNU R's header in the C API tests.
#[repr(C)]
pub struct CMethodDef {
    pub name: *const c_char,
    pub fun: *const c_void,
    pub num_args: c_int,
    pub types: *const c_void,
}

/// `R_CallMethodDef` and `R_ExternalMethodDef` (`R_ext/Rdynload.h`).
#[repr(C)]
pub struct CallMethodDef {
    pub name: *const c_char,
    pub fun: *const c_void,
    pub num_args: c_int,
}

// GNU R's layout on x86-64 (LP64): the C API tests assert the same numbers
// with `static_assert` against R_ext/Rdynload.h
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<CMethodDef>() == 32);
    assert!(std::mem::offset_of!(CMethodDef, name) == 0);
    assert!(std::mem::offset_of!(CMethodDef, fun) == 8);
    assert!(std::mem::offset_of!(CMethodDef, num_args) == 16);
    assert!(std::mem::offset_of!(CMethodDef, types) == 24);
    assert!(std::mem::size_of::<CallMethodDef>() == 24);
    assert!(std::mem::offset_of!(CallMethodDef, name) == 0);
    assert!(std::mem::offset_of!(CallMethodDef, fun) == 8);
    assert!(std::mem::offset_of!(CallMethodDef, num_args) == 16);
};

/// The routines of a NULL-terminated table (`R_addCRoutine`, ...: the
/// name copied, the address, `numArgs` with anything below -1 as -1).
///
/// # Safety
/// `defs` is null or points at a table of `T` whose last entry has a null
/// name, each name a C string.
unsafe fn copy_table<T>(
    defs: *const T,
    name: impl Fn(&T) -> *const c_char,
    entry: impl Fn(&T) -> (*const c_void, c_int, *const u32),
) -> Routines {
    let mut out = Vec::new();
    if defs.is_null() {
        return out.into_boxed_slice();
    }
    // SAFETY: the caller's contract.
    unsafe {
        let mut p = defs;
        while !name(&*p).is_null() {
            let (fun, n, types_ptr) = entry(&*p);
            let num_args = n.max(-1);
            let types = if !types_ptr.is_null() && num_args > 0 {
                Some(std::slice::from_raw_parts(types_ptr, num_args as usize).to_vec().into_boxed_slice())
            } else {
                None
            };
            out.push(Routine {
                name: CStr::from_ptr(name(&*p)).to_bytes().to_vec(),
                fun,
                num_args,
                types,
                rust_fn: None,
            });
            p = p.add(1);
        }
    }
    out.into_boxed_slice()
}

crate::entry! {
    /// `R_registerRoutines(info, croutines, callRoutines, fortranRoutines,
    /// externalRoutines)`: the tables copied into the record (a table given
    /// before is kept until the record goes, as GNU R leaks it), dynamic
    /// lookup on when the object has a handle, symbols not forced.
    // R: Rdynload.c:R_registerRoutines, R_addCRoutine, R_addCallRoutine,
    // R_addFortranRoutine, R_addExternalRoutine
    [5] fn R_registerRoutines(
        info: *mut c_void,
        croutines: *const c_void,
        call_routines: *const c_void,
        fortran_routines: *const c_void,
        external_routines: *const c_void
    ) -> c_int => |cx, _s| {
        if info.is_null() {
            return Err(cx.error("R_RegisterRoutines called with invalid DllInfo object."));
        }
        // SAFETY: C's contract: the DllInfo * robigo handed out (R_init_<name>'s
        // argument), a loaded record; the tables as R_ext/Rdynload.h has them.
        unsafe {
            let info = &*info.cast_const().cast::<DllInfo>();
            info.dynamic_lookup.set(!info.handle.is_null());
            info.force_symbols.set(false);
            let c = |d: &CMethodDef| (d.fun, d.num_args, d.types.cast::<u32>());
            let k = |d: &CallMethodDef| (d.fun, d.num_args, std::ptr::null::<u32>());
            let mut tables = info.tables.borrow_mut();
            let mut old = std::mem::take(&mut *tables);
            if !croutines.is_null() {
                tables.c = copy_table(croutines.cast::<CMethodDef>(), |d| d.name, c);
            } else {
                tables.c = std::mem::take(&mut old.c);
            }
            if !fortran_routines.is_null() {
                tables.fortran = copy_table(fortran_routines.cast::<CMethodDef>(), |d| d.name, c);
            } else {
                tables.fortran = std::mem::take(&mut old.fortran);
            }
            if !call_routines.is_null() {
                tables.call = copy_table(call_routines.cast::<CallMethodDef>(), |d| d.name, k);
            } else {
                tables.call = std::mem::take(&mut old.call);
            }
            if !external_routines.is_null() {
                tables.external = copy_table(external_routines.cast::<CallMethodDef>(), |d| d.name, k);
            } else {
                tables.external = std::mem::take(&mut old.external);
            }
            drop(tables);
            if !old.c.is_empty() || !old.call.is_empty() || !old.fortran.is_empty() || !old.external.is_empty() {
                info.retired.borrow_mut().push(old);
            }
        }
        dlls(cx).found.borrow_mut().clear();
        Ok(1)
    }
}

/// The record of the object loaded from `path` (`R_getDllInfo`'s search).
fn dll_by_path(cx: &Cx, path: &[u8]) -> *mut c_void {
    let l = dlls(cx).list.borrow();
    l.iter()
        .find(|i| i.path.as_bytes() == path)
        .map_or(std::ptr::null_mut(), |i| (&**i as *const DllInfo).cast_mut().cast())
}

crate::entry! {
    /// `R_getDllInfo(path)`: the loaded object's record whose path is
    /// `path`, else NULL.
    // R: Rdynload.c:R_getDllInfo
    [1] fn R_getDllInfo(path: *const c_char) -> *mut c_void => |cx, _s| {
        if path.is_null() {
            return Ok(std::ptr::null_mut());
        }
        // SAFETY: C's contract: a NUL-terminated path.
        let path = unsafe { CStr::from_ptr(path) }.to_bytes();
        Ok(dll_by_path(cx, path))
    }

    /// `R_getEmbeddingDllInfo()`: the record an embedding application
    /// registers its own routines in (rpy2's `R_registerRoutines` of its
    /// callbacks), "(embedding)", made the first time without an object
    /// behind it (`addDLL` with no handle) and with dynamic lookup off.
    // R: Rdynload.c:R_getEmbeddingDllInfo, addDLL
    [0] fn R_getEmbeddingDllInfo() -> *mut c_void => |cx, _s| {
        let found = dll_by_path(cx, b"(embedding)");
        if !found.is_null() {
            return Ok(found);
        }
        if dlls(cx).list.borrow().len() == MAX_NUM_DLLS {
            return Err(cx.error("`maximal number of DLLs reached..."));
        }
        let d = dlls(cx);
        d.found.borrow_mut().clear();
        let mut list = d.list.borrow_mut();
        // addDLL: useDynamicLookup from the (null) handle, symbols not
        // forced; then R_useDynamicSymbols(dll, FALSE)
        list.push(Box::new(DllInfo::new("(embedding)".into(), "(embedding)".into(), std::ptr::null_mut(), false, false)));
        Ok((&**list.last().unwrap() as *const DllInfo).cast_mut().cast())
    }
}

/// `R_useDynamicSymbols(info, value)`: the old setting.
// R: Rdynload.c:R_useDynamicSymbols
#[unsafe(no_mangle)]
pub extern "C" fn R_useDynamicSymbols(info: *mut c_void, value: c_int) -> c_int {
    // SAFETY: C's contract: the DllInfo * robigo handed out, a loaded record.
    let info = unsafe { &*info.cast_const().cast::<DllInfo>() };
    let old = info.dynamic_lookup.replace(value != 0);
    forget_lookups();
    old as c_int
}

/// `R_forceSymbols(info, value)`: the old setting.
// R: Rdynload.c:R_forceSymbols
#[unsafe(no_mangle)]
pub extern "C" fn R_forceSymbols(info: *mut c_void, value: c_int) -> c_int {
    // SAFETY: C's contract: the DllInfo * robigo handed out, a loaded record.
    let info = unsafe { &*info.cast_const().cast::<DllInfo>() };
    let old = info.force_symbols.replace(value != 0);
    forget_lookups();
    old as c_int
}

/// The cached `.Call` lookups dropped: a record's lookup settings changed,
/// which may change what any lookup finds (GNU R caches none on Linux).
fn forget_lookups() {
    // SAFETY: called from C code a native entry of the thread's isolate
    // runs (the setters' contract, as GNU R's: `R_init_<name>`'s).
    unsafe { robigo_rtcore::enter_leaf(|cx| dlls(cx).found.borrow_mut().clear()) }
}
