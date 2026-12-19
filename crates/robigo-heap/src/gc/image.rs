//! A heap image's writer and loader on the heap's side (`crate::image` has
//! the interface, `crate::image::format` the file's bytes): which objects
//! an image holds, where each goes in its range, the tables, and the heap a
//! load makes of them.
//!
//! **What is written.** Every object the root set and the heap's own roots
//! reach: the frozen list, the barrier's log, the pinned lazy-load frames,
//! the precious list, the heap's installed symbols and their PRINTNAMEs,
//! the late freeze's candidates. The process's objects among them (the
//! shared constants, symbols with their name records) are written as
//! copies of the process's; the heap's objects in heap blocks laid out as
//! the allocator lays them out (size class, start bits, counts, cells):
//! immortal objects in one segment, ordinary ones in another, each large
//! object in a chunk of its own.
//!
//! **What a load makes of it.** The image's blocks become chunks of a new
//! heap ([`crate::heap::Chunk::image`]). Its immortal objects stay
//! immortal: never marked, and a block of them is skipped by every sweep,
//! as a block of frozen objects is today. Its ordinary objects start
//! unmarked with their barrier bit clear, and the first collection is a
//! full one (a new heap's first always is), which marks them and arms the
//! barrier of each survivor as it does any old object's. The frozen list,
//! the barrier's log (immortal objects a store logged: their `BARRIER` bit
//! clear), the pins, the late freeze's lists, the search path's snapshot
//! and the notes are the writer's, relocated. A store into an image's
//! frozen object takes the barrier's slow path as before: its block header
//! names the new heap's log.

use super::*;
use crate::heap::{BLOCK_GRANULES, Chunk, LARGE_CELLS_OFF, REMEMBERED_OFF};
use crate::image::format::{Header, Kind, TableReader, TableWriter, word_at};
use crate::image::map::{Mapping, binary_base, object_base};
use crate::image::{LoadReport, Loaded, Miss, Refusal, Spec};
use crate::layout::{elt_size, extptr, sym};
use crate::slots::{KIND_MASK, OFF_META, OFF_SLOTS, SLOT_AUX, SLOT_KEY, SLOT_META, SLOT_SIZE, SLOT_VAL};
use std::collections::VecDeque;

/// A heap block's magic number (`heap.rs`'s blocks).
const BLOCK_MAGIC: u64 = 0x524f4249474f4241;
/// A symbol's bytes (`arena.rs`).
const SYM_BYTES: usize = node::SIZE;
/// Symbols per pseudo block of the symbols' segment.
const SYMS_PER_BLOCK: usize = (BLOCK - DATA_OFF) / SYM_BYTES;
/// The heap state's words in the tables.
const STATE_WORDS: usize = 16;
/// The shared constants' pointer words, by [`crate::shared::OFFSETS`]
/// index: derived from the segment's one list of objects
/// (`shared::OBJECT_KINDS`), so a constant added there is written, checked
/// and relocated here without a copy of the list.
const SHARED_WORDS: [&[usize]; crate::shared::OBJECTS] = crate::shared::POINTER_WORDS;
/// A symbol's pointer words besides its name.
const SYM_WORDS: [usize; 3] = [header::OFF_ATTRIB, sym::OFF_VALUE, sym::OFF_INTERNAL];
/// The shared "" ([`crate::shared::OFFSETS`] index).
const BLANK: usize = crate::shared::BLANK_STRING;

const _: () = assert!(SYM_BYTES.is_multiple_of(GRANULE) && DATA_OFF.is_multiple_of(GRANULE));

/// Where symbol `i` of an image is, from the symbols' segment's start.
fn sym_off(i: usize) -> usize {
    (i / SYMS_PER_BLOCK) * BLOCK + DATA_OFF + (i % SYMS_PER_BLOCK) * SYM_BYTES
}

// ---- the tables ---------------------------------------------------------

/// One segment of the body: offset and length from the body's start, both
/// multiples of a block.
#[derive(Clone, Copy, Debug)]
struct Segment {
    kind: Kind,
    off: usize,
    len: usize,
}

/// One symbol of the tables.
struct SymRow {
    id: u32,
    marker: bool,
    /// its name's offset and length in `Tables::bytes`
    name: (usize, usize),
}

/// An image's tables, checked against its header: every segment in the
/// body, every list's address an object's slot in a segment that may hold
/// it, every count within the tables. Lists are kept as (offset, count)
/// into the bytes.
pub(crate) struct Tables {
    bytes: Vec<u8>,
    link_base: u64,
    body_len: usize,
    segments: Vec<Segment>,
    /// each body block's segment kind (0: in none)
    kinds: Vec<u8>,
    shared_off: usize,
    syms_off: usize,
    syms: Vec<SymRow>,
    bitmap: (usize, usize),
    binary: (usize, usize),
    state: [u64; STATE_WORDS],
    roots: (usize, usize),
    /// the frozen list, as a bitmap of the body's granules (an object's
    /// first granule): an eighth of a list's bytes, and its decoding needs
    /// no check per object
    frozen: (usize, usize),
    /// how many objects it names
    frozen_count: usize,
    logged: (usize, usize),
    precious: (usize, usize),
    pins: (usize, usize),
    late_boundary: (usize, usize),
    late_fetched: (usize, usize),
    path: Option<(usize, usize)>,
    chars: (usize, usize),
    installed: (usize, usize),
    printnames: (usize, usize),
}

/// What an image address is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    /// in a heap segment (frozen, ordinary, large)
    Heap,
    /// shared constant `i`
    Shared(usize),
    /// the tables' symbol `i`
    Symbol(usize),
    /// in a name records' segment
    Name,
}

impl Tables {
    /// The tables of `h`'s image, checked.
    pub(crate) fn parse(h: &Header, bytes: &[u8]) -> Result<Tables, Miss> {
        let body_len = h.body_len as usize;
        let mut r = TableReader::new(bytes);
        let n = r.count(3)?;
        let mut segments = Vec::with_capacity(n);
        let mut kinds = vec![0u8; body_len / BLOCK];
        let mut end = 0usize;
        let (mut shared_off, mut syms) = (None, None);
        for _ in 0..n {
            let kind = Kind::from_word(r.word()?).ok_or(Miss::Table("a segment of no kind"))?;
            let (off, len) = (r.word()? as usize, r.word()? as usize);
            if !off.is_multiple_of(BLOCK) || !len.is_multiple_of(BLOCK) || len == 0 || off < end {
                return Err(Miss::Table("segments overlap, are out of order or are not block-aligned"));
            }
            end = off.checked_add(len).filter(|&e| e <= body_len).ok_or(Miss::Table("a segment past the body"))?;
            kinds[off / BLOCK..end / BLOCK].fill(kind as u8);
            match kind {
                Kind::Shared if shared_off.is_none() && len == BLOCK => shared_off = Some(off),
                Kind::Symbols if syms.is_none() => syms = Some((off, len)),
                Kind::Shared | Kind::Symbols => return Err(Miss::Table("a second or oversized process segment")),
                _ => {}
            }
            segments.push(Segment { kind, off, len });
        }
        let shared_off = shared_off.ok_or(Miss::Table("no shared segment"))?;
        // (the process segments come first: a mapping keeps them, `keep`)
        if segments
            .iter()
            .skip_while(|s| matches!(s.kind, Kind::Shared | Kind::Symbols | Kind::Names))
            .any(|s| matches!(s.kind, Kind::Shared | Kind::Symbols | Kind::Names))
        {
            return Err(Miss::Table("a process segment after the heap's"));
        }
        for o in crate::shared::OFFSETS {
            if r.word()? as usize != o {
                return Err(Miss::Table("the shared objects are not where this build puts them"));
            }
        }
        let (syms_off, syms_len) = syms.unwrap_or((0, 0));
        let n = r.count(4)?;
        if n > 0 && sym_off(n - 1) + SYM_BYTES > syms_len {
            return Err(Miss::Table("more symbols than their segment holds"));
        }
        let mut rows = Vec::with_capacity(n);
        for i in 0..n {
            if r.word()? as usize != syms_off + sym_off(i) {
                return Err(Miss::Table("a symbol is not at its slot"));
            }
            let id = u32::try_from(r.word()?).map_err(|_| Miss::Table("a symbol id past 32 bits"))?;
            // (the arena's next id follows the largest: none follows this)
            if id == u32::MAX {
                return Err(Miss::Table("a symbol id with no id after it"));
            }
            let marker = match r.word()? {
                0 => false,
                1 => true,
                _ => return Err(Miss::Table("a symbol's marker flag")),
            };
            let start = r.position() + 8;
            let name = r.bytes()?;
            rows.push(SymRow { id, marker, name: (start, name.len()) });
        }
        let bitmap = r.span_words()?;
        if bitmap.1 != (body_len / 8).div_ceil(64) {
            return Err(Miss::Table("the bitmap's length is not the body's"));
        }
        let nb = r.count(2)?;
        let binary = (r.position(), nb);
        for _ in 0..nb {
            if r.word()? as usize >= body_len / 8 {
                return Err(Miss::Table("a binary-relative word past the body"));
            }
            r.word()?;
        }
        if r.word()? as usize != STATE_WORDS {
            return Err(Miss::Table("the heap state's length"));
        }
        let mut state = [0u64; STATE_WORDS];
        for s in &mut state {
            *s = r.word()?;
        }
        let roots = r.span_words()?;
        let frozen = r.span_words()?;
        if frozen.1 != body_len / (64 * GRANULE) {
            return Err(Miss::Table("the frozen bitmap's length is not the body's"));
        }
        let logged = r.span_words()?;
        let precious = r.span_words()?;
        let np = r.count(2)?;
        let pins = (r.position(), np);
        for _ in 0..np {
            r.word()?;
            u32::try_from(r.word()?).map_err(|_| Miss::Table("a pin's count past 32 bits"))?;
        }
        let late_boundary = r.span_words()?;
        let late_fetched = r.span_words()?;
        let path = match r.word()? {
            0 => None,
            1 => Some(r.span_words()?),
            _ => return Err(Miss::Table("the search path's flag")),
        };
        let chars = r.span_words()?;
        if !chars.1.is_power_of_two() {
            return Err(Miss::Table("the CHARSXP cache's size is no power of two"));
        }
        let installed = r.span_words()?;
        let np = r.count(2)?;
        let printnames = (r.position(), np);
        for _ in 0..2 * np {
            r.word()?;
        }
        r.done()?;
        let t = Tables {
            bytes: bytes.to_vec(),
            link_base: h.link_base,
            body_len,
            segments,
            kinds,
            shared_off,
            syms_off,
            syms: rows,
            bitmap,
            binary,
            state,
            roots,
            frozen,
            frozen_count: 0,
            logged,
            precious,
            pins,
            late_boundary,
            late_fetched,
            path,
            chars,
            installed,
            printnames,
        };
        let mut t = t;
        t.frozen_count = t.check_frozen()?;
        t.check_lists()?;
        Ok(t)
    }

