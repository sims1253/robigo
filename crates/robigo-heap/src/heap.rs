//! The block allocator of the mark-region heap, from the memory bake-off
//! (`experiments/memory/mm-heap`, `docs/ledger/memory.md`).
//!
//! 64 KiB, 64 KiB-aligned blocks; granules of `layout::GRANULE` (16) bytes;
//! size classes (multiples of 16 up to 256, then multiples of 64 up to 2048); objects larger than
//! 2048 bytes get a dedicated ("large") chunk. Free objects are linked
//! through their link word (`layout::header::OFF_LINK`), so a freed object
//! keeps a valid type byte, which the RC variant's stale-purple validation reads.
//!
//! The collector (marking, conservative scanning, sweeping) is in
//! `gc.rs`.
use crate::gc::BuildFx;
use crate::layout::{GRANULE, header};
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::collections::HashMap;

pub const BLOCK: usize = 65536;
/// The block header: 64 bytes of fields, the start bitmap and the mark
/// bitmap (marks live here, not in object headers, so a collection in a
/// forked child does not dirty the parent's object pages: docs/core.md §10).
pub const DATA_OFF: usize = 1072;
pub const BLOCK_GRANULES: u32 = ((BLOCK - DATA_OFF) / GRANULE) as u32; // 4029
pub const START_WORDS: usize = (BLOCK_GRANULES as usize).div_ceil(64); // 63
pub const CHUNK_BLOCKS: usize = 16;
pub const CHUNK_BYTES: usize = BLOCK * CHUNK_BLOCKS;
pub const MAX_SMALL: usize = 2048;
pub const MAX_MEDIUM: usize = 64464;

pub const CLASS_NONE: u8 = 255; // block not yet assigned to a size class
pub const OWNER_NONE: u8 = 0; // current allocation source of its class
pub const OWNER_LIST: u8 = 1; // in the class's block list (has free space)
pub const OWNER_EMPTY: u8 = 2; // in the heap-wide empty pool (pristine)

/// Small classes: 16, 32, ..., 256, 320, 384, ..., 2048. Medium classes
/// (council item 13): the largest 16-byte multiple of (block data)/k for
/// k = 31 .. 1, so k objects tile a block; objects up to 64464 bytes
/// share blocks instead of taking a 64 KiB chunk each.
pub const SIZES: [usize; 75] = [
    16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 320, 384, 448, 512, 576, 640, 704, 768,
    832, 896, 960, 1024, 1088, 1152, 1216, 1280, 1344, 1408, 1472, 1536, 1600, 1664, 1728, 1792, 1856, 1920, 1984,
    2048, 2064, 2144, 2208, 2288, 2384, 2464, 2576, 2672, 2800, 2928, 3056, 3216, 3392, 3568, 3792, 4016, 4288, 4592,
    4944, 5360, 5856, 6432, 7152, 8048, 9200, 10736, 12880, 16112, 21488, 32224, 64464,
];

const FIRST_MEDIUM: usize = 44;

#[inline]
pub fn class_index(size: usize) -> usize {
    debug_assert!((1..=MAX_MEDIUM).contains(&size));
    if size <= 256 {
        ((size + 15) >> 4) - 1
    } else if size <= MAX_SMALL {
        16 + ((size - 257) >> 6)
    } else {
        FIRST_MEDIUM + SIZES[FIRST_MEDIUM..].partition_point(|&c| c < size)
    }
}

/// The header of a block: its first `DATA_OFF` bytes, and only those. The
/// objects that follow are reached through raw pointers ([`Block::data_ptr`]),
/// so a `&mut Block` does not claim memory that live objects and `SEXP`s held
/// by C point into. That is also why it has no `align(BLOCK)`, which would
/// round its size up to the whole block: blocks are aligned by their chunk's
/// `Layout`.
#[repr(C)]
pub struct Block {
    pub magic: u64,
    pub class: u8,
    pub owner: u8,
    /// Bit 0 (`FLAG_STICKY_LISTED`): ever been on a class block list; guards
    /// chunk deallocation (a stale list entry must never point at returned
    /// memory). Bit 1 (`FLAG_YOUNG_TRACKED`): currently queued in
    /// `Heap::young_blocks` for the next minor sweep.
    pub sticky_listed: u8,
    /// 1: a boot block ([`Heap::mark_boot_blocks`]), until the lazy freeze
    /// ends the boundary: its objects below [`Block::boot_bump`] are boot
    /// objects. Large chunks do not use it (their +8 word is the mark
    /// epoch): the core keeps their bases instead.
    pub boot: u8,
    pub live_objects: u32,
    pub bump_next: u32, // next granule to carve (data-relative)
    pub granules: u32,
    pub freelist: *mut u8,
    /// (a 32-bit target: the high half of the pointer above, so that
    /// every offset is the 64-bit one; written zero, never read)
    #[cfg(target_pointer_width = "32")]
    pub freelist_hi: u32,
    pub chunk_base: *mut u8,
    /// (a 32-bit target: the high half of the pointer above, so that
    /// every offset is the 64-bit one; written zero, never read)
    #[cfg(target_pointer_width = "32")]
    pub chunk_base_hi: u32,
    /// objects in this block the last mark phase found live (immortal
    /// included). The sweeper compares it with `live_objects`: equal means
    /// nothing died here and the block's bitmap need not be walked at all.
    /// Reset to 0 by the sweep that reads it. Large chunks use the same
    /// pseudo-header word harmlessly (the sweeper never reads it there).
    pub marked: u32,
    /// objects in this block that never die (set once, when the manager
    /// flags the object immortal — before it can be shared). The sweeper
    /// adds this to `marked`: immortals need no marking at all, and a
    /// block skips its bitmap walk when mortals marked + immortals equals
    /// `live_objects`. Counting them structurally (instead of marking
    /// them) is what keeps the count exact: the same immortal is reached
    /// from the intern tables, from traced references (cons tags, env
    /// bindings containing cached ints) and from the conservative stack
    /// scan, and each of those encounters must not count twice.
    pub immortals: u32,
    /// the heap's remembered set ([`Remembered`]), at [`REMEMBERED_OFF`]
    /// in every block and large chunk: the store barrier's slow path
    /// finds it from the object's address alone
    pub remembered: *mut Remembered,
    /// (a 32-bit target: the high half of the pointer above, so that
    /// every offset is the 64-bit one; written zero, never read)
    #[cfg(target_pointer_width = "32")]
    pub remembered_hi: u32,
    /// A boot block's `bump_next` at the boundary: an object at a granule
    /// below it was allocated before the boundary (the free list is set
    /// aside meanwhile, so a later one is carved above it).
    pub boot_bump: u32,
    /// The vector cells (`heapsize::object_cells`, GNU R's VECREC units)
    /// charged to the vector heap's use (`valloc`) for the objects in this
    /// block and not yet given back: added by the allocation of each (the
    /// heap's slot paths take them), and settled by the sweep once per
    /// walked block (`Core::sweep`), from whichever side is smaller: the
    /// dead objects' cells, or this less the survivors'.
    ///
    /// **The invariant it rests on:** a live object's `object_cells` is its
    /// charge. A change in place that may alter it goes through
    /// [`crate::gc::Core::recharge`], which moves the charge with it: the
    /// frame quarantine's poisoned frames (rtcore's `recycle.rs`) and
    /// unserialize's levels (`Cx::set_levels`). Every other change robigo-rt
    /// makes keeps it: a vector shortened in place is GROWABLE with its
    /// capacity as truelength (rtcore's `fresh.rs`) and grows only within it
    /// (`edit.rs`); a hashed table's truelength never exceeds its length;
    /// `set_typ` retypes nodes. robigo-rtapi exports none of the C API's
    /// SETLENGTH, SET_TRUELENGTH, SET_GROWABLE_BIT or SET_TYPEOF: one that
    /// does goes through `recharge` too. Debug builds check the invariant
    /// at each walked block (`Core::sweep`).
    pub cells: u32,
    pub starts: [u64; START_WORDS],
    /// one bit per granule: the object starting here was marked by the
    /// current collection (cleared by the sweep that reads it).
    pub marks: [u64; START_WORDS],
}

