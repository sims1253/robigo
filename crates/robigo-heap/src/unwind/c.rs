//! The native entries on a target that runs C (every target but build.rs's
//! `robigo_no_c`): the trampolines of `shim.c`, their jump records, and the
//! conservative scan's C loads. Linux and Apple only: `JmpBuf`'s word is
//! named for those two C libraries.

use super::{Ret6, Ret65};
use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;

/// The C library's `sigjmp_buf` (GNU R's `JMP_BUF` under
/// `HAVE_POSIX_SETJMP`, `Defn.h`), set with `sigsetjmp(x, 0)`: a context's
/// jump record. Opaque; only the trampolines write it. Its size and
/// alignment are the platform's, asserted against C in `shim.c` and by
/// `jmpbuf_is_the_c_library_one`.
#[repr(C)]
pub struct JmpBuf([MaybeUninit<JmpWord>; JMPBUF_WORDS]);

#[cfg(target_os = "linux")]
type JmpWord = u64;
#[cfg(target_vendor = "apple")]
type JmpWord = u32;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct JmpWord([u64; 2]);

/// `sizeof(sigjmp_buf)` (or `sizeof(jmp_buf)` on Windows), per platform (the
/// same table as `shim.c`'s).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const JMPBUF_SIZE: usize = 200;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub const JMPBUF_SIZE: usize = 312;
#[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
pub const JMPBUF_SIZE: usize = 152;
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub const JMPBUF_SIZE: usize = 196;
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub const JMPBUF_SIZE: usize = 256;

const JMPBUF_WORDS: usize = JMPBUF_SIZE / size_of::<JmpWord>();

impl JmpBuf {
    /// A record no trampoline has set yet.
    pub const UNSET: JmpBuf = JmpBuf([MaybeUninit::uninit(); JMPBUF_WORDS]);
}

impl Default for JmpBuf {
    fn default() -> Self {
        JmpBuf::UNSET
    }
}

unsafe extern "C" {
    /// `*out = f(args[0], ..., args[nargs - 1])` as a native entry with
    /// jump record `jb`; 1 if an exit jumped to `jb` (`*out` is then not
    /// written). `nargs` is `f`'s argument count, `0..=65` (`.Call` of no
    /// argument to 65; robigo-rtcore's `Cx::call_native65` asserts it in
    /// debug builds). The first six slots are passed in registers whatever
    /// `nargs` is, and the stub passes `nargs - 6` more on the stack, at
    /// most 59: on x86-64 `f` sees `nargs` clamped to `6..=65` slots,
    /// whatever `c_int` it is (elsewhere, and in the plain call, all 65 are
    /// passed).
    ///
    /// # Safety
    /// `jb` stays valid and in place, and is the jump target of no other
    /// running trampoline, until this returns. `args` must point at 65
    /// readable slots, whatever `f`'s arity or `nargs`. `f` must be a
    /// function of at most 65 pointer arguments returning a pointer or
    /// nothing, on an ABI where a callee ignores arguments it does not
    /// declare (see `shim.c`). `out` must be writable; it contains a
    /// meaningless word if `f` returns nothing.
    ///
    /// `scan_top` is null or [`crate::Core::scan_top_slot`] of the thread's
    /// core, which neither moves nor is dropped until this returns (two
    /// words: the open segment's top and routine; `f` becomes the routine,
    /// for the pin report): while `f` runs, a C segment of the
    /// conservative scan is open from `f`'s stack arguments down (on x86-64 exactly; elsewhere from
    /// the trampoline's frame address, the stack below zeroed), and the
    /// previous top comes back as `f` returns or jumps (`shim.c`). An export
    /// `f` calls closes the segment before it may collect
    /// ([`crate::Core::close_scan_segment`]), and reopens it before it
    /// returns or jumps. The frames above must keep the objects `f` needs
    /// (its arguments) through precise roots. `plain` (experiment A,
    /// [`crate::Core::call65_plain`]) calls `f` without the stub: the segment
    /// opens at the trampoline's frame address.
    pub fn robigo_heap_try_call65(
        jb: *mut JmpBuf,
        f: *const c_void,
        args: *mut *mut c_void,
        out: *mut *mut c_void,
        scan_top: *mut usize,
        plain: c_int,
        nargs: c_int,
    ) -> c_int;

    /// `*out = f(a[0], ..., a[5])` as a native entry with jump record `jb`;
    /// 1 if an exit jumped to `jb` (`*out` is then not written). The entry
    /// of package ALTREP methods, `R_ToplevelExec`'s and `R_UnwindProtect`'s
    /// `fun`, C finalizers and `cend` cleanups.
    ///
    /// # Safety
    /// `jb` as for [`robigo_heap_try_call65`]. `a` must point at 6
    /// readable words. `f` must take at most six integer or pointer
    /// arguments and return as `ret` says, on an ABI where a callee ignores
    /// arguments it does not declare. `out` must be writable for what `ret`
    /// names (it may be null for [`Ret6::Word`] or [`Ret6::Void`]). `scan_top` as for
    /// [`robigo_heap_try_call65`]: while `f` runs, a C segment is open from
    /// the call down (on x86-64 exactly: `f`'s return address and frames;
    /// elsewhere from the trampoline's frame address).
    pub fn robigo_heap_try_call6(
        jb: *mut JmpBuf,
        f: *const c_void,
        a: *const usize,
        ret: Ret6,
        out: *mut c_void,
        scan_top: *mut usize,
    ) -> c_int;

    fn robigo_heap_jump(jb: *mut JmpBuf) -> !;
    fn robigo_heap_jmpbuf_size() -> usize;
    fn robigo_heap_jmpbuf_align() -> usize;
    pub(crate) fn robigo_heap_spill(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void);
    /// `hit(ctx, at, v)` for each word `v` at a word-aligned address `at`
    /// from `from` (rounded up to the word size) up to `to`, with
    /// `min <= v <= max` (shim.c): the conservative scan's loads.
    ///
    /// # Safety
    /// `[from, to)` is readable memory of this thread for the whole call (a
    /// mapped stack segment or a live segment node): C loads every
    /// word-aligned address in it. `hit` must not unwind (the shim's frames
    /// have no unwind tables), and `ctx` must be valid for `hit` during the
    /// call; neither is used after it returns. `hit` sees only the loaded
    /// values, never the memory they came from: that memory can be
    /// uninitialized or exclusively borrowed by a suspended Rust frame,
    /// which is why the loads are C's (#745). Do not move them back into
    /// Rust.
    pub(crate) fn robigo_heap_scan_words(
        from: usize,
        to: usize,
        min: usize,
        max: usize,
        hit: unsafe extern "C" fn(*mut c_void, usize, usize),
        ctx: *mut c_void,
    );
}

