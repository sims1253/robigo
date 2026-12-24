// The definitions of `robigo_heap::layout` (docs/g3.md §8, the appendix's
// layout row): constants and `const fn`s only, reading nothing but
// `crate::types`. robigo-heap's build.rs includes this file as a module of
// its own and writes `robigo_layout.h` from [`TABLE`], so C reads the same
// numbers (robigo-rtapi's api.c, robigo-rtcore's Defn.h).
use crate::types::*;

pub const GRANULE: usize = 16;
pub const WORD: usize = 8;

#[inline(always)]
pub const fn granule_round(bytes: usize) -> usize {
    bytes.div_ceil(GRANULE) * GRANULE
}

pub mod header {
    pub const OFF_TYPE: usize = 0;
    pub const OFF_FLAGS: usize = 1;
    pub const OFF_GP: usize = 2;
    pub const OFF_REFCNT: usize = 4;
    pub const OFF_EXTRA: usize = 6;
    pub const OFF_ATTRIB: usize = 8;
    /// A dead object's link word: the next free slot of its block (heap.rs),
    /// or a moved object's new address (the debug mover). The type byte at
    /// [`OFF_TYPE`] stays readable.
    pub const OFF_LINK: usize = OFF_ATTRIB;
    pub const SIZE: usize = 16;

    #[inline(always)]
    pub const fn first_word(t: u8) -> u64 {
        const _: () = assert!(
            OFF_TYPE < OFF_ATTRIB && OFF_FLAGS < OFF_ATTRIB && OFF_EXTRA + 2 <= OFF_ATTRIB && OFF_ATTRIB == super::WORD
        );
        let mut w = [0u8; super::WORD];
        w[OFF_TYPE] = t;
        u64::from_ne_bytes(w)
    }
}

pub mod vector {
    pub const OFF_LEN: usize = super::header::SIZE;
    pub const OFF_TRUELEN: usize = OFF_LEN + super::WORD;
    pub const OFF_DATA: usize = OFF_TRUELEN + super::WORD;
}

pub mod charsxp {
    pub const OFF_HASH: usize = super::header::OFF_ATTRIB;
    pub const OFF_LEN: usize = super::header::SIZE;
    pub const OFF_TRUELEN: usize = OFF_LEN + super::WORD;
    pub const OFF_DATA: usize = OFF_TRUELEN + super::WORD;
}

pub mod extdata {
    pub const OFF_PTR: usize = super::vector::OFF_DATA;
    pub const OFF_OWNER: usize = OFF_PTR + super::WORD;
    /// The release function, an `Option<ReleaseFn>`: null is `None`, which
    /// C code that disarms the call writes.
    pub const OFF_RELEASE: usize = OFF_OWNER + super::WORD;
    pub const SIZE: usize = OFF_RELEASE + super::WORD;
}

/// A compact sequence of robigo-rt's (`extra::vector::ALTREP_STORAGE_COMPACT_SEQ` /
/// `AltrepStorage::CompactSeq`, owned by `OwnClass::CompactIntseq` or
/// `OwnClass::CompactRealseq`): its data1 is the info, a standard REALSXP of
/// `INFO_FIELDS` doubles whose payload is inline (`REAL0(info)` in `altclasses.c`).
/// robigo-rtcore's `altrep::own` makes and reads it, and so does api.c
/// (`RB_IS_COMPACT_SEQ_EXTRA`).
// R: altclasses.c:compact_intseq_Length, compact_intseq_Elt
pub mod own_seq {
    pub const INFO_LENGTH: usize = 0;
    pub const INFO_FIRST: usize = 1;
    pub const INFO_INCREMENT: usize = 2;
    pub const INFO_FIELDS: usize = 3;
}

pub mod node {
    use crate::types::*;

    pub const OFF_CAR: usize = super::header::SIZE;
    pub const OFF_CDR: usize = OFF_CAR + super::WORD;
    pub const OFF_TAG: usize = OFF_CDR + super::WORD;
    pub const OFF_AUX: usize = OFF_TAG + super::WORD;
    pub const SIZE: usize = OFF_AUX + super::WORD;

    #[inline(always)]
    pub const fn size(t: u8) -> usize {
        let _ = t;
        SIZE
    }

    #[inline(always)]
    pub const fn has_aux(t: u8) -> bool {
        size(t) > OFF_AUX
    }

    #[inline(always)]
    pub const fn same_body(from: u8, to: u8) -> bool {
        size(from) == size(to)
    }

    const _: () = assert!(size(LISTSXP) == SIZE && size(LANGSXP) == SIZE && has_aux(CLOSXP));
}

