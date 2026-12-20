//! Persistence of non-heap isolate and runtime state for start images
//! (G6 stage 2: `docs/namespace-snapshot.md`, "The design").
//!
//! Every persisted type implements [`Persist`], either via
//! `#[derive(Persist)]` (which checks every field at compile time and
//! supports `#[persist(rebuild = "...")]`, `#[persist(skip = "...")]`, and
//! `#[persist(with = "...")]`) or via a manual implementation for primitive
//! and container types below.
//!
//! `Sexp` handles are encoded as indices into the writer's root vector
//! (`PersistEncoder::roots`), which is passed to `Core::write_image_with_rebuilt`
//! so `robigo-heap` writes and relocates every handle cleanly. On decode,
//! `PersistDecoder` reads back the relocated `Sexp` handles from
//! `Loaded::roots`.
//!
//! [`Persist::persist_diff`] compares two values field by field for
//! `ROBIGO_START_IMAGE=verify`, recording the first scalar mismatch path and
//! collecting paired `(path, a_sexp, b_sexp)` roots for structural heap graph
//! comparison (`crate::image::diff_graphs`).

use crate::{Core, Sexp};
use robigo_numerics::policy::NumericPolicy;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{BuildHasher, Hash};
use std::path::PathBuf;
use std::rc::Rc;

/// Why decoding a persisted payload failed (corrupt or mismatched image ->
/// treated as a cache miss).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistError {
    /// Unexpected end of persisted byte stream.
    Truncated,
    /// Trailing unconsumed bytes left in the persisted buffer.
    TrailingBytes,
    /// A root index referenced past the end of the loaded root vector.
    RootOutOfRange(u32),
    /// An invalid enum discriminant or tag value.
    InvalidTag { what: &'static str, got: u32 },
    /// Invalid UTF-8 in a persisted `String`.
    InvalidUtf8,
    /// A persisted count exceeded this target's `usize` or safety limit.
    LengthOverflow,
    /// Required decode context (e.g. isolate pointer or loaded `Core`) missing.
    MissingContext(&'static str),
    /// Custom validation failure during decode.
    Invalid(&'static str),
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PersistError::Truncated => write!(f, "persisted state truncated"),
            PersistError::TrailingBytes => write!(f, "trailing bytes in persisted state"),
            PersistError::RootOutOfRange(i) => write!(f, "persisted root index {i} out of range"),
            PersistError::InvalidTag { what, got } => write!(f, "invalid persisted tag {got} for {what}"),
            PersistError::InvalidUtf8 => write!(f, "invalid UTF-8 in persisted string"),
            PersistError::LengthOverflow => write!(f, "persisted length overflow"),
            PersistError::MissingContext(what) => write!(f, "missing decode context: {what}"),
            PersistError::Invalid(why) => write!(f, "invalid persisted state: {why}"),
        }
    }
}

impl std::error::Error for PersistError {}

/// Encoder for persisted isolate/extension state: collects raw little-endian
/// metadata bytes alongside the ordered list of `Sexp` roots to pass to
/// `Core::write_image_with_rebuilt`.
#[derive(Default)]
pub struct PersistEncoder {
    bytes: Vec<u8>,
    roots: Vec<Sexp>,
    /// Opaque embedder-defined context pointer (e.g. for `SymCells` to resolve
    /// `SymId -> Sexp` from the isolate's `Core`).
    context: usize,
}

