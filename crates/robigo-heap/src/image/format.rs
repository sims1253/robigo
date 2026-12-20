//! The heap image's file format (docs/ledger/g6/2026-12-09-heap-image.md
//! has the layout table): a header, the tables, then the body, which is the
//! image's address range as it is mapped. Plain bytes in and out: nothing
//! here reads or writes an object, so Miri runs all of it.
//!
//! ```text
//! 0          header       HEADER_LEN bytes, little-endian words
//! HEADER_LEN tables       u64 words: segments, shared offsets, in-body
//!                         table descriptors, binary-relative words, the
//!                         heap's state and small root/log lists
//! body_off   body         body_len bytes, BODY_ALIGN-aligned in the file,
//!                         the bytes of [link_base, link_base + body_len):
//!                         process segments (shared, symbols, names, arena
//!                         symtab), heap blocks, and in-body heap tables
//!                         (CHARSXP cache, symtab, printnames, frozen list)
//! reloc_off  reloc        reloc_len bytes: pointer bitmap for relocated or
//!                         non-pristine loads (never read on a fixed
//!                         pristine load)
//! ```
//!
//! The checksum is keyed ([`keyed_sum`]) and covers the header (with the
//! checksum field zeroed) and the compact tables. A second keyed checksum in
//! the header (`RELOC_SUM`) covers `reloc` and is verified when `reloc` is
//! read. The body is not hashed at load (docs/namespace-snapshot.md, "Where
//! images live, and trust").

use super::Miss;
use robigo_numerics::policy::NumericPolicy;

/// The file's first bytes.
pub(crate) const MAGIC: [u8; 8] = *b"RBGOHEAP";
/// The format's version: a change to anything in this file. (4: trailing
/// authenticated embedder metadata blob inside `tables`, for start-image
/// `StartInputs` manifest + `Persist` isolate state.)
pub(crate) const FORMAT: u32 = 4;
/// The header's bytes (a multiple of 8).
pub const HEADER_LEN: usize = 256;
/// The body's alignment in the file and in memory: a block's, so a 64 KiB
/// page size maps it too.
pub const BODY_ALIGN: usize = crate::heap::BLOCK;
/// The header's fields, by byte offset: the one definition that
/// [`Header::encode`], [`Header::decode`], `image::reseal` and
/// `image::checked_ranges` read (the mutation script checks its copy of the
/// two table words against `heap_image ranges`).
pub(crate) mod off {
    pub const MAGIC: usize = 0;
    pub const FORMAT: usize = 8;
    pub const HEADER_LEN: usize = 12;
    pub const LAYOUT: usize = 16;
    /// 32 bytes.
    pub const BUILD_ID: usize = 24;
    pub const LINK_BASE: usize = 56;
    pub const SPAN: usize = 64;
    pub const TABLES_OFF: usize = 72;
    pub const TABLES_LEN: usize = 80;
    pub const BODY_OFF: usize = 88;
    pub const BODY_LEN: usize = 96;
    pub const FILE_LEN: usize = 104;
    pub const ABI: usize = 112;
    pub const NUMERIC: usize = 120;
    pub const RELOC_OFF: usize = 128;
    pub const RELOC_LEN: usize = 136;
    /// Keyed checksum over the trailing `reloc` bitmap, 16 bytes.
    pub const RELOC_SUM: usize = 144;
    /// The checksum over header (zeroed here) and compact tables, 16 bytes.
    pub const SUM: usize = 160;
    const _: () = assert!(
        BUILD_ID + 32 == LINK_BASE
            && NUMERIC + 8 == RELOC_OFF
            && RELOC_SUM + 16 == SUM
            && SUM + 16 <= super::HEADER_LEN
    );
}
/// Where the checksum is in the header.
const SUM_OFF: usize = off::SUM;

/// A segment's kind: what its blocks hold, which says what a pointer into it
/// becomes at a load.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    /// The shared constants' segment (`shared.rs`): one pseudo block.
    Shared = 1,
    /// Symbols, 48 bytes each, packed in pseudo blocks.
    Symbols = 2,
    /// The symbols' name records, packed in pseudo blocks (a long name's
    /// segment has one header for several blocks).
    Names = 3,
    /// The process symbol arena's open-addressed table (`SymTable`), kept
    /// with the process segments when adopted.
    ArenaSymTab = 4,
    /// Heap blocks of immortal objects (the frozen boot heap and the
    /// heap's other immortal objects).
    Frozen = 5,
    /// Heap blocks of ordinary objects.
    Ordinary = 6,
    /// One large object's chunk.
    Large = 7,
    /// The heap's own in-body tables (CHARSXP cache, symbol table,
    /// printnames, frozen list), unmapped when the heap drops.
    HeapTables = 8,
}

