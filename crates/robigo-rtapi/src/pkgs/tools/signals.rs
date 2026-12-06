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
        let mut ok = 0i32;
        if signal != NA_INTEGER && pid > 0 {
            // SAFETY: POSIX kill(2) with validated positive pid and signal number.
            if unsafe { libc::kill(pid as libc::pid_t, signal) } == 0 {
                ok = 1;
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
        robigo_rtcore::clib::set_errno(0);
        // SAFETY: POSIX getpriority/setpriority; clear errno first because -1 is a valid niceness.
        let p = unsafe { libc::getpriority(libc::PRIO_PROCESS, pid as libc::id_t) };
        let prio = if robigo_rtcore::clib::errno() != 0 {
            NA_INTEGER
        } else {
            if val != NA_INTEGER {
                // SAFETY: POSIX setpriority with validated positive pid.
                unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, val) };
            }
            p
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
    crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
}