impl PersistEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_context(context: usize) -> Self {
        Self { bytes: Vec::new(), roots: Vec::new(), context }
    }

    pub fn context(&self) -> usize {
        self.context
    }

    pub fn set_context(&mut self, context: usize) {
        self.context = context;
    }

    #[inline]
    pub fn write_bytes(&mut self, b: &[u8]) {
        self.bytes.extend_from_slice(b);
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.bytes.push(v);
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u128(&mut self, v: u128) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    #[inline]
    pub fn write_i8(&mut self, v: i8) {
        self.write_u8(v as u8);
    }

    #[inline]
    pub fn write_i16(&mut self, v: i16) {
        self.write_u16(v as u16);
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }

    #[inline]
    pub fn write_i128(&mut self, v: i128) {
        self.write_u128(v as u128);
    }

    #[inline]
    pub fn write_isize(&mut self, v: isize) {
        self.write_i64(v as i64);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.write_u32(v.to_bits());
    }

    #[inline]
    pub fn write_f64(&mut self, v: f64) {
        self.write_u64(v.to_bits());
    }

    /// Record `x` in the root vector and encode its index.
    ///
    /// # Safety
    /// `x` must be null or a live `Sexp` of the heap being snapshotted.
    #[inline]
    pub unsafe fn write_sexp(&mut self, x: Sexp) {
        let idx = u32::try_from(self.roots.len()).expect("robigo: too many persisted Sexp roots");
        self.roots.push(x);
        self.write_u32(idx);
    }

    /// Encode a length-prefixed byte slice.
    #[inline]
    pub fn write_byte_slice(&mut self, b: &[u8]) {
        self.write_usize(b.len());
        self.write_bytes(b);
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn roots(&self) -> &[Sexp] {
        &self.roots
    }

    pub fn into_parts(self) -> (Vec<u8>, Vec<Sexp>) {
        (self.bytes, self.roots)
    }
}

/// Decoder for persisted isolate/extension state.
pub struct PersistDecoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    roots: &'a [Sexp],
    /// Loaded heap core transferred into `Isolate::core` during decode.
    core: Option<Box<Core>>,
    /// Opaque embedder-defined context word (e.g. target `Isolate` pointer for
    /// rebinding `Global` handles during decode).
    context: usize,
}

impl<'a> PersistDecoder<'a> {
    /// Construct a decoder over `bytes` and relocated `roots`.
    ///
    /// # Safety
    /// Every `Sexp` in `roots` must be null or a live object in the loaded heap.
    pub unsafe fn new(bytes: &'a [u8], roots: &'a [Sexp]) -> Self {
        Self { bytes, pos: 0, roots, core: None, context: 0 }
    }

    pub fn with_core(mut self, core: Box<Core>) -> Self {
        self.core = Some(core);
        self
    }

    pub fn set_context(&mut self, context: usize) {
        self.context = context;
    }

    pub fn context(&self) -> usize {
        self.context
    }

