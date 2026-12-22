//! Isolate persistence, `PersistExt` extension contract, and start-image
//! capture / load / structural verification (G6 stage 2,
//! `docs/namespace-snapshot.md`).

#![allow(unsafe_code)]

use crate::isolate::{Cx, Isolate, Options, OwnedIsolate};
use crate::root::Global;
use robigo_heap::image::{Loaded, RebuiltAdmit, Refusal, Spec};
use robigo_heap::{Core, HeapId, Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError, Sexp, Trace};
use std::any::Any;
use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ptr::NonNull;

/// Format version of `robigo-rtcore`'s isolate/extension persistence envelope.
/// Bumped whenever the top-level encoding changes.
pub const ISOLATE_PERSIST_VERSION: u32 = 1;

/// Compile-time persistence contract for every per-isolate extension installed
/// via [`Cx::set_ext`].
///
/// Requiring `T: PersistExt` on `Cx::set_ext` guarantees that no extension can
/// be added anywhere in `robigo-rtcore`, `robigo-rtbuiltins`, `robigo-rt`, or
/// `robigo-rtapi` without explicitly choosing one of:
/// - **persisted** (`PERSIST_TAG = Some("crate::Type")`, encoding and diffing
///   via `#[derive(Persist)]`),
/// - **rebuilt** (`PERSIST_TAG = None`, recreated empty or by its layer's load
///   rebuild hook), or
/// - **blocking** (`BLOCKS_SNAPSHOT = true`, e.g. Tier 1 `native_jit::Engine`
///   if native code was already compiled before a boundary).
pub trait PersistExt: 'static {
    /// Unique stable tag name for persisted extensions (`None` for rebuilt
    /// extensions that are recreated on load).
    const PERSIST_TAG: Option<&'static str> = None;
    /// If true, the presence of this extension at a snapshot boundary refuses
    /// snapshotting (`SnapshotError::BlockingExtension`).
    const BLOCKS_SNAPSHOT: bool = false;
    /// Encode this extension's persisted state into `enc` (called only when
    /// `PERSIST_TAG.is_some()`).
    fn encode_ext(&self, _enc: &mut PersistEncoder) {}
    /// Diff this extension against `other` of the same concrete type (called
    /// only when `PERSIST_TAG.is_some()`).
    fn diff_ext(&self, _other: &dyn Any, _cmp: &mut PersistDiff) {}
}

/// Implement [`PersistExt`] for a `#[derive(Persist)]` extension type under
/// the stable tag `$tag`.
#[macro_export]
macro_rules! impl_persist_ext {
    ($ty:ty, $tag:literal) => {
        impl $crate::PersistExt for $ty {
            const PERSIST_TAG: Option<&'static str> = Some($tag);
            fn encode_ext(&self, enc: &mut $crate::PersistEncoder) {
                $crate::Persist::persist_encode(self, enc);
            }
            fn diff_ext(&self, other: &dyn ::core::any::Any, cmp: &mut $crate::PersistDiff) {
                let other = other.downcast_ref::<Self>().expect("robigo: PersistExt::diff_ext type mismatch");
                $crate::Persist::persist_diff(self, other, cmp);
            }
        }
    };
}

/// Explicitly mark a [`Cx::set_ext`] extension as rebuilt per process on image
/// load (not serialized into start images).
#[macro_export]
macro_rules! impl_rebuilt_ext {
    ($ty:ty) => {
        impl $crate::PersistExt for $ty {}
    };
}

/// Explicitly mark a [`Cx::set_ext`] extension as blocking start-image capture
/// whenever installed before a snapshot boundary.
#[macro_export]
macro_rules! impl_blocking_ext {
    ($ty:ty) => {
        impl $crate::PersistExt for $ty {
            const BLOCKS_SNAPSHOT: bool = true;
        }
    };
}