pub mod sym {
    pub const OFF_PRINTNAME: usize = super::node::OFF_CAR;
    pub const OFF_VALUE: usize = super::node::OFF_CDR;
    pub const OFF_INTERNAL: usize = super::node::OFF_TAG;
    pub const OFF_ID: usize = super::node::OFF_AUX;
}

pub mod env {
    pub const OFF_FRAME: usize = super::node::OFF_CAR;
    pub const OFF_ENCLOS: usize = super::node::OFF_CDR;
    pub const OFF_HASHTAB: usize = super::node::OFF_TAG;
    pub const OFF_VERSION: usize = super::node::OFF_AUX;
}

pub mod promise {
    pub const OFF_VALUE: usize = super::node::OFF_CAR;
    pub const OFF_CODE: usize = super::node::OFF_CDR;
    pub const OFF_ENV: usize = super::node::OFF_TAG;
}

pub mod extptr {
    pub const OFF_ADDR: usize = super::node::OFF_CAR;
    pub const OFF_PROT: usize = super::node::OFF_CDR;
    pub const OFF_TAG: usize = super::node::OFF_TAG;
}

pub mod altrep {
    pub const OFF_DATA1: usize = super::node::OFF_CAR;
    pub const OFF_DATA2: usize = super::node::OFF_CDR;
    pub const OFF_CLASS: usize = super::node::OFF_TAG;
}

/// The word map of a slot frame (an ENVSXP with [`super::flags::SLOTS`],
/// `crate::slots`; docs/g3.md §5.1): a node's words, reused, then the
/// caller, the meta word and the slots.
///
/// ```text
/// ENVSXP with flags::SLOTS: 64 + 32n bytes
/// +0   header      flags SLOTS; gp ENVFLAGS (FRAME_LOCK, GLOBAL_FRAME, NO_SPECIAL_SYMBOLS)
/// +8   ATTRIB
/// +16  overflow    R_NilValue, or an overflow block (the same map, no shape)
/// +24  ENCLOS      (the heap's one fixed environment field)
/// +32  shape       R_NilValue, or the shape: a VECSXP of the inline slots' symbols
/// +40  version     R_NilValue, or the frame's version box (fn_version)
/// +48  caller      R_NilValue, or the environment the delayed slots of ORIGIN caller evaluate in
/// +56  meta        capacity u32 (inline slots) | frame: next stamp u32; overflow block: slots used u32
/// +64  slot[n]     32 bytes each:
///        +0  key   symbol address | kind (bits 0-3)
///        +8  val   by kind: an object, raw scalar bits, or null
///        +16 aux   by kind: the expression of a delayed or forced slot, else null
///        +24 meta  definition stamp (bits 0-31) | flags (bits 32-40)
/// ```
pub mod slots {
    pub const OFF_OVERFLOW: usize = super::node::OFF_CAR;
    pub const OFF_ENCLOS: usize = super::env::OFF_ENCLOS;
    pub const OFF_SHAPE: usize = super::node::OFF_TAG;
    pub const OFF_VERSION: usize = super::env::OFF_VERSION;
    pub const OFF_CALLER: usize = super::node::SIZE;
    pub const OFF_META: usize = OFF_CALLER + super::WORD;
    pub const OFF_SLOTS: usize = OFF_META + super::WORD;
    pub const SLOT_SIZE: usize = 4 * super::WORD;
    pub const SLOT_KEY: usize = 0;
    pub const SLOT_VAL: usize = SLOT_KEY + super::WORD;
    pub const SLOT_AUX: usize = SLOT_VAL + super::WORD;
    pub const SLOT_META: usize = SLOT_AUX + super::WORD;

    #[inline]
    pub const fn frame_bytes(capacity: usize) -> usize {
        OFF_SLOTS + SLOT_SIZE * capacity
    }

    const _: () = assert!(OFF_SLOTS.is_multiple_of(super::GRANULE) && SLOT_SIZE.is_multiple_of(super::GRANULE));
}

#[inline]
pub const fn elt_size(t: u8) -> usize {
    match t {
        LGLSXP | INTSXP => 4,
        REALSXP => 8,
        CPLXSXP => 16,
        STRSXP | VECSXP | EXPRSXP | WEAKREFSXP => 8,
        RAWSXP | CHARSXP => 1,
        _ => 0,
    }
}

#[inline(always)]
pub const fn data_off(t: u8) -> usize {
    if t == CHARSXP { charsxp::OFF_DATA } else { vector::OFF_DATA }
}

#[inline]
pub fn vector_bytes(t: u8, n: usize) -> Option<usize> {
    Some(n.checked_mul(elt_size(t))?.checked_add(data_off(t) + GRANULE - 1)? / GRANULE * GRANULE)
}

