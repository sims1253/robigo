//! Owned-or-mapped `Sexp` buffers for tables that a heap image keeps in its
//! body (`CharTable`, `SymTable`, `Core::frozen`, `Core::printnames`):
//!
//! - On a normal heap, they own heap-allocated memory (`Box<[Sexp]>` /
//!   `Vec<Sexp>`).
//! - On a heap loaded from an image, they point directly at their slice in
//!   the image's mapping (`Mapping`), with zero copy on load and zero branch
//!   overhead on the hot lookup paths (`as_slice` / `Deref<[Sexp]>`).
//! - Mutations in place write through the mapping's private copy-on-write
//!   pages; growth or rebuild replaces the backing with an owned allocation
//!   and drops the mapped handle without freeing the mapping.
//!
//! Lifetime invariant: every mapped buffer's backing `Mapping` outlives the
//! buffer (`Core::image` is `Core`'s last field, dropped after every table;
//! the process arena's table lives in the mapping's `keep` prefix, which is
//! never unmapped).

use crate::Sexp;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// Fixed-length mutable slice of `Sexp`s: either an owned `Box<[Sexp]>` or a
/// mapped slice of an image's body.
pub(crate) struct SexpSlice {
    ptr: NonNull<Sexp>,
    len: usize,
    /// True when `ptr..ptr+len` is an owned `Box<[Sexp]>` (freed on drop);
    /// false when empty or backed by a heap image's mapping.
    owned: bool,
}

impl SexpSlice {
    /// An empty slice (no allocation).
    pub(crate) const fn empty() -> Self {
        SexpSlice { ptr: NonNull::dangling(), len: 0, owned: false }
    }

    /// An owned slice of `len` `Sexp::NULL` entries.
    pub(crate) fn zeroed(len: usize) -> Self {
        if len == 0 {
            return Self::empty();
        }
        let boxed: Box<[Sexp]> = vec![Sexp::NULL; len].into_boxed_slice();
        let raw = Box::into_raw(boxed) as *mut Sexp;
        // SAFETY: `Box::into_raw` is always non-null.
        SexpSlice { ptr: unsafe { NonNull::new_unchecked(raw) }, len, owned: true }
    }

    /// A slice backed by a heap image's mapping (not freed on drop).
    ///
    /// # Safety
    /// `ptr..ptr+len` must be valid for reads and writes of `Sexp` for the
    /// entire lifetime of this `SexpSlice`, aligned to `align_of::<Sexp>()`,
    /// and unaliased with any other mutable access while this `SexpSlice` is
    /// used.
    pub(crate) unsafe fn from_mapped(ptr: NonNull<Sexp>, len: usize) -> Self {
        if len == 0 { Self::empty() } else { SexpSlice { ptr, len, owned: false } }
    }

    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &[Sexp] {
        // SAFETY: `ptr..ptr+len` is valid for reads (`zeroed` or
        // `from_mapped`'s contract; `len == 0` uses a dangling aligned ptr).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline(always)]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [Sexp] {
        // SAFETY: `ptr..ptr+len` is valid for writes and uniquely borrowed
        // through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Deref for SexpSlice {
    type Target = [Sexp];
    #[inline(always)]
    fn deref(&self) -> &[Sexp] {
        self.as_slice()
    }
}

impl DerefMut for SexpSlice {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Sexp] {
        self.as_mut_slice()
    }
}

impl Drop for SexpSlice {
    fn drop(&mut self) {
        if self.owned {
            let raw = std::ptr::slice_from_raw_parts_mut(self.ptr.as_ptr(), self.len);
            // SAFETY: allocated by `SexpSlice::zeroed` via `Box::into_raw`.
            unsafe { drop(Box::from_raw(raw)) };
        }
    }
}

/// Growable mutable buffer of `Sexp`s: either an owned `Vec<Sexp>` (`cap >=
/// len`, freed on drop when `cap > 0`) or a mapped slice of an image's body
/// (`cap == 0 && len > 0`, not freed on drop, copied into an owned `Vec` on
/// growth).
pub(crate) struct SexpBuf {
    ptr: NonNull<Sexp>,
    len: usize,
    cap: usize,
}

impl SexpBuf {
    /// An empty buffer (no allocation).
    pub(crate) const fn new() -> Self {
        SexpBuf { ptr: NonNull::dangling(), len: 0, cap: 0 }
    }

