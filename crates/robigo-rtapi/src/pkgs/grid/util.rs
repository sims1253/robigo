//! Pure-Rust port of GNU R 4.6.2's `grid/src/util.c` plus shared R-object helpers.

use super::matrix::{identity, location, location_x, location_y, multiply, rotation, trans, translation};
use super::state::grid_eval_env;
use crate::graphics::abi::{GE_INCHES, GEDevDesc, RGeGcontext};
use crate::graphics::{
    GECap, GECircle, GEExpressionHeight, GEExpressionWidth, GELine, GEMathText, GEMode, GEPath, GEPolygon, GEPolyline,
    GERaster, GERect, GESetClip, GEStrHeight, GEStrWidth, GEText, fromDeviceHeight, fromDeviceWidth,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{CString, c_char, c_int, c_uint, c_void};

/// An arbitrarily-oriented rectangle (vertices in anticlockwise order).
#[derive(Clone, Copy, Default)]
pub(crate) struct LRect {
    pub(crate) x1: f64,
    pub(crate) x2: f64,
    pub(crate) x3: f64,
    pub(crate) x4: f64,
    pub(crate) y1: f64,
    pub(crate) y2: f64,
    pub(crate) y3: f64,
    pub(crate) y4: f64,
}

#[inline]
pub(crate) fn make_rect(x1: f64, x2: f64, x3: f64, x4: f64, y1: f64, y2: f64, y3: f64, y4: f64) -> LRect {
    LRect { x1, x2, x3, x4, y1, y2, y3, y4 }
}

// R: grid/src/util.c:linesIntersect
fn lines_intersect(x1: f64, x2: f64, x3: f64, x4: f64, y1: f64, y2: f64, y3: f64, y4: f64) -> bool {
    let denom = (y4 - y3) * (x2 - x1) - (x4 - x3) * (y2 - y1);
    let ua = (x4 - x3) * (y1 - y3) - (y4 - y3) * (x1 - x3);
    if denom == 0.0 {
        if ua == 0.0 {
            if x1 == x2 {
                if !((y1 < y3 && y1.max(y2) < y3.min(y4)) || (y3 < y1 && y3.max(y4) < y1.min(y2))) {
                    return true;
                }
            } else if !((x1 < x3 && x1.max(x2) < x3.min(x4)) || (x3 < x1 && x3.max(x4) < x1.min(x2))) {
                return true;
            }
        }
        false
    } else {
        let ub = (x2 - x1) * (y1 - y3) - (y2 - y1) * (x1 - x3);
        let ua = ua / denom;
        let ub = ub / denom;
        (ua > 0.0 && ua < 1.0) && (ub > 0.0 && ub < 1.0)
    }
}

// R: grid/src/util.c:edgesIntersect
fn edges_intersect(x1: f64, x2: f64, y1: f64, y2: f64, r: LRect) -> bool {
    lines_intersect(x1, x2, r.x1, r.x2, y1, y2, r.y1, r.y2)
        || lines_intersect(x1, x2, r.x2, r.x3, y1, y2, r.y2, r.y3)
        || lines_intersect(x1, x2, r.x3, r.x4, y1, y2, r.y3, r.y4)
        || lines_intersect(x1, x2, r.x4, r.x1, y1, y2, r.y4, r.y1)
}

// R: grid/src/util.c:intersect
pub(crate) fn intersect(r1: LRect, r2: LRect) -> bool {
    edges_intersect(r1.x1, r1.x2, r1.y1, r1.y2, r2)
        || edges_intersect(r1.x2, r1.x3, r1.y2, r1.y3, r2)
        || edges_intersect(r1.x3, r1.x4, r1.y3, r1.y4, r2)
        || edges_intersect(r1.x4, r1.x1, r1.y4, r1.y1, r2)
}

// R: grid/src/util.c:textRect
#[allow(clippy::too_many_arguments)]
pub(crate) fn text_rect(
    cx: &mut Cx,
    x: f64,
    y: f64,
    text: Root<'_>,
    i: usize,
    gc: &RGeGcontext,
    xadj: f64,
    yadj: f64,
    rot: f64,
    dd: *mut GEDevDesc,
) -> RResult<LRect> {
    let (mut w, mut h) = {
        let is_expr = text.bind(cx).sexptype() == EXPRSXP;
        if is_expr {
            let expr = {
                let r = text.bind(cx);
                let v = r.as_vector::<Ref<'_>>().unwrap();
                v.get(i % v.len()).sexp()
            };
            // SAFETY: `expr` is a live element of rooted `text`.
            unsafe { cx.hand_to_c(expr) };
            let gc_ptr: *const RGeGcontext = gc;
            with_c_device_roots(cx, &[text], move || {
                // SAFETY: live GEDevDesc, RGeGcontext, and Sexp (pinned via `hand_to_c`).
                unsafe {
                    let ww = fromDeviceWidth(GEExpressionWidth(expr, gc_ptr, dd), GE_INCHES, dd);
                    let hh = fromDeviceHeight(GEExpressionHeight(expr, gc_ptr, dd), GE_INCHES, dd);
                    (ww, hh)
                }
            })?
        } else {
            let (cstr, enc) = {
                let r = text.bind(cx);
                let v = r.as_vector::<Char<'_>>().unwrap();
                let ch = v.get(i % v.len());
                let enc = if gc.fontface == 5 {
                    5 // CE_SYMBOL (Rinternals.h)
                } else {
                    match ch.enc() {
                        Encoding::Utf8 => 1,
                        Encoding::Latin1 => 2,
                        Encoding::Bytes => 3,
                        Encoding::Native => 0,
                    }
                };
                let cstr = CString::new(ch.bytes()).unwrap_or_else(|_| CString::new("").unwrap());
                (cstr, enc)
            };
            let cptr = cstr.as_ptr();
            let gc_ptr: *const RGeGcontext = gc;
            with_c_device(cx, move || {
                // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
                unsafe {
                    let ww = fromDeviceWidth(GEStrWidth(cptr, enc, gc_ptr, dd), GE_INCHES, dd);
                    let hh = fromDeviceHeight(GEStrHeight(cptr, enc, gc_ptr, dd), GE_INCHES, dd);
                    (ww, hh)
                }
            })?
        }
    };
    if !w.is_finite() || !h.is_finite() {
        if !w.is_finite() {
            w = 0.0;
        }
        if !h.is_finite() {
            h = 0.0;
        }
        cx.warning("Unable to calculate text width/height (using zero)")?;
    }
    let (bl, br, tr, tl) = if w >= 0.0 {
        if h >= 0.0 {
            (location(0.0, 0.0), location(w, 0.0), location(w, h), location(0.0, h))
        } else {
            (location(0.0, h), location(w, h), location(w, 0.0), location(0.0, 0.0))
        }
    } else if h >= 0.0 {
        (location(w, 0.0), location(0.0, 0.0), location(0.0, h), location(w, h))
    } else {
        (location(w, h), location(0.0, h), location(0.0, 0.0), location(w, 0.0))
    };
    let this_just = translation(-xadj * w, -yadj * h);
    let this_loc = translation(x, y);
    let this_rot = if rot != 0.0 { rotation(rot) } else { identity() };
    let temp = multiply(&this_just, &this_rot);
    let transform = multiply(&temp, &this_loc);
    let tbl = trans(bl, &transform);
    let tbr = trans(br, &transform);
    let ttr = trans(tr, &transform);
    let ttl = trans(tl, &transform);
    Ok(make_rect(
        location_x(tbl),
        location_x(tbr),
        location_x(ttr),
        location_x(ttl),
        location_y(tbl),
        location_y(tbr),
        location_y(ttr),
        location_y(ttl),
    ))
}

// ---- R object helpers shared across grid modules ----

/// `getListElement(list, str)` (R: `grid/src/util.c:getListElement`).
pub(crate) fn get_list_element<'g>(cx: &'g Cx, list: Root<'_>, name: &[u8]) -> Ref<'g> {
    let r = list.bind(cx);
    let Some(v) = r.as_vector::<Ref<'g>>() else {
        return cx.nil();
    };
    let Some(nms) = robigo_rtbuiltins::attrib::names(r).and_then(|n| n.as_vector::<Char<'g>>()) else {
        return cx.nil();
    };
    for i in 0..v.len().min(nms.len()) {
        if nms.get(i).bytes() == name {
            return v.get(i);
        }
    }
    cx.nil()
}

