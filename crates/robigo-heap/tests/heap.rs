//! robigo-heap's heap, strings, symbols, collection protocol and unwinding,
//! tested directly.

// Tests poke objects directly: a safety comment on each block would say "this
// test built that object" a hundred times.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![allow(clippy::undocumented_unsafe_blocks)]
// WebAssembly runs no C, has no fork and loads no library: the tests that
// need them are `cfg(not(robigo_no_c))`, which leaves their
// helpers unused there.
#![cfg_attr(robigo_no_c, allow(dead_code, unused_imports))]

use robigo_heap::layout::{self, header, node, vector};
use robigo_heap::types::*;
use robigo_heap::{
    AllocError, Core, GC_DUE, HeapReport, LARGE, NeedGc, POISON_TYPE, Peaks, PinReportTo, Safepoint, ScanSegment, Sexp,
    StatsMode, Trace, Visitor, flags, gp,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

thread_local! {
    /// Non-zero: what heap chunks allocated on this thread have at +8.
    static CHUNK_WORD: Cell<u64> = const { Cell::new(0) };
    /// Non-zero: the address the next heap chunk allocated on this thread
    /// is mapped at (Linux), whatever the allocator's history.
    static PLACE_CHUNK_AT: Cell<usize> = const { Cell::new(0) };
    /// The chunk mapped that way, (address, size), unmapped when freed.
    #[cfg(target_os = "linux")]
    static PLACED_CHUNK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// The chunk requested by [`PLACE_CHUNK_AT`], mapped exactly there, or
/// null (the address is taken, or the system cannot place it).
#[cfg(target_os = "linux")]
fn map_placed_chunk(at: usize, size: usize) -> *mut u8 {
    // SAFETY: a new anonymous private mapping; MAP_FIXED_NOREPLACE fails
    // rather than replace anything mapped there.
    let p = unsafe {
        libc::mmap(
            at as *mut libc::c_void,
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return std::ptr::null_mut();
    }
    if p as usize != at {
        // (a kernel before 4.17 takes the flag as a hint)
        // SAFETY: the mapping just made, unused.
        unsafe { libc::munmap(p, size) };
        return std::ptr::null_mut();
    }
    PLACED_CHUNK.set((at, size));
    p as *mut u8
}

#[cfg(not(target_os = "linux"))]
fn map_placed_chunk(_at: usize, _size: usize) -> *mut u8 {
    std::ptr::null_mut()
}

/// The system allocator, except that a heap chunk (the only 64 KiB-aligned
/// request) can be made to arrive with chosen contents, as recycled memory
/// does: `malloc` gives no guarantee, so a test cannot wait for a chunk to
/// come back dirty.
struct DirtyChunks;

// SAFETY: every request is forwarded to `System`, except a heap chunk that
// a test asked to place (`PLACE_CHUNK_AT`): a fresh mapping of the size
// asked, at a 64 KiB-aligned address, unmapped by `dealloc`. The other
// addition writes one word inside a block that `System` just returned for
// a layout of at least 64 KiB.
unsafe impl GlobalAlloc for DirtyChunks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // only a heap chunk takes the placement; other allocations pass by
        let at = if layout.align() == 1 << 16 { PLACE_CHUNK_AT.replace(0) } else { 0 };
        if at != 0 && at.is_multiple_of(layout.align()) {
            let p = map_placed_chunk(at, layout.size());
            if !p.is_null() {
                return p;
            }
        }
        // SAFETY: the caller's contract, forwarded.
        let p = unsafe { System.alloc(layout) };
        if layout.align() == 1 << 16 && !p.is_null() {
            let word = CHUNK_WORD.with(Cell::get);
            if word != 0 {
                // SAFETY: a heap chunk is at least 64 KiB, and aligned for u64.
                unsafe { *(p as *mut u64).add(1) = word };
            }
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        #[cfg(target_os = "linux")]
        if PLACED_CHUNK.get() == (p as usize, layout.size()) {
            PLACED_CHUNK.set((0, 0));
            // SAFETY: the mapping `map_placed_chunk` made for this chunk.
            unsafe { libc::munmap(p as *mut libc::c_void, layout.size()) };
            return;
        }
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.dealloc(p, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.realloc(p, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: DirtyChunks = DirtyChunks;

// ---- helpers ---------------------------------------------------------------

/// A collection with `roots` (a `Vec<Sexp>`, `()`, ...): every object a
/// test still needs is in them, or immortal, precious, or held by a C
/// segment.
/// A heap for these tests, which read objects through addresses kept in
/// Rust locals across collections: a non-moving one, whatever
/// `ROBIGO_GC_MOVE` says (the moving collector's tests turn it on), without
/// the environment's pin diagnostics (the report's tests set their own).
fn core() -> Box<Core> {
    let mut c = Core::new();
    // SAFETY: stopping has no condition.
    unsafe { c.set_gc_move(false) };
    // (and whose pin diagnostics are the test's own, not the environment's)
    c.set_pin_report(None);
    c.set_strong_dll(None);
    c
}

fn gc<R: Trace + ?Sized>(c: &mut Core, roots: &mut R) -> u64 {
    unsafe { c.collect(roots) }
}

/// A safepoint after an allocation, as a builtin's return makes one.
fn safepoint<R: Trace + ?Sized>(c: &mut Core, roots: &mut R) -> bool {
    unsafe { c.safepoint(Safepoint::Return, roots) }
}

fn int_vec(c: &mut Core, vals: &[i32]) -> Sexp {
    let x = c.alloc_vector(INTSXP, vals.len()).unwrap();
    unsafe {
        std::ptr::copy_nonoverlapping(vals.as_ptr(), x.std_data() as *mut i32, vals.len());
    }
    x
}

fn node(c: &mut Core, car: Sexp, cdr: Sexp) -> Sexp {
    let nil = c.nil();
    unsafe { c.alloc_node(LISTSXP, car, cdr, nil) }.unwrap()
}

/// # Safety
/// `x` must be a live INTSXP whose elements are initialized, and the
/// returned slice must not outlive `x` (collections free unreachable
/// objects) nor alias mutation of its payload.
unsafe fn ints<'a>(x: Sexp) -> &'a [i32] {
    unsafe { std::slice::from_raw_parts(x.std_data() as *const i32, x.std_len() as usize) }
}

/// Live objects of a fresh heap after a collection: R's constants.
fn baseline_live() -> u64 {
    let mut c = core();
    gc(&mut c, &mut ());
    c.stats.live_objects
}

// ---- native calls: C segments ----------------------------------------------

thread_local! {
    /// The core the test routines' hooks allocate in and collect.
    static ROUTINE_CORE: Cell<*mut Core> = const { Cell::new(std::ptr::null_mut()) };
    static ROUTINE_SP: Cell<usize> = const { Cell::new(0) };
}

#[cfg(not(robigo_no_c))]
unsafe extern "C" {
    fn robigo_heap_test_hooks(alloc: extern "C" fn() -> *mut c_void, collect: extern "C" fn());
    static robigo_heap_test_hidden: [usize; 2];
    // Address only: the C definitions take 65 arguments and return SX and
    // are invoked through `robigo_heap_try_call65`; never call these directly.
    fn robigo_heap_test_stack_params();
    fn robigo_heap_test_stack_params7();
    fn robigo_heap_test_stack_params8();
    fn robigo_heap_test_collect65();
    // (one argument, returns SX; called through `robigo_heap_try_call6`)
    fn robigo_heap_test_local6();
}

extern "C" fn routine_alloc() -> *mut c_void {
    unsafe { (*ROUTINE_CORE.get()).alloc_vector(INTSXP, 1).unwrap().as_ptr() as *mut c_void }
}

/// The stand-in for an export that collects (`R_gc`, an allocating one),
/// with the machine entry an export needs for an exact segment (x86-64):
/// push the callee-saved registers C left in place just below the return
/// address, and run the export's Rust body below them with the lowest
/// one's address, where the body closes its caller's C segment. No word of
/// the body's frame is in the segment.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn routine_collect() {
    std::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        // the lowest pushed register: the segment's low end
        "mov rdi, rsp",
        // (16-byte alignment at the call)
        "sub rsp, 8",
        "call {body}",
        "add rsp, 8",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
        body = sym collect_body,
    )
}

#[cfg(target_arch = "x86_64")]
extern "C" fn collect_body(lo: usize) {
    collect_closing(|seg| (seg, lo));
}

/// Elsewhere: the registers are spilled into the node, whose address is the
/// segment's low end (the body's frame above it is scanned too).
#[cfg(not(target_arch = "x86_64"))]
extern "C" fn routine_collect() {
    collect_closing(|seg| {
        seg.spill_registers();
        let lo = seg as *const ScanSegment as usize;
        (seg, lo)
    });
}

thread_local! {
    /// Non-zero: a word the export's body writes all over its own frame
    /// before it collects (a dead object's address, in
    /// `export_frames_keep_nothing`).
    static PLANT: Cell<usize> = const { Cell::new(0) };
    /// Not null: the export's argument, which it roots precisely for its
    /// duration (docs/g3.md §3 item 6) in `pin_premature`'s cases.
    static ROOTED_ARG: Cell<Sexp> = const { Cell::new(Sexp::NULL) };
}

/// The export's body: words of a Rust frame (`PLANT` everywhere in it),
/// then the segment closed at the low end `close` gives, a collection with
/// no Rust roots but the rooted argument, and the segment reopened.
#[inline(always)]
fn collect_closing(close: impl FnOnce(&mut ScanSegment) -> (&mut ScanSegment, usize)) {
    let words = [PLANT.get(); 512];
    std::hint::black_box(&words);
    let mut node = ScanSegment::new();
    let (seg, lo) = close(&mut node);
    let mut roots: Vec<Sexp> = Some(ROOTED_ARG.get()).filter(|x| !x.is_null()).into_iter().collect();
    unsafe {
        let c = ROUTINE_CORE.get();
        (*c).close_scan_segment(seg, lo);
        (*c).collect(&mut roots);
        (*c).reopen_scan_segment(seg);
    }
    // (a moving collection forwarded the root: the caller reads it back)
    if let Some(&x) = roots.first() {
        ROOTED_ARG.set(x);
    }
    std::hint::black_box(&words);
}

#[cfg(not(robigo_no_c))]
/// `f`, a routine of up to 65 arguments, called as a native entry: through
/// the trampoline with the core's segment slot, so the C segment opens at
/// its stack arguments. `args` fills the last slots (stack-passed on
/// x86-64 and AArch64). Returns where the caller's frame is.
unsafe fn native_call(core: *mut Core, f: *const c_void, args: &[usize]) -> usize {
    unsafe { native_call_n(core, f, args, 65) }
}

#[cfg(not(robigo_no_c))]
/// [`native_call`] passing `nargs` of the 65 slots, as `.Call` passes its
/// arguments.
#[inline(never)]
unsafe fn native_call_n(core: *mut Core, f: *const c_void, args: &[usize], nargs: std::ffi::c_int) -> usize {
    unsafe {
        ROUTINE_CORE.set(core);
        robigo_heap_test_hooks(routine_alloc, routine_collect);
        let m = 0usize;
        let here = std::hint::black_box(&m) as *const usize as usize;
        let mut a = [std::ptr::null_mut::<c_void>(); 65];
        for (i, &w) in args.iter().enumerate() {
            a[65 - args.len() + i] = w as *mut c_void;
        }
        let mut out = std::ptr::null_mut();
        let mut jb = robigo_heap::unwind::JmpBuf::UNSET;
        let plain = (*core).call65_plain() as std::ffi::c_int;
        let t = robigo_heap::unwind::robigo_heap_try_call65(
            &mut jb,
            f,
            a.as_mut_ptr(),
            &mut out,
            (*core).scan_top_slot(),
            plain,
            nargs,
        );
        assert_eq!(t, 0);
        assert_eq!((*core).scan_top(), 0, "the native entry closed its segment as it returned");
        here
    }
}

#[cfg(not(robigo_no_c))]
/// `f`, a callback of up to six word arguments (an ALTREP method, a cend),
/// called as a native entry through the six-argument trampoline with the
/// core's segment slot. Returns where the caller's frame is.
#[inline(never)]
unsafe fn native_call6(core: *mut Core, f: *const c_void, a: [usize; 6]) -> usize {
    use robigo_heap::unwind::{JmpBuf, Ret6, robigo_heap_try_call6};
    unsafe {
        ROUTINE_CORE.set(core);
        robigo_heap_test_hooks(routine_alloc, routine_collect);
        let m = 0usize;
        let here = std::hint::black_box(&m) as *const usize as usize;
        let mut jb = JmpBuf::UNSET;
        let mut out = 0usize;
        let t =
            robigo_heap_try_call6(&mut jb, f, a.as_ptr(), Ret6::Word, (&raw mut out).cast(), (*core).scan_top_slot());
        assert_eq!(t, 0);
        assert_eq!((*core).scan_top(), 0, "the native entry closed its segment as it returned");
        here
    }
}

#[cfg(not(robigo_no_c))]
/// Collect inside a native routine whose stack arguments are `words`: the
/// only place the conservative scan sees them.
fn collect_holding(c: &mut Core, words: &[usize]) {
    let core: *mut Core = c;
    unsafe { native_call(core, robigo_heap_test_collect65 as *const c_void, words) };
}

// ---- objects ----------------------------------------------------------------

#[test]
fn constants() {
    let c = core();
    unsafe {
        assert_eq!(c.nil().typ(), NILSXP);
        assert_eq!(c.nil().car(), c.nil());
        assert_eq!(c.nil().attrib_raw(), c.nil());
        assert!(c.nil().has_flag(flags::IMMORTAL));
        assert_eq!(c.na_string().char_bytes(), b"NA");
        assert_eq!(c.blank_string().char_bytes(), b"");
        assert_eq!(c.unbound().typ(), SYMSXP);
        assert_ne!(c.unbound(), c.missing_arg());
    }
}

#[test]
fn vectors_are_initialized_like_gnu_r() {
    let mut c = core();
    let s = c.alloc_vector(STRSXP, 3).unwrap();
    let l = c.alloc_vector(VECSXP, 2).unwrap();
    let r = c.alloc_vector(REALSXP, 1000).unwrap();
    unsafe {
        let sd = s.std_data() as *const Sexp;
        assert!((0..3).all(|i| *sd.add(i) == c.blank_string()));
        let ld = l.std_data() as *const Sexp;
        assert!((0..2).all(|i| *ld.add(i) == c.nil()));
        assert_eq!(r.std_len(), 1000);
        assert_eq!(r.std_data() as usize % 16, 0);
    }
}

#[test]
fn chars_are_interned_by_bytes_and_encoding() {
    let mut c = core();
    let a = c.mk_char(b"hello", 0).unwrap();
    let b = c.mk_char(b"hello", gp::charsxp::UTF8).unwrap();
    assert_eq!(a, b, "ASCII drops the encoding bits");
    unsafe {
        assert!(a.gp() & gp::charsxp::ASCII != 0);
        assert_eq!(*a.std_data().add(5), 0, "NUL-terminated");
    }
    let u = c.mk_char("café".as_bytes(), gp::charsxp::UTF8).unwrap();
    let l = c.mk_char("café".as_bytes(), gp::charsxp::LATIN1).unwrap();
    assert_ne!(u, l);
    assert_eq!(u, c.mk_char("café".as_bytes(), gp::charsxp::UTF8).unwrap());
    assert_ne!(c.mk_char(b"NA", 0).unwrap(), c.na_string());
}

#[test]
fn symbols_are_unique_and_immortal() {
    let mut c = core();
    let x = c.install(b"x").unwrap();
    assert_eq!(x, c.install(b"x").unwrap());
    assert_ne!(x, c.install(b"y").unwrap());
    unsafe {
        assert_eq!(x.typ(), SYMSXP);
        assert_eq!(x.sym_name_bytes(), b"x");
        assert_eq!(c.printname(x).char_bytes(), b"x");
        assert!(x.has_flag(flags::IMMORTAL));
    }
    for _ in 0..3 {
        gc(&mut c, &mut ());
    }
    let x = c.install(b"x").unwrap();
    unsafe { assert_eq!(c.printname(x).char_bytes(), b"x") };
}

/// The process's objects (the shared constants, the symbols and their
/// names) hold the maximum count from their creation, so the counts never
/// write them; a heap's immortal object is counted
/// (docs/ledger/g3/2026-12-03-h-frozen-counts.md).
#[test]
fn the_process_objects_are_never_counted() {
    let mut c = core();
    let x = c.install(b"never_counted").unwrap();
    unsafe {
        // the arena's copy of its name (no R value holds it)
        let name = x.sexp_at(node::OFF_CAR);
        let shared = [c.nil(), c.na_string(), c.blank_string(), c.unbound(), c.missing_arg(), x, name];
        for o in shared {
            assert_eq!(o.refcnt(), u16::MAX, "made at the maximum");
            o.incref();
            o.decref();
            o.mark_not_mutable();
            assert_eq!(o.refcnt(), u16::MAX, "and never written");
        }
        let v = c.alloc_vector(INTSXP, 1).unwrap();
        c.make_immortal(v);
        assert_eq!(v.refcnt(), 0);
        v.incref();
        assert_eq!(v.refcnt(), 1, "a heap's immortal object is counted");
        v.decref();
        v.mark_not_mutable();
        assert_eq!(v.refcnt(), u16::MAX);
    }
}

/// A symbol is the process's (H5): every heap installs the same one, with
/// one id, and each has its own PRINTNAME, the CHARSXP its own cache gives
/// for the name, so GNU R's one CHARSXP per string holds in each.
#[test]
#[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
fn heaps_share_symbols_and_keep_their_own_printnames() {
    let mut a = core();
    let mut b = core();
    let in_b_first = b.mk_char(b"shared_symbol_h5", 0).unwrap();
    let s = a.install(b"shared_symbol_h5").unwrap();
    assert_eq!(b.install(b"shared_symbol_h5").unwrap(), s, "one symbol");
    let other = std::thread::spawn(|| {
        let mut c = Core::new();
        let s = c.install(b"shared_symbol_h5").unwrap();
        (s.addr(), unsafe { s.sym_id() })
    })
    .join()
    .unwrap();
    assert_eq!(other, (s.addr(), unsafe { s.sym_id() }), "on another thread too");
    unsafe {
        assert!(s.heap_id().is_shared());
        let (pa, pb) = (a.printname(s), b.printname(s));
        assert_ne!(pa, pb, "a PRINTNAME per heap");
        assert_eq!(pa.heap_id(), a.id());
        assert_eq!(pb, in_b_first, "b's own CHARSXP of the name, made before the symbol");
        assert_eq!(a.mk_char(b"shared_symbol_h5", 0).unwrap(), pa, "a's cache gives a's");
    }
}

/// Only the roots keep objects: no Rust frame is scanned, so what a
/// collection keeps is exact.
#[test]
fn rooted_objects_survive_and_garbage_is_freed() {
    let base = baseline_live();
    let mut c = core();
    let keep = int_vec(&mut c, &[1, 2, 3]);
    let mut list = c.nil();
    for i in 0..1000 {
        let v = int_vec(&mut c, &[i]);
        list = node(&mut c, v, list);
    }
    // garbage
    for i in 0..100_000 {
        int_vec(&mut c, &[i, i]);
    }
    let mut roots = vec![keep, list];
    gc(&mut c, &mut roots);
    unsafe {
        assert_eq!(ints(keep), &[1, 2, 3]);
        let mut n = 0;
        let mut p = list;
        while p != c.nil() {
            assert_eq!(ints(p.car()), &[999 - n]);
            n += 1;
            p = p.cdr();
        }
        assert_eq!(n, 1000);
    }
    assert_eq!(c.stats.live_objects - base, 2001, "exactly the rooted objects are live");
}

/// A promise with an unboxed value (GNU R's PROMISE_TAG) survives
/// collections with its raw bits untouched (they are no pointer: tracing
/// them would crash or keep garbage), while its code and environment stay
/// alive; once the tag is cleared, PRVALUE is an edge again.
#[test]
fn tagged_promises_keep_their_bits_and_their_edges() {
    let mut c = Core::new();
    let nil = c.nil();
    let code = int_vec(&mut c, &[7]);
    let env = int_vec(&mut c, &[8]);
    let p = unsafe { c.alloc_node(PROMSXP, nil, code, env) }.unwrap();
    // an address-like bit pattern into the heap's range: a marker that
    // traced it would read a stale object
    let bits = (code.addr() as u64) ^ 0x10;
    unsafe {
        p.set_promise_unboxed(REALSXP, bits);
    }
    for i in 0..10_000 {
        int_vec(&mut c, &[i]);
    }
    let mut roots = vec![p];
    gc(&mut c, &mut roots);
    gc(&mut c, &mut roots);
    // under ROBIGO_GC_MOVE=1 the promise moves: read it back from its root
    let p = roots[0];
    unsafe {
        assert_eq!(p.promise_tag(), REALSXP);
        assert_eq!(p.promise_bits(), bits);
        assert_eq!(ints(p.cdr()), &[7]);
        assert_eq!(ints(p.tag()), &[8]);
        // an object value again: traced
        let v = int_vec(&mut c, &[9]);
        p.set_promise_value(v);
    }
    for i in 0..10_000 {
        int_vec(&mut c, &[i]);
    }
    gc(&mut c, &mut roots);
    let p = roots[0];
    unsafe { assert_eq!(ints(p.car()), &[9]) };
}

/// Replacing a tagged (unboxed) PRVALUE with an object never reads the raw
/// bits as an object: with bits equal to a live object's address, that
/// object's count is not dropped; the new value is counted.
#[test]
fn a_tagged_promise_value_is_replaced_without_reading_its_bits() {
    let mut c = Core::new();
    let nil = c.nil();
    let code = int_vec(&mut c, &[7]);
    let p = unsafe { c.alloc_node(PROMSXP, nil, code, nil) }.unwrap();
    let v = int_vec(&mut c, &[9]);
    unsafe {
        assert_eq!(code.refcnt(), 1, "PRCODE's count");
        // the bits of an unboxed value that happen to be an address
        p.set_promise_unboxed(REALSXP, code.addr() as u64);
        p.set_promise_value(v);
        assert_eq!(p.promise_tag(), 0);
        assert_eq!(p.car(), v);
        assert_eq!(code.refcnt(), 1, "no count dropped for the raw bits");
        assert_eq!(v.refcnt(), 1, "the new value is counted");
        // an object replaced by another: the old one's count drops
        let w = int_vec(&mut c, &[10]);
        p.set_promise_value(w);
        assert_eq!(v.refcnt(), 0);
        assert_eq!(w.refcnt(), 1);
    }
}

/// The roots are any `Trace` value: a derived struct, an enum, a tuple of
/// them.
#[test]
fn derived_roots_keep_their_fields() {
    #[derive(Trace)]
    struct Frame {
        values: Vec<Sexp>,
        current: Option<Sexp>,
        depth: u32,
        #[trace(skip = "an address into `values`, which is traced")]
        _top: *const Sexp,
    }
    #[derive(Trace)]
    enum Pending {
        None,
        Value(Sexp),
        Pair { a: Sexp, b: Sexp },
    }
    #[derive(Trace)]
    struct Pair<T>(T, #[trace(skip = "a count, not an object")] usize);

    let base = baseline_live();
    let mut c = core();
    let v = [int_vec(&mut c, &[1]), int_vec(&mut c, &[2]), int_vec(&mut c, &[3]), int_vec(&mut c, &[4])];
    let garbage = int_vec(&mut c, &[5]).addr();
    let mut frame = Frame { values: vec![v[0]], current: Some(v[1]), depth: 1, _top: std::ptr::null() };
    let mut pending = [Pending::Value(v[2]), Pending::Pair { a: v[3], b: c.nil() }, Pending::None];
    let mut pair = Pair(std::cell::Cell::new(c.nil()), 7);
    gc(&mut c, &mut (&mut frame, &mut pending, &mut pair));
    assert_eq!(c.stats.live_objects - base, 4);
    for x in v {
        assert!(c.resolve(x.addr()).is_some());
    }
    assert!(c.resolve(garbage).is_none(), "the unrooted vector was freed");
    assert_eq!((frame.depth, pair.1), (1, 7));
}

// ---- the collection protocol: allocation never collects ---------------------

/// Crossing R_NSize makes a collection due; the next safepoint serves it
/// (memory.c NO_FREE_NODES, at a safepoint instead of in the allocation).
#[test]
fn the_node_count_reaching_r_nsize_makes_a_collection_due() {
    let mut c = core();
    c.set_torture(false);
    let HeapReport { n_size, nodes_in_use: in_use, .. } = c.heap_sizes();
    assert_eq!(n_size, 350_000);
    let n0 = c.stats.collections;
    let nil = c.nil();
    for _ in in_use..n_size {
        node(&mut c, nil, nil);
    }
    assert!(!c.gc_due(), "not due before R_NSize nodes");
    node(&mut c, nil, nil);
    assert!(c.gc_due(), "due at R_NSize nodes");
    assert_eq!(c.poll_word().load(Ordering::Relaxed) & GC_DUE, GC_DUE);
    // more allocations: still no collection
    for _ in 0..1000 {
        node(&mut c, nil, nil);
    }
    assert_eq!(c.stats.collections, n0, "allocation never collects");
    assert!(safepoint(&mut c, &mut ()));
    assert_eq!(c.stats.collections, n0 + 1);
    assert!(!c.gc_due());
    assert_eq!(c.poll_word().load(Ordering::Relaxed), 0);
    assert!(!safepoint(&mut c, &mut ()), "nothing due: a safepoint is a test");
    // the garbage is gone from the count, and the heap kept its size
    let HeapReport { n_size, nodes_in_use: in_use, .. } = c.heap_sizes();
    assert_eq!(n_size, 350_000);
    assert!(in_use < 1_000, "{in_use} nodes in use after the collection");
    assert_eq!(c.stats.collections_by_kind[Safepoint::Return as usize], 1);
}

/// The vector heap triggers on its own: R_VSize is 64 MB of 8-byte VECRECs,
/// and a vector that does not fit in what is free makes a collection due
/// (allocVector3's `VHEAP_FREE() < alloc_size`).
#[test]
fn a_full_vector_heap_makes_a_collection_due() {
    let mut c = core();
    c.set_torture(false);
    let v_size = c.heap_sizes().v_size;
    assert_eq!(v_size, (67_108_864 + 1) / 8);
    // seven 8 MB vectors fit in 64 MB (with what startup took)
    for _ in 0..7 {
        c.alloc_vector(REALSXP, 1 << 20).unwrap();
    }
    assert!(!c.gc_due());
    let valloc = c.heap_sizes().vecrecs_in_use;
    assert!(valloc >= 7 << 20);
    c.alloc_vector(REALSXP, 1 << 20).unwrap();
    assert!(c.gc_due(), "the eighth 8 MB vector makes a collection due");
    assert_eq!(c.stats.collections, 0);
    assert_eq!(c.stats.large_while_due, 0, "the request that crossed the trigger was not made while due");
    safepoint(&mut c, &mut ());
    assert_eq!(c.stats.collections, 1);
}

/// A dead slot frame gives back the vector cells its allocation charged,
/// and a live one keeps them: otherwise every closure call's frame stays in
/// `vecrecs_in_use` for good, and a loop of calls reaches `mem.maxVSize()`.
#[test]
fn a_dead_slot_frame_gives_back_its_vector_cells() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let mut roots = vec![nil];
    gc(&mut c, &mut roots);
    let before = c.heap_sizes().vecrecs_in_use;
    for capacity in [0, 1, 3, 40, 1000] {
        for _ in 0..100 {
            unsafe { c.alloc_slot_frame(capacity, nil) }.unwrap();
        }
    }
    assert!(c.heap_sizes().vecrecs_in_use > before);
    gc(&mut c, &mut roots);
    assert_eq!(c.heap_sizes().vecrecs_in_use, before, "the dead frames' cells are given back");
    roots[0] = unsafe { c.alloc_slot_frame(40, nil) }.unwrap();
    gc(&mut c, &mut roots);
    assert_eq!(c.heap_sizes().vecrecs_in_use, before + robigo_heap::slots::frame_cells(40), "a live frame's stay");
}

/// A live heap that outgrows R_NSize grows it (AdjustHeapSize) instead of
/// collecting at every safepoint.
#[test]
fn a_growing_live_heap_grows_r_nsize() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let mut roots = vec![nil];
    for i in 0..1_000_000 {
        roots[0] = node(&mut c, nil, roots[0]);
        safepoint(&mut c, &mut roots);
        if i % 100_000 == 0 {
            assert!(c.stats.collections <= 10, "{} collections", c.stats.collections);
        }
    }
    let HeapReport { n_size, nodes_in_use: in_use, .. } = c.heap_sizes();
    assert!(in_use >= 1_000_000);
    assert!(n_size > in_use, "R_NSize {n_size} grew past the live nodes {in_use}");
    assert!(c.stats.collections <= 10, "{} collections for 1M live nodes", c.stats.collections);
}

/// While collections are inhibited a due collection waits: safepoints
/// decline it, and the first one after the inhibition serves it
/// (R_gc_internal's `!R_GCEnabled` branch and gc_pending). The heap sizes
/// do not move meanwhile.
#[test]
fn an_inhibited_collection_waits_for_the_first_safepoint_after() {
    let mut c = core();
    c.set_torture(false);
    let HeapReport { n_size, nodes_in_use: in_use, .. } = c.heap_sizes();
    let n0 = c.stats.collections;
    c.gc_inhibit += 1;
    let nil = c.nil();
    for _ in in_use..n_size + 10 {
        node(&mut c, nil, nil);
    }
    assert!(c.gc_due());
    assert!(!safepoint(&mut c, &mut ()));
    assert_eq!(c.stats.collections, n0);
    assert_eq!(c.heap_sizes().n_size, n_size);
    c.gc_inhibit -= 1;
    assert!(safepoint(&mut c, &mut ()));
    assert_eq!(c.stats.collections, n0 + 1);
}

/// docs/g3.md §3 item 1 under gctorture: every allocation makes a
/// collection due, and none collects (the poll path's debug assertion
/// checks the same in debug builds); the safepoint does.
#[test]
fn allocation_never_collects_under_gctorture() {
    let mut c = core();
    c.set_torture(true);
    let nil = c.nil();
    let n0 = c.stats.collections;
    let mut buf = [1.5f64; 4];
    for i in 0..1_000 {
        c.alloc_vector(INTSXP, 1).unwrap();
        c.alloc_vector(STRSXP, 300).unwrap();
        c.alloc_vector(REALSXP, 20_000).unwrap();
        node(&mut c, nil, nil);
        c.mk_char(format!("torture{i}").as_bytes(), 0).unwrap();
        c.install(format!("torture_sym{}", i % 10).as_bytes()).unwrap();
        unsafe { c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 4, 0, None) }.unwrap();
        assert!(c.gc_due());
    }
    assert_eq!(c.stats.collections, n0, "an allocation collected");
    assert!(safepoint(&mut c, &mut ()));
    assert_eq!(c.stats.collections, n0 + 1);
    // the countdown restarts: the next allocation makes one due again
    assert!(!c.gc_due());
    c.alloc_vector(INTSXP, 1).unwrap();
    assert!(c.gc_due());
    c.set_torture(false);
}

/// gctorture2(step, wait): the first forced collection after `wait`
/// allocations, then one every `step` (memory.c FORCE_GC), each served by
/// the safepoint after the allocation that made it due.
#[test]
fn gctorture_counts_allocations() {
    let mut c = core();
    let collections = |c: &Core| c.stats.collections;
    // one safepoint per allocation, as after each builtin
    let allocs = |c: &mut Core, n: usize| {
        for _ in 0..n {
            c.alloc_vector(INTSXP, 1).unwrap();
            safepoint(c, &mut ());
        }
    };
    // step 3, wait 5
    c.gc_torture(3, 5);
    assert_eq!(c.torture_counters(), (5, 3));
    assert!(c.torture());
    let n0 = collections(&c);
    allocs(&mut c, 4);
    assert_eq!(collections(&c), n0);
    allocs(&mut c, 1);
    assert_eq!(collections(&c), n0 + 1);
    allocs(&mut c, 2);
    assert_eq!(collections(&c), n0 + 1);
    allocs(&mut c, 1);
    assert_eq!(collections(&c), n0 + 2);
    allocs(&mut c, 6);
    assert_eq!(collections(&c), n0 + 4);
    // NA and negative steps change nothing; a wait without a step is ignored
    c.gc_torture(i32::MIN, 7);
    c.gc_torture(-1, 7);
    assert_eq!(c.torture_counters().1, 3);
    c.gc_torture(0, 7);
    assert_eq!(c.torture_counters(), (0, 0));
    assert!(!c.torture());
    let n1 = collections(&c);
    allocs(&mut c, 100);
    assert_eq!(collections(&c), n1);
    // gctorture(TRUE): every allocation
    c.set_torture(true);
    allocs(&mut c, 10);
    assert_eq!(collections(&c), n1 + 10);
    // large vectors (past MAX_MEDIUM) take their own path and count too
    c.gc_torture(3, 5);
    let n2 = collections(&c);
    for _ in 0..5 {
        c.alloc_vector(REALSXP, 10_000).unwrap();
        safepoint(&mut c, &mut ());
    }
    assert_eq!(collections(&c), n2 + 1);
    assert_eq!(c.torture_counters(), (3, 3));
    // while a collection is due the countdown waits (FORCE_GC's
    // `gc_pending ||`): three allocations without a safepoint, one due
    c.set_torture(true);
    let n3 = collections(&c);
    for _ in 0..3 {
        c.alloc_vector(INTSXP, 1).unwrap();
    }
    safepoint(&mut c, &mut ());
    assert_eq!(collections(&c), n3 + 1);
    c.set_torture(false);
}

/// The due bit lives in a poll word, the heap's own or one the embedder
/// polls for other reasons too: the heap sets and clears only GC_DUE.
#[test]
fn the_poll_word_carries_gc_due() {
    const INTERRUPT: u32 = 1 << 8;
    let mut c = core();
    c.set_torture(true);
    c.alloc_vector(INTSXP, 1).unwrap();
    assert_eq!(c.poll_word().load(Ordering::Relaxed), GC_DUE);
    let word = Box::new(AtomicU32::new(INTERRUPT));
    unsafe { c.set_poll_word(std::ptr::NonNull::from(&*word)) };
    assert_eq!(word.load(Ordering::Relaxed), INTERRUPT | GC_DUE, "the due state moved");
    safepoint(&mut c, &mut ());
    assert_eq!(word.load(Ordering::Relaxed), INTERRUPT, "the embedder's bit stays");
    c.alloc_vector(INTSXP, 1).unwrap();
    assert_eq!(word.load(Ordering::Relaxed), INTERRUPT | GC_DUE);
    c.set_torture(false);
    gc(&mut c, &mut ());
    assert_eq!(word.load(Ordering::Relaxed), INTERRUPT);
    drop(c);
}

/// E4's metric: the bytes allocated from the allocation that made a
/// collection due to the collection that served it.
#[test]
fn the_overshoot_runs_from_due_to_the_serving_collection() {
    let mut c = core();
    c.set_torture(false);
    assert_eq!(c.stats.max_overshoot, 0);
    // an explicit collection with nothing due measures nothing
    gc(&mut c, &mut ());
    assert_eq!(c.stats.max_overshoot, 0);
    c.gc_torture(3, 0);
    for _ in 0..2 {
        c.alloc_vector(INTSXP, 1).unwrap();
    }
    assert!(!c.gc_due());
    // the third makes one due: 48 bytes from here (header, length words,
    // one int, rounded to 16), then 100 nodes of 48 bytes
    c.alloc_vector(INTSXP, 1).unwrap();
    assert!(c.gc_due());
    let nil = c.nil();
    for _ in 0..100 {
        node(&mut c, nil, nil);
    }
    c.set_torture(false);
    safepoint(&mut c, &mut ());
    assert_eq!(c.stats.max_overshoot, 48 + 100 * 48);
    assert_eq!(c.stats.total_overshoot, 48 + 100 * 48);
    assert_eq!(c.stats.overshoot_over_bound, 0);
    assert_eq!(robigo_heap::overshoot_bound(0), 32 << 20);
    assert_eq!(robigo_heap::overshoot_bound(1 << 30), (1 << 30) / 10);
}

/// docs/g3.md §3 item 3: a `&Cx` request of LARGE bytes or more while a
/// collection is due is counted; `ROBIGO_GC_STATS=check` makes it panic.
#[test]
fn a_large_request_while_due_is_counted() {
    let mut c = core();
    // counted, not refused: whatever ROBIGO_GC_STATS says (CI's rt job sets
    // `check`, which would make the request below panic)
    c.set_stats_mode(StatsMode::Report);
    c.set_torture(true);
    c.alloc_vector(INTSXP, 1).unwrap();
    assert!(c.gc_due());
    c.set_torture(false);
    // just below LARGE: not counted
    c.alloc_vector(RAWSXP, LARGE - 64).unwrap();
    assert_eq!(c.stats.large_while_due, 0);
    c.alloc_vector(REALSXP, LARGE / 8).unwrap();
    assert_eq!(c.stats.large_while_due, 1);
    assert_eq!(c.stats.largest_while_due, (LARGE + 32) as u64);
    // alloc_rooted is the way: it collects first, and is not counted
    let x = unsafe { c.alloc_rooted(REALSXP, LARGE / 8, &mut ()) }.unwrap();
    assert!(!c.gc_due());
    assert_eq!(c.stats.large_while_due, 1);
    assert_eq!(c.stats.collections_by_kind[Safepoint::Rooted as usize], 1);
    unsafe { assert_eq!(x.std_len() as usize, LARGE / 8) };
}

#[test]
#[should_panic(expected = "while a collection is due")]
fn a_large_request_while_due_panics_under_the_check() {
    let mut c = core();
    c.set_stats_mode(StatsMode::Check);
    c.set_torture(true);
    c.alloc_vector(INTSXP, 1).unwrap();
    c.set_torture(false);
    let _ = c.alloc_vector(REALSXP, LARGE / 8);
}

/// `ROBIGO_GC_STATS`: allocations by SEXPTYPE, collections by safepoint
/// kind, the time spent collecting.
#[test]
fn statistics_count_allocations_by_type_and_collections_by_kind() {
    let mut c = core();
    c.set_torture(false);
    c.set_stats_mode(StatsMode::Report);
    let nil = c.nil();
    for _ in 0..10 {
        c.alloc_vector(INTSXP, 3).unwrap();
    }
    for _ in 0..5 {
        node(&mut c, nil, nil);
    }
    c.mk_char(b"counted", 0).unwrap();
    unsafe { c.alloc_rooted(REALSXP, 100_000, &mut ()) }.unwrap();
    assert_eq!(c.stats.by_type[INTSXP as usize], (10, 10 * 48));
    assert_eq!(c.stats.by_type[LISTSXP as usize], (5, 5 * 48));
    assert_eq!(c.stats.by_type[CHARSXP as usize], (1, 48));
    assert_eq!(c.stats.by_type[REALSXP as usize], (1, 800_032));
    assert_eq!(c.stats.allocs, 17);
    gc(&mut c, &mut ());
    unsafe { c.safepoint(Safepoint::Loop, &mut ()) };
    c.set_torture(true);
    c.alloc_vector(INTSXP, 1).unwrap();
    c.set_torture(false);
    unsafe { c.safepoint(Safepoint::Loop, &mut ()) };
    assert_eq!(c.stats.collections_by_kind[Safepoint::Explicit as usize], 1);
    assert_eq!(c.stats.collections_by_kind[Safepoint::Loop as usize], 1);
    let r = c.stats_report();
    assert!(
        r.contains(
            "collections 2 (entry 0, loop 1, return 0, poll_alloc 0, alloc_rooted 0, retry 0, export 0, explicit 1)"
        ),
        "{r}"
    );
    assert!(r.contains("INTSXP 11 objects, 528 bytes"), "{r}");
    // the time line: two collections took some time, never more than all
    let time = r.lines().find(|l| l.starts_with("robigo gc: collection time ")).expect(&r);
    let n: Vec<u64> = time.split(' ').filter_map(|w| w.trim_end_matches(',').parse().ok()).collect();
    let [total, max, heap, per_mib] = n[..] else { panic!("{time}") };
    assert!(total > 0 && max > 0 && max <= total, "{time}");
    assert!(heap >= 800_032, "{time}");
    assert_eq!(per_mib, (total as u128 * (1 << 20) / heap as u128) as u64, "{time}");
    c.set_stats_mode(StatsMode::Off);
}

/// `ROBIGO_GC_STATS`'s peak line: the same program gives the same figures,
/// one more live object moves the peak by exactly its bytes, a collection
/// that frees it does not lower the peak, and the report prints the line.
#[test]
fn statistics_report_the_exact_peak_of_bytes_in_use() {
    /// A fixed program: small and large vectors, nodes, two collections
    /// that free half of what it made; `extra` keeps one more vector of
    /// four doubles live into the second. Its peaks, and the extra's bytes.
    fn run(extra: bool) -> (Peaks, u64, String) {
        let mut c = core();
        c.set_torture(false);
        c.set_stats_mode(StatsMode::Report);
        let nil = c.nil();
        let mut roots: Vec<Sexp> = Vec::new();
        let mut bytes = 0;
        for round in 0..2 {
            for i in 0..2000 {
                let x = c.alloc_vector(INTSXP, i % 40).unwrap();
                let n = node(&mut c, x, nil);
                if i % 2 == round {
                    roots.push(n);
                }
            }
            roots.push(c.alloc_vector(REALSXP, LARGE / 8 + round).unwrap());
            if round == 1 {
                // the peak is at the second collection's start
                let before = c.stats.by_type[REALSXP as usize].1;
                if extra {
                    roots.push(c.alloc_vector(REALSXP, 4).unwrap());
                }
                bytes = c.stats.by_type[REALSXP as usize].1 - before;
            }
            gc(&mut c, &mut roots);
        }
        let p = c.peaks();
        // freeing it all lowers nothing
        roots.clear();
        gc(&mut c, &mut roots);
        assert_eq!(c.peaks(), p, "a collection that frees objects lowers no peak");
        let r = c.stats_report();
        c.set_stats_mode(StatsMode::Off);
        assert_eq!(c.peaks(), Peaks::default(), "no peaks without statistics");
        (p, bytes, r)
    }
    let (a, _, r) = run(false);
    let (b, _, _) = run(false);
    assert_eq!(a, b, "the same program, the same peaks");
    assert_eq!(a.in_use, a.objects + a.block_overhead);
    assert!(a.large >= 2 * LARGE as u64 && a.chunks_mapped >= a.in_use - a.objects + a.large, "{a:?}");
    let line = format!(
        "robigo gc: peak bytes in use {} (objects {}, block overhead {}, large {}); peak chunk bytes mapped {}",
        a.in_use, a.objects, a.block_overhead, a.large, a.chunks_mapped
    );
    assert!(r.lines().any(|l| l == line), "{r}");
    let (x, bytes, _) = run(true);
    assert_eq!(bytes, 64, "four doubles after a vector header");
    assert_eq!(x.objects, a.objects + bytes, "{x:?} against {a:?}");
    assert_eq!(x.in_use, a.in_use + bytes, "{x:?} against {a:?}");
    assert_eq!((x.block_overhead, x.large, x.chunks_mapped), (a.block_overhead, a.large, a.chunks_mapped));
}

// ---- limits, alloc_rooted, NeedGc ------------------------------------------

/// GNU R's allocation errors, verbatim (memory.c mem_err_heap,
/// mem_err_cons, allocVector3).
#[test]
fn allocation_errors_say_what_gnu_r_says() {
    let m = |e: AllocError| e.message();
    assert_eq!(m(AllocError::VectorMemory { limit: None }), "vector memory exhausted");
    assert_eq!(
        m(AllocError::VectorMemory { limit: Some(64 << 20) }),
        "vector memory limit of 64.0 Mb reached, see mem.maxVSize()"
    );
    assert_eq!(
        m(AllocError::VectorMemory { limit: Some(3 << 30) }),
        "vector memory limit of 3.0 Gb reached, see mem.maxVSize()"
    );
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        m(AllocError::VectorMemory { limit: Some(16 << 30) }),
        "vector memory limit of 16.0 Gb reached, see mem.maxVSize()"
    );
    assert_eq!(
        m(AllocError::VectorMemory { limit: Some(512 << 10) }),
        "vector memory limit of 512.0 Kb reached, see mem.maxVSize()"
    );
    assert_eq!(m(AllocError::ConsMemory { limit: None }), "cons memory exhausted");
    assert_eq!(
        m(AllocError::ConsMemory { limit: Some(500_000) }),
        "cons memory limit of 500000 nodes reached, see mem.maxNSize()"
    );
    #[cfg(target_pointer_width = "64")]
    assert_eq!(m(AllocError::CannotAllocate { vecrecs: 1 << 37 }), "cannot allocate vector of size 1024.0 Gb");
    assert_eq!(m(AllocError::CannotAllocate { vecrecs: 3 << 27 }), "cannot allocate vector of size 3.0 Gb");
    assert_eq!(m(AllocError::CannotAllocate { vecrecs: 3 << 18 }), "cannot allocate vector of size 6.0 Mb");
    assert_eq!(m(AllocError::CannotAllocate { vecrecs: 1000 }), "cannot allocate vector of size 8 Kb");
}

/// `NeedGc` is one word, so a fallible allocation's result comes back in
/// two registers.
#[test]
fn need_gc_is_one_word() {
    assert_eq!(std::mem::size_of::<Result<Sexp, NeedGc>>(), 16);
    // (a 32-bit length is never cut to the 56 bits)
    let big = if cfg!(target_pointer_width = "64") { 1u64 << 52 } else { 1 << 31 } as usize;
    let r = NeedGc::new(STRSXP, big);
    assert_eq!((r.sexptype(), r.length()), (STRSXP, big));
    assert_eq!(NeedGc::new(OBJSXP, 0).sexptype(), OBJSXP);
    assert_eq!(NeedGc::new(REALSXP, usize::MAX).length() as u64, (usize::MAX as u64).min((1 << 56) - 1));
    assert_eq!(format!("{:?}", NeedGc::new(INTSXP, 3)), "NeedGc { sexptype: 13, length: 3 }");
}

/// A limit is checked against everything allocated under `&Cx` (only a
/// collection tells garbage apart): the poll-only path refuses with the
/// request, `make_room` collects, and the retry passes. A request past the
/// limit on live data alone fails with GNU R's error.
#[test]
fn a_vector_limit_refuses_under_cx_and_collects_under_mut_cx() {
    let mut c = core();
    c.set_torture(false);
    let v_bytes = c.heap_sizes().v_size * 8;
    assert!(!c.set_max_vsize(Some(v_bytes / 2)), "a limit below the current heap is refused");
    assert!(c.set_max_vsize(Some(v_bytes)));
    assert_eq!(c.max_vsize(), Some(v_bytes));
    // 56 MB of garbage, then a 16 MB request: past 64 MB with the garbage
    for _ in 0..7 {
        c.alloc_vector(REALSXP, 1 << 20).unwrap();
    }
    let keep = c.alloc_vector(INTSXP, 1).unwrap();
    let req = c.alloc_vector(REALSXP, 2 << 20).unwrap_err();
    assert_eq!(req, NeedGc::new(REALSXP, 2 << 20));
    let n0 = c.stats.collections;
    let mut roots = vec![keep];
    unsafe { c.make_room(req, &mut roots) }.unwrap();
    assert_eq!(c.stats.collections, n0 + 1);
    assert_eq!(c.stats.collections_by_kind[Safepoint::Retry as usize], 1);
    c.alloc_vector(REALSXP, 2 << 20).unwrap();
    // live data past the limit: GNU R's error after the collection
    let big = unsafe { c.alloc_rooted(REALSXP, 10 << 20, &mut roots) }.unwrap_err();
    assert_eq!(big, AllocError::VectorMemory { limit: Some(v_bytes) });
    assert_eq!(big.message(), "vector memory limit of 64.0 Mb reached, see mem.maxVSize()");
    unsafe { assert_eq!(ints(keep).len(), 1) };
    assert!(c.set_max_vsize(None));
    assert_eq!(c.max_vsize(), None);
    unsafe { c.alloc_rooted(REALSXP, 10 << 20, &mut roots) }.unwrap();
}

#[test]
fn a_node_limit_refuses_under_cx_and_fails_on_live_nodes() {
    let mut c = core();
    c.set_torture(false);
    let n_size = c.heap_sizes().n_size;
    assert!(!c.set_max_nsize(Some(n_size - 1)));
    assert!(c.set_max_nsize(Some(n_size)));
    let nil = c.nil();
    let in_use = c.heap_sizes().nodes_in_use;
    let mut list = nil;
    for _ in in_use..n_size {
        list = node(&mut c, nil, list);
    }
    let req = unsafe { c.alloc_node(LISTSXP, nil, list, nil) }.unwrap_err();
    assert_eq!(req, NeedGc::new(LISTSXP, 1));
    // the list is live: no room after the collection either
    let mut roots = vec![list];
    let e = unsafe { c.make_room(req, &mut roots) }.unwrap_err();
    assert_eq!(e, AllocError::ConsMemory { limit: Some(n_size) });
    assert_eq!(e.message(), format!("cons memory limit of {n_size} nodes reached, see mem.maxNSize()"));
    // dropped: the retry finds room
    unsafe { c.make_room(req, &mut ()) }.unwrap();
    unsafe { c.alloc_node(LISTSXP, nil, nil, nil) }.unwrap();
    // with collections inhibited GNU R checks no node limit (R_gc_internal's
    // `!R_GCEnabled` branch grows R_NSize): nor does the poll-only path
    c.gc_inhibit += 1;
    let in_use = c.heap_sizes().nodes_in_use;
    for _ in in_use..n_size + 10 {
        unsafe { c.alloc_node(LISTSXP, nil, nil, nil) }.unwrap();
    }
    c.gc_inhibit -= 1;
    assert!(c.gc_due());
}

/// memory.c:2709-2714: `alloc_rooted` collects before a request that
/// would make a collection due, so the garbage is gone before the large
/// result exists (GNU R's peak), where `&Cx` allocation would only set the
/// due bit.
#[test]
fn alloc_rooted_collects_before_a_request_that_crosses_the_trigger() {
    let mut c = core();
    c.set_torture(false);
    for _ in 0..7 {
        c.alloc_vector(REALSXP, 1 << 20).unwrap();
    }
    assert!(!c.gc_due());
    let before = c.heap_reserved();
    let x = unsafe { c.alloc_rooted(REALSXP, 1 << 20, &mut ()) }.unwrap();
    assert_eq!(c.stats.collections_by_kind[Safepoint::Rooted as usize], 1);
    assert!(!c.gc_due());
    // the seven garbage vectors' chunks went back before the eighth came
    assert!(c.heap_reserved() < before, "{} >= {before}", c.heap_reserved());
    unsafe { assert_eq!(x.std_len(), 1 << 20) };
    // below the trigger it does not collect
    unsafe { c.alloc_rooted(INTSXP, 10, &mut ()) }.unwrap();
    assert_eq!(c.stats.collections, 1);
}

#[test]
fn a_size_past_the_address_space_is_refused_with_gnu_rs_message() {
    let mut c = core();
    let req = c.alloc_vector(REALSXP, usize::MAX / 4).unwrap_err();
    let e = unsafe { c.make_room(req, &mut ()) }.unwrap_err();
    assert!(matches!(e, AllocError::CannotAllocate { .. }));
    assert!(e.message().starts_with("cannot allocate vector of size "), "{}", e.message());
    let e = unsafe { c.alloc_rooted(REALSXP, usize::MAX / 4, &mut ()) }.unwrap_err();
    assert!(matches!(e, AllocError::CannotAllocate { .. }));
}

// ---- tracing --------------------------------------------------------------

/// Records the offsets of the edges an object shows.
struct Offsets {
    base: usize,
    seen: Vec<usize>,
}

impl Visitor for Offsets {
    fn edge(&mut self, edge: &mut Sexp) {
        self.seen.push(edge as *mut Sexp as usize - self.base);
    }
}

fn traced_offsets(x: Sexp) -> Vec<usize> {
    let mut v = Offsets { base: x.addr(), seen: Vec::new() };
    unsafe { x.trace_fields(&mut v) };
    v.seen.sort_unstable();
    v.seen
}

/// The pattern for every trace arm (`Sexp::trace_fields`): an object of a
/// kind shows exactly its pointer words, once each. N1 (slot frames, per
/// slot kind, and their overflow area), C1 (PROMSXP with PROMISE_TAG) and
/// V1 (code objects) add their rows.
#[test]
fn each_type_traces_exactly_its_pointer_words() {
    let mut c = core();
    let nil = c.nil();
    // the header's ATTRIB, the node words given, and the 4th word where the
    // type has one
    let words = |t: u8, fields: &[usize]| {
        let mut w = vec![header::OFF_ATTRIB];
        w.extend_from_slice(fields);
        if node::has_aux(t) {
            w.push(node::OFF_AUX);
        }
        w.sort_unstable();
        w
    };
    let node_words = |t| words(t, &[node::OFF_CAR, node::OFF_CDR, node::OFF_TAG]);
    for t in [LISTSXP, LANGSXP, DOTSXP, CLOSXP, ENVSXP, PROMSXP, BCODESXP, OBJSXP] {
        let x = unsafe { c.alloc_node(t, nil, nil, nil) }.unwrap();
        assert_eq!(traced_offsets(x), node_words(t), "SEXPTYPE {t}");
    }
    // a promise holding an unboxed value (GNU R's PROMISE_TAG): PRVALUE is
    // raw bits, not an edge; each tag type, and back to an object
    for t in [REALSXP, INTSXP, LGLSXP] {
        let p = unsafe { c.alloc_node(PROMSXP, nil, nil, nil) }.unwrap();
        unsafe {
            // bits that are no object: tracing them would crash, not differ
            p.set_promise_unboxed(t, 0x7FF0_0000_0000_07A2);
            assert_eq!(p.promise_tag(), t);
        }
        let tagged = words(PROMSXP, &[layout::promise::OFF_CODE, layout::promise::OFF_ENV]);
        assert_eq!(traced_offsets(p), tagged, "tagged PROMSXP {t}");
        unsafe {
            p.set_promise_value(nil);
            // the tag does not disturb the debug bits below it
            p.set_extra(p.extra() | 0xF);
            assert_eq!(p.promise_tag(), 0);
        }
        assert_eq!(traced_offsets(p), node_words(PROMSXP), "untagged PROMSXP");
    }
    // a symbol's 4th word is its id and hash, not an object
    let sym_words =
        vec![header::OFF_ATTRIB, layout::sym::OFF_PRINTNAME, layout::sym::OFF_VALUE, layout::sym::OFF_INTERNAL];
    assert_eq!(traced_offsets(c.install(b"traced").unwrap()), sym_words, "SYMSXP");
    // a slot frame: the frame words, then per slot the words its kind holds
    {
        use robigo_heap::slots::*;
        let kinds = [VALUE, REAL, INT, LGL, UNBOUND, DELAYED, FORCED, ACTIVE, CELL, ALIAS];
        let f = unsafe { c.alloc_slot_frame(kinds.len(), nil) }.unwrap();
        let sym = c.install(b"slot").unwrap();
        let frame_words = {
            let mut w = vec![header::OFF_ATTRIB, OFF_OVERFLOW, OFF_ENCLOS, OFF_SHAPE, OFF_VERSION, OFF_CALLER];
            w.sort_unstable();
            w
        };
        let mut want = frame_words.clone();
        for (i, &k) in kinds.iter().enumerate() {
            let s = OFF_SLOTS + i * SLOT_SIZE;
            unsafe {
                *(f.as_ptr().add(s + SLOT_KEY) as *mut u64) = sym.addr() as u64 | k;
                // every word a valid edge, so that tracing the wrong one is
                // seen as an extra offset, not a crash
                *(f.as_ptr().add(s + SLOT_VAL) as *mut usize) = nil.addr();
                *(f.as_ptr().add(s + SLOT_AUX) as *mut usize) = nil.addr();
            }
            if val_traced(k) {
                want.push(s + SLOT_VAL);
            }
            if aux_traced(k) {
                want.push(s + SLOT_AUX);
            }
        }
        assert_eq!(traced_offsets(f), want, "slot frame");
        // an empty slot frame (an unhashed environment with no shape)
        let e = unsafe { c.alloc_slot_frame(0, nil) }.unwrap();
        assert_eq!(traced_offsets(e), frame_words, "empty slot frame");
    }
    // an external pointer's car is an address; a primitive's car is a table offset
    // SAFETY: a fake address / offset, only stored as car of these types.
    let addr = unsafe { Sexp::from_word(16 as *mut u8) };
    // SAFETY: only for EXTPTRSXP, BUILTINSXP and SPECIALSXP may `car` be any
    // word (`Core::alloc_node`): car is neither counted nor traced, while cdr,
    // tag and aux are objects initialized to R_NilValue.
    let p = unsafe { c.alloc_node(EXTPTRSXP, addr, nil, nil) }.unwrap();
    assert_eq!(traced_offsets(p), words(EXTPTRSXP, &[layout::extptr::OFF_PROT, layout::extptr::OFF_TAG]), "EXTPTRSXP");
    for t in [BUILTINSXP, SPECIALSXP] {
        let prim = unsafe { c.alloc_node(t, addr, nil, nil) }.unwrap();
        assert_eq!(traced_offsets(prim), words(t, &[node::OFF_CDR, node::OFF_TAG]), "SEXPTYPE {t}");
    }
    for (t, n) in [(STRSXP, 3), (VECSXP, 2), (EXPRSXP, 1), (STRSXP, 300)] {
        let x = c.alloc_vector(t, n).unwrap();
        let want: Vec<usize> =
            std::iter::once(header::OFF_ATTRIB).chain((0..n).map(|i| layout::data_off(t) + 8 * i)).collect();
        assert_eq!(traced_offsets(x), want, "SEXPTYPE {t}, length {n}");
    }
    for t in [LGLSXP, INTSXP, REALSXP, CPLXSXP, RAWSXP] {
        assert_eq!(traced_offsets(c.alloc_vector(t, 4).unwrap()), vec![header::OFF_ATTRIB], "SEXPTYPE {t}");
    }
    // a weak reference's fields are the weak pass's
    assert_eq!(traced_offsets(c.alloc_vector(WEAKREFSXP, 4).unwrap()), vec![header::OFF_ATTRIB], "WEAKREFSXP");
    // a CHARSXP has a hash where attributes go
    assert_eq!(traced_offsets(c.mk_char(b"no edges", 0).unwrap()), Vec::<usize>::new(), "CHARSXP");
    // an ALTREP object: data1, data2, class and the 4th word
    let a = unsafe { c.alloc_node(LISTSXP, nil, nil, nil) }.unwrap();
    unsafe {
        a.set_typ(INTSXP);
        a.set_flag(flags::ALTREP, true);
    }
    let alt = vec![
        header::OFF_ATTRIB,
        layout::altrep::OFF_DATA1,
        layout::altrep::OFF_DATA2,
        layout::altrep::OFF_CLASS,
        node::OFF_AUX,
    ];
    assert_eq!(traced_offsets(a), alt, "ALTREP");
}

// ---- C segments: no Rust frame is ever scanned ------------------------------

/// A dead object whose only references are a Rust local's stale copies is
/// freed: Rust frames are not scanned.
#[test]
fn rust_locals_keep_nothing() {
    let mut c = core();
    let x = int_vec(&mut c, &[42; 64]);
    let interior = std::hint::black_box(unsafe { (x.std_data() as *mut i32).add(10) });
    c.set_torture(true);
    gc(&mut c, &mut ());
    assert!(c.resolve(x.addr()).is_none(), "a Rust local kept an object alive");
    std::hint::black_box((x, interior));
    c.set_torture(false);
}

#[cfg(not(robigo_no_c))]
/// A C local keeps what it points at, an interior pointer included.
#[test]
fn c_words_keep_objects_alive() {
    let mut c = core();
    let x = int_vec(&mut c, &[42; 64]);
    let interior = unsafe { (x.std_data() as *mut i32).add(10) } as usize;
    let x_addr = x.addr();
    for i in 0..200_000 {
        int_vec(&mut c, &[i]);
    }
    collect_holding(&mut c, &[interior]);
    assert_eq!(c.resolve(interior).map(|s| s.addr()), Some(x_addr));
    unsafe { assert_eq!(*(interior as *const i32), 42) };
}

#[test]
#[should_panic(expected = "segment open")]
fn a_collection_with_a_c_segment_open_panics() {
    let mut c = core();
    let m = 0usize;
    c.set_scan_top(std::hint::black_box(&m) as *const usize as usize);
    gc(&mut c, &mut ());
}

#[cfg(not(robigo_no_c))]
/// A routine's stack-passed parameters are C locals: a fresh object kept
/// only in its 7th and 65th parameter (or the last of 7 or 8) survives a
/// collection, while the
/// trampoline opens the C segment at the routine's stack arguments
/// (`shim.c`) and the collecting export closes it. The first narrowing,
/// from a sampled stack pointer, left them out with Clang.
#[test]
fn stack_parameters_of_a_routine_are_roots() {
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    unsafe {
        native_call(core, robigo_heap_test_stack_params as *const c_void, &[]);
        let hidden = std::ptr::read_volatile(&raw const robigo_heap_test_hidden);
        assert!((*core).resolve(!hidden[0]).is_some(), "the 7th parameter's object was freed");
        assert!((*core).resolve(!hidden[1]).is_some(), "the 65th parameter's object was freed");
        // a call passes only the stack arguments its arity needs (one slot;
        // two slots and a zero word): the last one still keeps its object
        // (in this test: the routines share robigo_heap_test_hidden)
        for (f, n) in
            [(robigo_heap_test_stack_params7 as *const c_void, 7), (robigo_heap_test_stack_params8 as *const c_void, 8)]
        {
            native_call_n(core, f, &[], n);
            let hidden = std::ptr::read_volatile(&raw const robigo_heap_test_hidden);
            assert!((*core).resolve(!hidden[0]).is_some(), "the last parameter's object was freed ({n} arguments)");
        }
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
unsafe extern "C" fn probe_sp() -> Sexp {
    let m = 0usize;
    ROUTINE_SP.set(std::hint::black_box(&m) as *const usize as usize);
    Sexp::NULL
}

#[cfg(not(robigo_no_c))]
unsafe extern "C" fn collect_now() -> Sexp {
    routine_collect();
    Sexp::NULL
}

/// Fill the stack below the caller's frame with `w` in `[lo, hi)` and with
/// zeros elsewhere: stale words where the next call's frames will be.
#[inline(never)]
fn plant(w: usize, lo: usize, hi: usize) {
    let mut a = [0usize; 2048];
    let span = std::mem::size_of_val(&a);
    assert!(hi - lo <= span, "the frames to plant ({} bytes) exceed the plant buffer ({span})", hi - lo);
    let mut planted = 0;
    for x in a.iter_mut() {
        let at = x as *mut usize as usize;
        if at >= lo && at < hi {
            *x = w;
            planted += 1;
        }
    }
    std::hint::black_box(&mut a);
    // every word of [lo, hi) planted: a buffer elsewhere would plant
    // nothing, and the test would pass without testing anything
    assert_eq!(planted, (hi - lo) / 8, "the plant buffer does not cover [{lo:#x}, {hi:#x})");
}

/// A garbage object (nothing reaches it): its address, inverted (no word
/// on the stack points at it). With pins only, a C word that points at it
/// would keep its memory allocated, nothing else.
#[inline(never)]
fn garbage(c: &mut Core) -> usize {
    !c.alloc_vector(INTSXP, 1).unwrap().addr()
}

#[cfg(not(robigo_no_c))]
/// The words a native call leaves unwritten between the caller's frame and
/// the routine's frame read as anything but a pointer to a dead object:
/// under pins one would keep its memory (weak-keys-collections lost a
/// finalizer to one in the trampoline's `jmp_buf` in the old order).
/// Ported from robigo-capi. x86-64 only, whose stub opens the segment
/// exactly: elsewhere, and with `ROBIGO_CALL65_PLAIN=1`, the segment opens
/// at the trampoline's frame, whose stale words legitimately keep it.
#[test]
fn native_call_frames_keep_nothing() {
    if std::env::var_os("ROBIGO_CALL65_PLAIN").is_some_and(|v| v == "1") || !cfg!(target_arch = "x86_64") {
        eprintln!("skipped: the segment's top is exact with the stub on x86-64 only");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    // every stack-argument count, odd and even (a zero word above them)
    for nargs in [65, 6, 8] {
        unsafe {
            // where the frames are: the caller's, down to the routine's
            let top = native_call_n(core, probe_sp as *const c_void, &[], nargs);
            let routine = ROUTINE_SP.get();
            assert!(routine < top);
            let hidden = garbage(&mut *core);
            // every word of those frames is a pointer to the dead object, as
            // earlier deeper frames (the evaluator's) leave them
            plant(!hidden, routine, top);
            assert_eq!(native_call_n(core, collect_now as *const c_void, &[], nargs), top, "same frames");
            assert!(
                (*core).resolve(!hidden).is_none(),
                "a stale word in the frames of a native call of {nargs} arguments pinned an object"
            );
        }
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn robigo_heap_test_call65_with_regs(
        v: usize,
        jb: *mut robigo_heap::unwind::JmpBuf,
        f: *const c_void,
        args: *mut *mut c_void,
        out: *mut *mut c_void,
        scan_top: *mut usize,
    ) -> std::ffi::c_int;
}

#[cfg(not(robigo_no_c))]
/// The native entry hands the routine none of the Rust caller's
/// callee-saved registers: with a dead object's address in all of them, the
/// routine's export (whose machine entry pushes them into the segment as
/// C's) pins nothing. x86-64, whose stub zeroes them.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_rust_callers_registers_reach_no_segment() {
    if std::env::var_os("ROBIGO_CALL65_PLAIN").is_some_and(|v| v == "1") {
        eprintln!("skipped: without the stub the routine sees the caller's registers");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    unsafe {
        let hidden = garbage(&mut *core);
        ROUTINE_CORE.set(core);
        robigo_heap_test_hooks(routine_alloc, routine_collect);
        let mut a = [std::ptr::null_mut::<c_void>(); 65];
        let mut out = std::ptr::null_mut();
        let mut jb = robigo_heap::unwind::JmpBuf::UNSET;
        let t = robigo_heap_test_call65_with_regs(
            !hidden,
            &mut jb,
            robigo_heap_test_collect65 as *const c_void,
            a.as_mut_ptr(),
            &mut out,
            (*core).scan_top_slot(),
        );
        assert_eq!(t, 0);
        assert!((*core).resolve(!hidden).is_none(), "a Rust caller's register pinned an object");
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
/// The six-argument native entry (ALTREP methods, `R_ToplevelExec`'s fun,
/// C finalizers, cends) opens a C segment too: an object only a local of
/// the callee's frame holds survives a collection the callee makes through
/// an export.
#[test]
fn a_six_argument_entry_keeps_its_locals_as_roots() {
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    unsafe {
        native_call6(core, robigo_heap_test_local6 as *const c_void, [0; 6]);
        let hidden = std::ptr::read_volatile(&raw const robigo_heap_test_hidden);
        assert!((*core).resolve(!hidden[0]).is_some(), "the local's object was freed");
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
/// ... and its segment starts at the call: the words the six-argument
/// trampoline's frame and the caller's leave between them and the
/// callee's frame pin nothing (x86-64, whose stub opens the segment
/// exactly).
#[test]
fn six_argument_entry_frames_keep_nothing() {
    if !cfg!(target_arch = "x86_64") {
        eprintln!("skipped: the segment's top is exact with the stub on x86-64 only");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    unsafe {
        let top = native_call6(core, probe_sp as *const c_void, [0; 6]);
        let routine = ROUTINE_SP.get();
        assert!(routine < top);
        let hidden = garbage(&mut *core);
        plant(!hidden, routine, top);
        assert_eq!(native_call6(core, collect_now as *const c_void, [0; 6]), top, "same frames");
        assert!(
            (*core).resolve(!hidden).is_none(),
            "a stale word in the frames of a six-argument native call pinned an object"
        );
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
/// The export's own Rust frame is not in the segment: a dead object's
/// address in every word of it pins nothing (x86-64, whose export stand-in
/// has the exact machine entry).
#[test]
fn export_frames_keep_nothing() {
    if !cfg!(target_arch = "x86_64") {
        eprintln!("skipped: the export stand-in has an exact machine entry on x86-64 only");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let core: *mut Core = &mut *c;
    unsafe {
        let hidden = garbage(&mut *core);
        PLANT.set(!hidden);
        native_call(core, robigo_heap_test_collect65 as *const c_void, &[]);
        PLANT.set(0);
        assert!((*core).resolve(!hidden).is_none(), "a word of the export's frame pinned an object");
    }
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
/// Experiment A's `pin_extbuf` at the heap's level (docs/g3.md §15.1, L8):
/// an object with a finalizer that only a C local names is decided dead
/// on the precise marks, during the collection the C code's own call
/// makes, as GNU R decides it; the C word pins its memory, which stays
/// valid for the C code that still names it (GNU R frees it: the
/// resource-safety limit GNU R has, which pins narrow to the finalizer's
/// own actions). Once the C code has returned, nothing pins it.
#[test]
fn pin_extbuf_a_key_only_a_c_local_names_is_finalized_while_named() {
    let mut c = core();
    c.set_torture(false);
    let key = int_vec(&mut c, &[7]);
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let w = weak(&mut c, key, fin);
    collect_holding(&mut c, &[key.addr()]);
    assert_eq!(c.pop_finalizable(), Some(w), "pins decide no finalizer");
    assert!(c.resolve(key.addr()).is_some_and(|k| k == key), "a C word's object was freed while named");
    unsafe { assert_eq!(ints(key), &[7]) };
    // the finalizer ran (the reference is gone); the C code returned
    gc(&mut c, &mut ());
    assert!(c.resolve(key.addr()).is_none(), "nothing pins the key any more");
}

#[cfg(not(robigo_no_c))]
/// Experiment A's `pin_premature` at the heap's level: an object only a C
/// local names, passed to an export that collects. An export that roots
/// its arguments precisely for its duration (docs/g3.md §3 item 6, L8)
/// finalizes nothing early, as GNU R's API functions, which protect their
/// arguments, do not; without that rooting the object is decided dead
/// during the call (experiment A's `Rf_cons`, `Rf_lang2` and `Rf_setAttrib`
/// under pins), which is why pins come with item 6. The export-level cases
/// (one per export the probe covers) are A1's.
#[test]
fn pin_premature_an_export_that_roots_its_argument_finalizes_nothing_early() {
    for rooted in [true, false] {
        let mut c = core();
        c.set_torture(false);
        let key = int_vec(&mut c, &[7]);
        let fin = c.alloc_vector(RAWSXP, 8).unwrap();
        let w = weak(&mut c, key, fin);
        ROOTED_ARG.set(if rooted { key } else { Sexp::NULL });
        // the C code holds the argument only in its own frame (a stack
        // argument of the routine) and calls the export with it
        collect_holding(&mut c, &[key.addr()]);
        ROOTED_ARG.set(Sexp::NULL);
        if rooted {
            assert_eq!(c.pop_finalizable(), None, "an argument the export roots was finalized during the call");
            assert_eq!(c.weak_refs(), &[w]);
        } else {
            assert_eq!(c.pop_finalizable(), Some(w), "pins alone decide no finalizer");
        }
        assert!(c.resolve(key.addr()).is_some_and(|k| k == key), "a C word's object was freed while named");
    }
}

// ---- the conservative scan's word rules (through C segments) ---------------

/// A vector of doubles that fills its 64-byte slot exactly (4 behind a
/// 32-byte vector header), so its one-past-the-end pointer is its
/// neighbour's address.
const SLOT: usize = 64;
const FILL: usize = (SLOT - vector::OFF_DATA) / 8;
const _: () = assert!(vector::OFF_DATA + FILL * 8 == SLOT);

/// Allocate a `FILL`-double vector and its neighbour; return only the
/// one-past-the-end pointer of the first.
#[inline(never)]
fn alloc_with_end_pointer(c: &mut Core) -> usize {
    let x = c.alloc_vector(REALSXP, FILL).unwrap();
    unsafe {
        for i in 0..FILL {
            *(x.std_data() as *mut f64).add(i) = 1.5;
        }
    }
    let n = c.alloc_vector(REALSXP, FILL).unwrap();
    assert_eq!(n.addr(), x.addr() + SLOT, "adjacent slots");
    std::hint::black_box(n);
    unsafe { x.std_data() as usize + FILL * 8 }
}

#[cfg(not(robigo_no_c))]
#[test]
fn one_past_the_end_keeps_the_object() {
    let mut c = core();
    c.set_torture(false);
    let end = alloc_with_end_pointer(&mut c);
    // poison freed slots so a wrongly freed object is visible
    c.set_torture(true);
    collect_holding(&mut c, &[end]);
    collect_holding(&mut c, &[end]);
    assert_eq!(unsafe { *((end - 8) as *const f64) }, 1.5, "only a one-past-the-end pointer referenced it");
    c.set_torture(false);
}

/// As [`alloc_with_end_pointer`], then shorten the vector in place
/// (`SETLENGTH`, optionally growable as `SET_GROWABLE_BIT` makes it): C
/// keeps the end of the buffer it allocated, not of the length.
#[inline(never)]
fn alloc_shortened_with_end_pointer(c: &mut Core, growable: bool) -> usize {
    let x = c.alloc_vector(REALSXP, FILL).unwrap();
    unsafe {
        for i in 0..FILL {
            *(x.std_data() as *mut f64).add(i) = 1.5;
        }
        // (in place, through the heap: its cells may change, Block::cells)
        c.recharge(x, |x| {
            x.set_truelen(FILL as isize);
            if growable {
                x.set_gp(x.gp() | gp::vector::GROWABLE);
            }
            x.set_std_len(2);
        });
    }
    let n = c.alloc_vector(REALSXP, FILL).unwrap();
    assert_eq!(n.addr(), x.addr() + SLOT, "adjacent slots");
    std::hint::black_box(n);
    unsafe { x.std_data() as usize + FILL * 8 }
}

#[cfg(not(robigo_no_c))]
#[test]
fn the_end_of_a_shortened_vector_keeps_it() {
    for growable in [false, true] {
        let mut c = core();
        c.set_torture(false);
        let end = alloc_shortened_with_end_pointer(&mut c, growable);
        c.set_torture(true);
        collect_holding(&mut c, &[end]);
        collect_holding(&mut c, &[end]);
        assert!(c.resolve(end - SLOT).is_some(), "growable {growable}: only the buffer's end pointer referenced it");
        assert_eq!(unsafe { *((end - 8) as *const f64) }, 1.5, "growable {growable}");
        c.set_torture(false);
    }
}

/// The doubles that end a large vector exactly at its two-block chunk's
/// end: the chunk's header (`DATA_OFF`), the vector header and 16,246
/// doubles today make 131,072 bytes.
const LARGE_FILL: usize = (2 * robigo_heap::BLOCK - robigo_heap::DATA_OFF - vector::OFF_DATA) / 8;
const _: () = assert!(robigo_heap::DATA_OFF + vector::OFF_DATA + LARGE_FILL * 8 == 2 * robigo_heap::BLOCK);

/// A shortened large vector whose data ends exactly at its chunk's end; its
/// end pointer.
#[inline(never)]
fn alloc_large_ending_at_its_chunk(c: &mut Core) -> usize {
    let x = c.alloc_vector(REALSXP, LARGE_FILL).unwrap();
    unsafe {
        *(x.std_data() as *mut f64).add(LARGE_FILL - 1) = 1.5;
        // (in place, through the heap: its cells change)
        c.recharge(x, |x| {
            x.set_truelen(LARGE_FILL as isize);
            x.set_std_len(2);
        });
        x.std_data() as usize + LARGE_FILL * 8
    }
}

#[cfg(not(robigo_no_c))]
#[test]
fn the_end_of_the_highest_chunk_keeps_its_vector() {
    if !cfg!(all(target_os = "linux", target_pointer_width = "64")) {
        eprintln!(
            "skipped: placing a heap chunk above the others needs Linux's MAP_FIXED_NOREPLACE and a 64-bit address space"
        );
        return;
    }
    let mut c = core();
    c.set_torture(false);
    // the vector's chunk above every other chunk of this heap, however
    // earlier tests left the allocator: mapped at a free address 1 GiB
    // and more above the heap's top
    let mut end = 0;
    for k in 1..=16 {
        PLACE_CHUNK_AT.set((c.heap_bounds().1 + (k << 30)) & !0xffff);
        end = alloc_large_ending_at_its_chunk(&mut c);
        PLACE_CHUNK_AT.set(0);
        if end == c.heap_bounds().1 {
            break;
        }
    }
    assert_eq!(end % 65536, 0);
    assert_eq!(end, c.heap_bounds().1, "precondition: a vector's data ends at the heap's highest address");
    collect_holding(&mut c, &[end]);
    assert!(c.resolve(end - 1).is_some(), "only the end pointer at the heap's top referenced it");
    assert_eq!(unsafe { *((end - 8) as *const f64) }, 1.5);
}

/// Allocate an external pointer and its neighbour; return the neighbour
/// (whose address is one past the pointer's slot) and the pointer's
/// address in a form the scan cannot read.
#[inline(never)]
fn alloc_with_neighbour(c: &mut Core) -> (Sexp, usize) {
    let nil = c.nil();
    let x = unsafe { c.alloc_node(EXTPTRSXP, Sexp::NULL, nil, nil) }.unwrap();
    let n = node(c, nil, nil);
    assert_eq!(n.addr(), x.addr() + node::size(EXTPTRSXP), "adjacent slots");
    (n, !x.addr())
}

#[cfg(not(robigo_no_c))]
#[test]
fn a_pointer_to_the_next_object_does_not_keep_a_node() {
    let mut c = core();
    // the two allocations must be adjacent: no collection between them
    c.set_torture(false);
    let (n, hidden) = alloc_with_neighbour(&mut c);
    // the C word is `n`, the word one past the pointer's slot: a node has
    // no data a C loop runs to the end of, so the word is `n`'s alone
    collect_holding(&mut c, &[n.addr()]);
    assert!(c.resolve(n.addr()).is_some(), "the neighbour is referenced");
    assert!(c.resolve(!hidden).is_none(), "the external pointer is garbage");
}

// ---- heap layout and sweeping ---------------------------------------------

#[test]
fn dead_chars_leave_the_cache() {
    let base = baseline_live();
    let mut c = core();
    let cached = c.char_cache_len();
    for i in 0..50_000 {
        c.mk_char(format!("s{i}").as_bytes(), 0).unwrap();
    }
    gc(&mut c, &mut ());
    assert_eq!(c.stats.live_objects, base, "every new string died");
    assert_eq!(c.char_cache_len(), cached);
    // a fresh string gets a fresh object
    let a = c.mk_char(b"s123", 0).unwrap();
    unsafe { assert_eq!(a.char_bytes(), b"s123") };
}

/// `release` pairs with one `preserve` of its own object, the most recent:
/// an object preserved twice stays a root until both end, and a release
/// of another object, or of one never preserved, ends no other entry
/// (`Core::release`'s contract relies on this pairing).
#[test]
fn release_ends_one_preservation_of_its_own_object() {
    let mut c = core();
    c.set_torture(false);
    let a = c.alloc_vector(REALSXP, 4).unwrap();
    let b = c.alloc_vector(REALSXP, 4).unwrap();
    let never = c.alloc_vector(REALSXP, 4).unwrap();
    let (aa, ba, na) = (a.addr(), b.addr(), never.addr());
    // SAFETY: live objects of this heap, preserved by this test.
    unsafe {
        c.preserve(a);
        c.preserve(b);
        c.preserve(a);
    }
    // SAFETY: `never` is live and was never preserved: nothing happens.
    unsafe { c.release(never) };
    // SAFETY: one of the test's two preservations of `a`.
    unsafe { c.release(a) };
    gc(&mut c, &mut ());
    assert_eq!(c.resolve(aa), Some(a), "a's other preservation keeps it");
    assert_eq!(c.resolve(ba), Some(b), "b's entry is untouched");
    assert_ne!(c.resolve(na), Some(never), "an object never preserved is collected");
    // SAFETY: the test's last preservation of `a`, and its one of `b`.
    unsafe {
        c.release(a);
        c.release(b);
    }
    gc(&mut c, &mut ());
    assert_ne!(c.resolve(aa), Some(a), "both of a's preservations ended");
    assert_ne!(c.resolve(ba), Some(b));
}

#[test]
fn preserve_and_release() {
    let mut c = core();
    let x = c.alloc_vector(REALSXP, 4).unwrap();
    let addr = x.addr();
    unsafe {
        c.preserve(x);
    }
    for _ in 0..3 {
        gc(&mut c, &mut ());
    }
    assert_eq!(c.resolve(addr), Some(x));
    // SAFETY: `x` is the object preserved above, still live.
    unsafe { c.release(x) };
    gc(&mut c, &mut ());
    assert!(c.resolve(addr).is_none());
}

static RELEASED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
unsafe extern "C" fn count_release(owner: usize) {
    RELEASED.fetch_add(owner, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn extdata_release_runs_once_dead() {
    let mut c = core();
    let mut buf = vec![1.5f64, 2.5];
    // SAFETY: `buf` outlives these objects and count_release never reads it.
    let live = unsafe { c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 1000, Some(count_release)) }.unwrap();
    for _ in 0..10 {
        unsafe {
            c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 1, Some(count_release)).unwrap();
        }
    }
    let mut roots = vec![live];
    for _ in 0..3 {
        gc(&mut c, &mut roots);
    }
    // release callbacks wait for a safe point
    assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 0);
    for (f, h) in c.take_releases() {
        unsafe { f(h) };
    }
    assert_eq!(RELEASED.load(std::sync::atomic::Ordering::SeqCst), 10, "every dead extdata released, the live one not");
    unsafe {
        assert!(live.has_flag(flags::EXTDATA));
        assert_eq!(*(live.std_data() as *const f64).add(1), 2.5);
    }
    // the heap's end releases the live one, once
    drop(c);
    assert_eq!(
        RELEASED.load(std::sync::atomic::Ordering::SeqCst),
        1010,
        "the live extdata released when the heap ends"
    );
}

#[test]
fn layout_is_compact() {
    // docs/core.md §2: the layout is robigo's; robigo's headers map
    // GNU R's macros onto it
    let mut c = core();
    let v = c.alloc_vector(INTSXP, 1).unwrap();
    let nil = c.nil();
    let n = node(&mut c, v, nil);
    unsafe {
        assert_eq!(*v.as_ptr().add(header::OFF_TYPE), INTSXP, "type");
        assert_eq!(*(v.as_ptr().add(vector::OFF_LEN) as *const isize), 1, "length");
        assert_eq!(v.std_data() as usize - v.addr(), vector::OFF_DATA, "payload");
        assert_eq!(*(n.as_ptr().add(node::OFF_CAR) as *const usize), v.addr(), "CAR");
        assert_eq!(*(n.as_ptr().add(node::OFF_CDR) as *const usize), c.nil().addr(), "CDR");
        assert_eq!(*(n.as_ptr().add(header::OFF_ATTRIB) as *const usize), c.nil().addr(), "ATTRIB");
        n.set_gp(0xABCD);
        assert_eq!(*(n.as_ptr().add(header::OFF_GP) as *const u16), 0xABCD, "gp");
        assert!(n.tracks_refs());
        let ch = c.mk_char(b"x", 0).unwrap();
        let bytes = ch.as_ptr().add(layout::charsxp::OFF_DATA) as *const std::ffi::c_char;
        assert_eq!(std::ffi::CStr::from_ptr(bytes).to_bytes(), b"x");
    }
}

/// An immortal node's fields are traced once stored into. (Symbols take no
/// stores: their values and INTERNALs are rtcore's per-isolate tables.)
#[test]
fn immortal_node_fields_are_traced() {
    let mut c = core();
    let nil = c.nil();
    let s = node(&mut c, nil, nil);
    unsafe { c.make_immortal(s) };
    let v = c.alloc_vector(REALSXP, 3).unwrap();
    let addr = v.addr();
    unsafe { s.set_cdr(v) };
    for _ in 0..3 {
        gc(&mut c, &mut ());
    }
    for i in 0..100_000 {
        let x = c.alloc_vector(REALSXP, 3).unwrap();
        unsafe { *(x.std_data() as *mut f64) = i as f64 };
    }
    unsafe { assert_eq!(s.cdr().addr(), addr) };
    assert!(c.resolve(addr).is_some());
}

/// A registered weak reference (key, value nil, finalizer).
fn weak(c: &mut Core, key: Sexp, fin: Sexp) -> Sexp {
    let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
    unsafe {
        let data = w.std_data() as *mut Sexp;
        *data = key;
        *data.add(2) = fin;
        c.register_weak_ref(w);
    }
    w
}

#[test]
fn weak_refs_queue_finalizers_of_dead_keys() {
    let mut c = core();
    let key_live = c.alloc_vector(INTSXP, 1).unwrap();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let w1 = weak(&mut c, key_live, fin);
    let dead_key = c.alloc_vector(INTSXP, 1).unwrap();
    let w2 = weak(&mut c, dead_key, fin);
    let mut roots = vec![key_live, w1];
    gc(&mut c, &mut roots);
    assert_eq!(c.pop_finalizable(), Some(w2), "only the dead key's reference is ready");
    assert!(c.pop_finalizable().is_none());
    unsafe {
        assert_eq!(*(w2.std_data() as *const Sexp), dead_key, "key kept for the finalizer");
        assert!(w2.gp() & gp::weakref::READY_TO_FINALIZE != 0);
    }
    assert_eq!(c.weak_refs(), &[w1]);
}

#[test]
fn finalizers_participate_in_the_weak_reference_fixed_point() {
    let mut c = core();
    let key = c.alloc_vector(INTSXP, 1).unwrap();
    let finalizer = c.alloc_vector(VECSXP, 1).unwrap();
    let other_key = c.alloc_vector(INTSXP, 1).unwrap();
    let other_fin = c.alloc_vector(RAWSXP, 8).unwrap();
    // only the first reference's finalizer reaches the second one's key
    unsafe { *(finalizer.std_data() as *mut Sexp) = other_key };
    let first = weak(&mut c, key, finalizer);
    let second = weak(&mut c, other_key, other_fin);
    gc(&mut c, &mut vec![key]);
    assert!(c.pop_finalizable().is_none());
    assert_eq!(c.weak_refs().len(), 2);
    gc(&mut c, &mut ());
    assert_eq!(c.pop_finalizable(), Some(second));
    assert_eq!(c.pop_finalizable(), Some(first));
    assert!(c.pop_finalizable().is_none());
}

#[test]
fn manually_finalized_weak_reference_is_removed_even_with_nil_key() {
    let mut c = core();
    let nil = c.nil();
    let w = weak(&mut c, nil, nil);
    unsafe {
        w.set_gp(w.gp() | gp::weakref::READY_TO_FINALIZE);
    }
    gc(&mut c, &mut ());
    // ready, it stays in R_weak_refs until its finalizer is about to run
    assert_eq!(c.weak_refs(), &[w]);
    assert_eq!(c.pop_finalizable(), Some(w));
    assert!(c.weak_refs().is_empty());
    assert!(c.pop_finalizable().is_none());
}

/// GNU R's singly-linked weak list can lose a reference registered during a
/// finalizer batch when a later ready entry is removed at the head
/// (memory.c:RunFinalizers' `last == R_NilValue` branch overwrites
/// R_weak_refs). robigo keeps it and runs it on the next round: losing a
/// resource finalizer is not a behaviour worth reproducing.
#[test]
fn a_reference_registered_during_a_finalizer_batch_waits_for_the_next_round() {
    let mut c = core();
    let key = c.alloc_vector(INTSXP, 1).unwrap();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let first = weak(&mut c, key, fin);
    gc(&mut c, &mut ());
    assert_eq!(c.pop_finalizable(), Some(first));
    // A finalizer registers another key while the batch is running.
    let later_key = c.alloc_vector(INTSXP, 1).unwrap();
    let later = weak(&mut c, later_key, fin);
    assert_eq!(c.weak_refs(), &[later], "the new reference is not lost");
    // Its key dies: the next collection queues it.
    gc(&mut c, &mut ());
    assert_eq!(c.pop_finalizable(), Some(later));
    assert!(c.pop_finalizable().is_none());
}

/// GNU R's RunFinalizers walks R_weak_refs once, newest first: of two
/// references readied by two collections, a pass takes the newer first,
/// whichever was readied first (tests/rt/builtins/finalizer-order-batches.R).
#[test]
fn a_pass_takes_the_newer_of_two_batches_first() {
    let mut c = core();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let keys: Vec<Sexp> = (0..3).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
    let w: Vec<Sexp> = keys.iter().map(|&k| weak(&mut c, k, fin)).collect();
    gc(&mut c, &mut vec![keys[1], keys[2]]); // readies w[0]
    gc(&mut c, &mut vec![keys[1]]); // readies w[2]
    assert!(c.finalizers_pending());
    let (a, at) = c.pop_finalizable_before(usize::MAX).unwrap();
    assert_eq!(a, w[2], "the newer batch first");
    let (b, _) = c.pop_finalizable_before(at).unwrap();
    assert_eq!(b, w[0]);
    assert!(c.pop_finalizable_before(usize::MAX).is_none());
}

/// A reference readied during a pass, newer than the one the pass took
/// last, waits for the next pass; and the pending flag is
/// `R_finalizers_pending`'s: set by a collection that leaves one ready,
/// cleared when a pass ends.
#[test]
fn a_reference_readied_above_the_walk_waits_for_the_next_pass() {
    let mut c = core();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let keys: Vec<Sexp> = (0..3).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
    let w: Vec<Sexp> = keys.iter().map(|&k| weak(&mut c, k, fin)).collect();
    gc(&mut c, &mut vec![keys[0], keys[2]]); // readies w[1]
    let (a, at) = c.pop_finalizable_before(usize::MAX).unwrap();
    assert_eq!(a, w[1]);
    // its finalizer collects: w[0] (older) and w[2] (newer) get ready
    gc(&mut c, &mut ());
    let (b, at) = c.pop_finalizable_before(at).unwrap();
    assert_eq!(b, w[0], "an older one runs in this pass");
    assert!(c.pop_finalizable_before(at).is_none(), "the newer one waits");
    c.end_finalizer_pass();
    assert!(!c.finalizers_pending(), "until a collection finds it ready");
    gc(&mut c, &mut ());
    assert!(c.finalizers_pending());
    assert_eq!(c.pop_finalizable_before(usize::MAX).map(|p| p.0), Some(w[2]));
}

/// A ready reference's fields are not roots before the classification, as
/// in GNU R (memory.c:RunGenCollect keeps every reference's fields after
/// CheckFinalizers): a key that only a ready reference's finalizer
/// reaches is dead for its own reference.
#[test]
fn a_ready_references_finalizer_does_not_keep_another_key_live() {
    let mut c = core();
    let k1 = c.alloc_vector(INTSXP, 1).unwrap();
    let k2 = c.alloc_vector(INTSXP, 1).unwrap();
    let f1 = c.alloc_vector(VECSXP, 1).unwrap();
    let f2 = c.alloc_vector(RAWSXP, 8).unwrap();
    unsafe { *(f1.std_data() as *mut Sexp) = k2 };
    let w1 = weak(&mut c, k1, f1);
    let w2 = weak(&mut c, k2, f2);
    gc(&mut c, &mut vec![k2]); // readies w1 (not run)
    assert_eq!(c.pending_finalizer_count(), 1);
    gc(&mut c, &mut ()); // k2 only through w1's finalizer
    assert_eq!(c.pending_finalizer_count(), 2, "w2 is ready too");
    assert_eq!(c.pop_finalizable(), Some(w2));
    assert_eq!(c.pop_finalizable(), Some(w1));
    unsafe { assert_eq!(*(f1.std_data() as *const Sexp), k2, "and its key was kept for the finalizer") };
}

#[test]
fn all_finalizers_of_a_dead_key_are_queued_in_the_same_collection() {
    let mut c = core();
    let key = c.alloc_vector(INTSXP, 1).unwrap();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let first = weak(&mut c, key, fin);
    let second = weak(&mut c, key, fin);
    gc(&mut c, &mut ());
    assert_eq!(c.pop_finalizable(), Some(second));
    assert_eq!(c.pop_finalizable(), Some(first));
    assert!(c.pop_finalizable().is_none());
}

#[test]
fn exit_finalizers_queue_in_weak_reference_list_order() {
    let mut c = core();
    let first_key = c.alloc_vector(INTSXP, 1).unwrap();
    let second_key = c.alloc_vector(INTSXP, 1).unwrap();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let first = weak(&mut c, first_key, fin);
    let second = weak(&mut c, second_key, fin);
    unsafe {
        second.set_gp(second.gp() | gp::weakref::FINALIZE_ON_EXIT);
    }
    c.queue_exit_finalizers();
    // only the onexit reference is ready; both stay in the list until a
    // finalizer is about to run, and a pass is due
    assert_eq!(c.weak_refs(), &[first, second]);
    assert_eq!(c.pending_finalizer_count(), 1);
    assert!(c.finalizers_pending());
    assert_eq!(c.pop_finalizable(), Some(second));
    assert_eq!(c.weak_refs(), &[first]);
    assert!(c.pop_finalizable().is_none());
    // the live key is not queued by a later collection
    gc(&mut c, &mut vec![first_key]);
    assert!(c.pop_finalizable().is_none());
}

#[test]
fn medium_vectors_share_blocks() {
    // 10,000 live 1000-double vectors (8 KiB of payload each): before the
    // medium classes each took a 64 KiB chunk (655 MB reserved)
    let mut c = core();
    let keep = c.alloc_vector(VECSXP, 10_000).unwrap();
    let mut roots = vec![keep];
    // a safepoint after each: under ROBIGO_GCTORTURE that collects every
    // time, which checks that collections do not abandon a block's space
    for i in 0..10_000 {
        let v = c.alloc_vector(REALSXP, 1000).unwrap();
        unsafe { *(keep.std_data() as *mut Sexp).add(i) = v };
        safepoint(&mut c, &mut roots);
    }
    let reserved = c.heap_reserved();
    eprintln!("reserved for 10k x 8 KiB vectors: {} MB", reserved >> 20);
    assert!(reserved < 120 << 20, "{reserved}");
}

fn private_dirty_kb() -> usize {
    let s = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    s.lines()
        .find(|l| l.starts_with("Private_Dirty:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

#[cfg(not(robigo_no_c))]
/// Lead requirement A.1 (docs/core.md §10): a forked child that collects
/// must not copy the parent's live heap. Prints the child's private dirty
/// memory after one collection over a ~200 MB live heap.
#[test]
fn collecting_in_a_forked_child_does_not_copy_the_heap() {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: Private_Dirty needs Linux's smaps_rollup");
        return;
    }
    let mut c = core();
    // a measurement over a large live heap: no collection per allocation
    c.set_torture(false);
    let n = 400_000;
    let keep = c.alloc_vector(VECSXP, n).unwrap();
    let mut roots = vec![keep];
    for i in 0..n {
        // 512-byte payloads: ~200 MB live
        let v = c.alloc_vector(REALSXP, 64).unwrap();
        unsafe { *(keep.std_data() as *mut Sexp).add(i) = v };
    }
    gc(&mut c, &mut roots);
    let live_mb = c.heap_reserved() >> 20;
    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe failed");
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        let before = private_dirty_kb();
        gc(&mut c, &mut roots);
        let after = private_dirty_kb();
        let d = (after.saturating_sub(before)) as u64;
        unsafe {
            libc::write(fds[1], &d as *const u64 as *const libc::c_void, 8);
            libc::_exit(0);
        }
    }
    // drop the write end, or read() below never sees EOF if the child dies
    unsafe { libc::close(fds[1]) };
    let mut buf = [0u8; 8];
    let mut got = 0;
    while got < buf.len() {
        // a child that hangs after fork (e.g. on a lock another test thread
        // held) fails the test instead of hanging the run
        let mut pfd = libc::pollfd { fd: fds[0], events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut pfd, 1, 120_000) } != 1 {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
            panic!("the forked child hung after fork");
        }
        let n = unsafe { libc::read(fds[0], buf[got..].as_mut_ptr().cast(), buf.len() - got) };
        assert!(n > 0, "the child died before reporting its measurement");
        got += n as usize;
    }
    let d = u64::from_ne_bytes(buf);
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "the forked child failed");
    eprintln!("live heap {live_mb} MB; child's private dirty growth after one collection: {} MB", d >> 10);
    assert!(
        (d >> 10) * 4 < live_mb as u64,
        "a collection in a forked child copied {} MB of a {live_mb} MB heap",
        d >> 10
    );
}

#[test]
fn collections_do_not_abandon_bump_space() {
    let mut c = core();
    let keep = c.alloc_vector(VECSXP, 2_000).unwrap();
    let mut roots = vec![keep];
    for i in 0..2_000 {
        let v = c.alloc_vector(REALSXP, 1000).unwrap();
        unsafe { *(keep.std_data() as *mut Sexp).add(i) = v };
        // a collection after every allocation: each stranded the rest of
        // the current block before the fix (2,000 blocks)
        gc(&mut c, &mut roots);
    }
    let blocks = c.heap_reserved() / (64 << 10);
    assert!(blocks < 400, "{blocks} blocks for 2,000 x 8 KiB live vectors (8 per block)");
}

/// A large object's mark word lives in its chunk's header. The chunk comes
/// from `malloc`, so if the word started out containing the next collection's
/// epoch the object would look marked already and its children would not
/// be traced.
#[test]
fn a_large_object_starts_unmarked_whatever_its_chunk_held() {
    let mut c = core();
    c.set_torture(false);
    let next_epoch = c.stats.collections + 1;
    CHUNK_WORD.with(|w| w.set(next_epoch));
    let big = c.alloc_vector(VECSXP, 100_000).unwrap();
    CHUNK_WORD.with(|w| w.set(0));
    let child = c.alloc_vector(INTSXP, 1).unwrap();
    unsafe { *(big.std_data() as *mut Sexp) = child };
    gc(&mut c, &mut vec![big]);
    assert_eq!(c.stats.collections, next_epoch);
    assert!(c.resolve(child.addr()).is_some(), "the large vector's child was swept");
}

#[test]
#[should_panic(expected = "not a vector type")]
fn alloc_vector_rejects_a_non_vector_type() {
    let _ = core().alloc_vector(LISTSXP, 5);
}

#[test]
#[should_panic(expected = "not a vector type")]
fn a_long_vector_of_a_non_vector_type_is_rejected_too() {
    let _ = core().alloc_vector(ENVSXP, 1000);
}

#[test]
#[should_panic(expected = "not a vector type")]
fn alloc_rooted_rejects_a_non_vector_type() {
    let _ = unsafe { core().alloc_rooted(ENVSXP, 1000, &mut ()) };
}

#[cfg(not(robigo_no_c))]
/// A C++ `throw` is `_Unwind_RaiseException`, and `__cxa_throw` calls
/// `std::terminate` when that returns. It returns end-of-stack only if phase
/// 1 stops at the shim; otherwise it finds a handler above the shim
/// (libtest's `catch_unwind` here, a package's `catch` in real life) and
/// phase 2 takes the exception through Rust frames.
///
/// AArch64's libgcc with GCC bug 114843 returns its argument there instead
/// of the code: the epilogue reloads x0, saved for `__builtin_eh_return`,
/// over it (Debian trixie's libgcc-s1 14.2.0-19 for arm64, disassembled:
/// `mov w0, w2` at 0x17618, then `ldp x0, x1, [sp, #0x10]`). The raise then
/// returns the exception's address, truncated to an `int`, and the test
/// checks the reason libgcc ends phase 1 with end-of-stack instead: the
/// shim has no FDE. Any other code is checked as everywhere, so a fixed
/// libgcc takes the plain branch; the aarch64 branch can go once the
/// runners' libgcc carries the fix.
#[cfg(target_os = "linux")]
#[test]
fn a_foreign_exception_stops_at_the_c_shim() {
    use std::ffi::c_int;
    const URC_END_OF_STACK: c_int = 5;

    #[repr(C, align(16))]
    struct UnwindException {
        class: u64,
        cleanup: usize,
        private: [u64; 6],
    }
    unsafe extern "C-unwind" {
        fn _Unwind_RaiseException(e: *mut UnwindException) -> c_int;
    }
    /// What the raise returned, and the exception's address.
    struct Raised {
        code: c_int,
        exception: usize,
    }
    /// A package callback that throws: reports what the raise returned.
    unsafe extern "C-unwind" fn throw(result: *mut Raised) {
        let mut e = UnwindException { class: u64::from_be_bytes(*b"robigoT\0"), cleanup: 0, private: [0; 6] };
        // SAFETY: `e` is a well-formed exception object that outlives the
        // call, and `result` is the caller's local.
        unsafe { *result = Raised { code: _Unwind_RaiseException(&mut e), exception: (&raw mut e).addr() } };
    }

    let mut raised = Raised { code: -1, exception: 0 };
    let mut args = [std::ptr::null_mut::<c_void>(); 65];
    args[0] = (&raw mut raised).cast();
    let mut out = std::ptr::null_mut();
    let thrower = throw as unsafe extern "C-unwind" fn(*mut Raised);
    // SAFETY: `throw` reads one argument of the 65 and returns nothing, so
    // `out` receives a meaningless word that is never read.
    let mut jb = robigo_heap::unwind::JmpBuf::UNSET;
    let unwound = unsafe {
        robigo_heap::unwind::robigo_heap_try_call65(
            &mut jb,
            thrower as *const c_void,
            args.as_mut_ptr(),
            &mut out,
            std::ptr::null_mut(),
            0,
            65,
        )
    };
    assert_eq!(unwound, 0, "the callback returned");
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    if cfg!(target_arch = "aarch64") && raised.code == raised.exception as c_int {
        unsafe extern "C" {
            fn _Unwind_Find_FDE(pc: *const c_void, bases: *mut [usize; 3]) -> *const c_void;
        }
        let shim = robigo_heap::unwind::robigo_heap_try_call65 as *const c_void;
        let mut bases = [0usize; 3];
        // SAFETY: libgcc's lookup reads its own FDE tables and writes the
        // three words of `bases`; a pc inside the shim's body.
        let fde = unsafe { _Unwind_Find_FDE(shim.wrapping_byte_add(4), &mut bases) };
        assert!(fde.is_null(), "the shim has unwind tables");
    } else {
        assert_eq!(raised.code, URC_END_OF_STACK);
    }
}

/// Free slots have no start bit, so a sweep that walks the bitmap cannot
/// see the ones it left on the free list earlier.
#[test]
fn a_sweep_keeps_the_free_slots_of_earlier_sweeps() {
    // 32 + 124 * 8 = 1024 bytes: 62 slots to a block
    const LEN: usize = 124;
    const SLOTS: usize = 62;
    let mut c = core();
    c.set_torture(false);
    let keep = c.alloc_vector(VECSXP, SLOTS).unwrap();
    let mut roots = vec![keep];
    let slots = unsafe { keep.std_data() as *mut Sexp };
    for i in 0..SLOTS {
        let v = c.alloc_vector(REALSXP, LEN).unwrap();
        unsafe { *slots.add(i) = v };
    }
    let mut freed = std::collections::HashSet::new();
    let mut drop_slot = |c: &mut Core, i: usize| unsafe {
        freed.insert((*slots.add(i)).addr());
        *slots.add(i) = c.nil();
    };
    let block = |x: usize| x & !0xFFFF;
    assert!((0..SLOTS).all(|i| unsafe { block((*slots.add(i)).addr()) == block((*slots).addr()) }));
    for i in (0..SLOTS).step_by(2) {
        drop_slot(&mut c, i);
    }
    gc(&mut c, &mut roots);
    // one more death: this sweep walks the block
    drop_slot(&mut c, 1);
    gc(&mut c, &mut roots);
    for _ in 0..freed.len() {
        let x = c.alloc_vector(REALSXP, LEN).unwrap();
        assert!(freed.remove(&x.addr()), "{} free slots were lost", freed.len());
    }
}

/// An immortal CHARSXP is counted once by `immortal_chars`; a store into it
/// must not count it again as marked, or the sum can equal the table's size
/// with a dead entry in it, and the prune is skipped.
#[test]
fn a_store_into_an_immortal_char_does_not_hide_dead_cache_entries() {
    let mut c = core();
    c.set_torture(false);
    // a cached CHARSXP of this heap made immortal (R_BlankString is the
    // process's, and takes no store)
    let kept = c.mk_char(b"kept", 0).unwrap();
    unsafe { c.make_immortal(kept) };
    // the barrier fires on the header alone; the slot is a local, as no
    // CHARSXP field is a traced one
    let mut slot = c.nil();
    unsafe { kept.store(&mut slot, c.nil()) };
    let before = c.char_cache_len();
    c.mk_char(b"soon dead", 0).unwrap();
    assert_eq!(c.char_cache_len(), before + 1);
    gc(&mut c, &mut ());
    assert_eq!(c.char_cache_len(), before, "a dead CHARSXP stayed in the cache");
}

/// A symbol's 4th word holds its id, dense in the order the heap made its
/// symbols (R_UnboundValue 0, R_MissingArg 1, then installs and markers),
/// and GNU R's
/// `R_Newhashpjw` of its name, which install also leaves on the name
/// (HASHASH, HASHVALUE in TRUELENGTH).
#[test]
fn symbols_carry_an_id_and_gnu_rs_hash() {
    let mut c = core();
    unsafe {
        assert_eq!(c.unbound().sym_id(), 0);
        assert_eq!(c.missing_arg().sym_id(), 1);
        let n0 = c.symbol_count();
        let marker = c.new_marker_symbol().unwrap();
        assert!(marker.sym_id() > 1, "a marker takes an id of its own");
        assert_eq!(c.symbol_count(), n0, "a marker is not installed");
        assert_eq!(c.printname(marker), c.blank_string());
        // (ids are the process's: names no other test installs)
        let x = c.install(b"id_test_x").unwrap();
        let y = c.install(b"id_test_y").unwrap();
        assert!(x.sym_id() > marker.sym_id(), "ids follow the order the arena made them in");
        assert!(y.sym_id() > x.sym_id());
        assert_eq!(c.install(b"id_test_x").unwrap().sym_id(), x.sym_id(), "an installed symbol keeps its id");
        let x = c.install(b"x").unwrap();
        // R_Newhashpjw("x") = 'x'; "foo" folds no nibble; a long name folds
        assert_eq!(x.sym_hash(), b'x' as u32);
        assert_eq!(robigo_heap::sym_hash(b"foo"), ((b'f' as u32) << 8) + ((b'o' as u32) << 4) + b'o' as u32);
        let long = c.install(b"a_rather_long_variable_name").unwrap();
        assert_eq!(long.sym_hash(), robigo_heap::sym_hash(b"a_rather_long_variable_name"));
        assert!(long.sym_hash() < 1 << 28);
        let name = c.printname(long);
        assert_eq!(name.truelen(), long.sym_hash() as isize, "HASHVALUE on the PRINTNAME");
        assert_ne!(name.gp() & robigo_heap::gp::charsxp::HASHASH, 0, "HASHASH on the PRINTNAME");
        // the name is still found in the CHARSXP cache under its marks
        assert_eq!(c.mk_char(b"a_rather_long_variable_name", 0).unwrap(), name);
    }
    // C's char is signed on x86-64: bytes >= 0x80 enter negative
    #[cfg(target_arch = "x86_64")]
    assert_eq!(robigo_heap::sym_hash("\u{e9}".as_bytes()), 0x0fff_f229);
}

/// A node's 4th word starts as R_NilValue and is traced, and environments
/// keep ENCLOS at their fixed offset (council item 20).
#[test]
fn nodes_have_a_traced_fourth_word() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let n = node(&mut c, nil, nil);
    let mut roots = vec![n];
    unsafe {
        assert_eq!(n.aux(), c.nil());
        assert_eq!(*(n.as_ptr().add(node::OFF_AUX) as *const usize), c.nil().addr(), "aux");
        assert_eq!(c.nil().aux(), c.nil(), "R_NilValue's 4th word is itself");
    }
    assert_eq!(layout::sym::OFF_ID, node::OFF_AUX, "a symbol's id and hash are its 4th word");
    let v = c.alloc_vector(REALSXP, 3).unwrap();
    let addr = v.addr();
    unsafe { n.set_aux(v) };
    unsafe { assert_eq!(v.refcnt(), 1, "the store counts the reference") };
    for _ in 0..3 {
        gc(&mut c, &mut roots);
    }
    for _ in 0..10_000 {
        c.alloc_vector(REALSXP, 3).unwrap();
    }
    unsafe { assert_eq!(n.aux().addr(), addr, "the 4th word keeps its object alive") };

    let parent = unsafe { c.alloc_node(ENVSXP, nil, nil, nil) }.unwrap();
    let e = unsafe { c.alloc_node(ENVSXP, nil, nil, nil) }.unwrap();
    unsafe {
        robigo_heap::env::set_enclos(e, parent);
        assert_eq!(*(e.as_ptr().add(layout::env::OFF_ENCLOS) as *const usize), parent.addr(), "ENCLOS");
        assert_eq!(robigo_heap::env::enclos(e), parent);
        assert_eq!(robigo_heap::env::frame(e), c.nil());
        assert_eq!(robigo_heap::env::hashtab(e), c.nil());
    }
}

/// The store barrier logs an immortal object once (its BARRIER bit goes)
/// and keeps what was stored alive, for a small node and for an immortal
/// large vector, whose chunk header carries the remembered set too.
#[test]
fn the_store_barrier_logs_immortals_once() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let s = node(&mut c, nil, nil);
    unsafe {
        c.make_immortal(s);
        assert!(s.has_flag(flags::BARRIER), "an immortal waits for its first store");
    }
    let big = c.alloc_vector(VECSXP, 100_000).unwrap();
    unsafe { c.make_immortal(big) };
    let fresh = c.alloc_vector(INTSXP, 2).unwrap();
    unsafe {
        assert!(!fresh.has_flag(flags::BARRIER), "a mortal object takes the fast path");
    }
    let v1 = c.alloc_vector(REALSXP, 1).unwrap();
    let v2 = c.alloc_vector(REALSXP, 2).unwrap();
    let (a1, a2) = (v1.addr(), v2.addr());
    unsafe {
        s.set_cdr(v1);
        assert!(!s.has_flag(flags::BARRIER), "logged");
        big.set_elt(99_999, v2);
        assert!(!big.has_flag(flags::BARRIER), "logged");
        // a second store needs no second entry
        s.set_cdr(v1);
    }
    for _ in 0..3 {
        gc(&mut c, &mut ());
    }
    for _ in 0..10_000 {
        c.alloc_vector(REALSXP, 2).unwrap();
    }
    unsafe {
        assert_eq!(s.cdr().addr(), a1);
        assert_eq!((*(big.std_data() as *const Sexp).add(99_999)).addr(), a2);
        assert!(c.resolve(a1).is_some() && c.resolve(a2).is_some());
    }
}

#[cfg(not(robigo_no_c))]
/// The trampolines set the jump record they are given: a jump to it returns
/// 1 from that trampoline (the inner one of two nested), a normal return 0,
/// and the six-argument entry returns words, doubles and `Rcomplex`es.
#[test]
fn trampolines_and_jump() {
    use robigo_heap::unwind::{JmpBuf, Ret6, jump, robigo_heap_try_call6};
    use std::ptr::null_mut;
    /// (record, reached flag)
    type Jumps = (*mut JmpBuf, *mut bool);
    unsafe extern "C" fn nothing(_: *mut c_void) {}
    unsafe extern "C" fn jumps(d: *mut Jumps) {
        if std::hint::black_box(true) {
            // SAFETY: this frame contains nothing to drop, and the record is
            // the running trampoline's.
            unsafe { jump((*d).0) }
        }
        // SAFETY: the test's bool (never reached).
        unsafe { *(*d).1 = true }
    }
    unsafe extern "C" fn nested(outer: *mut JmpBuf) {
        let mut inner = JmpBuf::UNSET;
        let mut reached = false;
        let mut d: Jumps = (&mut inner, &mut reached);
        let a = [&raw mut d as usize, 0, 0, 0, 0, 0];
        // SAFETY: `jumps` takes one pointer; `inner` is this frame's record.
        let r = unsafe {
            robigo_heap_try_call6(&mut inner, jumps as *const c_void, a.as_ptr(), Ret6::Word, null_mut(), null_mut())
        };
        assert_eq!(r, 1);
        assert!(!reached);
        let _ = outer;
    }
    unsafe extern "C" fn add(a: usize, b: usize) -> usize {
        a + b
    }
    unsafe extern "C" fn half(a: usize, b: usize) -> f64 {
        (a + b) as f64 / 2.0
    }
    unsafe extern "C" fn cplx(a: usize, b: usize) -> robigo_heap::Rcomplex {
        robigo_heap::Rcomplex { r: a as f64, i: b as f64 }
    }
    let mut jb = JmpBuf::UNSET;
    // SAFETY: each callee takes at most six words and returns as `Ret6`
    // says; the records are this frame's and outlive the calls.
    unsafe {
        let a = [0usize; 6];
        assert_eq!(
            robigo_heap_try_call6(&mut jb, nothing as *const c_void, a.as_ptr(), Ret6::Word, null_mut(), null_mut()),
            0
        );
        let mut reached = false;
        let mut d: Jumps = (&mut jb, &mut reached);
        let a = [&raw mut d as usize, 0, 0, 0, 0, 0];
        assert_eq!(
            robigo_heap_try_call6(&mut jb, jumps as *const c_void, a.as_ptr(), Ret6::Word, null_mut(), null_mut()),
            1
        );
        assert!(!reached);
        // nested: the inner record catches, the outer call completes
        let a = [&raw mut jb as usize, 0, 0, 0, 0, 0];
        assert_eq!(
            robigo_heap_try_call6(&mut jb, nested as *const c_void, a.as_ptr(), Ret6::Word, null_mut(), null_mut()),
            0
        );
        // two word arguments of six, a word, a double, a complex back
        let a = [40usize, 3, 0, 0, 0, 0];
        let mut w = 0usize;
        assert_eq!(
            robigo_heap_try_call6(
                &mut jb,
                add as *const c_void,
                a.as_ptr(),
                Ret6::Word,
                (&raw mut w).cast(),
                null_mut()
            ),
            0
        );
        assert_eq!(w, 43);
        let mut d = 0.0f64;
        assert_eq!(
            robigo_heap_try_call6(
                &mut jb,
                half as *const c_void,
                a.as_ptr(),
                Ret6::Double,
                (&raw mut d).cast(),
                null_mut()
            ),
            0
        );
        assert_eq!(d, 21.5);
        let mut z = [0.0f64; 2];
        assert_eq!(
            robigo_heap_try_call6(
                &mut jb,
                cplx as *const c_void,
                a.as_ptr(),
                Ret6::Complex,
                (&raw mut z).cast(),
                null_mut()
            ),
            0
        );
        assert_eq!(z, [40.0, 3.0]);
    }
}

#[cfg(not(robigo_no_c))]
/// The Rust `JmpBuf` is the C library's `sigjmp_buf`: same size, and an
/// alignment C's divides (so a `#[repr(C)]` record embedding it lays out
/// as C's).
#[test]
fn jmpbuf_is_the_c_library_one() {
    use robigo_heap::unwind::{JMPBUF_SIZE, JmpBuf, c_jmpbuf_layout};
    let (size, align) = c_jmpbuf_layout();
    assert_eq!(size_of::<JmpBuf>(), size);
    assert_eq!(JMPBUF_SIZE, size);
    assert_eq!(align_of::<JmpBuf>(), align);
}

#[test]
fn every_object_carries_its_heaps_id() {
    let mut a = core();
    let b = core();
    assert_ne!(a.id(), b.id());
    // a small vector, a node, a large vector (its own chunk), a CHARSXP and
    // a symbol (allocation never collects); the constants are the
    // process's, every heap's (H5)
    let small = a.alloc_vector(INTSXP, 3).unwrap();
    let big = a.alloc_vector(REALSXP, 100_000).unwrap();
    let nil = a.nil();
    let node = unsafe { a.alloc_node(LISTSXP, nil, nil, nil) }.unwrap();
    let s = a.mk_char(b"owner", 0).unwrap();
    let sym = a.install(b"sym").unwrap();
    for x in [small, big, node, s] {
        assert_eq!(unsafe { x.heap_id() }, a.id());
        assert_ne!(unsafe { x.heap_id() }, b.id());
    }
    for x in [a.nil(), a.na_string(), a.blank_string(), a.unbound(), a.missing_arg(), sym] {
        assert!(unsafe { x.heap_id() }.is_shared());
    }
    let mut b = b;
    let y = b.alloc_vector(INTSXP, 1).unwrap();
    assert_eq!(unsafe { y.heap_id() }, b.id());
}

// ---- ROBIGO_GC_MOVE=1: the moving debug collector ---------------------------

/// A heap whose every collection moves what it may (`ROBIGO_GC_MOVE=1`).
fn moving_core() -> Box<Core> {
    let mut c = core();
    // (the mover alone: the freeze's check, which rt-ci's check step turns
    // on, is refused under it; the composed modes are freeze.rs's tests)
    c.set_freeze_enabled(false);
    // SAFETY: nothing has been handed to C yet.
    unsafe { c.set_gc_move(true) };
    c.set_torture(false);
    c
}

/// `ROBIGO_TORTURE_AFTER_START=1`'s hold under the moving collector: before
/// the arming a collection moves nothing (the object keeps its address, and
/// its torture is off), after it the same collection moves it, and the old
/// copy reads poison.
#[test]
fn moves_and_torture_held_until_armed() {
    let mut c = moving_core();
    c.set_torture(true);
    c.hold_torture_until_armed();
    assert!(!c.torture(), "gctorture is held");
    let x = int_vec(&mut c, &[1, 2, 3]);
    let mut roots = vec![x];
    gc(&mut c, &mut roots);
    assert_eq!(roots[0], x, "nothing moves before the arming");
    unsafe { assert_eq!(ints(roots[0]), &[1, 2, 3]) };
    c.arm_after_start();
    assert!(c.torture(), "gctorture is armed");
    let stale = std::hint::black_box(roots[0]);
    gc(&mut c, &mut roots);
    assert_ne!(roots[0], stale, "after the arming the object moves");
    unsafe {
        assert_eq!(ints(roots[0]), &[1, 2, 3]);
        assert_eq!(stale.typ(), POISON_TYPE, "the old copy reads poison");
    }
    // (armed twice: nothing more happens)
    c.arm_after_start();
    assert!(c.torture());
}

/// A hold of the moves alone (gctorture off at the hold) leaves gctorture
/// to what the start does: a `gctorture(TRUE)` in the start stays on at the
/// arming, and one it turns off stays off.
#[test]
fn a_hold_of_the_moves_alone_leaves_gctorture_to_the_start() {
    let mut c = moving_core();
    assert!(!c.torture());
    c.hold_torture_until_armed();
    c.set_torture(true);
    c.arm_after_start();
    assert!(c.torture(), "the start's gctorture(TRUE) survives the arming");
    let mut c = moving_core();
    c.hold_torture_until_armed();
    c.arm_after_start();
    assert!(!c.torture(), "and none appears from the hold");
}

/// A gctorture the hold keeps gives way to a setting the start makes
/// itself: `gctorture(FALSE)` stays off at the arming, another gap stays.
#[test]
fn a_held_gctorture_gives_way_to_the_starts_own_setting() {
    let mut c = moving_core();
    c.set_torture(true);
    c.hold_torture_until_armed();
    c.set_torture(false);
    c.arm_after_start();
    assert!(!c.torture(), "the start's gctorture(FALSE) is not undone at the arming");
    let mut c = moving_core();
    c.set_torture(true);
    c.hold_torture_until_armed();
    c.gc_torture(5, 0);
    c.arm_after_start();
    assert_eq!(c.torture_counters(), (5, 5), "the start's own gap stays");
    // gctorture(NA) sets nothing (a negative gap): the hold stays
    let mut c = moving_core();
    c.set_torture(true);
    c.hold_torture_until_armed();
    c.gc_torture(-1, 0);
    assert!(!c.torture(), "still held");
    c.arm_after_start();
    assert!(c.torture(), "an NA gap does not drop the hold");
}

/// The element `i` of a VECSXP or STRSXP.
unsafe fn elt(x: Sexp, i: usize) -> Sexp {
    unsafe { *(x.std_data() as *const Sexp).add(i) }
}

/// H3's proof (m1-plan): a `Sexp` kept in a Rust local across a
/// collection, outside the roots, is caught. The object moved, the root
/// followed, and the local reads the old copy's poison (a stale read of
/// one of its pointers faults: `0xDBDB...` is no address).
#[test]
fn a_stale_sexp_in_a_rust_local_reads_poison() {
    let mut c = moving_core();
    let x = int_vec(&mut c, &[1, 2, 3]);
    let stale = std::hint::black_box(x);
    let mut roots = vec![x];
    gc(&mut c, &mut roots);
    assert_ne!(roots[0], stale, "the object moved");
    unsafe {
        assert_eq!(ints(roots[0]), &[1, 2, 3]);
        assert_eq!(stale.typ(), POISON_TYPE, "the stale local reads poison");
        assert_eq!(stale.flags(), 0, "no flag survives on the old copy");
        assert_eq!(
            *(stale.as_ptr().add(vector::OFF_LEN) as *const u64),
            0xDBDB_DBDB_DBDB_DBDB,
            "its length word is poison"
        );
    }
    assert!(c.stats.moved >= 1);
}

/// Every edge follows a move: the embedder's roots, an object's fields
/// (pairlists, a character vector of cached strings, a slot frame's slot),
/// the CHARSXP cache, an immortal symbol's value (the barrier's log), the
/// precious set and the weak references (their lists and their fields).
/// Three collections in a row, each moving everything again: a stale entry
/// anywhere would mark poison in the next one.
#[test]
fn a_move_forwards_every_edge() {
    use robigo_heap::slots::*;
    let mut c = moving_core();
    let nil = c.nil();
    let mut list = nil;
    for i in 0..100 {
        let v = int_vec(&mut c, &[i]);
        list = node(&mut c, v, list);
    }
    let strs = c.alloc_vector(STRSXP, 3).unwrap();
    for (i, w) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let ch = c.mk_char(w.as_bytes(), 0).unwrap();
        unsafe { strs.set_elt(i, ch) };
    }
    // an immortal object's field
    let imm = node(&mut c, nil, nil);
    unsafe { c.make_immortal(imm) };
    let sym = c.install(b"moved_value").unwrap();
    let sv = int_vec(&mut c, &[42]);
    unsafe { imm.set_cdr(sv) };
    // the precious set alone keeps `p`: a weak reference on it shows
    // whether it stays alive (it would be finalized after a stale entry)
    let p = int_vec(&mut c, &[7]);
    unsafe { c.preserve(p) };
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let wp = weak(&mut c, p, fin);
    // a weak reference with a live key and a value
    let key = int_vec(&mut c, &[1]);
    let w = weak(&mut c, key, fin);
    let val = int_vec(&mut c, &[2]);
    unsafe { *(w.std_data() as *mut Sexp).add(1) = val };
    // a slot frame whose slot holds a value
    let f = unsafe { c.alloc_slot_frame(1, nil) }.unwrap();
    let fv = int_vec(&mut c, &[9]);
    unsafe {
        *(f.as_ptr().add(OFF_SLOTS + SLOT_KEY) as *mut u64) = sym.addr() as u64 | VALUE;
        *(f.as_ptr().add(OFF_SLOTS + SLOT_VAL) as *mut Sexp) = fv;
    }
    let mut roots = vec![list, strs, key, w, wp, f];
    let old = roots.clone();
    for _ in 0..3 {
        gc(&mut c, &mut roots);
    }
    assert!(roots.iter().zip(&old).all(|(a, b)| a != b), "every root moved");
    let [list, strs, key, w, wp, f] = roots[..] else { unreachable!() };
    unsafe {
        let mut n = 0;
        let mut q = list;
        while q != c.nil() {
            assert_eq!(ints(q.car()), &[99 - n]);
            n += 1;
            q = q.cdr();
        }
        assert_eq!(n, 100);
        for (i, w) in ["alpha", "beta", "gamma"].iter().enumerate() {
            assert_eq!(elt(strs, i).char_bytes(), w.as_bytes());
            assert_eq!(c.mk_char(w.as_bytes(), 0).unwrap(), elt(strs, i), "the cache finds the moved string");
        }
        assert_eq!(ints(imm.cdr()), &[42], "the immortal's field followed");
        assert_eq!(c.pop_finalizable(), None, "the precious object and the live key stayed alive");
        assert_eq!(ints(elt(wp, 0)), &[7]);
        assert_eq!(elt(w, 0), key);
        assert_eq!(ints(elt(w, 1)), &[2]);
        assert_eq!(ints(*(f.as_ptr().add(OFF_SLOTS + SLOT_VAL) as *const Sexp)), &[9]);
    }
    assert_eq!(c.weak_refs().len(), 2);
}

/// A holder (a VECSXP the export roots, in `ROOTED_ARG`) of an object C
/// has seen and one it has not, and a node C will pin that names the
/// holder; their addresses inverted, so that no register or word of the
/// test's own keeps them (the C segment's pushed registers are C's values,
/// but a value of the Rust caller that C leaves in a callee-saved register
/// is among them).
#[inline(never)]
fn c_objects(c: &mut Core) -> (usize, usize, usize) {
    let seen = int_vec(c, &[1]);
    unsafe { seen.mark_seen_by_c() };
    let free = int_vec(c, &[3]);
    let holder = c.alloc_vector(VECSXP, 2).unwrap();
    unsafe {
        holder.set_elt(0, seen);
        holder.set_elt(1, free);
    }
    let nil = c.nil();
    let pinned = node(c, holder, nil);
    assert!(unsafe { !pinned.seen_by_c() });
    ROOTED_ARG.set(holder);
    (!seen.addr(), !free.addr(), !pinned.addr())
}

#[cfg(not(robigo_no_c))]
/// What C has seen (the sticky bit) or a C word pins stays where it is,
/// and a pinned object becomes one C has seen: C may keep the address.
/// What else they reach moves, with their fields forwarded.
#[test]
fn objects_c_has_seen_or_pins_do_not_move() {
    let mut c = moving_core();
    let (seen, free, pinned) = c_objects(&mut c);
    // a collection in a native routine that names `pinned` in a stack
    // argument; the export roots the holder precisely
    collect_holding(&mut c, &[!pinned]);
    let holder = ROOTED_ARG.replace(Sexp::NULL);
    // SAFETY: the pinned node's address (`c_objects` hands it inverted, so
    // `!pinned` restores it): the pin kept it alive and in place, and it is
    // a root below, so the reads through it are sound.
    let pinned = unsafe { Sexp::from_ptr(!pinned as *mut u8) };
    unsafe {
        assert_eq!(elt(holder, 0).addr(), !seen, "an object C has seen stays");
        assert_ne!(elt(holder, 1).addr(), !free, "an object C has not seen moves");
        assert_eq!(ints(elt(holder, 1)), &[3]);
        assert!(pinned.seen_by_c(), "a pinned object is one C has seen");
        assert_eq!(pinned.car(), holder, "a pinned object's fields are forwarded");
    }
    // no C word this time: the sticky bit alone keeps it in place
    let mut roots = vec![pinned];
    gc(&mut c, &mut roots);
    assert_eq!(roots[0], pinned);
}

// ---- ROBIGO_GC_MOVE=young:N: the young objects alone (H8) -------------------

/// A heap whose moving collections move only the young objects, and
/// everything at every `every`-th (`ROBIGO_GC_MOVE=young:every`).
fn young_core(every: u32) -> Box<Core> {
    let mut c = core();
    // (as in `moving_core`)
    c.set_freeze_enabled(false);
    // SAFETY: nothing has been handed to C yet.
    unsafe { c.set_gc_move_young(every) };
    c.set_torture(false);
    c
}

/// A fresh object is young: each young collection moves it once, and a
/// stale local to it reads poison after that collection.
#[test]
fn a_stale_young_local_reads_poison_at_every_young_collection() {
    let mut c = young_core(16);
    for round in 0..5 {
        let x = int_vec(&mut c, &[round, 2, 3]);
        let stale = std::hint::black_box(x);
        let mut roots = vec![x];
        gc(&mut c, &mut roots);
        assert_ne!(roots[0], stale, "round {round}: the young object moved");
        unsafe {
            assert_eq!(ints(roots[0]), &[round, 2, 3]);
            assert_eq!(stale.typ(), POISON_TYPE, "round {round}: the stale local reads poison");
        }
    }
    assert_eq!(c.young_collections(), 5);
}

/// Under young:N, the hold moves nothing and counts no collection: after
/// the arming the first N-1 collections are young-only and the N-th full.
#[test]
fn young_n_counts_from_the_arming() {
    let every = 4;
    let mut c = young_core(every);
    c.hold_torture_until_armed();
    let x = int_vec(&mut c, &[1, 2, 3]);
    let mut roots = vec![x];
    for _ in 0..3 {
        gc(&mut c, &mut roots);
    }
    assert_eq!(roots[0], x, "nothing moves before the arming");
    assert_eq!(c.young_collections(), 0, "and no collection counts");
    c.arm_after_start();
    for k in 1..every {
        gc(&mut c, &mut roots);
        assert_eq!(c.young_collections(), k as u64, "collection {k} after the arming is young-only");
    }
    gc(&mut c, &mut roots);
    assert_eq!(c.young_collections(), (every - 1) as u64, "the {every}-th is full");
}

/// An object a collection moved is old: the young collections leave it
/// where it is, and the next full one (every N-th moving collection) moves
/// it, so a stale local to it reads poison then.
#[test]
fn an_old_object_moves_at_the_nth_collection_only() {
    let mut c = young_core(4);
    let mut roots = vec![int_vec(&mut c, &[7])];
    gc(&mut c, &mut roots); // 1: young, moves it (it is old now)
    let old = roots[0];
    let stale = std::hint::black_box(old);
    for n in 2..4 {
        gc(&mut c, &mut roots);
        assert_eq!(roots[0], old, "collection {n} is young: an old object stays");
        unsafe { assert_eq!(ints(stale), &[7], "collection {n}: the old address is still the object") };
    }
    gc(&mut c, &mut roots); // 4: full
    assert_ne!(roots[0], old, "the 4th moving collection moves everything");
    unsafe {
        assert_eq!(ints(roots[0]), &[7]);
        assert_eq!(stale.typ(), POISON_TYPE, "and the stale local reads poison");
    }
    assert_eq!(c.young_collections(), 3);
}

/// OLD dies with its object: a fresh object in the slot a dead copy left
/// is young, so the next young collection moves it (OLD is a header bit,
/// which an allocation writes whole).
#[test]
fn a_fresh_object_in_a_dead_copys_slot_is_young() {
    let mut c = young_core(16);
    let mut roots: Vec<Sexp> = (0..128).map(|i| int_vec(&mut c, &[i])).collect();
    gc(&mut c, &mut roots); // young: each moves once, and is old now
    // every other copy dies and its slot is swept; the others keep their
    // blocks in this heap (an empty block may go to another test's heap)
    let (dead, mut keep): (Vec<(usize, Sexp)>, Vec<(usize, Sexp)>) =
        roots.into_iter().enumerate().partition(|(i, _)| i % 2 == 0);
    let olds: std::collections::HashSet<usize> = dead.iter().map(|(_, x)| x.addr()).collect();
    let mut kept: Vec<Sexp> = keep.drain(..).map(|(_, x)| x).collect();
    gc(&mut c, &mut kept);
    let mut roots: Vec<Sexp> = (0..4096).map(|i| int_vec(&mut c, &[i])).collect();
    let before: Vec<usize> = roots.iter().map(|x| x.addr()).collect();
    assert!(before.iter().any(|a| olds.contains(a)), "a fresh object takes a dead copy's slot");
    roots.extend(kept);
    gc(&mut c, &mut roots);
    for (i, (x, a)) in roots.iter().zip(&before).enumerate() {
        assert_ne!(x.addr(), *a, "object {i} (reused slot: {}) is young and moved", olds.contains(a));
        unsafe { assert_eq!(ints(*x), &[i as i32]) };
    }
    assert_eq!(c.young_collections(), 3);
}

#[cfg(not(robigo_no_c))]
/// What a C word may point at stays where it is, young or not, and what
/// only it reaches moves, with its fields forwarded: the pins are taken
/// before anything moves.
#[test]
fn a_pinned_young_object_does_not_move() {
    let mut c = young_core(16);
    let (seen, free, pinned) = c_objects(&mut c);
    collect_holding(&mut c, &[!pinned]);
    assert_eq!(c.young_collections(), 1, "a young collection");
    let holder = ROOTED_ARG.replace(Sexp::NULL);
    // SAFETY: the pinned node's address, as in
    // `objects_c_has_seen_or_pins_do_not_move`.
    let pinned = unsafe { Sexp::from_ptr(!pinned as *mut u8) };
    unsafe {
        assert!(pinned.seen_by_c(), "the young object a C word reaches is pinned");
        assert_eq!(pinned.car(), holder, "its field was forwarded to the moved holder");
        assert_eq!(elt(holder, 0).addr(), !seen, "an object C has seen stays");
        assert_ne!(elt(holder, 1).addr(), !free, "a young object C has not seen moves");
        assert_eq!(ints(elt(holder, 1)), &[3]);
    }
}

/// A weak reference whose young key moved keeps it, and is decided on the
/// copy: it is not finalized while the key lives, and is once it dies.
#[test]
fn a_young_key_that_moves_keeps_its_weak_reference() {
    let mut c = young_core(16);
    let key = int_vec(&mut c, &[1]);
    let fin = int_vec(&mut c, &[2]);
    let w = weak(&mut c, key, fin);
    let mut roots = vec![key, w];
    gc(&mut c, &mut roots);
    let (key, w) = (roots[0], roots[1]);
    unsafe {
        assert_eq!(elt(w, 0), key, "the reference's key is the moved key");
        assert_eq!(ints(elt(w, 2)), &[2], "and its finalizer moved with it");
    }
    assert_eq!(c.pop_finalizable(), None, "a live key is not finalized");
    let mut roots = vec![w];
    gc(&mut c, &mut roots);
    assert_eq!(c.pop_finalizable(), Some(roots[0]), "a dead key is");
}

/// The CHARSXP cache follows the strings a young collection moves: the same
/// bytes give the moved string, not a second one.
#[test]
fn the_char_cache_follows_moved_young_strings() {
    let mut c = young_core(16);
    let s = c.mk_char(b"young string", 0).unwrap();
    let mut roots = vec![s];
    gc(&mut c, &mut roots);
    assert_ne!(roots[0], s, "the young string moved");
    assert_eq!(c.mk_char(b"young string", 0).unwrap(), roots[0], "the cache gives the moved string");
}

#[cfg(not(robigo_no_c))]
/// A large object moves too, to a chunk of its own; the old chunk leaves the
/// heap without access, so a stale access faults (checked in a child
/// process), and the next collection gives it back.
#[test]
fn a_large_object_moves_and_its_old_chunk_faults() {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: the fault is checked in a forked child (Linux)");
        return;
    }
    let mut c = moving_core();
    let x = c.alloc_vector(REALSXP, 100_000).unwrap();
    unsafe { *(x.std_data() as *mut f64).add(99_999) = 1.5 };
    let stale = std::hint::black_box(x);
    let mut roots = vec![x];
    gc(&mut c, &mut roots);
    assert_ne!(roots[0], stale);
    unsafe { assert_eq!(*(roots[0].std_data() as *const f64).add(99_999), 1.5) };
    assert!(c.resolve(stale.addr()).is_none(), "the old chunk left the heap");
    let reserved = c.heap_reserved();
    // SAFETY (test): the child reads the stale object's header and exits;
    // a fault ends it with SIGSEGV.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        unsafe {
            std::ptr::read_volatile(stale.as_ptr());
            libc::_exit(0);
        }
    }
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(
        libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGSEGV,
        "a stale read of a moved large object did not fault (status {status:#x})"
    );
    gc(&mut c, &mut roots);
    assert_eq!(c.heap_reserved(), reserved, "the previous old chunk was given back");
    unsafe { assert_eq!(*(roots[0].std_data() as *const f64).add(99_999), 1.5) };
}

static MOVED_RELEASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
unsafe extern "C" fn count_moved_release(_: usize) {
    MOVED_RELEASES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// An EXTDATA object's release call travels with it: none while it moves,
/// one when its last copy dies.
#[test]
fn a_moved_extdatas_release_runs_once() {
    let mut c = moving_core();
    let mut buf = [1.5f64, 2.5];
    let x = unsafe { c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 0, Some(count_moved_release)) }.unwrap();
    let mut roots = vec![x];
    for _ in 0..3 {
        gc(&mut c, &mut roots);
    }
    assert_ne!(roots[0], x);
    unsafe { assert_eq!(*(roots[0].std_data() as *const f64).add(1), 2.5) };
    assert!(c.take_releases().is_empty(), "a move released nothing");
    roots.clear();
    gc(&mut c, &mut roots);
    let calls = c.take_releases();
    assert_eq!(calls.len(), 1);
    for (f, h) in calls {
        unsafe { f(h) };
    }
    assert_eq!(MOVED_RELEASES.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// Roots whose trace panics on its second call: the forwarding pass of a
/// moving collection, after the copies exist and before the old ones are
/// retired.
struct PanicOnForward {
    x: Sexp,
    calls: u32,
}

impl Trace for PanicOnForward {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.calls += 1;
        if self.calls == 2 {
            panic!("injected: a panic while roots are forwarded");
        }
        self.x.trace(v);
    }
}

static FORWARD_PANIC_RELEASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
unsafe extern "C" fn count_forward_panic_release(_: usize) {
    FORWARD_PANIC_RELEASES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// A heap dropped in the middle of a moving collection (a panic unwound
/// out of the roots' forwarding) runs an EXTDATA release once: the
/// forwarding header leaves the old copy without flags. Until then the
/// heap is poisoned: it refuses to collect again.
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn a_panic_while_forwarding_releases_a_moved_extdata_once() {
    let mut c = moving_core();
    let mut buf = [1.5f64, 2.5];
    let x = unsafe { c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, 0, Some(count_forward_panic_release)) }
        .unwrap();
    let mut roots = PanicOnForward { x, calls: 0 };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gc(&mut c, &mut roots)));
    assert!(r.is_err(), "the forwarding pass panicked");
    // the heap is poisoned: no collection runs on its forwarded objects
    let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gc(&mut c, &mut ())));
    let msg = again.expect_err("a poisoned heap refuses to collect");
    let msg = msg.downcast_ref::<String>().map(String::as_str).or(msg.downcast_ref::<&str>().copied()).unwrap_or("");
    assert!(msg.contains("left halfway by a panic"), "{msg}");
    drop(c);
    assert_eq!(FORWARD_PANIC_RELEASES.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[cfg(not(robigo_no_c))]
/// The weak-reference protocol holds across moves: the finalizers of dead
/// keys are queued in GNU R's order, the references' fields followed.
#[test]
fn weak_references_keep_their_order_across_moves() {
    let mut c = moving_core();
    let k1 = int_vec(&mut c, &[1]);
    let k2 = int_vec(&mut c, &[2]);
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let first = weak(&mut c, k1, fin);
    let second = weak(&mut c, k2, fin);
    let mut roots = vec![k1, k2, first, second];
    gc(&mut c, &mut roots);
    assert!(c.pop_finalizable().is_none());
    let [_, _, first, second] = roots[..] else { unreachable!() };
    let mut roots = vec![first, second];
    gc(&mut c, &mut roots);
    let [first, second] = roots[..] else { unreachable!() };
    assert_eq!(c.pop_finalizable(), Some(second));
    assert_eq!(c.pop_finalizable(), Some(first));
    unsafe {
        assert_eq!(ints(elt(first, 0)), &[1], "the key is kept for the finalizer, moved");
        assert_eq!(ints(elt(second, 0)), &[2]);
    }
}

// ---- ROBIGO_GC_PIN_REPORT and ROBIGO_GC_STRONG_DLL --------------------------

#[cfg(not(robigo_no_c))]
/// The probe library (`src/test_probe.c`, built by build.rs as a package's
/// shared library): its entry points, loaded with dlopen.
struct Probe {
    hooks: extern "C" fn(extern "C" fn()),
    give: extern "C" fn(Sexp),
    routine: *const c_void,
}

#[cfg(not(robigo_no_c))]
fn probe() -> Probe {
    let path = std::ffi::CString::new(concat!(env!("OUT_DIR"), "/librobigo_heap_probe.so")).unwrap();
    unsafe {
        let h = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        assert!(!h.is_null(), "dlopen of the probe library failed");
        let sym = |name: &std::ffi::CStr| {
            let p = libc::dlsym(h, name.as_ptr());
            assert!(!p.is_null(), "{name:?} is not in the probe library");
            p
        };
        Probe {
            hooks: std::mem::transmute::<*mut c_void, extern "C" fn(extern "C" fn())>(sym(c"robigo_heap_probe_hooks")),
            give: std::mem::transmute::<*mut c_void, extern "C" fn(Sexp)>(sym(c"robigo_heap_probe_give")),
            routine: sym(c"robigo_heap_probe_unprotected"),
        }
    }
}

/// A key with a weak reference and a finalizer, nothing else reaching it:
/// its address, inverted, and the reference.
#[inline(never)]
fn finalizable_key(c: &mut Core) -> (usize, Sexp) {
    let key = c.alloc_vector(INTSXP, 1).unwrap();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let w = weak(c, key, fin);
    (!key.addr(), w)
}

/// A file for one test's pin report.
fn report_path(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("robigo-heap-{name}-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[cfg(not(robigo_no_c))]
/// Run the probe routine (a .Call of the probe library) on the key, its
/// export collecting while only the routine's unprotected local names it.
fn run_probe(c: &mut Core, hidden_key: usize) {
    let p = probe();
    (p.hooks)(routine_collect);
    // SAFETY: the key's address (`finalizable_key` hands it inverted, so
    // `!hidden_key` restores it). The probe keeps it in its own unscanned
    // memory, where the pin scan compares it and pins the key; Rust never
    // reads through it.
    (p.give)(unsafe { Sexp::from_word(!hidden_key as *mut u8) });
    let core: *mut Core = c;
    unsafe { native_call(core, p.routine, &[]) };
    ROUTINE_CORE.set(std::ptr::null_mut());
}

#[cfg(not(robigo_no_c))]
/// m1-plan H3's proof: `ROBIGO_GC_PIN_REPORT` fires on a deliberately
/// unprotected C local in a support library, naming the library and the
/// routine; under pins the key is finalized while the local names it.
#[test]
fn the_pin_report_names_an_unprotected_c_local() {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: the probe library is built on Linux");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let path = report_path("pin-report");
    c.set_pin_report(Some(PinReportTo::Path(path.clone())));
    let (key, w) = finalizable_key(&mut c);
    run_probe(&mut c, key);
    assert_eq!(c.pop_finalizable(), Some(w), "pins decide no finalizer");
    assert_eq!(c.stats.pin_hits, 1);
    let report = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    assert_eq!(report.lines().count(), 1, "{report}");
    for want in [
        "robigo pin report: kind=finalizer key=INTSXP@",
        &format!("key=INTSXP@{:#x} weakref={:#x}", !key, w.addr()),
        "dll=librobigo_heap_probe routine=robigo_heap_probe_unprotected",
    ] {
        assert!(report.contains(want), "{want:?} not in {report:?}");
    }
}

#[cfg(not(robigo_no_c))]
/// The probe's key and hook are per thread: another thread's `give` does
/// not replace this thread's key before its routine reads it (the race that
/// made `the_strong_library_keeps_what_its_frames_name` fail, rarely, when
/// the pin report's test ran beside it).
#[test]
fn the_probe_keeps_one_key_per_thread() {
    if !cfg!(target_os = "linux") {
        return;
    }
    extern "C" fn nothing() {}
    let p = probe();
    (p.hooks)(nothing);
    // SAFETY: the probe's routine is `SX f(void)` (`void *`); the keys are
    // plain words, never read through.
    let routine = unsafe { std::mem::transmute::<*const c_void, extern "C" fn() -> *mut c_void>(p.routine) };
    (p.give)(unsafe { Sexp::from_word(0x10 as *mut u8) });
    std::thread::spawn(|| {
        let p = probe();
        (p.hooks)(nothing);
        (p.give)(unsafe { Sexp::from_word(0x20 as *mut u8) });
    })
    .join()
    .unwrap();
    // (both threads install the same hook: what this checks is the key)
    assert_eq!(routine() as usize, 0x10, "another thread's give replaced this thread's key");
}

#[cfg(not(robigo_no_c))]
/// `ROBIGO_GC_STRONG_DLL` confirms a report: the library's frames become
/// strong roots, its local keeps the key, nothing is finalized, nothing is
/// reported.
#[test]
fn the_strong_library_keeps_what_its_frames_name() {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: the probe library is built on Linux");
        return;
    }
    let mut c = core();
    c.set_torture(false);
    let path = report_path("strong-dll");
    c.set_pin_report(Some(PinReportTo::Path(path.clone())));
    c.set_strong_dll(Some("robigo_heap_probe"));
    let (key, w) = finalizable_key(&mut c);
    run_probe(&mut c, key);
    assert_eq!(c.pop_finalizable(), None, "the strong library's local kept the key");
    assert_eq!(c.weak_refs(), &[w]);
    assert_eq!(c.stats.pin_hits, 0);
    let report = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    assert!(report.is_empty(), "{report}");
    // another library's name changes nothing for the probe
    c.set_strong_dll(Some("not_the_probe"));
    run_probe(&mut c, key);
    assert_eq!(c.pop_finalizable(), Some(w));
}

/// A slot frame of LARGE bytes or more while a collection is due: refused
/// with its slots in the request when a collection can run first (the
/// retry makes room for them and the frame is made after); with
/// collections inhibited made at once, nothing collected, the collection
/// still due (GNU R postpones it). Neither is counted as a large request
/// while due, nor panics under the GC stats check.
#[test]
fn a_large_frame_waits_for_a_due_collection_unless_inhibited() {
    for mode in [StatsMode::Off, StatsMode::Check] {
        let mut c = core();
        c.set_stats_mode(mode);
        c.set_torture(true);
        let nil = c.nil();
        node(&mut c, nil, nil);
        assert!(c.gc_due());
        let n0 = c.stats.collections;
        c.gc_inhibit += 1;
        let f = unsafe { c.alloc_slot_frame(32_768, nil) }.expect("an inhibited collection waits");
        assert_eq!(unsafe { f.typ() }, ENVSXP);
        assert_eq!(c.stats.collections, n0, "an inhibited collection ran");
        assert!(c.gc_due(), "the collection is still due");
        c.gc_inhibit -= 1;
        let e = unsafe { c.alloc_slot_frame(32_768, nil) }.expect_err("refused while a collection can run first");
        assert_eq!((e.sexptype(), e.length()), (NeedGc::SLOT_FRAME, 32_768));
        unsafe { c.make_room(e, &mut ()) }.unwrap();
        assert_eq!(c.stats.collections, n0 + 1, "the retry's room collected");
        let g = unsafe { c.alloc_slot_frame(32_768, nil) }.unwrap();
        assert_eq!(unsafe { g.typ() }, ENVSXP);
        assert_eq!(c.stats.large_while_due, 0, "a slot frame counted as a large request while due");
        c.set_torture(false);
    }
}

/// A slot frame of LARGE bytes or more that would make a collection due
/// (fewer VECRECs free than it needs) is refused before it is made, as
/// `alloc_rooted` collects first; the retry after the collection makes it.
#[test]
fn a_large_frame_collects_first_when_it_would_make_a_collection_due() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let need = robigo_heap::slots::frame_cells(32_768);
    let r = c.heap_sizes();
    let free = r.v_size - r.vecrecs_in_use;
    assert!(free > need + 100_000);
    // garbage that leaves 100,000 VECRECs free
    c.alloc_vector(REALSXP, free - 100_000).unwrap();
    assert!(!c.gc_due());
    let n0 = c.stats.collections;
    let e = unsafe { c.alloc_slot_frame(32_768, nil) }.expect_err("a collection first");
    assert_eq!((e.sexptype(), e.length()), (NeedGc::SLOT_FRAME, 32_768));
    assert_eq!(c.stats.collections, n0, "the allocation collected");
    unsafe { c.make_room(e, &mut ()) }.unwrap();
    assert_eq!(c.stats.collections, n0 + 1);
    let f = unsafe { c.alloc_slot_frame(32_768, nil) }.unwrap();
    assert_eq!(unsafe { f.typ() }, ENVSXP);
}

/// gctorture's countdown reaching a slot frame of LARGE bytes or more
/// refuses it (GNU R collects before a large allocation); the countdown
/// runs once for the request, at the retry that makes it.
#[test]
fn gctorture_collects_before_a_large_frame() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    c.gc_torture(3, 0);
    node(&mut c, nil, nil);
    node(&mut c, nil, nil);
    assert_eq!(c.torture_counters(), (1, 3));
    assert!(!c.gc_due());
    let n0 = c.stats.collections;
    let e = unsafe { c.alloc_slot_frame(32_768, nil) }.expect_err("gctorture's collection first");
    assert_eq!((e.sexptype(), e.length()), (NeedGc::SLOT_FRAME, 32_768));
    assert_eq!(c.torture_counters(), (1, 3), "the refusal ran the countdown");
    unsafe { c.make_room(e, &mut ()) }.unwrap();
    assert_eq!(c.stats.collections, n0 + 1);
    unsafe { c.alloc_slot_frame(32_768, nil) }.unwrap();
    assert_eq!(c.torture_counters(), (3, 3), "the countdown ran at the retry");
    c.set_torture(false);
}

/// A refused slot frame of any capacity asks for its VECRECs, so a frame
/// past the vector limit with collections inhibited gets GNU R's
/// vector-limit error from `make_room`, not a retry for nothing.
#[test]
fn a_refused_small_frame_asks_for_its_vecrecs() {
    let mut c = core();
    c.set_torture(false);
    let nil = c.nil();
    let r = c.heap_sizes();
    assert!(c.set_max_vsize(Some(r.v_size * 8)));
    c.gc_inhibit += 1;
    // one VECREC left under the limit
    c.alloc_vector(REALSXP, r.v_size - c.heap_sizes().vecrecs_in_use - 1).unwrap();
    for cap in [0, 1] {
        let e = unsafe { c.alloc_slot_frame(cap, nil) }.expect_err("past the vector limit");
        assert_eq!((e.sexptype(), e.length()), (NeedGc::SLOT_FRAME, cap));
        assert_eq!(e.vecrecs(), robigo_heap::slots::frame_cells(cap));
        let err = unsafe { c.make_room(e, &mut ()) }.unwrap_err();
        assert_eq!(err, AllocError::VectorMemory { limit: Some(r.v_size * 8) });
    }
    c.gc_inhibit -= 1;
    assert!(c.set_max_vsize(None));
}

/// E9's knob: once armed, the `n`th allocation is refused once (the
/// request comes back as `NeedGc`, as a refused mapping would), and the
/// same request made again is served.
#[test]
fn the_fail_alloc_knob_refuses_one_allocation_once() {
    let mut c = core();
    c.set_torture(false);
    c.fail_alloc_at(3);
    assert!(c.alloc_vector(INTSXP, 1).is_ok());
    assert!(c.alloc_vector(INTSXP, 1).is_ok());
    assert!(c.alloc_vector(REALSXP, 7).is_err(), "the 3rd allocation is refused");
    assert!(c.alloc_vector(REALSXP, 7).is_ok(), "the same request again is served");
    for _ in 0..10 {
        assert!(c.alloc_vector(INTSXP, 1).is_ok(), "only one allocation is refused");
    }
    c.fail_alloc_at(0);
}

/// The order contract of the weak reference list: kept oldest first (a
/// registration is a push), and walked newest first wherever GNU R walks
/// R_weak_refs, which it prepends to (memory.c:NewWeakRef): the finalizers
/// a collection makes ready, and those that run at exit, come out of the
/// queue newest first (memory.c:RunFinalizers, R_RunExitFinalizers).
#[test]
fn finalizers_come_out_newest_first_as_r_weak_refs_lists_them() {
    let mut c = core();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let live = c.alloc_vector(INTSXP, 1).unwrap();
    let k: Vec<Sexp> = (0..3).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
    let w0 = weak(&mut c, k[0], fin);
    let wl = weak(&mut c, live, fin);
    let w1 = weak(&mut c, k[1], fin);
    let w2 = weak(&mut c, k[2], fin);
    assert_eq!(c.weak_refs(), &[w0, wl, w1, w2], "registration order, oldest first");
    let mut roots = vec![live];
    gc(&mut c, &mut roots);
    assert_eq!(c.pending_finalizer_count(), 3);
    for (w, which) in [(w2, "newest"), (w1, "middle"), (w0, "oldest")] {
        assert_eq!(c.pop_finalizable(), Some(w), "the {which} dead key's reference");
    }
    assert!(c.pop_finalizable().is_none());
    assert_eq!(c.weak_refs(), &[wl], "the live key's reference stays");
    // at exit: every onexit reference, newest first; the others stay
    let e: Vec<Sexp> = (0..3).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
    let x0 = weak(&mut c, e[0], fin);
    let y = weak(&mut c, e[1], fin);
    let x1 = weak(&mut c, e[2], fin);
    unsafe {
        for x in [x0, x1] {
            x.set_gp(x.gp() | gp::weakref::FINALIZE_ON_EXIT);
        }
    }
    c.queue_exit_finalizers();
    assert_eq!(c.pop_finalizable(), Some(x1));
    assert_eq!(c.pop_finalizable(), Some(x0));
    assert!(c.pop_finalizable().is_none());
    assert_eq!(c.weak_refs(), &[wl, y], "the others in their order");
}

/// The same contract with no collection (so Miri runs it): registrations
/// kept oldest first, the exit queue taken newest first from its front.
#[test]
fn exit_finalizers_come_out_newest_first_without_a_collection() {
    let mut c = core();
    let fin = c.alloc_vector(RAWSXP, 8).unwrap();
    let keys: Vec<Sexp> = (0..4).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
    let w: Vec<Sexp> = keys.iter().map(|&k| weak(&mut c, k, fin)).collect();
    assert_eq!(c.weak_refs(), &w[..], "registration order, oldest first");
    unsafe {
        for &x in [w[0], w[2], w[3]].iter() {
            x.set_gp(x.gp() | gp::weakref::FINALIZE_ON_EXIT);
        }
    }
    c.queue_exit_finalizers();
    assert_eq!(c.pending_finalizer_count(), 3);
    for x in [w[3], w[2], w[0]] {
        assert_eq!(c.pop_finalizable(), Some(x));
    }
    assert!(c.pop_finalizable().is_none());
    assert_eq!(c.weak_refs(), &[w[1]]);
}

/// R_NilValue, NA_STRING, R_BlankString, R_UnboundValue and R_MissingArg
/// are the process's (H5): every heap, on any thread, has the same ones.
/// Each heap's cache gives the shared "", collections leave the constants
/// as they were, and a heap counts them among its nodes as GNU R does.
#[test]
#[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
fn the_constants_are_shared_by_every_heap() {
    fn constants(c: &Core) -> [usize; 5] {
        [c.nil(), c.na_string(), c.blank_string(), c.unbound(), c.missing_arg()].map(|x| x.addr())
    }
    let other = std::thread::spawn(|| constants(&Core::new())).join().unwrap();
    let mut a = core();
    let mut b = core();
    a.set_torture(false);
    b.set_torture(false);
    assert_eq!(constants(&a), constants(&b));
    assert_eq!(constants(&a), other, "a heap made on another thread");
    assert_eq!(a.mk_char(b"", 0).unwrap(), a.blank_string());
    assert_eq!(b.mk_char(b"", 0).unwrap(), b.blank_string());
    assert_eq!(a.heap_sizes().nodes_in_use, 5, "a new heap counts the five constants");
    let words = |c: &Core| {
        [c.nil(), c.unbound(), c.missing_arg()]
            .map(|x| unsafe { std::array::from_fn::<u64, 6, _>(|i| *(x.as_ptr() as *const u64).add(i)) })
    };
    let before = words(&a);
    let mut roots = vec![a.alloc_vector(INTSXP, 1).unwrap()];
    gc(&mut a, &mut roots);
    gc(&mut b, &mut ());
    assert_eq!(words(&a), before, "a collection writes no constant");
    assert_eq!(a.heap_sizes().nodes_in_use, 5 + 1, "the constants and the one live vector");
    // a symbol named "" takes the shared "" as its PRINTNAME, unmarked
    let blank =
        |c: &Core| unsafe { std::array::from_fn::<u64, 4, _>(|i| *(c.blank_string().as_ptr() as *const u64).add(i)) };
    let name = blank(&a);
    let s = a.install(b"").unwrap();
    assert_eq!(blank(&a), name, "install(\"\") writes no constant");
    assert_eq!(a.install(b"").unwrap(), s);
}

/// A store into a shared constant is refused before anything is written.
#[test]
#[should_panic(expected = "a store into a shared immutable object")]
fn a_store_into_a_shared_object_is_refused() {
    let mut c = core();
    let v = c.alloc_vector(INTSXP, 1).unwrap();
    unsafe { c.nil().set_attrib(v) };
}

/// The rule `set_symbol_bits` registers gives a new symbol its bits when it
/// is made, before `install` returns it; an installed name keeps its
/// symbol, and a second rule does not replace the first. (Process-wide: the
/// rule here touches only its own names.)
#[test]
fn a_new_symbol_gets_its_names_bits_when_it_is_made() {
    fn rule(name: &[u8]) -> (u8, u16) {
        if name.starts_with(b"bits_rule_") { (flags::NO_TRACKREFS, gp::sym::DDVAL) } else { (0, 0) }
    }
    fn other(_: &[u8]) -> (u8, u16) {
        (0, gp::sym::DDVAL)
    }
    robigo_heap::set_symbol_bits(rule);
    robigo_heap::set_symbol_bits(other);
    let mut c = core();
    let s = c.install(b"bits_rule_x").unwrap();
    let plain = c.install(b"plain_name").unwrap();
    unsafe {
        assert!(s.has_flag(flags::NO_TRACKREFS) && s.gp() & gp::sym::DDVAL != 0, "the rule's bits");
        assert!(s.has_flag(flags::IMMORTAL), "and the symbol's own");
        assert!(!plain.has_flag(flags::NO_TRACKREFS) && plain.gp() & gp::sym::DDVAL == 0, "the first rule stays");
    }
    assert_eq!(c.install(b"bits_rule_x").unwrap(), s, "an installed name keeps its symbol");
}

#[cfg(not(robigo_no_c))]
/// A child forked while another thread interns can intern too (H5): the
/// arena's lock is taken around the fork and released on both sides, so the
/// child never finds it held by a thread it does not have. The child
/// installs a name the parent has (the same symbol) and a new one, and exits
/// with the result.
///
/// What it covers: the arena's lock with heap-only users, the handlers
/// registered before `main` by `fork.rs`'s constructor (on Linux; the
/// first `Core::new` registers them only where there is none). What it does not cover:
/// whether the fork lands while the other thread holds the lock. The
/// interleaving is left to the scheduler, so a pass may never have
/// overlapped. robigo-rtcore's `fork_tests` hold each of the process's
/// locks across the fork deterministically, and fail without the handlers.
#[test]
fn a_fork_child_interns_while_another_thread_interns() {
    use std::sync::atomic::AtomicBool;
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let bg = {
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut c = Core::new();
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                c.install(format!("fork_bg_{i}").as_bytes()).unwrap();
                i += 1;
            }
            i
        })
    };
    let mut c = core();
    let known = c.install(b"fork_known_name").unwrap();
    for round in 0..20 {
        // SAFETY: the child calls only what the arena's fork handlers and
        // glibc's make safe after fork (its allocator, the arena), then
        // `_exit`s.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let same = c.install(b"fork_known_name").map(|s| s == known).unwrap_or(false);
            let mut fresh = Core::new();
            let new = fresh.install(format!("fork_child_{round}").as_bytes()).is_ok();
            let shared = fresh.install(b"fork_known_name").map(|s| s == known).unwrap_or(false);
            // SAFETY: ends the child without running the parent's handlers.
            unsafe { libc::_exit(if same && new && shared { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child just forked.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "round {round}: the child could not intern");
    }
    stop.store(true, Ordering::Relaxed);
    assert!(bg.join().unwrap() > 0, "the other thread interned");
}

/// Allocate dead young vectors until `c.gc_due()` becomes true, stopping
/// immediately so no `>= LARGE` `&Cx` allocation runs while a collection is
/// already due (`ROBIGO_GC_STATS=1` checks that contract).
fn allocate_until_due(c: &mut Core) {
    while !c.gc_due() {
        let _ = c.alloc_vector(REALSXP, 500_000).unwrap();
    }
}

/// Generational minor collection: after an initial major collection promotes
/// old objects, a safepoint collection runs as a minor (young-only) collection,
/// reclaims dead young objects, preserves old-to-young references logged by
/// the write barrier (`flags::BARRIER`), and re-arms the barrier afterward.
#[test]
fn generational_minor_collects_young_and_keeps_old_to_young_barrier_edges() {
    let mut c = core();
    c.set_torture(false);
    c.set_freeze_enabled(false);
    let nil = c.nil();
    let old_pair = node(&mut c, nil, nil);
    let mut roots = vec![old_pair];
    // Collection 1: explicit major promotes `old_pair` and arms BARRIER.
    gc(&mut c, &mut roots);
    assert_eq!(c.stats.major_collections, 1);
    assert_eq!(c.stats.minor_collections, 0);
    // SAFETY: `old_pair` is rooted and live.
    unsafe {
        assert!(old_pair.has_flag(flags::BARRIER), "promoted mortal object has BARRIER armed");
    }

    // Allocate a young child and store it into `old_pair` via `Sexp::store`,
    // plus unrooted young garbage that must be reclaimed by a minor GC.
    let young_live = c.alloc_vector(INTSXP, 4).unwrap();
    // SAFETY: `young_live` is live and has 4 i32 slots.
    unsafe {
        let p = young_live.std_data() as *mut i32;
        for i in 0..4 {
            *p.add(i) = (i as i32 + 1) * 11;
        }
        old_pair.set_car(young_live);
        assert!(!old_pair.has_flag(flags::BARRIER), "store into old object cleared BARRIER and logged it");
    }
    let before_garbage = c.stats.frees;
    // Allocate enough dead young vectors to cross the trigger and make a safepoint due.
    allocate_until_due(&mut c);
    assert!(c.gc_due(), "allocations crossed the GC trigger");
    assert!(safepoint(&mut c, &mut roots), "safepoint served the due collection");
    assert_eq!(c.stats.minor_collections, 1, "safepoint ran a minor collection");
    assert_eq!(c.stats.major_collections, 1, "no major collection needed");
    assert!(c.stats.frees > before_garbage, "minor collection freed dead young objects");

    // `young_live` must survive intact and `old_pair` must have BARRIER re-armed.
    // SAFETY: `old_pair` is rooted and its car was kept alive by the barrier.
    unsafe {
        assert!(old_pair.has_flag(flags::BARRIER), "BARRIER re-armed on old object after minor GC");
        let got = old_pair.car();
        assert_eq!(got, young_live);
        let p = got.std_data() as *const i32;
        assert_eq!([*p, *p.add(1), *p.add(2), *p.add(3)], [11, 22, 33, 44]);
    }
}

/// Write-barrier-unprotected old vectors (Ruby RGenGC rule, docs/core.md §11):
/// an old VECSXP handed to C via writable DATAPTR (`Core::remember` + raw
/// payload writes bypassing `Sexp::store`) stays traced on every minor GC
/// until collected by a major GC.
#[test]
fn generational_unprotected_old_vec_keeps_raw_written_young_children() {
    let mut c = core();
    c.set_torture(false);
    c.set_freeze_enabled(false);
    let old_vec = c.alloc_vector(VECSXP, 4).unwrap();
    let mut roots = vec![old_vec];
    gc(&mut c, &mut roots);
    // Simulate C calling writable DATAPTR(old_vec).
    // SAFETY: `old_vec` is a live VECSXP of this heap.
    unsafe {
        c.remember(old_vec);
        assert!(!old_vec.has_flag(flags::BARRIER), "unprotected old vec cleared BARRIER");
        assert_ne!(old_vec.extra() & robigo_heap::extra::SEEN_BY_C, 0, "marked SEEN_BY_C");
    }

    // Write a fresh young child directly into the payload WITHOUT Sexp::store.
    let young_child = c.alloc_vector(INTSXP, 2).unwrap();
    // SAFETY: `old_vec` and `young_child` are live; raw write simulates C DATAPTR.
    unsafe {
        *(young_child.std_data() as *mut i32) = 12345;
        *(old_vec.std_data() as *mut Sexp) = young_child;
    }
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 1);

    // SAFETY: `young_child` was kept alive by `unprotected_old` during the minor GC.
    unsafe {
        let got = *(old_vec.std_data() as *const Sexp);
        assert_eq!(got, young_child);
        assert_eq!(*(got.std_data() as *const i32), 12345);
    }
}

/// Minor collection prunes dead newly-interned (young) CHARSXPs from the
/// cache while preserving live old and live young CHARSXPs.
#[test]
fn generational_minor_prunes_dead_young_chars_and_keeps_old_chars() {
    let mut c = core();
    c.set_torture(false);
    c.set_freeze_enabled(false);
    let old_s = c.mk_char(b"old_cached_string", 0).unwrap();
    let mut roots = vec![old_s];
    gc(&mut c, &mut roots);
    assert_eq!(c.stats.major_collections, 1);

    let young_live = c.mk_char(b"young_live_string", 0).unwrap();
    roots.push(young_live);
    let _young_dead = c.mk_char(b"young_dead_string", 0).unwrap();
    let enc = robigo_heap::gp::charsxp::ASCII;
    assert!(c.find_char(b"young_dead_string", enc).is_some());

    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 1);

    assert_eq!(c.find_char(b"old_cached_string", enc), Some(old_s));
    assert_eq!(c.find_char(b"young_live_string", enc), Some(young_live));
    assert_eq!(c.find_char(b"young_dead_string", enc), None, "dead young CHARSXP pruned in minor GC");

    // S1 regression test: a large (> MAX_MEDIUM) cached CHARSXP stays young
    // after minor GC #1 (age == 1) and must be pruned from the cache if it
    // dies on minor GC #2.
    let big_bytes = vec![b'x'; 80_000];
    let big_char = c.mk_char(&big_bytes, 0).unwrap();
    roots.push(big_char);
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 2);
    assert_eq!(c.find_char(&big_bytes, enc), Some(big_char));

    // Drop `big_char` before minor GC #3; it dies and must leave the cache.
    roots.pop();
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 3);
    assert_eq!(c.find_char(&big_bytes, enc), None, "dead age-1 large CHARSXP pruned on minor GC #2");
}

