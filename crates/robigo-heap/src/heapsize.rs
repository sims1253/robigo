//! When the collector runs: GNU R's heap-size constants and their
//! adjustment (memory.c). A collection is due when the nodes in use reach
//! `R_NSize` or the vector heap has less free space than an allocation needs
//! (`NO_FREE_NODES()`, `VHEAP_FREE() < alloc_size`); after it, the two
//! sizes move towards an occupancy between the shrink and grow fractions
//! (`AdjustHeapSize`).
//!
//! The counts follow GNU R's: every object is one node, and a vector's data
//! takes its size in 8-byte VECRECs, rounded up to the small-vector classes
//! (`allocVector3`). The heap's own sizes (size classes, headers) do not
//! enter into it, so collections come due when they would in GNU R for the
//! same allocations. robigo's collector is not generational: each
//! collection is full, so every one ends in `AdjustHeapSize`.
//!
//! The limits (`R_MaxVSize`, `R_MaxNSize`: `mem.maxVSize()`,
//! `mem.maxNSize()`, `R_MAX_VSIZE`) bound what an allocation may take. The
//! allocator that never collects ([`crate::Core`]'s poll-only path) checks
//! them against everything allocated since the last collection, garbage
//! included; the allocation that may collect checks them after collecting,
//! as GNU R does.

use crate::types::*;
use crate::{Sexp, flags, gp};

/// memory.c's `NodeClassSize`: the data sizes of the small-vector classes,
/// in VECRECs.
const NODE_CLASS_SIZE: [usize; 6] = [0, 1, 2, 4, 8, 16];

/// The VECRECs of the largest small class (`NodeClassSize`'s last entry):
/// a payload up to it takes a power of two of them.
const LARGEST_SMALL_CLASS: usize = NODE_CLASS_SIZE[NODE_CLASS_SIZE.len() - 1];

// R: Defn.h:R_NSIZE, R_VSIZE (bytes)
const R_NSIZE: usize = 350_000;
const R_VSIZE: usize = 67_108_864;

// R: startup.c:Max_Nsize, Min_Nsize, Min_Vsize (Max_Vsize is unlimited)
const MAX_NSIZE: usize = 50_000_000;
/// The default vector heap limit macOS gets at least (startup.c:
/// MinMaxVSize, 16 Gb).
#[cfg(target_os = "macos")]
const MIN_MAX_VSIZE: usize = 17_179_869_184;
const MIN_NSIZE: usize = 50_000;
const MIN_VSIZE: usize = 262_144;

/// `sizeof(VECREC)`: memory.c's `vsfac` once initialized.
pub(crate) const VSFAC: usize = 8;

// R: memory.c:BYTE2VEC
fn byte2vec(n: usize) -> usize {
    if n > 0 { (n - 1) / VSFAC + 1 } else { 0 }
}

/// The vector heap an object of type `t` and length `n` takes, in VECRECs
/// (0 for types that are not vectors).
// R: memory.c:allocVector3 (size, then alloc_size by node class)
pub fn vec_cells(t: u8, n: usize) -> usize {
    if n == 1 && matches!(t, REALSXP | INTSXP | LGLSXP) {
        return NODE_CLASS_SIZE[1];
    }
    let size = match t {
        RAWSXP => byte2vec(n),
        CHARSXP => byte2vec(n + 1),
        LGLSXP | INTSXP => byte2vec(n * 4),
        REALSXP => byte2vec(n * 8),
        CPLXSXP => byte2vec(n * 16),
        // a weak reference is a VECSXP of length 4 (R_MakeWeakRef)
        STRSXP | EXPRSXP | VECSXP | WEAKREFSXP => byte2vec(n * 8),
        _ => return 0,
    };
    if size <= NODE_CLASS_SIZE[1] {
        return NODE_CLASS_SIZE[1];
    }
    NODE_CLASS_SIZE[2..].iter().copied().find(|&c| size <= c).unwrap_or(size)
}

/// [`vec_cells`] of a vector of an atomic type, a character vector or a
/// list whose payload is `bytes` bytes, at most 16 VECRECs' worth or not:
/// the same count with no type dispatch, for the allocation fast path
/// ([`crate::Core::alloc_vector_quiet`]). Not for a CHARSXP (its NUL).
#[inline(always)]
pub const fn payload_cells(bytes: usize) -> usize {
    let c = bytes.div_ceil(VSFAC);
    if c <= LARGEST_SMALL_CLASS { c.next_power_of_two() } else { c }
}

