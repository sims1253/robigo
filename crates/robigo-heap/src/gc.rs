//! The collector and the allocation entry points: a non-moving
//! mark-region heap (blocks, size classes: `heap.rs`) with precise roots
//! (the embedder's [`Trace`] state, the precious set, weak references) and
//! a conservative scan of the C segments of the machine stack. Ported from
//! the bake-off's `mm-gc` (`experiments/memory`), which measured this
//! design against reference counting (`docs/ledger/memory.md`).
//!
//! **Allocation never collects** (docs/g3.md §3). The poll-only path
//! counts GNU R's heap sizes and, when the trigger is crossed, sets
//! [`GC_DUE`] in the poll word; it refuses ([`NeedGc`]) only what it cannot
//! serve without collecting (a limit, a refused mapping). Collections run
//! when the embedder asks for one, with its roots: at a safepoint
//! ([`Core::safepoint`]), before an allocation under `&mut Cx`
//! ([`Core::alloc_rooted`], [`Core::make_room`]), or explicitly
//! ([`Core::collect`]).
//!
//! **No Rust frame is ever scanned.** The conservative scan reads only C
//! segments: the frames of package code between a native entry, which
//! opens one (`robigo_heap_try_call65`), and the export it called, which
//! closes it ([`Core::close_scan_segment`]) before it may collect.
use crate::heap::{
    BLOCK, Block, CLASS_NONE, DATA_OFF, Heap, MAX_MEDIUM, OWNER_EMPTY, OWNER_NONE, Remembered, SIZES, START_WORDS,
    remembered_of,
};
use crate::heapsize::{HeapSizes, vec_cells};
use crate::layout::{GRANULE, charsxp, charsxp_bytes, data_off, extdata, granule_round, header, node};
use crate::trace::{Trace, Visitor};
use crate::types::*;
use crate::{Sexp, flags, gp, hash_bytes, is_vector_type};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

pub(crate) mod audit;
mod diag;
mod freeze;
pub(crate) mod image;
mod mover;
pub use diag::PinReportTo;
pub use freeze::{FreezeEvents, LateFreezeStats};
pub use mover::POISON_TYPE;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

/// Free slots or bump space left in a block (the sweep re-lists such
/// blocks: it resets the allocation cursors, and a block left off every
/// list would keep its unused space until all its objects died).
///
/// # Safety
/// `b` must be a block of this heap assigned to a size class.
unsafe fn block_has_room(b: *mut Block) -> bool {
    // SAFETY: the caller's contract: an assigned header, a valid class index.
    unsafe {
        !(*b).freelist.is_null() || (*b).bump_next + (SIZES[(*b).class as usize] / GRANULE) as u32 <= (*b).granules
    }
}

/// `alloc_vector` of a type without elements: tracing the result would read
/// its length word as a car.
#[cold]
#[inline(never)]
#[track_caller]
fn not_a_vector_type(t: u8) -> ! {
    panic!("robigo: SEXPTYPE {t} is not a vector type")
}

/// A vector's allocation: its bytes (header included, rounded to 16) and
/// GNU R's count of its data in VECRECs, or None past the address space.
fn vector_size(t: u8, n: usize) -> Option<(usize, usize)> {
    Some((crate::layout::vector_bytes(t, n)?, vec_cells(t, n)))
}

fn vecrecs_saturating(t: u8, n: usize) -> usize {
    n.saturating_mul(crate::elt_size(t)).div_ceil(8)
}

fn request_cells(req: NeedGc) -> Result<usize, AllocError> {
    let (t, n) = (req.sexptype(), req.length());
    if t == NeedGc::SLOT_FRAME {
        return Ok(crate::slots::frame_cells(n));
    }
    if !is_vector_type(t) {
        return Ok(0);
    }
    // (a CHARSXP's cells count its NUL: vec_cells adds it; a saturated
    // length is past the address space)
    vector_size(t, n)
        .filter(|_| n as u64 != NeedGc::LENGTH)
        .map(|(_, cells)| cells)
        .ok_or(AllocError::CannotAllocate { vecrecs: vecrecs_saturating(t, n) })
}

pub type ReleaseFn = unsafe extern "C" fn(usize);

// Stored at OFF_EXTDATA_RELEASE of EXTDATA objects, which C can see: one
// word, and null for None (a guarantee of `Option<fn>`, so capi's disarming
// write of 0 is `None`).
const _: () = assert!(std::mem::size_of::<Option<ReleaseFn>>() == std::mem::size_of::<usize>());

/// Take an EXTDATA object's release call, leaving `None` in its place: the
/// call is spent once taken, so of the sweep that finds the object dead and
/// the heap's drop, whichever takes it first is the only one to run it
/// (also when a panic unwinds out of a collection and the heap is dropped
/// mid-sweep).
///
/// # Safety
/// `p` must be an object made by [`Core::alloc_extdata`] (flag EXTDATA)
/// whose slot has not been reused.
#[inline]
unsafe fn take_extdata_release(p: *mut u8) -> Option<(ReleaseFn, usize)> {
    // SAFETY: the caller's contract: an EXTDATA object has its owner word
    // and its `Option<ReleaseFn>` at these offsets (`alloc_extdata`).
    unsafe {
        let rel = std::ptr::replace(p.add(extdata::OFF_RELEASE) as *mut Option<ReleaseFn>, None)?;
        Some((rel, *(p.add(extdata::OFF_OWNER) as *const u64) as usize))
    }
}

/// The poll word's bit the allocator sets when a collection is due (docs/g3.md
/// §3 item 1: `cx.poll |= GC_DUE`). The heap owns this bit only: the
/// embedder may keep other reasons to stop in the same word
/// ([`Core::set_poll_word`]).
pub const GC_DUE: u32 = 1;

/// Poll-word bit reserved for profiler sampling (`Rprof`, `#138`): set by the
/// async-signal-safe `SIGPROF` handler or timer, cleared and served at the
/// next [`Core::safepoint`] / `Cx::serve_poll`.
pub const PROF_DUE: u32 = 1 << 1;

pub const JIT_RETIRE_DUE: u32 = 1 << 2;

/// The size from which an allocation under `&Cx` should go through
/// [`Core::alloc_rooted`] instead (docs/g3.md §3 item 3; measured, starting
/// at 1 MiB): a `&Cx` request this large made while a collection is due is
/// counted ([`GcStats::large_while_due`]), and fails CI. A slot frame
/// ([`Core::alloc_slot_frame`]) this large is never counted: it is refused
/// ([`NeedGc::SLOT_FRAME`]) where `alloc_rooted` would collect first, and
/// its maker collects and retries; with collections inhibited, when none
/// can run first, it is made and the collection waits.
pub const LARGE: usize = 1 << 20;

/// E4's overshoot bound (docs/g3.md §15.3): the bytes allocated between a
/// collection coming due and the collection that serves it stay below
/// max(32 MiB, 10% of the live heap).
pub fn overshoot_bound(live_bytes: u64) -> u64 {
    (32u64 << 20).max(live_bytes / 10)
}

/// An allocation the poll-only path refused: it could not be served
/// without collecting first, or at all (a vector or node limit, a refused
/// mapping, a size past the address space). The request, so that the
/// caller can retry exactly it through `&mut Cx` ([`Core::make_room`],
/// [`Core::alloc_rooted`]), where the answer is a collection or GNU R's
/// error ([`AllocError`]); docs/g3.md §3 item 5.
///
/// One word, so that `Result<Sexp, NeedGc>` comes back in two registers:
/// the SEXPTYPE in the top byte, the length below. A length of 2^56 or
/// more (no R vector has one: `R_XLEN_T_MAX` is 2^52) is kept as 2^56 - 1,
/// past the address space either way.
#[must_use = "an allocation failed: retry it through &mut Cx"]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NeedGc(u64);

impl NeedGc {
    const LENGTH: u64 = (1 << 56) - 1;

    /// The `sexptype` of a refused slot frame ([`Core::alloc_slot_frame`]),
    /// whose `length` is its slots: no object has this type.
    pub const SLOT_FRAME: u8 = 0xfe;

    /// A request for `length` elements of SEXPTYPE `sexptype`. For a node,
    /// `length` is 1; for an external-data vector, which GNU R counts as a
    /// node, 0; for a CHARSXP, its bytes without the NUL; for a slot frame
    /// ([`NeedGc::SLOT_FRAME`]), its slots.
    #[inline(always)]
    pub const fn new(sexptype: u8, length: usize) -> NeedGc {
        let n = if length as u64 > Self::LENGTH { Self::LENGTH } else { length as u64 };
        NeedGc((sexptype as u64) << 56 | n)
    }

    pub const fn sexptype(self) -> u8 {
        (self.0 >> 56) as u8
    }

    /// The number of elements requested (2^56 - 1 for any larger number).
    pub const fn length(self) -> usize {
        (self.0 & Self::LENGTH) as usize
    }

    pub fn vecrecs(self) -> usize {
        let (t, n) = (self.sexptype(), self.length());
        if t == Self::SLOT_FRAME { crate::slots::frame_cells(n) } else { vecrecs_saturating(t, n) }
    }
}

impl std::fmt::Debug for NeedGc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeedGc").field("sexptype", &self.sexptype()).field("length", &self.length()).finish()
    }
}

/// An allocation that failed after collecting: GNU R's errors (memory.c),
/// which the embedder raises with no call (`errorcall(R_NilValue, ...)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocError {
    VectorMemory {
        limit: Option<usize>,
    },
    ConsMemory {
        limit: Option<usize>,
    },
    /// The system refused the memory, or the size does not fit in the
    /// address space: the request's vector size in 8-byte VECRECs.
    CannotAllocate {
        vecrecs: usize,
    },
    MemoryExhausted,
}

impl AllocError {
    // R: memory.c:mem_err_heap, mem_err_cons, allocVector3 (`! success`)
    pub fn message(&self) -> String {
        match *self {
            AllocError::VectorMemory { limit: None } => "vector memory exhausted".to_string(),
            AllocError::VectorMemory { limit: Some(bytes) } => {
                let mut l = bytes as f64 / 1024.0;
                let mut unit = "Kb";
                if l > 1024.0 * 1024.0 {
                    l /= 1024.0 * 1024.0;
                    unit = "Gb";
                } else if l > 1024.0 {
                    l /= 1024.0;
                    unit = "Mb";
                }
                format!("vector memory limit of {l:.1} {unit} reached, see mem.maxVSize()")
            }
            AllocError::ConsMemory { limit: None } => "cons memory exhausted".to_string(),
            AllocError::ConsMemory { limit: Some(n) } => {
                format!("cons memory limit of {n} nodes reached, see mem.maxNSize()")
            }
            // R: memory.c:mem_err_malloc
            AllocError::MemoryExhausted => "memory exhausted".to_string(),
            AllocError::CannotAllocate { vecrecs } => {
                let dsize = vecrecs as f64 * 8.0 / 1024.0;
                if dsize > 1024.0 * 1024.0 {
                    format!("cannot allocate vector of size {:.1} Gb", dsize / 1024.0 / 1024.0)
                } else if dsize > 1024.0 {
                    format!("cannot allocate vector of size {:.1} Mb", dsize / 1024.0)
                } else {
                    format!("cannot allocate vector of size {dsize:.0} Kb")
                }
            }
        }
    }
}

impl std::fmt::Display for AllocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for AllocError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Safepoint {
    Entry,
    Loop,
    Return,
    PollAlloc,
    Rooted,
    Retry,
    Export,
    Explicit,
}

impl Safepoint {
    pub const COUNT: usize = 8;
    pub const ALL: [Safepoint; Safepoint::COUNT] = [
        Safepoint::Entry,
        Safepoint::Loop,
        Safepoint::Return,
        Safepoint::PollAlloc,
        Safepoint::Rooted,
        Safepoint::Retry,
        Safepoint::Export,
        Safepoint::Explicit,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Safepoint::Entry => "entry",
            Safepoint::Loop => "loop",
            Safepoint::Return => "return",
            Safepoint::PollAlloc => "poll_alloc",
            Safepoint::Rooted => "alloc_rooted",
            Safepoint::Retry => "retry",
            Safepoint::Export => "export",
            Safepoint::Explicit => "explicit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatsMode {
    Off,
    Report,
    Check,
}

impl StatsMode {
    fn from_env() -> StatsMode {
        match robigo_inputs::var("ROBIGO_GC_STATS").as_deref() {
            Ok("check") => StatsMode::Check,
            Ok("") | Ok("0") | Err(_) => StatsMode::Off,
            Ok(_) => StatsMode::Report,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GcStats {
    pub allocs: u64,
    pub bytes_allocated: u64,
    pub collections: u64,
    pub frees: u64,
    /// The bytes and objects of this heap's memory the last sweep kept:
    /// not the process-shared constants and symbols, which `nodes_in_use`
    /// (GNU R's count) includes.
    pub live_bytes: u64,
    pub live_objects: u64,
    pub collect_total_ns: u64,
    pub collect_max_pause_ns: u64,
    pub minor_collections: u64,
    pub major_collections: u64,
    pub pauses_ns: Vec<u64>,
    pub collections_by_kind: [u64; Safepoint::COUNT],
    pub max_overshoot: u64,
    pub max_overshoot_live: u64,
    pub total_overshoot: u64,
    pub overshoot_over_bound: u64,
    pub large_while_due: u64,
    pub largest_while_due: u64,
    pub by_type: [(u64, u64); 32],
    pub moved: u64,
    pub pin_hits: u64,
}

fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut n: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        n = (n * 10 + (b - b'0') as i64).min(i32::MAX as i64 + 1);
    }
    (if neg { -n } else { n }).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

// R: memory.c:init_gctorture (R_GCTORTURE, R_GCTORTURE_WAIT; robigo's
// ROBIGO_GCTORTURE is read when R_GCTORTURE is not set)
fn torture_from_env() -> (i32, i32) {
    let Some(arg) = robigo_inputs::var("R_GCTORTURE").or_else(|_| robigo_inputs::var("ROBIGO_GCTORTURE")).ok() else {
        return (0, 0);
    };
    let gap = atoi(&arg);
    if gap <= 0 {
        return (0, 0);
    }
    let wait = robigo_inputs::var("R_GCTORTURE_WAIT").map(|w| atoi(&w)).unwrap_or(0);
    (if wait > 0 { wait } else { gap }, gap)
}

/// `ROBIGO_TORTURE_BUDGET=N,G`: a test hook, not a GNU R setting. The
/// environment's torture (gctorture's forced collections; robigo-rtcore's
/// `ROBIGO_RETRY_TORTURE` refusals) runs in full for its first `N` events,
/// then at every `G`-th: a long loop meets the same allocation sites
/// millions of times, and its later rounds repeat its first. Unset or empty
/// (the default): every event. A torture the program sets itself
/// (`gctorture(TRUE)`) is never thinned.
#[derive(Clone, Copy, Debug)]
pub struct TortureBudget {
    full: u64,
    gap: u64,
    seen: u64,
}

impl TortureBudget {
    pub const UNLIMITED: Self = Self { full: u64::MAX, gap: 1, seen: 0 };

    pub fn new(full: u64, gap: u64) -> Self {
        assert!(gap > 0, "robigo: a torture budget's gap is at least 1");
        Self { full, gap, seen: 0 }
    }

    pub fn from_env() -> Self {
        let Ok(v) = robigo_inputs::var("ROBIGO_TORTURE_BUDGET") else { return Self::UNLIMITED };
        if v.is_empty() {
            return Self::UNLIMITED;
        }
        match v.split_once(',').map(|(n, g)| (n.parse(), g.parse())) {
            Some((Ok(n), Ok(g))) if g > 0 => Self::new(n, g),
            _ => panic!("robigo: ROBIGO_TORTURE_BUDGET={v:?} is not \"N,G\" (G at least 1)"),
        }
    }

    pub fn fires(&mut self) -> bool {
        let fires = self.next_fires();
        self.seen += 1;
        fires
    }

    fn next_fires(&self) -> bool {
        self.seen < self.full || (self.seen + 1 - self.full).is_multiple_of(self.gap)
    }
}

/// `ROBIGO_TORTURE_AFTER_START`: a test hook, not a GNU R setting. `1`
/// asks the embedder that arms it (robigo-rt's front end: where it arms
/// `ROBIGO_FAIL_ALLOC_AT`) to hold the environment's gctorture
/// (`R_GCTORTURE`, `ROBIGO_GCTORTURE`) and `ROBIGO_GC_MOVE`'s moves through
/// the start ([`Core::hold_torture_until_armed`], then
/// [`Core::arm_after_start`]), so a torture run does not torture every
/// case's start. The heap never reads it itself: an embedder that would not
/// arm must not hold. Unset (the default) is GNU R's: InitMemory reads the
/// torture settings, and the whole start runs under them.
///
/// # Panics
/// On a value other than unset, empty, `0` or `1`.
pub fn torture_after_start_from_env() -> bool {
    match robigo_inputs::var("ROBIGO_TORTURE_AFTER_START").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_TORTURE_AFTER_START={other:?} is neither \"0\" nor \"1\""),
    }
}

/// Whether the environment turns gctorture on, read as the heap reads it
/// at its creation (InitMemory's init_gctorture: `R_GCTORTURE`, else
/// `ROBIGO_GCTORTURE`, a positive gap after atoi).
pub fn gctorture_from_env() -> bool {
    torture_from_env().1 > 0
}

/// The heap's logical peaks under `ROBIGO_GC_STATS`, in bytes: what the
/// heap's own bookkeeping says, never where the kernel or the allocator put
/// anything, so the same allocation sequence gives the same figures.
///
/// Bytes in use are the objects allocated and not swept (the last sweep's
/// live bytes, slot classes and large chunks, plus what was allocated since,
/// requests rounded to 16) and the claimed blocks' headers. Objects are
/// freed only by a collection's sweep, and chunks are acquired only by
/// allocation and released only by a collection, so between two
/// collections both grow: sampled at each collection's start and at the
/// report, the maxima are the peaks, not an approximation of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Peaks {
    pub in_use: u64,
    pub objects: u64,
    pub block_overhead: u64,
    pub large: u64,
    pub chunks_mapped: u64,
}

#[cfg(test)]
const SWEPT_SKIPPED: usize = 0;
#[cfg(test)]
const SWEPT_PARTLY: usize = 1;
#[cfg(test)]
const SWEPT_EMPTY: usize = 2;

/// `R_PreserveObject` / `R_ReleaseObject` multiset: O(1) insert and release,
/// preserving exact duplicate counts and forwarding keys under `gc_move`.
#[derive(Default)]
pub(super) struct PreciousSet {
    counts: HashMap<Sexp, u32, BuildFx>,
}

impl PreciousSet {
    #[inline]
    pub(super) fn insert(&mut self, x: Sexp) {
        let e = self.counts.entry(x).or_insert(0);
        *e = e.checked_add(1).expect("robigo: R_PreserveObject count overflow");
    }

    #[inline]
    pub(super) fn remove(&mut self, x: Sexp) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.counts.entry(x) {
            let c = e.get_mut();
            if *c <= 1 {
                e.remove();
            } else {
                *c -= 1;
            }
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.counts.len()
    }

    #[inline]
    pub(super) fn keys(&self) -> impl Iterator<Item = Sexp> + '_ {
        self.counts.keys().copied()
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = (Sexp, u32)> + '_ {
        self.counts.iter().map(|(&k, &v)| (k, v))
    }

    pub(super) fn forward(&mut self, v: &mut dyn Visitor) {
        if self.counts.is_empty() {
            return;
        }
        let old = std::mem::take(&mut self.counts);
        let mut next = HashMap::with_capacity_and_hasher(old.len(), BuildFx::default());
        for (mut x, count) in old {
            v.edge(&mut x);
            *next.entry(x).or_insert(0) += count;
        }
        self.counts = next;
    }
}

pub struct Core {
    heap: Heap,
    #[cfg(test)]
    panic_at: tests::PanicAt,
    #[cfg(test)]
    sweep_kinds: [u64; 3],
    mark_stack: Vec<Sexp>,
    /// the collection's number: large objects are marked by storing it in
    /// their chunk's header (no clearing between collections)
    epoch: u64,
    /// the epoch of the most recent major (full) collection (starts at 1 so
    /// freshly allocated large chunks with epoch 0 are young): a large chunk
    /// with stored epoch >= `full_epoch` is marked (old or marked in this
    /// collection).
    full_epoch: u64,
    gen_gc_enabled: bool,
    minor_since_major: u32,
    next_major: bool,
    /// True when block `marks` bitmaps retain sticky mark bits from the
    /// previous collection and must be cleared before the next major mark.
    has_sticky_marks: bool,
    arm_barriers: bool,
    young_chars: Vec<Sexp>,
    /// Mortal old pointer-bearing vectors (`VECSXP`/`STRSXP`/`EXPRSXP`) whose
    /// writable payload C may hold (`extra::SEEN_BY_C`), rescanned on every
    /// minor collection and rebuilt on every major collection (Ruby RGenGC
    /// write-barrier-unprotected rule, docs/core.md §11).
    unprotected_old: Vec<Sexp>,
    /// Lazy O(1) membership index for `unprotected_old`, populated only once
    /// `unprotected_old.len() > 16`.
    unprotected_old_set: HashSet<Sexp, BuildFx>,
    /// True while the embedder has any live object with RDEBUG/RSTEP/RTRACE
    /// set; when true, `on_death` counts collected flagged objects so minor
    /// GCs keep counts exact without scanning the full old heap.
    watch_debug_trace: bool,
    dead_debug: u32,
    dead_fun_trace: u32,
    dead_rtrace: u32,
    in_minor_mark: bool,
    /// Set by `mark_obj` during minor tracing when it touches a non-tenured
    /// (`age < 2`) large chunk, so the parent stays in `old_dirty` until the
    /// large chunk is either freed or tenured.
    saw_young_large: bool,
    /// Mortal parents that pointed to an `age < 2` large chunk during a minor
    /// collection, kept in `old_dirty` for the next minor collection.
    keep_dirty: Vec<Sexp>,
    alloc_since_gc: usize,
    sizes: HeapSizes,
    /// cached CHARSXPs marked by this collection, and immortal ones: when
    /// they add up to the table's size nothing in it died, and the prune
    /// (a cache miss per entry: 1.3 s for 10M strings) is skipped
    marked_chars: usize,
    immortal_chars: usize,
    /// Positive: safepoints do not collect, and a collection due stays due
    /// (GNU R's `R_GCEnabled` off: `R_gc_internal` postpones). Allocation
    /// never collects either way; [`Core::collect`] still does.
    pub gc_inhibit: u32,
    collecting: bool,
    /// a panic unwound out of a collection's marking or moving: objects may
    /// be forwarded copies and marks half set, so no collection runs again
    /// (the heap can only be dropped)
    poisoned: bool,
    #[cfg(feature = "test-support")]
    fault_panic_on_collect: bool,
    /// A collection is due: the poll-only path crossed the trigger, or
    /// gctorture's countdown ran out. Mirrored in the poll word's
    /// [`GC_DUE`]; cleared by the collection that serves it.
    due: bool,
    due_at: usize,
    poll: Option<NonNull<AtomicU32>>,
    own_poll: AtomicU32,
    stats_mode: StatsMode,
    peaks: Peaks,
    stack_top: usize,
    stack_lo: usize,
    /// The open C segment: the frames of package code that a native entry
    /// called (`robigo_heap_try_call65` sets its top at the routine's stack
    /// arguments, and its routine), up to the export it calls in turn, which
    /// closes the segment before it may collect. A top of 0: no C code
    /// runs, or its segment is closed. See [`Core::close_scan_segment`].
    open: OpenSegment,
    /// The closed C segments, innermost first: C code that called an
    /// export (see [`Core::close_scan_segment`]). The nodes live in the
    /// exports' frames.
    scan_chain: *const ScanSegment,
    /// gctorture (memory.c's gc_force_wait, gc_force_gap): while
    /// `force_wait > 0`, every allocation counts it down and collects when
    /// it reaches 0, then waits `force_gap` allocations for the next one;
    /// freed slots are poisoned while `force_gap > 0` (R_GCTORTURE)
    force_wait: i32,
    force_gap: i32,
    torture_budget: TortureBudget,
    fail_at: u64,
    fail_armed: bool,
    fail_seen: u64,
    pub stats: GcStats,

    // the immortal constants
    nil: Sexp,
    na_string: Sexp,
    blank_string: Sexp,
    unbound: Sexp,
    missing_arg: Sexp,

    chars: crate::chars::CharTable,
    syms: crate::symtab::SymTable,
    /// each symbol's PRINTNAME in this heap, by its (global) id: a CHARSXP
    /// of this heap's cache, immortal (null: not installed here). Symbols
    /// are shared and immutable, a PRINTNAME is what R code sees of a name,
    /// so it is the isolate's (H5, §4 (B)): GNU R's one CHARSXP per string
    /// holds in every isolate.
    printnames: crate::image::buf::SexpBuf,
    arena_nodes: usize,

    /// R_PreserveObject's multiset (O(1) preserve and release).
    precious: PreciousSet,
    refusal: Option<AllocError>,

    gc_reporting: bool,
    gc_report: Vec<u8>,
    profmem_threshold: usize,
    profmem_cb: Option<(fn(*const (), usize), *const ())>,
    gctime_enabled: bool,
    gctimes: [f64; 5],
    gcstarttimes: [f64; 5],
    call65_plain: bool,
    gc_move: bool,
    /// Under `gc_move`: collections may move. Off from the core's creation
    /// to [`Core::arm_after_start`] under `ROBIGO_TORTURE_AFTER_START=1`:
    /// the mode's bookkeeping (what C was handed, no freeze) runs from the
    /// creation, only the moves wait, and the young:N count starts at the
    /// arming (every object made before it is young then).
    moves_armed: bool,
    torture_held: Option<(i32, i32)>,
    /// `ROBIGO_GC_MOVE=young:N`'s state (`mover.rs`), boxed: the debug
    /// collector's, kept out of the core's own layout.
    young: Box<mover::Young>,
    /// Under `gc_move`, the chunks of the large objects the last
    /// collection moved, without access until the next one gives them back.
    quarantine: Vec<crate::heap::Chunk>,
    diag: Option<Box<diag::Diag>>,
    freeze_on: bool,
    boot_boundary: Option<Box<freeze::BootBoundary>>,
    frozen: crate::image::buf::SexpBuf,
    pending_unfreeze: Vec<Sexp>,
    path_snapshot: Option<Vec<usize>>,
    frozen_passes: u64,
    freeze_events: freeze::FreezeEvents,
    late: freeze::LateFreeze,
    collections_after_boundary: u64,
    stale_frozen: usize,
    /// The lazy freeze ran at its boundary (`freeze_at_boundary`): the
    /// boundary is drawn once (`Core::boundary_drawn`).
    boundary_done: bool,
    /// `ROBIGO_GC_FREEZE_CHECK=N[,M[,K]]`: the freeze's invariant checked at
    /// every N-th collection (1: every one; 0: never): there, the direct
    /// loop (every frozen object's ordinary children marked), whose defect,
    /// a missed barrier, is transient (the next sweep frees the child).
    /// Under gctorture the period keeps a run's cost near a plain one's, as
    /// `ROBIGO_GC_MOVE=young:N`'s does. The first collection with a frozen
    /// set is checked whatever the count and restarts it, so the later
    /// checks fall every N collections after it (with N alone too).
    freeze_check: u32,
    /// `M` (default 1): the persistent-state parts, a "full check", at the
    /// first collection with a frozen set (checked whatever the period: the
    /// freezing collection) and then at every M-th checked collection:
    /// I2 and I3 (`check_frozen_reach`), whose defects stay until the next
    /// pass or for good, and the independent trace's comparison (the bar's
    /// (c)), whose defect (a child marked but never traced) is systematic
    /// and whose cost grows with the live set, the stack's depth included.
    /// Every process gets one (the 2026-11-21 check ledger's note of
    /// 2026-11-24).
    freeze_full: u32,
    /// `K` (default 0: no growth): once `stats.collections >= K` (after the
    /// process's first `K` collections), the check period widens from `N` to
    /// `4N` (saturating). Full checks stay at every `M`-th checked
    /// collection, so they thin with the period. Leaves every case below `K`
    /// collections untouched while cutting E3's few >1M-collection outliers.
    freeze_grow: u64,
    freeze_check_count: u32,
    freeze_checks: u64,
    freeze_checks_frozen: u64,
    freeze_full_checks: u64,
    freeze_full_now: bool,
    freeze_checking: bool,
    freeze_reach: Vec<Sexp>,
    /// GNU R's `R_weak_refs`: the weak references (WEAKREFSXP) not yet
    /// finalized, ready ones (`READY_TO_FINALIZE`, their key dead or the
    /// session ending) included, oldest first (`R_weak_refs` reversed).
    /// A reference leaves it when its finalizer is about to run
    /// ([`Core::pop_finalizable_before`]): a null entry until the pass
    /// ends, so a pass's positions never move and taking one out is O(1)
    /// (a removal would shift every newer one: a pass quadratic in the
    /// list). Every walk of the list skips them.
    weak_refs: Vec<Sexp>,
    finalizers_pending: bool,
    releases: Vec<(ReleaseFn, usize)>,
    /// The store barrier's log ([`Sexp::store`]): immortal objects
    /// something was stored into (a symbol's value, attributes set on a
    /// shared constant), traced on every collection. Each is logged once:
    /// the log clears the object's [`flags::BARRIER`]. Its own allocation,
    /// which every block header points at ([`crate::heap::Remembered`]).
    remembered: Box<Remembered>,
    /// What [`Core::move_epoch`] adds to the moving collections: a heap
    /// loaded from an image starts one past its writer's epoch.
    move_epoch_base: u64,
    /// The image this heap was loaded from (`crate::image`): its mapping,
    /// which holds the image's blocks until the heap ends. Last, so that
    /// every other field (the heap's chunk list among them) drops first.
    image: Option<crate::image::map::Mapping>,
}

/// The store barrier's slow path, which then does the store: `x` has
/// [`flags::BARRIER`] set. Logs
/// `x` in its heap's remembered set and clears the bit, so `x` is logged
/// once. A generational collector adds its old-to-young check here
/// (GNU R's CHECK_OLD_TO_NEW).
///
/// # Safety
/// `x` must be a live object of a live heap, on that heap's thread, and
/// no reference into the remembered set may be live (only `collect` takes
/// one, and nothing stores while it runs).
// R: memory.c:CHECK_OLD_TO_NEW (old_to_new)
#[cold]
#[inline(never)]
pub(crate) unsafe fn store_slow(x: Sexp, slot: *mut Sexp, v: Sexp) {
    // SAFETY: the caller's contract (`Sexp::store`'s): the old value is
    // null or live.
    unsafe {
        if x.flags() & flags::FROZEN != 0 {
            note_overwritten_in(x, slot, v);
            queue_late(x, slot, v);
        }
        if x.flags() & flags::BARRIER != 0 {
            barrier_slow(x);
        } else if crate::shared::is_shared(x) {
            shared_store();
        }
        x.store_counted(slot, v);
    }
}