/// Transient large chunks survive 1 minor GC without being prematurely
/// tenured, so they are reclaimed on the next minor GC once dropped.
#[test]
fn generational_transient_large_vector_is_reclaimed_on_second_minor_gc() {
    let mut c = core();
    c.set_torture(false);
    c.set_freeze_enabled(false);
    let mut roots: Vec<Sexp> = Vec::new();
    // Initial major GC.
    gc(&mut c, &mut roots);
    let base_live = c.stats.live_objects;

    // Allocate a transient large vector, keep it rooted across minor GC #1.
    let transient = c.alloc_vector(REALSXP, 1_000_000).unwrap();
    roots.push(transient);
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 1);

    // Drop `transient` before minor GC #2; because it has age == 1 (< 2),
    // minor GC #2 reclaims it without needing a major GC.
    roots.clear();
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 2);
    assert_eq!(c.stats.major_collections, 1);
    assert_eq!(c.stats.live_objects, base_live, "transient large chunk freed on second minor GC");
}

/// Torture collections run major without keeping sticky marks or arming
/// generational barriers; once `gctorture` is turned off, the next collection
/// runs major to re-arm barriers/sticky marks and subsequent collections resume
/// generational minor collection cleanly (preserving old->young writes).
#[test]
fn generational_resumes_cleanly_after_gctorture() {
    let mut c = core();
    c.set_freeze_enabled(false);
    c.set_torture(true);
    let nil = c.nil();
    let holder = c.alloc_vector(VECSXP, 1).unwrap();
    let mut roots = vec![holder];
    for _ in 0..4 {
        let _ = c.alloc_vector(INTSXP, 4).unwrap();
        assert!(safepoint(&mut c, &mut roots));
    }
    let majors_under_torture = c.stats.major_collections;
    assert_eq!(c.stats.minor_collections, 0);
    assert!(majors_under_torture >= 4);

    // Turning torture off schedules one major collection to re-establish
    // sticky marks and mortal write barriers before minor collections resume.
    c.set_torture(false);
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.major_collections, majors_under_torture + 1);
    assert_eq!(c.stats.minor_collections, 0);

    // Mutate the promoted `holder` to point at a fresh young object, then
    // trigger a minor collection and verify the young child survives.
    let child = node(&mut c, nil, nil);
    unsafe { holder.set_elt(0, child) };
    allocate_until_due(&mut c);
    assert!(safepoint(&mut c, &mut roots));
    assert_eq!(c.stats.minor_collections, 1);
    assert_eq!(c.stats.major_collections, majors_under_torture + 1);
    assert!(c.resolve(child.addr()).is_some(), "young child reachable from old holder after torture");
}