#[inline]
pub const fn charsxp_bytes(n: usize) -> usize {
    granule_round(charsxp::OFF_DATA + n + 1)
}

const fn disjoint(bits: &[u64]) -> bool {
    let mut seen = 0u64;
    let mut i = 0;
    while i < bits.len() {
        if seen & bits[i] != 0 {
            return false;
        }
        seen |= bits[i];
        i += 1;
    }
    true
}

#[cfg(test)]
pub(super) fn disjoint_for_tests(bits: &[u64]) -> bool {
    disjoint(bits)
}

pub mod flags {
    pub const OBJECT: u8 = 0x01;
    pub const ALTREP: u8 = 0x02;
    pub const EXTDATA: u8 = 0x04;
    /// Never marked, moved or freed (`Core::make_immortal`, and the
    /// process's shared constants). The contract that comes with it:
    /// - The collector does not trace an immortal object, so what it points
    ///   at must be immortal too, or kept alive some other way, until a
    ///   store into it passes the barrier ([`BARRIER`], set with this flag),
    ///   which makes it a root of its heap.
    /// - `SEEN_BY_C` skips it, unless it is frozen ([`FROZEN`]).
    /// - Its reference count goes on as an ordinary object's does: the
    ///   counts skip only the maximum ([`crate::Sexp::incref`]). The
    ///   process's objects (the shared constants, the symbols and their
    ///   names) are made with the maximum, so no isolate writes their
    ///   headers.
    /// - A shared constant (H5, `shared.rs`) takes no store at all: the
    ///   barrier's slow path refuses it before writing anything.
    pub const IMMORTAL: u8 = 0x08;
    pub const BARRIER: u8 = 0x10;
    /// One of the boot heap's frozen objects (`gc/freeze.rs`): set with
    /// [`IMMORTAL`] by the freeze, cleared when the frozen-reachability pass
    /// makes the object ordinary again. The store barrier's fast path tests
    /// it with [`BARRIER`] (a store into a frozen object takes the slow
    /// path, which notes a frozen value overwritten), and "is this frozen"
    /// is this bit. The moving collector's `OLD` mark is a bit of its own
    /// ([`super::extra::MOVED`]). Was the second
    /// header mark color, retired when marks moved to the side bitmaps
    /// (docs/core.md §10); RGenGC's "write-barrier unprotected" role it was
    /// kept for is `extra::SEEN_BY_C`'s.
    ///
    /// A frozen object keeps its reference count, and the counts go on
    /// ([`crate::Sexp::incref`]), so its count is the one it would have
    /// with the freeze off, and a thaw keeps it (docs/ledger/g3/
    /// 2026-12-03-h-frozen-counts.md, which replaced the boot bar's
    /// amendment 3). So the bit is the heap's alone, set by the freeze's
    /// walks on its own objects only: a frozen object's header is written
    /// by its isolate's thread, and no object another isolate can read may
    /// carry it. A segment shared between isolates (docs/core.md §10's
    /// "frozen segment") is `IMMORTAL` without `FROZEN`, its objects at the
    /// maximum count.
    pub const FROZEN: u8 = 0x20;
    pub const SLOTS: u8 = 0x40;
    pub const NO_TRACKREFS: u8 = 0x80;

    const _: () = assert!(super::disjoint(&[
        OBJECT as u64,
        ALTREP as u64,
        EXTDATA as u64,
        IMMORTAL as u64,
        BARRIER as u64,
        FROZEN as u64,
        SLOTS as u64,
        NO_TRACKREFS as u64,
    ]));
}

pub mod gp {
    pub const S4: u16 = 1 << 4;

    pub mod charsxp {
        pub const HASHASH: u16 = 1;
        pub const BYTES: u16 = 1 << 1;
        pub const LATIN1: u16 = 1 << 2;
        pub const UTF8: u16 = 1 << 3;
        pub const CACHED: u16 = 1 << 5;
        pub const ASCII: u16 = 1 << 6;
        const _: () = assert!(super::super::disjoint(&[
            super::S4 as u64,
            HASHASH as u64,
            BYTES as u64,
            LATIN1 as u64,
            UTF8 as u64,
            CACHED as u64,
            ASCII as u64
        ]));
    }

    pub mod vector {
        pub const GROWABLE: u16 = 1 << 5;
        const _: () = assert!(super::super::disjoint(&[super::S4 as u64, GROWABLE as u64]));
    }

