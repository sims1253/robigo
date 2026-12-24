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

pub const NATIVE_MAX_ARGS: usize = 65;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTransition {
    Leaf,
    Reentrant,
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Native6 {
    Word(usize),
    Double(f64),
    Complex([f64; 2]),
    Void,
}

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

#[must_use = "a Landing stands for a pending exit: jump to it"]
#[derive(Debug)]
pub struct Landing {
    jb: NonNull<JmpBuf>,
    rec: ContextId,
}

impl Landing {
    pub fn context(&self) -> ContextId {
        self.rec
    }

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

    /// # Safety
    /// Same lifetime contract as [`Landing::jump`]: the enclosing trampoline's
    /// record is still live on this thread.
    #[cfg(target_arch = "wasm32")]
    pub unsafe fn mark_jumped(self) {
        // SAFETY: the record's native entry is still running on this thread.
        unsafe { robigo_heap::unwind::mark_jumped(self.jb.as_ptr()) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopLevel {
    ExecNative,
    Exec,
    Repl,
}

impl Cx {
    #[inline]
    pub fn native_transition(&self) -> Option<NativeTransition> {
        self.iso().transition_mode.get()
    }

    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub fn transition_leaf<R>(&mut self, f: impl FnOnce(crate::isolate::Reentry<'_>) -> R) -> R {
        self.suspend_for_transition(NativeTransition::Leaf, f)
    }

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
            self.restore_c_state(c);
        }
        jumped
    }

    fn end_plain(&mut self, c: Rec) {
        if c.hidden() {
            return; // GNU R has no context here
        }
        let hs = self.unwind_handler_stack(c.handlerstack());
        self.ctxs().handler_stack.set(hs);
        self.ctxs().restart_stack.set(c.restartstack());
    }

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

    fn leave_native(&mut self, c: Rec) -> RError {
        if self.is_poisoned() {
            panic_poisoned_native(self);
        }
        match self.arrive(c, RError::new()) {
            Arrival::Pass(e) | Arrival::Stop(e) | Arrival::Landed(e) => e,
        }
    }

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

    pub fn toplevel(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        body: impl FnOnce(&mut Cx) -> RResult<()>,
    ) -> RResult<bool> {
        self.toplevel_with(global_env, base_env, TopLevel::Exec, |cx, _| body(cx).map_err(Some))
    }

    pub fn repl_toplevel(
        &mut self,
        global_env: Root<'_>,
        base_env: Root<'_>,
        body: impl FnOnce(&mut Cx) -> RResult<()>,
    ) -> RResult<bool> {
        self.toplevel_with(global_env, base_env, TopLevel::Repl, |cx, _| body(cx).map_err(Some))
    }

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

    pub fn make_unwind_cont<'g>(&'g self) -> Result<Ref<'g>, NeedGc> {
        let nil = self.nil();
        let info = self.alloc_copy(&[0u8; CONT_INFO])?.finish().into();
        let c3 = self.cons(nil, info)?;
        let c2 = self.cons(nil, c3)?;
        self.cons(nil, c2)
    }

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
                return Err(match cx.arrive(c, e) {
                    Arrival::Pass(e) | Arrival::Stop(e) | Arrival::Landed(e) => e,
                });
            }
            cx.end_plain(c);
            Ok(())
        })
    }

    #[inline]
    pub fn has_landing(&self) -> bool {
        self.ctxs().chain().any(|r| r.landing())
    }

    #[cold]
    pub fn prepare_poisoned_jump(&mut self) -> Option<Landing> {
        self.iso().innermost_landing()
    }

    pub fn prepare_jump(&mut self, e: RError) -> Landing {
        let e = self.start_leg(e);
        let RError { .. } = e; // (the record stays pending; the trampoline's owner resumes it)
        let Some(landing) = self.iso().innermost_landing() else {
            abort_c_boundary("robigo: an exit from C code that no native entry called");
        };
        landing
    }
}

#[cold]
#[inline(never)]
fn panic_poisoned_native(cx: &Cx) -> ! {
    std::panic::panic_any(crate::checkpoint::PoisonedLanding(
        cx.poison_reason().unwrap_or("isolate poisoned across native boundary"),
    ))
}

impl crate::isolate::Isolate {
    pub(crate) fn innermost_landing(&self) -> Option<Landing> {
        let st = self.contexts();
        let l = st.chain().find(|r| r.landing())?;
        st.global.set(l.ptr());
        // SAFETY: a record's jump buffer is a field of a live record.
        Some(Landing { jb: unsafe { NonNull::new_unchecked(l.jmpbuf()) }, rec: l.id() })
    }
}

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
            let msg = crate::checkpoint::panic_payload_message(payload.as_ref());
            // SAFETY: `iso` is live on this thread.
            unsafe { (*iso).mark_poisoned("panic entering C API export") };
            abort_c_boundary(&format!("robigo: fatal panic entering C API export: {msg}"))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClosedSegments {
    pub n: usize,
    pub cut: bool,
    pub stack: (usize, usize),
}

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

/// # Safety
/// `g` is the thread's block (`robigo_cg`), not null, with `(*g).isolate` not
/// null (callers in `api.c` check `g->isolate != NULL` to exclude the
/// process-wide fallback block before calling here). An open C segment means a
/// native entry of that isolate runs C on this thread with its capability
/// suspended: an export closes the segment before it makes a capability, and
/// reopens it after. The leaves ([`enter_leaf`], [`enter_leaf_mut`]) make one
/// with the segment open, but their Rust code runs no C, so it never calls
/// this. What stays the caller's is not to interrupt the isolate's own work: no
/// call from a signal handler or other asynchronous code on this thread, as GNU
/// R's `allocVector` is not async-signal-safe either.
#[inline(always)]
pub unsafe fn alloc_vector_for_c(g: *mut crate::capi::CGlobals, t: u32, n: usize) -> Option<Sexp> {
    // SAFETY: the caller's contract: a live isolate's block (`(*g).isolate`
    // non-null). The core is only read until the open segment shows the
    // capability is suspended, and then this is the only reference into it
    // while the call runs (the core calls nothing of ours).
    unsafe {
        let iso = (*g).isolate.cast::<crate::isolate::Isolate>();
        if (*iso).core().scan_top() == 0 {
            return None;
        }
        if (*g).gc_move.get() != 0 {
            return None;
        }
        if (*iso).poll.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return None;
        }
        #[cfg(feature = "retry-torture")]
        if (*iso).retry_torture.get() {
            return None;
        }
        (*iso).core().alloc_vector_quiet(t, n)
    }
}

/// # Safety
/// As [`alloc_vector_for_c`].
// R: Rinlinedfuns.h:ScalarLogical
#[inline(always)]
pub unsafe fn logical_for_c(g: *mut crate::capi::CGlobals, x: i32) -> Sexp {
    let i = if x == robigo_heap::NA_LOGICAL { 2 } else { (x != 0) as usize };
    // SAFETY: the caller's contract: a live isolate's block (`(*g).isolate`
    // non-null); the core is only read, the values are rooted by its C API
    // state, never freed, and the mark is sticky header state.
    unsafe {
        let iso = (*g).isolate.cast::<crate::isolate::Isolate>();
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

const CONT_INFO: usize = 16;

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
