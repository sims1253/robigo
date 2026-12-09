//! Where an image's body lives once loaded: a private mapping of the file
//! (clean pages shared with every process that maps the same file), at the
//! image's link address when the range is free and elsewhere when it is
//! not; or, behind the same seam, a copy in allocated memory (Miri, which
//! has no `mmap`, and `load_bytes`).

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
    /// a block), private and writable, at `at` if that range is free
    /// (`MAP_FIXED_NOREPLACE`), else at another block-aligned address.
    /// Returns the mapping and whether it is at `at`.
    #[cfg(not(miri))]
    pub(crate) fn file(fd: std::os::fd::RawFd, off: u64, len: usize, at: usize) -> Result<(Mapping, bool), Miss> {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new private mapping of an open file; NOREPLACE fails
        // rather than replace anything mapped in the range.
        let p = unsafe {
            libc::mmap(
                at as *mut libc::c_void,
                len,
                prot,
                libc::MAP_PRIVATE | libc::MAP_FIXED_NOREPLACE,
                fd,
                off as libc::off_t,
            )
        };
        if p != libc::MAP_FAILED {
            if p as usize == at {
                return Ok((Mapping { base: p as *mut u8, len, how: How::Map, keep: 0 }, true));
            }
            // (a kernel before 4.17 takes the flag as a hint)
            // SAFETY: the mapping just made, unused.
            unsafe { libc::munmap(p, len) };
        }
        // elsewhere: a reservation one block larger, the file mapped over
        // its first block-aligned part, the rest given back
        // SAFETY: a new anonymous reservation, no access.
        let r = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len + BLOCK,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if r == libc::MAP_FAILED {
            return Err(Miss::Map(std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        let r = r as usize;
        let base = r.next_multiple_of(BLOCK);
        // SAFETY: [base, base + len) is inside the reservation just made,
        // which only this function knows of, so MAP_FIXED replaces nothing
        // else.
        let p = unsafe {
            libc::mmap(
                base as *mut libc::c_void,
                len,
                prot,
                libc::MAP_PRIVATE | libc::MAP_FIXED,
                fd,
                off as libc::off_t,
            )
        };
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        // SAFETY: the reservation's parts outside the file's mapping
        // (or all of it, if that failed), which nothing uses.
        unsafe {
            if p == libc::MAP_FAILED {
                libc::munmap(r as *mut libc::c_void, len + BLOCK);
                return Err(Miss::Map(err));
            }
            if base > r {
                libc::munmap(r as *mut libc::c_void, base - r);
            }
            let end = base + len;
            if r + len + BLOCK > end {
                libc::munmap(end as *mut libc::c_void, r + len + BLOCK - end);
            }
        }
        Ok((Mapping { base: base as *mut u8, len, how: How::Map, keep: 0 }, false))
    }

    /// A copy of `body` in allocated, block-aligned memory: the seam's
    /// stand-in for a mapping (never at the link address).
    pub(crate) fn memory(body: &[u8]) -> Result<Mapping, Miss> {
        let layout = std::alloc::Layout::from_size_align(body.len(), BLOCK).map_err(|_| Miss::Map(0))?;
        // SAFETY: a non-zero size (an image's body has at least one block).
        let p = unsafe { std::alloc::alloc(layout) };
        if p.is_null() {
            return Err(Miss::Map(libc::ENOMEM));
        }
        // SAFETY: `p` has `body.len()` bytes, fresh, so no overlap.
        unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), p, body.len()) };
        Ok(Mapping { base: p, len: body.len(), how: How::Alloc(layout), keep: 0 })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        match self.how {
            How::Map => {
                if self.keep < self.len {
                    // SAFETY: the part of the mapping the process did not
                    // take: the heap that used it has ended (the mapping is
                    // the core's last field), and page-aligned (`keep` is a
                    // segment boundary, a multiple of a block).
                    unsafe { libc::munmap(self.base.add(self.keep) as *mut libc::c_void, self.len - self.keep) };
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
/// is in: what binary-relative words are relative to. 0 under Miri, which
/// has no `dladdr` (its tests write and load in one process, where absolute
/// addresses are the same).
pub(crate) fn binary_base() -> usize {
    #[cfg(miri)]
    {
        0
    }
    #[cfg(not(miri))]
    {
        let f: fn() -> usize = binary_base;
        object_base(f as usize).unwrap_or(0)
    }
}

/// The base address of the loaded object that contains `addr`, if any.
#[cfg(not(miri))]
pub(crate) fn object_base(addr: usize) -> Option<usize> {
    // SAFETY: `dladdr` reads the loader's tables only; `info` is written by
    // it and read only on success.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(addr as *const libc::c_void, &mut info) == 0 || info.dli_fbase.is_null() {
            return None;
        }
        Some(info.dli_fbase as usize)
    }
}

#[cfg(miri)]
pub(crate) fn object_base(_addr: usize) -> Option<usize> {
    None
}
