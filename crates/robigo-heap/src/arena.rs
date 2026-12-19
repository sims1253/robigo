//! The process's symbol arena (H5, docs/g3.md §5.3, L6): every symbol of
//! every heap, one per name, made once and never written after it is
//! published.
//!
//! - **Memory.** Segments are 64 KiB-aligned, as the shared constants' is
//!   (`shared.rs`): a pseudo block header whose remembered-set word says
//!   "shared", so [`crate::Sexp::heap_id`] is the shared constants' id. They
//!   are never freed, moved or reallocated.
//! - **Symbols.** A symbol has the layout it had in a heap. Its CAR is the
//!   arena's own copy of the name, a CHARSXP-shaped record that only the
//!   arena and [`crate::Sexp::sym_name_bytes`] read: no heap's cache holds it
//!   and nothing hands it to R. A heap gives each symbol its own PRINTNAME
//!   from its own cache (`Core::printname`), so GNU R's one CHARSXP per
//!   string holds within every isolate (the foreman's §4 (B)). The CDR is
//!   `R_UnboundValue` and the TAG and attributes are `R_NilValue`: values
//!   and INTERNALs are rtcore's per-isolate tables. The id is global, and
//!   the bits the name gives (`set_symbol_bits`) are set before the symbol
//!   is published.
//! - **The lock.** One `pthread_mutex_t` guards the name table and the
//!   segments. A heap takes it only when a name is new to it: its own
//!   table caches every symbol it has installed. The process's fork
//!   handlers (`fork.rs`) take it before a fork and release it on both
//!   sides, so a child forked while another thread interns can intern too.

use crate::heap::{BLOCK, DATA_OFF, REMEMBERED_OFF};
use crate::layout::{GRANULE, charsxp, charsxp_bytes, flags, gp, header, node, sym};
use crate::symtab::SymTable;
use crate::types::*;
use crate::{Sexp, hash_bytes, sym_hash};
use std::cell::UnsafeCell;

/// The arena's state, behind [`LOCK`].
struct Inner {
    /// name → symbol (made at the first install: [`crate::symtab::SLOTS`])
    names: Option<SymTable>,
    /// the current segment's free space
    next: *mut u8,
    end: *mut u8,
    /// the next symbol's id
    next_id: u32,
}

struct Arena(UnsafeCell<Inner>);

// SAFETY: `Inner` is read and written only with `LOCK` held (`locked`), and
// the symbols it hands out are never written after they are published.
unsafe impl Sync for Arena {}

static ARENA: Arena = Arena(UnsafeCell::new(Inner {
    names: None,
    next: std::ptr::null_mut(),
    end: std::ptr::null_mut(),
    next_id: crate::shared::FIRST_SYMBOL_ID,
}));

static LOCK: crate::os::RawMutex = crate::os::RawMutex::new();

/// The lock taken outside `locked`: by the fork handlers' `prepare`, after
/// every other lock of the process (`fork.rs`), and by
/// [`hold_lock_for_test`].
pub(crate) fn lock_for_fork() {
    LOCK.lock();
}

/// The release of [`lock_for_fork`]'s lock: by the fork handlers' `parent`
/// and `child`, and by [`hold_lock_for_test`]'s guard.
pub(crate) fn unlock_after_fork() {
    // SAFETY: the mutex `lock_for_fork` took, in this process (the parent)
    // or its copy (the child, where the forking thread owns it).
    unsafe { LOCK.unlock() };
}

/// The arena's lock, held by the caller until the guard drops: a fork
/// test's stand-in for a thread inside `install` (not for other uses). The
/// guard is neither `Send` nor `Sync`, so it unlocks on the thread that
/// locked.
///
/// # Safety
/// The caller interns nothing (no `install`, no new heap) while it holds the
/// guard, and drops it on this thread.
#[cfg(feature = "test-support")]
pub unsafe fn hold_lock_for_test() -> impl Drop {
    struct Held(std::marker::PhantomData<*const ()>);
    impl Drop for Held {
        fn drop(&mut self) {
            unlock_after_fork();
        }
    }
    lock_for_fork();
    Held(std::marker::PhantomData)
}

/// Run `f` with the arena's state, under the lock (`fork.rs` registers
/// the fork handlers that keep a forked child's copy of it free).
fn locked<R>(f: impl FnOnce(&mut Inner) -> R) -> R {
    LOCK.lock();
    struct Unlock;
    impl Drop for Unlock {
        fn drop(&mut self) {
            // SAFETY: the mutex this thread took above.
            unsafe { LOCK.unlock() };
        }
    }
    let _unlock = Unlock;
    // SAFETY: `LOCK` is held; whoever holds it is the one user of `Inner`.
    unsafe { f(&mut *ARENA.0.get()) }
}

