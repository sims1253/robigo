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

use crate::console::SinkHook;
use crate::context::Context;
use crate::isolate::{Cx, Frame, Isolate, IsolateHealth};
use crate::root::Global;
use std::any::Any;
use std::ffi::c_int;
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
    ///
    /// `message` holds the caught panic payload when a panic unwound, or equals
    /// `reason` when the isolate was already poisoned (or poisoned without
    /// unwinding).
    Poisoned { reason: &'static str, message: String },
}

impl std::fmt::Display for TransactionalPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransactionalPanic::Recovered(msg) => write!(f, "robigo internal panic: {msg}"),
            TransactionalPanic::Poisoned { reason, message } if message == *reason => {
                write!(f, "robigo fatal panic (isolate poisoned: {reason})")
            }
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

/// Shared stack-only snapshot of scalar `Isolate` / `Contexts` / `PPACCT` /
/// `PendingExits` / sink-hook / `gc_inhibit` state.
///
/// Used directly by both [`EvalCheckpoint`] (which additionally roots `vmax`,
/// `bc_expr`, `handler_stack`, `restart_stack`, and `srcref`, plus higher-layer
/// [`CheckpointHooks`]) and [`crate::native::enter_export`]'s zero-allocation
/// panic boundary (where `bc_expr`, `handler_stack`, `restart_stack`, `srcref`,
/// and the value-stack frame are restored by their own unwind guards:
/// `bc_activation`'s `RestoreBc*`, context `Unlink`, `enter_raw`'s
/// `EndCallback`, and `R_restore_globals` at the native `LANDING`).
#[derive(Clone, Copy)]
pub(crate) struct ScalarSnapshot {
    exit_count: usize,
    pp_excess: i32,
    pp_top: i32,
    global_ctx: *mut Context,
    toplevel_ctx: *mut Context,
    exit_ctx: *mut Context,
    eval_depth: i32,
    bc_active: bool,
    bc_expr_final: bool,
    visible: bool,
    intr_suspended: c_int,
    intr_pending_c: c_int,
    intr_flags: u8,
    expressions: i32,
    old_cstack_limit: usize,
    cstack_limit: usize,
    had_early_frame: bool,
    out_sink: Option<SinkHook>,
    err_sink: Option<SinkHook>,
    gc_inhibit: u32,
}

impl ScalarSnapshot {
    #[inline(always)]
    pub(crate) fn capture(cx: &Cx) -> Self {
        let iso = cx.iso();
        let ctxs = iso.contexts();
        #[allow(unsafe_code)]
        // SAFETY: `&Cx` guarantees no mutable borrow of `core` is active.
        let gc_inhibit = unsafe { iso.core().gc_inhibit };
        ScalarSnapshot {
            exit_count: iso.exit_count(),
            pp_excess: ctxs.pp_excess.get(),
            pp_top: cx.pp_top(),
            global_ctx: ctxs.global.get(),
            toplevel_ctx: ctxs.toplevel.get(),
            exit_ctx: ctxs.exit_context.get(),
            eval_depth: ctxs.eval_depth.get(),
            bc_active: ctxs.bc_active.get(),
            bc_expr_final: ctxs.bc_expr_final.get(),
            visible: ctxs.visible.get(),
            intr_suspended: ctxs.intr_suspended.get(),
            intr_pending_c: ctxs.intr_pending_c.get(),
            intr_flags: ctxs.intr_flags.get(),
            expressions: ctxs.expressions.get(),
            old_cstack_limit: ctxs.old_cstack_limit.get(),
            cstack_limit: ctxs.cstack_limit.get(),
            had_early_frame: ctxs.early_left.get() != 0,
            out_sink: iso.out_sink.get(),
            err_sink: iso.err_sink.get(),
            gc_inhibit,
        }
    }

