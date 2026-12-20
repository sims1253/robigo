//! The C library behind safe functions: the value stack's reservation and
//! the read-only file maps. Each has a native implementation (`mmap`) and
//! one for where no memory can be mapped (Miri, WebAssembly): the
//! allocator, or a file read whole.

#![allow(unsafe_code)]

use std::ptr::NonNull;

/// Memory for the life of its owner, at an address that never changes:
/// at least the bytes asked for, zeroed and writable ([`Reservation::usable`]
/// of them), and, where the system maps memory, a guard page (no access)
/// after them. Aborts if the system refuses: an isolate cannot run without
/// its stack.
pub(crate) struct Reservation {
    base: NonNull<u8>,
    usable: usize,
    /// the mapping's length (the guard included), or the allocation's
    /// alignment
    #[cfg(not(any(miri, target_family = "wasm")))]
    map_bytes: usize,
    #[cfg(any(miri, target_family = "wasm"))]
    align: usize,
}

impl Reservation {
    /// `n` (not 0) elements of `size` bytes, aligned to `align` (at most a
    /// page). Aborts as a refusal does when the bytes do not fit the
    /// address space (a count a caller chose: `Options::value_stack_slots`).
    pub(crate) fn new(n: usize, size: usize, align: usize) -> Reservation {
        debug_assert!(n > 0 && size > 0);
        Reservation::of_bytes(n, size, align)
    }

    #[cfg(not(any(miri, target_family = "wasm")))]
    fn of_bytes(n: usize, size: usize, align: usize) -> Reservation {
        let page = page_size();
        debug_assert!(align <= page);
        let (usable, map_bytes) = mapped_sizes(n, size, page).unwrap_or_else(|| too_large(n, size));
        Reservation { base: reserve(map_bytes, usable), usable, map_bytes }
    }

    /// Miri and WebAssembly cannot map memory: the allocator's zeroed
    /// memory, no guard page (the value stack checks its limit on every
    /// push; the guard only stops a write past it that a bug let through).
    #[cfg(any(miri, target_family = "wasm"))]
    fn of_bytes(n: usize, size: usize, align: usize) -> Reservation {
        // (more than isize::MAX bytes is no layout)
        let bytes = n.checked_mul(size).unwrap_or_else(|| too_large(n, size));
        let layout = std::alloc::Layout::from_size_align(bytes, align).unwrap_or_else(|_| too_large(n, size));
        // SAFETY: the layout is not zero-sized (the caller's contract).
        let p = unsafe { std::alloc::alloc_zeroed(layout) };
        let base = NonNull::new(p).unwrap_or_else(|| std::alloc::handle_alloc_error(layout));
        Reservation { base, usable: bytes, align }
    }

    pub(crate) fn base(&self) -> NonNull<u8> {
        self.base
    }

    /// The writable bytes from [`Reservation::base`].
    pub(crate) fn usable(&self) -> usize {
        self.usable
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        #[cfg(not(any(miri, target_family = "wasm")))]
        release(self.base, self.map_bytes);
        #[cfg(any(miri, target_family = "wasm"))]
        // SAFETY: allocated in `new` with this layout, and freed once.
        unsafe {
            std::alloc::dealloc(
                self.base.as_ptr(),
                std::alloc::Layout::from_size_align_unchecked(self.usable, self.align),
            )
        }
    }
}

/// The system's page size.
#[cfg(all(unix, not(miri)))]
fn page_size() -> usize {
    let p = robigo_inputs::sysconf(libc::_SC_PAGESIZE);
    if p > 0 { p as usize } else { 4096 }
}

/// The system's page size on Windows (`GetSystemInfo`).
#[cfg(all(target_os = "windows", not(miri)))]
fn page_size() -> usize {
    #[repr(C)]
    struct SystemInfo {
        oem_id: u32,
        page_size: u32,
        min_app_addr: *mut std::ffi::c_void,
        max_app_addr: *mut std::ffi::c_void,
        active_proc_mask: usize,
        num_processors: u32,
        proc_type: u32,
        alloc_granularity: u32,
        proc_level: u16,
        proc_rev: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemInfo(lp_system_info: *mut SystemInfo);
    }
    let mut si: SystemInfo = unsafe { std::mem::zeroed() };
    // SAFETY: `si` is a valid out-pointer to `SYSTEM_INFO`.
    unsafe { GetSystemInfo(&mut si) };
    if si.page_size > 0 { si.page_size as usize } else { 4096 }
}

