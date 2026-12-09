//! GNU R's limits at R entries, with its messages (docs/g3.md §12, last
//! row): the evaluation depth (`options(expressions=)`, `eval.c`), the C
//! stack (`R_CheckStack`, `errors.c`), robigo's value stack (GNU R's byte
//! code node stack, whose message it reports) and the user-interrupt poll
//! (`R_CheckUserInterrupt`). The evaluator (V1) calls them where GNU R
//! does: `eval` increments the depth and checks the C stack for every call
//! it evaluates.
//!
//! GNU R signals these as condition objects
//! (`errors.c:R_InitConditions`, `R_makeCStackOverflowError`): classes
//! `stackOverflowError` with `expressionStackOverflowError`,
//! `CStackOverflowError` or `nodeStackOverflowError`, raised here through
//! [`Cx::error_condition_call`].

use crate::exit::{Exit, ExitKind, RError, RResult};
use crate::isolate::Cx;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

/// GNU R's `StartTime` and `setTimeLimit`/`setSessionTimeLimit` state
/// (`sysutils.c`: `cpuLimit`, `elapsedLimit`, `cpuLimitValue`,
/// `elapsedLimitValue`, `cpuLimit2`, `elapsedLimit2`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeLimits {
    start_time: f64,
    cpu_limit: f64,
    elapsed_limit: f64,
    cpu_limit_value: f64,
    elapsed_limit_value: f64,
    cpu_limit2: f64,
    elapsed_limit2: f64,
    check_count: u8,
    check_time: f64,
}

impl TimeLimits {
    pub(crate) fn new() -> Self {
        Self {
            start_time: current_time_secs(),
            cpu_limit: -1.0,
            elapsed_limit: -1.0,
            cpu_limit_value: -1.0,
            elapsed_limit_value: -1.0,
            cpu_limit2: -1.0,
            elapsed_limit2: -1.0,
            check_count: 0,
            check_time: 0.0,
        }
    }
}

/// Wall-clock seconds since UNIX epoch (`times.c:currentTime`), 0.0 under Miri.
fn current_time_secs() -> f64 {
    if cfg!(miri) {
        return 0.0;
    }
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as f64 + 1e-9 * d.subsec_nanos() as f64,
        Err(e) => {
            let d = e.duration();
            if d.subsec_nanos() == 0 {
                -(d.as_secs() as f64)
            } else {
                -(d.as_secs() as f64 + 1.0) + 1e-9 * (1_000_000_000 - d.subsec_nanos()) as f64
            }
        }
    }
}

/// `Cstack_info()`'s numbers ([`Cx::c_stack_info`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CStackInfo {
    /// `R_CStackLimit`; None when unlimited (GNU R's NA).
    pub limit: Option<usize>,
    /// The C stack in use, measured at the caller's frame.
    pub usage: isize,
    /// `R_CStackDir`.
    pub dir: isize,
}

/// The evaluation depth an R entry saved (`depthsave`), to restore as it
/// returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalDepth(i32);

/// GNU R's message for `R_Expressions` (errors.c, `EXPR_SO_MSG`).
pub const EXPR_SO_MSG: &str = "evaluation nested too deeply: infinite recursion / options(expressions=)?";
/// GNU R's message for its node stack (errors.c, `NODE_SO_MSG`), which
/// robigo's value stack reports.
pub const NODE_SO_MSG: &str = "node stack overflow";

/// `R_expressionStackOverflowError` (errors.c:R_InitConditions): what an
/// evaluation past `R_Expressions` signals, with a NULL call.
pub const EXPR_SO: crate::ErrorCond<'static> = crate::ErrorCond {
    class: "stackOverflowError",
    subclass: Some("expressionStackOverflowError"),
    msg: EXPR_SO_MSG.as_bytes(),
    fields: &[],
    exit_only: false,
};

/// GNU R's message for its protect stack (errors.c, `PROT_SO_MSG`).
pub const PROT_SO_MSG: &str = "protect(): protection stack overflow";

/// `R_protectStackOverflowError` (errors.c:R_InitConditions): what a
/// `PROTECT` past `R_PPStackSize` signals (`R_signal_protect_error`), with
/// a NULL call.
pub const PROT_SO: crate::ErrorCond<'static> = crate::ErrorCond {
    class: "stackOverflowError",
    subclass: Some("protectStackOverflowError"),
    msg: PROT_SO_MSG.as_bytes(),
    fields: &[],
    exit_only: false,
};

/// `R_nodeStackOverflowError` (errors.c:R_InitConditions): what an R entry
/// signals when robigo's value stack, GNU R's node stack, is full.
pub const NODE_SO: crate::ErrorCond<'static> = crate::ErrorCond {
    class: "stackOverflowError",
    subclass: Some("nodeStackOverflowError"),
    msg: NODE_SO_MSG.as_bytes(),
    fields: &[],
    exit_only: false,
};