    pub fn take_core(&mut self) -> Result<Box<Core>, PersistError> {
        self.core.take().ok_or(PersistError::MissingContext("Core"))
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub fn finish(&self) -> Result<(), PersistError> {
        if self.pos == self.bytes.len() { Ok(()) } else { Err(PersistError::TrailingBytes) }
    }

    #[inline]
    pub fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], PersistError> {
        let end = self.pos.checked_add(n).ok_or(PersistError::LengthOverflow)?;
        if end > self.bytes.len() {
            return Err(PersistError::Truncated);
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, PersistError> {
        Ok(self.read_bytes(1)?[0])
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, PersistError> {
        Ok(u16::from_le_bytes(self.read_bytes(2)?.try_into().unwrap()))
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, PersistError> {
        Ok(u32::from_le_bytes(self.read_bytes(4)?.try_into().unwrap()))
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, PersistError> {
        Ok(u64::from_le_bytes(self.read_bytes(8)?.try_into().unwrap()))
    }

    #[inline]
    pub fn read_u128(&mut self) -> Result<u128, PersistError> {
        Ok(u128::from_le_bytes(self.read_bytes(16)?.try_into().unwrap()))
    }

    #[inline]
    pub fn read_usize(&mut self) -> Result<usize, PersistError> {
        usize::try_from(self.read_u64()?).map_err(|_| PersistError::LengthOverflow)
    }

    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, PersistError> {
        Ok(self.read_u8()? as i8)
    }

    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, PersistError> {
        Ok(self.read_u16()? as i16)
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, PersistError> {
        Ok(self.read_u32()? as i32)
    }

    #[inline]
    pub fn read_i64(&mut self) -> Result<i64, PersistError> {
        Ok(self.read_u64()? as i64)
    }

    #[inline]
    pub fn read_i128(&mut self) -> Result<i128, PersistError> {
        Ok(self.read_u128()? as i128)
    }

    #[inline]
    pub fn read_isize(&mut self) -> Result<isize, PersistError> {
        isize::try_from(self.read_i64()?).map_err(|_| PersistError::LengthOverflow)
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, PersistError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(PersistError::InvalidTag { what: "bool", got: u32::from(other) }),
        }
    }

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, PersistError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64, PersistError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    #[inline]
    pub fn read_sexp(&mut self) -> Result<Sexp, PersistError> {
        let idx = self.read_u32()?;
        self.roots.get(idx as usize).copied().ok_or(PersistError::RootOutOfRange(idx))
    }

    #[inline]
    pub fn read_byte_vec(&mut self) -> Result<Vec<u8>, PersistError> {
        let len = self.read_usize()?;
        Ok(self.read_bytes(len)?.to_vec())
    }
}

/// Field-by-field comparator for `ROBIGO_START_IMAGE=verify`.
///
/// Records the first differing field path and collects paired `Sexp` roots
/// `(path, a, b)` for structural graph comparison across two isolates.
pub struct PersistDiff {
    path: Vec<String>,
    first_diff: Option<String>,
    sexp_pairs: Vec<(String, Sexp, Sexp)>,
    /// Opaque embedder contexts for isolates A and B (used by e.g. `SymCells`
    /// diffing to map symbol ids to names across both cores).
    context_a: usize,
    context_b: usize,
}

impl PersistDiff {
    pub fn new(root: &str) -> Self {
        Self { path: vec![root.to_string()], first_diff: None, sexp_pairs: Vec::new(), context_a: 0, context_b: 0 }
    }

    pub fn set_contexts(&mut self, a: usize, b: usize) {
        self.context_a = a;
        self.context_b = b;
    }

    pub fn contexts(&self) -> (usize, usize) {
        (self.context_a, self.context_b)
    }

    pub fn push_field(&mut self, name: &str) {
        self.path.push(name.to_string());
    }

    pub fn push_index(&mut self, idx: usize) {
        self.path.push(format!("[{idx}]"));
    }

    pub fn pop(&mut self) {
        self.path.pop();
    }

    pub fn current_path(&self) -> String {
        let mut out = String::new();
        for (i, seg) in self.path.iter().enumerate() {
            if i > 0 && !seg.starts_with('[') {
                out.push('.');
            }
            out.push_str(seg);
        }
        out
    }

    pub fn record_diff(&mut self, msg: impl Into<String>) {
        if self.first_diff.is_none() {
            self.first_diff = Some(format!("{}: {}", self.current_path(), msg.into()));
        }
    }

    pub fn has_diff(&self) -> bool {
        self.first_diff.is_some()
    }

    pub fn first_diff(&self) -> Option<&str> {
        self.first_diff.as_deref()
    }

    /// Record a pair of `Sexp` handles from isolate A and isolate B at the
    /// current field path for structural graph comparison.
    ///
    /// # Safety
    /// `a` must be null or live in isolate A's heap, and `b` must be null or
    /// live in isolate B's heap.
    pub unsafe fn push_sexp_pair(&mut self, a: Sexp, b: Sexp) {
        self.sexp_pairs.push((self.current_path(), a, b));
    }

    pub fn sexp_pairs(&self) -> &[(String, Sexp, Sexp)] {
        &self.sexp_pairs
    }
}

/// Persistable isolate/extension state (`#[derive(Persist)]`).
///
/// A field whose type does not implement `Persist` and is not marked with
/// `#[persist(rebuild = ...)]`, `#[persist(skip = "...")]`, or
/// `#[persist(with = "...")]` is a compile-time error:
///
/// ```compile_fail
/// use robigo_heap::Persist;
///
/// struct NotPersisted(*mut u8);
///
/// #[derive(Persist)]
/// struct BadState {
///     x: u32,
///     unaccounted: NotPersisted,
/// }
/// ```
///
/// A standalone `#[persist(reason = "...")]` without `rebuild`, `skip`, or
/// `with` is also rejected at compile time:
///
/// ```compile_fail
/// use robigo_heap::Persist;
///
/// #[derive(Persist)]
/// struct StandaloneReason {
///     #[persist(reason = "meant to rebuild")]
///     x: u32,
/// }
/// ```
///
/// Types with lifetime parameters are rejected up front:
///
/// ```compile_fail
/// use robigo_heap::Persist;
///
/// #[derive(Persist)]
/// struct Borrowed<'a> {
///     s: &'a str,
/// }
/// ```
pub trait Persist: Sized {
    fn persist_encode(&self, enc: &mut PersistEncoder);
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError>;
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff);
}

// ---- primitive and standard container impls -----------------------------

impl Persist for () {
    fn persist_encode(&self, _enc: &mut PersistEncoder) {}
    fn persist_decode(_dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(())
    }
    fn persist_diff(&self, _other: &Self, _cmp: &mut PersistDiff) {}
}

macro_rules! impl_scalar_persist {
    ($($ty:ty => $wr:ident, $rd:ident;)*) => {
        $(
            impl Persist for $ty {
                #[inline]
                fn persist_encode(&self, enc: &mut PersistEncoder) {
                    enc.$wr(*self);
                }
                #[inline]
                fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
                    dec.$rd()
                }
                #[inline]
                fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
                    if self != other {
                        cmp.record_diff(format!("left={self:?}, right={other:?}"));
                    }
                }
            }
        )*
    };
}

impl_scalar_persist! {
    bool => write_bool, read_bool;
    u8 => write_u8, read_u8;
    u16 => write_u16, read_u16;
    u32 => write_u32, read_u32;
    u64 => write_u64, read_u64;
    u128 => write_u128, read_u128;
    usize => write_usize, read_usize;
    i8 => write_i8, read_i8;
    i16 => write_i16, read_i16;
    i32 => write_i32, read_i32;
    i64 => write_i64, read_i64;
    i128 => write_i128, read_i128;
    isize => write_isize, read_isize;
}

impl Persist for f32 {
    #[inline]
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_f32(*self);
    }
    #[inline]
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        dec.read_f32()
    }
    #[inline]
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.to_bits() != other.to_bits() {
            cmp.record_diff(format!(
                "left={self:?} ({:#010x}), right={other:?} ({:#010x})",
                self.to_bits(),
                other.to_bits()
            ));
        }
    }
}

