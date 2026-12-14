//! Per-isolate transient hash indexes for large named vectors (`NameCache`)
//! and objects with many attributes (`AttrCache`).
//!
//! Both caches start completely empty (0 heap bytes at startup) and only
//! activate when a `STRSXP` names vector has at least [`NAME_MIN_LEN`]
//! elements or an object's attribute pairlist has at least [`ATTR_MIN_LEN`]
//! nodes.
//!
//! # Validity & GC safety
//!
//! Entries store raw `Sexp` identities valid only while no GC collection has
//! run (`gc_gen == core.stats.collections`) and no native C call has run
//! (`call_out` / `call_native*` clears both caches). In-place mutations in
//! Rust (`UniqueList`, `grow_in_place`, `remove_attrib`, `set_attrib_list`)
//! invalidate or incrementally update the affected slot.

#![allow(unsafe_code)]

use crate::handle::{Char, Encoding, Ref};
use crate::isolate::Cx;
use robigo_heap::Sexp;

/// Names vectors shorter than this are scanned linearly.
pub(crate) const NAME_MIN_LEN: usize = 16;
/// Maximum number of named vectors indexed concurrently.
const NAME_SLOTS: usize = 4;

/// Attribute lists shorter than this are scanned linearly.
pub(crate) const ATTR_MIN_LEN: usize = 32;
/// Maximum number of attribute lists indexed concurrently.
const ATTR_SLOTS: usize = 2;