/// `setListElement(list, str, value)` (R: `grid/src/util.c:setListElement`).
pub(crate) fn set_list_element(cx: &mut Cx, list: Root<'_>, name: &[u8], value: Root<'_>) {
    let idx = {
        let r = list.bind(cx);
        let Some(v) = r.as_vector::<Ref<'_>>() else {
            return;
        };
        let Some(nms) = robigo_rtbuiltins::attrib::names(r).and_then(|n| n.as_vector::<Char<'_>>()) else {
            return;
        };
        (0..v.len().min(nms.len())).find(|&i| nms.get(i).bytes() == name)
    };
    if let Some(i) = idx {
        let _ = cx.set_vector_elt_shared(list, i, value);
    }
}

/// `numeric(x, index)` (R: `grid/src/util.c:numeric`).
pub(crate) fn numeric(cx: &Cx, x: Root<'_>, index: isize) -> f64 {
    if index < 0 {
        return robigo_heap::NA_REAL;
    }
    let idx = index as usize;
    let r = x.bind(cx);
    if let Some(rv) = r.as_vector::<f64>()
        && rv.len() > idx
    {
        return rv.get(idx);
    }
    if let Some(iv) = r.as_vector::<i32>()
        && iv.len() > idx
    {
        let v = iv.get(idx);
        return if v == robigo_heap::NA_INTEGER { robigo_heap::NA_REAL } else { v as f64 };
    }
    if let Some(lv) = r.as_vector::<Lgl>()
        && lv.len() > idx
    {
        let v = lv.get(idx).0;
        return if v == robigo_heap::NA_LOGICAL { robigo_heap::NA_REAL } else { v as f64 };
    }
    robigo_heap::NA_REAL
}

