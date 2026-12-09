//! What the heap asks of the operating system, one function per question,
//! each with its native (unix) and WebAssembly (wasm32-wasip1) answer. The
//! rest of the crate calls only these: no `libc` call outside this module
//! but the locks (`arena.rs`, `fork.rs`) and `heapsize.rs`'s memory size,
//! which WASI's libc has as well.
//!
//! WASI has one thread, no `fork`, no memory protection, no shared
//! libraries and no clock for a process's system or children's time; each
//! function says what it does there.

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