    pub mod weakref {
        pub const READY_TO_FINALIZE: u16 = 1;
        pub const FINALIZE_ON_EXIT: u16 = 2;
        const _: () =
            assert!(super::super::disjoint(&[super::S4 as u64, READY_TO_FINALIZE as u64, FINALIZE_ON_EXIT as u64]));
    }

    pub mod sym {
        pub const DDVAL: u16 = 1;
        pub const SPECIAL_SYMBOL: u16 = 1 << 12;
        pub const BINDING_LOCK: u16 = 1 << 14;
        pub const ACTIVE_BINDING: u16 = 1 << 15;
        const _: () = assert!(super::super::disjoint(&[
            super::S4 as u64,
            DDVAL as u64,
            SPECIAL_SYMBOL as u64,
            BINDING_LOCK as u64,
            ACTIVE_BINDING as u64
        ]));
    }

    pub mod cell {
        pub const MISSING: u16 = 15;
        pub const ASSIGNMENT_PENDING: u16 = 1 << 11;
        pub const BINDING_LOCK: u16 = 1 << 14;
        pub const ACTIVE_BINDING: u16 = 1 << 15;
        /// robigo's: a binding cell of an environment whose writes
        /// robigo-rt's JIT routing counts ([`crate::extra::env::WATCH_WRITE`]).
        /// The stores that skip the binding checks (`SET_BINDING_VALUE`'s
        /// fast path) skip such a cell as they skip a locked one, so the
        /// store that counts it takes it.
        pub const WATCHED: u16 = 1 << 13;
        const _: () = assert!(super::super::disjoint(&[
            super::S4 as u64,
            MISSING as u64,
            ASSIGNMENT_PENDING as u64,
            WATCHED as u64,
            BINDING_LOCK as u64,
            ACTIVE_BINDING as u64
        ]));
    }

    pub mod call {
        pub const ASSIGNMENT_CALL: u16 = 1 << 11;
        const _: () = assert!(super::super::disjoint(&[super::S4 as u64, ASSIGNMENT_CALL as u64]));
    }

    pub mod env {
        pub const NO_SPECIAL_SYMBOLS: u16 = 1 << 12;
        pub const FRAME_LOCK: u16 = 1 << 14;
        pub const GLOBAL_FRAME: u16 = 1 << 15;
        const _: () = assert!(super::super::disjoint(&[
            super::S4 as u64,
            NO_SPECIAL_SYMBOLS as u64,
            FRAME_LOCK as u64,
            GLOBAL_FRAME as u64
        ]));
    }

    pub mod closure {
        pub const NOJIT: u16 = 1 << 5;
        pub const MAYBEJIT: u16 = 1 << 6;
        const _: () = assert!(super::super::disjoint(&[super::S4 as u64, NOJIT as u64, MAYBEJIT as u64]));
    }

    const _: () = assert!(
        sym::ACTIVE_BINDING == cell::ACTIVE_BINDING
            && sym::BINDING_LOCK == cell::BINDING_LOCK
            && env::NO_SPECIAL_SYMBOLS == sym::SPECIAL_SYMBOL
            && call::ASSIGNMENT_CALL == cell::ASSIGNMENT_PENDING
    );

    pub mod promise {
        pub const PRSEEN_EVALUATING: u16 = 1;
        pub const PRSEEN_INTERRUPTED: u16 = 2;
        const _: () =
            assert!(super::super::disjoint(&[super::S4 as u64, PRSEEN_EVALUATING as u64, PRSEEN_INTERRUPTED as u64]));
    }
}

pub mod extra {
    /// The object was handed to C (a native routine's argument, an export's
    /// result, a word a C frame pinned): sticky, since C may keep the
    /// address where no collection looks. `ROBIGO_GC_MOVE=1` never moves
    /// such an object. Set it with `Sexp::mark_seen_by_c`, which keeps the
    /// other bits. On every type.
    pub const SEEN_BY_C: u16 = 1 << 4;
    pub const MOVED: u16 = 1 << 15;
    /// The bits code tests without knowing the type: [`SEEN_BY_C`] and
    /// [`MOVED`], and the code-source marks of [`cell`], which every
    /// setter's write barrier tests on whatever node it writes into
    /// (robigo-rtcore's `note_code_write`, the C API's setters). Every map
    /// but the one that sets a bit leaves it clear, so these reads see 0 on
    /// other types.
    pub const TYPE_BLIND: u16 = SEEN_BY_C | MOVED | cell::AST_SOURCE | cell::FORMALS_SOURCE;

