//! The translation cache (C1): translations of the byte code in lazy-load
//! databases, read where a translation would be made ([`crate::compile`]'s
//! `translate_code`). The tree's are written when the tree is built
//! (`scripts/rt-home-db.sh`, with `ROBIGO_TRANSLATION_CACHE_WRITE=1`, for
//! every package's code database); an installed package's when its database
//! is written (`lazyLoadDBinsertValue`, at `R CMD INSTALL`'s lazy-load step:
//! [`install_record_key`], [`write_installed`]). A start never writes it. A
//! file that does not match the running binary (its GNU build ID) or its
//! stamp (the tree's `.rt-home-db`; for an installed package's, also its
//! `.rdx`'s checksum) is ignored whole, and robigo-rt translates as it does
//! without one; `ROBIGO_TRANSLATION_CACHE=0` turns it off.
//!
//! **Where it is.** The tree's, beside R_HOME, never inside it:
//! `<R_HOME>-cache/<pkg>.rtc` (`<prefix>/lib/robigo-cache` for an installed
//! tree, whose R_HOME is `<prefix>/lib/robigo`; `.robigo/rt-home-db-cache`
//! for the development tree). Nothing under R_HOME changes, and the `.rdb`
//! files stay GNU R's bytes. An installed package's, beside its database:
//! `<lib>/<pkg>/R/.<pkg>.rtc` (a dot file: `list.files()` and `dir()` show
//! what GNU R's would), so it moves with the package from a staged install's
//! directory. Nowhere else: nothing a user sets points the reader at
//! another file (the tree is chosen as R_HOME is, a package's database by
//! its path).
//!
//! **The key.** A record of `<R_HOME>/library/<pkg>/R/<pkg>.rdb` (or of an
//! installed package's `<lib>/<pkg>/R/<pkg>.rdb`) is read by
//! `lazyLoadDBfetch` with its offset; its reader numbers the BCODESXPs it
//! makes, in order ([`RecordKey`]), and marks one that has an entry with a
//! stub in its fourth word (`aux`): a 16-byte RAWSXP naming the database,
//! the record and the ordinal. `aux` holds R_NilValue (no translation), a
//! code object (the translation) or a stub, nothing else; every reader tests
//! for a code object first (`code::cached`), so a stub reads as "not
//! translated yet" everywhere, and only the translation's miss path looks it
//! up. A promise's code is keyed with its forcing frame's shape too.
//!
//! **Untrusted input.** An entry is decoded field by field ([`format`]),
//! its constants resolved by checked paths from the BCODESXP's own pool,
//! and passed through [`crate::code::Verified::from_cached_translation_with`]
//! (which enforces both [`crate::code::typed_ok`] and the cache-only
//! invariants in one pass; the writer and verify-mode reference decoder use
//! [`typed_ok`]). Any failure is a miss: the code is translated as it would
//! be with no cache.

#![allow(unsafe_code)]

pub(crate) mod format;

/// The format's reader over arbitrary bytes, for the fuzz target
/// (fuzz/fuzz_targets/rtc.rs): a file's header, then every entry it lists,
/// decoded and checksummed. Returns how many entries decoded; never panics.
pub fn fuzz_decode(b: &[u8]) -> usize {
    let Some(h) = format::header(b) else { return 0 };
    (0..h.rows().min(1 << 16)).filter(|&i| h.entry(b, i as u32).is_some()).count()
}

use crate::code::Built;
use crate::ir::{Ins, Op};
use format::{Entry, Imm, KRef, Key, Step};
use robigo_heap::types::*;
use robigo_heap::{NeedGc, Sexp};
use robigo_rtcore::{Cx, Ref};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

// ---- the stub in a BCODESXP's `aux` -------------------------------------------

/// A stub's first two bytes.
const STUB_MAGIC: u16 = 0x5243;
/// A stub's length: magic (2), database (2), ordinal (4), offset (8).
pub(crate) const STUB_BYTES: usize = 24;

/// What a stub names: the database, and the BCODESXP's key in it (its
/// shape not yet known).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stub {
    pub db: u16,
    pub offset: u64,
    pub ordinal: u32,
    /// The checksum of the record's bytes as fetched ([`format::Entry::source`]).
    pub source: u64,
}

impl Stub {
    /// The stub's bytes.
    pub(crate) fn bytes(self) -> [u8; STUB_BYTES] {
        let mut b = [0u8; STUB_BYTES];
        b[0..2].copy_from_slice(&STUB_MAGIC.to_le_bytes());
        b[2..4].copy_from_slice(&self.db.to_le_bytes());
        b[4..8].copy_from_slice(&self.ordinal.to_le_bytes());
        b[8..16].copy_from_slice(&self.offset.to_le_bytes());
        b[16..24].copy_from_slice(&self.source.to_le_bytes());
        b
    }

    /// The stub `x` is, if it is one.
    ///
    /// # Safety
    /// `x` is live.
    pub(crate) unsafe fn of(x: Sexp) -> Option<Stub> {
        // SAFETY: the caller's contract; a RAWSXP's data is its length.
        unsafe {
            // (the NO_FREEZE bit is set on stubs only: the identity; the
            // magic is the check)
            if x.typ() != RAWSXP
                || x.std_len() != STUB_BYTES as isize
                || x.extra() & robigo_heap::extra::vector::NO_FREEZE == 0
            {
                return None;
            }
            let b = std::slice::from_raw_parts(x.std_data() as *const u8, STUB_BYTES);
            (u16::from_le_bytes([b[0], b[1]]) == STUB_MAGIC).then(|| Stub {
                db: u16::from_le_bytes([b[2], b[3]]),
                ordinal: u32::from_le_bytes(b[4..8].try_into().unwrap()),
                offset: u64::from_le_bytes(b[8..16].try_into().unwrap()),
                source: u64::from_le_bytes(b[16..24].try_into().unwrap()),
            })
        }
    }
}

/// The key context of one record being unserialized from a database with a
/// cache (or for the writer): the ordinal of the next BCODESXP made.
pub(crate) struct RecordKey {
    db: u16,
    offset: u64,
    next: u32,
    source: u64,
    /// Every BCODESXP is marked: the record is read for a writer (the
    /// tree's, or an installed package's at `lazyLoadDBinsertValue`).
    write: bool,
}

impl RecordKey {
    /// The stub for the BCODESXP the reader makes next, if it should have
    /// one: the writer marks every BCODESXP, the reader one with an entry.
    pub(crate) fn next_stub(&mut self) -> Option<Stub> {
        let ordinal = self.next;
        self.next = self.next.saturating_add(1);
        let s = Stub { db: self.db, offset: self.offset, ordinal, source: self.source };
        let wanted = self.write || db(self.db).is_some_and(|d| d.header.has(d.bytes, s.offset, s.ordinal));
        wanted.then_some(s)
    }
}

/// The key context for a fetch of the record at `offset` of `file` (a
/// `lazyLoadDBfetch`'s), if `file` is a database with a cache: one of the
/// tree's own, or an installed package's (or the tree's writer runs).
pub(crate) fn record_key(cx: &Cx, file: &[u8], offset: u64, data: &[u8]) -> Option<RecordKey> {
    let (db, write) = db_of_file(file, cx.numeric_policy())?;
    // the record is hashed only when the cache has its translations (or
    // the writer runs): what an entry checks it was written from
    if !write && !self::db(db).is_some_and(|d| d.header.has_record(d.bytes, offset)) {
        return None;
    }
    Some(RecordKey { db, offset, next: 0, source: record_checksum(data), write })
}

/// The key context for the record `lazyLoadDBinsertValue` just appended to
/// `file` at `offset` (its stored bytes `stored`), when `file` is an
/// installed package's database (`<lib>/<pkg>/R/<pkg>.rdb`, not one of
/// the tree's): the install-time writer's ([`install_begin`]), whose
/// entries this process writes beside the database when it ends
/// ([`write_installed`]). The record is then read back with this key, as
/// `lazyLoadDBfetch` will read it, so each BCODESXP has the ordinal a
/// load's reader gives it. A database written again from its start
/// (offset 0: `makeLazyLoadDB` truncates the file first) drops the
/// entries of its earlier writing. None when the cache is off
/// (`ROBIGO_TRANSLATION_CACHE=0`) or the tree's writer runs.
pub(crate) fn install_record_key(cx: &Cx, file: &[u8], offset: u64, stored: &[u8]) -> Option<RecordKey> {
    if !enabled() || writing() || pkg_of_file(file).is_some() {
        return None;
    }
    let pkg = rdb_package(file)?;
    let policy = cx.numeric_policy();
    let db = {
        let mut r = registry().lock().ok()?;
        // (a database this process read before under any policy and now
        // writes: its old cache is not read again)
        for e in &mut r.dbs {
            if e.file == file {
                e.db = None;
            }
        }
        match r.dbs.iter().position(|e| e.file == file && e.policy == policy) {
            Some(i) => {
                let e = &mut r.dbs[i];
                e.db = None;
                e.write = true;
                u16::try_from(i).ok()?
            }
            None => {
                r.dbs.push(Slot {
                    file: file.to_vec(),
                    pkg: pkg.to_vec(),
                    home: Home::Package,
                    policy,
                    db: None,
                    write: true,
                });
                u16::try_from(r.dbs.len() - 1).ok()?
            }
        }
    };
    if offset == 0
        && let Some(w) = state(cx).writer.borrow_mut().as_mut()
        && let Some(es) = w.entries.get_mut(db as usize)
    {
        es.clear();
    }
    Some(RecordKey { db, offset, next: 0, source: record_checksum(stored), write: true })
}

/// A record's checksum (its stored bytes), out of line so a profile shows
/// what keying a record costs.
#[inline(never)]
fn record_checksum(data: &[u8]) -> u64 {
    format::checksum(data)
}

// ---- the databases' caches -------------------------------------------------------