    #[inline(always)]
    fn w(&self, (start, _): (usize, usize), i: usize) -> u64 {
        word_at(&self.bytes[start..], i)
    }
    fn list(&self, s: (usize, usize)) -> impl Iterator<Item = u64> + '_ {
        (0..s.1).map(move |i| self.w(s, i))
    }
    fn pairs(&self, s: (usize, usize)) -> impl Iterator<Item = (u64, u64)> + '_ {
        (0..s.1).map(move |i| (self.w(s, 2 * i), self.w(s, 2 * i + 1)))
    }
    fn name(&self, i: usize) -> &[u8] {
        let (s, n) = self.syms[i].name;
        &self.bytes[s..s + n]
    }
    fn heap_segments(&self) -> impl Iterator<Item = &Segment> + '_ {
        self.segments.iter().filter(|s| matches!(s.kind, Kind::Frozen | Kind::Ordinary | Kind::Large))
    }
    /// The bytes from the body's start that hold process objects (the
    /// process segments come first).
    fn process_end(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| matches!(s.kind, Kind::Shared | Kind::Symbols | Kind::Names))
            .map(|s| s.off + s.len)
            .max()
            .unwrap_or(0)
    }

    /// What image address `a` is, if it can name an object's slot.
    fn target(&self, a: u64) -> Option<Target> {
        let off = usize::try_from(a.checked_sub(self.link_base)?).ok()?;
        if off >= self.body_len || !off.is_multiple_of(GRANULE) || off % BLOCK < DATA_OFF {
            return None;
        }
        Some(match Kind::from_word(self.kinds[off / BLOCK] as u64)? {
            Kind::Shared => Target::Shared(crate::shared::OFFSETS.iter().position(|&o| self.shared_off + o == off)?),
            Kind::Symbols => {
                let rel = off - self.syms_off;
                let r = rel % BLOCK - DATA_OFF;
                let i = (rel / BLOCK) * SYMS_PER_BLOCK + r / SYM_BYTES;
                if !r.is_multiple_of(SYM_BYTES) || i >= self.syms.len() {
                    return None;
                }
                Target::Symbol(i)
            }
            Kind::Names => Target::Name,
            Kind::Frozen | Kind::Ordinary | Kind::Large => Target::Heap,
        })
    }

    /// The frozen bitmap names granules of heap blocks past their headers
    /// only (64 of its words to a block: a block's first word and the
    /// low bits of its second cover the header); how many it names.
    fn check_frozen(&self) -> Result<usize, Miss> {
        const HEADER_BITS: usize = DATA_OFF / GRANULE;
        const _: () = assert!(BLOCK / GRANULE == 64 * 64 && HEADER_BITS > 64 && HEADER_BITS < 128);
        let mut n = 0;
        for i in 0..self.frozen.1 {
            let w = self.w(self.frozen, i);
            if w == 0 {
                continue;
            }
            let heap = matches!(self.kinds[i / 64], k if k == Kind::Frozen as u8 || k == Kind::Ordinary as u8 || k == Kind::Large as u8);
            let header = match i % 64 {
                0 => w,
                1 => w & ((1 << (HEADER_BITS - 64)) - 1),
                _ => 0,
            };
            if !heap || header != 0 {
                return Err(Miss::Table("the frozen bitmap names a granule outside the heap's objects"));
            }
            n += w.count_ones() as usize;
        }
        Ok(n)
    }

    /// Every address a list names is a slot of a kind the list may hold,
    /// so that even a forged table (its checksum recomputed) makes the heap
    /// read nothing outside the image's segments.
    fn check_lists(&self) -> Result<(), Miss> {
        let heap = |a: u64| self.target(a) == Some(Target::Heap);
        let string = |a: u64| matches!(self.target(a), Some(Target::Heap | Target::Shared(BLANK)));
        let object = |a: u64| matches!(self.target(a), Some(Target::Heap | Target::Shared(_) | Target::Symbol(_)));
        let bad = Miss::Table("a list names an address outside the image's objects");
        if !self.list(self.roots).all(|a| a == 0 || object(a)) {
            return Err(bad);
        }
        for s in [self.logged, self.precious, self.late_boundary, self.late_fetched] {
            if !self.list(s).all(heap) {
                return Err(bad);
            }
        }
        if self.path.is_some_and(|p| !self.list(p).all(heap)) || !self.pairs(self.pins).all(|(a, _)| heap(a)) {
            return Err(bad);
        }
        if !self.list(self.chars).all(|a| a == 0 || string(a)) {
            return Err(bad);
        }
        if !self.list(self.installed).all(|i| (i as usize) < self.syms.len() && !self.syms[i as usize].marker) {
            return Err(Miss::Table("an installed symbol out of range"));
        }
        if !self.pairs(self.printnames).all(|(i, c)| (i as usize) < self.syms.len() && string(c)) {
            return Err(Miss::Table("a PRINTNAME out of range"));
        }
        Ok(())
    }
}

/// What the environment allows, before anything is mapped: the moving
/// collector refuses an image, and a frozen heap needs the freeze.
pub(crate) fn preflight(t: &Tables) -> Result<(), Miss> {
    if mover::policy_from_env().is_some() {
        return Err(Miss::Mover);
    }
    if t.frozen_count != 0 && !freeze_from_env() {
        return Err(Miss::FreezeOff);
    }
    Ok(())
}

/// Store `v`, an address, in the body's word `p` as a pointer: the same
/// bits, and under Miri the provenance of the allocation it points into
/// (one the loader exposed: the body, the process's objects), so that the
/// heap's pointer reads of the word are valid there too. The whole 64-bit
/// word ([`crate::put_ptr_word`], D1): on a 32-bit target the address and a
/// zero high half. A value no address of this target can be (only a
/// damaged body's, on a 32-bit target) is stored as the bits it is.
///
/// # Safety
/// `p` is a writable, aligned word.
#[inline(always)]
unsafe fn put_word(p: *mut u64, v: u64) {
    // SAFETY: the caller's.
    unsafe {
        match usize::try_from(v) {
            Ok(a) => crate::put_ptr_word(p.cast(), std::ptr::with_exposed_provenance_mut(a)),
            Err(_) => *p = v,
        }
    }
}

/// Rewrite each word that `bitmap` names (little-endian u64 words, a bit a
/// word from `from` on) and whose value is in `[link, link + len)` to
/// `f(value)`; the count rewritten.
///
/// # Safety
/// Every word a set bit names is a writable `u64` inside the body.
#[inline(always)]
unsafe fn relocate(bitmap: &[u8], from: *mut u8, link: u64, len: u64, f: impl Fn(u64) -> u64) -> usize {
    let mut n = 0;
    for (bw, chunk) in bitmap.chunks_exact(8).enumerate() {
        let mut bits = u64::from_le_bytes(chunk.try_into().unwrap());
        while bits != 0 {
            let off = 8 * (bw * 64 + bits.trailing_zeros() as usize);
            bits &= bits - 1;
            // SAFETY: the caller's.
            unsafe {
                let p = from.add(off) as *mut u64;
                let v = *p;
                if v.wrapping_sub(link) < len {
                    put_word(p, f(v));
                    n += 1;
                }
            }
        }
    }
    n
}

// ---- the load ----------------------------------------------------------