/// How many bytes a new segment has: a block's, or more for a name that
/// needs more (a segment's objects must start in its first 64 KiB, where
/// their pseudo header is).
fn segment_bytes(need: usize) -> usize {
    (DATA_OFF + need).max(BLOCK)
}

impl Inner {
    /// `size` granule-aligned bytes for a new object.
    fn take(&mut self, size: usize) -> *mut u8 {
        debug_assert!(size.is_multiple_of(GRANULE));
        if (self.end as usize).saturating_sub(self.next as usize) < size {
            let bytes = segment_bytes(size);
            let layout = std::alloc::Layout::from_size_align(bytes, BLOCK).expect("robigo: an arena segment's layout");
            // SAFETY: a non-zero size.
            let base = unsafe { std::alloc::alloc(layout) };
            if base.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            crate::os::assert_va48(base as usize, bytes);
            // SAFETY: inside the fresh segment. Only the pseudo header is
            // zeroed, so its magic is not a block's. The rest stays
            // unwritten until `take` hands it out, which is sound because:
            // - every byte a reader can reach is written before the object
            //   is published: all six words of a symbol (`new_symbol`), and
            //   a name record's header, hash, lengths, bytes and NUL
            //   (`new_name`). Readers skip the record's alignment padding
            //   and the segment's unused space. Every object starts in the
            //   segment's first 64 KiB (an oversized name's own segment
            //   too), so `heap_id` and `is_shared` read the zeroed pseudo
            //   header;
            // - only `install` and `new_marker` write a segment, under the
            //   arena's lock, and they publish an object (into the arena's
            //   table, and to the caller) only once it is complete;
            // - no pointer into the unwritten tail exists: `take` hands out
            //   memory below `next` only. Another thread or isolate reaches
            //   an arena object through the table (under the lock) or as a
            //   symbol it was handed, which was complete when published;
            // - a forked child copies the segment while the fork handlers
            //   hold the arena's lock (`fork.rs`), so no object is half
            //   written there. Its unwritten tail is unreachable, as in the
            //   parent.
            // Zeroing the whole 64 KiB only cost the time: 65k instructions
            // a segment, 1.1% of a base boot.
            unsafe {
                std::ptr::write_bytes(base, 0, DATA_OFF);
                *(base.add(REMEMBERED_OFF) as *mut *const u8) = crate::shared::id_word();
                self.next = base.add(DATA_OFF);
                self.end = base.add(bytes);
            }
        }
        let p = self.next;
        // SAFETY: `size` bytes fit in the current segment.
        self.next = unsafe { p.add(size) };
        p
    }

    fn next_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("robigo: more than 2^32 symbols");
        id
    }

    /// A new symbol named by `name` (a CHARSXP of the arena, or the shared
    /// ""), complete: published by the caller.
    fn new_symbol(&mut self, name: Sexp, bits: (u8, u16)) -> Sexp {
        let sh = crate::shared::shared();
        let id = self.next_id();
        let p = self.take(node::size(SYMSXP).max(GRANULE));
        // SAFETY: a fresh node-sized object of the arena; `name` is a CHARSXP
        // of the arena or shared. The 4th word is not traced for a symbol.
        unsafe {
            *(p as *mut u64) = header::first_word(SYMSXP);
            let s = Sexp::of(p);
            s.set_attrib_raw(sh.nil);
            s.set_car_raw(name);
            s.set_cdr_raw(sh.unbound);
            s.set_tag_raw(sh.nil);
            *(p.add(sym::OFF_ID) as *mut u64) = (sym_hash(name.char_bytes()) as u64) << 32 | id as u64;
            s.set_flags_raw(s.flags() | flags::IMMORTAL | flags::BARRIER | bits.0);
            s.set_gp(s.gp() | bits.1);
            // the process's: never counted (`Sexp::incref`)
            s.set_refcnt(u16::MAX);
            s
        }
    }

    /// The arena's copy of a name, whose [`hash_bytes`] is `h`: a
    /// CHARSXP-shaped record, immortal, complete before the symbol that
    /// names it is published, and never written after (the symbol tables
    /// read it: `symtab.rs`).
    fn new_name(&mut self, bytes: &[u8], h: u32) -> Sexp {
        debug_assert_eq!(h, hash_bytes(bytes));
        let p = self.take(charsxp_bytes(bytes.len()));
        // SAFETY: a fresh object with room for the bytes and their NUL.
        unsafe {
            *(p as *mut u64) = header::first_word(CHARSXP);
            let x = Sexp::of(p);
            *(p.add(charsxp::OFF_HASH) as *mut u64) = h as u64;
            x.set_std_len(bytes.len() as isize);
            x.set_truelen(0);
            let d = p.add(charsxp::OFF_DATA);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), d, bytes.len());
            *d.add(bytes.len()) = 0;
            if bytes.is_ascii() {
                x.set_gp(gp::charsxp::ASCII);
            }
            x.set_flags_raw(x.flags() | flags::IMMORTAL | flags::BARRIER);
            x.set_refcnt(u16::MAX);
            x
        }
    }
}