// the sweeper and the conservative resolver index `starts` and the data
// through these offsets; `marked` must not push them around
const _: () = assert!(std::mem::offset_of!(Block, starts) == 64);
const _: () = assert!(std::mem::offset_of!(Block, marks) == 64 + 8 * START_WORDS);
const _: () = assert!(std::mem::size_of::<Block>() == DATA_OFF);
const _: () = assert!(std::mem::offset_of!(Block, marked) == 40);
const _: () = assert!(std::mem::offset_of!(Block, immortals) == 44);
const _: () = assert!(std::mem::offset_of!(Block, remembered) == REMEMBERED_OFF);

/// Where a block's or a large chunk's header keeps its heap's remembered
/// set: the object's address rounded down to [`BLOCK`], plus this.
pub const REMEMBERED_OFF: usize = 48;

/// Where a large chunk's header keeps its object's charge to the vector
/// heap's use (a `u64`): a block's `boot_bump` and `cells` there, which a
/// large chunk does not use.
pub const LARGE_CELLS_OFF: usize = 56;
const _: () = assert!(std::mem::offset_of!(Block, boot_bump) == LARGE_CELLS_OFF);
const _: () = assert!(std::mem::offset_of!(Block, cells) == LARGE_CELLS_OFF + 4);

/// # Safety
/// `base` is a large chunk's base.
pub unsafe fn large_cells(base: usize) -> *mut u64 {
    (base + LARGE_CELLS_OFF) as *mut u64
}

/// The objects a store made the collector trace on every collection (the
/// store barrier's log): today the immortal objects something was stored
/// into. A heap has one, in its own allocation, so that the barrier can
/// append to it without a reference to the `Core` (which the API's callers
/// own): the slow path finds it through the block header. Its second word
/// holds the boot heap's freeze's two notes ([`Remembered::DIRTY`],
/// [`Remembered::PATH_WRITTEN`]), which the frozen-reachability pass reads
/// at the next collection (`gc/freeze.rs`). Its third, the pinned
/// lazy-load frames (the embedder's, given at the boot boundary:
/// `Core::freeze_boundary`), each with the number of frozen promises whose
/// PRENV it is: a frozen promise's PRENV cleared over one of them needs no
/// note until the last (`gc::store_slow`). Its fourth, the late freeze's
/// queue ([`LateQueue`]). Its fifth, the generational collector's dirty-old
/// log: mortal old objects written since the last collection.
pub struct Remembered(
    pub std::cell::UnsafeCell<Vec<crate::Sexp>>,
    pub std::cell::Cell<u8>,
    pub std::cell::UnsafeCell<Vec<(crate::Sexp, u32)>>,
    pub LateQueue,
    pub std::cell::UnsafeCell<Vec<crate::Sexp>>,
);

/// The late freeze's queue (`gc/freeze.rs`, `Core::freeze_late`): the
/// frozen promises an object was stored into as their value since the last
/// collection, the candidates whose value may freeze at the next one. The
/// store barrier's slow path appends (`gc::store_slow`), so it lives with
/// the log, reached through the block header. Untraced, and drained at
/// every collection: a queued promise was frozen when queued, and a frozen
/// object never moves; a thaw happens only in a collection's pass step,
/// before the late step reads the queue and before marking, moving and
/// sweeping. So every queued promise is live when the late step
/// dereferences it to re-read its flags, tag and value. (The fetched list,
/// `LateFreeze::fetched`, is only compared against: its values are never
/// read.)
#[derive(Default)]
pub struct LateQueue {
    pub on: std::cell::Cell<bool>,
    pub list: std::cell::UnsafeCell<Vec<crate::Sexp>>,
    pub pushes: std::cell::Cell<u64>,
    pub drops: std::cell::Cell<u64>,
}