/// Type-erased persistence vtable stored beside each extension in `Isolate`.
pub(crate) struct ExtVtable {
    pub(crate) type_name: fn() -> &'static str,
    pub(crate) tag: Option<&'static str>,
    pub(crate) blocks: bool,
    pub(crate) encode: fn(&dyn Any, &mut PersistEncoder),
    pub(crate) diff: fn(&dyn Any, &dyn Any, &mut PersistDiff),
}

pub(crate) fn vtable_of<T: PersistExt>() -> &'static ExtVtable {
    const {
        &ExtVtable {
            type_name: std::any::type_name::<T>,
            tag: T::PERSIST_TAG,
            blocks: T::BLOCKS_SNAPSHOT,
            encode: |a, enc| {
                let v = a.downcast_ref::<T>().expect("robigo: ExtVtable encode type mismatch");
                v.encode_ext(enc);
            },
            diff: |a, b, cmp| {
                let va = a.downcast_ref::<T>().expect("robigo: ExtVtable diff type mismatch");
                va.diff_ext(b, cmp);
            },
        }
    }
}

/// Why [`Cx::snapshot_image`] refused to snapshot this isolate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Heap image refusal (moving GC, unknown extptr/weakref, pending freeze, etc.).
    Heap(Refusal),
    /// An isolate field or runtime invariant was not quiescent at the boundary.
    NotQuiescent(&'static str),
    /// An extension marked `BLOCKS_SNAPSHOT = true` is installed.
    BlockingExtension(&'static str),
    /// The isolate is permanently [`crate::IsolateHealth::Poisoned`] and must
    /// be disposed of rather than retried or snapshotted.
    Poisoned(&'static str),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SnapshotError::Heap(r) => write!(f, "heap image refused: {r}"),
            SnapshotError::NotQuiescent(why) => write!(f, "isolate not quiescent at boundary: {why}"),
            SnapshotError::BlockingExtension(ty) => write!(f, "blocking extension installed: {ty}"),
            SnapshotError::Poisoned(why) => write!(f, "isolate is poisoned: {why}"),
        }
    }
}

/// Stack-allocated context passed through `PersistEncoder::context()` during
/// isolate encoding so `SymCells` can resolve `SymId -> Sexp` and `Globals`
/// can exclude rebuilt-on-load global slots (e.g. `rdynload`'s `symbol_eptrs`).
pub(crate) struct EncodeCtx<'a> {
    pub(crate) sym_by_id: Vec<Sexp>,
    pub(crate) exclude_globals: &'a [u32],
}

/// Stack-allocated context passed through `PersistDiff::contexts()` during
/// isolate diffing so `SymCells` can map symbol ids to names across two cores
/// and `Globals` can skip rebuilt-on-load global slots.
pub(crate) struct DiffCtx<'a> {
    pub(crate) sym_by_id: Vec<Sexp>,
    pub(crate) exclude_globals: &'a [u32],
}

pub(crate) fn build_sym_by_id(core: &Core) -> Vec<Sexp> {
    let mut max_id = 1usize;
    for s in core.symbols() {
        // SAFETY: `core.symbols()` yields live immortal symbols.
        let id = unsafe { s.sym_id() as usize };
        if id > max_id {
            max_id = id;
        }
    }
    let mut table = vec![Sexp::NULL; max_id + 1];
    // Pre-allocated shared symbols not in the symbol arena: id 0 = R_UnboundValue,
    // id 1 = R_MissingArg (`robigo-heap/src/shared.rs`).
    table[0] = core.unbound();
    table[1] = core.missing_arg();
    for s in core.symbols() {
        // SAFETY: live immortal symbol.
        let id = unsafe { s.sym_id() as usize };
        table[id] = s;
    }
    table
}

/// `#[persist(with = "crate::persist::core_field")]` for `Isolate::core`.
pub(crate) mod core_field {
    use super::*;

    pub(crate) fn encode(_field: &UnsafeCell<Box<Core>>, _enc: &mut PersistEncoder) {}

