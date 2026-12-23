//! Native entries (docs/g3.md §6.5, `docs/core.md` §5): C code called
//! from a context record whose `cjmpbuf` is the jump record of the heap's
//! trampoline (`robigo_heap::unwind`), and the jump back out of C.
//!
//! - Rust calls C only through these: the record is pushed in the Rust
//!   frame, flagged `LANDING`, the capability is suspended
//!   ([`Cx::call_out`]), and the trampoline sets the record and calls the
//!   code with no Rust frame in between. It also opens a C segment of the
//!   conservative scan for the callee (H2's protocol).
//! - C leaves only through an export wrapper: the Rust part of the export
//!   returns an `Err`, [`Cx::prepare_jump`] runs what GNU R's `R_jumpctxt`
//!   runs before its `LONGJMP` (the leg's `cend`s, innermost first, from the
//!   record C runs in), and once the export's Rust frames are gone the
//!   wrapper calls [`Landing::jump`]: the innermost native entry's
//!   trampoline returns 1, and its Rust owner sees the exit as an `Err`
//!   reaching its record.
//!
//! The records GNU R has (`R_ToplevelExec`'s `CTXT_TOPLEVEL`,
//! `R_UnwindProtect`'s `CTXT_UNWIND`, `R_ExecWithCleanup`'s `CTXT_CCODE`, a
//! foreign call's `CTXT_BUILTIN`) are these records; the native entries GNU
//! R makes no context for (package ALTREP methods, `cend`s) push a hidden
//! one.

#![allow(unsafe_code)]

use crate::context::{Arrival, ContextId, Init, Rec, ctxt, rflags};
use crate::exit::{ExitInfo, ExitRecord, RError, RResult, kind_from_u8};
use crate::handle::Ref;
use crate::isolate::{Cx, enter_raw};
use crate::root::{Out, Root};
use robigo_heap::unwind::{JmpBuf, Ret6, Ret65, try_call6, try_call65};
use robigo_heap::{CSexp, NeedGc, Sexp, types};
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

/// What a `.Call` or `.External` routine is passed at most (dotcode.c's
/// `MAX_ARGS`): the slots of [`Cx::call_native65`]'s array.
pub const NATIVE_MAX_ARGS: usize = 65;

/// The three explicit native-boundary transition modes (`#1272`).
///
/// Every Rust -> foreign/C call picks one mode explicitly instead of mixing
/// ad-hoc `call_out` and `enter_native` calls:
/// - [`NativeTransition::Leaf`]: non-reentrant C calls (such as `dlopen` /
///   `dlclose` static initializers, `clib.rs:875-891`) that never call back
///   into allocating/re-entering R C API exports (`enter_export` aborts because
///   no `ScanSegment` is opened).
/// - [`NativeTransition::Reentrant`]: C calls that may re-enter the R C API,
///   allocate, trigger moving GC, or raise `Rf_error` (opens a conservative
///   `ScanSegment` and a `JmpBuf` unwind landing).
/// - [`NativeTransition::Host`]: bounded-frame transition for external
///   `libR.so` embedders (Python/rpy2, Rust, RStudio) that opens a `JmpBuf`
///   and a conservative `ScanSegment` anchored at the host callback boundary so
///   foreign host stacks are never scanned unboundedly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTransition {
    Leaf,
    Reentrant,
    Host,
}

/// What a callee of at most six arguments returned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Native6 {
    Word(usize),
    Double(f64),
    Complex([f64; 2]),
    Void,
}

/// A parameter type that is one integer or pointer word of the C ABI: what
/// a callee of [`Cx::call_native6`] may take. Not `f64` (a target such as
/// x86-64 passes it elsewhere), not a struct.
///
/// # Safety
/// The type is passed as one integer register or stack word on every
/// target robigo builds for.
pub unsafe trait CWord {}
// SAFETY: a thin pointer (to a sized type; a slice or trait object pointer
// is two words) and an integer of at most a word are one integer word.
unsafe impl<T> CWord for *const T {}
// SAFETY: as above.
unsafe impl<T> CWord for *mut T {}
macro_rules! c_words {
    ($($t:ty),*) => { $(
        // SAFETY: an integer of at most a word is one integer word.
        unsafe impl CWord for $t {}
    )* };
}
c_words!(usize, isize, i32, u32, i16, u16, i8, u8);
// SAFETY: `CSexp` is a single C pointer word (`*mut u8`) on every target.
unsafe impl CWord for CSexp {}

/// A return type of a callee of [`Cx::call_native6`], and how it returns.
///
/// # Safety
/// `RET` names how the C ABI returns the type.
pub unsafe trait CRet {
    const RET: Ret6;
}
// SAFETY: nothing is returned.
unsafe impl CRet for () {
    const RET: Ret6 = Ret6::Void;
}
// SAFETY: a `double` is returned as one.
unsafe impl CRet for f64 {
    const RET: Ret6 = Ret6::Double;
}
// SAFETY: a word is returned in the integer register.
unsafe impl<T: CWord> CRet for T {
    const RET: Ret6 = Ret6::Word;
}

/// A typed C function whose whole signature is `N` [`CWord`]s and a
/// [`CRet`]: what [`Cx::call_c`] calls. The arity and the return kind
/// come from the type, so a call site cannot pass the wrong count.
///
/// # Safety
/// `addr` is the function's address.
pub unsafe trait CFn<const N: usize>: Copy {
    const RET: Ret6;
    fn addr(self) -> *const c_void;
}
macro_rules! c_fns {
    ($n:literal; $($a:ident),*) => {
        // SAFETY: a function pointer's address; its parameters are words.
        unsafe impl<R: CRet, $($a: CWord),*> CFn<$n> for unsafe extern "C" fn($($a),*) -> R {
            const RET: Ret6 = R::RET;
            fn addr(self) -> *const c_void {
                self as *const c_void
            }
        }
        // SAFETY: as above.
        unsafe impl<R: CRet, $($a: CWord),*> CFn<$n> for extern "C" fn($($a),*) -> R {
            const RET: Ret6 = R::RET;
            fn addr(self) -> *const c_void {
                self as *const c_void
            }
        }
    };
}
c_fns!(0;);
c_fns!(1; A);
c_fns!(2; A, B);
c_fns!(3; A, B, C);
c_fns!(4; A, B, C, D);
c_fns!(5; A, B, C, D, E);
c_fns!(6; A, B, C, D, E, F);

/// Where an export wrapper jumps: the innermost native entry's record,
/// which [`Cx::prepare_jump`] made `R_GlobalContext`. The exit stays
/// pending; the trampoline's owner picks it up.
#[must_use = "a Landing stands for a pending exit: jump to it"]
#[derive(Debug)]
pub struct Landing {
    jb: NonNull<JmpBuf>,
    rec: ContextId,
}

impl Landing {
    /// The record jumped to.
    pub fn context(&self) -> ContextId {
        self.rec
    }

    /// `LONGJMP` to the record: its native entry returns 1.
    ///
    /// # Safety
    /// The isolate's capability was obtained by the export wrapper this is
    /// called from ([`crate::enter_raw`]) and has ended, and every frame
    /// between here and the native entry is a C frame or the wrapper's own,
    /// with nothing to drop (`robigo_heap::unwind::jump`'s contract). The
    /// export reopened its C segment first.
    pub unsafe fn jump(self) -> ! {
        // SAFETY: the record's native entry is still running (it is on the
        // chain, which prepare_jump checked), and the caller's contract.
        unsafe { robigo_heap::unwind::jump(self.jb.as_ptr()) }
    }