impl LateQueue {
    /// The queue's length past which a push is dropped (a dropped push
    /// loses only a promotion, and is counted).
    pub const MAX: usize = 4096;
}

impl Remembered {
    /// An edge into a frozen object left the frozen graph (a frozen value
    /// overwritten in a frozen object or a freeze root, or an object queued
    /// to unfreeze): the next collection runs the frozen-reachability pass.
    pub const DIRTY: u8 = 1;
    /// An environment's ENCLOS was written: the next collection compares the
    /// search path's frozen members with its last snapshot.
    pub const PATH_WRITTEN: u8 = 2;

    #[inline]
    pub fn note(&self, note: u8) {
        self.1.set(self.1.get() | note);
    }
}

/// # Safety
/// `p` must point into an object of a live heap.
#[inline(always)]
pub unsafe fn remembered_of(p: *const u8) -> *mut Remembered {
    // SAFETY: the caller's contract: `p`'s block (or a large object's
    // chunk, the same rounding) has the pointer at REMEMBERED_OFF.
    unsafe { *(((p as usize & !(BLOCK - 1)) + REMEMBERED_OFF) as *const *mut Remembered) }
}

impl Block {
    pub const FLAG_STICKY_LISTED: u8 = 1;
    pub const FLAG_YOUNG_TRACKED: u8 = 2;

    #[inline(always)]
    pub fn is_sticky_listed(&self) -> bool {
        self.sticky_listed & Self::FLAG_STICKY_LISTED != 0
    }
    #[inline(always)]
    pub fn set_sticky_listed(&mut self, on: bool) {
        if on {
            self.sticky_listed |= Self::FLAG_STICKY_LISTED;
        } else {
            self.sticky_listed &= !Self::FLAG_STICKY_LISTED;
        }
    }
    #[inline(always)]
    pub fn is_young_tracked(&self) -> bool {
        self.sticky_listed & Self::FLAG_YOUNG_TRACKED != 0
    }
    #[inline(always)]
    pub fn set_young_tracked(&mut self, on: bool) {
        if on {
            self.sticky_listed |= Self::FLAG_YOUNG_TRACKED;
        } else {
            self.sticky_listed &= !Self::FLAG_YOUNG_TRACKED;
        }
    }

    #[inline(always)]
    pub fn data_ptr(b: *mut Block) -> *mut u8 {
        b.cast::<u8>().wrapping_add(DATA_OFF)
    }
    #[inline]
    pub fn start_set(&mut self, g: usize) {
        self.starts[g >> 6] |= 1u64 << (g & 63);
    }
    /// A free slot has no start bit: the sweep walks the start bits, and
    /// must not take a slot on the free list for an object to free.
    #[inline]
    #[allow(dead_code)]
    pub fn start_clear(&mut self, g: usize) {
        self.starts[g >> 6] &= !(1u64 << (g & 63));
    }
    #[inline]
    #[allow(dead_code)]
    pub fn start_test(&self, g: usize) -> bool {
        self.starts[g >> 6] & (1u64 << (g & 63)) != 0
    }
}

#[derive(Clone, Copy)]
pub struct Chunk {
    pub base: usize,
    pub end: usize,
    pub large: bool,
    pub claimed: u32,
    /// A chunk of a heap image's mapping (`crate::image`), not of the
    /// allocator: its blocks are all claimed (`claimed` is its block count,
    /// which may exceed [`CHUNK_BLOCKS`]), it never hands out a fresh block,
    /// and it is never given back to the allocator nor cached: a sweep that
    /// finds it dead drops it from the list, and the image's mapping owns
    /// the memory until the heap ends.
    pub image: bool,
}

impl Chunk {
    pub fn layout(&self) -> Layout {
        chunk_layout(self.end - self.base).expect("robigo: a chunk's size was a valid layout when it was allocated")
    }
}

/// The layout of a chunk of `total` bytes: block-aligned, as every block
/// header lookup (`p & !(BLOCK - 1)`) needs. None if no layout has that size.
fn chunk_layout(total: usize) -> Option<Layout> {
    Layout::from_size_align(total, BLOCK).ok()
}

pub struct ClassState {
    pub cur: *mut Block,
    pub blocks: Vec<*mut Block>,
}

pub struct Heap {
    pub chunks: Vec<Chunk>,
    pub classes: [ClassState; SIZES.len()],
    /// Empty small/medium blocks ready for reuse, paired with whether their
    /// data pages have already been advised with `MADV_DONTNEED`. Invariant:
    /// advised blocks form a prefix (`[true]* [false]*`), so hot blocks are
    /// popped first from the back and each cold block is advised at most once.
    pub empty_pool: Vec<(*mut Block, bool)>,
    pub min_addr: usize,
    pub max_addr: usize,
    pub reserved: usize,
    pub remembered: *mut Remembered,
    pub refuse_chunks: bool,
    pub young_blocks: Vec<*mut Block>,
    /// Live young large chunks as `(base, chunk_bytes)`.
    pub young_large: Vec<(usize, usize)>,
    /// Total chunk bytes currently tracked in `young_large`.
    pub young_large_bytes: usize,
    /// Total chunk bytes of live tenured (old / immortal / image) large chunks.
    pub tenured_large_bytes: usize,
    pub large_cache: HashMap<usize, Vec<Chunk>, BuildFx>,
    pub large_cache_bytes: usize,
    /// Base address of the sole small chunk (if any) that still has unclaimed
    /// blocks (`claimed < CHUNK_BLOCKS`), allowing `fresh_block` to avoid an
    /// O(chunks) linear scan.
    pub cur_small_chunk: Option<usize>,
}