    pub(crate) fn decode(dec: &mut PersistDecoder<'_>) -> Result<UnsafeCell<Box<Core>>, PersistError> {
        Ok(UnsafeCell::new(dec.take_core()?))
    }

    pub(crate) fn diff(_a: &UnsafeCell<Box<Core>>, _b: &UnsafeCell<Box<Core>>, _cmp: &mut PersistDiff) {}
}

/// `#[persist(with = "crate::persist::roots_field")]` for `Isolate::roots`.
pub(crate) mod roots_field {
    use super::*;
    use crate::isolate::Roots;

    pub(crate) fn encode(field: &UnsafeCell<Roots>, enc: &mut PersistEncoder) {
        // SAFETY: called only during `snapshot_image` under `&mut Cx` with no
        // other live reference to `roots`.
        let r = unsafe { &*field.get() };
        r.persist_encode(enc);
    }

    pub(crate) fn decode(dec: &mut PersistDecoder<'_>) -> Result<UnsafeCell<Roots>, PersistError> {
        Ok(UnsafeCell::new(Roots::persist_decode(dec)?))
    }

    pub(crate) fn diff(a: &UnsafeCell<Roots>, b: &UnsafeCell<Roots>, cmp: &mut PersistDiff) {
        // SAFETY: called only during `diff_isolates` with no mutable borrow on
        // either isolate's `roots`.
        let (ra, rb) = unsafe { (&*a.get(), &*b.get()) };
        ra.persist_diff(rb, cmp);
    }
}

/// Placeholder `HeapId` used while decoding `Isolate` before `OwnedIsolate::from_image`
/// fills `iso.heap` from the loaded `Core::id()`.
pub(crate) fn placeholder_heap_id() -> HeapId {
    // SAFETY: immediately overwritten by `core.id()` before the isolate is
    // returned from `OwnedIsolate::from_image`.
    unsafe { std::mem::zeroed() }
}

/// Decoded extension payloads from a loaded start image, claimed by each
/// runtime layer (`robigo-rtcore`, `robigo-rtbuiltins`, `robigo-rt`,
/// `robigo-rtapi`) in turn.
pub struct RestoredExts {
    payloads: HashMap<String, Vec<u8>>,
    roots: Vec<Sexp>,
    iso: NonNull<Isolate>,
}

impl RestoredExts {
    /// Decode and remove the persisted extension stored under `tag`, if it was
    /// present in the image. Every `Global` decoded inside `T` is automatically
    /// bound to the restored isolate.
    pub fn take<T: Persist>(&mut self, tag: &str) -> Result<Option<T>, PersistError> {
        let Some(bytes) = self.payloads.remove(tag) else {
            return Ok(None);
        };
        // SAFETY: `self.roots` are the relocated live Sexps of `self.iso`'s heap.
        let mut dec = unsafe { PersistDecoder::new(&bytes, &self.roots) };
        dec.set_context(self.iso.as_ptr() as usize);
        let val = T::persist_decode(&mut dec)?;
        dec.finish()?;
        Ok(Some(val))
    }

    /// Decode and remove the persisted extension stored under `T::PERSIST_TAG`,
    /// deriving the tag directly from `T` so encode and decode tags cannot drift.
    pub fn take_tagged<T: Persist + PersistExt>(&mut self) -> Result<Option<T>, PersistError> {
        let tag = T::PERSIST_TAG.ok_or(PersistError::Invalid("take_tagged called on non-persisted extension"))?;
        self.take::<T>(tag)
    }

    /// Decode an arbitrary `Persist` blob using this image's relocated `Sexp`
    /// root table and bound `Isolate` pointer (used by `robigo-rtapi` to decode
    /// the extra start-image header payload such as `DllSnapshot`).
    pub fn decode_extra<T: Persist>(&self, bytes: &[u8]) -> Result<T, PersistError> {
        // SAFETY: `self.roots` are live Sexps of `self.iso`'s heap.
        let mut dec = unsafe { PersistDecoder::new(bytes, &self.roots) };
        dec.set_context(self.iso.as_ptr() as usize);
        let val = T::persist_decode(&mut dec)?;
        dec.finish()?;
        Ok(val)
    }