/// Reserve `len` bytes of address space, readable and writable for the first
/// `usable` and a guard (no access) after them. Pages are committed by the
/// system as they are first touched (`MAP_NORESERVE`), and read as zero.
/// Aborts if the system refuses: an isolate cannot run without its stack.
#[cfg(all(unix, not(miri)))]
fn reserve(len: usize, usable: usize) -> NonNull<u8> {
    debug_assert!(usable < len && usable.is_multiple_of(page_size()));
    // SAFETY: a new anonymous private mapping, at an address of the system's
    // choosing: nothing existing is replaced.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        no_memory(len);
    }
    // SAFETY: `[p + usable, p + len)` is part of the mapping just made, and
    // nothing refers to it yet.
    if unsafe { libc::mprotect(p.cast::<u8>().add(usable).cast(), len - usable, libc::PROT_NONE) } != 0 {
        no_memory(len);
    }
    // SAFETY: mmap succeeded, so `p` is not null.
    unsafe { NonNull::new_unchecked(p.cast()) }
}

/// Reserve `len` bytes on Windows via `VirtualAlloc` + `VirtualProtect` guard page.
#[cfg(all(target_os = "windows", not(miri)))]
fn reserve(len: usize, usable: usize) -> NonNull<u8> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            addr: *mut std::ffi::c_void,
            size: usize,
            alloc_type: u32,
            protect: u32,
        ) -> *mut std::ffi::c_void;
        fn VirtualProtect(addr: *mut std::ffi::c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> i32;
    }
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;
    debug_assert!(usable < len && usable.is_multiple_of(page_size()));
    // SAFETY: reserves `len` bytes of virtual address space; commits zeroed RW pages.
    let p = unsafe { VirtualAlloc(std::ptr::null_mut(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    if p.is_null() {
        no_memory(len);
    }
    let mut old = 0u32;
    // SAFETY: `[p + usable, p + len)` is within the fresh VirtualAlloc region.
    if unsafe { VirtualProtect(p.cast::<u8>().add(usable).cast(), len - usable, PAGE_NOACCESS, &mut old) } == 0 {
        no_memory(len);
    }
    // SAFETY: `p` is non-null.
    unsafe { NonNull::new_unchecked(p.cast()) }
}

/// Return a reservation made by [`reserve`].
#[cfg(all(unix, not(miri)))]
fn release(p: NonNull<u8>, len: usize) {
    // SAFETY: `p` and `len` describe a mapping `reserve` made, which its
    // owner releases once, when nothing refers to it any more.
    unsafe { libc::munmap(p.as_ptr().cast(), len) };
}

/// Return a reservation made by [`reserve`] on Windows (`VirtualFree`).
#[cfg(all(target_os = "windows", not(miri)))]
fn release(p: NonNull<u8>, _len: usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualFree(addr: *mut std::ffi::c_void, size: usize, free_type: u32) -> i32;
    }
    const MEM_RELEASE: u32 = 0x8000;
    // SAFETY: `p` is the base address returned by `VirtualAlloc`.
    unsafe { VirtualFree(p.as_ptr().cast(), 0, MEM_RELEASE) };
}

/// The writable bytes and the mapping's length (a guard page after them)
/// for `n` elements of `size` bytes on pages of `page`; None past
/// `isize::MAX` bytes, which no allocation spans (`ptr::add`'s bound).
#[cfg_attr(any(miri, target_family = "wasm"), allow(dead_code))]
fn mapped_sizes(n: usize, size: usize, page: usize) -> Option<(usize, usize)> {
    let usable = n.checked_mul(size)?.checked_next_multiple_of(page)?;
    let map_bytes = usable.checked_add(page).filter(|&b| b <= isize::MAX as usize)?;
    Some((usable, map_bytes))
}

/// A reservation whose byte count does not fit the address space.
#[cold]
fn too_large(n: usize, size: usize) -> ! {
    eprintln!("robigo: cannot reserve {n} elements of {size} bytes for the value stack");
    std::process::abort()
}

#[cfg(not(any(miri, target_family = "wasm")))]
#[cold]
fn no_memory(len: usize) -> ! {
    eprintln!("robigo: cannot reserve {len} bytes for the value stack");
    std::process::abort()
}

/// `path`'s contents, mapped read-only for the rest of the process (the
/// mapping is never released), with `MADV_RANDOM`: a page comes in when it is
/// read, alone (no read-ahead, no fault-around), as file-backed memory the
/// system may drop and read again, never an anonymous copy. None when the
/// file cannot be opened or mapped (a directory), or is empty. The mapping is
/// private, so a later write to the file by another process is not seen
/// through a page already read; a truncation of the file under the mapping
/// would make a read of a page past its new end fault, which the files
/// mapped here (written once, when their tree is built, and replaced only by
/// a new tree) never are.
#[cfg(all(unix, not(miri)))]
pub fn map_file_readonly(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::os::fd::AsRawFd;
    let f = robigo_inputs::open(path).ok()?;
    #[allow(clippy::disallowed_methods)] // inputs: length of the file just opened and recorded by robigo_inputs::open
    let len = usize::try_from(f.metadata().ok()?.len()).ok()?;
    if len == 0 {
        return None;
    }
    // SAFETY: a new private read-only mapping of an open file, at an address
    // of the system's choosing: nothing existing is replaced. The descriptor
    // can be closed after (the mapping keeps the file).
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
    if p == libc::MAP_FAILED {
        return None;
    }
    // SAFETY: advice on the mapping just made; it changes only how its pages
    // come in (a failure leaves the default, which reads the same bytes).
    unsafe { libc::madvise(p, len, libc::MADV_RANDOM) };
    // SAFETY: the mapping just made is `len` readable bytes, read-only and
    // private, never unmapped or written by this process, so it lives for
    // 'static. Its bytes do not change under it: the files mapped here (the
    // translation cache's) have one writer, which replaces a file by rename
    // and never writes or truncates one in place (robigo-rt's
    // `tcache::replace_file`). A truncation in place by anything else is
    // outside that contract and ends the process with SIGBUS at the next
    // read past the new end, as truncating the executable or a shared
    // library under a running process would.
    Some(unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) })
}

