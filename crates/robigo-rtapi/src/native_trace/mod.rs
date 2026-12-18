//! `ROBIGO_NATIVE_TRACE`: an opt-in native backtrace, for debugging, when
//! an R error leaves package C code through the C API or when the process
//! crashes (issue #202; `docs/profiling.md`, "Native backtraces").
//!
//! Off by default: with the variable unset nothing is installed, nothing is
//! written, and robigo's output is GNU R's byte for byte. Set, it writes to
//! a stream of its own, never to stderr unless asked (stderr is GNU R's):
//!
//! - `1`: the file `robigo-native-trace.<pid>.log` in the working
//!   directory at start (a relative name is made absolute then), where a script's other output (and a core file) goes; the
//!   pid keeps two runs, or a run and its forked children's own runs, apart.
//! - `fd:N`: file descriptor N, already open (`fd:2` for stderr, `fd:3`
//!   with `3>trace.log` in the shell);
//! - anything else: a file of that name, appended to.
//!
//! `0` or an empty value is off. A file is opened at the first record (a
//! run that records nothing leaves none; that it could be created is
//! checked at start), with `O_APPEND`, and every record is one `write`, so
//! the records of forked children (`parallel::mcparallel`) land whole in
//! the parent's file, each naming its pid.
//!
//! What is traced:
//!
//! - **An exit from a C API export** ([`crate::entry::run_export`]): an
//!   `Rf_error`, `Rf_errorcall`, `R_signal_protect_error`, an accessor's
//!   type error, or an R error from `Rf_eval` of R code that C called; any
//!   exit (error, a handler's jump, a restart, an interrupt), labelled with
//!   its kind. The frames start at the C code that called the export, up to
//!   the native call that runs it, then the C code around each export
//!   further out (an `R_UnwindProtect` callback's caller, say), robigo's own
//!   frames between left out, at most [`MAX_FRAMES`]. They are taken before
//!   the export's `longjmp`, while the C frames are still there
//!   ([`capture`]).
//! - **A crash** ([`crash`]): `SIGSEGV`, `SIGBUS`, `SIGILL` or `SIGABRT`,
//!   on an alternate signal stack, then the signal's previous disposition.
//!
//! Each frame is the pc, the dynamic symbol `dladdr` finds with its offset,
//! and the object with the pc's offset in it; with the
//! `native-trace-dwarf` feature, the function, file and line from the
//! object's DWARF (`addr2line`), inlined calls included, when the object
//! has debug information (`-g`), and the `dladdr` line alone when it has
//! none. Release binaries and CI build without the feature: it adds a DWARF
//! reader (`addr2line`, `gimli`, `object`) the runtime otherwise has no use
//! for. Build with `cargo build --features robigo-rtapi/native-trace-dwarf`
//! (or `scripts/build.sh --features robigo-rtapi/native-trace-dwarf`) to
//! get source lines.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod capture;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod crash;
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "native-trace-dwarf"))]
mod dwarf;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod render;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use robigo_rtcore::ExitKind;
use robigo_rtcore::{Cx, RError};
use std::ffi::OsStr;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::ffi::{CString, c_int};
use std::os::unix::ffi::OsStrExt;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::OnceLock;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// The most frames a record shows.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) const MAX_FRAMES: usize = 64;

/// Whether traces are on: read on an export's exit path only, so with the
/// variable unset an export pays one load of this when it exits, and
/// nothing when it returns.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
static ARMED: AtomicBool = AtomicBool::new(false);

/// The trace stream's file descriptor (-1 until a file is opened).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
static FD: AtomicI32 = AtomicI32::new(-1);

/// The file to open at the first record.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
static PATH: OnceLock<CString> = OnceLock::new();

/// Where `ROBIGO_NATIVE_TRACE`'s value sends the records.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sink {
    Off,
    /// The default file, `robigo-native-trace.<pid>.log`.
    Default,
    Fd(i32),
    File(Vec<u8>),
}

/// `ROBIGO_NATIVE_TRACE`'s value, read.
pub(crate) fn parse(v: Option<&OsStr>) -> Sink {
    let Some(v) = v else { return Sink::Off };
    match v.as_bytes() {
        b"" | b"0" => Sink::Off,
        b"1" => Sink::Default,
        b => match b.strip_prefix(b"fd:").and_then(|n| std::str::from_utf8(n).ok()?.parse::<i32>().ok()) {
            Some(n) if n >= 0 => Sink::Fd(n),
            _ => Sink::File(b.to_vec()),
        },
    }
}

/// Traces are on.
#[inline(always)]
pub(crate) fn armed() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        ARMED.load(Ordering::Relaxed)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        false
    }
}