pub const LARGE_CACHE_MAX_BYTES: usize = 8 << 20;
pub const LARGE_CACHE_MAX_CHUNK: usize = 2 << 20;
/// Best-effort LIFO suffix of empty small/medium blocks kept warm (unadvised)
/// in `empty_pool` (`1 MiB`). Subsequent pops or major-sweep `retain` passes
/// may leave previously advised blocks within the top `EMPTY_POOL_HOT_BLOCKS`
/// slots; they simply re-fault lazily when reused.
pub const EMPTY_POOL_HOT_BLOCKS: usize = 16;

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Heap {
    /// A dropped heap gives its chunks back: several isolates share a
    /// process (docs/g3.md L6), and one that ends must not keep its memory.
    /// External payloads (EXTDATA) are their owners': `Core`'s drop has run
    /// their release calls just before this (a `Heap` outside a `Core`
    /// runs none).
    fn drop(&mut self) {
        for c in self.chunks.drain(..).filter(|c| !c.image) {
            // SAFETY: `try_new_chunk` allocated each chunk with this layout,
            // and once its heap is gone no object in it is live, so nothing
            // may refer to it any more. (An image's chunks are its mapping's.)
            unsafe { dealloc(c.base as *mut u8, c.layout()) }
        }
        self.flush_large_cache();
    }
}

impl Heap {
    pub fn new() -> Heap {
        Heap {
            chunks: Vec::new(),
            classes: std::array::from_fn(|_| ClassState { cur: std::ptr::null_mut(), blocks: Vec::new() }),
            empty_pool: Vec::new(),
            min_addr: usize::MAX,
            max_addr: 0,
            reserved: 0,
            refuse_chunks: false,
            remembered: std::ptr::null_mut(),
            young_blocks: Vec::new(),
            young_large: Vec::new(),
            young_large_bytes: 0,
            tenured_large_bytes: 0,
            large_cache: HashMap::with_hasher(BuildFx::default()),
            large_cache_bytes: 0,
            cur_small_chunk: None,
        }
    }

    pub fn push_large_cache(&mut self, c: Chunk) {
        let total = c.end - c.base;
        self.large_cache.entry(total).or_default().push(c);
        self.large_cache_bytes += total;
    }

    fn pop_large_cache(&mut self, total: usize) -> Option<Chunk> {
        if self.large_cache_bytes == 0 {
            return None;
        }
        let bucket = self.large_cache.get_mut(&total)?;
        let c = bucket.pop()?;
        if bucket.is_empty() {
            self.large_cache.remove(&total);
        }
        self.large_cache_bytes -= total;
        Some(c)
    }

    pub fn flush_large_cache(&mut self) {
        if self.large_cache_bytes == 0 {
            return;
        }
        for (_, mut bucket) in self.large_cache.drain() {
            for c in bucket.drain(..) {
                // SAFETY: each cached chunk came from `try_new_chunk` and was
                // removed from `self.chunks`.
                unsafe { dealloc(c.base as *mut u8, c.layout()) }
            }
        }
        self.large_cache_bytes = 0;
    }

    /// Release physical pages for excess empty blocks beyond the best-effort
    /// LIFO warm suffix of [`EMPTY_POOL_HOT_BLOCKS`], advising each cold block
    /// once while keeping the entire `Block` header (`[0, header_end)`)
    /// untouched.
    pub fn advise_empty_pool(&mut self) {
        let len = self.empty_pool.len();
        if len <= EMPTY_POOL_HOT_BLOCKS {
            return;
        }
        let page = crate::os::page_size();
        if page == 0 || !page.is_power_of_two() {
            return;
        }
        let header_end = page.max(DATA_OFF.next_multiple_of(page));
        if header_end >= BLOCK {
            return;
        }
        let release_len = BLOCK - header_end;
        let cold_end = len - EMPTY_POOL_HOT_BLOCKS;
        for (b, advised) in self.empty_pool[..cold_end].iter_mut().rev() {
            if *advised {
                break;
            }
            // SAFETY: `*b` is a `BLOCK`-aligned empty block (`live_objects == 0`)
            // in a live chunk; `header_end` is a page multiple `>= DATA_OFF` and
            // `< BLOCK`, so `[b + header_end, b + BLOCK)` is page-aligned unused
            // data memory and the entire `Block` header stays intact.
            unsafe {
                crate::os::release_pages((*b).cast::<u8>().add(header_end), release_len);
            }
            *advised = true;
        }
    }

    #[cfg(debug_assertions)]
    pub fn debug_assert_large_accounting(&self) {
        let young_sum: usize = self.young_large.iter().map(|&(_, sz)| sz).sum();
        debug_assert_eq!(self.young_large_bytes, young_sum, "robigo: young_large_bytes mismatch");
        let total_large: usize = self.chunks.iter().filter(|c| c.large).map(|c| c.end - c.base).sum();
        debug_assert_eq!(
            self.young_large_bytes + self.tenured_large_bytes,
            total_large,
            "robigo: young_large_bytes + tenured_large_bytes != live large chunks"
        );
    }

    /// # Safety
    /// `b` must be an initialized block of this heap.
    #[inline]
    unsafe fn track_young_block(&mut self, b: *mut Block) {
        // SAFETY: the caller's contract: `b` is an initialized block header.
        let bb = unsafe { &mut *b };
        if !bb.is_young_tracked() {
            bb.set_young_tracked(true);
            self.young_blocks.push(b);
        }
    }

