//! Machine entries of the C API's exports (docs/g3.md §3 item 6, §6.5;
//! the foreman's decision on H2's question): every export that may collect
//! or exit is entered through a naked stub, generated per argument-count
//! class by [`entry!`], that pushes the callee-saved registers C left in
//! place just below its return address and calls the export's Rust body
//! with the lowest of their addresses as one more argument. The body closes
//! the C segment there ([`robigo_rtcore::enter_export`]): the segment holds
//! C's frames and registers and no word of a Rust frame, which is never
//! scanned (§3).
//!
//! The class is the number of integer-class arguments (x86-64 SysV: rdi,
//! rsi, rdx, rcx, r8, r9; AAPCS64: x0-x7; a `double` goes in an SSE or
//! SIMD register and does not count): the stub hands `lo` over in the next
//! integer register, so the body is the export's own signature plus
//! `lo: usize`. Classes 0 to [`INT_ARG_REGS`] - 1 exist; an export with
//! more integer arguments is an [`entry_spilled!`] one, whose stub stores
//! the argument registers below `lo` and hands the body their address and
//! that of C's stack arguments. A constant assertion checks each export's
//! class against its argument types ([`CArg::INT`]).
//!
//! The stubs are the only per-architecture code of the entries: each
//! target's stubs push the callee-saved registers ([`__entry_stub`] and
//! [`__entry_spill_stub`]; x86-64: rbp, rbx, r12-r15; aarch64: x19-x28 and
//! the frame record x29/x30). Their one contract with the collector is that
//! `lo` is the lowest of the saved-register slots: the scan of C's segment
//! covers [`lo`, `hi`) as plain words, so the slots' order and the exact
//! register set are free. They differ from robigo-heap's
//! `spill_callee_saved`, which stores x19-x29 into a buffer of its own for
//! the scan of a Rust caller's registers; neither reads the other's layout.
//!
//! The entries assume a little-endian target: [`SpilledArgs::next`] reads
//! an argument narrower than a word from the low bytes of its saved
//! register, so a big-endian target fails to compile.
//!
//! The body's arguments are rooted for its duration ([`CArg::enter`]: a
//! `SEXP` becomes a [`Root`] of the export's scope, marked as seen by C
//! under `ROBIGO_GC_MOVE=1`), and its result is handed back to C
//! ([`CRet::to_c`]). An exit leaves through [`robigo_rtcore::Landing::jump`]
//! once the body's frames hold nothing to drop.
//!
//! Exports that cannot collect, exit or run R code (accessors, `Rprintf`)
//! are plain `extern "C"` functions or C (`api.c`), with no stub.
//!
//! The machine entries exist for x86-64 SysV and AAPCS64 (Linux and
//! Apple's variant): other targets fail to compile (a naked stub per target
//! is the way to add one; a register spill into the body's frame would put
//! a Rust frame in the C segment, which §3 rules out).
//!
//! Two assumptions outside the Rust Reference are trusted here, as GNU R's
//! own C trusts them: a `longjmp` over Rust frames that hold nothing to
//! drop (RFC 2945's "plain old frames"; [`run`], `native.rs`), and a C++
//! exception stopping at a frame without unwind tables (libgcc's
//! behaviour), so it never unwinds through a body.

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!(
    "robigo-rtapi's machine entries (entry.rs) exist for x86-64 SysV and AAPCS64 only; another target needs its own naked stubs"
);

#[cfg(target_endian = "big")]
compile_error!(
    "robigo-rtapi's machine entries (entry.rs) assume a little-endian target: SpilledArgs reads a narrow argument from the low bytes of its saved register word"
);

/// The C ABI's integer argument registers: x86-64 SysV's six (rdi, rsi,
/// rdx, rcx, r8, r9), AAPCS64's eight (x0-x7).
#[cfg(target_arch = "x86_64")]
pub const INT_ARG_REGS: usize = 6;
#[cfg(target_arch = "aarch64")]
pub const INT_ARG_REGS: usize = 8;

use robigo_rtcore::{Cx, RResult, Ref, Root, ScanSegment, Scope, Sexp};
use std::ffi::{c_char, c_int, c_uint, c_void};