/// The late freeze's candidate source (a) (`gc/freeze.rs`,
/// `Core::freeze_late`): a store of an object `v` into frozen `x` that is
/// a promise's value queues the promise, so that the next collection may
/// freeze the value with it if it was fetched (`Core::note_fetched`). Only
/// while the late freeze is on; not twice in a row; at most
/// [`LateQueue::MAX`] entries, the rest dropped and counted. The
/// collection re-reads every condition, so a value replaced or unboxed
/// since (`set_promise_unboxed` stores no object) fails there.
///
/// # Safety
/// As for [`store_slow`]; `x` is frozen.
#[inline]
unsafe fn queue_late(x: Sexp, slot: *mut Sexp, v: Sexp) {
    // SAFETY: the caller's contract: `x` is a live frozen object of a live
    // heap, whose header names its remembered set, which no one else
    // borrows outside a collection; `v` is null or live.
    unsafe {
        let q = &(*remembered_of(x.0)).3;
        if !q.on.get()
            || x.typ() != PROMSXP
            || !std::ptr::eq(slot.cast::<u64>(), x.word(crate::layout::promise::OFF_VALUE))
            || v.is_null()
            || v.flags() & flags::IMMORTAL != 0
        {
            return;
        }
        let list = &mut *q.list.get();
        if list.last() == Some(&x) {
            return;
        }
        if list.len() >= crate::heap::LateQueue::MAX {
            q.drops.set(q.drops.get() + 1);
            return;
        }
        list.push(x);
        q.pushes.set(q.pushes.get() + 1);
    }
}

/// [`note_overwritten`] for a store of `v` into frozen `x` at `slot`. A
/// frozen promise's PRENV cleared over a pinned lazy-load frame (forcing one
/// of base's promises, step 2's (b)) takes no note while another counted
/// promise uses the frame: a counted promise is one the freeze roots show
/// directly (a base binding's value), so it reaches the frame by a path
/// that does not go through the frame (Sol step 2 r5 S18), and removing it
/// from those roots is noted itself. The frame's count drops, and the last
/// counted promise's clear unpins it with a note, so the next pass decides
/// the frame as GNU R's collector would once every promise using it was
/// forced (Sol step 2 r4 S15). Writing the frame back is no clear (r5 S20).
/// The count is a lower bound between walks: an uncounted promise (one the
/// frame binds itself) clearing its PRENV takes one as well, which can only
/// bring the pass early, never miss it (r6 S21).
///
/// # Safety
/// As for [`store_slow`]; `x` is frozen.
#[inline]
unsafe fn note_overwritten_in(x: Sexp, slot: *mut Sexp, v: Sexp) {
    // SAFETY: the caller's contract; a frozen object is in a block or large
    // chunk of its heap, whose header names its remembered set, which no
    // one else borrows outside a collection.
    unsafe {
        let old = *slot;
        if old.is_null() || old.flags() & flags::FROZEN == 0 || old == v {
            return;
        }
        let r = &*remembered_of(old.0);
        let pins = &mut *r.2.get();
        if !pins.is_empty()
            && x.typ() == PROMSXP
            && x.promise_tag() == 0
            && std::ptr::eq(slot.cast::<u64>(), x.word(crate::layout::promise::OFF_ENV))
            && let Some(i) = pins.iter().position(|p| p.0 == old)
        {
            pins[i].1 = pins[i].1.saturating_sub(1);
            if pins[i].1 != 0 {
                return;
            }
            pins.swap_remove(i);
        }
        r.note(Remembered::DIRTY);
    }
}

/// The barrier of [`crate::Sexp::store_uncounted`]. Its old word may hold
/// raw bits (an argument alias's slot), so it is not read: a store into a
/// frozen object through it is noted as dirty whatever it overwrites.
///
/// # Safety
/// As for [`store_slow`].
#[cold]
#[inline(never)]
pub(crate) unsafe fn barrier_only(x: Sexp) {
    // SAFETY: the caller's contract.
    unsafe {
        if x.flags() & flags::FROZEN != 0 {
            (*remembered_of(x.0)).note(Remembered::DIRTY);
        }
        if x.flags() & flags::BARRIER != 0 {
            barrier_slow(x);
        } else if crate::shared::is_shared(x) {
            shared_store();
        }
    }
}

/// Log `x` once in its heap's remembered set (C's first writable `DATAPTR`
/// of a frozen vector of objects: `Core::remember`).
///
/// # Safety
/// As for [`store_slow`]; `x` has `BARRIER`.
pub(crate) unsafe fn log_once(x: Sexp) {
    // SAFETY: the caller's contract.
    unsafe { barrier_slow(x) }
}

/// A frozen value `old` was overwritten (in a frozen object, or in a freeze
/// root: a base binding, an `.Internal`'s slot): an edge left the frozen graph,
/// so the next collection runs the frozen-reachability pass. Nothing for
/// any other value (an ordinary or immortal one removes no frozen edge).
///
/// # Safety
/// `old` is null or a live object.
#[inline]
pub unsafe fn note_overwritten(old: Sexp) {
    // SAFETY: the caller's contract; a frozen object is in a block or large
    // chunk of its heap, whose header names its remembered set, which no
    // one else borrows outside a collection.
    unsafe {
        if !old.is_null() && old.flags() & flags::FROZEN != 0 {
            (*remembered_of(old.0)).note(Remembered::DIRTY);
        }
    }
}

#[cold]
#[inline(never)]
fn shared_store() -> ! {
    panic!(
        "robigo: a store into a shared immutable object (R_NilValue, NA_STRING, R_BlankString, R_UnboundValue, R_MissingArg)"
    )
}