/// One package's cache, opened: the file, mapped (`MADV_RANDOM`: a start's
/// lookups bring in the table's and its entries' pages as file-backed
/// memory, alone; nothing is copied into anonymous memory).
struct Db {
    bytes: &'static [u8],
    header: format::Header<'static>,
    policy: robigo_rtcore::NumericPolicy,
}

impl Db {
    /// Entry `i`'s checksummed raw bytes without decoding an intermediate `Entry`.
    fn checked_bytes(&self, i: u32) -> Option<&'static [u8]> {
        let (k, at, len, sum) = self.header.place(self.bytes, i)?;
        let at = usize::try_from(at).ok()?;
        let data = self.bytes.get(at..at.checked_add(len)?)?;
        (format::keyed_checksum(k, data) == sum).then_some(data)
    }
}

/// Where a database's cache is, and what stamps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Home {
    /// One of the tree's own (`<R_HOME>/library/<pkg>/R/<pkg>.rdb`):
    /// `<R_HOME>-cache/<pkg>.rtc`, stamped with the tree's `.rt-home-db`.
    Tree,
    /// An installed package's (`<lib>/<pkg>/R/<pkg>.rdb`, any other
    /// library): `<lib>/<pkg>/R/.<pkg>.rtc`, beside its database, so it
    /// moves with the package (a staged install's `00LOCK-<pkg>/00new`);
    /// a dot file, which `list.files()` and `dir()` do not show. Stamped
    /// with the tree's stamp and the checksum of the package's `.rdx`
    /// ([`package_stamp`]).
    Package,
}

/// A database the process fetched from (or wrote), keyed by `(file, policy)`.
struct Slot {
    /// The `.rdb`'s path, as `lazyLoadDBfetch` (or `lazyLoadDBinsertValue`)
    /// was given it.
    file: Vec<u8>,
    pkg: Vec<u8>,
    home: Home,
    policy: robigo_rtcore::NumericPolicy,
    /// Its cache, None when its file is missing or does not match.
    db: Option<&'static Db>,
    /// This process writes its cache: the tree's writer (a tree database
    /// under [`writing`]) or the install-time writer
    /// ([`install_record_key`]).
    write: bool,
}

struct Registry {
    /// Each database by its index (the stub's `db`).
    dbs: Vec<Slot>,
}

fn registry() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    robigo_heap::once_excluding_fork(&R, || Mutex::new(Registry { dbs: Vec::new() }))
}

fn db(i: u16) -> Option<&'static Db> {
    registry().lock().ok()?.dbs.get(i as usize).and_then(|e| e.db)
}

/// R_HOME, as the front end set it.
fn r_home() -> Option<&'static [u8]> {
    static H: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    robigo_heap::once_excluding_fork(&H, || {
        robigo_inputs::var_os("R_HOME").map(|h| robigo_rtcore::clib::os_bytes(h.as_os_str()).to_vec())
    })
    .as_deref()
}

/// Whether the cache is read at all (`ROBIGO_TRANSLATION_CACHE` is not 0).
fn enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *robigo_heap::once_excluding_fork(&E, || robigo_inputs::var_os("ROBIGO_TRANSLATION_CACHE").is_none_or(|v| v != "0"))
}

/// The cache's directory: R_HOME's path with `-cache` appended, the place
/// `scripts/rt-home-db.sh` writes it, and the only one it is read from.
fn cache_dir() -> Option<PathBuf> {
    let h = r_home()?;
    let mut d = std::ffi::OsStr::from_bytes_owned(h);
    d.push("-cache");
    Some(PathBuf::from(d))
}

trait FromBytesOwned {
    fn from_bytes_owned(b: &[u8]) -> std::ffi::OsString;
}

impl FromBytesOwned for std::ffi::OsStr {
    fn from_bytes_owned(b: &[u8]) -> std::ffi::OsString {
        robigo_rtcore::clib::os_from_bytes(b).into_owned()
    }
}

/// The package whose database `file` is: `<R_HOME>/library/<pkg>/R/<pkg>.rdb`
/// exactly, for the running R_HOME.
pub(crate) fn pkg_of_file(file: &[u8]) -> Option<&[u8]> {
    let home = r_home()?;
    let rest = file.strip_prefix(home)?.strip_prefix(b"/library/")?;
    let slash = rest.iter().position(|&c| c == b'/')?;
    let (pkg, tail) = rest.split_at(slash);
    let mut want = b"/R/".to_vec();
    want.extend_from_slice(pkg);
    want.extend_from_slice(b".rdb");
    (!pkg.is_empty() && tail == want.as_slice()).then_some(pkg)
}

/// The package whose database `file` is by its shape alone:
/// `<dir>/<pkg>/R/<pkg>.rdb`, in any library.
fn rdb_package(file: &[u8]) -> Option<&[u8]> {
    let stem = file.strip_suffix(b".rdb")?;
    let slash = stem.iter().rposition(|&c| c == b'/')?;
    let (dir, pkg) = (&stem[..slash], &stem[slash + 1..]);
    let dir = dir.strip_suffix(b"/R")?;
    (!pkg.is_empty() && dir.ends_with(pkg) && dir[..dir.len() - pkg.len()].ends_with(b"/")).then_some(pkg)
}

/// The index of `file`'s cache, opening it at the first fetch from that
/// database, and whether the tree's writer keys its every BCODESXP; None
/// when it has none (and the tree's writer does not run), and for a
/// database the install-time writer writes (its records are keyed where
/// they are written, [`install_record_key`]).
fn db_of_file(file: &[u8], policy: robigo_rtcore::NumericPolicy) -> Option<(u16, bool)> {
    if !enabled() && !writing() {
        return None;
    }
    let pkg = rdb_package(file)?;
    let mut r = registry().lock().ok()?;
    if let Some(i) = r.dbs.iter().position(|e| e.file == file && e.policy == policy) {
        let e = &r.dbs[i];
        let tree_write = e.write && e.home == Home::Tree;
        return (tree_write || e.db.is_some()).then_some((i as u16, tree_write));
    }
    // If an install-time writer is rewriting this database under any policy,
    // never open its stale on-disk cache.
    if r.dbs.iter().any(|e| e.file == file && e.write && e.home == Home::Package) {
        return None;
    }
    let home = if pkg_of_file(file).is_some() { Home::Tree } else { Home::Package };
    let write = home == Home::Tree && writing();
    let opened = if write || !enabled() { None } else { open(file, pkg, home, policy) };
    r.dbs.push(Slot { file: file.to_vec(), pkg: pkg.to_vec(), home, policy, db: opened, write });
    let i = u16::try_from(r.dbs.len() - 1).ok()?;
    (write || opened.is_some()).then_some((i, write))
}

/// Snapshot the process's opened translation-cache database slots
/// `(file_path, NumericPolicy)` in slot-index order so `Stub::db: u16` values
/// stored inside a start image's `BCODESXP::aux` stubs map to the same
/// database slots in a fresh process. Uses `try_lock()` so a forked writer
/// child can never deadlock if another thread held the registry lock (and
/// returns `None` if locked or poisoned so capture skips cleanly).
pub fn snapshot_registry() -> Option<Vec<(Vec<u8>, robigo_rtcore::NumericPolicy)>> {
    let Ok(r) = registry().try_lock() else { return None };
    Some(r.dbs.iter().map(|s| (s.file.clone(), s.policy)).collect())
}

/// Ensure each `(file_path, NumericPolicy)` entry from a start image is
/// registered in `tcache::registry()` at its exact expected slot index
/// (`0..entries.len()`) before any R code runs on the loaded heap.
///
/// Slot existence with matching `(file, policy)` — including a slot whose
/// `.rtc` file is absent or stale (`db: None`, which safely takes
/// `Outcome::NoDb` on lookup) — preserves `Stub::db` index alignment for all
/// subsequent slots. Returns `Err(idx)` naming the first entry that failed to
/// occupy its expected slot (e.g. translation cache disabled with non-empty
/// `entries`, poisoned registry lock, active install-time writer, or an
/// earlier in-process isolate already claimed an incompatible slot), so the
/// caller can reject the load and fall back to a cold start.
///
/// Note: the process-wide registry is append-only (`open` leaks `Db` mappings
/// for the lifetime of the process), so on `Err(idx)` any earlier slots
/// `0..idx` registered during this pass remain in the registry; subsequent
/// loads still check exact per-slot identity and reject incompatible layouts.
pub fn restore_registry(entries: &[(Vec<u8>, robigo_rtcore::NumericPolicy)]) -> Result<(), usize> {
    for (idx, (file, policy)) in entries.iter().enumerate() {
        let _ = db_of_file(file, *policy);
        let Ok(r) = registry().lock() else { return Err(idx) };
        let Some(slot) = r.dbs.get(idx) else { return Err(idx) };
        if slot.file != *file || slot.policy != *policy {
            return Err(idx);
        }
    }
    Ok(())
}

/// Where the cache of database `file` (package `pkg`'s, at `home`) is.
fn cache_path(file: &[u8], pkg: &[u8], home: Home) -> Option<PathBuf> {
    match home {
        Home::Tree => {
            let mut path = cache_dir()?;
            let mut name = pkg.to_vec();
            name.extend_from_slice(b".rtc");
            path.push(std::ffi::OsStr::from_bytes_owned(&name));
            Some(path)
        }
        Home::Package => {
            // (`<lib>/<pkg>/R/<pkg>.rdb` -> `<lib>/<pkg>/R/.<pkg>.rtc`)
            let dir = &file[..file.len() - pkg.len() - b".rdb".len()];
            let mut p = dir.to_vec();
            p.push(b'.');
            p.extend_from_slice(pkg);
            p.extend_from_slice(b".rtc");
            Some(PathBuf::from(std::ffi::OsStr::from_bytes_owned(&p)))
        }
    }
}

/// The stamp a cache at `home` must carry: the tree's; for an installed
/// package's, the tree's and the checksum of the database's index
/// (`<pkg>.rdx`, written last by `makeLazyLoadDB`), so a package
/// installed again, or under another tree, ignores the old file whole.
fn stamp_for(file: &[u8], home: Home) -> Option<Vec<u8>> {
    let mut s = tree_stamp()?;
    if home == Home::Package {
        s.extend_from_slice(package_stamp(file)?.as_bytes());
    }
    Some(s)
}

