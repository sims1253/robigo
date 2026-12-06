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

use crate::{Cx, RResult, Ref, Root};
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_heap::unwind::Ret6;
use std::ffi::c_void;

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
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: STRSXP ALTREP class method tables are AltstringMethods.
        unsafe { (c.sexp().std_data() as *const AltstringMethods).read() }
    }

    fn altlist_methods(self) -> AltlistMethods {
        let c = self.altrep_class();
        assert!(c.sexptype() == RAWSXP);
        // SAFETY: VECSXP ALTREP class method tables are AltlistMethods.
        unsafe { (c.sexp().std_data() as *const AltlistMethods).read() }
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
    /// GNU R's `ALTREP_LENGTH(x)` of a package ALTREP object: its class's
    /// Length method, C that may allocate, re-enter R or leave by an
    /// error; GNU R's default (no method set) is an error.
    // R: altrep.c:ALTREP_LENGTH, altrep_Length_default
    pub fn altrep_length(&mut self, x: Root<'_>) -> RResult<usize> {
        let f = x.bind(self).altrep_methods().length;
        if f.is_null() {
            let msg = error_in_class("no ALTREP Length method defined", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is the class's Length method, `R_xlen_t (*)(SEXP)`,
        // which the package set; the object is rooted by `x` for the call.
        let n = match unsafe { self.call_native6(f, [w, 0, 0, 0, 0, 0], 1, Ret6::Word) }? {
            crate::Native6::Word(n) => n as isize,
            _ => unreachable!(),
        };
        if n < 0 {
            return Err(self.error_call(None, "robigo: 'a negative ALTREP length' is not implemented yet"));
        }
        Ok(n as usize)
    }

    /// GNU R's `ALTVEC_DATAPTR_EX(x, writeable)` for a package ALTREP object.
    /// Runs with GC inhibited, matching GNU R's `R_gc_inhibit` around `Dataptr`.
    // R: altrep.c:ALTVEC_DATAPTR_EX
    pub fn altvec_dataptr(&mut self, x: Root<'_>, writeable: bool) -> RResult<*mut c_void> {
        if writeable && x.bind(self).sexptype() == VECSXP {
            let msg = error_in_class("cannot take a writable DATAPTR of an ALTLIST", x.bind(self));
            return Err(self.error(&msg));
        }
        let f = x.bind(self).altvec_methods().dataptr;
        if f.is_null() {
            let msg = error_in_class("cannot access data pointer for this ALTREP object", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; inhibit GC for
        // the `Dataptr` callback and restore unconditionally on return or unwind.
        unsafe { self.iso().core().gc_inhibit += 1 };
        // SAFETY: `f` is `void *(*)(SEXP, Rboolean)`; `x` is rooted.
        let res = unsafe { self.call_native6(f, [w, writeable as usize, 0, 0, 0, 0], 1, Ret6::Word) };
        // SAFETY: matches the increment above.
        unsafe { self.iso().core().gc_inhibit -= 1 };
        let p = match res? {
            crate::Native6::Word(p) => p as *mut c_void,
            _ => unreachable!(),
        };
        Ok(p)
    }

    /// GNU R's `ALTVEC_DATAPTR_OR_NULL(x)` for a package ALTREP object.
    // R: altrep.c:ALTVEC_DATAPTR_OR_NULL
    pub fn altvec_dataptr_or_null(&mut self, x: Root<'_>) -> RResult<*const c_void> {
        let f = x.bind(self).altvec_methods().dataptr_or_null;
        if f.is_null() {
            return Ok(std::ptr::null());
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `const void *(*)(SEXP)`; `x` is rooted.
        let p = match unsafe { self.call_native6(f, [w, 0, 0, 0, 0, 0], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => p as *const c_void,
            _ => unreachable!(),
        };
        Ok(p)
    }

    /// GNU R's `ALTINTEGER_ELT(x, i)` for a package ALTREP object (INTSXP or LGLSXP).
    // R: altrep.c:ALTINTEGER_ELT
    pub fn altinteger_elt(&mut self, x: Root<'_>, i: usize) -> RResult<i32> {
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            let p = self.altvec_dataptr(x, false)? as *const i32;
            // SAFETY: `p` is the materialized INTSXP/LGLSXP data pointer; `i` is in bounds.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `int (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i, 0, 0, 0, 0], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => v as i32,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTREAL_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTREAL_ELT
    pub fn altreal_elt(&mut self, x: Root<'_>, i: usize) -> RResult<f64> {
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            let p = self.altvec_dataptr(x, false)? as *const f64;
            // SAFETY: `p` is the materialized REALSXP data pointer; `i` is in bounds.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `double (*)(SEXP, R_xlen_t)`; `x` is rooted.
        let v = match unsafe { self.call_native6(f, [w, i, 0, 0, 0, 0], 1, Ret6::Double) }? {
            crate::Native6::Double(v) => v,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTSTRING_ELT(x, i)` for a package ALTREP object.
    // R: altrep.c:ALTSTRING_ELT
    pub fn altstring_elt(&mut self, x: Root<'_>, i: usize) -> RResult<Sexp> {
        let f = x.bind(self).altstring_methods().elt;
        if f.is_null() {
            let msg = error_in_class("no ALTSTRING Elt method defined", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `SEXP (*)(SEXP, R_xlen_t)`; `x` is rooted; result is a live CHARSXP.
        let r = match unsafe { self.call_native6(f, [w, i, 0, 0, 0, 0], 1, Ret6::Word) }? {
            crate::Native6::Word(p) => {
                // SAFETY: `Elt` returned a live CHARSXP pointer of this isolate.
                unsafe { Sexp::from_ptr(p as *mut u8) }
            }
            _ => unreachable!(),
        };
        Ok(r)
    }

    /// GNU R's `ALTLIST_ELT(x, i)` for a package ALTREP list object.
    // R: altrep.c:ALTLIST_ELT
    pub fn altlist_elt(&mut self, x: Root<'_>, i: usize) -> RResult<Sexp> {
        let r = x.bind(self);
        if !r.is_altrep() || r.sexptype() != VECSXP {
            return Err(self.error("object is not an ALTLIST"));
        }
        let len = self.altrep_length(x)?;
        if i >= len {
            return Err(self.error(&format!("attempt access index {i}/{len} in VECTOR_ELT")));
        }
        let f = x.bind(self).altlist_methods().elt;
        if f.is_null() {
            let msg = error_in_class("no ALTLIST Elt method defined", x.bind(self));
            return Err(self.error(&msg));
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: single-threaded isolate capability `&mut Cx`; inhibit GC for
        // the `ALTLIST_ELT` callback (matching GNU R `altrep.c:559`) and restore unconditionally.
        unsafe { self.iso().core().gc_inhibit += 1 };
        // SAFETY: `f` is `SEXP (*)(SEXP, R_xlen_t)`; `x` is a rooted ALTLIST and `i < len`; result is a live SEXP.
        let res = unsafe { self.call_native6(f, [w, i, 0, 0, 0, 0], 1, Ret6::Word) };
        // SAFETY: matches the increment above.
        unsafe { self.iso().core().gc_inhibit -= 1 };
        let r = match res? {
            crate::Native6::Word(p) => {
                // SAFETY: `Elt` returned a live SEXP pointer of this isolate.
                unsafe { Sexp::from_ptr(p as *mut u8) }
            }
            _ => unreachable!(),
        };
        Ok(r)
    }

    /// GNU R's `ALTRAW_ELT(x, i)` for a package ALTREP raw object.
    // R: altrep.c:ALTRAW_ELT
    pub fn altraw_elt(&mut self, x: Root<'_>, i: usize) -> RResult<u8> {
        let r = x.bind(self);
        if !r.is_altrep() || r.sexptype() != RAWSXP {
            return Err(self.error("object is not an ALTRAW"));
        }
        let len = self.altrep_length(x)?;
        if i >= len {
            return Err(self.error(&format!("attempt access index {i}/{len} in ALTRAW_ELT")));
        }
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            let p = self.altvec_dataptr(x, false)? as *const u8;
            // SAFETY: `p` is the materialized RAWSXP data pointer; `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let w = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `Rbyte (*)(SEXP, R_xlen_t)`; `x` is a rooted ALTRAW and `i < len`.
        let v = match unsafe { self.call_native6(f, [w, i, 0, 0, 0, 0], 1, Ret6::Word) }? {
            crate::Native6::Word(v) => v as u8,
            _ => unreachable!(),
        };
        Ok(v)
    }

    /// GNU R's `ALTCOMPLEX_ELT(x, i)` for a package ALTREP complex object.
    // R: altrep.c:ALTCOMPLEX_ELT
    pub fn altcomplex_elt(&mut self, x: Root<'_>, i: usize) -> RResult<robigo_heap::Rcomplex> {
        let r = x.bind(self);
        if !r.is_altrep() || r.sexptype() != CPLXSXP {
            return Err(self.error("object is not an ALTCOMPLEX"));
        }
        let len = self.altrep_length(x)?;
        if i >= len {
            return Err(self.error(&format!("attempt access index {i}/{len} in ALTCOMPLEX_ELT")));
        }
        let f = x.bind(self).altvec_elt_method();
        if f.is_null() {
            let p = self.altvec_dataptr(x, false)? as *const robigo_heap::Rcomplex;
            // SAFETY: `p` is the materialized CPLXSXP data pointer; `i < len`.
            return Ok(unsafe { *p.add(i) });
        }
        let wx = x.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `Rcomplex (*)(SEXP, R_xlen_t)`; `x` is a rooted ALTCOMPLEX and `i < len`.
        let [re, im] = match unsafe { self.call_native6(f, [wx, i, 0, 0, 0, 0], 1, Ret6::Complex) }? {
            crate::Native6::Complex(c) => c,
            _ => unreachable!(),
        };
        Ok(robigo_heap::Rcomplex { r: re, i: im })
    }

    /// GNU R's `ALTSTRING_SET_ELT(x, i, v)` for a package ALTREP object.
    // R: altrep.c:ALTSTRING_SET_ELT
    pub fn altstring_set_elt(&mut self, x: Root<'_>, i: usize, v: Root<'_>) -> RResult<()> {
        let f = x.bind(self).altstring_methods().set_elt;
        if f.is_null() {
            let msg = error_in_class("no ALTSTRING Set_elt method defined", x.bind(self));
            return Err(self.error(&msg));
        }
        let wx = x.bind(self).sexp().as_ptr() as usize;
        let wv = v.bind(self).sexp().as_ptr() as usize;
        // SAFETY: `f` is `void (*)(SEXP, R_xlen_t, SEXP)`; `x` and `v` are rooted.
        unsafe {
            self.call_native6(f, [wx, i, wv, 0, 0, 0], 0b101, Ret6::Word)?;
        }
        Ok(())
    }

    /// GNU R's `ALTINTEGER_GET_REGION(x, i, n, buf)` for a package ALTREP object.
    // R: altrep.c:ALTINTEGER_GET_REGION, altinteger_Get_region_default
    pub fn altinteger_get_region(
        &mut self,
        x: Root<'_>,
        i: usize,
        buf: &mut [std::mem::MaybeUninit<i32>],
    ) -> RResult<usize> {
        let n = buf.len();
        let f = x.bind(self).altvec_get_region_method();
        if !f.is_null() {
            let wx = x.bind(self).sexp().as_ptr() as usize;
            // SAFETY: `f` is `R_xlen_t (*)(SEXP, R_xlen_t, R_xlen_t, int *)`; `buf` has `n` ints.
            let k = match unsafe { self.call_native6(f, [wx, i, n, buf.as_mut_ptr() as usize, 0, 0], 1, Ret6::Word) }? {
                crate::Native6::Word(k) => k,
                _ => unreachable!(),
            };
            return Ok(k);
        }
        let len = self.altrep_length(x)?;
        if i >= len {
            return Ok(0);
        }
        let count = n.min(len - i);
        for (k, slot) in buf[..count].iter_mut().enumerate() {
            slot.write(self.altinteger_elt(x, i + k)?);
        }
        Ok(count)
    }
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
