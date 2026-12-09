//! What the heap asks of the operating system, one function per question,
//! each with its native (unix) and WebAssembly (wasm32-wasip1) answer. The
//! rest of the crate calls only these: no `libc` call outside this module
//! but the locks (`arena.rs`, `fork.rs`) and `heapsize.rs`'s memory size,
//! which WASI's libc has as well.
//!
//! WASI has one thread, no `fork`, no memory protection, no shared
//! libraries, no `mmap` and no clock for a process's system or children's
//! time; each function says what it does there.

/// Access to a page range, for [`protect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    None,
    ReadWrite,
}

/// Change the protection of whole pages of a chunk (`mprotect`); a failure
/// (which only a corrupt address could cause) stops the process rather
/// than let a debug check silently not check. On WebAssembly linear memory
/// has no protection: it does nothing, and `ROBIGO_GC_MOVE`'s retired large
/// chunks are kept out of the allocator for one collection unchecked.
///
/// # Safety
/// `[base, base + len)` is a page-aligned region of a chunk this heap
/// allocated.
#[cfg(not(target_family = "wasm"))]
pub(crate) unsafe fn protect(base: usize, len: usize, access: Access) {
    let prot = match access {
        Access::None => libc::PROT_NONE,
        Access::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
    };
    // SAFETY: the caller's contract.
    if unsafe { libc::mprotect(base as *mut libc::c_void, len, prot) } != 0 {
        eprintln!("robigo: ROBIGO_GC_MOVE could not change a retired chunk's protection");
        std::process::abort();
    }
}

/// See the native [`protect`].
///
/// # Safety
/// As there; nothing is read or written.
#[cfg(target_family = "wasm")]
pub(crate) unsafe fn protect(_base: usize, _len: usize, _access: Access) {}

/// The process's CPU times for GNU R's `R_getProcTime`, in seconds to the
/// millisecond: user, system, children's user, children's system.
// R: sys-unix.c:R_getProcTime (HAVE_GETRUSAGE)
#[cfg(not(target_family = "wasm"))]
pub(crate) fn cpu_times() -> [f64; 4] {
    let ms = |t: libc::timeval| t.tv_sec as f64 + 1e-3 * (t.tv_usec / 1000) as f64;
    // SAFETY: getrusage writes the struct it is given.
    let (me, ch) = unsafe {
        let mut me: libc::rusage = std::mem::zeroed();
        let mut ch: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut me);
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut ch);
        (me, ch)
    };
    [ms(me.ru_utime), ms(me.ru_stime), ms(ch.ru_utime), ms(ch.ru_stime)]
}

/// See the native [`cpu_times`]. WASI has no `getrusage`: GNU R's other
/// branch, `times()`, as wasi-libc emulates it (its
/// `wasi-emulated-process-clocks`): the user time is the process's CPU
/// clock, the system and children's times are 0. The clock is read
/// directly (the emulation library is not part of Rust's WASI sysroot); a
/// host without that clock gives 0, as the emulation does. In nanoseconds,
/// so `clk_tck` is 1e9.
// R: sys-unix.c:R_getProcTime (no HAVE_GETRUSAGE)
#[cfg(target_family = "wasm")]
pub(crate) fn cpu_times() -> [f64; 4] {
    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    unsafe extern "C" {
        /// WASI preview 1's `clock_time_get`: an errno, the time through
        /// the pointer.
        fn clock_time_get(id: u32, precision: u64, time: *mut u64) -> u16;
    }
    /// `__WASI_CLOCKID_PROCESS_CPUTIME_ID`
    const PROCESS_CPUTIME: u32 = 2;
    let mut ns = 0u64;
    // SAFETY: the host writes one u64 through the pointer, a local that
    // outlives the call; on an error it writes nothing and `ns` stays 0.
    let _ = unsafe { clock_time_get(PROCESS_CPUTIME, 0, &mut ns) };
    [robigo_numerics::fround::fround(ns as f64 / 1e9, 3.0), 0.0, 0.0, 0.0]
}

/// Register `fork` handlers (`pthread_atfork`): 0, or the error number.
/// WASI has no `fork`: nothing to register, 0.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn at_fork(prepare: extern "C" fn(), parent: extern "C" fn(), child: extern "C" fn()) -> i32 {
    // SAFETY: three `extern "C"` functions of no arguments, as
    // pthread_atfork takes them.
    unsafe { libc::pthread_atfork(Some(prepare), Some(parent), Some(child)) }
}

/// See the native [`at_fork`].
#[cfg(target_family = "wasm")]
pub(crate) fn at_fork(_prepare: extern "C" fn(), _parent: extern "C" fn(), _child: extern "C" fn()) -> i32 {
    0
}

/// The calling thread's stack: (lowest address, highest address). Miri
/// cannot ask for it: an empty one. Nothing reads it under Miri, because a
/// collection there panics ([`crate::Core::new`]'s collector calls the C
/// shim, which Miri cannot run).
#[cfg(miri)]
pub(crate) fn thread_stack() -> (usize, usize) {
    (0, 0)
}