/// # Safety
/// As for [`store_slow`].
#[inline(always)]
unsafe fn barrier_slow(x: Sexp) {
    // SAFETY: the caller's contract: `x` is live, so its header and its
    // block's header are readable, and the remembered set is not borrowed.
    unsafe {
        // a shared object is never written: refused before any write
        if crate::shared::is_shared(x) {
            shared_store();
        }
        x.set_flag_raw(flags::BARRIER, false);
        // A CHARSXP has nothing to trace, and must not be: `trace` would
        // count it in `marked_chars` on top of `immortal_chars`, and with
        // the sum inflated `prune_chars` could skip a table with dead
        // entries.
        if x.typ() == CHARSXP {
            return;
        }
        let r = remembered_of(x.0);
        if x.flags() & flags::IMMORTAL != 0 {
            (*(*r).0.get()).push(x);
        } else {
            (*(*r).4.get()).push(x);
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);
impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = (self.0.rotate_left(5) ^ hash_bytes(bytes) as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    #[inline]
    fn write_u32(&mut self, w: u32) {
        self.0 = (self.0.rotate_left(5) ^ w as u64).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    #[inline]
    fn write_usize(&mut self, w: usize) {
        self.0 = (self.0.rotate_left(5) ^ (w as u64 >> 4)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}
pub type BuildFx = std::hash::BuildHasherDefault<FxHasher>;

#[inline(always)]
fn stack_pointer() -> usize {
    let marker = 0usize;
    std::hint::black_box(&marker) as *const usize as usize
}

/// Can a word one past the end of `p`'s allocation be a C loop bound over
/// `p`'s data (`REAL(x) + n`)? Only if `p` is a standard vector with its
/// data inline. One at the end of a node, an environment or an external
/// pointer is a pointer to the next slot's object (or a stale one), and it
/// kept a dead neighbour's finalizer from running (capi
/// `weak-keys-collections`, ledger 2026-11-11). The caller found `p`
/// through `w - 1` with `w` on a granule boundary, so `w` is either inside
/// `p`'s slot (then `resolve(w)` marked `p` already) or the end of `p`'s
/// slot or large chunk: the allocation's end, whatever `p`'s length says
/// now (`SETLENGTH` shortens a vector in place, and C may keep the end of
/// the buffer it allocated).
///
/// # Safety
/// `p` must be an allocated object (what `resolve` returns).
#[inline]
unsafe fn has_inline_data(p: Sexp) -> bool {
    // SAFETY: `p` is allocated (the caller's contract), so its header is
    // readable.
    unsafe { is_vector_type(p.typ()) && !p.has_flag(flags::ALTREP | flags::EXTDATA) }
}

/// A closed C segment of the conservative scan: `[lo, hi)` of the machine
/// stack, the frames of package C code between a native entry (`hi`) and
/// the export it called (`lo`), and, scanned with it, the callee-saved
/// registers C left in place when the export's entry spilled them into the
/// node instead of pushing them into `[lo, hi)` (see
/// [`Core::close_scan_segment`]). Linked from the innermost; the node lives
/// in the export's frame.
#[repr(C)]
pub struct ScanSegment {
    lo: usize,
    hi: usize,
    prev: *const ScanSegment,
    routine: usize,
    regs: [usize; 12],
}

/// The C segments' state as a context saves it ([`Core::scan_state`]): the
/// open segment's top and routine and the innermost closed segment, three
/// words a record stores as plain data.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanState {
    pub top: usize,
    pub routine: usize,
    pub chain: *const ScanSegment,
}

impl ScanState {
    pub const NONE: ScanState = ScanState { top: 0, routine: 0, chain: std::ptr::null() };
}

/// The open C segment's state, which a native entry writes through
/// [`Core::scan_top_slot`] (C's `uintptr_t[2]`).
#[repr(C)]
struct OpenSegment {
    top: usize,
    routine: usize,
}

impl ScanSegment {
    pub const fn new() -> Self {
        ScanSegment { lo: 0, hi: 0, prev: std::ptr::null(), routine: 0, regs: [0; 12] }
    }

    /// The closed segments of the chain from `head`, innermost first, into
    /// `out` as (its `lo`, the node's own address); how many, and whether
    /// the walk stopped before the chain's end. For a diagnostic that walks
    /// the chain from a fault handler (robigo-rtapi's `ROBIGO_NATIVE_TRACE`),
    /// where a fault in the middle of an export's entry or return can leave
    /// the chain half updated: nothing outside `[lo, hi)` is read. A node is
    /// read only if it lies 8-aligned and whole in that range, above the
    /// node before it (each node is in the frame of an export the next
    /// inner one's export runs inside, so the chain goes outward, to higher
    /// addresses, and a cycle is cut), and its `lo` is kept only if 8-aligned
    /// in the range; the walk stops at the first that fails, or when `out`
    /// is full.
    ///
    /// # Safety
    /// `[lo, hi)` is readable memory (a live part of the thread's stack).
    pub unsafe fn walk_chain(
        head: *const ScanSegment,
        (lo, hi): (usize, usize),
        out: &mut [(usize, usize)],
    ) -> (usize, bool) {
        let size = std::mem::size_of::<ScanSegment>();
        let mut seg = head as usize;
        let mut n = 0;
        while seg != 0 {
            let inside = seg.is_multiple_of(8) && seg >= lo && seg <= hi.saturating_sub(size);
            if n == out.len() || !inside || (n > 0 && seg <= out[n - 1].1) {
                return (n, true);
            }
            // SAFETY: the node is whole in [lo, hi), the caller's contract.
            // Raw reads, no reference: the words may be a half-updated node.
            let (seg_lo, prev) = unsafe {
                let s = seg as *const ScanSegment;
                (std::ptr::addr_of!((*s).lo).read(), std::ptr::addr_of!((*s).prev).read())
            };
            if !seg_lo.is_multiple_of(8) || seg_lo < lo || seg_lo >= hi {
                return (n, true);
            }
            out[n] = (seg_lo, seg);
            n += 1;
            seg = prev as usize;
        }
        (n, false)
    }

    /// Store the callee-saved registers into the node, for an export whose
    /// machine entry did not push them below its return address: first
    /// thing in the export, before it changes one (registers its prologue
    /// already saved are in its frame, above the node).
    #[inline(always)]
    pub fn spill_registers(&mut self) {
        spill_callee_saved(&mut self.regs);
    }
}

impl Default for ScanSegment {
    fn default() -> Self {
        Self::new()
    }
}

/// The callee-saved registers, stored into `buf`: called first thing in an
/// export, it keeps every value the C frames have in such a register, which
/// later frames below would otherwise save out of the scan's reach.
#[inline(always)]
fn spill_callee_saved(buf: &mut [usize; 12]) {
    #[cfg(robigo_no_c)]
    let _ = buf;
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    // SAFETY: stores six SysV callee-saved registers into the twelve words `buf`
    // points at; reads no memory, changes no register or flag the compiler relies on.
    unsafe {
        std::arch::asm!(
            "mov [{b}], rbx",
            "mov [{b} + 8], rbp",
            "mov [{b} + 16], r12",
            "mov [{b} + 24], r13",
            "mov [{b} + 32], r14",
            "mov [{b} + 40], r15",
            b = in(reg) buf.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    // SAFETY: stores all eight Win64 callee-saved integer registers (rbx, rbp,
    // rdi, rsi, r12-r15) into the twelve words `buf` points at; reads no memory,
    // changes no register or flag the compiler relies on.
    unsafe {
        std::arch::asm!(
            "mov [{b}], rbx",
            "mov [{b} + 8], rbp",
            "mov [{b} + 16], rdi",
            "mov [{b} + 24], rsi",
            "mov [{b} + 32], r12",
            "mov [{b} + 40], r13",
            "mov [{b} + 48], r14",
            "mov [{b} + 56], r15",
            b = in(reg) buf.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above, eleven registers (x19-x29) into `buf`.
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{b}]",
            "stp x21, x22, [{b}, #16]",
            "stp x23, x24, [{b}, #32]",
            "stp x25, x26, [{b}, #48]",
            "stp x27, x28, [{b}, #64]",
            "str x29, [{b}, #80]",
            b = in(reg) buf.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    // A target that runs no C (build.rs's `robigo_no_c`): no segment to
    // spill registers into for (and on wasm no machine registers a frame
    // below could hide a value in)
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", robigo_no_c)))]
    compile_error!("spill_callee_saved: name this architecture's callee-saved registers");
}

/// The message of a failure to allocate R's constants (startup: the heap
/// is empty and unlimited but for `R_MAX_VSIZE`, whose minimum fits them).
const CONSTANTS: &str = "robigo: cannot allocate R's constants";

/// Strict boolean environment switch defaulting to on: unset, empty or `"1"`
/// is `true`, `"0"` is `false`, and anything else panics so a typo never
/// silently leaves the switch in the wrong state.
pub fn env_bool_default_on(var: &str, on_desc: &str) -> bool {
    match robigo_inputs::var(var) {
        Err(std::env::VarError::NotPresent) => true,
        Ok(v) if v.is_empty() || v == "1" => true,
        Ok(v) if v == "0" => false,
        Ok(v) => panic!("robigo: {var} is 1 ({on_desc}) or 0, not {v:?}"),
        Err(e) => panic!("robigo: {var}: {e}"),
    }
}

fn freeze_from_env() -> bool {
    env_bool_default_on("ROBIGO_GC_FREEZE", "the boot heap's freeze on")
}

/// `ROBIGO_GC_FREEZE_CHECK`'s rates (read only with the freeze on): unset
/// or empty is 0 (off); `N` checks every N-th collection, each a full
/// check; `N,M` runs the full check (the persistent-state parts) at the
/// first collection with a frozen set and every M-th check after, the
/// direct loop at each; `N,M,K` widens the period from `N` to `4N` after
/// the process's first `K` collections (`M >= 1`, `K >= 1`). Anything else
/// is refused, so a typo never turns the check off unseen.
fn freeze_check_from_env() -> (u32, u32, u64) {
    match robigo_inputs::var("ROBIGO_GC_FREEZE_CHECK") {
        Err(std::env::VarError::NotPresent) => (0, 1, 0),
        Ok(v) if v.is_empty() => (0, 1, 0),
        Ok(v) => parse_freeze_check(&v).unwrap_or_else(|| {
            panic!(
                "robigo: ROBIGO_GC_FREEZE_CHECK must be N[,M[,K]] (period N, full check every M-th check with M >= 1, optional 4x period growth after K >= 1 collections), not {v:?}"
            )
        }),
        Err(e) => panic!("robigo: ROBIGO_GC_FREEZE_CHECK: {e}"),
    }
}

const FREEZE_CHECK_GROW: u32 = 4;

/// `N`, `N,M` (`M >= 1`), or `N,M,K` (`M >= 1`, `K >= 1`) of
/// [`freeze_check_from_env`]. Bare `0` turns the check off; explicit `M` or
/// `K` alongside `N = 0` is refused as dead configuration.
fn parse_freeze_check(v: &str) -> Option<(u32, u32, u64)> {
    let mut parts = v.split(',');
    let n = parts.next()?.parse().ok()?;
    let m_part = parts.next();
    if n == 0 {
        return if m_part.is_none() { Some((0, 1, 0)) } else { None };
    }
    let m = match m_part {
        Some(m) => m.parse().ok().filter(|&m| m >= 1)?,
        None => 1,
    };
    let k = match parts.next() {
        Some(k) => k.parse().ok().filter(|&k| k >= 1)?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((n, m, k))
}

// The quiet allocVector's tables (`Core::alloc_vector_quiet`): the
// largest payload whose slot is a small class's, at most 256 bytes
// (class_index's first branch)
const QUIET_MAX_BYTES: usize = 256 - crate::layout::vector::OFF_DATA;
// (QUIET_CELLS has an entry for every VECREC count up to
// QUIET_MAX_BYTES's, which its length covers only while this holds)
const _: () = assert!(QUIET_MAX_BYTES.is_multiple_of(crate::heapsize::VSFAC));
// (and each of its entries fits a u8: the count grows with the
// payload, so QUIET_MAX_BYTES's bounds the rest)
const _: () = assert!(crate::heapsize::payload_cells(QUIET_MAX_BYTES) <= u8::MAX as usize);
// For each type the path makes (not CHARSXP, EXPRSXP or WEAKREFSXP):
// its element size, the allocator's own `elt_size` so that the two
// cannot drift, and one more than the longest vector whose payload
// is at most QUIET_MAX_BYTES. Every other type has (0, 0), so that every
// length declines, and so does a length past the limit, also a
// negative one from C (a huge usize): one compare for all three
const QUIET_SMALL: [(u8, u8); 32] = {
    const MADE: [u8; 7] = [LGLSXP, INTSXP, REALSXP, CPLXSXP, STRSXP, VECSXP, RAWSXP];
    let mut e = [(0u8, 0u8); 32];
    let mut i = 0;
    while i < MADE.len() {
        let size = crate::elt_size(MADE[i]);
        assert!(size >= 1 && QUIET_MAX_BYTES / size < u8::MAX as usize);
        // (the path sizes the slot and fills it at a vector's data offset)
        assert!(crate::layout::data_off(MADE[i]) == crate::layout::vector::OFF_DATA);
        e[MADE[i] as usize] = (size as u8, (QUIET_MAX_BYTES / size + 1) as u8);
        i += 1;
    }
    e
};
// payload_cells of a payload of up to QUIET_MAX_BYTES, by its VECRECs,
// padded with zeros to a power of two, so that the mask NCELLS - 1 keeps
// every index in bounds with no check. The index of a payload the path
// makes is at most QUIET_MAX_BYTES / VSFAC, which is below NCELLS, so the
// mask never changes it and no padding entry is read.
const QUIET_NCELLS: usize = (QUIET_MAX_BYTES / crate::heapsize::VSFAC + 1).next_power_of_two();
const QUIET_CELLS: [u8; QUIET_NCELLS] = {
    let mut c = [0u8; QUIET_NCELLS];
    let mut i = 0;
    while i <= QUIET_MAX_BYTES / crate::heapsize::VSFAC {
        c[i] = crate::heapsize::payload_cells(i * crate::heapsize::VSFAC) as u8;
        i += 1;
    }
    c
};
const _: () = assert!(QUIET_MAX_BYTES / crate::heapsize::VSFAC < QUIET_NCELLS);

#[inline(always)]
fn quiet_bytes(t: u32, n: usize) -> Option<usize> {
    let (esz, lim) = *QUIET_SMALL.get(t as usize)?;
    if n >= lim as usize {
        return None;
    }
    // (at most QUIET_MAX_BYTES: n is below the type's limit)
    Some(n * esz as usize)
}

#[inline(always)]
fn quiet_slot(bytes: usize) -> (usize, usize, usize) {
    use crate::heapsize::VSFAC;
    // (every type QUIET_SMALL takes has a vector's data offset)
    let size = granule_round(crate::layout::vector::OFF_DATA + bytes);
    // (written out, not `div_ceil`: the sum cannot wrap, and it compiles
    // to two instructions where div_ceil's remainder test takes five)
    #[allow(clippy::manual_div_ceil)]
    let cells = QUIET_CELLS[((bytes + VSFAC - 1) / VSFAC) & (QUIET_NCELLS - 1)] as usize;
    // a small class's slots are its size's granules: class_index's first
    // branch
    (size, cells, size / GRANULE - 1)
}

impl Core {
    /// A new heap. The calling thread's stack is the one whose C segments
    /// are scanned.
    pub fn new() -> Box<Core> {
        Self::new_inner(false, crate::heapsize::HeapSizeOverrides::default())
    }

    pub fn with_heap_sizes(ov: crate::heapsize::HeapSizeOverrides) -> Box<Core> {
        Self::new_inner(false, ov)
    }

    /// A new heap for [`crate::image::load`]: leaves `chars`, `syms` and
    /// `printnames` as empty placeholders so the loader can wire the image's
    /// in-body tables without allocating and zeroing 64 KiB of throwaway
    /// tables first.
    ///
    /// Contract with `crate::gc::image::install`: no table lookup or insert
    /// may happen on the returned `Core` before `install` wires `chars`,
    /// `syms`, `printnames`, `frozen`, and restores `immortal_chars` and the
    /// shared constants' `blank_string`/`unbound`/`missing_arg` entries on
    /// both its uniform and non-uniform paths.
    pub(crate) fn new_for_image() -> Box<Core> {
        Self::new_inner(true, crate::heapsize::HeapSizeOverrides::default())
    }

    fn new_inner(for_image: bool, ov: crate::heapsize::HeapSizeOverrides) -> Box<Core> {
        // the process's fork handlers, before this heap can take a lock
        crate::fork::register();
        let (stack_lo, stack_top) = crate::os::thread_stack();
        let freeze_on = freeze_from_env();
        let (freeze_check, freeze_full, freeze_grow) = if freeze_on { freeze_check_from_env() } else { (0, 1, 0) };
        let mut c = Box::new(Core {
            heap: Heap::new(),
            mark_stack: Vec::new(),
            epoch: 0,
            full_epoch: 1,
            gen_gc_enabled: !matches!(robigo_inputs::var("ROBIGO_GC_GEN").as_deref(), Ok("0")),
            minor_since_major: 0,
            next_major: false,
            has_sticky_marks: false,
            arm_barriers: false,
            young_chars: Vec::new(),
            unprotected_old: Vec::new(),
            unprotected_old_set: HashSet::with_hasher(BuildFx::default()),
            watch_debug_trace: false,
            dead_debug: 0,
            dead_fun_trace: 0,
            dead_rtrace: 0,
            in_minor_mark: false,
            saw_young_large: false,
            keep_dirty: Vec::new(),
            alloc_since_gc: 0,
            sizes: HeapSizes::with_overrides(ov),
            marked_chars: 0,
            immortal_chars: 0,
            gc_inhibit: 0,
            collecting: false,
            poisoned: false,
            #[cfg(feature = "test-support")]
            fault_panic_on_collect: false,
            #[cfg(test)]
            panic_at: tests::PanicAt::default(),
            #[cfg(test)]
            sweep_kinds: [0; 3],
            due: false,
            due_at: 0,
            poll: None,
            own_poll: AtomicU32::new(0),
            stats_mode: StatsMode::from_env(),
            peaks: Peaks::default(),
            stack_top,
            stack_lo,
            open: OpenSegment { top: 0, routine: 0 },
            scan_chain: std::ptr::null(),
            force_wait: 0,
            force_gap: 0,
            torture_budget: TortureBudget::UNLIMITED,
            fail_at: robigo_inputs::var("ROBIGO_FAIL_ALLOC_AT").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            fail_armed: false,
            fail_seen: 0,
            stats: GcStats::default(),
            nil: Sexp::NULL,
            na_string: Sexp::NULL,
            blank_string: Sexp::NULL,
            unbound: Sexp::NULL,
            missing_arg: Sexp::NULL,
            chars: if for_image { crate::chars::CharTable::empty() } else { crate::chars::CharTable::new() },
            syms: if for_image {
                crate::symtab::SymTable::empty()
            } else {
                crate::symtab::SymTable::with_slots(crate::symtab::SLOTS)
            },
            printnames: crate::image::buf::SexpBuf::new(),
            arena_nodes: 0,
            precious: PreciousSet::default(),
            refusal: None,
            gc_reporting: false,
            gc_report: Vec::new(),
            profmem_threshold: usize::MAX,
            profmem_cb: None,
            gctime_enabled: false,
            gctimes: [0.0; 5],
            gcstarttimes: [0.0; 5],
            call65_plain: robigo_inputs::var_os("ROBIGO_CALL65_PLAIN").is_some_and(|v| v == "1"),
            gc_move: mover::policy_from_env().is_some(),
            moves_armed: true,
            torture_held: None,
            young: Box::new(mover::Young::new(mover::policy_from_env().unwrap_or(0))),
            quarantine: Vec::new(),
            diag: diag::Diag::from_env(),
            freeze_on,
            boot_boundary: None,
            frozen: crate::image::buf::SexpBuf::new(),
            pending_unfreeze: Vec::new(),
            path_snapshot: None,
            frozen_passes: 0,
            freeze_events: freeze::FreezeEvents::default(),
            late: freeze::LateFreeze::default(),
            collections_after_boundary: 0,
            stale_frozen: 0,
            boundary_done: false,
            freeze_check,
            freeze_full,
            freeze_grow,
            freeze_check_count: 0,
            freeze_checks: 0,
            freeze_checks_frozen: 0,
            freeze_full_checks: 0,
            freeze_full_now: false,
            freeze_checking: false,
            freeze_reach: Vec::new(),
            weak_refs: Vec::new(),
            finalizers_pending: false,
            releases: Vec::new(),
            remembered: Box::new(Remembered(
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            )),
            move_epoch_base: 0,
            image: None,
        });
        // every block and large chunk header points at the log, before the
        // first allocation makes one
        c.heap.remembered = &*c.remembered as *const Remembered as *mut Remembered;
        // R_NilValue, NA_STRING, R_BlankString, R_UnboundValue and
        // R_MissingArg are the process's (`shared`, H5): counted here as if
        // this heap had allocated them, as GNU R's InitMemory does, with ""
        // in this heap's CHARSXP cache and the symbol ids after theirs
        let sh = crate::shared::shared();
        (c.nil, c.na_string, c.blank_string) = (sh.nil, sh.na_string, sh.blank_string);
        (c.unbound, c.missing_arg) = (sh.unbound, sh.missing_arg);
        // When `for_image` is true, `crate::gc::image::install` compensates
        // every step skipped here: it wires `chars` (which already contains
        // `blank_string`), `syms`, `printnames` (covering `unbound`/`missing_arg`
        // on the uniform path and re-setting them explicitly on the non-uniform
        // path), and restores `immortal_chars` from the image state. No table
        // access may occur before `install` completes that wiring.
        if !for_image {
            // R_UnboundValue's and R_MissingArg's PRINTNAME, every heap's ""
            // SAFETY: the shared symbols and the shared "".
            unsafe {
                c.set_printname(sh.unbound, sh.blank_string);
                c.set_printname(sh.missing_arg, sh.blank_string);
            }
            // SAFETY: a live CHARSXP that no collection frees (immortal), and
            // not yet in this table.
            unsafe { c.chars.insert(sh.blank_string) };
            c.immortal_chars += 1;
        }
        for (t, n, bytes, cells) in crate::shared::counts() {
            if c.sizes.over_trigger(cells) {
                // (InitMemory's triggers are not set yet: this polls as the
                // allocations it stands for did)
                c.poll_slow(t, n, bytes, cells).expect(CONSTANTS);
            }
            c.count(bytes, cells);
        }
        // like InitMemory: once the constants exist. (ROBIGO_TORTURE_AFTER_START
        // is not read here: the embedder that arms the hold decides it,
        // Core::hold_torture_until_armed; every other one never holds)
        (c.force_wait, c.force_gap) = torture_from_env();
        if c.force_gap > 0 {
            c.torture_budget = TortureBudget::from_env();
        }
        c.retrigger();
        freeze::refuse_check_under_mover(c.freeze_on, c.freeze_check, c.gc_move);
        c
    }

    /// Flag `x` immortal: never marked, never freed. Only for objects no
    /// other object can be traced through to anything mortal.
    ///
    /// # Safety
    /// `x` must be a live object of this heap. From here on the collector
    /// does not trace `x`: whatever it points at now must be immortal, or be
    /// kept alive some other way, until a store into `x` passes
    /// the store barrier ([`Sexp::store`]), which makes `x` a root. An object flagged
    /// without this function is missing from its block's count, and the
    /// sweep miscounts.
    #[inline]
    pub unsafe fn make_immortal(&mut self, x: Sexp) {
        // SAFETY: as for `make_immortal_raw`; `x`'s fields are null or live.
        unsafe {
            if x.has_flag(flags::IMMORTAL) {
                if x.has_flag(flags::FROZEN) {
                    self.pin_frozen(x);
                }
                return;
            }
            self.make_immortal_raw(x);
            // (no frozen object, no frozen child: every FROZEN object is on
            // the frozen list, I3. With the freeze off this is the whole
            // cost: a start makes every symbol immortal, #984)
            if !self.frozen.is_empty() {
                self.log_if_frozen_child(x);
            }
        }
    }

    /// A frozen object asked to be immortal for good (a symbol's PRINTNAME
    /// made of a frozen CHARSXP: Sol r1 S1): pinned, so that no
    /// frozen-reachability pass thaws it. It stays on the frozen list until
    /// the next pass drops it there. Pinned, it leaves the frozen graph, so
    /// its frozen children may lose their last frozen edge: a dirty note
    /// (Sol r2 S8), only if it has one (a CHARSXP has none: the first
    /// symbols installed from frozen names ran a pass, step 2). Out of line:
    /// `make_immortal` stays the flag store it was (#984's start).
    ///
    /// Its count goes on, as every immortal object's of a heap does
    /// ([`Sexp::incref`]; docs/ledger/g3/2026-12-03-h-frozen-counts.md).
    ///
    /// # Safety
    /// As for [`Core::make_immortal`]; `x` is frozen.
    #[cold]
    #[inline(never)]
    unsafe fn pin_frozen(&mut self, x: Sexp) {
        // SAFETY: the caller's contract.
        unsafe {
            x.set_flag_raw(flags::FROZEN, false);
            // (it leaves the frozen list at the next collection: Sol step 2
            // r1 S4)
            self.stale_frozen += 1;
            if self.has_frozen_child(x) {
                self.remembered.note(Remembered::DIRTY);
                self.log_if_frozen_child(x);
            }
        }
    }

    /// An immortal object that is not frozen and holds a frozen one is a
    /// root from now on (the remembered set): a frozen-reachability pass may
    /// thaw that child, and ordinary marking traces an immortal object's
    /// fields only when it is logged (Sol r2 S8).
    ///
    /// # Safety
    /// `x` is live; its fields are null or live.
    #[inline(never)]
    unsafe fn log_if_frozen_child(&mut self, x: Sexp) {
        // SAFETY: the caller's contract.
        unsafe {
            if x.flags() & flags::BARRIER != 0 && self.has_frozen_child(x) {
                barrier_slow(x);
            }
        }
    }

    /// # Safety
    /// `x` is live; its fields are null or live.
    unsafe fn has_frozen_child(&self, x: Sexp) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            if x.typ() == CHARSXP {
                return false;
            }
            struct AnyFrozen(bool);
            impl Visitor for AnyFrozen {
                fn edge(&mut self, e: &mut Sexp) {
                    // SAFETY: a field of a live object is null or live.
                    self.0 |= !e.is_null() && unsafe { e.flags() } & flags::FROZEN != 0;
                }
            }
            let mut v = AnyFrozen(false);
            x.trace_fields(&mut v);
            v.0
        }
    }

    /// [`Core::make_immortal`] without the frozen-child check: the boot
    /// heap's freeze, whose walk logs what it freezes itself.
    ///
    /// # Safety
    /// As for [`Core::make_immortal`].
    pub(crate) unsafe fn make_immortal_raw(&mut self, x: Sexp) {
        // SAFETY: `x` is live, so its header can be read and written. Its
        // block's address is in a chunk, and a large chunk's first word
        // (cleared when allocated) cannot equal the magic number.
        unsafe {
            if x.has_flag(flags::IMMORTAL) {
                return;
            }
            // the first store into it is logged (`barrier_slow`)
            x.set_flag_raw(flags::IMMORTAL | flags::BARRIER, true);
            if x.typ() == CHARSXP && x.gp() & gp::charsxp::CACHED != 0 {
                self.immortal_chars += 1;
            }
            let b = self.heap.block_of(x.0);
            if (*b).magic == 0x524f4249474f4241 {
                let g = (x.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                let w = &mut (*b).marks[g >> 6];
                let bit = 1u64 << (g & 63);
                if *w & bit != 0 {
                    *w &= !bit;
                    (*b).marked = (*b).marked.wrapping_sub(1);
                }
                (*b).immortals += 1;
            }
            // large objects: the sweeper keeps them by the flag
        }
    }

    // ---- the immortal constants and the embedder's hooks ----------------

    #[inline(always)]
    pub fn nil(&self) -> Sexp {
        self.nil
    }
    #[inline(always)]
    pub fn na_string(&self) -> Sexp {
        self.na_string
    }
    #[inline(always)]
    pub fn blank_string(&self) -> Sexp {
        self.blank_string
    }
    #[inline(always)]
    pub fn unbound(&self) -> Sexp {
        self.unbound
    }
    #[inline(always)]
    pub fn missing_arg(&self) -> Sexp {
        self.missing_arg
    }
    /// GNU R's `mkSymMarker(mkChar(""))`: an immortal symbol named "" that
    /// is not in the symbol table, as `R_UnboundValue` and `R_MissingArg`
    /// are (`R_RestartToken`, which the isolate makes once).
    // R: names.c:mkSymMarker
    pub fn new_marker_symbol(&mut self) -> Result<Sexp, NeedGc> {
        self.count_symbol()?;
        let s = crate::arena::new_marker();
        // SAFETY: a symbol just made.
        unsafe { self.set_printname(s, self.blank_string) };
        Ok(s)
    }

    /// GNU R's `PRINTNAME(s)` in this heap: its own CHARSXP of the name,
    /// from its own cache. Reads a table; never allocates.
    ///
    /// Every symbol a heap holds has its PRINTNAME here by construction: it
    /// installed the name, or made the marker, or adopted the symbol
    /// ([`Core::adopt_symbol`]). A symbol this heap never took (only
    /// another isolate's handle can carry one here) is refused.
    ///
    /// # Panics
    /// If this heap has not taken `s` (a defined refusal naming its id).
    ///
    /// # Safety
    /// `s` must be a live SYMSXP.
    #[inline]
    pub unsafe fn printname(&self, s: Sexp) -> Sexp {
        // SAFETY: the caller's contract: its 4th word holds its id.
        let id = unsafe { s.sym_id() };
        match self.printnames.get(id as usize) {
            Some(&c) if !c.is_null() => c,
            _ => not_adopted(id),
        }
    }

    /// # Safety
    /// `s` must be a live SYMSXP.
    #[inline]
    pub unsafe fn has_printname(&self, s: Sexp) -> bool {
        // SAFETY: the caller's contract.
        let id = unsafe { s.sym_id() } as usize;
        self.printnames.get(id).is_some_and(|c| !c.is_null())
    }

    /// # Safety
    /// `s` must be a live SYMSXP.
    #[inline]
    pub unsafe fn check_adopted(&self, s: Sexp) {
        // SAFETY: the caller's contract.
        if !unsafe { self.has_printname(s) } {
            // SAFETY: as above.
            not_adopted(unsafe { s.sym_id() })
        }
    }

    /// Take a symbol this heap did not install (one another isolate made:
    /// symbols are the process's) as `install` of its name would: this
    /// heap's PRINTNAME of it, from its own cache, and its entry in the
    /// heap's table. A marker (a symbol named "" in no table, another
    /// isolate's `R_RestartToken`) gets the shared "". Nothing for a symbol
    /// this heap already has. Never collects.
    ///
    /// The one way, besides `install`, for a heap to take a symbol it did
    /// not make: callers are the boundaries where a symbol of another
    /// isolate enters (docs/core.md §10, A.2), which can return the error.
    ///
    /// # Safety
    /// `s` must be a live SYMSXP.
    pub unsafe fn adopt_symbol(&mut self, s: Sexp) -> Result<(), NeedGc> {
        // SAFETY: the caller's contract.
        if unsafe { self.has_printname(s) } {
            return Ok(());
        }
        // SAFETY: the caller's contract; the arena's name lives as long as
        // the process.
        let name: Box<[u8]> = unsafe { s.sym_name_bytes() }.into();
        if name.is_empty() && crate::arena::lookup(b"") != Some(s) {
            // a marker: the shared "" under its own id, as
            // `new_marker_symbol` gives this heap's own (it is in no table)
            self.count_symbol()?;
            // SAFETY: a live symbol; the shared "".
            unsafe { self.set_printname(s, self.blank_string) };
            return Ok(());
        }
        let t = self.install_named(&name, Sexp::NULL)?;
        assert!(t == s, "robigo: two symbols named {:?}", String::from_utf8_lossy(&name));
        Ok(())
    }

    /// # Safety
    /// `s` is a live SYMSXP, `c` an immortal CHARSXP of this heap or shared.
    unsafe fn set_printname(&mut self, s: Sexp, c: Sexp) {
        // SAFETY: the caller's contract.
        let id = unsafe { s.sym_id() } as usize;
        if id >= self.printnames.len() {
            self.printnames.resize(id + 1, Sexp::NULL);
        }
        self.printnames[id] = c;
    }

    /// A symbol's allocation, in GNU R's terms, for one the arena makes:
    /// the poll and the count `alloc_object` makes for a node, with no
    /// memory of this heap (the symbol is the process's).
    fn count_symbol(&mut self) -> Result<(), NeedGc> {
        self.poll_symbol()?;
        self.charge_symbol();
        Ok(())
    }

    fn poll_symbol(&mut self) -> Result<(), NeedGc> {
        if self.sizes.over_trigger(0) {
            self.poll_slow_noting(SYMSXP, 1, node::size(SYMSXP).max(GRANULE), 0, false)?;
        }
        Ok(())
    }

    /// [`Core::count_symbol`]'s count and statistics, once the arena has
    /// made the symbol (its install can refuse a rule's bits:
    /// `arena::install`). (The statistics force the slow path, so
    /// [`Core::poll_symbol`] ran it: `retrigger`.)
    fn charge_symbol(&mut self) {
        let bytes = node::size(SYMSXP).max(GRANULE);
        if self.stats_mode != StatsMode::Off {
            self.note_alloc(SYMSXP, bytes);
        }
        self.count(bytes, 0);
        self.arena_nodes += 1;
    }

    // ---- the poll word ------------------------------------------------

    pub fn poll_word(&self) -> &AtomicU32 {
        match self.poll {
            // SAFETY: `set_poll_word`'s contract keeps it valid.
            Some(w) => unsafe { w.as_ref() },
            None => &self.own_poll,
        }
    }

    /// Set [`GC_DUE`] in `word` from now on instead of in the heap's own
    /// word: an embedder that polls one word for several reasons
    /// (interrupts, pending finalizers) keeps it where its safepoints load
    /// it. The bit's current state moves to `word`; the other bits of
    /// `word` are the embedder's, and the heap only sets and clears its own.
    ///
    /// # Safety
    /// `word` must stay valid, at this address, until the core is dropped
    /// or another word replaces it, and every access to it is atomic (the
    /// embedder reads and changes its bits through `AtomicU32` only, as the
    /// heap does).
    pub unsafe fn set_poll_word(&mut self, word: NonNull<AtomicU32>) {
        let due = self.poll_word().fetch_and(!GC_DUE, Ordering::Relaxed) & GC_DUE;
        self.poll = Some(word);
        self.poll_word().fetch_or(due, Ordering::Relaxed);
    }

    #[inline(always)]
    pub fn gc_due(&self) -> bool {
        self.due
    }

    // ---- allocation ---------------------------------------------------

    pub fn heap_sizes(&self) -> HeapReport {
        HeapReport {
            n_size: self.sizes.n_size,
            v_size: self.sizes.v_size,
            nodes_in_use: self.sizes.nodes_in_use,
            vecrecs_in_use: self.sizes.valloc,
            n_maxused: self.sizes.n_maxused,
            v_maxused: self.sizes.v_maxused,
            max_n_size: self.sizes.max_nsize(),
            max_v_size: self.sizes.max_vsize(),
        }
    }

    pub fn reset_maxused(&mut self) {
        self.sizes.n_maxused = self.sizes.nodes_in_use;
        self.sizes.v_maxused = self.sizes.valloc;
    }

    pub fn max_vsize(&self) -> Option<usize> {
        self.sizes.max_vsize()
    }

    /// Set the vector heap limit in bytes (None: unlimited). Refused (false)
    /// below the current vector heap size, as `R_SetMaxVSize`: the caller
    /// warns "a limit lower than current usage, so ignored".
    pub fn set_max_vsize(&mut self, bytes: Option<usize>) -> bool {
        let ok = self.sizes.set_max_vsize(bytes);
        self.retrigger();
        ok
    }

    pub fn max_nsize(&self) -> Option<usize> {
        self.sizes.max_nsize()
    }

    /// Set the node limit (None: unlimited). Refused (false) below the
    /// current node heap size, as `R_SetMaxNSize`.
    pub fn set_max_nsize(&mut self, n: Option<usize>) -> bool {
        let ok = self.sizes.set_max_nsize(n);
        self.retrigger();
        ok
    }

    /// Point the poll-only path's fast test at what the state needs: every
    /// allocation to the slow path under gctorture or the allocation
    /// statistics, the limits while a collection is due (only a refusal is
    /// left to find), else GNU R's trigger.
    fn retrigger(&mut self) {
        let s = &mut self.sizes;
        if self.force_wait > 0 || self.stats_mode != StatsMode::Off || self.fail_armed || self.profmem_cb.is_some() {
            (s.n_trigger, s.v_trigger) = (0, 0);
        } else if self.due {
            // (near a vector limit the slow path refuses what GNU R's
            // collection could not serve: `due_v_trigger` keeps it reached)
            (s.n_trigger, s.v_trigger) = (s.max_n_size, s.due_v_trigger());
        } else {
            (s.n_trigger, s.v_trigger) = (s.n_size, s.v_size);
        }
    }

    /// A collection is due from here: set the poll word's bit and start
    /// counting the overshoot (from the allocation that crossed, which is
    /// not counted yet).
    #[cold]
    fn set_due(&mut self) {
        self.due = true;
        self.due_at = self.alloc_since_gc;
        self.poll_word().fetch_or(GC_DUE, Ordering::Relaxed);
        self.retrigger();
    }

    /// The poll-only path's slow branch, for an object of `bytes` bytes
    /// counted as `cells` VECRECs: refuse what would pass a limit (counting
    /// the garbage, which only a collection can tell apart), count by type
    /// for the statistics, run gctorture's countdown, and set the due bit
    /// when GNU R would collect before this allocation. Never collects.
    // R: memory.c:allocVector3 / allocSExp: `if (FORCE_GC || NO_FREE_NODES()
    // || VHEAP_FREE() < alloc_size) R_gc_internal(alloc_size)`, with
    // R_gc_internal's postponing branch (`!R_GCEnabled`) as the only one:
    // the collection waits for a safepoint
    #[inline(always)]
    fn poll_slow(&mut self, t: u8, n: usize, bytes: usize, cells: usize) -> Result<(), NeedGc> {
        self.poll_slow_noting(t, n, bytes, cells, true)
    }

    /// [`Core::poll_slow`], noting the allocation for the statistics only
    /// if `note` (a symbol is noted once the arena has made it:
    /// [`Core::charge_symbol`]).
    #[cold]
    #[inline(never)]
    fn poll_slow_noting(&mut self, t: u8, n: usize, bytes: usize, cells: usize, note: bool) -> Result<(), NeedGc> {
        if self.fail_armed {
            self.fail_seen += 1;
            if self.fail_seen == self.fail_at {
                return Err(NeedGc::new(t, n));
            }
        }
        #[cfg(debug_assertions)]
        let collections = self.stats.collections;
        // (with collections inhibited, GNU R checks the vector limit only:
        // R_gc_internal's `!R_GCEnabled` branch grows R_NSize unchecked)
        let within =
            if self.gc_inhibit > 0 { self.sizes.within_vector_limit(cells) } else { self.sizes.within_limits(cells) };
        // near a vector limit, a request GNU R's collection could not make
        // room for: refused, so the retry collects and reports as GNU R does
        if !within || (self.gc_inhibit == 0 && self.sizes.short_after_collection(cells)) {
            return Err(self.refused_at_limit(t, n, cells));
        }
        if note && self.stats_mode != StatsMode::Off {
            self.note_alloc(t, bytes);
        }
        if note
            && bytes > self.profmem_threshold
            && matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP | CHARSXP)
        {
            self.fire_profmem(bytes);
        }
        // (gctorture's countdown waits while a collection is due, as
        // FORCE_GC's `gc_pending ||` does)
        if !self.due && ((self.force_wait > 0 && self.force_gc()) || self.sizes.due(cells)) {
            self.set_due();
        }
        // docs/g3.md §3 item 1, checked where gctorture would have
        // collected: the allocation path never does
        #[cfg(debug_assertions)]
        debug_assert_eq!(self.stats.collections, collections, "robigo: an allocation collected");
        Ok(())
    }

    #[cold]
    fn note_alloc(&mut self, t: u8, bytes: usize) {
        self.stats.allocs += 1;
        let e = &mut self.stats.by_type[t as usize & 31];
        e.0 += 1;
        e.1 += bytes as u64;
    }

    #[inline(always)]
    fn count(&mut self, bytes: usize, cells: usize) {
        self.alloc_since_gc += bytes;
        self.sizes.nodes_in_use += 1;
        self.sizes.valloc += cells;
    }

    /// # Safety
    /// `p` must be fresh from the heap, with at least a header's bytes.
    #[inline(always)]
    unsafe fn init_header(&self, p: *mut u8, t: u8) -> Sexp {
        // SAFETY: the caller's contract; the first word clears the flags,
        // gp and counts.
        unsafe {
            *(p as *mut u64) = header::first_word(t);
            crate::put_ptr_word(p.add(header::OFF_ATTRIB), self.nil.0);
        }
        Sexp::of(p)
    }

    /// A raw object of `size` bytes, at most `MAX_MEDIUM`, with a fresh
    /// header, whose vector data GNU R would count as `cells` VECRECs
    /// ([`crate::heapsize::vec_cells`]; 0 for nodes): the poll-only path
    /// for the request `t`/`n`. Never collects.
    #[inline(always)]
    pub(crate) fn alloc_object(&mut self, t: u8, n: usize, size: usize, cells: usize) -> Result<Sexp, NeedGc> {
        debug_assert!(size <= MAX_MEDIUM);
        if self.sizes.over_trigger(cells) {
            self.poll_slow(t, n, size, cells)?;
        }
        let size = size.max(GRANULE);
        // (its block counts the cells: `Block::cells`)
        let p = self.heap.alloc(size, cells);
        if p.is_null() {
            return Err(self.refused_chunk(t, n));
        }
        // SAFETY: `p` is fresh, with at least 16 bytes.
        let x = unsafe { self.init_header(p, t) };
        self.count(size, cells);
        Ok(x)
    }

    /// [`Core::alloc_object`] when the system refused a chunk for small
    /// objects: the request is refused (`NeedGc`), and the refusal noted, so
    /// that the same refusal after a collection is GNU R's "memory
    /// exhausted" ([`Core::take_refusal`]).
    // R: memory.c:GetNewPage (malloc, R_gc_no_finalizers, malloc,
    // mem_err_malloc)
    #[cold]
    #[inline(never)]
    fn refused_chunk(&mut self, t: u8, n: usize) -> NeedGc {
        self.refusal = Some(AllocError::MemoryExhausted);
        NeedGc::new(t, n)
    }

    /// [`Core::poll_slow`]'s refusal at a limit: the request, and the limit
    /// noted (the vector heap's unless only the node count is over), so
    /// that the same refusal after a collection is GNU R's `mem_err_heap`
    /// or `mem_err_cons`.
    #[cold]
    #[inline(never)]
    fn refused_at_limit(&mut self, t: u8, n: usize, cells: usize) -> NeedGc {
        self.refusal =
            Some(if self.sizes.nodes_in_use >= self.sizes.max_n_size && self.sizes.within_vector_limit(cells) {
                AllocError::ConsMemory { limit: self.sizes.max_nsize() }
            } else {
                AllocError::VectorMemory { limit: self.sizes.max_vsize() }
            });
        NeedGc::new(t, n)
    }

    /// Why the last refusal since [`Core::make_room`] was made, if it was a
    /// limit or a page the system refused (then cleared). The embedder's
    /// error for a request refused again after a collection is this one,
    /// GNU R's for the cause; otherwise `CannotAllocate`.
    ///
    /// A request is refused again after `make_room` collected when the
    /// retried attempt's own allocations, made before it, filled the room
    /// again: GNU R, which collects at each allocation, reports the limit
    /// there.
    pub fn take_refusal(&mut self) -> Option<AllocError> {
        self.refusal.take()
    }

    pub fn set_refuse_chunks(&mut self, on: bool) {
        self.heap.refuse_chunks = on;
    }

    /// As [`Core::alloc_object`] for an object of any size: past
    /// `MAX_MEDIUM` it has a chunk of its own, which the system may refuse.
    /// For `&Cx` requests only: a large one is checked against `GC_DUE`.
    #[inline]
    fn alloc_sized(&mut self, t: u8, n: usize, size: usize, cells: usize) -> Result<Sexp, NeedGc> {
        if size <= MAX_MEDIUM { self.alloc_object(t, n, size, cells) } else { self.alloc_large(t, n, size, cells) }
    }

    /// Trigger minor sweep (`GC_DUE`, L7) when the node heap is lightly
    /// occupied (`nodes_in_use <= n_size / 4`) and newly allocated young large
    /// chunks reach `max(16 MiB, 2 * tenured_large_bytes)`.
    ///
    /// Gating on low node-heap occupancy prevents repeated extra minor sweeps
    /// on node-heavy workloads (where normal `n_trigger`/`v_trigger` cadence
    /// already governs GC) while still reclaiming transient large-vector churn
    /// promptly.
    #[inline]
    fn young_large_due(&self, extra_bytes: usize) -> bool {
        const YOUNG_LARGE_TRIGGER_MIN: usize = 16 << 20;
        self.sizes.nodes_in_use <= self.sizes.n_size / 4
            && self.heap.young_large_bytes.saturating_add(extra_bytes)
                >= YOUNG_LARGE_TRIGGER_MIN.max(self.heap.tenured_large_bytes.saturating_mul(2))
    }

    #[inline(never)]
    fn alloc_large(&mut self, t: u8, n: usize, bytes: usize, cells: usize) -> Result<Sexp, NeedGc> {
        if bytes >= LARGE && t == ENVSXP {
            // A slot frame (the only ENVSXP this large) is refused when GNU R
            // would collect first, as `alloc_rooted` collects (docs/g3.md §3
            // item 3; R: memory.c:allocVector3's large path): a collection
            // due, due for this request, or gctorture's at this request
            // (peeked: the countdown runs once, on the attempt that is
            // made). Its makers (a `&Cx` build, `retry_alloc`) collect and
            // make it first thing after, when none of these holds: nothing
            // has been allocated since. With collections inhibited none can
            // run: it is made, and the collection waits (GNU R's postponed
            // collection).
            let forced = self.force_wait == 1 && self.torture_budget.next_fires() && self.alloc_since_gc != 0;
            if self.gc_inhibit == 0 && (self.due || self.sizes.due(cells) || forced) {
                return Err(NeedGc::new(t, n));
            }
        } else if self.due && bytes >= LARGE {
            self.large_while_due(t, n, bytes);
        }
        if self.sizes.over_trigger(cells) {
            self.poll_slow(t, n, bytes, cells)?;
        }
        let p = self.heap.try_alloc_large(bytes, cells).ok_or(NeedGc::new(t, n))?;
        // SAFETY: `p` is fresh, with `bytes` bytes.
        let x = unsafe { self.init_header(p, t) };
        self.count(bytes, cells);
        if !self.due && self.young_large_due(0) {
            self.set_due();
        }
        Ok(x)
    }

    /// A `&Cx` request of [`LARGE`] bytes or more while a collection is
    /// due: it should have collected first (docs/g3.md §3 item 3). Not a
    /// slot frame, which [`Core::alloc_large`] refuses instead.
    #[cold]
    #[inline(never)]
    fn large_while_due(&mut self, t: u8, n: usize, bytes: usize) {
        self.stats.large_while_due += 1;
        self.stats.largest_while_due = self.stats.largest_while_due.max(bytes as u64);
        if self.stats_mode == StatsMode::Check {
            panic!(
                "robigo: a {bytes}-byte allocation (SEXPTYPE {t}, length {n}) under &Cx while a collection is due: \
                 requests of LARGE bytes or more go through alloc_rooted (docs/g3.md §3 item 3)"
            );
        }
    }

    /// A slot frame with `capacity` inline slots and enclosure `enclos`
    /// ([`crate::slots`]), or (with `enclos` R_NilValue) an overflow block:
    /// every slot unkeyed and [`crate::slots::UNBOUND`], every frame word
    /// R_NilValue, the meta word's high half (the runtime's stamp counter or
    /// used count) 0. Charged as a node plus the vector cells of its extra
    /// words. Never collects.
    ///
    /// # Safety
    /// `enclos` must be a live object of this heap (an environment or
    /// R_NilValue): it is reference counted here and traced from now on.
    pub unsafe fn alloc_slot_frame(&mut self, capacity: usize, enclos: Sexp) -> Result<Sexp, NeedGc> {
        use crate::slots::*;
        let bytes = frame_bytes(capacity);
        let x = self
            .alloc_sized(ENVSXP, capacity, bytes, frame_cells(capacity))
            .map_err(|_| NeedGc::new(NeedGc::SLOT_FRAME, capacity))?;
        let nil = self.nil;
        // SAFETY: `x` is fresh with `bytes` bytes, written in full here
        // before anything can trace it; `enclos` is live (the caller's
        // contract) and nil immortal.
        unsafe {
            for off in [OFF_OVERFLOW, OFF_ENCLOS, OFF_SHAPE, OFF_VERSION, OFF_CALLER] {
                x.set_sexp_at(off, nil);
            }
            x.set_sexp_at(OFF_ENCLOS, enclos);
            if enclos != nil {
                enclos.incref();
            }
            *(x.0.add(OFF_META) as *mut u64) = capacity as u64;
            for i in 0..capacity {
                let s = x.0.add(OFF_SLOTS + i * SLOT_SIZE) as *mut u64;
                s.write(UNBOUND);
                s.add(1).write(0);
                s.add(2).write(0);
                s.add(3).write(0);
            }
            x.set_flag(flags::SLOTS, true);
        }
        Ok(x)
    }

    /// A node (cons cell shape): LISTSXP, LANGSXP, CLOSXP, ENVSXP, ...
    /// Never collects.
    ///
    /// One out-of-line body, compiled in this crate only: its machine code
    /// cannot change with what else a calling crate allocates (LLVM gave
    /// each crate's copy of an `#[inline]` one a shape of its own, from the
    /// set of types that crate passed). The body is the fast path, with no
    /// call, so it saves no registers; every other case goes to
    /// [`Core::alloc_node_slow`].
    ///
    /// # Safety
    /// `car`, `cdr` and `tag` must be live objects of this heap: they are
    /// reference counted here and traced by every later collection. Only
    /// for EXTPTRSXP, BUILTINSXP and SPECIALSXP may `car` be any word.
    #[inline(never)]
    pub unsafe fn alloc_node(&mut self, t: u8, car: Sexp, cdr: Sexp, tag: Sexp) -> Result<Sexp, NeedGc> {
        // `alloc_object`, without the calls: a trigger due, or no slot in
        // the class's current block, takes the slow path
        let size = node::size(t).max(GRANULE);
        if self.sizes.over_trigger(0) {
            // SAFETY: the caller's contract.
            return unsafe { self.alloc_node_slow(t, car, cdr, tag) };
        }
        let Some(p) = self.heap.alloc_fast(size, 0) else {
            // SAFETY: the caller's contract.
            return unsafe { self.alloc_node_slow(t, car, cdr, tag) };
        };
        // SAFETY: `p` is fresh, with at least 16 bytes.
        let x = unsafe { self.init_header(p.as_ptr(), t) };
        self.count(size, 0);
        // SAFETY: the caller's contract; `x` is a fresh node.
        unsafe { self.init_node(x, t, car, cdr, tag) };
        Ok(x)
    }

    /// # Safety
    /// As for [`Core::alloc_node`].
    #[cold]
    #[inline(never)]
    unsafe fn alloc_node_slow(&mut self, t: u8, car: Sexp, cdr: Sexp, tag: Sexp) -> Result<Sexp, NeedGc> {
        let x = self.alloc_object(t, 1, node::size(t), 0)?;
        // SAFETY: the caller's contract; `x` is a fresh node.
        unsafe { self.init_node(x, t, car, cdr, tag) };
        Ok(x)
    }

    /// # Safety
    /// `x` is a fresh node of type `t`; as for [`Core::alloc_node`].
    #[inline(always)]
    unsafe fn init_node(&self, x: Sexp, t: u8, car: Sexp, cdr: Sexp, tag: Sexp) {
        // read before the field stores, which the compiler cannot tell from
        // a store to `self.nil`: one load, shared with the header's
        let nil = self.nil;
        // SAFETY: `x` has node fields; `car`, `cdr` and `tag` are live (the
        // caller's contract, and nothing collected), and only an object's
        // count is written, never a non-object `car`.
        unsafe {
            x.set_car_raw(car);
            x.set_cdr_raw(cdr);
            x.set_tag_raw(tag);
            if node::has_aux(t) {
                x.set_sexp_at(node::OFF_AUX, nil);
            }
            // GNU R's constructors count the children they store; an
            // external pointer's car is an address and a primitive's an
            // offset, not objects
            // (R_NilValue, the commonest child, is immortal: a pointer
            // comparison spares reading its flags)
            if car != nil && !matches!(t, EXTPTRSXP | BUILTINSXP | SPECIALSXP) {
                car.incref();
            }
            if cdr != nil {
                cdr.incref();
            }
            if tag != nil {
                tag.incref();
            }
        }
    }

    /// # Safety
    /// When `cb` is `Some((f, ctx))`, `ctx` must remain valid for reads by `f`
    /// until this hook is cleared (or the `Core` is dropped), and `f` must not
    /// re-enter `Core` mutably or allocate on this heap.
    pub unsafe fn set_profmem_hook(&mut self, threshold: Option<usize>, cb: Option<(fn(*const (), usize), *const ())>) {
        match (threshold, cb) {
            (Some(t), Some(pair)) => {
                self.profmem_threshold = t;
                self.profmem_cb = Some(pair);
            }
            _ => {
                self.profmem_threshold = usize::MAX;
                self.profmem_cb = None;
            }
        }
        self.retrigger();
    }

    #[inline(always)]
    fn maybe_report_profmem(&self, bytes: usize) {
        if bytes > self.profmem_threshold {
            self.fire_profmem(bytes);
        }
    }

    #[cold]
    #[inline(never)]
    fn fire_profmem(&self, bytes: usize) {
        if let Some((cb, ctx)) = self.profmem_cb {
            cb(ctx, bytes);
        }
    }

    /// A vector as GNU R's allocVector: STRSXP filled with
    /// R_BlankString, VECSXP/EXPRSXP with R_NilValue, others not
    /// initialized. Never collects: [`NeedGc`] if it cannot be served
    /// without collecting (a limit, a refused mapping), which the caller
    /// retries under `&mut Cx`.
    ///
    /// # Panics
    /// If `t` is not a vector type (the check folds away for a constant `t`).
    #[inline]
    pub fn alloc_vector(&mut self, t: u8, n: usize) -> Result<Sexp, NeedGc> {
        let esz = crate::elt_size(t);
        if n <= 256 && !matches!(t, STRSXP | VECSXP | EXPRSXP | WEAKREFSXP) {
            if esz == 0 {
                not_a_vector_type(t);
            }
            // small atomic vectors: no overflow check, no fill
            let x = self.alloc_object(t, n, granule_round(data_off(t) + n * esz), vec_cells(t, n))?;
            // SAFETY: at least the vector header was requested, and a fresh
            // vector of a type with elements has its length fields there.
            unsafe {
                x.set_std_len(n as isize);
                x.set_truelen(0);
            }
            return Ok(x);
        }
        if n <= 256 && matches!(t, STRSXP | VECSXP) {
            let x = self.alloc_object(t, n, granule_round(data_off(t) + n * esz), vec_cells(t, n))?;
            // SAFETY: at least the vector header was requested, and a fresh
            // STRSXP/VECSXP has room for `n` pointer elements.
            unsafe {
                x.set_std_len(n as isize);
                x.set_truelen(0);
                let fill = if t == STRSXP { self.blank_string } else { self.nil };
                let d = x.0.add(data_off(t)) as *mut Sexp;
                for i in 0..n {
                    *d.add(i) = fill;
                }
            }
            return Ok(x);
        }
        self.alloc_vector_slow(t, n)
    }

    /// [`Core::alloc_vector`]'s small-vector path when it is all there is to
    /// do: a vector of an atomic type, or a character vector or list, whose
    /// payload is at most 224 bytes (a slot of at most 256: the scalars and
    /// short vectors packages make most), from the current block of its
    /// size class, below the trigger. `t` and `n` are C's: any value. The
    /// vector when all of that holds. Otherwise None, with nothing changed
    /// (another type or length; the trigger reached: a collection due,
    /// gctorture, the statistics, a limit; no free slot in the current
    /// block), and the caller takes the full path. Never collects. C's `allocVector` takes
    /// it before its machine entry, as GNU R's `allocVector3` takes a node
    /// of its page's free list.
    // R: memory.c:allocVector3 (the small-vector branch, `CLASS_GET_FREE_NODE`)
    #[inline(always)]
    pub fn alloc_vector_quiet(&mut self, t: u32, n: usize) -> Option<Sexp> {
        let bytes = quiet_bytes(t, n)?;
        let t = t as u8;
        let (size, cells, ci) = quiet_slot(bytes);
        debug_assert_eq!(cells, vec_cells(t, n));
        debug_assert_eq!(ci, crate::heap::class_index(size));
        if self.sizes.over_trigger(cells) {
            return None;
        }
        let p = self.heap.alloc_fast_class(ci, cells)?.as_ptr();
        // SAFETY: `p` is fresh, of `size` bytes: a header, the lengths and
        // room for `n` elements of `t` (pointers for STRSXP and VECSXP).
        let x = unsafe {
            let x = self.init_header(p, t);
            x.set_std_len(n as isize);
            x.set_truelen(0);
            if t == STRSXP || t == VECSXP {
                let fill = if t == STRSXP { self.blank_string } else { self.nil };
                let d = x.0.add(data_off(t)) as *mut Sexp;
                for i in 0..n {
                    *d.add(i) = fill;
                }
            }
            x
        };
        self.count(size, cells);
        Some(x)
    }

    fn alloc_vector_slow(&mut self, t: u8, n: usize) -> Result<Sexp, NeedGc> {
        if crate::elt_size(t) == 0 {
            not_a_vector_type(t);
        }
        let (bytes, cells) = vector_size(t, n).ok_or(NeedGc::new(t, n))?;
        let x = self.alloc_sized(t, n, bytes, cells)?;
        // SAFETY: fresh, of `bytes` bytes for `n` elements of `t`.
        unsafe { self.init_vector(x, t, n) };
        Ok(x)
    }

    /// # Safety
    /// `x` must be fresh, of type `t`, with room for `n` elements.
    unsafe fn init_vector(&self, x: Sexp, t: u8, n: usize) {
        // SAFETY: the caller's contract, and for the filled types the
        // element size is a pointer's, so the `n` writes stay in the payload.
        unsafe {
            x.set_std_len(n as isize);
            x.set_truelen(0);
            let d = x.0.add(data_off(t)) as *mut Sexp;
            match t {
                STRSXP => {
                    for i in 0..n {
                        *d.add(i) = self.blank_string;
                    }
                }
                VECSXP | EXPRSXP | WEAKREFSXP => {
                    for i in 0..n {
                        *d.add(i) = self.nil;
                    }
                }
                _ => {}
            }
        }
    }

    /// A vector whose payload belongs to someone else: `release(owner)`
    /// runs once, after the object dies. A sweep that finds it dead queues
    /// the call ([`Core::take_releases`]: the embedder runs it at a safe
    /// point); when the heap is dropped, every queued call and the call of
    /// every EXTDATA object still in it run (the objects die with the heap).
    /// Never collects.
    ///
    /// # Safety
    /// `data` must point at `n` elements of type `t`, aligned for them, and
    /// stay valid until `release` runs: accessors and the collector read it
    /// as `t`'s elements (a STRSXP's or VECSXP's as `Sexp`s, traced in
    /// place). `release(owner)` runs at most once, in one of two
    /// places, and must be sound in both:
    /// - at a safe point, when the embedder runs the calls a sweep queued
    ///   ([`Core::take_releases`]): the heap is whole there, and what the
    ///   call may do with it is the embedder's rule for that safe point;
    /// - while the heap is dropped (`Drop for Core`), possibly in the middle
    ///   of a collection a panic unwound out of: the heap is being torn
    ///   down, so the call must not touch it (no allocation, no tracing, no
    ///   reentry into the runtime); it may only give back what `owner`
    ///   names.
    pub unsafe fn alloc_extdata(
        &mut self,
        t: u8,
        data: *mut u8,
        n: usize,
        owner: usize,
        release: Option<ReleaseFn>,
    ) -> Result<Sexp, NeedGc> {
        // (the payload is not on this heap: a node, as GNU R counts a
        // custom allocator's vector, and requested as one)
        let x = self.alloc_object(t, 0, extdata::SIZE, 0)?;
        // SAFETY: `extdata::SIZE` covers every field written (its layout,
        // `layout::extdata`).
        unsafe {
            x.set_flags(flags::EXTDATA);
            x.set_std_len(n as isize);
            x.set_truelen(0);
            crate::put_ptr_word(x.0.add(extdata::OFF_PTR), data);
            *(x.0.add(extdata::OFF_OWNER) as *mut u64) = owner as u64;
            // the whole word first: a function pointer is narrower on a
            // 32-bit target (D1)
            #[cfg(target_pointer_width = "32")]
            {
                *(x.0.add(extdata::OFF_RELEASE) as *mut u64) = 0;
            }
            *(x.0.add(extdata::OFF_RELEASE) as *mut Option<ReleaseFn>) = release;
        }
        Ok(x)
    }

    // ---- allocation under &mut Cx: it may collect -----------------------

    /// GNU R's allocVector3 for a request made where a collection may run
    /// (docs/g3.md §3 item 3, `cx.alloc_rooted`): collect first if one is
    /// due, gctorture's countdown runs out, or this request makes one due
    /// (`due(size)`), then check the limits, then allocate, collecting once
    /// more if the system refuses the memory. So a large result peaks where
    /// GNU R's does: the garbage goes before it comes.
    ///
    /// # Safety
    /// As for [`Core::collect`]: every edge `roots` shows is null or a live
    /// object of this heap, and every object the caller still needs is
    /// reachable from them. The result is fresh: nothing reaches it yet.
    ///
    /// # Panics
    /// If `t` is not a vector type.
    pub unsafe fn alloc_rooted<R: Trace + ?Sized>(
        &mut self,
        t: u8,
        n: usize,
        roots: &mut R,
    ) -> Result<Sexp, AllocError> {
        if crate::elt_size(t) == 0 {
            not_a_vector_type(t);
        }
        let Some((bytes, cells)) = vector_size(t, n) else {
            return Err(AllocError::CannotAllocate { vecrecs: vecrecs_saturating(t, n) });
        };
        if self.stats_mode != StatsMode::Off {
            self.note_alloc(t, bytes);
        }
        let forced = !self.due && self.force_wait > 0 && self.force_gc();
        let majors_before = self.stats.major_collections;
        let young_large_trigger = bytes > MAX_MEDIUM && self.heap.young_large_bytes > 0 && self.young_large_due(bytes);
        if forced || self.due || self.sizes.due(cells) || young_large_trigger {
            // SAFETY: the caller's contract.
            unsafe { self.room_for(cells, Safepoint::Rooted, roots)? };
        }
        // Within the limits here: below the trigger, or checked after the
        // collection (or, with collections inhibited, the vector limit, as
        // GNU R's postponed collection checks).
        let mut p = self.alloc_raw(bytes, cells);
        if p.is_none() && self.gc_inhibit == 0 && self.stats.major_collections == majors_before {
            // R: memory.c:allocVector3, a refused malloc: force a major
            // collection (reclaiming dead old objects and flushing cached
            // large chunks) and try once more.
            self.next_major = true;
            // SAFETY: the caller's contract.
            unsafe { self.collect_needing(cells, Safepoint::Rooted, roots) };
            p = self.alloc_raw(bytes, cells);
        }
        let Some(p) = p else {
            // (a small object's page, mem_err_malloc; a large one, allocVector3's)
            return Err(if bytes <= MAX_MEDIUM {
                AllocError::MemoryExhausted
            } else {
                AllocError::CannotAllocate { vecrecs: cells }
            });
        };
        // SAFETY: `p` is fresh, of `bytes` (at least 16) bytes for `n`
        // elements of `t`.
        let x = unsafe {
            let x = self.init_header(p, t);
            self.init_vector(x, t, n);
            x
        };
        self.count(bytes, cells);
        if !self.due && bytes > MAX_MEDIUM && self.young_large_due(0) {
            self.set_due();
        }
        self.maybe_report_profmem(bytes);
        Ok(x)
    }

    /// Memory for an object of `size` bytes (at least 16), past the
    /// poll-only path's tests: None if the system refuses a large one.
    #[inline]
    fn alloc_raw(&mut self, size: usize, cells: usize) -> Option<*mut u8> {
        if size <= MAX_MEDIUM {
            // (a small one's block counts the cells: `Block::cells`)
            let p = self.heap.alloc(size.max(GRANULE), cells);
            (!p.is_null()).then_some(p)
        } else {
            self.heap.try_alloc_large(size, cells)
        }
    }

    /// Make room for the request `req` that the poll-only path refused
    /// ([`NeedGc`]), where a collection may run: collect (unless
    /// collections are inhibited), then check GNU R's limits for the
    /// request. `Ok` means the same request, retried at once, passes the
    /// limits; a refused mapping can still fail it, and a second refusal of
    /// the same request after `make_room` is [`AllocError::CannotAllocate`].
    ///
    /// # Safety
    /// As for [`Core::collect`].
    pub unsafe fn make_room<R: Trace + ?Sized>(&mut self, req: NeedGc, roots: &mut R) -> Result<(), AllocError> {
        // a refusal after this one is told apart afresh
        self.refusal = None;
        let cells = request_cells(req)?;
        // A poll-only refusal may be due to a hard limit or an OS allocator
        // refusal: force a major collection so dead old objects and cached
        // large chunks are reclaimed before giving up.
        self.next_major = true;
        // SAFETY: the caller's contract.
        unsafe { self.room_for(cells, Safepoint::Retry, roots)? };
        Ok(())
    }

    /// Collect before an allocation of `cells` VECRECs and check the
    /// limits after, or, with collections inhibited, check the vector limit
    /// against what is allocated and leave the collection due. Returns
    /// whether it collected.
    ///
    /// # Safety
    /// As for [`Core::collect`].
    // R: memory.c:allocVector3 (2709-2714), R_gc_internal
    unsafe fn room_for<R: Trace + ?Sized>(
        &mut self,
        cells: usize,
        kind: Safepoint,
        roots: &mut R,
    ) -> Result<bool, AllocError> {
        if self.gc_inhibit > 0 {
            // R_gc_internal's `!R_GCEnabled` branch: mem_err_heap if the
            // vector heap cannot grow, else the collection waits
            if !self.sizes.within_vector_limit(cells) {
                return Err(AllocError::VectorMemory { limit: self.sizes.max_vsize() });
            }
            if !self.due {
                self.set_due();
            }
            return Ok(false);
        }
        // SAFETY: the caller's contract.
        unsafe { self.collect_needing(cells, kind, roots) };
        if self.sizes.nodes_in_use >= self.sizes.n_size {
            return Err(AllocError::ConsMemory { limit: self.sizes.max_nsize() });
        }
        if self.sizes.vheap_free() < cells {
            return Err(AllocError::VectorMemory { limit: self.sizes.max_vsize() });
        }
        Ok(true)
    }

    // ---- CHARSXPs and symbols -------------------------------------------

    fn alloc_char(&mut self, bytes: &[u8], gpbits: u16, h: u32) -> Result<Sexp, NeedGc> {
        let n = bytes.len();
        // (a slice's length leaves room for the header: no overflow)
        let size = charsxp_bytes(n);
        let x = self.alloc_sized(CHARSXP, n, size, vec_cells(CHARSXP, n))?;
        // SAFETY: `x` has room for the bytes and their NUL, and `bytes`, a
        // borrow of memory outside the slot just handed out, cannot overlap it.
        unsafe {
            *(x.0.add(charsxp::OFF_HASH) as *mut u64) = h as u64;
            x.set_std_len(bytes.len() as isize);
            x.set_truelen(0);
            let d = x.0.add(charsxp::OFF_DATA);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), d, bytes.len());
            *d.add(bytes.len()) = 0;
            x.set_gp(gpbits);
        }
        Ok(x)
    }

    /// The cached CHARSXP for `bytes` with encoding bits `encbits` (a
    /// combination of `gp::charsxp::{UTF8, LATIN1, BYTES}`; ASCII is computed here
    /// and replaces the others, as mkCharLenCE does). The caller has
    /// rejected embedded NULs. Never collects.
    pub fn mk_char(&mut self, bytes: &[u8], encbits: u16) -> Result<Sexp, NeedGc> {
        self.mk_char_or(bytes, encbits, || {})
    }

    /// `mk_char`, calling `on_miss` before it creates a CHARSXP: checks
    /// that only a new string can fail (a cached one passed them) cost
    /// nothing on a hit.
    #[inline]
    pub fn mk_char_or(&mut self, bytes: &[u8], encbits: u16, on_miss: impl FnOnce()) -> Result<Sexp, NeedGc> {
        self.mk_char_ascii_or(bytes, bytes.is_ascii(), encbits, on_miss)
    }

    /// `mk_char` for bytes whose ASCII-ness the caller knows (`ascii`
    /// must be `bytes.is_ascii()`): no scan.
    #[inline]
    pub fn mk_char_ascii(&mut self, bytes: &[u8], ascii: bool, encbits: u16) -> Result<Sexp, NeedGc> {
        debug_assert_eq!(ascii, bytes.is_ascii());
        self.mk_char_ascii_or(bytes, ascii, encbits, || {})
    }

    #[inline]
    fn mk_char_ascii_or(
        &mut self,
        bytes: &[u8],
        ascii: bool,
        encbits: u16,
        on_miss: impl FnOnce(),
    ) -> Result<Sexp, NeedGc> {
        self.mk_char_hashed(bytes, ascii, encbits, hash_bytes(bytes), on_miss)
    }

    /// `mk_char_ascii` for bytes whose [`hash_bytes`] the caller has.
    #[inline]
    fn mk_char_hashed(
        &mut self,
        bytes: &[u8],
        ascii: bool,
        encbits: u16,
        h: u32,
        on_miss: impl FnOnce(),
    ) -> Result<Sexp, NeedGc> {
        debug_assert_eq!(h, hash_bytes(bytes));
        let bits = if ascii {
            gp::charsxp::ASCII
        } else {
            encbits & (gp::charsxp::UTF8 | gp::charsxp::LATIN1 | gp::charsxp::BYTES)
        } | gp::charsxp::CACHED;
        if let Some(c) = self.find_char_hashed(bytes, bits & !gp::charsxp::CACHED, h) {
            return Ok(c);
        }
        on_miss();
        let c = self.alloc_char(bytes, bits, h)?;
        // SAFETY: `c` is a new CHARSXP of this heap, and this table is its.
        unsafe { self.chars.insert(c) };
        // The first collection is always major (prunes the whole table), so
        // deferring young_chars tracking until after collection 0 avoids a
        // 32 KiB allocation on startup (`--vanilla -e 1`), and skipping it
        // under torture/gc_move/ROBIGO_GC_GEN=0 avoids dead work when minor
        // collections are disabled.
        if self.stats.collections > 0 && self.gen_gc_enabled && !self.gc_move && !self.torture() {
            self.young_chars.push(c);
        }
        Ok(c)
    }

    /// The cached CHARSXP for `bytes` whose encoding marks (ASCII included)
    /// are exactly `enc`, if there is one.
    pub fn find_char(&self, bytes: &[u8], enc: u16) -> Option<Sexp> {
        self.find_char_hashed(bytes, enc, hash_bytes(bytes))
    }

    #[inline]
    fn find_char_hashed(&self, bytes: &[u8], enc: u16, h: u32) -> Option<Sexp> {
        // SAFETY: the table's entries are live CHARSXPs: the collector removes
        // dead ones before it frees them.
        self.chars.find(h, |c| unsafe { c.gp() & crate::chars::ENC_MASK == enc && c.char_bytes() == bytes })
    }

    /// The symbol named `name` (GNU R's install). Never collects.
    #[inline]
    pub fn install(&mut self, name: &[u8]) -> Result<Sexp, NeedGc> {
        self.install_named(name, Sexp::NULL)
    }

    /// The symbol named by CHARSXP `c`'s bytes; a new one has `c` itself
    /// as its PRINTNAME, mark and all (names.c:installNoTrChar does this
    /// for ASCII text and for text in the locale's encoding).
    ///
    /// # Safety
    /// `c` must be a live CHARSXP of this heap.
    #[inline]
    pub unsafe fn install_char(&mut self, c: Sexp) -> Result<Sexp, NeedGc> {
        // SAFETY: `c` is live, this function's contract, and stays so and
        // in place: allocation does not collect, so nothing moves it while
        // the bytes are read.
        let name = unsafe { c.char_bytes() };
        self.install_named(name, c)
    }

    /// One body (one inlined hash lookup) for both: `printname` NULL makes
    /// a native CHARSXP of `name`.
    #[inline(never)]
    fn install_named(&mut self, name: &[u8], printname: Sexp) -> Result<Sexp, NeedGc> {
        // one hash for the heap's table, the arena's, its name record and
        // this heap's PRINTNAME
        let h = hash_bytes(name);
        if let Some(s) = self.syms.find(h, name) {
            return Ok(s);
        }
        // this heap's PRINTNAME, then the symbol, the process's (made by
        // the arena if no heap has made it, with the bits its name gives
        // it: nothing writes a symbol after it is made)
        let c = if printname.is_null() { self.mk_char_hashed(name, name.is_ascii(), 0, h, || {})? } else { printname };
        self.poll_symbol()?;
        let s = crate::arena::install(name, h, || SYMBOL_BITS.get().map_or((0, 0), |bits| bits(name)));
        // charged once it exists: a refused rule leaves no count behind
        self.charge_symbol();
        // SAFETY: `c` is live (nothing collected since it was made or
        // passed), and a CHARSXP has no children. The immortal symbol is
        // not traced, so its name must be immortal too. HASHASH and
        // HASHVALUE are GNU R's own marks on a symbol's name (install sets
        // them); the cache's lookups ignore HASHASH (`chars::ENC_MASK`).
        unsafe {
            self.make_immortal(c);
            // R: names.c:install (SET_HASHVALUE, SET_HASHASH on the PRINTNAME).
            // Not on the shared "" (a symbol named "" GNU R never installs),
            // which no isolate writes.
            if !crate::shared::is_shared(c) {
                c.set_truelen(s.sym_hash() as isize);
                c.set_gp(c.gp() | crate::gp::charsxp::HASHASH);
            }
        }
        // SAFETY: a symbol, and an immortal CHARSXP of this heap (or "").
        unsafe { self.set_printname(s, c) };
        // SAFETY: published by the arena's install.
        unsafe { self.syms.insert(s) };
        Ok(s)
    }

    pub fn find_symbol(&self, name: &[u8]) -> Option<Sexp> {
        self.syms.find(hash_bytes(name), name)
    }

    /// How many CHARSXPs the cache contains, dead ones not yet pruned included.
    pub fn char_cache_len(&self) -> usize {
        self.chars.len()
    }

    pub fn symbol_count(&self) -> usize {
        self.syms.len()
    }

    pub fn symbols(&self) -> impl Iterator<Item = Sexp> + '_ {
        self.syms.iter()
    }

    // ---- roots ---------------------------------------------------------

    // R: memory.c:R_PreserveObject / R_ReleaseObject (the list form):
    // each preserve adds an entry, each release removes the most recent
    // matching one
    /// # Safety
    /// `x` must be a live object of this heap: every collection traces it
    /// until it is released.
    #[inline]
    pub unsafe fn preserve(&mut self, x: Sexp) {
        self.precious.insert(x);
    }

    /// End the most recent [`Core::preserve`] of `x` (none: nothing happens).
    /// Only addresses are compared; the hazard is which entry goes.
    ///
    /// # Safety
    /// `x` is null or a live object of this heap, and the caller ends only a
    /// preservation it owns: the `release` pairs with a [`Core::preserve`]
    /// of the same object made by (or on behalf of) the caller. Then it
    /// ends exactly the preservation meant. A live `x` the caller never
    /// preserved still matches another owner's entry and removes it,
    /// un-rooting an object that owner still uses, which the next
    /// collection frees; a stale one (an object since moved or freed, its
    /// address perhaps reused by another preserved object) can do the same,
    /// or match nothing and leak the entry.
    #[inline]
    pub unsafe fn release(&mut self, x: Sexp) {
        self.precious.remove(x);
    }

    /// # Safety
    /// `w` must be a live, fully initialized WEAKREFSXP of this heap: the
    /// collector keeps it and follows those fields on every collection.
    pub unsafe fn register_weak_ref(&mut self, w: Sexp) {
        // R: memory.c:NewWeakRef prepends to R_weak_refs: the list is kept
        // oldest first (a push, not an O(n) insert at the front), and walked
        // newest first where its order shows (a finalizer pass,
        // [`Core::pop_finalizable_before`])
        self.weak_refs.push(w);
        // a frozen key must be able to die (`freeze.rs`): ordinary from the
        // next collection on
        // SAFETY: the caller's contract: element 0 is the key.
        unsafe {
            let key = Self::weak_field(w, 0);
            self.request_unfreeze(key);
        }
    }

    pub fn pending_finalizer_count(&self) -> usize {
        self.weak_refs
            .iter()
            // SAFETY: every collection marks the objects in `weak_refs`.
            .filter(|w| !w.is_null() && unsafe { w.gp() } & gp::weakref::READY_TO_FINALIZE != 0)
            .count()
    }

    pub fn finalizers_pending(&self) -> bool {
        self.finalizers_pending
    }

    /// The end of a finalizer pass (`RunFinalizers`' last statement):
    /// what is still ready waits for the next collection.
    pub fn end_finalizer_pass(&mut self) {
        self.finalizers_pending = false;
        self.weak_refs.retain(|w| !w.is_null());
    }

    /// R: memory.c:R_RunExitFinalizers -- every onexit reference becomes
    /// ready, in place, and a pass is due (GNU R runs one whatever the
    /// pending flag says).
    pub fn queue_exit_finalizers(&mut self) {
        for &w in &self.weak_refs {
            // SAFETY: every collection marks the objects in `weak_refs`.
            unsafe {
                if !w.is_null() && w.gp() & gp::weakref::FINALIZE_ON_EXIT != 0 {
                    w.set_gp(w.gp() | gp::weakref::READY_TO_FINALIZE);
                }
            }
        }
        self.finalizers_pending = true;
    }

    /// The next weak reference of a `RunFinalizers` pass: the newest ready
    /// one older than `before` (the position the last one had; `usize::MAX`
    /// to start), taken out of the list before its finalizer runs, with
    /// its position. GNU R's pass walks `R_weak_refs` once, newest first:
    /// a reference readied during the pass runs in it only if it is older
    /// than the one running then, and one registered during it waits for
    /// the next pass. The entry becomes null until the pass ends
    /// ([`Core::end_finalizer_pass`]), so no position moves.
    pub fn pop_finalizable_before(&mut self, before: usize) -> Option<(Sexp, usize)> {
        let end = before.min(self.weak_refs.len());
        let i = (0..end).rev().find(|&i| {
            let w = self.weak_refs[i];
            // SAFETY: every collection marks the objects in `weak_refs`.
            !w.is_null() && unsafe { w.gp() } & gp::weakref::READY_TO_FINALIZE != 0
        })?;
        Some((std::mem::replace(&mut self.weak_refs[i], Sexp::NULL), i))
    }

    pub fn pop_finalizable(&mut self) -> Option<Sexp> {
        self.pop_finalizable_before(usize::MAX).map(|(w, _)| w)
    }

    /// Release callbacks of external buffers the last
    /// collections found dead. They never run inside a collection; the
    /// API runs them at safe points.
    pub fn take_releases(&mut self) -> Vec<(ReleaseFn, usize)> {
        std::mem::take(&mut self.releases)
    }

    /// Open the C segment at `top` (native code below it is scanned while it
    /// runs), or close it with 0. Returns the previous top. Native entries
    /// set it: `robigo_heap_try_call65` exactly, at the routine's stack
    /// arguments.
    pub fn set_scan_top(&mut self, top: usize) -> usize {
        std::mem::replace(&mut self.open.top, top)
    }

    /// The open C segment's top (0: none; see [`Core::set_scan_top`]).
    pub fn scan_top(&self) -> usize {
        self.open.top
    }

    /// Where the open segment's top is stored, for the C trampoline that
    /// opens one at a native entry (`unwind::robigo_heap_try_call65`).
    ///
    /// Two words: the top, then the routine whose frames the segment holds
    /// (the native callee's entry point, for the pin report's attribution:
    /// `diag.rs`). A native entry writes both and restores both. The
    /// address is good while the core neither moves nor is dropped: a
    /// trampoline keeps it for as long as its routine runs.
    pub fn scan_top_slot(&mut self) -> *mut usize {
        (&raw mut self.open).cast()
    }

    pub fn call65_plain(&self) -> bool {
        self.call65_plain
    }

    /// C code called an export: close the open C segment, from `lo` up to
    /// its top, recorded in `seg`. From here until
    /// [`Core::reopen_scan_segment`] nothing below `lo` is scanned: the
    /// export and the code it runs keep objects only through precise roots,
    /// and their stack words, stale ones of earlier frames included, decide
    /// nothing.
    ///
    /// `lo` is exact, and the segment holds no Rust word, when the export's
    /// machine entry pushed the callee-saved registers C left in place just
    /// below its return address, before any Rust code of the export ran,
    /// and passes the lowest of their addresses: the mirror of the native
    /// entry's stub (`tests/heap.rs`'s `routine_collect` is such an entry
    /// on x86-64). An export without one spills the registers into `seg`
    /// ([`ScanSegment::spill_registers`]), whose `regs` are scanned with
    /// the segment, and passes `seg`'s address: then the words of its own
    /// frame above the node are in the segment too, and stale ones among
    /// them keep what they point at alive (and, under today's order, a weak
    /// reference's key: H2 step 6 ends that).
    ///
    /// # Safety
    /// Every word of the C frames, and every callee-saved register value C
    /// left in place, must be in `[lo, top)` or in `seg`'s spilled
    /// registers, and `lo` above the frames of the collector that may run
    /// before the reopen. `seg` must stay valid, and in place, until the
    /// matching reopen, which comes after those of segments closed later.
    #[inline(always)]
    pub unsafe fn close_scan_segment(&mut self, seg: *mut ScanSegment, lo: usize) {
        // SAFETY: the caller's contract.
        unsafe {
            (*seg).lo = lo;
            (*seg).hi = self.open.top;
            (*seg).routine = self.open.routine;
            (*seg).prev = self.scan_chain;
        }
        self.scan_chain = seg;
        self.open.top = 0;
    }

    /// Undo [`Core::close_scan_segment`] of `seg`, as the export returns
    /// to the C code.
    ///
    /// # Safety
    /// `seg` must be the innermost closed segment.
    #[inline(always)]
    pub unsafe fn reopen_scan_segment(&mut self, seg: *const ScanSegment) {
        // SAFETY: the caller's contract.
        unsafe {
            self.scan_chain = (*seg).prev;
            self.open.top = (*seg).hi;
            self.open.routine = (*seg).routine;
        }
    }

    /// The C segments' whole state: the open segment (top and routine) and
    /// the innermost closed one. A context saves it when it is pushed and a
    /// jump to the context restores it (docs/g3.md §6.5, as GNU R restores
    /// `R_PPStackTop`), so a `longjmp` that skipped an export's reopen (C
    /// code leaving a cleanup by its own `longjmp`, cpp11) lands with the
    /// state of the frame it lands in, and no dead segment node stays
    /// linked.
    #[inline(always)]
    pub fn scan_state(&self) -> ScanState {
        ScanState { top: self.open.top, routine: self.open.routine, chain: self.scan_chain }
    }

    /// # Safety
    /// `s` was taken in a frame that is still live (or is the one being
    /// returned to), so every segment its chain links is in a live frame,
    /// and every segment closed since that frame's own are gone.
    #[inline(always)]
    pub unsafe fn set_scan_state(&mut self, s: ScanState) {
        self.open.top = s.top;
        self.open.routine = s.routine;
        self.scan_chain = s.chain;
    }

    pub fn stack_bounds(&self) -> (usize, usize) {
        (self.stack_lo, self.stack_top)
    }

    // R: memory.c:FORCE_GC
    #[cold]
    #[inline(never)]
    fn force_gc(&mut self) -> bool {
        self.force_wait -= 1;
        if self.force_wait > 0 {
            return false;
        }
        self.force_wait = self.force_gap;
        self.torture_budget.fires()
    }

    pub fn torture(&self) -> bool {
        self.force_wait > 0
    }

    pub fn set_torture(&mut self, on: bool) {
        self.gc_torture(on as i32, 0);
    }

    pub fn torture_held(&self) -> bool {
        !self.moves_armed
    }

    /// Hold the torture set now (gctorture's counters, `ROBIGO_GC_MOVE`'s
    /// moves) until [`Core::arm_after_start`]: what
    /// `ROBIGO_TORTURE_AFTER_START=1` does when the core is made. The
    /// moving mode's bookkeeping goes on; only its moves wait.
    pub fn hold_torture_until_armed(&mut self) {
        // (only a gctorture that is on is held: with moves alone held, a
        // gctorture(TRUE) the start itself calls is not undone at the
        // arming; and one held gives way to any setting the start makes,
        // [`Core::gc_torture`])
        if self.force_wait > 0 {
            self.torture_held = Some((self.force_wait, self.force_gap));
            (self.force_wait, self.force_gap) = (0, 0);
        }
        self.moves_armed = false;
        self.retrigger();
    }

    pub fn arm_after_start(&mut self) {
        self.moves_armed = true;
        if let Some((wait, gap)) = self.torture_held.take() {
            (self.force_wait, self.force_gap) = (wait, gap);
            self.retrigger();
        }
    }

    pub fn arm_fail_alloc(&mut self) {
        self.fail_alloc_at(self.fail_at);
    }

    pub fn fail_at(&self) -> u64 {
        self.fail_at
    }

    pub fn fail_alloc_at(&mut self, n: u64) {
        self.fail_at = n;
        self.fail_armed = n > 0;
        self.fail_seen = 0;
        self.retrigger();
    }

    /// The torture counters: (allocations until the next forced
    /// collection, allocations between them); (0, 0) when off.
    pub fn torture_counters(&self) -> (i32, i32) {
        (self.force_wait, self.force_gap)
    }

    /// A collection due every `gap` allocations, the first after `wait` of
    /// them (`gap` 0 turns torture off; negative or NA values change
    /// nothing). Allocation never collects: each comes due, and the next
    /// safepoint serves it.
    // R: memory.c:R_gc_torture (without PROTECTCHECK: no inhibit_release)
    pub fn gc_torture(&mut self, gap: i32, wait: i32) {
        // (during ROBIGO_TORTURE_AFTER_START's hold, a setting the start
        // makes itself, gctorture(FALSE) or another gap, is the start's:
        // the held counters give way and the arming does not override it;
        // a negative gap, NA's, sets nothing and keeps them)
        if gap >= 0 {
            self.torture_held = None;
            // (the program's own torture, not the environment's)
            self.torture_budget = TortureBudget::UNLIMITED;
            self.force_wait = gap;
            self.force_gap = gap;
        }
        if gap > 0 && wait > 0 {
            self.force_wait = wait;
        }
        self.retrigger();
    }

    /// The weak references not yet finalized, ready ones included, oldest
    /// first: R_weak_refs reversed.
    pub fn weak_refs(&self) -> Vec<Sexp> {
        self.weak_refs.iter().copied().filter(|w| !w.is_null()).collect()
    }

    pub fn heap_reserved(&self) -> usize {
        self.heap.reserved + self.heap.large_cache_bytes
    }

    pub fn resolve(&self, w: usize) -> Option<Sexp> {
        self.heap.resolve(w).map(Sexp::of)
    }

    pub fn heap_bounds(&self) -> (usize, usize) {
        (self.heap.min_addr, self.heap.max_addr)
    }

    /// Whether `w` lies in memory this heap reserved (an object, free
    /// space or a block header): no claim that an object starts there.
    pub fn in_heap(&self, w: usize) -> bool {
        self.heap.chunk_of(w).is_some()
    }

    /// This heap's identity, which every object it allocated carries
    /// ([`Sexp::heap_id`]): the address of its remembered set, which no other
    /// live heap shares.
    #[inline(always)]
    pub fn id(&self) -> crate::HeapId {
        crate::HeapId(&*self.remembered as *const Remembered as usize)
    }

    // ---- collection ----------------------------------------------------

    /// # Safety
    /// `p` must be null or the start of an object of this heap that is not
    /// free: it, and later everything it reaches, is read.
    #[inline]
    unsafe fn mark_obj(&mut self, p: Sexp) {
        // SAFETY: the caller's contract. A live object's block is its address
        // rounded down to 64 KiB (a large object's is its chunk's base), and
        // either kind starts with a word that tells them apart. In a block `g`
        // is a granule of the data area, so the bitmap word is in `marks`.
        unsafe {
            if p.is_null() {
                return;
            }
            if p.flags() & flags::IMMORTAL != 0 {
                return;
            }
            #[cfg(test)]
            if Some(p) == self.late.probe.skip_mark {
                return;
            }
            // marks live beside the objects (the block's mark bitmap, a
            // large chunk's header word): marking never writes an object
            let b = (p.0 as usize & !(BLOCK - 1)) as *mut Block;
            if (*b).magic == 0x524f4249474f4241 {
                let g = (p.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                let w = (*b).marks.as_mut_ptr().add(g >> 6);
                let bit = 1u64 << (g & 63);
                if *w & bit != 0 {
                    return;
                }
                *w |= bit;
                (*b).marked = (*b).marked.wrapping_add(1);
                if self.arm_barriers {
                    self.promote_obj_barrier(p);
                }
                self.mark_stack.push(p);
            } else {
                self.mark_large_obj(p, b);
            }
        }
    }

    /// # Safety
    /// As for [`Core::mark_obj`]; `b` is the large chunk base for `p`.
    #[cold]
    #[inline(never)]
    unsafe fn mark_large_obj(&mut self, p: Sexp, b: *mut Block) {
        // SAFETY: `b` is a live large chunk header (`+8` epoch, `+16` age).
        unsafe {
            let m = (b as *mut u64).add(1);
            let age = (b as *mut u64).add(2);
            let promote_barrier = if self.in_minor_mark && *age < 2 {
                self.saw_young_large = true;
                if *m == self.epoch {
                    return;
                }
                *m = self.epoch;
                // Still young (not yet tenured): do not arm BARRIER yet
                // so it cannot enter `old_dirty` and become dangling if it
                // dies in the next minor GC; `sweep_minor` arms BARRIER
                // when `age` reaches 2.
                false
            } else {
                if *m >= self.full_epoch {
                    return;
                }
                *m = self.epoch;
                if !self.in_minor_mark {
                    *age = 2;
                }
                true
            };
            if promote_barrier && self.arm_barriers {
                self.promote_obj_barrier(p);
            }
            self.mark_stack.push(p);
        }
    }

    #[inline]
    pub(super) fn push_unprotected_old(&mut self, x: Sexp) {
        if !self.unprotected_old_set.is_empty() {
            if self.unprotected_old_set.insert(x) {
                self.unprotected_old.push(x);
            }
            return;
        }
        if self.unprotected_old.contains(&x) {
            return;
        }
        self.unprotected_old.push(x);
        if self.unprotected_old.len() > 16 {
            self.unprotected_old_set.reserve(self.unprotected_old.len());
            for &elt in &self.unprotected_old {
                self.unprotected_old_set.insert(elt);
            }
        }
    }

    #[inline]
    fn clear_unprotected_old(&mut self) {
        self.unprotected_old.clear();
        if !self.unprotected_old_set.is_empty() {
            self.unprotected_old_set.clear();
        }
    }

    /// # Safety
    /// `p` is a live mortal object of this heap during marking.
    #[inline(never)]
    unsafe fn promote_obj_barrier(&mut self, p: Sexp) {
        // SAFETY: `p` is a live mortal object of this heap.
        unsafe {
            let ty = p.typ();
            if ty != CHARSXP {
                if p.extra() & crate::extra::SEEN_BY_C != 0 && matches!(ty, VECSXP | STRSXP | EXPRSXP) {
                    if p.flags() & flags::BARRIER != 0 {
                        p.set_flag_raw(flags::BARRIER, false);
                    }
                    self.push_unprotected_old(p);
                } else if p.flags() & flags::BARRIER == 0 {
                    p.set_flag_raw(flags::BARRIER, true);
                }
            }
        }
    }

    /// # Safety
    /// As for [`Core::mark_obj`], except that `p` must not be null.
    #[inline]
    unsafe fn is_marked(&self, p: Sexp) -> bool {
        // SAFETY: as in `mark_obj`, for reads.
        unsafe {
            if p.flags() & flags::IMMORTAL != 0 {
                return true;
            }
            let b = (p.0 as usize & !(BLOCK - 1)) as *mut Block;
            if (*b).magic == 0x524f4249474f4241 {
                let g = (p.0 as usize - Block::data_ptr(b) as usize) / GRANULE;
                (*b).marks[g >> 6] & (1u64 << (g & 63)) != 0
            } else if self.in_minor_mark && *(b as *const u64).add(2) < 2 {
                *(b as *const u64).add(1) == self.epoch
            } else {
                *(b as *const u64).add(1) >= self.full_epoch
            }
        }
    }

    /// [`Core::mark_obj`], or in a young collection (`Y`) [`Core::mark_young`]:
    /// the object's address after marking (its copy's if it moved).
    ///
    /// # Safety
    /// As for those.
    #[inline(always)]
    unsafe fn mark_y<const Y: bool>(&mut self, p: Sexp) -> Sexp {
        // SAFETY: the caller's contract.
        unsafe {
            if Y {
                self.mark_young(p)
            } else {
                self.mark_obj(p);
                p
            }
        }
    }

    /// # Safety
    /// As for [`Core::trace`].
    #[inline(always)]
    unsafe fn trace_y<const Y: bool>(&mut self) {
        // SAFETY: the caller's contract.
        unsafe { if Y { self.trace_young() } else { self.trace() } }
    }

    /// # Safety
    /// As for [`Core::trace`], during a young collection's marking.
    unsafe fn trace_young(&mut self) {
        while let Some(p) = self.mark_stack.pop() {
            // SAFETY: as in `trace`.
            unsafe {
                if p.typ() == CHARSXP {
                    self.marked_chars += (p.gp() & gp::charsxp::CACHED != 0) as usize;
                    continue;
                }
                p.trace_fields(&mut mover::MarkYoung(self));
            }
        }
    }

    /// Field `i` of a weak reference, as [`Core::weak_field`]; in a young
    /// collection (`Y`) a field naming a moved object takes its copy first.
    ///
    /// # Safety
    /// As for [`Core::weak_field`], during a collection's marking.
    #[inline(always)]
    unsafe fn weak_field_y<const Y: bool>(w: Sexp, i: usize) -> Sexp {
        // SAFETY: the caller's contract; an old copy's link word is its copy.
        unsafe {
            let x = Self::weak_field(w, i);
            if Y && !x.is_null() && x.typ() == mover::FORWARDED {
                let q = Sexp::of(*(x.0.add(header::OFF_LINK) as *const *mut u8));
                Self::set_weak_field(w, i, q);
                return q;
            }
            x
        }
    }

    /// Write field `i` of a weak reference (the collector's: no barrier).
    ///
    /// # Safety
    /// As for [`Core::weak_field`]; `v` null or an object.
    #[inline(always)]
    unsafe fn set_weak_field(w: Sexp, i: usize, v: Sexp) {
        // SAFETY: element `i` of a standard vector's pointer payload.
        unsafe { *(w.std_data() as *mut Sexp).add(i) = v }
    }

    /// # Safety
    /// Only during a collection, on a mark stack of live objects whose
    /// fields contain live objects (the rules of the raw setters).
    unsafe fn trace(&mut self) {
        if self.in_minor_mark {
            // SAFETY: the caller's contract.
            unsafe { self.trace_minor() };
            return;
        }
        while let Some(p) = self.mark_stack.pop() {
            // SAFETY: the caller's contract: `p` is live, its fields are null
            // or live, and the marker reaches objects only through the edges
            // it is shown.
            unsafe {
                if p.typ() == CHARSXP {
                    // every cached CHARSXP is in the table (mk_char)
                    self.marked_chars += (p.gp() & gp::charsxp::CACHED != 0) as usize;
                    continue;
                }
                p.trace_fields(&mut Mark(self));
            }
        }
    }

    /// Minor-collection trace loop: tracks parents pointing at non-tenured
    /// (`age < 2`) large chunks so they stay in `old_dirty`.
    ///
    /// # Safety
    /// As for [`Core::trace`], during a minor collection.
    unsafe fn trace_minor(&mut self) {
        while let Some(p) = self.mark_stack.pop() {
            // SAFETY: as in `trace`.
            unsafe {
                if p.typ() == CHARSXP {
                    self.marked_chars += (p.gp() & gp::charsxp::CACHED != 0) as usize;
                    continue;
                }
                self.saw_young_large = false;
                p.trace_fields(&mut Mark(self));
                if self.saw_young_large && p.flags() & flags::IMMORTAL == 0 {
                    self.keep_dirty.push(p);
                }
            }
        }
    }

    /// # Safety
    /// `w` must be a live, standard WEAKREFSXP longer than `i`.
    unsafe fn weak_field(w: Sexp, i: usize) -> Sexp {
        // SAFETY: element `i` of a standard vector's pointer payload.
        unsafe { *(w.std_data() as *const Sexp).add(i) }
    }

    /// GNU R's weak-reference protocol (memory.c RunGenCollect): values
    /// and finalizers of references with live keys are live; references
    /// whose key died are ready to finalize; every reference keeps its key,
    /// value and finalizer alive this round (its finalizer pass clears
    /// them). In three steps, so that the pin report can watch the C
    /// segments between the decision and the keeping
    /// ([`Core::weak_fixpoint`], [`Core::classify_weak_refs`],
    /// [`Core::keep_weak_fields`]).
    ///
    /// # Safety
    /// Only during a collection, after the roots are marked.
    unsafe fn process_weak_refs<const Y: bool>(&mut self) {
        // SAFETY: the caller's contract, the three steps' own.
        unsafe {
            self.weak_fixpoint::<Y>();
            self.classify_weak_refs::<Y>();
            self.keep_weak_fields::<Y>();
        }
    }

    /// # Safety
    /// As for [`Core::process_weak_refs`].
    unsafe fn weak_fixpoint<const Y: bool>(&mut self) {
        if self.weak_refs.is_empty() {
            return;
        }
        // SAFETY: `register_weak_ref`'s contract makes every entry an
        // initialized WEAKREFSXP. `collect` marked them, and nothing has been
        // swept since, so their fields still point at objects (or, in a young
        // collection, at old copies, which `weak_field_y` resolves).
        unsafe {
            let mut changed = false;
            let mut pending: Vec<Sexp> = Vec::new();
            for i in 0..self.weak_refs.len() {
                let w = self.weak_refs[i];
                if w.is_null() {
                    continue;
                }
                let key = Self::weak_field_y::<Y>(w, 0);
                if self.is_marked(key) {
                    let mut newly_marked = false;
                    for k in 1..3 {
                        let v = Self::weak_field_y::<Y>(w, k);
                        if !self.is_marked(v) {
                            let v = self.mark_y::<Y>(v);
                            if Y {
                                Self::set_weak_field(w, k, v);
                            }
                            newly_marked = true;
                        }
                    }
                    if newly_marked {
                        self.trace_y::<Y>();
                        changed = true;
                    }
                } else {
                    pending.push(w);
                }
            }
            if !changed || pending.is_empty() {
                return;
            }
            // Iterate `pending` in reverse on each pass and compact untriggered
            // entries into `next` in exact reverse order: swapping `pending` and
            // `next` naturally alternates backward and forward passes while
            // preserving registration order (never scrambling via swap_remove),
            // so forward, reverse, and head-last chains all converge in O(N).
            let mut next: Vec<Sexp> = Vec::with_capacity(pending.len());
            while changed && !pending.is_empty() {
                changed = false;
                next.clear();
                for &w in pending.iter().rev() {
                    let key = Self::weak_field_y::<Y>(w, 0);
                    if self.is_marked(key) {
                        let mut newly_marked = false;
                        for k in 1..3 {
                            let v = Self::weak_field_y::<Y>(w, k);
                            if !self.is_marked(v) {
                                let v = self.mark_y::<Y>(v);
                                if Y {
                                    Self::set_weak_field(w, k, v);
                                }
                                newly_marked = true;
                            }
                        }
                        if newly_marked {
                            self.trace_y::<Y>();
                            changed = true;
                        }
                    } else {
                        next.push(w);
                    }
                }
                std::mem::swap(&mut pending, &mut next);
            }
        }
    }

    /// memory.c CheckFinalizers: every reference whose key is unmarked is
    /// ready to finalize (with or without a finalizer), and stays in the
    /// list, whose order a finalizer pass walks; `R_finalizers_pending` is
    /// whether any is ready.
    ///
    /// # Safety
    /// As for [`Core::process_weak_refs`], after the fixed point.
    unsafe fn classify_weak_refs<const Y: bool>(&mut self) {
        // SAFETY: as in `weak_fixpoint`.
        // (in place: a ready reference stays in R_weak_refs until its
        // finalizer is about to run)
        unsafe {
            let mut pending = false;
            for i in 0..self.weak_refs.len() {
                let w = self.weak_refs[i];
                if w.is_null() {
                    continue;
                }
                if w.gp() & gp::weakref::READY_TO_FINALIZE == 0 && !self.is_marked(Self::weak_field_y::<Y>(w, 0)) {
                    w.set_gp(w.gp() | gp::weakref::READY_TO_FINALIZE);
                }
                pending |= w.gp() & gp::weakref::READY_TO_FINALIZE != 0;
            }
            self.finalizers_pending = pending;
        }
    }

    /// Every reference keeps its key, value and finalizer alive for this
    /// round (RunFinalizers clears them). After the classification:
    /// memory.c:RunGenCollect determines every ready key before keeping
    /// keys and finalizers alive, and marking during the classification
    /// would defer another finalizer of the same key (or a mutually
    /// reachable key) by one collection.
    ///
    /// # Safety
    /// As for [`Core::process_weak_refs`], after the classification.
    unsafe fn keep_weak_fields<const Y: bool>(&mut self) {
        // SAFETY: as in `weak_fixpoint`.
        unsafe {
            for i in 0..self.weak_refs.len() {
                let w = self.weak_refs[i];
                if w.is_null() {
                    continue;
                }
                for k in 0..3 {
                    let v = self.mark_y::<Y>(Self::weak_field_y::<Y>(w, k));
                    if Y {
                        Self::set_weak_field(w, k, v);
                    }
                }
            }
            self.trace_y::<Y>();
        }
    }

    /// Mark what the closed C segments point at (and what that reaches).
    /// The collector's own frames, and every Rust frame, are not read.
    ///
    /// # Safety
    /// `ctx` must be the core `collect_needing` passed to
    /// `robigo_heap_spill`, the only way to reach it during this call, and
    /// the thread must be the core's.
    unsafe extern "C" fn scan_segments<const Y: bool>(ctx: *mut c_void) {
        // SAFETY: `ctx` is as the caller promises. Each segment is mapped
        // stack of this thread (collect checked the thread, and a segment
        // lies in frames that are suspended above this one), and the
        // segment nodes are live (an export's frame holds each until it
        // returns). The words of the segments, which can be uninitialized or
        // borrowed exclusively by a suspended frame, are read by C
        // (`scan_words`), never by Rust.
        unsafe {
            let c = &mut *(ctx as *mut Core);
            let marker = 0usize;
            let sp = std::hint::black_box(&marker) as *const usize as usize;
            let mut seg = c.scan_chain;
            while !seg.is_null() {
                let s = &*seg;
                c.scan_words(s.lo.max(sp), s.hi.min(c.stack_top));
                let regs = s.regs.as_ptr() as usize;
                c.scan_words(regs, regs + std::mem::size_of_val(&s.regs));
                seg = s.prev;
            }
            c.trace_y::<Y>();
        }
    }

    /// Mark what the words in `[from, to)` point at: a range of this
    /// thread's stack, or a segment node's spilled registers. C reads the
    /// words (shim.c's `robigo_heap_scan_words`, #745): they can be
    /// uninitialized or exclusively borrowed by a suspended frame, which
    /// Rust may not read. Rust sees only the values in the heap's range.
    ///
    /// # Safety
    /// `[from, to)` is readable memory of this thread, read while marking.
    unsafe fn scan_words(&mut self, from: usize, to: usize) {
        let (min, max) = (self.heap.min_addr, self.heap.max_addr);
        // SAFETY: the caller's contract; `scan_hit` gets this core back
        // and is the only user of it during the call.
        unsafe {
            crate::unwind::robigo_heap_scan_words(from, to, min, max, Self::scan_hit, self as *mut Core as *mut c_void)
        }
    }

    /// # Safety
    /// `ctx` is the core `scan_words` passed, marking.
    unsafe extern "C" fn scan_hit(ctx: *mut c_void, _at: usize, v: usize) {
        // SAFETY: the caller's contract.
        unsafe { (*(ctx as *mut Core)).keep_candidates(v) }
    }

    /// # Safety
    /// During a collection's segment scan.
    unsafe fn keep_candidates(&mut self, v: usize) {
        for p in self.scan_candidates(v).into_iter().flatten() {
            // SAFETY: `resolve` returns allocated objects of this heap.
            unsafe {
                self.mark_obj(Sexp::of(p));
                self.pin(Sexp::of(p));
            }
        }
    }

    /// The objects a word `v` of the conservative scan keeps: the one it
    /// points into, and the one it is one past the end of.
    fn scan_candidates(&self, v: usize) -> [Option<*mut u8>; 2] {
        let (min, max) = (self.heap.min_addr, self.heap.max_addr);
        // (`max` itself is no object's address, but it is one past the end
        // of the highest chunk's last object)
        let a = if v < max { self.heap.resolve(v) } else { None };
        // a word on a granule boundary may be one past the end of the
        // previous object's data (a loop bound, p + n)
        let b = if v.is_multiple_of(GRANULE) && v > min {
            // SAFETY: `resolve` returns allocated objects, whose header
            // `has_inline_data` reads.
            self.heap.resolve(v - 1).filter(|&p| unsafe { has_inline_data(Sexp::of(p)) })
        } else {
            None
        };
        [a, b]
    }

    /// A full collection (`gc()`, `R_gc()`), whether or not one is due and
    /// whether or not collections are inhibited. Returns the pause in
    /// nanoseconds. Release callbacks of dead EXTDATA objects are queued
    /// ([`Core::take_releases`]); queued finalizers do not run here (see
    /// [`Core::pop_finalizable`]).
    ///
    /// # Safety
    /// Every edge `roots` shows is null or a live object of this heap, and
    /// every object the caller still needs is reachable from `roots`, the
    /// heap's own roots (the precious set, weak references, the store
    /// barrier's log) or a closed C segment: nothing else keeps one alive.
    /// Tracing `roots` shows the same edges each time within one collection
    /// (a moving one traces them twice: to mark, then to forward).
    ///
    /// # Panics
    /// If a C segment is open (C code runs, and the export that collects
    /// did not close its segment), if a collection is already running, or
    /// if called from another thread, or if a panic earlier left the heap
    /// poisoned. A panic while the objects are marked, moved and forwarded
    /// (a `Trace` impl's, say) unwinds with the heap poisoned: objects may
    /// be forwarded copies, so every later collection panics, and the heap
    /// is only good to drop (which still runs every EXTDATA release once).
    // R: memory.c:R_gc -> R_gc_internal(0)
    pub unsafe fn collect<R: Trace + ?Sized>(&mut self, roots: &mut R) -> u64 {
        // SAFETY: the caller's contract.
        unsafe { self.collect_needing(0, Safepoint::Explicit, roots) }
    }

    /// # Safety
    /// As for [`Core::collect`].
    #[inline]
    pub unsafe fn safepoint<R: Trace + ?Sized>(&mut self, kind: Safepoint, roots: &mut R) -> bool {
        if !self.due || self.gc_inhibit > 0 {
            return false;
        }
        // SAFETY: the caller's contract.
        unsafe { self.collect_needing(0, kind, roots) };
        true
    }

    /// A full collection before allocating `size_needed` VECRECs; the heap
    /// sizes are adjusted for it afterwards. Generic in the roots only:
    /// the rest is [`Core::begin_collection`] and
    /// [`Core::finish_collection`].
    ///
    /// # Safety
    /// As for [`Core::collect`].
    // R: memory.c:R_gc_internal (RunGenCollect, then AdjustHeapSize after a
    // collection of every generation: here each one is)
    #[inline(never)]
    unsafe fn collect_needing<R: Trace + ?Sized>(&mut self, size_needed: usize, kind: Safepoint, roots: &mut R) -> u64 {
        // R: memory.c:R_gc_internal
        self.sizes.n_maxused = self.sizes.n_maxused.max(self.sizes.nodes_in_use);
        self.sizes.v_maxused = self.sizes.v_maxused.max(self.sizes.valloc);
        if self.stats_mode != StatsMode::Off {
            self.peaks = self.peaks_now();
        }
        let t0 = self.begin_collection();
        // SAFETY: nothing was freed since the last sweep, so the heap's own
        // lists contain objects whose fields are objects (the rooting
        // contracts of `preserve`, `register_weak_ref` and the store
        // barrier); the caller vouches for `roots`.
        unsafe {
            // a panic out of marking and moving leaves the heap halfway
            // (forwarded objects, `collecting` set): poisoned until both
            // end, so an unwinding panic leaves it set and the heap is
            // never collected again
            // the lazy freeze (`freeze.rs`): the first collection after the
            // boot boundary freezes, before anything is marked
            // (poisoned first: a panic inside the freeze leaves headers
            // flagged and a partial frozen list, Sol step 2 r1 S1)
            self.poisoned = true;
            #[cfg(feature = "test-support")]
            if self.fault_panic_on_collect {
                self.fault_panic_on_collect = false;
                panic!("robigo: fault-injected panic during GC collection");
            }
            // Decide whether this collection runs as a minor (young-only) or
            // major (full-heap) collection. Explicit `gc()`, debug modes
            // (`gc_move`, `freeze_check`), freeze passes with pending work,
            // OOM refusal tests, and scheduled major collections run full.
            // Late-freeze batches are deferred to the next natural major
            // collection so first-time base function calls on a large live
            // heap do not force a full-heap scan.
            const MINOR_MAX: u32 = 100;
            let is_major = kind == Safepoint::Explicit
                || self.stats.collections == 0
                || !self.gen_gc_enabled
                || self.gc_move
                || self.torture()
                || self.next_major
                || self.minor_since_major >= MINOR_MAX
                || self.boot_boundary.is_some()
                || (self.freeze_check != 0 && (!self.frozen.is_empty() || self.freeze_enabled()))
                || self.heap.refuse_chunks
                || self.has_frozen_pass_work(roots);

            self.arm_barriers = self.gen_gc_enabled && !self.gc_move && !self.torture();
            if !is_major {
                self.in_minor_mark = true;
                self.keep_dirty.clear();
                self.mark_heap_roots_minor();
                roots.trace(&mut Mark(self));
                self.mark_rest_minor();
                self.sweep_minor();
                self.rearm_old_dirty();
                self.in_minor_mark = false;
                // R: memory.c:RunGenCollect (lines 1983-1992): escalate to a
                // major collection immediately if free space is still below
                // what this allocation needs, or schedule the next collection
                // as major if free space is below R_MinFreeFrac.
                let free_nodes = self.sizes.n_size.saturating_sub(self.sizes.nodes_in_use);
                let vheap_free = self.sizes.vheap_free();
                if free_nodes == 0 || vheap_free < size_needed {
                    self.epoch += 1;
                    self.marked_chars = 0;
                } else {
                    let min_free = self.sizes.min_free_frac();
                    if (free_nodes as f64) < min_free * self.sizes.n_size as f64
                        || (vheap_free as f64) < size_needed as f64 + min_free * self.sizes.v_size as f64
                    {
                        self.next_major = true;
                    } else {
                        self.minor_since_major += 1;
                        if self.minor_since_major >= MINOR_MAX {
                            self.next_major = true;
                        }
                    }
                    self.poisoned = false;
                    return self.finish_collection(size_needed, kind, t0, false);
                }
            }

            // Major (full) collection: clear all sticky marks before any
            // freeze pass or full mark runs.
            self.clear_all_marks();

            if self.boundary_drawn() {
                self.collections_after_boundary += 1;
            }
            if self.boot_boundary.is_some() {
                self.freeze_at_boundary(roots);
            }
            // the frozen-reachability pass (`freeze.rs`) before anything is
            // marked: what the frozen graph no longer reaches thaws
            self.frozen_pass(roots);
            let batch = self.freeze_late();
            // (this collection's snapshot only: r4 S10)
            self.freeze_reach.clear();
            self.freeze_checking = false;
            self.freeze_full_now = false;
            // (with the freeze on, an empty frozen list is checked too: a stray
            // FROZEN bit is an I3 failure, Sol r1 S6)
            let mut due = false;
            if self.freeze_check != 0 && (!self.frozen.is_empty() || self.freeze_enabled()) {
                self.freeze_check_count = self.freeze_check_count.saturating_add(1);
                let period = if self.freeze_grow != 0 && self.stats.collections >= self.freeze_grow {
                    self.freeze_check.saturating_mul(FREEZE_CHECK_GROW)
                } else {
                    self.freeze_check
                };
                // the first collection with a frozen set (the freezing one,
                // under the lazy freeze) is checked whatever the period, and
                // it is a full check: a marking defect is caught where it
                // first runs, before unchecked collections free what it
                // missed and the process fails some other way
                // and so is a collection whose late step froze anything: a
                // defect of the batch is caught at the batch
                if self.freeze_check_count >= period
                    || (!self.frozen.is_empty() && self.freeze_checks_frozen == 0)
                    || batch
                {
                    self.freeze_check_count = 0;
                    due = true;
                }
            }
            if due {
                self.freeze_checks += 1;
                if self.frozen.is_empty() {
                    // before the freeze, or after the whole frozen set
                    // thawed: I3 alone (no FROZEN bit anywhere), and an I2
                    // that ran clears a pending one
                    if self.check_frozen_reach(roots) {
                        self.late.i2_pending = false;
                    }
                } else {
                    // the direct loop after marking, at every checked
                    // collection (its defect is transient)
                    self.freeze_checking = true;
                    // the persistent-state parts at the first collection
                    // with a frozen set, then every `freeze_full`-th
                    // checked one (its doc): I2 and I3 (the pass's bar,
                    // (d)), after the pass step, and the independent trace
                    // (the bar's (c)) for the comparison after marking;
                    // a late batch's collection is a full check too
                    if batch || self.freeze_checks_frozen.is_multiple_of(self.freeze_full as u64) {
                        // (counted, and its tally written, once its last
                        // part, the comparison after marking, has run)
                        self.freeze_full_now = true;
                        if self.check_frozen_reach(roots) {
                            self.late.i2_pending = false;
                        }
                        self.freeze_reach = self.independent_reach(roots);
                    } else if self.late.i2_pending && self.check_frozen_reach(roots) {
                        // a batch whose check could not run I2 (no freeze
                        // roots shown, or a pass that did not decide): I2
                        // and I3 at every due check until one runs I2
                        self.late.i2_pending = false;
                    }
                    self.freeze_checks_frozen += 1;
                }
            }
            if self.young_collection() {
                // ROBIGO_GC_MOVE=young:N (mover.rs): the pins first, then a
                // marking that copies the young objects as it reaches them
                self.pin_segments();
                self.mark_heap_roots_young();
                // the root walk's `dyn Visitor` instance, the full mover's
                // too (`forward_roots`): no third instance of it in the
                // embedder's crate, where its size moved inlining (H8: s3
                // +0.9% instructions)
                roots.trace::<dyn Visitor>(&mut mover::MarkYoung(self));
                self.mark_rest_young();
                self.retire_young();
            } else {
                self.mark_heap_roots();
                roots.trace(&mut Mark(self));
                self.mark_rest();
                if self.gc_move && self.moves_armed {
                    let moved = self.evacuate();
                    Self::forward_roots(roots);
                    self.forward_heap();
                    self.retire(moved);
                }
            }
            self.poisoned = false;
            self.finish_collection(size_needed, kind, t0, true)
        }
    }

    fn begin_collection(&mut self) -> (Instant, usize) {
        // the stack bounds below are Miri's empty stub, and the collection
        // would call the C shim: say so rather than fail at either (a
        // branch, so that what follows stays reachable code under Miri)
        if cfg!(miri) {
            panic!(
                "robigo: a collection under Miri (the collector calls the heap's C shim): mark the test #[cfg(not(miri))]"
            );
        }
        assert!(
            !self.poisoned,
            "robigo: this heap was left halfway by a panic during a collection's marking or moving: it can only be dropped"
        );
        assert!(!self.collecting, "robigo: a collection inside a collection");
        assert!(
            self.open.top == 0,
            "robigo: a collection while C code runs with its segment open: the export that collects must close it first (Core::close_scan_segment)"
        );
        let sp = stack_pointer();
        if sp < self.stack_lo || sp > self.stack_top {
            eprintln!("robigo: the R heap was used from a thread other than the R thread");
            std::process::abort();
        }
        self.collecting = true;
        // R: memory.c:gc_start_timing
        if self.gctime_enabled {
            self.gcstarttimes = proc_times();
        }
        if !self.quarantine.is_empty() {
            self.release_quarantine();
        }
        let allocated = self.alloc_since_gc;
        self.stats.bytes_allocated += allocated as u64;
        self.epoch += 1;
        self.marked_chars = 0;
        (
            robigo_inputs::instant(robigo_inputs::Why::process(
                "a collection's start",
                "its duration, for ROBIGO_GC_STATS's report; never kept in the heap",
            )),
            allocated,
        )
    }

    /// Mark the heap's own precise roots: the precious set, the weak
    /// reference objects (their fields are the weak pass's), the store
    /// barrier's log of immortal objects.
    ///
    /// # Safety
    /// During a collection, before anything is swept.
    unsafe fn mark_heap_roots_as<const Y: bool>(&mut self) {
        // SAFETY: the caller's contract; see `collect_needing`. In a young
        // collection each list entry and field takes its object's address
        // after marking (its copy's if it moved).
        unsafe {
            if !self.precious.is_empty() {
                let old = std::mem::take(&mut self.precious);
                if Y {
                    let mut next = HashMap::with_capacity_and_hasher(old.len(), BuildFx::default());
                    for (x, count) in old.counts {
                        let p = self.mark_y::<Y>(x);
                        *next.entry(p).or_insert(0) += count;
                    }
                    self.precious = PreciousSet { counts: next };
                } else {
                    for x in old.keys() {
                        self.mark_y::<Y>(x);
                    }
                    self.precious = old;
                }
            }
            for i in 0..self.weak_refs.len() {
                let w = self.mark_y::<Y>(self.weak_refs[i]);
                if Y {
                    self.weak_refs[i] = w;
                }
            }
            // immortal objects are never marked, but their fields can
            // change (a symbol's value, attributes set on a constant): the
            // store barrier logged them (nothing stores during a collection,
            // so the log is not borrowed elsewhere)
            let log = &*self.remembered.0.get();
            self.mark_stack.extend_from_slice(log);
        }
    }

    /// # Safety
    /// During a collection, after `begin_collection` and the precise roots.
    unsafe fn mark_rest_as<const Y: bool>(&mut self) {
        // SAFETY: the caller's contract; `spill` gets a callback and a
        // context of matching types, on the core's thread.
        unsafe {
            self.trace_y::<Y>();
            // ROBIGO_GC_FREEZE_CHECK: after the strong trace, before weak
            // references and C segments can mark what it missed (Sol r2 S5)
            if self.freeze_checking && !Y {
                self.check_frozen_marked();
                if std::mem::take(&mut self.freeze_full_now) {
                    self.freeze_full_checks += 1;
                    freeze::note_full_check(self.freeze_full_checks);
                }
            }
            // docs/g3.md §3, "What a collection marks" (L8): precise roots
            // (above), weak references and finalizers decided on them alone,
            // then the C segments as pins: what a C word reaches stays
            // allocated, and decides nothing.
            if !Y && self.diag.is_some() {
                self.weak_and_segments_diag();
            } else {
                self.process_weak_refs::<Y>();
                crate::unwind::robigo_heap_spill(Self::scan_segments::<Y>, self as *mut Core as *mut c_void);
            }
            if Y {
                self.forward_young_chars();
            }
            self.prune_chars();
        }
    }

    /// # Safety
    /// As for [`Core::mark_heap_roots_as`].
    unsafe fn mark_heap_roots(&mut self) {
        // SAFETY: the caller's contract.
        unsafe { self.mark_heap_roots_as::<false>() }
    }

    /// # Safety
    /// As for [`Core::mark_heap_roots_as`], after [`Core::pin_segments`].
    #[inline(never)]
    unsafe fn mark_heap_roots_young(&mut self) {
        // SAFETY: the caller's contract.
        unsafe { self.mark_heap_roots_as::<true>() }
    }

    /// # Safety
    /// As for [`Core::mark_rest_as`].
    unsafe fn mark_rest(&mut self) {
        // SAFETY: the caller's contract.
        unsafe { self.mark_rest_as::<false>() }
    }

    /// # Safety
    /// As for [`Core::mark_rest_as`].
    #[inline(never)]
    unsafe fn mark_rest_young(&mut self) {
        // SAFETY: the caller's contract.
        unsafe { self.mark_rest_as::<true>() }
    }

    /// Clear all sticky mark bits and young tracking before a major (full)
    /// collection so freeze passes and full marking start from a clean slate.
    ///
    /// # Safety
    /// At the start of a major collection, before any marking or freeze pass.
    unsafe fn clear_all_marks(&mut self) {
        // SAFETY: `self.heap.chunks` holds live chunks and claimed blocks have
        // initialized headers; `old_dirty` contains live mortal old objects.
        unsafe {
            self.full_epoch = self.epoch;
            for b in self.heap.young_blocks.drain(..) {
                (*b).set_young_tracked(false);
            }
            self.heap.tenured_large_bytes += self.heap.young_large_bytes;
            self.heap.young_large_bytes = 0;
            self.heap.young_large.clear();
            self.young_chars.clear();
            self.clear_unprotected_old();
            self.keep_dirty.clear();
            self.in_minor_mark = false;
            let old_dirty = &mut *self.remembered.4.get();
            let rearm = self.arm_barriers;
            for x in old_dirty.drain(..) {
                if rearm && x.flags() & flags::IMMORTAL == 0 && !crate::shared::is_shared(x) {
                    x.set_flag_raw(flags::BARRIER, true);
                }
            }
            if self.has_sticky_marks {
                for c in &self.heap.chunks {
                    if c.large {
                        continue;
                    }
                    for bi in 0..c.claimed as usize {
                        let b = (c.base + bi * BLOCK) as *mut Block;
                        if (*b).class != CLASS_NONE {
                            (*b).marked = 0;
                            (*b).marks = [0; START_WORDS];
                        }
                    }
                }
                self.has_sticky_marks = false;
            }
        }
    }

    /// Re-arm `flags::BARRIER` on mortal old objects logged in `old_dirty`
    /// after a minor collection has promoted all of their young children.
    ///
    /// # Safety
    /// During a minor collection, after marking and before sweeping.
    unsafe fn rearm_old_dirty(&mut self) {
        // SAFETY: every entry in `old_dirty` is a live old object (minor GC
        // never frees old objects) and nothing else borrows `remembered.4`.
        unsafe {
            let old_dirty = &mut *self.remembered.4.get();
            for x in old_dirty.drain(..) {
                if x.flags() & flags::IMMORTAL != 0 || crate::shared::is_shared(x) {
                    continue;
                }
                if x.extra() & crate::extra::SEEN_BY_C != 0 && matches!(x.typ(), VECSXP | STRSXP | EXPRSXP) {
                    if x.flags() & flags::BARRIER != 0 {
                        x.set_flag_raw(flags::BARRIER, false);
                    }
                    self.push_unprotected_old(x);
                } else if x.flags() & flags::BARRIER == 0 {
                    x.set_flag_raw(flags::BARRIER, true);
                }
            }
            // Keep parents that still reference a non-tenured (`age < 2`)
            // large chunk in `old_dirty` for the next minor collection.
            for x in self.keep_dirty.drain(..) {
                if x.flags() & flags::IMMORTAL != 0 || crate::shared::is_shared(x) {
                    continue;
                }
                if x.extra() & crate::extra::SEEN_BY_C != 0 && matches!(x.typ(), VECSXP | STRSXP | EXPRSXP) {
                    continue;
                }
                if x.flags() & flags::BARRIER != 0 {
                    x.set_flag_raw(flags::BARRIER, false);
                    old_dirty.push(x);
                }
            }
        }
    }

    /// Mark the heap's own roots for a minor (young-only) collection:
    /// precious, weak_refs, immortal log, dirty old objects, and
    /// write-barrier-unprotected old vectors.
    ///
    /// # Safety
    /// During a minor collection, before sweeping.
    unsafe fn mark_heap_roots_minor(&mut self) {
        // SAFETY: as in `mark_heap_roots_as`; `old_dirty` and `unprotected_old`
        // contain live old objects whose fields are null or live.
        unsafe {
            if !self.precious.is_empty() {
                let old = std::mem::take(&mut self.precious);
                for x in old.keys() {
                    self.mark_obj(x);
                }
                self.precious = old;
            }
            for i in 0..self.weak_refs.len() {
                self.mark_obj(self.weak_refs[i]);
            }
            let log = &*self.remembered.0.get();
            self.mark_stack.extend_from_slice(log);
            let old_dirty = &*self.remembered.4.get();
            self.mark_stack.extend_from_slice(old_dirty);
            self.mark_stack.extend_from_slice(&self.unprotected_old);
        }
    }

    /// # Safety
    /// During a minor collection, after precise roots are marked.
    unsafe fn mark_rest_minor(&mut self) {
        // SAFETY: as in `mark_rest_as`.
        unsafe {
            self.trace();
            if self.diag.is_some() {
                self.weak_and_segments_diag();
            } else {
                self.process_weak_refs::<false>();
                crate::unwind::robigo_heap_spill(Self::scan_segments::<false>, self as *mut Core as *mut c_void);
            }
            self.prune_chars_minor();
        }
    }

    /// Prune only newly interned (young) CHARSXPs that were not marked by a
    /// minor collection, in O(young_chars) instead of walking the full table.
    /// Large CHARSXPs stay in `young_chars` until they either die or tenure
    /// (`age >= 2` after `sweep_minor`).
    fn prune_chars_minor(&mut self) {
        if self.young_chars.is_empty() {
            return;
        }
        let young = std::mem::take(&mut self.young_chars);
        let mut keep_young = Vec::new();
        for c in young {
            // SAFETY: nothing has been swept yet, so `c` is still a valid
            // CHARSXP header and every table entry is live.
            unsafe {
                if !self.is_marked(c) {
                    self.chars.remove(c);
                } else if c.flags() & flags::IMMORTAL == 0 {
                    // Large CHARSXPs with age == 0 become age == 1 in
                    // `sweep_minor` and stay young for one more minor GC.
                    let b = (c.0 as usize & !(BLOCK - 1)) as *const Block;
                    if (*b).magic != 0x524f4249474f4241 && *(b as *const u64).add(2) < 1 {
                        keep_young.push(c);
                    }
                }
            }
        }
        self.young_chars = keep_young;
    }

    /// The end of a collection: the sweep (if major; minor already swept),
    /// then the heap sizes (if major), the due bit and the statistics.
    ///
    /// # Safety
    /// During a collection, after the marking (and a moving collection's
    /// forwarding).
    unsafe fn finish_collection(
        &mut self,
        size_needed: usize,
        kind: Safepoint,
        (t0, allocated): (Instant, usize),
        major: bool,
    ) -> u64 {
        if major {
            self.sweep();
            self.sizes.adjust(size_needed);
            self.minor_since_major = 0;
            self.next_major = !self.has_sticky_marks;
        }
        // this collection serves the one due: the overshoot ends here
        if self.due {
            let over = allocated.saturating_sub(self.due_at) as u64;
            let st = &mut self.stats;
            st.total_overshoot += over;
            if over > st.max_overshoot {
                st.max_overshoot = over;
                st.max_overshoot_live = st.live_bytes;
            }
            if over > overshoot_bound(st.live_bytes) {
                st.overshoot_over_bound += 1;
            }
            self.due = false;
            self.poll_word().fetch_and(!GC_DUE, Ordering::Relaxed);
        }
        self.retrigger();
        self.collecting = false;
        let dt = t0.elapsed().as_nanos() as u64;
        self.stats.collections += 1;
        if major {
            self.stats.major_collections += 1;
        } else {
            self.stats.minor_collections += 1;
        }
        self.stats.collections_by_kind[kind as usize] += 1;
        self.stats.collect_total_ns += dt;
        self.stats.collect_max_pause_ns = self.stats.collect_max_pause_ns.max(dt);
        if self.stats_mode != StatsMode::Off {
            self.stats.pauses_ns.push(dt);
        }
        // R: memory.c:gc_end_timing (delta 0, as GNU R's #else)
        if self.gctime_enabled {
            let t = proc_times();
            for (i, g) in self.gctimes.iter_mut().enumerate() {
                *g += t[i] - self.gcstarttimes[i];
            }
        }
        if self.gc_reporting {
            self.report_collection(major);
        }
        dt
    }

    /// GNU R's report of a collection while `gc_reporting` is on, appended
    /// to the pending report. Minor collections report level 0; major
    /// collections report level 2.
    // R: memory.c:R_gc_internal (the two `if (gc_reporting)` blocks)
    #[cold]
    #[inline(never)]
    fn report_collection(&mut self, major: bool) {
        use std::fmt::Write;
        const SEXPREC: f64 = 56.0;
        const VSFAC: f64 = 8.0;
        const MEGA: f64 = 1048576.0;
        let n = self.stats.collections;
        let minor_n = self.stats.minor_collections;
        let major_n = self.stats.major_collections;
        let level = if major { 2 } else { 0 };
        let s = &self.sizes;
        let ncells = s.nodes_in_use as f64;
        let nfrac = 100.0 * ncells / s.n_size as f64;
        let ncells = 0.1 * (10.0 * ncells * SEXPREC / MEGA).ceil();
        let vcells = s.valloc as f64;
        let vfrac = 100.0 * vcells / s.v_size as f64;
        let vcells = 0.1 * (10.0 * vcells * VSFAC / MEGA).ceil();
        let mut r = String::new();
        let _ = write!(r, "Garbage collection {n} = {minor_n}+0+{major_n} (level {level}) ... ");
        let _ = write!(r, "\n{ncells:.1} Mbytes of cons cells used ({}%)\n", (nfrac + 0.5) as i32);
        let _ = writeln!(r, "{vcells:.1} Mbytes of vectors used ({}%)", (vfrac + 0.5) as i32);
        self.gc_report.extend_from_slice(r.as_bytes());
    }

    pub fn set_gc_reporting(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.gc_reporting, on)
    }

    pub fn gc_reporting(&self) -> bool {
        self.gc_reporting
    }

    pub fn take_gc_report(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.gc_report)
    }

    #[inline]
    pub fn has_gc_report(&self) -> bool {
        !self.gc_report.is_empty()
    }

    // R: memory.c:do_gctime
    pub fn gc_time(&mut self, on: bool) -> [f64; 5] {
        self.gctime_enabled = on;
        self.gctimes
    }

    /// GNU R's `memory.profile()` count: every object of this heap by
    /// type, after the caller's full collection, the process's shared
    /// constants and the arena symbols this heap took included, as
    /// `nodes_in_use` includes them (one heap's view of objects GNU R
    /// allocates in each).
    pub fn census_by_type(&self) -> [u64; 32] {
        let mut by = [0u64; 32];
        self.for_each_live_object(|p| {
            // SAFETY: an allocated object's first byte; its header's type
            // is set.
            by[unsafe { Sexp::of(p).typ() } as usize & 31] += 1;
        });
        for (t, ..) in crate::shared::counts() {
            by[t as usize & 31] += 1;
        }
        by[SYMSXP as usize] += self.arena_nodes as u64;
        by
    }

    fn prune_chars(&mut self) {
        if self.marked_chars + self.immortal_chars == self.chars.len() {
            // SAFETY: nothing has been swept, so entries are still objects.
            debug_assert!(self.chars.all(|c| unsafe { self.is_marked(c) }));
            return;
        }
        let mut chars = std::mem::replace(&mut self.chars, crate::chars::CharTable::empty());
        // SAFETY: nothing has been swept, so entries are still objects.
        chars.prune(|c| unsafe { self.is_marked(c) });
        self.chars = chars;
    }

    /// Change a live object in place (`change`) where the change may alter
    /// its vector cells (`heapsize::object_cells`), keeping its charge to
    /// the vector heap's use exact: the cells before and after are read
    /// around the change, and the difference moves in its block's count
    /// ([`Block::cells`]) or its large chunk's charge, and in `valloc`. The
    /// one way a live object's cells may change (the invariant of
    /// `Block::cells`): the frame quarantine's poisoned frames, which lose
    /// SLOTS (rtcore's `recycle.rs`), unserialize setting a vector's `gp`
    /// levels (its `GROWABLE` bit, via rtcore's `Cx::set_levels` in
    /// `collect.rs`), and the heap's own tests.
    ///
    /// # Safety
    /// `x` is a live object of this heap whose charge is its `object_cells`
    /// (as every live object's is), and `change` leaves it an object whose
    /// `object_cells` can be read. `change` neither allocates nor collects
    /// (through this heap by any other path than the borrow this call
    /// holds): a moving collection inside it could move or free `x`, and
    /// the cells read after it would be an old copy's (debug builds check
    /// that no collection ran).
    pub unsafe fn recharge(&mut self, x: Sexp, change: impl FnOnce(Sexp)) {
        // SAFETY: the caller's contract; a block's or large chunk's header
        // is at its address rounded down to a block.
        unsafe {
            let before = crate::heapsize::object_cells(x);
            let collections = self.stats.collections;
            change(x);
            debug_assert_eq!(
                self.stats.collections, collections,
                "robigo: a collection inside Core::recharge's change"
            );
            let after = crate::heapsize::object_cells(x);
            if before == after {
                return;
            }
            let b = (x.0 as usize & !(BLOCK - 1)) as *mut Block;
            if (*b).magic == 0x524f4249474f4241 {
                debug_assert!((*b).cells as usize >= before, "robigo: a recharged object's block has fewer cells");
                (*b).cells = ((*b).cells as usize - before.min((*b).cells as usize) + after) as u32;
            } else {
                let c = crate::heap::large_cells(b as usize);
                debug_assert!(*c as usize == before, "robigo: a recharged large object's charge is not its cells");
                *c = after as u64;
            }
            debug_assert!(
                self.sizes.valloc >= before,
                "robigo: a recharged object's cells exceed the vector heap's use"
            );
            self.sizes.valloc = self.sizes.valloc.saturating_sub(before) + after;
        }
    }

    /// Queue the release callback of a dead object. (Its vector cells leave
    /// the vector heap's use with its block's or large chunk's charge, in
    /// the sweep: [`Block::cells`], `heap::large_cells`.)
    ///
    /// # Safety
    /// `p` must be an object not yet overwritten by the sweep.
    #[inline]
    unsafe fn on_death(&mut self, p: *mut u8) {
        #[cfg(test)]
        tests::death(self, false);
        // SAFETY: the flags are in the header; EXTDATA means the object was
        // made by `alloc_extdata`, and the sweep has not reused its slot.
        unsafe {
            if *p.add(header::OFF_FLAGS) & flags::EXTDATA != 0
                && let Some(call) = take_extdata_release(p)
            {
                self.releases.push(call);
            }
            if self.watch_debug_trace {
                self.note_dead_debug_trace(p);
            }
        }
        #[cfg(test)]
        tests::death(self, true);
    }

    #[cold]
    #[inline(never)]
    unsafe fn note_dead_debug_trace(&mut self, p: *mut u8) {
        // SAFETY: `p` is a dead object whose header has not been overwritten yet.
        unsafe {
            let s = Sexp::from_ptr(p);
            if s.typ() == POISON_TYPE {
                return;
            }
            if s.rdebug() {
                self.dead_debug = self.dead_debug.saturating_add(1);
            }
            if s.rstep() {
                self.dead_debug = self.dead_debug.saturating_add(1);
            }
            if s.rtrace() {
                if matches!(s.typ(), CLOSXP | BUILTINSXP | SPECIALSXP) {
                    self.dead_fun_trace = self.dead_fun_trace.saturating_add(1);
                } else {
                    self.dead_rtrace = self.dead_rtrace.saturating_add(1);
                }
            }
        }
    }

    /// Minor (young-only) sweep: visits ONLY `heap.young_blocks` and
    /// `heap.young_large`, leaving all old blocks untouched and keeping sticky
    /// `marks` intact on every survivor.
    fn sweep_minor(&mut self) {
        let young_blocks = std::mem::take(&mut self.heap.young_blocks);
        let young_large = std::mem::take(&mut self.heap.young_large);
        self.heap.young_large_bytes = 0;
        let mut freed = 0u64;
        let mut freed_bytes = 0u64;
        let mut to_list: Vec<(usize, *mut Block)> = Vec::new();
        let mut to_pool: Vec<*mut Block> = Vec::new();

        for b in young_blocks {
            // SAFETY: `b` was tracked when it became `cs.cur` of a live chunk;
            // no chunk was released since.
            unsafe {
                (*b).set_young_tracked(false);
                if (*b).class == CLASS_NONE {
                    continue;
                }
                if (*b).live_objects > 0 && (*b).marked + (*b).immortals == (*b).live_objects {
                    // Nothing died in this block; sticky marks stay intact.
                    if (*b).owner == OWNER_NONE && block_has_room(b) {
                        to_list.push(((*b).class as usize, b));
                    }
                    continue;
                }
                let csize = SIZES[(*b).class as usize] as u64;
                let sum = (*b).cells != 0;
                let mut dead_cells = 0usize;
                let mut freed_in_block = 0u32;
                for w in 0..START_WORDS {
                    // Only unmarked granules (starts & !marks) can be dead young
                    // objects (or immortals); all old survivors are skipped in
                    // one bitwise operation.
                    let mut cand = (*b).starts[w] & !(*b).marks[w];
                    while cand != 0 {
                        let bit_idx = cand.trailing_zeros() as usize;
                        let bit = 1u64 << bit_idx;
                        let g = w * 64 + bit_idx;
                        let p = Block::data_ptr(b).add(g * GRANULE);
                        let f = *p.add(header::OFF_FLAGS);
                        if f & flags::IMMORTAL == 0 {
                            if sum {
                                dead_cells += crate::heapsize::object_cells(Sexp::of(p));
                            }
                            self.on_death(p);
                            if self.force_gap > 0 {
                                std::ptr::write_bytes(p.add(header::SIZE), 0xDB, csize as usize - header::SIZE);
                                *p.add(header::OFF_TYPE) = 0xDB;
                            }
                            crate::put_ptr_word(p.add(header::OFF_LINK), (*b).freelist);
                            (*b).freelist = p;
                            *p.add(header::OFF_FLAGS) = 0;
                            (*b).starts[w] &= !bit;
                            freed_in_block += 1;
                        }
                        cand &= cand - 1;
                    }
                }
                (*b).live_objects -= freed_in_block;
                freed += freed_in_block as u64;
                freed_bytes += freed_in_block as u64 * csize;
                if dead_cells != 0 {
                    debug_assert!(
                        self.sizes.valloc >= dead_cells,
                        "robigo: a minor-swept block's dead cells exceed the vector heap's use"
                    );
                    self.sizes.valloc = self.sizes.valloc.saturating_sub(dead_cells);
                    (*b).cells = (*b).cells.saturating_sub(dead_cells as u32);
                }
                if (*b).live_objects == 0 {
                    (*b).owner = OWNER_EMPTY;
                    (*b).class = CLASS_NONE;
                    (*b).bump_next = 0;
                    (*b).set_sticky_listed(false);
                    (*b).starts = [0; START_WORDS];
                    (*b).marks = [0; START_WORDS];
                    (*b).marked = 0;
                    (*b).cells = 0;
                    (*b).freelist = std::ptr::null_mut();
                    to_pool.push(b);
                } else if (*b).owner == OWNER_NONE && block_has_room(b) {
                    to_list.push(((*b).class as usize, b));
                }
            }
        }

        let mut released_large = false;
        let epoch = self.epoch;
        let mut surviving_young_large = Vec::new();
        let mut surviving_young_large_bytes = 0usize;
        for (base, total) in young_large {
            let obj = (base + DATA_OFF) as *mut u8;
            // SAFETY: `base` is a live large chunk tracked in `young_large`.
            let (f, mark_ep, age) =
                unsafe { (*obj.add(header::OFF_FLAGS), *(base as *const u64).add(1), *(base as *const u64).add(2)) };
            if f & flags::IMMORTAL != 0 {
                self.heap.tenured_large_bytes += total;
                continue;
            }
            if mark_ep == epoch {
                // Survived this minor GC: increment age; keep in `young_large`
                // until it survives 2 minor GCs (prevents premature promotion
                // of transient large vectors held across a single safepoint).
                let next_age = age + 1;
                // SAFETY: `base` is a live large chunk.
                unsafe {
                    *(base as *mut u64).add(2) = next_age;
                    if next_age >= 2 {
                        self.heap.tenured_large_bytes += total;
                        let p = Sexp::of(obj);
                        if self.gen_gc_enabled && !self.gc_move && p.typ() != CHARSXP {
                            if p.extra() & crate::extra::SEEN_BY_C != 0 && matches!(p.typ(), VECSXP | STRSXP | EXPRSXP)
                            {
                                if p.flags() & flags::BARRIER != 0 {
                                    p.set_flag_raw(flags::BARRIER, false);
                                }
                                self.push_unprotected_old(p);
                            } else if p.flags() & flags::BARRIER == 0 {
                                p.set_flag_raw(flags::BARRIER, true);
                            }
                        }
                    } else {
                        surviving_young_large.push((base, total));
                        surviving_young_large_bytes += total;
                    }
                }
                continue;
            }
            if let Ok(idx) = self.heap.chunks.binary_search_by_key(&base, |c| c.base) {
                let c = self.heap.chunks[idx];
                if c.end == 0 {
                    continue;
                }
                let chunk_total = c.end - c.base;
                debug_assert_eq!(chunk_total, total, "robigo: young_large chunk size mismatch");
                // SAFETY: dead large chunk; release its cells and EXTDATA hook,
                // then either cache the backing chunk for reuse (avoiding
                // mmap/munmap page-fault churn on steady-state temporaries) or
                // return it to the OS.
                unsafe {
                    let charged = *crate::heap::large_cells(base) as usize;
                    debug_assert!(
                        self.sizes.valloc >= charged,
                        "robigo: a dead young large object's cells exceed the vector heap's use"
                    );
                    self.sizes.valloc = self.sizes.valloc.saturating_sub(charged);
                    self.on_death(obj);
                    let cache_cap = self
                        .sizes
                        .v_size
                        .saturating_sub(self.sizes.valloc)
                        .saturating_mul(8)
                        .min(crate::heap::LARGE_CACHE_MAX_BYTES);
                    if c.image {
                        // an image's chunk is its mapping's: dropped from
                        // the list only
                    } else if self.force_gap == 0
                        && chunk_total <= crate::heap::LARGE_CACHE_MAX_CHUNK
                        && self.heap.large_cache_bytes + chunk_total <= cache_cap
                    {
                        self.heap.push_large_cache(c);
                    } else {
                        std::alloc::dealloc(c.base as *mut u8, c.layout());
                    }
                }
                self.heap.reserved -= chunk_total;
                self.heap.chunks[idx].end = 0;
                freed += 1;
                freed_bytes += chunk_total as u64;
                released_large = true;
            }
        }
        self.heap.young_large = surviving_young_large;
        self.heap.young_large_bytes = surviving_young_large_bytes;
        if released_large {
            self.heap.chunks.retain(|c| c.end != 0);
            if let (Some(first), Some(last)) = (self.heap.chunks.first(), self.heap.chunks.last()) {
                self.heap.min_addr = first.base;
                self.heap.max_addr = last.end;
            } else {
                self.heap.min_addr = usize::MAX;
                self.heap.max_addr = 0;
            }
        }

        for (ci, b) in to_list {
            // SAFETY: `b` is a live block not released above.
            unsafe {
                (*b).owner = crate::heap::OWNER_LIST;
                (*b).set_sticky_listed(true);
            }
            self.heap.classes[ci].blocks.push(b);
        }
        for b in to_pool {
            self.heap.empty_pool.push((b, false));
        }
        self.heap.advise_empty_pool();
        #[cfg(debug_assertions)]
        self.heap.debug_assert_large_accounting();
        for cs in &mut self.heap.classes {
            cs.cur = std::ptr::null_mut();
        }
        self.stats.frees += freed;
        self.sizes.nodes_in_use = self.sizes.nodes_in_use.saturating_sub(freed as usize);
        self.stats.live_objects =
            self.sizes.nodes_in_use.saturating_sub(crate::shared::OBJECTS + self.arena_nodes) as u64;
        self.stats.live_bytes =
            self.stats.live_bytes.saturating_add(self.alloc_since_gc as u64).saturating_sub(freed_bytes);
        self.alloc_since_gc = 0;
    }

    fn sweep(&mut self) {
        let keep_sticky = self.gen_gc_enabled && !self.gc_move && !self.torture();
        let mut live_bytes = 0u64;
        let mut live_large_bytes = 0usize;
        let mut live_objects = 0u64;
        let mut freed = 0u64;
        let mut to_list: Vec<(usize, *mut Block)> = Vec::new();
        let mut to_pool: Vec<*mut Block> = Vec::new();
        let mut dead_chunks: Vec<usize> = Vec::new();
        let mut dead_small_chunks: Vec<(usize, usize, usize)> = Vec::new();
        let chunks = self.heap.chunks.clone();
        // a moving collection leaves its old copies poisoned (no type, no
        // length) among the dead: their cells are read from the charge, as
        // the block's count less its survivors'
        let moved = self.gc_move && self.moves_armed;
        for (idx, c) in chunks.iter().enumerate() {
            if c.large {
                let obj = (c.base + DATA_OFF) as *mut u8;
                // SAFETY: a large chunk contains one object at DATA_OFF, and it
                // has a header once allocated: the chunk is made for it.
                let f = unsafe { *obj.add(header::OFF_FLAGS) };
                // SAFETY: +8 of a chunk at least a block long.
                if f & flags::IMMORTAL != 0 || unsafe { *(c.base as *const u64).add(1) } >= self.full_epoch {
                    let total = c.end - c.base;
                    live_bytes += total as u64;
                    live_large_bytes += total;
                    live_objects += 1;
                } else {
                    // R: memory.c:ReleaseLargeFreeVectors (R_LargeVallocSize
                    // -= the vector's size): the charge its allocation made,
                    // which its chunk's header holds (`large_cells`)
                    // SAFETY: as above, and this object is not read again.
                    unsafe {
                        let charged = *crate::heap::large_cells(c.base) as usize;
                        debug_assert!(
                            self.sizes.valloc >= charged,
                            "robigo: a large object's cells exceed the vector heap's use"
                        );
                        self.sizes.valloc = self.sizes.valloc.saturating_sub(charged);
                        self.on_death(obj);
                    }
                    dead_chunks.push(idx);
                }
                continue;
            }
            let mut chunk_dead = true;
            let mut chunk_touched = false;
            for bi in 0..c.claimed as usize {
                let b = (c.base + bi * BLOCK) as *mut Block;
                // SAFETY: `b` is a claimed block of a live chunk, so its
                // header is initialized. `g` comes from a start bit, so `p`
                // is an object's first byte: its slot, of the class's size,
                // is inside the data area and writable, and has the header
                // and link words this writes.
                unsafe {
                    if (*b).class == CLASS_NONE {
                        if (*b).owner == OWNER_EMPTY {
                            chunk_touched = true;
                        }
                        continue;
                    }
                    if (*b).live_objects > 0 && (*b).marked + (*b).immortals == (*b).live_objects {
                        // nothing died here: skip the bitmap walk
                        #[cfg(test)]
                        {
                            self.sweep_kinds[SWEPT_SKIPPED] += 1;
                        }
                        live_bytes += (*b).live_objects as u64 * SIZES[(*b).class as usize] as u64;
                        live_objects += (*b).live_objects as u64;
                        if !keep_sticky {
                            (*b).marked = 0;
                            (*b).marks = [0; START_WORDS];
                        }
                        chunk_dead = false;
                        // the allocation cursors are reset below: a block
                        // with room left must be findable again
                        if (*b).owner == OWNER_NONE && block_has_room(b) {
                            to_list.push(((*b).class as usize, b));
                        }
                        continue;
                    }
                    let marks = (*b).marks;
                    if !keep_sticky {
                        (*b).marks = [0; START_WORDS];
                    }
                    // the walk adds to the free list rather than rebuilding
                    // it: slots already there have no start bit, so it could
                    // not find them again, and for the same reason it cannot
                    // add one twice. The block keeps its start bits until the
                    // walk is done: a panic unwinding out of the walk leaves
                    // every object it has not reached findable by the heap's
                    // drop (`for_each_live_object`), and the ones it freed
                    // flagless, their release calls taken
                    let mut new_starts = [0u64; START_WORDS];
                    let mut live: u32 = 0;
                    // the dead objects' cells leave the vector heap's use: the
                    // block's count (`Block::cells`) less its survivors', or
                    // the dead ones' summed, whichever side is smaller (the
                    // mark counted the survivors: a block of long-lived boot
                    // objects with a few dead ones reads only those); debug
                    // builds sum both, to check the count (but after a move,
                    // whose old copies are poison: `moved`)
                    let survivors = (*b).marked + (*b).immortals;
                    let count_dead = !moved && (*b).live_objects.saturating_sub(survivors) <= survivors;
                    // (a block of nodes only has no cells to settle; debug
                    // builds sum both sides of every walked block, after a
                    // move the dead that are not old copies, as a bound)
                    let check = cfg!(debug_assertions);
                    let sum = (*b).cells != 0 || check;
                    let (mut live_cells, mut dead_cells) = (0usize, 0usize);
                    let csize = SIZES[(*b).class as usize] as u64;
                    for w in 0..START_WORDS {
                        let mut s = (*b).starts[w];
                        while s != 0 {
                            let g = w * 64 + s.trailing_zeros() as usize;
                            let p = Block::data_ptr(b).add(g * GRANULE);
                            let f = *p.add(header::OFF_FLAGS);
                            if marks[w] & (1u64 << (g & 63)) != 0 || f & flags::IMMORTAL != 0 {
                                live += 1;
                                live_bytes += csize;
                                if sum && (!count_dead || check) {
                                    live_cells += crate::heapsize::object_cells(Sexp::of(p));
                                }
                                new_starts[w] |= 1u64 << (g & 63);
                            } else {
                                // (its header is read before the free list's
                                // writes below)
                                if sum && (count_dead || check) && *p.add(header::OFF_TYPE) != POISON_TYPE {
                                    dead_cells += crate::heapsize::object_cells(Sexp::of(p));
                                }
                                self.on_death(p);
                                if self.force_gap > 0 {
                                    std::ptr::write_bytes(p.add(header::SIZE), 0xDB, csize as usize - header::SIZE);
                                    *p.add(header::OFF_TYPE) = 0xDB;
                                }
                                crate::put_ptr_word(p.add(header::OFF_LINK), (*b).freelist);
                                (*b).freelist = p;
                                // a free slot reads as an unmarked, flagless object
                                *p.add(header::OFF_FLAGS) = 0;
                                freed += 1;
                            }
                            s &= s - 1;
                        }
                    }
                    (*b).starts = new_starts;
                    if !keep_sticky {
                        (*b).marked = 0;
                    }
                    (*b).live_objects = live;
                    let charged = (*b).cells as usize;
                    if check && !moved {
                        assert_eq!(
                            live_cells + dead_cells,
                            charged,
                            "robigo: a block's cells (Block::cells) are not its objects' (an object's cells changed while it lived)"
                        );
                    } else if check {
                        // (the old copies' cells are in the charge, not in
                        // a poisoned header)
                        assert!(
                            live_cells + dead_cells <= charged,
                            "robigo: a block's cells (Block::cells) are fewer than its objects' after a move"
                        );
                    }
                    let dead = if count_dead { dead_cells } else { charged.saturating_sub(live_cells) };
                    debug_assert!(
                        self.sizes.valloc >= dead,
                        "robigo: a block's dead cells exceed the vector heap's use"
                    );
                    self.sizes.valloc = self.sizes.valloc.saturating_sub(dead);
                    (*b).cells = (charged - dead.min(charged)) as u32;
                    #[cfg(test)]
                    {
                        self.sweep_kinds[if live == 0 { SWEPT_EMPTY } else { SWEPT_PARTLY }] += 1;
                    }
                    live_objects += live as u64;
                    if live == 0 {
                        if (*b).owner == OWNER_EMPTY {
                            chunk_touched = true;
                            continue;
                        }
                        if (*b).bump_next == 0 && !(*b).is_sticky_listed() && (*b).owner == OWNER_NONE {
                            continue;
                        }
                        (*b).owner = OWNER_EMPTY;
                        (*b).class = CLASS_NONE;
                        (*b).bump_next = 0;
                        (*b).set_sticky_listed(false);
                        (*b).starts = [0; START_WORDS];
                        (*b).marks = [0; START_WORDS];
                        (*b).marked = 0;
                        (*b).freelist = std::ptr::null_mut();
                        to_pool.push(b);
                        chunk_touched = true;
                        continue;
                    }
                    chunk_dead = false;
                    chunk_touched = true;
                    if (*b).owner == OWNER_NONE && block_has_room(b) {
                        to_list.push(((*b).class as usize, b));
                    }
                }
            }
            if chunk_dead && chunk_touched {
                dead_small_chunks.push((idx, c.base, c.end));
            }
        }
        for (ci, b) in to_list {
            // SAFETY: `to_list` contains blocks found above in chunks that are
            // not released until later in this function.
            unsafe {
                (*b).owner = crate::heap::OWNER_LIST;
                (*b).set_sticky_listed(true);
            }
            self.heap.classes[ci].blocks.push(b);
        }
        for b in to_pool {
            self.heap.empty_pool.push((b, false));
        }
        if !dead_small_chunks.is_empty() {
            debug_assert!(dead_small_chunks.windows(2).all(|w| w[0].2 <= w[1].1));
            let is_dead = |b: *mut Block| {
                let addr = b as usize;
                if dead_small_chunks.len() <= 4 {
                    dead_small_chunks.iter().any(|&(_, base, end)| addr >= base && addr < end)
                } else {
                    let k = dead_small_chunks.partition_point(|&(_, base, _)| base <= addr);
                    k > 0 && addr < dead_small_chunks[k - 1].2
                }
            };
            self.heap.empty_pool.retain(|&(b, _)| !is_dead(b));
            for cs in &mut self.heap.classes {
                cs.blocks.retain(|&b| !is_dead(b));
            }
        }
        if !dead_chunks.is_empty() || !dead_small_chunks.is_empty() {
            for idx in dead_chunks.into_iter().chain(dead_small_chunks.into_iter().map(|(idx, _, _)| idx)) {
                let c = self.heap.chunks[idx];
                if c.end == 0 {
                    continue;
                }
                let total = c.end - c.base;
                if self.heap.cur_small_chunk == Some(c.base) {
                    self.heap.cur_small_chunk = None;
                }
                if !c.image {
                    // SAFETY: `try_new_chunk` allocated exactly this layout,
                    // and the loops above dropped every list entry that points
                    // into it. (An image's chunk is its mapping's: dropped only.)
                    unsafe { std::alloc::dealloc(c.base as *mut u8, c.layout()) }
                }
                self.heap.reserved -= total;
                self.heap.chunks[idx].end = 0;
            }
            self.heap.chunks.retain(|c| c.end != 0);
        }
        if let (Some(first), Some(last)) = (self.heap.chunks.first(), self.heap.chunks.last()) {
            self.heap.min_addr = first.base;
            self.heap.max_addr = last.end;
        } else {
            self.heap.min_addr = usize::MAX;
            self.heap.max_addr = 0;
        }
        for cs in &mut self.heap.classes {
            cs.cur = std::ptr::null_mut();
        }
        self.heap.young_large.clear();
        self.heap.young_large_bytes = 0;
        self.heap.tenured_large_bytes = live_large_bytes;
        self.heap.advise_empty_pool();
        self.heap.flush_large_cache();
        #[cfg(debug_assertions)]
        self.heap.debug_assert_large_accounting();
        self.stats.frees += freed;
        self.stats.live_bytes = live_bytes;
        self.stats.live_objects = live_objects;
        self.alloc_since_gc = 0;
        // R: memory.c:RunGenCollect (R_NodesInUse = R_NSize - R_Collected).
        // GNU R's count, which `gc()` reports, has a node for each object of
        // its heap; robigo's process-shared objects count in every heap that
        // holds them, as if it had allocated them: the shared constants and
        // the arena's symbols this heap installed. (`stats.live_*` count
        // this heap's memory only.)
        self.has_sticky_marks = keep_sticky;
        self.sizes.nodes_in_use = live_objects as usize + crate::shared::OBJECTS + self.arena_nodes;
    }
}

struct Mark<'a>(&'a mut Core);

impl Visitor for Mark<'_> {
    #[inline(always)]
    fn edge(&mut self, edge: &mut Sexp) {
        // SAFETY: a `Mark` exists only inside a collection (this module makes
        // it), where it is shown the edges of the roots whose objects the
        // collection's caller vouches for, and those of objects marked from
        // them: each is null or live.
        unsafe { self.0.mark_obj(*edge) }
    }
}