/// An installed package's part of its cache's stamp: its `.rdx`'s checksum.
fn package_stamp(file: &[u8]) -> Option<String> {
    let mut rdx = file.strip_suffix(b".rdb")?.to_vec();
    rdx.extend_from_slice(b".rdx");
    let b = robigo_inputs::read(std::ffi::OsStr::from_bytes_owned(&rdx)).ok()?;
    Some(format!("\nrdx {:016x} {}", format::checksum(&b), b.len()))
}

/// Open the cache of database `file` (package `pkg`'s, at `home`), if its
/// file is there and matches the running binary and its stamp; leaked, as
/// it lives as long as the process.
fn open(file: &[u8], pkg: &[u8], home: Home, policy: robigo_rtcore::NumericPolicy) -> Option<&'static Db> {
    let path = cache_path(file, pkg, home)?;
    // (mapped, not read: the bytes still pass every check an entry has,
    // its keyed checksum and its decode; an empty or unmappable file is a
    // miss, and so is one shorter than its header says)
    let bytes = robigo_rtcore::map_file_readonly(&path)?;
    if format::header_fields(bytes)?.table_end() > bytes.len() {
        return None;
    }
    let header = format::header(bytes)?;
    let id = compat_id_for(policy);
    if header.build_id != id.as_slice() || header.stamp != stamp_for(file, home)?.as_slice() {
        return None;
    }
    Some(Box::leak(Box::new(Db { bytes, header, policy })))
}

/// Write `bytes` as the file `path`, replacing it by rename: into a new
/// file beside it (created, never an existing one opened), then moved over
/// `path`. A cache file is never written or truncated in place, so a
/// process that maps the old one keeps reading its bytes ([`open`]'s map).
fn replace_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}.new",
        robigo_inputs::pid(robigo_inputs::Why::process(
            "the translation cache's temporary file",
            "a file name, renamed away"
        ))
    ));
    let tmp = PathBuf::from(tmp);
    let mut f = robigo_inputs::open_with(std::fs::OpenOptions::new().write(true).create_new(true), &tmp, false)?;
    let r = f.write_all(bytes).and_then(|()| f.sync_all()).and_then(|()| robigo_inputs::rename(&tmp, path));
    if r.is_err() {
        let _ = robigo_inputs::remove_file(&tmp);
    }
    r
}

/// The tree's stamp: R_HOME's `.rt-home-db`, its trailing newline dropped.
fn tree_stamp() -> Option<Vec<u8>> {
    let mut p = PathBuf::from(std::ffi::OsStr::from_bytes_owned(r_home()?));
    p.push(".rt-home-db");
    let mut s = robigo_inputs::read(p).ok()?;
    while s.last().is_some_and(|c| *c == b'\n') {
        s.pop();
    }
    Some(s)
}

/// The runtime's portable 21-byte translation-cache compatibility identity
/// for `policy`: the 20-byte compile-time SHA-256 fingerprint of `robigo-rt`
/// and its workspace runtime dependencies (`ROBIGO_TCACHE_FINGERPRINT` from
/// `build.rs`) followed by the isolate's live [`robigo_rtcore::NumericPolicy`]
/// tag. Computed without reading `/proc/self/exe` or re-reading the
/// environment, so `robigo`, `robigo-rt`, and `libR.so` built from the same
/// tree share the exact same identity and reuse one another's `.rtc` caches.
fn compat_id_for(policy: robigo_rtcore::NumericPolicy) -> [u8; 21] {
    let hex = env!("ROBIGO_TCACHE_FINGERPRINT").as_bytes();
    assert!(
        hex.len() == 40 && hex.iter().all(u8::is_ascii_hexdigit),
        "robigo-rt: malformed ROBIGO_TCACHE_FINGERPRINT (build.rs emission)"
    );
    let mut out = [0u8; 21];
    let nibble = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => unreachable!("checked by is_ascii_hexdigit"),
    };
    for i in 0..20 {
        out[i] = (nibble(hex[2 * i]) << 4) | nibble(hex[2 * i + 1]);
    }
    out[20] = match policy {
        robigo_rtcore::NumericPolicy::Exact => 0,
        robigo_rtcore::NumericPolicy::Fast => 1,
    };
    out
}

// ---- the shape key -----------------------------------------------------------------

