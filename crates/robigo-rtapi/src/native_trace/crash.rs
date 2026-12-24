use super::capture::{self, Block, Frames, Grab};
use super::render::{self, Fixed};
use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::fmt::Write;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};

const SIGNALS: [c_int; 4] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGABRT];

const ALT_STACK: usize = 1 << 20;

#[cfg(feature = "native-trace-dwarf")]
const CHILD_WAIT_MS: u32 = 10_000;

struct Old(UnsafeCell<[MaybeUninit<libc::sigaction>; 4]>);

// SAFETY: written only by install, each slot before its handler is set;
// read only by the handler afterwards.
unsafe impl Sync for Old {}

static OLD: Old = Old(UnsafeCell::new([MaybeUninit::uninit(); 4]));

static BUSY: AtomicBool = AtomicBool::new(false);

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

fn name(sig: c_int) -> &'static str {
    match sig {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGBUS => "SIGBUS",
        libc::SIGILL => "SIGILL",
        libc::SIGABRT => "SIGABRT",
        _ => "signal",
    }
}

/// # Safety
/// `info` and `uc` are the kernel's for this delivery.
unsafe fn report(sig: c_int, info: *mut libc::siginfo_t, uc: *mut c_void) {
    // SAFETY: the caller's contract; x86-64 Linux's ucontext_t.
    let (pc, sp, addr) = unsafe {
        let r = &(*uc.cast::<libc::ucontext_t>()).uc_mcontext.gregs;
        (r[libc::REG_RIP as usize] as usize, r[libc::REG_RSP as usize] as usize, (*info).si_addr() as usize)
    };
    let mut frames = Frames::new();
    let fetch = sig == libc::SIGSEGV && addr == pc;
    if !fetch {
        let mut g = Grab::new();
        g.fill();
        match g.from(pc) {
            Some(pcs) => frames.extend(pcs),
            None => frames.push(pc),
        }
    } else {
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

#[cfg(feature = "native-trace-dwarf")]
fn with_lines(head: &str, pcs: &[usize]) -> bool {
    unsafe extern "C" {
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
