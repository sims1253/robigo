#![allow(unsafe_code)]

use crate::handle::Ref;
use crate::isolate::Cx;
use crate::root::{Out, Root};
use robigo_heap::{NeedGc, Sexp, Trace};

/// An exit is in progress: an R error, a `return`/`break`/`next` that
/// crosses frames, a restart, an interrupt. Its record (kind, target,
/// value, condition, call) is the top of the isolate's pending-exit stack,
/// a precise root, so the token itself carries nothing.
///
/// Only [`Cx::exit`] makes one, so every `Err` has its record. A token is
/// neither `Copy` nor `Clone`: each stands for exactly one record, which
/// [`Cx::resolve_exit`] consumes.
#[must_use = "an RError stands for a pending exit: return it, or resolve it with Cx::resolve_exit"]
#[derive(Debug, PartialEq, Eq)]
pub struct RError {
    _record: (),
}

impl RError {
    #[inline(always)]
    pub(crate) fn new() -> RError {
        RError { _record: () }
    }
}

pub type RResult<T> = Result<T, RError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitKind {
    Error,
    Jump,
    Restart,
    Interrupt,
    /// `Exec` or `Tailcall`'s jump to the function record of the closure
    /// that called it (eval.c's `do_tailcall`), carrying the continuation:
    /// a list of the call, its environment and its function. Where it lands
    /// the record ends as for a `return`, and the exit is pending again,
    /// with no target, for the closure call that made the record to run
    /// (robigo-rt's `tailcall`, GNU R's `handle_exec_continuation`).
    Exec,
}

pub(crate) fn kind_from_u8(k: u8) -> ExitKind {
    match k {
        0 => ExitKind::Error,
        1 => ExitKind::Jump,
        2 => ExitKind::Restart,
        4 => ExitKind::Exec,
        // (an unknown byte decodes as the inert Interrupt, never as Exec)
        _ => ExitKind::Interrupt,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitInfo {
    pub kind: ExitKind,
    /// GNU R's jump mask (`CTXT_*`), 0 for none.
    pub mask: i32,
    /// The target context's address ([`crate::ContextId::addr`]). Recording
    /// an exit with 0 targets `R_ToplevelContext` as it is then.
    pub target: usize,
}

/// An exit to record, with its objects in roots (so that nothing in it can
/// be collected between building it and recording it).
#[derive(Clone, Copy, Debug)]
pub struct Exit<'s> {
    pub info: ExitInfo,
    pub value: Option<Root<'s>>,
    pub condition: Option<Root<'s>>,
    pub call: Option<Root<'s>>,
}

impl<'s> Exit<'s> {
    pub fn new(kind: ExitKind) -> Exit<'s> {
        Exit { info: ExitInfo { kind, mask: 0, target: 0 }, value: None, condition: None, call: None }
    }
}

#[derive(Clone, Copy, Debug, Trace)]
pub(crate) struct ExitRecord {
    #[trace(skip = "kind, mask and a context address: no objects")]
    pub(crate) info: ExitInfo,
    pub(crate) value: Sexp,
    pub(crate) condition: Sexp,
    pub(crate) call: Sexp,
    #[trace(skip = "a context address: no object")]
    pub(crate) stop: usize,
}

#[derive(Default, Trace)]
pub(crate) struct PendingExits {
    pub(crate) records: Vec<ExitRecord>,
}

impl Cx {
    pub fn exit(&mut self, exit: Exit<'_>) -> RError {
        let nil = self.iso().nil;
        let read = |r: Option<Root<'_>>| r.map_or(nil, |r| r.bind(self).sexp());
        let mut info = exit.info;
        if info.target == 0 {
            info.target = self.ctxs().toplevel.get() as usize;
        }
        let rec = ExitRecord {
            info,
            value: read(exit.value),
            condition: read(exit.condition),
            call: read(exit.call),
            stop: 0,
        };
        self.iso().exit_push(rec);
        RError { _record: () }
    }

    pub fn error_call(&mut self, call: Option<Root<'_>>, msg: &str) -> RError {
        if self.nls_active()
            && let std::borrow::Cow::Owned(tr) = self.tr_r_bytes(msg.as_bytes())
        {
            return self.error_call_bytes(call, &tr);
        }
        self.error_call_bytes(call, msg.as_bytes())
    }