    /// Record this exit on the landing's jump buffer so the enclosing
    /// `robigo_no_c` trampoline (`wasm32`) observes it upon normal return.
    ///
    /// # Safety
    /// Same lifetime contract as [`Landing::jump`]: the enclosing trampoline's
    /// record is still live on this thread.
    #[cfg(target_arch = "wasm32")]
    pub unsafe fn mark_jumped(self) {
        // SAFETY: the record's native entry is still running on this thread.
        unsafe { robigo_heap::unwind::mark_jumped(self.jb.as_ptr()) }
    }
}

/// The kinds of top-level record [`Cx::toplevel_with`] makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopLevel {
    /// `R_ToplevelExec` around a native entry ([`Cx::toplevel_exec`]): the
    /// stacks emptied for the body, and a jump from C lands on the record.
    ExecNative,
    /// `R_ToplevelExec` around Rust code ([`Cx::toplevel`], the finalizer
    /// runner): the stacks emptied for the body.
    Exec,
    /// The REPL's `R_Toplevel` ([`Cx::repl_toplevel`]): the stacks kept.
    Repl,
}

impl Cx {
    /// The active [`NativeTransition`] mode when inside a native boundary, or
    /// `None` during normal Rust evaluation.
    #[inline]
    pub fn native_transition(&self) -> Option<NativeTransition> {
        self.iso().transition_mode.get()
    }