/// Make a heap of the image whose checked tables are `t` and whose body is
/// `m` (at the link address if `fixed`).
///
/// Nothing reaches the process (the shared constants, the symbol arena)
/// until every check has passed: a miss leaves the process as it was.
///
/// # Safety
/// `m` holds the body of the image `t` was read from, as it was written
/// (the body is not checksummed: a damaged body is a damaged heap).
pub(crate) unsafe fn install(t: Tables, mut m: Mapping, fixed: bool) -> Result<Loaded, Miss> {
    debug_assert_eq!(m.len(), t.body_len);
    let base = m.base() as usize;
    let delta = (base as u64).wrapping_sub(t.link_base);
    let body = m.base();
    // (each use below: `off` is word-aligned and below the body's length,
    // an offset the tables' checks or the writer's layout bound)
    let rd = |off: usize| -> u64 {
        // SAFETY: a word of the body (above).
        unsafe { *(body.add(off) as *const u64) }
    };
    // SAFETY: a word of the body (above).
    let wr = |off: usize, v: u64| unsafe {
        let p = body.add(off) as *mut u64;
        // (written only when it changes: a page no load writes stays the
        // file's, shared with every process that maps it)
        if *p != v || cfg!(miri) {
            put_word(p, v);
        }
    };
    let mut report = LoadReport { fixed, body_bytes: t.body_len, ..Default::default() };

    // -- checks: nothing written yet
    for i in 0..t.syms.len() {
        let s = t.syms_off + sym_off(i);
        if rd(s) as u8 != SYMSXP {
            return Err(Miss::Table("a symbol's copy is not a symbol"));
        }
        let name = t.name(i);
        let car = rd(s + sym::OFF_PRINTNAME);
        let ok = match t.target(car) {
            // a marker's name is the shared ""
            Some(Target::Shared(BLANK)) => name.is_empty(),
            Some(Target::Name) => {
                let off = (car - t.link_base) as usize;
                off.checked_add(charsxp::OFF_DATA + name.len() + 1).is_some_and(|e| e <= t.body_len)
                    && rd(off + charsxp::OFF_LEN) == name.len() as u64
                    && rd(off + charsxp::OFF_HASH) as u32 == hash_bytes(name)
                    // SAFETY: inside the body (checked just above).
                    && unsafe { std::slice::from_raw_parts(body.add(off + charsxp::OFF_DATA), name.len()) } == name
            }
            _ => false,
        };
        if !ok || !SYM_WORDS.iter().all(|&o| matches!(t.target(rd(s + o)), Some(Target::Heap | Target::Shared(_)))) {
            return Err(Miss::Table("a symbol's copy is not its table row"));
        }
    }
    for (k, offs) in SHARED_WORDS.iter().enumerate() {
        let o = t.shared_off + crate::shared::OFFSETS[k];
        if !offs.iter().all(|&f| matches!(t.target(rd(o + f)), Some(Target::Shared(_)))) {
            return Err(Miss::Table("a shared constant's copy points outside its segment"));
        }
    }
    for seg in t.heap_segments().filter(|s| s.kind != Kind::Large) {
        for b in (seg.off..seg.off + seg.len).step_by(BLOCK) {
            let h = body.wrapping_add(b) as *const Block;
            // SAFETY: a block's header inside the body.
            let ok = unsafe {
                (*h).magic == BLOCK_MAGIC
                    && ((*h).class as usize) < SIZES.len()
                    && (*h).bump_next <= BLOCK_GRANULES
                    && (*h).live_objects <= (*h).bump_next
            };
            if !ok {
                return Err(Miss::Table("a heap block's header is damaged"));
            }
        }
    }

    // -- the process segments' pseudo headers name "shared" (an address of
    // this binary), before any of their objects is published
    let id = crate::shared::id_word() as u64;
    for seg in t.segments.iter().filter(|s| matches!(s.kind, Kind::Shared | Kind::Symbols | Kind::Names)) {
        let step = if seg.kind == Kind::Names { seg.len } else { BLOCK };
        for b in (seg.off..seg.off + seg.len).step_by(step) {
            wr(b + REMEMBERED_OFF, id);
        }
    }

    // -- the shared constants: this image's if the process has none yet
    let mut shared_adopted = false;
    if !crate::shared::made() {
        for (k, offs) in SHARED_WORDS.iter().enumerate() {
            let o = t.shared_off + crate::shared::OFFSETS[k];
            for &f in *offs {
                wr(o + f, rd(o + f).wrapping_add(delta));
            }
        }
        // SAFETY: the segment's copy, relocated; kept from here on.
        shared_adopted = unsafe { crate::shared::adopt(body.add(t.shared_off)) };
        if shared_adopted {
            m.keep(t.shared_off + BLOCK);
        }
    }
    report.shared_adopted = shared_adopted;
    let proc_shared = crate::shared::shared().all();
    let shared_word = |k: usize, tag: u64| -> u64 {
        if shared_adopted {
            (base + t.shared_off + crate::shared::OFFSETS[k]) as u64 | tag
        } else {
            proc_shared[k].addr() as u64 | tag
        }
    };

    // -- the symbols: their copies' words relocated, then the arena takes
    // the names it does not have
    for i in 0..t.syms.len() {
        let s = t.syms_off + sym_off(i);
        for o in [sym::OFF_PRINTNAME, header::OFF_ATTRIB, sym::OFF_VALUE, sym::OFF_INTERNAL] {
            let v = rd(s + o);
            wr(
                s + o,
                match t.target(v) {
                    Some(Target::Shared(k)) => shared_word(k, 0),
                    _ => v.wrapping_add(delta),
                },
            );
        }
    }
    let rows: Vec<crate::arena::ImageSymbol<'_>> = (0..t.syms.len())
        .map(|i| crate::arena::ImageSymbol {
            // SAFETY: the symbol's slot in the body.
            copy: unsafe { Sexp::from_ptr(body.add(t.syms_off + sym_off(i))) },
            name: t.name(i),
            id: t.syms[i].id,
            marker: t.syms[i].marker,
        })
        .collect();
    // SAFETY: each copy is complete and relocated, its name record checked
    // against the tables; what is adopted is kept from here on.
    let adopted = unsafe { crate::arena::adopt(&rows) };
    drop(rows);
    if adopted.adopted > 0 {
        m.keep(t.process_end());
    }
    report.symbols_adopted = adopted.adopted;
    report.symbols_existing = t.syms.len() - adopted.adopted;
    report.ids_changed = adopted.ids_changed;
    let finals = adopted.symbols;

    // the translation of an image word; a tag in the low bits (a slot key's
    // kind) is kept. A word outside the image is left as it is.
    let translate = |v: u64| -> u64 {
        let tag = v & KIND_MASK;
        match t.target(v & !KIND_MASK) {
            Some(Target::Heap | Target::Name) => v.wrapping_add(delta),
            Some(Target::Shared(k)) => shared_word(k, tag),
            Some(Target::Symbol(i)) => finals[i].addr() as u64 | tag,
            None => v,
        }
    };

    // -- the heap segments' pointer words, by the bitmap. When the process
    // took over the image's constants and symbols where they are (a fresh
    // process), every word into the image moves by the same delta, and by
    // none at the link address: nothing to rewrite then.
    let uniform = shared_adopted && (0..t.syms.len()).all(|i| finals[i].addr() == base + t.syms_off + sym_off(i));
    if !(uniform && delta == 0) {
        let (link, len) = (t.link_base, t.body_len as u64);
        let mut n = 0usize;
        for seg in t.heap_segments() {
            // (a segment is whole blocks: whole bitmap words)
            let first = seg.off / 512;
            let words = &t.bytes[t.bitmap.0 + 8 * first..t.bitmap.0 + 8 * ((seg.off + seg.len) / 512)];
            // SAFETY: each word the bitmap names is a word of the segment,
            // inside the body (parse() checked the bitmap's length).
            n += unsafe {
                let from = body.add(8 * 64 * first);
                if uniform {
                    // the common case, in a loop of its own: every target
                    // moved by the same delta
                    relocate(words, from, link, len, |v| v.wrapping_add(delta))
                } else {
                    relocate(words, from, link, len, translate)
                }
            };
        }
        report.words_rewritten = n;
    }

    // -- binary-relative words: an address of this binary, at every load
    let bin = binary_base() as u64;
    for (wi, off) in t.pairs(t.binary) {
        wr(8 * wi as usize, bin.wrapping_add(off));
    }
    report.binary_words = t.binary.1;

    // -- the heap: a new core, the image's blocks its chunks
    let mut core = Core::new();
    let rem = &*core.remembered as *const Remembered as u64;
    for seg in t.heap_segments() {
        let cbase = base + seg.off;
        if seg.kind == Kind::Large {
            wr(seg.off + REMEMBERED_OFF, rem);
        } else {
            for b in (seg.off..seg.off + seg.len).step_by(BLOCK) {
                wr(b + std::mem::offset_of!(Block, remembered), rem);
                wr(b + std::mem::offset_of!(Block, chunk_base), cbase as u64);
            }
        }
        core.heap.add_image_chunk(Chunk {
            base: cbase,
            end: cbase + seg.len,
            large: seg.kind == Kind::Large,
            claimed: (seg.len / BLOCK) as u32,
            image: true,
        });
    }
    // (uniform: every image object is where the image put it, so each
    // list's address just moves by the delta, with no lookup)
    let tr = |a: u64| if uniform { a.wrapping_add(delta) } else { translate(a) };
    // SAFETY: a list's address was checked to name a slot of the image's
    // objects (or a process object); translated, it names that object
    // where it is now.
    let obj = |a: u64| unsafe { Sexp::from_ptr(std::ptr::with_exposed_provenance_mut(tr(a) as usize)) };
    let s = &t.state;
    let (heap_objects, immortal_objects) = (s[6] as usize, s[7] as usize);
    report.immortal_objects = immortal_objects;
    report.ordinary_objects = heap_objects.saturating_sub(immortal_objects);
    let mut frozen = Vec::with_capacity(t.frozen_count);
    for i in 0..t.frozen.1 {
        let mut w = t.w(t.frozen, i);
        while w != 0 {
            let g = i * 64 + w.trailing_zeros() as usize;
            w &= w - 1;
            // SAFETY: a granule of a heap block past its header (the
            // bitmap's check): an object's first, as the writer wrote it.
            frozen.push(unsafe { Sexp::from_ptr(body.add(g * GRANULE)) });
        }
    }
    core.frozen = frozen;
    // SAFETY: nothing borrows the logs: no collection nor store has run on
    // this heap.
    unsafe {
        *core.remembered.0.get() = t.list(t.logged).map(obj).collect();
        *core.remembered.2.get() = t.pairs(t.pins).map(|(a, c)| (obj(a), c as u32)).collect();
    }
    core.remembered.1.set(s[3] as u8);
    core.remembered.3.on.set(s[2] != 0);
    core.late.boundary = t.list(t.late_boundary).map(obj).collect();
    core.late.fetched = t.list(t.late_fetched).map(obj).collect();
    core.path_snapshot = t.path.map(|p| t.list(p).map(|a| tr(a) as usize).collect());
    core.precious = t.list(t.precious).map(obj).collect();
    // SAFETY: the cache's entries are CHARSXPs of this heap or the shared
    // "" (the writer's; the lists' checks).
    core.chars = unsafe {
        crate::chars::CharTable::from_slots(t.list(t.chars).map(|a| if a == 0 { Sexp::NULL } else { obj(a) }).collect())
    };
    core.immortal_chars = s[4] as usize;
    for i in t.list(t.installed) {
        let sy = finals[i as usize];
        // SAFETY: a published symbol; inserted once (a name listed twice
        // in a forged table is found and skipped).
        unsafe {
            if core.syms.find(sy.sym_name_hash(), sy.sym_name_bytes()).is_none() {
                core.syms.insert(sy);
            }
        }
    }
    for (i, c) in t.pairs(t.printnames) {
        // SAFETY: a symbol, and an immortal CHARSXP of this heap or shared.
        unsafe { core.set_printname(finals[i as usize], obj(c)) };
    }
    core.arena_nodes = s[5] as usize;
    core.boundary_done = s[1] != 0;
    // the image's ordinary objects load young: unmarked, their barrier not
    // armed. The first collection is a full one (a new heap's first always
    // is; this says so for the image too), which marks them and arms the
    // barrier of each survivor, so they are old from then on. The test
    // `a_loaded_heaps_first_collection_is_full_and_leaves_its_ordinary_survivors_old`
    // pins it; the ledger's "Generation on load" has why and what it costs.
    core.next_major = true;
    core.sizes.nodes_in_use += heap_objects + core.arena_nodes;
    core.sizes.valloc += s[8] as usize;
    core.sizes.set_image_words([s[9], s[10], s[11], s[12], s[13], s[14]]);
    // a new move epoch, one past the writer's, at every load: the writer
    // lays every object out anew in the image's range, so no object is at
    // the address it had when a table of the writer's heap was keyed on it,
    // even at the link address. An address-keyed table (an `R_hashtab`,
    // whose stamp is an epoch tag the image keeps as written) then rehashes
    // at its first use.
    core.move_epoch_base = s[15].wrapping_add(1);
    core.retrigger();
    let roots = t.list(t.roots).map(|a| if a == 0 { Sexp::NULL } else { obj(a) }).collect();
    core.image = Some(m);
    Ok(Loaded { core, roots, report })
}