    pub fn error_call_bytes(&mut self, call: Option<Root<'_>>, msg: &[u8]) -> RError {
        let call = call.map_or(self.iso().nil, |c| c.bind(self).sexp());
        self.error_call_sexp(call, msg)
    }

    /// Signal an error reported against the call of the current context,
    /// GNU R's `error()`: the innermost record as R sees the chain, or the
    /// one below it if that is a `CTXT_BUILTIN` record (a foreign call's).
    pub fn error(&mut self, msg: &str) -> RError {
        if self.nls_active()
            && let std::borrow::Cow::Owned(tr) = self.tr_r_bytes(msg.as_bytes())
        {
            return self.error_bytes(&tr);
        }
        self.error_bytes(msg.as_bytes())
    }

    /// [`Cx::error`] of a message in the native encoding's bytes
    /// ([`Cx::error_call_bytes`]). GNU R formats `error()`'s message into
    /// `min(BUFSIZE, R_WarnLength)` bytes, its NUL included, so a longer one
    /// is cut there (999 bytes at `warning.length`'s default), short of a
    /// character it would split.
    // R: errors.c:Rf_error, errors.c:Rvsnprintf_mbcs
    pub fn error_bytes(&mut self, msg: &[u8]) -> RError {
        let size = ERROR_BUFSIZE.min(self.report_options().warn_length.get());
        let msg = vsnprintf_cut(msg, size, self.locale().utf8);
        let call = self.error_context_call().sexp();
        self.error_call_sexp(call, msg)
    }