/// The header flags a symbol rule (`gc::set_symbol_bits`) may give a new
/// symbol: GNU R's `DISABLE_REFCNT(R_LastvalueSymbol)`. Any other bit is
/// refused before the symbol is made.
pub(crate) const SYMBOL_RULE_FLAGS: u8 = flags::NO_TRACKREFS;

/// The symbol named `name`, whose [`hash_bytes`] is `h`, made if no heap of
/// the process has made it; `bits` gives a new one its name's bits. Never
/// collects.
pub(crate) fn install(name: &[u8], h: u32, bits: impl FnOnce() -> (u8, u16)) -> Sexp {
    // the shared objects (`new_symbol` reads them) made before the arena's
    // lock: their first making takes `FORK`, which comes first in the
    // process's lock order (`fork.rs`)
    let _ = crate::shared::shared();
    locked(|a| {
        if let Some(s) = a.names.as_ref().and_then(|t| t.find(h, name)) {
            return s;
        }
        // the rule's bits before anything is made: a symbol is the
        // process's, and its header is never written after it is published,
        // so the heap's own bits (IMMORTAL, BARRIER, FROZEN, SLOTS ...) are
        // refused, not stored (Sol's PR (i) code review, finding 1)
        let b = bits();
        assert!(
            b.0 & !SYMBOL_RULE_FLAGS == 0,
            "robigo: a symbol rule gives header bits {:#04x}; only NO_TRACKREFS is a symbol's",
            b.0
        );
        let n = a.new_name(name, h);
        let s = a.new_symbol(n, b);
        // SAFETY: published now, complete: its record is.
        unsafe { a.names.get_or_insert_with(|| SymTable::with_slots(crate::symtab::SLOTS)).insert(s) };
        s
    })
}

/// The symbol named `name` if a heap of the process has made it.
pub(crate) fn lookup(name: &[u8]) -> Option<Sexp> {
    let h = hash_bytes(name);
    locked(|a| a.names.as_ref().and_then(|t| t.find(h, name)))
}

/// Whether the process arena has no symbols yet (a pristine process: a
/// heap image can adopt its pre-built symbol table in O(1)).
pub(crate) fn is_pristine() -> bool {
    locked(|a| a.names.is_none() && a.next_id == crate::shared::FIRST_SYMBOL_ID)
}

/// Adopt a heap image's pre-built symbol table into a pristine process
/// arena in O(1), without touching individual symbols. Returns `true` if
/// the arena was pristine and took the table; `false` if another thread or
/// heap already initialized the arena (caller falls back to [`adopt`]).
///
/// # Safety
/// - If `table` is `Some((ptr, slots, len))`, `ptr..ptr+slots` satisfies
///   [`SymTable::from_mapped`] and lives in memory that is never freed for
///   the lifetime of the process (`Mapping::keep`).
/// - Every symbol in the image has a distinct id in
///   `[FIRST_SYMBOL_ID, next_id)`, and `next_id >= FIRST_SYMBOL_ID`.
/// - The image's body is `Core::write_image`'s output, unmodified: nothing
///   here validates the table's entries or the symbols' ids (the body is not
///   checksummed), so a caller that cannot trust the body must validate it
///   before adopting.
pub(crate) unsafe fn adopt_pristine(table: Option<(std::ptr::NonNull<Sexp>, usize, usize)>, next_id: u32) -> bool {
    let _ = crate::shared::shared();
    locked(|a| {
        if a.names.is_some() || a.next_id != crate::shared::FIRST_SYMBOL_ID || next_id < crate::shared::FIRST_SYMBOL_ID
        {
            return false;
        }
        if let Some((ptr, slots, len)) = table {
            // SAFETY: the caller's contract.
            a.names = Some(unsafe { SymTable::from_mapped(ptr, slots, len) });
        }
        a.next_id = next_id;
        true
    })
}