// ---- the writer --------------------------------------------------------

/// The bytes of `x`'s slot of `slot` bytes that hold the object: a standard
/// vector's header and its `length` elements (a CHARSXP's with its NUL),
/// any other object's whole slot. The rest (a slot's padding, a growable
/// vector's spare capacity) the heap may never have written: the image has
/// zeros there, so its bytes are a function of the graph alone.
///
/// # Safety
/// `x` is a live object.
unsafe fn defined_bytes(x: Sexp, slot: usize) -> usize {
    // SAFETY: the caller's.
    unsafe {
        let t = x.typ();
        if x.flags() & flags::ALTREP != 0 || !is_vector_type(t) {
            return slot;
        }
        let n = data_off(t) + x.std_len() as usize * elt_size(t) + (t == CHARSXP) as usize;
        n.min(slot)
    }
}

/// A heap object to write.
struct Obj {
    src: Sexp,
    immortal: bool,
    /// a small or medium object's size class; `None`: large
    class: Option<usize>,
    /// the bytes copied: the class's slot, or the large chunk past its
    /// header
    bytes: usize,
    /// its offset in the body, once laid out
    off: usize,
}

/// How the writer's walk saw an object.
#[derive(Clone, Copy)]
enum Seen {
    Heap(usize),
    Shared(usize),
    Symbol(usize),
}

/// A visitor that collects each edge's value.
struct Values<'a>(&'a mut Vec<Sexp>);

impl Visitor for Values<'_> {
    fn edge(&mut self, e: &mut Sexp) {
        self.0.push(*e);
    }
}

/// A visitor that collects each edge's offset in its object and value.
struct Fields<'a> {
    base: usize,
    out: &'a mut Vec<(usize, Sexp)>,
}

impl Visitor for Fields<'_> {
    fn edge(&mut self, e: &mut Sexp) {
        self.out.push((e as *mut Sexp as usize - self.base, *e));
    }
}

/// The writer's walk: every object reached, classified, in the order
/// reached.
struct Walk {
    seen: HashMap<usize, Seen, BuildFx>,
    objs: Vec<Obj>,
    syms: Vec<Sexp>,
    queue: VecDeque<usize>,
    shared_base: usize,
    bin: usize,
    heap_id: crate::HeapId,
}

impl Walk {
    /// Reach `x`: classified the first time, refused if it cannot be
    /// written.
    ///
    /// # Safety
    /// `x` is null or a live object.
    unsafe fn reach(&mut self, core: &Core, x: Sexp) -> Result<(), Refusal> {
        if x.is_null() || self.seen.contains_key(&x.addr()) {
            return Ok(());
        }
        let a = x.addr();
        if a >= self.shared_base && a < self.shared_base + crate::shared::SEGMENT {
            let k =
                crate::shared::OFFSETS.iter().position(|&o| self.shared_base + o == a).ok_or(Refusal::ForeignObject)?;
            self.seen.insert(a, Seen::Shared(k));
            return Ok(());
        }
        // SAFETY: the caller's contract.
        unsafe {
            let hid = x.heap_id();
            if hid.is_shared() {
                if x.typ() != SYMSXP {
                    return Err(Refusal::ForeignObject);
                }
                self.seen.insert(a, Seen::Symbol(self.syms.len()));
                self.syms.push(x);
                return Ok(());
            }
            if hid != self.heap_id {
                return Err(Refusal::ForeignObject);
            }
            let (t, f, e) = (x.typ(), x.flags(), x.extra());
            if t == POISON_TYPE {
                return Err(Refusal::Collecting);
            }
            if f & flags::EXTDATA != 0 {
                return Err(Refusal::ExternalData);
            }
            if t == WEAKREFSXP {
                return Err(Refusal::WeakReference);
            }
            if f & flags::ALTREP != 0 && e & crate::extra::vector::OWN_ALTREP == 0 {
                return Err(Refusal::PackageAltrep);
            }
            if t == VECSXP && f & flags::ALTREP == 0 && e & crate::extra::code::WEAK_CACHE != 0 {
                return Err(Refusal::WeakCache);
            }
            if t == EXTPTRSXP {
                let p = x.sexp_at(extptr::OFF_ADDR).addr();
                if e & crate::extra::extptr::EPOCH_TAG != 0 {
                    // a move-epoch tag (`R_hashtab`'s stamp), written as it
                    // is: a load that moves objects starts a new epoch, so
                    // the stamp no longer matches and the table rehashes
                    if p & 1 == 0 {
                        return Err(Refusal::ExternalPointer);
                    }
                } else if p != 0 && object_base(p) != Some(self.bin) {
                    return Err(Refusal::ExternalPointer);
                }
            }
            let b = core.heap.block_of(x.0);
            let (class, bytes) = if (*b).magic == BLOCK_MAGIC {
                let c = (*b).class as usize;
                (Some(c), SIZES[c])
            } else {
                let c = core.heap.chunk_of(b as usize).ok_or(Refusal::ForeignObject)?;
                (None, c.end - c.base - DATA_OFF)
            };
            self.seen.insert(a, Seen::Heap(self.objs.len()));
            self.queue.push_back(self.objs.len());
            self.objs.push(Obj { src: x, immortal: f & flags::IMMORTAL != 0, class, bytes, off: 0 });
        }
        Ok(())
    }
}

