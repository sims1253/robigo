//! Where an image's body lives once loaded: a private mapping of the file
//! (clean pages shared with every process that maps the same file), at the
//! image's link address when the range is free and elsewhere when it is
//! not; or, behind the same seam, a copy in allocated memory (Miri, which
//! has no `mmap`, and `load_bytes`). The mapping's system calls are
//! `crate::os`'s; WebAssembly has none (`Miss::NoMappedImages`).

use super::Miss;
use crate::heap::BLOCK;

/// The body's memory.
pub(crate) struct Mapping {
    base: *mut u8,
    len: usize,
    how: How,
    /// Bytes from `base` that hold process objects the process took over
    /// (the shared constants, adopted symbols): they stay until the process
    /// ends, so a dropped heap gives back only what follows.
    keep: usize,
}

enum How {
    /// `mmap` of the file (or an anonymous reservation it replaced).
    #[cfg(not(any(target_family = "wasm", miri)))]
    Map,
    /// `std::alloc` with this layout.
    Alloc(std::alloc::Layout),
}

// SAFETY: the mapping is plain memory owned by one heap, which is used on
// one thread at a time (`Core` is `Send` through its owner); nothing here
// is shared.
unsafe impl Send for Mapping {}

impl Mapping {
    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }
    pub(crate) fn len(&self) -> usize {
        self.len
    }
    /// Keep the first `n` bytes for the process's life ([`Mapping::keep`]).
    pub(crate) fn keep(&mut self, n: usize) {
        self.keep = self.keep.max(n.min(self.len));
    }

    /// The file's body (`len` bytes at file offset `off`, both multiples of
    /// a block), private and writable, at `at` if that range is free, else
    /// at another block-aligned address ([`crate::os::map_file`]). Returns
    /// the mapping and whether it is at `at`.
    #[cfg(not(any(target_family = "wasm", miri)))]
    pub(crate) fn file(fd: std::os::fd::RawFd, off: u64, len: usize, at: usize) -> Result<(Mapping, bool), Miss> {
        // (the body's offset, length and addresses are multiples of a
        // block; a page larger than that could not map them: a miss that
        // says so rather than mmap's EINVAL)
        let page = crate::os::page_size();
        if page == 0 || !BLOCK.is_multiple_of(page) {
            return Err(Miss::PageSize(page));
        }
        let (base, fixed) = crate::os::map_file(fd, off, len, at, BLOCK).map_err(Miss::Map)?;
        Ok((Mapping { base, len, how: How::Map, keep: 0 }, fixed))
    }

    /// A copy of `body` in allocated, block-aligned memory: the seam's
    /// stand-in for a mapping (never at the link address).
    pub(crate) fn memory(body: &[u8]) -> Result<Mapping, Miss> {
        let layout = std::alloc::Layout::from_size_align(body.len(), BLOCK).map_err(|_| Miss::Map(0))?;
        // SAFETY: a non-zero size (an image's body has at least one block).
        let p = unsafe { std::alloc::alloc(layout) };
        if p.is_null() {
            #[cfg(not(target_family = "wasm"))]
            return Err(Miss::Map(libc::ENOMEM));
            #[cfg(target_family = "wasm")]
            return Err(Miss::Map(0));
        }
        // SAFETY: `p` has `body.len()` bytes, fresh, so no overlap.
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), p, body.len()) };
        Ok(Mapping { base: p, len: body.len(), how: How::Alloc(layout), keep: 0 })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        match self.how {
            #[cfg(not(any(target_family = "wasm", miri)))]
            How::Map => {
                if self.keep < self.len {
                    // SAFETY: the part of the mapping the process did not
                    // take: the heap that used it has ended (the mapping is
                    // the core's last field), and page-aligned (`keep` is a
                    // segment boundary, a multiple of a block).
                    unsafe { crate::os::unmap(self.base.add(self.keep), self.len - self.keep) };
                }
            }
            How::Alloc(layout) => {
                if self.keep == 0 {
                    // SAFETY: allocated with this layout; nothing the
                    // process kept points into it.
                    unsafe { std::alloc::dealloc(self.base, layout) }
                }
                // (with a part kept, the whole allocation is: one cannot be
                // given back in part)
            }
        }
    }
}

/// The base address of the binary (executable or shared object) this crate
/// is in: what binary-relative words are relative to. 0 where no binary has
/// an address ([`crate::os::object_base`]: Miri, whose tests write and load
/// in one process, where absolute addresses are the same; WebAssembly,
/// where every external pointer is refused).
pub(crate) fn binary_base() -> usize {
    let f: fn() -> usize = binary_base;
    crate::os::object_base(f as usize).unwrap_or(0)
}

pub(crate) use crate::os::object_base;