    /// [`NativeTransition::Leaf`]: suspend the capability for a non-reentrant C
    /// call (e.g., `dlopen`/`dlclose` static initializers) without opening a
    /// `ScanSegment` or `JmpBuf`. Any allocating/re-entering C API export called
    /// from inside `f` aborts in [`enter_export`].
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub fn transition_leaf<R>(&mut self, f: impl FnOnce(crate::isolate::Reentry<'_>) -> R) -> R {
        self.suspend_for_transition(NativeTransition::Leaf, f)
    }

    /// [`NativeTransition::Reentrant`]: invoke a C callback `fun(data)` that
    /// may re-enter the R C API, allocate, trigger moving GC, or raise
    /// `Rf_error` (opens a hidden `LANDING` context, conservative `ScanSegment`,
    /// and `JmpBuf`).
    ///
    /// # Safety
    /// `fun` is a valid C function pointer taking `data` and returning a word;
    /// `data` must remain valid for `fun`'s duration, and if the returned word
    /// is a heap object the caller must root it before anything can collect.
    pub unsafe fn transition_reentrant(
        &mut self,
        fun: unsafe extern "C" fn(*mut c_void) -> usize,
        data: *mut c_void,
    ) -> RResult<usize> {
        // SAFETY: the caller's contract.
        match unsafe { self.call_c(fun, [data as usize], 0) }? {
            Native6::Word(w) => Ok(w),
            _ => unreachable!(),
        }
    }

    /// [`NativeTransition::Host`]: invoke a pure C host callback `fun(data)`
    /// inside a bounded conservative `ScanSegment` and `JmpBuf` landing
    /// anchored at this frame, so external embedders (`libR.so` hosts in
    /// Python, Rust, RStudio) can safely call into the R C API without
    /// unboundedly scanning foreign host stacks.
    ///
    /// # Safety
    /// `fun` is a valid C function pointer taking `data` and returning a word;
    /// `data` must remain valid for `fun`'s duration, and if the returned word
    /// is a heap object the caller must root it before anything can collect.
    /// There must be no Rust frames with destructors between the trampoline and
    /// any C API call that may `LONGJMP` (`Rf_error`).
    pub unsafe fn transition_host(
        &mut self,
        fun: unsafe extern "C" fn(*mut c_void) -> usize,
        data: *mut c_void,
    ) -> RResult<usize> {
        let a = [data as usize, 0, 0, 0, 0, 0];
        let init = Init::plain(self, ctxt::CCODE, rflags::LANDING | rflags::HIDDEN);
        self.with_record(&init, |cx, c| {
            let mut buf = [0u64; 2];
            let o = buf.as_mut_ptr().cast::<c_void>();
            // SAFETY: the caller's contract; `try_call6` anchors
            // `scan_top` at this bounded trampoline frame.
            let jumped = cx.enter_native_with(NativeTransition::Host, c, |jb, scan, _| unsafe {
                try_call6(jb, fun as *const c_void, &a, 1, Ret6::Word, o, scan)
            });
            if jumped {
                return Err(cx.leave_native(c));
            }
            Ok(buf[0] as usize)
        })
    }

    /// Run `enter` (a heap trampoline call: jump record, segment slot,
    /// `.Call` plain switch) with the capability suspended in
    /// [`NativeTransition::Reentrant`] mode; true if an exit jumped to `c`'s
    /// record, which is then the innermost.
    fn enter_native(&mut self, c: Rec, enter: impl FnOnce(*mut JmpBuf, *mut usize, c_int) -> c_int) -> bool {
        self.enter_native_with(NativeTransition::Reentrant, c, enter)
    }

    fn enter_native_with(
        &mut self,
        mode: NativeTransition,
        c: Rec,
        enter: impl FnOnce(*mut JmpBuf, *mut usize, c_int) -> c_int,
    ) -> bool {
        // SAFETY: the slot and the switch are read through a reference that
        // ends with this statement; the slot's address is stable (the core
        // is boxed), and the trampoline writes it only while no Rust code of
        // ours runs (or through an export, as the heap's protocol says).
        let (scan, plain) = unsafe {
            let core = self.iso().core();
            (core.scan_top_slot(), core.call65_plain() as c_int)
        };
        let jb = c.jmpbuf();
        let jumped = self.suspend_for_transition(mode, |_| enter(jb, scan, plain)) != 0;
        debug_assert!(
            !jumped || self.ctxs().global.get() == c.ptr(),
            "robigo: a jump landed at a record that is not the innermost"
        );
        if jumped {
            // a jump to the record restores the C state it saved (the
            // protect stack, R_alloc's stack, the C segments), as GNU R's
            // R_restore_globals does: the exports it left reopened their
            // segments, and code that left one by its own longjmp did not
            self.restore_c_state(c);
        }
        jumped
    }

    /// `endcontext` for a record without `on.exit` code: the handler and
    /// restart stacks (`R_UnwindHandlerStack`).
    fn end_plain(&mut self, c: Rec) {
        if c.hidden() {
            return; // GNU R has no context here
        }
        let hs = self.unwind_handler_stack(c.handlerstack());
        self.ctxs().handler_stack.set(hs);
        self.ctxs().restart_stack.set(c.restartstack());
    }

    /// A package routine called by `.Call`/`.External`:
    /// `f(args[0..nargs])` from a `CTXT_BUILTIN` record for `call` (GNU R's `eval` makes one for
    /// `PP_FOREIGN` builtins, `begincontext(&cntxt, CTXT_BUILTIN, e,
    /// R_BaseEnv, R_BaseEnv, ...)`). Returns the routine's result word.
    ///
    /// # Safety
    /// As [`robigo_heap::unwind::try_call65`] (`f`'s shape, the 65 slots,
    /// `nargs` at most 65, and `f`'s return kind matching `ret`), and every
    /// object in `args[..nargs]` is rooted by the caller. For
    /// [`Ret65::Object`], the returned pointer is a raw object word that the
    /// caller must root before anything may collect; for [`Ret65::Void`], `f`
    /// returns nothing and the returned pointer is meaningless and must be
    /// ignored.
    pub unsafe fn call_native65(
        &mut self,
        call: Root<'_>,
        base_env: Root<'_>,
        f: *const c_void,
        args: &mut [*mut c_void; NATIVE_MAX_ARGS],
        nargs: usize,
        ret: Ret65,
    ) -> RResult<*mut c_void> {
        // (the contract; a larger count passes no more than the array's slots)
        debug_assert!(
            nargs <= NATIVE_MAX_ARGS,
            "robigo: a .Call or .External routine of more than {NATIVE_MAX_ARGS} arguments"
        );
        let nargs = nargs.min(NATIVE_MAX_ARGS);
        // ROBIGO_GC_MOVE=1: an object handed to C never moves again (C may
        // keep its address where no collection looks: robigo_heap::extra).
        // Only the words that are this heap's objects: a slot may hold any
        // word (`.C`'s data pointers, a test routine's own arguments).
        // SAFETY: one use of the core, which calls nothing of ours; a word
        // that is the start of one of its allocated objects is that object.
        unsafe {
            let core = self.iso().core();
            if core.gc_move() {
                for &a in &args[..nargs] {
                    if let Some(x) = core.resolve(a as usize).filter(|x| x.addr() == a as usize) {
                        x.mark_seen_by_c();
                    }
                }
            }
        }
        // R: eval.c:OP(CALLBUILTIN) & DO_DOTCALL — bytecode calls to
        // .Call/.External/.External2 do not push a CTXT_BUILTIN record (only
        // the AST interpreter's PP_FOREIGN path does, when !bc_active).
        let init = if self.iso().contexts().bc_active.get() {
            Init::plain(self, ctxt::CCODE, rflags::LANDING | rflags::HIDDEN)
        } else {
            let mut init = Init::plain(self, ctxt::BUILTIN, rflags::LANDING);
            init.call = call.bind(self).sexp();
            init.cloenv = base_env.bind(self).sexp();
            init.sysparent = init.cloenv;
            init
        };
        self.with_record(&init, |cx, c| {
            let mut out = std::ptr::null_mut();
            let a = args.as_mut_ptr();
            let o = &raw mut out;
            let n = nargs as c_int;
            debug_assert!((0..=NATIVE_MAX_ARGS as c_int).contains(&n));
            // SAFETY: the caller's contract; the record (and its jump
            // record) outlives the call.
            let jumped = cx.enter_native(c, |jb, scan, plain| unsafe { try_call65(jb, f, a, n, ret, o, scan, plain) });
            if !jumped {
                cx.end_plain(c);
                return Ok(out);
            }
            Err(cx.leave_native(c))
        })
    }

    /// An exit jumped to a native entry's record `c` that is not its
    /// target (`.Call`, ALTREP and `cend` records are never targets): it
    /// passes. If the jump carried a poisoned-isolate unwind from a C export,
    /// propagate [`crate::checkpoint::PoisonedLanding`] immediately without
    /// touching R heap state.
    fn leave_native(&mut self, c: Rec) -> RError {
        if self.is_poisoned() {
            panic_poisoned_native(self);
        }
        match self.arrive(c, RError::new()) {
            Arrival::Pass(e) | Arrival::Stop(e) | Arrival::Landed(e) => e,
        }
    }

    /// A callback of `N` word arguments, at most six (a package ALTREP
    /// method, a C finalizer, ...), as a native entry from a hidden record
    /// (GNU R calls these directly: R code sees no context for them). `N`
    /// is the callee's whole signature: every parameter is a pointer or an
    /// integer (a target where the call must match the callee's type
    /// exactly, wasm32, calls it by `N` and `ret`). Bit `i` of `objects`
    /// says that `a[i]` is an object: it is marked as seen by C
    /// (`ROBIGO_GC_MOVE=1` then leaves it in place, as `.Call`'s object
    /// arguments; the other words are C's: data pointers, integers).
    ///
    /// # Safety
    /// `f` takes exactly `N` integer or pointer arguments and returns as
    /// `ret` says; the objects among `a` are live objects of this isolate,
    /// rooted by the caller, and a returned object word is rooted by the
    /// caller before anything may collect.
    #[inline(always)]
    pub unsafe fn call_native6<const N: usize>(
        &mut self,
        f: *const c_void,
        a: [usize; N],
        objects: u8,
        ret: Ret6,
    ) -> RResult<Native6> {
        const { assert!(N <= 6, "robigo: call_native6 takes at most six arguments") };
        debug_assert!(objects >> N == 0, "robigo: an object bit above the arity {N}");
        let mut a6 = [0usize; 6];
        a6[..N].copy_from_slice(&a);
        // SAFETY: the caller's contract, for `N` of the six words.
        // (the arity rides above the object bits: the entry keeps x86-64's six
        // argument registers, `self` being two)
        unsafe { self.call_native_n(f, a6, objects as u32 | (N as u32) << 8, ret) }
    }

    /// [`Cx::call_native6`] for a typed function: `N` and the return kind
    /// are `f`'s type ([`CFn`]). Callees known only by address (a method
    /// table's `void *`, a routine resolved by name) go through
    /// `call_native6` with the signature in a `SAFETY` comment.
    ///
    /// # Safety
    /// As [`Cx::call_native6`].
    #[inline(always)]
    pub unsafe fn call_c<const N: usize, F: CFn<N>>(&mut self, f: F, a: [usize; N], objects: u8) -> RResult<Native6> {
        // SAFETY: the caller's contract; `f` takes `N` words and returns
        // as `F::RET` says.
        unsafe { self.call_native6(f.addr(), a, objects, F::RET) }
    }

    /// [`Cx::call_native6`] once the words are six.
    ///
    /// # Safety
    /// As [`Cx::call_native6`]: bit `i` of `objects_n` says that `a[i]` is
    /// an object, bits 8 and up are `f`'s arity `n`, and `a[n..]` is zero.
    unsafe fn call_native_n(&mut self, f: *const c_void, a: [usize; 6], objects_n: u32, ret: Ret6) -> RResult<Native6> {
        let n = (objects_n >> 8) as usize;
        for (i, &w) in a.iter().enumerate() {
            if objects_n & (1 << i) != 0 {
                // SAFETY: the caller's contract: the words `objects` marks
                // are live objects of this isolate.
                unsafe { self.hand_to_c(Sexp::from_ptr(w as *mut u8)) };
            }
        }
        let init = Init::plain(self, ctxt::CCODE, rflags::LANDING | rflags::HIDDEN);
        self.with_record(&init, |cx, c| {
            let mut buf = [0u64; 2];
            let o = buf.as_mut_ptr().cast::<c_void>();
            // SAFETY: the caller's contract; `buf` holds any of the return
            // kinds.
            let jumped = cx.enter_native(c, |jb, scan, _| unsafe { try_call6(jb, f, &a, n, ret, o, scan) });
            if jumped {
                return Err(cx.leave_native(c));
            }
            Ok(match ret {
                Ret6::Word => Native6::Word(buf[0] as usize),
                Ret6::Double => Native6::Double(f64::from_bits(buf[0])),
                Ret6::Complex => Native6::Complex([f64::from_bits(buf[0]), f64::from_bits(buf[1])]),
                Ret6::Void => Native6::Void,
            })
        })
    }

    /// A top-level record of kind `kind`, the record `R_ToplevelContext`
    /// while `body` runs in it. For `R_ToplevelExec`'s kinds,
    /// `R_HandlerStack` and `R_RestartStack` are empty while `body` runs and
    /// restored after; the REPL's ([`Cx::repl_toplevel`]) keeps them for
    /// `body`, and the record's end restores them from what it saved.
    /// Ok(true): `body` finished; Ok(false): an exit to the record landed
    /// there (an error with no handler outside the record: GNU R reported it
    /// before the jump). An exit to a record further out passes (GNU R's
    /// `longjmp` would leave `R_ToplevelExec`'s frame too).
    fn toplevel_with(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        kind: TopLevel,
        body: impl FnOnce(&mut Cx, Rec) -> Result<(), Option<RError>>,
    ) -> RResult<bool> {
        let landing = kind == TopLevel::ExecNative;
        let exec = kind != TopLevel::Repl;
        let nil = self.iso().nil;
        // R: context.c:R_ToplevelExec
        let st = self.ctxs();
        let old_h = st.handler_stack.get();
        let old_r = st.restart_stack.get();
        let oldvis = st.visible.get();
        let save_top = st.toplevel.get();
        if exec {
            st.handler_stack.set(nil);
            st.restart_stack.set(nil);
        }
        let mut init = Init::plain(self, ctxt::TOPLEVEL, if landing { rflags::LANDING } else { 0 });
        init.cloenv = global_env.bind(self).sexp();
        init.sysparent = base_env.bind(self).sexp();
        // the saved stacks stay roots (R_ToplevelExec PROTECTs them) in a
        // scope around the record
        self.scope(|cx, s| {
            let old_h = s.root(cx, cx.raw_ref(old_h));
            let old_r = s.root(cx, cx.raw_ref(old_r));
            let r = cx.with_record(&init, |cx, c| {
                let _top = RestoreToplevel { iso: cx.iso_ptr(), top: save_top };
                cx.ctxs().toplevel.set(c.ptr());
                let r = match body(cx, c) {
                    Ok(()) => Ok(true),
                    Err(e) => {
                        if cx.is_poisoned() {
                            panic_poisoned_native(cx);
                        }
                        let e = match e {
                            Some(e) => e,
                            None => RError::new(), // jumped to this record
                        };
                        match cx.arrive(c, e) {
                            Arrival::Landed(e) => {
                                cx.take_exit(e);
                                Ok(false)
                            }
                            Arrival::Pass(e) | Arrival::Stop(e) => return Err(e),
                        }
                    }
                };
                cx.end_plain(c);
                r
            });
            let st = cx.ctxs();
            if exec {
                st.handler_stack.set(old_h.bind(cx).sexp());
                st.restart_stack.set(old_r.bind(cx).sexp());
            }
            st.visible.set(oldvis);
            r
        })
    }

    /// `R_ToplevelExec(fun, data)`: `fun(data)` as a native entry from a
    /// top-level record; Ok(true) if it returned, Ok(false) if an exit to
    /// the record landed (an error, which GNU R reported before jumping).
    /// `global_env` and `base_env` are the record's `cloenv` and
    /// `sysparent` (`R_GlobalEnv`, `R_BaseEnv`).
    ///
    /// # Safety
    /// `fun` is a C function of one pointer argument returning nothing,
    /// callable with `data`.
    pub unsafe fn toplevel_exec(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        fun: unsafe extern "C" fn(*mut c_void),
        data: *mut c_void,
    ) -> RResult<bool> {
        self.toplevel_with(global_env, base_env, TopLevel::ExecNative, |cx, c| {
            let a = [data as usize, 0, 0, 0, 0, 0];
            // SAFETY: the caller's contract (`fun(data)`, returning nothing).
            let jumped = cx.enter_native(c, |jb, scan, _| unsafe {
                try_call6(jb, fun as *const c_void, &a, 1, Ret6::Void, std::ptr::null_mut(), scan)
            });
            if jumped { Err(None) } else { Ok(()) }
        })
    }

    /// A top-level record around Rust code (the finalizer runner):
    /// [`Cx::toplevel_exec`]'s semantics for `body`.
    pub fn toplevel(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        body: impl FnOnce(&mut Cx) -> RResult<()>,
    ) -> RResult<bool> {
        self.toplevel_with(global_env, base_env, TopLevel::Exec, |cx, _| body(cx).map_err(Some))
    }

    /// The REPL's top level around one statement (GNU R's `R_Toplevel`,
    /// the session record `run_Rmainloop` evaluates in): [`Cx::toplevel`]
    /// but for the stacks. `R_HandlerStack` and `R_RestartStack` are saved
    /// as `begincontext` saves them, left as they are while `body` runs, and
    /// restored from the record at its end, so the global calling handlers
    /// (`.addGlobHands`, which rewrites the top level's saved stack) last
    /// from one statement to the next.
    pub fn repl_toplevel(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        body: impl FnOnce(&mut Cx) -> RResult<()>,
    ) -> RResult<bool> {
        self.toplevel_with(global_env, base_env, TopLevel::Repl, |cx, _| body(cx).map_err(Some))
    }

    /// GNU R's `begincontext(&c, CTXT_RESTART, R_NilValue, global_env,
    /// base_env, R_NilValue, R_NilValue)` with its `SETJMP`, around `body`:
    /// Ok(true) when an exit to the record landed there (an internal
    /// restart made on it, `R_JumpToContext(c, CTXT_RESTART, ...)`),
    /// Ok(false) when `body` returned. Another exit passes.
    // R: errors.c:onintrEx (the restart context)
    pub fn restart_context(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        body: impl FnOnce(&mut Cx, crate::ContextId) -> RResult<()>,
    ) -> RResult<bool> {
        let mut init = Init::plain(self, ctxt::RESTART, 0);
        init.cloenv = global_env.bind(self).sexp();
        init.sysparent = base_env.bind(self).sexp();
        self.with_record(&init, |cx, c| {
            let r = match body(cx, c.id()) {
                Ok(()) => false,
                Err(e) => match cx.arrive(c, e) {
                    Arrival::Landed(e) => {
                        cx.take_exit(e);
                        true
                    }
                    Arrival::Pass(e) | Arrival::Stop(e) => return Err(e),
                },
            };
            cx.end_plain(c);
            Ok(r)
        })
    }

    /// A new `R_UnwindProtect` continuation (`R_MakeUnwindCont`): robigo's
    /// shape is the pairlist `(value, condition, call, info)`, `info` a raw
    /// vector of the exit's kind, mask and target; it owns an exit's record
    /// from the jump to `R_UnwindProtect`'s record until
    /// [`Cx::continue_unwind`].
    pub fn make_unwind_cont<'g>(&'g self) -> Result<Ref<'g>, NeedGc> {
        let nil = self.nil();
        let info = self.alloc_copy(&[0u8; CONT_INFO])?.finish().into();
        let c3 = self.cons(nil, info)?;
        let c2 = self.cons(nil, c3)?;
        self.cons(nil, c2)
    }

    /// `R_UnwindProtect(fun, data, ..., cont)` up to its cleanup: `fun(data)`
    /// as a native entry from a `CTXT_UNWIND` record. Ok(false): `fun`
    /// returned, and its result is the car of `cont`. Ok(true): an exit
    /// stopped at the record, which every exit does (`first_jump_target`);
    /// `cont` now owns its record (value, condition, call, kind, mask,
    /// target), and the caller calls `cleanfun(cleandata, TRUE)` and then
    /// [`Cx::continue_unwind`]. Err: an exit passed (it was not one this
    /// record stops: never for a well-formed chain).
    ///
    /// The cleanup is the caller's (the export's) to call, from its own
    /// frame, as GNU R does: cpp11 and Rcpp leave it by `longjmp` and resume
    /// the exit later with `R_ContinueUnwind`.
    ///
    /// # Safety
    /// `fun` is a C function `SEXP fun(void *)` callable with `data`;
    /// `cont` is a continuation from [`Cx::make_unwind_cont`].
    pub unsafe fn unwind_protect(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        fun: *const c_void,
        data: *mut c_void,
        cont: Root<'_>,
    ) -> RResult<bool> {
        let cont_x = cont.bind(self).sexp();
        assert!(is_cont(cont_x), "robigo: R_UnwindProtect's continuation was not made by R_MakeUnwindCont");
        let mut init = Init::plain(self, ctxt::UNWIND, rflags::LANDING);
        init.cloenv = global_env.bind(self).sexp();
        init.sysparent = base_env.bind(self).sexp();
        self.with_record(&init, |cx, c| {
            let a = [data as usize, 0, 0, 0, 0, 0];
            let mut out = 0usize;
            let o = (&raw mut out).cast::<c_void>();
            // SAFETY: the caller's contract.
            let jumped = cx.enter_native(c, |jb, scan, _| unsafe { try_call6(jb, fun, &a, 1, Ret6::Word, o, scan) });
            // R: context.c:R_UnwindProtect
            let cont_x = cont.bind(cx).sexp();
            let r = if !jumped {
                // (rooted through `cont` from here; nothing collected since
                // fun returned)
                // SAFETY: `cont` is a live continuation (checked above) and
                // `out` the object fun returned.
                unsafe { cont_x.set_car(Sexp::from_ptr(out as *mut u8)) };
                Ok(false)
            } else {
                if cx.is_poisoned() {
                    panic_poisoned_native(cx);
                }
                match cx.arrive(c, RError::new()) {
                    Arrival::Stop(e) | Arrival::Landed(e) => {
                        let rec = cx.take_exit(e);
                        // the record's jumptarget goes to the continuation
                        c.set_jumptarget(std::ptr::null_mut());
                        // SAFETY: as above; the record's objects were roots
                        // until the pop and nothing collected since.
                        unsafe { store_cont(cont_x, &rec) };
                        Ok(true)
                    }
                    Arrival::Pass(e) => return Err(e),
                }
            };
            cx.end_plain(c);
            r
        })
    }

    /// `R_ContinueUnwind(cont)`: the exit `cont` owns is pending again, its
    /// next leg starting from the innermost record (`R_jumpctxt`). An
    /// export wrapper then [`Cx::prepare_jump`]s and jumps.
    pub fn continue_unwind(&mut self, cont: Root<'_>) -> RError {
        let x = cont.bind(self).sexp();
        if !is_cont(x) {
            return self.error_call_sexp(
                self.iso().nil,
                b"robigo: R_ContinueUnwind: not a continuation from R_MakeUnwindCont",
            );
        }
        // SAFETY: a live continuation (checked), its cells and info vector
        // live with it.
        let rec = unsafe { load_cont(x) };
        self.iso().exit_push(rec);
        RError::new()
    }

    /// `R_ExecWithCleanup(fun, data, cleanfun, cleandata)`: `fun(data)` as
    /// a native entry from a `CTXT_CCODE` record whose `cend` is `cleanfun`;
    /// then `cleanfun(cleandata)` (still in the record) and the record ends.
    /// `fun`'s result is written to `out`. An exit out of `fun` runs the
    /// `cend` in its leg before the jump; one out of `cleanfun` runs it
    /// again, as GNU R does.
    ///
    /// # Safety
    /// `fun` is `SEXP fun(void *)` callable with `data`, returning a live
    /// object; `cleanfun` is `void cleanfun(void *)` callable with
    /// `cleandata`.
    pub unsafe fn exec_with_cleanup(
        &mut self,
        base_env: Root<'_>,
        fun: *const c_void,
        data: *mut c_void,
        cleanfun: unsafe extern "C" fn(*mut c_void),
        cleandata: *mut c_void,
        out: Out<'_>,
    ) -> RResult<()> {
        let mut init = Init::plain(self, ctxt::CCODE, rflags::LANDING);
        init.cloenv = base_env.bind(self).sexp();
        init.sysparent = init.cloenv;
        self.with_record(&init, |cx, c| {
            c.set_cend(Some(cleanfun));
            c.set_cenddata(cleandata);
            let a = [data as usize, 0, 0, 0, 0, 0];
            let mut res = 0usize;
            let o = (&raw mut res).cast::<c_void>();
            // SAFETY: the caller's contract.
            let jumped = cx.enter_native(c, |jb, scan, _| unsafe { try_call6(jb, fun, &a, 1, Ret6::Word, o, scan) });
            if jumped {
                return Err(cx.leave_native(c));
            }
            // R: context.c:R_ExecWithCleanup (PROTECT(result = fun(data)))
            // SAFETY: the caller's contract: fun returned a live object, and
            // nothing collected since.
            out.set(cx, unsafe { Ref::from_sexp(Sexp::from_ptr(res as *mut u8), cx) });
            if let Err(e) = cx.call_cend(cleanfun, cleandata) {
                // the record is the innermost again; its cend runs in the
                // leg (GNU R's R_run_onexits)
                return Err(match cx.arrive(c, e) {
                    Arrival::Pass(e) | Arrival::Stop(e) | Arrival::Landed(e) => e,
                });
            }
            cx.end_plain(c);
            Ok(())
        })
    }

    /// Whether any `LANDING` context (`R_ToplevelExec`, `R_UnwindProtect`,
    /// `R_ExecWithCleanup`, `.Call`, or a front-end host transition) is on
    /// the current context chain.
    #[inline]
    pub fn has_landing(&self) -> bool {
        self.ctxs().chain().any(|r| r.landing())
    }

    /// Find the innermost `LANDING` context for unwinding a poisoned isolate
    /// out of C without running R `on.exit`/`cend` handlers or allocating on
    /// the poisoned heap. Returns `None` if no native landing is on the chain.
    #[cold]
    pub fn prepare_poisoned_jump(&mut self) -> Option<Landing> {
        self.iso().innermost_landing()
    }

    /// What an export wrapper does with an exit before it jumps (GNU R's
    /// `R_jumpctxt` up to its `LONGJMP`): start the exit's leg from the
    /// record C code runs in (the `cend`s above the leg's stop run now,
    /// innermost first, while every frame is still there), then make the
    /// innermost native entry's record `R_GlobalContext`. The records above
    /// it were C's, and are gone with the jump. Call [`Landing::jump`]
    /// once the export's capability has ended.
    ///
    /// Aborts if no native entry is on the chain: C code that runs outside
    /// one cannot be left.
    pub fn prepare_jump(&mut self, e: RError) -> Landing {
        let e = self.start_leg(e);
        let RError { .. } = e; // (the record stays pending; the trampoline's owner resumes it)
        let Some(landing) = self.iso().innermost_landing() else {
            abort_c_boundary("robigo: an exit from C code that no native entry called");
        };
        landing
    }
}