/// The vector heap a live object takes: what its allocation counted (a
/// slot frame's too, which GNU R does not have). External data (zero-copy vectors) and ALTREP instances
/// are nodes without heap data (GNU R's custom allocator is not counted
/// either).
///
/// # Safety
/// `x` must be a live object (its header and length words readable).
// R: memory.c:getVecSizeInVEC
pub unsafe fn object_cells(x: Sexp) -> usize {
    // SAFETY: the caller's contract: a live header, and a length for the
    // vector types `vec_cells` counts.
    unsafe {
        if x.has_flag(flags::EXTDATA | flags::ALTREP) {
            return 0;
        }
        let t = x.typ();
        if t == ENVSXP && x.has_flag(flags::SLOTS) {
            // a slot frame or overflow block: the cells `alloc_slot_frame`
            // charged for its capacity (the meta word's low half)
            let capacity = *(x.0.add(crate::slots::OFF_META) as *const u64) as u32 as usize;
            return crate::slots::frame_cells(capacity);
        }
        if vec_cells(t, 0) == 0 {
            return 0;
        }
        let mut n = x.std_len();
        // a growable vector's allocation is its true length (on a CHARSXP
        // the bit is CACHED)
        if t != CHARSXP && x.gp() & gp::vector::GROWABLE != 0 && x.truelen() > n {
            n = x.truelen();
        }
        vec_cells(t, n.max(0) as usize)
    }
}

/// The heap-size constants and what is in use, in GNU R's units: nodes and
/// VECRECs.
pub struct HeapSizes {
    /// R_NSize, R_VSize: a collection is due when they are reached
    pub n_size: usize,
    pub v_size: usize,
    orig_n_size: usize,
    orig_v_size: usize,
    /// R_MaxNSize, R_MaxVSize (VECRECs); usize::MAX: unlimited
    pub(crate) max_n_size: usize,
    pub(crate) max_v_size: usize,
    /// R_NodesInUse, and R_SmallVallocSize + R_LargeVallocSize
    pub nodes_in_use: usize,
    pub valloc: usize,
    /// R_N_maxused, R_V_maxused: the most nodes and VECRECs in use at the
    /// start of a collection (or since `gc(reset = TRUE)`)
    pub n_maxused: usize,
    pub v_maxused: usize,
    /// The poll-only allocator's fast test (`Core`'s `retrigger` sets
    /// them): it takes its slow path once `nodes_in_use` reaches
    /// `n_trigger` or `valloc` would pass `v_trigger`. They are `n_size` and
    /// `v_size` until a collection is due, the limits while one is, and 0
    /// when every allocation must take the slow path (gctorture, the
    /// allocation statistics).
    pub n_trigger: usize,
    pub v_trigger: usize,
    // AdjustHeapSize's statics
    last_in_use: usize,
    adjust_count: i32,
    // the growth settings (init_gc_grow_settings)
    min_free_frac: f64,
    n_grow_frac: f64,
    n_shrink_frac: f64,
    v_grow_frac: f64,
    v_shrink_frac: f64,
    n_grow_incr_frac: f64,
    n_shrink_incr_frac: f64,
    n_grow_incr_min: usize,
    n_shrink_incr_min: usize,
    v_grow_incr_frac: f64,
    v_shrink_incr_frac: f64,
    v_grow_incr_min: usize,
    v_shrink_incr_min: usize,
}

/// The settings from the environment, read and reported once per process.
struct Settings {
    vsize: usize,
    nsize: usize,
    /// R_MaxVSize in bytes (usize::MAX: unlimited)
    max_vsize: usize,
    grow: (f64, f64, f64),
}

// R: printutils.c:R_Decode2Long
fn decode2long(p: &str) -> Result<usize, i32> {
    // strtol: blanks, a sign, digits; what follows is the suffix
    let s = p.trim_start();
    let digits_start = usize::from(s.starts_with(['+', '-']));
    let end = digits_start + s[digits_start..].bytes().take_while(u8::is_ascii_digit).count();
    let v: i64 = if end > digits_start { s[..end].parse().unwrap_or(i64::MAX) } else { 0 };
    let v = v as usize; // R_size_t
    let rest = &s[end..];
    let scaled = |m: f64, code: i32| {
        if m * v as f64 > usize::MAX as f64 { Err(code) } else { Ok(v.wrapping_mul(m as usize)) }
    };
    match rest.bytes().next() {
        None => Ok(v),
        Some(b'G') => scaled(1073741824.0, 4),
        Some(b'M') => scaled(1048576.0, 1),
        Some(b'K') => scaled(1024.0, 2),
        Some(b'k') => scaled(1000.0, 3),
        Some(_) => Err(-1),
    }
}

