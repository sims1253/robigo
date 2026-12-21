//! Heap images (G6's start image, stage 1: docs/namespace-snapshot.md,
//! docs/ledger/g6/2026-12-09-heap-image.md): a heap after the boot freeze,
//! written to a file for one fixed address range and mapped back into a
//! new heap.
//!
//! The interface is three calls:
//! - [`Core::write_image`](crate::Core::write_image) gives the bytes of an
//!   image of the heap and the objects a set of roots reaches, or a
//!   [`Refusal`] naming what cannot be written;
//! - [`publish`] puts them in a file, through a temporary file and a
//!   rename, so that no mapping ever sees a file change;
//! - [`load`] (or [`load_bytes`], the in-memory seam) gives a new heap with
//!   the image's objects and the roots, relocated, or a [`Miss`] naming why
//!   the image cannot be used.
//!
//! What an image holds (the ledger's layout table has the bytes):
//! - the process's objects the heap's objects point at: the shared
//!   constants' segment and the symbols with their name records;
//! - the heap's immortal objects (the frozen boot heap, PRINTNAMEs, ...) in
//!   heap blocks, which a load makes the new heap's blocks: immortal, never
//!   swept, stores into them through the barrier as before;
//! - the ordinary objects the roots and the heap's own roots reach, in
//!   blocks of their own that the new heap collects as any block: they
//!   start young, and the first collection after a load is a full one;
//! - tables: the pointer words (a bitmap), the binary-relative words (an
//!   external pointer to a function of this binary), the symbols' names
//!   and ids, the CHARSXP cache, the heap's root lists and the freeze's
//!   state, the roots.
//!
//! A load maps the body at the link address (`MAP_FIXED_NOREPLACE` on
//! Linux, the address as a hint elsewhere: never over another mapping)
//! (private and file-backed: pages it does not write stay shared with
//! other processes). In an untouched process (no shared constants nor
//! symbols made yet) it takes over the image's constants and symbols with
//! their ids, and a load at the link address then rewrites no object word.
//! Otherwise (the range taken, or the process's constants or some of its
//! names made already) every pointer word the bitmap names is rewritten.

pub(crate) mod buf;
pub(crate) mod format;
pub(crate) mod map;

pub use crate::gc::audit::{
    AuditFailure, BodyAudit, HeapAudit, HeapRefusalCounts, ImageAudit, UntracedWord, WrittenBodyAudit, scan_body,
};
pub use format::{BODY_ALIGN, HEADER_LEN};
pub use robigo_numerics::policy::NumericPolicy;

/// The address range an image is written for, unless the writer names
/// another: 64 KiB-aligned, far from where Linux puts the heap, the stack,
/// `mmap`s and a PIE binary (x86-64's 47-bit user space).
#[cfg(target_pointer_width = "64")]
pub const DEFAULT_BASE: usize = 0x1e00_0000_0000;
/// The range's length: an image whose body is larger is refused.
#[cfg(target_pointer_width = "64")]
pub const DEFAULT_SPAN: usize = 1 << 32;
/// (A 32-bit target: a link address its words can hold. WebAssembly maps
/// no image, so every load there is a miss and the range is only the
/// writer's numbering. Avoid `0x8000_0000`, which equals zero-extended
/// `NA_INTEGER`/`NA_LOGICAL` (`i32::MIN`) in atomic vector payloads.)
#[cfg(target_pointer_width = "32")]
pub const DEFAULT_BASE: usize = 0x9000_0000;
/// (A 32-bit target: see [`DEFAULT_BASE`].)
#[cfg(target_pointer_width = "32")]
pub const DEFAULT_SPAN: usize = 1 << 30;

/// What an image is written for and checked against. Its `Debug` shows
/// no key: the key is a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Spec {
    /// The link address of the body: 64 KiB-aligned.
    pub base: usize,
    /// The bytes of the range the body may take.
    pub span: usize,
    /// The build that writes and reads it: an image of another build is a
    /// miss ([`Miss::Build`]).
    pub build_id: [u8; 32],
    /// The checksum's key (a per-user secret: docs/namespace-snapshot.md's
    /// trust section).
    pub key: [u8; 16],
    /// The runtime's numeric policy the heap is made under (the
    /// interpreter's `Cx::numeric_policy`): compiled code in the heap folds
    /// constants under it, so an image of the other policy is a miss
    /// ([`Miss::NumericPolicy`]).
    pub numeric: NumericPolicy,
}

impl std::fmt::Debug for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spec")
            .field("base", &format_args!("{:#x}", self.base))
            .field("span", &format_args!("{:#x}", self.span))
            .field("build_id", &self.build_id)
            .field("key", &format_args!("<redacted>"))
            .field("numeric", &self.numeric)
            .finish()
    }
}