impl Kind {
    pub(crate) fn from_word(w: u64) -> Option<Kind> {
        Some(match w {
            1 => Kind::Shared,
            2 => Kind::Symbols,
            3 => Kind::Names,
            4 => Kind::ArenaSymTab,
            5 => Kind::Frozen,
            6 => Kind::Ordinary,
            7 => Kind::Large,
            8 => Kind::HeapTables,
            _ => return None,
        })
    }
}

/// What a header must match to be this process's image: each a typed miss
/// when it does not ([`Miss::Layout`], [`Miss::Abi`],
/// [`Miss::NumericPolicy`], [`Miss::Build`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Keys {
    /// [`layout_version`]
    pub(crate) layout: u64,
    /// [`abi_version`]
    pub(crate) abi: u64,
    /// the runtime's numeric policy the heap was made under
    pub(crate) numeric: NumericPolicy,
    pub(crate) build_id: [u8; 32],
}

impl Keys {
    /// This build's and process's keys for an image of `spec`.
    pub(crate) fn of(spec: &super::Spec) -> Keys {
        Keys { layout: layout_version(), abi: abi_version(), numeric: spec.numeric, build_id: spec.build_id }
    }
}

/// A numeric policy's word in the header.
fn policy_word(p: NumericPolicy) -> u64 {
    match p {
        NumericPolicy::Exact => 1,
        NumericPolicy::Fast => 2,
    }
}

fn policy_of(w: u64) -> Option<NumericPolicy> {
    [NumericPolicy::Exact, NumericPolicy::Fast].into_iter().find(|&p| policy_word(p) == w)
}

/// The header's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) keys: Keys,
    pub(crate) link_base: u64,
    pub(crate) span: u64,
    pub(crate) tables_off: u64,
    pub(crate) tables_len: u64,
    pub(crate) body_off: u64,
    pub(crate) body_len: u64,
    pub(crate) reloc_off: u64,
    pub(crate) reloc_len: u64,
    pub(crate) reloc_sum: [u8; 16],
    pub(crate) file_len: u64,
}