/// One argument of an export, as its body receives it.
///
/// # Safety
/// The type decides the export's ABI, which the naked stub relies on: it is
/// a scalar of at most 8 bytes that x86-64 SysV passes in one register, an
/// integer register exactly when [`CArg::INT`] is true and an SSE register
/// otherwise. A type passed in memory or in two registers (a struct, a
/// 16-byte value) breaks the stub's register hand-over and the caller's
/// saved registers. [`entry!`] checks the size and the register counts; the
/// class it cannot check.
pub unsafe trait CArg<'s>: Copy {
    /// Passed in an integer register (x86-64 SysV's INTEGER class).
    const INT: bool;
    /// What the body sees.
    type Body;
    /// Make the body's view: a `SEXP` is rooted in `s` for the body's
    /// duration (docs/g3.md §3 item 6) and marked as handed to C.
    fn enter(self, cx: &mut Cx, s: Scope<'s>) -> Self::Body;
}

// SAFETY: a pointer, one integer register.
unsafe impl<'s> CArg<'s> for Sexp {
    const INT: bool = true;
    type Body = Root<'s>;
    #[inline(always)]
    fn enter(self, cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
        // SAFETY: C's contract for every SEXP argument, as below.
        unsafe { cx.hand_to_c(self) };
        // SAFETY: C's contract for every SEXP argument of the API: a live
        // object (of this isolate: rooting checks the owner and panics
        // otherwise, which aborts in an export).
        s.root(cx, unsafe { Ref::from_sexp(self, cx) })
    }
}

/// A `SEXP` argument C may pass as NULL (`R_tryEval`'s `env`): rooted
/// when it is an object.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct OrNull(pub Sexp);

