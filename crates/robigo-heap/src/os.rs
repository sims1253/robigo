//! What the heap asks of the operating system, one function per question,
//! each with its native (unix) and WebAssembly (`wasm32-wasip1`) answer;
//! locks and thread ids also have a portable non-unix fallback. The rest of
//! the crate calls only these (`os` is the `OsPal` boundary for `robigo-heap`;
//! #1274): no `libc::pthread_mutex_t` or raw pthread calls live outside this
//! module.
//!
//! WASI has one thread, no `fork`, no memory protection, no shared
//! libraries, no `mmap` and no clock for a process's system or children's
//! time; each function says what it does there.
#[cfg(any(unix, target_os = "windows", target_family = "wasm"))]
use std::cell::UnsafeCell;

#[cfg(target_pointer_width = "64")]
pub(crate) const VA48_LIMIT: usize = 1usize << 48;

/// Enforce the 48-bit virtual-address invariant for heap chunks, arena
/// segments, and shared segments on 64-bit targets (`Loc` packs pointers into
/// 48 bits; relevant on LA57 / 5-level paging Linux and high-VA platforms).
/// No-op on 32-bit targets.
#[inline(always)]
pub(crate) fn assert_va48(base: usize, len: usize) {
    #[cfg(target_pointer_width = "64")]
    {
        let end = base.checked_add(len).expect("robigo: heap chunk address overflow");
        assert!(
            end <= VA48_LIMIT,
            "robigo: heap mapping [{base:#x}, {end:#x}) exceeds 48-bit VA limit ({:#x}) required by Loc",
            VA48_LIMIT
        );
    }
    #[cfg(not(target_pointer_width = "64"))]
    let _ = (base, len);
}

#[cfg(all(unix, not(target_family = "wasm")))]
pub(crate) struct RawMutex(UnsafeCell<libc::pthread_mutex_t>);

#[cfg(all(unix, not(target_family = "wasm")))]
// SAFETY: a `pthread_mutex_t` is designed for cross-thread synchronization and
// is accessed solely through `pthread_mutex_lock`/`pthread_mutex_unlock`.
unsafe impl Sync for RawMutex {}

#[cfg(all(unix, not(target_family = "wasm")))]
impl RawMutex {
    pub(crate) const fn new() -> RawMutex {
        RawMutex(UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER))
    }

    #[inline]
    pub(crate) fn lock(&self) {
        // SAFETY: statically initialized `pthread_mutex_t`.
        let r = unsafe { libc::pthread_mutex_lock(self.0.get()) };
        assert_eq!(r, 0, "robigo: RawMutex::lock failed (errno {r})");
    }

    /// # Safety
    /// The calling thread must currently hold this mutex (or own its copy in a
    /// forked child after `prepare` locked it on the forking thread).
    #[inline]
    pub(crate) unsafe fn unlock(&self) {
        // SAFETY: the caller's contract.
        unsafe { libc::pthread_mutex_unlock(self.0.get()) };
    }
}

#[cfg(target_family = "wasm")]
pub(crate) struct RawMutex(UnsafeCell<()>);

#[cfg(target_family = "wasm")]
// SAFETY: WASI is single-threaded.
unsafe impl Sync for RawMutex {}

#[cfg(target_family = "wasm")]
impl RawMutex {
    pub(crate) const fn new() -> RawMutex {
        RawMutex(UnsafeCell::new(()))
    }

    #[inline]
    pub(crate) fn lock(&self) {}

    /// # Safety
    /// Matches the Unix `RawMutex::unlock` contract.
    #[inline]
    pub(crate) unsafe fn unlock(&self) {}
}

#[cfg(target_os = "windows")]
pub(crate) struct RawMutex(UnsafeCell<*mut std::ffi::c_void>);

#[cfg(target_os = "windows")]
// SAFETY: Windows `SRWLOCK` is designed for cross-thread synchronization and
// is accessed solely through `AcquireSRWLockExclusive`/`ReleaseSRWLockExclusive`.
unsafe impl Sync for RawMutex {}

#[cfg(target_os = "windows")]
impl RawMutex {
    pub(crate) const fn new() -> RawMutex {
        RawMutex(UnsafeCell::new(std::ptr::null_mut()))
    }