// R: startup.c:R_SizeFromEnv (R_MAX_VSIZE, R_VSIZE, R_NSIZE; R_ShowMessage
// writes to the console's error stream)
fn size_from_env() -> (usize, usize, usize) {
    let mut vsize = R_VSIZE;
    let mut nsize = R_NSIZE;
    let mut max_vsize = usize::MAX;
    if let Ok(p) = robigo_inputs::var("R_MAX_VSIZE") {
        // (Max_Vsize is R_SIZE_T_MAX: no value is above it)
        match decode2long(&p) {
            Err(_) => eprintln!("WARNING: invalid R_MAX_VSIZE ignored"),
            Ok(v) if v < MIN_VSIZE => {
                eprintln!("WARNING: R_MAX_VSIZE smaller than Min_Vsize = {MIN_VSIZE} is ignored")
            }
            Ok(v) => max_vsize = v,
        }
    } else {
        max_vsize = default_max_vsize();
    }
    if let Ok(p) = robigo_inputs::var("R_VSIZE") {
        match decode2long(&p) {
            Err(_) => eprintln!("WARNING: invalid R_VSIZE ignored"),
            Ok(v) if v < MIN_VSIZE => {
                eprintln!("WARNING: R_VSIZE smaller than Min_Vsize = {MIN_VSIZE} is ignored")
            }
            Ok(v) => vsize = v,
        }
    }
    if let Ok(p) = robigo_inputs::var("R_NSIZE") {
        match decode2long(&p) {
            Err(_) => eprintln!("WARNING: invalid R_NSIZE ignored"),
            Ok(v) if v > MAX_NSIZE => eprintln!("WARNING: invalid R_NSIZE ignored"),
            Ok(v) if v < MIN_NSIZE => {
                eprintln!("WARNING: R_NSIZE smaller than Min_Nsize = {MIN_NSIZE} is ignored")
            }
            Ok(v) => nsize = v,
        }
    }
    (vsize, nsize, max_vsize)
}

/// R_MaxVSize without R_MAX_VSIZE: unlimited, except on macOS, where it is
/// the larger of the physical memory and 16 Gb.
// R: startup.c:R_SizeFromEnv (the `__APPLE__` branch)
#[cfg(target_os = "macos")]
fn default_max_vsize() -> usize {
    let (pages, page_size) =
        (robigo_inputs::sysconf(libc::_SC_PHYS_PAGES), robigo_inputs::sysconf(libc::_SC_PAGE_SIZE));
    let sysmem = (pages as usize).wrapping_mul(page_size as usize);
    sysmem.max(MIN_MAX_VSIZE)
}

#[cfg(not(target_os = "macos"))]
fn default_max_vsize() -> usize {
    usize::MAX
}

/// atof: the longest leading decimal number, 0 if none.
fn atof(s: &str) -> f64 {
    let s = s.trim_start();
    let mut end = 0;
    let b = s.as_bytes();
    if end < b.len() && matches!(b[end], b'+' | b'-') {
        end += 1;
    }
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    if end < b.len() && b[end] == b'.' {
        end += 1;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
    }
    s[..end].parse().unwrap_or(0.0)
}

