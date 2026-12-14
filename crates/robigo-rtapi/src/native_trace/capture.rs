//! The C frames on the stack, taken with libgcc's unwinder (glibc's
//! `backtrace`) while they are still there.
//!
//! The unwinder cannot walk out of robigo's runtime by itself: an export's
//! machine entry ([`crate::entry`]) is a naked stub without unwind tables,
//! and so is the heap's trampoline that calls C (on purpose: a C++
//! exception must stop there). So the C code of each native call on the
//! stack is walked on its own, from a [`Block`] of the registers at a call
//! into robigo: [`walk`] calls `grab` through `robigo_native_trace_thunk`,
//! whose unwind table says, in DWARF expressions over `rbx` (= the
//! block), that its caller is the block's (return address, `rsp`, the
//! callee-saved registers). libgcc then unwinds from `grab` into the thunk
//! and on into C, up to the trampoline. The C frames are only read.
//!
//! The isolate's chain of closed C segments
//! ([`robigo_rtcore::closed_scan_segments`]) has the `lo` of every export
//! running, where its stub pushed the registers of its C caller: a block
//! each ([`segments`]), innermost first. A record is those walks one after
//! another, with a [`GAP`] where robigo's own frames were.

use super::MAX_FRAMES;
use std::ffi::{c_int, c_void};

unsafe extern "C" {
    /// glibc's `backtrace` (execinfo.h).
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
    /// Call `f(arg)` with `rbx` = `block`, under the unwind table below.
    fn robigo_native_trace_thunk(block: *const Block, f: unsafe extern "C" fn(*mut c_void), arg: *mut c_void);
}

/// The registers of a call into robigo, as the unwinder needs them to go
/// on into the caller: the stub's six pushes in their order (r15 at the
/// lowest address), the return address, and the caller's `rsp` after the
/// return (the CFA).
#[repr(C)]
pub(crate) struct Block {
    pub(crate) r15: usize,
    pub(crate) r14: usize,
    pub(crate) r13: usize,
    pub(crate) r12: usize,
    pub(crate) rbx: usize,
    pub(crate) rbp: usize,
    pub(crate) ra: usize,
    pub(crate) cfa: usize,
}

// DWARF register numbers (x86-64 SysV psABI): rbx 3, rbp 6, r12-r15
// 12-15, the return address 16. `.cfi_escape 0x0f, 3, 0x73, 56, 0x06`:
// DW_CFA_def_cfa_expression, DW_OP_breg3 56, DW_OP_deref (CFA = the word at
// rbx + 56); `.cfi_escape 0x10, R, 2, 0x73, N`: DW_CFA_expression,
// register R saved at rbx + N. Every N < 64, a one-byte SLEB128.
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
    ".cfi_escape 0x0f, 0x03, 0x73, 0x38, 0x06",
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

/// A record's frames: return addresses (or a fault's pc first), with
/// [`GAP`] between the walks of two native calls, and [`CUT`] last if the
/// walk stopped early.
pub(crate) struct Frames {
    /// MAX_FRAMES frames and a slot for [`CUT`].
    pcs: [usize; MAX_FRAMES + 1],
    n: usize,
}

/// Where robigo's own frames were left out (between two native calls).
pub(crate) const GAP: usize = usize::MAX;

/// Where the record stops short: more frames than it holds, or a chain of
/// C segments not walked to its end.
pub(crate) const CUT: usize = usize::MAX - 1;

impl Frames {
    pub(crate) const fn new() -> Frames {
        Frames { pcs: [0; MAX_FRAMES + 1], n: 0 }
    }

    pub(crate) fn as_slice(&self) -> &[usize] {
        &self.pcs[..self.n]
    }

    /// Add a frame; one past [`MAX_FRAMES`] (or a [`CUT`] pushed) marks
    /// the record cut, in the slot kept for it, and nothing is added after.
    pub(crate) fn push(&mut self, pc: usize) {
        if self.n > 0 && self.pcs[self.n - 1] == CUT {
            return;
        }
        self.pcs[self.n] = if self.n < MAX_FRAMES { pc } else { CUT };
        self.n += 1;
    }