    pub mod closure {
        pub const DEBUG: u16 = 1 << 0;
        pub const TRACE: u16 = 1 << 1;
        pub const STEP: u16 = 1 << 2;
        pub const DEBUG_RESERVED: u16 = 1 << 3;
        pub const DEBUG_BITS: u16 = DEBUG | TRACE | STEP | DEBUG_RESERVED;
        pub const BYTECODE: u16 = 1 << 5;
        pub const JIT_CHECK: u16 = 1 << 6;
        pub const NO_INLINE: u16 = 1 << 14;
        pub const NO_NATIVE: u16 = 1 << 8;
        pub const NO_INTRINSIC: u16 = 1 << 9;
        const _: () = assert!(super::super::disjoint(&[
            super::TYPE_BLIND as u64,
            DEBUG_BITS as u64,
            BYTECODE as u64,
            JIT_CHECK as u64,
            NO_INLINE as u64,
            NO_NATIVE as u64,
            NO_INTRINSIC as u64,
        ]));
    }

    pub mod promise {
        pub const BYTECODE: u16 = 1 << 5;
        pub const TAG_SHIFT: u16 = 8;
        pub const TAG_MASK: u16 = 0x1F << TAG_SHIFT;
        const _: () = assert!(super::super::disjoint(&[super::TYPE_BLIND as u64, BYTECODE as u64, TAG_MASK as u64]));
    }

    pub mod cell {
        pub const TRACE: u16 = 1 << 1;
        /// robigo-rt compiled code for GNU R's AST (its `Eval` profile)
        /// from an expression this cell is part of. GNU R walks such an
        /// expression live, so a write into the cell through a setter
        /// (`SETCAR`, `SETCDR`, `SET_TAG`) makes that code stale
        /// (robigo-rtcore's code floors, docs/g3.md §9.3). `duplicate` does
        /// not copy it.
        pub const AST_SOURCE: u16 = 1 << 7;
        /// Part of the formals (the spine or a default) of a closure
        /// robigo-rt compiled. GNU R reads a closure's formals at every
        /// call, whatever runs its body, so a write into the cell makes
        /// every closure's code stale. `duplicate` does not copy it.
        pub const FORMALS_SOURCE: u16 = 1 << 13;
        pub const THEIRS: u16 = 1 << 10;
        const _: () = assert!(super::vector::TRACE == TRACE && super::closure::TRACE == TRACE);
        const _: () = assert!(super::super::disjoint(&[
            super::SEEN_BY_C as u64,
            super::MOVED as u64,
            TRACE as u64,
            AST_SOURCE as u64,
            FORMALS_SOURCE as u64,
            THEIRS as u64
        ]));
    }

    pub mod env {
        pub const DEBUG: u16 = 1 << 0;
        const _: () = assert!(super::closure::DEBUG == DEBUG);
        pub const WATCH_UNLOCK: u16 = 1 << 8;
        pub const WATCH_WRITE: u16 = 1 << 9;
        pub const CALL_LIVE: u16 = 1 << 6;
        /// On a slot frame: R code or C had the frame as a value (a
        /// context's `cloenv` or `sysparent` read as one), where no count
        /// shows it, so the frame is never recycled (robigo-rtcore's
        /// `env::recycle`, D5). Sticky until the frame is reused.
        pub const ESCAPED: u16 = 1 << 14;
        const _: () = assert!(super::super::disjoint(&[
            super::TYPE_BLIND as u64,
            DEBUG as u64,
            WATCH_UNLOCK as u64,
            WATCH_WRITE as u64,
            CALL_LIVE as u64,
            ESCAPED as u64
        ]));
    }

    pub mod sym {
        pub const WATCH_DEF: u16 = 1 << 0;
        pub const WATCH_BASE: u16 = 1 << 1;
        pub const TRACE: u16 = 1 << 2;
        const _: () = assert!(super::super::disjoint(&[
            super::TYPE_BLIND as u64,
            WATCH_DEF as u64,
            WATCH_BASE as u64,
            TRACE as u64
        ]));
    }

    pub mod prim {
        pub const DEBUG: u16 = super::closure::DEBUG;
        pub const TRACE: u16 = super::closure::TRACE;
        pub const STEP: u16 = super::closure::STEP;
        const _: () =
            assert!(super::super::disjoint(&[super::TYPE_BLIND as u64, DEBUG as u64, TRACE as u64, STEP as u64]));
    }

