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
use std::cell::Cell;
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
            start_time: current_time_secs(robigo_inputs::Why::rebuilt(
                "the session's start time (proc.time()'s origin)",
                "the isolate's time limits, set again when an isolate is made",
            )),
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
#[track_caller]
fn current_time_secs(why: robigo_inputs::Why) -> f64 {
    if cfg!(miri) {
        return 0.0;
    }
    match robigo_inputs::system_time(why).duration_since(std::time::UNIX_EPOCH) {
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

    /// `R_CStackLimit` as an embedding application left it before
    /// `setup_Rmainloop` (`Rinterface.h`'s; `None` is its `(uintptr_t)-1`,
    /// no check), with `setup_Rmainloop`'s adjustments: a limit above
    /// 100,000,000 bytes is none, and one kept is cut to 95% for the
    /// error's head room. Returns the limit set, as GNU R leaves the
    /// global: the isolate's word holds it ([`R_CStackLimit`] while it
    /// holds the process's words). The isolate measured its own thread's
    /// stack when it was made; this replaces that limit.
    // R: main.c:setup_Rmainloop
    pub fn set_cstack_limit(&mut self, limit: Option<usize>) -> Option<usize> {
        let limit = limit.filter(|&l| l <= 100_000_000).map(|l| (0.95 * l as f64) as usize);
        self.ctxs().set_c_stack_limit(limit.unwrap_or(usize::MAX));
        limit
    }

    /// `R_CStackStart` as an embedding application left it before
    /// `setup_Rmainloop` (`Rinterface.h`'s): where the C stack's use is
    /// measured from, written to [`R_CStackStart`] too while the isolate
    /// holds the process's words. `None` (its `(uintptr_t)-1`, not known)
    /// keeps the isolate's own measurement of its thread's stack.
    pub fn set_cstack_start(&mut self, start: Option<usize>) {
        if let Some(start) = start {
            self.ctxs().set_c_stack_start(start);
        }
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
        let st = self.ctxs();
        let limit = st.cstack_limit.get();
        let start = st.cstack_start.get();
        let dir = st.cstack_dir;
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
        let st = self.ctxs();
        let limit = st.cstack_limit.get();
        if limit == usize::MAX {
            return Ok(());
        }
        let usage = c_stack_usage(st.cstack_start.get(), st.cstack_dir);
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
        let st = self.ctxs();
        let limit = st.cstack_limit.get();
        CStackInfo {
            limit: (limit != usize::MAX).then_some(limit),
            usage: c_stack_usage(st.cstack_start.get(), st.cstack_dir),
            dir: st.cstack_dir,
        }
    }

    /// `R_SignalCStackOverflow(usage)`.
    #[cold]
    #[inline(never)]
    pub fn signal_c_stack_overflow(&mut self, usage: isize) -> RError {
        let st = self.ctxs();
        // R: errors.c:R_SignalCStackOverflow
        if st.old_cstack_limit.get() == 0 {
            st.old_cstack_limit.set(st.cstack_limit.get());
            st.set_c_stack_limit((st.cstack_limit.get() as f64 / 0.95) as usize);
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

    /// True if [`Cx::check_user_interrupt`] is guaranteed to be a no-op right
    /// now (C stack within limit, no pending SIGINT/interrupt, no front-end
    /// event callbacks, and no active time limits). Used by `crate::inline` so
    /// a `bc_evalcount` wrap (`1023 -> 0`) does not roll back a deep pure
    /// inline recursion tree just to run a no-op poll.
    #[inline]
    pub fn user_interrupt_is_noop(&self) -> bool {
        let st = self.ctxs();
        let limit = st.cstack_limit.get();
        if limit != usize::MAX && c_stack_usage(st.cstack_start.get(), st.cstack_dir) > limit as isize {
            return false;
        }
        self.pickup_pending_interrupt();
        st.intr_flags.get() == 0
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
        // R: errors.c:R_CheckUserInterrupt — R_ProcessEvents (an embedding
        // application's callbacks, then the time limits) runs before
        // checking R_interrupts_pending.
        if (self.ctxs().intr_flags.get() & FRONT_END_EVENTS) != 0 {
            self.process_events()?;
            // R: errors.c:R_CheckUserInterrupt — ptr_R_ProcessEvents or
            // R_PolledEvents may have set R_interrupts_pending = 1.
            self.pickup_pending_interrupt();
        }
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
        let why = robigo_inputs::Why::blocks("proc.time()");
        let et = current_time_secs(why) - start;
        let elapsed = 1e-3 * (1000.0 * et).round_ties_even();
        let (u_self, s_self, u_child, s_child) = crate::clib::getrusage_times(why);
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
        let tm = current_time_secs(robigo_inputs::Why::process(
            "the time limits' check",
            "compared with a limit, never kept",
        ));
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

    /// Make every poll ([`Cx::check_user_interrupt`]) run `R_ProcessEvents`'
    /// callbacks, an embedding application's (`crate::set_front_end`), as
    /// GNU R's `R_CheckUserInterrupt` does: the session of `libR.so`. The
    /// executable never sets it, so its polls stay on the fast path.
    // R: errors.c:R_CheckUserInterrupt
    pub fn arm_front_end_events(&mut self) {
        let st = self.ctxs();
        st.intr_flags.set(st.intr_flags.get() | FRONT_END_EVENTS);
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
    ///
    /// Does not treat an installed embedding front end (`FRONT_END_EVENTS`)
    /// as a pending interrupt, so native loops, closures, and apply fast
    /// paths can enter; native poll points check [`Cx::has_front_end_events`]
    /// separately so host `R_ProcessEvents` callbacks still run at interrupt
    /// checks.
    #[inline(always)]
    pub fn has_pending_interrupt(&self) -> bool {
        let st = self.ctxs();
        let proc_pending = self.iso().process_interrupts.get()
            && (SIGINT.load(Ordering::Relaxed) || R_interrupts_pending.load(Ordering::Relaxed) != 0);
        !self.interrupts_suspended()
            && ((st.intr_flags.get() & (INTR_PENDING | TIME_LIMIT_ACTIVE)) != 0
                || st.intr_pending_c.get() != 0
                || proc_pending)
    }

    /// Whether an embedding front end is armed on this isolate, currently has
    /// an active `R_ProcessEvents` callback (`ptr_R_ProcessEvents` or a
    /// non-default `R_PolledEvents`), and interrupts are not suspended.
    /// Read-only (reads pointers only; never invokes a callback).
    #[inline(always)]
    pub fn has_front_end_events(&self) -> bool {
        (self.ctxs().intr_flags.get() & FRONT_END_EVENTS) != 0
            && !self.interrupts_suspended()
            && crate::front_end().is_some_and(|fe| (fe.has_process_events)())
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
/// An embedding application's front end is installed: every poll runs
/// `R_ProcessEvents`' callbacks ([`Cx::arm_front_end_events`]).
const FRONT_END_EVENTS: u8 = 1 << 2;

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
        let cx = owned.cx_unchecked();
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
fn c_stack_usage(start: usize, dir: isize) -> isize {
    let dummy = 0u8;
    let here = std::hint::black_box(&dummy) as *const u8 as usize;
    dir * (start as isize).wrapping_sub(here as isize)
}

/// GNU R's `R_CStackStart`, `R_CStackLimit` (`(uintptr_t) -1`: none) and
/// `R_CStackDir` (Rinterface.h, Defn.h): process data that packages declare
/// `extern` themselves, read, and set (rJava's `init.c` measures the stack
/// from all three and lowers `R_CStackLimit` after the JVM adds guard
/// pages). They are C-boundary state of the isolate that holds them
/// ([`CStackWords`]), always a thread's home isolate (the C API's
/// thread-local names it between native calls, `capi::adopt_home`): its
/// check reads its own fields (`Contexts::cstack_start`, `cstack_limit`),
/// which it writes to these words when it takes them over and whenever it
/// changes its limit, and reads back from them where native code can have
/// written them: both when native code returns ([`Cx::call_out`]'s end,
/// also around `dlopen` and `dlclose`), and the limit when it enters the
/// isolate (`enter_raw`). Only native code writes them, on the isolate's
/// thread, so the limit is current at every check; a start written by
/// native code that then calls back in before it returns is seen only at
/// its return (no package does that; the G4 ledger names it). While no
/// isolate holds them they have GNU R's initial values (Defn.h:1616-1621).
// SAFETY: unique C API data symbols exported for native R packages
// (Rinterface.h, Defn.h); atomics of uintptr_t's and int's layout.
#[allow(unsafe_code, non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static R_CStackStart: AtomicUsize = AtomicUsize::new(usize::MAX);
#[allow(unsafe_code, non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static R_CStackLimit: AtomicUsize = AtomicUsize::new(usize::MAX);
#[allow(unsafe_code, non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static R_CStackDir: AtomicI32 = AtomicI32::new(1);

/// A process slot one taker holds at a time.
struct Slot(AtomicBool);

impl Slot {
    const fn new() -> Slot {
        Slot(AtomicBool::new(false))
    }

    /// Take the slot if it is free: one compare-exchange, so of several
    /// takers at once exactly one has it.
    fn take(&self) -> bool {
        self.0.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }

    /// Free the slot its taker holds.
    fn give_back(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The one process slot: whether an isolate holds the C stack words.
static CSTACK_HELD: Slot = Slot::new();

/// GNU R's initial values of the words, which they have while no isolate
/// holds them, so they never describe the stack of a thread whose isolate
/// has ended; C that tests `R_CStackLimit != (uintptr_t) -1` (Defn.h:884,
/// `R_CheckStack`'s callers) then skips its check.
// R: Defn.h:1616-1621 (R_CStackLimit, R_CStackStart INI_as((uintptr_t)-1),
// R_CStackDir INI_as(1))
fn reset_c_stack_words() {
    R_CStackStart.store(usize::MAX, Ordering::Relaxed);
    R_CStackLimit.store(usize::MAX, Ordering::Relaxed);
    R_CStackDir.store(1, Ordering::Relaxed);
}

/// An isolate's `R_CStackLimit` word, and whether it holds the process's
/// C stack words. The holder is a thread's home isolate that found the
/// words free when it became the home ([`CStackWords::claim`]); it keeps
/// them until it ends ([`CStackWords::release`]), and no other isolate is
/// promoted then: the next home made takes them. Every other isolate's
/// limit word is its own, which no C code sees: C in it that reads the
/// words sees the holder's values or the initial ones, and C there that
/// writes `R_CStackLimit` does not change its own isolate's limit.
pub(crate) struct CStackWords {
    /// this isolate's own word, where `limit_word` points while it does
    /// not hold the process's
    own_limit: AtomicUsize,
    /// the word the isolate reads its limit back from and writes it to:
    /// `own_limit`, or [`R_CStackLimit`] while it holds the words. So a C
    /// export's entry reads its limit back with no branch on which isolate
    /// it is. Dangling until [`CStackWords::place`].
    limit_word: Cell<NonNull<AtomicUsize>>,
    holder: Cell<bool>,
}

impl CStackWords {
    /// An isolate's words, not yet placed, with its limit.
    pub(crate) fn new(limit: usize) -> CStackWords {
        CStackWords {
            own_limit: AtomicUsize::new(limit),
            limit_word: Cell::new(NonNull::dangling()),
            holder: Cell::new(false),
        }
    }

    /// Point the limit word at this isolate's own, where it now stays.
    ///
    /// # Safety
    /// `self` does not move again until it is dropped (it is in the leaked
    /// isolate, `OwnedIsolate::with_options`), and nothing read the limit
    /// word before this.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn place(&self) {
        self.limit_word.set(NonNull::from(&self.own_limit));
    }

    /// Whether this isolate holds the process's words.
    #[inline(always)]
    pub(crate) fn holder(&self) -> bool {
        self.holder.get()
    }

    /// The isolate's `R_CStackLimit` word.
    #[inline(always)]
    fn limit_word(&self) -> &AtomicUsize {
        // SAFETY: placed (`place`) before the isolate is reachable, the
        // word is the process's static or `own_limit` of this same,
        // unmoving value, which `&self` keeps alive.
        #[allow(unsafe_code)]
        unsafe {
            self.limit_word.get().as_ref()
        }
    }

    /// Take the process's words over if no isolate holds them, writing this
    /// isolate's bounds to them; called once, when the isolate becomes its
    /// thread's home. One compare-exchange on the one slot, so of several
    /// homes made at once exactly one holds them.
    pub(crate) fn claim(&self, start: usize, limit: usize) -> bool {
        if !CSTACK_HELD.take() {
            return false;
        }
        R_CStackStart.store(start, Ordering::Relaxed);
        R_CStackLimit.store(limit, Ordering::Relaxed);
        R_CStackDir.store(1, Ordering::Relaxed);
        self.limit_word.set(NonNull::from(&R_CStackLimit));
        self.holder.set(true);
        true
    }

    /// Give the process's words back, if this isolate holds them: they get
    /// GNU R's initial values, and its limit word is its own again. Called
    /// when the isolate ends.
    pub(crate) fn release(&self) {
        if !self.holder.get() {
            return;
        }
        self.own_limit.store(R_CStackLimit.load(Ordering::Relaxed), Ordering::Relaxed);
        self.limit_word.set(NonNull::from(&self.own_limit));
        self.holder.set(false);
        reset_c_stack_words();
        CSTACK_HELD.give_back();
    }
}

impl crate::context::Contexts {
    /// Read back the C stack words native code may have written, where a
    /// native call returns: a holder's `R_CStackStart` and `R_CStackLimit`
    /// (`R_CStackDir` is fixed at 1).
    #[inline(always)]
    pub(crate) fn sync_c_stack(&self) {
        self.cstack_limit.set(self.cstack_words.limit_word().load(Ordering::Relaxed));
        if self.cstack_words.holder() {
            self.cstack_start.set(R_CStackStart.load(Ordering::Relaxed));
        }
    }

    /// Read back `R_CStackLimit`, where a C export enters the isolate: a
    /// limit native code lowered holds for R code it calls before it
    /// returns. One load of the word and no branch, as every export pays
    /// it. `R_CStackStart` is read back only at the native call's return
    /// (no package writes it on a call back in; ledgered).
    #[inline(always)]
    pub(crate) fn sync_c_stack_limit(&self) {
        self.cstack_limit.set(self.cstack_words.limit_word().load(Ordering::Relaxed));
    }

    /// Set `R_CStackLimit`: the isolate's word, then its field, so native
    /// code reading the process's word sees GNU R's value. The word first,
    /// so it is never behind the field: a read-back between the two stores
    /// would find the new limit. (None can happen today: both callers run
    /// R code, and `enter_raw` refuses an entry then before reading.)
    pub(crate) fn set_c_stack_limit(&self, limit: usize) {
        self.cstack_words.limit_word().store(limit, Ordering::Relaxed);
        self.cstack_limit.set(limit);
    }

    /// Set `R_CStackStart`: the field, and the process's word if this
    /// isolate holds it (no other isolate's start is C's to see).
    pub(crate) fn set_c_stack_start(&self, start: usize) {
        if self.cstack_words.holder() {
            R_CStackStart.store(start, Ordering::Relaxed);
        }
        self.cstack_start.set(start);
    }

    /// Become the holder of the process's words if they are free: the
    /// isolate just became its thread's home.
    pub(crate) fn claim_c_stack_words(&self) -> bool {
        self.cstack_words.claim(self.cstack_start.get(), self.cstack_limit.get())
    }

    /// Give the process's words back if this isolate holds them.
    pub(crate) fn release_c_stack_words(&self) {
        self.cstack_words.release()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    /// Of several threads that take the slot at once, exactly one has it
    /// (the C stack words' claim; tests/cstack_home.rs checks the claim
    /// itself, through isolates).
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn of_takers_at_once_exactly_one_takes_the_slot() {
        const N: usize = 8;
        for _ in 0..if cfg!(miri) { 2 } else { 200 } {
            let slot = super::Slot::new();
            let at_once = std::sync::Barrier::new(N);
            let took = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..N {
                    s.spawn(|| {
                        at_once.wait();
                        if slot.take() {
                            took.fetch_add(1, Relaxed);
                        }
                    });
                }
            });
            assert_eq!(took.load(Relaxed), 1, "not exactly one taker of the slot");
            slot.give_back();
            assert!(slot.take(), "the slot given back is not free");
        }
    }

    /// A C export's entry refused because the isolate's R code is running
    /// (C in a signal handler that interrupts it) leaves the limit field as
    /// it was, though the limit word differs: the entry reads the word back
    /// only once it is let in.
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    fn a_refused_entry_leaves_the_limit_field() {
        let mut iso = crate::OwnedIsolate::new();
        let cx = iso.cx();
        let field = cx.ctxs().cstack_limit.get();
        let word = cx.ctxs().cstack_words.limit_word();
        let was = word.load(Relaxed);
        word.store(field.wrapping_sub(4096), Relaxed);
        let p = cx.iso_ptr().as_ptr();
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: the isolate is live, on this thread; its capability
            // is running, which is the case `enter_raw` refuses before it
            // does anything else with it.
            #[allow(unsafe_code)]
            unsafe {
                crate::isolate::enter_raw(p, |_| ())
            }
        }));
        cx.ctxs().cstack_words.limit_word().store(was, Relaxed);
        assert!(refused.is_err(), "an entry while the capability runs was let in");
        assert_eq!(cx.ctxs().cstack_limit.get(), field, "a refused entry read the limit word");
    }
}