fn put(b: &mut [u8], off: usize, w: u64) {
    b[off..off + 8].copy_from_slice(&w.to_le_bytes());
}
fn get(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

impl Header {
    /// The header's bytes, checksum zeroed.
    pub(crate) fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[off::MAGIC..off::MAGIC + 8].copy_from_slice(&MAGIC);
        b[off::FORMAT..off::FORMAT + 4].copy_from_slice(&FORMAT.to_le_bytes());
        b[off::HEADER_LEN..off::HEADER_LEN + 4].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        put(&mut b, off::LAYOUT, self.keys.layout);
        b[off::BUILD_ID..off::BUILD_ID + 32].copy_from_slice(&self.keys.build_id);
        put(&mut b, off::LINK_BASE, self.link_base);
        put(&mut b, off::SPAN, self.span);
        put(&mut b, off::TABLES_OFF, self.tables_off);
        put(&mut b, off::TABLES_LEN, self.tables_len);
        put(&mut b, off::BODY_OFF, self.body_off);
        put(&mut b, off::BODY_LEN, self.body_len);
        put(&mut b, off::FILE_LEN, self.file_len);
        put(&mut b, off::ABI, self.keys.abi);
        put(&mut b, off::NUMERIC, policy_word(self.keys.numeric));
        put(&mut b, off::RELOC_OFF, self.reloc_off);
        put(&mut b, off::RELOC_LEN, self.reloc_len);
        b[off::RELOC_SUM..off::RELOC_SUM + 16].copy_from_slice(&self.reloc_sum);
        b
    }

    /// The header of `b`'s first bytes, its fixed parts checked (magic,
    /// format, length, then `want`'s keys: layout, ABI, numeric policy,
    /// build id), its numbers in bounds of `file_len` and of each other. The
    /// checksum is the caller's ([`verify`]).
    pub(crate) fn decode(b: &[u8], want: &Keys, actual_len: u64) -> Result<Header, Miss> {
        if b.len() < HEADER_LEN {
            return Err(Miss::Truncated);
        }
        if b[off::MAGIC..off::MAGIC + 8] != MAGIC {
            return Err(Miss::Magic);
        }
        let format = u32::from_le_bytes(b[off::FORMAT..off::FORMAT + 4].try_into().unwrap());
        let hlen = u32::from_le_bytes(b[off::HEADER_LEN..off::HEADER_LEN + 4].try_into().unwrap());
        if format != FORMAT {
            return Err(Miss::Format(format));
        }
        if hlen as usize != HEADER_LEN {
            return Err(Miss::Header("the header's length"));
        }
        let numeric = policy_of(get(b, off::NUMERIC)).ok_or(Miss::Header("its numeric policy"))?;
        let h = Header {
            keys: Keys {
                layout: get(b, off::LAYOUT),
                abi: get(b, off::ABI),
                numeric,
                build_id: b[off::BUILD_ID..off::BUILD_ID + 32].try_into().unwrap(),
            },
            link_base: get(b, off::LINK_BASE),
            span: get(b, off::SPAN),
            tables_off: get(b, off::TABLES_OFF),
            tables_len: get(b, off::TABLES_LEN),
            body_off: get(b, off::BODY_OFF),
            body_len: get(b, off::BODY_LEN),
            reloc_off: get(b, off::RELOC_OFF),
            reloc_len: get(b, off::RELOC_LEN),
            reloc_sum: b[off::RELOC_SUM..off::RELOC_SUM + 16].try_into().unwrap(),
            file_len: get(b, off::FILE_LEN),
        };
        if h.keys.layout != want.layout {
            return Err(Miss::Layout);
        }
        if h.keys.abi != want.abi {
            return Err(Miss::Abi);
        }
        if h.keys.numeric != want.numeric {
            return Err(Miss::NumericPolicy { image: h.keys.numeric, this: want.numeric });
        }
        if h.keys.build_id != want.build_id {
            return Err(Miss::Build);
        }
        if h.file_len != actual_len {
            return Err(Miss::Truncated);
        }
        let block = crate::heap::BLOCK as u64;
        let expected_reloc_len = (h.body_len / 8).div_ceil(64).checked_mul(8);
        let ok = h.tables_off == HEADER_LEN as u64
            && h.tables_len.is_multiple_of(8)
            && h.tables_off.checked_add(h.tables_len).is_some_and(|e| e <= h.body_off)
            && h.body_off.is_multiple_of(BODY_ALIGN as u64)
            && h.body_len.is_multiple_of(block)
            && h.body_len > 0
            && h.body_off.checked_add(h.body_len) == Some(h.reloc_off)
            && Some(h.reloc_len) == expected_reloc_len
            && h.reloc_off.checked_add(h.reloc_len) == Some(h.file_len)
            && h.link_base.is_multiple_of(block)
            && h.link_base != 0
            && h.span >= h.body_len
            && h.span.is_multiple_of(block)
            && h.link_base.checked_add(h.span).is_some_and(|e| e <= 1 << 47);
        if !ok {
            return Err(Miss::Header("its offsets and lengths are inconsistent"));
        }
        Ok(h)
    }
}

/// The checksum of `header` (its checksum field zeroed) and `tables`, keyed
/// with `key`, written into `header`.
pub(crate) fn seal(header: &mut [u8; HEADER_LEN], tables: &[u8], key: &[u8; 16]) {
    header[SUM_OFF..SUM_OFF + 16].fill(0);
    let s = keyed_sum(key, &[&header[..], tables]);
    header[SUM_OFF..SUM_OFF + 16].copy_from_slice(&s);
}

/// Whether `header`'s checksum is the one [`seal`] wrote with `key`.
pub(crate) fn verify(header: &[u8], tables: &[u8], key: &[u8; 16]) -> bool {
    let mut h: [u8; HEADER_LEN] = header[..HEADER_LEN].try_into().unwrap();
    let want: [u8; 16] = h[SUM_OFF..SUM_OFF + 16].try_into().unwrap();
    h[SUM_OFF..SUM_OFF + 16].fill(0);
    keyed_sum(key, &[&h[..], tables]) == want
}

/// The keyed checksum of the trailing `reloc` bitmap.
pub(crate) fn seal_reloc(reloc: &[u8], key: &[u8; 16]) -> [u8; 16] {
    keyed_sum(key, &[reloc])
}