    /// The call GNU R's `error()` and `warning()` report: the innermost
    /// record as R sees the chain, or the one below it if that is a
    /// `CTXT_BUILTIN` record (a foreign call's); R_NilValue at the base.
    /// While byte code runs in the innermost record (`R_BCIntActive`), the
    /// expression it evaluates, as `R_getBCInterpreterExpression` maps it
    /// to what the AST interpreter would report: a symbol, a call of a
    /// closure wrapper (`.Internal`, `.Call`, ...) or of a primitive, or no
    /// known expression, is the innermost function's call.
    // R: errors.c:Rf_error, errors.c:getCurrentCall; eval.c:R_getBCInterpreterExpression
    pub fn error_context_call(&self) -> Ref<'_> {
        let g = self.global_context();
        if g.callflag() & crate::ctxt::BUILTIN != 0 {
            return g.next().map_or_else(|| self.nil(), |r| r.call());
        }
        if !self.iso().contexts().bc_active.get() {
            return g.call();
        }
        self.bc_interpreter_expression()
    }

    /// The call `error()` and `warning()` report under a `CTXT_CCODE`
    /// context begun with the call R_NilValue (datetime.c's
    /// `prepare_reset_tz`): `getCurrentCall` finds that context first, so
    /// while byte code runs the expression it evaluates
    /// (`R_getBCInterpreterExpression`), else NULL.
    // R: errors.c:getCurrentCall
    pub fn ccode_context_call(&self) -> Ref<'_> {
        if self.iso().contexts().bc_active.get() { self.bc_interpreter_expression() } else { self.nil() }
    }

    pub fn error_in_ccode_context(&mut self, msg: &str) -> RError {
        let call = self.ccode_context_call().sexp();
        self.error_call_sexp(call, msg.as_bytes())
    }

    // R: eval.c:R_getBCInterpreterExpression
    fn bc_interpreter_expression(&self) -> Ref<'_> {
        let g = self.global_context();
        let ctx = self.iso().contexts();
        let e = self.raw_ref(ctx.bc_expr.get());
        if ctx.bc_expr_final.get() {
            return e;
        }
        // an assignment call is shown: `x <<- v` as itself, where
        // inflateAssignmentCall leaves it as it is (its last argument is
        // not tagged `value`). INTERIM(C1): one it would inflate (a direct
        // `` `f<-`(x, value = v) ``, GNU R's `f(x) <- v`) is not made here,
        // under `&Cx` on an error's path; it falls through to the
        // function's call, as before this check (robigo-rt's complex
        // assignments set theirs inflated, `set_bc_expression_final`)
        if maybe_assignment_call(e) && !inflates(e) {
            return e;
        }
        if e.sexptype() == robigo_heap::types::LANGSXP
            && !maybe_closure_wrapper(self, e)
            && !maybe_primitive_call(self, e)
        {
            return e;
        }
        let mut c = Some(g);
        while let Some(r) = c {
            if r.callflag() == crate::ctxt::TOPLEVEL {
                break;
            }
            if r.callflag() & crate::ctxt::FUNCTION != 0 {
                return r.call();
            }
            c = r.next();
        }
        if e == self.nil() { g.call() } else { e }
    }

    /// `R_BCIntActive`: whether the innermost record runs byte code.
    #[inline(always)]
    pub fn in_byte_code(&self) -> bool {
        self.iso().contexts().bc_active.get()
    }

    #[inline(always)]
    #[must_use = "the saved flag goes back to `Cx::bc_restore`, or byte code stays inactive"]
    pub fn bc_deactivate(&self) -> bool {
        self.iso().contexts().bc_active.replace(false)
    }

    #[inline(always)]
    pub fn bc_restore(&self, saved: bool) {
        self.iso().contexts().bc_active.set(saved);
    }

    #[inline]
    pub fn bc_activation<R>(&mut self, bytecode: bool, f: impl FnOnce(&mut Cx) -> R) -> R {
        struct RestoreBcNil {
            iso: std::ptr::NonNull<crate::isolate::Isolate>,
            active: bool,
            fin: bool,
        }
        impl Drop for RestoreBcNil {
            #[inline(always)]
            fn drop(&mut self) {
                // SAFETY: `self.iso` stays live for the duration of `bc_activation`.
                let iso = unsafe { self.iso.as_ref() };
                let c = iso.contexts();
                c.bc_active.set(self.active);
                c.bc_expr.set(iso.nil);
                c.bc_expr_final.set(self.fin);
            }
        }
        let nil = self.iso().nil;
        let (active, expr, fin) = {
            let c = self.iso().contexts();
            let saved = (c.bc_active.get(), c.bc_expr.get(), c.bc_expr_final.get());
            c.bc_active.set(bytecode);
            c.bc_expr.set(nil);
            c.bc_expr_final.set(false);
            saved
        };
        if expr == nil {
            let _guard = RestoreBcNil { iso: self.iso_ptr(), active, fin };
            return f(self);
        }
        // SAFETY: `expr` is the live non-nil `bc_expr` of this isolate, traced
        // until rooted inside `bc_activation_rooted`.
        unsafe { self.bc_activation_rooted(active, expr, fin, f) }
    }

    /// Cold path of [`Self::bc_activation`]: an activation begun while the outer
    /// one is at an expression (a callback of the builtin it calls), so the
    /// expression is rooted across the call. Kept out of line so `vm::exec`
    /// keeps a lean C stack frame (`eval-depth-limit.R`).
    ///
    /// # Safety
    /// `expr` is a live `Sexp` of this isolate.
    #[cold]
    #[inline(never)]
    unsafe fn bc_activation_rooted<R>(
        &mut self,
        active: bool,
        expr: Sexp,
        fin: bool,
        f: impl FnOnce(&mut Cx) -> R,
    ) -> R {
        struct RestoreBcRoot<'s> {
            iso: std::ptr::NonNull<crate::isolate::Isolate>,
            active: bool,
            e: Root<'s>,
            fin: bool,
        }
        impl Drop for RestoreBcRoot<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                // SAFETY: `self.iso` is live and `self.e` is rooted in the
                // still-open `scope` that wraps this guard.
                unsafe {
                    let iso = self.iso.as_ref();
                    let c = iso.contexts();
                    c.bc_active.set(self.active);
                    c.bc_expr.set(self.e.sexp_raw());
                    c.bc_expr_final.set(self.fin);
                }
            }
        }
        self.scope(|cx, s| {
            let e = s.root(cx, cx.raw_ref(expr));
            let _guard = RestoreBcRoot { iso: cx.iso_ptr(), active, e, fin };
            f(cx)
        })
    }

    /// The expression the byte code of the innermost activation evaluates
    /// (R_NilValue: none known), for [`Cx::error_context_call`].
    ///
    /// # Safety
    /// `e` is R_NilValue or a live object reachable from the running code
    /// object; it is traced while set.
    #[inline(always)]
    pub unsafe fn set_bc_expression(&self, e: Sexp) {
        let c = self.iso().contexts();
        c.bc_expr.set(e);
        c.bc_expr_final.set(false);
    }

    /// [`Cx::set_bc_expression`], with `fin`: `e` is reported as it is
    /// (`R_getBCInterpreterExpression`'s inflated assignment call).
    ///
    /// # Safety
    /// As for [`Cx::set_bc_expression`].
    #[inline(always)]
    pub unsafe fn set_bc_expression_final(&self, e: Sexp, fin: bool) {
        let c = self.iso().contexts();
        c.bc_expr.set(e);
        c.bc_expr_final.set(fin);
    }

    // R: errors.c:R_makeErrorCondition, R_signalErrorConditionEx
    pub fn error_condition_call(&mut self, call: Option<Root<'_>>, cond: &crate::ErrorCond<'_>) -> RError {
        let hook = self.iso().hooks.get().error_condition;
        hook(self, call, cond)
    }

    pub fn error_condition(&mut self, cond: &crate::ErrorCond<'_>) -> RError {
        let call = self.error_context_call().sexp();
        self.error_condition_sexp(call, cond)
    }

    pub(crate) fn error_condition_sexp(&mut self, call: Sexp, cond: &crate::ErrorCond<'_>) -> RError {
        let hook = self.iso().hooks.get().error_condition;
        let nil = self.iso().nil;
        self.scope(|cx, s| {
            let c = (call != nil).then(|| s.root(cx, cx.raw_ref(call)));
            hook(cx, c, cond)
        })
    }

    // R: errors.c:R_MissingArgError_c
    #[cold]
    pub fn missing_arg_error(&mut self, arg: &str, call: Option<Root<'_>>, subclass: &'static str) -> RError {
        let msg = if arg.is_empty() {
            self.tr_r_bytes(b"argument is missing, with no default").into_owned()
        } else {
            self.tr_r_fmt("argument \"%s\" is missing, with no default", &[arg.as_bytes()])
        };
        let cond = crate::ErrorCond {
            class: "missingArgError",
            subclass: Some(subclass),
            msg: &msg,
            fields: &[],
            exit_only: false,
        };
        match call {
            Some(c) => self.error_condition_call(Some(c), &cond),
            None => self.error_condition(&cond),
        }
    }

    pub(crate) fn error_call_sexp(&mut self, call: Sexp, msg: &[u8]) -> RError {
        let hook = self.iso().hooks.get().error;
        let nil = self.iso().nil;
        self.scope(|cx, s| {
            let c = (call != nil).then(|| s.root(cx, cx.raw_ref(call)));
            hook(cx, c, msg)
        })
    }

    pub fn record_error_call(&mut self, call: Option<Root<'_>>, msg: &[u8]) -> RError {
        let cx = &*self;
        let iso = cx.iso();
        let call = call.map_or(iso.nil, |c| c.bind(cx).sexp());
        let msg = crate::c_str_bytes(msg);
        // (bytes that are not UTF-8 are the native encoding's)
        let enc = if std::str::from_utf8(msg).is_ok() { crate::Encoding::Utf8 } else { crate::Encoding::Native };
        let value = cx
            .mk_char(msg, enc)
            .ok()
            .and_then(|c| {
                let mut v = cx.alloc_vector::<crate::Char<'_>>(1).ok()?;
                v.set(0, c);
                Some(v.finish().as_ref().sexp())
            })
            .unwrap_or(iso.nil);
        let rec = ExitRecord {
            info: ExitInfo { kind: ExitKind::Error, mask: 0, target: cx.ctxs().toplevel.get() as usize },
            value,
            condition: iso.nil,
            call,
            stop: 0,
        };
        iso.exit_push(rec);
        RError { _record: () }
    }

    /// The answer of the first `&mut Cx` frame to a failed `&Cx`
    /// allocation (docs/g3.md §3 item 5): collect (a `Retry` safepoint, with
    /// the isolate's precise roots), then check GNU R's limits for the
    /// request. `Ok(())`: retry exactly that allocation. `Err`: GNU R's
    /// error ("vector memory limit ... reached", "cons memory ...", "cannot
    /// allocate vector of size ..."), recorded with no call. [`Cx::build`]
    /// is the usual way to use it.
    pub fn need_gc(&mut self, e: NeedGc) -> RResult<()> {
        self.assert_healthy();
        if e.sexptype() == crate::fresh::EMBEDDED_NUL {
            return Err(self.embedded_nul_error());
        }
        let iso = self.iso();
        // SAFETY: `&mut Cx` ends every `Ref`, view and slice of this
        // capability, so everything Rust code still needs is in a root of
        // this isolate (the minting rule, lib.rs). Every root edge is null,
        // immortal or a live object of this heap (every write into a root is
        // owner-checked). No other reference into the core or the roots is
        // live, and the collection reaches nothing of ours (finalizers are
        // only queued).
        let r = unsafe { iso.core().make_room(e, iso.roots_mut()) };
        self.flush_gc_report();
        r.map_err(|a| self.error_call(None, &a.message()))
    }

    // R: envir.c:mkCharLenCE
    fn embedded_nul_error(&mut self) -> RError {
        let (b, enc) = self.iso().embedded_nul.take().expect("robigo: an embedded-NUL refusal without its string");
        let shown = (self.iso().hooks.get().encode_string)(self, &b, enc);
        let msg = format!("embedded nul in string: '{}'", String::from_utf8_lossy(&shown));
        self.error(&msg)
    }

    /// The innermost pending exit: the top of the pending-exit stack. `e`
    /// is the evidence that one is pending, not a pointer to its record (the
    /// token is zero-sized): it is `e`'s record while no exit raised after
    /// `e` is still pending (C2 parks those in the context being left).
    pub fn exit_info(&self, e: &RError) -> ExitInfo {
        let _ = e; // (zero-sized: it names no record)
        let iso = self.iso();
        iso.exit_count()
            .checked_sub(1)
            .and_then(|i| iso.exit_at(i))
            .expect("robigo: an RError without its pending-exit record")
            .info
    }

    pub fn exit_objects(&self, e: &RError) -> (Ref<'_>, Ref<'_>, Ref<'_>) {
        let _ = e;
        let r = self.top_exit();
        (self.raw_ref(r.value), self.raw_ref(r.condition), self.raw_ref(r.call))
    }

    /// The call the innermost pending exit reports (`errorcall`'s call;
    /// R_NilValue for none): `e`'s, under the rule of [`Cx::exit_info`].
    pub fn exit_call<'g>(&'g self, e: &RError) -> crate::Ref<'g> {
        let _ = e; // (zero-sized: it names no record)
        let iso = self.iso();
        let rec = iso
            .exit_count()
            .checked_sub(1)
            .and_then(|i| iso.exit_at(i))
            .expect("robigo: an RError without its pending-exit record");
        // SAFETY: the record is a precise root while `e` is pending, and
        // nothing can resolve it during this `&Cx` interval.
        unsafe { crate::Ref::from_sexp(rec.call, self) }
    }

    pub fn resolve_exit(&mut self, e: RError, value: Option<Out<'_>>) -> ExitInfo {
        let RError { _record: () } = e;
        let rec = self.iso().exit_pop().expect("robigo: an RError without its pending-exit record");
        if let Some(out) = value {
            // SAFETY: the record's value was a precise root until the pop
            // above, and nothing collected since: this is one `&mut Cx`
            // interval with no safepoint.
            out.set(self, unsafe { crate::Ref::from_sexp(rec.value, self) });
        }
        rec.info
    }

    pub fn pending_exits(&self) -> usize {
        self.iso().exit_count()
    }
}