    #[inline]
    pub(crate) fn lock(&self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AcquireSRWLockExclusive(srwlock: *mut *mut std::ffi::c_void);
        }
        // SAFETY: `self.0` points to a validly initialized (zeroed) `SRWLOCK`.
        unsafe { AcquireSRWLockExclusive(self.0.get()) };
    }

    /// # Safety
    /// The calling thread must currently hold this mutex.
    #[inline]
    pub(crate) unsafe fn unlock(&self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ReleaseSRWLockExclusive(srwlock: *mut *mut std::ffi::c_void);
        }
        // SAFETY: the caller holds the SRWLOCK.
        unsafe { ReleaseSRWLockExclusive(self.0.get()) };
    }
}

#[cfg(not(any(unix, target_os = "windows", target_family = "wasm")))]
pub(crate) struct RawMutex(std::sync::atomic::AtomicBool);

#[cfg(not(any(unix, target_os = "windows", target_family = "wasm")))]
impl RawMutex {
    pub(crate) const fn new() -> RawMutex {
        RawMutex(std::sync::atomic::AtomicBool::new(false))
    }

    #[inline]
    pub(crate) fn lock(&self) {
        use std::sync::atomic::Ordering;
        let mut spins = 0usize;
        while self.0.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            // Holders run long critical sections (segment allocation,
            // `get_or_init`, atfork callbacks): yield rather than burn a core
            // once the short spin window is past.
            if spins >= 64 {
                std::thread::yield_now();
            } else {
                spins += 1;
                std::hint::spin_loop();
            }
        }
    }

    /// # Safety
    /// The calling thread must currently hold this mutex.
    #[inline]
    pub(crate) unsafe fn unlock(&self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(all(unix, not(target_family = "wasm")))]
pub(crate) fn this_thread_id() -> usize {
    // SAFETY: `pthread_self` takes no arguments and returns the calling
    // thread's non-zero handle.
    unsafe { libc::pthread_self() as usize }
}

#[cfg(target_family = "wasm")]
pub(crate) fn this_thread_id() -> usize {
    1
}

/// Windows thread identifier via `GetCurrentThreadId` (always non-zero; no
/// process TLS slot, honoring docs/g3.md L6).
#[cfg(target_os = "windows")]
pub(crate) fn this_thread_id() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    // SAFETY: `GetCurrentThreadId` takes no arguments and returns the calling
    // thread's non-zero Win32 thread identifier.
    unsafe { GetCurrentThreadId() as usize }
}

/// Targets outside Unix, Windows, and Wasm must supply an OS thread-id call
/// (without `thread_local!`, honoring docs/g3.md L6).
#[cfg(not(any(unix, target_os = "windows", target_family = "wasm")))]
compile_error!("robigo-heap::os::this_thread_id() requires a platform thread-id implementation");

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
#[cfg(unix)]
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

/// # Safety
/// `[base, base + len)` is a page-aligned region of a chunk this heap
/// allocated.
#[cfg(target_os = "windows")]
pub(crate) unsafe fn protect(base: usize, len: usize, access: Access) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualProtect(
            lp_address: *mut std::ffi::c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
    }
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;
    let prot = match access {
        Access::None => PAGE_NOACCESS,
        Access::ReadWrite => PAGE_READWRITE,
    };
    let mut old = 0u32;
    // SAFETY: the caller's contract; `old` is a valid out-pointer.
    if unsafe { VirtualProtect(base as *mut std::ffi::c_void, len, prot, &mut old) } == 0 {
        eprintln!("robigo: ROBIGO_GC_MOVE could not change a retired chunk's protection");
        std::process::abort();
    }
}

/// # Safety
/// As there; nothing is read or written.
#[cfg(target_family = "wasm")]
pub(crate) unsafe fn protect(_base: usize, _len: usize, _access: Access) {}