// SAFETY: a transparent pointer, one integer register.
unsafe impl<'s> CArg<'s> for OrNull {
    const INT: bool = true;
    type Body = Option<Root<'s>>;
    #[inline(always)]
    fn enter(self, cx: &mut Cx, s: Scope<'s>) -> Option<Root<'s>> {
        (!self.0.is_null()).then(|| self.0.enter(cx, s))
    }
}

macro_rules! plain_args {
    ($int:expr => $($t:ty),*) => {
        // SAFETY: C scalars of at most 8 bytes, in the register class `$int` says.
        $(unsafe impl<'s> CArg<'s> for $t {
            const INT: bool = $int;
            type Body = $t;
            #[inline(always)]
            fn enter(self, _: &mut Cx, _: Scope<'s>) -> $t {
                self
            }
        })*
    };
}
plain_args!(true => bool, c_int, c_uint, isize, usize, *const c_char, *mut c_char, *mut c_void, *const c_void, *const c_int, *mut c_int, *const f32, *const f64, *mut f64, *mut Sexp, *mut robigo_rt::rconn::RconnC);
plain_args!(false => f64);

// SAFETY: a function pointer, one integer register.
unsafe impl<'s, A, B> CArg<'s> for unsafe extern "C" fn(A) -> B {
    const INT: bool = true;
    type Body = Self;
    #[inline(always)]
    fn enter(self, _: &mut Cx, _: Scope<'s>) -> Self {
        self
    }
}

// SAFETY: a function pointer, one integer register.
unsafe impl<'s, A, B, C> CArg<'s> for unsafe extern "C" fn(A, B) -> C {
    const INT: bool = true;
    type Body = Self;
    #[inline(always)]
    fn enter(self, _: &mut Cx, _: Scope<'s>) -> Self {
        self
    }
}

/// What an export's body returns, as C receives it.
///
/// # Safety
/// `C` is returned in rax, rdx or xmm0 alone: a scalar of at most 8 bytes,
/// or `()`. A type returned through memory (a struct of more than 16 bytes)
/// makes the caller pass a hidden pointer in rdi, which the stub overwrites
/// with `lo`. [`entry!`] checks the size.
pub unsafe trait CRet {
    type C;
    fn to_c(self, cx: &Cx) -> Self::C;
}

// SAFETY: a pointer, returned in rax.
unsafe impl CRet for Sexp {
    type C = Sexp;
    /// A result object is C's from here (held by a C local, pinned by the
    /// conservative scan, protected by C if it lives on): marked as seen by
    /// C under `ROBIGO_GC_MOVE=1`.
    #[inline(always)]
    fn to_c(self, cx: &Cx) -> Sexp {
        // SAFETY: an export's result, a live object of this isolate (or
        // null for none).
        unsafe { cx.hand_to_c(self) };
        self
    }
}

macro_rules! plain_ret {
    ($($t:ty),*) => {
        // SAFETY: scalars of at most 8 bytes, or `()`, returned in rax or xmm0.
        $(unsafe impl CRet for $t {
            type C = $t;
            #[inline(always)]
            fn to_c(self, _: &Cx) -> $t {
                self
            }
        })*
    };
}
plain_ret!((), bool, c_int, c_uint, isize, usize, f64, *mut c_void, *const c_char);

/// The body of every machine entry: close the segment at `lo`, run `f` in a
/// root scope with a capability of the thread's isolate, reopen, and return
/// `f`'s result to C, or jump with its exit.
///
/// # Safety
/// - `lo` is the address of the lowest callee-saved register the export's
///   stub pushed, just below its return address in C's frame;
/// - `seg` lives in the caller's frame, below `lo`, until this returns;
/// - the frames between the stub and this call hold nothing to drop (an
///   exit leaves through them with `longjmp`);
/// - the thread's isolate is current, with C's segment open.
#[inline(always)]
pub unsafe fn run<T: CRet>(lo: usize, seg: &mut ScanSegment, f: impl FnOnce(&mut Cx) -> RResult<T>) -> T::C {
    // SAFETY: the stub's contract: `lo` is the lowest register it pushed,
    // and `seg` lives in this frame, below `lo`, until this returns.
    let r = unsafe { robigo_rtcore::enter_export(lo, seg, |cx| f(cx).map(|v| v.to_c(cx))) };
    match r {
        Ok(v) => v,
        // SAFETY: the capability ended with enter_export, which reopened the
        // segment; this frame and the body's hold nothing to drop.
        Err(l) => unsafe { l.jump() },
    }
}

/// [`run`] for an export's machine entry ([`entry!`] and [`entry_spilled!`]):
/// an exit leaving C through it is also traced when `ROBIGO_NATIVE_TRACE` is
/// set ([`crate::native_trace`]), from the registers the stub pushed at `lo`
/// (the one other caller of [`run`], grDevices' `run_native`, is robigo's
/// own native, whose `lo` is laid out otherwise).
///
/// # Safety
/// As [`run`], and `lo` is the stub's: the callee-saved registers
/// `__entry_one!` / `__entry_spill_stub!` pushes, then the return address
/// into C — six registers on `x86_64` (return address at `lo + 48`), six
/// pairs on `aarch64` (at `lo + 88`); `native_trace` currently runs on
/// `x86_64` Linux only.
#[inline(always)]
pub unsafe fn run_export<T: CRet>(lo: usize, seg: &mut ScanSegment, f: impl FnOnce(&mut Cx) -> RResult<T>) -> T::C {
    // SAFETY: the caller's contract; the trace returns before the exit
    // leaves and holds nothing to drop then.
    unsafe {
        run(lo, seg, |cx| {
            let r = f(cx);
            if let Err(e) = &r
                && crate::native_trace::armed()
            {
                crate::native_trace::export_exit(cx, e, lo);
            }
            r
        })
    }
}

/// The stub of class `$n`: the register that receives `lo`.
#[cfg(target_arch = "x86_64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_lo_reg {
    (0) => {
        "rdi"
    };
    (1) => {
        "rsi"
    };
    (2) => {
        "rdx"
    };
    (3) => {
        "rcx"
    };
    (4) => {
        "r8"
    };
    (5) => {
        "r9"
    };
    // (the export's integer-register budget assert says why)
    ($n:tt) => {
        "no register"
    };
}

/// The stub of class `$n`: the register that receives `lo`.
#[cfg(target_arch = "aarch64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_lo_reg {
    (0) => {
        "x0"
    };
    (1) => {
        "x1"
    };
    (2) => {
        "x2"
    };
    (3) => {
        "x3"
    };
    (4) => {
        "x4"
    };
    (5) => {
        "x5"
    };
    (6) => {
        "x6"
    };
    (7) => {
        "x7"
    };
    // (the export's integer-register budget assert says why)
    ($n:tt) => {
        "no register"
    };
}

