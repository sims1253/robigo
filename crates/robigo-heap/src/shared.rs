//! The process's shared immutable objects (H5, docs/g3.md §5.3):
//! `R_NilValue`, `NA_STRING`, `R_BlankString`, `R_UnboundValue`,
//! `R_MissingArg`, and the logical scalars `R_FalseValue`, `R_TrueValue`
//! and `R_LogicalNAValue`, one of each for every heap of the process.
//!
//! They live in one segment, made once and never freed or written after it
//! is published. Debug builds make the segment read-only once it is
//! published ([`protect`]), so a write into one faults where it happens:
//! GNU R's `ScalarLogical` hands the logical scalars to R code as values,
//! and a write that skipped `MAYBE_SHARED` would change `TRUE` for every
//! isolate. The segment is 64 KiB-aligned, as a block is. Its first
//! bytes are a pseudo block header whose remembered-set word
//! ([`REMEMBERED_OFF`]) holds [`SHARED_ID`]'s address, so that
//! [`Sexp::heap_id`] answers "shared" for them. Its magic word is not a
//! block's, so no heap takes it for one of its blocks.
//!
//! Every object is flagged `IMMORTAL | BARRIER` and points only at the
//! others:
//! - Marking and the mover stop at `IMMORTAL`, and no heap sweeps memory
//!   outside its own chunks.
//! - Reference counts, `SEEN_BY_C` and `MARK_NOT_MUTABLE` skip immortal
//!   objects.
//! - A store into one reaches the barrier's slow path, which refuses it
//!   (`barrier_slow`) before it writes anything.
//!
//! The objects are built as `Core::new` built its own until H5: the same
//! headers, gp bits, hashes and symbol ids.

use crate::heap::{BLOCK, DATA_OFF, REMEMBERED_OFF};
use crate::layout::{GRANULE, charsxp, charsxp_bytes, flags, gp, header, node, sym, vector};
use crate::types::*;
use crate::{HeapId, Sexp, hash_bytes, heapsize::vec_cells, sym_hash};
use std::sync::OnceLock;

/// The address that stands for "shared" in a pseudo block header's
/// remembered-set word: no heap's remembered set, never read.
static SHARED_ID: u8 = 0;

/// The shared objects.
pub(crate) struct Shared {
    pub(crate) nil: Sexp,
    pub(crate) na_string: Sexp,
    pub(crate) blank_string: Sexp,
    pub(crate) unbound: Sexp,
    pub(crate) missing_arg: Sexp,
    /// `R_FalseValue`, `R_TrueValue`, `R_LogicalNAValue`: the order of
    /// [`logical_index`].
    pub(crate) logicals: [Sexp; 3],
}

/// The index into [`Shared::logicals`] of `ScalarLogical(x)`'s value.
// R: Rinlinedfuns.h:ScalarLogical
#[inline(always)]
pub fn logical_index(x: i32) -> usize {
    if x == crate::NA_LOGICAL { 2 } else { (x != 0) as usize }
}

// SAFETY: the objects are written only by `make`, before `SHARED` publishes
// them (`OnceLock` orders those writes before every read), and never again.
// `make` gives each the maximum reference count, which the counts and
// `MARK_NOT_MUTABLE` never write (`Sexp::incref`; `set_refcnt` is the heap's
// own). Every other writer of a published object skips immortal ones
// (`SEEN_BY_C`, marking, moving), refuses shared ones
// (the barrier's slow path; rtcore's `set_object_bit` and `set_s4_bit`,
// which also leave an unchanged bit unwritten), or never reaches them
// (`install` does not mark the shared "" as a PRINTNAME).
unsafe impl Sync for Shared {}
// SAFETY: as for `Sync`: the pointers are to memory no thread frees.
unsafe impl Send for Shared {}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// How many objects the segment holds: every heap counts them among its
/// nodes in use, as GNU R counts its constants.
pub(crate) const OBJECTS: usize = 8;

/// The symbols among them (`R_UnboundValue` and `R_MissingArg`) take ids 0
/// and 1: a heap's own symbols start here.
pub(crate) const FIRST_SYMBOL_ID: u32 = 2;

/// The shared objects, made on first use.
#[inline]
pub(crate) fn shared() -> &'static Shared {
    // (under FORK: a fork mid-initialization would leave the child waiting)
    crate::fork::once_excluding_fork(&SHARED, make)
}

/// The heap id of every shared object.
pub(crate) fn id() -> HeapId {
    HeapId(id_word() as usize)
}

/// What a shared segment's pseudo block header holds in its remembered-set
/// word (this segment's, and the symbol arena's).
pub(crate) fn id_word() -> *const u8 {
    &raw const SHARED_ID
}

impl HeapId {
    /// Whether this is the shared objects' id ([`crate::shared`]): an object
    /// every heap may hold.
    #[inline]
    pub fn is_shared(self) -> bool {
        self == id()
    }
}

