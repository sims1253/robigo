//! Environment, binding, dots, namespace, closure, and R 4.6 resizable-vector
//! exports (`envir.c`, `dstruct.c`, `memory.c`).

use crate::entry;
use crate::memory::{alloc, safepoint};
use robigo_rtcore::types::*;
use robigo_rtcore::{BindingType, Char, Cx, Global, RResult, RSym, Ref, Root, Scope, Sexp};
use std::ffi::{CStr, c_char, c_int, c_uint};

/// Preserved `"base"` scalar for `R_NamespaceEnvSpec(R_BaseNamespace)`
/// (`envir.c:R_BaseNamespaceName`).
#[derive(robigo_rtcore::Persist)]
struct BaseNsName(Global);
robigo_rtcore::impl_persist_ext!(BaseNsName, "rtapi::BaseNsName");

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(bn) = restored.take_tagged::<BaseNsName>()? {
        cx.set_ext(bn);
    } else {
        install(cx);
    }
    Ok(())
}

/// Pre-initialize `R_BaseNamespaceName` for `R_NamespaceEnvSpec`.
#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    if let Some(g) = crate::alloc_immutable_char1_global(cx, b"base") {
        cx.set_ext(BaseNsName(g));
    }
}

/// Non-R-allocating binding count of an environment (`envir.c:Rf_envlength`).
pub(crate) fn env_len(cx: &Cx, r: Ref<'_>) -> usize {
    match r.view() {
        robigo_rtcore::View::Env(e) => cx.frame_bindings(e, true).map_or(0, |b| b.len()),
        _ => 0,
    }
}

/// Whether `x` is a resizable vector (R 4.6.2 `memory.c:R_isResizable`).
fn is_resizable(x: Ref<'_>) -> bool {
    robigo_rtbuiltins::attrib::is_vector(x)
        && !x.is_altrep()
        && x.is_growable()
        && x.truelength() != 0
        && x.len().is_some_and(|n| n <= x.truelength())
}

/// Clear/initialize pointer elements `from..to` when shrinking or growing a
/// resizable vector (`R_BlankString` for `STRSXP`, `R_NilValue` for
/// `VECSXP`/`EXPRSXP`).
// R: memory.c:clear_elements
fn reset_pointer_elements(cx: &Cx, x: Sexp, from: usize, to: usize) {
    // SAFETY: `x` is a live standard vector with capacity >= `to`.
    unsafe {
        match x.typ() {
            STRSXP => {
                let blank = cx.blank_string().as_ref().sexp();
                let data = x.std_data().cast::<Sexp>();
                for i in from..to {
                    x.store(data.add(i), blank);
                }
            }
            VECSXP | EXPRSXP => {
                let nil = cx.nil().sexp();
                let data = x.std_data().cast::<Sexp>();
                for i in from..to {
                    x.store(data.add(i), nil);
                }
            }
            _ => {}
        }
    }
}

/// Count elements of a `...` binding (`R_MissingArg` -> 0, `DOTSXP` -> length).
fn dots_len(v: Ref<'_>) -> usize {
    if v.sexptype() != DOTSXP {
        return 0;
    }
    std::iter::successors(v.as_cons(), |c| c.cdr().as_cons()).count()
}

/// Check formals for `R_mkClosure` (`eval.c:CheckFormals`).
fn check_formals(cx: &mut Cx, formals: Root<'_>) -> RResult<()> {
    let r = formals.bind(cx);
    if r.sexptype() == NILSXP {
        return Ok(());
    }
    if r.sexptype() != LISTSXP {
        return Err(cx.error("invalid formal argument list for \"R_mkClosure\""));
    }
    let mut cur = r.as_cons();
    while let Some(c) = cur {
        if c.tag().sexptype() != SYMSXP {
            return Err(cx.error("invalid formal argument list for \"R_mkClosure\""));
        }
        cur = c.cdr().as_cons();
    }
    Ok(())
}