/// The bits a new symbol is made with, from its name: (header flags, gp).
/// The runtime registers its rule once per process ([`set_symbol_bits`]).
pub type SymbolBits = fn(&[u8]) -> (u8, u16);

static SYMBOL_BITS: std::sync::OnceLock<SymbolBits> = std::sync::OnceLock::new();

/// GNU R's `R_getProcTime`: user and system time of the process, the
/// elapsed time (since the first call in the process: `gc.time` adds
/// differences only), and the children's user and system time, in
/// seconds, each to the millisecond as GNU R rounds them.
// R: sys-unix.c:R_getProcTime
fn proc_times() -> [f64; 5] {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // (only with gc.time() on: the times it adds up are the heap's)
    let why = robigo_inputs::Why::blocks("gc.time(): a collection's times");
    let et = crate::fork::once_excluding_fork(&START, || robigo_inputs::instant(why)).elapsed().as_secs_f64();
    robigo_inputs::volatile(robigo_inputs::Kind::Clock, why);
    let [user, sys, child_user, child_sys] = crate::os::cpu_times();
    [user, sys, 1e-3 * (1000.0 * et).round_ties_even(), child_user, child_sys]
}

#[cold]
#[inline(never)]
fn not_adopted(id: u32) -> ! {
    panic!("robigo: symbol {id} is another isolate's: adopt it first (Cx::adopt_symbol)")
}

