//! Platform-level session helpers: calling-thread stack bounds, process C-stack
//! globals initialization/reading (`R_CStackStart`/`R_CStackLimit`), and
//! `SIGINT` / Windows console Ctrl-C installation.

use crate::session::CStack;
use std::sync::atomic::Ordering::Relaxed;

/// The calling thread's stack bounds `(low, high)` (stack grows down).
pub fn stack_bounds() -> Option<(usize, usize)> {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: reads the calling thread's stack top and size on Darwin.
        #[allow(unsafe_code)]
        let (hi, size) = unsafe {
            let me = libc::pthread_self();
            (libc::pthread_get_stackaddr_np(me) as usize, libc::pthread_get_stacksize_np(me))
        };
        let lo = hi.saturating_sub(size);
        (hi > lo).then_some((lo, hi))
    }
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        // SAFETY: an all-zero pthread_attr_t is storage for pthread_getattr_np
        // to fill; it is read only after that succeeded, and destroyed then.
        #[allow(unsafe_code)]
        unsafe {
            let mut attr: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
                return None;
            }
            let mut addr: *mut libc::c_void = std::ptr::null_mut();
            let mut size: libc::size_t = 0;
            let ok = libc::pthread_attr_getstack(&attr, &mut addr, &mut size) == 0;
            libc::pthread_attr_destroy(&mut attr);
            ok.then_some((addr as usize, addr as usize + size))
        }
    }
    #[cfg(windows)]
    {
        #[allow(unsafe_code)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        }
        let (mut lo, mut hi) = (0usize, 0usize);
        // SAFETY: `GetCurrentThreadStackLimits` writes the current thread's stack bounds.
        #[allow(unsafe_code)]
        unsafe {
            GetCurrentThreadStackLimits(&mut lo, &mut hi);
        }
        (hi > lo).then_some((lo, hi))
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Populate `robigo_rtcore`'s process C-stack globals (`R_CStackStart`,
/// `R_CStackLimit`) from the calling thread's stack bounds and (on Unix) soft
/// `RLIMIT_STACK`. Called by embedding front ends during `Rf_initialize_R` so
/// the host can inspect or override them before `setup_Rmainloop`.
pub fn init_cstack_globals() {
    #[cfg(unix)]
    {
        // SAFETY: getrlimit fills a stack local.
        #[allow(unsafe_code)]
        let mut rlim: libc::rlimit = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        #[allow(unsafe_code)]
        if unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut rlim) } == 0 && rlim.rlim_cur != libc::RLIM_INFINITY {
            robigo_rtcore::R_CStackLimit.store(rlim.rlim_cur as usize, Relaxed);
        }
    }
    match stack_bounds() {
        Some((lo, hi)) => {
            robigo_rtcore::R_CStackStart.store(hi, Relaxed);
            #[cfg(windows)]
            robigo_rtcore::R_CStackLimit.store(hi.saturating_sub(lo), Relaxed);
            #[cfg(not(windows))]
            let _ = lo;
        }
        None => {
            robigo_rtcore::R_CStackStart.store(usize::MAX, Relaxed);
            robigo_rtcore::R_CStackLimit.store(usize::MAX, Relaxed);
        }
    }
}

/// Snapshot `R_CStackStart` and `R_CStackLimit` as left by an embedding host
/// between `Rf_initialize_R` and `setup_Rmainloop`.
pub fn read_cstack_globals() -> CStack {
    CStack { start: robigo_rtcore::R_CStackStart.load(Relaxed), limit: robigo_rtcore::R_CStackLimit.load(Relaxed) }
}

/// GNU R's `handleInterrupt` (main.c), the SIGINT handler:
/// `R_interrupts_pending = 1`, which the next poll takes.
#[cfg(any(unix, windows))]
extern "C" fn handle_interrupt(_sig: libc::c_int) {
    robigo_rtcore::note_sigint();
}

#[cfg(windows)]
#[allow(unsafe_code)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    if ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT {
        robigo_rtcore::note_sigint();
        1 // handled
    } else {
        0 // pass to next handler
    }
}

/// `setup_Rmainloop`'s `if (signal(SIGINT, handleInterrupt) == SIG_IGN)
/// signal(SIGINT, SIG_IGN)`: `SIGINT` is the user interrupt, unless the
/// process started with it ignored. On Windows, also register a console
/// Ctrl-C / Ctrl-Break handler via `SetConsoleCtrlHandler`.
// R: main.c:setup_Rmainloop
pub fn install_sigint() {
    #[cfg(windows)]
    {
        #[allow(unsafe_code)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        }
        // SAFETY: `console_ctrl_handler` performs only an atomic store.
        #[allow(unsafe_code)]
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
        }
    }
    #[cfg(any(unix, windows))]
    // SAFETY: the handler is async-signal-safe (one atomic store), and
    // signal() changes the process's disposition, which the session caller
    // granted to R.
    #[allow(unsafe_code)]
    unsafe {
        if libc::signal(libc::SIGINT, handle_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t)
            == libc::SIG_IGN
        {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
        }
    }
}
