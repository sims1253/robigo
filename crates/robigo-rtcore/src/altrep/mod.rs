//! Package ALTREP classes (docs/g3.md §8: "methods where GNU R calls them,
//! behind `&mut Cx`, in GNU R's call order"; §2.4): the method tables of
//! GNU R's `altrep.c`, which the C API's `R_make_alt*_class` makes
//! (robigo-rtapi), and the dispatch of their methods to package C.
//!
//! A class is GNU R's class object: a RAWSXP whose data is the method
//! table, in the field order of GNU R's `altrep_methods_t` and its type's
//! extension ([`AltrepMethods`], [`AltvecMethods`], ...), its ATTRIB
//! `list3(class symbol, package symbol, base type)`. An entry is the
//! package's C function, or null for GNU R's default method, which robigo
//! runs itself. An object of the class is a node of the class's base type
//! with the ALTREP flag: data1 (CAR), data2 (CDR), the class (TAG), as
//! robigo-heap lays it out.
//!
//! A method is C: it may allocate, re-enter R and leave by an R error. It
//! runs as a native entry from a hidden record ([`Cx::call_native6`]),
//! with the object an argument C has seen.

#![allow(unsafe_code)]

pub mod own;

use crate::{AltrepStorage, Cx, Global, Out, RResult, Ref, Root, Scope};
use robigo_heap::types::*;
use robigo_heap::unwind::Ret6;
use robigo_heap::{Rcomplex, Sexp};
use std::ffi::c_void;

/// GNU R's `UNKNOWN_SORTEDNESS` (`R_ext/Altrep.h` / `Defn.h`: `INT_MIN`).
pub const UNKNOWN_SORTEDNESS: i32 = i32::MIN;
/// GNU R's `SORTED_DECR` (`-1`), `SORTED_DECR_NA_1ST` (`-2`),
/// `SORTED_INCR` (`1`), `SORTED_INCR_NA_1ST` (`2`), `KNOWN_UNSORTED` (`0`).
pub const KNOWN_UNSORTED: i32 = 0;
pub const SORTED_INCR: i32 = 1;
pub const SORTED_INCR_NA_1ST: i32 = 2;
pub const SORTED_DECR: i32 = -1;
pub const SORTED_DECR_NA_1ST: i32 = -2;

/// GNU R's `Registry`: a preserved pairlist whose CDR lists the classes'
/// entries, `list4(class, psym, stype, iptr)` tagged by the class symbol.
#[derive(robigo_heap::Persist)]
struct AltrepRegistry(Global);
crate::impl_persist_ext!(AltrepRegistry, "rtcore::AltrepRegistry");

/// Restore `robigo-rtcore`'s persisted ALTREP extensions (`AltrepRegistry`,
/// `OwnClasses`) onto `cx` after loading a start image.
pub fn restore_after_load(
    cx: &mut Cx,
    restored: &mut crate::persist::RestoredExts,
) -> Result<(), robigo_heap::PersistError> {
    if let Some(reg) = restored.take_tagged::<AltrepRegistry>()? {
        cx.set_ext(reg);
    }
    own::restore_after_load(cx, restored)?;
    Ok(())
}

/// A method table entry: a C function, or null for GNU R's default.
pub type Method = *const c_void;

/// GNU R's `altrep_methods_t` (`ALTREP_METHODS`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltrepMethods {
    pub unserialize_ex: Method,
    pub unserialize: Method,
    pub serialized_state: Method,
    pub duplicate_ex: Method,
    pub duplicate: Method,
    pub coerce: Method,
    pub inspect: Method,
    pub length: Method,
}

/// GNU R's `altvec_methods_t` (`ALTVEC_METHODS`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltvecMethods {
    pub altrep: AltrepMethods,
    pub dataptr: Method,
    pub dataptr_or_null: Method,
    pub extract_subset: Method,
}

/// GNU R's `altinteger_methods_t` and `altreal_methods_t` (the same
/// fields).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltnumMethods {
    pub altvec: AltvecMethods,
    pub elt: Method,
    pub get_region: Method,
    pub is_sorted: Method,
    pub no_na: Method,
    pub sum: Method,
    pub min: Method,
    pub max: Method,
}

/// GNU R's `altlogical_methods_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltlogicalMethods {
    pub altvec: AltvecMethods,
    pub elt: Method,
    pub get_region: Method,
    pub is_sorted: Method,
    pub no_na: Method,
    pub sum: Method,
}

/// GNU R's `altraw_methods_t` and `altcomplex_methods_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltrawMethods {
    pub altvec: AltvecMethods,
    pub elt: Method,
    pub get_region: Method,
}

/// GNU R's `altstring_methods_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltstringMethods {
    pub altvec: AltvecMethods,
    pub elt: Method,
    pub set_elt: Method,
    pub is_sorted: Method,
    pub no_na: Method,
}

/// GNU R's `altlist_methods_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AltlistMethods {
    pub altvec: AltvecMethods,
    pub elt: Method,
    pub set_elt: Method,
}

/// The size of the method table of a class of base type `t`
/// (`make_altrep_class`'s types), or None: GNU R's "unsupported ALTREP
/// class".
pub fn methods_size(t: u8) -> Option<usize> {
    Some(match t {
        INTSXP | REALSXP => size_of::<AltnumMethods>(),
        LGLSXP => size_of::<AltlogicalMethods>(),
        RAWSXP | CPLXSXP => size_of::<AltrawMethods>(),
        STRSXP => size_of::<AltstringMethods>(),
        VECSXP => size_of::<AltlistMethods>(),
        _ => return None,
    })
}

