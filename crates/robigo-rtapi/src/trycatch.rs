use robigo_rtcore::{Args, Cx, Global, Out, RResult, Ref, Ret6, Root, Sexp, View};
use std::cell::RefCell;
use std::ffi::{c_int, c_void};

/// `api.c`'s `robigo_trycatch_t`, errors.c's `tryCatchData_t`: the C
/// functions and data of one `R_tryCatch` or `R_withCallingErrorHandler`,
/// in that call's frame.
#[repr(C)]
struct TryCatchData {
    body: *const c_void,
    bdata: *mut c_void,
    handler: *const c_void,
    hdata: *mut c_void,
    finally: *const c_void,
    fdata: *mut c_void,
    suspended: c_int,
}

crate::entry_internal! {
    // R: errors.c:R_tryCatch
    [3] fn robigo_rtapi_try_catch(tcd: *mut c_void, conds: Sexp, fin: c_int) -> Sexp => |cx, s| {
        let suspended = cx.interrupts_suspended();
        // SAFETY: api.c's data in R_tryCatch's frame, for this call.
        unsafe { (*tcd.cast::<TryCatchData>()).suspended = suspended as c_int };
        cx.set_interrupts_suspended(true);
        let o = s.out(cx);
        let addr = o.root();
        cx.build(o, |cx| {
            let nil = cx.nil();
            cx.extptr(tcd as usize, nil, nil)
        })?;
        let o = s.out(cx);
        let val = o.root();
        robigo_rt::conditions::eval_trycatch_callback(cx, addr, conds, fin != 0, o)?;
        cx.set_interrupts_suspended(suspended);
        Ok(val.bind(cx).sexp())
    }

    /// `R_withCallingErrorHandler`'s handler made and pushed; the old
    /// `R_HandlerStack`, which `api.c` puts back after the body.
    // R: errors.c:R_withCallingErrorHandler
    [1] fn robigo_rtapi_push_error_handler(tcd: *mut c_void) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let addr = o.root();
        cx.build(o, |cx| {
            let nil = cx.nil();
            cx.extptr(tcd as usize, nil, nil)
        })?;
        let old = robigo_rt::conditions::push_calling_error_handler(cx, s, addr)?;
        Ok(old.bind(cx).sexp())
    }

    [1] fn robigo_rtapi_set_handler_stack(old: Sexp) -> () => |cx, _s| {
        cx.set_handler_stack(old);
        Ok(())
    }
}

struct RustErrorHandler<'a> {
    f: &'a mut dyn FnMut(&mut Cx, Root<'_>) -> RResult<()>,
}

const RUST_HANDLER_TAG: &[u8] = b"robigo_rust_error_handler";

/// Per-isolate cached calling error-handler entry (`VECSXP(5)`) and active
/// Rust callback pointer stack for [`with_calling_error_handler`].
/// Reusing the immutable `VECSXP(5)` + closure + environment + null sentinel
/// `EXTPTRSXP` avoids 7+ heap allocations and 2 symbol interns per dispatch
/// argument while keeping each pushed handler stack node an immutable cons cell.
#[derive(Default, robigo_rtcore::Persist)]
struct RustErrorHandlerState {
    cached_entry: RefCell<Option<Global>>,
    #[persist(rebuild = "RefCell::new(Vec::new())")]
    stack: RefCell<Vec<usize>>,
}
robigo_rtcore::impl_persist_ext!(RustErrorHandlerState, "rtapi::RustErrorHandlerState");

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(st) = restored.take_tagged::<RustErrorHandlerState>()? {
        cx.set_ext(st);
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn init_rust_error_handler_entry(cx: &mut Cx) -> RResult<()> {
    if cx.ext::<RustErrorHandlerState>().is_none() {
        cx.set_ext(RustErrorHandlerState::default());
    }
    if cx.ext::<RustErrorHandlerState>().unwrap().cached_entry.borrow().is_some() {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let addr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let tag = cx.install(RUST_HANDLER_TAG)?.as_ref();
                cx.extptr(0, tag, cx.nil())
            })
        })?;
        let old = robigo_rt::conditions::push_calling_error_handler(cx, s, addr)?;
        let entry = cx.handler_stack().as_cons().expect("robigo: calling error handler stack cell").car();
        let entry_g = cx.global(entry);
        cx.set_handler_stack(old);
        let prev = cx.ext::<RustErrorHandlerState>().unwrap().cached_entry.borrow_mut().replace(entry_g);
        if let Some(old_g) = prev {
            cx.release_global(old_g);
        }
        Ok(())
    })
}