/// The key's shape for code translated for frames of `index` (a VECSXP of
/// symbols): a hash of its names, never 0; 0 for none.
///
/// # Safety
/// `index`, when given, is a live VECSXP of symbols.
unsafe fn shape_key(index: Option<Sexp>) -> u64 {
    let Some(s) = index else { return 0 };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // SAFETY: the caller's contract.
    unsafe {
        for i in 0..s.std_len().max(0) as usize {
            let y = *(s.std_data() as *const Sexp).add(i);
            let name: &[u8] = if y.typ() == SYMSXP { y.sym_name_bytes() } else { b"\x00?" };
            for &c in name.iter().chain(b"\x00") {
                h = (h ^ c as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    h | 1
}

// ---- the counts ------------------------------------------------------------------

/// Lookups by outcome (`ROBIGO_TRANSLATION_CACHE_STATS=1` prints them at
/// exit, [`report`]).
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Hit,
    NoStub,
    NoDb,
    NoEntry,
    Undecodable,
    Unresolved,
    Verified,
    Mismatch,
    StaleRecord,
    /// A verification's fresh translation stopped with a `Need` (its attempt
    /// runs again, and verifies then): nothing was compared.
    VerifyRetried,
    /// An entry that passed every check of the file and the typed check,
    /// refused by the verifier: the writer, the format's round trip or the
    /// verifier disagree. A miss, and reported ([`refused`]).
    Refused,
}

const OUTCOMES: [&str; 11] = [
    "hit",
    "no stub",
    "no database",
    "no entry",
    "undecodable",
    "unresolved or mistyped",
    "verified",
    "differing",
    "stale record",
    "verify retried",
    "refused by the verifier",
];

static COUNTS: [std::sync::atomic::AtomicUsize; 11] = [const { std::sync::atomic::AtomicUsize::new(0) }; 11];

/// Whether this process verifies the whole cache
/// (`ROBIGO_TRANSLATION_CACHE=verify`: scripts/rt-home-db.sh's pass).
pub fn verifying_all() -> bool {
    robigo_inputs::var_os("ROBIGO_TRANSLATION_CACHE").is_some_and(|v| v == "verify")
}

/// How many verified hits differed from a fresh translation, or were
/// refused by the verifier: what fails the tree's verify step.
pub fn mismatches() -> usize {
    [Outcome::Mismatch, Outcome::Refused]
        .iter()
        .map(|&o| COUNTS[o as usize].load(std::sync::atomic::Ordering::Relaxed))
        .sum()
}

/// A hit's code (or one of its argument codes) the verifier refuses
/// (`why`): a miss, always counted (so the tree's verify step, which
/// fails on `mismatches()`, fails on it), and reported only where hits are
/// compared (`verify_enabled`: a crosscheck finding, and on stderr under
/// `ROBIGO_TRANSLATION_CACHE=verify`). An ordinary start says nothing: a
/// refused entry there is a miss like any other (#994's bot).
pub(crate) fn refused(why: &crate::code::Malformed) {
    count(Outcome::Refused);
    if !verify_enabled() {
        return;
    }
    let what = format!("a cached translation the verifier refuses ({why})");
    crate::compile::crosscheck::report(&format!("unexpected: translation cache: {what}"));
    if verifying_all() {
        eprintln!("translation cache: {what}");
    }
}

/// Count a lookup's outcome.
pub(crate) fn count(o: Outcome) {
    COUNTS[o as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// With `ROBIGO_TRANSLATION_CACHE_STATS=1`, the lookups' outcomes on stderr.
pub fn report() {
    if robigo_inputs::var_os("ROBIGO_TRANSLATION_CACHE_STATS").is_none_or(|v| v != "1") {
        return;
    }
    let parts: Vec<String> = OUTCOMES
        .iter()
        .zip(&COUNTS)
        .map(|(n, c)| format!("{n} {}", c.load(std::sync::atomic::Ordering::Relaxed)))
        .collect();
    eprintln!("translation cache: {}", parts.join(", "));
}

// ---- reading: an entry materialized -------------------------------------------

/// A cached translation, materialized: the code before [`crate::code::build`]
/// and its argument codes, each with the call it is kept on.
pub(crate) struct Hit {
    pub built: Built,
    pub args: Vec<(Sexp, Built)>,
    /// The entry decoded, for a verification ([`verify_end`]); `None` when not verifying.
    pub entry: Option<Entry>,
}

/// The cached translation of BCODESXP `bc` for frames of `index`, if `bc`
/// has a stub and its entry decodes, resolves and passes every check;
/// None on any miss. Allocates (symbols, a plan's lists) without
/// collecting.
///
/// # Safety
/// `bc` is a live BCODESXP of `cx`'s isolate and `index` None or a live
/// shape, read in the caller's interval; nothing collects in it.
pub(crate) unsafe fn lookup(cx: &Cx, bc: Sexp, index: Option<Sexp>) -> Result<Option<Hit>, NeedGc> {
    // SAFETY: the caller's contract.
    unsafe {
        let miss = |o| {
            count(o);
            Ok(None)
        };
        let Some(stub) = Stub::of(bc.aux()) else { return miss(Outcome::NoStub) };
        let Some(d) = db(stub.db).filter(|d| d.policy == cx.numeric_policy()) else { return miss(Outcome::NoDb) };
        let key = Key { offset: stub.offset, ordinal: stub.ordinal, shape: shape_key(index) };
        let Some(i) = d.header.find(d.bytes, key) else { return miss(Outcome::NoEntry) };
        let Some(data) = d.checked_bytes(i) else { return miss(Outcome::Undecodable) };
        let mut r = format::Rd::new(data);
        let (built, args) = match decode_resolve_root(cx, bc, &mut r, stub.source)? {
            StreamRes::Ok(built, args) if r.at == data.len() => (built, args),
            StreamRes::Stale => return miss(Outcome::StaleRecord),
            StreamRes::Unresolved => return miss(Outcome::Unresolved),
            StreamRes::Ok(..) | StreamRes::Undecodable => return miss(Outcome::Undecodable),
        };
        if !verify_enabled() {
            return Ok(Some(Hit { built, args, entry: None }));
        }
        // In verify mode, also decode through the reference `Entry` decoder and
        // confirm the streaming decoder produced identical instructions,
        // metadata, locals, and arg count (while returning `Entry` for
        // `verify_end`).
        let Some(e) = format::decode_entry(data) else { return miss(Outcome::Undecodable) };
        if e.source != stub.source {
            return miss(Outcome::StaleRecord);
        }
        let Some(ref_built) = resolve_entry(cx, bc, &e)? else { return miss(Outcome::Unresolved) };
        if !built_eq(&built, &ref_built) || args.len() != e.args.len() {
            return miss(Outcome::Mismatch);
        }
        for ((sc, sb), (rk, ra)) in args.iter().zip(&e.args) {
            let Some(rc) = resolve(cx, bc, rk, 0)? else { return miss(Outcome::Unresolved) };
            let Some(rb) = resolve_entry(cx, bc, ra)? else { return miss(Outcome::Unresolved) };
            if *sc != rc || !built_eq(sb, &rb) {
                return miss(Outcome::Mismatch);
            }
        }
        Ok(Some(Hit { built, args, entry: Some(e) }))
    }
}

/// Structural equality of two `Built` translations produced from the same
/// entry (used in verify mode to cross-check the streaming decoder against
/// the reference `Entry` decoder).
///
/// # Safety
/// Every `Sexp` in `a` and `b` is live.
unsafe fn built_eq(a: &Built, b: &Built) -> bool {
    if a.ins != b.ins
        || a.nregs != b.nregs
        || a.max_depth != b.max_depth
        || a.nsites != b.nsites
        || a.locals != b.locals
        || a.ppk != b.ppk
        || a.consts.len() != b.consts.len()
    {
        return false;
    }
    // SAFETY: caller's contract.
    a.consts.iter().zip(&b.consts).all(|(&x, &y)| unsafe { const_eq(x, y, 0) })
}

/// Structural equality of two resolved constant `Sexp`s (pool/sym/imm/prim/char
/// are pointer-equal; freshly allocated plain vectors/lists/cells compare by value).
///
/// # Safety
/// `a` and `b` are live `Sexp`s.
unsafe fn const_eq(a: Sexp, b: Sexp, depth: usize) -> bool {
    if a == b {
        return true;
    }
    if depth > format::MAX_DEPTH {
        return false;
    }
    // SAFETY: caller's contract; types and lengths are checked before payload reads.
    unsafe {
        let t = a.typ();
        if t != b.typ() {
            return false;
        }
        match t {
            INTSXP | LGLSXP => {
                let n = a.std_len();
                if n != b.std_len() {
                    return false;
                }
                let n = n as usize;
                std::slice::from_raw_parts(a.std_data() as *const i32, n)
                    == std::slice::from_raw_parts(b.std_data() as *const i32, n)
            }
            REALSXP => {
                let n = a.std_len();
                if n != b.std_len() {
                    return false;
                }
                let n = n as usize;
                let sa = std::slice::from_raw_parts(a.std_data() as *const u64, n);
                let sb = std::slice::from_raw_parts(b.std_data() as *const u64, n);
                sa == sb
            }
            VECSXP => {
                let n = a.std_len();
                if n != b.std_len() {
                    return false;
                }
                let n = n as usize;
                let sa = std::slice::from_raw_parts(a.std_data() as *const Sexp, n);
                let sb = std::slice::from_raw_parts(b.std_data() as *const Sexp, n);
                sa.iter().zip(sb).all(|(&x, &y)| const_eq(x, y, depth + 1))
            }
            LISTSXP | LANGSXP => {
                let (mut ca, mut cb) = (a, b);
                loop {
                    if !const_eq(ca.car(), cb.car(), depth + 1) || !const_eq(ca.tag(), cb.tag(), depth + 1) {
                        return false;
                    }
                    ca = ca.cdr();
                    cb = cb.cdr();
                    if ca == cb {
                        return true;
                    }
                    if ca.typ() != cb.typ() || !matches!(ca.typ(), LISTSXP | LANGSXP) {
                        return const_eq(ca, cb, depth + 1);
                    }
                }
            }
            _ => false,
        }
    }
}

enum StreamRes<T> {
    Ok(T, Vec<(Sexp, Built)>),
    Stale,
    Undecodable,
    Unresolved,
}

/// Stream-decode and resolve a root entry directly from `r` without allocating
/// an intermediate [`Entry`] or [`KRef`] tree.
///
/// # Safety
/// As [`lookup`]'s.
unsafe fn decode_resolve_root(
    cx: &Cx,
    bc: Sexp,
    r: &mut format::Rd<'_>,
    want_source: u64,
) -> Result<StreamRes<Built>, NeedGc> {
    let Some(source) = r.u64() else { return Ok(StreamRes::Undecodable) };
    if source != want_source {
        return Ok(StreamRes::Stale);
    }
    // SAFETY: the caller's contract (`bc` live, nothing collects).
    let Some((built, n_args)) = (unsafe { decode_resolve_body(cx, bc, r, 0)? }) else {
        return Ok(StreamRes::Unresolved);
    };
    let mut args = Vec::with_capacity(n_args);
    for _ in 0..n_args {
        // SAFETY: as above.
        let Some(call) = (unsafe { decode_resolve_kref(cx, bc, r, 0)? }) else {
            return Ok(StreamRes::Unresolved);
        };
        // SAFETY: `call` was just resolved from live `bc` and nothing collected.
        if unsafe { call.typ() } != LANGSXP {
            return Ok(StreamRes::Unresolved);
        }
        let Some(_arg_source) = r.u64() else { return Ok(StreamRes::Undecodable) };
        // SAFETY: as above.
        let Some((ab, sub_args)) = (unsafe { decode_resolve_body(cx, bc, r, 1)? }) else {
            return Ok(StreamRes::Unresolved);
        };
        if sub_args != 0 {
            // Skip nested arg entries if any (none expected in practice; fail cleanly).
            return Ok(StreamRes::Undecodable);
        }
        args.push((call, ab));
    }
    Ok(StreamRes::Ok(built, args))
}

/// Decode and resolve an entry body (after `source`) from `r`, returning the
/// resolved [`Built`] and the number of trailing `args` entries.
///
/// # Safety
/// As [`lookup`]'s.
unsafe fn decode_resolve_body(
    cx: &Cx,
    bc: Sexp,
    r: &mut format::Rd<'_>,
    depth: usize,
) -> Result<Option<(Built, usize)>, NeedGc> {
    if depth > format::MAX_DEPTH {
        return Ok(None);
    }
    let (Some(nregs), Some(max_depth), Some(nsites)) = (r.u16(), r.u16(), r.u16()) else {
        return Ok(None);
    };
    let Some(n_ins) = r.count(16) else { return Ok(None) };
    let mut ins = Vec::with_capacity(n_ins);
    let Some(ins_bytes) = r.take(n_ins * 16) else { return Ok(None) };
    for chunk in ins_bytes.chunks_exact(16) {
        let Some(op) = Op::from_u8(chunk[0]) else { return Ok(None) };
        ins.push(Ins {
            op,
            fl: chunk[1],
            d: u16::from_le_bytes([chunk[2], chunk[3]]),
            a: u16::from_le_bytes([chunk[4], chunk[5]]),
            b: u16::from_le_bytes([chunk[6], chunk[7]]),
            c: u16::from_le_bytes([chunk[8], chunk[9]]),
            e: u16::from_le_bytes([chunk[10], chunk[11]]),
            f: u16::from_le_bytes([chunk[12], chunk[13]]),
            g: u16::from_le_bytes([chunk[14], chunk[15]]),
        });
    }
    let Some(n_consts) = r.count(2) else { return Ok(None) };
    let mut consts = Vec::with_capacity(n_consts);
    for _ in 0..n_consts {
        // SAFETY: the caller's contract (`bc` live, nothing collects).
        match unsafe { decode_resolve_kref(cx, bc, r, depth)? } {
            Some(x) => consts.push(x),
            None => return Ok(None),
        }
    }
    let Some(n_locals) = r.count(2) else { return Ok(None) };
    let mut locals = Vec::with_capacity(n_locals);
    for _ in 0..n_locals {
        if r.u8() != Some(1) {
            return Ok(None);
        }
        let Some(n) = r.count(1) else { return Ok(None) };
        let Some(name) = r.take(n) else { return Ok(None) };
        match sym(cx, name)? {
            Some(s) => locals.push(s),
            None => return Ok(None),
        }
    }
    let Some(n_ppk) = r.count(4) else { return Ok(None) };
    if n_ppk != 0 {
        return Ok(None);
    }
    let Some(n_args) = r.count(2) else { return Ok(None) };
    let b = Built { ins, consts, nregs, max_depth, profile: crate::ir::Profile::Bc, locals, nsites, ppk: Vec::new() };
    Ok(Some((b, n_args)))
}

/// Decode and resolve a single `KRef` directly from `r` without allocating
/// intermediate `Vec<Step>` or `KRef` values.
///
/// # Safety
/// As [`lookup`]'s.
unsafe fn decode_resolve_kref(cx: &Cx, bc: Sexp, r: &mut format::Rd<'_>, depth: usize) -> Result<Option<Sexp>, NeedGc> {
    if depth > format::MAX_DEPTH {
        return Ok(None);
    }
    let Some(tag) = r.u8() else { return Ok(None) };
    // SAFETY: caller's contract; every word read is of the type tested.
    unsafe {
        Ok(match tag {
            0 => {
                // KRef::Pool(path)
                let Some(n) = r.count(1) else { return Ok(None) };
                if n == 0 {
                    return Ok(None);
                }
                let mut x = bc;
                for idx in 0..n {
                    let Some(st) = r.u8() else { return Ok(None) };
                    if idx == 0 && st != 0 {
                        return Ok(None);
                    }
                    x = match (st, x.typ()) {
                        (0, BCODESXP) => {
                            let Some(i) = r.u32() else { return Ok(None) };
                            match elt(x.cdr(), i) {
                                Some(y) => y,
                                None => return Ok(None),
                            }
                        }
                        (0, VECSXP | EXPRSXP) => {
                            let Some(i) = r.u32() else { return Ok(None) };
                            match elt(x, i) {
                                Some(y) => y,
                                None => return Ok(None),
                            }
                        }
                        (1, LISTSXP | LANGSXP) => x.car(),
                        (2, LISTSXP | LANGSXP) => x.cdr(),
                        (3, LISTSXP | LANGSXP) => x.tag(),
                        _ => return Ok(None),
                    };
                }
                Some(x)
            }
            1 => {
                let Some(n) = r.count(1) else { return Ok(None) };
                let Some(name) = r.take(n) else { return Ok(None) };
                sym(cx, name)?
            }
            2 => match r.u8() {
                Some(0) => Some(cx.nil().sexp()),
                Some(1) => Some(cx.missing_arg().sexp()),
                Some(2) => Some(cx.unbound().sexp()),
                _ => None,
            },
            3 => {
                let Some(n) = r.count(2) else { return Ok(None) };
                let mut elts = Vec::with_capacity(n);
                for _ in 0..n {
                    match decode_resolve_kref(cx, bc, r, depth + 1)? {
                        Some(y) => elts.push(y),
                        None => return Ok(None),
                    }
                }
                let x = cx.alloc_vector_raw(VECSXP, elts.len())?;
                for (i, y) in elts.into_iter().enumerate() {
                    x.set_elt(i, y);
                }
                Some(x)
            }
            4 => {
                let Some(i) = r.u32() else { return Ok(None) };
                crate::prims::state(cx).objs.get(i as usize).map(|g| g.bind(cx).sexp())
            }
            5 => {
                let Some(enc) = r.u8() else { return Ok(None) };
                if enc > 3 {
                    return Ok(None);
                }
                let Some(n) = r.count(1) else { return Ok(None) };
                let Some(b) = r.take(n) else { return Ok(None) };
                if b.contains(&0) {
                    return Ok(None);
                }
                let enc = match enc {
                    0 => robigo_rtcore::Encoding::Native,
                    1 => robigo_rtcore::Encoding::Utf8,
                    2 => robigo_rtcore::Encoding::Latin1,
                    _ => robigo_rtcore::Encoding::Bytes,
                };
                Some(cx.mk_char(b, enc)?.as_ref().sexp())
            }
            6 | 8 => {
                let Some(n) = r.count(4) else { return Ok(None) };
                let Some(bytes) = r.take(n * 4) else { return Ok(None) };
                let t = if tag == 6 { INTSXP } else { LGLSXP };
                let x = cx.alloc_vector_raw(t, n)?;
                let dst = x.std_data() as *mut i32;
                for (i, c) in bytes.chunks_exact(4).enumerate() {
                    let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    if t == LGLSXP && v != 0 && v != 1 && v != i32::MIN {
                        return Ok(None);
                    }
                    *dst.add(i) = v;
                }
                Some(x)
            }
            7 => {
                let Some(n) = r.count(8) else { return Ok(None) };
                let Some(bytes) = r.take(n * 8) else { return Ok(None) };
                let x = cx.alloc_vector_raw(REALSXP, n)?;
                let dst = x.std_data() as *mut f64;
                for (i, c) in bytes.chunks_exact(8).enumerate() {
                    *dst.add(i) = f64::from_bits(u64::from_le_bytes(c.try_into().unwrap()));
                }
                Some(x)
            }
            9 => {
                let lang = match r.u8() {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Ok(None),
                };
                let Some(n) = r.count(4) else { return Ok(None) };
                if n == 0 {
                    return Ok(None);
                }
                let mut parts = Vec::with_capacity(n);
                for _ in 0..n {
                    let (Some(a), Some(t)) =
                        (decode_resolve_kref(cx, bc, r, depth + 1)?, decode_resolve_kref(cx, bc, r, depth + 1)?)
                    else {
                        return Ok(None);
                    };
                    if !matches!(t.typ(), NILSXP | SYMSXP) {
                        return Ok(None);
                    }
                    parts.push((a, t));
                }
                let mut tail = cx.nil().sexp();
                for (i, (a, t)) in parts.into_iter().enumerate().rev() {
                    let typ = if i == 0 && lang { LANGSXP } else { LISTSXP };
                    tail = cx.alloc_node_raw(typ, a, tail, t)?;
                }
                Some(tail)
            }
            _ => None,
        })
    }
}

/// Entry `e`'s code, its constants resolved against `bc`, if every one
/// resolves and has the type its operands need.
///
/// # Safety
/// As [`lookup`]'s.
unsafe fn resolve_entry(cx: &Cx, bc: Sexp, e: &Entry) -> Result<Option<Built>, NeedGc> {
    let mut consts = Vec::with_capacity(e.consts.len());
    for k in &e.consts {
        // SAFETY: the caller's contract.
        match unsafe { resolve(cx, bc, k, 0)? } {
            Some(x) => consts.push(x),
            None => return Ok(None),
        }
    }
    let mut locals = Vec::with_capacity(e.locals.len());
    for k in &e.locals {
        match k {
            KRef::Sym(name) => match sym(cx, name)? {
                Some(s) => locals.push(s),
                None => return Ok(None),
            },
            _ => return Ok(None),
        }
    }
    let b = Built {
        ins: e.ins.clone(),
        consts,
        nregs: e.nregs,
        max_depth: e.max_depth,
        profile: crate::ir::Profile::Bc,
        locals,
        nsites: e.nsites,
        ppk: e.ppk.clone(),
    };
    // a translation is `Bc` code, which keeps no protect offsets
    // SAFETY: the constants just resolved are live.
    Ok((b.ppk.is_empty() && unsafe { typed_ok(&b) }).then_some(b))
}

/// The symbol named `name`, if it is a name `install` takes.
fn sym(cx: &Cx, name: &[u8]) -> Result<Option<Sexp>, NeedGc> {
    if name.is_empty() || name.len() > 10_000 || name.contains(&0) {
        return Ok(None);
    }
    Ok(Some(cx.install(name)?.as_ref().sexp()))
}

/// The object reference `k` names, from `bc`'s constants; None if a path
/// leaves the objects it may walk.
///
/// # Safety
/// As [`lookup`]'s.
unsafe fn resolve(cx: &Cx, bc: Sexp, k: &KRef, depth: usize) -> Result<Option<Sexp>, NeedGc> {
    // SAFETY: the caller's contract; every word read is of the type tested.
    unsafe {
        Ok(match k {
            KRef::Pool(path) => {
                let mut x = bc;
                for s in path {
                    x = match (*s, x.typ()) {
                        (Step::Elt(i), BCODESXP) => match elt(x.cdr(), i) {
                            Some(y) => y,
                            None => return Ok(None),
                        },
                        (Step::Elt(i), VECSXP | EXPRSXP) => match elt(x, i) {
                            Some(y) => y,
                            None => return Ok(None),
                        },
                        (Step::Car, LISTSXP | LANGSXP) => x.car(),
                        (Step::Cdr, LISTSXP | LANGSXP) => x.cdr(),
                        (Step::Tag, LISTSXP | LANGSXP) => x.tag(),
                        _ => return Ok(None),
                    };
                }
                Some(x)
            }
            KRef::Sym(name) => sym(cx, name)?,
            KRef::Imm(Imm::Nil) => Some(cx.nil().sexp()),
            KRef::Imm(Imm::MissingArg) => Some(cx.missing_arg().sexp()),
            KRef::Imm(Imm::Unbound) => Some(cx.unbound().sexp()),
            KRef::Prim(i) => crate::prims::state(cx).objs.get(*i as usize).map(|g| g.bind(cx).sexp()),
            KRef::Char(enc, b) => {
                let enc = match enc {
                    0 => robigo_rtcore::Encoding::Native,
                    1 => robigo_rtcore::Encoding::Utf8,
                    2 => robigo_rtcore::Encoding::Latin1,
                    _ => robigo_rtcore::Encoding::Bytes,
                };
                if b.contains(&0) {
                    return Ok(None);
                }
                Some(cx.mk_char(b, enc)?.as_ref().sexp())
            }
            KRef::Ints(v) | KRef::Lgls(v) => {
                let t = if matches!(k, KRef::Ints(_)) { INTSXP } else { LGLSXP };
                if t == LGLSXP && v.iter().any(|&x| x != 0 && x != 1 && x != i32::MIN) {
                    return Ok(None);
                }
                let x = cx.alloc_vector_raw(t, v.len())?;
                std::ptr::copy_nonoverlapping(v.as_ptr(), x.std_data() as *mut i32, v.len());
                Some(x)
            }
            KRef::Reals(v) => {
                let x = cx.alloc_vector_raw(REALSXP, v.len())?;
                for (i, b) in v.iter().enumerate() {
                    *(x.std_data() as *mut f64).add(i) = f64::from_bits(*b);
                }
                Some(x)
            }
            KRef::Cells(lang, cells) => {
                if depth > 16 {
                    return Ok(None);
                }
                let mut parts = Vec::with_capacity(cells.len());
                for (car, tag) in cells {
                    let (Some(a), Some(t)) = (resolve(cx, bc, car, depth + 1)?, resolve(cx, bc, tag, depth + 1)?)
                    else {
                        return Ok(None);
                    };
                    if !matches!(t.typ(), NILSXP | SYMSXP) {
                        return Ok(None);
                    }
                    parts.push((a, t));
                }
                // built from the last cell; nothing collects meanwhile, so
                // the cells made so far need no root
                let mut tail = cx.nil().sexp();
                for (i, (a, t)) in parts.into_iter().enumerate().rev() {
                    let typ = if i == 0 && *lang { LANGSXP } else { LISTSXP };
                    tail = cx.alloc_node_raw(typ, a, tail, t)?;
                }
                Some(tail)
            }
            KRef::List(ks) => {
                if depth > 16 {
                    return Ok(None);
                }
                let mut xs = Vec::with_capacity(ks.len());
                for k in ks {
                    match resolve(cx, bc, k, depth + 1)? {
                        Some(x) => xs.push(x),
                        None => return Ok(None),
                    }
                }
                let v = cx.alloc_vector_raw(VECSXP, xs.len())?;
                for (i, x) in xs.into_iter().enumerate() {
                    v.set_elt(i, x);
                }
                Some(v)
            }
        })
    }
}

/// Element `i` of the vector `v`, if `v` is a VECSXP that long.
///
/// # Safety
/// `v` is live.
unsafe fn elt(v: Sexp, i: u32) -> Option<Sexp> {
    // SAFETY: the caller's contract; the index is checked against the
    // length of a VECSXP.
    unsafe { (v.typ() == VECSXP && (i as isize) < v.std_len()).then(|| *(v.std_data() as *const Sexp).add(i as usize)) }
}

/// Cache-only constant invariants (`MkClosure` `c == 0` and `BcAssign` steps
/// without in-memory `S_PARTS` codes). Used by [`typed_ok`] (the writer's and
/// verify-mode reference decoder's gate); the hot cache-hit path enforces them
/// instead inside [`crate::code::Verified::from_cached_translation_with`] (via
/// `code::check::<true>`).
///
/// # Safety
/// `b`'s constants are live.
unsafe fn cache_typed_ok(b: &Built) -> bool {
    use robigo_heap::types::*;
    let k = |x: u16| -> Option<Sexp> {
        let i = (x as usize).checked_sub(crate::code::FIRST_CONST)?;
        b.consts.get(i).copied()
    };
    b.ins.iter().all(|i: &Ins| match i.op {
        Op::MkClosure => i.c == 0,
        Op::BcAssign | Op::BcAssignTop => {
            let Some(p) = k(i.e) else { return false };
            // SAFETY: caller's contract (`p` is live); check types/lengths before reading.
            unsafe {
                let vlen = |v: Sexp| if v.typ() == VECSXP && !v.is_altrep() { v.std_len() } else { -1 };
                let el = |v: Sexp, idx: usize| *(v.std_data() as *const Sexp).add(idx);
                if vlen(p) != 3 {
                    return false;
                }
                [1, 2].into_iter().all(|j| {
                    let steps = el(p, j);
                    let n = vlen(steps);
                    n >= 0
                        && (0..n as usize).all(|idx| {
                            let s = el(steps, idx);
                            vlen(s) == 8 && el(s, 7).typ() == NILSXP
                        })
                })
            }
        }
        _ => true,
    })
}

/// Check that `b`'s constants have the types `vm.rs` reads raw
/// ([`crate::code::typed_ok`]), plus the cache-only invariants
/// ([`cache_typed_ok`]).
///
/// # Safety
/// `b`'s constants are live.
unsafe fn typed_ok(b: &Built) -> bool {
    // SAFETY: the caller's contract.
    unsafe { crate::code::typed_ok(b).is_none() && cache_typed_ok(b) }
}

// ---- writing ---------------------------------------------------------------------

/// The writer's state: the entries made so far, per package, and the
/// argument codes of the translation under way.
#[derive(Default)]
struct Writer {
    entries: Vec<Vec<(Key, Vec<u8>)>>,
    /// The argument codes of the translation under way: one at a time (a
    /// translation makes none inside another), restarted when an attempt
    /// of it starts again.
    args: Vec<(Sexp, Built)>,
    skipped: HashMap<&'static str, usize>,
    /// A verification's capture: the fresh translation's entry ([`verify_end`]).
    verified: Option<Result<Entry, &'static str>>,
}

/// The cache's per-isolate state (`RtState::tcache`): one word, empty until
/// the writer or a verification first needs it (only the tree's build and
/// `ROBIGO_TRANSLATION_CACHE=verify` do). An inline writer made `RtState`
/// 248 bytes larger for every start, which moved the heap's layout and with
/// it the interim start's count (#979's first CI run; the ledger's "A
/// start's count follows the heap's layout").
#[derive(Default)]
pub struct State(std::cell::OnceCell<Box<Inner>>);

impl State {
    /// Whether a fresh translation verification is currently in progress.
    pub(crate) fn is_verifying(&self) -> bool {
        self.0.get().is_some_and(|inner| inner.verifying.get())
    }

    /// Reset any in-flight verification state abandoned by a recoverable panic
    /// unwind (`#1276`).
    pub(crate) fn reset_under_way(&self) {
        let Some(inner) = self.0.get() else { return };
        inner.verifying.set(false);
        inner.torture_stopped.set(false);
        if let Some(w) = inner.writer.borrow_mut().as_mut() {
            w.verified = None;
            w.args.clear();
        }
    }
}

#[derive(Default)]
struct Inner {
    writer: RefCell<Option<Writer>>,
    verifying: std::cell::Cell<bool>,
    /// Under `ROBIGO_RETRY_TORTURE`: this verification's fresh translation
    /// was made to stop once ([`verify_begin`]); its retry runs whole.
    torture_stopped: std::cell::Cell<bool>,
    /// The install-time writer translates a record it read back
    /// ([`install_begin`]).
    installing: std::cell::Cell<bool>,
}

/// The state, made on first use.
fn state(cx: &Cx) -> &Inner {
    crate::prims::state(cx).tcache.0.get_or_init(Default::default)
}

/// The state if it was made.
fn peek(cx: &Cx) -> Option<&Inner> {
    crate::prims::state(cx).tcache.0.get().map(|b| &**b)
}

/// Whether the translations are captured: the writer runs, or a hit is
/// being verified.
fn capturing(cx: &Cx) -> bool {
    writing() || peek(cx).is_some_and(|s| s.verifying.get() || s.installing.get())
}

/// The install-time writer's translations of one record begin: until
/// [`install_end`], each translation of a BCODESXP with a stub is kept
/// for its database ([`install_record_key`]).
pub(crate) fn install_begin(cx: &Cx) {
    let s = state(cx);
    s.installing.set(true);
    s.writer.borrow_mut().get_or_insert_with(Writer::default);
}

/// The install-time writer's translations of one record are over.
pub(crate) fn install_end(cx: &Cx) {
    if let Some(s) = peek(cx) {
        s.installing.set(false);
    }
}

/// The packages of the tree's databases this process read: the tree
/// writer's and its verify pass's namespaces
/// ([`crate::compile::translate_for_cache`]), in the order they were first
/// read.
pub(crate) fn tree_packages() -> Vec<Vec<u8>> {
    registry()
        .lock()
        .map(|r| {
            let mut out: Vec<Vec<u8>> = Vec::new();
            for e in r.dbs.iter().filter(|e| e.home == Home::Tree) {
                if !out.iter().any(|p| p == &e.pkg) {
                    out.push(e.pkg.clone());
                }
            }
            out
        })
        .unwrap_or_default()
}

/// At the end of a session that wrote installed packages' databases
/// (`lazyLoadDBinsertValue`, `tools:::makeLazyLoading` at `R CMD
/// INSTALL`'s lazy-load step): each one's cache, beside it
/// (`<lib>/<pkg>/R/.<pkg>.rtc`), stamped with the tree's stamp and the
/// checksum of the `.rdx` the session wrote last, and this binary's build
/// ID. A database with no entries (no byte code) gets none, and an older
/// cache there is removed. A file that cannot be written is left out: the
/// package loads as it would with no cache. Nothing is said, unless under
/// `ROBIGO_TRANSLATION_CACHE_STATS=1`.
pub(crate) fn write_installed(cx: &Cx) {
    let Some(s) = peek(cx) else { return };
    let policy = cx.numeric_policy();
    let dbs: Vec<(usize, Vec<u8>, Vec<u8>)> = match registry().lock() {
        Ok(r) => r
            .dbs
            .iter()
            .enumerate()
            .filter(|(_, e)| e.write && e.home == Home::Package && e.policy == policy)
            .map(|(i, e)| (i, e.file.clone(), e.pkg.clone()))
            .collect(),
        Err(_) => return,
    };
    if dbs.is_empty() {
        return;
    }
    let stats = robigo_inputs::var_os("ROBIGO_TRANSLATION_CACHE_STATS").is_some_and(|v| v == "1");
    let mut w = s.writer.borrow_mut();
    let Some(w) = w.as_mut() else { return };
    for (i, file, pkg) in dbs {
        let es = std::mem::take(w.entries.get_mut(i).unwrap_or(&mut Vec::new()));
        let Some(path) = cache_path(&file, &pkg, Home::Package) else { continue };
        if es.is_empty() {
            let _ = robigo_inputs::remove_file(&path);
            continue;
        }
        let id = compat_id_for(cx.numeric_policy());
        let Some(stamp) = stamp_for(&file, Home::Package) else { continue };
        let bytes = format::encode_file(&id, &stamp, &es);
        let r = replace_file(&path, &bytes);
        if stats {
            match r {
                Ok(()) => eprintln!(
                    "translation cache: {}: {} entries, {} bytes",
                    path.display(),
                    format::header(&bytes).map_or(0, |h| h.rows()),
                    bytes.len()
                ),
                Err(e) => eprintln!("translation cache: writing {}: {e}", path.display()),
            }
        }
    }
}

/// Whether every hit is verified against a fresh translation:
/// `ROBIGO_TRANSLATION_CACHE=verify`, or the crosscheck
/// (`ROBIGO_BC_CROSSCHECK`), so that the cached code is compared, never
/// trusted, wherever translations are compared.
pub(crate) fn verify_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *robigo_heap::once_excluding_fork(&V, || verifying_all() || crate::compile::crosscheck::enabled())
}

/// A fresh translation of a hit's byte code begins, to verify it.
pub(crate) fn verify_begin(cx: &Cx) {
    let s = state(cx);
    s.verifying.set(true);
    // under ROBIGO_RETRY_TORTURE, the fresh translation's first allocation
    // refused, once per verification: a stop for a retry inside it is then
    // certain (tests/boot_db.rs), and its retry verifies
    if !s.torture_stopped.replace(true) {
        cx.torture_refuse_next();
    }
}

/// The fresh translation begun with [`verify_begin`] stopped with a `Need`
/// (a collection or a promise's force first; the attempt runs again, and
/// verifies again): the verification is over with nothing compared, and no
/// partial capture is left for the next one to compare.
pub(crate) fn verify_abort(cx: &Cx) {
    let s = state(cx);
    s.verifying.set(false);
    if let Some(w) = s.writer.borrow_mut().as_mut() {
        w.verified = None;
        w.args.clear();
    }
    count(Outcome::VerifyRetried);
}

/// The fresh translation begun with [`verify_begin`] is over: whether it
/// is the cached entry `cached`. A difference is counted and reported (as a
/// crosscheck finding, and on stderr under `ROBIGO_TRANSLATION_CACHE=verify`).
pub(crate) fn verify_end(cx: &Cx, cached: &Entry) -> bool {
    state(cx).verifying.set(false);
    state(cx).torture_stopped.set(false);
    let fresh = state(cx).writer.borrow_mut().as_mut().and_then(|w| w.verified.take());
    let same = matches!(&fresh, Some(Ok(e)) if e == cached);
    count(if same { Outcome::Verified } else { Outcome::Mismatch });
    if !same {
        let what = match &fresh {
            Some(Ok(_)) => "the cached translation differs from a fresh one".to_owned(),
            Some(Err(why)) => format!("the fresh translation cannot be compared ({why})"),
            None => "the fresh translation was not captured".to_owned(),
        };
        crate::compile::crosscheck::report(&format!("unexpected: translation cache: {what}"));
        if verifying_all() {
            eprintln!("translation cache: {what}");
        }
    }
    same
}

/// Whether this process writes the cache (`ROBIGO_TRANSLATION_CACHE_WRITE=1`:
/// scripts/rt-home-db.sh, into the tree it builds).
pub fn writing() -> bool {
    static W: OnceLock<bool> = OnceLock::new();
    *robigo_heap::once_excluding_fork(&W, || {
        robigo_inputs::var_os("ROBIGO_TRANSLATION_CACHE_WRITE").is_some_and(|v| v == "1")
    })
}

/// The translation of BCODESXP `bc` begins (the writer keeps its argument
/// codes): true when the writer runs and `bc` is keyed.
///
/// # Safety
/// `bc` is live.
pub(crate) unsafe fn writer_begin(cx: &Cx, bc: Sexp) -> bool {
    // SAFETY: the caller's contract.
    if !capturing(cx) || unsafe { Stub::of(bc.aux()) }.is_none() {
        return false;
    }
    {
        let w = &state(cx).writer;
        let mut w = w.borrow_mut();
        let w = w.get_or_insert_with(Writer::default);
        w.args.clear();
    }
    true
}

/// The writer's pass skipped something for `why`: counted with the
/// writer's other reasons (`translation cache: not written (...)`).
/// The writer is made here if no translation has begun yet (the pass's
/// first namespace may fail to list), so no skip goes uncounted.
pub(crate) fn skip(cx: &Cx, why: &'static str) {
    if writing() {
        skip_in(&state(cx).writer, why);
    }
}

/// [`skip`] on the writer's cell.
fn skip_in(writer: &RefCell<Option<Writer>>, why: &'static str) {
    *writer.borrow_mut().get_or_insert_with(Writer::default).skipped.entry(why).or_insert(0) += 1;
}

/// The translation under way was abandoned (an attempt that returned a
/// `Need`): forget its argument codes, so no Sexp stays in the capture
/// across the collection that may follow.
pub(crate) fn writer_abort(cx: &Cx) {
    if let Some(s) = peek(cx)
        && let Some(w) = s.writer.borrow_mut().as_mut()
    {
        w.args.clear();
    }
}

/// An argument code built for the call `arg` in the translation under way.
pub(crate) fn writer_arg(cx: &Cx, arg: Sexp, b: &Built) {
    if !capturing(cx) {
        return;
    }
    {
        let w = &state(cx).writer;
        if let Some(w) = w.borrow_mut().as_mut() {
            w.args.push((arg, b.clone()));
        }
    }
}

/// The translation of `bc` (begun with [`writer_begin`]) is `b`, for frames
/// of `index`: keep it as an entry if every constant can be named by
/// reference, else count why not.
///
/// # Safety
/// `bc`, `index` and `b`'s objects are live.
pub(crate) unsafe fn writer_end(cx: &Cx, bc: Sexp, index: Option<Sexp>, b: &Built) {
    let imm =
        [(cx.nil().sexp(), Imm::Nil), (cx.missing_arg().sexp(), Imm::MissingArg), (cx.unbound().sexp(), Imm::Unbound)];
    let imm = &imm[..];
    {
        let w = &state(cx).writer;
        let mut w = w.borrow_mut();
        let Some(w) = w.as_mut() else { return };
        let args = std::mem::take(&mut w.args);
        // SAFETY: the caller's contract.
        let stub = unsafe { Stub::of(bc.aux()) };
        let Some(stub) = stub else { return };
        if state(cx).verifying.get() {
            // SAFETY: the caller's contract.
            w.verified = Some(unsafe { to_entry(cx, imm, bc, stub.source, b, &args) });
            return;
        }
        // what the reader would refuse is not written: the typed check is
        // the reader's, so a rule stricter than the translator shows here
        // SAFETY: the caller's contract: `b`'s constants are live.
        if !unsafe { typed_ok(b) } || args.iter().any(|(_, a)| !unsafe { typed_ok(a) }) {
            *w.skipped.entry("it fails the typed check").or_default() += 1;
            return;
        }
        // SAFETY: as above.
        let made = unsafe { to_entry(cx, imm, bc, stub.source, b, &args) };
        match made {
            Ok(e) => {
                let mut bytes = Vec::new();
                format::encode_entry(&e, &mut bytes);
                debug_assert_eq!(format::decode_entry(&bytes).as_ref(), Some(&e));
                // SAFETY: as above.
                let key = Key { offset: stub.offset, ordinal: stub.ordinal, shape: unsafe { shape_key(index) } };
                let db = stub.db as usize;
                if w.entries.len() <= db {
                    w.entries.resize_with(db + 1, Vec::new);
                }
                w.entries[db].push((key, bytes));
            }
            Err(why) => *w.skipped.entry(why).or_default() += 1,
        }
    }
}

/// `b` and its argument codes as an entry, every constant by reference to
/// `bc`'s objects; Err with the kind of a constant that cannot be.
///
/// # Safety
/// `bc` and `b`'s objects are live.
unsafe fn to_entry(
    cx: &Cx,
    imm: &[(Sexp, Imm)],
    bc: Sexp,
    source: u64,
    b: &Built,
    args: &[(Sexp, Built)],
) -> Result<Entry, &'static str> {
    // SAFETY: the caller's contract.
    let paths = unsafe { pool_paths(cx, bc) };
    let one = |b: &Built| -> Result<Entry, &'static str> {
        let consts = b
            .consts
            .iter()
            // SAFETY: the caller's contract: `b`'s constants are live.
            .map(|&x| unsafe { to_ref(cx, &paths, imm, x, 0) })
            .collect::<Result<Vec<_>, _>>()?;
        let locals = b
            .locals
            .iter()
            // SAFETY: as above; a symbol's name is read once its type is
            // tested.
            .map(|&x| match unsafe { x.typ() } {
                // SAFETY: as above.
                SYMSXP => Ok(KRef::Sym(unsafe { x.sym_name_bytes() }.to_vec())),
                _ => Err("a local that is not a symbol"),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Entry {
            source: 0,
            ins: b.ins.clone(),
            consts,
            nregs: b.nregs,
            max_depth: b.max_depth,
            nsites: b.nsites,
            locals,
            ppk: b.ppk.clone(),
            args: Vec::new(),
        })
    };
    let mut e = one(b)?;
    e.source = source;
    for (arg, a) in args {
        // SAFETY: the caller's contract: `arg` is live for `cx`.
        let key = unsafe { Ref::from_sexp(*arg, cx) };
        let Some(p) = paths.get(&key) else {
            return Err("an argument code of a call not in the pool");
        };
        e.args.push((KRef::Pool(p.clone()), one(a)?));
    }
    Ok(e)
}

/// Constant `x` by reference.
///
/// # Safety
/// `x` is live.
unsafe fn to_ref<'g>(
    cx: &'g Cx,
    paths: &HashMap<Ref<'g>, Vec<Step>>,
    imm: &[(Sexp, Imm)],
    x: Sexp,
    depth: usize,
) -> Result<KRef, &'static str> {
    // SAFETY: the caller's contract.
    unsafe {
        // (R_MissingArg and R_UnboundValue are symbols: by identity first)
        if let Some(&(_, i)) = imm.iter().find(|(y, _)| *y == x) {
            return Ok(KRef::Imm(i));
        }
        match x.typ() {
            SYMSXP => return Ok(KRef::Sym(x.sym_name_bytes().to_vec())),
            NILSXP => return Ok(KRef::Imm(Imm::Nil)),
            _ => {}
        }
        if let Some(p) = paths.get(&Ref::from_sexp(x, cx)) {
            return Ok(KRef::Pool(p.clone()));
        }
        // (attributes are read of a vector only: a CHARSXP's word there is
        // the string cache's)
        let plain = |x: Sexp| x.attrib_raw().typ() == NILSXP;
        match x.typ() {
            BUILTINSXP | SPECIALSXP => {
                let i = crate::prims::offset(x);
                let st = crate::prims::state(cx);
                return match st.objs.get(i) {
                    Some(g) if g.bind(cx).sexp() == x => Ok(KRef::Prim(i as u32)),
                    _ => Err("a primitive not in the table"),
                };
            }
            CHARSXP => {
                let c = robigo_rtcore::Ref::from_sexp(x, cx).as_char().ok_or("a CHARSXP")?;
                let enc = match c.enc() {
                    robigo_rtcore::Encoding::Native => 0,
                    robigo_rtcore::Encoding::Utf8 => 1,
                    robigo_rtcore::Encoding::Latin1 => 2,
                    robigo_rtcore::Encoding::Bytes => 3,
                };
                return Ok(KRef::Char(enc, c.bytes().to_vec()));
            }
            INTSXP | LGLSXP if plain(x) => {
                let v = std::slice::from_raw_parts(x.std_data() as *const i32, x.std_len() as usize).to_vec();
                return Ok(if x.typ() == INTSXP { KRef::Ints(v) } else { KRef::Lgls(v) });
            }
            REALSXP if plain(x) => {
                let v = std::slice::from_raw_parts(x.std_data() as *const f64, x.std_len() as usize);
                return Ok(KRef::Reals(v.iter().map(|f| f.to_bits()).collect()));
            }
            _ => {}
        }
        match x.typ() {
            VECSXP if depth < 16 => {
                let n = x.std_len() as usize;
                let mut ks = Vec::with_capacity(n);
                for i in 0..n {
                    ks.push(to_ref(cx, paths, imm, *(x.std_data() as *const Sexp).add(i), depth + 1)?);
                }
                Ok(KRef::List(ks))
            }
            VECSXP => Err("a list nested too deep"),
            LANGSXP | LISTSXP if depth < 16 => {
                // a call the translation made: its cells, by reference
                let lang = x.typ() == LANGSXP;
                let mut cells = Vec::new();
                let mut c = x;
                while c.typ() == LISTSXP || (cells.is_empty() && c.typ() == LANGSXP) {
                    if !plain(c) || cells.len() > 4096 {
                        return Err("a call with attributes");
                    }
                    let tag = match c.tag().typ() {
                        NILSXP => KRef::Imm(Imm::Nil),
                        SYMSXP => to_ref(cx, paths, imm, c.tag(), depth + 1)?,
                        _ => return Err("a call cell with an odd tag"),
                    };
                    cells.push((to_ref(cx, paths, imm, c.car(), depth + 1)?, tag));
                    c = c.cdr();
                }
                if c.typ() != NILSXP {
                    return Err("a call that does not end in NULL");
                }
                Ok(KRef::Cells(lang, cells))
            }
            LANGSXP => Err("a call not in the pool"),
            LISTSXP => Err("a pairlist not in the pool"),
            STRSXP => Err("a string not in the pool"),
            CHARSXP => Err("a CHARSXP not in the pool"),
            BCODESXP => Err("byte code not in the pool"),
            INTSXP | REALSXP | LGLSXP => Err("a number not in the pool"),
            BUILTINSXP | SPECIALSXP => Err("a primitive"),
            _ => Err("another object not in the pool"),
        }
    }
}

/// Every object reachable from `bc`'s constants by [`Step`]s (into lists,
/// cells, and nested byte code's constants), by [`Ref`], with its first
/// path. Environments and closures are not entered.
///
/// # Safety
/// `bc` is live.
unsafe fn pool_paths<'g>(cx: &'g Cx, bc: Sexp) -> HashMap<Ref<'g>, Vec<Step>> {
    let mut m = HashMap::new();
    let mut todo: Vec<(Sexp, Vec<Step>)> = Vec::new();
    // SAFETY: the caller's contract; each object is tested before its words
    // are read.
    unsafe {
        let pool = bc.cdr();
        if pool.typ() != VECSXP {
            return m;
        }
        for i in (0..pool.std_len() as usize).rev() {
            todo.push((*(pool.std_data() as *const Sexp).add(i), vec![Step::Elt(i as u32)]));
        }
        while let Some((x, p)) = todo.pop() {
            let key = Ref::from_sexp(x, cx);
            if p.len() > 64 || m.len() > 1 << 20 || m.contains_key(&key) {
                continue;
            }
            m.insert(key, p.clone());
            let with = |s: Step| {
                let mut q = p.clone();
                q.push(s);
                q
            };
            match x.typ() {
                VECSXP | EXPRSXP => {
                    for i in (0..x.std_len() as usize).rev() {
                        todo.push((*(x.std_data() as *const Sexp).add(i), with(Step::Elt(i as u32))));
                    }
                }
                BCODESXP => {
                    let c = x.cdr();
                    if c.typ() == VECSXP {
                        for i in (0..c.std_len() as usize).rev() {
                            todo.push((*(c.std_data() as *const Sexp).add(i), with(Step::Elt(i as u32))));
                        }
                    }
                }
                LISTSXP | LANGSXP => {
                    todo.push((x.cdr(), with(Step::Cdr)));
                    todo.push((x.tag(), with(Step::Tag)));
                    todo.push((x.car(), with(Step::Car)));
                }
                _ => {}
            }
        }
    }
    m
}