impl Ref<'_> {
    /// The class's `altrep_methods_t` part, read: the entries every class
    /// has.
    fn altrep_methods(self) -> AltrepMethods {
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP, "robigo: an ALTREP class that is not a method table");
        // SAFETY: a class object is a RAWSXP of at least an
        // `altrep_methods_t` (`methods_size`), its data 16-aligned; read
        // by value, so no borrow outlives a method that rewrites it.
        unsafe { (c.sexp().std_data() as *const AltrepMethods).read() }
    }

    fn altvec_methods(self) -> AltvecMethods {
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: vector ALTREP class method tables start with AltvecMethods.
        unsafe { (c.sexp().std_data() as *const AltvecMethods).read() }
    }

    fn altvec_elt_method(self) -> Method {
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        const _: () = {
            assert!(std::mem::offset_of!(AltnumMethods, elt) == std::mem::offset_of!(AltlogicalMethods, elt));
            assert!(std::mem::offset_of!(AltnumMethods, elt) == std::mem::offset_of!(AltrawMethods, elt));
            assert!(std::mem::offset_of!(AltnumMethods, elt) == std::mem::offset_of!(AltstringMethods, elt));
        };
        // SAFETY: AltnumMethods, AltlogicalMethods, AltrawMethods, AltstringMethods,
        // and AltlistMethods all place `elt: Method` immediately after `AltvecMethods`.
        unsafe { (c.sexp().std_data().add(std::mem::offset_of!(AltnumMethods, elt)) as *const Method).read() }
    }

    fn altvec_get_region_method(self) -> Method {
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        const _: () = {
            assert!(
                std::mem::offset_of!(AltnumMethods, get_region) == std::mem::offset_of!(AltlogicalMethods, get_region)
            );
            assert!(std::mem::offset_of!(AltnumMethods, get_region) == std::mem::offset_of!(AltrawMethods, get_region));
        };
        // SAFETY: AltnumMethods, AltlogicalMethods, and AltrawMethods all place
        // `get_region: Method` at the same offset.
        unsafe { (c.sexp().std_data().add(std::mem::offset_of!(AltnumMethods, get_region)) as *const Method).read() }
    }

    fn altstring_methods(self) -> AltstringMethods {
        assert!(self.sexptype() == STRSXP, "robigo: ALTSTRING method access on a non-STRSXP ALTREP");
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: STRSXP ALTREP class method tables are AltstringMethods.
        unsafe { (c.sexp().std_data() as *const AltstringMethods).read() }
    }

    fn altlist_methods(self) -> AltlistMethods {
        assert!(self.sexptype() == VECSXP, "robigo: ALTLIST method access on a non-VECSXP ALTREP");
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: VECSXP ALTREP class method tables are AltlistMethods.
        unsafe { (c.sexp().std_data() as *const AltlistMethods).read() }
    }
    fn altnum_methods(self) -> AltnumMethods {
        assert!(
            matches!(self.sexptype(), INTSXP | REALSXP),
            "robigo: numeric ALTREP method access on a non-INTSXP/REALSXP ALTREP"
        );
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: INTSXP/REALSXP ALTREP class method tables are AltnumMethods.
        unsafe { (c.sexp().std_data() as *const AltnumMethods).read() }
    }

    fn altlogical_methods(self) -> AltlogicalMethods {
        assert!(self.sexptype() == LGLSXP, "robigo: ALTLOGICAL method access on a non-LGLSXP ALTREP");
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: LGLSXP ALTREP class method tables are AltlogicalMethods.
        unsafe { (c.sexp().std_data() as *const AltlogicalMethods).read() }
    }
}

/// RAII guard for `Core::gc_inhibit`: decrements on return, `?`, or unwind.
/// Holds `*const Isolate` (not `*mut Core`) so no `&mut Core` reference stays
/// alive across `call_native6`.
struct GcInhibit(*const crate::isolate::Isolate);

impl GcInhibit {
    /// # Safety
    /// Caller holds `&mut Cx` (exclusive isolate capability); the guard must
    /// not outlive `iso`.
    unsafe fn enter(iso: &crate::isolate::Isolate) -> Self {
        // SAFETY: exclusive `&mut Cx` capability; no other `&mut Core` is live.
        unsafe { iso.core().gc_inhibit += 1 };
        Self(iso as *const crate::isolate::Isolate)
    }
}

impl Drop for GcInhibit {
    fn drop(&mut self) {
        // SAFETY: `self.0` is live for the guard's lifetime and no other
        // `&mut Core` reference is live when the guard drops.
        unsafe { (*self.0).core().gc_inhibit -= 1 };
    }
}

/// `ALTREP_ERROR_IN_CLASS(msg, x)`'s message: `msg` with the class's and
/// package's names (`ALTREP_SERIALIZED_CLASS`'s symbols).
// R: altrep.c:ALTREP_ERROR_IN_CLASS
fn error_in_class(msg: &str, x: Ref<'_>) -> String {
    let c = x.altrep_class().attrib().and_then(|i| i.as_cons());
    let name = |r: Option<Ref<'_>>| {
        r.and_then(|s| s.as_sym()).map_or_else(String::new, |s| String::from_utf8_lossy(s.name_bytes()).into_owned())
    };
    let (cls, pkg) = (name(c.map(|c| c.car())), name(c.and_then(|c| c.cdr().as_cons()).map(|c| c.car())));
    format!("{msg} [class: {cls}, pkg: {pkg}]")
}