    /// Roll back scalar state on `iso`. Returns `false` if the isolate is
    /// poisoned or its `RCNTXT` chain was corrupted (promoting `Poisoned`).
    #[cold]
    #[inline(never)]
    pub(crate) fn rollback(self, iso: &Isolate, poison_ctx_reason: &'static str) -> bool {
        if iso.check_health() == IsolateHealth::Poisoned {
            return false;
        }
        let ctxs = iso.contexts();
        if ctxs.global.get() != self.global_ctx {
            iso.mark_poisoned(poison_ctx_reason);
            return false;
        }
        iso.exit_truncate(self.exit_count);
        ctxs.pp_excess.set(self.pp_excess);
        iso.capi_globals().pptop.set(self.pp_top);
        ctxs.toplevel.set(self.toplevel_ctx);
        ctxs.exit_context.set(self.exit_ctx);
        ctxs.eval_depth.set(self.eval_depth);
        ctxs.bc_active.set(self.bc_active);
        ctxs.bc_expr_final.set(self.bc_expr_final);
        ctxs.visible.set(self.visible);
        ctxs.intr_suspended.set(self.intr_suspended);
        ctxs.intr_pending_c.set(self.intr_pending_c);
        ctxs.intr_flags.set(self.intr_flags);
        if !self.had_early_frame {
            ctxs.early_frame.set(iso.nil);
            ctxs.early_left.set(0);
        }
        ctxs.expressions.set(self.expressions);
        ctxs.old_cstack_limit.set(self.old_cstack_limit);
        ctxs.set_c_stack_limit(self.cstack_limit);
        iso.out_sink.set(self.out_sink);
        iso.err_sink.set(self.err_sink);
        let _ = iso.embedded_nul.take();
        if iso.has_name_cache.get() || iso.has_attr_cache.get() {
            iso.index_cache.borrow_mut().clear(&iso.has_name_cache, &iso.has_attr_cache);
        }
        #[allow(unsafe_code)]
        // SAFETY: isolate is healthy and outside GC; no other mutable borrow of `core`.
        unsafe {
            iso.core().gc_inhibit = self.gc_inhibit;
        }
        true
    }
}

/// RAII rollback guard for transactional evaluation state (`#1276`).
///
/// Captures `ValueStack` top & `innermost` (never monotonic `scope_serial`),
/// [`ScalarSnapshot`] (`PendingExits`, `PPACCT`, `RCNTXT` globals, sink hooks,
/// `gc_inhibit`), rooted `Sexp` globals (`vmax`, `bc_expr`, `handler_stack`,
/// `restart_stack`, `srcref`), and higher-layer [`CheckpointHooks`] (such as
/// `robigo-rt`'s `Connections` sinks and `RtState`).
///
/// Call [`EvalCheckpoint::commit`] on normal completion or
/// [`EvalCheckpoint::rollback`] after catching a panic (passing the caller's
/// exclusive `&mut Cx` so no second capability is ever minted). Dropping
/// without calling either falls back to rolling back `robigo-rtcore` state
/// directly through `&Isolate`.
pub struct EvalCheckpoint {
    iso: NonNull<Isolate>,
    committed: bool,
    frame: Frame,
    scalars: ScalarSnapshot,
    vmax: Global,
    bc_expr: Global,
    handler_stack: Global,
    restart_stack: Global,
    srcref: Global,
    early_frame: Global,
    early_left: u32,
    layer_token: Option<(CheckpointHooks, u64)>,
}

impl EvalCheckpoint {
    /// Begin a transactional evaluation checkpoint on a healthy isolate.
    ///
    /// Invokes the higher-layer `begin` hook *before* rooting the internal
    /// `Global` handles so a panicking `begin` hook never leaks roots. If the
    /// `begin` hook panics, the isolate is poisoned before re-unwinding so
    /// [`Cx::run_transactional`] fails-stop rather than continuing on
    /// half-captured higher-layer state.
    ///
    /// # Panics
    /// Panics if the isolate is already [`IsolateHealth::Poisoned`].
    #[must_use = "a dropped EvalCheckpoint rolls back all captured evaluation state; call commit or rollback explicitly"]
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub fn begin(cx: &Cx) -> Self {
        cx.assert_healthy();
        let iso = cx.iso();
        // Run fallible higher-layer hook first before pushing any Global roots;
        // fail-stop (poison) if `begin` itself panics since no checkpoint exists
        // yet to roll back partial hook mutations.
        let layer_token = iso.checkpoint_hooks.get().map(|h| {
            let tok = match catch_unwind(AssertUnwindSafe(|| (h.begin)(cx))) {
                Ok(t) => t,
                Err(payload) => {
                    cx.poison("panic during checkpoint begin");
                    std::panic::resume_unwind(payload);
                }
            };
            (h, tok)
        });
        let frame = iso.frame();
        let scalars = ScalarSnapshot::capture(cx);
        let ctxs = iso.contexts();
        let vmax = cx.global(cx.raw_ref(iso.capi_globals().vstack.get()));
        let bc_expr = cx.global(cx.raw_ref(ctxs.bc_expr.get()));
        let handler_stack = cx.global(cx.raw_ref(ctxs.handler_stack.get()));
        let restart_stack = cx.global(cx.raw_ref(ctxs.restart_stack.get()));
        let srcref = cx.global(cx.raw_ref(ctxs.srcref.get()));
        let early_frame = cx.global(cx.raw_ref(ctxs.early_frame.get()));
        let early_left = ctxs.early_left.get();
        EvalCheckpoint {
            iso: cx.iso_ptr(),
            committed: false,
            frame,
            scalars,
            vmax,
            bc_expr,
            handler_stack,
            restart_stack,
            srcref,
            early_frame,
            early_left,
            layer_token,
        }
    }