/// Register the rule that gives a new symbol its name's bits (GNU R's
/// `DDVAL` in `mkSYMSXP`, `SPECIAL_SYMBOL` in `InitNames`,
/// `DISABLE_REFCNT(R_LastvalueSymbol)`): every heap's `install` applies it
/// before the symbol is used, so nothing writes a symbol after it is made
/// (H5: symbols become process-shared and immutable). The first rule
/// registered stays; the runtime is the one caller. (Function pointers
/// cannot be compared to check that a later call gives the same rule: one
/// function may have several addresses.)
///
/// Its header flags may be `flags::NO_TRACKREFS` only: `install` panics on
/// any other bit before it makes the symbol (a heap bit such as FROZEN on a
/// process-shared symbol would let two isolates write its header).
///
/// The rule runs under the symbol arena's lock (`arena::install`): it must
/// take no lock and must not reach a cold `once_excluding_fork` cell, whose
/// `FORK` comes before the arena's lock in the process's order (`fork.rs`).
pub fn set_symbol_bits(bits: SymbolBits) {
    crate::fork::once_excluding_fork(&SYMBOL_BITS, || bits);
}

const TYPE_NAMES: [&str; 26] = [
    "NILSXP",
    "SYMSXP",
    "LISTSXP",
    "CLOSXP",
    "ENVSXP",
    "PROMSXP",
    "LANGSXP",
    "SPECIALSXP",
    "BUILTINSXP",
    "CHARSXP",
    "LGLSXP",
    "11",
    "12",
    "INTSXP",
    "REALSXP",
    "CPLXSXP",
    "STRSXP",
    "DOTSXP",
    "ANYSXP",
    "VECSXP",
    "EXPRSXP",
    "BCODESXP",
    "EXTPTRSXP",
    "WEAKREFSXP",
    "RAWSXP",
    "OBJSXP",
];

