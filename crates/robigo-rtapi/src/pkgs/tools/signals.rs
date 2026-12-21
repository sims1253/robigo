//! Pure-Rust port of GNU R's `tools/src/signals.c`: `ps_kill`, `ps_sigs`,
//! and `ps_priority`.

use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, Lgl, RResult, Root, Scope, Sexp};

/// `.Call(C_ps_kill, pid, signal)`
// R: tools/src/signals.c:ps_kill
#[cold]
pub(crate) fn ps_kill(cx: &mut Cx, s: Scope<'_>, spid: Root<'_>, ssignal: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let signal = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, ssignal)?;
    let sspid = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, spid, INTSXP, o))?;
    let Some(v) = sspid.bind(cx).as_vector::<i32>() else {
        return Err(cx.error("unsupported ALTREP integer vector"));
    };
    let pids: Vec<i32> = (0..v.len()).map(|i| v.get(i)).collect();
    let mut res = Vec::with_capacity(pids.len());
    for pid in pids {
        #[cfg_attr(not(any(unix, windows)), allow(unused_mut))]
        let mut ok = 0i32;
        if signal != NA_INTEGER && pid > 0 {
            #[cfg(unix)]
            {
                // SAFETY: POSIX kill(2) with validated positive pid and signal number.
                if unsafe { libc::kill(pid as libc::pid_t, signal) } == 0 {
                    ok = 1;
                }
            }
            #[cfg(windows)]
            {
                // R: tools/src/signals.c:ps_kill (Windows TerminateProcess for SIGTERM/SIGKILL)
                if signal == libc::SIGTERM || signal == 9 {
                    #[link(name = "kernel32")]
                    unsafe extern "system" {
                        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
                        fn TerminateProcess(handle: *mut std::ffi::c_void, code: u32) -> i32;
                        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
                    }
                    const PROCESS_TERMINATE: u32 = 0x0001;
                    // SAFETY: Win32 OpenProcess/TerminateProcess/CloseHandle on validated positive pid.
                    unsafe {
                        let h = OpenProcess(PROCESS_TERMINATE, 0, pid as u32);
                        if !h.is_null() {
                            if TerminateProcess(h, 1) != 0 {
                                ok = 1;
                            }
                            CloseHandle(h);
                        }
                    }
                }
            }
        }
        res.push(Lgl(ok));
    }
    crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))
}

/// `.Call(C_ps_priority, pid, value)`
// R: tools/src/signals.c:ps_priority
#[cold]
pub(crate) fn ps_priority(cx: &mut Cx, s: Scope<'_>, spid: Root<'_>, svalue: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let val = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, svalue)?;
    let sspid = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, spid, INTSXP, o))?;
    let Some(v) = sspid.bind(cx).as_vector::<i32>() else {
        return Err(cx.error("unsupported ALTREP integer vector"));
    };
    let pids: Vec<i32> = (0..v.len()).map(|i| v.get(i)).collect();
    let mut res = Vec::with_capacity(pids.len());
    for pid in pids {
        if pid <= 0 {
            res.push(NA_INTEGER);
            continue;
        }
        #[cfg(unix)]
        let prio = {
            robigo_rtcore::clib::set_errno(0);
            // SAFETY: POSIX getpriority/setpriority; clear errno first because -1 is a valid niceness.
            let p = unsafe { libc::getpriority(libc::PRIO_PROCESS, pid as libc::id_t) };
            if robigo_rtcore::clib::errno() != 0 {
                NA_INTEGER
            } else {
                if val != NA_INTEGER {
                    // SAFETY: POSIX setpriority with validated positive pid.
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, val) };
                }
                p
            }
        };
        #[cfg(not(unix))]
        let prio = {
            let _ = val;
            NA_INTEGER
        };
        res.push(prio);
    }
    crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))
}

/// `.Call(C_ps_sigs, signo)`
// R: tools/src/signals.c:ps_sigs
#[cold]
pub(crate) fn ps_sigs(cx: &mut Cx, s: Scope<'_>, signo: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let sig = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, signo)?;
    #[cfg(unix)]
    let res = match sig {
        1 => libc::SIGHUP,
        2 => libc::SIGINT,
        3 => libc::SIGQUIT,
        9 => libc::SIGKILL,
        15 => libc::SIGTERM,
        17 => libc::SIGSTOP,
        18 => libc::SIGTSTP,
        19 => libc::SIGCONT,
        20 => libc::SIGCHLD,
        30 => libc::SIGUSR1,
        31 => libc::SIGUSR2,
        _ => NA_INTEGER,
    };
    #[cfg(not(unix))]
    let res = match sig {
        2 => robigo_rtcore::clib::SIGINT,
        9 => 9,
        15 => robigo_rtcore::clib::SIGTERM,
        _ => NA_INTEGER,
    };
    crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
}