fn settings() -> &'static Settings {
    static S: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();
    // (under FORK: a fork mid-initialization would leave the child waiting)
    crate::fork::once_excluding_fork(&S, || {
        let (vsize, nsize, max_vsize) = size_from_env();
        // (grow fraction, node and vector grow increment fractions)
        let mut grow_frac = 0.70;
        let (mut n_incr, mut v_incr) = (0.2, 0.2);
        // R: memory.c:init_gc_grow_settings
        if let Ok(arg) = robigo_inputs::var("R_GC_MEM_GROW") {
            match atof(&arg) as i32 {
                0 => (n_incr, v_incr) = (0.0, 0.0),
                2 => (n_incr, v_incr) = (0.3, 0.3),
                3 => {
                    (n_incr, v_incr) = (0.4, 0.4);
                    grow_frac = 0.5;
                }
                _ => {}
            }
        }
        if let Ok(arg) = robigo_inputs::var("R_GC_GROWFRAC") {
            let frac = atof(&arg);
            if (0.35..=0.75).contains(&frac) {
                grow_frac = frac;
            }
        }
        if let Ok(arg) = robigo_inputs::var("R_GC_GROWINCRFRAC") {
            let frac = atof(&arg);
            if (0.05..=0.80).contains(&frac) {
                (n_incr, v_incr) = (frac, frac);
            }
        }
        if let Ok(arg) = robigo_inputs::var("R_GC_NGROWINCRFRAC") {
            let frac = atof(&arg);
            if (0.05..=0.80).contains(&frac) {
                n_incr = frac;
            }
        }
        if let Ok(arg) = robigo_inputs::var("R_GC_VGROWINCRFRAC") {
            let frac = atof(&arg);
            if (0.05..=0.80).contains(&frac) {
                v_incr = frac;
            }
        }
        // R: startup.c:SetMaxSize (R_SetMaxVSize while vsfac is 1: a limit
        // below the initial heap is refused)
        let max_vsize = if max_vsize == usize::MAX || max_vsize >= vsize {
            max_vsize
        } else {
            eprintln!(
                "WARNING: too small maximum for v(ector heap)size '{max_vsize}' ignored, the current usage {}M is already larger",
                vsize as f64 / 1048576.0
            );
            usize::MAX
        };
        Settings { vsize, nsize, max_vsize, grow: (grow_frac, n_incr, v_incr) }
    })
}

/// The vector heap size in VECRECs, as InitMemory computes it from the
/// bytes: `R_VSize = (R_VSize + 1)/vsfac` in R_size_t, unsigned, so it
/// wraps as C does (`R_VSIZE=-1` reaches here as R_SIZE_T_MAX: Max_Vsize
/// is R_SIZE_T_MAX, so R_SizeFromEnv accepts it).
// R: memory.c:InitMemory
fn vsize_vecrecs(vsize: usize) -> usize {
    vsize.wrapping_add(1) / VSFAC
}

/// Optional initial heap sizes overriding the environment (`R_SetParams`'s
/// `vsize`, `nsize`, `max_vsize`, `max_nsize`; `None` keeps what
/// `R_SizeFromEnv` read from the environment).
///
/// Note the asymmetric GNU R units: `vsize` and `max_vsize` are in **bytes**,
/// while `nsize` and `max_nsize` are in **nodes** (cons cells), not bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapSizeOverrides {
    /// Initial vector heap size in bytes (`R_VSize`, `startup.c:SetSize`).
    /// `Some(usize::MAX)` leaves the environment/default value unchanged;
    /// values below `MIN_VSIZE` are clamped to `MIN_VSIZE`.
    pub vsize: Option<usize>,
    /// Initial node heap size in nodes (`R_NSize`), not bytes.
    /// `Some(usize::MAX)` leaves the environment/default value unchanged;
    /// values outside `MIN_NSIZE..=MAX_NSIZE` are clamped.
    pub nsize: Option<usize>,
    /// Vector heap limit in bytes (`R_MaxVSize`); `Some(usize::MAX)` lifts the limit.
    pub max_vsize: Option<usize>,
    /// Node heap limit in nodes (`R_MaxNSize`), not bytes; `Some(usize::MAX)`
    /// lifts the limit.
    pub max_nsize: Option<usize>,
}

impl HeapSizes {
    /// The sizing a heap image keeps (`crate::image`): the heap's sizes,
    /// its peaks and `AdjustHeapSize`'s statics, so that a loaded heap
    /// collects at the pace the written one would have.
    pub(crate) fn image_words(&self) -> [u64; 6] {
        [
            self.n_size as u64,
            self.v_size as u64,
            self.n_maxused as u64,
            self.v_maxused as u64,
            self.last_in_use as u64,
            self.adjust_count as i64 as u64,
        ]
    }