impl Core {
    pub fn stats_mode(&self) -> StatsMode {
        self.stats_mode
    }

    pub fn peaks(&self) -> Peaks {
        if self.stats_mode == StatsMode::Off { Peaks::default() } else { self.peaks_now() }
    }

    fn peaks_now(&self) -> Peaks {
        let (mut large, mut mapped, mut claimed) = (0u64, 0u64, 0u64);
        for c in &self.heap.chunks {
            let size = (c.end - c.base) as u64;
            mapped += size;
            if c.large {
                large += size;
            } else {
                claimed += c.claimed as u64;
            }
        }
        mapped += self.heap.large_cache_bytes as u64;
        let objects = self.stats.live_bytes + self.alloc_since_gc as u64;
        let block_overhead = claimed * crate::heap::DATA_OFF as u64;
        let mut p = self.peaks;
        if objects + block_overhead > p.in_use {
            (p.in_use, p.objects, p.block_overhead, p.large) =
                (objects + block_overhead, objects, block_overhead, large);
        }
        p.chunks_mapped = p.chunks_mapped.max(mapped);
        p
    }

    pub fn set_stats_mode(&mut self, mode: StatsMode) {
        self.stats_mode = mode;
        self.retrigger();
    }

    pub fn stats_report(&self) -> String {
        use std::fmt::Write;
        let st = &self.stats;
        let mut r = String::new();
        let kinds: Vec<String> =
            Safepoint::ALL.iter().map(|k| format!("{} {}", k.name(), st.collections_by_kind[*k as usize])).collect();
        let _ = writeln!(r, "robigo gc: collections {} ({})", st.collections, kinds.join(", "));
        let heap_bytes = st.bytes_allocated + self.alloc_since_gc as u64;
        let per_mib = (st.collect_total_ns as u128 * (1 << 20)).checked_div(heap_bytes as u128).unwrap_or(0);
        let _ = writeln!(
            r,
            "robigo gc: collection time {} ns, max pause {} ns, heap bytes allocated {heap_bytes}, {per_mib} ns per MiB",
            st.collect_total_ns, st.collect_max_pause_ns
        );
        let (p50_ns, p99_ns) = if st.pauses_ns.is_empty() {
            (0, 0)
        } else {
            let mut sorted = st.pauses_ns.clone();
            sorted.sort_unstable();
            let q = |num: usize, den: usize| -> u64 {
                let idx = (sorted.len() * num).div_ceil(den).saturating_sub(1).min(sorted.len() - 1);
                sorted[idx]
            };
            (q(50, 100), q(99, 100))
        };
        let _ = writeln!(
            r,
            "robigo gc: generational: minor {} major {}, pause p50 {} ns, p99 {} ns",
            st.minor_collections, st.major_collections, p50_ns, p99_ns
        );
        let _ = writeln!(
            r,
            "robigo gc: overshoot max {} bytes (live {} bytes after it), total {} bytes, over max(32 MiB, 10% live) {}",
            st.max_overshoot, st.max_overshoot_live, st.total_overshoot, st.overshoot_over_bound
        );
        if self.fail_armed {
            let _ = writeln!(
                r,
                "robigo gc: allocations since ROBIGO_FAIL_ALLOC_AT was armed {} (the {}th refused once)",
                self.fail_seen, self.fail_at
            );
        }
        // a collection still due when the heap ends: its overshoot so far,
        // which no collection counted, against the last collection's live
        if self.due {
            let pending = self.alloc_since_gc.saturating_sub(self.due_at) as u64;
            let over = (pending > overshoot_bound(st.live_bytes)) as u8;
            let _ = writeln!(
                r,
                "robigo gc: due at exit: {pending} bytes since (live {} bytes), over max(32 MiB, 10% live) {over}",
                st.live_bytes
            );
        }
        if self.freeze_on {
            let state = if self.boot_boundary.is_some() { ", the boundary drawn, no collection since" } else { "" };
            let _ = writeln!(
                r,
                "robigo gc: the boot heap's freeze (ROBIGO_GC_FREEZE): {} objects frozen, {} bytes, {} frozen-reachability passes, {} collections after the boot boundary{state}",
                self.frozen_count(),
                self.frozen_bytes(),
                self.frozen_passes,
                self.collections_after_boundary
            );
            if self.late_freeze_enabled() {
                let l = self.late_freeze_stats();
                let _ = writeln!(
                    r,
                    "robigo gc: the late freeze (ROBIGO_GC_LATE_FREEZE): {} fetches registered, {} promise stores queued ({} dropped), {} batches froze {} objects, {} empty and {} deferred exits, longest queue {}, longest fetched list {}",
                    l.registrations,
                    l.queued,
                    l.dropped,
                    l.batches,
                    l.frozen,
                    l.empty_exits,
                    l.deferred_exits,
                    l.max_queue,
                    l.max_fetched
                );
            }
            let ev = self.freeze_events;
            let _ = writeln!(
                r,
                "robigo gc: unfreezes: queued {} for a weak reference's key, {} for C's DATAPTR; the passes thawed {} queued and {} unreached objects, {} bytes",
                ev.weak_keys, ev.c_dataptr, ev.thawed_queued, ev.thawed_unreached, ev.thawed_bytes
            );
            if self.freeze_check != 0 {
                let spec = if self.freeze_grow != 0 {
                    format!("{},{},{}", self.freeze_check, self.freeze_full, self.freeze_grow)
                } else {
                    format!("{},{}", self.freeze_check, self.freeze_full)
                };
                let _ = writeln!(
                    r,
                    "robigo gc: the freeze's check (ROBIGO_GC_FREEZE_CHECK={spec}): {} checked collections, {} with a frozen set (the direct loop), {} full checks (I2, I3 and the comparison with the independent trace)",
                    self.freeze_checks, self.freeze_checks_frozen, self.freeze_full_checks
                );
            }
        }
        let _ = writeln!(
            r,
            "robigo gc: large &Cx requests while due {} (largest {} bytes)",
            st.large_while_due, st.largest_while_due
        );
        if self.gc_move || st.moved > 0 {
            let _ = writeln!(
                r,
                "robigo gc: moved {} objects (ROBIGO_GC_MOVE), {} collections young only",
                st.moved, self.young.young_only
            );
        }
        if st.pin_hits > 0 {
            let _ = writeln!(r, "robigo gc: pin report hits {}", st.pin_hits);
        }
        let pk = self.peaks_now();
        let _ = writeln!(
            r,
            "robigo gc: peak bytes in use {} (objects {}, block overhead {}, large {}); peak chunk bytes mapped {}",
            pk.in_use, pk.objects, pk.block_overhead, pk.large, pk.chunks_mapped
        );
        let _ = writeln!(
            r,
            "robigo gc: allocated {} objects, {} bytes",
            st.allocs,
            st.by_type.iter().map(|e| e.1).sum::<u64>()
        );
        for (t, &(objects, bytes)) in st.by_type.iter().enumerate() {
            if objects > 0 {
                let name = TYPE_NAMES.get(t).copied().unwrap_or("?");
                let _ = writeln!(r, "robigo gc:   {name} {objects} objects, {bytes} bytes");
            }
        }
        r
    }
}