/// A slot frame's keyed slots: each key's offset, symbol and kind.
///
/// # Safety
/// `x` is a live ENVSXP with `flags::SLOTS`.
unsafe fn slot_keys(x: Sexp) -> Vec<(usize, Sexp, u64)> {
    // SAFETY: the caller's contract: the slot map describes the object, and
    // a keyed slot's key is a symbol's address with its kind.
    unsafe {
        let cap = *(x.0.add(OFF_META) as *const u64) as u32 as usize;
        (0..cap)
            .filter_map(|i| {
                let off = OFF_SLOTS + i * SLOT_SIZE + SLOT_KEY;
                let k = *(x.0.add(off) as *const u64);
                let s = k & !KIND_MASK;
                (s != 0).then(|| (off, Sexp::from_ptr(s as usize as *mut u8), k & KIND_MASK))
            })
            .collect()
    }
}

/// Whether `x` is a slot frame or overflow block.
///
/// # Safety
/// `x` is live.
unsafe fn is_slots(x: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { x.typ() == ENVSXP && x.flags() & flags::SLOTS != 0 }
}

impl Core {
    /// The bytes of an image of this heap ([`crate::image`]) for `spec`'s
    /// range: its frozen and other immortal objects, and every object
    /// `roots` and the heap's own roots reach.
    /// [`crate::image::Loaded::roots`] gives back `roots`' edges in the
    /// order its trace shows them. The heap is not changed.
    ///
    /// Refused, naming the kind, when the heap holds an object an image
    /// cannot hold ([`Refusal`]).
    ///
    /// # Safety
    /// Outside a collection; every edge `roots` shows is null or a live
    /// object of this heap or the process's, as for [`Core::collect`].
    pub unsafe fn write_image<R: Trace + ?Sized>(&mut self, roots: &mut R, spec: &Spec) -> Result<Vec<u8>, Refusal> {
        if self.gc_move {
            return Err(Refusal::Mover);
        }
        if self.collecting || self.poisoned {
            return Err(Refusal::Collecting);
        }
        if self.boot_boundary.is_some() || !self.pending_unfreeze.is_empty() {
            return Err(Refusal::PendingCollection);
        }
        if self.weak_refs.iter().any(|w| !w.is_null()) {
            return Err(Refusal::WeakReference);
        }
        if spec.base == 0
            || !spec.base.is_multiple_of(BLOCK)
            || !spec.span.is_multiple_of(BLOCK)
            || spec.base.checked_add(spec.span).is_none_or(|e| e as u64 > 1 << 47)
        {
            return Err(Refusal::BadRange);
        }
        let sh = crate::shared::shared();
        let mut w = Walk {
            seen: HashMap::default(),
            objs: Vec::new(),
            syms: Vec::new(),
            queue: VecDeque::new(),
            shared_base: sh.segment_base(),
            bin: binary_base(),
            heap_id: self.id(),
        };
        let mut root_vals = Vec::new();
        roots.trace(&mut Values(&mut root_vals));
        // SAFETY: a thawed object on the frozen list is live (`freeze.rs`
        // reads it the same way).
        let frozen: Vec<Sexp> =
            self.frozen.iter().copied().filter(|f| unsafe { f.flags() } & flags::FROZEN != 0).collect();
        // SAFETY: no collection runs, so nothing else borrows the logs.
        let (logged, pins) = unsafe { ((*self.remembered.0.get()).clone(), (*self.remembered.2.get()).clone()) };
        let installed: Vec<Sexp> = self.syms.iter().collect();
        // SAFETY: the caller's contract for `roots`; the heap's lists hold
        // live objects (their own contracts), and a live object's traced
        // fields and a symbol's words are null or live.
        unsafe {
            for x in sh.all() {
                w.reach(self, x)?;
            }
            for &x in root_vals
                .iter()
                .chain(&frozen)
                .chain(&logged)
                .chain(pins.iter().map(|p| &p.0))
                .chain(&self.precious)
                .chain(&self.late.boundary)
                .chain(&installed)
            {
                w.reach(self, x)?;
            }
            // the walk: each object's edges; each symbol's words and this
            // heap's PRINTNAME of it
            let mut edges = Vec::new();
            let mut sym_done = 0;
            loop {
                while let Some(i) = w.queue.pop_front() {
                    let x = w.objs[i].src;
                    edges.clear();
                    x.trace_fields(&mut Values(&mut edges));
                    if is_slots(x) {
                        edges.extend(slot_keys(x).into_iter().map(|k| k.1));
                    }
                    for &e in &edges {
                        w.reach(self, e)?;
                    }
                }
                if sym_done == w.syms.len() {
                    break;
                }
                while sym_done < w.syms.len() {
                    let s = w.syms[sym_done];
                    sym_done += 1;
                    for o in SYM_WORDS {
                        w.reach(self, s.sexp_at(o))?;
                    }
                    if self.has_printname(s) {
                        w.reach(self, self.printname(s))?;
                    }
                }
            }
        }

        // -- the layout: shared, symbols, names, then the heap's blocks
        let mut segs: Vec<(Kind, usize, usize)> = vec![(Kind::Shared, 0, BLOCK)];
        let mut at = BLOCK;
        let syms_off = at;
        if !w.syms.is_empty() {
            let len = w.syms.len().div_ceil(SYMS_PER_BLOCK) * BLOCK;
            segs.push((Kind::Symbols, at, len));
            at += len;
        }
        // names: packed in one-block segments, a long one in its own; a
        // marker's is the shared ""
        let mut name_off: Vec<Option<usize>> = Vec::with_capacity(w.syms.len());
        let mut open: Option<(usize, usize)> = None; // (segment, next free)
        for &s in &w.syms {
            // SAFETY: a live symbol.
            let (car, len) = unsafe { (s.sexp_at(sym::OFF_PRINTNAME), s.sym_name_bytes().len()) };
            if matches!(w.seen.get(&car.addr()), Some(Seen::Shared(_))) {
                name_off.push(None);
                continue;
            }
            let size = charsxp_bytes(len);
            match open {
                Some((seg, next)) if next + size <= seg + BLOCK => {
                    name_off.push(Some(next));
                    open = Some((seg, next + size));
                }
                _ => {
                    let len = (DATA_OFF + size).div_ceil(BLOCK) * BLOCK;
                    segs.push((Kind::Names, at, len));
                    name_off.push(Some(at + DATA_OFF));
                    open = (len == BLOCK).then_some((at, at + DATA_OFF + size));
                    at += len;
                }
            }
        }
        // heap blocks: immortal objects, then ordinary ones; by class, in
        // the order reached
        let mut blocks: Vec<(usize, usize, Vec<usize>)> = Vec::new(); // (offset, class, objects)
        for immortal in [true, false] {
            let start = at;
            let mut by_class: Vec<Vec<usize>> = vec![Vec::new(); SIZES.len()];
            for (i, o) in w.objs.iter().enumerate() {
                if o.immortal == immortal
                    && let Some(c) = o.class
                {
                    by_class[c].push(i);
                }
            }
            for (ci, members) in by_class.into_iter().enumerate() {
                let per = BLOCK_GRANULES as usize / (SIZES[ci] / GRANULE);
                for chunk in members.chunks(per) {
                    for (k, &i) in chunk.iter().enumerate() {
                        w.objs[i].off = at + DATA_OFF + k * SIZES[ci];
                    }
                    blocks.push((at, ci, chunk.to_vec()));
                    at += BLOCK;
                }
            }
            if at > start {
                segs.push((if immortal { Kind::Frozen } else { Kind::Ordinary }, start, at - start));
            }
        }
        let mut large = Vec::new();
        for (i, o) in w.objs.iter_mut().enumerate() {
            if o.class.is_none() {
                let len = (DATA_OFF + o.bytes).div_ceil(BLOCK) * BLOCK;
                o.off = at + DATA_OFF;
                segs.push((Kind::Large, at, len));
                large.push(i);
                at += len;
            }
        }
        let body_len = at;
        if body_len > spec.span {
            return Err(Refusal::TooLarge { bytes: body_len, span: spec.span });
        }

        // where each object goes
        let link = spec.base;
        let mut map: HashMap<usize, u64, BuildFx> = HashMap::default();
        map.reserve(w.seen.len());
        for (&a, s) in &w.seen {
            let off = match *s {
                Seen::Heap(i) => w.objs[i].off,
                Seen::Shared(k) => crate::shared::OFFSETS[k],
                Seen::Symbol(i) => syms_off + sym_off(i),
            };
            map.insert(a, (link + off) as u64);
        }
        let to = |v: Sexp| -> u64 { if v.is_null() { 0 } else { map[&v.addr()] } };

        // -- the body
        let mut body = vec![0u64; body_len / 8];
        let mut bitmap = vec![0u64; (body_len / 8).div_ceil(64)];
        let bp = body.as_mut_ptr() as *mut u8;
        let mut binary: Vec<(u64, u64)> = Vec::new();
        let mut valloc = 0usize;
        // SAFETY: every write is inside `body` (the layout's offsets); every
        // read is of a live object's bytes (the walk's).
        unsafe {
            let set = |off: usize, v: u64, bitmap: &mut [u64]| {
                *(bp.add(off) as *mut u64) = v;
                if v != 0 {
                    bitmap[off / 512] |= 1 << ((off / 8) % 64);
                }
            };
            // the shared segment: the process's, its words naming the copy
            std::ptr::copy_nonoverlapping(w.shared_base as *const u8, bp, crate::shared::SEGMENT);
            *(bp.add(REMEMBERED_OFF) as *mut u64) = 0;
            for (k, offs) in SHARED_WORDS.iter().enumerate() {
                let o = crate::shared::OFFSETS[k];
                for &f in *offs {
                    set(o + f, to(Sexp::of((w.shared_base + o) as *mut u8).sexp_at(f)), &mut bitmap);
                }
            }
            // symbols and their names
            for (i, &s) in w.syms.iter().enumerate() {
                let off = syms_off + sym_off(i);
                std::ptr::copy_nonoverlapping(s.0, bp.add(off), SYM_BYTES);
                for f in SYM_WORDS {
                    set(off + f, to(s.sexp_at(f)), &mut bitmap);
                }
                let car = s.sexp_at(sym::OFF_PRINTNAME);
                match name_off[i] {
                    None => set(off + sym::OFF_PRINTNAME, to(car), &mut bitmap),
                    Some(n) => {
                        set(off + sym::OFF_PRINTNAME, (link + n) as u64, &mut bitmap);
                        std::ptr::copy_nonoverlapping(
                            car.0,
                            bp.add(n),
                            defined_bytes(car, charsxp_bytes(s.sym_name_bytes().len())),
                        );
                    }
                }
            }
            // heap objects
            let mut fields = Vec::new();
            for o in &w.objs {
                let x = o.src;
                let d = bp.add(o.off);
                std::ptr::copy_nonoverlapping(x.0, d, defined_bytes(x, o.bytes));
                if !o.immortal {
                    // its barrier is armed by the first collection's marking
                    *d.add(header::OFF_FLAGS) &= !flags::BARRIER;
                }
                fields.clear();
                x.trace_fields(&mut Fields { base: x.addr(), out: &mut fields });
                for &(f, v) in &fields {
                    set(o.off + f, to(v), &mut bitmap);
                }
                if is_slots(x) {
                    for (f, s, kind) in slot_keys(x) {
                        set(o.off + f, to(s) | kind, &mut bitmap);
                    }
                }
                if x.typ() == EXTPTRSXP && x.extptr_epoch().is_none() {
                    let p = x.sexp_at(extptr::OFF_ADDR).addr();
                    if p != 0 {
                        binary.push((((o.off + extptr::OFF_ADDR) / 8) as u64, p.wrapping_sub(w.bin) as u64));
                    }
                }
            }
            // heap block headers, as the allocator keeps them
            for (off, ci, members) in &blocks {
                let mut h = Block {
                    magic: BLOCK_MAGIC,
                    class: *ci as u8,
                    owner: OWNER_NONE,
                    sticky_listed: 0,
                    boot: 0,
                    live_objects: members.len() as u32,
                    bump_next: (members.len() * SIZES[*ci] / GRANULE) as u32,
                    granules: BLOCK_GRANULES,
                    freelist: std::ptr::null_mut(),
                    #[cfg(target_pointer_width = "32")]
                    freelist_hi: 0,
                    chunk_base: std::ptr::null_mut(),
                    #[cfg(target_pointer_width = "32")]
                    chunk_base_hi: 0,
                    marked: 0,
                    immortals: 0,
                    remembered: std::ptr::null_mut(),
                    #[cfg(target_pointer_width = "32")]
                    remembered_hi: 0,
                    boot_bump: 0,
                    cells: 0,
                    starts: [0; START_WORDS],
                    marks: [0; START_WORDS],
                };
                for &i in members {
                    let o = &w.objs[i];
                    let g = (o.off - off - DATA_OFF) / GRANULE;
                    h.starts[g >> 6] |= 1 << (g & 63);
                    h.immortals += o.immortal as u32;
                    let c = crate::heapsize::object_cells(o.src);
                    h.cells += c as u32;
                    valloc += c;
                }
                std::ptr::write_unaligned(bp.add(*off) as *mut Block, h);
            }
            for &i in &large {
                let o = &w.objs[i];
                let c = crate::heapsize::object_cells(o.src);
                valloc += c;
                *(bp.add(o.off - DATA_OFF + LARGE_CELLS_OFF) as *mut u64) = c as u64;
            }
        }

        // -- the tables
        let mut tw = TableWriter::default();
        tw.word(segs.len() as u64);
        for &(k, off, len) in &segs {
            tw.raw(&[k as u64, off as u64, len as u64]);
        }
        tw.raw(&crate::shared::OFFSETS.map(|o| o as u64));
        tw.word(w.syms.len() as u64);
        for (i, &s) in w.syms.iter().enumerate() {
            // SAFETY: a live symbol; the arena's names are the process's.
            let (id, name) = unsafe { (s.sym_id(), s.sym_name_bytes()) };
            let marker = crate::arena::lookup(name) != Some(s);
            tw.raw(&[(syms_off + sym_off(i)) as u64, id as u64, marker as u64]);
            tw.bytes(name);
        }
        tw.words(&bitmap);
        tw.word(binary.len() as u64);
        for &(wi, off) in &binary {
            tw.raw(&[wi, off]);
        }
        // the CHARSXP cache: the written strings among its entries, placed
        // as the cache places them
        let cached: Vec<Sexp> = self.chars.entries().filter(|c| map.contains_key(&c.addr())).collect();
        let cap = (cached.len() * 4 / 3 + 1).next_power_of_two().max(4096);
        let mut slots = vec![0u64; cap];
        let mut immortal_chars = 0u64;
        for &c in &cached {
            // SAFETY: a cache entry: a live CHARSXP.
            let (h, immortal) = unsafe { (c.char_hash(), c.flags() & flags::IMMORTAL != 0) };
            let mut i = h as usize & (cap - 1);
            while slots[i] != 0 {
                i = (i + 1) & (cap - 1);
            }
            slots[i] = to(c);
            immortal_chars += immortal as u64;
        }
        tw.word(STATE_WORDS as u64);
        tw.raw(&[
            self.freeze_on as u64,
            self.boundary_done as u64,
            self.remembered.3.on.get() as u64,
            self.remembered.1.get() as u64,
            immortal_chars,
            self.arena_nodes as u64,
            w.objs.len() as u64,
            w.objs.iter().filter(|o| o.immortal).count() as u64,
            valloc as u64,
        ]);
        tw.raw(&self.sizes.image_words());
        tw.word(self.move_epoch());
        let kept =
            |xs: &[Sexp]| -> Vec<u64> { xs.iter().filter(|x| map.contains_key(&x.addr())).map(|&x| to(x)).collect() };
        tw.words(&root_vals.iter().map(|&r| to(r)).collect::<Vec<_>>());
        let mut frozen_bits = vec![0u64; body_len / (64 * GRANULE)];
        for f in &frozen {
            if let Some(Seen::Heap(i)) = w.seen.get(&f.addr()) {
                let g = w.objs[*i].off / GRANULE;
                frozen_bits[g / 64] |= 1 << (g % 64);
            }
        }
        tw.words(&frozen_bits);
        tw.words(&kept(&logged));
        tw.words(&kept(&self.precious));
        tw.word(pins.len() as u64);
        for &(p, c) in &pins {
            tw.raw(&[to(p), c as u64]);
        }
        tw.words(&kept(&self.late.boundary));
        tw.words(&kept(&self.late.fetched));
        match &self.path_snapshot {
            None => tw.word(0),
            Some(p) => {
                tw.word(1);
                tw.words(&p.iter().filter_map(|a| map.get(a).copied()).collect::<Vec<_>>());
            }
        }
        tw.words(&slots);
        let idx = |s: Sexp| match w.seen[&s.addr()] {
            Seen::Symbol(i) => i as u64,
            _ => unreachable!("robigo: a symbol of this heap's table walked as another object"),
        };
        tw.words(&installed.iter().map(|&s| idx(s)).collect::<Vec<_>>());
        // SAFETY: live symbols.
        let pn: Vec<(u64, u64)> = unsafe {
            w.syms.iter().filter(|&&s| self.has_printname(s)).map(|&s| (idx(s), to(self.printname(s)))).collect()
        };
        tw.word(pn.len() as u64);
        for &(i, c) in &pn {
            tw.raw(&[i, c]);
        }
        let tables = tw.into_bytes();

        // -- the file
        let body_off = (crate::image::HEADER_LEN + tables.len()).next_multiple_of(crate::image::BODY_ALIGN);
        let h = Header {
            keys: crate::image::format::Keys::of(spec),
            link_base: link as u64,
            span: spec.span as u64,
            tables_off: crate::image::HEADER_LEN as u64,
            tables_len: tables.len() as u64,
            body_off: body_off as u64,
            body_len: body_len as u64,
            file_len: (body_off + body_len) as u64,
        };
        let mut head = h.encode();
        crate::image::format::seal(&mut head, &tables, &spec.key);
        let mut out = Vec::with_capacity(body_off + body_len);
        out.extend_from_slice(&head);
        out.extend_from_slice(&tables);
        out.resize(body_off, 0);
        out.extend(body.iter().flat_map(|w| w.to_le_bytes()));
        Ok(out)
    }