/// Convert `bytes` to a `CString`, truncating at the first embedded NUL byte to
/// match GNU R's C string semantics.
pub(crate) fn cstr_trunc_nul(bytes: &[u8]) -> CString {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).unwrap_or_else(|_| CString::new("").unwrap())
}

/// Read `VECTOR_ELT(v, idx)` rooted in `s`.
pub(crate) fn vec_elt<'s>(cx: &Cx, s: Scope<'s>, v: Root<'_>, idx: usize) -> Root<'s> {
    let elt = v.bind(cx).as_vector::<Ref<'_>>().map_or_else(|| cx.nil(), |vec| vec.get(idx));
    s.root(cx, elt)
}

/// Set `VECTOR_ELT(v, idx) = val`.
pub(crate) fn set_vec_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: Root<'_>) {
    let _ = cx.set_vector_elt_shared(v, idx, val);
}

/// Set `REAL(v)[idx] = val`.
pub(crate) fn set_real_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: f64) {
    let _ = cx.set_plain_shared(v, idx, val);
}

/// Set `INTEGER(v)[idx] = val`.
pub(crate) fn set_int_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: i32) {
    let _ = cx.set_plain_shared(v, idx, val);
}

/// Set `LOGICAL(v)[idx] = val`.
pub(crate) fn set_lgl_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: i32) {
    let _ = cx.set_plain_shared(v, idx, Lgl(val));
}

/// Length of an R vector/list/expression/character, or 0 for NULL.
pub(crate) fn r_len(cx: &Cx, x: Root<'_>) -> usize {
    let r = x.bind(cx);
    if r.sexptype() == NILSXP {
        return 0;
    }
    r.len().unwrap_or(0)
}

/// Whether `x` inherits class `cls`.
#[inline]
pub(crate) fn inherits(cx: &Cx, x: Root<'_>, cls: &[u8]) -> bool {
    robigo_rtbuiltins::attrib::inherits(x.bind(cx), cls)
}

