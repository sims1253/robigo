//! Diagnostic audit for untraced heap-address words in written heap images
//! and live heaps (G6 #1235).
//!
//! A heap image's relocation rewrites only words named in the pointer bitmap
//! (which [`Core::write_image`] populates from [`Sexp::trace_fields`], slot
//! frame keys, symbol words, and shared-constant words) plus binary-relative
//! external pointers. Any 8-byte-aligned word inside a heap object that holds
//! a heap, shared-constant, or symbol address without being traced would either:
//! - remain a raw address from the writer's live heap/shared/arena (never
//!   remapped into the image's range), or
//! - land inside `[link_base, link_base + body_len)` without a set bitmap bit
//!   (never relocated when loaded away from `link_base`).
//!
//! This module provides three diagnostic checks:
//! - [`scan_body`]: pure byte-level scan of a written image body for any
//!   8-byte-aligned word falling in `[link_base, link_base + body_len)` (masked
//!   with `!KIND_MASK` for tagged slot keys) that is missing from the pointer
//!   relocation bitmap.
//! - [`Core::audit_image`]: writes an image and runs [`scan_body`] plus a
//!   stale-writer-address check against the live heap's chunks, shared
//!   constants, and symbol arena.
//! - [`Core::audit_heap`]: walks every reachable object in a live heap (even if
//!   the heap contains image-refused kinds such as weak references or external
//!   pointers outside the binary) and reports any untraced word holding a live
//!   heap, shared-constant, or symbol-arena address, together with the refusal
//!   inventory.

use super::image::{
    BLOCK_MAGIC, ObjectRefusal, SYM_BYTES, classify_object_refusal, defined_bytes, for_each_weakref_field, is_slots,
    slot_keys, sym_off,
};
use crate::heap::{BLOCK, BLOCK_GRANULES, Block, DATA_OFF, SIZES, START_WORDS};
use crate::image::format::Kind;
use crate::image::map::binary_base;
use crate::image::{Miss, Refusal, Spec, tables_of};
use crate::layout::{GRANULE, charsxp, data_off, elt_size, header, promise, sym, vector};
use crate::slots::{INT, KIND_MASK, LGL, OFF_META, OFF_SLOTS, REAL, SLOT_META, SLOT_SIZE, SLOT_VAL};
use crate::types::*;
use crate::{BuildFx, Core, Sexp, Trace, Visitor, flags, is_vector_type};
use std::collections::{HashSet, VecDeque};

/// One 8-byte-aligned word inside a written image body or live heap object
/// that looks like a heap/object address but is missing from the pointer
/// relocation bitmap (or untraced by `Sexp::trace_fields` + `slot_keys`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UntracedWord {
    /// Segment kind (`"shared"`, `"symbols"`, `"names"`, `"arena-symtab"`,
    /// `"frozen"`, `"ordinary"`, `"large"`, `"heap-tables"`, or `"live"`).
    pub segment: &'static str,
    /// Object's byte offset in the image body (or raw address in [`Core::audit_heap`]).
    pub obj_off: usize,
    /// Word's byte offset within the object (multiple of 8).
    pub field_off: usize,
    /// Object's `SEXPTYPE`.
    pub sexptype: u8,
    /// Object's header `flags` byte.
    pub flags: u8,
    /// Object's header `extra` word.
    pub extra: u16,
    /// Raw 64-bit word value at `obj_off + field_off`.
    pub word: u64,
    /// Which range matched: `"image-range"`, `"writer-heap"`, `"writer-shared"`,
    /// or `"writer-symbol"`.
    pub kind: &'static str,
    /// True when the word lies in an atomic numeric/string payload (`LGLSXP`,
    /// `INTSXP`, `REALSXP`, `CPLXSXP`, `CHARSXP`, an unboxed scalar slot, or a
    /// tagged promise's unboxed value) rather than a structured field, `RAWSXP`
    /// payload, or slot tail padding.
    pub in_atomic_payload: bool,
}

/// Result of [`scan_body`]: every 8-byte-aligned word of a written heap image
/// body checked against the pointer relocation bitmap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyAudit {
    /// Total objects scanned across all segments.
    pub objects: usize,
    /// Total 8-byte-aligned object words scanned (excluding header word 0 and
    /// known non-pointer metadata fields).
    pub words_scanned: usize,
    /// Words covered by the pointer relocation bitmap.
    pub bitmap_words: usize,
    /// Words covered by the binary-relative table.
    pub binary_words: usize,
    /// Unexplained in-range words in structured fields, `RAWSXP` payloads, or
    /// tail padding (expected: empty).
    pub untraced: Vec<UntracedWord>,
    /// In-range words inside atomic numeric/string payloads (separated to avoid
    /// false positives on arbitrary user numbers/strings; expected empty on
    /// canonical starts).
    pub atomic_payload_hits: Vec<UntracedWord>,
}

/// Why [`Core::audit_image`] or [`Core::audit_written_body`] could not
/// complete an audit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditFailure {
    /// Writing the image was refused before scanning ([`Refusal`]).
    Refused(Refusal),
    /// Scanning the written body detected corrupt tables or block headers
    /// ([`Miss`]).
    Corrupt(Miss),
}

impl std::fmt::Display for AuditFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuditFailure::Refused(r) => write!(f, "image write refused: {r}"),
            AuditFailure::Corrupt(m) => write!(f, "written image body corrupt: {m}"),
        }
    }
}

impl From<Refusal> for AuditFailure {
    fn from(r: Refusal) -> Self {
        AuditFailure::Refused(r)
    }
}

impl From<Miss> for AuditFailure {
    fn from(m: Miss) -> Self {
        AuditFailure::Corrupt(m)
    }
}