    pub mod vector {
        pub const TRACE: u16 = 1 << 1;
        /// Class ownership bit (`#1273`): this ALTREP vector (`flags::ALTREP`)
        /// is an instance of one of robigo-rt's own classes (TAG is robigo's
        /// RAWSXP class object, not a package C method table).
        ///
        /// Ownership does **not** imply compact-sequence storage: fast paths
        /// across Rust, Tier 1 JIT, and C (`api.c`) must branch on the
        /// layout-generated [`ALTREP_STORAGE_MASK`] / [`super::super::AltrepStorage`]
        /// representation discriminator, not on `OWN_ALTREP` alone.
        /// Bit 2 is free on main and in all four X3 layout cells (a code
        /// object takes bit 8, the h24 cells bit 0): H, 2026-11-17.
        pub const OWN_ALTREP: u16 = 1 << 2;
        /// The boot heap's freeze leaves this object ordinary (robigo-heap's
        /// `gc/freeze.rs`): set on a RAWSXP that is replaced soon after the
        /// boot, so that its replacement writes over no frozen object. C1's
        /// translation-cache stub sets it. The freeze tests it on RAWSXPs only.
        pub const NO_FREEZE: u16 = 1 << 3;
        pub const ALTREP_STORAGE_SHIFT: u32 = 5;
        pub const ALTREP_STORAGE_MASK: u16 = 0b11 << ALTREP_STORAGE_SHIFT;
        pub const ALTREP_STORAGE_PACKAGE: u16 = 0;
        pub const ALTREP_STORAGE_COMPACT_SEQ: u16 = 1 << ALTREP_STORAGE_SHIFT;
        pub const ALTREP_STORAGE_DEFERRED_STRING: u16 = 2 << ALTREP_STORAGE_SHIFT;
        // `COMPACT_SEQ` is a single bit disjoint from `DEFERRED_STRING` and
        // `PACKAGE` (0), and pattern `0b11` is never emitted (`AltrepStorage::extra_bits`),
        // so hot paths (`Sexp::is_compact_seq`, C's `RB_IS_COMPACT_SEQ_EXTRA`) can
        // test `(extra & ALTREP_STORAGE_COMPACT_SEQ) != 0` in one instruction.
        const _: () = assert!(ALTREP_STORAGE_PACKAGE == 0);
        const _: () = assert!(ALTREP_STORAGE_COMPACT_SEQ.is_power_of_two());
        const _: () = assert!((ALTREP_STORAGE_COMPACT_SEQ & ALTREP_STORAGE_MASK) == ALTREP_STORAGE_COMPACT_SEQ);
        const _: () = assert!((ALTREP_STORAGE_COMPACT_SEQ & ALTREP_STORAGE_DEFERRED_STRING) == 0);
        const _: () = assert!(super::super::disjoint(&[
            super::TYPE_BLIND as u64,
            TRACE as u64,
            OWN_ALTREP as u64,
            NO_FREEZE as u64,
            ALTREP_STORAGE_MASK as u64,
        ]));
    }

    pub mod code {
        /// The code object holds weak cache words (inline caches that
        /// name an object without keeping it alive: docs/g3.md §6.1, the
        /// appendix's `trace` row), which a collection clears after marking
        /// when their object died. Reserved for C1: nothing sets it yet,
        /// and the trace arm that reads it comes with the first cache.
        pub const WEAK_CACHE: u16 = 1 << 8;
        const _: () = assert!(super::super::disjoint(&[
            super::TYPE_BLIND as u64,
            super::vector::TRACE as u64,
            super::vector::OWN_ALTREP as u64,
            super::vector::NO_FREEZE as u64,
            super::vector::ALTREP_STORAGE_MASK as u64,
            WEAK_CACHE as u64
        ]));
    }

    pub mod extptr {
        /// The address word holds a move-epoch tag, not an address: an odd
        /// integer, `(epoch << 1) | 1` ([`crate::Sexp::set_extptr_epoch`]),
        /// the C API's `R_hashtab` validity stamp (its `HT_VALIDATE`, which
        /// compares it with the heap's [`crate::Core::move_epoch`] and
        /// rehashes on a mismatch). A heap image writes the word as it is
        /// and refuses any other address outside the binary. Every address
        /// store clears it: [`crate::Sexp::set_extptr_addr`], and the C API's
        /// `R_SetExternalPtrAddr` and `R_ClearExternalPtr`.
        pub const EPOCH_TAG: u16 = 1 << 0;
        const _: () = assert!(super::super::disjoint(&[super::TYPE_BLIND as u64, EPOCH_TAG as u64]));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AltrepStorage {
    Contiguous,
    CompactSeq,
    DeferredString,
    PackageAltrep,
}

impl AltrepStorage {
    #[inline(always)]
    pub const fn decode(is_altrep: bool, extra: u16) -> Self {
        if !is_altrep {
            // Do not inspect `extra` here: callers such as `Ref::altrep_storage`
            // and `Ref::needs_rooted_altrep` run on arbitrary SEXPs (e.g.
            // `CHARSXP`, `ENVSXP`, `PROMSXP`, `SYMSXP`) whose `extra` bits
            // belong to type-specific namespaces outside `extra::vector`.
            return Self::Contiguous;
        }
        match extra & extra::vector::ALTREP_STORAGE_MASK {
            extra::vector::ALTREP_STORAGE_COMPACT_SEQ => Self::CompactSeq,
            extra::vector::ALTREP_STORAGE_DEFERRED_STRING => Self::DeferredString,
            other => {
                // Nobody writes 0b11 (`extra_bits` never emits it; C only
                // reads these bits), so any nonzero value here is header
                // corruption. The `PackageAltrep` fallback is deliberate and
                // safe even in release builds: it routes every read through
                // the rooted fallible `&mut Cx` tier rather than an inline
                // layout read.
                debug_assert!(
                    other == extra::vector::ALTREP_STORAGE_PACKAGE,
                    "robigo: unassigned ALTREP storage bits set in extra"
                );
                Self::PackageAltrep
            }
        }
    }

