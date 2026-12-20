//! S4 C API exports (`objects.c`, `attrib.c`): `R_set_standardGeneric_ptr`,
//! `isMethodsDispatchOn`, `R_do_slot`, `R_do_slot_assign`, `R_has_slot`,
//! `R_extends`, `R_getClassDef`, `R_getClassDef_R`, `R_do_MAKE_CLASS`,
//! `R_do_new_object`, `R_isVirtualClass`, `R_S4_extends`, `R_getS4DataSlot`,
//! `R_set_prim_method`, `R_primitive_methods`, `R_primitive_generic`,
//! `R_deferred_default_method`, `R_set_quick_method_check`, `Rf_asS4`.

use robigo_rtcore::Sexp;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

/// `isMethodsDispatchOn()`: leaf predicate, allocates nothing.
// R: objects.c:isMethodsDispatchOn
#[unsafe(no_mangle)]
pub extern "C" fn isMethodsDispatchOn() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| robigo_rt::s4::is_methods_dispatch_on(cx) as c_int) }
}

/// `R_set_quick_method_check(value)`: leaf setter.
// R: objects.c:R_set_quick_method_check
#[unsafe(no_mangle)]
pub extern "C" fn R_set_quick_method_check(val: *const c_void) {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| robigo_rt::s4::set_quick_method_check(cx, val)) }
}

/// `R_primitive_methods(op)`: leaf accessor.
///
/// # Safety
/// `op` must be a live primitive `SEXP` of the current isolate.
// R: objects.c:R_primitive_methods
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_primitive_methods(op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP of this isolate.
    unsafe { robigo_rtcore::enter_leaf(|cx| robigo_rt::s4::primitive_methods(cx, op)) }
}

/// `R_primitive_generic(op)`: leaf accessor.
///
/// # Safety
/// `op` must be a live primitive `SEXP` of the current isolate.
// R: objects.c:R_primitive_generic
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_primitive_generic(op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP of this isolate.
    unsafe { robigo_rtcore::enter_leaf(|cx| robigo_rt::s4::primitive_generic(cx, op)) }
}

/// `R_MethodsNamespace` getter (per-isolate, for `internal/Defn.h`).
// R: objects.c:R_MethodsNamespace
#[unsafe(no_mangle)]
pub extern "C" fn robigo_rtapi_methods_namespace() -> Sexp {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf_mut(|cx| cx.scope(|cx, s| robigo_rt::s4::methods_namespace(cx, s).bind(cx).sexp()))
    }
}

/// `R_deferred_default_method()`: leaf accessor (immortal symbol).
// R: objects.c:R_deferred_default_method
#[unsafe(no_mangle)]
pub extern "C" fn R_deferred_default_method() -> Sexp {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(robigo_rt::s4::deferred_default_method) }
}