impl Persist for f64 {
    #[inline]
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_f64(*self);
    }
    #[inline]
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        dec.read_f64()
    }
    #[inline]
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.to_bits() != other.to_bits() {
            cmp.record_diff(format!(
                "left={self:?} ({:#018x}), right={other:?} ({:#018x})",
                self.to_bits(),
                other.to_bits()
            ));
        }
    }
}

impl Persist for char {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_u32(*self as u32);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let code = dec.read_u32()?;
        char::from_u32(code).ok_or(PersistError::InvalidTag { what: "char", got: code })
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self != other {
            cmp.record_diff(format!("left={self:?}, right={other:?}"));
        }
    }
}

impl Persist for NumericPolicy {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_u8(match self {
            NumericPolicy::Exact => 1,
            NumericPolicy::Fast => 2,
        });
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        match dec.read_u8()? {
            1 => Ok(NumericPolicy::Exact),
            2 => Ok(NumericPolicy::Fast),
            other => Err(PersistError::InvalidTag { what: "NumericPolicy", got: u32::from(other) }),
        }
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self != other {
            cmp.record_diff(format!("left={self:?}, right={other:?}"));
        }
    }
}

impl Persist for Sexp {
    #[inline]
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        // SAFETY: persisted structs only contain null or live Sexp handles of
        // the snapshotted isolate.
        unsafe { enc.write_sexp(*self) };
    }
    #[inline]
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        dec.read_sexp()
    }
    #[inline]
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        // SAFETY: diffing compares two live isolates whose Sexp fields are
        // null or live in their respective heaps.
        unsafe { cmp.push_sexp_pair(*self, *other) };
    }
}

impl Persist for String {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_byte_slice(self.as_bytes());
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let b = dec.read_byte_vec()?;
        String::from_utf8(b).map_err(|_| PersistError::InvalidUtf8)
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self != other {
            cmp.record_diff(format!("left={self:?}, right={other:?}"));
        }
    }
}