impl Cx {
    /// `INCREMENT_EVAL_DEPTH()` and `R_CheckStack()`, as `eval` does for
    /// every call: one level deeper, and GNU R's errors past
    /// `R_Expressions` or near the C stack's limit. Restore the depth with
    /// [`Cx::eval_depth_leave`] on return (an exit restores it at its
    /// stop, from the record there).
    pub fn eval_depth_enter(&mut self) -> RResult<EvalDepth> {
        let st = self.ctxs();
        let save = st.eval_depth.get();
        // R: eval.c:INCREMENT_EVAL_DEPTH (saturating: `set_expressions`
        // leaves the range to `options`)
        let depth = save.saturating_add(1);
        st.eval_depth.set(depth);
        if depth > st.expressions.get() {
            // R: eval.c:handle_eval_depth_overflow ("This bump of
            // R_Expressions doesn't really work in many cases ...")
            st.expressions.set(st.expressions_keep.get().saturating_add(500));
            // a NULL call, so the handler does not deparse it
            return Err(self.error_condition_call(None, &EXPR_SO));
        }
        self.check_c_stack()?;
        Ok(EvalDepth(save))
    }

    /// `R_EvalDepth = depth` for an evaluation `depth` levels deep, with
    /// `INCREMENT_EVAL_DEPTH`'s error past `R_Expressions` and
    /// `R_CheckStack()`: the VM's form of [`Cx::eval_depth_enter`], which
    /// knows the depth of each of its evaluation points statically
    /// (docs/g3.md §9.1, the `Eval` profile).
    #[inline]
    pub fn eval_depth_at(&mut self, depth: i32) -> RResult<()> {
        let st = self.ctxs();
        st.eval_depth.set(depth);
        if depth > st.expressions.get() {
            return Err(self.eval_depth_overflow());
        }
        self.check_c_stack()
    }

    /// `handle_eval_depth_overflow`.
    #[cold]
    #[inline(never)]
    fn eval_depth_overflow(&mut self) -> RError {
        let st = self.ctxs();
        // R: eval.c:handle_eval_depth_overflow ("This bump of
        // R_Expressions doesn't really work in many cases ...")
        st.expressions.set(st.expressions_keep.get() + 500);
        // a NULL call, so the handler does not deparse it
        self.error_condition_call(None, &EXPR_SO)
    }

    /// `R_EvalDepth = depth`, unchecked: an R entry restoring the depth it
    /// saved, or the VM setting the depth of an evaluation point it already
    /// checked.
    #[inline(always)]
    pub fn set_eval_depth(&self, depth: i32) {
        self.ctxs().eval_depth.set(depth);
    }

    /// Restore the depth an R entry saved (`R_EvalDepth = depthsave`).
    pub fn eval_depth_leave(&mut self, saved: EvalDepth) {
        self.ctxs().eval_depth.set(saved.0);
    }

    /// `R_EvalDepth`.
    pub fn eval_depth(&self) -> i32 {
        self.ctxs().eval_depth.get()
    }

    /// `R_Expressions`, the depth limit in force (`R_Expressions_keep + 500`
    /// while an overflow is handled).
    pub fn expressions(&self) -> i32 {
        self.ctxs().expressions.get()
    }

    /// `options(expressions = n)`: `R_Expressions = R_Expressions_keep = n`
    /// (the option's own checks are `options`').
    pub fn set_expressions(&mut self, n: i32) {
        let st = self.ctxs();
        st.expressions.set(n);
        st.expressions_keep.set(n);
    }

    /// `R_CheckStack()`: GNU R's error when the C stack in use exceeds
    /// `R_CStackLimit` (95% of the thread's stack). While the error is
    /// handled the limit is divided by 0.95, back to the whole stack
    /// (`R_SignalCStackOverflow`: "We have 5% head room because we reduced
    /// R_CStackLimit to 95% of the initial value"), and an exit's stop
    /// restores it.
    #[inline]
    pub fn check_c_stack(&mut self) -> RResult<()> {
        self.check_c_stack_extra(0)
    }

    /// Whether `bytes` more of the C stack stay within `R_CStackLimit`: a
    /// probe that signals nothing (a caller choosing a path that uses less
    /// stack than one that checks).
    pub fn c_stack_headroom(&self, bytes: usize) -> bool {
        self.c_stack_headroom_checker(bytes)()
    }

