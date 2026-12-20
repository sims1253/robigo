//! The process's shared immutable objects (H5, docs/g3.md §5.3):
//! `R_NilValue`, `NA_STRING`, `R_BlankString`, `R_UnboundValue` and
//! `R_MissingArg`, one of each for every heap of the process.
//!
//! They live in one segment, made once and never freed or written after it
//! is published. The segment is 64 KiB-aligned, as a block is. Its first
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
use crate::layout::{GRANULE, charsxp, charsxp_bytes, flags, gp, header, node, sym};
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
pub(crate) const OBJECTS: usize = 5;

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

/// The shared objects, in the segment's order ([`Shared::all`]): each
/// one's type and length (a string's bytes). Everything else about the
/// segment is derived from this list: where each object is ([`OFFSETS`]),
/// the segment's bytes ([`SEGMENT`]), which of its words are pointers
/// ([`POINTER_WORDS`], what a heap image relocates), and what a heap counts
/// for them ([`counts`]).
pub(crate) const OBJECT_KINDS: [(u8, usize); OBJECTS] =
    [(NILSXP, 1), (CHARSXP, 2), (CHARSXP, 0), (SYMSXP, 1), (SYMSXP, 1)];

/// [`OBJECT_KINDS`]' and [`Shared::all`]'s indexes.
pub(crate) const NIL: usize = 0;
pub(crate) const NA_STRING: usize = 1;
pub(crate) const BLANK_STRING: usize = 2;
pub(crate) const UNBOUND: usize = 3;
pub(crate) const MISSING_ARG: usize = 4;

/// The bytes `make` gives an object of `OBJECT_KINDS`' (type, length):
/// granule-aligned (the node's size and the strings' are granule-rounded).
pub(crate) const fn object_bytes((t, len): (u8, usize)) -> usize {
    if t == CHARSXP { charsxp_bytes(len) } else { node::size(t) }
}

/// Where `make` puts each object in the segment, in [`Shared::all`]'s
/// order: after the pseudo header, one after the other. A heap image
/// (`crate::image`) copies the segment and names the objects by these
/// offsets.
pub(crate) const OFFSETS: [usize; OBJECTS] = {
    let mut o = [0; OBJECTS];
    let mut at = DATA_OFF;
    let mut i = 0;
    while i < OBJECTS {
        o[i] = at;
        at += object_bytes(OBJECT_KINDS[i]);
        i += 1;
    }
    o
};

/// Bytes the segment needs: the pseudo header, then the objects.
pub(crate) const SEGMENT: usize = OFFSETS[OBJECTS - 1] + object_bytes(OBJECT_KINDS[OBJECTS - 1]);

/// Each object's words that hold an object (by [`OBJECT_KINDS`]' type):
/// `R_NilValue`'s node words, a symbol's but its 4th (its id), a string's
/// none. A heap image relocates these words of its segment's copy.
pub(crate) const POINTER_WORDS: [&[usize]; OBJECTS] = {
    const NODE: &[usize] = &[header::OFF_ATTRIB, node::OFF_CAR, node::OFF_CDR, node::OFF_TAG, node::OFF_AUX];
    const SYMBOL: &[usize] = &[header::OFF_ATTRIB, node::OFF_CAR, node::OFF_CDR, node::OFF_TAG];
    let mut w: [&[usize]; OBJECTS] = [&[]; OBJECTS];
    let mut i = 0;
    while i < OBJECTS {
        w[i] = match OBJECT_KINDS[i].0 {
            NILSXP => NODE,
            SYMSXP => SYMBOL,
            _ => &[],
        };
        i += 1;
    }
    w
};

const _: () = assert!(sym::OFF_ID == node::OFF_AUX && node::has_aux(NILSXP));

impl Shared {
    /// The objects, in [`OFFSETS`]' order.
    pub(crate) fn all(&self) -> [Sexp; OBJECTS] {
        [self.nil, self.na_string, self.blank_string, self.unbound, self.missing_arg]
    }

    /// The segment's first byte.
    pub(crate) fn segment_base(&self) -> usize {
        self.nil.addr() - OFFSETS[0]
    }
}

/// Whether the process's shared objects exist yet.
pub(crate) fn made() -> bool {
    SHARED.get().is_some()
}

