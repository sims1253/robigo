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

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "wasm32")))]
compile_error!(
    "robigo-rtapi's machine entries (entry.rs) exist for x86-64, AAPCS64, and wasm32 only; another target needs its own entries"
);

#[cfg(target_endian = "big")]
compile_error!(
    "robigo-rtapi's machine entries (entry.rs) assume a little-endian target: SpilledArgs reads a narrow argument from the low bytes of its saved register word"
);

/// The C ABI's integer argument registers: x86-64 SysV's six (rdi, rsi,
/// rdx, rcx, r8, r9), Win64's four positional slots (rcx, rdx, r8, r9),
/// AAPCS64's eight (x0-x7).
#[cfg(all(target_arch = "x86_64", not(windows)))]
pub const INT_ARG_REGS: usize = 6;
#[cfg(all(target_arch = "x86_64", windows))]
pub const INT_ARG_REGS: usize = 4;
#[cfg(target_arch = "aarch64")]
pub const INT_ARG_REGS: usize = 8;
#[cfg(target_arch = "wasm32")]
pub const INT_ARG_REGS: usize = 8;

// SEH exception handler defined in `robigo-heap/src/shim.c` that lets
// `longjmp` (`RtlUnwindEx`) unwind freely across stubs while aborting if a
// C++ exception attempts to unwind across the FFI boundary.
#[cfg(all(target_arch = "x86_64", windows))]
unsafe extern "C" {
    #[doc(hidden)]
    pub fn robigo_seh_cpp_boundary_handler();
}

use robigo_rtcore::{CSexp, Cx, RResult, Ref, Root, ScanSegment, Scope, Sexp};
use std::ffi::{c_char, c_int, c_uint, c_void};

/// One argument of an export, as its body receives it.
///
/// # Safety
/// The type decides the export's ABI (`Self::C`), which the naked stub relies
/// on: it is a scalar of at most 8 bytes that x86-64 SysV passes in one
/// register, an integer register exactly when [`CArg::INT`] is true and an SSE
/// register otherwise. A type passed in memory or in two registers (a struct,
/// a 16-byte value) breaks the stub's register hand-over and the caller's
/// saved registers. [`entry!`] checks the size and the register counts; the
/// class it cannot check.
pub unsafe trait CArg<'s>: Copy {
    /// Passed in an integer register (x86-64 SysV's INTEGER class).
    const INT: bool;
    /// The C-ABI representation passed across the `extern "C"` boundary
    /// (`CSexp` for `Sexp` / `OrNull`, `Self` for C scalars/pointers).
    type C: Copy;
    /// What the body sees.
    type Body;
    /// Make the body's view: a `SEXP` is rooted in `s` for the body's
    /// duration (docs/g3.md §3 item 6) and marked as handed to C.
    fn enter(c: Self::C, cx: &mut Cx, s: Scope<'s>) -> Self::Body;
}

// SAFETY: `CSexp` is a single pointer word (4 bytes on wasm32, 8 bytes on 64-bit).
unsafe impl<'s> CArg<'s> for Sexp {
    const INT: bool = true;
    type C = CSexp;
    type Body = Root<'s>;
    #[inline(always)]
    fn enter(c: CSexp, cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
        // SAFETY: C's contract for every SEXP argument: a live object of this isolate.
        let x = unsafe { c.into_sexp() };
        // SAFETY: C's contract for every SEXP argument, as below.
        unsafe { cx.hand_to_c(x) };
        // SAFETY: C's contract for every SEXP argument of the API: a live
        // object (of this isolate: rooting checks the owner and panics
        // otherwise, which aborts in an export).
        s.root(cx, unsafe { Ref::from_sexp(x, cx) })
    }
}

/// A `SEXP` argument C may pass as NULL (`R_tryEval`'s `env`): rooted
/// when it is an object.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct OrNull(pub CSexp);