/// Jump to the record `jb`: the trampoline that set it returns 1.
///
/// # Safety
/// A trampoline that set `jb` is still running on this thread. Every frame
/// between here and it must be a plain old frame: no destructor pending, no
/// guard or lock held across this call. `longjmp` over anything else is
/// undefined in Rust. Only an export wrapper's frame qualifies by
/// construction (see the module documentation).
pub unsafe fn jump(jb: *mut JmpBuf) -> ! {
    // SAFETY: the frames robigo_heap_jump skips are the ones this contract
    // covers, and `jb` was set by a running trampoline.
    unsafe { robigo_heap_jump(jb) }
}

/// `(sizeof, alignof)` of the C library's `sigjmp_buf`, for the layout
/// checks of the records that embed a [`JmpBuf`].
pub fn c_jmpbuf_layout() -> (usize, usize) {
    // SAFETY: both return a constant of the C library.
    unsafe { (robigo_heap_jmpbuf_size(), robigo_heap_jmpbuf_align()) }
}

/// `*out = f(args[0], ..., args[nargs - 1])` as a native entry: the
/// trampoline [`robigo_heap_try_call65`], which returns 1 if an exit jumped
/// to `jb`. `ret` is how `f` returns; on a target with C the trampoline
/// calls every routine through one pointer-returning type, so it is not
/// passed on (a `void` routine leaves a meaningless word in `*out`).
///
/// # Safety
/// As [`robigo_heap_try_call65`], with `f` returning as `ret` says.
#[inline(always)]
pub unsafe fn try_call65(
    jb: *mut JmpBuf,
    f: *const c_void,
    args: *mut *mut c_void,
    nargs: c_int,
    ret: Ret65,
    out: *mut *mut c_void,
    scan_top: *mut usize,
    plain: c_int,
) -> c_int {
    debug_assert!((0..=65).contains(&nargs), "nargs must be 0..=65");
    let _ = ret;
    // SAFETY: the caller's contract.
    unsafe { robigo_heap_try_call65(jb, f, args, out, scan_top, plain, nargs) }
}

/// `*out = f(a[0], ..., a[n - 1])` as a native entry: the trampoline
/// [`robigo_heap_try_call6`], which returns 1 if an exit jumped to `jb`.
/// `n` is `f`'s arity, at most 6; on a target with C the trampoline passes
/// all six words (`f` ignores those it does not declare), so it is not
/// passed on.
///
/// # Safety
/// As [`robigo_heap_try_call6`], with `f` taking exactly `n` integer or
/// pointer arguments and `a[n..]` zero.
#[inline(always)]
pub unsafe fn try_call6(
    jb: *mut JmpBuf,
    f: *const c_void,
    a: &[usize; 6],
    n: usize,
    ret: Ret6,
    out: *mut c_void,
    scan_top: *mut usize,
) -> c_int {
    debug_assert!(n <= 6);
    debug_assert!(a[n..].iter().all(|&w| w == 0), "a[n..] must be zero");
    // SAFETY: the caller's contract.
    unsafe { robigo_heap_try_call6(jb, f, a.as_ptr(), ret, out, scan_top) }
}