#[inline(always)]
fn hash_bytes(bytes: &[u8]) -> u64 {
    // Fast FNV-1a 64-bit hash (good avalanche for short DNA/identifier keys).
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[inline(always)]
fn hash_sexp(s: Sexp) -> usize {
    // Mix pointer bits (objects are at least 8-byte aligned).
    let x = (s.as_ptr() as usize) >> 3;
    // (Fibonacci hashing: 2^w / phi for the word's width)
    const GOLDEN: usize = if usize::BITS == 64 { 0x9e37_79b9_7f4a_7c15_u64 as usize } else { 0x9e37_79b9 };
    x.wrapping_mul(GOLDEN)
}

#[inline(always)]
pub(crate) fn is_fast_utf8(c: Char<'_>, utf8_locale: bool) -> bool {
    c.is_ascii() || (utf8_locale && matches!(c.enc(), Encoding::Utf8 | Encoding::Native))
}

#[inline(always)]
fn char_eq_fast(a: Char<'_>, b: Char<'_>) -> bool {
    a == b || a.bytes() == b.bytes()
}

struct NameSlot {
    /// Raw identity of the `STRSXP` vector (compared against a live `Ref`, never dereferenced).
    sexp: usize,
    /// Length of the `STRSXP` vector when indexed.
    len: usize,
    /// Power-of-two open-addressed table of 0-based indices (`u32::MAX` = empty).
    /// Empty (`Vec::new()`) on first sight unless `hash_now` was requested.
    table: Vec<u32>,
    /// Number of distinct non-empty non-NA entries in `table`.
    count: usize,
    /// First `NA_STRING` index (for `OneIndex`, where `"NA"` matches `NA_STRING`).
    first_na: Option<u32>,
    /// True if `names` contains any non-fast-UTF8 element (e.g. Latin1/Bytes).
    unindexable: bool,
}

impl NameSlot {
    fn build(names: &[Char<'_>], na: Char<'_>, utf8_locale: bool) -> Option<(Vec<u32>, usize, Option<u32>)> {
        if names.len() > u32::MAX as usize {
            return None;
        }
        let cap = (names.len().saturating_mul(2)).next_power_of_two().max(32);
        let mut table = vec![u32::MAX; cap];
        let mask = cap - 1;
        let mut count = 0usize;
        let mut first_na = None;
        for (i, &c) in names.iter().enumerate() {
            if c == na {
                if first_na.is_none() {
                    first_na = Some(i as u32);
                }
                continue;
            }
            if !is_fast_utf8(c, utf8_locale) {
                return None;
            }
            let b = c.bytes();
            if b.is_empty() {
                continue;
            }
            let mut idx = (hash_bytes(b) as usize) & mask;
            loop {
                let entry = table[idx];
                if entry == u32::MAX {
                    table[idx] = i as u32;
                    count += 1;
                    break;
                }
                if char_eq_fast(names[entry as usize], c) {
                    break;
                }
                idx = (idx + 1) & mask;
            }
        }
        Some((table, count, first_na))
    }

    #[inline]
    fn find(&self, names: &[Char<'_>], want: Char<'_>) -> Option<usize> {
        let mask = self.table.len() - 1;
        let mut idx = (hash_bytes(want.bytes()) as usize) & mask;
        loop {
            let entry = self.table[idx];
            if entry == u32::MAX {
                return None;
            }
            let j = entry as usize;
            if j < names.len() && char_eq_fast(names[j], want) {
                return Some(j);
            }
            idx = (idx + 1) & mask;
        }
    }

    fn insert_at(&mut self, names: &[Char<'_>], pos: usize, val: Char<'_>) {
        if self.table.is_empty() || self.unindexable || pos >= u32::MAX as usize {
            return;
        }
        if (self.count + 1) * 2 >= self.table.len() {
            let new_cap = self.table.len() * 2;
            let mut new_table = vec![u32::MAX; new_cap];
            let mask = new_cap - 1;
            for &entry in &self.table {
                if entry == u32::MAX {
                    continue;
                }
                let mut idx = (hash_bytes(names[entry as usize].bytes()) as usize) & mask;
                while new_table[idx] != u32::MAX {
                    idx = (idx + 1) & mask;
                }
                new_table[idx] = entry;
            }
            self.table = new_table;
        }
        let mask = self.table.len() - 1;
        let mut idx = (hash_bytes(val.bytes()) as usize) & mask;
        loop {
            let entry = self.table[idx];
            if entry == u32::MAX {
                self.table[idx] = pos as u32;
                self.count += 1;
                return;
            }
            let j = entry as usize;
            if char_eq_fast(names[j], val) {
                // Keep the smaller (first) index.
                if pos < j {
                    self.table[idx] = pos as u32;
                }
                return;
            }
            idx = (idx + 1) & mask;
        }
    }
}

pub(crate) struct AttrSlot {
    pub(crate) owner: Sexp,
    pub(crate) head: Sexp,
    pub(crate) tail: Sexp,
    /// Open-addressed table of `(tag_sym, cons_cell)`; `(null, null)` is empty.
    cells: Vec<(Sexp, Sexp)>,
    count: usize,
    pub(crate) max_tag_len: usize,
}

impl AttrSlot {
    /// # Safety
    /// `owner`'s attribute pairlist is live and unmodified since `head` was read.
    unsafe fn build(owner: Sexp, head: Sexp, nil: Sexp) -> Self {
        let mut count = 0usize;
        let mut s = head;
        let mut tail = nil;
        while s != nil {
            count += 1;
            tail = s;
            // SAFETY: live cons cell of `owner`'s attribute list.
            s = unsafe { s.cdr() };
        }
        let cap = (count.saturating_mul(2)).next_power_of_two().max(64);
        let mut cells = vec![(Sexp::NULL, Sexp::NULL); cap];
        let mask = cap - 1;
        let mut max_tag_len = 0usize;
        let mut unique = 0usize;
        let mut cur = head;
        while cur != nil {
            // SAFETY: live cons cell and symbol tag.
            let (tag, next) = unsafe { (cur.tag(), cur.cdr()) };
            // SAFETY: `tag` is a live object (nil or SYMSXP) of this isolate.
            if tag != nil && unsafe { tag.typ() == robigo_heap::types::SYMSXP } {
                // SAFETY: `tag` is a live SYMSXP whose printname is `car()` (a CHARSXP).
                let tlen = unsafe { tag.car().char_bytes().len() };
                if tlen > max_tag_len {
                    max_tag_len = tlen;
                }
                let mut idx = hash_sexp(tag) & mask;
                loop {
                    let (k, _) = cells[idx];
                    if k.is_null() {
                        cells[idx] = (tag, cur);
                        unique += 1;
                        break;
                    }
                    if k == tag {
                        break;
                    }
                    idx = (idx + 1) & mask;
                }
            }
            cur = next;
        }
        AttrSlot { owner, head, tail, cells, count: unique, max_tag_len }
    }

    #[inline(always)]
    pub(crate) fn find(&self, tag: Sexp) -> Option<Sexp> {
        let mask = self.cells.len() - 1;
        let mut idx = hash_sexp(tag) & mask;
        loop {
            let (k, cell) = self.cells[idx];
            if k.is_null() {
                return None;
            }
            if k == tag {
                return Some(cell);
            }
            idx = (idx + 1) & mask;
        }
    }

    pub(crate) fn insert(&mut self, tag: Sexp, cell: Sexp, tag_len: usize) {
        if (self.count + 1) * 2 >= self.cells.len() {
            let new_cap = self.cells.len() * 2;
            let mut new_cells = vec![(Sexp::NULL, Sexp::NULL); new_cap];
            let mask = new_cap - 1;
            for &(k, v) in &self.cells {
                if k.is_null() {
                    continue;
                }
                let mut idx = hash_sexp(k) & mask;
                while !new_cells[idx].0.is_null() {
                    idx = (idx + 1) & mask;
                }
                new_cells[idx] = (k, v);
            }
            self.cells = new_cells;
        }
        if tag_len > self.max_tag_len {
            self.max_tag_len = tag_len;
        }
        let mask = self.cells.len() - 1;
        let mut idx = hash_sexp(tag) & mask;
        loop {
            let (k, _) = self.cells[idx];
            if k.is_null() {
                self.cells[idx] = (tag, cell);
                self.count += 1;
                return;
            }
            if k == tag {
                self.cells[idx] = (tag, cell);
                return;
            }
            idx = (idx + 1) & mask;
        }
    }
}

pub(crate) struct IndexCache {
    gc_gen: u64,
    utf8_locale: bool,
    names: Vec<NameSlot>,
    names_next: usize,
    attrs: Vec<AttrSlot>,
    attrs_next: usize,
}

impl IndexCache {
    pub(crate) const fn new() -> Self {
        IndexCache { gc_gen: 0, utf8_locale: false, names: Vec::new(), names_next: 0, attrs: Vec::new(), attrs_next: 0 }
    }

    #[inline]
    fn sync_gc(
        &mut self,
        gc_gen: u64,
        utf8_locale: bool,
        has_names: &std::cell::Cell<bool>,
        has_attrs: &std::cell::Cell<bool>,
    ) {
        if self.gc_gen != gc_gen {
            self.gc_gen = gc_gen;
            self.utf8_locale = utf8_locale;
            if !self.names.is_empty() {
                self.names.clear();
                self.names_next = 0;
                has_names.set(false);
            }
            if !self.attrs.is_empty() {
                self.attrs.clear();
                self.attrs_next = 0;
                has_attrs.set(false);
            }
        } else if self.utf8_locale != utf8_locale {
            self.utf8_locale = utf8_locale;
            if !self.names.is_empty() {
                self.names.clear();
                self.names_next = 0;
                has_names.set(false);
            }
        }
    }

    pub(crate) fn clear(&mut self, has_names: &std::cell::Cell<bool>, has_attrs: &std::cell::Cell<bool>) {
        self.names.clear();
        self.names_next = 0;
        self.attrs.clear();
        self.attrs_next = 0;
        has_names.set(false);
        has_attrs.set(false);
    }

    fn name_slot_idx(&self, sexp: usize) -> Option<usize> {
        self.names.iter().position(|s| s.sexp == sexp)
    }

    fn attr_slot_idx(&self, owner: Sexp) -> Option<usize> {
        self.attrs.iter().position(|s| s.owner == owner)
    }
}

impl Cx {
    #[inline(always)]
    pub(crate) fn gc_collections(&self) -> u64 {
        // SAFETY: one read of the core's collection counter.
        unsafe { self.iso().core().stats.collections }
    }

    /// Invalidate any cached `NameSlot` for `x` (called when a `STRSXP` is
    /// mutated in place).
    #[inline(always)]
    pub(crate) fn invalidate_name_cache(&self, x: Sexp) {
        let iso = self.iso();
        if iso.has_name_cache.get() {
            self.invalidate_name_cache_cold(x);
        }
    }

    #[cold]
    #[inline(never)]
    fn invalidate_name_cache_cold(&self, x: Sexp) {
        let iso = self.iso();
        let mut cache = iso.index_cache.borrow_mut();
        let key = x.as_ptr() as usize;
        if let Some(k) = cache.name_slot_idx(key) {
            cache.names.swap_remove(k);
            cache.names_next = 0;
            if cache.names.is_empty() {
                iso.has_name_cache.set(false);
            }
        }
    }

    /// Invalidate any cached `AttrSlot` for `x` (called on `remove_attrib` /
    /// `set_attrib_list`).
    #[inline(always)]
    pub(crate) fn invalidate_attr_cache(&self, x: Sexp) {
        let iso = self.iso();
        if iso.has_attr_cache.get() {
            self.invalidate_attr_cache_cold(x);
        }
    }

    #[cold]
    #[inline(never)]
    fn invalidate_attr_cache_cold(&self, x: Sexp) {
        let iso = self.iso();
        let mut cache = iso.index_cache.borrow_mut();
        if let Some(k) = cache.attr_slot_idx(x) {
            cache.attrs.swap_remove(k);
            cache.attrs_next = 0;
            if cache.attrs.is_empty() {
                iso.has_attr_cache.set(false);
            }
        }
    }

    /// Look up one `Char` in `names` (of `names_obj`) using the per-isolate
    /// `NameCache`.
    ///
    /// Returns `Some(hit)` when resolved via the hash table (`Some(Some(i))`
    /// for 0-based match `i`, `Some(None)` for definite miss). Returns `None`
    /// when the caller should fall back to scanning (first sight without
    /// `hash_now`, or non-fast-UTF8 encoding).
    pub fn name_cache_lookup<'g>(
        &self,
        names_obj: Ref<'g>,
        names: &[Char<'g>],
        want: Char<'g>,
        hash_now: bool,
        match_na_text: bool,
    ) -> Option<Option<usize>> {
        if names.len() < NAME_MIN_LEN {
            return None;
        }
        let na = self.na_string();
        if want == na {
            return if match_na_text { None } else { Some(None) };
        }
        if want.bytes().is_empty() {
            return Some(None);
        }
        let utf8_loc = self.locale().utf8;
        if !is_fast_utf8(want, utf8_loc) {
            return None;
        }
        let iso = self.iso();
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        let key = names_obj.sexp().as_ptr() as usize;
        let slot_idx = if let Some(k) = cache.name_slot_idx(key) {
            if cache.names[k].len != names.len() {
                cache.names.swap_remove(k);
                cache.names_next = 0;
                None
            } else {
                Some(k)
            }
        } else {
            None
        };
        let slot = if let Some(k) = slot_idx {
            let s = &mut cache.names[k];
            if s.unindexable {
                return None;
            }
            if s.table.is_empty() {
                match NameSlot::build(names, na, utf8_loc) {
                    Some((table, count, first_na)) => {
                        s.table = table;
                        s.count = count;
                        s.first_na = first_na;
                    }
                    None => {
                        s.unindexable = true;
                        return None;
                    }
                }
            }
            s
        } else {
            let slot = if hash_now {
                match NameSlot::build(names, na, utf8_loc) {
                    Some((table, count, first_na)) => {
                        NameSlot { sexp: key, len: names.len(), table, count, first_na, unindexable: false }
                    }
                    None => NameSlot {
                        sexp: key,
                        len: names.len(),
                        table: Vec::new(),
                        count: 0,
                        first_na: None,
                        unindexable: true,
                    },
                }
            } else {
                NameSlot {
                    sexp: key,
                    len: names.len(),
                    table: Vec::new(),
                    count: 0,
                    first_na: None,
                    unindexable: false,
                }
            };
            let pos = if cache.names.len() < NAME_SLOTS {
                cache.names.push(slot);
                cache.names.len() - 1
            } else {
                let p = cache.names_next;
                cache.names[p] = slot;
                cache.names_next = (p + 1) % NAME_SLOTS;
                p
            };
            iso.has_name_cache.set(true);
            let s = &cache.names[pos];
            if s.table.is_empty() {
                return None;
            }
            s
        };
        let hit = slot.find(names, want);
        if match_na_text
            && want.bytes() == b"NA"
            && let Some(na_idx) = slot.first_na
        {
            let na_idx = na_idx as usize;
            return Some(Some(hit.map_or(na_idx, |h| h.min(na_idx))));
        }
        Some(hit)
    }

    /// Batch lookup for `string_subscript`: fills `out[i]` with the 1-based
    /// position of `queries[i]` in `names[..nx.min(names.len())]` (0 if not
    /// found). Returns `true` if all queries were resolved via the fast UTF-8
    /// cache, `false` if the caller should fall back to the general path.
    pub fn name_cache_lookup_batch<'g>(
        &self,
        names_obj: Ref<'g>,
        names: &[Char<'g>],
        queries: &[Char<'g>],
        nx: usize,
        out: &mut [usize],
    ) -> bool {
        let limit = names.len().min(nx);
        if limit < NAME_MIN_LEN || queries.is_empty() {
            return false;
        }
        let na = self.na_string();
        let utf8_loc = self.locale().utf8;
        if !queries.iter().all(|&q| q == na || q.bytes().is_empty() || is_fast_utf8(q, utf8_loc)) {
            return false;
        }
        let iso = self.iso();
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        let key = names_obj.sexp().as_ptr() as usize;
        let hash_now = queries.len() >= 4;
        let slot_idx = if let Some(k) = cache.name_slot_idx(key) {
            if cache.names[k].len != names.len() {
                cache.names.swap_remove(k);
                cache.names_next = 0;
                None
            } else {
                Some(k)
            }
        } else {
            None
        };
        let slot = if let Some(k) = slot_idx {
            let s = &mut cache.names[k];
            if s.unindexable {
                return false;
            }
            if s.table.is_empty() {
                match NameSlot::build(names, na, utf8_loc) {
                    Some((table, count, first_na)) => {
                        s.table = table;
                        s.count = count;
                        s.first_na = first_na;
                    }
                    None => {
                        s.unindexable = true;
                        return false;
                    }
                }
            }
            s
        } else {
            let slot = if hash_now {
                match NameSlot::build(names, na, utf8_loc) {
                    Some((table, count, first_na)) => {
                        NameSlot { sexp: key, len: names.len(), table, count, first_na, unindexable: false }
                    }
                    None => NameSlot {
                        sexp: key,
                        len: names.len(),
                        table: Vec::new(),
                        count: 0,
                        first_na: None,
                        unindexable: true,
                    },
                }
            } else {
                NameSlot {
                    sexp: key,
                    len: names.len(),
                    table: Vec::new(),
                    count: 0,
                    first_na: None,
                    unindexable: false,
                }
            };
            let pos = if cache.names.len() < NAME_SLOTS {
                cache.names.push(slot);
                cache.names.len() - 1
            } else {
                let p = cache.names_next;
                cache.names[p] = slot;
                cache.names_next = (p + 1) % NAME_SLOTS;
                p
            };
            iso.has_name_cache.set(true);
            let s = &cache.names[pos];
            if s.table.is_empty() {
                return false;
            }
            s
        };
        for (i, &q) in queries.iter().enumerate() {
            if q == na || q.bytes().is_empty() {
                out[i] = 0;
            } else {
                out[i] = match slot.find(names, q) {
                    Some(j) if j < limit => j + 1,
                    _ => 0,
                };
            }
        }
        true
    }

    /// Grow a `STRSXP` names vector in place, filling new slots with `""`
    /// (`R_BlankString`) and keeping any cached `NameSlot` intact.
    pub fn grow_names_in_place(&mut self, names: crate::Root<'_>, newlen: usize) -> bool {
        let r = names.bind(self);
        if r.sexptype() != robigo_heap::types::STRSXP || r.is_altrep() {
            return false;
        }
        let Ok(newlen_i) = isize::try_from(newlen) else {
            return false;
        };
        let v = r.sexp();
        // SAFETY: rooted standard STRSXP; we check unshared, GROWABLE, and capacity.
        unsafe {
            let len = v.std_len();
            assert!(newlen_i >= len, "robigo: grow_names_in_place shrinks a vector");
            if self.shared(r) || v.gp() & robigo_heap::gp::vector::GROWABLE == 0 || v.truelen() < newlen_i {
                return false;
            }
            if newlen_i > len {
                let blank = self.blank_string().as_ref().sexp();
                debug_assert!(blank.has_flag(robigo_heap::flags::IMMORTAL));
                let d = v.std_data() as *mut Sexp;
                for i in len..newlen_i {
                    d.offset(i).write(blank);
                }
            }
            v.set_std_len(newlen_i);
        }
        let iso = self.iso();
        if iso.has_name_cache.get() {
            let gc_gen = self.gc_collections();
            let mut cache = iso.index_cache.borrow_mut();
            cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
            let key = v.as_ptr() as usize;
            if let Some(k) = cache.name_slot_idx(key) {
                cache.names[k].len = newlen;
            }
        }
        true
    }

    /// Set element `idx` of a `STRSXP` names vector to `ch` (a `CHARSXP`),
    /// copying `names` if shared, and incrementally updating any cached
    /// `NameSlot` when overwriting `""` (`R_BlankString`).
    pub fn set_name_elt(&mut self, names: crate::Root<'_>, idx: usize, ch: crate::Root<'_>) -> crate::RResult<()> {
        self.make_unique(names, |t| t == robigo_heap::types::STRSXP)?;
        let (sx, n, old_blank, ch_sexp) = {
            let cx = &*self;
            let nr = names.bind(cx);
            let n = nr.len().expect("robigo: a standard STRSXP has a length");
            assert!(idx < n, "robigo: element {idx} of {n}");
            let cr = ch.bind(cx);
            assert!(cr.sexptype() == robigo_heap::types::CHARSXP, "robigo: set_name_elt expects a CHARSXP");
            let ch_sexp = cr.sexp();
            cx.iso().check_owns(ch_sexp);
            let sx = nr.sexp();
            // SAFETY: live standard STRSXP, idx < n.
            let old = unsafe { *(sx.std_data() as *const Sexp).add(idx) };
            let old_blank = old == cx.blank_string().as_ref().sexp();
            (sx, n, old_blank, ch_sexp)
        };
        // SAFETY: live STRSXP and CHARSXP of this heap, idx < n.
        unsafe { sx.set_elt(idx, ch_sexp) };
        let iso = self.iso();
        if iso.has_name_cache.get() {
            let gc_gen = self.gc_collections();
            let mut cache = iso.index_cache.borrow_mut();
            cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
            let key = sx.as_ptr() as usize;
            if let Some(k) = cache.name_slot_idx(key) {
                let cx = &*self;
                let na = cx.na_string();
                let utf8_loc = cx.locale().utf8;
                let val = ch.bind(cx).as_char().unwrap();
                if old_blank && cache.names[k].len == n && !cache.names[k].unindexable {
                    if val == na {
                        let slot = &mut cache.names[k];
                        if slot.first_na.is_none_or(|cur| (idx as u32) < cur) {
                            slot.first_na = Some(idx as u32);
                        }
                    } else if !val.bytes().is_empty() && is_fast_utf8(val, utf8_loc) {
                        let slice = names.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
                        cache.names[k].insert_at(slice, idx, val);
                    } else if !val.bytes().is_empty() {
                        cache.names[k].unindexable = true;
                        cache.names[k].table.clear();
                    }
                } else {
                    cache.names.swap_remove(k);
                    cache.names_next = 0;
                    if cache.names.is_empty() {
                        iso.has_name_cache.set(false);
                    }
                }
            }
        }
        Ok(())
    }

    /// Look up an attribute on `x` by symbol `tag` using `AttrCache`.
    /// Returns `Some(Some(val))` on hit, `Some(None)` on definite miss, or
    /// `None` if `x` is not in `AttrCache`.
    #[inline(always)]
    pub fn get_attrib_cached<'g>(&'g self, x: Ref<'g>, tag: Ref<'g>) -> Option<Option<Ref<'g>>> {
        if !self.iso().has_attr_cache.get() {
            return None;
        }
        self.get_attrib_cached_cold(x, tag)
    }

    #[cold]
    #[inline(never)]
    fn get_attrib_cached_cold<'g>(&'g self, x: Ref<'g>, tag: Ref<'g>) -> Option<Option<Ref<'g>>> {
        let iso = self.iso();
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        let owner = x.sexp();
        let k = cache.attr_slot_idx(owner)?;
        // SAFETY: `owner` is live.
        let head = unsafe { owner.attrib_raw() };
        if cache.attrs[k].head != head {
            cache.attrs.swap_remove(k);
            cache.attrs_next = 0;
            if cache.attrs.is_empty() {
                iso.has_attr_cache.set(false);
            }
            return None;
        }
        let hit = cache.attrs[k].find(tag.sexp());
        // SAFETY: `cell` is a live cons cell of `x`'s attribute list (no GC ran).
        Some(hit.map(|cell| unsafe { Ref::from_sexp(cell.car(), self) }))
    }

    /// Look up an attribute on `x` by exact byte name `which` using `AttrCache`.
    /// Returns `Some((hit_val, max_tag_len))` if `x` is cached, or `None` if not.
    #[inline(always)]
    pub fn lookup_attr_exact<'g>(&'g self, x: Ref<'g>, which: &[u8]) -> Option<(Option<Ref<'g>>, usize)> {
        if !self.iso().has_attr_cache.get() {
            return None;
        }
        self.lookup_attr_exact_cold(x, which)
    }

    #[cold]
    #[inline(never)]
    fn lookup_attr_exact_cold<'g>(&'g self, x: Ref<'g>, which: &[u8]) -> Option<(Option<Ref<'g>>, usize)> {
        let iso = self.iso();
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        let owner = x.sexp();
        let k = cache.attr_slot_idx(owner)?;
        // SAFETY: `owner` is live.
        let head = unsafe { owner.attrib_raw() };
        if cache.attrs[k].head != head {
            cache.attrs.swap_remove(k);
            cache.attrs_next = 0;
            if cache.attrs.is_empty() {
                iso.has_attr_cache.set(false);
            }
            return None;
        }
        let max_len = cache.attrs[k].max_tag_len;
        // SAFETY: read-only symbol lookup on the isolate's core.
        let sym = unsafe { iso.core().find_symbol(which) };
        let val = sym.and_then(|s| cache.attrs[k].find(s)).map(|cell| {
            // SAFETY: live cons cell of `x`'s attribute list.
            unsafe { Ref::from_sexp(cell.car(), self) }
        });
        Some((val, max_len))
    }

    /// Fast-path lookup in `AttrCache` for `Cx::install_attrib`:
    /// returns `Some((existing_cell, tail_cell))` if `x` is cached.
    pub(crate) fn attr_cache_find_for_install(&self, owner: Sexp, tag: Sexp) -> Option<(Option<Sexp>, Sexp)> {
        let iso = self.iso();
        if !iso.has_attr_cache.get() {
            return None;
        }
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        let k = cache.attr_slot_idx(owner)?;
        // SAFETY: `owner` is live.
        let head = unsafe { owner.attrib_raw() };
        if cache.attrs[k].head != head {
            cache.attrs.swap_remove(k);
            cache.attrs_next = 0;
            if cache.attrs.is_empty() {
                iso.has_attr_cache.set(false);
            }
            return None;
        }
        let slot = &cache.attrs[k];
        Some((slot.find(tag), slot.tail))
    }

    /// Record a newly appended attribute cell in `AttrCache` (if `owner` is cached).
    pub(crate) fn attr_cache_note_append(&self, owner: Sexp, tag: Sexp, cell: Sexp, tag_len: usize) {
        let iso = self.iso();
        if !iso.has_attr_cache.get() {
            return;
        }
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        if let Some(k) = cache.attr_slot_idx(owner) {
            let slot = &mut cache.attrs[k];
            slot.tail = cell;
            slot.insert(tag, cell, tag_len);
        }
    }

    /// Populate an `AttrSlot` for `owner` whose attribute list has grown large.
    ///
    /// # Safety
    /// `owner` is a live object of this isolate with a non-empty attribute list.
    pub(crate) unsafe fn attr_cache_populate(&self, owner: Sexp) {
        let iso = self.iso();
        let nil = iso.nil;
        // SAFETY: caller's contract.
        let head = unsafe { owner.attrib_raw() };
        if head == nil {
            return;
        }
        let gc_gen = self.gc_collections();
        let mut cache = iso.index_cache.borrow_mut();
        cache.sync_gc(gc_gen, self.locale().utf8, &iso.has_name_cache, &iso.has_attr_cache);
        if cache.attr_slot_idx(owner).is_some() {
            return;
        }
        // SAFETY: caller's contract.
        let slot = unsafe { AttrSlot::build(owner, head, nil) };
        if cache.attrs.len() < ATTR_SLOTS {
            cache.attrs.push(slot);
        } else {
            let p = cache.attrs_next;
            cache.attrs[p] = slot;
            cache.attrs_next = (p + 1) % ATTR_SLOTS;
        }
        iso.has_attr_cache.set(true);
    }
}