// R: eval.c:maybeClosureWrapper
fn maybe_closure_wrapper(cx: &Cx, e: Ref<'_>) -> bool {
    let Some(c) = e.as_cons() else { return false };
    let Some(s) = c.car().as_sym() else { return false };
    let wrapper = matches!(
        s.name_bytes(),
        b".Internal"
            | b".External"
            | b".External2"
            | b".External.graphics"
            | b".Call"
            | b".Fortran"
            | b".C"
            | b".Call.graphics"
    );
    wrapper && c.cdr().as_cons().is_some_and(|a| a.car() != cx.nil())
}

// R: eval.c:maybeAssignmentCall
fn maybe_assignment_call(e: Ref<'_>) -> bool {
    let Some(c) = e.as_cons() else { return false };
    if e.sexptype() != robigo_heap::types::LANGSXP {
        return false;
    }
    let Some(s) = c.car().as_sym() else { return false };
    let name = s.name_bytes();
    name.len() > 2 && name.ends_with(b"<-")
}

// R: eval.c:inflateAssignmentCall
fn inflates(e: Ref<'_>) -> bool {
    let mut args = e.as_cons().map(|c| c.cdr());
    let mut n = 0;
    let mut last_value = false;
    while let Some(a) = args.and_then(|a| a.as_cons()) {
        n += 1;
        last_value = a.tag().as_sym().is_some_and(|t| t.name_bytes() == b"value");
        args = Some(a.cdr());
    }
    n >= 2 && last_value
}

