//! Transactional panic checkpoints and isolate health enforcement (`#1276`).
//!
//! A recoverable Rust panic inside R evaluation (e.g. an internal invariant
//! assertion or fault-injected panic in a builtin/evaluator frame) must never
//! leave `PendingExits`, `PPACCT`, `RCNTXT` globals, `ValueStack` top, or
//! active sinks/connections half-updated. Conversely, a panic inside a GC
//! collection or across an unrecoverable C-boundary invariant leaves the heap
//! or context chain in an unknown state, promoting [`IsolateHealth::Poisoned`]
//! so the REPL / embedder disposes of the isolate cleanly rather than
//! continuing on corrupted state.
//!
//! Monotonic [`Isolate::scope_serial`] is intentionally **never** rolled back.

#![allow(unsafe_code)]

use crate::console::SinkHook;
use crate::context::Context;
use crate::isolate::{Cx, Frame, Isolate, IsolateHealth};
use crate::root::Global;
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;

/// Optional higher-layer checkpoint callbacks registered on an isolate (e.g.
/// `robigo-rt` registers rollback for `Connections` sinks and `RtState`).
#[derive(Clone, Copy)]
pub struct CheckpointHooks {
    /// Capture higher-layer state at checkpoint entry, returning an opaque token.
    pub begin: fn(&Cx) -> u64,
    /// Commit (discard) the saved higher-layer checkpoint on normal completion.
    pub commit: fn(&Cx, u64),
    /// Roll back higher-layer state on unwind / explicit rollback.
    pub rollback: fn(&mut Cx, u64),
}

/// Classification of a Rust panic caught at a transactional boundary
/// ([`Cx::run_transactional`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransactionalPanic {
    /// The panic unwound cleanly, `EvalCheckpoint` rolled back all evaluation
    /// state, and the isolate remains [`IsolateHealth::Healthy`] for subsequent
    /// R evaluation, promise re-forcing, GC, and finalizers.
    Recovered(String),
    /// The panic poisoned the isolate (e.g. heap collection panic, C-context
    /// corruption, or unrecoverable C-boundary panic). The isolate is now
    /// [`IsolateHealth::Poisoned`], refuses reuse, and may only be dropped.
    Poisoned { reason: &'static str, message: String },
}

impl std::fmt::Display for TransactionalPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransactionalPanic::Recovered(msg) => write!(f, "robigo internal panic: {msg}"),
            TransactionalPanic::Poisoned { reason, message } => {
                write!(f, "robigo fatal panic (isolate poisoned: {reason}): {message}")
            }
        }
    }
}