/// Counts of image-refused object kinds seen while auditing a live heap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapRefusalCounts {
    /// Reachable `EXTPTRSXP` nodes whose address is neither null, an epoch tag,
    /// nor inside this binary.
    pub external_pointers: usize,
    /// Reachable vectors flagged with `flags::EXTDATA` (external payload
    /// outside the R heap).
    pub external_data: usize,
    /// Reachable `WEAKREFSXP` objects seen during the graph walk (distinct
    /// from [`HeapRefusalCounts::heap_weak_refs_list`]).
    pub weak_references: usize,
    /// Reachable ALTREP instances of a package-defined class
    /// (`extra::vector::OWN_ALTREP == 0`).
    pub package_altrep: usize,
    /// Reachable `VECSXP` code objects flagged with `extra::code::WEAK_CACHE`.
    pub weak_cache: usize,
    /// Non-null entries registered on the heap's weak-reference list
    /// (`Core::weak_refs`), distinct from `weak_references` counted during
    /// object traversal.
    pub heap_weak_refs_list: usize,
}

/// Result of [`Core::audit_heap`]: every reachable object in a live heap
/// scanned for untraced words pointing into the heap, shared constants, or
/// symbol arena.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeapAudit {
    /// Reachable objects owned by this heap (shared-arena symbols are counted
    /// in [`HeapAudit::symbols`] instead).
    pub objects: usize,
    /// Shared-arena symbols reached (installed or adopted by this heap).
    pub symbols: usize,
    /// Non-metadata 8-byte words scanned across reachable heap objects: the
    /// header word, a symbol's id, a `CHARSXP`'s header, a vector's length
    /// words, and a slot frame's meta words are excluded.
    pub words_scanned: usize,
    /// Of `words_scanned`, the words traced by [`Sexp::trace_fields`], slot
    /// frame keys, and the non-ALTREP `WEAKREFSXP` payload rule.
    pub traced_words: usize,
    /// The image-refusal inventory of the same walk.
    pub refusals: HeapRefusalCounts,
    /// Untraced words holding a live heap, shared-constant, or symbol-arena
    /// address outside atomic numeric/string payloads.
    pub untraced: Vec<UntracedWord>,
    /// Untraced words inside atomic numeric/string payloads (kept separate to
    /// avoid reporting arbitrary user bits as pointer bugs).
    pub atomic_payload_hits: Vec<UntracedWord>,
}

/// Result of [`Core::audit_image`]: a written image together with its
/// [`BodyAudit`] and any non-bitmap words that still hold a raw address from
/// the writer's live heap, shared segment, or symbol arena.
#[derive(Clone, Debug)]
pub struct ImageAudit {
    /// Serialized heap image bytes produced by [`Core::write_image`].
    pub bytes: Vec<u8>,
    /// Result of [`scan_body`] over `bytes` (checks in-range words against the
    /// pointer relocation bitmap).
    pub body: BodyAudit,
    /// Non-bitmap, non-atomic words in `bytes` that still hold a raw address
    /// from the writer's live heap, shared segment, or symbol arena.
    pub stale_writer_words: Vec<UntracedWord>,
}

/// Result of [`Core::audit_written_body`]: a diagnostic-only written-body scan
/// that runs [`scan_body`] and the stale-writer-address check even on heaps
/// that still contain stage-2 refusal kinds (such as `rdynload` weak references
/// or C external pointers). The temporary audit buffer is discarded so it can
/// never be loaded as a real image.
#[derive(Clone, Debug)]
pub struct WrittenBodyAudit {
    /// Byte length of the temporary audit image that was written and discarded.
    pub image_bytes: usize,
    /// Result of [`scan_body`] over the temporary audit image (checks in-range
    /// words against the pointer relocation bitmap).
    pub body: BodyAudit,
    /// Non-bitmap, non-atomic words in the temporary audit image that still
    /// hold a raw address from the writer's live heap, shared segment, or
    /// symbol arena.
    pub stale_writer_words: Vec<UntracedWord>,
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Shared => "shared",
        Kind::Symbols => "symbols",
        Kind::Names => "names",
        Kind::ArenaSymTab => "arena-symtab",
        Kind::Frozen => "frozen",
        Kind::Ordinary => "ordinary",
        Kind::Large => "large",
        Kind::HeapTables => "heap-tables",
    }
}

#[inline]
fn reloc_has(reloc: &[u8], body_off: usize) -> bool {
    let wi = body_off / 8;
    (rd_u64(reloc, (wi / 64) * 8) >> (wi % 64)) & 1 != 0
}

#[inline]
fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

#[inline]
fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

/// Whether `field_off` is a known non-pointer header/metadata word of an object
/// of `(sexptype, flags)` (so hash/counter bit patterns are never confused with
/// addresses).
fn is_metadata_word(sexptype: u8, obj_flags: u8, field_off: usize) -> bool {
    if field_off == 0 {
        return true;
    }
    if sexptype == SYMSXP && field_off == sym::OFF_ID {
        return true;
    }
    if sexptype == CHARSXP && field_off < charsxp::OFF_DATA {
        return true;
    }
    if sexptype == ENVSXP && obj_flags & flags::SLOTS != 0 {
        if field_off == OFF_META {
            return true;
        }
        if field_off >= OFF_SLOTS && (field_off - OFF_SLOTS) % SLOT_SIZE == SLOT_META {
            return true;
        }
        return false;
    }
    obj_flags & flags::ALTREP == 0
        && is_vector_type(sexptype)
        && sexptype != CHARSXP
        && (field_off == vector::OFF_LEN || field_off == vector::OFF_TRUELEN)
}

/// Whether `field_off` lies inside an atomic numeric/string payload (not a
/// structured field, `RAWSXP` payload, or tail padding).
fn is_atomic_payload_word(
    body: &[u8],
    obj_off: usize,
    sexptype: u8,
    obj_flags: u8,
    extra: u16,
    field_off: usize,
) -> bool {
    if sexptype == PROMSXP && extra & crate::layout::extra::promise::TAG_MASK != 0 && field_off == promise::OFF_VALUE {
        return true;
    }
    if sexptype == ENVSXP && obj_flags & flags::SLOTS != 0 && field_off >= OFF_SLOTS {
        let rel = field_off - OFF_SLOTS;
        if rel % SLOT_SIZE == SLOT_VAL {
            let key_off = obj_off + OFF_SLOTS + (rel / SLOT_SIZE) * SLOT_SIZE;
            let kind = rd_u64(body, key_off) & KIND_MASK;
            return matches!(kind, REAL | INT | LGL);
        }
        return false;
    }
    if obj_flags & flags::ALTREP == 0 && matches!(sexptype, LGLSXP | INTSXP | REALSXP | CPLXSXP | CHARSXP) {
        let start = data_off(sexptype);
        if field_off < start {
            return false;
        }
        let len_off = if sexptype == CHARSXP { charsxp::OFF_LEN } else { vector::OFF_LEN };
        let len = rd_u64(body, obj_off + len_off) as usize;
        let payload_end = start
            .saturating_add(len.saturating_mul(elt_size(sexptype)).saturating_add(usize::from(sexptype == CHARSXP)));
        return field_off < payload_end;
    }
    false
}