/// The machine stub of class `$n`, as assembly text with one operand,
/// `{body}`: push the callee-saved registers C left in place, hand the
/// lowest one's address to the body in the register after the arguments',
/// call it with the stack 16-byte aligned, restore, and return what the
/// body left in the result registers (rax/rdx/xmm0; x0/x1/d0).
#[cfg(target_arch = "x86_64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_stub {
    ($n:tt) => {
        concat!(
            "push rbp\n",
            "push rbx\n",
            "push r12\n",
            "push r13\n",
            "push r14\n",
            "push r15\n",
            "mov ",
            $crate::__entry_lo_reg!($n),
            ", rsp\n",
            "sub rsp, 8\n",
            "call {body}\n",
            "add rsp, 8\n",
            "pop r15\n",
            "pop r14\n",
            "pop r13\n",
            "pop r12\n",
            "pop rbx\n",
            "pop rbp\n",
            "ret",
        )
    };
}

/// The machine stub of class `$n` (x86-64's above says what it does). The
/// frame record (x29, x30) goes first and x29 points at it, so a frame-
/// pointer walk crosses the stub; six pairs keep sp 16-byte aligned.
#[cfg(target_arch = "aarch64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_stub {
    ($n:tt) => {
        concat!(
            "stp x29, x30, [sp, #-16]!\n",
            "mov x29, sp\n",
            "stp x27, x28, [sp, #-16]!\n",
            "stp x25, x26, [sp, #-16]!\n",
            "stp x23, x24, [sp, #-16]!\n",
            "stp x21, x22, [sp, #-16]!\n",
            "stp x19, x20, [sp, #-16]!\n",
            "mov ",
            $crate::__entry_lo_reg!($n),
            ", sp\n",
            "bl {body}\n",
            "ldp x19, x20, [sp], #16\n",
            "ldp x21, x22, [sp], #16\n",
            "ldp x23, x24, [sp], #16\n",
            "ldp x25, x26, [sp], #16\n",
            "ldp x27, x28, [sp], #16\n",
            "ldp x29, x30, [sp], #16\n",
            "ret",
        )
    };
}

/// The machine stub of an [`entry_spilled!`] export, as assembly text with
/// one operand, `{body}`: push the callee-saved registers as
/// [`__entry_stub`] does, store the [`INT_ARG_REGS`] argument registers
/// below them, and call `body(lo, regs, stack)`: `lo` the lowest
/// callee-saved register's address, `regs` the stored argument registers',
/// `stack` the caller's first stack argument's.
#[cfg(target_arch = "x86_64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_spill_stub {
    () => {
        concat!(
            "push rbp\n",
            "push rbx\n",
            "push r12\n",
            "push r13\n",
            "push r14\n",
            "push r15\n",
            "mov rax, rsp\n",
            // (above the six registers and the return address)
            "lea r10, [rsp + 56]\n",
            "push r9\n",
            "push r8\n",
            "push rcx\n",
            "push rdx\n",
            "push rsi\n",
            "push rdi\n",
            "mov rdi, rax\n",
            "mov rsi, rsp\n",
            "mov rdx, r10\n",
            "sub rsp, 8\n",
            "call {body}\n",
            "add rsp, 56\n",
            "pop r15\n",
            "pop r14\n",
            "pop r13\n",
            "pop r12\n",
            "pop rbx\n",
            "pop rbp\n",
            "ret",
        )
    };
}

/// The machine stub of an [`entry_spilled!`] export (x86-64's above says
/// what it does).
#[cfg(target_arch = "aarch64")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_spill_stub {
    () => {
        concat!(
            "stp x29, x30, [sp, #-16]!\n",
            "mov x29, sp\n",
            "stp x27, x28, [sp, #-16]!\n",
            "stp x25, x26, [sp, #-16]!\n",
            "stp x23, x24, [sp, #-16]!\n",
            "stp x21, x22, [sp, #-16]!\n",
            "stp x19, x20, [sp, #-16]!\n",
            "mov x9, sp\n",
            // (sp at entry: above the six pairs)
            "add x10, sp, #96\n",
            "stp x6, x7, [sp, #-16]!\n",
            "stp x4, x5, [sp, #-16]!\n",
            "stp x2, x3, [sp, #-16]!\n",
            "stp x0, x1, [sp, #-16]!\n",
            "mov x0, x9\n",
            "mov x1, sp\n",
            "mov x2, x10\n",
            "bl {body}\n",
            "add sp, sp, #64\n",
            "ldp x19, x20, [sp], #16\n",
            "ldp x21, x22, [sp], #16\n",
            "ldp x23, x24, [sp], #16\n",
            "ldp x25, x26, [sp], #16\n",
            "ldp x27, x28, [sp], #16\n",
            "ldp x29, x30, [sp], #16\n",
            "ret",
        )
    };
}