    pub(crate) fn extend(&mut self, pcs: &[usize]) {
        for &p in pcs {
            self.push(p);
        }
    }

    /// Start another native call's frames.
    fn gap(&mut self) {
        if self.n > 0 && self.pcs[self.n - 1] != GAP {
            self.push(GAP);
        }
    }
}

/// What `backtrace` fills: room for the frames below the ones kept (the
/// grabbing function, the thunk or a signal handler's frames).
pub(crate) struct Grab {
    pcs: [usize; MAX_FRAMES + 16],
    n: usize,
}

impl Grab {
    pub(crate) const fn new() -> Grab {
        Grab { pcs: [0; MAX_FRAMES + 16], n: 0 }
    }

    /// Fill from the calling frame up. After [`preload`] nothing allocates
    /// or loads lazily (libgcc_s is in, and its unwinder reads the unwind
    /// tables in place), but the unwinder and [`readable`] still take the
    /// dynamic loader's lock (`dl_iterate_phdr`): a signal inside the
    /// loader's own `dlopen` can hang, as crash.rs says of `dladdr1`.
    #[inline(never)]
    pub(crate) fn fill(&mut self) {
        // SAFETY: a buffer of pcs.len() pointer-sized slots.
        let n = unsafe { backtrace(self.pcs.as_mut_ptr().cast(), self.pcs.len() as c_int) };
        self.n = n.max(0) as usize;
    }

    /// The frames from the first that is `pc` on, if one is.
    pub(crate) fn from(&self, pc: usize) -> Option<&[usize]> {
        let all = &self.pcs[..self.n];
        all.iter().position(|&p| p == pc).map(|i| &all[i..])
    }
}

/// glibc loads libgcc_s on `backtrace`'s first call (`dlopen`, which a
/// signal handler must not do): done once at start.
pub(crate) fn preload() {
    Grab::new().fill();
}

unsafe extern "C" fn grab(arg: *mut c_void) {
    // SAFETY: walk passes its own Grab, alive for the call.
    unsafe { (*arg.cast::<Grab>()).fill() };
}

/// `[addr, addr + len)` lies inside one loaded `PT_LOAD` segment, so it is
/// mapped and readable: libgcc reads the code at a pc it finds no unwind
/// table for, and [`stub_block`] reads a stub's epilogue.
///
/// `dladdr` would not prove that. glibc (`_dl_find_dso_for_object`,
/// elf/dl-open.c) accepts any address in an object's
/// `[l_map_start, l_map_end)` when `l_contiguous` is set, and the loader
/// sets it for every shared object (elf/dl-map-segments.h). The holes
/// between that object's segments are mapped `PROT_NONE`, so a read there
/// faults. `dl_iterate_phdr` gives each object's program headers, and a
/// range inside one `PT_LOAD`'s `[p_vaddr, p_vaddr + p_memsz)` is mapped
/// (the file's bytes, then zero-filled pages) and readable if it has
/// `PF_R`, unless the object changed its own pages' protection, which
/// nothing robigo or R loads does. (`PF_X` alone is not enough: with
/// protection keys Linux maps an execute-only segment unreadable.) Like `dladdr`,
/// it takes the loader's lock: a crash inside the loader can hang here.
pub(crate) fn readable(addr: usize, len: usize) -> bool {
    struct Want {
        lo: usize,
        hi: usize,
        ok: bool,
    }
    unsafe extern "C" fn each(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut c_void) -> c_int {
        // SAFETY: dl_iterate_phdr hands each object's info, valid for the
        // call, and our own Want.
        unsafe {
            let w = &mut *data.cast::<Want>();
            let info = &*info;
            for i in 0..info.dlpi_phnum as usize {
                let ph = &*info.dlpi_phdr.add(i);
                let start = (info.dlpi_addr as usize).wrapping_add(ph.p_vaddr as usize);
                let end = start.wrapping_add(ph.p_memsz as usize);
                if ph.p_type == libc::PT_LOAD && ph.p_flags & libc::PF_R != 0 && start <= w.lo && w.hi <= end {
                    w.ok = true;
                    return 1;
                }
            }
            0
        }
    }
    let Some(hi) = addr.checked_add(len) else { return false };
    let mut w = Want { lo: addr, hi, ok: false };
    // SAFETY: the callback only reads what it is handed and writes w,
    // which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut w).cast()) };
    w.ok
}