    /// Snapshot the current C-stack headroom predicate into a closure that does
    /// not borrow `self` (for streaming parsers whose `getc` callback borrows
    /// `&mut Cx`). Note that `cstack_limit` is snapshotted at creation time;
    /// if a warning handler raises and handles a C-stack overflow mid-parse,
    /// the checker retains the conservative pre-raise limit.
    pub fn c_stack_headroom_checker(&self, bytes: usize) -> impl Fn() -> bool + 'static {
        let g = &self.ctxs().cstack;
        let limit = g.limit();
        let start = g.start();
        let dir = g.dir();
        move || {
            if limit == usize::MAX {
                return true;
            }
            let usage = c_stack_usage(start, dir);
            isize::try_from(bytes).ok().and_then(|b| usage.checked_add(b)).is_some_and(|u| u <= limit as isize)
        }
    }

    /// `R_CheckStack2(extra)`: [`Cx::check_c_stack`] for a caller about to
    /// use `extra` more bytes.
    pub fn check_c_stack_extra(&mut self, extra: usize) -> RResult<()> {
        let g = &self.ctxs().cstack;
        let limit = g.limit();
        if limit == usize::MAX {
            return Ok(());
        }
        let usage = c_stack_usage(g.start(), g.dir());
        // R: errors.c:R_CheckStack2 (an `extra` or a sum past isize::MAX is
        // "too much")
        let usage = isize::try_from(extra).ok().and_then(|x| usage.checked_add(x)).unwrap_or(isize::MAX);
        if usage > limit as isize { Err(self.signal_c_stack_overflow(usage)) } else { Ok(()) }
    }

    /// `R_OldCStackLimit != 0`: a C stack overflow is being handled (the
    /// limit raised by [`Cx::check_c_stack`]'s error until an exit's stop
    /// puts it back). `jump_to_top_ex` then runs no `options(error)`.
    pub fn c_stack_overflow_pending(&self) -> bool {
        self.ctxs().old_cstack_limit.get() != 0
    }

    /// `Cstack_info()`'s numbers.
    pub fn c_stack_info(&self) -> CStackInfo {
        let g = &self.ctxs().cstack;
        let limit = g.limit();
        CStackInfo {
            limit: (limit != usize::MAX).then_some(limit),
            usage: c_stack_usage(g.start(), g.dir()),
            dir: g.dir() as isize,
        }
    }

    /// `R_SignalCStackOverflow(usage)`.
    #[cold]
    #[inline(never)]
    pub fn signal_c_stack_overflow(&mut self, usage: isize) -> RError {
        let st = self.ctxs();
        // R: errors.c:R_SignalCStackOverflow
        if st.old_cstack_limit.get() == 0 {
            st.old_cstack_limit.set(st.cstack.limit());
            st.cstack.set_limit((st.cstack.limit() as f64 / 0.95) as usize);
        }
        // R: errors.c:R_makeCStackOverflowError (C_SO_msg_fmt, not
        // translated; a NULL call), the usage a double field; calling
        // handlers are skipped (R_signalErrorConditionEx's exitOnly)
        let msg = format!("C stack usage  {usage} is too close to the limit");
        self.scope(|cx, s| {
            let o = s.out(cx);
            let u = o.root();
            if let Err(e) = cx.build_scalar(o, usage as f64) {
                return e;
            }
            let cond = crate::ErrorCond {
                class: "stackOverflowError",
                subclass: Some("CStackOverflowError"),
                msg: msg.as_bytes(),
                fields: &[("usage", u)],
                exit_only: true,
            };
            cx.error_condition_call(None, &cond)
        })
    }

    /// GNU R's node-stack check for robigo's value stack: an R entry about
    /// to use `slots` more value-stack slots raises "node stack overflow"
    /// against the current call instead of overflowing (the last resort is
    /// the stack's panic).
    #[inline]
    pub fn check_value_stack(&mut self, slots: usize) -> RResult<()> {
        if self.stack_headroom() >= slots { Ok(()) } else { Err(self.error_condition(&NODE_SO)) }
    }

    /// Per-isolate lvalue pointer for `Defn.h`'s `R_interrupts_suspended`.
    pub fn intr_suspended_ptr(&self) -> *mut std::ffi::c_int {
        self.ctxs().intr_suspended.as_ptr()
    }

    /// Per-isolate lvalue pointer for `Defn.h`'s `R_interrupts_pending`.
    pub fn intr_pending_ptr(&self) -> *mut std::ffi::c_int {
        self.ctxs().intr_pending_c.as_ptr()
    }

    /// `R_interrupts_suspended`.
    pub fn interrupts_suspended(&self) -> bool {
        self.ctxs().intr_suspended.get() != 0
            || (self.iso().process_interrupts.get() && R_interrupts_suspended.load(Ordering::Relaxed) != 0)
    }

    /// Suspend or resume interrupts (`BEGIN_SUSPEND_INTERRUPTS`); a record
    /// saves the state when it is pushed and an exit's stop restores it.
    pub fn set_interrupts_suspended(&mut self, on: bool) {
        self.ctxs().intr_suspended.set(std::ffi::c_int::from(on));
        if self.iso().process_interrupts.get() {
            R_interrupts_suspended.store(i32::from(on), Ordering::Relaxed);
        }
    }

    /// Mark a user interrupt pending (`R_interrupts_pending = 1`, what the
    /// SIGINT handler does): the next poll takes it.
    pub fn set_interrupt_pending(&mut self) {
        let st = self.ctxs();
        st.intr_flags.set(st.intr_flags.get() | INTR_PENDING);
        st.intr_pending_c.set(1);
        if self.iso().process_interrupts.get() {
            R_interrupts_pending.store(1, Ordering::Relaxed);
        }
    }

    /// Fold process-wide signal and exported C-symbol pending flags (only when
    /// this isolate owns [`ProcessRuntime`]) plus per-isolate `Defn.h` C flags
    /// into the isolate's interrupt flags without clearing
    /// `R_interrupts_pending` while interrupts may still be suspended.
    #[inline]
    fn pickup_pending_interrupt(&self) {
        let st = self.ctxs();
        if self.iso().process_interrupts.get() {
            if SIGINT.load(Ordering::Relaxed) && SIGINT.swap(false, Ordering::Relaxed) {
                st.intr_flags.set(st.intr_flags.get() | INTR_PENDING);
                st.intr_pending_c.set(1);
                R_interrupts_pending.store(1, Ordering::Relaxed);
            }
            if R_interrupts_pending.load(Ordering::Relaxed) != 0 {
                st.intr_flags.set(st.intr_flags.get() | INTR_PENDING);
                st.intr_pending_c.set(1);
            }
        }
        if st.intr_pending_c.get() != 0 {
            st.intr_flags.set(st.intr_flags.get() | INTR_PENDING);
        }
    }

    /// `R_CheckUserInterrupt()`: [`Cx::check_c_stack`], then, unless
    /// interrupts are suspended (`R_interrupts_suspended`), check time limits
    /// (`R_CheckTimeLimits`) and take a pending interrupt (a SIGINT
    /// [`note_sigint`] noted, or [`Cx::set_interrupt_pending`]) through the
    /// isolate's interrupt hook ([`crate::Hooks::interrupt`], `onintr`): the
    /// condition system's handlers, then its jump to the top level, or `Ok`
    /// when a handler invoked the `resume` restart.
    pub fn check_user_interrupt(&mut self) -> RResult<()> {
        self.check_c_stack()?;
        self.pickup_pending_interrupt();
        let st = self.ctxs();
        let flags = st.intr_flags.get();
        // Fast path: 1-byte load on `Contexts`, never touching `TimeLimits`
        // unless a time limit or interrupt is actually active.
        if flags == 0 || self.interrupts_suspended() {
            return Ok(());
        }
        self.check_user_interrupt_slow()
    }

    #[cold]
    #[inline(never)]
    fn check_user_interrupt_slow(&mut self) -> RResult<()> {
        // R: errors.c:R_CheckUserInterrupt — R_ProcessEvents (time limits)
        // runs before checking R_interrupts_pending.
        if (self.ctxs().intr_flags.get() & TIME_LIMIT_ACTIVE) != 0 {
            self.check_time_limits_slow()?;
        }
        let st = self.ctxs();
        let flags = st.intr_flags.get();
        if (flags & INTR_PENDING) == 0 || self.interrupts_suspended() {
            return Ok(());
        }
        st.intr_flags.set(flags & !INTR_PENDING);
        st.intr_pending_c.set(0);
        if self.iso().process_interrupts.get() {
            R_interrupts_pending.store(0, Ordering::Relaxed);
        }
        let hook = self.iso().hooks.get().interrupt;
        hook(self)
    }

    /// `R_getProcTime(data)`: `[user.self, sys.self, elapsed, user.child, sys.child]`.
    // R: unix/sys-unix.c:R_getProcTime
    pub fn proc_time(&self) -> [f64; 5] {
        let start = self.iso().time_limits.get().start_time;
        let et = current_time_secs() - start;
        let elapsed = 1e-3 * (1000.0 * et).round_ties_even();
        let (u_self, s_self, u_child, s_child) = crate::clib::getrusage_times();
        [u_self, s_self, elapsed, u_child, s_child]
    }

    fn set_time_limit_active(&self, active: bool) {
        let st = self.ctxs();
        let flags = st.intr_flags.get();
        st.intr_flags.set(if active { flags | TIME_LIMIT_ACTIVE } else { flags & !TIME_LIMIT_ACTIVE });
    }

    /// `resetTimeLimits()`: recompute active `elapsedLimit` and `cpuLimit` from
    /// the configured per-expression and session limits. Called at the start of
    /// each top-level REPL iteration (`repl.rs`, matching `main.c:R_ReplIteration`).
    // R: sysutils.c:resetTimeLimits
    pub fn reset_time_limits(&self) {
        if !self.iso().time_limits_configured.get() && (self.ctxs().intr_flags.get() & TIME_LIMIT_ACTIVE) == 0 {
            return;
        }
        let mut tl = self.iso().time_limits.get();
        if tl.cpu_limit_value <= 0.0
            && tl.elapsed_limit_value <= 0.0
            && tl.cpu_limit2 <= 0.0
            && tl.elapsed_limit2 <= 0.0
        {
            tl.cpu_limit = -1.0;
            tl.elapsed_limit = -1.0;
            self.iso().time_limits.set(tl);
            self.iso().time_limits_configured.set(false);
            self.set_time_limit_active(false);
            return;
        }
        let data = self.proc_time();
        tl.elapsed_limit = if tl.elapsed_limit_value > 0.0 { data[2] + tl.elapsed_limit_value } else { -1.0 };
        if tl.elapsed_limit2 > 0.0 && (tl.elapsed_limit <= 0.0 || tl.elapsed_limit2 < tl.elapsed_limit) {
            tl.elapsed_limit = tl.elapsed_limit2;
        }
        tl.cpu_limit =
            if tl.cpu_limit_value > 0.0 { data[0] + data[1] + data[3] + data[4] + tl.cpu_limit_value } else { -1.0 };
        if tl.cpu_limit2 > 0.0 && (tl.cpu_limit <= 0.0 || tl.cpu_limit2 < tl.cpu_limit) {
            tl.cpu_limit = tl.cpu_limit2;
        }
        let active = tl.cpu_limit > 0.0 || tl.elapsed_limit > 0.0;
        self.iso().time_limits.set(tl);
        self.set_time_limit_active(active);
    }

    /// `do_setTimeLimit` state update.
    // R: sysutils.c:do_setTimeLimit
    pub fn set_time_limit(&self, cpu: f64, elapsed: f64, transient: bool) {
        let mut tl = self.iso().time_limits.get();
        let (old_cpu, old_elapsed) = (tl.cpu_limit_value, tl.elapsed_limit_value);
        tl.cpu_limit_value = if cpu.is_finite() && cpu > 0.0 { cpu } else { -1.0 };
        tl.elapsed_limit_value = if elapsed.is_finite() && elapsed > 0.0 { elapsed } else { -1.0 };
        self.iso().time_limits.set(tl);
        self.iso().time_limits_configured.set(true);
        self.reset_time_limits();
        if transient {
            let mut tl = self.iso().time_limits.get();
            tl.cpu_limit_value = old_cpu;
            tl.elapsed_limit_value = old_elapsed;
            self.iso().time_limits.set(tl);
        }
    }

    /// `do_setSessionTimeLimit` state update.
    // R: sysutils.c:do_setSessionTimeLimit
    pub fn set_session_time_limit(&self, cpu: f64, elapsed: f64) {
        let data = self.proc_time();
        let mut tl = self.iso().time_limits.get();
        tl.cpu_limit2 = if cpu.is_finite() && cpu > 0.0 { cpu + data[0] + data[1] + data[3] + data[4] } else { -1.0 };
        tl.elapsed_limit2 = if elapsed.is_finite() && elapsed > 0.0 { elapsed + data[2] } else { -1.0 };
        self.iso().time_limits.set(tl);
        self.iso().time_limits_configured.set(true);
    }

    /// `R_CheckTimeLimits()`: raise GNU R's time-limit error when the active
    /// elapsed or CPU limit has been exceeded.
    // R: sysutils.c:R_CheckTimeLimits
    #[inline]
    pub fn check_time_limits(&mut self) -> RResult<()> {
        if (self.ctxs().intr_flags.get() & TIME_LIMIT_ACTIVE) == 0 {
            return Ok(());
        }
        self.check_time_limits_slow()
    }

    #[cold]
    #[inline(never)]
    fn check_time_limits_slow(&mut self) -> RResult<()> {
        const TIME_CHECK_SKIP: u8 = 5;
        const TIME_CHECK_DELTA: f64 = 0.05;
        let mut tl = self.iso().time_limits.get();
        if tl.check_count < TIME_CHECK_SKIP {
            tl.check_count += 1;
            self.iso().time_limits.set(tl);
            return Ok(());
        }
        tl.check_count = 0;
        let tm = current_time_secs();
        if tm < tl.check_time {
            self.iso().time_limits.set(tl);
            return Ok(());
        }
        tl.check_time = tm + TIME_CHECK_DELTA;
        self.iso().time_limits.set(tl);

        let data = self.proc_time();
        let cpu = data[0] + data[1] + data[3] + data[4];
        if tl.elapsed_limit > 0.0 && data[2] > tl.elapsed_limit {
            tl.cpu_limit = -1.0;
            tl.elapsed_limit = -1.0;
            self.set_time_limit_active(false);
            if tl.elapsed_limit2 > 0.0 && data[2] > tl.elapsed_limit2 {
                tl.elapsed_limit2 = -1.0;
                self.iso().time_limits.set(tl);
                return Err(self.error("reached session elapsed time limit"));
            }
            self.iso().time_limits.set(tl);
            return Err(self.error("reached elapsed time limit"));
        }
        if tl.cpu_limit > 0.0 && cpu > tl.cpu_limit {
            tl.cpu_limit = -1.0;
            tl.elapsed_limit = -1.0;
            self.set_time_limit_active(false);
            if tl.cpu_limit2 > 0.0 && cpu > tl.cpu_limit2 {
                tl.cpu_limit2 = -1.0;
                self.iso().time_limits.set(tl);
                return Err(self.error("reached session CPU time limit"));
            }
            self.iso().time_limits.set(tl);
            return Err(self.error("reached CPU time limit"));
        }
        Ok(())
    }

    /// Take a pending user interrupt (a SIGINT [`note_sigint`] noted, or
    /// [`Cx::set_interrupt_pending`]) unless interrupts are suspended,
    /// without running the hook: true when there was one, which the caller
    /// then delivers (it is no longer pending). The console's read takes it
    /// so (sys-std.c's `handleInterrupt`, `onintrNoResume`).
    #[inline]
    pub fn take_user_interrupt(&mut self) -> bool {
        self.pickup_pending_interrupt();
        let st = self.ctxs();
        let flags = st.intr_flags.get();
        if (flags & INTR_PENDING) == 0 || self.interrupts_suspended() {
            return false;
        }
        st.intr_flags.set(flags & !INTR_PENDING);
        st.intr_pending_c.set(0);
        if self.iso().process_interrupts.get() {
            R_interrupts_pending.store(0, Ordering::Relaxed);
        }
        true
    }

    /// Whether a user interrupt (a SIGINT or [`Cx::set_interrupt_pending`])
    /// or active time limit is waiting and interrupts are not suspended,
    /// without consuming it.
    #[inline(always)]
    pub fn has_pending_interrupt(&self) -> bool {
        let st = self.ctxs();
        let proc_pending = self.iso().process_interrupts.get()
            && (SIGINT.load(Ordering::Relaxed) || R_interrupts_pending.load(Ordering::Relaxed) != 0);
        !self.interrupts_suspended() && (st.intr_flags.get() != 0 || st.intr_pending_c.get() != 0 || proc_pending)
    }

    /// The interrupt hook's default ([`crate::Hooks::interrupt`]): an exit
    /// of kind [`ExitKind::Interrupt`] to the top level, with no condition
    /// signalled.
    pub fn interrupt_exit(&mut self) -> RError {
        self.exit(Exit::new(ExitKind::Interrupt))
    }
}