    /// Whether this heap was loaded from an image ([`crate::image::load`]).
    pub fn from_image(&self) -> bool {
        self.image.is_some()
    }
}

// ---- comparing heaps ---------------------------------------------------

/// A heap's graph from a set of roots, summarized. Two heaps with equal
/// digests have the same objects reachable from the same roots, compared
/// by structure (an object is its first-visit number, a symbol its name, a
/// shared constant its role): types, header bits (the barrier's state bit
/// aside), lengths, payloads, attributes, raw words, symbols' names and
/// this heap's PRINTNAMEs of them, and whether each reachable CHARSXP is
/// the heap's cached one for its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphDigest {
    /// heap objects reached
    pub objects: usize,
    /// symbols reached
    pub symbols: usize,
    /// immortal and frozen objects among `objects`
    pub immortal: usize,
    pub frozen: usize,
    /// pointer words followed
    pub words: usize,
    pub hash: [u64; 2],
}

struct Hasher(u64, u64);

impl Hasher {
    fn w(&mut self, w: u64) {
        self.0 = (self.0 ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
        self.1 = (self.1.wrapping_add(w) ^ (self.0 >> 17)).wrapping_mul(0xc2b2_ae3d_27d4_eb4f).rotate_left(31);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.w(b.len() as u64);
        for c in b.chunks(8) {
            let mut x = [0u8; 8];
            x[..c.len()].copy_from_slice(c);
            self.w(u64::from_le_bytes(x));
        }
    }
}

/// The graph walk's numbering: 0 null, 1-5 the shared constants, then
/// objects in the order first reached.
struct Numbering {
    shared: [Sexp; crate::shared::OBJECTS],
    ids: HashMap<usize, u64, BuildFx>,
    order: Vec<Sexp>,
}

impl Numbering {
    fn of(&mut self, x: Sexp) -> u64 {
        if x.is_null() {
            return 0;
        }
        if let Some(k) = self.shared.iter().position(|&s| s == x) {
            return 1 + k as u64;
        }
        let next = 16 + self.order.len() as u64;
        let order = &mut self.order;
        *self.ids.entry(x.addr()).or_insert_with(|| {
            order.push(x);
            next
        })
    }
}

/// [`GraphDigest`] of `core`'s graph from `roots`.
///
/// # Safety
/// Outside a collection; each of `roots` is null or a live object of
/// `core`'s heap or the process's.
pub unsafe fn graph_digest(core: &Core, roots: &[Sexp]) -> GraphDigest {
    let bin = binary_base() as u64;
    let mut n = Numbering { shared: crate::shared::shared().all(), ids: HashMap::default(), order: Vec::new() };
    let mut d = GraphDigest { objects: 0, symbols: 0, immortal: 0, frozen: 0, words: 0, hash: [0; 2] };
    let mut h = Hasher(1, 2);
    for &r in roots {
        h.w(n.of(r));
    }
    let mut fields = Vec::new();
    let mut i = 0;
    // SAFETY: every object reached is live: the caller's contract, and a
    // live object's traced fields (and a symbol's words) are null or live.
    unsafe {
        while i < n.order.len() {
            let x = n.order[i];
            i += 1;
            let t = x.typ();
            if t == SYMSXP && x.heap_id().is_shared() {
                d.symbols += 1;
                h.w(0x5359_4d00);
                h.bytes(x.sym_name_bytes());
                h.w(x.gp() as u64);
                h.w(x.flags() as u64);
                for o in SYM_WORDS {
                    h.w(n.of(x.sexp_at(o)));
                }
                h.w(if core.has_printname(x) { n.of(core.printname(x)) } else { 0 });
                continue;
            }
            d.objects += 1;
            let f = x.flags();
            d.immortal += (f & flags::IMMORTAL != 0) as usize;
            d.frozen += (f & flags::FROZEN != 0) as usize;
            h.w(t as u64);
            h.w((f & !flags::BARRIER) as u64);
            h.w(x.gp() as u64);
            h.w(x.refcnt() as u64);
            h.w(x.extra() as u64);
            if t == CHARSXP {
                h.bytes(x.char_bytes());
                h.w(x.char_hash() as u64);
                h.w(x.truelen() as u64);
                let cached = core.find_char(x.char_bytes(), x.gp() & crate::chars::ENC_MASK) == Some(x);
                h.w(cached as u64);
                continue;
            }
            fields.clear();
            x.trace_fields(&mut Fields { base: x.addr(), out: &mut fields });
            let traced = |off: usize| fields.iter().any(|f| f.0 == off);
            if f & flags::ALTREP == 0 && is_vector_type(t) {
                h.w(x.std_len() as u64);
                h.w(x.truelen() as u64);
                if !matches!(t, STRSXP | VECSXP | EXPRSXP) {
                    h.bytes(std::slice::from_raw_parts(x.std_data(), x.std_len() as usize * elt_size(t)));
                }
            } else if is_slots(x) {
                let meta = *(x.0.add(OFF_META) as *const u64);
                h.w(meta);
                for s in 0..meta as u32 as usize {
                    let so = OFF_SLOTS + s * SLOT_SIZE;
                    let key = *(x.0.add(so + SLOT_KEY) as *const u64);
                    let sy = key & !KIND_MASK;
                    h.w(if sy == 0 {
                        key
                    } else {
                        n.of(Sexp::from_ptr(sy as usize as *mut u8)) << 4 | key & KIND_MASK
                    });
                    for o in [so + SLOT_VAL, so + SLOT_AUX] {
                        if !traced(o) {
                            h.w(*(x.0.add(o) as *const u64));
                        }
                    }
                    h.w(*(x.0.add(so + SLOT_META) as *const u64));
                }
            } else {
                // a node's untraced words, raw (an external pointer's
                // address relative to this binary)
                for o in [node::OFF_CAR, node::OFF_CDR, node::OFF_TAG, node::OFF_AUX] {
                    if !traced(o) {
                        let raw = *(x.0.add(o) as *const u64);
                        h.w(if t == EXTPTRSXP && o == extptr::OFF_ADDR && raw != 0 && x.extptr_epoch().is_none() {
                            raw.wrapping_sub(bin)
                        } else {
                            raw
                        });
                    }
                }
            }
            for &(o, v) in &fields {
                h.w(o as u64);
                h.w(n.of(v));
                d.words += 1;
            }
        }
    }
    d.hash = [h.0, h.1];
    d
}

#[cfg(test)]
mod tests {
    //! The in-memory seam (`load_bytes`): what Miri runs. A heap is made,
    //! written and loaded in one process, with no collection (Miri runs
    //! none): the format, the walk and the relocation.