/// Internal panic payload thrown by `leave_native` / `toplevel_with` when a
/// C-boundary `longjmp` unwound out of a poisoned isolate so the outer
/// `run_transactional` boundary receives [`TransactionalPanic::Poisoned`]
/// without running any R code or allocating on the poisoned heap.
pub(crate) struct PoisonedLanding(pub(crate) &'static str);

/// Extract a human-readable message from a `catch_unwind` panic payload.
pub fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(p) = payload.downcast_ref::<PoisonedLanding>() {
        return p.0.to_string();
    }
    if let Some(s) = payload.downcast_ref::<&str>() {
        return (*s).to_string();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    "unknown panic payload".to_string()
}

/// RAII rollback guard for transactional evaluation state (`#1276`).
///
/// Captures `ValueStack` top & `innermost` (never monotonic `scope_serial`),
/// `PendingExits` depth, `PPACCT` (`pp_excess`, `R_PPStackTop`, `R_VStack`),
/// `RCNTXT` globals beyond `Unlink` (`global`, `toplevel`, `exit_context`,
/// `eval_depth`, `bc_active`, `bc_expr`, `bc_expr_final`, `visible`,
/// `handler_stack`, `restart_stack`, `srcref`, `intr_suspended`,
/// `intr_pending_c`, `intr_flags`, `early_frame`/`early_left`, `expressions`,
/// `old_cstack_limit`, `cstack_limit`), console sink hooks, `gc_inhibit`, and
/// higher-layer [`CheckpointHooks`] (such as `robigo-rt`'s `Connections` sinks
/// and `RtState`).
///
/// Call [`EvalCheckpoint::commit`] on normal completion; dropping without
/// committing rolls back all captured state (or promotes the isolate to
/// [`IsolateHealth::Poisoned`] if the heap or context chain was left corrupt).
pub struct EvalCheckpoint {
    iso: NonNull<Isolate>,
    committed: bool,
    frame: Frame,
    exit_count: usize,
    pp_excess: i32,
    pp_top: i32,
    vmax: Global,
    global_ctx: *mut Context,
    toplevel_ctx: *mut Context,
    exit_ctx: *mut Context,
    eval_depth: i32,
    bc_active: bool,
    bc_expr: Global,
    bc_expr_final: bool,
    visible: bool,
    handler_stack: Global,
    restart_stack: Global,
    srcref: Global,
    intr_suspended: std::ffi::c_int,
    intr_pending_c: std::ffi::c_int,
    intr_flags: u8,
    expressions: i32,
    old_cstack_limit: usize,
    cstack_limit: usize,
    out_sink: Option<SinkHook>,
    err_sink: Option<SinkHook>,
    gc_inhibit: u32,
    layer_token: Option<(CheckpointHooks, u64)>,
}

impl EvalCheckpoint {
    /// Begin a transactional evaluation checkpoint on a healthy isolate.
    ///
    /// # Panics
    /// Panics if the isolate is already [`IsolateHealth::Poisoned`].
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub fn begin(cx: &Cx) -> Self {
        cx.assert_healthy();
        let iso = cx.iso();
        let ctxs = iso.contexts();
        let frame = iso.frame();
        let exit_count = iso.exit_count();
        let pp_excess = ctxs.pp_excess.get();
        let pp_top = cx.pp_top();
        let vmax = cx.global(cx.raw_ref(iso.capi_globals().vstack.get()));
        let bc_expr = cx.global(cx.raw_ref(ctxs.bc_expr.get()));
        let handler_stack = cx.global(cx.raw_ref(ctxs.handler_stack.get()));
        let restart_stack = cx.global(cx.raw_ref(ctxs.restart_stack.get()));
        let srcref = cx.global(cx.raw_ref(ctxs.srcref.get()));
        // SAFETY: `&Cx` guarantees no mutable borrow of `core` is active.
        let gc_inhibit = unsafe { iso.core().gc_inhibit };
        let layer_token = iso.checkpoint_hooks.get().map(|h| (h, (h.begin)(cx)));
        EvalCheckpoint {
            iso: cx.iso_ptr(),
            committed: false,
            frame,
            exit_count,
            pp_excess,
            pp_top,
            vmax,
            global_ctx: ctxs.global.get(),
            toplevel_ctx: ctxs.toplevel.get(),
            exit_ctx: ctxs.exit_context.get(),
            eval_depth: ctxs.eval_depth.get(),
            bc_active: ctxs.bc_active.get(),
            bc_expr,
            bc_expr_final: ctxs.bc_expr_final.get(),
            visible: ctxs.visible.get(),
            handler_stack,
            restart_stack,
            srcref,
            intr_suspended: ctxs.intr_suspended.get(),
            intr_pending_c: ctxs.intr_pending_c.get(),
            intr_flags: ctxs.intr_flags.get(),
            expressions: ctxs.expressions.get(),
            old_cstack_limit: ctxs.old_cstack_limit.get(),
            cstack_limit: ctxs.cstack_limit.get(),
            out_sink: iso.out_sink.get(),
            err_sink: iso.err_sink.get(),
            gc_inhibit,
            layer_token,
        }
    }

    /// Disarm rollback and release the checkpoint's internal root handles.
    pub fn commit(mut self, cx: &mut Cx) {
        self.committed = true;
        if let Some((hooks, token)) = self.layer_token.take() {
            (hooks.commit)(cx, token);
        }
        self.release_globals_on(cx);
    }

    fn release_globals_on(&mut self, cx: &mut Cx) {
        let iso = cx.iso();
        iso.global_remove(self.vmax.index_checked(cx));
        iso.global_remove(self.bc_expr.index_checked(cx));
        iso.global_remove(self.handler_stack.index_checked(cx));
        iso.global_remove(self.restart_stack.index_checked(cx));
        iso.global_remove(self.srcref.index_checked(cx));
    }

    /// Roll back all evaluation state captured at [`EvalCheckpoint::begin`].
    fn rollback_now(&mut self) {
        // SAFETY: the checkpoint lives inside the `&mut Cx` call that created it,
        // so `self.iso` is live and exclusively owned by this thread.
        let iso = unsafe { self.iso.as_ref() };

        // 1. Check whether the heap or isolate was poisoned during the unwind.
        // SAFETY: no other mutable borrow of `core` is active during rollback.
        let heap_poisoned = unsafe {
            let core = iso.core();
            core.is_poisoned() || core.is_collecting()
        };
        if heap_poisoned {
            iso.mark_poisoned("heap collection panicked");
        }
        if iso.health.get() == IsolateHealth::Poisoned {
            // Do not touch heap-allocated R objects or run higher-layer rollback
            // on a poisoned isolate; only restore the non-heap value-stack frame
            // (never scope_serial) so Drop of the isolate stays clean.
            iso.restore(self.frame);
            return;
        }

        // 2. Verify RCNTXT integrity: all Rust `Unlink` guards above this
        //    checkpoint have already run during unwind, so `ctxs.global` must
        //    equal `self.global_ctx`. If a foreign/C context remained stuck on
        //    the chain above us (or the chain was corrupted), poison the isolate.
        let ctxs = iso.contexts();
        if ctxs.global.get() != self.global_ctx {
            iso.mark_poisoned("RCNTXT chain corrupted across panic unwind");
            iso.restore(self.frame);
            return;
        }

        // 3. Roll back PendingExits, PPACCT, R_PPStackTop, R_VStack, RCNTXT
        //    globals, early-frame state, sink hooks, gc_inhibit, and transient
        //    caches. Never roll back monotonic `scope_serial`.
        iso.exit_truncate(self.exit_count);
        ctxs.pp_excess.set(self.pp_excess);
        iso.capi_globals().pptop.set(self.pp_top);
        // SAFETY: the checkpoint's Globals were rooted in `iso`'s global table
        // since `begin`, so their Sexps are live (and updated by any moving GC).
        let (vmax_x, bc_expr_x, hs_x, rs_x, srcref_x) = {
            let mut cap = crate::isolate::capability(self.iso);
            let cx: &mut Cx = &mut cap;
            let vals = (
                self.vmax.bind(cx).sexp(),
                self.bc_expr.bind(cx).sexp(),
                self.handler_stack.bind(cx).sexp(),
                self.restart_stack.bind(cx).sexp(),
                self.srcref.bind(cx).sexp(),
            );
            self.release_globals_on(cx);
            vals
        };
        iso.capi_globals().vstack.set(vmax_x);

        ctxs.toplevel.set(self.toplevel_ctx);
        ctxs.exit_context.set(self.exit_ctx);
        ctxs.eval_depth.set(self.eval_depth);
        ctxs.bc_active.set(self.bc_active);
        ctxs.bc_expr.set(bc_expr_x);
        ctxs.bc_expr_final.set(self.bc_expr_final);
        ctxs.visible.set(self.visible);
        ctxs.handler_stack.set(hs_x);
        ctxs.restart_stack.set(rs_x);
        ctxs.srcref.set(srcref_x);
        ctxs.intr_suspended.set(self.intr_suspended);
        ctxs.intr_pending_c.set(self.intr_pending_c);
        ctxs.intr_flags.set(self.intr_flags);
        ctxs.early_frame.set(iso.nil);
        ctxs.early_left.set(0);
        ctxs.expressions.set(self.expressions);
        ctxs.old_cstack_limit.set(self.old_cstack_limit);
        ctxs.set_c_stack_limit(self.cstack_limit);

        iso.out_sink.set(self.out_sink);
        iso.err_sink.set(self.err_sink);
        let _ = iso.embedded_nul.take();
        if iso.has_name_cache.get() || iso.has_attr_cache.get() {
            iso.index_cache.borrow_mut().clear(&iso.has_name_cache, &iso.has_attr_cache);
        }
        // SAFETY: isolate is healthy and outside GC; restore `gc_inhibit`.
        unsafe { iso.core().gc_inhibit = self.gc_inhibit };

        // Restore ValueStack top & innermost scope (NEVER `scope_serial`!).
        iso.restore(self.frame);

        // 4. Roll back higher-layer state (e.g. `robigo-rt` Connections sinks
        //    and `RtState`). Guard against double-panic during rollback: if a
        //    rollback hook itself panics, poison the isolate cleanly.
        if let Some((hooks, token)) = self.layer_token.take() {
            let mut cap = crate::isolate::capability(self.iso);
            let cx: &mut Cx = &mut cap;
            if catch_unwind(AssertUnwindSafe(|| (hooks.rollback)(cx, token))).is_err() {
                iso.mark_poisoned("panic during checkpoint rollback");
            }
        }
    }
}

impl Drop for EvalCheckpoint {
    fn drop(&mut self) {
        if !self.committed {
            self.rollback_now();
        }
    }
}

impl Cx {
    /// Register higher-layer transactional checkpoint hooks (installed by
    /// `robigo-rt` for `Connections` sinks and `RtState`).
    pub fn set_checkpoint_hooks(&mut self, hooks: Option<CheckpointHooks>) {
        self.iso().checkpoint_hooks.set(hooks);
    }

    /// Run `f` inside a transactional [`EvalCheckpoint`] + `catch_unwind`
    /// boundary.
    ///
    /// - If the isolate is already [`IsolateHealth::Poisoned`], returns
    ///   `Err(TransactionalPanic::Poisoned { .. })` without running `f`.
    /// - If `f` returns normally (and did not poison the isolate), commits the
    ///   checkpoint and returns `Ok(val)`.
    /// - If `f` panics, `EvalCheckpoint`'s `Drop` guard rolls back all
    ///   evaluation state (keeping monotonic `scope_serial`), checks whether
    ///   the isolate or heap was poisoned, and returns either
    ///   [`TransactionalPanic::Recovered`] (safe to convert into an R error
    ///   and continue the session) or [`TransactionalPanic::Poisoned`] (the
    ///   caller must dispose of the isolate).
    pub fn run_transactional<T>(&mut self, f: impl FnOnce(&mut Cx) -> T) -> Result<T, TransactionalPanic> {
        if self.is_poisoned() {
            let reason = self.poison_reason().unwrap_or("isolate previously poisoned");
            return Err(TransactionalPanic::Poisoned { reason, message: reason.to_string() });
        }
        let mut cp = Some(EvalCheckpoint::begin(self));
        let res = catch_unwind(AssertUnwindSafe(|| {
            let out = f(self);
            if let Some(c) = cp.take() {
                c.commit(self);
            }
            out
        }));
        match res {
            Ok(v) => {
                if self.is_poisoned() {
                    let reason = self.poison_reason().unwrap_or("isolate poisoned");
                    Err(TransactionalPanic::Poisoned { reason, message: reason.to_string() })
                } else {
                    Ok(v)
                }
            }
            Err(payload) => {
                // `cp` was already dropped during unwind (running `rollback_now`),
                // or drop it explicitly here if anything somehow left it `Some`.
                drop(cp);
                let message = panic_payload_message(payload.as_ref());
                if self.health() == IsolateHealth::Poisoned {
                    let reason = self.poison_reason().unwrap_or("isolate poisoned");
                    Err(TransactionalPanic::Poisoned { reason, message })
                } else {
                    Err(TransactionalPanic::Recovered(message))
                }
            }
        }
    }
}