/// Make the process's shared objects the ones of the segment copy at `base`
/// (a heap image's, `crate::image`), if no heap made them yet: true if they
/// are those now. The copy's pseudo header is written here (its
/// remembered-set word, an address of this binary).
///
/// # Safety
/// `base` is 64 KiB-aligned and starts [`SEGMENT`] writable bytes, which
/// hold a copy of a segment `make` wrote, every pointer word already
/// relocated to the copy, and which are never freed nor written again by the
/// caller once this returns true.
pub(crate) unsafe fn adopt(base: *mut u8) -> bool {
    let mut adopted = false;
    let sh = crate::fork::once_excluding_fork(&SHARED, || {
        adopted = true;
        // SAFETY: the caller's contract: the segment is the copy, writable.
        unsafe {
            crate::put_ptr_word(base.add(REMEMBERED_OFF), id_word().cast_mut());
            let at = |i: usize| Sexp::of(base.add(OFFSETS[i]));
            Shared {
                nil: at(NIL),
                na_string: at(NA_STRING),
                blank_string: at(BLANK_STRING),
                unbound: at(UNBOUND),
                missing_arg: at(MISSING_ARG),
            }
        }
    });
    adopted && sh.segment_base() == base as usize
}

const _: () = assert!(SEGMENT <= BLOCK && node::SIZE.is_multiple_of(GRANULE));

fn make() -> Shared {
    let layout = std::alloc::Layout::from_size_align(SEGMENT, BLOCK).expect("robigo: the shared segment's layout");
    // SAFETY: a non-zero size. The memory is zeroed, so the pseudo header's
    // magic is not a block's.
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    crate::os::assert_va48(base as usize, SEGMENT);
    // SAFETY: every write below is inside the fresh segment, at granule-
    // aligned offsets past the pseudo header, and nothing else can see the
    // segment until `SHARED` publishes it.
    unsafe {
        *(base.add(REMEMBERED_OFF) as *mut *const u8) = id_word();
        let take = |k: usize| base.add(OFFSETS[k]);
        let obj = |p: *mut u8, t: u8| {
            *(p as *mut u64) = header::first_word(t);
            Sexp::of(p)
        };
        // R_NilValue: a node whose fields point at itself (memory.c InitMemory)
        let nil = obj(take(NIL), NILSXP);
        nil.set_attrib_raw(nil);
        nil.set_car_raw(nil);
        nil.set_cdr_raw(nil);
        nil.set_tag_raw(nil);
        nil.set_sexp_at(node::OFF_AUX, nil);
        // NA_STRING is not in the cache (names.c: mkChar("NA") is a different object)
        let na = string(obj(take(NA_STRING), CHARSXP), b"NA", 0);
        // R_BlankString: the cached "", which every heap's cache is seeded with
        let blank = string(obj(take(BLANK_STRING), CHARSXP), b"", gp::charsxp::ASCII | gp::charsxp::CACHED);
        // R_UnboundValue and R_MissingArg are symbols with empty names
        // that are not in the symbol table (names.c InitNames)
        let unbound = obj(take(UNBOUND), SYMSXP);
        symbol(unbound, nil, blank, unbound, 0);
        let missing = obj(take(MISSING_ARG), SYMSXP);
        symbol(missing, nil, blank, unbound, 1);
        debug_assert_eq!(
            [nil, na, blank, unbound, missing].map(|x| (x.typ(), x.0 as usize - base as usize)),
            std::array::from_fn(|k| (OBJECT_KINDS[k].0, OFFSETS[k]))
        );
        // the maximum count: every isolate reads these, so none counts them
        // (`Sexp::incref`); GNU R marks R_NilValue not mutable too
        for x in [nil, na, blank, unbound, missing] {
            x.set_flag_raw(flags::IMMORTAL | flags::BARRIER, true);
            x.set_refcnt(u16::MAX);
        }
        Shared { nil, na_string: na, blank_string: blank, unbound, missing_arg: missing }
    }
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
    OBJECT_KINDS.map(|(t, len)| {
        let cells = if t == CHARSXP { vec_cells(CHARSXP, len) } else { 0 };
        (t, len, object_bytes((t, len)).max(GRANULE), cells)
    })
}