/// Whether `word` (or `word & !KIND_MASK` for tagged slot keys) falls inside
/// the image's mapped body range `[link_base, link_base + body_len)`.
#[inline]
fn in_image_range(word: u64, link_base: u64, body_len: u64) -> bool {
    if word == 0 {
        return false;
    }
    word.wrapping_sub(link_base) < body_len || (word & !KIND_MASK).wrapping_sub(link_base) < body_len
}

/// Scan every 8-byte-aligned word in the written heap image `bytes` for words
/// falling in `[link_base, link_base + body_len)` that are missing from the
/// pointer relocation bitmap.
///
/// Structured object fields, `RAWSXP` payloads (compiled code blobs, match
/// plans, translation-cache stubs, ALTREP class descriptors), and slot tail
/// padding are reported in [`BodyAudit::untraced`]. Raw atomic numeric/string
/// payload collisions are separated into [`BodyAudit::atomic_payload_hits`].
pub fn scan_body(bytes: &[u8], spec: &Spec) -> Result<BodyAudit, Miss> {
    let (body_audit, _) = scan_body_impl(bytes, spec, None)?;
    Ok(body_audit)
}

struct WriterMatcher<'a> {
    core: &'a Core,
    shared_base: usize,
    sym_addrs: HashSet<usize, BuildFx>,
}

impl WriterMatcher<'_> {
    fn classify(&self, word: u64) -> Option<&'static str> {
        if word == 0 {
            return None;
        }
        let Ok(raw) = usize::try_from(word) else { return None };
        for cand in [raw, raw & !(KIND_MASK as usize)] {
            if cand == 0 {
                continue;
            }
            if cand >= self.shared_base && cand < self.shared_base + crate::shared::SEGMENT {
                return Some("writer-shared");
            }
            if self.sym_addrs.contains(&cand) {
                return Some("writer-symbol");
            }
            if self.core.in_heap(cand) {
                return Some("writer-heap");
            }
        }
        None
    }
}

fn scan_body_impl(
    bytes: &[u8],
    spec: &Spec,
    writer: Option<&WriterMatcher<'_>>,
) -> Result<(BodyAudit, Vec<UntracedWord>), Miss> {
    let (h, t) = tables_of(bytes, spec)?;
    let body = &bytes[h.body_off as usize..(h.body_off + h.body_len) as usize];
    let reloc = &bytes[h.reloc_off as usize..(h.reloc_off + h.reloc_len) as usize];
    if !crate::image::format::verify_reloc(reloc, &h.reloc_sum, &spec.key) {
        return Err(Miss::Checksum);
    }
    let link_base = t.link_base();
    let body_len = t.body_len() as u64;
    let binary: HashSet<usize, BuildFx> = t.binary_word_indices().collect();

    let mut audit = BodyAudit::default();
    let mut stale = Vec::new();

    for seg in t.segments() {
        let seg_name = kind_name(seg.kind);
        match seg.kind {
            Kind::Shared => {
                for (k, &off) in crate::shared::OFFSETS.iter().enumerate() {
                    let size = crate::shared::object_bytes(crate::shared::OBJECT_KINDS[k]);
                    scan_object(
                        seg_name,
                        body,
                        seg.off + off,
                        size,
                        link_base,
                        body_len,
                        reloc,
                        &binary,
                        writer,
                        &mut audit,
                        &mut stale,
                    );
                }
            }
            Kind::Symbols => {
                for i in 0..t.syms_count() {
                    scan_object(
                        seg_name,
                        body,
                        seg.off + sym_off(i),
                        SYM_BYTES,
                        link_base,
                        body_len,
                        reloc,
                        &binary,
                        writer,
                        &mut audit,
                        &mut stale,
                    );
                }
            }
            Kind::Names => {
                let mut at = seg.off + DATA_OFF;
                let end = seg.off + seg.len;
                while at + charsxp::OFF_DATA <= end {
                    let typ = body[at + header::OFF_TYPE];
                    if typ == 0 {
                        // Trailing zeroed space in a packed names block: still
                        // check that no stray in-range word exists here.
                        scan_raw_tail(
                            seg_name, body, at, end, link_base, body_len, reloc, writer, &mut audit, &mut stale,
                        );
                        break;
                    }
                    let len = usize::try_from(rd_u64(body, at + charsxp::OFF_LEN))
                        .map_err(|_| Miss::Table("a name's length is out of range"))?;
                    let size = charsxp::OFF_DATA
                        .checked_add(len)
                        .and_then(|n| n.checked_add(1))
                        .and_then(|n| n.div_ceil(GRANULE).checked_mul(GRANULE))
                        .ok_or(Miss::Table("a name's length is out of range"))?;
                    if size == 0 || size > end - at {
                        return Err(Miss::Table("a name's length is out of range"));
                    }
                    scan_object(
                        seg_name, body, at, size, link_base, body_len, reloc, &binary, writer, &mut audit, &mut stale,
                    );
                    at += size;
                }
            }
            Kind::ArenaSymTab => {
                // Active entries are relocated directly by `install` from
                // `Tables::arena_symtab`; verify no entry still holds a raw
                // writer address, and scan any unused/trailing padding as raw.
                let seg_end = seg.off + seg.len;
                let mut cursor = seg.off;
                if let Some((start, end)) = t.arena_symtab_range() {
                    if cursor < start {
                        scan_raw_tail(
                            seg_name, body, cursor, start, link_base, body_len, reloc, writer, &mut audit, &mut stale,
                        );
                    }
                    scan_table_slice(seg_name, body, start, end, writer, &mut stale);
                    cursor = end;
                }
                if cursor < seg_end {
                    scan_raw_tail(
                        seg_name, body, cursor, seg_end, link_base, body_len, reloc, writer, &mut audit, &mut stale,
                    );
                }
            }
            Kind::HeapTables => {
                // Active slices (`chars`, `core_syms`, `printnames`, `frozen`,
                // ordered and non-overlapping per `Tables::parse`) are
                // relocated directly by `install`; verify no slot holds a raw
                // writer address and scan any gaps/padding as raw.
                let seg_end = seg.off + seg.len;
                let mut cursor = seg.off;
                for (start, end) in t.heap_tables_ranges() {
                    if cursor < start {
                        scan_raw_tail(
                            seg_name, body, cursor, start, link_base, body_len, reloc, writer, &mut audit, &mut stale,
                        );
                    }
                    scan_table_slice(seg_name, body, start, end, writer, &mut stale);
                    cursor = end;
                }
                if cursor < seg_end {
                    scan_raw_tail(
                        seg_name, body, cursor, seg_end, link_base, body_len, reloc, writer, &mut audit, &mut stale,
                    );
                }
            }
            Kind::Frozen | Kind::Ordinary => {
                let off_magic = std::mem::offset_of!(Block, magic);
                let off_class = std::mem::offset_of!(Block, class);
                let off_bump = std::mem::offset_of!(Block, bump_next);
                let off_starts = std::mem::offset_of!(Block, starts);
                for b in (seg.off..seg.off + seg.len).step_by(BLOCK) {
                    if rd_u64(body, b + off_magic) != BLOCK_MAGIC {
                        return Err(Miss::Table("a heap block's header is damaged"));
                    }
                    let ci = body[b + off_class] as usize;
                    if ci >= SIZES.len() {
                        return Err(Miss::Table("a heap block's class is out of range"));
                    }
                    let slot_bytes = SIZES[ci];
                    let bump_next = rd_u32(body, b + off_bump) as usize;
                    for sw in 0..START_WORDS {
                        let mut bits = rd_u64(body, b + off_starts + sw * 8);
                        while bits != 0 {
                            let g = sw * 64 + bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let obj_off = b + DATA_OFF + g * GRANULE;
                            if obj_off + slot_bytes <= b + BLOCK {
                                scan_object(
                                    seg_name, body, obj_off, slot_bytes, link_base, body_len, reloc, &binary, writer,
                                    &mut audit, &mut stale,
                                );
                            }
                        }
                    }
                    let unused_start = b + DATA_OFF + bump_next.min(BLOCK_GRANULES as usize) * GRANULE;
                    if unused_start < b + BLOCK {
                        scan_raw_tail(
                            seg_name,
                            body,
                            unused_start,
                            b + BLOCK,
                            link_base,
                            body_len,
                            reloc,
                            writer,
                            &mut audit,
                            &mut stale,
                        );
                    }
                }
            }
            Kind::Large => {
                scan_object(
                    seg_name,
                    body,
                    seg.off + DATA_OFF,
                    seg.len - DATA_OFF,
                    link_base,
                    body_len,
                    reloc,
                    &binary,
                    writer,
                    &mut audit,
                    &mut stale,
                );
            }
        }
    }

    Ok((audit, stale))
}