/// The shared logical `ScalarLogical(v)` returns (`R_TrueValue`,
/// `R_FalseValue`).
pub(crate) fn shared_logical<'s>(cx: &mut Cx, s: Scope<'s>, v: bool) -> RResult<Root<'s>> {
    Ok(s.root(cx, cx.logical_value(v as i32)))
}

/// A new scalar logical (`allocVector(LGLSXP, 1)`, its element `v`).
pub(crate) fn scalar_logical<'s>(cx: &mut Cx, s: Scope<'s>, v: bool) -> RResult<Root<'s>> {
    let val = Lgl(if v { 1 } else { 0 });
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[val])?.finish().into())))
}

/// Allocate a scalar integer (`ScalarInteger(v)`).
pub(crate) fn scalar_int<'s>(cx: &mut Cx, s: Scope<'s>, v: i32) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into())))
}

/// Allocate a scalar real (`ScalarReal(v)`).
pub(crate) fn scalar_real<'s>(cx: &mut Cx, s: Scope<'s>, v: f64) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into())))
}

/// Allocate a scalar string (`mkString(v)`).
pub(crate) fn mk_string<'s>(cx: &mut Cx, s: Scope<'s>, bytes: &[u8]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(bytes, Encoding::Native)))
}

/// Allocate a `VECSXP` of length `n` (initialized to `R_NilValue`).
pub(crate) fn alloc_list_vec<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into())))
}

/// Allocate a `REALSXP` of length `n` (initialized to 0.0).
pub(crate) fn alloc_real<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<f64>(n)?.finish().into())))
}

/// Allocate an `INTSXP` of length `n` (initialized to 0).
pub(crate) fn alloc_int<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<i32>(n)?.finish().into())))
}

/// Allocate a `STRSXP` of length `n`.
pub(crate) fn alloc_str<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Char<'_>>(n)?.finish().into())))
}

/// Set element `i` of a `STRSXP` to a `CHARSXP` built from `bytes`.
pub(crate) fn set_str_elt(cx: &mut Cx, s: Scope<'_>, v: Root<'_>, i: usize, bytes: &[u8]) -> RResult<()> {
    let ch = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(bytes, Encoding::Native)?.into())))?;
    cx.unique_list(v)?.set(i, ch);
    Ok(())
}

/// Duplicate an R object (if duplicable) rooted in `s`.
pub(crate) fn duplicate_root<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let t = x.bind(cx).sexptype();
    let dup = matches!(
        t,
        LISTSXP | LANGSXP | DOTSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP
    );
    if !dup {
        return Ok(s.root(cx, x.bind(cx)));
    }
    let o = s.out(cx);
    let r = o.root();
    cx.duplicate(x, o)?;
    Ok(r)
}

/// Look up a function by name in `R_gridEvalEnv` and evaluate `fn(args...)` in `R_gridEvalEnv`.
pub(crate) fn call_grid_fn<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8], args: &[Root<'_>]) -> RResult<Root<'s>> {
    let env = grid_eval_env(cx, s)?;
    let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
    // Build `call(sym, args...)` and evaluate in `R_gridEvalEnv`
    let mut tail = s.root(cx, cx.nil());
    for &a in args.iter().rev() {
        tail = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(a.bind(cx), tail.bind(cx))))?;
    }
    let call = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lcons(sym.bind(cx), tail.bind(cx))))?;
    let o = s.out(cx);
    let res = o.root();
    robigo_rt::eval(cx, call, env, o)?;
    Ok(res)
}

/// Read integer element 0 (or `default` if not integer/empty).
#[inline]
pub(crate) fn int0(cx: &Cx, x: Root<'_>) -> i32 {
    x.bind(cx).as_vector::<i32>().map_or(0, |v| if v.is_empty() { 0 } else { v.get(0) })
}

/// Read logical element 0 as bool.
#[inline]
pub(crate) fn lgl0(cx: &Cx, x: Root<'_>) -> bool {
    x.bind(cx).as_vector::<Lgl>().is_some_and(|v| !v.is_empty() && v.get(0).0 != 0)
}

/// Read real element 0.
#[inline]
pub(crate) fn real0(cx: &Cx, x: Root<'_>) -> f64 {
    x.bind(cx).as_vector::<f64>().map_or(0.0, |v| if v.is_empty() { 0.0 } else { v.get(0) })
}

