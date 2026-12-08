//! The C frames above an export, taken with libgcc's unwinder (glibc's
//! `backtrace`) while they are still on the stack.
//!
//! The unwinder cannot walk out of an export by itself: the machine entry
//! ([`crate::entry`]) is a naked stub without unwind tables, on purpose (a
//! C++ exception must stop there). So the walk starts from the registers
//! the stub saved instead. [`from_export`] calls `grab` through
//! `robigo_native_trace_thunk`, whose unwind table says, in DWARF
//! expressions over `rbx` (= `lo`), that its caller is the C code that
//! called the export: return address at `lo + 48`, `rsp` = `lo + 56`, and
//! the callee-saved registers where the stub pushed them. libgcc then
//! unwinds from `grab` into the thunk and on into C, as if the export's
//! Rust frames and stub were not there. Nothing is written above the
//! thunk's frame: the C frames are only read.

use super::MAX_FRAMES;
use std::ffi::{c_int, c_void};

unsafe extern "C" {
    /// glibc's `backtrace` (execinfo.h).
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
    /// Call `f(arg)` with `rbx` = `lo`, under the unwind table above.
    fn robigo_native_trace_thunk(lo: usize, f: unsafe extern "C" fn(*mut c_void), arg: *mut c_void);
}

// The stub's pushes, from `lo` up: r15, r14, r13, r12, rbx, rbp, then the
// return address into C (entry.rs, `__entry_one!`). DWARF register numbers
// (x86-64 SysV psABI): rbx 3, rbp 6, r12-r15 12-15, the return address 16.
// `.cfi_escape 0x0f, 2, 0x73, N`: DW_CFA_def_cfa_expression, DW_OP_breg3 N
// (CFA = rbx + N); `.cfi_escape 0x10, R, 2, 0x73, N`: DW_CFA_expression,
// register R saved at rbx + N. N < 64, so each SLEB128 offset is one byte.
core::arch::global_asm!(
    ".pushsection .text.robigo_native_trace_thunk,\"ax\",@progbits",
    ".p2align 4",
    ".type robigo_native_trace_thunk,@function",
    ".hidden robigo_native_trace_thunk",
    ".globl robigo_native_trace_thunk",
    "robigo_native_trace_thunk:",
    ".cfi_startproc",
    "push rbx",
    ".cfi_adjust_cfa_offset 8",
    ".cfi_offset rbx, -16",
    "mov rbx, rdi",
    ".cfi_remember_state",
    ".cfi_escape 0x0f, 0x02, 0x73, 0x38",
    ".cfi_escape 0x10, 0x10, 0x02, 0x73, 0x30",
    ".cfi_escape 0x10, 0x06, 0x02, 0x73, 0x28",
    ".cfi_escape 0x10, 0x03, 0x02, 0x73, 0x20",
    ".cfi_escape 0x10, 0x0c, 0x02, 0x73, 0x18",
    ".cfi_escape 0x10, 0x0d, 0x02, 0x73, 0x10",
    ".cfi_escape 0x10, 0x0e, 0x02, 0x73, 0x08",
    ".cfi_escape 0x10, 0x0f, 0x02, 0x73, 0x00",
    "mov rdi, rdx",
    "call rsi",
    ".cfi_restore_state",
    "pop rbx",
    ".cfi_adjust_cfa_offset -8",
    ".cfi_restore rbx",
    "ret",
    ".cfi_endproc",
    ".size robigo_native_trace_thunk, . - robigo_native_trace_thunk",
    ".popsection",
);

/// The frames of one record: return addresses (or a fault's pc first).
pub(crate) struct Frames {
    pcs: [usize; MAX_FRAMES],
    n: usize,
}

impl Frames {
    pub(crate) fn as_slice(&self) -> &[usize] {
        &self.pcs[..self.n]
    }
}

/// What `backtrace` fills: room for the frames below the ones kept (the
/// grabbing function, the thunk or a signal handler's frames).
pub(crate) struct Grab {
    pub(crate) pcs: [usize; MAX_FRAMES + 16],
    pub(crate) n: usize,
}

impl Grab {
    pub(crate) const fn new() -> Grab {
        Grab { pcs: [0; MAX_FRAMES + 16], n: 0 }
    }

    /// Fill from the calling frame up (async-signal-safe once [`preload`]
    /// has run: libgcc's unwinder reads the unwind tables in place).
    #[inline(never)]
    pub(crate) fn fill(&mut self) {
        // SAFETY: a buffer of pcs.len() pointer-sized slots.
        let n = unsafe { backtrace(self.pcs.as_mut_ptr().cast(), self.pcs.len() as c_int) };
        self.n = n.max(0) as usize;
    }

    /// The frames from the first that is `pc` on (all of them if none is),
    /// at most [`MAX_FRAMES`].
    pub(crate) fn from(&self, pc: usize) -> Frames {
        let all = &self.pcs[..self.n];
        let start = all.iter().position(|&p| p == pc).unwrap_or(0);
        let kept = &all[start..];
        let n = kept.len().min(MAX_FRAMES);
        let mut f = Frames { pcs: [0; MAX_FRAMES], n };
        f.pcs[..n].copy_from_slice(&kept[..n]);
        f
    }
}

/// glibc loads libgcc_s on `backtrace`'s first call (`dlopen`, which a
/// signal handler must not do): done once at start.
pub(crate) fn preload() {
    Grab::new().fill();
}

unsafe extern "C" fn grab(arg: *mut c_void) {
    // SAFETY: from_export passes its own Grab, alive for the call.
    unsafe { (*arg.cast::<Grab>()).fill() };
}

/// The C frames above the export whose stub pushed its registers at `lo`,
/// the first being the export's caller (frames below it are the thunk's
/// and `grab`'s, dropped). If libgcc cannot get past the thunk, the record
/// has the caller's return address alone.
pub(crate) fn from_export(lo: usize) -> Frames {
    // SAFETY: lo + 48 is the stub's return address slot (entry.rs), in the
    // C frame above the export, live while the export runs.
    let ra = unsafe { *((lo + 48) as *const usize) };
    let mut g = Grab::new();
    // SAFETY: the thunk calls grab(&mut g) with rbx = lo; its unwind table
    // only reads the stub's slots above lo.
    unsafe { robigo_native_trace_thunk(lo, grab, (&raw mut g).cast()) };
    if !g.pcs[..g.n].contains(&ra) {
        g.pcs[0] = ra;
        g.n = 1;
    }
    g.from(ra)
}