    /// Verify that no unknown or unclaimed extension payload remains.
    pub fn finish(self) -> Result<(), PersistError> {
        if self.payloads.is_empty() { Ok(()) } else { Err(PersistError::Invalid("unclaimed persisted extension")) }
    }
}

/// Root-slice wrapper implementing `Trace` so `PersistEncoder`'s collected
/// `Vec<Sexp>` can be passed directly to `Core::write_image_with_rebuilt`.
struct RootVec(Vec<Sexp>);

impl Trace for RootVec {
    fn trace<V: robigo_heap::Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in &mut self.0 {
            v.edge(x);
        }
    }
}

/// Split the top-level authenticated metadata blob embedded in a start image's
/// `tables` section into `(embedder_header, isolate_payload)`.
///
/// The embedder's `accept_meta` callback can inspect `embedder_header` (for
/// example, the `StartInputs` manifest) BEFORE `robigo-heap` maps the body.
pub fn split_image_meta(meta: &[u8]) -> Result<(&[u8], &[u8]), PersistError> {
    if meta.len() < 12 {
        return Err(PersistError::Truncated);
    }
    let ver = u32::from_le_bytes(meta[0..4].try_into().unwrap());
    if ver != ISOLATE_PERSIST_VERSION {
        return Err(PersistError::InvalidTag { what: "isolate persist version", got: ver });
    }
    let hdr_len = u64::from_le_bytes(meta[4..12].try_into().unwrap()) as usize;
    let end = 12usize.checked_add(hdr_len).ok_or(PersistError::LengthOverflow)?;
    if end > meta.len() {
        return Err(PersistError::Truncated);
    }
    Ok((&meta[12..end], &meta[end..]))
}

impl Cx {
    /// The slot index of `g` in this isolate's `Globals` table (for passing
    /// rebuilt-on-load globals such as `rdynload::Dlls::symbol_eptrs` to
    /// `exclude_globals`).
    pub fn global_index(&self, g: &Global) -> u32 {
        g.index_checked(self)
    }