/// Read `R_getVar(install(name), R_gridEvalEnv, TRUE)` rooted in `s`.
pub(crate) fn get_grid_var<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
    let env = grid_eval_env(cx, s)?;
    let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
    let o = s.out(cx);
    let val = o.root();
    cx.find_var(sym, env, o)?;
    if val.bind(cx).sexptype() == PROMSXP {
        let p = s.root(cx, val.bind(cx));
        let o2 = s.out(cx);
        let r2 = o2.root();
        cx.eval_promise(p, o2)?;
        return Ok(r2);
    }
    Ok(val)
}

/// Get `c_int` from a scalar logical or integer.
#[inline]
pub(crate) fn as_logical_scalar(cx: &Cx, x: Root<'_>) -> c_int {
    robigo_rtbuiltins::util::as_logical(cx, x.bind(cx))
}

/// `isString(x)`
#[inline]
pub(crate) fn is_string(cx: &Cx, x: Root<'_>) -> bool {
    x.bind(cx).sexptype() == STRSXP
}

/// `isNull(x)`
#[inline]
pub(crate) fn is_null(cx: &Cx, x: Root<'_>) -> bool {
    x.bind(cx).sexptype() == NILSXP
}

/// `setAttrib(x, R_ClassSymbol, mkString(cls))`
pub(crate) fn set_class(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, cls: &[u8]) -> RResult<()> {
    let c = mk_string(cx, s, cls)?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"class", c)
}

/// `setAttrib(x, R_NamesSymbol, names)`
pub(crate) fn set_names(cx: &mut Cx, x: Root<'_>, names: Root<'_>) -> RResult<()> {
    robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"names", names)
}