impl Spec {
    /// The default range with `build_id`, `key` and the policy `numeric`.
    pub fn new(build_id: [u8; 32], key: [u8; 16], numeric: NumericPolicy) -> Spec {
        Spec { base: DEFAULT_BASE, span: DEFAULT_SPAN, build_id, key, numeric }
    }
}

/// Why a heap cannot be written as an image: an object kind that cannot be
/// persisted, or a heap state an image cannot hold. Nothing is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// An external pointer whose address is no function or datum of this
    /// binary (C memory: a connection's handle, a DLL's info, ...).
    ExternalPointer,
    /// A vector whose payload is outside the heap (`Core::alloc_extdata`).
    ExternalData,
    /// A weak reference (its key's death and its finalizer are the
    /// session's).
    WeakReference,
    /// An ALTREP instance of a package's class (its class is a method table
    /// of function pointers).
    PackageAltrep,
    /// A code object with weak cache words (`extra::code::WEAK_CACHE`).
    WeakCache,
    /// An object of another heap.
    ForeignObject,
    /// The moving collector is on (`ROBIGO_GC_MOVE`).
    Mover,
    /// The heap is inside a collection, or was left halfway by a panic.
    Collecting,
    /// The boot boundary is drawn and its freeze has not run yet, or
    /// frozen objects wait to thaw: a collection first.
    PendingCollection,
    /// The image would not fit its range.
    TooLarge { bytes: usize, span: usize },
    /// The spec's base is not 64 KiB-aligned or the range leaves user space.
    BadRange,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::ExternalPointer => write!(f, "an external pointer to memory outside this binary"),
            Refusal::ExternalData => write!(f, "a vector with external data"),
            Refusal::WeakReference => write!(f, "a weak reference"),
            Refusal::PackageAltrep => write!(f, "an ALTREP instance of a package's class"),
            Refusal::WeakCache => write!(f, "a code object with weak cache words"),
            Refusal::ForeignObject => write!(f, "an object of another heap"),
            Refusal::Mover => write!(f, "the moving collector is on"),
            Refusal::Collecting => write!(f, "the heap is inside a collection or poisoned"),
            Refusal::PendingCollection => write!(f, "a freeze or thaw waits for the next collection"),
            Refusal::TooLarge { bytes, span } => write!(f, "{bytes} bytes do not fit the image's range of {span}"),
            Refusal::BadRange => write!(f, "the image's range is not 64 KiB-aligned user space"),
        }
    }
}

/// Why an image is not used: the start goes on without it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// The file cannot be opened or read (an errno).
    Io(i32),
    /// The file is shorter or longer than its header says.
    Truncated,
    /// Not an image.
    Magic,
    /// Another format version.
    Format(u32),
    /// Another heap layout.
    Layout,
    /// Another target ABI: byte order, word size, C's `char` signedness, or
    /// the name and string hashes the body stores (`format::abi_version`).
    Abi,
    /// The heap was made under another numeric policy.
    NumericPolicy { image: NumericPolicy, this: NumericPolicy },
    /// Another build.
    Build,
    /// The header's numbers are inconsistent.
    Header(&'static str),
    /// The header and tables are not what was written with this key.
    Checksum,
    /// The tables are inconsistent (only a forged image, whose checksum
    /// was recomputed, reaches this).
    Table(&'static str),
    /// The body could not be mapped (an errno).
    Map(i32),
    /// The in-memory body copy could not be allocated.
    NoMemory,
    /// The system's page size (bytes) does not divide a block (64 KiB), the
    /// unit the body's file offset, length and addresses are multiples of.
    PageSize(usize),
    /// The moving collector is on: it cannot run with an image.
    Mover,
    /// This target maps no files (WebAssembly: WASI has no `mmap`), so no
    /// image file is loaded there; [`load_bytes`] still is.
    NoMappedImages,
    /// The image has frozen objects and the freeze is off
    /// (`ROBIGO_GC_FREEZE=0`).
    FreezeOff,
    /// The embedder's pre-map metadata check rejected the image (for example,
    /// a recorded start input changed since capture).
    Rejected,
}

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Miss::Io(e) => write!(f, "cannot read the image ({})", std::io::Error::from_raw_os_error(*e)),
            Miss::Truncated => write!(f, "the image's length is not its header's"),
            Miss::Magic => write!(f, "not a heap image"),
            Miss::Format(v) => write!(f, "format version {v}, not {}", format::FORMAT),
            Miss::Layout => write!(f, "another heap layout"),
            Miss::Abi => write!(f, "another target ABI (byte order, word size, C char signedness or name hashes)"),
            Miss::NumericPolicy { image, this } => {
                write!(f, "made under the '{}' numeric policy, not '{}'", image.name(), this.name())
            }
            Miss::Build => write!(f, "another build"),
            Miss::Header(why) => write!(f, "the header is damaged: {why}"),
            Miss::Checksum => write!(f, "the header or tables do not match their checksum"),
            Miss::Table(why) => write!(f, "the tables are damaged: {why}"),
            Miss::Map(e) => write!(f, "cannot map the image ({})", std::io::Error::from_raw_os_error(*e)),
            Miss::NoMemory => write!(f, "cannot allocate memory for the image"),
            Miss::PageSize(p) => write!(
                f,
                "this system's page size ({p} bytes) does not divide the image's {}-byte blocks",
                crate::heap::BLOCK
            ),
            Miss::Mover => write!(f, "the moving collector (ROBIGO_GC_MOVE) does not run with an image"),
            Miss::NoMappedImages => write!(f, "this target (WebAssembly) has no mapped heap images"),
            Miss::FreezeOff => write!(f, "the image is of a frozen heap and the freeze is off (ROBIGO_GC_FREEZE=0)"),
            Miss::Rejected => write!(f, "the image's metadata did not match this start's inputs"),
        }
    }
}