    use super::*;
    use crate::image::{Spec, load_bytes};

    struct Roots(Vec<Sexp>);
    impl Trace for Roots {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            for r in &mut self.0 {
                v.edge(r);
            }
        }
    }

    /// A range for test `n`: `n` TiB on a 64-bit target, `n` x 16 MiB on
    /// a 32-bit one, 256 MiB long.
    fn spec(n: usize) -> Spec {
        let shift = if cfg!(target_pointer_width = "64") { 40 } else { 24 };
        Spec {
            base: n << shift,
            span: 1 << 28,
            build_id: [9; 32],
            key: [5; 16],
            numeric: crate::image::NumericPolicy::Exact,
        }
    }

    #[test]
    fn a_specs_debug_shows_no_key() {
        let mut s = spec(1);
        s.key = [0xab; 16];
        let d = format!("{s:?}");
        assert!(d.contains("key: <redacted>") && !d.contains("171"), "{d}");
    }

    /// A small graph: (symbol, integer vector with names, string vector),
    /// an immortal string, a null root, the symbol again.
    fn graph(c: &mut Core) -> Vec<Sexp> {
        // SAFETY: fresh objects of `c`, held by the returned roots (no
        // collection runs: allocation never collects).
        unsafe {
            let nil = c.nil();
            let s1 = c.mk_char(b"alpha", 0).unwrap();
            let s2 = c.mk_char(b"beta", 0).unwrap();
            let sv = c.alloc_vector(STRSXP, 2).unwrap();
            sv.set_elt(0, s1);
            sv.set_elt(1, s2);
            let iv = c.alloc_vector(INTSXP, 3).unwrap();
            for (k, v) in [7i32, -1, 1 << 20].into_iter().enumerate() {
                *(iv.std_data() as *mut i32).add(k) = v;
            }
            let names = c.alloc_vector(STRSXP, 3).unwrap();
            for k in 0..3 {
                let n = c.mk_char(format!("n{k}").as_bytes(), 0).unwrap();
                names.set_elt(k, n);
            }
            let sym = c.install(b"image_test_symbol").unwrap();
            let names_sym = c.install(b"names").unwrap();
            let attr = c.alloc_node(LISTSXP, names, nil, names_sym).unwrap();
            iv.set_attrib(attr);
            let l = c.alloc_node(LISTSXP, sv, nil, nil).unwrap();
            let l = c.alloc_node(LISTSXP, iv, l, nil).unwrap();
            let l = c.alloc_node(LISTSXP, sym, l, nil).unwrap();
            let imm = c.mk_char(b"forever", 0).unwrap();
            c.make_immortal(imm);
            vec![l, imm, Sexp::NULL, sym]
        }
    }