const INTR_PENDING: u8 = 1 << 0;
const TIME_LIMIT_ACTIVE: u8 = 1 << 1;

/// GNU R's `R_interrupts_suspended` (`extern Rboolean R_interrupts_suspended`):
/// mirrored from the active isolate's `intr_suspended` for C packages that read
/// the symbol directly (e.g. `rlang`).
// SAFETY: unique C API data symbol exported for native R packages (R_ext/Error.h / Defn.h).
#[allow(unsafe_code, non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static R_interrupts_suspended: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// GNU R's `R_interrupts_pending` (`extern int R_interrupts_pending`):
/// C packages (e.g. `rlang`'s `r_interrupt()`) set this to 1 before calling
/// `R_CheckUserInterrupt()`.
// SAFETY: unique C API data symbol exported for native R packages (R_ext/Error.h / Defn.h).
#[allow(unsafe_code, non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static R_interrupts_pending: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// A SIGINT arrived and no poll has taken it yet: process state, as a
/// signal is the process's ([`note_sigint`]).
static SIGINT: AtomicBool = AtomicBool::new(false);

/// Address of the single `Isolate` that currently owns standalone process
/// interrupt routing (`SIGINT` and the legacy C data symbols
/// `R_interrupts_pending` / `R_interrupts_suspended`), or `0` when unclaimed.
static PROCESS_RUNTIME_OWNER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Standalone process-runtime interrupt routing namespace (`#1272`).
///
/// By default every [`crate::OwnedIsolate`] uses strictly per-isolate interrupt
/// flags so concurrent isolates cannot trigger or suppress each other's
/// interrupts. A standalone front end (such as the `robigo` CLI) calls
/// [`ProcessRuntime::claim`] on its sole isolate to bridge process-wide
/// `SIGINT` and legacy `extern int R_interrupts_pending`/`R_interrupts_suspended`
/// symbols; ownership is released automatically when that [`crate::OwnedIsolate`]
/// drops (or via [`ProcessRuntime::release`]).
pub struct ProcessRuntime;