/// Whether `reloc` matches `want` under `key`.
pub(crate) fn verify_reloc(reloc: &[u8], want: &[u8; 16], key: &[u8; 16]) -> bool {
    keyed_sum(key, &[reloc]) == *want
}

/// A keyed 128-bit checksum of `parts`, each a multiple of 8 bytes long:
/// two lanes of multiply-rotate over the little-endian words, seeded from
/// the key, finished with the length. A damage check that the key's owner
/// alone can recompute; not a MAC against an attacker who can read the
/// key's directory (the trust section of docs/namespace-snapshot.md: that
/// attacker can already edit `~/.Rprofile`). About 4 instructions a byte.
pub(crate) fn keyed_sum(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 16] {
    const P1: u64 = 0x9e37_79b9_7f4a_7c15;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    let k0 = u64::from_le_bytes(key[0..8].try_into().unwrap());
    let k1 = u64::from_le_bytes(key[8..16].try_into().unwrap());
    let (mut a, mut b) = (k0 ^ P1, k1 ^ P2);
    let mut n = 0u64;
    for p in parts {
        debug_assert!(p.len().is_multiple_of(8));
        for w in p.chunks_exact(8) {
            let w = u64::from_le_bytes(w.try_into().unwrap());
            a = (a ^ w).wrapping_mul(P1).rotate_left(29);
            b = (b.wrapping_add(w) ^ (a >> 17)).wrapping_mul(P2).rotate_left(31);
        }
        n += p.len() as u64;
    }
    let fmix = |mut x: u64| {
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^ (x >> 33)
    };
    let a = fmix(a ^ n ^ k1);
    let b = fmix(b ^ n.rotate_left(32) ^ k0 ^ a);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&a.to_le_bytes());
    out[8..16].copy_from_slice(&b.to_le_bytes());
    out
}