/// Read `ROBIGO_NATIVE_TRACE` and, when it is set, open its stream and
/// install the crash handlers. Called once by the front end, before R
/// starts; a stream that cannot be opened is said on stderr (the variable
/// asked for traces) and leaves traces off.
///
/// # Safety
/// Called on the thread that runs R, before any other thread exists: it
/// sets that thread's alternate signal stack and the process's handlers of
/// the crash signals.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub unsafe fn init() {
    let sink = parse(robigo_inputs::var_os("ROBIGO_NATIVE_TRACE").as_deref());
    match prepare(&sink) {
        Ok(Some(Stream::Fd(fd))) => FD.store(fd, Ordering::Relaxed),
        Ok(Some(Stream::File(path))) => {
            let _ = PATH.set(path);
        }
        Ok(None) => return,
        Err(m) => {
            eprintln!("robigo: ROBIGO_NATIVE_TRACE: {m}; native traces are off");
            return;
        }
    }
    capture::preload();
    // SAFETY: the caller's contract.
    unsafe { crash::install() };
    ARMED.store(true, Ordering::Relaxed);
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub unsafe fn init() {
    if parse(robigo_inputs::var_os("ROBIGO_NATIVE_TRACE").as_deref()) != Sink::Off {
        eprintln!("robigo: ROBIGO_NATIVE_TRACE is only supported on x86_64 Linux; native traces are off");
    }
}

/// The stream a sink names, checked.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
enum Stream {
    Fd(i32),
    File(CString),
}

/// The sink's stream: a descriptor that is open, or a file that can be
/// opened for writing (it exists and is writable, or its directory is).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(clippy::disallowed_methods)] // inputs: the trace's own log file and its name, a diagnostic no R code sees
fn prepare(sink: &Sink) -> Result<Option<Stream>, String> {
    let path = match sink {
        Sink::Off => return Ok(None),
        Sink::Fd(n) => {
            // SAFETY: fcntl(F_GETFD) of any number only reads the table.
            if unsafe { libc::fcntl(*n, libc::F_GETFD) } < 0 {
                return Err(format!("file descriptor {n} is not open"));
            }
            return Ok(Some(Stream::Fd(*n)));
        }
        Sink::Default => format!("robigo-native-trace.{}.log", std::process::id()).into_bytes(),
        Sink::File(p) => p.clone(),
    };
    // absolute now: the file is opened at the first record, after R code
    // may have changed the working directory (setwd(tempdir()), which goes
    // at exit)
    let path = if path.starts_with(b"/") {
        path
    } else {
        let cwd =
            std::env::current_dir().map_err(|e| format!("cannot open '{}': {e}", String::from_utf8_lossy(&path)))?;
        [cwd.as_os_str().as_bytes(), b"/", &path].concat()
    };
    let shown = String::from_utf8_lossy(&path).into_owned();
    let dir = match path.iter().rposition(|&b| b == b'/') {
        Some(0) => b"/".to_vec(),
        Some(i) => path[..i].to_vec(),
        None => b".".to_vec(),
    };
    let c = CString::new(path).map_err(|_| format!("cannot open '{shown}': the name has a NUL"))?;
    let d = CString::new(dir).map_err(|_| format!("cannot open '{shown}': the name has a NUL"))?;
    // SAFETY: NUL-terminated names.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated name and valid `stat` buffer.
    if unsafe { libc::stat(c.as_ptr(), &mut st) } == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
        return Err(format!("cannot open '{shown}': {}", std::io::Error::from_raw_os_error(libc::EISDIR)));
    }
    // SAFETY: NUL-terminated names.
    let ok = unsafe {
        libc::access(c.as_ptr(), libc::W_OK) == 0
            || (std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
                && libc::access(d.as_ptr(), libc::W_OK | libc::X_OK) == 0)
    };
    if !ok {
        return Err(format!("cannot open '{shown}': {}", std::io::Error::last_os_error()));
    }
    Ok(Some(Stream::File(c)))
}

/// The stream's descriptor, the file opened at the first record
/// (`O_APPEND`; close-on-exec, so that `system()`'s commands do not inherit
/// it). Async-signal-safe: `open`, and atomics.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(clippy::disallowed_methods)] // inputs: the trace's own log file, a diagnostic no R code sees
fn stream() -> i32 {
    let fd = FD.load(Ordering::Acquire);
    if fd >= 0 {
        return fd;
    }
    let Some(path) = PATH.get() else { return -1 };
    // SAFETY: a NUL-terminated name; the flags and mode are plain values.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    };
    if fd < 0 {
        return -1;
    }
    match FD.compare_exchange(-1, fd, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => fd,
        Err(other) => {
            // SAFETY: our own descriptor, unused.
            unsafe { libc::close(fd) };
            other
        }
    }
}

/// Write one record whole (async-signal-safe: [`stream`], `write` and the
/// signal-mask calls of [`write_all`]); whether all of it was written.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn emit(bytes: &[u8]) -> bool {
    let fd = stream();
    fd >= 0 && write_all(fd, bytes)
}