impl ProcessRuntime {
    /// Claim standalone process interrupt routing for `owned`. Returns `true`
    /// if claimed (or already owned by `owned`), `false` if another isolate
    /// currently owns it.
    pub fn claim(owned: &mut crate::OwnedIsolate) -> bool {
        let cx = owned.cx();
        if cx.iso().process_interrupts.get() {
            return true;
        }
        let addr = cx.iso_ptr().as_ptr() as usize;
        if PROCESS_RUNTIME_OWNER.compare_exchange(0, addr, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        cx.iso().process_interrupts.set(true);
        R_interrupts_suspended.store(i32::from(cx.ctxs().intr_suspended.get() != 0), Ordering::Relaxed);
        R_interrupts_pending.store(i32::from(cx.ctxs().intr_pending_c.get() != 0), Ordering::Relaxed);
        true
    }

    /// Release standalone process interrupt routing if held by `owned`.
    pub fn release(owned: &mut crate::OwnedIsolate) {
        let cx = owned.cx();
        if !cx.iso().process_interrupts.get() {
            return;
        }
        let addr = cx.iso_ptr().as_ptr() as usize;
        cx.iso().process_interrupts.set(false);
        R_interrupts_suspended.store(0, Ordering::Relaxed);
        R_interrupts_pending.store(0, Ordering::Relaxed);
        let _ = PROCESS_RUNTIME_OWNER.compare_exchange(addr, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// GNU R's `handleInterrupt` (main.c), the SIGINT handler's work:
/// `R_interrupts_pending = 1`, noted for the next
/// [`Cx::check_user_interrupt`] to take. Async-signal-safe: one atomic
/// store.
pub fn note_sigint() {
    SIGINT.store(true, Ordering::Relaxed);
}

/// Non-destructive check of whether a SIGINT arrived since the last
/// [`Cx::take_user_interrupt`] (for breaking out of blocking I/O waits
/// before delivering the interrupt at a `Cx` boundary).
#[inline]
pub fn sigint_pending() -> bool {
    SIGINT.load(Ordering::Relaxed)
}

/// `R_CStackDir * (R_CStackStart - (uintptr_t) &dummy)`: the C stack in
/// use, measured at the caller's frame.
#[inline(always)]
fn c_stack_usage(start: usize, dir: std::ffi::c_int) -> isize {
    let dummy = 0u8;
    let here = std::hint::black_box(&dummy) as *const u8 as usize;
    dir as isize * (start as isize).wrapping_sub(here as isize)
}

/// One set of GNU R's C stack words: `R_CStackStart`, `R_CStackLimit`
/// (`(uintptr_t) -1`: none) and `R_CStackDir` (Rinterface.h, Defn.h), laid
/// out as three consecutive words so that one pointer reaches all three.
#[repr(C)]
pub struct CStackWords {
    start: AtomicUsize,
    limit: AtomicUsize,
    dir: AtomicI32,
}

const WORD: usize = std::mem::size_of::<usize>();
const _: () = assert!(
    std::mem::offset_of!(CStackWords, start) == 0
        && std::mem::offset_of!(CStackWords, limit) == WORD
        && std::mem::offset_of!(CStackWords, dir) == 2 * WORD
);

// The process's words, which packages declare `extern` themselves, read and
// set (rJava's `init.c` measures the stack from them and lowers
// `R_CStackLimit` after the JVM adds guard pages): one block of data whose
// three words are the symbols `R_CStackStart`, `R_CStackLimit` and
// `R_CStackDir`, with GNU R's initial values (-1, -1, 1). Rust has no way to
// give one static three symbols, so the assembler lays the block out
// (`global_asm!` is unsafe code, hence the module).
#[cfg(not(miri))]
#[allow(unsafe_code)]
mod process_words {
    use super::{CStackWords, WORD};

    #[cfg(target_vendor = "apple")]
    // SAFETY: data only (no code); the layout matches CStackWords (checked above).
    std::arch::global_asm!(
        ".section __DATA,__data",
        ".p2align 3",
        ".globl _R_CStackStart",
        ".globl _R_CStackLimit",
        ".globl _R_CStackDir",
        "_R_CStackStart: .fill {w}, 1, 0xff",
        "_R_CStackLimit: .fill {w}, 1, 0xff",
        "_R_CStackDir: .long 1",
        ".fill {pad}, 1, 0",
        w = const WORD,
        pad = const std::mem::size_of::<CStackWords>() - 2 * WORD - 4,
    );
    #[cfg(target_os = "windows")]
    // SAFETY: data only (no code); the layout matches CStackWords (checked above).
    std::arch::global_asm!(
        ".data",
        ".p2align 3",
        ".globl R_CStackStart",
        ".globl R_CStackLimit",
        ".globl R_CStackDir",
        "R_CStackStart: .fill {w}, 1, 0xff",
        "R_CStackLimit: .fill {w}, 1, 0xff",
        "R_CStackDir: .long 1",
        ".fill {pad}, 1, 0",
        w = const WORD,
        pad = const std::mem::size_of::<CStackWords>() - 2 * WORD - 4,
    );
    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    // SAFETY: data only (no code); the layout matches CStackWords (checked above).
    std::arch::global_asm!(
        ".pushsection .data.R_CStackStart,\"aw\"",
        ".p2align 3",
        ".globl R_CStackStart",
        ".globl R_CStackLimit",
        ".globl R_CStackDir",
        ".type R_CStackStart, @object",
        ".type R_CStackLimit, @object",
        ".type R_CStackDir, @object",
        ".size R_CStackStart, {w}",
        ".size R_CStackLimit, {w}",
        ".size R_CStackDir, 4",
        "R_CStackStart: .fill {w}, 1, 0xff",
        "R_CStackLimit: .fill {w}, 1, 0xff",
        "R_CStackDir: .long 1",
        ".fill {pad}, 1, 0",
        ".popsection",
        w = const WORD,
        pad = const std::mem::size_of::<CStackWords>() - 2 * WORD - 4,
    );
}

#[cfg(not(miri))]
#[allow(unsafe_code)]
// SAFETY: `R_CStackStart` is the block the global_asm above lays out, which
// has CStackWords' size, alignment and layout, holds valid atomics (any bit
// pattern is), and lives for the whole process; every access goes through
// the atomics, so sharing it with C code and between threads is sound.
unsafe extern "C" {
    /// The process's C stack words (the symbols `R_CStackStart`,
    /// `R_CStackLimit`, `R_CStackDir`), which the isolate that holds them
    /// ([`CStack`]) reads: the first one made while no other holds them, so
    /// in a session the main one.
    #[link_name = "R_CStackStart"]
    pub safe static PROCESS_CSTACK_WORDS: CStackWords;
}
/// Miri runs no assembler: the words are an ordinary static there.
#[cfg(miri)]
pub static PROCESS_CSTACK_WORDS: CStackWords =
    CStackWords { start: AtomicUsize::new(usize::MAX), limit: AtomicUsize::new(usize::MAX), dir: AtomicI32::new(1) };

/// Whether an isolate holds the process's C stack words.
static CSTACK_HELD: AtomicBool = AtomicBool::new(false);

/// An isolate's C stack check: one pointer to its words, the process's
/// ([`PROCESS_CSTACK_WORDS`]) if it holds them, else a set of its own, which
/// no C code sees. Which one is settled when the isolate is made, so a check
/// loads the pointer and the words with no branch.
pub(crate) struct CStack {
    /// `PROCESS_CSTACK_WORDS` (static), or the allocation this CStack owns
    /// (from `Box::into_raw`, freed in Drop): valid while `self` lives.
    words: NonNull<CStackWords>,
    /// Whether `words` is the process's.
    holder: bool,
}

// SAFETY: the words are atomics (Sync) and the CStack owns its own set
// outright, as a Box would; the pointer is only a Box without noalias.
#[allow(unsafe_code)]
unsafe impl Send for CStack {}

impl CStack {
    /// The words of an isolate made on a thread whose C stack spans
    /// `stack` (lowest, highest address).
    pub(crate) fn new(stack: (usize, usize)) -> CStack {
        // R: unix/system.c (the stack's size) and main.c:879-881
        let (lo, hi) = stack;
        let mut limit = hi.wrapping_sub(lo);
        if limit == 0 || limit > 100_000_000 {
            limit = usize::MAX;
        }
        if limit != usize::MAX {
            limit = (0.95 * limit as f64) as usize;
        }
        if CSTACK_HELD.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            let w = &PROCESS_CSTACK_WORDS;
            w.start.store(hi, Ordering::Relaxed);
            w.limit.store(limit, Ordering::Relaxed);
            w.dir.store(1, Ordering::Relaxed);
            CStack { words: NonNull::from(w), holder: true }
        } else {
            let w = CStackWords { start: AtomicUsize::new(hi), limit: AtomicUsize::new(limit), dir: AtomicI32::new(1) };
            CStack { words: NonNull::from(Box::leak(Box::new(w))), holder: false }
        }
    }

    #[inline(always)]
    fn words(&self) -> &CStackWords {
        // SAFETY: `words` is the process's static or the allocation this
        // CStack owns until its Drop, which `&self` keeps from running.
        #[allow(unsafe_code)]
        unsafe {
            self.words.as_ref()
        }
    }

    /// `R_CStackStart`.
    #[inline(always)]
    pub(crate) fn start(&self) -> usize {
        self.words().start.load(Ordering::Relaxed)
    }

    /// `R_CStackLimit` (`usize::MAX`: none).
    #[inline(always)]
    pub(crate) fn limit(&self) -> usize {
        self.words().limit.load(Ordering::Relaxed)
    }

    /// `R_CStackDir`.
    #[inline(always)]
    pub(crate) fn dir(&self) -> std::ffi::c_int {
        self.words().dir.load(Ordering::Relaxed)
    }

    /// Set `R_CStackLimit`.
    pub(crate) fn set_limit(&self, limit: usize) {
        self.words().limit.store(limit, Ordering::Relaxed)
    }
}

impl Drop for CStack {
    fn drop(&mut self) {
        if self.holder {
            // the next isolate made may hold them; the static stays
            CSTACK_HELD.store(false, Ordering::Release);
        } else {
            // SAFETY: an own set comes from Box::leak in `new` and is freed
            // only here, once; nothing borrows it past `&mut self`.
            #[allow(unsafe_code)]
            drop(unsafe { Box::from_raw(self.words.as_ptr()) });
        }
    }
}