/// Lookup the `"name"` attribute of a package environment (a non-empty `STRSXP`
/// whose first element starts with `"package:"`), or `None` if `rho` is not one.
// R: envir.c:R_IsPackageEnv, R_PackageEnvName
fn package_env_name(cx: &mut Cx, s: Scope<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    let r = rho.bind(cx);
    if r.sexptype() != ENVSXP {
        return Ok(None);
    }
    let Some(name) = robigo_rtbuiltins::attrib::get_value(r, b"name") else {
        return Ok(None);
    };
    if let Some(sv) = name.as_vector::<Char<'_>>() {
        if sv.is_empty() {
            return Ok(None);
        }
        let s0 = sv.get(0);
        return Ok((s0 != cx.na_string() && s0.bytes().starts_with(b"package:")).then(|| name.sexp()));
    }
    if name.sexptype() == STRSXP && name.is_altrep() {
        let name_r = s.root(cx, name);
        if cx.altrep_length(name_r)? == 0 {
            return Ok(None);
        }
        let elt = cx.altstring_elt(name_r, 0)?;
        // SAFETY: `elt` is a live CHARSXP returned by `altstring_elt` of this isolate.
        let s0 = unsafe { Ref::from_sexp(elt, cx) };
        let ok = s0.as_char().is_some_and(|c| c != cx.na_string() && c.bytes().starts_with(b"package:"));
        return Ok(ok.then(|| name_r.bind(cx).sexp()));
    }
    Ok(None)
}

/// Lookup the non-empty `STRSXP` `spec` of a non-base namespace environment,
/// or `None` if `rho` is not a valid namespace environment.
// R: envir.c:R_IsNamespaceEnv, R_NamespaceEnvSpec
fn ns_env_spec(cx: &mut Cx, s: Scope<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    let r = rho.bind(cx);
    if r.sexptype() != ENVSXP {
        return Ok(None);
    }
    if r == cx.base_namespace() {
        return Ok(cx.ext::<BaseNsName>().map(|b| b.0.bind(cx).sexp()));
    }
    let ns_sym = s.root(cx, cx.sym(RSym::NamespaceEnv));
    let o = s.out(cx);
    let info = o.root();
    cx.find_var_in_frame3(rho, ns_sym, false, o)?;
    if info.bind(cx).sexptype() != ENVSXP {
        return Ok(None);
    }
    let spec_sym = s.root(cx, cx.sym(RSym::Spec));
    let o2 = s.out(cx);
    let spec = o2.root();
    cx.find_var_in_frame3(info, spec_sym, false, o2)?;
    let sr = spec.bind(cx);
    if sr != cx.unbound() && sr.sexptype() == STRSXP && sr.len().is_some_and(|n| n > 0) {
        Ok(Some(sr.sexp()))
    } else {
        Ok(None)
    }
}