/// The arguments an [`entry_spilled!`] stub stored: the integer argument
/// registers', then the caller's stack arguments, read in order.
#[doc(hidden)]
pub struct SpilledArgs {
    regs: *const usize,
    stack: *const u8,
    next_reg: usize,
    stack_off: usize,
}

impl SpilledArgs {
    /// # Safety
    /// `regs` and `stack` are the addresses [`__entry_spill_stub`] passed.
    #[inline(always)]
    pub unsafe fn new(regs: *const usize, stack: *const u8) -> Self {
        SpilledArgs { regs, stack, next_reg: 0, stack_off: 0 }
    }

    /// The next argument, of integer class `T` (at most 8 bytes).
    ///
    /// # Safety
    /// The export's C signature has an argument of type `T` here.
    #[inline(always)]
    pub unsafe fn next<'s, T: CArg<'s>>(&mut self) -> T {
        const { assert!(T::INT && size_of::<T>() <= 8) };
        if self.next_reg < INT_ARG_REGS {
            // SAFETY: the stub stored INT_ARG_REGS words at `regs`; a
            // narrower argument is the low bytes of its (little-endian) word.
            let v = unsafe { self.regs.add(self.next_reg).cast::<T>().read() };
            self.next_reg += 1;
            return v;
        }
        // Apple's arm64 ABI packs stack arguments at their natural size and
        // alignment; SysV and AAPCS64 give each an 8-byte slot
        let at = if cfg!(all(target_vendor = "apple", target_arch = "aarch64")) {
            self.stack_off.next_multiple_of(align_of::<T>())
        } else {
            self.stack_off
        };
        // SAFETY: the caller's contract: this argument is on C's stack at `at`.
        let v = unsafe { self.stack.add(at).cast::<T>().read_unaligned() };
        self.stack_off =
            if cfg!(all(target_vendor = "apple", target_arch = "aarch64")) { at + size_of::<T>() } else { at + 8 };
        v
    }
}