    #[inline(always)]
    pub const fn extra_bits(self) -> u16 {
        match self {
            Self::Contiguous | Self::PackageAltrep => extra::vector::ALTREP_STORAGE_PACKAGE,
            Self::CompactSeq => extra::vector::ALTREP_STORAGE_COMPACT_SEQ,
            Self::DeferredString => extra::vector::ALTREP_STORAGE_DEFERRED_STRING,
        }
    }

    #[inline(always)]
    pub const fn is_non_allocating(self) -> bool {
        matches!(self, Self::Contiguous | Self::CompactSeq)
    }

    #[inline(always)]
    pub const fn needs_rooted_access(self) -> bool {
        !self.is_non_allocating()
    }
}

pub const TABLE: &[(&str, u64)] = &[
    ("GRANULE", GRANULE as u64),
    ("HDR_OFF_TYPE", header::OFF_TYPE as u64),
    ("HDR_OFF_FLAGS", header::OFF_FLAGS as u64),
    ("HDR_OFF_GP", header::OFF_GP as u64),
    ("HDR_OFF_REFCNT", header::OFF_REFCNT as u64),
    ("HDR_OFF_EXTRA", header::OFF_EXTRA as u64),
    ("HDR_OFF_ATTRIB", header::OFF_ATTRIB as u64),
    ("HDR_SIZE", header::SIZE as u64),
    ("VEC_OFF_LEN", vector::OFF_LEN as u64),
    ("VEC_OFF_TRUELEN", vector::OFF_TRUELEN as u64),
    ("VEC_OFF_DATA", vector::OFF_DATA as u64),
    ("CHAR_OFF_HASH", charsxp::OFF_HASH as u64),
    ("CHAR_OFF_LEN", charsxp::OFF_LEN as u64),
    ("CHAR_OFF_TRUELEN", charsxp::OFF_TRUELEN as u64),
    ("CHAR_OFF_DATA", charsxp::OFF_DATA as u64),
    ("EXTDATA_OFF_PTR", extdata::OFF_PTR as u64),
    ("NODE_OFF_CAR", node::OFF_CAR as u64),
    ("NODE_OFF_CDR", node::OFF_CDR as u64),
    ("NODE_OFF_TAG", node::OFF_TAG as u64),
    ("FLAG_OBJECT", flags::OBJECT as u64),
    ("FLAG_ALTREP", flags::ALTREP as u64),
    ("FLAG_EXTDATA", flags::EXTDATA as u64),
    ("FLAG_IMMORTAL", flags::IMMORTAL as u64),
    ("FLAG_BARRIER", flags::BARRIER as u64),
    ("FLAG_FROZEN", flags::FROZEN as u64),
    ("EXTRA_SEEN_BY_C", extra::SEEN_BY_C as u64),
    ("EXTRA_EXTPTR_EPOCH_TAG", extra::extptr::EPOCH_TAG as u64),
    ("EXTRA_VEC_OWN_ALTREP", extra::vector::OWN_ALTREP as u64),
    ("EXTRA_VEC_ALTREP_STORAGE_MASK", extra::vector::ALTREP_STORAGE_MASK as u64),
    ("EXTRA_VEC_ALTREP_STORAGE_COMPACT_SEQ", extra::vector::ALTREP_STORAGE_COMPACT_SEQ as u64),
    ("EXTRA_VEC_ALTREP_STORAGE_DEFERRED_STRING", extra::vector::ALTREP_STORAGE_DEFERRED_STRING as u64),
    ("OWN_SEQ_INFO_LENGTH", own_seq::INFO_LENGTH as u64),
    ("OWN_SEQ_INFO_FIRST", own_seq::INFO_FIRST as u64),
    ("OWN_SEQ_INFO_INCREMENT", own_seq::INFO_INCREMENT as u64),
    ("GP_S4", gp::S4 as u64),
    ("GP_CHAR_HASHASH", gp::charsxp::HASHASH as u64),
    ("GP_CHAR_BYTES", gp::charsxp::BYTES as u64),
    ("GP_CHAR_LATIN1", gp::charsxp::LATIN1 as u64),
    ("GP_CHAR_UTF8", gp::charsxp::UTF8 as u64),
    ("GP_CHAR_CACHED", gp::charsxp::CACHED as u64),
    ("GP_CHAR_ASCII", gp::charsxp::ASCII as u64),
    ("GP_VEC_GROWABLE", gp::vector::GROWABLE as u64),
    ("GP_WEAKREF_READY_TO_FINALIZE", gp::weakref::READY_TO_FINALIZE as u64),
    ("GP_WEAKREF_FINALIZE_ON_EXIT", gp::weakref::FINALIZE_ON_EXIT as u64),
    ("GP_SYM_DDVAL", gp::sym::DDVAL as u64),
    ("GP_SYM_SPECIAL_SYMBOL", gp::sym::SPECIAL_SYMBOL as u64),
    ("GP_SYM_BINDING_LOCK", gp::sym::BINDING_LOCK as u64),
    ("GP_SYM_ACTIVE_BINDING", gp::sym::ACTIVE_BINDING as u64),
    ("GP_CELL_MISSING", gp::cell::MISSING as u64),
    ("GP_CELL_ASSIGNMENT_PENDING", gp::cell::ASSIGNMENT_PENDING as u64),
    ("GP_CELL_BINDING_LOCK", gp::cell::BINDING_LOCK as u64),
    ("GP_CELL_ACTIVE_BINDING", gp::cell::ACTIVE_BINDING as u64),
    ("GP_ENV_NO_SPECIAL_SYMBOLS", gp::env::NO_SPECIAL_SYMBOLS as u64),
    ("GP_ENV_FRAME_LOCK", gp::env::FRAME_LOCK as u64),
    ("GP_ENV_GLOBAL_FRAME", gp::env::GLOBAL_FRAME as u64),
    ("GP_CLOSURE_NOJIT", gp::closure::NOJIT as u64),
    ("GP_CLOSURE_MAYBEJIT", gp::closure::MAYBEJIT as u64),
];

#[repr(C)]
pub struct HeaderView {
    pub typ: u8,
    pub flags: u8,
    pub gp: u16,
    pub refcnt: u16,
    pub extra: u16,
    pub attrib: u64,
}

#[repr(C)]
pub struct VectorView {
    pub header: HeaderView,
    pub length: i64,
    pub truelength: i64,
}

#[repr(C)]
pub struct NodeView {
    pub header: HeaderView,
    pub car: u64,
    pub cdr: u64,
    pub tag: u64,
    pub aux: u64,
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(offset_of!(HeaderView, typ) == header::OFF_TYPE);
    assert!(offset_of!(HeaderView, flags) == header::OFF_FLAGS);
    assert!(offset_of!(HeaderView, gp) == header::OFF_GP);
    assert!(offset_of!(HeaderView, refcnt) == header::OFF_REFCNT);
    assert!(offset_of!(HeaderView, extra) == header::OFF_EXTRA);
    assert!(offset_of!(HeaderView, attrib) == header::OFF_ATTRIB);
    assert!(size_of::<HeaderView>() == header::SIZE);
    assert!(offset_of!(VectorView, length) == vector::OFF_LEN);
    assert!(offset_of!(VectorView, truelength) == vector::OFF_TRUELEN);
    assert!(size_of::<VectorView>() == vector::OFF_DATA);
    assert!(offset_of!(NodeView, car) == node::OFF_CAR);
    assert!(offset_of!(NodeView, cdr) == node::OFF_CDR);
    assert!(offset_of!(NodeView, tag) == node::OFF_TAG);
    assert!(offset_of!(NodeView, aux) == node::OFF_AUX);
    assert!(size_of::<NodeView>() == node::SIZE);
    assert!(charsxp::OFF_HASH + size_of::<u64>() <= header::SIZE);
    // every body and field boundary is granule- or word-aligned
    assert!(header::SIZE.is_multiple_of(GRANULE) && node::SIZE.is_multiple_of(GRANULE));
    assert!(vector::OFF_DATA.is_multiple_of(WORD) && charsxp::OFF_DATA.is_multiple_of(WORD));
};