/// See the Linux [`thread_stack`].
#[cfg(all(target_vendor = "apple", not(miri)))]
pub(crate) fn thread_stack() -> (usize, usize) {
    // SAFETY: both only read the attributes of the calling thread, and the
    // first returns the high end, as stacks grow down.
    unsafe {
        let thread = libc::pthread_self();
        let high = libc::pthread_get_stackaddr_np(thread) as usize;
        (high - libc::pthread_get_stacksize_np(thread), high)
    }
}

/// The calling thread's stack: (lowest address, highest address).
#[cfg(all(not(target_vendor = "apple"), not(target_family = "wasm"), not(miri)))]
pub(crate) fn thread_stack() -> (usize, usize) {
    // SAFETY: an all-zero pthread_attr_t is only storage for
    // pthread_getattr_np to initialize; the attribute calls below read it
    // only after that succeeded, and write into locals that outlive them.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            no_stack_bounds();
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let got = libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        if got != 0 {
            no_stack_bounds();
        }
        (addr as usize, addr as usize + size)
    }
}

/// Without its bounds the stack cannot be scanned, and an object held only
/// by a C local would be freed: stop rather than run without the scan.
#[cfg(all(not(target_vendor = "apple"), not(target_family = "wasm"), not(miri)))]
#[cold]
fn no_stack_bounds() -> ! {
    eprintln!("robigo: cannot determine the bounds of the thread's stack");
    std::process::abort();
}

/// See the Linux [`thread_stack`]. WASI has one thread and no C code, so
/// no segment of the stack is ever scanned, and the check that a
/// collection runs on the heap's thread has no other thread to find: all
/// of the address space.
#[cfg(all(target_family = "wasm", not(miri)))]
pub(crate) fn thread_stack() -> (usize, usize) {
    (0, usize::MAX)
}

/// The library (without `lib` and `.so`) and symbol of the native routine
/// at `f` (`dladdr`), or `library+offset` for one without a dynamic
/// symbol; `("?", address)` when no loaded library holds it. WASI loads no
/// libraries: always the latter.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn routine_name(f: usize) -> (String, String) {
    use std::ffi::CStr;
    // SAFETY: dladdr only reads the address and fills `info`, whose
    // strings live as long as the library stays loaded (we copy them).
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(f as *const libc::c_void, &mut info) == 0 {
            return ("?".into(), format!("{f:#x}"));
        }
        let lib = if info.dli_fname.is_null() {
            "?".to_string()
        } else {
            let path = CStr::from_ptr(info.dli_fname).to_string_lossy();
            let base = path.rsplit('/').next().unwrap_or(&path).to_string();
            base.strip_suffix(".so").map(str::to_string).unwrap_or(base)
        };
        // a routine without a dynamic symbol (static, or hidden): its
        // offset in the library, for `nm` or `addr2line`
        let sym = if !info.dli_sname.is_null() && info.dli_saddr as usize == f {
            CStr::from_ptr(info.dli_sname).to_string_lossy().into_owned()
        } else {
            format!("+{:#x}", f - info.dli_fbase as usize)
        };
        (lib, sym)
    }
}

/// See the native [`routine_name`].
#[cfg(target_family = "wasm")]
pub(crate) fn routine_name(f: usize) -> (String, String) {
    ("?".into(), format!("{f:#x}"))
}

/// A private, writable mapping of `len` bytes of the open file `fd` from
/// offset `off` (both multiples of `align`, a power of two that the page
/// size divides: [`page_size`]): at `at` if that range is free, else at
/// another `align`-aligned address. The mapping's base and whether it is at
/// `at`, or an errno. A heap image's body ([`crate::image::load`]).
///
/// No mapping that is not this function's own is ever replaced. On Linux
/// and Android the link address is asked for with `MAP_FIXED_NOREPLACE`,
/// which fails if anything is mapped there. Elsewhere (macOS, the BSDs)
/// there is no such flag, and `MAP_FIXED` would replace what is there: the
/// address is passed as a hint, which the kernel follows when the range is
/// free, and a mapping it put anywhere else is kept only if it happens to be
/// `align`-aligned, else given back. Either way, a range that is taken
/// leads to the reservation below.
///
/// On a failure of both attempts the error is the first one's, unless that
/// was only "the range is taken" (then the second's): the one that says
/// why the file could not be mapped at all.
///
/// WASI has no `mmap`: nothing calls this there ([`crate::image::load`] is
/// a miss, `Miss::NoMappedImages`), and Miri has no file mappings either.
#[cfg(not(any(target_family = "wasm", miri)))]
pub(crate) fn map_file(fd: i32, off: u64, len: usize, at: usize, align: usize) -> Result<(*mut u8, bool), i32> {
    let errno = || std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let off = libc::off_t::try_from(off).map_err(|_| libc::EOVERFLOW)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let (flags, taken) = (libc::MAP_PRIVATE | libc::MAP_FIXED_NOREPLACE, libc::EEXIST);
    // (no errno means "taken" here: a hint the kernel did not follow is no
    // failure)
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let (flags, taken) = (libc::MAP_PRIVATE, -1);
    // SAFETY: a new private mapping of an open file. NOREPLACE fails rather
    // than replace anything mapped in the range, and without it `at` is only
    // a hint: neither replaces an existing mapping.
    let p = unsafe { libc::mmap(at as *mut libc::c_void, len, prot, flags, fd, off) };
    let first = if p == libc::MAP_FAILED {
        Some(errno()).filter(|&e| e != taken)
    } else {
        if p as usize == at {
            return Ok((p as *mut u8, true));
        }
        // (a hint not followed, or a Linux before 4.17, which takes the
        // flag as one): somewhere else, which is as good as the
        // reservation's address if it is aligned
        if (p as usize).is_multiple_of(align) {
            return Ok((p as *mut u8, false));
        }
        // SAFETY: the mapping just made, unused.
        unsafe { libc::munmap(p, len) };
        None
    };
    map_file_aligned(fd, off, len, align).map(|p| (p, false)).map_err(|e| first.unwrap_or(e))
}