    /// Restore [`HeapSizes::image_words`] (the triggers are the caller's
    /// to recompute). A size is kept within this process's limits.
    pub(crate) fn set_image_words(&mut self, w: [u64; 6]) {
        let clamp = |v: u64, lo: usize, hi: usize| (v.min(usize::MAX as u64) as usize).clamp(lo, hi.max(lo));
        self.n_size = clamp(w[0], self.orig_n_size, self.max_n_size);
        self.v_size = clamp(w[1], self.orig_v_size, self.max_v_size);
        self.n_maxused = self.n_maxused.max(w[2].min(usize::MAX as u64) as usize);
        self.v_maxused = self.v_maxused.max(w[3].min(usize::MAX as u64) as usize);
        self.last_in_use = w[4].min(usize::MAX as u64) as usize;
        self.adjust_count = (w[5] as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    }
    // R: memory.c:InitMemory (R_VSize in VECRECs; the originals are the
    // floors) and the static defaults above init_gc_grow_settings
    pub fn new() -> HeapSizes {
        Self::with_overrides(HeapSizeOverrides::default())
    }

    /// As [`HeapSizes::new`], with explicit startup sizes from `R_SetParams`.
    ///
    /// Applies GNU R's `SetSize` / `SetMaxSize` bounds: `vsize` / `nsize`
    /// treat `usize::MAX` as unset and clamp to `[MIN_VSIZE, usize::MAX - 1]` /
    /// `[MIN_NSIZE, MAX_NSIZE]`; a `max_vsize` / `max_nsize` below the initial
    /// size warns to stderr and is ignored (leaving that limit unlimited, as
    /// `startup.c:SetMaxSize` does).
    // R: memory.c:InitMemory, startup.c:SetSize, SetMaxSize
    pub fn with_overrides(ov: HeapSizeOverrides) -> HeapSizes {
        let s = settings();
        let (grow_frac, n_incr, v_incr) = s.grow;
        // R: startup.c:SetSize (usize::MAX leaves the env/default value;
        // floor at MIN_VSIZE/MIN_NSIZE so vsize_vecrecs never wraps to 0)
        let vsize = match ov.vsize {
            Some(usize::MAX) | None => s.vsize,
            Some(v) => v.max(MIN_VSIZE),
        };
        let nsize = match ov.nsize {
            Some(usize::MAX) | None => s.nsize,
            Some(n) => n.clamp(MIN_NSIZE, MAX_NSIZE),
        };
        let max_vsize = ov.max_vsize.unwrap_or(s.max_vsize);
        let max_nsize = ov.max_nsize.unwrap_or(usize::MAX);
        let v_size = vsize_vecrecs(vsize);
        let max_v_size = if max_vsize == usize::MAX {
            usize::MAX
        } else if max_vsize >= vsize {
            vsize_vecrecs(max_vsize)
        } else {
            // R: startup.c:SetMaxSize
            eprintln!(
                "WARNING: too small maximum for v(ector heap)size '{max_vsize}' ignored, the current usage {}M is already larger",
                vsize as f64 / 1048576.0
            );
            usize::MAX
        };
        let max_n_size = if max_nsize == usize::MAX || max_nsize >= nsize {
            max_nsize
        } else {
            // R: startup.c:SetMaxSize
            eprintln!(
                "WARNING: too small maximum for language heap (n)size '{max_nsize}' ignored, the current usage '{nsize}' is already larger",
            );
            usize::MAX
        };
        HeapSizes {
            n_size: nsize,
            v_size,
            orig_n_size: nsize,
            orig_v_size: v_size,
            max_n_size,
            // R: memory.c:InitMemory (R_MaxVSize to VECRECs)
            max_v_size,
            nodes_in_use: 0,
            valloc: 0,
            n_maxused: 0,
            v_maxused: 0,
            n_trigger: nsize,
            v_trigger: v_size,
            last_in_use: 0,
            adjust_count: 1,
            min_free_frac: 0.2,
            n_grow_frac: grow_frac,
            n_shrink_frac: 0.30,
            v_grow_frac: grow_frac,
            v_shrink_frac: 0.30,
            n_grow_incr_frac: n_incr,
            n_shrink_incr_frac: 0.2,
            n_grow_incr_min: 40_000,
            n_shrink_incr_min: 0,
            v_grow_incr_frac: v_incr,
            v_shrink_incr_frac: 0.2,
            v_grow_incr_min: 80_000,
            v_shrink_incr_min: 0,
        }
    }

    // R: memory.c:VHEAP_FREE
    #[inline(always)]
    pub fn vheap_free(&self) -> usize {
        self.v_size.saturating_sub(self.valloc)
    }

    /// Is a collection due before allocating an object of `cells` VECRECs?
    // R: memory.c:NO_FREE_NODES, and allocVector3's `VHEAP_FREE() < alloc_size`
    #[inline(always)]
    pub fn due(&self, cells: usize) -> bool {
        self.nodes_in_use >= self.n_size || self.vheap_free() < cells
    }

    /// The poll-only allocator's fast test: must an object of `cells`
    /// VECRECs take the slow path? An object without vector data (`cells`
    /// 0, a constant for nodes) tests only the node count: `valloc` passes
    /// `v_trigger` only through an allocation with cells, which takes the
    /// slow path, and that sets the triggers to the limits (a collection is
    /// due) or refuses; when the triggers are 0, `n_trigger` sends every
    /// allocation there anyway.
    #[inline(always)]
    pub fn over_trigger(&self, cells: usize) -> bool {
        self.nodes_in_use >= self.n_trigger || (cells != 0 && self.valloc + cells > self.v_trigger)
    }

    /// Does one more node of `cells` VECRECs stay within the vector and
    /// node limits, counting everything allocated since the last
    /// collection?
    #[inline]
    pub fn within_limits(&self, cells: usize) -> bool {
        self.nodes_in_use < self.max_n_size && self.valloc.saturating_add(cells) <= self.max_v_size
    }

    /// `R_MinFreeFrac`: the minimum free fraction after a minor collection
    /// before escalating to a major collection (memory.c:RunGenCollect).
    #[inline]
    pub fn min_free_frac(&self) -> f64 {
        self.min_free_frac
    }

    /// `R_MinVFree`: the vector heap a collection keeps free, a fraction
    /// of its initial size.
    // R: memory.c:AdjustHeapSize (R_MinVFree)
    #[inline]
    fn min_v_free(&self) -> usize {
        (self.orig_v_size as f64 * self.min_free_frac) as usize
    }

    /// `R_MinNFree`: the nodes a collection keeps free.
    // R: memory.c:AdjustHeapSize (R_MinNFree)
    #[inline]
    fn min_n_free(&self) -> usize {
        (self.orig_n_size as f64 * self.min_free_frac) as usize
    }

    /// Could the collection GNU R makes before this request (its vector
    /// heap is short of `cells`) leave it short? `AdjustHeapSize` grows the
    /// vector heap to the need only while what is in use, the request and
    /// `R_MinVFree` stay below `R_MaxVSize`; `valloc`, garbage included,
    /// bounds what GNU R would have in use. Only near a vector limit: the
    /// caller then refuses the request, and the retry collects and decides
    /// as GNU R does (`Core::make_room`).
    // R: memory.c:allocVector3 (VHEAP_FREE() < size: R_gc_internal, then
    // mem_err_heap), AdjustHeapSize (VNeeded < R_MaxVSize)
    #[inline]
    pub fn short_after_collection(&self, cells: usize) -> bool {
        let min_v_free = self.min_v_free();
        self.vheap_free() < cells && self.valloc.saturating_add(cells).saturating_add(min_v_free) >= self.max_v_size
    }

    /// The vector trigger while a collection is due: the limit, or, with a
    /// limit set, the first point at which [`HeapSizes::short_after_collection`]
    /// can hold (past `v_size`, and within `R_MinVFree` of the limit), so
    /// that the slow path still sees those requests.
    #[inline]
    pub fn due_v_trigger(&self) -> usize {
        if self.max_v_size == usize::MAX {
            return usize::MAX;
        }
        let min_v_free = self.min_v_free();
        self.max_v_size.saturating_sub(min_v_free).saturating_sub(1).max(self.v_size).min(self.max_v_size)
    }

    /// Does an object of `cells` VECRECs stay within the vector limit,
    /// counting everything allocated since the last collection? (GNU R's
    /// postponed collection checks only this limit.)
    // R: memory.c:R_gc_internal, the `!R_GCEnabled` branch's mem_err_heap
    #[inline]
    pub fn within_vector_limit(&self, cells: usize) -> bool {
        self.valloc.saturating_add(cells) <= self.max_v_size
    }

    /// `R_GetMaxVSize()`: the vector heap limit in bytes, None if unlimited.
    // R: memory.c:R_GetMaxVSize
    pub fn max_vsize(&self) -> Option<usize> {
        (self.max_v_size != usize::MAX).then(|| self.max_v_size.saturating_mul(VSFAC))
    }

    /// `R_SetMaxVSize(bytes)` once the heap is initialized: refused (false)
    /// below the current vector heap size. None lifts the limit.
    // R: memory.c:R_SetMaxVSize (vsfac is sizeof(VECREC))
    pub fn set_max_vsize(&mut self, bytes: Option<usize>) -> bool {
        let Some(size) = bytes.filter(|&b| b != usize::MAX) else {
            self.max_v_size = usize::MAX;
            return true;
        };
        if size / VSFAC >= self.v_size {
            self.max_v_size = size.wrapping_add(1) / VSFAC;
            return true;
        }
        false
    }

    /// `R_GetMaxNSize()`: the node limit, None if unlimited.
    // R: memory.c:R_GetMaxNSize
    pub fn max_nsize(&self) -> Option<usize> {
        (self.max_n_size != usize::MAX).then_some(self.max_n_size)
    }

    /// `R_SetMaxNSize(n)`: refused (false) below the current node heap
    /// size. None lifts the limit.
    // R: memory.c:R_SetMaxNSize
    pub fn set_max_nsize(&mut self, n: Option<usize>) -> bool {
        let size = n.unwrap_or(usize::MAX);
        if size >= self.n_size {
            self.max_n_size = size;
            return true;
        }
        false
    }

    /// Move the heap sizes towards their target occupancy after a full
    /// collection that left `nodes_in_use` and `valloc`.
    // R: memory.c:AdjustHeapSize
    pub fn adjust(&mut self, size_needed: usize) {
        let min_n_free = self.min_n_free();
        let min_v_free = self.min_v_free();
        let n_needed = self.nodes_in_use + min_n_free;
        let v_needed = self.valloc + size_needed + min_v_free;
        let node_occup = n_needed as f64 / self.n_size as f64;
        let vect_occup = v_needed as f64 / self.v_size as f64;

        if node_occup > self.n_grow_frac {
            let mut change = (self.n_grow_incr_min as f64 + self.n_grow_incr_frac * self.n_size as f64) as usize;
            // for early adjustments grow more aggressively
            if self.adjust_count < 50 {
                self.adjust_count += 1;
                // estimate next in-use count by assuming linear growth
                // (C's unsigned difference wraps when the count fell, and
                // converting the quotient is then undefined: no growth is
                // assumed instead)
                let next_in_use = self.nodes_in_use + self.nodes_in_use.saturating_sub(self.last_in_use);
                self.last_in_use = self.nodes_in_use;
                // try to achieve an occupancy rate of R_NGrowFrac
                let next_n_size = (next_in_use as f64 / self.n_grow_frac) as usize;
                if next_n_size > self.n_size + change {
                    change = next_n_size - self.n_size;
                }
            }
            if self.max_n_size >= self.n_size + change {
                self.n_size += change;
            }
        } else if node_occup < self.n_shrink_frac {
            self.n_size -= (self.n_shrink_incr_min as f64 + self.n_shrink_incr_frac * self.n_size as f64) as usize;
            if self.n_size < n_needed {
                self.n_size = n_needed.min(self.max_n_size);
            }
            if self.n_size < self.orig_n_size {
                self.n_size = self.orig_n_size;
            }
        }

        if vect_occup > 1.0 && v_needed < self.max_v_size {
            self.v_size = v_needed;
        }
        if vect_occup > self.v_grow_frac {
            let change = (self.v_grow_incr_min as f64 + self.v_grow_incr_frac * self.v_size as f64) as usize;
            if self.max_v_size - self.v_size >= change {
                self.v_size += change;
            }
        } else if vect_occup < self.v_shrink_frac {
            self.v_size -= (self.v_shrink_incr_min as f64 + self.v_shrink_incr_frac * self.v_size as f64) as usize;
            if self.v_size < v_needed {
                self.v_size = v_needed;
            }
            if self.v_size < self.orig_v_size {
                self.v_size = self.orig_v_size;
            }
        }
    }
}

impl Default for HeapSizes {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A heap image's six sizing words restore in order (a swapped pair
    /// would land in another field), and an out-of-range adjust count is
    /// clamped, not truncated.
    #[test]
    fn image_words_round_trip() {
        let mut a = HeapSizes::new();
        a.n_size = a.orig_n_size + 11;
        a.v_size = a.orig_v_size + 13;
        a.n_maxused = 1001;
        a.v_maxused = 2003;
        a.last_in_use = 3005;
        a.adjust_count = -7;
        let mut b = HeapSizes::new();
        b.set_image_words(a.image_words());
        assert_eq!(b.image_words(), a.image_words());
        let mut w = a.image_words();
        w[5] = (i32::MAX as i64 + 5) as u64;
        b.set_image_words(w);
        assert_eq!(b.adjust_count, i32::MAX);
        w[5] = (i32::MIN as i64 - 5) as u64;
        b.set_image_words(w);
        assert_eq!(b.adjust_count, i32::MIN);
    }