/// Panic out of a native frame after a `longjmp` carried a poisoned-isolate
/// unwind back into Rust; [`Cx::run_transactional`] catches `PoisonedLanding`
/// without touching R heap state.
#[cold]
#[inline(never)]
fn panic_poisoned_native(cx: &Cx) -> ! {
    std::panic::panic_any(crate::checkpoint::PoisonedLanding(
        cx.poison_reason().unwrap_or("isolate poisoned across native boundary"),
    ))
}

impl crate::isolate::Isolate {
    /// Locate the innermost `LANDING` context, make it `R_GlobalContext`, and
    /// return its [`Landing`]. Deliberately runs no `on.exit`/`cend` and does
    /// no heap allocation, so it is shared by normal `prepare_jump` (after
    /// `start_leg`), `prepare_poisoned_jump`, and `enter_export`'s poisoned
    /// re-entry guard.
    pub(crate) fn innermost_landing(&self) -> Option<Landing> {
        let st = self.contexts();
        let l = st.chain().find(|r| r.landing())?;
        st.global.set(l.ptr());
        // SAFETY: a record's jump buffer is a field of a live record.
        Some(Landing { jb: unsafe { NonNull::new_unchecked(l.jmpbuf()) }, rec: l.id() })
    }
}

/// Write a fatal diagnostic to stderr without panicking and abort the process.
#[cold]
#[inline(never)]
fn abort_c_boundary(msg: &str) -> ! {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = err.write_all(msg.as_bytes());
    let _ = err.write_all(b"\n");
    let _ = err.flush();
    std::process::abort()
}