/// Run `body(cx, out)` with a calling `"error"` handler `on_error(cx, cond)`,
/// matching GNU R's `R_withCallingErrorHandler` without C FFI.
/// Always restores `R_HandlerStack` and truncates the active callback stack on
/// normal exit, R error, or Rust panic so no dangling stack pointer can survive.
// R: errors.c:R_withCallingErrorHandler
pub(crate) fn with_calling_error_handler(
    cx: &mut Cx,
    body: impl FnOnce(&mut Cx, Out<'_>) -> RResult<()>,
    mut on_error: impl FnMut(&mut Cx, Root<'_>) -> RResult<()>,
    out: Out<'_>,
) -> RResult<()> {
    let mut handler = RustErrorHandler { f: &mut on_error };
    let ptr = (&raw mut handler) as usize;
    cx.scope(|cx, s| {
        let (entry_r, saved_len) = match cx.ext::<RustErrorHandlerState>() {
            Some(st) if st.cached_entry.borrow().is_some() => {
                let entry_ref = st.cached_entry.borrow();
                let er = s.root(cx, entry_ref.as_ref().unwrap().bind(cx));
                let mut stack = st.stack.borrow_mut();
                let len = stack.len();
                stack.push(ptr);
                (er, len)
            }
            _ => {
                init_rust_error_handler_entry(cx)?;
                let st = cx.ext::<RustErrorHandlerState>().unwrap();
                let entry_ref = st.cached_entry.borrow();
                let er = s.root(cx, entry_ref.as_ref().unwrap().bind(cx));
                let mut stack = st.stack.borrow_mut();
                let len = stack.len();
                stack.push(ptr);
                (er, len)
            }
        };
        let old = s.root(cx, cx.handler_stack());
        let stack_cell = match s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(entry_r.bind(cx), old.bind(cx)))) {
            Ok(cell) => cell,
            Err(e) => {
                if let Some(ext) = cx.ext::<RustErrorHandlerState>() {
                    ext.stack.borrow_mut().truncate(saved_len);
                }
                return Err(e);
            }
        };
        cx.set_handler_stack(stack_cell);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(cx, out)));
        cx.set_handler_stack(old);
        if let Some(ext) = cx.ext::<RustErrorHandlerState>() {
            ext.stack.borrow_mut().truncate(saved_len);
        }
        match res {
            Ok(r) => r,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

/// `.Internal(C_tryCatchHelper(addr, sw, cond))`: 0 calls the body (with
/// interrupts enabled for it if they were at `R_tryCatch`), 1 the handler
/// with `cond`, 2 the finally function. Its arity is not checked (-1), and
/// an argument past the end is R_NilValue, as `CAR`, `CADR` and `CADDR`
/// read a short list.
// R: errors.c:do_tryCatchHelper
fn do_try_catch_helper(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.len();
    let eptr = if n > 0 { args.get(cx, 0) } else { cx.nil() };
    let View::ExtPtr(p) = eptr.view() else {
        return Err(cx.error("not an external pointer"));
    };
    let is_rust_handler = p.tag().as_sym().is_some_and(|sym| sym.name_bytes() == RUST_HANDLER_TAG);
    let addr_ptr = p.addr();
    // asInteger(R_NilValue) is NA_INTEGER
    let sw = if n > 1 { robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))? } else { i32::MIN };
    if is_rust_handler {
        if sw == 1 {
            let active_ptr = cx.ext::<RustErrorHandlerState>().and_then(|st| st.stack.borrow_mut().pop());
            if let Some(raw_ptr) = active_ptr {
                cx.scope(|cx, s| {
                    let cond = if n > 2 { args.root(2) } else { s.root(cx, cx.nil()) };
                    // SAFETY: `raw_ptr` points to the live `RustErrorHandler` on
                    // `with_calling_error_handler`'s stack frame, popped here as
                    // `signal_error` pops its handler entry and truncated on return.
                    let h = unsafe { &mut *(raw_ptr as *mut RustErrorHandler<'_>) };
                    (h.f)(cx, cond)
                })?;
            }
        }
        out.set(cx, cx.nil());
        return Ok(());
    }
    // SAFETY: R_tryCatch's data in its frame, which stays while the R code
    // it called runs (the external pointer is that call's).
    let t = unsafe { &*(addr_ptr as *const TryCatchData) };
    let word = match sw {
        0 => {
            // SAFETY: C's contract for the body: SEXP (*)(void *).
            let call = |cx: &mut Cx| unsafe { cx.call_native6(t.body, [t.bdata as usize], 0, Ret6::Word) };
            if t.suspended != 0 {
                call(cx)?
            } else {
                // enabled for the body, suspended again on the way out
                cx.set_interrupts_suspended(false);
                let v = call(cx)?;
                cx.set_interrupts_suspended(true);
                v
            }
        }
        // (R_tryCatch puts the default handler in when C gives none)
        1 => {
            if t.handler.is_null() {
                out.set(cx, cx.nil());
                return Ok(());
            }
            let cond = (if n > 2 { args.get(cx, 2) } else { cx.nil() }).sexp().as_ptr() as usize;
            // SAFETY: C's contract for the handler: SEXP (*)(SEXP, void *);
            // `cond` is the rooted argument (or R_NilValue).
            unsafe { cx.call_native6(t.handler, [cond, t.hdata as usize], 1, Ret6::Word) }?
        }
        2 => {
            if !t.finally.is_null() {
                // SAFETY: C's contract for finally: void (*)(void *).
                unsafe { cx.call_native6(t.finally, [t.fdata as usize], 0, Ret6::Void) }?;
            }
            out.set(cx, cx.nil());
            return Ok(());
        }
        // "should not happen"
        _ => {
            out.set(cx, cx.nil());
            return Ok(());
        }
    };
    let robigo_rtcore::Native6::Word(w) = word else { unreachable!() };
    // SAFETY: the C function returned a live object of this isolate (a
    // SEXP), rooted here before anything can collect.
    let v = unsafe { Ref::from_sexp(Sexp::from_ptr(w as *mut u8), cx) };
    out.set(cx, v);
    Ok(())
}

#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    use robigo_rt::prims::{Inline, Kind, PrimDef};
    robigo_rt::define_builtins(
        cx,
        &[
            // names.c: {"C_tryCatchHelper",do_tryCatchHelper,0,11,-1,{PP_FUNCALL, PREC_FN, 0}}
            PrimDef {
                name: "C_tryCatchHelper",
                kind: Kind::Builtin(do_try_catch_helper, Inline::None),
                eval: 11,
                arity: -1,
            },
        ],
    );
}
