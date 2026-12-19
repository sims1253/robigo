//! The crash handler: `SIGSEGV`, `SIGBUS`, `SIGILL` and `SIGABRT` print
//! the frames, then the signal's previous disposition takes over.
//!
//! Best effort, and what it relies on:
//!
//! - it runs on an alternate signal stack (1 MiB, mapped at [`install`]
//!   on the R thread only), so a C stack overflow there, whose fault comes
//!   with no stack left, is still reported. The handlers are process-wide:
//!   a crash on another thread (a native library's worker) runs on that
//!   thread's own stack, where an overflow cannot be reported, and shows
//!   no package frames from the isolate's chain (that thread has none);
//! - glibc's `backtrace` is not async-signal-safe only because its first
//!   call loads libgcc_s, which [`super::capture::preload`] did at start;
//!   libgcc's unwinder then reads unwind tables in place and steps over
//!   the kernel's signal frame. It also reads the code at a pc it has no
//!   table for, which faults again after a fault fetching that code (a
//!   call through a bad function pointer): then the walk starts from the
//!   caller instead, whose return address the call left at `rsp`;
//! - the frames of the package code around every export running come from
//!   the isolate's chain of C segments (plain loads; [`capture`]), so a
//!   fault inside an API function that a package passed a bad object
//!   shows the package's call;
//! - `dladdr1` and `dl_iterate_phdr` (the unwinder's, and the check of what
//!   may be read, [`capture::readable`]) take the dynamic loader's lock: a
//!   crash inside the loader (in `dlopen`, say) can hang the report;
//! - the text is formatted on the handler's stack (`core::fmt`, no
//!   allocation) and written with one `write`;
//! - file and line (the `native-trace-dwarf` feature) need allocation,
//!   which a handler must not do: a child made with `_Fork`, which is
//!   async-signal-safe, reads the DWARF and writes the record; the handler
//!   waits for it at most [`CHILD_WAIT_MS`] (then kills it, and waits at
//!   most a second more to reap it) and writes the record without source
//!   lines if it fails, hangs (a lock the crash left held is held in the
//!   child too) or does not write all of it;
//!
//! It disturbs nothing else: robigo installs no other handler of these
//! signals (its C stack check is `R_CStackLimit`'s, made before each call
//! deepens the stack, and the JIT uses no signals); the previous handler,
//! Rust's own stack-overflow report for `SIGSEGV`/`SIGBUS` or the default,
//! is put back before the handler returns: a fault re-executed gets its
//! original delivery again, and a signal whose delivery does not repeat
//! (`kill`, `sigqueue`, `abort`) is raised again, with new siginfo that
//! names this process as the sender. The four signals are blocked on the
//! reporting thread while the handler runs, so a second one there waits
//! for the report to end; a crash inside the report, or on another thread
//! meanwhile, is not reported (it finds the report busy and chains). Forked children inherit the handlers
//! and report with their own pid.

use super::capture::{self, Block, Frames, Grab};
use super::render::{self, Fixed};
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::fmt::Write;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};

/// The signals handled.
const SIGNALS: [c_int; 4] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGABRT];

/// The alternate signal stack's size (pages are touched only as used).
const ALT_STACK: usize = 1 << 20;

/// The longest the handler waits for the child that reads the DWARF.
#[cfg(feature = "native-trace-dwarf")]
const CHILD_WAIT_MS: u32 = 10_000;

/// Each signal's disposition before [`install`].
struct Old(UnsafeCell<[MaybeUninit<libc::sigaction>; 4]>);

// SAFETY: written only by install, each slot before its handler is set;
// read only by the handler afterwards.
unsafe impl Sync for Old {}

static OLD: Old = Old(UnsafeCell::new([MaybeUninit::uninit(); 4]));