    /// Take ownership of `v`.
    pub(crate) fn from_vec(v: Vec<Sexp>) -> Self {
        let mut v = ManuallyDrop::new(v);
        let (ptr, len, cap) = (v.as_mut_ptr(), v.len(), v.capacity());
        // SAFETY: `Vec::as_mut_ptr` is always non-null.
        SexpBuf { ptr: unsafe { NonNull::new_unchecked(ptr) }, len, cap }
    }

    /// A buffer backed by a heap image's mapping (not freed on drop).
    ///
    /// # Safety
    /// `ptr..ptr+len` must be valid for reads and writes of `Sexp` for the
    /// entire lifetime of this `SexpBuf`, aligned to `align_of::<Sexp>()`,
    /// and unaliased with any other mutable access while this `SexpBuf` is
    /// used.
    pub(crate) unsafe fn from_mapped(ptr: NonNull<Sexp>, len: usize) -> Self {
        if len == 0 { Self::new() } else { SexpBuf { ptr, len, cap: 0 } }
    }

    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &[Sexp] {
        // SAFETY: `ptr..ptr+len` is valid for reads (`from_vec`, `new`, or
        // `from_mapped`'s contract).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline(always)]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [Sexp] {
        // SAFETY: `ptr..ptr+len` is valid for writes and uniquely borrowed
        // through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// Move this buffer's contents into an owned `Vec<Sexp>` with room for
    /// at least `extra` more elements, leaving `self` empty.
    fn take_as_vec(&mut self, extra: usize) -> Vec<Sexp> {
        let old = std::mem::take(self);
        if old.cap > 0 {
            let old = ManuallyDrop::new(old);
            // SAFETY: owned `Vec<Sexp>` parts (`cap > 0`).
            let mut v = unsafe { Vec::from_raw_parts(old.ptr.as_ptr(), old.len, old.cap) };
            v.reserve(extra);
            v
        } else {
            let mut v = Vec::with_capacity(old.len.saturating_add(extra));
            v.extend_from_slice(old.as_slice());
            v
        }
    }

    pub(crate) fn resize(&mut self, new_len: usize, val: Sexp) {
        if new_len <= self.len {
            self.len = new_len;
            return;
        }
        if new_len <= self.cap {
            debug_assert!(self.cap > 0, "robigo: a mapped SexpBuf has no owned capacity");
            // SAFETY: `self.len < new_len <= self.cap` implies owned buffer
            // with initialized room up to `self.cap`.
            unsafe {
                for i in self.len..new_len {
                    self.ptr.as_ptr().add(i).write(val);
                }
            }
            self.len = new_len;
            return;
        }
        let mut v = self.take_as_vec(new_len - self.len);
        v.resize(new_len, val);
        *self = Self::from_vec(v);
    }

    pub(crate) fn retain(&mut self, mut f: impl FnMut(&Sexp) -> bool) {
        let s = self.as_mut_slice();
        let mut w = 0;
        for r in 0..s.len() {
            if f(&s[r]) {
                if w != r {
                    s[w] = s[r];
                }
                w += 1;
            }
        }
        self.len = w;
    }

    pub(crate) fn extend(&mut self, iter: impl IntoIterator<Item = Sexp>) {
        let iter = iter.into_iter();
        let (lo, _) = iter.size_hint();
        let mut v = self.take_as_vec(lo);
        v.extend(iter);
        *self = Self::from_vec(v);
    }
}

impl Default for SexpBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Vec<Sexp>> for SexpBuf {
    fn from(v: Vec<Sexp>) -> Self {
        Self::from_vec(v)
    }
}

impl Deref for SexpBuf {
    type Target = [Sexp];
    #[inline(always)]
    fn deref(&self) -> &[Sexp] {
        self.as_slice()
    }
}

impl DerefMut for SexpBuf {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Sexp] {
        self.as_mut_slice()
    }
}

impl Drop for SexpBuf {
    fn drop(&mut self) {
        if self.cap > 0 {
            // SAFETY: owned `Vec<Sexp>` parts (`cap > 0`).
            unsafe { drop(Vec::from_raw_parts(self.ptr.as_ptr(), self.len, self.cap)) };
        }
    }
}

pub(crate) struct SexpBufIntoIter {
    buf: SexpBuf,
    at: usize,
}