/// Snapshot for [`enter_export`] panic containment: zero `Global` root
/// allocations on the healthy happy path, reusing
/// [`crate::checkpoint::ScalarSnapshot`] (for `PendingExits`, `PPACCT`,
/// `RCNTXT` scalar globals, sink hooks, and `gc_inhibit`) together with the
/// isolate's optional higher-layer [`crate::checkpoint::CheckpointHooks`] (for
/// `Connections` sinks and `RtState` transient state) so a recoverable panic
/// converted to an R error never leaves higher-layer runtime state dirty.
///
/// Unlike [`crate::checkpoint::EvalCheckpoint`], this snapshot does not root
/// or restore `bc_expr`, `handler_stack`, `restart_stack`, `srcref`, `vmax`,
/// or the value-stack frame: that is safe because every setter of those fields
/// runs inside an unwind guard (`bc_activation`'s `RestoreBc*` guards, context
/// `Unlink`, `enter_raw`'s `EndCallback` frame restore), a moving collection
/// rewrites traced context fields in place, and the subsequent `longjmp` to
/// the native `LANDING` restores `handler_stack`, `restart_stack`, `srcref`,
/// and `vmax` via `R_restore_globals`. When a `Contexts` scalar global is
/// added, update [`crate::checkpoint::ScalarSnapshot`] so both paths stay in
/// lockstep.
struct CExportSnapshot {
    scalars: crate::checkpoint::ScalarSnapshot,
    layer_token: Option<(crate::checkpoint::CheckpointHooks, u64)>,
}