/// Whether `x` is a shared object, from its pseudo block header.
///
/// # Safety
/// `x` is a live object.
#[inline]
pub(crate) unsafe fn is_shared(x: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { x.heap_id() }.is_shared()
}

/// The bytes of a logical vector of length 1 (`vector_bytes(LGLSXP, 1)`,
/// which a test checks).
const LGL1: usize = (vector::OFF_DATA + 4).div_ceil(GRANULE) * GRANULE;

/// Bytes the segment needs: the pseudo header, then the objects, each
/// granule-aligned (the node's size and the strings' are granule-rounded).
const SEGMENT: usize = DATA_OFF + 3 * node::SIZE + charsxp_bytes(2) + charsxp_bytes(0) + 3 * LGL1;

const _: () = assert!(SEGMENT <= BLOCK && node::SIZE.is_multiple_of(GRANULE));

/// Bytes the segment is allocated with: a whole block in debug builds, so
/// that [`protect`] covers whole pages of its own (a page is at most a
/// block on the platforms robigo runs on, checked there).
const ALLOCATED: usize = if cfg!(debug_assertions) { BLOCK } else { SEGMENT };

fn make() -> Shared {
    let layout = std::alloc::Layout::from_size_align(ALLOCATED, BLOCK).expect("robigo: the shared segment's layout");
    // SAFETY: a non-zero size. The memory is zeroed, so the pseudo header's
    // magic is not a block's.
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    // SAFETY: every write below is inside the fresh segment, at granule-
    // aligned offsets past the pseudo header, and nothing else can see the
    // segment until `SHARED` publishes it.
    unsafe {
        *(base.add(REMEMBERED_OFF) as *mut *const u8) = id_word();
        let mut next = base.add(DATA_OFF);
        let mut take = |size: usize| {
            let p = next;
            next = next.add(size);
            p
        };
        let obj = |p: *mut u8, t: u8| {
            *(p as *mut u64) = header::first_word(t);
            Sexp(p)
        };
        // R_NilValue: a node whose fields point at itself (memory.c InitMemory)
        let nil = obj(take(node::size(NILSXP)), NILSXP);
        nil.set_attrib_raw(nil);
        nil.set_car_raw(nil);
        nil.set_cdr_raw(nil);
        nil.set_tag_raw(nil);
        nil.set_sexp_at(node::OFF_AUX, nil);
        // NA_STRING is not in the cache (names.c: mkChar("NA") is a different object)
        let na = string(obj(take(charsxp_bytes(2)), CHARSXP), b"NA", 0);
        // R_BlankString: the cached "", which every heap's cache is seeded with
        let blank = string(obj(take(charsxp_bytes(0)), CHARSXP), b"", gp::charsxp::ASCII | gp::charsxp::CACHED);
        // R_UnboundValue and R_MissingArg are symbols with empty names
        // that are not in the symbol table (names.c InitNames)
        let unbound = obj(take(node::size(SYMSXP)), SYMSXP);
        symbol(unbound, nil, blank, unbound, 0);
        let missing = obj(take(node::size(SYMSXP)), SYMSXP);
        symbol(missing, nil, blank, unbound, 1);
        // R_FalseValue, R_TrueValue, R_LogicalNAValue (memory.c InitMemory:
        // mkFalse(), mkTrue(), allocVector(LGLSXP, 1) set to NA, each
        // MARK_NOT_MUTABLE)
        let logicals = [0, 1, crate::NA_LOGICAL].map(|v| {
            let x = obj(take(LGL1), LGLSXP);
            x.set_attrib_raw(nil);
            x.set_std_len(1);
            x.set_truelen(0);
            *(x.0.add(vector::OFF_DATA) as *mut i32) = v;
            x
        });
        debug_assert!(next <= base.add(SEGMENT));
        // the maximum count: every isolate reads these, so none counts them
        // (`Sexp::incref`); GNU R marks R_NilValue and the logicals not
        // mutable too
        for x in [nil, na, blank, unbound, missing].into_iter().chain(logicals) {
            x.set_flag_raw(flags::IMMORTAL | flags::BARRIER, true);
            x.set_refcnt(u16::MAX);
        }
        protect(base);
        Shared { nil, na_string: na, blank_string: blank, unbound, missing_arg: missing, logicals }
    }
}