    /// Disarm rollback and release the checkpoint's internal root handles.
    ///
    /// Runs the fallible higher-layer `commit` hook before releasing roots and
    /// arming `committed = true`. If the hook panics, `committed` is still
    /// `false`, so unwinding runs `Drop` -> `drop_fallback` (restoring the
    /// begin-time scalar snapshot, value-stack frame, and rooted globals while
    /// releasing the internal roots) before [`Cx::run_transactional`] poisons
    /// the isolate. Direct callers that invoke `commit` and catch a hook panic
    /// must poison the isolate themselves or expect begin-time evaluation
    /// state.
    pub fn commit(mut self, cx: &mut Cx) {
        if let Some((hooks, token)) = self.layer_token.take() {
            (hooks.commit)(cx, token);
        }
        self.release_globals_on(cx);
        self.committed = true;
    }

    /// Discard this checkpoint on an isolate that became poisoned mid-flight:
    /// skips higher-layer commit hooks and leaves heap roots untouched so the
    /// isolate can be dropped cleanly.
    pub(crate) fn discard_poisoned(mut self) {
        self.layer_token = None;
        self.committed = true;
    }

    /// Roll back all evaluation state captured at [`EvalCheckpoint::begin`]
    /// using the caller's exclusive `&mut Cx` (never minting a second
    /// capability).
    pub fn rollback(mut self, cx: &mut Cx) {
        self.committed = true;
        let iso = cx.iso();
        if !self.scalars.rollback(iso, "RCNTXT chain corrupted across panic unwind") {
            // Isolate is poisoned: do not touch heap objects or run higher-layer
            // rollback; only restore the non-heap value-stack frame (never
            // `scope_serial`) so isolate Drop stays clean.
            self.layer_token = None;
            iso.restore(self.frame);
            return;
        }
        let vmax_x = self.vmax.bind(cx).sexp();
        let bc_expr_x = self.bc_expr.bind(cx).sexp();
        let hs_x = self.handler_stack.bind(cx).sexp();
        let rs_x = self.restart_stack.bind(cx).sexp();
        let srcref_x = self.srcref.bind(cx).sexp();
        let early_x = self.early_frame.bind(cx).sexp();
        self.release_globals_on(cx);

        let iso = cx.iso();
        iso.capi_globals().vstack.set(vmax_x);
        let ctxs = iso.contexts();
        ctxs.bc_expr.set(bc_expr_x);
        ctxs.handler_stack.set(hs_x);
        ctxs.restart_stack.set(rs_x);
        ctxs.srcref.set(srcref_x);
        ctxs.early_frame.set(early_x);
        ctxs.early_left.set(self.early_left);
        // Restore ValueStack top & innermost scope (NEVER `scope_serial`!).
        iso.restore(self.frame);

        if let Some((hooks, token)) = self.layer_token.take()
            && catch_unwind(AssertUnwindSafe(|| (hooks.rollback)(cx, token))).is_err()
        {
            cx.poison("panic during checkpoint rollback");
        }
    }

    fn release_globals_on(&mut self, cx: &mut Cx) {
        let iso = cx.iso();
        iso.global_remove(self.vmax.index_checked(cx));
        iso.global_remove(self.bc_expr.index_checked(cx));
        iso.global_remove(self.handler_stack.index_checked(cx));
        iso.global_remove(self.restart_stack.index_checked(cx));
        iso.global_remove(self.srcref.index_checked(cx));
        iso.global_remove(self.early_frame.index_checked(cx));
    }