    #[test]
    fn a_relocated_load_from_memory_is_the_same_graph() {
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        let roots = graph(&mut c);
        // SAFETY: the roots are live objects of `c`.
        let before = unsafe { graph_digest(&c, &roots) };
        // SAFETY: outside a collection; the roots are live.
        let bytes = unsafe { c.write_image(&mut Roots(roots.clone()), &spec(0x3e)) }.unwrap();
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        let l = unsafe { load_bytes(&bytes, &spec(0x3e)) }.unwrap();
        assert!(!l.report.fixed);
        assert!(l.report.words_rewritten > 0);
        // SAFETY: the loaded roots are live objects of the loaded heap.
        let after = unsafe { graph_digest(&l.core, &l.roots) };
        assert_eq!(before, after);
        assert!(after.objects >= 9 && after.symbols >= 2, "{after:?}");
        let mut core = l.core;
        // SAFETY: the loaded roots are live.
        unsafe {
            // CHARSXP cache identity: interning the bytes again gives the
            // image's string
            let sv = l.roots[0].cdr().cdr().car();
            assert_eq!(core.mk_char(b"alpha", 0).unwrap(), Sexp::from_ptr(*(sv.std_data() as *const *mut u8)));
            // the symbol is the process's: one per name
            assert_eq!(core.install(b"image_test_symbol").unwrap(), l.roots[3]);
        }
    }

    #[test]
    fn damaged_tables_and_headers_are_misses() {
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        let roots = graph(&mut c);
        // SAFETY: as above.
        let bytes = unsafe { c.write_image(&mut Roots(roots), &spec(0x3f)) }.unwrap();
        let (hl, toff, tlen) = crate::image::checked_ranges(&bytes).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        // (under Miri a load takes minutes: a few flips there, each kind)
        let flips = if cfg!(miri) { 4u32 } else { 64 };
        for k in 0..flips {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let mut b = bytes.clone();
            let at = if k.is_multiple_of(2) { seed as usize % hl } else { toff + seed as usize % tlen };
            b[at] ^= 1 << (seed >> 61);
            // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
            assert!(unsafe { load_bytes(&b, &spec(0x3f)) }.is_err(), "byte {at} flipped");
        }
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        assert!(unsafe { load_bytes(&bytes[..bytes.len() - 1], &spec(0x3f)) }.is_err());
        let mut other = spec(0x3f);
        other.key[0] ^= 1;
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        assert_eq!(unsafe { load_bytes(&bytes, &other) }.err(), Some(Miss::Checksum));
        other = spec(0x3f);
        other.build_id[3] ^= 1;
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        assert_eq!(unsafe { load_bytes(&bytes, &other) }.err(), Some(Miss::Build));
    }

    /// Tables re-sealed with the key (a forger's): each check of the
    /// tables' own is a miss, never a panic. The first symbol's id word is
    /// past the segments (a count and 3 words each), the shared offsets
    /// (`shared::OFFSETS`), the symbols' count and the first row's slot.
    #[test]
    fn forged_symbol_ids_are_misses() {
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        let roots = graph(&mut c);
        let at = spec(0x3c);
        // SAFETY: as above.
        let bytes = unsafe { c.write_image(&mut Roots(roots), &at) }.unwrap();
        let (_, toff, _) = crate::image::checked_ranges(&bytes).unwrap();
        let word = |b: &[u8], i: usize| u64::from_le_bytes(b[toff + 8 * i..toff + 8 * i + 8].try_into().unwrap());
        let nseg = word(&bytes, 0) as usize;
        let id_at = 1 + 3 * nseg + crate::shared::OFFSETS.len() + 2;
        assert!(word(&bytes, id_at - 2) > 0, "symbols in the image");
        let forged = |id: u64| {
            let mut b = bytes.clone();
            b[toff + 8 * id_at..toff + 8 * id_at + 8].copy_from_slice(&id.to_le_bytes());
            assert!(crate::image::reseal(&mut b, &at.key));
            b
        };
        // the word found: its own value re-sealed passes
        assert_eq!(crate::image::check_bytes(&forged(word(&bytes, id_at)), &at), Ok(()));
        for (id, why) in
            [(u32::MAX as u64, "a symbol id with no id after it"), (1u64 << 32, "a symbol id past 32 bits")]
        {
            let b = forged(id);
            assert_eq!(crate::image::check_bytes(&b, &at), Err(Miss::Table(why)), "id {id:#x}");
            // SAFETY: a forged image: the loader's table checks are what is tested.
            assert_eq!(unsafe { load_bytes(&b, &at) }.err(), Some(Miss::Table(why)), "id {id:#x}");
        }
    }

    /// An external pointer's move-epoch tag (the C API's `R_hashtab`
    /// stamp) is written as it is, and a load starts a new epoch, so the
    /// stamp no longer validates and the table rehashes at its first use.
    /// An odd address without the tag is still an address, refused.
    #[test]
    fn an_epoch_tag_is_written_as_it_is_and_a_load_starts_a_new_epoch() {
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        let epoch = c.move_epoch();
        // SAFETY: fresh objects, held by the roots below.
        let (tagged, retargeted) = unsafe {
            let nil = c.nil();
            let t = c.alloc_node(EXTPTRSXP, Sexp::NULL, nil, nil).unwrap();
            t.set_extptr_epoch(epoch);
            let u = c.alloc_node(EXTPTRSXP, Sexp::NULL, nil, nil).unwrap();
            u.set_extptr_epoch(5);
            // an address stored over the tag: an address again
            u.set_extptr_addr(0x11 as *mut u8);
            (t, u)
        };
        // SAFETY: as above.
        unsafe {
            assert_eq!(tagged.extptr_epoch(), Some(epoch));
            assert_eq!(retargeted.extptr_epoch(), None);
            assert_eq!(retargeted.extra() & crate::extra::extptr::EPOCH_TAG, 0);
            let at = spec(0x3b);
            assert_eq!(
                c.write_image(&mut Roots(vec![retargeted]), &at).err(),
                Some(Refusal::ExternalPointer),
                "an odd address without the tag"
            );
            let bytes = c.write_image(&mut Roots(vec![tagged]), &at).unwrap();
            let l = load_bytes(&bytes, &at).unwrap();
            assert_eq!(l.report.binary_words, 0, "a tag is no address of the binary");
            assert_eq!(l.roots[0].extptr_epoch(), Some(epoch), "the tag as written");
            assert_eq!(l.core.move_epoch(), epoch + 1, "a load starts a new epoch");
            assert_ne!(l.roots[0].extptr_epoch(), Some(l.core.move_epoch()), "the stamp no longer validates");
            assert_eq!(graph_digest(&l.core, &l.roots), graph_digest(&c, &[tagged]));
        }
    }

    /// The header's runtime keys: an image of another numeric policy is a
    /// typed miss.
    #[test]
    fn an_image_of_another_numeric_policy_is_a_miss() {
        use crate::image::NumericPolicy;
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        let roots = graph(&mut c);
        let at = spec(0x3a);
        // SAFETY: outside a collection; the roots are live.
        let bytes = unsafe { c.write_image(&mut Roots(roots), &at) }.unwrap();
        let mut fast = at.clone();
        fast.numeric = NumericPolicy::Fast;
        let want = Miss::NumericPolicy { image: NumericPolicy::Exact, this: NumericPolicy::Fast };
        assert_eq!(crate::image::check_bytes(&bytes, &fast), Err(want.clone()));
        // SAFETY: the image is `write_image`'s of this build, unchanged.
        assert_eq!(unsafe { load_bytes(&bytes, &fast) }.err(), Some(want));
    }

    #[test]
    fn what_cannot_be_written_is_refused_by_kind() {
        let mut c = Core::new();
        if c.gc_move {
            return; // (a mover's heap is never written: Refusal::Mover)
        }
        // SAFETY: fresh objects, held by the roots below.
        let (w, e) = unsafe {
            let nil = c.nil();
            let w = c.alloc_vector(WEAKREFSXP, 4).unwrap();
            let e = c.alloc_node(EXTPTRSXP, Sexp::NULL, nil, nil).unwrap();
            // an address in no binary
            e.set_extptr_addr(0x10 as *mut u8);
            (w, e)
        };
        // SAFETY: as above.
        unsafe {
            let at = spec(0x3d);
            assert_eq!(c.write_image(&mut Roots(vec![e]), &at).err(), Some(Refusal::ExternalPointer));
            assert_eq!(c.write_image(&mut Roots(vec![w]), &at).err(), Some(Refusal::WeakReference));
            let mut bad = at.clone();
            bad.base += 16;
            assert_eq!(c.write_image(&mut Roots(vec![]), &bad).err(), Some(Refusal::BadRange));
        }
    }
}