/// The heap layout's version: a hash of every size, offset and bit this
/// format copies blocks and objects by (the layout's table, the block
/// header, the size classes, the shared segment, the slot map), so that an
/// image of another layout is a miss, never a misread.
pub(crate) fn layout_version() -> u64 {
    use crate::heap::{BLOCK, DATA_OFF, SIZES, START_WORDS};
    use crate::layout::{TABLE, node, slots};
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |w: u64| {
        for b in w.to_le_bytes() {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(FORMAT as u64);
    for (name, v) in TABLE {
        for b in name.bytes() {
            mix(b as u64);
        }
        mix(*v);
    }
    for w in [
        BLOCK,
        DATA_OFF,
        START_WORDS,
        std::mem::size_of::<crate::heap::Block>(),
        crate::heap::REMEMBERED_OFF,
        crate::heap::LARGE_CELLS_OFF,
        node::SIZE,
        slots::OFF_SLOTS,
        slots::SLOT_SIZE,
        crate::shared::SEGMENT,
        crate::layout::sym::OFF_ID,
        crate::layout::extptr::OFF_ADDR,
    ] {
        mix(w as u64);
    }
    for s in SIZES {
        mix(s as u64);
    }
    for (o, (t, len)) in crate::shared::OFFSETS.into_iter().zip(crate::shared::OBJECT_KINDS) {
        mix(o as u64);
        mix(t as u64);
        mix(len as u64);
    }
    // what a vector's ALTREP storage bits mean (#1290: decoupled from
    // `OWN_ALTREP`): the image copies `extra` words as they are, so a build
    // that reads them as another storage must not take them
    {
        use crate::layout::{AltrepStorage, extra::vector};
        mix(vector::ALTREP_STORAGE_SHIFT as u64);
        mix(vector::ALTREP_STORAGE_MASK as u64);
        mix(vector::OWN_ALTREP as u64);
        for s in [
            AltrepStorage::Contiguous,
            AltrepStorage::CompactSeq,
            AltrepStorage::DeferredString,
            AltrepStorage::PackageAltrep,
        ] {
            mix(s.extra_bits() as u64);
            mix(s.is_non_allocating() as u64);
            for altrep in [false, true] {
                mix(AltrepStorage::decode(altrep, s.extra_bits()) as u64);
            }
        }
        mix(crate::layout::own_seq::INFO_LENGTH as u64);
        mix(crate::layout::own_seq::INFO_FIRST as u64);
        mix(crate::layout::own_seq::INFO_INCREMENT as u64);
    }
    mix(crate::layout::extra::extptr::EPOCH_TAG as u64);
    h
}

/// The target ABI facts an image's bytes depend on beyond the layout: byte
/// order (every word is read as stored), the word size, C's `char`
/// signedness (GNU R's `R_Newhashpjw` reads names as `char`), and the hashes
/// stored in the body themselves: a symbol's name hash ([`crate::sym_hash`],
/// in its id word) and a CHARSXP's cache hash ([`crate::hash_bytes`]),
/// probed on bytes past ASCII, where a signedness change shows. An image of
/// another ABI is [`Miss::Abi`], never a heap whose hashes disagree with
/// this process's.
pub(crate) fn abi_version() -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |w: u64| {
        for b in w.to_le_bytes() {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(cfg!(target_endian = "little") as u64);
    mix(usize::BITS as u64);
    mix((std::ffi::c_char::MIN != 0) as u64);
    const PROBE: &[u8] = b"robigo \x80\xa9\xe9\xff name";
    mix(crate::sym_hash(PROBE) as u64);
    mix(crate::hash_bytes(PROBE) as u64);
    h
}

/// The tables as they are written: u64 words.
#[derive(Default)]
pub(crate) struct TableWriter(pub(crate) Vec<u64>);

impl TableWriter {
    pub(crate) fn word(&mut self, w: u64) {
        self.0.push(w);
    }
    /// Words with no count before them.
    pub(crate) fn raw(&mut self, ws: &[u64]) {
        self.0.extend_from_slice(ws);
    }
    pub(crate) fn words(&mut self, ws: &[u64]) {
        self.word(ws.len() as u64);
        self.0.extend_from_slice(ws);
    }
    /// An arbitrary byte slice, encoded as its byte length word followed by
    /// `ceil(len / 8)` little-endian u64 words (tail padded with zero bytes).
    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.word(b.len() as u64);
        for chunk in b.chunks(8) {
            let mut w = [0u8; 8];
            w[..chunk.len()].copy_from_slice(chunk);
            self.0.push(u64::from_le_bytes(w));
        }
    }
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

/// The tables as they are read: every read is bounds-checked, and a count
/// is checked against what is left before anything is allocated for it,
/// so damaged tables are a miss, never a panic or an allocation of garbage
/// size.
pub(crate) struct TableReader<'a> {
    b: &'a [u8],
    at: usize,
}

const SHORT: Miss = Miss::Table("a table runs past the tables' end");

impl<'a> TableReader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        TableReader { b, at: 0 }
    }
    pub(crate) fn word(&mut self) -> Result<u64, Miss> {
        let w = self.b.get(self.at..self.at + 8).ok_or(SHORT)?;
        self.at += 8;
        Ok(u64::from_le_bytes(w.try_into().unwrap()))
    }
    /// A count of items of `per` words each, which must fit what is left.
    pub(crate) fn count(&mut self, per: usize) -> Result<usize, Miss> {
        let n = self.word()?;
        let left = (self.b.len() - self.at) / 8;
        if per != 0 && n > (left / per) as u64 {
            return Err(SHORT);
        }
        Ok(n as usize)
    }
    /// The reader's offset in the tables.
    pub(crate) fn position(&self) -> usize {
        self.at
    }
    /// A list of words ([`TableWriter::words`]), as its offset in the
    /// tables and its count.
    pub(crate) fn span_words(&mut self) -> Result<(usize, usize), Miss> {
        let n = self.count(1)?;
        let at = self.at;
        self.at += 8 * n;
        Ok((at, n))
    }
    /// A byte slice ([`TableWriter::bytes`]), as its offset in the tables and
    /// its exact byte length (checking that the padded length fits and any
    /// trailing padding bytes are zero).
    pub(crate) fn span_bytes(&mut self) -> Result<(usize, usize), Miss> {
        let n_u64 = self.word()?;
        let n = usize::try_from(n_u64).map_err(|_| SHORT)?;
        let padded = n.checked_add(7).ok_or(SHORT)? & !7;
        let end = self.at.checked_add(padded).ok_or(SHORT)?;
        if end > self.b.len() {
            return Err(SHORT);
        }
        if self.b[self.at + n..end].iter().any(|&b| b != 0) {
            return Err(Miss::Table("non-zero padding after metadata bytes"));
        }
        let at = self.at;
        self.at = end;
        Ok((at, n))
    }
    pub(crate) fn done(&self) -> Result<(), Miss> {
        if self.at == self.b.len() { Ok(()) } else { Err(Miss::Table("the tables have trailing bytes")) }
    }
}