impl CExportSnapshot {
    #[inline(always)]
    fn capture(cx: &Cx) -> Self {
        let layer_token = cx.iso().checkpoint_hooks.get().and_then(|h| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (h.begin)(cx))) {
                Ok(tok) => Some((h, tok)),
                Err(_) => {
                    cx.poison("panic during C export checkpoint begin");
                    None
                }
            }
        });
        CExportSnapshot { scalars: crate::checkpoint::ScalarSnapshot::capture(cx), layer_token }
    }

    #[inline(always)]
    fn commit(self, cx: &Cx) {
        if let Some((h, tok)) = self.layer_token
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (h.commit)(cx, tok))).is_err()
        {
            cx.poison("panic during C export checkpoint commit");
        }
    }

    #[cold]
    #[inline(never)]
    fn rollback(self, cx: &mut Cx) {
        // `ScalarSnapshot::rollback` marks the isolate poisoned whenever it
        // returns `false` (corrupt chain or already poisoned), so `enter_export`
        // takes the fatal path below. Poison defensively in release builds too.
        if !self.scalars.rollback(cx.iso(), "RCNTXT chain corrupted across C export panic") {
            debug_assert!(cx.is_poisoned());
            if !cx.is_poisoned() {
                cx.poison("C export panic rollback left the isolate healthy");
            }
            return;
        }
        if let Some((h, tok)) = self.layer_token
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (h.rollback)(cx, tok))).is_err()
        {
            cx.poison("panic during C export checkpoint rollback");
        }
    }
}

/// The Rust half of a C API export (robigo-rtapi's machine entries,
/// docs/g3.md §3 item 6, §6.5): C code of the isolate whose block is the
/// thread's (`robigo_cg`) called the export, whose machine entry pushed the
/// callee-saved registers C left in place and passes `lo`, the lowest of
/// their addresses. Closes the open C segment at `lo` into `seg` (a node in
/// the caller's frame), runs `f` with a capability of that isolate
/// ([`enter_raw`]), and reopens the segment. An `Err` from `f` has had what
/// GNU R's `R_jumpctxt` runs before its `LONGJMP` ([`Cx::prepare_jump`]):
/// the caller jumps to the returned [`Landing`] once its own frame holds
/// nothing to drop.
///
/// No Rust frame is ever scanned: `[lo, top)` holds C's frames and the
/// registers the entry pushed, and the export's own frames are below `lo`.
///
/// Aborts if no isolate runs C code on this thread, or if no C segment is
/// open (an export called from outside a native entry: a thread of C's own,
/// or Rust code).
///
/// # Safety
/// `lo` is the address of the lowest register the export's machine entry
/// pushed, every callee-saved register value C left in place is in
/// `[lo, top)` or spilled into `seg`, and `seg` stays in place until this
/// returns. Called from an export whose caller is C code that a native
/// entry of the thread's current isolate runs.
pub unsafe fn enter_export<R>(
    lo: usize,
    seg: &mut robigo_heap::ScanSegment,
    f: impl FnOnce(&mut Cx) -> RResult<R>,
) -> Result<R, Landing> {
    let g = crate::capi::current();
    if g.is_null() {
        no_isolate();
    }
    // SAFETY: a non-null block is a live isolate's (the thread-local names
    // one while a native entry of it runs, or while it lives on the thread
    // that made it: either keeps it alive).
    let iso = unsafe { (*g).isolate.cast::<crate::isolate::Isolate>() };
    // SAFETY: as above.
    let core = unsafe { (*iso).core() };
    #[cfg(not(target_arch = "wasm32"))]
    {
        if core.scan_top() == 0 {
            no_native_entry();
        }
        // SAFETY: the caller's contract: [lo, top) holds C's frames and the
        // registers C left in place; `seg` outlives the reopen below.
        unsafe { core.close_scan_segment(seg, lo) };
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (lo, seg, core);
        // SAFETY: `iso` is live on this thread; `transition_mode` is set
        // while a native trampoline (`try_call65`/`try_call6`) is active.
        if unsafe { (*iso).transition_mode.get() }.is_none() {
            no_native_entry();
        }
    }
    // Refuse re-entry on an already-poisoned isolate without running `f` or
    // unwinding across `extern "C"`.
    // SAFETY: `iso` is live on this thread and no capability is currently active.
    if unsafe { (*iso).check_health() == crate::isolate::IsolateHealth::Poisoned } {
        // SAFETY: reading the live context chain for an enclosing landing.
        let landing = unsafe { (*iso).innermost_landing() };
        #[cfg(not(target_arch = "wasm32"))]
        // SAFETY: reopen the segment closed above before jumping or aborting.
        unsafe {
            (*iso).core().reopen_scan_segment(seg);
        }
        if let Some(l) = landing {
            return Err(l);
        }
        abort_c_boundary("robigo: C API export called on a poisoned isolate with no native landing");
    }
    // SAFETY: the thread's block names a live isolate whose capability is
    // suspended by the native entry that runs the C caller (enter_raw
    // panics otherwise), on this thread. Contain any Rust panic before it can
    // cross the `extern "C"` ABI boundary (`#1276`).
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        enter_raw(iso, |cx| {
            let snap = CExportSnapshot::capture(cx);
            if cx.is_poisoned() {
                return match cx.prepare_poisoned_jump() {
                    Some(l) => Err(l),
                    None => abort_c_boundary("robigo: isolate poisoned entering C API export with no native landing"),
                };
            }
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(cx))) {
                Ok(Ok(v)) => {
                    if cx.is_poisoned() {
                        match cx.prepare_poisoned_jump() {
                            Some(l) => Err(l),
                            None => abort_c_boundary("robigo: isolate poisoned in C API export with no native landing"),
                        }
                    } else {
                        snap.commit(cx);
                        if cx.is_poisoned() {
                            match cx.prepare_poisoned_jump() {
                                Some(l) => Err(l),
                                None => {
                                    abort_c_boundary("robigo: isolate poisoned in C API export with no native landing")
                                }
                            }
                        } else {
                            Ok(v)
                        }
                    }
                }
                Ok(Err(e)) => {
                    if cx.is_poisoned() {
                        match cx.prepare_poisoned_jump() {
                            Some(l) => Err(l),
                            None => abort_c_boundary("robigo: isolate poisoned in C API export with no native landing"),
                        }
                    } else {
                        snap.commit(cx);
                        if cx.is_poisoned() {
                            match cx.prepare_poisoned_jump() {
                                Some(l) => Err(l),
                                None => {
                                    abort_c_boundary("robigo: isolate poisoned in C API export with no native landing")
                                }
                            }
                        } else {
                            Err(cx.prepare_jump(e))
                        }
                    }
                }
                Err(payload) => {
                    let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
                    snap.rollback(cx);
                    if cx.is_healthy() && cx.has_landing() {
                        // Recoverable C-boundary panic: convert to R error and
                        // unwind C cleanly via GNU R's `longjmp` / Win64 SEH.
                        let err_msg = format!("robigo internal panic: {msg}");
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let e = cx.error(&err_msg);
                            cx.prepare_jump(e)
                        })) {
                            Ok(landing) => Err(landing),
                            Err(_) => {
                                cx.poison("panic while reporting C export panic");
                                match cx.prepare_poisoned_jump() {
                                    Some(l) => Err(l),
                                    None => abort_c_boundary("robigo: double panic in C API export"),
                                }
                            }
                        }
                    } else {
                        if cx.is_healthy() {
                            cx.poison("panic in C API export without native landing");
                        }
                        match cx.prepare_poisoned_jump() {
                            Some(l) => Err(l),
                            None => abort_c_boundary(&format!(
                                "robigo: unrecoverable panic across C API boundary ({}): {msg}",
                                cx.poison_reason().unwrap_or("isolate poisoned")
                            )),
                        }
                    }
                }
            }
        })
    }));
    #[cfg(not(target_arch = "wasm32"))]
    // SAFETY: as above; `seg` is the innermost closed segment again (every
    // export closed later has reopened its own, and a jump past one restored
    // the chain of the record it landed at, which is below this frame).
    unsafe {
        (*iso).core().reopen_scan_segment(seg)
    };
    match r {
        Ok(res) => res,
        Err(payload) => {
            // Panic occurred inside `enter_raw` itself (e.g. re-entry while
            // active). Poison and abort cleanly rather than crossing `extern "C"`.
            let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
            // SAFETY: `iso` is live on this thread.
            unsafe { (*iso).mark_poisoned("panic entering C API export") };
            abort_c_boundary(&format!("robigo: fatal panic entering C API export: {msg}"))
        }
    }
}