impl Drop for Core {
    /// The heap ends: its EXTDATA owners get their payloads back (queued
    /// releases first, then the objects still live), since an isolate can
    /// end inside a process that goes on (docs/g3.md L6). GNU R has no such
    /// objects; at exit it runs only the finalizers registered with
    /// `onexit = TRUE` (`R_RunExitFinalizers`), which are the embedder's.
    ///
    /// Each call runs once, also when the heap is dropped in the middle of
    /// a collection a panic unwound out of: a call is spent once taken
    /// (`take_extdata_release`), and the sweep keeps a block's start bits
    /// until its walk is done, so every EXTDATA object whose call is not
    /// queued is still found here (a freed slot is flagless).
    fn drop(&mut self) {
        if self.stats_mode != StatsMode::Off {
            eprint!("{}", self.stats_report());
        }
        self.release_quarantine();
        let mut releases = std::mem::take(&mut self.releases);
        self.for_each_live_object(|p| {
            // SAFETY: an allocated object's header (or a slot this
            // collection freed, flagless); EXTDATA means `alloc_extdata`
            // made it.
            unsafe {
                if *p.add(header::OFF_FLAGS) & flags::EXTDATA != 0
                    && let Some(call) = take_extdata_release(p)
                {
                    releases.push(call);
                }
            }
        });
        for (rel, owner) in releases {
            // SAFETY: `alloc_extdata`'s contract: `release` accepts `owner`
            // while the heap is dropped; each was taken once.
            unsafe { rel(owner) };
        }
    }
}

impl Core {
    #[inline(always)]
    pub fn collections(&self) -> u64 {
        self.stats.collections
    }

    #[inline(always)]
    pub fn major_collections(&self) -> u64 {
        self.stats.major_collections
    }

    #[inline(always)]
    pub fn set_watch_debug_trace(&mut self, on: bool) {
        self.watch_debug_trace = on;
        if !on {
            self.dead_debug = 0;
            self.dead_fun_trace = 0;
            self.dead_rtrace = 0;
        }
    }

    #[inline(always)]
    pub fn take_dead_debug_trace(&mut self) -> (u32, u32, u32) {
        let out = (self.dead_debug, self.dead_fun_trace, self.dead_rtrace);
        self.dead_debug = 0;
        self.dead_fun_trace = 0;
        self.dead_rtrace = 0;
        out
    }