impl Persist for OsString {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            enc.write_byte_slice(self.as_bytes());
        }
        #[cfg(not(unix))]
        {
            enc.write_byte_slice(self.as_encoded_bytes());
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let b = dec.read_byte_vec()?;
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            Ok(OsString::from_vec(b))
        }
        #[cfg(not(unix))]
        {
            let s = String::from_utf8(b).map_err(|_| PersistError::InvalidUtf8)?;
            Ok(OsString::from(s))
        }
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self != other {
            cmp.record_diff(format!("left={self:?}, right={other:?}"));
        }
    }
}

impl Persist for PathBuf {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        self.as_os_str().to_os_string().persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(PathBuf::from(OsString::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self != other {
            cmp.record_diff(format!("left={self:?}, right={other:?}"));
        }
    }
}

impl<T: Persist> Persist for Option<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        match self {
            None => enc.write_u8(0),
            Some(v) => {
                enc.write_u8(1);
                v.persist_encode(enc);
            }
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        match dec.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::persist_decode(dec)?)),
            other => Err(PersistError::InvalidTag { what: "Option", got: u32::from(other) }),
        }
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        match (self, other) {
            (None, None) => {}
            (Some(a), Some(b)) => a.persist_diff(b, cmp),
            (Some(_), None) => cmp.record_diff("left=Some(..), right=None"),
            (None, Some(_)) => cmp.record_diff("left=None, right=Some(..)"),
        }
    }
}

impl<T: Persist> Persist for Vec<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_usize(self.len());
        for item in self {
            item.persist_encode(enc);
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let len = dec.read_usize()?;
        // Guard against absurd allocations on corrupt input: each item takes at
        // least 0 bytes (or for ZSTs, cap at remaining + 1? No, check sane cap).
        if len > 16_777_216 {
            return Err(PersistError::LengthOverflow);
        }
        let mut v = Vec::with_capacity(len.min(4096));
        for _ in 0..len {
            v.push(T::persist_decode(dec)?);
        }
        Ok(v)
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.len() != other.len() {
            cmp.record_diff(format!("len left={}, right={}", self.len(), other.len()));
            return;
        }
        for (i, (a, b)) in self.iter().zip(other.iter()).enumerate() {
            cmp.push_index(i);
            a.persist_diff(b, cmp);
            cmp.pop();
            if cmp.has_diff() {
                return;
            }
        }
    }
}

impl<T: Persist> Persist for Box<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        (**self).persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(Box::new(T::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        (**self).persist_diff(&**other, cmp);
    }
}

impl<T: Persist> Persist for Box<[T]> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        enc.write_usize(self.len());
        for item in self.iter() {
            item.persist_encode(enc);
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(Vec::<T>::persist_decode(dec)?.into_boxed_slice())
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.len() != other.len() {
            cmp.record_diff(format!("len left={}, right={}", self.len(), other.len()));
            return;
        }
        for (i, (a, b)) in self.iter().zip(other.iter()).enumerate() {
            cmp.push_index(i);
            a.persist_diff(b, cmp);
            cmp.pop();
            if cmp.has_diff() {
                return;
            }
        }
    }
}

impl<T: Persist> Persist for Rc<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        (**self).persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(Rc::new(T::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        (**self).persist_diff(&**other, cmp);
    }
}

impl<T: Persist, const N: usize> Persist for [T; N] {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        for item in self {
            item.persist_encode(enc);
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let mut out = Vec::with_capacity(N);
        for _ in 0..N {
            out.push(T::persist_decode(dec)?);
        }
        out.try_into().map_err(|_| PersistError::Invalid("array length mismatch"))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        for (i, (a, b)) in self.iter().zip(other.iter()).enumerate() {
            cmp.push_index(i);
            a.persist_diff(b, cmp);
            cmp.pop();
            if cmp.has_diff() {
                return;
            }
        }
    }
}