/// The `i`th little-endian word of `b`.
#[inline(always)]
pub(crate) fn word_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Keys {
        Keys { layout: layout_version(), abi: abi_version(), numeric: NumericPolicy::Exact, build_id: [7; 32] }
    }

    fn header() -> Header {
        let body_len = 2 * crate::heap::BLOCK as u64;
        let reloc_off = BODY_ALIGN as u64 + body_len;
        let reloc_len = (body_len / 8).div_ceil(64) * 8;
        Header {
            keys: keys(),
            link_base: 0x1e00_0000_0000,
            span: 1 << 30,
            tables_off: HEADER_LEN as u64,
            tables_len: 64,
            body_off: BODY_ALIGN as u64,
            body_len,
            reloc_off,
            reloc_len,
            reloc_sum: [0x11; 16],
            file_len: reloc_off + reloc_len,
        }
    }

    #[test]
    fn a_header_round_trips_and_its_checks_name_each_field() {
        let h = header();
        let k = keys();
        let b = h.encode();
        let with = |f: &dyn Fn(&mut Keys)| {
            let mut k = keys();
            f(&mut k);
            k
        };
        assert_eq!(Header::decode(&b, &k, h.file_len), Ok(h.clone()));
        assert_eq!(Header::decode(&b[..100], &k, h.file_len), Err(Miss::Truncated));
        assert_eq!(Header::decode(&b, &with(&|k| k.layout ^= 1), h.file_len), Err(Miss::Layout));
        assert_eq!(Header::decode(&b, &with(&|k| k.abi ^= 1), h.file_len), Err(Miss::Abi));
        assert_eq!(
            Header::decode(&b, &with(&|k| k.numeric = NumericPolicy::Fast), h.file_len),
            Err(Miss::NumericPolicy { image: NumericPolicy::Exact, this: NumericPolicy::Fast })
        );
        assert_eq!(Header::decode(&b, &with(&|k| k.build_id = [0; 32]), h.file_len), Err(Miss::Build));
        assert_eq!(Header::decode(&b, &k, h.file_len - 1), Err(Miss::Truncated));
        let mut bad = b;
        bad[0] ^= 1;
        assert_eq!(Header::decode(&bad, &k, h.file_len), Err(Miss::Magic));
        let mut bad = b;
        bad[8] = 9;
        assert_eq!(Header::decode(&bad, &k, h.file_len), Err(Miss::Format(9)));
        let mut bad = b;
        bad[off::NUMERIC] = 9;
        assert_eq!(Header::decode(&bad, &k, h.file_len), Err(Miss::Header("its numeric policy")));
        // an inconsistent length: the body past the file's end
        let mut h2 = h.clone();
        h2.body_len += crate::heap::BLOCK as u64;
        assert!(matches!(Header::decode(&h2.encode(), &k, h.file_len), Err(Miss::Header(_)) | Err(Miss::Truncated)));
    }

    #[test]
    fn the_checksum_sees_every_bit_of_header_and_tables() {
        let key = [3u8; 16];
        let mut hb = header().encode();
        let tables: Vec<u8> = (0..64u8).collect();
        seal(&mut hb, &tables, &key);
        assert!(verify(&hb, &tables, &key));
        assert!(!verify(&hb, &tables, &[4u8; 16]), "another key");
        for bit in (0..HEADER_LEN * 8).step_by(13) {
            let mut b = hb;
            b[bit / 8] ^= 1 << (bit % 8);
            assert!(!verify(&b, &tables, &key), "header bit {bit}");
        }
        for bit in 0..tables.len() * 8 {
            let mut t = tables.clone();
            t[bit / 8] ^= 1 << (bit % 8);
            assert!(!verify(&hb, &t, &key), "table bit {bit}");
        }
    }

    #[test]
    fn a_reader_refuses_counts_past_the_end() {
        let mut w = TableWriter::default();
        w.words(&[1, 2, 3]);
        w.word(u64::MAX);
        let b = w.into_bytes();
        let mut r = TableReader::new(&b);
        assert_eq!(r.span_words().unwrap(), (8, 3));
        assert!(r.count(1).is_err(), "a count larger than the rest");
        let mut r = TableReader::new(&b[..16]);
        assert!(r.span_words().is_err());
    }
}