    #[test]
    fn payload_cells_is_vec_cells() {
        for (t, esz) in [(LGLSXP, 4), (INTSXP, 4), (REALSXP, 8), (CPLXSXP, 16), (STRSXP, 8), (VECSXP, 8), (RAWSXP, 1)] {
            for n in 0..=1024 {
                assert_eq!(payload_cells(n * esz), vec_cells(t, n), "type {t}, length {n}");
            }
        }
    }

    #[test]
    fn vector_cells_follow_allocvector3() {
        // scalars and empty vectors: one VECREC (class 1)
        assert_eq!(vec_cells(REALSXP, 1), 1);
        assert_eq!(vec_cells(INTSXP, 0), 1);
        assert_eq!(vec_cells(STRSXP, 0), 1);
        // small classes round up: 3 ints = 12 bytes = 2 VECRECs
        assert_eq!(vec_cells(INTSXP, 3), 2);
        assert_eq!(vec_cells(REALSXP, 3), 4);
        assert_eq!(vec_cells(REALSXP, 9), 16);
        // large vectors: their exact size
        assert_eq!(vec_cells(REALSXP, 17), 17);
        assert_eq!(vec_cells(RAWSXP, 1000), 125);
        // a CHARSXP has its NUL
        assert_eq!(vec_cells(CHARSXP, 8), 2);
        // nodes have no vector data
        assert_eq!(vec_cells(LISTSXP, 1), 0);
        assert_eq!(vec_cells(CLOSXP, 0), 0);
    }