/// The closed C segments of the thread's isolate, as
/// [`closed_scan_segments`] finds them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClosedSegments {
    /// How many it wrote into `out`.
    pub n: usize,
    /// It stopped before the chain's end: `out` was full, or a node failed
    /// the checks (a half-updated chain).
    pub cut: bool,
    /// The stack range it read nodes from, `[lo, hi)`: every word a caller
    /// reads near a segment's `lo` must be inside it too.
    pub stack: (usize, usize),
}

/// Each closed C segment of the thread's isolate, innermost first, into
/// `out` as (its `lo`, the segment node's own address). A diagnostic walks
/// the C frames of every native call on the stack from them (robigo-rtapi's
/// `ROBIGO_NATIVE_TRACE`), from a fault handler too: plain loads only, and
/// best effort, since a fault in the middle of an export's entry or return
/// can leave the chain half updated. So it reads nothing outside the live
/// part of the thread's stack, from `sp` (the caller's stack pointer, or
/// the interrupted one in a signal handler) to the top of the stack the
/// heap scans, and stops at the first node that is out of that range,
/// misaligned or not above the one before
/// ([`robigo_heap::ScanSegment::walk_chain`]).
/// The range is the thread's own stack even when a handler runs on an
/// alternate signal stack; a thread with no isolate gets nothing.
pub fn closed_scan_segments(sp: usize, out: &mut [(usize, usize)]) -> ClosedSegments {
    let g = crate::capi::current();
    if g.is_null() {
        return ClosedSegments::default();
    }
    // SAFETY: as in `enter_export`: a non-null block names a live isolate,
    // whose core this only reads.
    let iso = unsafe { (*g).isolate.cast::<crate::isolate::Isolate>() };
    // SAFETY: as above.
    let core = unsafe { (*iso).core() };
    let (lo, hi) = core.stack_bounds();
    let stack = (lo.max(sp), hi);
    if stack.0 >= stack.1 {
        // (an `sp` above the stack, a damaged one: an empty range, ordered;
        // `cut`: the chain was not walked at all, so not walked to its end)
        return ClosedSegments { n: 0, cut: true, stack: (hi, hi) };
    }
    // SAFETY: [sp, hi) is the live part of the thread's stack (from the
    // current or interrupted stack pointer to the top the heap scans), so
    // mapped, except the guard page an overflow's interrupted rsp may have
    // entered: only a damaged chain points there, and that read faults
    // inside the report, which is then lost (as before this check).
    let (n, cut) = unsafe { robigo_heap::ScanSegment::walk_chain(core.scan_state().chain, stack, out) };
    ClosedSegments { n, cut, stack }
}

/// [`enter_leaf`] for a leaf that changes the isolate's state (`vmaxset`,
/// `R_ReleaseObject`).
///
/// # Safety
/// As [`enter_leaf`], and `f` neither collects, exits nor runs R or C code:
/// no C segment is closed while it runs.
pub unsafe fn enter_leaf_mut<R>(f: impl FnOnce(&mut Cx) -> R) -> R {
    let g = crate::capi::current();
    if g.is_null() {
        no_isolate();
    }
    // SAFETY: `g` is a live isolate's CGlobals block on this thread.
    let iso = unsafe { (*g).isolate.cast::<crate::isolate::Isolate>() };
    // SAFETY: as in `enter_export`; the caller's contract keeps the open
    // segment unread. Contain any Rust panic before crossing `extern "C"`.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { enter_raw(iso, f) })) {
        Ok(v) => v,
        Err(payload) => {
            let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
            // SAFETY: `iso` is live on this thread.
            unsafe { (*iso).mark_poisoned("panic in mutable leaf C API export") };
            abort_c_boundary(&format!("robigo: unrecoverable panic in leaf C API export: {msg}"))
        }
    }
}

#[cold]
#[inline(never)]
fn no_isolate() -> ! {
    abort_c_boundary("robigo: a C API function was called on a thread where no isolate runs C code")
}

#[cold]
#[inline(never)]
fn no_native_entry() -> ! {
    abort_c_boundary("robigo: a C API function was called outside a native call")
}

/// [`enter_export`] for an export that cannot collect or exit but needs
/// the isolate (`Rprintf`, an accessor's slow path that only reads): no C
/// segment is closed, since nothing below collects. `f` gets the shared
/// capability only.
///
/// # Safety
/// As [`enter_export`], without `lo`: called from C code a native entry of
/// the thread's current isolate runs. `f` runs no R or C code: the C
/// segment stays open while it runs ([`alloc_vector_for_c`] relies on it).
pub unsafe fn enter_leaf<R>(f: impl FnOnce(&Cx) -> R) -> R {
    let g = crate::capi::current();
    if g.is_null() {
        no_isolate();
    }
    // SAFETY: `g` is a live isolate's CGlobals block on this thread.
    let iso = unsafe { (*g).isolate.cast::<crate::isolate::Isolate>() };
    // SAFETY: as in `enter_export`. Contain any Rust panic before crossing `extern "C"`.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { enter_raw(iso, |cx| f(cx)) })) {
        Ok(v) => v,
        Err(payload) => {
            let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
            // SAFETY: `iso` is live on this thread.
            unsafe { (*iso).mark_poisoned("panic in leaf C API export") };
            abort_c_boundary(&format!("robigo: unrecoverable panic in leaf C API export: {msg}"))
        }
    }
}