impl Iterator for SexpBufIntoIter {
    type Item = Sexp;
    #[inline]
    fn next(&mut self) -> Option<Sexp> {
        let x = *self.buf.as_slice().get(self.at)?;
        self.at += 1;
        Some(x)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.buf.len - self.at;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for SexpBufIntoIter {}

impl DoubleEndedIterator for SexpBufIntoIter {
    #[inline]
    fn next_back(&mut self) -> Option<Sexp> {
        if self.at >= self.buf.len {
            return None;
        }
        self.buf.len -= 1;
        // SAFETY: `self.at <= self.buf.len < old_len`, inside the live buffer.
        Some(unsafe { *self.buf.ptr.as_ptr().add(self.buf.len) })
    }
}

impl IntoIterator for SexpBuf {
    type Item = Sexp;
    type IntoIter = SexpBufIntoIter;
    fn into_iter(self) -> Self::IntoIter {
        SexpBufIntoIter { buf: self, at: 0 }
    }
}

impl<'a> IntoIterator for &'a SexpBuf {
    type Item = &'a Sexp;
    type IntoIter = std::slice::Iter<'a, Sexp>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(n: usize) -> Sexp {
        // SAFETY: tests compare `Sexp` values without dereferencing.
        unsafe { Sexp::from_ptr(std::ptr::without_provenance_mut(n * 16)) }
    }

    #[test]
    fn sexp_slice_owned_and_mapped() {
        let empty = SexpSlice::empty();
        assert!(empty.is_empty());

        let mut owned = SexpSlice::zeroed(4);
        assert_eq!(owned.len(), 4);
        assert!(owned.iter().all(|s| s.is_null()));
        owned[2] = fake(2);
        assert_eq!(owned[2], fake(2));
        drop(owned);

        let mut backing = [fake(1), fake(2), fake(3)];
        // SAFETY: `backing` outlives `mapped`.
        let mut mapped = unsafe { SexpSlice::from_mapped(NonNull::new(backing.as_mut_ptr()).unwrap(), backing.len()) };
        assert_eq!(&*mapped, &[fake(1), fake(2), fake(3)]);
        mapped[1] = fake(9);
        drop(mapped);
        assert_eq!(backing[1], fake(9));
    }

    #[test]
    fn sexp_buf_mapped_grows_and_retains() {
        let mut backing = [fake(1), fake(2), fake(3), fake(4)];
        // SAFETY: `backing` outlives `buf`.
        let mut buf = unsafe { SexpBuf::from_mapped(NonNull::new(backing.as_mut_ptr()).unwrap(), backing.len()) };
        buf.retain(|s| *s != fake(2));
        assert_eq!(&*buf, &[fake(1), fake(3), fake(4)]);
        // growing copies into an owned Vec without freeing `backing`
        buf.extend([fake(5)]);
        assert_eq!(&*buf, &[fake(1), fake(3), fake(4), fake(5)]);
        buf.resize(6, Sexp::NULL);
        assert_eq!(buf.len(), 6);
        assert!(buf[4].is_null() && buf[5].is_null());
        buf.extend([fake(7)]);
        assert_eq!(buf.len(), 7);
        assert_eq!(buf[6], fake(7));
        let collected: Vec<Sexp> = buf.into_iter().collect();
        assert_eq!(collected.len(), 7);
        // backing still intact and owned by this stack frame
        assert_eq!(backing[0], fake(1));
    }

    #[test]
    fn sexp_buf_mapped_retain_all_removed_then_extend() {
        let mut backing = [fake(1), fake(2)];
        // SAFETY: `backing` outlives `buf`.
        let mut buf = unsafe { SexpBuf::from_mapped(NonNull::new(backing.as_mut_ptr()).unwrap(), backing.len()) };
        buf.retain(|_| false);
        assert!(buf.is_empty());
        buf.extend([fake(10)]);
        assert_eq!(&*buf, &[fake(10)]);
    }

    #[test]
    fn sexp_buf_into_iter_is_exact_size_and_double_ended() {
        let owned = SexpBuf::from_vec(vec![fake(1), fake(2), fake(3), fake(4)]);
        let mut it = owned.into_iter();
        assert_eq!(it.len(), 4);
        assert_eq!(it.next(), Some(fake(1)));
        assert_eq!(it.next_back(), Some(fake(4)));
        assert_eq!(it.len(), 2);
        let rest: Vec<Sexp> = it.rev().collect();
        assert_eq!(rest, vec![fake(3), fake(2)]);

        let mut backing = [fake(10), fake(20), fake(30)];
        // SAFETY: `backing` outlives `mapped`.
        let mapped = unsafe { SexpBuf::from_mapped(NonNull::new(backing.as_mut_ptr()).unwrap(), backing.len()) };
        let rev: Vec<Sexp> = mapped.into_iter().rev().collect();
        assert_eq!(rev, vec![fake(30), fake(20), fake(10)]);
    }
}