// SAFETY: `CSexp` is a single pointer word.
unsafe impl<'s> CArg<'s> for OrNull {
    const INT: bool = true;
    type C = CSexp;
    type Body = Option<Root<'s>>;
    #[inline(always)]
    fn enter(c: CSexp, cx: &mut Cx, s: Scope<'s>) -> Option<Root<'s>> {
        (!c.is_null()).then(|| <Sexp as CArg<'s>>::enter(c, cx, s))
    }
}

macro_rules! plain_args {
    ($int:expr => $($t:ty),*) => {
        // SAFETY: C scalars of at most 8 bytes, in the register class `$int` says.
        $(unsafe impl<'s> CArg<'s> for $t {
            const INT: bool = $int;
            type C = $t;
            type Body = $t;
            #[inline(always)]
            fn enter(c: $t, _: &mut Cx, _: Scope<'s>) -> $t {
                c
            }
        })*
    };
}
plain_args!(true => bool, c_int, c_uint, isize, usize, *const c_char, *mut c_char, *mut c_void, *const c_void, *const c_int, *mut c_int, *const f32, *const f64, *mut f64, *mut Sexp, *mut CSexp, CSexp, *mut robigo_rt::rconn::RconnC);
plain_args!(false => f64);

// SAFETY: a function pointer, one integer register.
unsafe impl<'s, A, B> CArg<'s> for unsafe extern "C" fn(A) -> B {
    const INT: bool = true;
    type C = Self;
    type Body = Self;
    #[inline(always)]
    fn enter(c: Self, _: &mut Cx, _: Scope<'s>) -> Self {
        c
    }
}

// SAFETY: a function pointer, one integer register.
unsafe impl<'s, A, B, C> CArg<'s> for unsafe extern "C" fn(A, B) -> C {
    const INT: bool = true;
    type C = Self;
    type Body = Self;
    #[inline(always)]
    fn enter(c: Self, _: &mut Cx, _: Scope<'s>) -> Self {
        c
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
    type C: Copy;
    fn to_c(self, cx: &Cx) -> Self::C;
    /// Sentinel value returned on `wasm32` after marking the landing's jump
    /// buffer on an R exit (never observed by callers because the trampoline
    /// returns `jumped = 1`).
    fn default_c() -> Self::C;
}

// SAFETY: `CSexp` is a single pointer word returned in the integer return register.
unsafe impl CRet for Sexp {
    type C = CSexp;
    /// A result object is C's from here (held by a C local, pinned by the
    /// conservative scan, protected by C if it lives on): marked as seen by
    /// C under `ROBIGO_GC_MOVE=1`.
    #[inline(always)]
    fn to_c(self, cx: &Cx) -> CSexp {
        // SAFETY: an export's result, a live object of this isolate (or
        // null for none).
        unsafe { cx.hand_to_c(self) };
        self.to_c()
    }
    #[inline(always)]
    fn default_c() -> CSexp {
        CSexp::NULL
    }
}

// SAFETY: `CSexp` is a single pointer word returned in the integer return register.
unsafe impl CRet for CSexp {
    type C = CSexp;
    #[inline(always)]
    fn to_c(self, cx: &Cx) -> CSexp {
        // SAFETY: an export's result, a live object of this isolate (or null).
        unsafe { cx.hand_to_c(self.into_sexp()) };
        self
    }
    #[inline(always)]
    fn default_c() -> CSexp {
        CSexp::NULL
    }
}

macro_rules! plain_ret {
    ($($t:ty => $def:expr),* $(,)?) => {
        // SAFETY: scalars of at most 8 bytes, or `()`, returned in rax or xmm0.
        $(unsafe impl CRet for $t {
            type C = $t;
            #[inline(always)]
            fn to_c(self, _: &Cx) -> $t {
                self
            }
            #[inline(always)]
            fn default_c() -> $t {
                $def
            }
        })*
    };
}
plain_ret!(
    () => (),
    bool => false,
    c_int => 0,
    c_uint => 0,
    isize => 0,
    usize => 0,
    f64 => 0.0,
    *mut c_void => std::ptr::null_mut(),
    *const c_char => std::ptr::null(),
);

/// The body of every machine entry: close the segment at `lo`, run `f` in a
/// root scope with a capability of the thread's isolate, reopen, and return
/// `f`'s result to C, or jump with its exit.
///
/// # Safety
/// - `lo` is the address of the lowest callee-saved register the export's
///   stub pushed, just below its return address in C's frame (unused on `wasm32`);
/// - `seg` lives in the caller's frame, below `lo`, until this returns;
/// - on native targets, the frames between the stub and this call hold nothing
///   to drop (an exit leaves through them with `longjmp`);
/// - the thread's isolate is current, with C's segment open (or a `wasm32`
///   native trampoline active).
#[inline(always)]
pub unsafe fn run<T: CRet>(lo: usize, seg: &mut ScanSegment, f: impl FnOnce(&mut Cx) -> RResult<T>) -> T::C {
    // SAFETY: the stub's contract: `lo` is the lowest register it pushed,
    // and `seg` lives in this frame, below `lo`, until this returns.
    let r = unsafe { robigo_rtcore::enter_export(lo, seg, |cx| f(cx).map(|v| v.to_c(cx))) };
    match r {
        Ok(v) => v,
        #[cfg(not(target_arch = "wasm32"))]
        // SAFETY: the capability ended with enter_export, which reopened the
        // segment; this frame and the body's hold nothing to drop.
        Err(l) => unsafe { l.jump() },
        #[cfg(target_arch = "wasm32")]
        Err(l) => {
            // SAFETY: enclosing `try_call65`/`try_call6` landing is live on this thread.
            unsafe { l.mark_jumped() };
            T::default_c()
        }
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
#[cfg(all(target_arch = "x86_64", not(windows)))]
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

/// The stub of total-arg class `$k` (0..3) on Win64: the positional
/// integer register that receives `lo`.
#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_lo_reg {
    (0) => {
        "rcx"
    };
    (1) => {
        "rdx"
    };
    (2) => {
        "r8"
    };
    (3) => {
        "r9"
    };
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
#[cfg(all(target_arch = "x86_64", not(windows)))]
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

/// Win64 x86-64 fast stub for exports with 0..=3 total arguments.
/// Saves all 8 Win64 callee-saved integer registers (rbp, rbx, rdi, rsi,
/// r12-r15), allocates 32-byte shadow space + 8-byte alignment (40 bytes),
/// passes `lo = rsp + 40` in positional slot `$k`, and emits complete SEH
/// unwind metadata (`.pdata`/`.xdata`) plus C++ exception boundary handler.
#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_stub {
    ($k:tt) => {
        concat!(
            ".seh_proc {self_sym}\n",
            "push rbp\n",
            ".seh_pushreg rbp\n",
            "push rbx\n",
            ".seh_pushreg rbx\n",
            "push rdi\n",
            ".seh_pushreg rdi\n",
            "push rsi\n",
            ".seh_pushreg rsi\n",
            "push r12\n",
            ".seh_pushreg r12\n",
            "push r13\n",
            ".seh_pushreg r13\n",
            "push r14\n",
            ".seh_pushreg r14\n",
            "push r15\n",
            ".seh_pushreg r15\n",
            "sub rsp, 40\n",
            ".seh_stackalloc 40\n",
            ".seh_endprologue\n",
            "lea ",
            $crate::__entry_lo_reg!($k),
            ", [rsp + 40]\n",
            "call {body}\n",
            "add rsp, 40\n",
            "pop r15\n",
            "pop r14\n",
            "pop r13\n",
            "pop r12\n",
            "pop rsi\n",
            "pop rdi\n",
            "pop rbx\n",
            "pop rbp\n",
            "ret\n",
            ".seh_handler {seh_handler}, @except\n",
            ".seh_endproc",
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
#[cfg(all(target_arch = "x86_64", not(windows)))]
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

/// Win64 x86-64 spilled stub for exports with 4+ total arguments (including
/// mixed integer and `f64` arguments) and `entry_spilled!`.
///
/// Stack frame after prologue (`rsp_entry ≡ 8 mod 16`):
///   `[rsp + 0..32)`    32-byte Win64 shadow space for `body`
///   `[rsp + 32..64)`   saved `rcx, rdx, r8, r9`
///   `[rsp + 64..96)`   saved `xmm0, xmm1, xmm2, xmm3`
///   `[rsp + 96..104)`  8-byte alignment pad (`rsp ≡ 0 mod 16`)
///   `[rsp + 104..168)` 8 callee-saved integer regs (`r15..rbp`), `lo = rsp + 104`
///   `[rsp + 168..176)` return address
///   `[rsp + 176..208)` caller's 32-byte shadow space
///   `[rsp + 208..]`    caller's stack arguments (slot 4, 5, ...)
#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_spill_stub {
    () => {
        concat!(
            ".seh_proc {self_sym}\n",
            "push rbp\n",
            ".seh_pushreg rbp\n",
            "push rbx\n",
            ".seh_pushreg rbx\n",
            "push rdi\n",
            ".seh_pushreg rdi\n",
            "push rsi\n",
            ".seh_pushreg rsi\n",
            "push r12\n",
            ".seh_pushreg r12\n",
            "push r13\n",
            ".seh_pushreg r13\n",
            "push r14\n",
            ".seh_pushreg r14\n",
            "push r15\n",
            ".seh_pushreg r15\n",
            "sub rsp, 104\n",
            ".seh_stackalloc 104\n",
            ".seh_endprologue\n",
            "mov [rsp + 32], rcx\n",
            "mov [rsp + 40], rdx\n",
            "mov [rsp + 48], r8\n",
            "mov [rsp + 56], r9\n",
            "movsd qword ptr [rsp + 64], xmm0\n",
            "movsd qword ptr [rsp + 72], xmm1\n",
            "movsd qword ptr [rsp + 80], xmm2\n",
            "movsd qword ptr [rsp + 88], xmm3\n",
            "lea rcx, [rsp + 104]\n",
            "lea rdx, [rsp + 32]\n",
            "lea r8, [rsp + 64]\n",
            "lea r9, [rsp + 208]\n",
            "call {body}\n",
            "add rsp, 104\n",
            "pop r15\n",
            "pop r14\n",
            "pop r13\n",
            "pop r12\n",
            "pop rsi\n",
            "pop rdi\n",
            "pop rbx\n",
            "pop rbp\n",
            "ret\n",
            ".seh_handler {seh_handler}, @except\n",
            ".seh_endproc",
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

/// The arguments an [`entry_spilled!`] stub stored: the argument registers,
/// then the caller's stack arguments, read in order.
#[cfg(not(any(all(target_arch = "x86_64", windows), target_arch = "wasm32")))]
#[doc(hidden)]
pub struct SpilledArgs {
    regs: *const usize,
    stack: *const u8,
    next_reg: usize,
    stack_off: usize,
}

#[cfg(not(any(all(target_arch = "x86_64", windows), target_arch = "wasm32")))]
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
    /// The export's C signature has an argument of type `T::C` here.
    #[inline(always)]
    pub unsafe fn next<'s, T: CArg<'s>>(&mut self) -> T::C {
        const { assert!(T::INT && size_of::<T::C>() <= 8) };
        if self.next_reg < INT_ARG_REGS {
            // SAFETY: the stub stored INT_ARG_REGS words at `regs`; a
            // narrower argument is the low bytes of its (little-endian) word.
            let v = unsafe { self.regs.add(self.next_reg).cast::<T::C>().read() };
            self.next_reg += 1;
            return v;
        }
        // Apple's arm64 ABI packs stack arguments at their natural size and
        // alignment; SysV and AAPCS64 give each an 8-byte slot
        let at = if cfg!(all(target_vendor = "apple", target_arch = "aarch64")) {
            self.stack_off.next_multiple_of(align_of::<T::C>())
        } else {
            self.stack_off
        };
        // SAFETY: the caller's contract: this argument is on C's stack at `at`.
        let v = unsafe { self.stack.add(at).cast::<T::C>().read_unaligned() };
        self.stack_off =
            if cfg!(all(target_vendor = "apple", target_arch = "aarch64")) { at + size_of::<T::C>() } else { at + 8 };
        v
    }
}

/// Win64 positional spilled arguments: slots 0..3 read from `regs[slot]`
/// (for integer/pointer `T::INT`) or `xmm[slot]` (for `f64`), and slots 4+
/// read from 8-byte slots at `stack[(slot - 4) * 8]`.
#[cfg(all(target_arch = "x86_64", windows))]
#[doc(hidden)]
pub struct SpilledArgs {
    regs: *const usize,
    xmm: *const u64,
    stack: *const u8,
    slot: usize,
}

#[cfg(all(target_arch = "x86_64", windows))]
impl SpilledArgs {
    /// # Safety
    /// `regs`, `xmm`, and `stack` are the addresses [`__entry_spill_stub`] passed.
    #[inline(always)]
    pub unsafe fn new(regs: *const usize, xmm: *const u64, stack: *const u8) -> Self {
        SpilledArgs { regs, xmm, stack, slot: 0 }
    }

    /// The next positional Win64 argument of type `T` (integer/pointer or `f64`, at most 8 bytes).
    ///
    /// # Safety
    /// The export's C signature has an argument of type `T::C` at this position.
    #[inline(always)]
    pub unsafe fn next<'s, T: CArg<'s>>(&mut self) -> T::C {
        const { assert!(size_of::<T::C>() <= 8) };
        let idx = self.slot;
        self.slot += 1;
        if idx < INT_ARG_REGS {
            if T::INT {
                // SAFETY: the stub saved rcx/rdx/r8/r9 at `regs[0..4]`.
                unsafe { self.regs.add(idx).cast::<T::C>().read() }
            } else {
                // SAFETY: the stub saved xmm0..xmm3 at `xmm[0..4]`.
                unsafe { self.xmm.add(idx).cast::<T::C>().read() }
            }
        } else {
            // SAFETY: Win64 places arg `idx >= 4` in an 8-byte slot at `stack + (idx - 4) * 8`.
            unsafe { self.stack.add((idx - INT_ARG_REGS) * 8).cast::<T::C>().read_unaligned() }
        }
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
        $crate::__entry_one! { @export $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    )*};
}

/// Like [`entry!`], but defines a crate-private (`pub(crate)`) machine entry
/// without `#[unsafe(no_mangle)]`. Used for internal C-ABI callbacks inside
/// `cdylib` crates such as `robigo-libr` so `rustc` does not add internal
/// helper names to the dynamic symbol export table.
#[macro_export]
macro_rules! entry_internal {
    ($(
        $(#[$m:meta])*
        [$n:tt] fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        $crate::__entry_one! { @internal $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    )*};
}

#[cfg(not(any(all(target_arch = "x86_64", windows), target_arch = "wasm32")))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_one {
    (@export $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_one_impl! { [unsafe(no_mangle)] [pub] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
    (@internal $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_one_impl! { [] [pub(crate)] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
}

#[cfg(not(any(all(target_arch = "x86_64", windows), target_arch = "wasm32")))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_one_impl {
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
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
            true $(&& ::core::mem::size_of::<<$t as $crate::entry::CArg<'static>>::C>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8
                && 0 $(+ (!<$t as $crate::entry::CArg<'static>>::INT as usize))* <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the machine entry cannot pass")
        );
        $(#[$m])*
        $(#[$nm])?
        #[allow(non_snake_case)]
        #[unsafe(naked)]
        $vis unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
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
            pub(super) unsafe extern "C" fn body($($a: <$t as $crate::entry::CArg<'static>>::C,)* lo: usize) -> <$ret as $crate::entry::CRet>::C {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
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

/// Wasm32 `__entry_one!`: plain `extern "C" fn`s (no naked stubs, no stack
/// scanning, no SJLJ). Exits mark the landing's `JmpBuf` and return `CRet::default_c()`.
#[cfg(target_arch = "wasm32")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_one {
    (@export $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_wasm_impl! { [unsafe(no_mangle)] [pub] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
    (@internal $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_wasm_impl! { [] [pub(crate)] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
}

#[cfg(target_arch = "wasm32")]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_wasm_impl {
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        const _: () = assert!(
            0 $(+ (<$t as $crate::entry::CArg<'static>>::INT as usize))* == $n,
            concat!("robigo-rtapi: ", stringify!($name), "'s argument-count class is not ", stringify!($n))
        );
        $(#[$m])*
        $(#[$nm])?
        #[allow(non_snake_case)]
        $vis unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
            let mut seg = $crate::entry::ScanSegmentNode::new();
            let f = |$cx: &mut ::robigo_rtcore::Cx| {
                $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                    $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
                    $body
                })
            };
            // SAFETY: called inside a `wasm32` native trampoline (`try_call65`/`try_call6`).
            unsafe { $crate::entry::run_export(0, seg.get(), f) }
        }
        #[allow(non_snake_case)]
        #[doc(hidden)]
        pub(crate) mod $name {
            #[allow(dead_code)]
            pub(crate) const CLASS: u8 = $n;
        }
    };
}

/// Win64 `__entry_one!`: 0..=3 total args use the fast register stub (`__entry_stub!`),
/// while 4+ total args (including mixed int/float) automatically use the Win64
/// positional spilled stub (`__entry_spill_stub!`) so every export compiles with
/// zero call-site changes and full `.pdata`/`.xdata` SEH metadata.
#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_one {
    (@export $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_dispatch! { [unsafe(no_mangle)] [pub] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
    (@internal $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_dispatch! { [] [pub(crate)] $(#[$m])* [$n] fn $name($($a: $t),*) -> $ret => |$cx, $s| $body }
    };
}

#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_win_dispatch {
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident() -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_fast! { [$($nm)?] [$vis] $(#[$m])* [$n, 0] fn $name() -> $ret => |$cx, $s| $body }
    };
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($a0:ident: $t0:ty) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_fast! { [$($nm)?] [$vis] $(#[$m])* [$n, 1] fn $name($a0: $t0) -> $ret => |$cx, $s| $body }
    };
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($a0:ident: $t0:ty, $a1:ident: $t1:ty) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_fast! { [$($nm)?] [$vis] $(#[$m])* [$n, 2] fn $name($a0: $t0, $a1: $t1) -> $ret => |$cx, $s| $body }
    };
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($a0:ident: $t0:ty, $a1:ident: $t1:ty, $a2:ident: $t2:ty) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        $crate::__entry_win_fast! { [$($nm)?] [$vis] $(#[$m])* [$n, 3] fn $name($a0: $t0, $a1: $t1, $a2: $t2) -> $ret => |$cx, $s| $body }
    };
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt] fn $name:ident($($a:ident: $t:ty),+) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        const _: () = assert!(
            0 $(+ (<$t as $crate::entry::CArg<'static>>::INT as usize))* == $n,
            concat!("robigo-rtapi: ", stringify!($name), "'s argument-count class is not ", stringify!($n))
        );
        const _: () = assert!(
            true $(&& ::core::mem::size_of::<<$t as $crate::entry::CArg<'static>>::C>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the Win64 spilled entry cannot pass")
        );
        $(#[$m])*
        $(#[$nm])?
        #[allow(non_snake_case)]
        #[unsafe(naked)]
        $vis unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),+) -> <$ret as $crate::entry::CRet>::C {
            ::core::arch::naked_asm!(
                $crate::__entry_spill_stub!(),
                self_sym = sym $name,
                body = sym $name::body,
                seh_handler = sym $crate::entry::robigo_seh_cpp_boundary_handler,
            );
        }
        #[allow(non_snake_case)]
        #[doc(hidden)]
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;
            #[allow(dead_code)]
            pub(crate) const CLASS: u8 = $n;
            /// # Safety
            /// Only the export's Win64 spilled stub calls this.
            pub(super) unsafe extern "C" fn body(
                lo: usize,
                regs: *const usize,
                xmm: *const u64,
                stack: *const u8,
            ) -> <$ret as $crate::entry::CRet>::C {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                // SAFETY: the stub's saved register and stack argument addresses.
                let mut args = unsafe { $crate::entry::SpilledArgs::new(regs, xmm, stack) };
                $(
                    // SAFETY: the export's C signature, in positional order.
                    let $a: <$t as $crate::entry::CArg<'static>>::C = unsafe { args.next::<$t>() };
                )+
                let _ = &mut args;
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)+
                        $body
                    })
                };
                // SAFETY: `run_export`'s contract with Win64 stub `lo` and frame `seg`.
                unsafe { $crate::entry::run_export(lo, seg.get(), f) }
            }
        }
    };
}

#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
#[doc(hidden)]
macro_rules! __entry_win_fast {
    ([$($nm:meta)?] [$vis:vis] $(#[$m:meta])* [$n:tt, $k:tt] fn $name:ident($($a:ident: $t:ty),*) -> $ret:ty => |$cx:ident, $s:ident| $body:block) => {
        const _: () = assert!(
            0 $(+ (<$t as $crate::entry::CArg<'static>>::INT as usize))* == $n,
            concat!("robigo-rtapi: ", stringify!($name), "'s argument-count class is not ", stringify!($n))
        );
        const _: () = assert!(
            true $(&& ::core::mem::size_of::<<$t as $crate::entry::CArg<'static>>::C>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the Win64 entry cannot pass")
        );
        $(#[$m])*
        $(#[$nm])?
        #[allow(non_snake_case)]
        #[unsafe(naked)]
        $vis unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
            ::core::arch::naked_asm!(
                $crate::__entry_stub!($k),
                self_sym = sym $name,
                body = sym $name::body,
                seh_handler = sym $crate::entry::robigo_seh_cpp_boundary_handler,
            );
        }
        #[allow(non_snake_case)]
        #[doc(hidden)]
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;
            #[allow(dead_code)]
            pub(crate) const CLASS: u8 = $n;
            /// # Safety
            /// Only the export's Win64 stub calls this, with `lo` in positional slot `$k`.
            pub(super) unsafe extern "C" fn body($($a: <$t as $crate::entry::CArg<'static>>::C,)* lo: usize) -> <$ret as $crate::entry::CRet>::C {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
                        $body
                    })
                };
                // SAFETY: `run_export`'s contract with Win64 stub `lo` and frame `seg`.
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
#[cfg(not(any(all(target_arch = "x86_64", windows), target_arch = "wasm32")))]
#[macro_export]
macro_rules! entry_spilled {
    ($(
        $(#[$m:meta])*
        fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        // every argument a word of the integer class, the result one register
        const _: () = assert!(
            true $(&& <$t as $crate::entry::CArg<'static>>::INT && ::core::mem::size_of::<<$t as $crate::entry::CArg<'static>>::C>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the spilled entry cannot pass")
        );
        $(#[$m])*
        #[allow(non_snake_case, dead_code, clippy::too_many_arguments)]
        #[unsafe(naked)]
        pub(crate) unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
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
            pub(super) unsafe extern "C" fn body(lo: usize, regs: *const usize, stack: *const u8) -> <$ret as $crate::entry::CRet>::C {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                // SAFETY: the stub's addresses, read in the export's order.
                let mut args = unsafe { $crate::entry::SpilledArgs::new(regs, stack) };
                $(
                    // SAFETY: the export's C signature, in order.
                    let $a: <$t as $crate::entry::CArg<'static>>::C = unsafe { args.next::<$t>() };
                )*
                let _ = &mut args;
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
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

#[cfg(target_arch = "wasm32")]
#[macro_export]
macro_rules! entry_spilled {
    ($(
        $(#[$m:meta])*
        fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        $(#[$m])*
        #[allow(non_snake_case, dead_code, clippy::too_many_arguments)]
        pub(crate) unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
            let mut seg = $crate::entry::ScanSegmentNode::new();
            let f = |$cx: &mut ::robigo_rtcore::Cx| {
                $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                    $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
                    $body
                })
            };
            // SAFETY: called inside a `wasm32` native trampoline (`try_call65`/`try_call6`).
            unsafe { $crate::entry::run_export(0, seg.get(), f) }
        }
    )*};
}

#[cfg(all(target_arch = "x86_64", windows))]
#[macro_export]
macro_rules! entry_spilled {
    ($(
        $(#[$m:meta])*
        fn $name:ident($($a:ident: $t:ty),* $(,)?) -> $ret:ty => |$cx:ident, $s:ident| $body:block
    )*) => {$(
        const _: () = assert!(
            true $(&& ::core::mem::size_of::<<$t as $crate::entry::CArg<'static>>::C>() <= 8)*
                && ::core::mem::size_of::<<$ret as $crate::entry::CRet>::C>() <= 8,
            concat!("robigo-rtapi: ", stringify!($name), " has an argument or result the spilled entry cannot pass")
        );
        $(#[$m])*
        #[allow(non_snake_case, dead_code, clippy::too_many_arguments)]
        #[unsafe(naked)]
        pub(crate) unsafe extern "C" fn $name($($a: <$t as $crate::entry::CArg<'static>>::C),*) -> <$ret as $crate::entry::CRet>::C {
            ::core::arch::naked_asm!(
                $crate::__entry_spill_stub!(),
                self_sym = sym $name,
                body = sym $name::body,
                seh_handler = sym $crate::entry::robigo_seh_cpp_boundary_handler,
            );
        }
        #[allow(non_snake_case, dead_code)]
        #[doc(hidden)]
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            /// # Safety
            /// Only the export's Win64 spilled stub calls this.
            #[cold]
            pub(super) unsafe extern "C" fn body(
                lo: usize,
                regs: *const usize,
                xmm: *const u64,
                stack: *const u8,
            ) -> <$ret as $crate::entry::CRet>::C {
                let mut seg = $crate::entry::ScanSegmentNode::new();
                // SAFETY: the stub's saved register and stack argument addresses.
                let mut args = unsafe { $crate::entry::SpilledArgs::new(regs, xmm, stack) };
                $(
                    // SAFETY: the export's C signature, in positional order.
                    let $a: <$t as $crate::entry::CArg<'static>>::C = unsafe { args.next::<$t>() };
                )*
                let _ = &mut args;
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        $(let $a = <$t as $crate::entry::CArg<'_>>::enter($a, $cx, $s);)*
                        $body
                    })
                };
                // SAFETY: `run_export`'s contract with Win64 stub `lo` and frame `seg`.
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

#[cfg(test)]
mod tests {
    use robigo_rtcore::{OwnedIsolate, Sexp};
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn Rf_cons(car: Sexp, cdr: Sexp) -> Sexp;
        fn Rf_qnbeta(p: f64, a: f64, b: f64, ncp: f64, lower_tail: c_int, log_p: c_int) -> f64;
        fn Rf_error(fmt: *const c_char, ...) -> !;
        fn R_ToplevelExec(fun: unsafe extern "C" fn(*mut c_void), data: *mut c_void) -> c_int;
    }

    #[test]
    fn machine_entry_handles_fast_and_mixed_spilled_args() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        robigo_rt::install(cx);
        crate::install(cx);

        // 2-arg integer/pointer entry (fast path on SysV, AAPCS64, and Win64)
        unsafe extern "C" fn call_cons(data: *mut c_void) {
            // SAFETY: inside `R_ToplevelExec`'s native C segment; `data` points to `Sexp` nil.
            unsafe {
                let nil = *data.cast::<Sexp>();
                let pair = Rf_cons(nil, nil);
                assert!(!pair.is_null());
            }
        }
        // 6-arg mixed f64 + c_int entry (exercises Win64 spilled int+xmm+stack args!)
        unsafe extern "C" fn call_qnbeta(out: *mut c_void) {
            // SAFETY: inside `R_ToplevelExec`'s native C segment; `out` points to local `f64`.
            unsafe {
                let q = Rf_qnbeta(0.5, 2.0, 3.0, 1.0, 1, 0);
                *out.cast::<f64>() = q;
            }
        }
        // Error longjmp crossing a machine entry stub (exercises Win64 SEH RtlUnwindEx!)
        unsafe extern "C" fn call_error(_: *mut c_void) {
            // SAFETY: inside `R_ToplevelExec`, Rf_error longjmps cleanly back to R_ToplevelExec.
            unsafe {
                Rf_error(c"entry unwind smoke".as_ptr());
            }
        }

        let mut nil = cx.nil().sexp();
        let mut q = 0.0f64;
        // SAFETY: `cx.call_native6` opens a C segment and invokes `R_ToplevelExec`.
        unsafe {
            let ok1 = cx
                .call_native6(
                    R_ToplevelExec as *const c_void as *mut c_void,
                    [call_cons as *const () as usize, (&raw mut nil) as usize],
                    0,
                    robigo_rtcore::Ret6::Word,
                )
                .expect("R_ToplevelExec cons");
            assert_eq!(ok1, robigo_rtcore::Native6::Word(1));

            let ok2 = cx
                .call_native6(
                    R_ToplevelExec as *const c_void as *mut c_void,
                    [call_qnbeta as *const () as usize, (&raw mut q) as usize],
                    0,
                    robigo_rtcore::Ret6::Word,
                )
                .expect("R_ToplevelExec qnbeta");
            assert_eq!(ok2, robigo_rtcore::Native6::Word(1));
            assert!(q > 0.4 && q < 0.6, "unexpected Rf_qnbeta(0.5, 2, 3, 1, 1, 0) = {q}");

            let ok3 = cx
                .call_native6(
                    R_ToplevelExec as *const c_void as *mut c_void,
                    [call_error as *const () as usize, 0],
                    0,
                    robigo_rtcore::Ret6::Word,
                )
                .expect("R_ToplevelExec error");
            assert_eq!(ok3, robigo_rtcore::Native6::Word(0));
        }
    }

    crate::entry_internal! {
        [0] fn robigo_test_c_export_recoverable_panic() -> c_int => |cx, _s| {
            let _ = cx.exit(robigo_rtcore::Exit::new(robigo_rtcore::ExitKind::Error));
            panic!("fault-injected C export recoverable panic");
        }

        [0] fn robigo_test_c_export_heap_poison_panic() -> c_int => |cx, _s| {
            cx.set_fault_panic_on_collect(true);
            cx.collect();
            Ok(0)
        }
    }

    #[test]
    fn c_boundary_contains_recoverable_and_poisoning_panics() {
        // 1. Recoverable panic inside a C API `entry_internal!` export:
        //    contained before `extern "C"`, rolled back, converted to an R error,
        //    and unwound cleanly back to `R_ToplevelExec` while keeping the isolate Healthy.
        {
            let mut iso = OwnedIsolate::new();
            let cx = iso.cx();
            robigo_rt::install(cx);
            crate::install(cx);

            unsafe extern "C" fn call_recoverable_panic(_: *mut c_void) {
                // SAFETY: inside `R_ToplevelExec`'s native C segment.
                unsafe {
                    let _ = robigo_test_c_export_recoverable_panic();
                }
            }
            unsafe extern "C" fn call_cons_after(data: *mut c_void) {
                // SAFETY: inside `R_ToplevelExec`'s native C segment.
                unsafe {
                    let nil = *data.cast::<Sexp>();
                    let pair = Rf_cons(nil, nil);
                    assert!(!pair.is_null());
                }
            }

            // SAFETY: `cx.call_native6` opens a C segment and invokes `R_ToplevelExec`.
            let ok = unsafe {
                cx.call_native6(
                    R_ToplevelExec as *const c_void as *mut c_void,
                    [call_recoverable_panic as *const () as usize, 0],
                    0,
                    robigo_rtcore::Ret6::Word,
                )
            }
            .expect("R_ToplevelExec must catch R error produced from recoverable C export panic");
            assert_eq!(ok, robigo_rtcore::Native6::Word(0));
            assert_eq!(cx.health(), robigo_rtcore::IsolateHealth::Healthy);
            assert_eq!(cx.pending_exits(), 0);

            // Subsequent C API allocation and GC succeed on the healthy isolate.
            let mut nil = cx.nil().sexp();
            // SAFETY: `cx.call_native6` opens a C segment and invokes `R_ToplevelExec`.
            let ok2 = unsafe {
                cx.call_native6(
                    R_ToplevelExec as *const c_void as *mut c_void,
                    [call_cons_after as *const () as usize, (&raw mut nil) as usize],
                    0,
                    robigo_rtcore::Ret6::Word,
                )
            }
            .expect("subsequent C API call must succeed");
            assert_eq!(ok2, robigo_rtcore::Native6::Word(1));
            cx.collect();
        }

        // 2. Unrecoverable heap-collection panic inside a C API `entry_internal!` export:
        //    contained before `extern "C"`, marks `IsolateHealth::Poisoned`, jumps back
        //    via `LANDING` without running R code, surfaces `TransactionalPanic::Poisoned`,
        //    prevents reuse, and drops cleanly.
        {
            let mut iso = OwnedIsolate::new();
            {
                let cx = iso.cx();
                robigo_rt::install(cx);
                crate::install(cx);

                unsafe extern "C" fn call_heap_poison_panic(_: *mut c_void) {
                    // SAFETY: inside `R_ToplevelExec`'s native C segment.
                    unsafe {
                        let _ = robigo_test_c_export_heap_poison_panic();
                    }
                }

                let outcome = cx.run_transactional(|cx| {
                    // SAFETY: `cx.call_native6` opens a C segment and invokes `R_ToplevelExec`.
                    unsafe {
                        cx.call_native6(
                            R_ToplevelExec as *const c_void as *mut c_void,
                            [call_heap_poison_panic as *const () as usize, 0],
                            0,
                            robigo_rtcore::Ret6::Word,
                        )
                    }
                });
                assert!(
                    matches!(outcome, Err(robigo_rtcore::TransactionalPanic::Poisoned { .. })),
                    "expected Poisoned outcome across C boundary, got {outcome:?}"
                );
                assert_eq!(cx.health(), robigo_rtcore::IsolateHealth::Poisoned);
            }
            assert!(iso.is_poisoned());
            assert!(iso.try_cx().is_err());
            drop(iso);
        }
    }
}