impl<A: Persist, B: Persist> Persist for (A, B) {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        self.0.persist_encode(enc);
        self.1.persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok((A::persist_decode(dec)?, B::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        cmp.push_field("0");
        self.0.persist_diff(&other.0, cmp);
        cmp.pop();
        cmp.push_field("1");
        self.1.persist_diff(&other.1, cmp);
        cmp.pop();
    }
}

impl<A: Persist, B: Persist, C: Persist> Persist for (A, B, C) {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        self.0.persist_encode(enc);
        self.1.persist_encode(enc);
        self.2.persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok((A::persist_decode(dec)?, B::persist_decode(dec)?, C::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        cmp.push_field("0");
        self.0.persist_diff(&other.0, cmp);
        cmp.pop();
        cmp.push_field("1");
        self.1.persist_diff(&other.1, cmp);
        cmp.pop();
        cmp.push_field("2");
        self.2.persist_diff(&other.2, cmp);
        cmp.pop();
    }
}

impl<T: Copy + Persist> Persist for Cell<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        self.get().persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(Cell::new(T::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        self.get().persist_diff(&other.get(), cmp);
    }
}

impl<T: Persist> Persist for RefCell<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        self.borrow().persist_encode(enc);
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        Ok(RefCell::new(T::persist_decode(dec)?))
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        self.borrow().persist_diff(&*other.borrow(), cmp);
    }
}

impl<T: Persist> Persist for OnceCell<T> {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        match self.get() {
            None => enc.write_u8(0),
            Some(v) => {
                enc.write_u8(1);
                v.persist_encode(enc);
            }
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        match dec.read_u8()? {
            0 => Ok(OnceCell::new()),
            1 => {
                let c = OnceCell::new();
                let _ = c.set(T::persist_decode(dec)?);
                Ok(c)
            }
            other => Err(PersistError::InvalidTag { what: "OnceCell", got: u32::from(other) }),
        }
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        match (self.get(), other.get()) {
            (None, None) => {}
            (Some(a), Some(b)) => a.persist_diff(b, cmp),
            (Some(_), None) => cmp.record_diff("left=Some(..), right=None"),
            (None, Some(_)) => cmp.record_diff("left=None, right=Some(..)"),
        }
    }
}

impl<K, V, S> Persist for HashMap<K, V, S>
where
    K: Persist + Eq + Hash + Ord + std::fmt::Debug,
    V: Persist,
    S: BuildHasher + Default,
{
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        let mut entries: Vec<(&K, &V)> = self.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        enc.write_usize(entries.len());
        for (k, v) in entries {
            k.persist_encode(enc);
            v.persist_encode(enc);
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let len = dec.read_usize()?;
        if len > 16_777_216 {
            return Err(PersistError::LengthOverflow);
        }
        let mut m = HashMap::with_capacity_and_hasher(len.min(4096), S::default());
        for _ in 0..len {
            let k = K::persist_decode(dec)?;
            let v = V::persist_decode(dec)?;
            m.insert(k, v);
        }
        Ok(m)
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.len() != other.len() {
            cmp.record_diff(format!("map len left={}, right={}", self.len(), other.len()));
            return;
        }
        let mut keys: Vec<&K> = self.keys().collect();
        keys.sort();
        for k in keys {
            match other.get(k) {
                Some(vb) => {
                    cmp.push_field(&format!("[{k:?}]"));
                    self[k].persist_diff(vb, cmp);
                    cmp.pop();
                    if cmp.has_diff() {
                        return;
                    }
                }
                None => {
                    cmp.record_diff(format!("missing key {k:?} in right"));
                    return;
                }
            }
        }
    }
}

impl<T, S> Persist for HashSet<T, S>
where
    T: Persist + Eq + Hash + Ord + std::fmt::Debug,
    S: BuildHasher + Default,
{
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        let mut items: Vec<&T> = self.iter().collect();
        items.sort();
        enc.write_usize(items.len());
        for item in items {
            item.persist_encode(enc);
        }
    }
    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let len = dec.read_usize()?;
        if len > 16_777_216 {
            return Err(PersistError::LengthOverflow);
        }
        let mut set = HashSet::with_capacity_and_hasher(len.min(4096), S::default());
        for _ in 0..len {
            set.insert(T::persist_decode(dec)?);
        }
        Ok(set)
    }
    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        if self.len() != other.len() {
            cmp.record_diff(format!("set len left={}, right={}", self.len(), other.len()));
            return;
        }
        let mut items: Vec<&T> = self.iter().collect();
        items.sort();
        for item in items {
            if !other.contains(item) {
                cmp.record_diff(format!("missing element {item:?} in right"));
                return;
            }
        }
    }
}