impl Cx {
    /// The ALTREP class registry's head cell, made on first use (`Registry` in
    /// `altrep.c`).
    // R: altrep.c:RegisterClass
    #[cold]
    #[inline(never)]
    pub fn altrep_registry<'s>(&mut self, s: Scope<'s>) -> RResult<Root<'s>> {
        if let Some(r) = self.ext::<AltrepRegistry>() {
            let head = r.0.bind(self);
            return Ok(s.root(self, head));
        }
        let head = s.capture(self, |cx, o| {
            cx.build(o, |cx| {
                let nil = cx.nil().sexp();
                // SAFETY: R_NilValue is live and immortal.
                unsafe { Ok(Ref::from_sexp(cx.alloc_node_raw(LISTSXP, nil, nil, nil)?, cx)) }
            })
        })?;
        let g = self.global(head.bind(self));
        self.set_ext(AltrepRegistry(g));
        Ok(head)
    }

    /// `LookupClass(csym, psym)`: look up a registered package ALTREP class
    /// object by class symbol and package symbol.
    // R: altrep.c:LookupClass, LookupClassEntry
    #[cold]
    #[inline(never)]
    pub fn lookup_altrep_class(&self, csym: Ref<'_>, psym: Ref<'_>) -> Option<Ref<'_>> {
        let head = self.ext::<AltrepRegistry>()?.0.bind(self);
        let mut chain = head.as_cons()?.cdr();
        while let Some(cell) = chain.as_cons() {
            if let Some(entry) = cell.car().as_cons()
                && entry.tag() == csym
                && entry.cdr().as_cons().is_some_and(|e| e.car() == psym)
            {
                return Some(entry.car());
            }
            chain = cell.cdr();
        }
        None
    }

    /// `R_reinit_altrep_classes(dll)`: reset every class registered with `dll`
    /// back to default (null) methods so `dyn.unload` cannot leave dangling
    /// function pointers.
    // R: altrep.c:R_reinit_altrep_classes, reinit_altrep_class
    #[cold]
    #[inline(never)]
    pub fn reinit_altrep_classes(&mut self, dll: *mut c_void) -> RResult<()> {
        let Some(r) = self.ext::<AltrepRegistry>() else { return Ok(()) };
        let head = r.0.bind(self).sexp();
        let nil = self.nil().sexp();
        // SAFETY: the registry is a pairlist of `list4(class, psym, stype,
        // iptr)` entries, iptr an external pointer (its address an untraced
        // word) and class a RAWSXP method table of plain data; nothing here
        // allocates.
        unsafe {
            let mut chain = head.cdr();
            while chain != nil {
                let entry = chain.car();
                let iptr = entry.cdr().cdr().cdr().car();
                if iptr.car().as_ptr().cast::<c_void>() == dll {
                    let class = entry.car();
                    std::ptr::write_bytes(class.std_data(), 0, class.std_len() as usize);
                }
                chain = chain.cdr();
            }
        }
        Ok(())
    }

    /// GNU R's `ALTREP_LENGTH(x)` of a package ALTREP object: its class's
    /// Length method, C that may allocate, re-enter R or leave by an
    /// error; GNU R's default (no method set) is an error.
    // R: altrep.c:ALTREP_LENGTH, altrep_Length_default
    #[cold]
    #[inline(never)]
    pub fn altrep_length(&mut self, x: Root<'_>) -> RResult<usize> {
        match x.bind(self).altrep_storage() {
            AltrepStorage::DeferredString => return self.deferred_string_len(x),
            AltrepStorage::CompactSeq => return Ok(x.bind(self).compact_info().0),
            AltrepStorage::Contiguous => {
                return match x.bind(self).len() {
                    Some(n) => Ok(n),
                    None => Err(self.error("ALTREP_LENGTH applied to a non-vector object")),
                };
            }
            AltrepStorage::PackageAltrep => {}
        }
        let f = x.bind(self).altrep_methods().length;
        if f.is_null() {
            let msg = error_in_class("no ALTREP Length method defined", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is the class's Length method, `R_xlen_t (*)(SEXP)`,
        // which the package set; the object is rooted by `x` for the call.
        let n = match unsafe { self.call_native6(f, [w], 1, Ret6::Word) }? {
            crate::Native6::Word(n) => n as isize,
            _ => unreachable!(),
        };
        if n < 0 {
            return Err(self.error_call(None, "robigo: 'a negative ALTREP length' is not implemented yet"));
        }
        Ok(n as usize)
    }

    /// GNU R's `ALTREP_COERCE(x, type)` for a package ALTREP object.
    /// Returns `Ok(true)` and writes the result to `out` if the class's
    /// `Coerce` method returned a non-NULL `SEXP`, or `Ok(false)` if NULL.
    // R: altrep.c:ALTREP_COERCE, altrep_Coerce_default
    #[cold]
    #[inline(never)]
    pub fn altrep_coerce(&mut self, x: Root<'_>, ty: u8, out: Out<'_>) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = x.bind(self).altrep_methods().coerce;
        if f.is_null() {
            return Ok(false);
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, int)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, ty as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Coerce` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// GNU R's `ALTREP_DUPLICATE(x, deep)` for a package ALTREP object.
    // R: altrep.c:ALTREP_DUPLICATE, altrep_Duplicate_default
    #[cold]
    #[inline(never)]
    pub fn altrep_duplicate(&mut self, x: Root<'_>, deep: bool, out: Out<'_>) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            self.own_duplicate(x, deep, out)?;
            return Ok(true);
        }
        let f = x.bind(self).altrep_methods().duplicate;
        if f.is_null() {
            return Ok(false);
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, Rboolean)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, deep as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Duplicate` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// GNU R's `ALTREP_DUPLICATE_EX(x, deep)` for a package ALTREP object.
    // R: altrep.c:ALTREP_DUPLICATE_EX, altrep_DuplicateEX_default
    #[cold]
    #[inline(never)]
    pub fn altrep_duplicate_ex(&mut self, x: Root<'_>, deep: bool, out: Out<'_>) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            self.own_duplicate(x, deep, out)?;
            return Ok(true);
        }
        let f = x.bind(self).altrep_methods().duplicate_ex;
        if !f.is_null() {
            let w = x.bind(self).sexp().as_ptr() as usize;
            // SAFETY: `f` is `SEXP (*)(SEXP, Rboolean)`; `x` is rooted.
            let p = match unsafe { self.call_native6(f, [w, deep as usize], 1, Ret6::Word) }? {
                crate::Native6::Word(p) => p,
                _ => unreachable!(),
            };
            if p == 0 {
                return Ok(false);
            }
            // SAFETY: `DuplicateEX` returned a live SEXP of this isolate.
            let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
            out.set(self, r);
            return Ok(true);
        }
        // altrep_DuplicateEX_default
        let ans = out.root();
        if !self.altrep_duplicate(x, deep, out)? {
            return Ok(false);
        }
        if ans.bind(self) != x.bind(self) {
            let (has_attr, is_obj, is_s4) = {
                let xv = x.bind(self);
                (xv.attrib().is_some_and(|a| a.sexptype() != NILSXP), xv.is_object(), xv.is_s4())
            };
            if has_attr {
                self.scope(|cx, s| {
                    let attr = s.root(cx, x.bind(cx).attrib().unwrap());
                    let dup_attr =
                        s.capture(
                            cx,
                            |cx, o| {
                                if deep { cx.duplicate(attr, o) } else { cx.shallow_duplicate(attr, o) }
                            },
                        )?;
                    cx.set_attrib_list(ans, dup_attr);
                    cx.set_object_bit(ans, is_obj);
                    cx.set_s4_bit(ans, is_s4);
                    Ok(())
                })?;
            } else if ans.bind(self).attrib().is_some_and(|a| a.sexptype() != NILSXP) {
                self.scope(|cx, s| {
                    let nil = s.root(cx, cx.nil());
                    cx.set_attrib_list(ans, nil);
                    cx.set_object_bit(ans, false);
                    cx.set_s4_bit(ans, false);
                    Ok(())
                })?;
            }
        }
        Ok(true)
    }

    /// GNU R's `ALTREP_INSPECT(x, pre, deep, pvec, inspect_subtree)`.
    ///
    /// # Safety
    /// `inspect_subtree` must be a valid C callback matching GNU R's
    /// `void (*)(SEXP, int, int, int)` signature that only touches the active
    /// isolate via `enter_leaf_mut` / C API exports.
    // R: altrep.c:ALTREP_INSPECT, altrep_Inspect_default
    #[cold]
    #[inline(never)]
    pub unsafe fn altrep_inspect(
        &mut self,
        x: Root<'_>,
        pre: i32,
        deep: i32,
        pvec: i32,
        inspect_subtree: unsafe extern "C" fn(robigo_heap::CSexp, i32, i32, i32),
    ) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = x.bind(self).altrep_methods().inspect;
        if f.is_null() {
            return Ok(false);
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `Rboolean (*)(SEXP, int, int, int, void (*)(SEXP, int, int, int))`.
        let r = match unsafe {
            self.call_native6(
                f,
                [w, pre as isize as usize, deep as isize as usize, pvec as isize as usize, inspect_subtree as usize],
                1,
                Ret6::Word,
            )
        }? {
            crate::Native6::Word(v) => (v as i32) != 0,
            _ => unreachable!(),
        };
        Ok(r)
    }

    /// GNU R's `ALTREP_SERIALIZED_STATE(x)`.
    // R: altrep.c:ALTREP_SERIALIZED_STATE, altrep_Serialized_state_default
    #[cold]
    #[inline(never)]
    pub fn altrep_serialized_state(&mut self, x: Root<'_>, out: Out<'_>) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = x.bind(self).altrep_methods().serialized_state;
        if f.is_null() {
            return Ok(false);
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Serialized_state` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// GNU R's `m->UnserializeEX(class, state, attr, objf, levs)` /
    /// `altrep_UnserializeEX_default` / `altrep_Unserialize_default`.
    // R: altrep.c:ALTREP_UNSERIALIZE_EX, altrep_UnserializeEX_default, altrep_Unserialize_default
    #[cold]
    #[inline(never)]
    pub fn altrep_unserialize_ex(
        &mut self,
        class: Root<'_>,
        state: Root<'_>,
        attr: Root<'_>,
        objf: bool,
        levs: u16,
        out: Out<'_>,
    ) -> RResult<()> {
        let m = {
            let c = class.bind(self);
            assert!(c.sexptype() == RAWSXP);
            // SAFETY: `class` is a RAWSXP method table.
            unsafe { (c.sexp().std_data() as *const AltrepMethods).read() }
        };
        let wc = class.bind(self).sexp().as_ptr() as usize;
        let ws = state.bind(self).sexp().as_ptr() as usize;
        if !m.unserialize_ex.is_null() {
            let wa = attr.bind(self).sexp().as_ptr() as usize;
            // SAFETY: `UnserializeEX` is `SEXP (*)(SEXP, SEXP, SEXP, int, int)`.
            let p = match unsafe {
                self.call_native6(m.unserialize_ex, [wc, ws, wa, objf as usize, levs as usize], 0b000111, Ret6::Word)
            }? {
                crate::Native6::Word(p) => p,
                _ => unreachable!(),
            };
            if p == 0 {
                return Err(self.error("the ALTREP class's UnserializeEX method returned NULL"));
            }
            // SAFETY: `UnserializeEX` returned a non-null live SEXP of this isolate.
            let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
            out.set(self, r);
            return Ok(());
        }
        if m.unserialize.is_null() {
            return Err(self.error("cannot unserialize this ALTREP object yet"));
        }
        // SAFETY: `Unserialize` is `SEXP (*)(SEXP, SEXP)`.
        let p = match unsafe { self.call_native6(m.unserialize, [wc, ws], 0b11, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Err(self.error("the ALTREP class's Unserialize method returned NULL"));
        }
        let val = out.root();
        // SAFETY: `Unserialize` returned a non-null live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        // altrep_UnserializeEX_default: SET_ATTRIB(val, attr); SET_OBJECT(val, objf); SETLEVELS(val, levs);
        self.set_attrib_list(val, attr);
        self.set_object_bit(val, objf);
        // SAFETY: `val` is a live rooted object of this isolate; `set_levels`
        // updates the heap charge when `levs` changes the GROWABLE bit.
        unsafe { self.set_levels(val.bind(self).sexp(), levs) };
        Ok(())
    }

    /// GNU R's `ALTVEC_DATAPTR_EX(x, writeable)` for a package ALTREP object.
    /// Runs with GC inhibited, matching GNU R's `R_gc_inhibit` around `Dataptr`.
    // R: altrep.c:ALTVEC_DATAPTR_EX
    #[cold]
    #[inline(never)]
    pub fn altvec_dataptr(&mut self, x: Root<'_>, writeable: bool) -> RResult<*mut c_void> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            self.materialize(x)?;
            // SAFETY: materialized `DeferredString` holds a live standard STRSXP in `cdr()`.
            return Ok(unsafe { x.bind(self).sexp().cdr().std_data().cast() });
        }
        let t = x.bind(self).sexptype();
        if writeable && t == VECSXP {
            let msg = error_in_class("cannot take a writable DATAPTR of an ALTLIST", x.bind(self));
            return Err(self.error(&msg));
        }
        let f = x.bind(self).altvec_methods().dataptr;
        if f.is_null() {
            let base = if t == VECSXP {
                "No Dataptr method found for ALTLIST class"
            } else {
                "cannot access data pointer for this ALTVEC object"
            };
            let msg = error_in_class(base, x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; guard restores
        // `gc_inhibit` on return, `?`, or unwind.
        let _gc = unsafe { GcInhibit::enter(self.iso()) };
        // SAFETY: `f` is `void *(*)(SEXP, Rboolean)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, writeable as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p as *mut c_void,
            _ => unreachable!(),
        };
        Ok(p)
    }

    /// GNU R's `ALTVEC_DATAPTR_OR_NULL(x)` for a package ALTREP object.
    // R: altrep.c:ALTVEC_DATAPTR_OR_NULL
    #[cold]
    #[inline(never)]
    pub fn altvec_dataptr_or_null(&mut self, x: Root<'_>) -> RResult<*const c_void> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            // SAFETY: `x` is a live `DeferredString`; `cdr()` is its expansion or nil.
            return Ok(unsafe {
                match crate::altrep::own::expanded(x.bind(self).sexp()) {
                    Some(exp) => exp.std_data().cast(),
                    None => std::ptr::null(),
                }
            });
        }
        let f = x.bind(self).altvec_methods().dataptr_or_null;
        if f.is_null() {
            return Ok(std::ptr::null());
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `const void *(*)(SEXP)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p as *const c_void,
            _ => unreachable!(),
        };
        Ok(p)
    }

    /// GNU R's `ALTVEC_EXTRACT_SUBSET(x, indx, call)` for a package ALTREP
    /// object. Returns `Ok(true)` if the method returned a non-NULL `SEXP`.
    // R: altrep.c:ALTVEC_EXTRACT_SUBSET, altvec_Extract_subset_default
    #[cold]
    #[inline(never)]
    pub fn altvec_extract_subset(
        &mut self,
        x: Root<'_>,
        indx: Root<'_>,
        call: Root<'_>,
        out: Out<'_>,
    ) -> RResult<bool> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = x.bind(self).altvec_methods().extract_subset;
        if f.is_null() {
            return Ok(false);
        }
        let wx = x.bind(self).sexp().as_ptr() as usize;
        let wi = indx.bind(self).sexp().as_ptr() as usize;
        let wc = call.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, SEXP, SEXP)`; all three args are rooted.
        let p = match unsafe { self.call_native6(f, [wx, wi, wc], 0b111, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Extract_subset` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// Validate `x` is a package ALTREP of one of `expected` types and (when
    /// `check_bounds` is true) that `i < altrep_length(x)`.
    fn check_package_altrep_elt(
        &mut self,
        x: Root<'_>,
        expected: &[u8],
        i: usize,
        check_bounds: bool,
        name: &str,
    ) -> RResult<()> {
        let xv = x.bind(self);
        if !xv.needs_rooted_altrep() || !expected.contains(&xv.sexptype()) {
            return Err(self.error(&format!("{name}: expected an allocating ALTREP vector of matching type")));
        }
        if check_bounds {
            let len = self.altrep_length(x)?;
            if i >= len {
                return Err(self.error(&format!("{name}: index {i} out of bounds (length {len})")));
            }
        }
        Ok(())
    }

    /// GNU R's `ALTINTEGER_ELT(x, i)` / `ALTLOGICAL_ELT(x, i)` for a package
    /// ALTREP object (INTSXP or LGLSXP).
    // R: altrep.c:ALTINTEGER_ELT, ALTLOGICAL_ELT
    #[cold]
    #[inline(never)]
    pub fn altinteger_elt(&mut self, x: Root<'_>, i: usize) -> RResult<i32> {
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            self.check_package_altrep_elt(x, &[INTSXP, LGLSXP], i, true, "altinteger_elt")?;
            // GNU R's default Elt is `INTEGER(x)[i]` and the like: the
            // writable DATAPTR
            let p = self.altvec_dataptr(x, true)? as *const i32;
            // SAFETY: `p` is the materialized INTSXP/LGLSXP data pointer and `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `int (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => v as i32,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTLOGICAL_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTLOGICAL_ELT
    #[cold]
    #[inline(never)]
    pub fn altlogical_elt(&mut self, x: Root<'_>, i: usize) -> RResult<i32> {
        self.altinteger_elt(x, i)
    }

    /// GNU R's `ALTREAL_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTREAL_ELT
    #[cold]
    #[inline(never)]
    pub fn altreal_elt(&mut self, x: Root<'_>, i: usize) -> RResult<f64> {
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            self.check_package_altrep_elt(x, &[REALSXP], i, true, "altreal_elt")?;
            // GNU R's default Elt is `INTEGER(x)[i]` and the like: the
            // writable DATAPTR
            let p = self.altvec_dataptr(x, true)? as *const f64;
            // SAFETY: `p` is the materialized REALSXP data pointer and `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `double (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Double) }? {
            crate::Native6::Double(v) => v,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTRAW_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTRAW_ELT
    #[cold]
    #[inline(never)]
    pub fn altraw_elt(&mut self, x: Root<'_>, i: usize) -> RResult<u8> {
        self.check_package_altrep_elt(x, &[RAWSXP], i, true, "altraw_elt")?;
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            // GNU R's default Elt is `INTEGER(x)[i]` and the like: the
            // writable DATAPTR
            let p = self.altvec_dataptr(x, true)? as *const u8;
            // SAFETY: `p` is the materialized RAWSXP data pointer and `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `Rbyte (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => v as u8,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTCOMPLEX_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTCOMPLEX_ELT
    #[cold]
    #[inline(never)]
    pub fn altcomplex_elt(&mut self, x: Root<'_>, i: usize) -> RResult<Rcomplex> {
        self.check_package_altrep_elt(x, &[CPLXSXP], i, true, "altcomplex_elt")?;
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            // GNU R's default Elt is `INTEGER(x)[i]` and the like: the
            // writable DATAPTR
            let p = self.altvec_dataptr(x, true)? as *const Rcomplex;
            // SAFETY: `p` is the materialized CPLXSXP data pointer and `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `Rcomplex (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Complex) }? {
            crate::Native6::Complex([r, im]) => Rcomplex { r, i: im },
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTSTRING_ELT(x, i)` for a package ALTREP object.
    /// Runs with GC inhibited, matching GNU R's `R_GCEnabled = FALSE`.
    // R: altrep.c:ALTSTRING_ELT
    #[cold]
    #[inline(never)]
    pub fn altstring_elt(&mut self, x: Root<'_>, i: usize) -> RResult<Sexp> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return self.deferred_string_elt(x, i);
        }
        let f = x.bind(self).altstring_methods().elt;
        if f.is_null() {
            let msg = error_in_class("No Elt method found for ALTSTRING class", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; guard restores
        // `gc_inhibit` on return, `?`, or unwind.
        let _gc = unsafe { GcInhibit::enter(self.iso()) };
        // SAFETY: `f` is `SEXP (*)(SEXP, R_xlen_t)`; `x` is rooted; result is a live CHARSXP.
        let p = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        drop(_gc);
        if p == 0 {
            let msg = error_in_class("Elt method returned NULL", x.bind(self));
            return Err(self.error(&msg));
        }
        // SAFETY: `Elt` returned a non-null live SEXP pointer of this isolate.
        let s = unsafe { Sexp::from_ptr(p as *mut u8) };
        // R: altrep.c:ALTSTRING_ELT — the Elt method must return a CHARSXP.
        // SAFETY: `s` is a live object of this isolate.
        if unsafe { s.typ() } != CHARSXP {
            let msg = error_in_class("Elt method must return a CHARSXP", x.bind(self));
            return Err(self.error(&msg));
        }
        Ok(s)
    }

    /// Safe wrapper over [`Self::altstring_elt`] writing the CHARSXP into `out`.
    #[cold]
    #[inline(never)]
    pub fn altstring_elt_root(&mut self, x: Root<'_>, i: usize, out: Out<'_>) -> RResult<()> {
        let s = self.altstring_elt(x, i)?;
        // SAFETY: `s` is a live CHARSXP of this isolate.
        let r = unsafe { Ref::from_sexp(s, self) };
        out.set(self, r);
        Ok(())
    }

    /// GNU R's `ALTSTRING_SET_ELT(x, i, v)` for a package ALTREP object.
    /// Runs with GC inhibited, matching GNU R's `R_GCEnabled = FALSE`.
    // R: altrep.c:ALTSTRING_SET_ELT
    #[cold]
    #[inline(never)]
    pub fn altstring_set_elt(&mut self, x: Root<'_>, i: usize, v: Root<'_>) -> RResult<()> {
        if x.bind(self).altrep_storage() == AltrepStorage::DeferredString {
            return self.deferred_string_set_elt(x, i, v);
        }
        let f = x.bind(self).altstring_methods().set_elt;
        if f.is_null() {
            let msg = error_in_class("No Set_elt found for ALTSTRING class", x.bind(self));
            return Err(self.error(&msg));
        }
        let wx = x.bind(self).sexp().as_ptr() as usize;
        let wv = v.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; guard restores
        // `gc_inhibit` on return, `?`, or unwind.
        let _gc = unsafe { GcInhibit::enter(self.iso()) };
        // SAFETY: `f` is `void (*)(SEXP, R_xlen_t, SEXP)`; `x` and `v` are rooted.
        unsafe { self.call_native6(f, [wx, i, wv], 0b101, Ret6::Void) }?;
        Ok(())
    }

    /// GNU R's `ALTLIST_ELT(x, i)` for a package ALTREP object, stored in `out`.
    /// Runs with GC inhibited, matching GNU R's `R_GCEnabled = FALSE`.
    // R: altrep.c:ALTLIST_ELT
    #[cold]
    #[inline(never)]
    pub fn altlist_elt(&mut self, x: Root<'_>, i: usize, out: Out<'_>) -> RResult<()> {
        self.check_package_altrep_elt(x, &[VECSXP, EXPRSXP], i, true, "altlist_elt")?;
        let f = x.bind(self).altlist_methods().elt;
        if f.is_null() {
            let msg = error_in_class("ALTLIST classes must provide an Elt method", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; guard restores
        // `gc_inhibit` on return, `?`, or unwind.
        let _gc = unsafe { GcInhibit::enter(self.iso()) };
        // SAFETY: `f` is `SEXP (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, i], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        drop(_gc);
        if p == 0 {
            let msg = error_in_class("Elt method returned NULL", x.bind(self));
            return Err(self.error(&msg));
        }
        // SAFETY: `Elt` returned a non-null live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(())
    }

    /// GNU R's `ALTLIST_SET_ELT(x, i, v)` for a package ALTREP object.
    /// Runs with GC inhibited, matching GNU R's `R_GCEnabled = FALSE`.
    // R: altrep.c:ALTLIST_SET_ELT
    #[cold]
    #[inline(never)]
    pub fn altlist_set_elt(&mut self, x: Root<'_>, i: usize, v: Root<'_>) -> RResult<()> {
        let f = x.bind(self).altlist_methods().set_elt;
        if f.is_null() {
            let msg = error_in_class("ALTLIST classes must provide a Set_elt method", x.bind(self));
            return Err(self.error(&msg));
        }
        let wx = x.bind(self).sexp().as_ptr() as usize;
        let wv = v.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; guard restores
        // `gc_inhibit` on return, `?`, or unwind.
        let _gc = unsafe { GcInhibit::enter(self.iso()) };
        // SAFETY: `f` is `void (*)(SEXP, R_xlen_t, SEXP)`; `x` and `v` are rooted.
        unsafe { self.call_native6(f, [wx, i, wv], 0b101, Ret6::Void) }?;
        Ok(())
    }

    /// GNU R's `ALT<type>_GET_REGION(x, i, n, buf)` for a package ALTREP
    /// vector of an atomic type: its class's `Get_region`, or the default's
    /// copy through `Elt`. Returns GNU R's count, `min(n, length - i)`, which
    /// is negative when `i` is past the end (nothing is copied then).
    ///
    /// # Safety
    /// `buf` is writable for `n` elements of `x`'s type, and `i >= 0`.
    // R: altrep.c:ALTINTEGER_GET_REGION, altinteger_Get_region_default (and
    // the real, logical, raw and complex ones)
    #[cold]
    #[inline(never)]
    pub unsafe fn altvec_get_region(&mut self, x: Root<'_>, i: isize, n: isize, buf: *mut c_void) -> RResult<isize> {
        let t = x.bind(self).sexptype();
        assert!(
            x.bind(self).is_package_altrep() && matches!(t, INTSXP | LGLSXP | REALSXP | RAWSXP | CPLXSXP) && i >= 0,
            "altvec_get_region: expected an atomic package ALTREP vector and an index >= 0"
        );
        let f = x.bind(self).altvec_get_region_method();
        if !f.is_null() {
            let wx = x.bind(self).sexp().as_ptr() as usize;
            // SAFETY: `f` is `R_xlen_t (*)(SEXP, R_xlen_t, R_xlen_t, T *)`, `x`
            // rooted, `buf` the caller's.
            return match unsafe { self.call_native6(f, [wx, i as usize, n as usize, buf as usize], 1, Ret6::Word) }? {
                crate::Native6::Word(k) => Ok(k as isize),
                _ => unreachable!(),
            };
        }
        let size = self.altrep_length(x)? as isize;
        let ncopy = if size - i > n { n } else { size - i };
        for k in 0..ncopy.max(0) as usize {
            let j = i as usize + k;
            // SAFETY: the caller's: `buf` has room for `n >= ncopy` elements.
            unsafe {
                match t {
                    INTSXP => *buf.cast::<i32>().add(k) = self.altinteger_elt(x, j)?,
                    LGLSXP => *buf.cast::<i32>().add(k) = self.altlogical_elt(x, j)?,
                    REALSXP => *buf.cast::<f64>().add(k) = self.altreal_elt(x, j)?,
                    RAWSXP => *buf.cast::<u8>().add(k) = self.altraw_elt(x, j)?,
                    _ => *buf.cast::<Rcomplex>().add(k) = self.altcomplex_elt(x, j)?,
                }
            }
        }
        Ok(ncopy)
    }

    /// GNU R's `INTEGER_IS_SORTED` / `REAL_IS_SORTED` / `LOGICAL_IS_SORTED` /
    /// `STRING_IS_SORTED` for a package ALTREP object.
    // R: altrep.c:INTEGER_IS_SORTED, REAL_IS_SORTED, LOGICAL_IS_SORTED, STRING_IS_SORTED
    #[cold]
    #[inline(never)]
    pub fn altrep_is_sorted(&mut self, x: Root<'_>) -> RResult<i32> {
        let xv = x.bind(self);
        assert!(xv.needs_rooted_altrep(), "altrep_is_sorted: expected an allocating ALTREP vector");
        if xv.altrep_storage() == AltrepStorage::DeferredString {
            return Ok(UNKNOWN_SORTEDNESS);
        }
        let f = match xv.sexptype() {
            INTSXP | REALSXP => xv.altnum_methods().is_sorted,
            LGLSXP => xv.altlogical_methods().is_sorted,
            STRSXP => xv.altstring_methods().is_sorted,
            _ => return Ok(UNKNOWN_SORTEDNESS),
        };
        if f.is_null() {
            return Ok(UNKNOWN_SORTEDNESS);
        }
        let w = xv.sexp().as_ptr() as usize;
        // SAFETY: `f` is `int (*)(SEXP)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => v as i32,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `INTEGER_NO_NA` / `REAL_NO_NA` / `LOGICAL_NO_NA` /
    /// `STRING_NO_NA` for a package ALTREP object.
    // R: altrep.c:INTEGER_NO_NA, REAL_NO_NA, LOGICAL_NO_NA, STRING_NO_NA
    #[cold]
    #[inline(never)]
    pub fn altrep_no_na(&mut self, x: Root<'_>) -> RResult<bool> {
        let xv = x.bind(self);
        assert!(xv.needs_rooted_altrep(), "altrep_no_na: expected an allocating ALTREP vector");
        if xv.altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = match xv.sexptype() {
            INTSXP | REALSXP => xv.altnum_methods().no_na,
            LGLSXP => xv.altlogical_methods().no_na,
            STRSXP => xv.altstring_methods().no_na,
            _ => return Ok(false),
        };
        if f.is_null() {
            return Ok(false);
        }
        let w = xv.sexp().as_ptr() as usize;
        // SAFETY: `f` is `int (*)(SEXP)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => (v as i32) != 0,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTINTEGER_SUM` / `ALTREAL_SUM` / `ALTLOGICAL_SUM` for a
    /// package ALTREP object. Returns `Ok(true)` if the method returned a
    /// non-NULL `SEXP`.
    // R: altrep.c:ALTINTEGER_SUM, ALTREAL_SUM, ALTLOGICAL_SUM
    #[cold]
    #[inline(never)]
    pub fn altrep_sum(&mut self, x: Root<'_>, narm: bool, out: Out<'_>) -> RResult<bool> {
        let xv = x.bind(self);
        assert!(xv.needs_rooted_altrep(), "altrep_sum: expected an allocating ALTREP vector");
        if xv.altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = match xv.sexptype() {
            INTSXP | REALSXP => xv.altnum_methods().sum,
            LGLSXP => xv.altlogical_methods().sum,
            _ => return Ok(false),
        };
        if f.is_null() {
            return Ok(false);
        }
        let w = xv.sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, Rboolean)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, narm as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Sum` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// GNU R's `ALTINTEGER_MIN` / `ALTREAL_MIN` for a package ALTREP object.
    // R: altrep.c:ALTINTEGER_MIN, ALTREAL_MIN
    #[cold]
    #[inline(never)]
    pub fn altrep_min(&mut self, x: Root<'_>, narm: bool, out: Out<'_>) -> RResult<bool> {
        let xv = x.bind(self);
        assert!(xv.needs_rooted_altrep(), "altrep_min: expected an allocating ALTREP vector");
        if xv.altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = match xv.sexptype() {
            INTSXP | REALSXP => xv.altnum_methods().min,
            _ => return Ok(false),
        };
        if f.is_null() {
            return Ok(false);
        }
        let w = xv.sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, Rboolean)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, narm as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Min` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// GNU R's `ALTINTEGER_MAX` / `ALTREAL_MAX` for a package ALTREP object.
    // R: altrep.c:ALTINTEGER_MAX, ALTREAL_MAX
    #[cold]
    #[inline(never)]
    pub fn altrep_max(&mut self, x: Root<'_>, narm: bool, out: Out<'_>) -> RResult<bool> {
        let xv = x.bind(self);
        assert!(xv.needs_rooted_altrep(), "altrep_max: expected an allocating ALTREP vector");
        if xv.altrep_storage() == AltrepStorage::DeferredString {
            return Ok(false);
        }
        let f = match xv.sexptype() {
            INTSXP | REALSXP => xv.altnum_methods().max,
            _ => return Ok(false),
        };
        if f.is_null() {
            return Ok(false);
        }
        let w = xv.sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, Rboolean)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, narm as usize], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p,
            _ => unreachable!(),
        };
        if p == 0 {
            return Ok(false);
        }
        // SAFETY: `Max` returned a live SEXP of this isolate.
        let r = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), self) };
        out.set(self, r);
        Ok(true)
    }

    /// Read any element of a package ALTREP vector into a fresh scalar (or
    /// the element itself for `VECSXP`), calling its `Elt` method.
    // R: subset.c:ExtractSubset, eval.c:do_for
    #[cold]
    #[inline(never)]
    pub fn altrep_elt_scalar(&mut self, x: Root<'_>, i: usize, out: Out<'_>) -> RResult<()> {
        match x.bind(self).sexptype() {
            INTSXP => {
                let v = self.altinteger_elt(x, i)?;
                self.build_scalar(out, v)
            }
            LGLSXP => {
                let v = self.altlogical_elt(x, i)?;
                self.build_scalar(out, crate::Lgl(v))
            }
            REALSXP => {
                let v = self.altreal_elt(x, i)?;
                self.build_scalar(out, v)
            }
            RAWSXP => {
                let v = self.altraw_elt(x, i)?;
                self.build_scalar(out, v)
            }
            CPLXSXP => {
                let v = self.altcomplex_elt(x, i)?;
                self.build_scalar(out, v)
            }
            STRSXP => self.scope(|cx, s| {
                let ch = s.capture(cx, |cx, o| cx.altstring_elt_root(x, i, o))?;
                if ch.bind(cx).as_char().is_none() {
                    let msg = error_in_class("Elt method returned a non-CHARSXP", x.bind(cx));
                    return Err(cx.error(&msg));
                }
                cx.build(out, |cx| {
                    let c = ch.bind(cx).as_char().unwrap();
                    let mut v = cx.alloc_vector::<crate::Char<'_>>(1)?;
                    v.set(0, c);
                    Ok(v.finish().into())
                })
            }),
            VECSXP => self.altlist_elt(x, i, out),
            t => Err(self.error(&format!("robigo: ALTREP element access for SEXPTYPE {t} is not implemented yet"))),
        }
    }

    /// Materialize up to `limit` elements (or all if `None`) of a package ALTREP
    /// vector into a fresh standard vector via GNU R's `ITERATE_BY_REGION` order
    /// (`DATAPTR_OR_NULL` first, then `Get_region` for `INTSXP`, else `Elt`).
    /// Returns the vector's full `ALTREP_LENGTH`. Attributes are NOT copied.
    #[cold]
    #[inline(never)]
    pub fn altrep_to_std_vec_region_limit(
        &mut self,
        x: Root<'_>,
        limit: Option<usize>,
        out: Out<'_>,
    ) -> RResult<usize> {
        let t = x.bind(self).sexptype();
        let total = self.altrep_length(x)?;
        let n = limit.map_or(total, |l| total.min(l));
        if matches!(t, INTSXP | LGLSXP | REALSXP | RAWSXP | CPLXSXP) {
            let p = self.altvec_dataptr_or_null(x)?;
            if !p.is_null() {
                self.build(out, |cx| {
                    // SAFETY: `p` is the non-null read-only data pointer of at least `n` elements.
                    unsafe {
                        Ok(match t {
                            INTSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const i32, n))?.finish().into(),
                            LGLSXP => {
                                cx.alloc_copy(std::slice::from_raw_parts(p as *const crate::Lgl, n))?.finish().into()
                            }
                            REALSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const f64, n))?.finish().into(),
                            RAWSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const u8, n))?.finish().into(),
                            CPLXSXP => {
                                cx.alloc_copy(std::slice::from_raw_parts(p as *const Rcomplex, n))?.finish().into()
                            }
                            _ => unreachable!(),
                        })
                    }
                })?;
                return Ok(total);
            }
            // If the class defines a `Get_region` method, read through it for all
            // five atomic vector types (`INTEGER_GET_REGION`, `REAL_GET_REGION`,
            // `LOGICAL_GET_REGION`, `RAW_GET_REGION`, `COMPLEX_GET_REGION`).
            let get_region_fn = x.bind(self).altvec_get_region_method();
            if !get_region_fn.is_null() {
                macro_rules! read_region {
                    ($elem:ty) => {{
                        let mut vals = Vec::with_capacity(n);
                        let mut buf = [std::mem::MaybeUninit::<$elem>::uninit(); 512];
                        let mut i = 0;
                        while i < n {
                            let want = (n - i).min(buf.len());
                            let wx = x.bind(self).sexp().as_ptr() as usize;
                            // SAFETY: `get_region_fn` is `R_xlen_t (*)(SEXP, R_xlen_t, R_xlen_t, T *)`;
                            // `buf` has space for `want` elements of `T`.
                            let got = match unsafe {
                                self.call_native6(
                                    get_region_fn,
                                    [wx, i, want, buf.as_mut_ptr() as usize],
                                    1,
                                    Ret6::Word,
                                )
                            }? {
                                crate::Native6::Word(k) => k,
                                _ => unreachable!(),
                            };
                            if got == 0 {
                                let msg = error_in_class(
                                    "Get_region returned 0 before all requested elements were read",
                                    x.bind(self),
                                );
                                return Err(self.error(&msg));
                            }
                            let got = got.min(want);
                            for slot in &buf[..got] {
                                // SAFETY: `Get_region` initialized `buf[..got]`.
                                vals.push(unsafe { slot.assume_init() });
                            }
                            i += got;
                        }
                        self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
                        return Ok(total);
                    }};
                }
                match t {
                    INTSXP => read_region!(i32),
                    LGLSXP => read_region!(crate::Lgl),
                    REALSXP => read_region!(f64),
                    RAWSXP => read_region!(u8),
                    CPLXSXP => read_region!(Rcomplex),
                    _ => {}
                }
            }
        }
        if n == total {
            self.altrep_to_std_vec(x, false, out)?;
            return Ok(total);
        }
        // Prefix-only materialization via `Elt` (respects `max.print` limit).
        match t {
            INTSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altinteger_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            LGLSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(crate::Lgl(self.altlogical_elt(x, i)?));
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            REALSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altreal_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            RAWSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altraw_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            CPLXSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altcomplex_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            STRSXP => self.scope(|cx, s| {
                let ans = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_vector::<crate::Char<'_>>(n)?.finish().into()))
                })?;
                for i in 0..n {
                    cx.scope(|cx, t| {
                        let ch = t.capture(cx, |cx, o| cx.altstring_elt_root(x, i, o))?;
                        cx.owned_list(ans)?.set(i, ch);
                        Ok(())
                    })?;
                }
                out.set(cx, ans.bind(cx));
                Ok(())
            })?,
            VECSXP => self.scope(|cx, s| {
                let ans =
                    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into())))?;
                for i in 0..n {
                    cx.scope(|cx, t| {
                        let el = t.capture(cx, |cx, o| cx.altlist_elt(x, i, o))?;
                        cx.owned_list(ans)?.set(i, el);
                        Ok(())
                    })?;
                }
                out.set(cx, ans.bind(cx));
                Ok(())
            })?,
            _ => return Err(self.error(&format!("robigo: ALTREP vector of SEXPTYPE {t} is not implemented yet"))),
        }
        Ok(total)
    }

    /// Materialize a package ALTREP vector into a fresh standard vector via
    /// GNU R's `ITERATE_BY_REGION` order (`DATAPTR_OR_NULL` first, then
    /// `Get_region` for `INTSXP`, else `Elt`). Attributes are NOT copied.
    #[cold]
    #[inline(never)]
    pub fn altrep_to_std_vec_region(&mut self, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        self.altrep_to_std_vec_region_limit(x, None, out)?;
        Ok(())
    }

    /// Write elements into a package ALTREP atomic vector via writable
    /// `DATAPTR` (`INTEGER(x)[i] = v`, `REAL(x)[i] = v`, etc.).
    /// Panics if `T` does not match `x`'s SEXPTYPE.
    #[cold]
    #[inline(never)]
    pub fn altvec_edit_atomic<T: AltvecAtomic>(&mut self, x: Root<'_>, f: impl FnOnce(&mut [T])) -> RResult<()> {
        assert!(x.bind(self).needs_rooted_altrep(), "altvec_edit_atomic: expected an allocating ALTREP vector");
        assert_eq!(
            x.bind(self).sexptype(),
            T::SEXPTYPE,
            "altvec_edit_atomic: element type does not match vector SEXPTYPE"
        );
        let n = self.altrep_length(x)?;
        let p = self.altvec_dataptr(x, true)? as *mut T;
        // SAFETY: `p` is the writable data pointer of a length-`n` vector whose
        // SEXPTYPE was verified to match `T::SEXPTYPE`.
        let slice = unsafe { std::slice::from_raw_parts_mut(p, n) };
        f(slice);
        Ok(())
    }

    /// Materialize a package ALTREP vector into a fresh standard vector via
    /// writable `DATAPTR` (for atomic types, matching GNU R's `INTEGER(val)` /
    /// `REAL(val)` / `LOGICAL(val)` / `RAW(val)` / `COMPLEX(val)` in `apply.c`)
    /// or `Elt` (for `STRSXP` / `VECSXP`).
    #[cold]
    #[inline(never)]
    pub fn altrep_to_std_vec_dataptr(&mut self, x: Root<'_>, writeable: bool, out: Out<'_>) -> RResult<()> {
        let t = x.bind(self).sexptype();
        let n = self.altrep_length(x)?;
        if matches!(t, INTSXP | LGLSXP | REALSXP | RAWSXP | CPLXSXP) {
            let p = self.altvec_dataptr(x, writeable)?;
            return self.build(out, |cx| {
                // SAFETY: `p` is the data pointer of a length-`n` vector of type `t`.
                unsafe {
                    Ok(match t {
                        INTSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const i32, n))?.finish().into(),
                        LGLSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const crate::Lgl, n))?.finish().into(),
                        REALSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const f64, n))?.finish().into(),
                        RAWSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const u8, n))?.finish().into(),
                        CPLXSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const Rcomplex, n))?.finish().into(),
                        _ => unreachable!(),
                    })
                }
            });
        }
        self.altrep_to_std_vec(x, false, out)
    }

    /// Materialize a package ALTREP vector into a fresh standard vector by
    /// reading its elements via `Elt` (or `DATAPTR_RO` when `use_dataptr` is
    /// true for atomic types). Attributes are NOT copied.
    #[cold]
    #[inline(never)]
    pub fn altrep_to_std_vec(&mut self, x: Root<'_>, use_dataptr: bool, out: Out<'_>) -> RResult<()> {
        let t = x.bind(self).sexptype();
        let n = self.altrep_length(x)?;
        if use_dataptr && matches!(t, INTSXP | LGLSXP | REALSXP | RAWSXP | CPLXSXP) {
            let p = self.altvec_dataptr(x, false)?;
            return self.build(out, |cx| {
                // SAFETY: `p` is the read-only data pointer of a length-`n` vector of type `t`.
                unsafe {
                    Ok(match t {
                        INTSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const i32, n))?.finish().into(),
                        LGLSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const crate::Lgl, n))?.finish().into(),
                        REALSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const f64, n))?.finish().into(),
                        RAWSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const u8, n))?.finish().into(),
                        CPLXSXP => cx.alloc_copy(std::slice::from_raw_parts(p as *const Rcomplex, n))?.finish().into(),
                        _ => unreachable!(),
                    })
                }
            });
        }
        match t {
            INTSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altinteger_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
            }
            LGLSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(crate::Lgl(self.altlogical_elt(x, i)?));
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
            }
            REALSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altreal_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
            }
            RAWSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altraw_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
            }
            CPLXSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    vals.push(self.altcomplex_elt(x, i)?);
                }
                self.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
            }
            STRSXP => self.scope(|cx, s| {
                let ans = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_vector::<crate::Char<'_>>(n)?.finish().into()))
                })?;
                for i in 0..n {
                    cx.scope(|cx, t| {
                        let ch = t.capture(cx, |cx, o| cx.altstring_elt_root(x, i, o))?;
                        cx.owned_list(ans)?.set(i, ch);
                        Ok(())
                    })?;
                }
                out.set(cx, ans.bind(cx));
                Ok(())
            }),
            VECSXP => self.scope(|cx, s| {
                let ans =
                    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into())))?;
                for i in 0..n {
                    cx.scope(|cx, t| {
                        let el = t.capture(cx, |cx, o| cx.altlist_elt(x, i, o))?;
                        cx.owned_list(ans)?.set(i, el);
                        Ok(())
                    })?;
                }
                out.set(cx, ans.bind(cx));
                Ok(())
            }),
            _ => Err(self.error(&format!("robigo: ALTREP vector of SEXPTYPE {t} is not implemented yet"))),
        }
    }
}