crate::entry! {
    /// `R_set_standardGeneric_ptr(val, envir)`.
    // R: objects.c:R_set_standardGeneric_ptr
    [2] fn R_set_standardGeneric_ptr(val: *const c_void, envir: Sexp) -> *mut c_void => |cx, _s| {
        Ok(robigo_rt::s4::set_standard_generic_ptr(cx, val, Some(envir)).cast_mut())
    }

    /// `Rf_asS4(s, flag, complete)`.
    // R: objects.c:asS4
    [3] fn Rf_asS4(x: Sexp, flag: c_int, complete: c_int) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::as_s4(cx, x, flag != 0, complete, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_has_slot(obj, name)`.
    // R: attrib.c:R_has_slot
    [2] fn R_has_slot(obj: Sexp, name: Sexp) -> c_int => |cx, _s| {
        Ok(robigo_rt::s4::has_slot(cx, obj, name)? as c_int)
    }

    /// `R_do_slot(obj, name)`.
    // R: attrib.c:R_do_slot
    [2] fn R_do_slot(obj: Sexp, name: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::do_slot(cx, obj, name, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_do_slot_assign(obj, name, value)`.
    // R: attrib.c:R_do_slot_assign
    [3] fn R_do_slot_assign(obj: Sexp, name: Sexp, value: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::do_slot_assign(cx, obj, name, value, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_getClassDef_R(what)`.
    // R: objects.c:R_getClassDef_R
    [1] fn R_getClassDef_R(what: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::get_class_def_r(cx, what, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_getClassDef(what)`.
    // R: objects.c:R_getClassDef
    [1] fn R_getClassDef(what: *const c_char) -> Sexp => |cx, s| {
        if what.is_null() {
            return Err(cx.error("R_getClassDef(.) called with NULL string pointer"));
        }
        // SAFETY: C string argument.
        let bytes = unsafe { CStr::from_ptr(what) }.to_bytes();
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::get_class_def(cx, bytes, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_do_MAKE_CLASS(what)`.
    // R: objects.c:R_do_MAKE_CLASS
    [1] fn R_do_MAKE_CLASS(what: *const c_char) -> Sexp => |cx, s| {
        if what.is_null() {
            return Err(cx.error("C level MAKE_CLASS macro called with NULL string pointer"));
        }
        // SAFETY: C string argument.
        let bytes = unsafe { CStr::from_ptr(what) }.to_bytes();
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::do_make_class(cx, bytes, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_isVirtualClass(class_def, env)`.
    // R: objects.c:R_isVirtualClass
    [2] fn R_isVirtualClass(class_def: Sexp, env: Sexp) -> c_int => |cx, _s| {
        Ok(robigo_rt::s4::is_virtual_class(cx, class_def, env)? as c_int)
    }

    /// `R_extends(class1, class2, env)`.
    // R: objects.c:R_extends
    [3] fn R_extends(class1: Sexp, class2: Sexp, env: Sexp) -> c_int => |cx, _s| {
        Ok(robigo_rt::s4::extends(cx, class1, class2, env)? as c_int)
    }

    /// `R_do_new_object(class_def)`.
    // R: objects.c:R_do_new_object
    [1] fn R_do_new_object(class_def: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::do_new_object(cx, class_def, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_S4_extends(klass, useTable)`.
    // R: attrib.c:R_S4_extends
    [2] fn R_S4_extends(klass: Sexp, use_table: Sexp) -> Sexp => |cx, s| {
        let use_tab = robigo_rtbuiltins::util::as_bool(cx, use_table)?;
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::s4_extends(cx, klass, use_tab, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_getS4DataSlot(obj, type)`.
    // R: attrib.c:R_getS4DataSlot
    [2] fn R_getS4DataSlot(obj: Sexp, ty: c_uint) -> Sexp => |cx, s| {
        if ty > u8::MAX as c_uint {
            return Ok(cx.nil().sexp());
        }
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::get_s4_data_slot(cx, obj, ty as u8, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_set_prim_method(fname, op, code_vec, fundef, mlist)`.
    // R: objects.c:R_set_prim_method
    [5] fn R_set_prim_method(fname: Sexp, op: Sexp, code_vec: Sexp, fundef: Sexp, mlist: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::s4::set_prim_method(cx, fname, op, code_vec, fundef, mlist, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `do_set_prim_method(op, code_string, fundef, mlist)` (`objects.c:do_set_prim_method`).
    // R: objects.c:do_set_prim_method
    [4] fn do_set_prim_method(op: Sexp, code_string: *const c_char, fundef: crate::entry::OrNull, mlist: crate::entry::OrNull) -> Sexp => |cx, s| {
        let code_bytes = if code_string.is_null() {
            &[][..]
        } else {
            // SAFETY: C string argument.
            unsafe { CStr::from_ptr(code_string) }.to_bytes()
        };
        let o = s.out(cx);
        let r = o.root();
        let has_prev = robigo_rt::s4::do_set_prim_method(cx, op, code_bytes, fundef, mlist, o)?;
        if has_prev {
            Ok(r.bind(cx).sexp())
        } else {
            // GNU R returns C NULL when prim_generics[offset] was unset.
            Ok(Sexp::NULL)
        }
    }

    /// `getPRIMNAME(object)` (`names.c:getPRIMNAME`).
    /// Returns a permanent NUL-terminated pointer for the isolate's lifetime
    /// without allocating on the R heap.
    // R: names.c:getPRIMNAME
    [1] fn getPRIMNAME(object: Sexp) -> *const c_char => |cx, _s| {
        let Some(name) = robigo_rt::prims::prim_name(cx, object.bind(cx)) else {
            return Err(cx.error("invalid object: must be a primitive function"));
        };
        Ok(cached_prim_name(cx, name))
    }
}

/// Isolate-local table of permanent NUL-terminated primitive names (`getPRIMNAME`).
struct PrimNameCache(std::cell::RefCell<std::collections::HashMap<usize, std::ffi::CString>>);
robigo_rtcore::impl_rebuilt_ext!(PrimNameCache);

fn cached_prim_name(cx: &mut robigo_rtcore::Cx, name: &'static str) -> *const c_char {
    if cx.ext::<PrimNameCache>().is_none() {
        cx.set_ext(PrimNameCache(std::cell::RefCell::new(std::collections::HashMap::new())));
    }
    let key = name.as_ptr() as usize;
    let cache = cx.ext::<PrimNameCache>().unwrap();
    let mut map = cache.0.borrow_mut();
    let cstr =
        map.entry(key).or_insert_with(|| std::ffi::CString::new(name.as_bytes()).expect("primitive name has no NUL"));
    cstr.as_ptr()
}