/// One symbol of a heap image (`crate::image`), for [`adopt`]: the
/// image's copy of it (in the image's mapping, its name record beside it),
/// and what the image's checksummed tables say of it.
pub(crate) struct ImageSymbol<'a> {
    /// The copy: a symbol's six words, its pointer words already relocated.
    pub(crate) copy: Sexp,
    /// Its name (the tables'), which the copy's name record holds too.
    pub(crate) name: &'a [u8],
    /// Its id where the image was written.
    pub(crate) id: u32,
    /// A marker: a symbol in no table (`new_marker`).
    pub(crate) marker: bool,
}

/// What [`adopt`] made of an image's symbols.
pub(crate) struct Adopted {
    /// Each symbol's process symbol: the copy itself (adopted, with the id
    /// `ids` gives it), or the process's symbol of that name.
    pub(crate) symbols: Vec<Sexp>,
    /// How many copies the arena adopted.
    pub(crate) adopted: usize,
    /// Whether any adopted copy got an id other than its image id.
    pub(crate) ids_changed: bool,
}

/// Take an image's symbols into the process, under the arena's lock: a name
/// the process has is its symbol (the copy is not used); any other copy is
/// published as the process's symbol of that name. In a process whose
/// arena is untouched (no symbol made yet: a start that maps an image
/// before anything installs) every copy keeps its image id, and the next
/// symbol made takes the id after the largest. Otherwise an adopted copy
/// takes the next free id, written into its 4th word.
///
/// # Safety
/// Each `copy` is a complete symbol in memory that is never freed nor
/// written by the caller once this returns (the arena publishes it): its
/// header, ATTRIB `R_NilValue`, CAR a name record holding `name` with its
/// [`hash_bytes`], CDR `R_UnboundValue`, TAG `R_NilValue`, all of this
/// process. Its name record is complete too, and stays.
pub(crate) unsafe fn adopt(syms: &[ImageSymbol<'_>]) -> Adopted {
    let _ = crate::shared::shared();
    locked(|a| {
        let pristine = a.names.is_none() && a.next_id == crate::shared::FIRST_SYMBOL_ID;
        // (a pristine arena keeps the image's ids, which must then be
        // distinct, above the shared symbols' and below u32::MAX, so that
        // the next id follows the largest: the tables are checked, but a
        // forged one is refused here rather than trusted)
        let keep_ids = pristine && {
            let mut ids: Vec<u32> = syms.iter().map(|s| s.id).collect();
            ids.sort_unstable();
            ids.windows(2).all(|w| w[0] != w[1])
                && ids.first().is_none_or(|&i| i >= crate::shared::FIRST_SYMBOL_ID)
                && ids.last().is_none_or(|&i| i < u32::MAX)
        };
        let mut out = Adopted { symbols: Vec::with_capacity(syms.len()), adopted: 0, ids_changed: false };
        let mut max_id = a.next_id;
        for s in syms {
            let h = hash_bytes(s.name);
            if !s.marker
                && let Some(t) = a.names.as_ref().and_then(|t| t.find(h, s.name))
            {
                out.symbols.push(t);
                continue;
            }
            let id = if keep_ids {
                // (below u32::MAX: `keep_ids`)
                max_id = max_id.max(s.id + 1);
                s.id
            } else {
                out.ids_changed |= s.id != a.next_id;
                a.next_id()
            };
            // SAFETY: the caller's contract: the copy is a symbol nothing
            // else reads yet; its 4th word is plain bits. Written only when
            // it differs, so a fixed load of an untouched arena writes no
            // symbol page.
            unsafe {
                let w = s.copy.0.add(sym::OFF_ID) as *mut u64;
                let want = (sym_hash(s.name) as u64) << 32 | id as u64;
                if *w != want {
                    *w = want;
                }
            }
            if !s.marker {
                // SAFETY: complete, and published now.
                unsafe { a.names.get_or_insert_with(|| SymTable::with_slots(crate::symtab::SLOTS)).insert(s.copy) };
            }
            out.symbols.push(s.copy);
            out.adopted += 1;
        }
        if keep_ids {
            a.next_id = max_id;
        }
        out
    })
}

/// GNU R's `mkSymMarker(mkChar(""))`: a new symbol named "" that is in no
/// table (`R_RestartToken`, one per isolate).
pub(crate) fn new_marker() -> Sexp {
    let blank = crate::shared::shared().blank_string;
    locked(|a| a.new_symbol(blank, (0, 0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Threads interning at once, under Miri as well: one symbol per name,
    /// complete when any thread sees it, its id unique.
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn threads_intern_one_symbol_per_name() {
        const THREADS: usize = 4;
        const NAMES: usize = 24;
        let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let seen: Vec<Vec<(usize, u32)>> = (0..THREADS)
            .map(|t| {
                let start = std::sync::Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    // every thread installs every name, each in its own order
                    (0..NAMES)
                        .map(|i| {
                            let k = (i + t * 7) % NAMES;
                            let name = format!("arena_test_{k}");
                            let s = install(name.as_bytes(), hash_bytes(name.as_bytes()), || (0, 0));
                            // SAFETY: a published symbol: complete and immortal.
                            unsafe {
                                assert_eq!(s.typ(), SYMSXP);
                                assert_eq!(s.sym_name_bytes(), name.as_bytes());
                                assert!(s.has_flag(flags::IMMORTAL));
                                assert!(s.heap_id().is_shared());
                                (k, s.sym_id())
                            }
                        })
                        .collect()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        let mut ids = vec![u32::MAX; NAMES];
        for (k, id) in seen.into_iter().flatten() {
            assert!(ids[k] == u32::MAX || ids[k] == id, "one symbol for name {k}");
            ids[k] = id;
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), NAMES, "an id per symbol");
        assert!(ids.iter().all(|&id| id >= crate::shared::FIRST_SYMBOL_ID));
    }

    /// A table of one thread probes name records another thread made
    /// (Miri checks the reads against the writes): thread A makes the
    /// symbols, thread B takes them from the arena as a heap's install
    /// would, puts them in its own table, and finds each by name. The two
    /// run at once, and B learns that A is done from a relaxed flag, so only
    /// the arena's lock orders A's writes of the records before B's reads
    /// (Sol S2).
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn a_table_probes_records_another_thread_made() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        const NAMES: usize = 40;
        let name = |k: usize| format!("symtab_test_{k}");
        let made = std::sync::Arc::new(AtomicBool::new(false));
        let a = {
            let made = std::sync::Arc::clone(&made);
            std::thread::spawn(move || {
                let ids: Vec<usize> = (0..NAMES)
                    .map(|k| install(name(k).as_bytes(), hash_bytes(name(k).as_bytes()), || (0, 0)).addr())
                    .collect();
                made.store(true, Relaxed);
                ids
            })
        };
        let b = std::thread::spawn(move || {
            while !made.load(Relaxed) {
                std::thread::yield_now();
            }
            // (a small table, so that it grows and re-places the symbols)
            let mut t = SymTable::with_slots(8);
            let mut got = Vec::new();
            for k in 0..NAMES {
                let n = name(k);
                let h = hash_bytes(n.as_bytes());
                assert!(t.find(h, n.as_bytes()).is_none());
                let s = install(n.as_bytes(), h, || unreachable!("made by the other thread"));
                // SAFETY: published by the arena's install.
                unsafe { t.insert(s) };
                got.push(s.addr());
            }
            assert_eq!(t.len(), NAMES);
            for k in 0..NAMES {
                let n = name(k);
                assert_eq!(t.find(hash_bytes(n.as_bytes()), n.as_bytes()).map(|s| s.addr()), Some(got[k]));
            }
            assert!(t.find(hash_bytes(b"symtab_test_none"), b"symtab_test_none").is_none());
            assert_eq!(t.iter().count(), NAMES);
            got
        });
        let (made_ids, got) = (a.join().unwrap(), b.join().unwrap());
        assert_eq!(made_ids, got, "one symbol per name");
    }

    /// A name longer than a segment's room gets a segment of its own.
    #[test]
    fn a_long_name_fits() {
        let long = vec![b'x'; BLOCK];
        let s = install(&long, hash_bytes(&long), || (0, 0));
        // SAFETY: a published symbol.
        unsafe {
            assert_eq!(s.sym_name_bytes().len(), BLOCK);
            assert!(s.heap_id().is_shared());
        }
        assert_eq!(install(&long, hash_bytes(&long), || unreachable!()), s);
    }
}