// R: eval.c:maybePrimitiveCall
fn maybe_primitive_call(cx: &Cx, e: Ref<'_>) -> bool {
    use robigo_heap::types::*;
    let Some(c) = e.as_cons() else { return false };
    let head = c.car();
    if head.sexptype() != SYMSXP {
        return false;
    }
    // SAFETY: an immortal symbol and base, immortal; the value found is
    // only read for its type.
    unsafe {
        match cx.var_lookup_raw(head.sexp(), cx.base_env().sexp()) {
            crate::RawBinding::Value(v) => {
                let v = if v.typ() == PROMSXP && v.promise_tag() == 0 { v.car() } else { v };
                matches!(v.typ(), BUILTINSXP | SPECIALSXP)
            }
            _ => false,
        }
    }
}

pub(crate) const ERROR_BUFSIZE: usize = 8192;

// R: errors.c:Rvsnprintf_mbcs, util.c:mbcsTruncateToValid
pub(crate) fn vsnprintf_cut(msg: &[u8], size: usize, utf8: bool) -> &[u8] {
    if msg.len() < size {
        return msg;
    }
    let b = &msg[..size.saturating_sub(1)];
    if !utf8 || b.is_empty() {
        return b;
    }
    // back to the last byte that is not a continuation byte
    let mut good = b.len() - 1;
    while good > 0 && (b[good] & 0xC0) == 0x80 {
        good -= 1;
    }
    let used = match std::str::from_utf8(&b[good..]) {
        Ok(_) => b.len() - good,
        Err(e) => e.valid_up_to(),
    };
    &b[..good + used]
}

#[cfg(test)]
mod cut_tests {
    use super::vsnprintf_cut;

    #[test]
    fn error_buffer_cut() {
        assert_eq!(vsnprintf_cut(b"abc", 4, true), b"abc");
        assert_eq!(vsnprintf_cut(b"abcd", 4, true), b"abc");
        // "a\u00e9" cut inside the 2-byte character drops it
        assert_eq!(vsnprintf_cut("ab\u{e9}".as_bytes(), 4, true), b"ab");
        assert_eq!(vsnprintf_cut("ab\u{e9}x".as_bytes(), 5, true), "ab\u{e9}".as_bytes());
        // from the last lead byte only, as mbcsTruncateToValid scans: an
        // invalid byte before it stays, one after a whole character goes
        assert_eq!(vsnprintf_cut(b"a\x80bcd", 5, true), b"a\x80bc");
        assert_eq!(vsnprintf_cut(b"ab\x80d", 4, true), b"ab");
        // the C locale cuts bytes
        assert_eq!(vsnprintf_cut("ab\u{e9}".as_bytes(), 4, false), b"ab\xc3");
    }
}