/// Like [`enter_leaf`], but returns `None` if no isolate is currently
/// executing native C code on this thread (`capi::current().is_null()` or
/// `scan_top() == 0`). Used by libc-interposed symbols (`dgettext`,
/// `bindtextdomain`, ...) so calls from Rust/glibc internals fall through
/// cleanly without aliasing an active `&mut Cx`.
///
/// # Safety
/// `f` must not collect, exit, or call back into R or C code.
pub unsafe fn try_enter_native_leaf<R>(f: impl FnOnce(&Cx) -> R) -> Option<R> {
    let g = crate::capi::current();
    if g.is_null() {
        return None;
    }
    // SAFETY: a non-null CGlobals belongs to a live isolate on this thread.
    let iso = unsafe { (*g).isolate.cast::<crate::isolate::Isolate>() };
    // SAFETY: checking `scan_top() != 0` confirms the isolate's capability is
    // suspended in a native C call (no live `&mut Cx` in Rust on this thread),
    // and `check_health()` reads `iso` on the owning thread outside GC.
    if unsafe { (*iso).core().scan_top() == 0 || (*iso).check_health() == crate::isolate::IsolateHealth::Poisoned } {
        return None;
    }
    // SAFETY: capability is suspended in a native call and `f` obeys the leaf contract.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { enter_raw(iso, |cx| f(cx)) })) {
        Ok(v) => Some(v),
        Err(payload) => {
            let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
            // SAFETY: `iso` is live on this thread.
            unsafe { (*iso).mark_poisoned("panic in interposed leaf C API export") };
            abort_c_boundary(&format!("robigo: unrecoverable panic in leaf C API export: {msg}"))
        }
    }
}

/// A small vector for C's `allocVector` with no machine entry: the heap's
/// quiet path ([`robigo_heap::Core::alloc_vector_quiet`]) when C code a
/// native entry runs calls it (the entry's C segment is open:
/// `Core::scan_top` is not 0), no safepoint is due (the poll word is clear,
/// so the entry's safepoint would do nothing), the moving debug collector
/// is off (an object handed to C is then marked, which the export does)
/// and so is `ROBIGO_RETRY_TORTURE`. None otherwise, with nothing changed:
/// the caller makes the export's call, which aborts where no segment is
/// open ([`enter_export`]). The thread's block names its isolate for the
/// isolate's whole life on the thread that made it, also between native
/// calls (C run by a bare [`crate::Cx::call_out`], such as a library's
/// constructor in `dlopen`, or an embedder's C), so the open segment is
/// what says C of a native entry runs. The result is C's, as an export's
/// result is: it never collects, so nothing needs a root.
///
/// # Safety
/// `g` is the thread's block (`robigo_cg`), not null: either a live isolate's
/// block, or the process-wide fallback block (whose null `isolate` makes this
/// return `None` so the export refuses foreign-thread entry). For a live
/// isolate, an open C segment means a native entry of it runs C on this thread
/// with its capability suspended: an export closes the segment before it makes
/// a capability, and reopens it after. The leaves ([`enter_leaf`],
/// [`enter_leaf_mut`]) make one with the segment open, but their Rust code runs
/// no C, so it never calls this. What stays the caller's is not to interrupt
/// the isolate's own work: no call from a signal handler or other asynchronous
/// code on this thread, as GNU R's `allocVector` is not async-signal-safe
/// either.
#[inline(always)]
pub unsafe fn alloc_vector_for_c(g: *mut crate::capi::CGlobals, t: u32, n: usize) -> Option<Sexp> {
    // SAFETY: the caller's contract: a live isolate's block (or fallback with
    // null `isolate`). The core is only read until the open segment shows the
    // capability is suspended, and then this is the only reference into it
    // while the call runs (the core calls nothing of ours).
    unsafe {
        let iso = (*g).isolate.cast::<crate::isolate::Isolate>();
        if iso.is_null() {
            return None;
        }
        if (*iso).core().scan_top() == 0 {
            return None;
        }
        if (*g).gc_move.get() != 0 {
            return None;
        }
        if (*iso).poll.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return None;
        }
        // ROBIGO_RETRY_TORTURE refuses each build's first allocation in
        // the export's build (`Cx::build_with`): the export makes them all
        #[cfg(feature = "retry-torture")]
        if (*iso).retry_torture.get() {
            return None;
        }
        (*iso).core().alloc_vector_quiet(t, n)
    }
}

/// GNU R's `ScalarLogical(x)` for C: the isolate's shared `R_FalseValue`,
/// `R_TrueValue` or `R_LogicalNAValue`, allocating nothing, with no
/// capability (a leaf: it reads three words), marked as handed to C under
/// the moving debug collector as an export's result is. Outside a native
/// entry (no open C segment) it aborts as the exports do: the four C
/// constructors keep one rule for where C may call them.
///
/// # Safety
/// As [`alloc_vector_for_c`].
// R: Rinlinedfuns.h:ScalarLogical
#[inline(always)]
pub unsafe fn logical_for_c(g: *mut crate::capi::CGlobals, x: i32) -> Sexp {
    let i = if x == robigo_heap::NA_LOGICAL { 2 } else { (x != 0) as usize };
    // SAFETY: the caller's contract: a live isolate's block (or fallback with
    // null `isolate`); the core is only read, the values are rooted by its
    // C API state, never freed, and the mark is sticky header state.
    unsafe {
        let iso = (*g).isolate.cast::<crate::isolate::Isolate>();
        if iso.is_null() {
            no_isolate();
        }
        if (*iso).core().scan_top() == 0 {
            no_native_entry();
        }
        let v = (*iso).capi_logicals()[i];
        if (*g).gc_move.get() != 0 {
            v.mark_seen_by_c();
        }
        v
    }
}

/// Restores `R_ToplevelContext` when a top-level record ends, on every
/// path.
struct RestoreToplevel {
    iso: NonNull<crate::isolate::Isolate>,
    top: *mut crate::context::Context,
}

impl Drop for RestoreToplevel {
    fn drop(&mut self) {
        // SAFETY: made inside `Cx::toplevel_with`, whose borrow keeps the
        // isolate alive.
        unsafe { self.iso.as_ref() }.contexts().toplevel.set(self.top);
    }
}

/// Bytes of a continuation's info vector: kind (u32), mask (i32), target.
const CONT_INFO: usize = 16;

/// Whether `x` has a continuation's shape.
fn is_cont(x: Sexp) -> bool {
    // SAFETY: `x` is a live object from a root; the cells and vector read
    // are checked to exist before they are read.
    unsafe {
        let ok = |y: Sexp| y.typ() == types::LISTSXP;
        if !ok(x) || !ok(x.cdr()) || !ok(x.cdr().cdr()) {
            return false;
        }
        let info = x.cdr().cdr().cdr();
        info.typ() == types::RAWSXP && !info.is_altrep() && info.std_len() as usize == CONT_INFO
    }
}

/// Write an exit's record into the continuation `x`.
///
/// # Safety
/// `x` is a live continuation and the record's objects are live.
unsafe fn store_cont(x: Sexp, rec: &ExitRecord) {
    // SAFETY: the caller's contract; `is_cont`'s shape.
    unsafe {
        x.set_car(rec.value);
        x.cdr().set_car(rec.condition);
        x.cdr().cdr().set_car(rec.call);
        let p = x.cdr().cdr().cdr().std_data();
        p.cast::<u32>().write_unaligned(rec.info.kind as u32);
        p.add(4).cast::<i32>().write_unaligned(rec.info.mask);
        p.add(8).cast::<u64>().write_unaligned(rec.info.target as u64);
    }
}

/// The exit's record a continuation `x` owns, its leg not started.
///
/// # Safety
/// `x` is a live continuation.
unsafe fn load_cont(x: Sexp) -> ExitRecord {
    // SAFETY: the caller's contract; `is_cont`'s shape.
    unsafe {
        let p = x.cdr().cdr().cdr().std_data();
        ExitRecord {
            info: ExitInfo {
                kind: kind_from_u8(p.cast::<u32>().read_unaligned() as u8),
                mask: p.add(4).cast::<i32>().read_unaligned(),
                target: p.add(8).cast::<u64>().read_unaligned() as usize,
            },
            value: x.car(),
            condition: x.cdr().car(),
            call: x.cdr().cdr().car(),
            stop: 0,
        }
    }
}