/// A report is being (or was) written: a later crash only chains.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Map an alternate signal stack for this thread unless it has one as big,
/// and handle the crash signals that are not ignored.
///
/// # Safety
/// As [`super::init`]'s.
pub(super) unsafe fn install() {
    // SAFETY: stack_t and sigaction are plain C data; the calls get valid
    // pointers; the mapping is never unmapped (the stack serves the thread
    // until the process ends).
    unsafe {
        let mut cur: libc::stack_t = std::mem::zeroed();
        libc::sigaltstack(std::ptr::null(), &mut cur);
        if cur.ss_flags & libc::SS_DISABLE != 0 || cur.ss_size < ALT_STACK {
            let p = libc::mmap(
                std::ptr::null_mut(),
                ALT_STACK,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_STACK,
                -1,
                0,
            );
            if p != libc::MAP_FAILED {
                let ss = libc::stack_t { ss_sp: p, ss_flags: 0, ss_size: ALT_STACK };
                libc::sigaltstack(&ss, std::ptr::null_mut());
            }
        }
        let old = &mut *OLD.0.get();
        for (i, &sig) in SIGNALS.iter().enumerate() {
            let mut prev: libc::sigaction = std::mem::zeroed();
            libc::sigaction(sig, std::ptr::null(), &mut prev);
            old[i].write(prev);
            if prev.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handler as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            // (all four: a second crash signal waits for the report)
            libc::sigemptyset(&mut sa.sa_mask);
            for &s in &SIGNALS {
                libc::sigaddset(&mut sa.sa_mask, s);
            }
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

extern "C" fn handler(sig: c_int, info: *mut libc::siginfo_t, uc: *mut c_void) {
    // SAFETY: errno is the thread's; restored before returning.
    let errno = unsafe { *libc::__errno_location() };
    if !BUSY.swap(true, Ordering::SeqCst) {
        // SAFETY: the kernel's siginfo and ucontext for this signal.
        unsafe { report(sig, info, uc) };
    }
    // SAFETY: as above.
    unsafe { chain(sig, info) };
    // SAFETY: as above.
    unsafe { *libc::__errno_location() = errno };
}

/// The signal's name, as `kill -l` has it.
fn name(sig: c_int) -> &'static str {
    match sig {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGBUS => "SIGBUS",
        libc::SIGILL => "SIGILL",
        libc::SIGABRT => "SIGABRT",
        _ => "signal",
    }
}

/// Write the record: the signal, the fault address, the frames from the
/// interrupted pc up.
///
/// # Safety
/// `info` and `uc` are the kernel's for this delivery.
unsafe fn report(sig: c_int, info: *mut libc::siginfo_t, uc: *mut c_void) {
    // SAFETY: the caller's contract; x86-64 Linux's ucontext_t.
    let (pc, sp, addr) = unsafe {
        let r = &(*uc.cast::<libc::ucontext_t>()).uc_mcontext.gregs;
        (r[libc::REG_RIP as usize] as usize, r[libc::REG_RSP as usize] as usize, (*info).si_addr() as usize)
    };
    let mut frames = Frames::new();
    // a fault fetching the instruction at pc (si_addr is pc): a call
    // through a bad pointer, into no object or into data. Otherwise pc's
    // code was running and is readable (JIT code too, which is in no
    // object and has no unwind table: the walk ends there).
    let fetch = sig == libc::SIGSEGV && addr == pc;
    if !fetch {
        let mut g = Grab::new();
        g.fill();
        match g.from(pc) {
            Some(pcs) => frames.extend(pcs),
            None => frames.push(pc),
        }
    } else {
        // libgcc would read the code at pc (its signal-frame check) and
        // fault again. The call pushed its return address at rsp: the walk
        // goes on from the caller.
        frames.push(pc);
        // SAFETY: the kernel's ucontext; rsp is the thread's stack pointer
        // at the fault (a bad one faults again here, and the second fault
        // is not reported: BUSY).
        let b = unsafe {
            let r = &(*uc.cast::<libc::ucontext_t>()).uc_mcontext.gregs;
            Block {
                r15: r[libc::REG_R15 as usize] as usize,
                r14: r[libc::REG_R14 as usize] as usize,
                r13: r[libc::REG_R13 as usize] as usize,
                r12: r[libc::REG_R12 as usize] as usize,
                rbx: r[libc::REG_RBX as usize] as usize,
                rbp: r[libc::REG_RBP as usize] as usize,
                ra: *(sp as *const usize),
                cfa: sp + 8,
            }
        };
        capture::walk(&b, &mut frames);
    }
    // a fault inside an export's Rust code ends the walk at its stub: the
    // package code around every export running follows (from the thread's
    // own stack above the interrupted rsp, not this alternate stack)
    capture::segments(&mut frames, sp);
    let mut hb = [0u8; 256];
    let mut head = Fixed::new(&mut hb);
    #[allow(clippy::disallowed_methods)] // inputs: a trace header's pid, a diagnostic
    let _ = write!(head, "robigo native trace (pid {}): caught {} ({sig})", std::process::id(), name(sig));
    if sig == libc::SIGSEGV || sig == libc::SIGBUS {
        let _ = write!(head, ", fault address 0x{addr:x}");
    }
    let head = std::str::from_utf8(head.bytes()).unwrap_or("robigo native trace: caught a signal");
    #[cfg(feature = "native-trace-dwarf")]
    if with_lines(head, frames.as_slice()) {
        return;
    }
    let mut buf = [0u8; 32 * 1024];
    let mut w = Fixed::new(&mut buf);
    render::record(&mut w, head, frames.as_slice(), true, &mut render::NoLines);
    let _ = super::emit(w.bytes());
}

/// The record with source lines, by a child of `_Fork` (see the module
/// docs); false if it did not write it.
#[cfg(feature = "native-trace-dwarf")]
fn with_lines(head: &str, pcs: &[usize]) -> bool {
    unsafe extern "C" {
        /// glibc's async-signal-safe `fork` (unistd.h, glibc 2.34).
        fn _Fork() -> libc::pid_t;
    }
    // SAFETY: _Fork is async-signal-safe; the child only reads what this
    // process had, allocates in its own copy, and leaves by _exit.
    let pid = unsafe { _Fork() };
    if pid == 0 {
        let mut out = String::with_capacity(16 * 1024);
        render::record(&mut out, head, pcs, true, &mut super::dwarf::Resolver::default());
        let wrote = super::emit(out.as_bytes());
        // SAFETY: ends the child without running the parent's exit code;
        // nonzero if not all of it was written, so the parent writes the
        // record without source lines.
        unsafe { libc::_exit(if wrote { 0 } else { 1 }) };
    }
    if pid < 0 {
        return false;
    }
    let mut st: c_int = 0;
    for _ in 0..CHILD_WAIT_MS / 10 {
        // SAFETY: waitpid and nanosleep are async-signal-safe; valid pointers.
        let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
        if r == pid {
            return libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0;
        }
        if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
        let ts = libc::timespec { tv_sec: 0, tv_nsec: 10_000_000 };
        // SAFETY: as above.
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
    }
    // SAFETY: our own child. Killed, and reaped if it ends soon: polled,
    // so a child stuck in an uninterruptible sleep (an object file on a
    // hung mount) cannot hold the handler past a second bound.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
        for _ in 0..100 {
            if libc::waitpid(pid, &mut st, libc::WNOHANG) != 0 {
                break;
            }
            let ts = libc::timespec { tv_sec: 0, tv_nsec: 10_000_000 };
            libc::nanosleep(&ts, std::ptr::null_mut());
        }
    }
    false
}

/// Put the signal's previous disposition back and, for a signal that
/// returning does not raise again (one sent by `kill`, `raise`, `abort`),
/// raise it: it is blocked until the handler returns, then delivered there.
///
/// # Safety
/// `info` is the kernel's for this delivery; [`install`] ran.
unsafe fn chain(sig: c_int, info: *mut libc::siginfo_t) {
    let Some(i) = SIGNALS.iter().position(|&s| s == sig) else { return };
    // SAFETY: install wrote the slot before setting this handler; the
    // caller's contract for info.
    unsafe {
        let old = (*OLD.0.get())[i].assume_init_ref();
        libc::sigaction(sig, old, std::ptr::null_mut());
        // (abort's raise is a tgkill: SI_TKILL, below 0)
        if (*info).si_code <= 0 {
            libc::raise(sig);
        }
    }
}