/// Define C API exports with machine entries:
///
/// ```ignore
/// entry! {
///     /// GNU R's `Rf_cons(car, cdr)`
///     [2] fn Rf_cons(car: Sexp, cdr: Sexp) -> Sexp => |cx, s, car, cdr| { ... }
/// }
/// ```
///
/// `[n]` is the argument-count class (integer-class arguments); the body
/// gets the capability, the export's root scope and the arguments as
/// [`CArg::enter`] made them, and returns `RResult` of the C result.
#[macro_export]
macro_rules! entry {
    ($(
        $(#[$m:meta])*
        [$n:tt] fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        $crate::__entry_one! { $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    )*};
}

#[macro_export]
#[doc(hidden)]
macro_rules! __entry_one {
    ($(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        const _: () = assert!(
            0 $(+ (<$t as $crate::entry::CArg<'static>>::INT as usize))* == $n,
            concat!("robigo-rtapi: ", stringify!($name), "'s argument-count class is not ", stringify!($n))
        );
        // `lo` goes in the integer register after the arguments'
        // (INT_ARG_REGS of them): one fewer arguments at most
        const _: () = assert!(
            $n < $crate::entry::INT_ARG_REGS,
            concat!(
                "robigo-rtapi: ", stringify!($name), " has ", stringify!($n),
                " integer-class arguments: the machine entry passes `lo` after them, in an argument register \
                 (entry_spilled! takes more)"
            )
        );
        // the stub hands `lo` over in a register: every argument and the
        // result fit one, and the SSE arguments the eight xmm registers
        const _: () = assert!(
            true $(&& ::core::mem::size_of::<$t>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8
                && 0 $(+ (!<$t as $crate::entry::CArg<'static>>::INT as usize))* <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the machine entry cannot pass")
        );
        $(#[$m])*
        #[unsafe(no_mangle)]
        #[unsafe(naked)]
        pub unsafe extern "C" fn $name($($a: $t),*) -> $ret {
            // (the stub's doc says what it does)
            ::core::arch::naked_asm!(
                $crate::__entry_stub!($n),
                body = sym $name::body,
            );
        }
        // the body, in a module of the export's name (a naked function holds
        // its assembly only), with the class EXPORTS is checked against
        #[allow(non_snake_case)]
        #[doc(hidden)]
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;
            #[allow(dead_code)]
            pub(crate) const CLASS: u8 = $n;
            /// # Safety
            /// Only the export's stub calls this, with `lo` as [`run`] states it.
            pub(super) unsafe extern "C" fn body($($a: $t,)* lo: usize) -> $ret {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = $crate::entry::CArg::enter($a, $cx, $s);)*
                        $body
                    })
                };
                // SAFETY: this fn's contract is `run`'s: its stub passes `lo`,
                // `seg` is in this frame, which holds nothing to drop when an
                // exit leaves.
                unsafe { $crate::entry::run_export(lo, seg.get(), f) }
            }
        }
    };
}

/// Define exports of any number of integer-class arguments (the `.C`,
/// `.Call` and `.Fortran` routines of six and more):
///
/// ```ignore
/// entry_spilled! {
///     fn robigo_rtapi_stats_rcont2(nrow: c_int, ..., matrix: *mut c_int) -> () => |cx, s| { ... }
/// }
/// ```
///
/// As [`entry!`]'s, but the stub ([`__entry_spill_stub`]) stores the
/// argument registers and the body reads them, and the stack arguments
/// after them, through [`SpilledArgs`]. The functions are `pub(crate)` and
/// not `no_mangle`: the package tables name them.
#[macro_export]
macro_rules! entry_spilled {
    ($(
        $(#[$m:meta])*
        fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        // every argument a word of the integer class, the result one register
        const _: () = assert!(
            true $(&& <$t as $crate::entry::CArg<'static>>::INT && ::core::mem::size_of::<$t>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the spilled entry cannot pass")
        );
        $(#[$m])*
        #[allow(non_snake_case, dead_code, clippy::too_many_arguments)]
        #[unsafe(naked)]
        pub(crate) unsafe extern "C" fn $name($($a: $t),*) -> $ret {
            // (the stub's doc says what it does)
            ::core::arch::naked_asm!($crate::__entry_spill_stub!(), body = sym $name::body);
        }
        #[allow(non_snake_case, dead_code)]
        #[doc(hidden)]
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            /// # Safety
            /// Only the export's stub calls this: `lo` its lowest callee-saved
            /// register, `regs` and `stack` its argument registers and C's
            /// stack arguments ([`SpilledArgs::new`]).
            #[cold]
            pub(super) unsafe extern "C" fn body(lo: usize, regs: *const usize, stack: *const u8) -> $ret {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                // SAFETY: the stub's addresses, read in the export's order.
                let mut args = unsafe { $crate::entry::SpilledArgs::new(regs, stack) };
                $(
                    // SAFETY: the export's C signature, in order.
                    let $a: $t = unsafe { args.next::<$t>() };
                )*
                let _ = &mut args;
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = $crate::entry::CArg::enter($a, $cx, $s);)*
                        $body
                    })
                };
                // SAFETY: `run_export`'s contract: `lo` from `__entry_spill_stub!`
                // (same callee-saved layout as `__entry_stub!`), `seg` in this
                // frame, which holds nothing to drop when an exit leaves.
                unsafe { $crate::entry::run_export(lo, seg.get(), f) }
            }
        }
    )*};
}

/// The segment node of one export call, in the body's frame.
#[doc(hidden)]
pub struct ScanSegmentNode(ScanSegment);

impl ScanSegmentNode {
    #[inline(always)]
    pub fn new() -> Self {
        ScanSegmentNode(ScanSegment::new())
    }

    #[inline(always)]
    pub fn get(&mut self) -> &mut ScanSegment {
        &mut self.0
    }
}

impl Default for ScanSegmentNode {
    fn default() -> Self {
        Self::new()
    }
}