#[allow(clippy::too_many_arguments)]
fn scan_object(
    seg_name: &'static str,
    body: &[u8],
    obj_off: usize,
    slot_bytes: usize,
    link_base: u64,
    body_len: u64,
    reloc: &[u8],
    binary: &HashSet<usize, BuildFx>,
    writer: Option<&WriterMatcher<'_>>,
    audit: &mut BodyAudit,
    stale: &mut Vec<UntracedWord>,
) {
    audit.objects += 1;
    let sexptype = body[obj_off + header::OFF_TYPE];
    let obj_flags = body[obj_off + header::OFF_FLAGS];
    let extra = rd_u16(body, obj_off + header::OFF_EXTRA);
    let end = (slot_bytes / 8) * 8;
    for field_off in (8..end).step_by(8) {
        if is_metadata_word(sexptype, obj_flags, field_off) {
            continue;
        }
        let body_off = obj_off + field_off;
        audit.words_scanned += 1;
        if reloc_has(reloc, body_off) {
            audit.bitmap_words += 1;
            continue;
        }
        if binary.contains(&(body_off / 8)) {
            audit.binary_words += 1;
            continue;
        }
        let word = rd_u64(body, body_off);
        if word == 0 {
            continue;
        }
        let in_atomic_payload = is_atomic_payload_word(body, obj_off, sexptype, obj_flags, extra, field_off);
        if in_image_range(word, link_base, body_len) {
            let hit = UntracedWord {
                segment: seg_name,
                obj_off,
                field_off,
                sexptype,
                flags: obj_flags,
                extra,
                word,
                kind: "image-range",
                in_atomic_payload,
            };
            if in_atomic_payload {
                audit.atomic_payload_hits.push(hit);
            } else {
                audit.untraced.push(hit);
            }
            continue;
        }
        if let Some(m) = writer
            && let Some(kind) = m.classify(word)
        {
            let hit = UntracedWord {
                segment: seg_name,
                obj_off,
                field_off,
                sexptype,
                flags: obj_flags,
                extra,
                word,
                kind,
                in_atomic_payload,
            };
            if in_atomic_payload {
                audit.atomic_payload_hits.push(hit);
            } else {
                stale.push(hit);
            }
        }
    }
}