/// [`map_file`]'s second attempt: anywhere, `align`-aligned. A reservation
/// `align` larger, the file mapped over its first aligned part, the rest
/// given back.
#[cfg(not(any(target_family = "wasm", miri)))]
fn map_file_aligned(fd: i32, off: libc::off_t, len: usize, align: usize) -> Result<*mut u8, i32> {
    let errno = || std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let rlen = len.checked_add(align).ok_or(libc::ENOMEM)?;
    // SAFETY: a new anonymous reservation, no access.
    let r = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            rlen,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if r == libc::MAP_FAILED {
        return Err(errno());
    }
    let r = r as usize;
    let base = r.next_multiple_of(align);
    // SAFETY: [base, base + len) is inside the reservation just made, which
    // only this function knows of, so MAP_FIXED replaces nothing else.
    let p = unsafe { libc::mmap(base as *mut libc::c_void, len, prot, libc::MAP_PRIVATE | libc::MAP_FIXED, fd, off) };
    let err = errno();
    // SAFETY: the reservation's parts outside the file's mapping (or all of
    // it, if that failed), which nothing uses.
    unsafe {
        if p == libc::MAP_FAILED {
            libc::munmap(r as *mut libc::c_void, rlen);
            return Err(err);
        }
        if base > r {
            libc::munmap(r as *mut libc::c_void, base - r);
        }
        let end = base + len;
        if r + rlen > end {
            libc::munmap(end as *mut libc::c_void, r + rlen - end);
        }
    }
    Ok(base as *mut u8)
}

/// The system's page size (`sysconf(_SC_PAGESIZE)`): 4 KiB on x86-64, 16
/// KiB on Apple silicon, up to 64 KiB on some arm64 and ppc64 Linux
/// kernels. A heap image maps its body only where this divides a block
/// (`Miss::PageSize` otherwise).
#[cfg(not(any(target_family = "wasm", miri)))]
pub(crate) fn page_size() -> usize {
    // SAFETY: sysconf reads a constant of the system.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(n).unwrap_or(0)
}

/// Give back `[p, p + len)` of a [`map_file`] mapping (`munmap`).
///
/// # Safety
/// The range is page-aligned, inside one mapping [`map_file`] made, and
/// nothing reads or writes it again.
#[cfg(not(any(target_family = "wasm", miri)))]
pub(crate) unsafe fn unmap(p: *mut u8, len: usize) {
    // SAFETY: the caller's contract.
    unsafe { libc::munmap(p as *mut libc::c_void, len) };
}

/// The base address of the loaded binary (executable or shared object)
/// that contains `addr` (`dladdr`), if any: what a heap image's
/// binary-relative words are relative to.
#[cfg(not(any(target_family = "wasm", miri)))]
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

/// See the native [`object_base`]. Miri has no `dladdr`; WASI loads no
/// binaries, and a function's "address" there is an index into the
/// module's function table, not memory: no address is in a binary, so a
/// heap image refuses every external pointer
/// (`Refusal::ExternalPointer`).
#[cfg(any(target_family = "wasm", miri))]
pub(crate) fn object_base(_addr: usize) -> Option<usize> {
    None
}

/// A tag for a temporary file name that no other process writing the same
/// file at the same time uses: the process id. WASI has no process id
/// (`std::process::id` panics there): the wall clock's nanoseconds.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn temp_tag() -> u64 {
    std::process::id() as u64
}

/// See the native [`temp_tag`].
#[cfg(target_family = "wasm")]
pub(crate) fn temp_tag() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}