crate::entry_internal! {
    // ---- an environment's cell fields, as C reads them ---------------------

    /// `CAR(env)`: GNU R keeps an environment's FRAME in its CAR, and C
    /// code walks it (nanonext's `nano_findVarInFrame`). A snapshot of the
    /// bindings (`Cx::frame_snapshot`): R_NilValue for a hashed
    /// environment, as GNU R's.
    // R: memory.c:CAR (an ENVSXP's frame field)
    [1] fn robigo_rtapi_env_frame(env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.frame_snapshot(env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `SETCDR(env, enclos)`: an environment's CDR is its ENCLOS (nanonext's
    /// `NANO_SET_ENCLOS`).
    // R: memory.c:SETCDR (an ENVSXP's enclos field)
    [2] fn robigo_rtapi_env_set_enclos(env: Sexp, enclos: Sexp) -> () => |cx, _s| {
        if !matches!(enclos.bind(cx).sexptype(), ENVSXP | NILSXP) {
            return Err(crate::errors::not_yet(cx, "SETCDR of an environment to a value that is not an environment"));
        }
        cx.set_enclos(env, enclos);
        Ok(())
    }
}

entry! {
    // ---- R 4.6 resizable vectors (memory.c) --------------------------------

    /// `R_allocResizableVector(type, maxlen)`.
    // R: memory.c:R_allocResizableVector
    [2] fn R_allocResizableVector(t: c_uint, maxlen: isize) -> Sexp => |cx, s| {
        let t8 = u8::try_from(t).unwrap_or(u8::MAX);
        if !matches!(t8, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | EXPRSXP | VECSXP | RAWSXP) {
            let name = robigo_rtbuiltins::util::sexptype2char(t8);
            return Err(cx.error(&format!("cannot make a resizable vector of type '{name}'")));
        }
        let val = crate::memory::alloc_vector(cx, s, t, maxlen)?;
        // SAFETY: `val` is a fresh standard vector of length `maxlen`.
        unsafe {
            val.set_truelen(maxlen);
            val.set_gp(val.gp() | robigo_heap::gp::vector::GROWABLE);
        }
        Ok(val)
    }

    /// `R_duplicateAsResizable(x)`.
    // R: memory.c:R_duplicateAsResizable
    [1] fn R_duplicateAsResizable(x: Sexp) -> Sexp => |cx, s| {
        let r = x.bind(cx);
        if r.is_altrep() {
            return Err(cx.error("ALTREP objects cannot be made resizable"));
        }
        if !robigo_rtbuiltins::attrib::is_vector(r) {
            return Err(cx.error("cannot make non-vector objects resizable"));
        }
        safepoint(cx)?;
        let o = s.out(cx);
        let dup = o.root();
        cx.duplicate(x, o)?;
        let val = dup.bind(cx).sexp();
        let len = dup.bind(cx).len().unwrap_or(0) as isize;
        // SAFETY: `val` is a fresh standard vector of length `len`.
        unsafe {
            val.set_truelen(len);
            val.set_gp(val.gp() | robigo_heap::gp::vector::GROWABLE);
        }
        Ok(val)
    }

    /// `R_resizeVector(x, newlen)`.
    // R: memory.c:R_resizeVector
    [2] fn R_resizeVector(x: Sexp, newlen: isize) -> () => |cx, s| {
        if newlen < 0 {
            return Err(cx.error("invalid negative 'newlen'"));
        }
        let cur_len = x.bind(cx).len().unwrap_or(0) as isize;
        if newlen == cur_len {
            return Ok(());
        }
        if !is_resizable(x.bind(cx)) {
            return Err(cx.error("not a resizable vector"));
        }
        let truelen = x.bind(cx).truelength() as isize;
        if newlen > truelen {
            return Err(cx.error("'newlen' is too large"));
        }
        if x.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) {
            let nil = s.root(cx, cx.nil());
            if robigo_rtbuiltins::attrib::get_value(x.bind(cx), b"dim").is_some() {
                robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"dim", nil)?;
            }
            if robigo_rtbuiltins::attrib::get_value(x.bind(cx), b"dimnames").is_some() {
                robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"dimnames", nil)?;
            }
            if robigo_rtbuiltins::attrib::get_value(x.bind(cx), b"names").is_some() {
                robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"names", nil)?;
            }
        }
        if newlen < cur_len {
            reset_pointer_elements(cx, x.bind(cx).sexp(), newlen as usize, cur_len as usize);
        } else {
            reset_pointer_elements(cx, x.bind(cx).sexp(), cur_len as usize, newlen as usize);
        }
        // SAFETY: `x` is a resizable standard vector and `0 <= newlen <= truelength`.
        unsafe { x.bind(cx).sexp().set_std_len(newlen) };
        Ok(())
    }

    // ---- R 4.6 binding types & environment bindings (envir.c) --------------

    /// `R_GetBindingType(sym, env)`.
    // R: envir.c:R_GetBindingType
    [2] fn R_GetBindingType(sym: Sexp, env: Sexp) -> c_int => |cx, _s| {
        let bt = cx.binding_type(sym, env)?;
        Ok(match bt {
            BindingType::Unbound => 0,
            BindingType::Value => 1,
            BindingType::Missing => 2,
            BindingType::Delayed => 3,
            BindingType::Forced => 4,
            BindingType::Active => 5,
        })
    }

    /// `R_MakeDelayedBinding(sym, expr, evalEnv, env)`.
    // R: envir.c:R_MakeDelayedBinding
    [4] fn R_MakeDelayedBinding(sym: Sexp, expr: Sexp, eval_env: Sexp, env: Sexp) -> () => |cx, s| {
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error("not a symbol"));
        }
        if env.bind(cx).sexptype() != ENVSXP || eval_env.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("not an environment"));
        }
        safepoint(cx)?;
        let o = s.out(cx);
        let p = o.root();
        cx.build(o, |cx| cx.mk_promise(expr.bind(cx), eval_env.bind(cx)))?;
        cx.define_var(sym, p, env)
    }

    /// `R_MakeForcedBinding(sym, expr, value, env)`.
    // R: envir.c:R_MakeForcedBinding
    [4] fn R_MakeForcedBinding(sym: Sexp, expr: Sexp, value: Sexp, env: Sexp) -> () => |cx, s| {
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error("not a symbol"));
        }
        if env.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("not an environment"));
        }
        safepoint(cx)?;
        let o = s.out(cx);
        let p = o.root();
        cx.build(o, |cx| {
            // SAFETY: rooted objects of this isolate; forced PROMSXP has
            // car = value, cdr = expr, tag = R_NilValue (memory.c:R_mkEVPROMISE).
            let x = unsafe { cx.alloc_node_raw(PROMSXP, value.bind(cx).sexp(), expr.bind(cx).sexp(), cx.nil().sexp()) }?;
            // SAFETY: fresh node of this isolate.
            Ok(unsafe { Ref::from_sexp(x, cx) })
        })?;
        cx.define_var(sym, p, env)
    }

    /// `R_MakeMissingBinding(sym, env)`.
    // R: envir.c:R_MakeMissingBinding
    [2] fn R_MakeMissingBinding(sym: Sexp, env: Sexp) -> () => |cx, s| {
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error("not a symbol"));
        }
        if env.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("not an environment"));
        }
        if !cx.exists_var_in_frame(env, sym)? {
            safepoint(cx)?;
        }
        let missing = s.root(cx, cx.missing_arg());
        cx.define_var(sym, missing, env)
    }

    /// `R_MakeActiveBinding(sym, fun, env)`: only allocates when creating a
    /// new binding in `env` (updating an existing active binding allocates
    /// nothing, L8).
    // R: envir.c:R_MakeActiveBinding
    [3] fn R_MakeActiveBinding(sym: Sexp, fun: Sexp, env: Sexp) -> () => |cx, _s| {
        if env.bind(cx).sexptype() == ENVSXP && sym.bind(cx).sexptype() == SYMSXP && !cx.exists_var_in_frame(env, sym)? {
            safepoint(cx)?;
        }
        cx.make_active_binding(sym, fun, env)
    }

    /// `R_ActiveBindingFunction(sym, env)`.
    // R: envir.c:R_ActiveBindingFunction
    [2] fn R_ActiveBindingFunction(sym: Sexp, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.active_binding_function(sym, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_DelayedBindingExpression(sym, env)`.
    // R: envir.c:R_DelayedBindingExpression
    [2] fn R_DelayedBindingExpression(sym: Sexp, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::delayed_binding_expr(cx, sym, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_DelayedBindingEnvironment(sym, env)`.
    // R: envir.c:R_DelayedBindingEnvironment
    [2] fn R_DelayedBindingEnvironment(sym: Sexp, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::delayed_binding_env(cx, sym, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_ForcedBindingExpression(sym, env)`.
    // R: envir.c:R_ForcedBindingExpression
    [2] fn R_ForcedBindingExpression(sym: Sexp, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::forced_binding_expr(cx, sym, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_BindingIsActive(sym, env)`.
    // R: envir.c:R_BindingIsActive
    [2] fn R_BindingIsActive(sym: Sexp, env: Sexp) -> c_int => |cx, _s| {
        Ok(cx.binding_is_active(sym, env)? as c_int)
    }

    /// `R_BindingIsLocked(sym, env)`.
    // R: envir.c:R_BindingIsLocked
    [2] fn R_BindingIsLocked(sym: Sexp, env: Sexp) -> c_int => |cx, _s| {
        Ok(cx.binding_is_locked(sym, env)? as c_int)
    }

    /// `R_LockBinding(sym, env)`.
    // R: envir.c:R_LockBinding
    [2] fn R_LockBinding(sym: Sexp, env: Sexp) -> () => |cx, _s| {
        cx.lock_binding(sym, env)
    }

    /// `R_unLockBinding(sym, env)`.
    // R: envir.c:R_unLockBinding
    [2] fn R_unLockBinding(sym: Sexp, env: Sexp) -> () => |cx, _s| {
        cx.unlock_binding(sym, env)
    }

    /// `R_LockEnvironment(env, bindings)`.
    // R: envir.c:R_LockEnvironment
    [2] fn R_LockEnvironment(env: Sexp, bindings: c_int) -> () => |cx, _s| {
        cx.lock_environment(env, bindings != 0)
    }

    /// `R_EnvironmentIsLocked(env)`.
    // R: envir.c:R_EnvironmentIsLocked
    [1] fn R_EnvironmentIsLocked(env: Sexp) -> c_int => |cx, _s| {
        Ok(cx.environment_is_locked(env)? as c_int)
    }

    /// `R_existsVarInFrame(rho, sym)`.
    // R: envir.c:R_existsVarInFrame
    [2] fn R_existsVarInFrame(rho: Sexp, sym: Sexp) -> c_int => |cx, _s| {
        Ok(cx.exists_var_in_frame(rho, sym)? as c_int)
    }

    /// `R_removeVarFromFrame(sym, env)`.
    // R: envir.c:R_removeVarFromFrame
    [2] fn R_removeVarFromFrame(sym: Sexp, env: Sexp) -> () => |cx, _s| {
        cx.remove_var_from_frame(sym, env)
    }

    /// `Rf_findFun(symbol, rho)`.
    // R: envir.c:findFun
    [2] fn Rf_findFun(sym: Sexp, rho: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.find_fun3(sym, rho, None, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rf_envlength(rho)`: `int` binding count without R allocation.
    // R: envir.c:Rf_envlength
    [1] fn Rf_envlength(rho: Sexp) -> c_int => |cx, _s| {
        let r = rho.bind(cx);
        if r.sexptype() != ENVSXP {
            return Err(cx.error("argument is not an environment"));
        }
        Ok(env_len(cx, r) as c_int)
    }

    /// `Rf_envxlength(rho)`: `R_xlen_t` length of an environment.
    // R: envir.c:envxlength
    [1] fn Rf_envxlength(rho: Sexp) -> isize => |cx, _s| {
        let r = rho.bind(cx);
        if r.sexptype() != ENVSXP {
            return Err(cx.error("argument is not an environment"));
        }
        Ok(env_len(cx, r) as isize)
    }

    // ---- R 4.6 dots API (envir.c) ------------------------------------------

    /// `R_DotsExist(env)`.
    // R: envir.c:R_DotsExist
    [1] fn R_DotsExist(env: Sexp) -> c_int => |cx, s| {
        let dots = s.root(cx, cx.sym(RSym::Dots));
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(env, dots, true, o)?;
        let vv = v.bind(cx);
        Ok((vv != cx.unbound() && (vv == cx.missing_arg() || vv.sexptype() == DOTSXP)) as c_int)
    }

    /// `R_DotsLength(env)`.
    // R: envir.c:R_DotsLength
    [1] fn R_DotsLength(env: Sexp) -> c_int => |cx, s| {
        let dots = s.root(cx, cx.sym(RSym::Dots));
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(env, dots, true, o)?;
        let vv = v.bind(cx);
        if vv == cx.unbound() {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        }
        Ok(dots_len(vv) as c_int)
    }

    /// `R_DotsNames(env)`.
    // R: envir.c:R_DotsNames
    [1] fn R_DotsNames(env: Sexp) -> Sexp => |cx, s| {
        let dots = s.root(cx, cx.sym(RSym::Dots));
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(env, dots, true, o)?;
        let vv = v.bind(cx);
        if vv == cx.unbound() {
            return Err(cx.error("incorrect context: the current call has no '...' to look in"));
        }
        if vv.sexptype() != DOTSXP {
            return Ok(cx.nil().sexp());
        }
        let has_tag = std::iter::successors(vv.as_cons(), |c| c.cdr().as_cons()).any(|c| c.tag().as_sym().is_some());
        if !has_tag {
            return Ok(cx.nil().sexp());
        }
        alloc(cx, s, |cx| {
            let vv = v.bind(cx);
            let tags: Vec<_> =
                std::iter::successors(vv.as_cons(), |c| c.cdr().as_cons()).map(|c| c.tag().as_sym().map(|y| y.name(cx))).collect();
            let mut out = cx.alloc_vector::<Char<'_>>(tags.len())?;
            for (i, t) in tags.iter().enumerate() {
                if let Some(t) = t {
                    out.set(i, *t);
                }
            }
            Ok(out.finish().into())
        })
    }

    /// `R_DotsElt(i, env)`: 1-based index `i` into `...` in `env`.
    // R: envir.c:R_DotsElt, ddfindInFrame
    [2] fn R_DotsElt(i: c_int, env: Sexp) -> Sexp => |cx, s| {
        if i <= 0 {
            return Err(cx.error(&format!("indexing '...' with non-positive index {i}")));
        }
        let dots = s.root(cx, cx.sym(RSym::Dots));
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(env, dots, true, o)?;
        let vv = v.bind(cx);
        if vv == cx.unbound() {
            return Err(cx.error(&format!("..{i} used in an incorrect context, no ... to look in")));
        }
        if vv.sexptype() != DOTSXP && vv != cx.missing_arg() {
            return Err(cx.error("bad ... value"));
        }
        let n = dots_len(vv);
        if (i as usize) > n {
            let unit = if i == 1 { "element" } else { "elements" };
            return Err(cx.error(&format!("the ... list contains fewer than {i} {unit}")));
        }
        let mut cell = vv.as_cons().unwrap();
        for _ in 1..i {
            cell = cell.cdr().as_cons().unwrap();
        }
        let elt = s.root(cx, cell.car());
        if elt.bind(cx).sexptype() == PROMSXP || elt.bind(cx) == cx.missing_arg() {
            let out = s.out(cx);
            let res = out.root();
            robigo_rt::eval(cx, elt, env, out)?;
            return Ok(res.bind(cx).sexp());
        }
        Ok(elt.bind(cx).sexp())
    }

    /// `R_GetDotType(i, env)`.
    // R: envir.c:R_GetDotType
    [2] fn R_GetDotType(i: c_int, env: Sexp) -> c_int => |cx, _s| {
        Ok(robigo_rtbuiltins::envir::dot_type(cx, i, env)? as c_int)
    }

    /// `R_DotDelayedExpression(i, env)`.
    // R: envir.c:R_DotDelayedExpression
    [2] fn R_DotDelayedExpression(i: c_int, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::dot_delayed_expr(cx, i, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_DotDelayedEnvironment(i, env)`.
    // R: envir.c:R_DotDelayedEnvironment
    [2] fn R_DotDelayedEnvironment(i: c_int, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::dot_delayed_env(cx, i, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_DotForcedExpression(i, env)`.
    // R: envir.c:R_DotForcedExpression
    [2] fn R_DotForcedExpression(i: c_int, env: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::dot_forced_expr(cx, i, env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_envSymbols(env)`.
    // R: envir.c:R_envSymbols
    [1] fn R_envSymbols(env: Sexp) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        cx.env_symbols(env, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_lsInternal3(env, all, sorted)`.
    // R: envir.c:R_lsInternal3
    [3] fn R_lsInternal3(env: Sexp, all: c_int, sorted: c_int) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::envir::ls_internal3(cx, env, all != 0, sorted != 0, None, o)?;
        Ok(r.bind(cx).sexp())
    }

    // ---- Namespaces & closures (envir.c, dstruct.c) ------------------------

    /// `R_IsPackageEnv(rho)`.
    // R: envir.c:R_IsPackageEnv
    [1] fn R_IsPackageEnv(rho: Sexp) -> c_int => |cx, s| {
        Ok(package_env_name(cx, s, rho)?.is_some() as c_int)
    }

    /// `R_PackageEnvName(rho)`.
    // R: envir.c:R_PackageEnvName
    [1] fn R_PackageEnvName(rho: Sexp) -> Sexp => |cx, s| {
        Ok(package_env_name(cx, s, rho)?.unwrap_or_else(|| cx.nil().sexp()))
    }

    /// `R_IsNamespaceEnv(rho)`.
    // R: envir.c:R_IsNamespaceEnv
    [1] fn R_IsNamespaceEnv(rho: Sexp) -> c_int => |cx, s| {
        Ok(ns_env_spec(cx, s, rho)?.is_some() as c_int)
    }

    /// `R_NamespaceEnvSpec(rho)`.
    // R: envir.c:R_NamespaceEnvSpec
    [1] fn R_NamespaceEnvSpec(rho: Sexp) -> Sexp => |cx, s| {
        Ok(ns_env_spec(cx, s, rho)?.unwrap_or_else(|| cx.nil().sexp()))
    }

    /// `R_getRegisteredNamespace(name)`.
    // R: envir.c:R_getRegisteredNamespace
    [1] fn R_getRegisteredNamespace(name: *const c_char) -> Sexp => |cx, s| {
        // SAFETY: C's contract: NUL-terminated string.
        let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
        let sym_sexp = crate::memory::install(cx, s, bytes)?;
        // SAFETY: live symbol of this isolate.
        let sym = s.root(cx, unsafe { Ref::from_sexp(sym_sexp, cx) });
        let reg = s.root(cx, cx.namespace_registry());
        let o = s.out(cx);
        let v = o.root();
        cx.find_var_in_frame3(reg, sym, false, o)?;
        let vr = v.bind(cx);
        Ok(if vr == cx.unbound() { cx.nil().sexp() } else { vr.sexp() })
    }

    /// `R_FindNamespace(info)`: `eval(lang2(install("getNamespace"), info), R_BaseEnv)`.
    // R: envir.c:R_FindNamespace
    [1] fn R_FindNamespace(info: Sexp) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let call_out = s.out(cx);
        let call_r = call_out.root();
        cx.build(call_out, |cx| {
            let f = cx.install(b"getNamespace")?;
            cx.lang2(f.as_ref(), info.bind(cx))
        })?;
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let res = o.root();
        robigo_rt::eval(cx, call_r, base, o)?;
        Ok(res.bind(cx).sexp())
    }

    /// `R_mkClosure(formals, body, rho)`.
    // R: dstruct.c:R_mkClosure, mkCLOSXP
    [3] fn R_mkClosure(formals: Sexp, body: Sexp, rho: Sexp) -> Sexp => |cx, s| {
        check_formals(cx, formals)?;
        if rho.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("invalid environment"));
        }
        if matches!(body.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP | DOTSXP | ANYSXP) {
            return Err(cx.error("invalid body argument for 'function'"));
        }
        alloc(cx, s, |cx| {
            // SAFETY: rooted objects of this isolate; CLOSXP has car = formals,
            // cdr = body, tag = rho.
            let x = unsafe { cx.alloc_node_raw(CLOSXP, formals.bind(cx).sexp(), body.bind(cx).sexp(), rho.bind(cx).sexp()) }?;
            // SAFETY: fresh node of this isolate.
            Ok(unsafe { Ref::from_sexp(x, cx) })
        })
    }

    /// `Rf_findVarInFrame(rho, symbol)` (`envir.c:findVarInFrame`).
    // R: envir.c:findVarInFrame
    [2] fn Rf_findVarInFrame(rho: Sexp, symbol: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.find_var_in_frame3(rho, symbol, true, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `SYMVALUE(x)` (`memory.c:SYMVALUE`): the symbol's raw base-environment
    /// cell value (`R_UnboundValue` if unbound), without invoking active
    /// bindings.
    // R: memory.c:SYMVALUE
    [1] fn SYMVALUE(x: Sexp) -> Sexp => |cx, _s| {
        let Some(sym) = x.bind(cx).as_sym() else {
            return Err(cx.error("'SYMVALUE' must be called on a symbol"));
        };
        Ok(cx.symvalue(sym).sexp())
    }

    /// `INTERNAL(x)` (`memory.c:INTERNAL`): the `.Internal` function bound to
    /// symbol `x`, or `R_NilValue` if none.
    // R: memory.c:INTERNAL
    [1] fn INTERNAL(x: Sexp) -> Sexp => |cx, _s| {
        let Some(sym) = x.bind(cx).as_sym() else {
            return Err(cx.error("'INTERNAL' must be called on a symbol"));
        };
        Ok(cx.internal(sym).sexp())
    }

    /// `Rf_NewEnvironment(namelist, valuelist, rho)` (`memory.c:NewEnvironment`).
    // R: memory.c:NewEnvironment
    [3] fn Rf_NewEnvironment(namelist: Sexp, valuelist: Sexp, rho: Sexp) -> Sexp => |cx, s| {
        let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(rho.bind(cx), false, 0)))?;
        // R: overwrite valuelist tags from namelist in place (including R_NilValue),
        // then populate bindings so the first occurrence of any duplicate symbol wins.
        {
            let mut v = valuelist.bind(cx);
            let mut n = namelist.bind(cx);
            while v.sexptype() != NILSXP && n.sexptype() != NILSXP {
                let Some(vc) = v.as_cons() else {
                    return Err(cx.error("invalid value list in NewEnvironment"));
                };
                let Some(nc) = n.as_cons() else {
                    return Err(cx.error("invalid name list in NewEnvironment"));
                };
                let new_tag = nc.tag().sexp();
                // SAFETY: `v` is a live pairlist cell and `new_tag` is a live object of this isolate.
                unsafe { v.sexp().set_tag(new_tag) };
                v = vc.cdr();
                n = nc.cdr();
            }
        }
        let mut pairs = Vec::new();
        let mut vcur = (valuelist.bind(cx).sexptype() != NILSXP).then_some(valuelist);
        while let Some(v_r) = vcur {
            let (v_val, v_tag, v_next) = {
                let Some(c) = v_r.bind(cx).as_cons() else {
                    return Err(cx.error("invalid value list in NewEnvironment"));
                };
                (
                    s.root(cx, c.car()),
                    (c.tag().sexptype() == SYMSXP).then(|| s.root(cx, c.tag())),
                    (c.cdr().sexptype() != NILSXP).then(|| s.root(cx, c.cdr())),
                )
            };
            if let Some(sym) = v_tag {
                pairs.push((sym, v_val));
            }
            vcur = v_next;
        }
        // Define in reverse order so the first occurrence of duplicate symbols wins,
        // matching GNU R pairlist FRAME lookup.
        for (sym, val) in pairs.into_iter().rev() {
            cx.define_var(sym, val, env)?;
        }
        Ok(env.bind(cx).sexp())
    }

    /// `R_ParentEnv(env)` (`memory.c:R_ParentEnv`).
    // R: memory.c:R_ParentEnv
    [1] fn R_ParentEnv(env: Sexp) -> Sexp => |cx, _s| {
        let r = env.bind(cx);
        if r.sexptype() != ENVSXP {
            return Err(cx.error("not an environment"));
        }
        // SAFETY: `r` is a live ENVSXP.
        Ok(unsafe { robigo_heap::env::enclos(r.sexp()) })
    }

    /// `R_findVarLocInFrame(rho, symbol)` (`envir.c:R_findVarLocInFrame`).
    /// Returns `R_varloc_t` (`struct { SEXP cell; }`, ABI-identical to `Sexp`:
    /// null pointer when not found).
    // R: envir.c:R_findVarLocInFrame
    [2] fn R_findVarLocInFrame(rho: Sexp, symbol: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        let found = cx.find_var_loc_in_frame(rho, symbol, o)?;
        if found {
            Ok(r.bind(cx).sexp())
        } else {
            // SAFETY: null pointer sentinel for R_VARLOC_IS_NULL.
            Ok(unsafe { Sexp::from_ptr(std::ptr::null_mut()) })
        }
    }
}

/// `R_GetVarLocMISSING(vl)` (`envir.c:R_GetVarLocMISSING`).
///
/// # Safety
/// `cell` is a live binding cell returned by `R_findVarLocInFrame` (or null).
// R: envir.c:R_GetVarLocMISSING
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_GetVarLocMISSING(cell: Sexp) -> c_int {
    if cell.is_null() {
        return 0;
    }
    // SAFETY: live binding cell from R_findVarLocInFrame.
    unsafe { (cell.gp() & robigo_heap::gp::cell::MISSING) as c_int }
}

/// `R_isResizable(x)`: pure read-only header inspection (no TLS/isolate
/// required; safe from OpenMP worker threads).
///
/// # Safety
/// `x` is a live object.
// R: memory.c:R_isResizable
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_isResizable(x: Sexp) -> bool {
    // SAFETY: caller's contract: `x` is a live SEXP; reads header words only.
    unsafe {
        let t = x.typ();
        if !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP) || x.is_altrep() {
            return false;
        }
        if (x.gp() & robigo_heap::gp::vector::GROWABLE) == 0 {
            return false;
        }
        let tl = x.truelen().max(0);
        tl != 0 && x.std_len() <= tl
    }
}

/// `R_maxLength(x)`: pure read-only header/length inspection for vectors and
/// pairlists (no TLS/isolate required; safe from OpenMP worker threads). Only
/// `ENVSXP` and unmaterialized non-compact ALTREP objects require the isolate.
///
/// # Safety
/// `x` is a live object.
// R: memory.c:R_maxLength
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_maxLength(x: Sexp) -> isize {
    // SAFETY: caller's contract: `x` is a live SEXP.
    unsafe {
        let t = x.typ();
        if robigo_heap::is_vector_type(t) && !x.is_altrep() {
            if t != CHARSXP && (x.gp() & robigo_heap::gp::vector::GROWABLE) != 0 {
                return x.truelen().max(0);
            }
            return x.std_len();
        }
        match t {
            NILSXP => 0,
            LISTSXP | LANGSXP | DOTSXP => {
                let mut cur = x;
                let mut n = 0isize;
                while matches!(cur.typ(), LISTSXP | LANGSXP | DOTSXP) {
                    n += 1;
                    cur = cur.cdr();
                }
                n
            }
            ENVSXP => robigo_rtcore::enter_leaf(|cx| env_len(cx, Ref::from_sexp(x, cx)) as isize),
            _ if x.is_compact_seq() => {
                let info = x.car().std_data().cast::<f64>();
                (*info.add(robigo_heap::own_seq::INFO_LENGTH)) as isize
            }
            _ if x.is_own_altrep() && x.cdr().typ() != NILSXP => x.cdr().std_len(),
            _ if robigo_heap::is_vector_type(t) => {
                robigo_rtcore::enter_leaf(|cx| Ref::from_sexp(x, cx).len().unwrap_or(1) as isize)
            }
            _ => 1,
        }
    }
}