    #[test]
    fn vsize_arithmetic_wraps_as_r_size_t_does() {
        // R_VSIZE=-1: strtol gives -1, cast to R_size_t
        assert_eq!(decode2long("-1"), Ok(usize::MAX));
        assert_eq!(vsize_vecrecs(usize::MAX), 0);
        assert_eq!(vsize_vecrecs(R_VSIZE), (R_VSIZE + 1) / VSFAC);
    }

    #[test]
    fn decode2long_reads_suffixes() {
        assert_eq!(decode2long("1000"), Ok(1000));
        assert_eq!(decode2long("64M"), Ok(64 << 20));
        assert_eq!(decode2long("2G"), Ok(2 << 30));
        assert_eq!(decode2long("3K"), Ok(3072));
        assert_eq!(decode2long("3k"), Ok(3000));
        assert_eq!(decode2long("3x"), Err(-1));
    }

    #[test]
    fn heap_grows_after_a_full_heap_and_shrinks_back_to_the_floor() {
        let mut h = HeapSizes::new();
        let n0 = h.n_size;
        h.nodes_in_use = n0;
        h.adjust(0);
        assert!(h.n_size > n0);
        h.nodes_in_use = 0;
        for _ in 0..100 {
            h.adjust(0);
        }
        assert_eq!(h.n_size, n0);
        // a vector larger than the heap makes room for itself
        let v0 = h.v_size;
        h.adjust(2 * v0);
        assert!(h.vheap_free() >= 2 * v0);
    }