/// Run a closure that invokes C graphics-engine / device callbacks (`GENewPage`,
/// `GERect`, `GEStrWidth`, `dev->release_pattern`, etc.) through `Cx::call_native6`,
/// yielding `Cx` so C device code (e.g. `grDevices.so`'s PDF driver) can re-enter
/// `R_TempDir`, `Rf_warning`, `Rf_error`, `R_alloc`, etc. safely and any `Rf_error`
/// unwinds cleanly as `Err(RError)`.
///
/// Any `Root`s whose raw `Sexp`s are passed into C MUST be listed in `roots` so
/// `Cx::hand_to_c` pins them under moving GC.
#[allow(unsafe_code)]
pub(crate) fn with_c_device_roots<R: Copy, F: FnOnce() -> R>(cx: &mut Cx, roots: &[Root<'_>], f: F) -> RResult<R> {
    const {
        assert!(!std::mem::needs_drop::<F>(), "with_c_device closure must not require Drop across longjmp");
    }
    struct State<F, R> {
        f: Option<F>,
        out: Option<R>,
    }
    unsafe extern "C" fn trampoline<F: FnOnce() -> R, R>(p: *mut c_void) -> usize {
        // SAFETY: `p` points to our stack-pinned `State<F, R>` for the duration of `call_native6`.
        let st = unsafe { &mut *p.cast::<State<F, R>>() };
        if let Some(f) = st.f.take() {
            st.out = Some(f());
        }
        0
    }
    for &r in roots {
        let sx = r.bind(cx).sexp();
        // SAFETY: `r` is a live root of this isolate.
        unsafe { cx.hand_to_c(sx) };
    }
    let mut state = State { f: Some(f), out: None };
    // SAFETY: `trampoline` takes 1 pointer arg and returns a word; `call_native6` yields `Cx`
    // and installs a `setjmp` landing pad so C callbacks can re-enter R APIs or `Rf_error`.
    unsafe {
        cx.call_native6(
            trampoline::<F, R> as *const c_void,
            [(&raw mut state) as usize, 0, 0, 0, 0, 0],
            0,
            robigo_rtcore::Ret6::Word,
        )?;
    }
    Ok(state.out.expect("with_c_device trampoline ran"))
}

/// Convenience wrapper for `with_c_device_roots` when no `Sexp`s are passed into C.
pub(crate) fn with_c_device<R: Copy, F: FnOnce() -> R>(cx: &mut Cx, f: F) -> RResult<R> {
    with_c_device_roots(cx, &[], f)
}

#[allow(unsafe_code)]
pub(crate) fn ge_mode(cx: &mut Cx, mode: c_int, dd: *mut GEDevDesc) -> RResult<()> {
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc.
        unsafe { GEMode(mode, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_set_clip(cx: &mut Cx, x1: f64, y1: f64, x2: f64, y2: f64, dd: *mut GEDevDesc) -> RResult<()> {
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc.
        unsafe { GESetClip(x1, y1, x2, y2, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_line(
    cx: &mut Cx,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc and RGeGcontext.
        unsafe { GELine(x1, y1, x2, y2, gc_ptr, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_polyline(
    cx: &mut Cx,
    x: &mut [f64],
    y: &mut [f64],
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let n = x.len().min(y.len()) as c_int;
    let xp = x.as_mut_ptr();
    let yp = y.as_mut_ptr();
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and valid coordinate buffers.
        unsafe { GEPolyline(n, xp, yp, gc_ptr, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_polygon(
    cx: &mut Cx,
    x: &mut [f64],
    y: &mut [f64],
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let n = x.len().min(y.len()) as c_int;
    let xp = x.as_mut_ptr();
    let yp = y.as_mut_ptr();
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and valid coordinate buffers.
        unsafe { GEPolygon(n, xp, yp, gc_ptr, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_circle(cx: &mut Cx, x: f64, y: f64, r: f64, gc: &RGeGcontext, dd: *mut GEDevDesc) -> RResult<()> {
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc and RGeGcontext.
        unsafe { GECircle(x, y, r, gc_ptr, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_rect(
    cx: &mut Cx,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc and RGeGcontext.
        unsafe { GERect(x0, y0, x1, y1, gc_ptr, dd) };
    })
}

#[allow(unsafe_code, clippy::too_many_arguments)]
pub(crate) fn ge_text(
    cx: &mut Cx,
    x: f64,
    y: f64,
    str_ptr: *const c_char,
    enc: c_int,
    xc: f64,
    yc: f64,
    rot: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
        unsafe { GEText(x, y, str_ptr, enc, xc, yc, rot, gc_ptr, dd) };
    })
}

#[allow(unsafe_code, clippy::too_many_arguments)]
pub(crate) fn ge_math_text(
    cx: &mut Cx,
    x: f64,
    y: f64,
    expr_r: Root<'_>,
    xc: f64,
    yc: f64,
    rot: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let expr = expr_r.bind(cx).sexp();
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device_roots(cx, &[expr_r], move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and pinned Sexp.
        unsafe { GEMathText(x, y, expr, xc, yc, rot, gc_ptr, dd) };
    })
}

#[allow(unsafe_code, clippy::too_many_arguments)]
pub(crate) fn ge_path(
    cx: &mut Cx,
    x: &mut [f64],
    y: &mut [f64],
    npoly: c_int,
    nper: &mut [c_int],
    winding: c_int,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let xp = x.as_mut_ptr();
    let yp = y.as_mut_ptr();
    let np = nper.as_mut_ptr();
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and valid buffers.
        unsafe { GEPath(xp, yp, npoly, np, winding, gc_ptr, dd) };
    })
}

#[allow(unsafe_code, clippy::too_many_arguments)]
pub(crate) fn ge_raster(
    cx: &mut Cx,
    img: &mut [c_uint],
    w: c_int,
    h: c_int,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    rot: f64,
    interp: c_int,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let ip = img.as_mut_ptr();
    let gc_ptr: *const RGeGcontext = gc;
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc, RGeGcontext, and valid image buffer.
        unsafe { GERaster(ip, w, h, x, y, rw, rh, rot, interp, gc_ptr, dd) };
    })
}

#[allow(unsafe_code)]
pub(crate) fn ge_cap(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<Sexp> {
    with_c_device(cx, move || {
        // SAFETY: live GEDevDesc.
        unsafe { GECap(dd) }
    })
}