    /// Fallback `Drop` path when an `EvalCheckpoint` is dropped without calling
    /// [`Self::commit`], [`Self::rollback`], or [`Self::discard_poisoned`]:
    /// restores `robigo-rtcore` state directly through `&Isolate` without
    /// minting a second `&mut Cx` capability.
    fn drop_fallback(&mut self) {
        #[allow(unsafe_code)]
        // SAFETY: `EvalCheckpoint` is scoped to the isolate that created it;
        // `&Isolate` shared access is valid because all mutated fields are
        // interior-mutable (`Cell`/`RefCell`/table methods).
        let iso = unsafe { self.iso.as_ref() };
        if !self.scalars.rollback(iso, "RCNTXT chain corrupted across panic unwind") {
            iso.restore(self.frame);
            return;
        }
        let vmax_i = self.vmax.raw_index();
        let bc_expr_i = self.bc_expr.raw_index();
        let hs_i = self.handler_stack.raw_index();
        let rs_i = self.restart_stack.raw_index();
        let srcref_i = self.srcref.raw_index();
        let early_i = self.early_frame.raw_index();
        let vmax_x = iso.global_get(vmax_i);
        let bc_expr_x = iso.global_get(bc_expr_i);
        let hs_x = iso.global_get(hs_i);
        let rs_x = iso.global_get(rs_i);
        let srcref_x = iso.global_get(srcref_i);
        let early_x = iso.global_get(early_i);
        iso.global_remove(vmax_i);
        iso.global_remove(bc_expr_i);
        iso.global_remove(hs_i);
        iso.global_remove(rs_i);
        iso.global_remove(srcref_i);
        iso.global_remove(early_i);

        iso.capi_globals().vstack.set(vmax_x);
        let ctxs = iso.contexts();
        ctxs.bc_expr.set(bc_expr_x);
        ctxs.handler_stack.set(hs_x);
        ctxs.restart_stack.set(rs_x);
        ctxs.srcref.set(srcref_x);
        ctxs.early_frame.set(early_x);
        ctxs.early_left.set(self.early_left);
        iso.restore(self.frame);
    }
}

impl Drop for EvalCheckpoint {
    fn drop(&mut self) {
        if !self.committed {
            self.drop_fallback();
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
    /// - If `f` returns normally and the isolate remains healthy, commits the
    ///   checkpoint and returns `Ok(val)`. If `f` poisoned the isolate
    ///   mid-flight, skips commit hooks and returns `Poisoned`.
    /// - If `EvalCheckpoint::begin`, `f`, or `commit` panics, rolls back all
    ///   evaluation state through `self` (keeping monotonic `scope_serial`),
    ///   checks whether the isolate or heap was poisoned, and returns either
    ///   [`TransactionalPanic::Recovered`] (safe to convert into an R error
    ///   and continue the session) or [`TransactionalPanic::Poisoned`] (the
    ///   caller must dispose of the isolate).
    pub fn run_transactional<T>(&mut self, f: impl FnOnce(&mut Cx) -> T) -> Result<T, TransactionalPanic> {
        if self.is_poisoned() {
            let reason = self.poison_reason().unwrap_or("isolate previously poisoned");
            return Err(TransactionalPanic::Poisoned { reason, message: reason.to_string() });
        }
        let mut cp: Option<EvalCheckpoint> = None;
        let res = catch_unwind(AssertUnwindSafe(|| {
            cp = Some(EvalCheckpoint::begin(self));
            f(self)
        }));
        match res {
            Ok(v) => {
                if self.is_poisoned() {
                    if let Some(c) = cp.take() {
                        c.discard_poisoned();
                    }
                    let reason = self.poison_reason().unwrap_or("isolate poisoned");
                    return Err(TransactionalPanic::Poisoned { reason, message: reason.to_string() });
                }
                if let Some(c) = cp.take()
                    && let Err(payload) = catch_unwind(AssertUnwindSafe(|| c.commit(self)))
                {
                    let message = panic_payload_message(payload.as_ref());
                    if !self.is_poisoned() {
                        // A panicking commit hook cannot roll back the higher
                        // layer (its token was already consumed): fail-stop.
                        self.poison("panic during checkpoint commit");
                    }
                    let reason = self.poison_reason().unwrap_or("panic during checkpoint commit");
                    return Err(TransactionalPanic::Poisoned { reason, message });
                }
                if self.is_poisoned() {
                    let reason = self.poison_reason().unwrap_or("isolate poisoned");
                    return Err(TransactionalPanic::Poisoned { reason, message: reason.to_string() });
                }
                Ok(v)
            }
            Err(payload) => {
                // `cp` was captured by mutable reference, so Drop never ran
                // during unwinding: roll the checkpoint back explicitly here
                // through `self` now that the unwind has completed.
                if let Some(c) = cp.take() {
                    c.rollback(self);
                }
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