    #[test]
    fn overrides_clamp_bounds_and_handle_usize_max() {
        // usize::MAX for vsize/nsize leaves env/default intact (never wraps to 0)
        let def = HeapSizes::new();
        let max_ov = HeapSizes::with_overrides(HeapSizeOverrides {
            vsize: Some(usize::MAX),
            nsize: Some(usize::MAX),
            max_vsize: Some(usize::MAX),
            max_nsize: Some(usize::MAX),
        });
        assert_eq!(max_ov.v_size, def.v_size);
        assert_eq!(max_ov.n_size, def.n_size);
        assert_eq!(max_ov.max_vsize(), None);
        assert_eq!(max_ov.max_nsize(), None);

        // tiny values clamp up to MIN_VSIZE / MIN_NSIZE; huge nsize clamps to MAX_NSIZE
        let clamped = HeapSizes::with_overrides(HeapSizeOverrides {
            vsize: Some(0),
            nsize: Some(1),
            max_vsize: Some(16 * 1024 * 1024),
            max_nsize: Some(100_000),
        });
        assert_eq!(clamped.v_size, vsize_vecrecs(MIN_VSIZE));
        assert_eq!(clamped.n_size, MIN_NSIZE);
        assert_eq!(clamped.max_vsize(), Some(vsize_vecrecs(16 * 1024 * 1024) * VSFAC));
        assert_eq!(clamped.max_nsize(), Some(100_000));

        // maximum below initial size falls back to unlimited
        let too_small_max = HeapSizes::with_overrides(HeapSizeOverrides {
            vsize: Some(80 * 1024 * 1024),
            nsize: Some(400_000),
            max_vsize: Some(1024),
            max_nsize: Some(10),
        });
        assert_eq!(too_small_max.max_vsize(), None);
        assert_eq!(too_small_max.max_nsize(), None);
    }
}