/// Sealed trait for atomic vector storage types valid for [`Cx::altvec_edit_atomic`].
pub trait AltvecAtomic: Copy + private::Sealed {
    const SEXPTYPE: u8;
}

mod private {
    pub trait Sealed {}
    impl Sealed for i32 {}
    impl Sealed for crate::Lgl {}
    impl Sealed for f64 {}
    impl Sealed for u8 {}
    impl Sealed for robigo_heap::Rcomplex {}
}

impl AltvecAtomic for i32 {
    const SEXPTYPE: u8 = INTSXP;
}
impl AltvecAtomic for crate::Lgl {
    const SEXPTYPE: u8 = LGLSXP;
}
impl AltvecAtomic for f64 {
    const SEXPTYPE: u8 = REALSXP;
}
impl AltvecAtomic for u8 {
    const SEXPTYPE: u8 = RAWSXP;
}
impl AltvecAtomic for Rcomplex {
    const SEXPTYPE: u8 = CPLXSXP;
}

/// A class object's base type (`ALTREP_CLASS_BASE_TYPE`): the third
/// element of its ATTRIB.
///
/// # Safety
/// `class` is a live class object made by [`methods_size`]'s caller, its
/// ATTRIB `list3(csym, psym, stype)`.
pub unsafe fn class_base_type(class: Sexp) -> u8 {
    // SAFETY: the caller's contract: a three-cell list whose third CAR is
    // an integer scalar.
    unsafe {
        let stype = class.attrib_raw().cdr().cdr().car();
        *(stype.std_data() as *const i32) as u8
    }
}