/// Debug builds: make the segment read-only, before `SHARED` publishes it.
/// Every writer of a published object already skips or refuses these
/// (`Sync` above); this makes a writer that does not, a raw store into a
/// logical's payload included, fault at the store. Not under Miri, which
/// has no `mprotect`.
///
/// # Safety
/// `base` is the fresh segment, `ALLOCATED` bytes, and nothing writes it
/// after this.
unsafe fn protect(base: *mut u8) {
    #[cfg(all(debug_assertions, unix, not(miri)))]
    // SAFETY: the caller's contract: the whole allocation, which is
    // block-aligned, and so page-aligned.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        assert!(page <= BLOCK && BLOCK.is_multiple_of(page), "robigo: a page size the shared segment cannot protect");
        if libc::mprotect(base.cast(), ALLOCATED, libc::PROT_READ) != 0 {
            panic!("robigo: mprotect of the shared segment failed: {}", std::io::Error::last_os_error());
        }
    }
    let _ = base;
}

/// A CHARSXP's fields, as `Core::alloc_char` writes them.
///
/// # Safety
/// `x` is a fresh CHARSXP with room for `bytes` and their NUL.
unsafe fn string(x: Sexp, bytes: &[u8], gpbits: u16) -> Sexp {
    // SAFETY: the caller's contract.
    unsafe {
        *(x.0.add(charsxp::OFF_HASH) as *mut u64) = hash_bytes(bytes) as u64;
        x.set_std_len(bytes.len() as isize);
        x.set_truelen(0);
        let d = x.0.add(charsxp::OFF_DATA);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), d, bytes.len());
        *d.add(bytes.len()) = 0;
        x.set_gp(gpbits);
    }
    x
}

/// A symbol's fields, as the arena's `new_symbol` writes them (`arena.rs`).
///
/// # Safety
/// `s` is a fresh SYMSXP; the others are objects of the segment.
unsafe fn symbol(s: Sexp, nil: Sexp, name: Sexp, value: Sexp, id: u32) {
    // SAFETY: the caller's contract; the 4th word is not traced for a
    // symbol, so it may hold plain bits.
    unsafe {
        s.set_attrib_raw(nil);
        s.set_car_raw(name);
        s.set_cdr_raw(value);
        s.set_tag_raw(nil);
        *(s.0.add(sym::OFF_ID) as *mut u64) = (sym_hash(name.char_bytes()) as u64) << 32 | id as u64;
    }
}

/// What a heap counts for the shared objects when it is made, as if it had
/// allocated them (`Core::alloc_object`'s count): their bytes and their
/// vector cells.
/// Each is (type, length, bytes, vector cells).
pub(crate) fn counts() -> [(u8, usize, usize, usize); OBJECTS] {
    let node = |t| node::size(t).max(GRANULE);
    [
        (NILSXP, 1, node(NILSXP), 0),
        (CHARSXP, 2, charsxp_bytes(2), vec_cells(CHARSXP, 2)),
        (CHARSXP, 0, charsxp_bytes(0), vec_cells(CHARSXP, 0)),
        (SYMSXP, 1, node(SYMSXP), 0),
        (SYMSXP, 1, node(SYMSXP), 0),
        (LGLSXP, 1, LGL1, vec_cells(LGLSXP, 1)),
        (LGLSXP, 1, LGL1, vec_cells(LGLSXP, 1)),
        (LGLSXP, 1, LGL1, vec_cells(LGLSXP, 1)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logical_takes_what_a_heap_would_allocate() {
        assert_eq!(Some(LGL1), crate::layout::vector_bytes(LGLSXP, 1));
    }

    #[test]
    fn the_logicals_are_scalar_logicals_values() {
        let sh = shared();
        // SAFETY: the shared objects are live for the process.
        unsafe {
            for (i, v) in [0, 1, crate::NA_LOGICAL].into_iter().enumerate() {
                let x = sh.logicals[i];
                assert_eq!(x.typ(), LGLSXP);
                assert_eq!(x.std_len(), 1);
                assert_eq!(*(x.std_data() as *const i32), v);
                assert_eq!(x.refcnt(), u16::MAX);
                assert!(x.has_flag(flags::IMMORTAL) && x.has_flag(flags::BARRIER));
                assert_eq!(logical_index(v), i);
            }
        }
        // ScalarLogical: any other nonzero is TRUE
        assert_eq!(logical_index(-1), 1);
        assert_eq!(logical_index(2), 1);
    }

    /// Debug builds map the segment read-only: a raw store into
    /// `R_TrueValue`'s payload (what data.table's `setattr` guards against
    /// in GNU R) faults at the store instead of changing TRUE for every
    /// isolate. The store runs in a forked child.
    #[test]
    #[cfg(all(debug_assertions, unix, not(miri)))]
    fn a_store_into_true_faults() {
        let t = shared().logicals[1];
        // SAFETY: the child only stores and exits; the parent waits for it.
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
            if pid == 0 {
                std::ptr::write_volatile(t.std_data() as *mut i32, 0);
                libc::_exit(0);
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            assert!(libc::WIFSIGNALED(status), "the store did not fault (status {status})");
            assert_eq!(libc::WTERMSIG(status), libc::SIGSEGV);
        }
    }
}