fn scan_table_slice(
    seg_name: &'static str,
    body: &[u8],
    from: usize,
    to: usize,
    writer: Option<&WriterMatcher<'_>>,
    stale: &mut Vec<UntracedWord>,
) {
    let Some(m) = writer else { return };
    for body_off in (from..to).step_by(8) {
        let word = rd_u64(body, body_off);
        if word == 0 {
            continue;
        }
        if let Some(kind) = m.classify(word) {
            stale.push(UntracedWord {
                segment: seg_name,
                obj_off: body_off,
                field_off: 0,
                sexptype: 0,
                flags: 0,
                extra: 0,
                word,
                kind,
                in_atomic_payload: false,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_raw_tail(
    seg_name: &'static str,
    body: &[u8],
    from: usize,
    to: usize,
    link_base: u64,
    body_len: u64,
    reloc: &[u8],
    writer: Option<&WriterMatcher<'_>>,
    audit: &mut BodyAudit,
    stale: &mut Vec<UntracedWord>,
) {
    let start = from.next_multiple_of(8);
    let end = (to / 8) * 8;
    for body_off in (start..end).step_by(8) {
        if reloc_has(reloc, body_off) {
            continue;
        }
        let word = rd_u64(body, body_off);
        if word == 0 {
            continue;
        }
        if in_image_range(word, link_base, body_len) {
            audit.untraced.push(UntracedWord {
                segment: seg_name,
                obj_off: body_off,
                field_off: 0,
                sexptype: 0,
                flags: 0,
                extra: 0,
                word,
                kind: "image-range",
                in_atomic_payload: false,
            });
        } else if let Some(m) = writer
            && let Some(kind) = m.classify(word)
        {
            stale.push(UntracedWord {
                segment: seg_name,
                obj_off: body_off,
                field_off: 0,
                sexptype: 0,
                flags: 0,
                extra: 0,
                word,
                kind,
                in_atomic_payload: false,
            });
        }
    }
}

struct Values<'a>(&'a mut Vec<Sexp>);
impl Visitor for Values<'_> {
    fn edge(&mut self, e: &mut Sexp) {
        self.0.push(*e);
    }
}

struct Offsets<'a> {
    base: usize,
    out: &'a mut Vec<(usize, Sexp)>,
}
impl Visitor for Offsets<'_> {
    fn edge(&mut self, e: &mut Sexp) {
        self.out.push((e as *mut Sexp as usize - self.base, *e));
    }
}

struct AuditWalk {
    seen: HashSet<usize, BuildFx>,
    objs: Vec<(Sexp, usize)>,
    syms: Vec<Sexp>,
    sym_addrs: HashSet<usize, BuildFx>,
    queue: VecDeque<usize>,
    shared_base: usize,
    bin: usize,
    heap_id: crate::HeapId,
    refusals: HeapRefusalCounts,
}

impl AuditWalk {
    /// # Safety
    /// `x` is null or a live object of `core` or the process's.
    unsafe fn reach(&mut self, core: &Core, x: Sexp) {
        if x.is_null() || !self.seen.insert(x.addr()) {
            return;
        }
        let a = x.addr();
        if a >= self.shared_base && a < self.shared_base + crate::shared::SEGMENT {
            return;
        }
        // SAFETY: caller's contract: every reachable object is live.
        unsafe {
            let hid = x.heap_id();
            if hid.is_shared() {
                if x.typ() == SYMSXP {
                    self.sym_addrs.insert(a);
                    let pn = x.sexp_at(sym::OFF_PRINTNAME);
                    if !pn.is_null() {
                        self.sym_addrs.insert(pn.addr());
                    }
                    self.syms.push(x);
                }
                return;
            }
            if hid != self.heap_id {
                return;
            }
            if let Some(kind) = classify_object_refusal(x, self.bin) {
                match kind {
                    ObjectRefusal::ExternalData => self.refusals.external_data += 1,
                    ObjectRefusal::WeakReference => self.refusals.weak_references += 1,
                    ObjectRefusal::PackageAltrep => self.refusals.package_altrep += 1,
                    ObjectRefusal::WeakCache => self.refusals.weak_cache += 1,
                    ObjectRefusal::ExternalPointer => self.refusals.external_pointers += 1,
                }
            }
            let b = core.heap.block_of(x.0);
            let slot_bytes = if (*b).magic == BLOCK_MAGIC {
                SIZES[(*b).class as usize]
            } else if let Some(c) = core.heap.chunk_of(b as usize) {
                c.end - c.base - DATA_OFF
            } else {
                return;
            };
            self.queue.push_back(self.objs.len());
            self.objs.push((x, slot_bytes));
        }
    }
}

impl Core {
    /// The writer matcher and body scan shared by [`Core::audit_image`] and
    /// [`Core::audit_written_body`].
    fn scan_written(&self, bytes: &[u8], spec: &Spec) -> Result<(BodyAudit, Vec<UntracedWord>), Miss> {
        let mut sym_addrs: HashSet<usize, BuildFx> = HashSet::default();
        for s in self.syms.iter() {
            sym_addrs.insert(s.addr());
            // SAFETY: installed symbol in `self.syms` is live.
            let pname = unsafe { s.sexp_at(sym::OFF_PRINTNAME) };
            if !pname.is_null() {
                sym_addrs.insert(pname.addr());
            }
        }
        let matcher = WriterMatcher { core: self, shared_base: crate::shared::shared().segment_base(), sym_addrs };
        scan_body_impl(bytes, spec, Some(&matcher))
    }

    /// Write a heap image for `spec` and audit the written body both against
    /// the image's mapped range `[link_base, link_base + body_len)` and against
    /// this writer heap's live address ranges (heap chunks, shared constants,
    /// and installed symbols).
    ///
    /// # Safety
    /// As for [`Core::write_image`].
    pub unsafe fn audit_image<R: Trace + ?Sized>(
        &mut self,
        roots: &mut R,
        spec: &Spec,
    ) -> Result<ImageAudit, AuditFailure> {
        // SAFETY: the caller's contract.
        let bytes = unsafe { self.write_image(roots, spec) }?;
        let (body, stale_writer_words) = self.scan_written(&bytes, spec)?;
        Ok(ImageAudit { bytes, body, stale_writer_words })
    }

    /// Write a temporary diagnostic image body (admitting stage-2 refusal kinds
    /// such as `WEAKREFSXP` and non-binary `EXTPTRSXP`, while still refusing
    /// `EXTDATA`) and scan the written body with [`scan_body`] plus the
    /// stale-writer-address check.
    ///
    /// The temporary image bytes are discarded before returning so an audit
    /// buffer containing refused kinds can never be passed to [`crate::image::load`].
    ///
    /// # Safety
    /// As for [`Core::write_image`].
    pub unsafe fn audit_written_body<R: Trace + ?Sized>(
        &mut self,
        roots: &mut R,
        spec: &Spec,
    ) -> Result<WrittenBodyAudit, AuditFailure> {
        let admit = super::image::RebuiltAdmit::default();
        // SAFETY: the caller's contract.
        let bytes = unsafe { self.write_image_inner(roots, spec, &admit, &[], true) }?;
        let (body, stale_writer_words) = self.scan_written(&bytes, spec)?;
        Ok(WrittenBodyAudit { image_bytes: bytes.len(), body, stale_writer_words })
    }

    /// Audit every reachable object in this live heap for untraced 8-byte words
    /// holding an address in this heap, the shared constants segment, or the
    /// symbol arena.
    ///
    /// Unlike [`Core::write_image`], this walks through image-refused object
    /// kinds (`WEAKREFSXP`, external pointers outside the binary, package
    /// ALTREP, `EXTDATA`, `WEAK_CACHE`) and reports their counts in
    /// [`HeapAudit::refusals`], so canonical starts with loaded built-in DLLs
    /// can be audited completely before stage 2 strips/rebuilds them.
    ///
    /// # Safety
    /// Outside a collection; every edge `roots` shows is null or a live object
    /// of this heap or the process's, as for [`Core::collect`].
    pub unsafe fn audit_heap<R: Trace + ?Sized>(&mut self, roots: &mut R) -> HeapAudit {
        let sh = crate::shared::shared();
        let shared_base = sh.segment_base();

        let mut root_vals = Vec::new();
        roots.trace(&mut Values(&mut root_vals));

        let mut w = AuditWalk {
            seen: HashSet::default(),
            objs: Vec::new(),
            syms: Vec::new(),
            sym_addrs: HashSet::default(),
            queue: VecDeque::new(),
            shared_base,
            bin: binary_base(),
            heap_id: self.id(),
            refusals: HeapRefusalCounts {
                heap_weak_refs_list: self.weak_refs.iter().filter(|w| !w.is_null()).count(),
                ..Default::default()
            },
        };

        // SAFETY: no collection runs; heap root lists hold live objects.
        let (logged, pins) = unsafe { ((*self.remembered.0.get()).clone(), (*self.remembered.2.get()).clone()) };
        let frozen: Vec<Sexp> = self
            .frozen
            .iter()
            .copied()
            .filter(|f| {
                // SAFETY: frozen list entries are live objects of this heap.
                let fl = unsafe { f.flags() };
                fl & flags::FROZEN != 0
            })
            .collect();
        let installed: Vec<Sexp> = self.syms.iter().collect();
        let weak_refs: Vec<Sexp> = self.weak_refs.iter().copied().filter(|w| !w.is_null()).collect();

        // SAFETY: all roots, heap lists, and reachable edges are live.
        unsafe {
            for x in sh.all() {
                w.reach(self, x);
            }
            for &x in root_vals
                .iter()
                .chain(&frozen)
                .chain(&logged)
                .chain(pins.iter().map(|p| &p.0))
                .chain(&self.precious)
                .chain(&self.late.boundary)
                .chain(&installed)
                .chain(&weak_refs)
            {
                w.reach(self, x);
            }

            let mut edges = Vec::new();
            let mut sym_done = 0;
            loop {
                while let Some(i) = w.queue.pop_front() {
                    let x = w.objs[i].0;
                    edges.clear();
                    x.trace_fields(&mut Values(&mut edges));
                    if is_slots(x) {
                        edges.extend(slot_keys(x).into_iter().map(|k| k.1));
                    }
                    for_each_weakref_field(x, |_, e| edges.push(e));
                    for &e in &edges {
                        w.reach(self, e);
                    }
                }
                if sym_done == w.syms.len() {
                    break;
                }
                while sym_done < w.syms.len() {
                    let s = w.syms[sym_done];
                    sym_done += 1;
                    for o in [header::OFF_ATTRIB, sym::OFF_VALUE, sym::OFF_INTERNAL] {
                        w.reach(self, s.sexp_at(o));
                    }
                    if self.has_printname(s) {
                        w.reach(self, self.printname(s));
                    }
                }
            }
        }

        let matcher = WriterMatcher { core: self, shared_base, sym_addrs: w.sym_addrs };
        let mut audit =
            HeapAudit { objects: w.objs.len(), symbols: w.syms.len(), refusals: w.refusals, ..Default::default() };
        let mut fields = Vec::new();
        let mut traced_offs: HashSet<usize, BuildFx> = HashSet::default();

        // SAFETY: all `w.objs` are live objects of `self`.
        unsafe {
            for &(x, slot_bytes) in &w.objs {
                let sexptype = x.typ();
                let obj_flags = x.flags();
                let extra = x.extra();
                let def = defined_bytes(x, slot_bytes);
                let end = (def / 8) * 8;
                let obj_slice = std::slice::from_raw_parts(x.0 as *const u8, end);

                fields.clear();
                traced_offs.clear();
                x.trace_fields(&mut Offsets { base: x.addr(), out: &mut fields });
                for &(off, _) in &fields {
                    traced_offs.insert(off);
                }
                if is_slots(x) {
                    for (off, _, _) in slot_keys(x) {
                        traced_offs.insert(off);
                    }
                }
                for_each_weakref_field(x, |off, _| {
                    traced_offs.insert(off);
                });

                for field_off in (8..end).step_by(8) {
                    if is_metadata_word(sexptype, obj_flags, field_off) {
                        continue;
                    }
                    audit.words_scanned += 1;
                    if traced_offs.contains(&field_off) {
                        audit.traced_words += 1;
                        continue;
                    }
                    let word = rd_u64(obj_slice, field_off);
                    if word == 0 {
                        continue;
                    }
                    if let Some(kind) = matcher.classify(word) {
                        let in_atomic_payload =
                            is_atomic_payload_word(obj_slice, 0, sexptype, obj_flags, extra, field_off);
                        let hit = UntracedWord {
                            segment: "live",
                            obj_off: x.addr(),
                            field_off,
                            sexptype,
                            flags: obj_flags,
                            extra,
                            word,
                            kind,
                            in_atomic_payload,
                        };
                        if in_atomic_payload {
                            audit.atomic_payload_hits.push(hit);
                        } else {
                            audit.untraced.push(hit);
                        }
                    }
                }
            }
        }

        audit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Spec, reseal};

    struct Roots(Vec<Sexp>);
    impl Trace for Roots {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            for r in &mut self.0 {
                v.edge(r);
            }
        }
    }

    fn spec(n: usize) -> Spec {
        let shift = if cfg!(target_pointer_width = "64") { 40 } else { 24 };
        Spec {
            base: n << shift,
            span: 1 << 28,
            build_id: [11; 32],
            key: [13; 16],
            numeric: crate::image::NumericPolicy::Exact,
        }
    }

    #[test]
    fn audit_is_clean_across_all_supported_object_kinds_and_catches_missing_bitmap_bits() {
        let mut c = Core::new();
        if c.gc_move() {
            return;
        }
        // SAFETY: all allocated objects belong to `c` and are returned into `roots`.
        let mut roots = Roots(unsafe {
            let nil = c.nil();
            let sym = c.install(b"audit_sym").unwrap();
            let s = c.mk_char(b"hello", 0).unwrap();
            let sv = c.alloc_vector(STRSXP, 2).unwrap();
            sv.set_elt(0, s);
            sv.set_elt(1, c.blank_string());
            // BUILTINSXP and SPECIALSXP (car = offset, cdr/tag/aux = nil)
            let b = c.alloc_node(BUILTINSXP, Sexp::from_word(7 as *mut u8), nil, nil).unwrap();
            let sp = c.alloc_node(SPECIALSXP, Sexp::from_word(12 as *mut u8), nil, nil).unwrap();
            // Slot frame with capacity 7 (frame_bytes(7) = 288 in 320-byte class: has tail padding!)
            let frame = c.alloc_slot_frame(7, nil).unwrap();
            let slot0 = OFF_SLOTS;
            *(frame.as_ptr().add(slot0) as *mut u64) = sym.addr() as u64 | crate::slots::VALUE;
            frame.store(frame.as_ptr().add(slot0 + SLOT_VAL) as *mut Sexp, sv);
            // Tagged promise (unboxed double in PRVALUE)
            let prom = c.alloc_node(PROMSXP, nil, sv, frame).unwrap();
            prom.set_promise_unboxed(REALSXP, 42.5_f64.to_bits());
            // Epoch-tagged EXTPTRSXP
            let ep = c.alloc_node(EXTPTRSXP, nil, nil, nil).unwrap();
            ep.set_extptr_epoch(c.move_epoch());
            // Raw vector (plain bytes)
            let rv = c.alloc_vector(RAWSXP, 32).unwrap();
            std::ptr::write_bytes(rv.std_data(), 0x5a, 32);
            vec![sym, sv, b, sp, frame, prom, ep, rv]
        });

        let sp = spec(3);
        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let live = unsafe { c.audit_heap(&mut roots) };
        assert!(live.untraced.is_empty(), "live heap had untraced words: {:?}", live.untraced);
        assert!(live.atomic_payload_hits.is_empty(), "live payload hits: {:?}", live.atomic_payload_hits);
        assert!(live.objects >= 8 && live.traced_words > 0);

        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let img = unsafe { c.audit_image(&mut roots, &sp) }.expect("audit_image succeeds");
        assert!(img.body.untraced.is_empty(), "image body had untraced words: {:?}", img.body.untraced);
        assert!(img.body.atomic_payload_hits.is_empty(), "image payload hits: {:?}", img.body.atomic_payload_hits);
        assert!(img.stale_writer_words.is_empty(), "stale writer words: {:?}", img.stale_writer_words);
        assert!(img.body.bitmap_words > 0);

        // Negative test 1: inject an in-range image address into an untraced RAWSXP word.
        let mut forged = img.bytes.clone();
        let (h, t) = tables_of(&forged, &sp).unwrap();
        let body_off = h.body_off as usize;
        // Find the RAWSXP object in the Ordinary segment and plant `link_base + shared::OFFSETS[0]` in its payload.
        let mut planted = false;
        'outer: for seg in t.segments() {
            if seg.kind == Kind::Ordinary {
                let off_class = std::mem::offset_of!(Block, class);
                let off_starts = std::mem::offset_of!(Block, starts);
                for b in (seg.off..seg.off + seg.len).step_by(BLOCK) {
                    let ci = forged[body_off + b + off_class] as usize;
                    let slot = SIZES[ci];
                    for sw in 0..START_WORDS {
                        let mut bits = rd_u64(&forged, body_off + b + off_starts + sw * 8);
                        while bits != 0 {
                            let g = sw * 64 + bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let o = b + DATA_OFF + g * GRANULE;
                            if forged[body_off + o + header::OFF_TYPE] == RAWSXP && slot >= vector::OFF_DATA + 8 {
                                let target = t.link_base() + crate::shared::OFFSETS[0] as u64;
                                forged[body_off + o + vector::OFF_DATA..body_off + o + vector::OFF_DATA + 8]
                                    .copy_from_slice(&target.to_le_bytes());
                                planted = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        assert!(planted, "failed to locate RAWSXP in written image");
        assert!(reseal(&mut forged, &sp.key));
        let bad = scan_body(&forged, &sp).expect("forged image parses");
        assert_eq!(bad.untraced.len(), 1, "scanner must catch planted in-range word: {:?}", bad.untraced);
        assert_eq!(bad.untraced[0].sexptype, RAWSXP);
        assert_eq!(bad.untraced[0].field_off, vector::OFF_DATA);
        assert_eq!(bad.untraced[0].kind, "image-range");
    }

    #[test]
    fn audit_catches_stale_writer_address_in_untraced_rawsxp() {
        let mut c = Core::new();
        if c.gc_move() {
            return;
        }
        // SAFETY: `rv` and `s` are freshly allocated live objects of `c`.
        let mut roots = Roots(unsafe {
            let rv = c.alloc_vector(RAWSXP, 16).unwrap();
            let s = c.mk_char(b"target", 0).unwrap();
            // Deliberately plant a live heap object's address into an untraced RAWSXP.
            *(rv.std_data() as *mut u64) = s.addr() as u64;
            vec![rv, s]
        });
        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let live = unsafe { c.audit_heap(&mut roots) };
        assert_eq!(live.untraced.len(), 1, "audit_heap must catch planted live address: {:?}", live.untraced);
        assert_eq!(live.untraced[0].sexptype, RAWSXP);
        assert_eq!(live.untraced[0].field_off, vector::OFF_DATA);
        assert_eq!(live.untraced[0].kind, "writer-heap");

        let sp = spec(4);
        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let img = unsafe { c.audit_image(&mut roots, &sp) }.expect("audit_image succeeds");
        assert_eq!(
            img.stale_writer_words.len(),
            1,
            "audit_image must catch stale writer address copied un-remapped: {:?}",
            img.stale_writer_words
        );
        assert_eq!(img.stale_writer_words[0].sexptype, RAWSXP);
        assert_eq!(img.stale_writer_words[0].field_off, vector::OFF_DATA);
        assert_eq!(img.stale_writer_words[0].kind, "writer-heap");
    }

    #[test]
    fn scan_body_rejects_corrupt_name_length_without_overflow_or_hang() {
        let mut c = Core::new();
        if c.gc_move() {
            return;
        }
        let mut roots = Roots(vec![c.install(b"corrupt_name_test").unwrap()]);
        let sp = spec(5);
        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let mut forged = unsafe { c.write_image(&mut roots, &sp) }.expect("write_image succeeds");
        let (h, t) = tables_of(&forged, &sp).unwrap();
        let body_off = h.body_off as usize;
        let names_seg = t.segments().iter().find(|s| s.kind == Kind::Names).expect("image has Names segment");
        let len_off = body_off + names_seg.off + DATA_OFF + charsxp::OFF_LEN;
        // u64::MAX would overflow unchecked `charsxp_bytes(len)` / wrap to 0 in release.
        forged[len_off..len_off + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(scan_body(&forged, &sp), Err(Miss::Table("a name's length is out of range")));
        // A non-overflowing length larger than the segment must also be rejected.
        forged[len_off..len_off + 8].copy_from_slice(&(names_seg.len as u64).to_le_bytes());
        assert_eq!(scan_body(&forged, &sp), Err(Miss::Table("a name's length is out of range")));
    }

    #[test]
    fn audit_written_body_covers_weak_ref_list_only_graphs_and_refuses_extdata() {
        let mut c = Core::new();
        if c.gc_move() {
            return;
        }
        // 1. A weakref registered ONLY on `Core::weak_refs` (not reachable from
        // `roots`) whose value is a RAWSXP containing a planted live heap address.
        // SAFETY: all objects are allocated on `c` and initialized before registration.
        unsafe {
            let nil = c.nil();
            let key = c.mk_char(b"weak_key", 0).unwrap();
            let rv = c.alloc_vector(RAWSXP, 16).unwrap();
            *(rv.std_data() as *mut u64) = key.addr() as u64;
            let wr = c.alloc_vector(WEAKREFSXP, 4).unwrap();
            wr.set_elt(0, key);
            wr.set_elt(1, rv);
            wr.set_elt(2, nil);
            wr.set_elt(3, nil);
            c.register_weak_ref(wr);
        }
        let mut empty_roots = Roots(Vec::new());
        let sp = spec(6);
        // SAFETY: `empty_roots` is valid, outside a collection.
        let written = unsafe { c.audit_written_body(&mut empty_roots, &sp) }.expect("audit_written_body succeeds");
        assert_eq!(
            written.stale_writer_words.len(),
            1,
            "audit_written_body must walk self.weak_refs and catch planted word: {:?}",
            written.stale_writer_words
        );
        assert_eq!(written.stale_writer_words[0].sexptype, RAWSXP);
        assert_eq!(written.stale_writer_words[0].field_off, vector::OFF_DATA);

        // 2. EXTDATA remains refused even in audit_written_body mode.
        let mut buf = [0u8; 8];
        // SAFETY: `buf` outlives the audit call and `release` is `None`.
        let mut ext_roots =
            Roots(vec![unsafe { c.alloc_extdata(RAWSXP, buf.as_mut_ptr(), buf.len(), 0, None).unwrap() }]);
        // SAFETY: `ext_roots` holds a live object of `c`, outside a collection.
        let res = unsafe { c.audit_written_body(&mut ext_roots, &sp) };
        assert_eq!(res.err(), Some(AuditFailure::Refused(Refusal::ExternalData)));
    }

    #[test]
    fn scan_body_checks_v3_reloc_checksum_and_heap_tables_padding() {
        let mut c = Core::new();
        if c.gc_move() {
            return;
        }
        let mut roots = Roots(vec![c.install(b"v3_audit_sym").unwrap()]);
        let sp = spec(7);
        // SAFETY: `roots` holds live objects of `c`, outside a collection.
        let img = unsafe { c.audit_image(&mut roots, &sp) }.expect("audit_image succeeds");
        assert!(img.body.untraced.is_empty());
        assert!(img.stale_writer_words.is_empty());

        // Flipping a bit in the trailing `reloc` section must fail checksum verification.
        let mut bad_reloc = img.bytes.clone();
        let last = bad_reloc.len() - 1;
        bad_reloc[last] ^= 0x01;
        assert_eq!(scan_body(&bad_reloc, &sp), Err(Miss::Checksum));

        // Planting an in-range address in `Kind::HeapTables` trailing padding must be caught.
        let mut bad_pad = img.bytes.clone();
        let (h, t) = tables_of(&bad_pad, &sp).unwrap();
        let ht_seg = t.segments().iter().find(|s| s.kind == Kind::HeapTables).expect("image has HeapTables segment");
        let pad_off = h.body_off as usize + ht_seg.off + ht_seg.len - 8;
        let target = t.link_base() + crate::shared::OFFSETS[0] as u64;
        bad_pad[pad_off..pad_off + 8].copy_from_slice(&target.to_le_bytes());
        let res = scan_body(&bad_pad, &sp).expect("forged padding parses");
        assert_eq!(res.untraced.len(), 1, "scanner must catch stray word in HeapTables padding: {:?}", res.untraced);
        assert_eq!(res.untraced[0].segment, "heap-tables");
        assert_eq!(res.untraced[0].kind, "image-range");
    }
}