    /// A new chunk, or None if the system has no memory for it (GNU R's
    /// "cannot allocate vector of size ..." for a large object, "memory
    /// exhausted" for a small one's page). Returns (base, index into
    /// `self.chunks`): the chunk list is sorted by address and mmap does
    /// not hand out monotonic addresses, so the new chunk is not
    /// necessarily the last one.
    fn try_new_chunk(&mut self, large: bool, min_payload: usize) -> Option<(*mut u8, usize)> {
        if self.refuse_chunks {
            return None;
        }
        let total = if large { min_payload.div_ceil(BLOCK).checked_mul(BLOCK)? } else { CHUNK_BYTES };
        if large && let Some(c) = self.pop_large_cache(total) {
            let base = c.base;
            let idx = self.chunks.partition_point(|ch| ch.base < base);
            self.chunks.insert(idx, c);
            self.min_addr = self.min_addr.min(base);
            self.max_addr = self.max_addr.max(c.end);
            self.reserved += total;
            return Some((base as *mut u8, idx));
        }
        let layout = chunk_layout(total)?;
        // SAFETY: `total` is not zero: a block, or a positive number of them
        // (`min_payload` includes the header area).
        let base = unsafe { alloc(layout) };
        if base.is_null() {
            return None;
        }
        let base = base as usize;
        crate::os::assert_va48(base, total);
        let idx = self.chunks.partition_point(|c| c.base < base);
        self.chunks.insert(idx, Chunk { base, end: base + total, large, claimed: 0, image: false });
        if !large {
            for i in 0..CHUNK_BLOCKS {
                let b = (base + i * BLOCK) as *mut Block;
                // SAFETY: the chunk contains CHUNK_BLOCKS blocks, and writing
                // over its uninitialized memory drops nothing.
                unsafe {
                    std::ptr::write(
                        b,
                        Block {
                            magic: 0x524f4249474f4241,
                            class: CLASS_NONE,
                            owner: OWNER_NONE,
                            sticky_listed: 0,
                            boot: 0,
                            live_objects: 0,
                            bump_next: 0,
                            granules: BLOCK_GRANULES,
                            freelist: std::ptr::null_mut(),
                            #[cfg(target_pointer_width = "32")]
                            freelist_hi: 0,
                            chunk_base: base as *mut u8,
                            #[cfg(target_pointer_width = "32")]
                            chunk_base_hi: 0,
                            marked: 0,
                            immortals: 0,
                            remembered: self.remembered,
                            #[cfg(target_pointer_width = "32")]
                            remembered_hi: 0,
                            boot_bump: 0,
                            cells: 0,
                            starts: [0; START_WORDS],
                            marks: [0; START_WORDS],
                        },
                    );
                }
            }
        }
        self.min_addr = self.min_addr.min(base);
        self.max_addr = self.max_addr.max(base + total);
        self.reserved += total;
        Some((base as *mut u8, idx))
    }

    /// An unclaimed block, from a new chunk if every chunk is claimed;
    /// None if the system refuses the chunk.
    fn fresh_block(&mut self) -> Option<*mut Block> {
        if let Some(base) = self.cur_small_chunk {
            if let Ok(ci) = self.chunks.binary_search_by_key(&base, |c| c.base) {
                let c = &mut self.chunks[ci];
                debug_assert!(!c.large && !c.image && (c.claimed as usize) < CHUNK_BLOCKS);
                let b = (c.base + c.claimed as usize * BLOCK) as *mut Block;
                c.claimed += 1;
                if c.claimed as usize == CHUNK_BLOCKS {
                    self.cur_small_chunk = None;
                }
                return Some(b);
            }
            self.cur_small_chunk = None;
        }
        let (base, idx) = self.try_new_chunk(false, 0)?;
        self.chunks[idx].claimed = 1;
        if CHUNK_BLOCKS > 1 {
            self.cur_small_chunk = Some(base as usize);
        }
        Some(base as *mut Block)
    }

    /// `size` bytes for an object; null if the system refuses the chunk a
    /// small object needs (GNU R's refused page, `GetNewPage`). A refused
    /// large chunk aborts: large requests go through `try_alloc_large`.
    /// `cells` is the object's charge to the vector heap's use, counted in
    /// its block ([`Block::cells`]) or its large chunk ([`large_cells`]).
    #[inline(always)]
    pub fn alloc(&mut self, size: usize, cells: usize) -> *mut u8 {
        debug_assert!(size >= GRANULE);
        if size > MAX_MEDIUM {
            return self.alloc_large(size, cells);
        }
        match self.alloc_fast(size, cells) {
            Some(p) => p.as_ptr(),
            None => self.alloc_small(size, cells),
        }
    }

    /// [`Heap::alloc`] where a refusal cannot be answered (the debug
    /// mover's copies, during a collection): it aborts.
    pub fn alloc_or_abort(&mut self, size: usize, cells: usize) -> *mut u8 {
        let p = self.alloc(size, cells);
        if p.is_null() {
            handle_alloc_error(Layout::from_size_align(CHUNK_BYTES, BLOCK).unwrap());
        }
        p
    }

    #[inline(always)]
    pub fn alloc_fast(&mut self, size: usize, cells: usize) -> Option<std::ptr::NonNull<u8>> {
        debug_assert!((GRANULE..=MAX_MEDIUM).contains(&size));
        self.alloc_fast_class(class_index(size), cells)
    }