/// Where no file can be mapped (Miri, WebAssembly) or on Windows (where
/// keeping a file mapped locks it against concurrent replacement): read whole,
/// kept for the rest of the process.
#[cfg(any(miri, target_family = "wasm", windows))]
pub fn map_file_readonly(path: &std::path::Path) -> Option<&'static [u8]> {
    let b = robigo_inputs::read(path).ok()?;
    (!b.is_empty()).then(|| &*Box::leak(b.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    /// A count a caller chose cannot wrap the reservation's size: on a
    /// 32-bit target 2^28 slots of 16 bytes are 2^32 bytes, which do not fit.
    #[test]
    fn reservation_sizes_do_not_wrap() {
        use super::mapped_sizes;
        assert_eq!(mapped_sizes(1, 16, 4096), Some((4096, 8192)));
        assert_eq!(mapped_sizes(257, 16, 4096), Some((8192, 12288)));
        assert_eq!(mapped_sizes(usize::MAX / 16 + 1, 16, 4096), None);
        assert_eq!(mapped_sizes(usize::MAX / 16, 16, 4096), None, "no room for the guard page");
        assert_eq!(mapped_sizes(1 << (usize::BITS - 5), 16, 4096), None, "2^{} bytes", usize::BITS - 1);
        let big = 1usize << (usize::BITS - 4);
        assert_eq!(mapped_sizes(big, 16, 4096), None, "2^{} slots of 16 bytes", usize::BITS - 4);
    }
}