    /// Whether a panic during collection or freezing left this heap poisoned
    /// (valid only for `Drop`).
    #[inline(always)]
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Whether a collection is currently in progress (or unwound before
    /// `finish_collection` cleared it).
    #[inline(always)]
    pub fn is_collecting(&self) -> bool {
        self.collecting
    }

    /// Explicitly poison this heap (e.g. after an unrecoverable C-boundary or
    /// isolate corruption failure). Once poisoned, no further collection may
    /// run and the heap may only be dropped.
    #[inline(always)]
    pub fn mark_poisoned(&mut self) {
        self.poisoned = true;
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    #[cold]
    pub fn set_fault_panic_on_collect(&mut self, armed: bool) {
        self.fault_panic_on_collect = armed;
    }

    #[cold]
    #[inline(never)]
    pub fn count_debug_trace_flags(&self) -> (u32, u32, u32) {
        let mut debug = 0u32;
        let mut fun_trace = 0u32;
        let mut rtrace = 0u32;
        self.for_each_live_object(|p| {
            // SAFETY: `for_each_live_object` yields each live allocated object's header.
            unsafe {
                let s = Sexp::from_ptr(p);
                if s.rdebug() {
                    debug = debug.saturating_add(1);
                }
                if s.rstep() {
                    debug = debug.saturating_add(1);
                }
                if s.rtrace() {
                    if matches!(s.typ(), CLOSXP | BUILTINSXP | SPECIALSXP) {
                        fun_trace = fun_trace.saturating_add(1);
                    } else {
                        rtrace = rtrace.saturating_add(1);
                    }
                }
            }
        });
        (debug, fun_trace, rtrace)
    }

    /// Every allocated object's first byte (immortal ones included), as the
    /// sweep finds them: the object of each large chunk, and the start bits
    /// of each assigned block. After a panic out of a sweep, the block it
    /// was walking also yields the slots that walk freed (flagless).
    fn for_each_live_object(&self, mut f: impl FnMut(*mut u8)) {
        for c in &self.heap.chunks {
            if c.large {
                f((c.base + DATA_OFF) as *mut u8);
                continue;
            }
            for bi in 0..c.claimed as usize {
                let b = (c.base + bi * BLOCK) as *mut Block;
                // SAFETY: a claimed block of a live chunk has an initialized
                // header; a start bit marks an allocated object's first byte.
                unsafe {
                    if (*b).class == CLASS_NONE {
                        continue;
                    }
                    for (w, &word) in (*b).starts.iter().enumerate() {
                        let mut s = word;
                        while s != 0 {
                            let g = w * 64 + s.trailing_zeros() as usize;
                            f(Block::data_ptr(b).add(g * GRANULE));
                            s &= s - 1;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapReport {
    pub n_size: usize,
    pub v_size: usize,
    pub nodes_in_use: usize,
    pub vecrecs_in_use: usize,
    pub n_maxused: usize,
    pub v_maxused: usize,
    pub max_n_size: Option<usize>,
    pub max_v_size: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_bytes_is_the_three_checks() {
        let old = |t: u32, n: usize| -> Option<usize> {
            const MADE: [u8; 7] = [LGLSXP, INTSXP, REALSXP, CPLXSXP, STRSXP, VECSXP, RAWSXP];
            if t >= 32 {
                return None;
            }
            let esz = if MADE.contains(&(t as u8)) { crate::elt_size(t as u8) } else { 0 };
            if esz == 0 || n > QUIET_MAX_BYTES || n * esz > QUIET_MAX_BYTES {
                return None;
            }
            Some(n * esz)
        };
        for t in (0..32).chain([32, 99, 255, 256, u32::MAX]) {
            let lim = QUIET_SMALL.get(t as usize).map_or(0, |&(_, l)| l as usize);
            let mut lens = vec![-1isize as usize, 0, 1, lim, lim + 1, i64::MAX as usize, isize::MIN as usize];
            lens.extend(lim.checked_sub(1));
            lens.extend(0..=QUIET_MAX_BYTES + 1);
            for n in lens {
                assert_eq!(quiet_bytes(t, n), old(t, n), "type {t}, length {n}");
            }
        }
    }

    #[test]
    fn quiet_slot_is_the_allocators() {
        let mut made = 0;
        for t in 0..32u8 {
            let (_, lim) = QUIET_SMALL[t as usize];
            for n in 0..lim as usize {
                let bytes = quiet_bytes(t as u32, n).unwrap();
                let (size, cells, ci) = quiet_slot(bytes);
                let full = crate::layout::vector_bytes(t, n).unwrap();
                assert_eq!(size, full, "type {t}, length {n}: size");
                assert_eq!(cells, vec_cells(t, n), "type {t}, length {n}: cells");
                assert_eq!(ci, crate::heap::class_index(size), "type {t}, length {n}: class");
                made += 1;
            }
        }
        assert!(made > 7 * 2, "the table takes no lengths");
    }

    use crate::types::REALSXP;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_damaged_scan_chain_is_cut_not_read() {
        let mut nodes: Vec<ScanSegment> = (0..4).map(|_| ScanSegment::new()).collect();
        let base = nodes.as_ptr() as usize;
        let size = std::mem::size_of::<ScanSegment>();
        let range = (base, base + 4 * size);
        let at = |i: usize| (base + i * size) as *const ScanSegment;
        let link = |nodes: &mut Vec<ScanSegment>, prevs: [*const ScanSegment; 4]| {
            for (i, n) in nodes.iter_mut().enumerate() {
                n.lo = base + i * size + 8;
                n.prev = prevs[i];
            }
        };
        let walk = |head| {
            let mut out = [(0, 0); 8];
            // SAFETY: the range is the nodes' own memory.
            let (n, cut) = unsafe { ScanSegment::walk_chain(head, range, &mut out) };
            (out[..n].iter().map(|&(_, s)| (s - base) / size).collect::<Vec<_>>(), cut)
        };
        let end = std::ptr::null();
        // whole: 0 -> 1 -> 2 -> 3
        link(&mut nodes, [at(1), at(2), at(3), end]);
        assert_eq!(walk(at(0)), (vec![0, 1, 2, 3], false));
        // a node outside the range (unmapped: a read would fault)
        link(&mut nodes, [at(1), 0x10 as *const ScanSegment, end, end]);
        assert_eq!(walk(at(0)), (vec![0, 1], true));
        // a misaligned node
        link(&mut nodes, [(base + size + 4) as *const ScanSegment, end, end, end]);
        assert_eq!(walk(at(0)), (vec![0], true));
        // a cycle: 2's prev points inward
        link(&mut nodes, [at(1), at(2), at(0), end]);
        assert_eq!(walk(at(0)), (vec![0, 1, 2], true));
        // a misaligned lo, and one outside the range
        link(&mut nodes, [at(1), at(2), end, end]);
        nodes[1].lo += 4;
        assert_eq!(walk(at(0)), (vec![0], true));
        nodes[1].lo = 0x10;
        assert_eq!(walk(at(0)), (vec![0], true));
        // more than `out` holds
        let mut out = [(0, 0); 2];
        link(&mut nodes, [at(1), at(2), at(3), end]);
        // SAFETY: as above.
        assert_eq!(unsafe { ScanSegment::walk_chain(at(0), range, &mut out) }, (2, true));
    }

    #[derive(Clone, Copy, Default)]
    pub(super) struct PanicAt {
        k: usize,
        after: bool,
    }

    pub(super) fn death(c: &mut Core, queued: bool) {
        let PanicAt { k, after } = c.panic_at;
        if k == 0 || after != queued {
            return;
        }
        c.panic_at.k = k - 1;
        if k == 1 {
            panic!("injected: a panic in the middle of a sweep");
        }
    }

    const OBJECTS: usize = 16;

    /// `alloc_node`'s fast path copies `alloc_object`'s steps by hand
    /// (#816): for the same requests it must leave the same header, fields,
    /// slot, counts and trigger state as `alloc_object` (`alloc_node_slow`,
    /// the path every other allocation takes). The setups start from no
    /// statistics, torture or injection, whatever the environment says, and
    /// each asserts the paths it is for were taken: the fast path through
    /// block refills; a node trigger crossed (the collection comes due); a
    /// node limit reached (requests refused); torture; an injected failure.
    #[test]
    fn alloc_node_and_alloc_object_agree() {
        #[derive(Debug, PartialEq)]
        struct State {
            alloc_since_gc: usize,
            nodes_in_use: usize,
            valloc: usize,
            fail_seen: u64,
            fail_armed: bool,
            due: bool,
            due_at: usize,
            poll_due: bool,
            force_wait: i32,
            force_gap: i32,
            n_trigger: usize,
            v_trigger: usize,
        }
        fn state(c: &Core) -> State {
            State {
                alloc_since_gc: c.alloc_since_gc,
                nodes_in_use: c.sizes.nodes_in_use,
                valloc: c.sizes.valloc,
                fail_seen: c.fail_seen,
                fail_armed: c.fail_armed,
                due: c.due,
                due_at: c.due_at,
                poll_due: c.poll_word().load(Ordering::Relaxed) & GC_DUE != 0,
                force_wait: c.force_wait,
                force_gap: c.force_gap,
                n_trigger: c.sizes.n_trigger,
                v_trigger: c.sizes.v_trigger,
            }
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Setup {
            Plain,
            Trigger,
            Limit,
            Torture,
            Inject,
        }
        for setup in [Setup::Plain, Setup::Trigger, Setup::Limit, Setup::Torture, Setup::Inject] {
            let (mut a, mut b) = (Core::new(), Core::new());
            for c in [&mut a, &mut b] {
                c.stats_mode = StatsMode::Off;
                c.gc_torture(0, 0);
                c.fail_alloc_at(0);
                let used = c.sizes.nodes_in_use;
                match setup {
                    Setup::Plain => {}
                    // the heap's size reached (R_NSize) at the 1000th node
                    Setup::Trigger => (c.sizes.n_trigger, c.sizes.n_size) = (used + 1000, used + 1000),
                    Setup::Limit => {
                        (c.sizes.n_trigger, c.sizes.n_size, c.sizes.max_n_size) =
                            (used + 1000, used + 1000, used + 2000)
                    }
                    Setup::Torture => c.gc_torture(3, 0),
                    Setup::Inject => c.fail_alloc_at(1500),
                }
            }
            let (car_a, car_b) = (a.alloc_vector(REALSXP, 1).unwrap(), b.alloc_vector(REALSXP, 1).unwrap());
            let (mut fast, mut refused, mut came_due) = (0, 0, false);
            for i in 0..4000 {
                let t = [LISTSXP, LANGSXP, CLOSXP, EXTPTRSXP][i % 4];
                let (nil_a, nil_b) = (a.nil(), b.nil());
                fast += !a.sizes.over_trigger(0) as usize;
                let due_before = a.due;
                // SAFETY: live objects of each heap (nothing collects).
                let x = unsafe { a.alloc_node(t, car_a, nil_a, nil_a) };
                // SAFETY: as for `x`.
                let y = unsafe { b.alloc_node_slow(t, car_b, nil_b, nil_b) };
                came_due |= !due_before && a.due;
                assert_eq!(state(&a), state(&b), "the counts and triggers, at request {i}");
                let (x, y) = match (x, y) {
                    (Ok(x), Ok(y)) => (x, y),
                    (Err(_), Err(_)) => {
                        refused += 1;
                        continue;
                    }
                    _ => panic!("one path refused request {i} and the other did not"),
                };
                assert_eq!(x.addr() % BLOCK, y.addr() % BLOCK, "the same slot, at request {i}");
                // SAFETY: `x` and `y` are nodes just returned by a successful
                // allocation and nothing has collected since (no safepoint in
                // this loop), so both are live and node-sized: their first
                // header word and their CAR, CDR, TAG and attribute words may
                // be read, and `car_a`/`car_b` (live vectors of each heap)
                // have a header whose count may be read.
                unsafe {
                    let w = |z: Sexp, k: usize| *(z.0 as *const u64).add(k);
                    assert_eq!(w(x, 0), w(y, 0), "the header's first word, at request {i}");
                    assert_eq!(x.attrib_raw() == nil_a, y.attrib_raw() == nil_b, "the attributes, at request {i}");
                    assert_eq!((x.car() == car_a, x.cdr() == nil_a, x.tag() == nil_a), (true, true, true));
                    assert_eq!((y.car() == car_b, y.cdr() == nil_b, y.tag() == nil_b), (true, true, true));
                    assert_eq!(car_a.refcnt(), car_b.refcnt(), "the car's count, at request {i}");
                }
            }
            match setup {
                // 4000 nodes fill three blocks: the fast path and its refills
                Setup::Plain => assert_eq!(fast, 4000, "every request on the fast path"),
                Setup::Trigger => assert!(fast >= 999 && came_due && refused == 0, "the trigger crossed"),
                Setup::Limit => assert!(came_due && refused > 0, "the limit reached"),
                Setup::Torture => assert!(came_due, "torture made a collection due"),
                Setup::Inject => assert_eq!(refused, 1, "the injected failure"),
            }
        }
    }

    /// Counts a release: `owner` is the address of its counter.
    unsafe extern "C" fn release(owner: usize) {
        // SAFETY: the test passes the address of an `AtomicU32` that
        // outlives the heap.
        unsafe { (*(owner as *const AtomicU32)).fetch_add(1, Ordering::SeqCst) };
    }

    #[cfg(not(miri))]
    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    fn extdata_releases_run_once_when_the_heap_is_dropped_mid_sweep() {
        let dead = (0..OBJECTS).filter(|i| i % 3 != 0).count();
        for (k, after) in (1..=dead).flat_map(|k| [(k, false), (k, true)]) {
            let released: [AtomicU32; OBJECTS] = Default::default();
            let mut buf = [0.0f64; 2];
            let mut c = Core::new();
            let mut live = Vec::new();
            for (i, r) in released.iter().enumerate() {
                let owner = r as *const AtomicU32 as usize;
                // SAFETY: `buf` and `released` outlive the heap, and
                // `release` only counts.
                let x =
                    unsafe { c.alloc_extdata(REALSXP, buf.as_mut_ptr() as *mut u8, 2, owner, Some(release)) }.unwrap();
                if i % 3 == 0 {
                    live.push(x);
                }
            }
            c.panic_at = PanicAt { k, after };
            // SAFETY: `live` holds every object kept; none is read after.
            let r = catch_unwind(AssertUnwindSafe(|| unsafe { c.collect(&mut live) }));
            assert!(r.is_err(), "the sweep reached death {k}");
            assert!(released.iter().all(|r| r.load(Ordering::SeqCst) == 0), "a queued release waits");
            drop(c);
            let counts: Vec<u32> = released.iter().map(|r| r.load(Ordering::SeqCst)).collect();
            let at = if after { "after queueing" } else { "before taking" };
            assert_eq!(counts, [1; OBJECTS], "each release once, after a panic at death {k}, {at} its call");
        }
    }
    #[cfg(not(miri))]
    #[test]
    fn a_request_gnu_r_could_not_make_room_for_is_refused_at_the_trigger() {
        let mut c = Core::new();
        let v = c.heap_sizes().v_size;
        assert!(c.set_max_vsize(Some((v + 1000) * 8)), "a limit above the vector heap");
        let mut roots: Vec<Sexp> = Vec::new();
        let req = loop {
            match c.alloc_vector(REALSXP, 100) {
                Ok(x) => roots.push(x),
                Err(e) => break e,
            }
        };
        let limit = c.max_vsize();
        assert!(c.sizes.valloc + 100 <= v + 1000, "refused before the limit itself");
        assert_eq!(c.take_refusal(), Some(AllocError::VectorMemory { limit }), "at the vector limit");
        // SAFETY: `roots` holds every object kept.
        let r = unsafe { c.make_room(req, &mut roots) };
        assert_eq!(r, Err(AllocError::VectorMemory { limit }), "GNU R's mem_err_heap after the collection");
    }

    #[cfg(not(miri))]
    #[test]
    fn a_refused_page_is_memory_exhausted() {
        if mover::policy_from_env().is_some() {
            // the debug mover copies every object during the collection, and
            // aborts when it cannot get a chunk (`Heap::alloc_or_abort`)
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "a_refused_page_is_memory_exhausted: skipped under ROBIGO_GC_MOVE");
            return;
        }
        let mut c = Core::new();
        c.set_refuse_chunks(true);
        let mut roots: Vec<Sexp> = Vec::new();
        let _req = loop {
            match c.alloc_vector(INTSXP, 1) {
                Ok(x) => roots.push(x),
                Err(e) => break e,
            }
        };
        assert_eq!(c.take_refusal(), Some(AllocError::MemoryExhausted));
        // SAFETY: `roots` holds every object kept.
        let r = unsafe { c.alloc_rooted(INTSXP, 1, &mut roots) };
        assert_eq!(r.err(), Some(AllocError::MemoryExhausted));
        assert_eq!(AllocError::MemoryExhausted.message(), "memory exhausted");
        c.set_refuse_chunks(false);
        assert!(c.alloc_vector(INTSXP, 1).is_ok(), "a chunk again once the system has memory");
    }
    #[cfg(not(miri))]
    #[test]
    fn a_request_near_the_limit_is_refused_while_a_collection_is_due() {
        let mut c = Core::new();
        let v = c.heap_sizes().v_size;
        assert!(c.set_max_vsize(Some((v + 1000) * 8)));
        let mut roots: Vec<Sexp> = Vec::new();
        let nil = c.nil;
        while !c.due {
            // SAFETY: `nil` is live and immortal.
            roots.push(unsafe { c.alloc_node(LISTSXP, nil, nil, nil) }.unwrap());
        }
        let req = loop {
            match c.alloc_vector(REALSXP, 100) {
                Ok(x) => roots.push(x),
                Err(e) => break e,
            }
        };
        let limit = c.max_vsize();
        assert!(c.sizes.valloc + 100 <= v + 1000, "refused before the limit itself");
        assert_eq!(c.take_refusal(), Some(AllocError::VectorMemory { limit }));
        // SAFETY: `roots` holds every object kept.
        assert_eq!(unsafe { c.make_room(req, &mut roots) }, Err(AllocError::VectorMemory { limit }));
    }

    #[cfg(not(miri))]
    #[test]
    fn the_vector_heaps_use_is_the_live_objects_cells_after_every_collection() {
        fn check(c: &Core, base: usize, what: &str) {
            let mut total = 0;
            for ch in &c.heap.chunks {
                // SAFETY: outside a collection: a chunk's headers and the
                // objects their start bits show are live.
                unsafe {
                    if ch.large {
                        let x = Sexp::of((ch.base + DATA_OFF) as *mut u8);
                        let n = crate::heapsize::object_cells(x);
                        assert_eq!(*crate::heap::large_cells(ch.base) as usize, n, "{what}: a large chunk's charge");
                        total += n;
                        continue;
                    }
                    for bi in 0..ch.claimed as usize {
                        let b = (ch.base + bi * BLOCK) as *mut Block;
                        let mut n = 0;
                        for w in 0..START_WORDS {
                            let mut s = (*b).starts[w];
                            while s != 0 {
                                let g = w * 64 + s.trailing_zeros() as usize;
                                let x = Sexp::of(Block::data_ptr(b).add(g * GRANULE));
                                n += crate::heapsize::object_cells(x);
                                s &= s - 1;
                            }
                        }
                        assert_eq!((*b).cells as usize, n, "{what}: block {bi} of a chunk");
                        total += n;
                    }
                }
            }
            assert_eq!(c.sizes.valloc - base, total, "{what}: the vector heap's use");
        }
        struct R {
            roots: Vec<Sexp>,
            held: Vec<Sexp>,
            boot: usize,
        }
        impl Trace for R {
            fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
                for x in self.roots.iter_mut().chain(self.held.iter_mut()) {
                    v.edge(x);
                }
            }
            fn trace_freeze<V: Visitor + ?Sized>(&mut self, v: &mut V) -> bool {
                for x in &mut self.roots[..self.boot] {
                    v.edge(x);
                }
                true
            }
        }
        for mode in 0..4 {
            let mut c = Core::new();
            c.set_freeze_enabled(mode == 3);
            // SAFETY: switched before anything is allocated.
            unsafe {
                match mode {
                    1 => c.set_gc_move(true),
                    2 => c.set_gc_move_young(3),
                    _ => c.set_gc_move(false),
                }
            }
            c.set_torture(false);
            let nil = c.nil();
            let mut base = c.sizes.valloc;
            for ch in &c.heap.chunks {
                // SAFETY: as in `check`.
                unsafe {
                    if ch.large {
                        base -= *crate::heap::large_cells(ch.base) as usize;
                    } else {
                        for bi in 0..ch.claimed as usize {
                            base -= (*((ch.base + bi * BLOCK) as *mut Block)).cells as usize;
                        }
                    }
                }
            }
            let mut r = R { roots: Vec::new(), held: Vec::new(), boot: 0 };
            for i in 0..400usize {
                r.roots.push(c.alloc_vector(REALSXP, i % 9).unwrap());
                r.roots.push(c.mk_char(format!("boot{i}").as_bytes(), 0).unwrap());
                // SAFETY: a fresh frame of this heap.
                r.roots.push(unsafe { c.alloc_slot_frame(i % 5, nil) }.unwrap());
            }
            let boot = r.roots.len();
            r.boot = boot;
            if mode == 3 {
                // SAFETY: nothing excluded, no pins.
                unsafe { c.freeze_boundary(nil.addr(), &[]) };
            }
            for round in 0..6 {
                // a block that survives whole: all of these are kept
                for _ in 0..600 {
                    r.held.push(c.alloc_vector(INTSXP, 3).unwrap());
                }
                for i in 0..3000usize {
                    let t = [REALSXP, INTSXP, LGLSXP, RAWSXP, STRSXP, VECSXP, CPLXSXP][i % 7];
                    let n = match i % 11 {
                        0 => 0,
                        1 => 1,
                        2 => 3,
                        3 => 40,
                        4 => 500,
                        5 if i % 97 == 5 => 20_000,
                        _ => i % 17,
                    };
                    let x = match i % 13 {
                        // SAFETY: `roots` holds every object kept.
                        0 => unsafe { c.alloc_rooted(t, n, &mut r) }.unwrap(),
                        // SAFETY: a fresh frame of this heap.
                        1 => unsafe { c.alloc_slot_frame(n % 7, nil) }.unwrap(),
                        2 => c.mk_char(format!("s{round}-{i}").as_bytes(), 0).unwrap(),
                        // SAFETY: a fresh node whose payload is static.
                        3 => unsafe {
                            c.alloc_extdata(
                                REALSXP,
                                std::ptr::NonNull::<f64>::dangling().as_ptr() as *mut u8,
                                0,
                                0,
                                None,
                            )
                        }
                        .unwrap(),
                        _ => c.alloc_vector(t, n).unwrap(),
                    };
                    // SAFETY: fresh objects of this heap.
                    let y = unsafe { c.alloc_node(LISTSXP, nil, nil, nil) }.unwrap();
                    if (i + round) % 3 == 0 {
                        r.roots.push(x);
                    }
                    if i % 5 == 0 {
                        r.roots.push(y);
                    }
                }
                // SAFETY: `roots` and `held` hold every object kept (the
                // vectors' elements are nil or unset).
                unsafe { c.collect(&mut r) };
                check(&c, base, &format!("mode {mode}, round {round}"));
                assert_eq!(mode == 3, c.frozen_count() > 0, "mode {mode}: frozen {}", c.frozen_count());
                let keep = boot + (r.roots.len() - boot) / 2;
                r.roots.truncate(keep);
            }
            // live objects whose cells change in place, through `recharge`:
            // a frame that loses SLOTS (the quarantine's), and a vector
            // shortened without GROWABLE (a session's: a boot one is frozen
            // in mode 3)
            // SAFETY: fresh objects of this heap, rooted by `r`.
            let (f, v) = unsafe { (c.alloc_slot_frame(3, nil).unwrap(), c.alloc_vector(REALSXP, 40).unwrap()) };
            r.held.push(f);
            r.held.push(v);
            // SAFETY: live objects of this heap, as allocated.
            unsafe {
                c.recharge(f, |f| f.set_flag_raw(flags::SLOTS, false));
                c.recharge(v, |v| v.set_std_len(3));
                c.collect(&mut r);
            }
            check(&c, base, &format!("mode {mode}, after a recharge"));
            r.roots.truncate(boot);
            r.held.clear();
            // SAFETY: `r` holds every object kept.
            unsafe { c.collect(&mut r) };
            check(&c, base, &format!("mode {mode}, the session's objects dead"));
            if mode != 1 {
                // (the full mover moves every block's survivors out)
                assert!(
                    [SWEPT_SKIPPED, SWEPT_PARTLY, SWEPT_EMPTY].iter().all(|&k| c.sweep_kinds[k] > 0),
                    "mode {mode}: every kind of block settled: {:?}",
                    c.sweep_kinds
                );
            }
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn a_reporting_collection_writes_gnu_rs_report() {
        let mut c = Core::new();
        let mut roots: Vec<Sexp> = Vec::new();
        // SAFETY: no object is kept.
        unsafe { c.collect(&mut roots) };
        assert!(!c.has_gc_report(), "no report while reporting is off");
        assert!(!c.set_gc_reporting(true));
        // SAFETY: as above.
        unsafe { c.collect(&mut roots) };
        let r = String::from_utf8(c.take_gc_report()).unwrap();
        let n = c.stats.collections;
        let lines: Vec<&str> = r.split('\n').collect();
        assert_eq!(lines[0], format!("Garbage collection {n} = 0+0+{n} (level 2) ... "), "{r}");
        let pct = |l: &str, what: &str| {
            let (mb, rest) = l.split_once(' ').unwrap();
            assert!(mb.parse::<f64>().is_ok() && mb.contains('.'), "{l}");
            let rest = rest.strip_prefix(&format!("Mbytes of {what} used (")).unwrap_or_else(|| panic!("{l}"));
            assert!(rest.strip_suffix("%)").unwrap().parse::<u32>().is_ok(), "{l}");
        };
        pct(lines[1], "cons cells");
        pct(lines[2], "vectors");
        assert_eq!(lines.len(), 4, "three lines: {r:?}");
        assert!(!c.has_gc_report(), "taken");
        assert!(c.set_gc_reporting(false));
    }

    #[cfg(not(miri))]
    #[test]
    fn the_census_counts_live_objects_by_type_and_gc_time_is_off_by_default() {
        let mut c = Core::new();
        let mut roots: Vec<Sexp> = (0..10).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
        let _garbage: Vec<Sexp> = (0..7).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
        // SAFETY: `roots` holds every object kept.
        unsafe { c.collect(&mut roots) };
        let by = c.census_by_type();
        assert_eq!(by[INTSXP as usize], 10, "the ten kept");
        assert!(by[NILSXP as usize] >= 1 && by[SYMSXP as usize] >= 2, "the shared constants");
        assert_eq!(c.gc_time(true), [0.0; 5], "nothing timed while off");
        // SAFETY: as above.
        unsafe { c.collect(&mut roots) };
        assert!(c.gc_time(false).iter().all(|&t| t >= 0.0));
    }

    #[cfg(not(miri))]
    #[test]
    fn precious_set_handles_duplicates_fifo_lifo_and_gc_move() {
        for gc_move in [false, true] {
            let mut c = Core::new();
            // (the freeze's check is refused under a mover: rt-ci's check step
            // runs these tests with ROBIGO_GC_FREEZE=1 ROBIGO_GC_FREEZE_CHECK=1)
            if gc_move {
                c.freeze_check = 0;
            }
            // SAFETY: fresh core with no collections run yet.
            unsafe { c.set_gc_move(gc_move) };
            let mut roots: Vec<Sexp> = Vec::new();
            let mut objs: Vec<Sexp> = (0..64).map(|_| c.alloc_vector(INTSXP, 2).unwrap()).collect();
            // SAFETY: every object is live and owned by `c`.
            unsafe {
                // Preserve all once, plus duplicates for even indices.
                for (i, &x) in objs.iter().enumerate() {
                    c.preserve(x);
                    if i % 2 == 0 {
                        c.preserve(x);
                        c.preserve(x);
                    }
                }
                // Release an unpreserved object: must be a harmless no-op.
                let unpreserved = c.alloc_vector(INTSXP, 1).unwrap();
                c.release(unpreserved);
                // Keep `objs` in `roots` too when `gc_move` is on so we can
                // observe the forwarded addresses for releasing later.
                roots.extend_from_slice(&objs);
                c.collect(&mut roots);
                objs = roots.clone();
                // Drop `roots` so ONLY `precious` keeps `objs` alive!
                roots.clear();
                // Release FIFO on first half, LIFO on second half (once each).
                for &x in &objs[..32] {
                    c.release(x);
                }
                for &x in objs[32..].iter().rev() {
                    c.release(x);
                }
                // Re-root only even indices to verify they stayed alive (count 2 left),
                // and verify odd indices are no longer in `precious`.
                assert_eq!(c.precious.len(), 32, "gc_move={gc_move}: odd entries gone, even remain");
                let mut evens: Vec<Sexp> = objs.iter().copied().step_by(2).collect();
                c.collect(&mut evens);
                // Release remaining 2 preserves per even entry.
                for &x in &evens {
                    c.release(x);
                    c.release(x);
                }
                assert!(c.precious.is_empty(), "gc_move={gc_move}: all preserves released");
                let mut empty: Vec<Sexp> = Vec::new();
                c.collect(&mut empty);
            }
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn weak_fixpoint_resolves_forward_reverse_chains_and_collects_unrooted_cycles() {
        for order in ["forward", "reverse", "head_last"] {
            let mut c = Core::new();
            let nil = c.nil();
            let n = 400usize;
            let keys: Vec<Sexp> = (0..n).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
            let indices: Vec<usize> = match order {
                "forward" => (0..n - 1).collect(),
                "reverse" => (0..n - 1).rev().collect(),
                "head_last" => (1..n - 1).chain([0]).collect(),
                _ => unreachable!(),
            };
            // SAFETY: fresh objects of `c`, rooted through `keys` and `weak_refs`.
            unsafe {
                for i in indices {
                    let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
                    let d = w.std_data() as *mut Sexp;
                    *d.add(0) = keys[i];
                    *d.add(1) = keys[i + 1];
                    *d.add(2) = nil;
                    *d.add(3) = nil;
                    c.register_weak_ref(w);
                }
                // Also add a 3-node unrooted cycle whose keys must all be finalized.
                let cyc: Vec<Sexp> = (0..3).map(|_| c.alloc_vector(INTSXP, 1).unwrap()).collect();
                for i in 0..3 {
                    let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
                    let d = w.std_data() as *mut Sexp;
                    *d.add(0) = cyc[i];
                    *d.add(1) = cyc[(i + 1) % 3];
                    *d.add(2) = nil;
                    *d.add(3) = nil;
                    c.register_weak_ref(w);
                }
                // Root ONLY keys[0]: entire chain of 400 stays live; only the 3 cycle refs become ready.
                let mut roots = vec![keys[0]];
                c.collect(&mut roots);
                assert_eq!(c.pending_finalizer_count(), 3, "order={order}: only unrooted cycle finalizes");
                // Clear ready cycle refs, drop root -> all remaining n-1 chain refs finalize.
                while c.pop_finalizable_before(usize::MAX).is_some() {}
                c.end_finalizer_pass();
                roots.clear();
                c.collect(&mut roots);
                assert_eq!(c.pending_finalizer_count(), n - 1, "order={order}: whole chain finalizes");
            }
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn large_cache_bucketing_chunk_compaction_and_dead_small_chunks() {
        let mut c = Core::new();
        let mut roots: Vec<Sexp> = Vec::new();
        // Trigger initial major GC so subsequent allocations can hit minor GCs.
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };

        // Allocate 64 large chunks of distinct sizes, let them die, reallocate same sizes.
        for _round in 0..3 {
            let mut batch: Vec<Sexp> = (0..64).map(|i| c.alloc_vector(REALSXP, 9000 + i * 32).unwrap()).collect();
            let _ = &mut batch;
            batch.clear();
            // Trigger minor GC via safepoint if due, or explicit collect on final round.
            // SAFETY: empty roots.
            unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) };
        }

        // Allocate enough small objects to span > 6 small chunks (> 6 MiB), then drop all
        // and run a major GC to exercise the > 4 dead_small_chunks HashSet retain path
        // and cur_small_chunk invalidation.
        {
            let mut smalls: Vec<Sexp> = (0..12_000).map(|_| c.alloc_vector(REALSXP, 64).unwrap()).collect();
            smalls.clear();
        }
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        // Allocate fresh small objects after releasing all dead small chunks.
        for _ in 0..128 {
            let x = c.alloc_vector(REALSXP, 8).unwrap();
            roots.push(x);
        }
        // SAFETY: `roots` holds live objects.
        unsafe { c.collect(&mut roots) };
        assert_eq!(roots.len(), 128);
    }

    #[cfg(not(miri))]
    #[test]
    fn unprotected_old_dedups_past_hashset_threshold_across_minor_gcs() {
        let mut c = Core::new();
        let mut roots: Vec<Sexp> = Vec::new();
        // Initial major GC so gen GC barriers are active.
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };

        // Create 40 VECSXP objects marked SEEN_BY_C (> 16 HashSet threshold).
        for _ in 0..40 {
            let v = c.alloc_vector(VECSXP, 1).unwrap();
            // SAFETY: fresh live VECSXP.
            unsafe { v.mark_seen_by_c() };
            roots.push(v);
        }
        // Major GC promotes all 40 into unprotected_old when generational GC
        // barriers are armed (`ROBIGO_GC_MOVE=1` and `ROBIGO_GCTORTURE=1` run
        // full collections only without arming barriers).
        // SAFETY: `roots` holds all 40 live vectors.
        unsafe { c.collect(&mut roots) };
        if !c.gc_move && c.gen_gc_enabled && !c.torture() {
            assert!(c.unprotected_old.len() >= 40);
        }
        let len_after_first = c.unprotected_old.len();

        // Store fresh young INTSXP elements raw (without barrier, simulating C DATAPTR writes)
        // and trigger minor GCs via repeated allocations; verify no duplicates accumulate
        // in `unprotected_old` and young children survive!
        for (i, &v) in roots.iter().enumerate() {
            let child = c.alloc_vector(INTSXP, 1).unwrap();
            // SAFETY: fresh INTSXP, VECSXP of length 1.
            unsafe {
                *(child.std_data() as *mut i32) = i as i32 + 100;
                *(v.std_data() as *mut Sexp) = child;
                c.remember(v);
            }
        }
        assert_eq!(c.unprotected_old.len(), len_after_first, "no duplicates in unprotected_old");
        // SAFETY: `roots` holds the live vectors.
        unsafe { c.collect(&mut roots) };
        for (i, &v) in roots.iter().enumerate() {
            // SAFETY: `v` is a live VECSXP of length 1 holding our INTSXP child.
            unsafe {
                let child = *(v.std_data() as *const Sexp);
                assert_eq!(*(child.std_data() as *const i32), i as i32 + 100);
            }
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn young_large_and_tenured_large_accounting_and_trigger() {
        // Use a 128 MiB vector heap so the default 64 MiB `R_VSIZE` trigger
        // does not fire before `young_large_bytes` reaches `2 * tenured`
        // (~28 MB tenured + ~64 MB young = ~92 MB total).
        let mut c =
            Core::with_heap_sizes(crate::heapsize::HeapSizeOverrides { vsize: Some(128 << 20), ..Default::default() });
        c.set_torture(false);
        c.set_freeze_enabled(false);
        let mut roots: Vec<Sexp> = Vec::new();
        // Initial major GC establishes sticky marks so minor GCs run.
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.young_large_bytes, 0);
        assert_eq!(c.heap.tenured_large_bytes, 0);

        // One 8 MiB large vector stays below the 16 MiB young-large trigger.
        let v1 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let v1_bytes = c.heap.young_large_bytes;
        assert!((8_000_000..(16 << 20)).contains(&v1_bytes));
        assert_eq!(c.heap.tenured_large_bytes, 0);
        assert!(!c.gc_due());

        // Second + third 8 MiB large vectors cross the 16 MiB trigger and set GC_DUE.
        let _v2 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _v3 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        assert!(c.gc_due(), "young_large_bytes >= 16 MiB must set GC_DUE");
        assert!(!c.sizes.due(0), "v_trigger/n_trigger must not have fired");
        assert!(c.young_large_due(0), "young_large_due must be the trigger");

        // Keep v1 rooted across minor GC #1: v2/v3 die, v1 becomes age 1 (still young).
        roots.push(v1);
        // SAFETY: `roots` holds live `v1`.
        assert!(unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) });
        assert_eq!(c.stats.minor_collections, 1);
        assert_eq!(c.heap.young_large_bytes, v1_bytes);
        assert_eq!(c.heap.tenured_large_bytes, 0);

        // Cross 16 MiB again with dead vectors -> minor GC #2 promotes v1 to tenured (age 2).
        let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        assert!(c.gc_due());
        assert!(!c.sizes.due(0));
        assert!(c.young_large_due(0));
        // SAFETY: `roots` holds live `v1`.
        assert!(unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) });
        assert_eq!(c.stats.minor_collections, 2);
        assert_eq!(c.heap.young_large_bytes, 0);
        assert_eq!(c.heap.tenured_large_bytes, v1_bytes);

        // Tenure a 20 MiB large vector via major GC so threshold becomes 2 * tenured (> 40 MiB).
        let big = c.alloc_vector(REALSXP, 2_500_000).unwrap();
        roots.push(big);
        // SAFETY: `roots` holds `v1` and `big`.
        unsafe { c.collect(&mut roots) };
        let tenured = c.heap.tenured_large_bytes;
        assert_eq!(c.heap.young_large_bytes, 0);
        assert!(tenured >= 28_000_000, "tenured={tenured}");

        // Allocate 24 MiB young large (> 16 MiB, but < 2 * tenured): must NOT trigger yet.
        for _ in 0..3 {
            let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        }
        assert!(!c.gc_due(), "young_large_bytes={} < 2 * tenured={}", c.heap.young_large_bytes, tenured * 2);

        // Allocate until crossing 2 * tenured_large_bytes: must trigger GC_DUE
        // via young_large_due rather than v_trigger. Stop as soon as GC_DUE is
        // armed so no subsequent LARGE &Cx allocation runs while due.
        while !c.gc_due() && c.heap.young_large_bytes < tenured * 2 {
            let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        }
        assert!(
            c.heap.young_large_bytes >= tenured * 2,
            "GC_DUE fired early at young_large_bytes={} < 2 * tenured={}",
            c.heap.young_large_bytes,
            tenured * 2
        );
        assert!(c.gc_due(), "crossing 2 * tenured_large_bytes must set GC_DUE");
        assert!(!c.sizes.due(0), "v_trigger/n_trigger must not have fired before young_large_due");
        assert!(c.young_large_due(0), "young_large_due must be armed at 2 * tenured_large_bytes");

        // Dropping all roots + major GC zeroes both counters.
        roots.clear();
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.young_large_bytes, 0);
        assert_eq!(c.heap.tenured_large_bytes, 0);

        // Verify node-occupancy gate: when `nodes_in_use > n_size / 4`,
        // `young_large_due` must stay silent.
        let saved_n_size = c.sizes.n_size;
        c.sizes.n_size = c.sizes.nodes_in_use.saturating_mul(3);
        let _hi1 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _hi2 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _hi3 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        assert!(!c.gc_due(), "young_large_due must stay gated off when nodes_in_use > n_size / 4");
        c.sizes.n_size = saved_n_size;
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.young_large_bytes, 0);

        // Verify `alloc_rooted` also arms `GC_DUE` after counting a large
        // allocation that crosses `young_large_due(0)` (e.g. first >= 16 MiB
        // allocation when `young_large_bytes` was 0 so pre-alloc trigger did not fire).
        // SAFETY: empty roots.
        let _rooted_big = unsafe { c.alloc_rooted(REALSXP, 2_500_000, &mut roots) }.unwrap();
        assert!(c.heap.young_large_bytes >= (16 << 20));
        assert!(c.gc_due(), "alloc_rooted crossing young_large_due(0) must set GC_DUE");
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.young_large_bytes, 0);

        // Verify moving GC (`evacuate` + `retire_large`) preserves large accounting.
        // SAFETY: enabling the debug mover has no preconditions here.
        unsafe { c.set_gc_move(true) };
        let mv = c.alloc_vector(REALSXP, 100_000).unwrap();
        let mv_bytes = c.heap.young_large_bytes;
        roots.push(mv);
        // SAFETY: `roots` holds live `mv`.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.young_large_bytes, 0);
        assert_eq!(c.heap.tenured_large_bytes, mv_bytes);
        roots.clear();
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };
        assert_eq!(c.heap.tenured_large_bytes, 0);
    }

    #[cfg(not(miri))]
    #[test]
    fn large_cache_caps_and_empty_pool_madvise() {
        assert_eq!(crate::heap::LARGE_CACHE_MAX_BYTES, 8 << 20);
        assert_eq!(crate::heap::LARGE_CACHE_MAX_CHUNK, 2 << 20);

        let mut c = Core::new();
        c.set_torture(false);
        c.set_freeze_enabled(false);
        let mut roots: Vec<Sexp> = Vec::new();
        // Initial major GC so subsequent safepoints run minor GCs.
        // SAFETY: empty roots.
        unsafe { c.collect(&mut roots) };

        // A dead 3 MiB chunk (> LARGE_CACHE_MAX_CHUNK = 2 MiB) bypasses large_cache.
        let _big_dead = c.alloc_vector(REALSXP, 400_000).unwrap();
        let _pad1 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _pad2 = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        assert!(c.gc_due());
        // SAFETY: empty roots.
        assert!(unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) });
        assert_eq!(c.heap.large_cache_bytes, 0, "chunks > 2 MiB must bypass large_cache");

        // Dead 1 MiB chunks (<= 2 MiB) cache up to LARGE_CACHE_MAX_BYTES (8 MiB), never more.
        for _ in 0..18 {
            let _ = c.alloc_vector(REALSXP, 130_000).unwrap();
        }
        assert!(c.gc_due());
        // SAFETY: empty roots.
        assert!(unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) });
        assert!(c.heap.large_cache_bytes > 0);
        assert!(
            c.heap.large_cache_bytes <= crate::heap::LARGE_CACHE_MAX_BYTES,
            "large_cache_bytes={} exceeded 8 MiB cap",
            c.heap.large_cache_bytes
        );

        // Exercise empty_pool advising beyond EMPTY_POOL_HOT_BLOCKS (16):
        // keep 1 object alive per chunk so chunks stay mapped while > 20 blocks
        // empty into `empty_pool` during minor sweep.
        for i in 0..48 {
            let v = c.alloc_vector(REALSXP, 4000).unwrap();
            if i % 16 == 0 {
                roots.push(v);
            }
        }
        // Trigger minor GC via large allocations.
        let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        let _ = c.alloc_vector(REALSXP, 1_000_000).unwrap();
        assert!(c.gc_due());
        // SAFETY: `roots` holds pinned anchor vectors.
        assert!(unsafe { c.safepoint(Safepoint::PollAlloc, &mut roots) });
        let pool_len = c.heap.empty_pool.len();
        assert!(
            pool_len > crate::heap::EMPTY_POOL_HOT_BLOCKS,
            "expected > {} empty blocks, got {pool_len}",
            crate::heap::EMPTY_POOL_HOT_BLOCKS
        );
        let page = crate::os::page_size();
        if page > 0 && page.max(DATA_OFF.next_multiple_of(page)) < BLOCK {
            // Immediately after a sweep into an empty pool, the LIFO hot suffix
            // of length `EMPTY_POOL_HOT_BLOCKS` stays warm (best-effort across
            // subsequent pop/retain cycles) and the older cold prefix is advised.
            let cold = pool_len - crate::heap::EMPTY_POOL_HOT_BLOCKS;
            assert!(c.heap.empty_pool[..cold].iter().all(|&(_, adv)| adv), "cold prefix must be advised");
            assert!(c.heap.empty_pool[cold..].iter().all(|&(_, adv)| !adv), "hot suffix must stay warm");
        }
        // Reusing blocks popped from empty_pool (including advised ones) works cleanly.
        for _ in 0..64 {
            let v = c.alloc_vector(REALSXP, 4000).unwrap();
            roots.push(v);
        }
        // SAFETY: `roots` holds all allocated vectors.
        unsafe { c.collect(&mut roots) };
        assert!(roots.len() >= 64);
    }
}