/// Write the cache files of every package the writer has entries for, into
/// the tree's cache directory (beside R_HOME, the tree being built), stamped
/// with the tree's stamp (its `.rt-home-db`, which rt-home-db.sh writes
/// first) and this binary's build ID; report what was written and skipped
/// on stderr. False if a file could not be written.
pub fn write_files(cx: &Cx) -> bool {
    if !writing() {
        return true;
    }
    let (Some(dir), Some(stamp)) = (cache_dir(), tree_stamp()) else {
        eprintln!("robigo: the translation cache: no tree (R_HOME and its .rt-home-db) to write it for");
        return false;
    };
    let policy = cx.numeric_policy();
    let id = compat_id_for(policy);
    // (the tree's databases: an installed package's, read by the writer's
    // start, has none written here)
    let pkgs: Vec<(usize, Vec<u8>)> = registry()
        .lock()
        .map(|r| {
            r.dbs
                .iter()
                .enumerate()
                .filter(|(_, e)| e.write && e.home == Home::Tree && e.policy == policy)
                .map(|(i, e)| (i, e.pkg.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut ok = true;
    {
        let w = &state(cx).writer;
        let mut w = w.borrow_mut();
        let Some(w) = w.as_mut() else { return true };
        for &(i, ref pkg) in &pkgs {
            let es = std::mem::take(w.entries.get_mut(i).unwrap_or(&mut Vec::new()));
            // in the order they were translated (the writer's own start's
            // first), one per key
            let file = format::encode_file(&id, &stamp, &es);
            let n = format::header(&file).map_or(0, |h| h.rows());
            let mut p = PathBuf::from(&dir);
            let mut name = pkg.clone();
            name.extend_from_slice(b".rtc");
            p.push(std::ffi::OsStr::from_bytes_owned(&name));
            if let Err(e) = replace_file(&p, &file) {
                eprintln!("robigo: the translation cache: writing {}: {e}", p.display());
                ok = false;
            } else {
                eprintln!("translation cache: {}: {n} entries, {} bytes", String::from_utf8_lossy(pkg), file.len());
            }
        }
        let mut why: Vec<_> = w.skipped.iter().collect();
        why.sort();
        for (k, n) in why {
            eprintln!("translation cache: not written ({k}): {n}");
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    // a hit the verifier refuses counts as a mismatch: the tree's verify
    // step (scripts/rt-home-db.sh, `mismatches() == 0`) fails on it, where
    // an uncounted miss would let the cache shrink unseen (#979's bot)
    #[test]
    fn a_refused_hit_fails_the_verify_step() {
        let before = super::mismatches();
        super::refused(&crate::code::Malformed { at: 3, why: "an operand out of range" });
        assert_eq!(super::mismatches(), before + 1);
    }

    // a skip before any translation has begun (no writer yet) is counted:
    // the writer is made for it, and write_files reports it
    #[test]
    fn a_skip_before_the_first_translation_is_counted() {
        let w = std::cell::RefCell::new(None);
        super::skip_in(&w, "a namespace whose frame could not be listed");
        super::skip_in(&w, "a namespace whose frame could not be listed");
        let w = w.borrow();
        assert_eq!(w.as_ref().unwrap().skipped.get("a namespace whose frame could not be listed"), Some(&2));
    }

    // the portable build identity fits BUILD_ID_MAX, is deterministic, and
    // separates NumericPolicy::Exact from NumericPolicy::Fast
    #[test]
    fn portable_build_id_is_valid_and_separates_numeric_policy() {
        let exact = super::compat_id_for(robigo_rtcore::NumericPolicy::Exact);
        let fast = super::compat_id_for(robigo_rtcore::NumericPolicy::Fast);
        assert!(exact.len() <= super::format::BUILD_ID_MAX);
        assert_eq!(&exact[..20], &fast[..20]);
        assert_ne!(exact[20], fast[20]);
        assert!(exact[..20].iter().any(|&b| b != 0));
    }

    // switching NumericPolicy in the same process does not freeze a database's
    // registry slot on whichever policy touched the file first
    #[test]
    fn registry_keys_slots_by_file_and_numeric_policy() {
        use robigo_rtcore::NumericPolicy;
        let file = b"/nonexistent/tcache_policy_test/pkg/R/pkg.rdb";
        assert!(super::db_of_file(file, NumericPolicy::Fast).is_none());
        assert!(super::db_of_file(file, NumericPolicy::Exact).is_none());
        let r = super::registry().lock().unwrap();
        let slots: Vec<_> = r.dbs.iter().filter(|e| e.file == file).map(|e| e.policy).collect();
        assert_eq!(slots, vec![NumericPolicy::Fast, NumericPolicy::Exact]);
    }
}