// R: sys-unix.c:R_getProcTime (HAVE_GETRUSAGE)
#[cfg(unix)]
pub fn cpu_times() -> [f64; 4] {
    let ms = |t: libc::timeval| t.tv_sec as f64 + 1e-3 * (t.tv_usec / 1000) as f64;
    #[allow(clippy::disallowed_methods)] // inputs: gc.rs:proc_times records it as volatile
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

// R: gnuwin32/sys-win32.c:R_getProcTime
#[cfg(target_os = "windows")]
pub fn cpu_times() -> [f64; 4] {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            h_process: *mut std::ffi::c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let to_sec = |ft: FileTime| {
        let ticks = (u64::from(ft.high) << 32) | u64::from(ft.low);
        // 100-ns ticks -> milliseconds -> seconds
        (ticks / 10_000) as f64 * 1e-3
    };
    let (mut c, mut e, mut k, mut u) =
        (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; the four
    // `FileTime` locals outlive the call.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0 {
        [to_sec(u), to_sec(k), 0.0, 0.0]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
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
pub fn cpu_times() -> [f64; 4] {
    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    unsafe extern "C" {
        fn clock_time_get(id: u32, precision: u64, time: *mut u64) -> u16;
    }
    const PROCESS_CPUTIME: u32 = 2;
    let mut ns = 0u64;
    // SAFETY: the host writes one u64 through the pointer, a local that
    // outlives the call; on an error it writes nothing and `ns` stays 0.
    let _ = unsafe { clock_time_get(PROCESS_CPUTIME, 0, &mut ns) };
    [robigo_numerics::fround::fround(ns as f64 / 1e9, 3.0), 0.0, 0.0, 0.0]
}

#[cfg(unix)]
pub(crate) fn at_fork(prepare: extern "C" fn(), parent: extern "C" fn(), child: extern "C" fn()) -> i32 {
    // SAFETY: three `extern "C"` functions of no arguments, as
    // pthread_atfork takes them.
    unsafe { libc::pthread_atfork(Some(prepare), Some(parent), Some(child)) }
}

#[cfg(not(unix))]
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

#[cfg(all(target_os = "windows", not(miri)))]
pub(crate) fn thread_stack() -> (usize, usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low_limit: *mut usize, high_limit: *mut usize);
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the calling thread's stack bounds into the two locals.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    (low, high)
}

#[cfg(all(unix, not(target_vendor = "apple"), not(miri)))]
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

/// Without its bounds the stack cannot be scanned (Unix) or checked (WASI):
/// stop rather than run with an unbounded sentinel.
#[cfg(all(any(all(unix, not(target_vendor = "apple")), target_family = "wasm"), not(miri)))]
#[cold]
fn no_stack_bounds() -> ! {
    eprintln!("robigo: cannot determine the bounds of the thread's stack");
    std::process::abort();
}

/// See the Linux [`thread_stack`]. On `wasm32`, `wasm-ld`'s linear shadow
/// stack spans `[__stack_low, __stack_high)` and grows downward toward
/// `__stack_low`. Reporting those bounds gives `R_CheckStack` a real limit so
/// deep R recursion raises `CStackOverflowError` instead of underflowing
/// address 0.
#[cfg(all(target_family = "wasm", not(miri)))]
pub(crate) fn thread_stack() -> (usize, usize) {
    // SAFETY: `wasm-ld` defines `__stack_low` and `__stack_high` as linker
    // symbols marking the linear shadow stack bounds; we only take their
    // addresses via `addr_of!` (never dereferencing address 0).
    unsafe extern "C" {
        static __stack_low: u8;
        static __stack_high: u8;
    }
    let lo = std::ptr::addr_of!(__stack_low) as usize;
    let hi = std::ptr::addr_of!(__stack_high) as usize;
    if hi <= lo {
        no_stack_bounds();
    }
    (lo, hi)
}

#[cfg(unix)]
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
        let sym = if !info.dli_sname.is_null() && info.dli_saddr as usize == f {
            CStr::from_ptr(info.dli_sname).to_string_lossy().into_owned()
        } else {
            format!("+{:#x}", f - info.dli_fbase as usize)
        };
        (lib, sym)
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn routine_name(f: usize) -> (String, String) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExA(flags: u32, module_name: *const u8, ph_module: *mut *mut std::ffi::c_void) -> i32;
        fn GetModuleFileNameA(h_module: *mut std::ffi::c_void, filename: *mut u8, size: u32) -> u32;
    }
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    let mut hmod: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `GetModuleHandleExA` with `FROM_ADDRESS | UNCHANGED_REFCOUNT`
    // only queries the loader table without incrementing refcount.
    let ok = unsafe {
        GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            f as *const u8,
            &mut hmod,
        )
    };
    if ok == 0 || hmod.is_null() {
        return ("?".into(), format!("{f:#x}"));
    }
    let mut buf = [0u8; 512];
    // SAFETY: `buf` is valid for `buf.len()` bytes of writes.
    let n = unsafe { GetModuleFileNameA(hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let lib = if n == 0 || n >= buf.len() {
        "?".to_string()
    } else {
        let path = String::from_utf8_lossy(&buf[..n]);
        let base = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
        base.strip_suffix(".dll")
            .or_else(|| base.strip_suffix(".DLL"))
            .or_else(|| base.strip_suffix(".exe"))
            .or_else(|| base.strip_suffix(".EXE"))
            .map(str::to_string)
            .unwrap_or(base)
    };
    (lib, format!("+{:#x}", f.saturating_sub(hmod as usize)))
}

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
#[cfg(all(unix, not(miri)))]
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

#[cfg(all(unix, not(miri)))]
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

#[cfg(all(unix, not(miri)))]
pub(crate) fn page_size() -> usize {
    #[allow(clippy::disallowed_methods)] // inputs: OS page size for heap image mapping, checked by the image header
    // SAFETY: sysconf reads a constant of the system.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(n).unwrap_or(0)
}

#[cfg(not(all(unix, not(miri))))]
pub(crate) fn page_size() -> usize {
    0
}

/// Advise the operating system that the physical pages backing
/// `[ptr, ptr + len)` are no longer needed (`madvise(MADV_DONTNEED)`). The
/// virtual mapping stays valid and subsequent reads return zero-filled pages
/// on anonymous mappings. No-op when `len == 0` or on non-Unix, WebAssembly,
/// and Miri targets.
///
/// # Safety
/// `[ptr, ptr + len)` must be page-aligned and lie within a live private
/// writable allocation owned by the caller whose contents in that range are
/// no longer needed.
#[cfg(all(unix, not(miri)))]
#[allow(unsafe_code)]
pub(crate) unsafe fn release_pages(ptr: *mut u8, len: usize) {
    if len == 0 {
        return;
    }
    // SAFETY: the caller's contract: `[ptr, ptr + len)` is a page-aligned dead
    // range of a live heap block; `MADV_DONTNEED` drops physical backing pages
    // while keeping the virtual mapping intact.
    unsafe {
        let _ = libc::madvise(ptr.cast::<libc::c_void>(), len, libc::MADV_DONTNEED);
    }
}

/// # Safety
/// Matches the Unix [`release_pages`] contract; no-op on this target.
#[cfg(not(all(unix, not(miri))))]
#[allow(unsafe_code)]
pub(crate) unsafe fn release_pages(_ptr: *mut u8, _len: usize) {}

/// # Safety
/// The range is page-aligned, inside one mapping [`map_file`] made, and
/// nothing reads or writes it again.
#[cfg(all(unix, not(miri)))]
pub(crate) unsafe fn unmap(p: *mut u8, len: usize) {
    // SAFETY: the caller's contract.
    unsafe { libc::munmap(p as *mut libc::c_void, len) };
}

#[cfg(all(unix, not(miri)))]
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

#[cfg(all(target_os = "windows", not(miri)))]
pub(crate) fn object_base(addr: usize) -> Option<usize> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExA(flags: u32, module_name: *const u8, ph_module: *mut *mut std::ffi::c_void) -> i32;
    }
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    let mut hmod: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `GetModuleHandleExA` with `FROM_ADDRESS | UNCHANGED_REFCOUNT`
    // queries the loader table only.
    let ok = unsafe {
        GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr as *const u8,
            &mut hmod,
        )
    };
    if ok == 0 || hmod.is_null() { None } else { Some(hmod as usize) }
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
#[allow(clippy::disallowed_methods)] // inputs: unique temp suffix for image publish, renamed away
pub(crate) fn temp_tag() -> u64 {
    std::process::id() as u64
}

#[cfg(target_family = "wasm")]
#[allow(clippy::disallowed_methods)] // inputs: unique temp suffix for image publish, renamed away
pub(crate) fn temp_tag() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}
