use super::MAX_FRAMES;
use std::ffi::{c_int, c_void};

unsafe extern "C" {
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
    fn robigo_native_trace_thunk(block: *const Block, f: unsafe extern "C" fn(*mut c_void), arg: *mut c_void);
}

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

pub(crate) struct Frames {
    pcs: [usize; MAX_FRAMES + 1],
    n: usize,
}

pub(crate) const GAP: usize = usize::MAX;

pub(crate) const CUT: usize = usize::MAX - 1;

impl Frames {
    pub(crate) const fn new() -> Frames {
        Frames { pcs: [0; MAX_FRAMES + 1], n: 0 }
    }

    pub(crate) fn as_slice(&self) -> &[usize] {
        &self.pcs[..self.n]
    }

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

    fn gap(&mut self) {
        if self.n > 0 && self.pcs[self.n - 1] != GAP {
            self.push(GAP);
        }
    }
}

pub(crate) struct Grab {
    pcs: [usize; MAX_FRAMES + 16],
    n: usize,
}

impl Grab {
    pub(crate) const fn new() -> Grab {
        Grab { pcs: [0; MAX_FRAMES + 16], n: 0 }
    }

    #[inline(never)]
    pub(crate) fn fill(&mut self) {
        // SAFETY: a buffer of pcs.len() pointer-sized slots.
        let n = unsafe { backtrace(self.pcs.as_mut_ptr().cast(), self.pcs.len() as c_int) };
        self.n = n.max(0) as usize;
    }

    pub(crate) fn from(&self, pc: usize) -> Option<&[usize]> {
        let all = &self.pcs[..self.n];
        all.iter().position(|&p| p == pc).map(|i| &all[i..])
    }
}

pub(crate) fn preload() {
    Grab::new().fill();
}

unsafe extern "C" fn grab(arg: *mut c_void) {
    // SAFETY: walk passes its own Grab, alive for the call.
    unsafe { (*arg.cast::<Grab>()).fill() };
}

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

pub(crate) fn walk(b: &Block, f: &mut Frames) {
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

const STUB_EPILOGUE: [u8; 15] =
    [0x48, 0x83, 0xc4, 0x08, 0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, 0xc3];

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

pub(crate) fn segments(f: &mut Frames, sp: usize) {
    let mut segs = [(0usize, 0usize); 32];
    let c = robigo_rtcore::closed_scan_segments(sp, &mut segs);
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