/// What a load did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// The body is at the link address.
    pub fixed: bool,
    /// The process took over the image's shared constants.
    pub shared_adopted: bool,
    /// Symbols the process took over, and those it had already.
    pub symbols_adopted: usize,
    pub symbols_existing: usize,
    /// An adopted symbol got another id than the image's.
    pub ids_changed: bool,
    /// Pointer words rewritten (0: the fast path, nothing relocated).
    pub words_rewritten: usize,
    /// Binary-relative words written.
    pub binary_words: usize,
    /// The image's heap objects, immortal and ordinary, and its bytes.
    pub immortal_objects: usize,
    pub ordinary_objects: usize,
    pub body_bytes: usize,
    /// The mapped address range `[start, end)` of the image body, when backed
    /// by an OS file mapping (for `SIGBUS` truncation diagnostics).
    pub mapped_range: Option<(usize, usize)>,
}

/// A loaded image: a new heap, the roots it was written with (in the order
/// the writer's root set showed them), and the authenticated embedder
/// metadata bytes written into the tables.
pub struct Loaded {
    pub core: Box<crate::Core>,
    pub roots: Vec<crate::Sexp>,
    pub meta: Vec<u8>,
    pub report: LoadReport,
}

/// Write `bytes` to `path` as a new file: a temporary file in the same
/// directory, then a rename, so a mapping of the old file never sees it
/// change and a reader never sees half of it. The file is synced before the
/// rename and the directory after it, so after a crash the path names the
/// old image or the whole new one. Mode 0600 (WASI has no permission bits:
/// the host's default there).
///
/// A crash between the temporary file's creation and the rename leaves the
/// temporary file (`.NAME.TAG.tmp`): a later `publish` cannot tell it from
/// another writer's file in progress, so it does not remove it.
pub fn publish(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let name = path.file_name().ok_or_else(|| std::io::Error::other("robigo: an image path names no file"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{}.tmp", crate::os::temp_tag()));
    let tmp = dir.join(tmp_name);
    let r = (|| {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        #[allow(clippy::disallowed_methods)] // inputs: publishing a heap image after a boundary, not a start input
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[allow(clippy::disallowed_methods)] // inputs: publishing a heap image after a boundary, not a start input
        std::fs::rename(&tmp, path)?;
        // the rename is durable once the directory is: a failure here is
        // reported, though the new image is already in place
        #[cfg(unix)]
        {
            #[allow(clippy::disallowed_methods)] // inputs: sync dir after image publish
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    if r.is_err() {
        #[allow(clippy::disallowed_methods)] // inputs: clean up failed heap image temp file
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Load the image at `path` written for `spec`: map it, check it, relocate
/// it if it could not be mapped at its link address, and make a heap of it.
///
/// # Safety
///
/// The file is what [`Core::write_image`](crate::Core::write_image) of this
/// build wrote for `spec`, unchanged since [`publish`]. The keyed checksum
/// checks that for the header (its checksum field zeroed) and the tables
/// only: the body is not hashed (docs/namespace-snapshot.md, "Where images
/// live, and trust"), and a body damaged or rewritten after `publish` passes
/// the checks and loads as a damaged heap. The loader checks damage, not
/// intent. The file is also not truncated or rewritten in place while the
/// returned heap lives (`publish` never does either).
///
/// WebAssembly maps no files: there it is always [`Miss::NoMappedImages`].
#[cfg(all(unix, not(miri)))]
pub unsafe fn load(path: &std::path::Path, spec: &Spec) -> Result<Loaded, Miss> {
    // SAFETY: same contract as `load_checked`.
    unsafe { load_checked(path, spec, |_| true) }
}

/// Like [`load`], but invokes `accept_meta` on the checksum-verified embedder
/// metadata bytes BEFORE mapping the body or modifying any process state.
/// Returning `false` aborts cleanly with [`Miss::Rejected`].
///
/// # Safety
/// Same safety contract as [`load`].
#[cfg(all(unix, not(miri)))]
pub unsafe fn load_checked(
    path: &std::path::Path,
    spec: &Spec,
    accept_meta: impl FnOnce(&[u8]) -> bool,
) -> Result<Loaded, Miss> {
    use std::os::unix::fs::FileExt;
    // (a read that meets the end carries no errno: the file was cut after
    // its length was read)
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => Miss::Truncated,
        _ => Miss::Io(e.raw_os_error().unwrap_or(0)),
    };
    #[allow(clippy::disallowed_methods)] // inputs: loading a heap image file itself, not an R start input
    let f = std::fs::File::open(path).map_err(io)?;
    #[allow(clippy::disallowed_methods)] // inputs: length of the heap image file itself, not an R start input
    let len = f.metadata().map_err(io)?.len();
    let mut head = [0u8; HEADER_LEN];
    if len < HEADER_LEN as u64 {
        return Err(Miss::Truncated);
    }
    f.read_exact_at(&mut head, 0).map_err(io)?;
    let h = format::Header::decode(&head, &format::Keys::of(spec), len)?;
    // (the header bounds these by the file's length and 2^47, which a
    // 32-bit target's usize may not hold)
    let fits = |w: u64| usize::try_from(w).map_err(|_| Miss::Header("its lengths do not fit this target"));
    let (tables_len, body_len, link_base, reloc_len) =
        (fits(h.tables_len)?, fits(h.body_len)?, fits(h.link_base)?, fits(h.reloc_len)?);
    let mut tables = vec![0u8; tables_len];
    f.read_exact_at(&mut tables, h.tables_off).map_err(io)?;
    if !format::verify(&head, &tables, &spec.key) {
        return Err(Miss::Checksum);
    }
    let tables = crate::gc::image::Tables::parse(&h, &tables)?;
    if !accept_meta(tables.meta_bytes()) {
        return Err(Miss::Rejected);
    }
    crate::gc::image::preflight(&tables)?;
    use std::os::fd::AsRawFd;
    let (mapping, fixed) = map::Mapping::file(f.as_raw_fd(), h.body_off, body_len, link_base)?;
    let reloc_off = h.reloc_off;
    let reloc_sum = h.reloc_sum;
    let key = spec.key;
    let mut read_reloc = || -> Result<std::borrow::Cow<'_, [u8]>, Miss> {
        let mut buf = vec![0u8; reloc_len];
        f.read_exact_at(&mut buf, reloc_off).map_err(io)?;
        if !format::verify_reloc(&buf, &reloc_sum, &key) {
            return Err(Miss::Checksum);
        }
        Ok(std::borrow::Cow::Owned(buf))
    };
    // SAFETY: the mapping holds the body the checked tables describe.
    unsafe { crate::gc::image::install(tables, mapping, fixed, true, &mut read_reloc) }
}

/// See the native [`load`]: this target maps no files.
///
/// # Safety
/// None needed here (nothing is read); kept `unsafe` as the native one is.
#[cfg(any(target_family = "wasm", windows))]
pub unsafe fn load(_path: &std::path::Path, _spec: &Spec) -> Result<Loaded, Miss> {
    Err(Miss::NoMappedImages)
}

/// See the native [`load_checked`]: this target maps no files.
///
/// # Safety
/// None needed here (nothing is read); kept `unsafe` as the native one is.
#[cfg(any(target_family = "wasm", windows))]
pub unsafe fn load_checked(
    _path: &std::path::Path,
    _spec: &Spec,
    _accept_meta: impl FnOnce(&[u8]) -> bool,
) -> Result<Loaded, Miss> {
    Err(Miss::NoMappedImages)
}

/// [`load`] from the image's bytes in memory: the body is copied into
/// allocated memory, which is never at the link address, so every load
/// through this relocates (the in-memory seam for tests and Miri).
///
/// # Safety
///
/// As [`load`]: bytes that pass the keyed checksum for `spec.key` are
/// `write_image`'s of this build, unchanged.
pub unsafe fn load_bytes(bytes: &[u8], spec: &Spec) -> Result<Loaded, Miss> {
    // SAFETY: same contract as `load_bytes_checked`.
    unsafe { load_bytes_checked(bytes, spec, |_| true) }
}

/// Like [`load_bytes`], running `accept_meta` on the verified embedder
/// metadata before allocating or adopting process objects.
///
/// # Safety
/// As [`load_bytes`].
pub unsafe fn load_bytes_checked(
    bytes: &[u8],
    spec: &Spec,
    accept_meta: impl FnOnce(&[u8]) -> bool,
) -> Result<Loaded, Miss> {
    let (h, tables) = tables_of(bytes, spec)?;
    if !accept_meta(tables.meta_bytes()) {
        return Err(Miss::Rejected);
    }
    crate::gc::image::preflight(&tables)?;
    let body = &bytes[h.body_off as usize..(h.body_off + h.body_len) as usize];
    let reloc = &bytes[h.reloc_off as usize..(h.reloc_off + h.reloc_len) as usize];
    let mapping = map::Mapping::memory(body)?;
    let reloc_sum = h.reloc_sum;
    let key = spec.key;
    let mut read_reloc = || -> Result<std::borrow::Cow<'_, [u8]>, Miss> {
        if !format::verify_reloc(reloc, &reloc_sum, &key) {
            return Err(Miss::Checksum);
        }
        Ok(std::borrow::Cow::Borrowed(reloc))
    };
    // SAFETY: the copy holds the body the checked tables describe.
    unsafe { crate::gc::image::install(tables, mapping, false, false, &mut read_reloc) }
}

/// Every check a load makes of an image's header and tables, in memory,
/// without mapping or installing anything: what the mutation script's
/// forging mode (`--rehash`) drives with damaged tables whose checksum it
/// recomputed.
pub fn check_bytes(bytes: &[u8], spec: &Spec) -> Result<(), Miss> {
    tables_of(bytes, spec).map(|_| ())
}

pub(crate) fn tables_of(bytes: &[u8], spec: &Spec) -> Result<(format::Header, crate::gc::image::Tables), Miss> {
    if bytes.len() < HEADER_LEN {
        return Err(Miss::Truncated);
    }
    let h = format::Header::decode(&bytes[..HEADER_LEN], &format::Keys::of(spec), bytes.len() as u64)?;
    let tables = &bytes[h.tables_off as usize..(h.tables_off + h.tables_len) as usize];
    if !format::verify(&bytes[..HEADER_LEN], tables, &spec.key) {
        return Err(Miss::Checksum);
    }
    let t = crate::gc::image::Tables::parse(&h, tables)?;
    Ok((h, t))
}

/// Recompute the checksum of `bytes` (an image) with `key`, in place: what
/// a forger with the key does. The mutation script's `--rehash` mode uses
/// it to reach the tables' own checks; nothing else should.
pub fn reseal(bytes: &mut [u8], key: &[u8; 16]) -> bool {
    if bytes.len() < HEADER_LEN {
        return false;
    }
    let (head, rest) = bytes.split_at_mut(HEADER_LEN);
    let tlen = u64::from_le_bytes(head[format::off::TABLES_LEN..format::off::TABLES_LEN + 8].try_into().unwrap());
    let Some(tables) = usize::try_from(tlen).ok().and_then(|n| rest.get(..n)) else { return false };
    let mut h: [u8; HEADER_LEN] = (*head).try_into().unwrap();
    format::seal(&mut h, tables, key);
    head.copy_from_slice(&h);
    true
}

/// The byte ranges of an image's header and tables (`[0, header)` and
/// `[tables_off, tables_off + tables_len)`), from its header: the parts a
/// mutation test damages.
pub fn checked_ranges(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    if bytes.len() < HEADER_LEN {
        return None;
    }
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
    let (off, len) = (word(format::off::TABLES_OFF), word(format::off::TABLES_LEN));
    Some((HEADER_LEN, off, len))
}

pub use crate::gc::image::{GraphDigest, RebuiltAdmit, diff_graphs, graph_digest};

#[cfg(all(test, target_family = "wasm"))]
mod tests {
    use super::*;

    #[test]
    fn a_file_load_is_a_miss_on_webassembly() {
        let spec = Spec::new([0; 32], [0; 16], NumericPolicy::Exact);
        // SAFETY: nothing is read.
        let r = unsafe { load(std::path::Path::new("absent.img"), &spec) };
        assert_eq!(r.err(), Some(Miss::NoMappedImages));
    }
}