    /// Snapshot this isolate's heap, `Isolate`/`Roots` state, all persisted
    /// `Cx::ext` extensions, and an optional caller-provided `encode_extra`
    /// callback (encoded with access to the same `PersistEncoder` so it may
    /// include relocated `Sexp` handles, e.g. `rdynload`'s rebuilt external
    /// pointer table) together with an opaque `header` byte slice (e.g.
    /// `StartInputs` manifest, inspectable before mmap via [`split_image_meta`]).
    #[cold]
    #[inline(never)]
    pub fn snapshot_image(
        &mut self,
        spec: &Spec,
        admit: &RebuiltAdmit,
        exclude_globals: &[u32],
        header: &[u8],
        encode_extra: impl FnOnce(&Cx, &mut PersistEncoder),
    ) -> Result<Vec<u8>, SnapshotError> {
        // 1. Check health and quiescence invariants before encoding anything.
        if self.is_poisoned() {
            return Err(SnapshotError::Poisoned(self.poison_reason().unwrap_or("isolate poisoned")));
        }
        let iso = self.iso();
        if !iso.stack().is_empty() {
            return Err(SnapshotError::NotQuiescent("value stack is non-empty"));
        }
        if iso.exit_count() != 0 {
            return Err(SnapshotError::NotQuiescent("pending exits are non-empty"));
        }
        if !iso.contexts().is_at_toplevel() {
            return Err(SnapshotError::NotQuiescent("active R context above top level"));
        }
        if self.pp_top() != 0 {
            return Err(SnapshotError::NotQuiescent("C protect stack (R_PPStackTop) is non-empty"));
        }
        if !iso.envs().is_quiescent() {
            return Err(SnapshotError::NotQuiescent("pending promise forces or active call residues"));
        }
        if !iso.traced_syms.borrow().is_empty() {
            return Err(SnapshotError::NotQuiescent("tracemem marks active on symbols"));
        }
        if iso.icu_collator.borrow().is_some() {
            return Err(SnapshotError::NotQuiescent("custom ICU collator active"));
        }
        if iso.time_limits_configured.get() {
            return Err(SnapshotError::NotQuiescent("time limits configured"));
        }
        if iso.out_sink.get().is_some() || iso.err_sink.get().is_some() {
            return Err(SnapshotError::NotQuiescent("active output/message sink"));
        }
        // Check extensions for any BLOCKS_SNAPSHOT entry.
        // SAFETY: `&mut Cx` guarantees no other borrow of `ext` / `ext_meta`.
        let ext_metas = unsafe { &*iso.ext_meta.get() };
        for vt in ext_metas {
            if vt.blocks {
                return Err(SnapshotError::BlockingExtension((vt.type_name)()));
            }
        }

        // 2. Encode Isolate + persisted extensions + caller's extra payload
        //    into one flat root vector so every Sexp index maps directly into
        //    `Loaded::roots` with zero re-indexing.
        // SAFETY: single read of Core.
        let sym_by_id = build_sym_by_id(unsafe { iso.core() });
        let ctx = EncodeCtx { sym_by_id, exclude_globals };

        let mut body_enc = PersistEncoder::with_context(&ctx as *const EncodeCtx as usize);
        // 1. Isolate + Roots
        iso.persist_encode(&mut body_enc);
        let iso_end = body_enc.bytes().len();

        // 2. Persisted extensions
        // SAFETY: `&mut Cx` guarantees exclusive access to `ext` and `ext_meta`.
        let (exts, ext_metas) = unsafe { (&*iso.ext.get(), &*iso.ext_meta.get()) };
        let mut ext_spans: Vec<(&'static str, usize, usize)> = Vec::new();
        for (ext_box, vt) in exts.iter().zip(ext_metas.iter()) {
            let Some(tag) = vt.tag else { continue };
            let start = body_enc.bytes().len();
            (vt.encode)(ext_box.as_ref(), &mut body_enc);
            let end = body_enc.bytes().len();
            ext_spans.push((tag, start, end));
        }

        // 3. Caller's extra persisted payload (e.g. `DllSnapshot` + `tcache` slots)
        let extra_start = body_enc.bytes().len();
        encode_extra(self, &mut body_enc);
        let extra_end = body_enc.bytes().len();

        let (raw_bytes, roots) = body_enc.into_parts();

        // Assemble final `meta`:
        //   [version: u32][header_len: u64][header bytes]
        //   [iso_len: u64][iso bytes]
        //   [ext_count: u64] { [tag_len: u64][tag][payload_len: u64][payload] }*
        //   [extra_len: u64][extra bytes]
        let mut meta = Vec::with_capacity(12 + header.len() + raw_bytes.len() + 64 + ext_spans.len() * 32);
        meta.extend_from_slice(&ISOLATE_PERSIST_VERSION.to_le_bytes());
        meta.extend_from_slice(&(header.len() as u64).to_le_bytes());
        meta.extend_from_slice(header);

        let push_slice = |out: &mut Vec<u8>, s: &[u8]| {
            out.extend_from_slice(&(s.len() as u64).to_le_bytes());
            out.extend_from_slice(s);
        };
        push_slice(&mut meta, &raw_bytes[..iso_end]);
        meta.extend_from_slice(&(ext_spans.len() as u64).to_le_bytes());
        for (tag, s, e) in ext_spans {
            push_slice(&mut meta, tag.as_bytes());
            push_slice(&mut meta, &raw_bytes[s..e]);
        }
        push_slice(&mut meta, &raw_bytes[extra_start..extra_end]);

        let mut root_vec = RootVec(roots);
        // SAFETY: outside a collection; every Sexp in `root_vec` is null or
        // live in this isolate's heap (or shared).
        unsafe { iso.core().write_image_with_rebuilt(&mut root_vec, spec, admit, &meta) }.map_err(SnapshotError::Heap)
    }
}

impl OwnedIsolate {
    /// Reconstruct an isolate from a loaded heap image ([`Loaded`]), returning
    /// `(isolate, extra_bytes, restored_exts)`.
    ///
    /// Layers (`robigo-rt` first so `RtState` stays at `Isolate::ext_index[0]`,
    /// then `robigo-rtcore::altrep`, `robigo-rtbuiltins`, and `robigo-rtapi`)
    /// claim their extensions from `restored_exts`, decode `extra_bytes` via
    /// `restored_exts.decode_extra`, rebuild per-process state, and call
    /// `restored_exts.finish()`.
    ///
    /// # Safety
    /// `loaded` must come from [`robigo_heap::image::load`] or `load_bytes`
    /// of an image written by [`Cx::snapshot_image`] of this build.
    #[cold]
    #[inline(never)]
    pub unsafe fn from_image(
        loaded: Loaded,
        opts: Options,
    ) -> Result<(OwnedIsolate, Vec<u8>, RestoredExts), PersistError> {
        let (_header, payload) = split_image_meta(&loaded.meta)?;
        let mut pos = 0usize;
        let read_slice = |p: &mut usize| -> Result<&[u8], PersistError> {
            let end_len = p.checked_add(8).ok_or(PersistError::LengthOverflow)?;
            if end_len > payload.len() {
                return Err(PersistError::Truncated);
            }
            let n = u64::from_le_bytes(payload[*p..end_len].try_into().unwrap()) as usize;
            let end = end_len.checked_add(n).ok_or(PersistError::LengthOverflow)?;
            if end > payload.len() {
                return Err(PersistError::Truncated);
            }
            *p = end;
            Ok(&payload[end_len..end])
        };

        let iso_bytes = read_slice(&mut pos)?;
        let ext_count_end = pos.checked_add(8).ok_or(PersistError::LengthOverflow)?;
        if ext_count_end > payload.len() {
            return Err(PersistError::Truncated);
        }
        let ext_count = u64::from_le_bytes(payload[pos..ext_count_end].try_into().unwrap()) as usize;
        pos = ext_count_end;
        if ext_count > 1024 {
            return Err(PersistError::LengthOverflow);
        }
        let mut ext_payloads = HashMap::with_capacity(ext_count);
        for _ in 0..ext_count {
            let tag = std::str::from_utf8(read_slice(&mut pos)?).map_err(|_| PersistError::InvalidUtf8)?;
            let data = read_slice(&mut pos)?;
            if ext_payloads.insert(tag.to_string(), data.to_vec()).is_some() {
                return Err(PersistError::Invalid("duplicate persisted extension tag"));
            }
        }
        let extra_bytes = read_slice(&mut pos)?.to_vec();
        if pos != payload.len() {
            return Err(PersistError::TrailingBytes);
        }

        // Decode `Isolate` + `Roots` (taking `loaded.core`).
        // SAFETY: `loaded.roots` are live Sexps of `loaded.core`.
        let mut dec = unsafe { PersistDecoder::new(iso_bytes, &loaded.roots) }.with_core(loaded.core);
        let iso = Isolate::persist_decode(&mut dec)?;
        dec.finish()?;

        // Finalize per-process isolate wiring (heap id, C globals, poll word,
        // C stack bounds, Registration, adopt_home).
        let mut owned = OwnedIsolate::finish_from_decoded(iso, opts);

        let restored = RestoredExts { payloads: ext_payloads, roots: loaded.roots, iso: owned.cx().iso_ptr() };

        Ok((owned, extra_bytes, restored))
    }
}

/// Compare two live isolates field-by-field (`Persist::persist_diff` over
/// `Isolate`, `Roots`, and every persisted `Cx::ext` extension) and then
/// compare their reachable heap graphs structurally from all collected `Sexp`
/// root pairs (`ROBIGO_START_IMAGE=verify`).
///
/// Returns `None` when both states and reachable heap graphs match, or
/// `Some(msg)` naming the first differing path.
#[cold]
#[inline(never)]
pub fn diff_isolates(
    a: &Cx,
    b: &Cx,
    exclude_globals_a: &[u32],
    exclude_globals_b: &[u32],
    extptr_eq: &dyn Fn(Sexp, Sexp) -> bool,
) -> Option<String> {
    let iso_a = a.iso();
    let iso_b = b.iso();
    // SAFETY: single read of each isolate's Core.
    let (core_a, core_b) = unsafe { (iso_a.core(), iso_b.core()) };
    let ctx_a = DiffCtx { sym_by_id: build_sym_by_id(core_a), exclude_globals: exclude_globals_a };
    let ctx_b = DiffCtx { sym_by_id: build_sym_by_id(core_b), exclude_globals: exclude_globals_b };

    let mut cmp = PersistDiff::new("isolate");
    cmp.set_contexts(&ctx_a as *const DiffCtx as usize, &ctx_b as *const DiffCtx as usize);

    // 1. Field-by-field diff of Isolate + Roots.
    iso_a.persist_diff(iso_b, &mut cmp);
    if let Some(diff) = cmp.first_diff() {
        return Some(diff.to_string());
    }

    // 2. Field-by-field diff of every persisted extension installed on both.
    // SAFETY: shared reads of ext/ext_meta while no `set_ext` runs.
    let (exts_a, metas_a, exts_b, metas_b) =
        unsafe { (&*iso_a.ext.get(), &*iso_a.ext_meta.get(), &*iso_b.ext.get(), &*iso_b.ext_meta.get()) };
    let mut map_a: HashMap<&'static str, (&dyn Any, &'static ExtVtable)> = HashMap::new();
    for (e, m) in exts_a.iter().zip(metas_a.iter()) {
        if let Some(tag) = m.tag {
            map_a.insert(tag, (e.as_ref(), *m));
        }
    }
    let mut map_b: HashMap<&'static str, (&dyn Any, &'static ExtVtable)> = HashMap::new();
    for (e, m) in exts_b.iter().zip(metas_b.iter()) {
        if let Some(tag) = m.tag {
            map_b.insert(tag, (e.as_ref(), *m));
        }
    }
    let mut all_tags: Vec<&'static str> = map_a.keys().chain(map_b.keys()).copied().collect();
    all_tags.sort_unstable();
    all_tags.dedup();
    for tag in all_tags {
        match (map_a.get(tag), map_b.get(tag)) {
            (Some(&(ea, vt)), Some(&(eb, _))) => {
                cmp.push_field("ext");
                cmp.push_field(tag);
                (vt.diff)(ea, eb, &mut cmp);
                cmp.pop();
                cmp.pop();
                if let Some(diff) = cmp.first_diff() {
                    return Some(diff.to_string());
                }
            }
            (Some(_), None) => return Some(format!("isolate.ext.{tag}: present in left, missing in right")),
            (None, Some(_)) => return Some(format!("isolate.ext.{tag}: missing in left, present in right")),
            (None, None) => {}
        }
    }

    // 3. Structural heap graph comparison from all collected Sexp pairs.
    // SAFETY: both cores are outside collections and all Sexp pairs came from
    // live fields of `iso_a` and `iso_b`.
    unsafe { robigo_heap::image::diff_graphs(core_a, core_b, cmp.sexp_pairs(), extptr_eq) }
}