/// The C frames from `b`'s caller up, into `f`: its return address first.
pub(crate) fn walk(b: &Block, f: &mut Frames) {
    // 9 bytes: with no unwind entry for the pc, libgcc's x86-64 fallback
    // reads the instruction there (a 0x48 byte and the 8 after it).
    if !readable(b.ra, 9) {
        f.push(b.ra);
        return;
    }
    let mut g = Grab::new();
    // SAFETY: the thunk calls grab(&mut g) with rbx = b; its unwind table
    // reads b's words, and the unwinder only reads the frames above.
    unsafe { robigo_native_trace_thunk(b, grab, (&raw mut g).cast()) };
    match g.from(b.ra) {
        Some(pcs) => f.extend(pcs),
        None => f.push(b.ra),
    }
}

/// What every `entry!` stub's `call` returns to (entry.rs, `__entry_one!`):
/// `add rsp, 8`, the six pops, `ret`.
const STUB_EPILOGUE: [u8; 15] =
    [0x48, 0x83, 0xc4, 0x08, 0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, 0xc3];

/// The registers an `entry!` stub pushed at `lo`, if a running export's
/// stub did: its `call` of the body pushed its return address at `lo - 16`,
/// which returns into [`STUB_EPILOGUE`]. (Other callers of `entry::run`,
/// robigo's own stats and grDevices natives, close segments at other
/// places.) `stack` is the range the chain was read from
/// ([`robigo_rtcore::ClosedSegments`]); nothing outside it is read.
fn stub_block(lo: usize, stack: (usize, usize)) -> Option<Block> {
    // (lo is 8-aligned and in the range: closed_scan_segments checked)
    if lo < stack.0 + 16 || lo + 56 > stack.1 {
        return None;
    }
    // SAFETY: lo - 16 is in the live stack range, checked above.
    let ret = unsafe { *((lo - 16) as *const usize) };
    if !readable(ret, STUB_EPILOGUE.len()) {
        return None;
    }
    // SAFETY: the 15 bytes are inside one loaded segment ([`readable`]): a
    // fault here would be inside the report, losing the record and the
    // signal's identity. A stub's return address has its epilogue after it.
    let code = unsafe { std::slice::from_raw_parts(ret as *const u8, STUB_EPILOGUE.len()) };
    if code != STUB_EPILOGUE {
        return None;
    }
    let w = |i: usize| -> usize {
        // SAFETY: the stub's seven slots from lo up, in the range (above).
        unsafe { *((lo + 8 * i) as *const usize) }
    };
    Some(Block { r15: w(0), r14: w(1), r13: w(2), r12: w(3), rbx: w(4), rbp: w(5), ra: w(6), cfa: lo + 56 })
}

/// The C frames of every export running, innermost first, each after a
/// [`GAP`]; [`CUT`] last if the chain was not walked to its end. `sp` is
/// the stack pointer the live frames are above: the caller's, or in a
/// signal handler the interrupted one.
pub(crate) fn segments(f: &mut Frames, sp: usize) {
    let mut segs = [(0usize, 0usize); 32];
    let c = robigo_rtcore::closed_scan_segments(sp, &mut segs);
    // (grDevices' run_native closes its segment at the node itself: a
    // stale word below it could look like a stub's return address)
    for &(lo, node) in &segs[..c.n] {
        // (the record is full: push discards anything more)
        if f.as_slice().last() == Some(&CUT) {
            break;
        }
        if lo == node {
            continue;
        }
        if let Some(b) = stub_block(lo, c.stack) {
            f.gap();
            walk(&b, f);
        }
    }
    if c.cut {
        f.push(CUT);
    }
}