    /// [`Heap::alloc_fast`] for a slot of class `ci`, the [`class_index`]
    /// of its size, for a caller that has the class already (a wrong `ci`
    /// is the caller's bug).
    #[inline(always)]
    pub fn alloc_fast_class(&mut self, ci: usize, cells: usize) -> Option<std::ptr::NonNull<u8>> {
        let cs = &mut self.classes[ci];
        let cur = cs.cur;
        if !cur.is_null() {
            // SAFETY: `cur` is an initialized block of a live chunk (the
            // sweep that releases a chunk clears every `cur`), and nothing
            // else refers to its header during this call.
            let b = unsafe { &mut *cur };
            if let Some(p) = std::ptr::NonNull::new(b.freelist) {
                // SAFETY: free-list entries are free slots of this block,
                // whose link word contains the next link.
                b.freelist = unsafe { *(p.as_ptr().add(header::OFF_LINK) as *mut *mut u8) };
                b.start_set((p.as_ptr() as usize - Block::data_ptr(cur) as usize) / GRANULE);
                b.live_objects += 1;
                b.cells += cells as u32;
                return Some(p);
            }
            let g = (SIZES[ci] / GRANULE) as u32;
            if b.bump_next + g <= b.granules {
                // SAFETY: bump_next < granules, so this is in the data area
                // of the block, which `cur` (not null) points at.
                let p = unsafe {
                    std::ptr::NonNull::new_unchecked(cur).cast::<u8>().add(DATA_OFF + b.bump_next as usize * GRANULE)
                };
                b.start_set(b.bump_next as usize);
                b.bump_next += g;
                b.live_objects += 1;
                b.cells += cells as u32;
                return Some(p);
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn alloc_small(&mut self, size: usize, cells: usize) -> *mut u8 {
        let ci = class_index(size);
        // every slot of a class is carved at the class size: free-list
        // slots are reused for any request of the class, so a slot cut
        // to the request's size would be overrun by a larger request
        // (classes above 256 bytes span four 16-byte sizes)
        let g = (SIZES[ci] / GRANULE) as u32;
        loop {
            let cs = &mut self.classes[ci];
            let cur = cs.cur;
            if !cur.is_null() {
                // SAFETY: as in `alloc`.
                let b = unsafe { &mut *cur };
                if !b.freelist.is_null() {
                    let p = b.freelist;
                    // SAFETY: as in `alloc`.
                    b.freelist = unsafe { *(p.add(header::OFF_LINK) as *mut *mut u8) };
                    // the sweeper rebuilds start bits from survivors only,
                    // so a slot recycled from the free list needs its bit
                    // back or the next sweep cannot see (nor free, nor
                    // resolve) the new object
                    b.start_set((p as usize - Block::data_ptr(cur) as usize) / GRANULE);
                    b.live_objects += 1;
                    b.cells += cells as u32;
                    return p;
                }
                if b.bump_next + g <= b.granules {
                    // SAFETY: as in `alloc`.
                    let p = unsafe { Block::data_ptr(cur).add(b.bump_next as usize * GRANULE) };
                    b.start_set(b.bump_next as usize);
                    b.bump_next += g;
                    b.live_objects += 1;
                    b.cells += cells as u32;
                    return p;
                }
                cs.cur = std::ptr::null_mut();
            }
            // advance to a block with free space
            let mut found = std::ptr::null_mut();
            while let Some(b) = cs.blocks.pop() {
                // SAFETY: a sweep drops a chunk's list entries when it
                // releases the chunk, so an entry is a block in live memory,
                // and no other reference to a block header is held here.
                let bb = unsafe { &mut *b };
                if bb.owner == OWNER_LIST && bb.class as usize == ci {
                    bb.owner = OWNER_NONE;
                    found = b;
                    break;
                }
            }
            if !found.is_null() {
                cs.cur = found;
                // SAFETY: `found` is an initialized block popped from `cs.blocks`.
                unsafe { self.track_young_block(found) };
                continue;
            }
            if let Some((b, _advised)) = self.empty_pool.pop() {
                // SAFETY: as for the class lists, and a pooled block has no
                // objects.
                let bb = unsafe { &mut *b };
                bb.owner = OWNER_NONE;
                bb.class = ci as u8;
                cs.cur = b;
                // SAFETY: `b` is an initialized block from `empty_pool`.
                unsafe { self.track_young_block(b) };
                continue;
            }
            let Some(b) = self.fresh_block() else {
                return std::ptr::null_mut();
            };
            // SAFETY: `fresh_block` returns an initialized, unclaimed block.
            unsafe {
                (*b).class = ci as u8;
                self.track_young_block(b);
            }
            self.classes[ci].cur = b;
        }
    }

    /// The boot boundary (the lazy freeze, `gc/freeze.rs`): every block
    /// that holds objects becomes a boot block, its bump position recorded
    /// and its free list set aside until [`Heap::end_boot_blocks`]. An
    /// object allocated from now on is carved above that position or in
    /// another block, so the block and the position tell a boot object from
    /// a later one; the blocks stay in use (retiring them made each class
    /// start a fresh block: +5% of the interim loader's peak RSS at start).
    /// Returns the large chunks' bases, which have no block header to mark,
    /// and the free lists set aside. O(blocks), no object visited.
    pub fn mark_boot_blocks(&mut self) -> (Vec<usize>, Vec<(usize, usize)>) {
        let mut large = Vec::new();
        let mut lists = Vec::new();
        for c in &self.chunks {
            if c.large {
                large.push(c.base);
                continue;
            }
            for bi in 0..c.claimed as usize {
                let b = (c.base + bi * BLOCK) as *mut Block;
                // SAFETY: a claimed block of a live chunk: its header is
                // initialized, and no reference to it is held.
                let bb = unsafe { &mut *b };
                if bb.class != CLASS_NONE && bb.owner != OWNER_EMPTY {
                    bb.boot = 1;
                    bb.boot_bump = bb.bump_next;
                    if !bb.freelist.is_null() {
                        lists.push((b as usize, bb.freelist as usize));
                        bb.freelist = std::ptr::null_mut();
                    }
                }
            }
        }
        (large, lists)
    }

    /// End the boot boundary: the boot blocks are ordinary again, their free
    /// lists given back (after any slot freed meanwhile), before the sweep
    /// that follows adds to them.
    pub fn end_boot_blocks(&mut self, lists: &[(usize, usize)]) {
        for c in &self.chunks {
            if c.large {
                continue;
            }
            for bi in 0..c.claimed as usize {
                let b = (c.base + bi * BLOCK) as *mut Block;
                // SAFETY: as in `mark_boot_blocks`.
                unsafe { (*b).boot = 0 };
            }
        }
        for &(b, head) in lists {
            let b = b as *mut Block;
            // SAFETY: a block `mark_boot_blocks` found, of a chunk no sweep
            // has released since (the boundary ends before the first sweep);
            // its free-list entries are free slots whose link words hold the
            // next link.
            unsafe {
                let mut tail = &raw mut (*b).freelist;
                while !(*tail).is_null() {
                    tail = (*tail).add(header::OFF_LINK) as *mut *mut u8;
                }
                crate::put_ptr_word(tail.cast(), head as *mut u8);
            }
        }
    }

    fn alloc_large(&mut self, size: usize, cells: usize) -> *mut u8 {
        self.try_alloc_large(size, cells).unwrap_or_else(|| handle_alloc_error(Layout::new::<u8>()))
    }

    pub fn try_alloc_large(&mut self, size: usize, cells: usize) -> Option<*mut u8> {
        self.try_alloc_large_with_gen(size, cells, true)
    }

    /// Allocate a large chunk directly in the tenured large generation (for
    /// moving-GC evacuations during a major collection, where `young_large`
    /// has already been cleared).
    pub fn try_alloc_large_tenured(&mut self, size: usize, cells: usize) -> Option<*mut u8> {
        self.try_alloc_large_with_gen(size, cells, false)
    }

    fn try_alloc_large_with_gen(&mut self, size: usize, cells: usize, young: bool) -> Option<*mut u8> {
        // object header + payload live after a pseudo block header area
        let total_payload = size.checked_add(DATA_OFF)?;
        let (base, idx) = self.try_new_chunk(true, total_payload)?;
        let total = self.chunks[idx].end - self.chunks[idx].base;
        let base = base as usize;
        // a large chunk has no block header: clear the magic word so
        // per-block bookkeeping never mistakes it for one, and the object's
        // mark word (an epoch; epochs start at 1), as the allocator's memory
        // is not zeroed and a stale epoch would read as already marked
        // SAFETY: a chunk is at least a block long, and aligned for u64.
        unsafe {
            *(base as *mut u64) = 0;
            *(base as *mut u64).add(1) = 0;
            // +16: generational age for large chunks (0 = fresh, 1 = survived 1 minor GC, 2 = tenured).
            *(base as *mut u64).add(2) = if young { 0 } else { 2 };
            crate::put_ptr_word((base + REMEMBERED_OFF) as *mut u8, self.remembered.cast());
            *((base + LARGE_CELLS_OFF) as *mut u64) = cells as u64;
        }
        if young {
            self.young_large.push((base, total));
            self.young_large_bytes += total;
        } else {
            self.tenured_large_bytes += total;
        }
        Some((base + DATA_OFF) as *mut u8)
    }

    /// Immediate free of a small object (the heap's own tests: it gives
    /// back no cells, [`Block::cells`]).
    ///
    /// # Safety
    /// `p` must be a live small object of this heap, freed once, with no
    /// reference to it left: it goes straight on the free list.
    #[cfg(test)]
    pub unsafe fn free_small(&mut self, p: *mut u8) {
        let b = (p as usize & !(BLOCK - 1)) as *mut Block;
        // SAFETY: the caller's contract: `p` is in a block with a class.
        let ci = unsafe { (*b).class as usize };
        debug_assert!(ci < SIZES.len());
        // a slot freed into a boot block before the lazy freeze would be
        // reused below its boot position and read as a boot object
        // SAFETY: as above.
        debug_assert_eq!(unsafe { (*b).boot }, 0, "robigo: an immediate free inside the boot boundary");
        // SAFETY: as above, and the slot at `p` is no longer an object, so
        // its link word is ours to write.
        unsafe {
            crate::put_ptr_word(p.add(header::OFF_LINK), (*b).freelist);
            (*b).freelist = p;
            (*b).start_clear((p as usize - Block::data_ptr(b) as usize) / GRANULE);
            (*b).live_objects -= 1;
            if (*b).owner == OWNER_NONE && self.classes[ci].cur != b {
                (*b).owner = OWNER_LIST;
                (*b).set_sticky_listed(true);
                self.classes[ci].blocks.push(b);
            }
        }
    }

    #[inline]
    pub fn chunk_of(&self, w: usize) -> Option<&Chunk> {
        if w < self.min_addr || w >= self.max_addr {
            return None;
        }
        let idx = self.chunks.partition_point(|c| c.base <= w) - 1;
        let c = &self.chunks[idx];
        if w < c.end { Some(c) } else { None }
    }

    /// Resolve a possibly-interior pointer to the start of the object it
    /// points into (conservative stack scanning). Bit-scan down from the
    /// pointed-to granule instead of walking granule by granule: a stack
    /// word that merely lands inside the heap range (a double, a tag)
    /// must not cost a thousand-iteration walk.
    pub fn resolve(&self, w: usize) -> Option<*mut u8> {
        let c = self.chunk_of(w)?;
        if c.large {
            let obj = c.base + DATA_OFF;
            return if w >= obj { Some(obj as *mut u8) } else { None };
        }
        let baddr = w & !(BLOCK - 1);
        if baddr < c.base {
            return None;
        }
        let b = baddr as *mut Block;
        // SAFETY: `chunk_of` found `w` in a small chunk and `baddr` is inside
        // it, and a small chunk initializes every block header at creation,
        // claimed or not. `word` stays below START_WORDS: it starts at `g >> 6`
        // for a `g` under `granules`, and only goes down.
        unsafe {
            if (*b).live_objects == 0 {
                return None; // nothing allocated in this block
            }
            let data = Block::data_ptr(b) as usize;
            if w < data {
                return None;
            }
            let g = (w - data) / GRANULE;
            if g >= (*b).granules as usize {
                return None;
            }
            let mut word = g >> 6;
            loop {
                let bit = if word == g >> 6 { g & 63 } else { 63 };
                let m = (*b).starts[word] & if bit == 63 { u64::MAX } else { (1u64 << (bit + 1)) - 1 };
                if m != 0 {
                    let start = word * 64 + (63 - m.leading_zeros()) as usize;
                    let obj = data + start * GRANULE;
                    // a word past the object's slot points into free space
                    if w >= obj + SIZES[(*b).class as usize] {
                        return None;
                    }
                    return Some(obj as *mut u8);
                }
                if word == 0 {
                    return None;
                }
                word -= 1;
            }
        }
    }

    pub fn add_image_chunk(&mut self, c: Chunk) {
        debug_assert!(c.image && c.base.is_multiple_of(BLOCK) && c.end > c.base);
        let idx = self.chunks.partition_point(|ch| ch.base < c.base);
        let total = c.end - c.base;
        if c.large {
            self.tenured_large_bytes += total;
        }
        self.chunks.insert(idx, c);
        self.min_addr = self.min_addr.min(c.base);
        self.max_addr = self.max_addr.max(c.end);
        self.reserved += total;
    }

    #[inline]
    pub fn block_of(&self, p: *const u8) -> *mut Block {
        (p as usize & !(BLOCK - 1)) as *mut Block
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // thousands of heaps: too slow under Miri, which runs `bitmap_tests`
    #[cfg_attr(miri, ignore)]
    #[test]
    fn slots_are_class_sized_for_every_request_pair() {
        for ci in 0..SIZES.len() {
            let lo = if ci == 0 { GRANULE } else { SIZES[ci - 1] + 1 };
            let hi = SIZES[ci];
            // three neighbours must fit one block
            if (BLOCK - DATA_OFF) / hi < 3 {
                continue;
            }
            let sizes: Vec<usize> = if ci < FIRST_MEDIUM {
                (lo..=hi).step_by(8).chain([hi]).collect()
            } else {
                vec![lo, lo + 8, (lo + hi) / 2, hi - 8, hi]
            };
            for &a in &sizes {
                for &b in &sizes {
                    let mut h = Heap::new();
                    let p = h.alloc(a, 0);
                    let q = h.alloc(a, 0);
                    let r = h.alloc(a, 0);
                    // SAFETY: `q`, `r` and the reused slots have `a` or `b`
                    // bytes, the point of the test, and each slot is freed once.
                    unsafe {
                        std::ptr::write_bytes(q, 0xAB, a);
                        std::ptr::write_bytes(r, 0xCD, a);
                        h.free_small(p);
                        h.free_small(r);
                        // the most recently freed slot comes back first
                        let s = h.alloc(b, 0);
                        assert_eq!(s, r, "class {ci}: reuse");
                        std::ptr::write_bytes(s, 0xEF, b);
                        let s2 = h.alloc(b, 0);
                        assert_eq!(s2, p);
                        std::ptr::write_bytes(s2, 0x11, b);
                        let qs = std::slice::from_raw_parts(q, a);
                        assert!(qs.iter().all(|&x| x == 0xAB), "class {ci}: request {b} in a slot cut for {a} overran");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod medium_tests {
    use super::*;

    #[test]
    fn medium_classes_tile_blocks_and_index_correctly() {
        for ci in FIRST_MEDIUM..SIZES.len() {
            let c = SIZES[ci];
            assert_eq!(c % GRANULE, 0);
            assert!(c > SIZES[ci - 1]);
            assert_eq!(class_index(c), ci);
            assert_eq!(class_index(SIZES[ci - 1] + 1), ci);
        }
        assert_eq!(class_index(2049), FIRST_MEDIUM);
        assert_eq!(class_index(MAX_MEDIUM), SIZES.len() - 1);
        // a 1000-double vector (8032 bytes) shares a block with 7 others
        let mut h = Heap::new();
        let a = h.alloc(8032, 0);
        let b = h.alloc(8032, 0);
        assert_eq!(a as usize & !(BLOCK - 1), b as usize & !(BLOCK - 1));
        assert_eq!(h.reserved, CHUNK_BYTES);
    }
}

/// The block header's bitmaps and the size classes against the layout's
/// granule, small enough for Miri (the CI job runs them there).
#[cfg(test)]
mod bitmap_tests {
    use super::*;

    #[test]
    fn the_bitmaps_cover_every_granule() {
        assert!(START_WORDS * 64 >= BLOCK_GRANULES as usize);
        assert_eq!(DATA_OFF + BLOCK_GRANULES as usize * GRANULE, BLOCK - (BLOCK - DATA_OFF) % GRANULE);
        assert_eq!(DATA_OFF % GRANULE, 0);
        for &c in &SIZES {
            assert_eq!(c % GRANULE, 0, "class {c}");
        }
        // every request size maps to the smallest class that holds it
        for size in (1..=MAX_SMALL).step_by(7).chain([GRANULE, 256, 257, MAX_SMALL]) {
            let ci = class_index(size);
            assert!(SIZES[ci] >= size && (ci == 0 || SIZES[ci - 1] < size), "size {size}");
        }
    }

    #[test]
    fn start_bits_mark_objects_and_resolve_interior_words() {
        let mut h = Heap::new();
        let size = 3 * GRANULE;
        let objs: Vec<*mut u8> = (0..70).map(|_| h.alloc(size, 0)).collect();
        let b = h.block_of(objs[0]);
        for &p in &objs {
            assert_eq!(h.block_of(p), b, "one block");
            let g = (p as usize - Block::data_ptr(b) as usize) / GRANULE;
            // SAFETY: `b` is the header of the block `p` is in.
            unsafe {
                assert!((*b).start_test(g));
                assert!(!(*b).start_test(g + 1) && !(*b).start_test(g + 2), "interior granules");
            }
            for off in [0, 1, GRANULE, size - 1] {
                assert_eq!(h.resolve(p as usize + off), Some(p), "offset {off}");
            }
        }
        // the 65th object's start bit is in the second bitmap word
        let p = objs[69];
        // SAFETY: `p` is an object of `h` that nothing reads again.
        unsafe { h.free_small(p) };
        let g = (p as usize - Block::data_ptr(b) as usize) / GRANULE;
        // SAFETY: as above.
        unsafe { assert!(!(*b).start_test(g), "a free slot has no start bit") };
        assert_eq!(h.resolve(p as usize + 8), None, "a free slot resolves to no object");
        assert_eq!(h.resolve(objs[68] as usize + 8), Some(objs[68]), "its neighbour still does");
        assert_eq!(h.resolve(Block::data_ptr(b) as usize - 8), None, "the header is no object");
    }
}