/// `bytes` to `fd` with `SIGPIPE` blocked: a pipe sink (`fd:N`) whose
/// reader is gone must not kill the process while it reports, in a crash
/// handler before the crash's own signal takes over. The write then fails
/// with `EPIPE`, and the `SIGPIPE` it made, pending while blocked, is taken
/// before the mask is put back, unless one was pending already (someone
/// else's, which stays). The thread's mask is `pthread_sigmask`'s;
/// `sigtimedwait` with a zero timeout is the kernel's `rt_sigtimedwait`
/// and does not wait (not on POSIX's list of async-signal-safe calls, but
/// a bare system call in glibc). Two edges remain: `sigpending` sees the
/// process's pending signals too, so with one pending there ours is kept
/// and delivered as well; and another thread's `SIGPIPE` sent to this
/// thread between the two calls merges with ours and is taken with it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn write_all(fd: c_int, bytes: &[u8]) -> bool {
    // SAFETY: sigset_t is plain C data the sig* calls fill; the masks are
    // this thread's own, put back before returning.
    let (pipe, old, was_pending) = unsafe {
        let mut pipe: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        let mut pending: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut pipe);
        libc::sigaddset(&mut pipe, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &pipe, &mut old);
        libc::sigemptyset(&mut pending);
        libc::sigpending(&mut pending);
        (pipe, old, libc::sigismember(&pending, libc::SIGPIPE) == 1)
    };
    let mut rest = bytes;
    let mut broke = false;
    while !rest.is_empty() {
        // SAFETY: a valid buffer of rest.len() bytes.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if n < 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EPIPE) => broke = true,
                _ => {}
            }
        }
        if n <= 0 {
            break;
        }
        rest = &rest[n as usize..];
    }
    // SAFETY: as above; a zero timeout does not wait.
    unsafe {
        if broke && !was_pending {
            let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            libc::sigtimedwait(&pipe, std::ptr::null_mut(), &zero);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
    }
    rest.is_empty()
}

/// An exit leaving C code through an export: the record of its kind, its
/// message (an error's), and the C frames that called the export.
///
/// `lo` is the export's `lo` ([`crate::entry::run`]): the callee-saved
/// registers its machine entry pushed, then the return address into C.
/// Its segment is the innermost closed one, which [`capture::segments`]
/// walks with the outer ones.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cold]
#[inline(never)]
pub(crate) fn export_exit(cx: &Cx, e: &RError, lo: usize) {
    // every export running (the chain's innermost is this one), so a
    // callback's error shows the package code around the API call that
    // ran it (R_UnwindProtect's, R_ToplevelExec's) too
    let mut frames = capture::Frames::new();
    // (this frame's address: the live frames, the chain's nodes among
    // them, are above it)
    let here = 0u8;
    capture::segments(&mut frames, std::hint::black_box(&raw const here) as usize);
    if frames.as_slice().is_empty() {
        // (no chain to read: the caller's return address alone)
        // SAFETY: lo + 48 is the stub's return address slot, in the C
        // frame above the export (entry::run_export's contract).
        frames.push(unsafe { *((lo + 48) as *const usize) });
    }
    let info = cx.exit_info(e);
    let kind = match info.kind {
        ExitKind::Error => "error",
        ExitKind::Jump => "jump",
        ExitKind::Restart => "restart",
        ExitKind::Interrupt => "interrupt",
        ExitKind::Exec => "exec",
    };
    #[allow(clippy::disallowed_methods)] // inputs: the pid in a trace's header, a diagnostic no R code sees
    let mut head = format!("robigo native trace (pid {}): {kind} leaving C code through the C API", std::process::id());
    if info.kind == ExitKind::Error {
        let (v, _, _) = cx.exit_objects(e);
        if let Some(s) = v.as_vector::<robigo_rtcore::Char<'_>>()
            && s.len() == 1
        {
            head.push_str(": ");
            head.push_str(String::from_utf8_lossy(s.get(0).bytes()).trim_end());
        }
    }
    let mut out = String::with_capacity(4096);
    render::record(&mut out, &head, frames.as_slice(), false, &mut render::lines());
    emit(out.as_bytes());
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub(crate) fn export_exit(_cx: &Cx, _e: &RError, _lo: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_name_the_sink() {
        let p = |s: &str| parse(Some(OsStr::new(s)));
        assert_eq!(parse(None), Sink::Off);
        assert_eq!(p(""), Sink::Off);
        assert_eq!(p("0"), Sink::Off);
        assert_eq!(p("1"), Sink::Default);
        assert_eq!(p("fd:2"), Sink::Fd(2));
        assert_eq!(p("fd:x"), Sink::File(b"fd:x".to_vec()));
        assert_eq!(p("fd:-1"), Sink::File(b"fd:-1".to_vec()));
        assert_eq!(p("/tmp/t.log"), Sink::File(b"/tmp/t.log".to_vec()));
    }
}
