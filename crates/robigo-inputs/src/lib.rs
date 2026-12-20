//! robigo-inputs: the one way the runtime reads the process's outside
//! world, and the record of what a start read (G6's start image, stage 0:
//! `docs/namespace-snapshot.md`, "The boundary and the key").
//!
//! Every read of process state by the runtime crates (robigo-heap,
//! robigo-rtcore, robigo-rtbuiltins, robigo-rt, robigo-rtapi) goes through
//! a function of this crate: the environment ([`var_os`], [`vars_os`]),
//! the file system ([`read`], [`open`], [`metadata`], [`file_info`],
//! [`access`], [`writeable_dir`], [`exists`], [`read_dir`], [`current_dir`], ...), the clock, the process id and
//! randomness ([`instant`], [`system_time`], [`unix_time`], [`pid`],
//! [`volatile`]), terminals ([`is_terminal`]), the C library's locales
//! ([`newlocale`]), the host and the account databases ([`uname`],
//! [`login_name`], [`passwd`], [`group_name`]) and `glob` ([`glob`]).
//! Each runtime crate's `clippy.toml` disallows the `std`
//! and `libc` functions these replace, so a new direct read is a lint
//! error unless its site says why it is no input (an
//! `#[allow(clippy::disallowed_methods)]` with an `// inputs:` reason,
//! which `scripts/check-start-inputs.py` requires).
//!
//! The crates robigo publishes (robigo-syntax, robigo-numerics,
//! robigo-text) do not depend on this one, which is not published: they
//! make no read of their own that a start depends on. Their few reads
//! take what the runtime read through this crate (robigo-numerics'
//! `time_to_seed` its clock and process id, the RNG's re-seed its clock
//! seed) or read through a reader the runtime installs (robigo-syntax's
//! `set_env_reader`); their `clippy.toml` holds the same list.
//!
//! A start that records (`ROBIGO_START_INPUTS=FILE`) owns its record: a
//! [`StartInputs`], made by the front end before any other read and handed
//! to the start's isolate. While it records, each read made on its thread
//! adds an [`Entry`] to its [`Record`] (reads on other threads, another
//! isolate's, are not its inputs); at each boundary
//! ([`StartInputs::boundary`]: after `.OptRequireMethods`, after the whole
//! start) the record so far is written to FILE ([`record`]'s format).
//! While no start records, a read costs one relaxed atomic load more than
//! the call it wraps.
//!
//! What a start writes is not its input: a variable it sets
//! ([`set_var`], [`note_env_written`]) is no input when read after, and a
//! file it creates ([`note_path_written`]) neither. The record keeps an
//! input's first observation.
//!
//! The instrument's own variables, `ROBIGO_START_INPUTS`,
//! `ROBIGO_START_INPUTS_COMPARE` and `ROBIGO_START_INPUTS_COMPARE_EXEC`,
//! are read by [`StartInputs::from_env`] and never recorded.
//!
//! # Confidentiality of opt-in records
//!
//! When `ROBIGO_START_INPUTS` or `ROBIGO_START_INPUTS_COMPARE` is enabled,
//! the record file and comparison report store/print verbatim `argv` (when
//! `commandArgs()` is read) and read environment variable values. Do not
//! point `ROBIGO_START_INPUTS` at a shared location when secrets are passed
//! on the command line or in the environment.

#![deny(unsafe_code)]

pub mod record;
mod sys;

pub use record::{Comparison, Disposition, Entry, FileKind, Kind, Now, Owner, Record, Stat, Test};

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use sys::OsStrExt;

/// Whether a start's inputs can be recorded and compared on this platform:
/// on glibc Linux, whose locale names, loaded objects and link maps the
/// record names. Elsewhere (macOS, wasm32-wasip1) every gateway function
/// is the call it wraps and [`StartInputs::from_env`] turns nothing on.
pub const RECORDS: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

/// How many starts record in the process now ([`StartInputs`] that record
/// and have not passed their last boundary): the gateway's fast path, one
/// relaxed load when it is 0. It counts; it holds no recorder.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Monotonic counter for unique temporary record file names in [`StartInputs::boundary`].
static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The recording start of this thread: the one [`StartInputs`] made on
    /// it installs its session here. A read on another thread (another
    /// isolate's) is not this start's input and is not recorded.
    static CURRENT: RefCell<Option<Arc<Session>>> = const { RefCell::new(None) };
}

/// One start's recording, shared by its [`StartInputs`] (which owns it and
/// ends it) and the thread-local slot of the thread that made it (where
/// the gateway finds it).
struct Session {
    /// Whether the start still records: false after its last boundary or
    /// once its [`StartInputs`] is dropped.
    live: AtomicBool,
    /// The recorder, while `live`. Its lock is held only while an entry is
    /// added (nothing it calls records or takes another lock), so it is a
    /// leaf of the process's lock order (robigo-heap fork.rs).
    rec: Mutex<Option<Recorder>>,
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, Option<Recorder>> {
        self.rec.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// No more recording: the recorder dropped and the count taken down,
    /// once.
    fn end(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        }
        *self.lock() = None;
    }
}

/// The environment as the process received it: what a read of the whole
/// environment depends on (the variables the start sets itself come from
/// its other inputs).
fn received_env() -> Vec<(Vec<u8>, Vec<u8>)> {
    std::env::vars_os().map(|(n, v)| (n.into_encoded_bytes(), v.into_encoded_bytes())).collect()
}

struct Recorder {
    /// Where the record goes.
    out: PathBuf,
    record: Record,
    /// The sections written so far (one per boundary).
    sections: Vec<(String, Record)>,
    /// The environment as the process received it, as [`Entry::EnvAll`]
    /// counts and digests it.
    received: (usize, u64),
    /// Variables the process set or unset: no input after.
    env_written: HashSet<Vec<u8>>,
    /// Paths the process wrote: no input after.
    paths_written: HashSet<Vec<u8>>,
    /// The inodes of the files and directories the start read (opened for
    /// reading, listed, loaded): their access time may be the start's own
    /// doing after.
    inos_read: HashSet<u64>,
}

/// Whether reads made on this thread are being recorded now: one relaxed
/// load while no start records.
#[inline(always)]
pub fn recording() -> bool {
    ACTIVE.load(Ordering::Relaxed) != 0 && recording_here()
}

#[cold]
#[inline(never)]
fn recording_here() -> bool {
    CURRENT.try_with(|c| c.borrow().as_ref().is_some_and(|s| s.live.load(Ordering::Relaxed))).unwrap_or(false)
}

/// `f` on this thread's recorder, when there is one.
#[cold]
#[inline(never)]
fn with(f: impl FnOnce(&mut Recorder)) {
    let _ = CURRENT.try_with(|c| {
        if let Some(s) = c.borrow().as_ref()
            && let Some(r) = s.lock().as_mut()
        {
            f(r);
        }
    });
}

/// A start's inputs: the record of what it read (`ROBIGO_START_INPUTS`)
/// and the comparison with an earlier record
/// (`ROBIGO_START_INPUTS_COMPARE`). The start owns it: the front end makes
/// it first, before any other read, and hands it to the start's isolate
/// (`Cx::set_start_inputs`), whose boundaries ([`StartInputs::boundary`]) write the
/// record. While it records, the reads made on the thread that made it go
/// into its record, and no other thread's (another isolate's, an
/// embedder's) do; its last boundary or its drop ends the recording.
///
/// Opt-in record files (`ROBIGO_START_INPUTS`) and compare reports
/// (`ROBIGO_START_INPUTS_COMPARE`) include verbatim `argv` (when
/// `commandArgs()` runs before a boundary) and read environment variable
/// values. Recorded `cmd` and `dlopen` entries are not re-executed during
/// comparison unless `ROBIGO_START_INPUTS_COMPARE_EXEC=1` is also set.
pub struct StartInputs {
    /// The recording, when `ROBIGO_START_INPUTS` asked for one.
    session: Option<Arc<Session>>,
    /// What `ROBIGO_START_INPUTS_COMPARE` named, with the environment as
    /// the process received it and whether `ROBIGO_START_INPUTS_COMPARE_EXEC=1`
    /// opted in to replaying recorded `cmd`/`dlopen` entries, for
    /// [`StartInputs::compare_if_asked`].
    compare: Option<(PathBuf, Vec<(Vec<u8>, Vec<u8>)>, bool)>,
}

impl StartInputs {
    /// Reads `ROBIGO_START_INPUTS` (record this start's inputs into that
    /// file), `ROBIGO_START_INPUTS_COMPARE` (compare the inputs that
    /// file records with this start's, [`StartInputs::compare_if_asked`]),
    /// and `ROBIGO_START_INPUTS_COMPARE_EXEC=1` (explicit opt-in to replay
    /// recorded `cmd` and `dlopen` entries during comparison).
    /// The front end calls it first, on the thread the start runs on,
    /// before any other read; none of these variables is an input. An empty
    /// value is unset.
    pub fn from_env() -> StartInputs {
        let get = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty());
        let none = StartInputs { session: None, compare: None };
        if !RECORDS {
            for n in ["ROBIGO_START_INPUTS", "ROBIGO_START_INPUTS_COMPARE"] {
                if get(n).is_some() {
                    eprintln!("robigo: '{n}' is not implemented on this platform yet (only on glibc Linux)");
                }
            }
            return none;
        }
        let abs = |p: OsString| {
            let p = PathBuf::from(p);
            std::path::absolute(&p).unwrap_or(p)
        };
        let allow_exec = get("ROBIGO_START_INPUTS_COMPARE_EXEC").is_some_and(|v| v == "1");
        let compare = get("ROBIGO_START_INPUTS_COMPARE").map(|c| (abs(c), received_env(), allow_exec));
        let mut s = match get("ROBIGO_START_INPUTS") {
            Some(out) => StartInputs::record_into(abs(out)),
            None => none,
        };
        s.compare = compare;
        s
    }

    /// A start that records every read made on this thread from now on
    /// into `out` (written at each [`StartInputs::boundary`]). For
    /// [`StartInputs::from_env`] and tests; only where [`RECORDS`].
    pub fn record_into(out: PathBuf) -> StartInputs {
        if !RECORDS {
            panic!("robigo: a start's inputs are recorded only on glibc Linux");
        }
        let env = received_env();
        let received = record::env_digest(env.iter().map(|(n, v)| (n.as_slice(), v.as_slice())));
        // (the process's own binary and the objects loaded with it were read
        // before the start)
        let mut loaded = sys::loaded_objects();
        loaded.extend(sys::exe());
        let inos_read = loaded.iter().filter_map(|p| sys::probe(p, true).ok()).map(|s| s.ino).collect();
        let session = Arc::new(Session {
            live: AtomicBool::new(true),
            rec: Mutex::new(Some(Recorder {
                out,
                record: Record::new(),
                sections: Vec::new(),
                received,
                env_written: HashSet::new(),
                paths_written: HashSet::new(),
                inos_read,
            })),
        });
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        // (a start made before on this thread is replaced: it records no
        // more reads made here)
        CURRENT.with(|c| *c.borrow_mut() = Some(session.clone()));
        StartInputs { session: Some(session), compare: None }
    }

    /// Whether this start records now (before its last boundary).
    pub fn records(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.live.load(Ordering::Relaxed))
    }

    /// A boundary of the start (`docs/namespace-snapshot.md`): the shared
    /// objects loaded so far are added, and the record so far is written
    /// as the section `name`, after the sections before it (the whole file
    /// again, through a unique `create_new` temporary file renamed over it).
    /// After the `last` boundary nothing more is recorded. A file that
    /// cannot be written is reported on stderr; the start goes on.
    pub fn boundary(&self, name: &str, last: bool) {
        let Some(s) = self.session.as_ref().filter(|s| s.live.load(Ordering::Relaxed)) else { return };
        // Probe loaded objects outside the recorder lock so `s.lock()` stays
        // a fast leaf lock with no blocking I/O or syscalls under it.
        let libs: Vec<(Vec<u8>, record::Probe)> = sys::loaded_objects()
            .into_iter()
            .map(|l| {
                let probe = sys::probe(&l, true);
                (l, probe)
            })
            .collect();
        let (out, text) = {
            let mut g = s.lock();
            let Some(r) = g.as_mut() else { return };
            for (l, probe) in libs {
                r.record.add(Entry::Lib { path: l, probe });
            }
            r.sections.push((name.to_string(), r.record.clone()));
            (r.out.clone(), record::to_text(&r.sections))
        };
        // Write through an exclusive (`O_CREAT | O_EXCL`, mode 0600) temp file
        // with a unique suffix outside the lock, then atomically rename over `out`.
        if let Err(e) = write_record_atomic(&out, text.as_bytes()) {
            eprintln!("robigo: cannot write the start's inputs to '{}': {e}", out.display());
        }
        if last {
            s.end();
        }
    }

    /// When `ROBIGO_START_INPUTS_COMPARE=FILE` was set: every section of
    /// FILE compared with this process ([`Record::compare`]: the
    /// environment as the process received it, `given` the front end's
    /// settled values, the rest as the system has it now), one line per
    /// section on stderr, `robigo: start inputs BOUNDARY: same (N
    /// inputs)`, `... differ (K of N)` or `... cannot be snapshotted (K
    /// inputs)`, then a line per finding ([`Comparison::report`]). Where
    /// stage 2 will look for an image: after the front end's options,
    /// Renviron files and locale, before the isolate. Returns the
    /// comparisons, `None` when not asked.
    pub fn compare_if_asked(&self, given: &[(String, Vec<u8>)]) -> Option<Vec<(String, Comparison)>> {
        let (file, env, allow_exec) = self.compare.as_ref()?;
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("robigo: start inputs: cannot read '{}': {e}", file.display());
                return Some(Vec::new());
            }
        };
        let sections = match record::parse(&text) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{e}");
                return Some(Vec::new());
            }
        };
        let now = Now::new(env.clone(), given.to_vec()).with_allow_exec(*allow_exec);
        let mut out = Vec::new();
        for (b, r) in sections {
            let c = r.compare(&now);
            if c.same() {
                eprintln!("robigo: start inputs {b}: same ({} inputs)", c.entries);
            } else if !c.differ.is_empty() {
                eprintln!("robigo: start inputs {b}: differ ({} of {})", c.differ.len(), c.entries);
            } else {
                eprintln!("robigo: start inputs {b}: cannot be snapshotted ({} inputs)", c.blocking.len());
            }
            for l in c.report() {
                eprintln!("robigo:   {l}");
            }
            out.push((b, c));
        }
        Some(out)
    }
}

impl Drop for StartInputs {
    /// The start is over: nothing more is recorded for it.
    fn drop(&mut self) {
        if let Some(s) = &self.session {
            s.end();
        }
    }
}

/// Write `bytes` to `out` through a freshly created (`O_CREAT | O_EXCL`, mode
/// `0600` on Unix) temporary file in the same directory, then rename it into
/// place. Refuses any pre-existing entry (including a pre-placed symlink).
fn write_record_atomic(out: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let pid = sys::pid();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos();
    let mut last_err = None;
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut t = out.as_os_str().to_os_string();
        t.push(format!(".tmp.{pid}.{nanos:09}.{seq}"));
        let tmp = PathBuf::from(t);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        match opts.open(&tmp) {
            Ok(mut f) => {
                let res = f.write_all(bytes).and_then(|()| std::fs::rename(&tmp, out));
                if res.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                return res;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "could not create temporary file")))
}

// ---- recording ---------------------------------------------------------

fn note(r: &mut Recorder, e: Entry) {
    // a relative path makes the working directory an input, recorded
    // before it
    if e.path().is_some_and(|p| p.first() != Some(&b'/')) {
        r.record.add(Entry::Cwd { path: sys::cwd() });
    }
    r.record.add(e);
}

/// A path's `stat` recorded; `read`: the start read the file's content
/// (or listed the directory), which may move its access time.
fn note_probe(path: &[u8], follow: bool, probe: record::Probe, read: bool) {
    with(|r| {
        if read && let Ok(s) = &probe {
            r.inos_read.insert(s.ino);
        }
        if !r.paths_written.contains(path) {
            note(r, Entry::File { path: path.to_vec(), follow, probe });
        }
    });
}

/// A directory's inode, listed by the start.
fn note_dir_read(r: &mut Recorder, path: &[u8]) {
    if let Ok(s) = sys::probe(path, true) {
        r.inos_read.insert(s.ino);
    }
}

/// Every field of a path's `stat` (`file.info()`) recorded. An access
/// time the start may have moved itself (it read the same inode before) is
/// no comparable input: the entry leaves it out and a volatile one, which
/// blocks, names it.
fn note_info(path: &[u8], probe: record::OwnerProbe, at: &std::panic::Location<'_>) {
    with(|r| {
        if r.paths_written.contains(path) {
            return;
        }
        let moved = matches!(&probe, Ok(o) if r.inos_read.contains(&o.stat.ino));
        if !moved {
            note(r, Entry::Owner { path: path.to_vec(), atime: true, probe });
            return;
        }
        let probe = probe.map(|o| Owner { atime_ns: None, ..o });
        note(r, Entry::Owner { path: path.to_vec(), atime: false, probe });
        let what = format!(
            "the access time file.info() returned of {}, a file the start read before",
            String::from_utf8_lossy(path)
        );
        let site = format!("{}:{}", at.file(), at.line());
        r.record.add(Entry::Volatile { kind: Kind::Clock, what, site, disposition: Disposition::Blocks });
    });
}

/// A file read by code that does not read it through this crate (the C
/// library's `fopen`): its `stat` recorded.
#[inline]
pub fn note_file_read(path: &Path) {
    if recording() {
        note_file_read_slow(path);
    }
}

#[cold]
#[inline(never)]
fn note_file_read_slow(path: &Path) {
    let b = path.as_os_str().as_bytes();
    note_probe(b, true, sys::probe(b, true), true);
}

/// The answer to a question about a path recorded ([`Entry::Test`]): what
/// the caller saw, which a later start asks again.
#[cold]
#[inline(never)]
fn note_test(test: Test, path: &[u8], yes: bool) {
    with(|r| {
        if !r.paths_written.contains(path) {
            note(r, Entry::Test { test, path: path.to_vec(), yes });
        }
    });
}

/// `access(path, mode) == 0` (`mode` the C library's `F_OK`, `R_OK`,
/// `W_OK`, `X_OK` bits; false for a path with a NUL byte), recorded as
/// its answer: what `access(2)` answers from (the mode bits, the owner,
/// ACLs, the mount's flags, the process's ids and capabilities) is no input
/// beyond it.
#[inline]
pub fn access(path: &[u8], mode: libc::c_int) -> bool {
    let yes = sys::access(path, mode);
    if recording() {
        note_test(Test::Access(mode), path, yes);
    }
    yes
}

/// `R_isWriteableDir(path)`: `stat` says a directory and `access(path,
/// W_OK)` succeeds; recorded as its answer (the directory's times are no
/// input: the start may make its own files in it).
// R: sysutils.c:R_isWriteableDir
#[inline]
pub fn writeable_dir(path: &[u8]) -> bool {
    let yes = sys::test(Test::WriteableDir, path);
    if recording() {
        note_test(Test::WriteableDir, path, yes);
    }
    yes
}

/// The C library's `fopen(path, mode)` just ran with success `ok`:
/// - `w*` / `a*` (including `w+`, `a+`): truncates, creates or appends, so
///   the path is noted in `paths_written` only when `ok` is true;
/// - `r` / `r+`: records the file's `stat` (or absence), and for `r+` also
///   notes `paths_written` when `ok` is true.
///
/// Preserves the calling thread's `errno`. (Callers that hold only C pointers
/// check [`recording`] first, so the strings are not measured otherwise.)
#[inline]
pub fn note_fopen(path: &CStr, mode: &CStr, ok: bool) {
    if recording() {
        note_fopen_slow(path, mode, ok);
    }
}

#[cold]
#[inline(never)]
fn note_fopen_slow(path: &CStr, mode: &CStr, ok: bool) {
    sys::preserving_errno(|| {
        let m = mode.to_bytes();
        let p = Path::new(OsStr::from_bytes(path.to_bytes()));
        if m.first() == Some(&b'w') || m.first() == Some(&b'a') {
            if ok {
                note_path_written_slow(p);
            }
        } else {
            note_file_read_slow(p);
            if ok && m.contains(&b'+') {
                note_path_written_slow(p);
            }
        }
    });
}

/// A directory listed by code that does not list it through this crate (the
/// C API's `R_opendir`): its names recorded, unless the directory was
/// created by the start itself (`paths_written`).
#[inline]
pub fn note_dir_listed(path: &Path) {
    if recording() {
        note_dir_listed_slow(path);
    }
}

#[cold]
#[inline(never)]
fn note_dir_listed_slow(path: &Path) {
    let b = path_bytes(path);
    let listing = sys::listing(b);
    with(|r| {
        note_dir_read(r, b);
        if !r.paths_written.contains(b) {
            note(r, Entry::Dir { path: b.to_vec(), listing });
        }
    });
}

/// A path the process wrote or made (a file, a directory): no input when
/// read after.
#[inline]
pub fn note_path_written(path: &Path) {
    if recording() {
        note_path_written_slow(path);
    }
}

#[cold]
#[inline(never)]
fn note_path_written_slow(path: &Path) {
    with(|r| {
        r.paths_written.insert(path.as_os_str().as_bytes().to_vec());
    });
}

/// A variable the process set or unset by other means than [`set_var`]
/// and [`remove_var`] (the C library's `setenv`): no input when read after.
#[inline]
pub fn note_env_written(name: &[u8]) {
    if recording() {
        note_env_written_slow(name);
    }
}

#[cold]
#[inline(never)]
fn note_env_written_slow(name: &[u8]) {
    with(|r| {
        r.env_written.insert(name.to_vec());
    });
}

/// A variable read by code that does not read it through this crate (the
/// C library's own `getenv`, as `newlocale` does): its value recorded.
#[inline]
pub fn note_env_read(name: &[u8], value: Option<&[u8]>) {
    if recording() {
        note_env_read_slow(name, value);
    }
}

#[cold]
#[inline(never)]
fn note_env_read_slow(name: &[u8], value: Option<&[u8]>) {
    with(|r| {
        if !r.env_written.contains(name) {
            r.record.add(Entry::Env { name: name.to_vec(), value: value.map(<[u8]>::to_vec) });
        }
    });
}

/// What the front end settled before the start (an option, `R_HOME`, the
/// build id), which a later start compares with its own.
pub fn given(key: &str, value: &[u8]) {
    if recording() {
        with(|r| {
            r.record.add(Entry::Given { key: key.to_string(), value: Some(value.to_vec()) });
        });
    }
}

/// Why an input that cannot be compared was read, and what that means for
/// a snapshot ([`Disposition`]).
#[derive(Clone, Copy, Debug)]
pub struct Why {
    what: &'static str,
    disposition: Why2,
}

#[derive(Clone, Copy, Debug)]
enum Why2 {
    Blocks,
    Process(&'static str),
    Rebuilt(&'static str),
}

impl Why {
    /// The value may reach the session's state: the start cannot be
    /// snapshotted. `what` names the R call or the front end's step.
    pub const fn blocks(what: &'static str) -> Why {
        Why { what, disposition: Why2::Blocks }
    }

    /// The value stays in the process and never reaches the heap or the
    /// persisted state; `note` says how.
    pub const fn process(what: &'static str, note: &'static str) -> Why {
        Why { what, disposition: Why2::Process(note) }
    }

    /// Persisted state the front end makes again on every start; `note`
    /// says where.
    pub const fn rebuilt(what: &'static str, note: &'static str) -> Why {
        Why { what, disposition: Why2::Rebuilt(note) }
    }
}

/// An input that cannot be compared next time, read at the caller's site
/// (for reads this crate does not make itself: the C library's `rand`,
/// `getrusage`, a password database lookup, ...).
#[track_caller]
#[inline]
pub fn volatile(kind: Kind, why: Why) {
    if recording() {
        note_volatile(kind, why, std::panic::Location::caller());
    }
}

#[cold]
#[inline(never)]
fn note_volatile(kind: Kind, why: Why, at: &std::panic::Location<'_>) {
    let disposition = match why.disposition {
        Why2::Blocks => Disposition::Blocks,
        Why2::Process(n) => Disposition::Process(n.to_string()),
        Why2::Rebuilt(n) => Disposition::Rebuilt(n.to_string()),
    };
    let site = format!("{}:{}", at.file(), at.line());
    with(|r| {
        r.record.add(Entry::Volatile { kind, what: why.what.to_string(), site, disposition });
    });
}

/// An external pointer made with `addr` in it: an address in a loaded
/// object (a Rust function of the binary, a native routine) is relocated
/// by that object's load address at a load; any other (the C heap, a
/// stack) keeps the start from being snapshotted. A null one is a
/// constant.
#[track_caller]
#[inline]
pub fn note_extptr(addr: usize) {
    if recording() && addr != 0 {
        note_extptr_slow(addr, std::panic::Location::caller());
    }
}

#[cold]
#[inline(never)]
fn note_extptr_slow(addr: usize, at: &std::panic::Location<'_>) {
    let (what, disposition) = match sys::object_of(addr) {
        Some(obj) => (
            format!("an external pointer into {}", String::from_utf8_lossy(&obj)),
            Disposition::Rebuilt("relocated by the object's load address".to_string()),
        ),
        None => ("an external pointer to memory no loaded object maps".to_string(), Disposition::Blocks),
    };
    let site = format!("{}:{}", at.file(), at.line());
    with(|r| {
        r.record.add(Entry::Volatile { kind: Kind::ExtPtr, what, site, disposition });
    });
}

// ---- the environment ---------------------------------------------------

/// `std::env::var_os`, recorded.
pub fn var_os<K: AsRef<OsStr>>(key: K) -> Option<OsString> {
    let v = std::env::var_os(key.as_ref());
    if recording() {
        note_env_read(key.as_ref().as_bytes(), v.as_deref().map(OsStr::as_bytes));
    }
    v
}

/// `std::env::var`, recorded.
pub fn var<K: AsRef<OsStr>>(key: K) -> Result<String, std::env::VarError> {
    match var_os(key) {
        Some(v) => v.into_string().map_err(std::env::VarError::NotUnicode),
        None => Err(std::env::VarError::NotPresent),
    }
}

/// `std::env::vars_os`, recorded as one input: the whole environment as
/// the process received it (`Sys.getenv()`'s names and values depend on
/// that and on the start's other inputs, which set the rest).
pub fn vars_os() -> Vec<(OsString, OsString)> {
    let v: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    if recording() {
        with(|r| {
            let (count, digest) = r.received;
            r.record.add(Entry::EnvAll { count, digest });
        });
    }
    v
}

/// `std::env::set_var`, the variable no input after.
///
/// # Safety
/// As `std::env::set_var`'s: no other thread reads or writes the
/// environment meanwhile.
#[allow(unsafe_code)]
pub unsafe fn set_var<K: AsRef<OsStr>, V: AsRef<OsStr>>(key: K, value: V) {
    let k = key.as_ref();
    // SAFETY: the caller's contract.
    unsafe { std::env::set_var(k, value) };
    note_env_written(k.as_bytes());
}

/// `std::env::remove_var`, the variable no input after.
///
/// # Safety
/// As for [`set_var`].
#[allow(unsafe_code)]
pub unsafe fn remove_var<K: AsRef<OsStr>>(key: K) {
    let k = key.as_ref();
    // SAFETY: the caller's contract.
    unsafe { std::env::remove_var(k) };
    note_env_written(k.as_bytes());
}

/// `std::env::temp_dir` (`TMPDIR`, else `/tmp`), recorded.
pub fn temp_dir() -> PathBuf {
    match var_os("TMPDIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from("/tmp"),
    }
}

// ---- the file system ---------------------------------------------------

fn path_bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

fn note_result<T>(path: &Path, r: &io::Result<T>, stat: impl FnOnce(&T) -> Option<Stat>, read: bool) {
    if recording() {
        let probe = match r {
            Ok(v) => match stat(v) {
                Some(s) => Ok(s),
                None => sys::probe(path_bytes(path), true),
            },
            Err(e) => Err(sys::errno_of(e)),
        };
        note_probe(path_bytes(path), true, probe, read);
    }
}

/// `std::fs::File::open`, recorded (the file's `stat`, or its absence).
pub fn open<P: AsRef<Path>>(path: P) -> io::Result<std::fs::File> {
    let p = path.as_ref();
    let f = std::fs::File::open(p);
    note_result(p, &f, |f| f.metadata().ok().map(|m| sys::stat_of(&m)), true);
    f
}

/// `OpenOptions::open`: recorded as a read when `reads` (the options read
/// the file), else the path is the process's own after.
pub fn open_with<P: AsRef<Path>>(opts: &std::fs::OpenOptions, path: P, reads: bool) -> io::Result<std::fs::File> {
    let p = path.as_ref();
    let f = opts.open(p);
    if reads {
        note_result(p, &f, |f| f.metadata().ok().map(|m| sys::stat_of(&m)), true);
    } else if f.is_ok() {
        note_path_written(p);
    }
    f
}

/// `std::fs::File::create`, noting the path as written on success.
pub fn create<P: AsRef<Path>>(path: P) -> io::Result<std::fs::File> {
    let p = path.as_ref();
    let f = std::fs::File::create(p);
    if f.is_ok() {
        note_path_written(p);
    }
    f
}

/// `std::fs::write`, noting the path as written on success.
pub fn write<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> io::Result<()> {
    let p = path.as_ref();
    let r = std::fs::write(p, contents);
    if r.is_ok() {
        note_path_written(p);
    }
    r
}

/// `std::fs::remove_file`, noting the path as written on success.
pub fn remove_file<P: AsRef<Path>>(path: P) -> io::Result<()> {
    let p = path.as_ref();
    let r = std::fs::remove_file(p);
    if r.is_ok() {
        note_path_written(p);
    }
    r
}

/// `std::fs::rename`, noting both paths as written on success.
pub fn rename<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> io::Result<()> {
    let (f, t) = (from.as_ref(), to.as_ref());
    let r = std::fs::rename(f, t);
    if r.is_ok() {
        note_path_written(f);
        note_path_written(t);
    }
    r
}

/// `std::fs::create_dir`, noting the path as written on success.
pub fn create_dir<P: AsRef<Path>>(path: P) -> io::Result<()> {
    let p = path.as_ref();
    let r = std::fs::create_dir(p);
    if r.is_ok() {
        note_path_written(p);
    }
    r
}

/// `std::fs::create_dir_all`, noting the path as written on success.
pub fn create_dir_all<P: AsRef<Path>>(path: P) -> io::Result<()> {
    let p = path.as_ref();
    let r = std::fs::create_dir_all(p);
    if r.is_ok() {
        note_path_written(p);
    }
    r
}

/// `std::fs::read`, recorded. (Not recording, `std::fs::read` itself:
/// its size hint, no more system calls.)
pub fn read<P: AsRef<Path>>(path: P) -> io::Result<Vec<u8>> {
    let p = path.as_ref();
    if !recording() {
        return std::fs::read(p);
    }
    use std::io::Read;
    let mut f = open(p)?;
    let mut v = Vec::new();
    f.read_to_end(&mut v)?;
    Ok(v)
}

/// `std::fs::read_to_string`, recorded (as [`read`]).
pub fn read_to_string<P: AsRef<Path>>(path: P) -> io::Result<String> {
    let p = path.as_ref();
    if !recording() {
        return std::fs::read_to_string(p);
    }
    use std::io::Read;
    let mut f = open(p)?;
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    Ok(s)
}

/// `std::fs::metadata`, recorded.
pub fn metadata<P: AsRef<Path>>(path: P) -> io::Result<std::fs::Metadata> {
    let p = path.as_ref();
    let m = std::fs::metadata(p);
    note_result(p, &m, |m| Some(sys::stat_of(m)), false);
    m
}

/// `std::fs::metadata` for `file.info()`, which hands R code every field
/// of the `stat`: recorded as an `info` entry ([`Entry::Owner`] with the
/// access time), the owner, group and times with the rest.
#[track_caller]
pub fn file_info<P: AsRef<Path>>(path: P) -> io::Result<std::fs::Metadata> {
    let p = path.as_ref();
    let m = std::fs::metadata(p);
    if recording() {
        note_file_info(path_bytes(p), &m, std::panic::Location::caller());
    }
    m
}

#[cold]
#[inline(never)]
fn note_file_info(path: &[u8], m: &io::Result<std::fs::Metadata>, at: &std::panic::Location<'_>) {
    let probe = m.as_ref().map(|m| sys::owner_of(m, true)).map_err(sys::errno_of);
    note_info(path, probe, at);
}

/// `std::fs::symlink_metadata`, recorded.
pub fn symlink_metadata<P: AsRef<Path>>(path: P) -> io::Result<std::fs::Metadata> {
    let p = path.as_ref();
    let m = std::fs::symlink_metadata(p);
    if recording() {
        note_probe(path_bytes(p), false, m.as_ref().map(sys::stat_of).map_err(sys::errno_of), false);
    }
    m
}

/// A `stat` whose caller sees only `test`'s answer, recorded as that
/// answer (a later read of the file records its own `stat`).
#[inline]
fn stat_test(test: Test, path: &Path) -> bool {
    let b = path_bytes(path);
    let yes = sys::test(test, b);
    if recording() {
        note_test(test, b, yes);
    }
    yes
}

/// `Path::exists` (`stat` succeeds, `R_FileExists`), recorded as its answer.
pub fn exists<P: AsRef<Path>>(path: P) -> bool {
    stat_test(Test::Exists, path.as_ref())
}

/// `Path::is_file`, recorded as its answer.
pub fn is_file<P: AsRef<Path>>(path: P) -> bool {
    stat_test(Test::IsFile, path.as_ref())
}

/// `Path::is_dir` (`R_IsDirPath`), recorded as its answer.
pub fn is_dir<P: AsRef<Path>>(path: P) -> bool {
    stat_test(Test::IsDir, path.as_ref())
}

/// [`read_dir`]'s entries: `std`'s own iterator, or, while a start
/// records, the entries read whole before they are returned (their names
/// recorded).
#[derive(Debug)]
pub struct ReadDir(ReadDirInner);

#[derive(Debug)]
enum ReadDirInner {
    Lazy(std::fs::ReadDir),
    Read(std::vec::IntoIter<io::Result<std::fs::DirEntry>>),
}

impl Iterator for ReadDir {
    type Item = io::Result<std::fs::DirEntry>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            ReadDirInner::Lazy(r) => r.next(),
            ReadDirInner::Read(v) => v.next(),
        }
    }
}

/// `std::fs::read_dir`, recorded (the names listed, counted and
/// digested). Not recording, `std`'s iterator as it is.
pub fn read_dir<P: AsRef<Path>>(path: P) -> io::Result<ReadDir> {
    let p = path.as_ref();
    let rd = std::fs::read_dir(p);
    if !recording() {
        return rd.map(|r| ReadDir(ReadDirInner::Lazy(r)));
    }
    read_dir_recorded(path_bytes(p), rd)
}

#[cold]
#[inline(never)]
fn read_dir_recorded(p: &[u8], rd: io::Result<std::fs::ReadDir>) -> io::Result<ReadDir> {
    let rd = match rd {
        Ok(rd) => rd,
        Err(e) => {
            let errno = sys::errno_of(&e);
            with(|r| note(r, Entry::Dir { path: p.to_vec(), listing: Err(errno) }));
            return Err(e);
        }
    };
    let entries: Vec<io::Result<std::fs::DirEntry>> = rd.collect();
    let names = entries.iter().filter_map(|e| e.as_ref().ok()).map(|e| e.file_name().as_bytes().to_vec()).collect();
    let listing = record::names_digest(names);
    with(|r| {
        note_dir_read(r, p);
        if !r.paths_written.contains(p) {
            note(r, Entry::Dir { path: p.to_vec(), listing: Ok(listing) });
        }
    });
    Ok(ReadDir(ReadDirInner::Read(entries.into_iter())))
}

/// `std::fs::canonicalize`, recorded.
pub fn canonicalize<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    let p = path.as_ref();
    let r = std::fs::canonicalize(p);
    if recording() {
        let result = r.as_ref().map(|c| c.as_os_str().as_bytes().to_vec()).map_err(sys::errno_of);
        with(|rec| note(rec, Entry::Realpath { path: path_bytes(p).to_vec(), result }));
    }
    r
}

/// `std::fs::read_link`, recorded.
pub fn read_link<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    let p = path.as_ref();
    let r = std::fs::read_link(p);
    if recording() {
        let result = r.as_ref().map(|c| c.as_os_str().as_bytes().to_vec()).map_err(sys::errno_of);
        with(|rec| note(rec, Entry::Readlink { path: path_bytes(p).to_vec(), result }));
    }
    r
}

/// `std::env::current_dir`, recorded.
pub fn current_dir() -> io::Result<PathBuf> {
    let r = std::env::current_dir();
    if recording() {
        let path = r.as_ref().ok().map(|p| p.as_os_str().as_bytes().to_vec());
        with(|rec| {
            rec.record.add(Entry::Cwd { path });
        });
    }
    r
}

/// `std::env::current_exe`, recorded (its path and its `stat`).
pub fn current_exe() -> io::Result<PathBuf> {
    let r = std::env::current_exe();
    if recording() {
        let path = r.as_ref().ok().map(|p| p.as_os_str().as_bytes().to_vec());
        with(|rec| {
            rec.record.add(Entry::Exe { path: path.clone() });
            if let Some(p) = path {
                let probe = sys::probe(&p, true);
                if let Ok(s) = &probe {
                    rec.inos_read.insert(s.ino);
                }
                note(rec, Entry::File { path: p, follow: true, probe });
            }
        });
    }
    r
}

// ---- the clock, the process, the terminal, the locale ------------------

/// `Instant::now()`, a volatile input of `why`.
#[track_caller]
#[inline]
pub fn instant(why: Why) -> std::time::Instant {
    volatile(Kind::Clock, why);
    std::time::Instant::now()
}

/// `SystemTime::now()`, a volatile input of `why`.
#[track_caller]
#[inline]
pub fn system_time(why: Why) -> std::time::SystemTime {
    volatile(Kind::Clock, why);
    std::time::SystemTime::now()
}

/// `time(NULL)`, a volatile input of `why`.
#[track_caller]
#[inline]
pub fn unix_time(why: Why) -> i64 {
    volatile(Kind::Clock, why);
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// The process id, a volatile input of `why`.
#[track_caller]
#[inline]
pub fn pid(why: Why) -> u32 {
    volatile(Kind::Pid, why);
    sys::pid()
}

/// `isatty(fd)`, recorded.
pub fn is_terminal(fd: i32) -> bool {
    let is = sys::isatty(fd);
    if recording() {
        with(|r| {
            r.record.add(Entry::Tty { fd, is });
        });
    }
    is
}

#[cfg(unix)]
/// The real user id, recorded.
pub fn uid() -> u32 {
    let u = sys::uid();
    if recording() {
        with(|r| {
            r.record.add(Entry::Fact { key: "uid".to_string(), value: u.to_string().into_bytes() });
        });
    }
    u
}

#[cfg(unix)]
/// The effective user id, recorded.
pub fn euid() -> u32 {
    let u = sys::euid();
    if recording() {
        with(|r| {
            r.record.add(Entry::Fact { key: "euid".to_string(), value: u.to_string().into_bytes() });
        });
    }
    u
}

/// `sysconf(name)`, recorded (the page size, the physical memory, the
/// processor count: facts of the machine a later start compares).
pub fn sysconf(name: libc::c_int) -> libc::c_long {
    let v = sys::sysconf(name);
    if recording() {
        with(|r| {
            r.record.add(Entry::Fact { key: format!("sysconf:{name}"), value: v.to_string().into_bytes() });
        });
    }
    v
}

#[cfg(unix)]
/// `dlopen(name, flags)`, recorded: the file the dynamic linker found for
/// `name` (its search, which a later start repeats), or that it found none.
/// The loaded object's own `stat` is a `lib` entry at the next boundary.
pub fn dlopen(name: &CStr, flags: libc::c_int) -> *mut libc::c_void {
    let h = sys::dlopen(name, flags);
    if recording() {
        let found = if h.is_null() { None } else { Some(sys::handle_path(h)) };
        let ino = found.as_deref().and_then(|f| sys::probe(f, true).ok()).map(|s| s.ino);
        with(|r| {
            r.inos_read.extend(ino);
            r.record.add(Entry::Dlopen { name: name.to_bytes().to_vec(), found });
        });
    }
    h
}

/// `std::env::set_current_dir`: preserves the initial working directory
/// anchor before changing it, and records the target directory's `realpath`.
/// Because `Entry::Cwd` is keyed by its value, any relative path read after
/// `set_current_dir` also records the new working directory anchor.
pub fn set_current_dir<P: AsRef<Path>>(path: P) -> io::Result<()> {
    let p = path.as_ref();
    if recording() {
        let before = sys::cwd();
        let result = sys::realpath(path_bytes(p));
        with(|rec| {
            rec.record.add(Entry::Cwd { path: before });
            note(rec, Entry::Realpath { path: path_bytes(p).to_vec(), result });
        });
    }
    std::env::set_current_dir(p)
}

/// The process's file mode creation mask (`/proc/self/status`'s `Umask:`),
/// recorded; `None` when the kernel does not say.
pub fn umask() -> Option<u32> {
    let u = sys::umask();
    if recording() {
        let value = u.map_or_else(|| b"?".to_vec(), |u| format!("{u:o}").into_bytes());
        with(|r| {
            r.record.add(Entry::Fact { key: "umask".to_string(), value });
        });
    }
    u
}

#[cfg(unix)]
fn note_fact(key: impl FnOnce() -> String, value: impl FnOnce() -> Vec<u8>) {
    if recording() {
        let (key, value) = (key(), value());
        with(|r| {
            r.record.add(Entry::Fact { key, value });
        });
    }
}

#[cfg(unix)]
/// `uname`'s `sysname`, `release`, `version`, `nodename` and `machine`
/// (sys-unix.c's `do_sysinfo` order), recorded: `None` when it fails.
pub fn uname() -> Option<[Vec<u8>; 5]> {
    let u = sys::uname();
    note_fact(|| "uname".to_string(), || sys::uname_fact(u.as_ref()));
    u
}

#[cfg(unix)]
/// The login name on the controlling terminal (`getlogin_r`), recorded.
/// The caller holds whatever lock keeps the environment still (the name
/// service's modules read it).
pub fn login_name() -> Option<Vec<u8>> {
    let n = sys::login_name();
    note_fact(|| "login".to_string(), || sys::maybe(n.as_deref()));
    n
}

#[cfg(unix)]
pub use sys::{Account, PwField};

#[cfg(unix)]
/// A password database entry's `field` (`getpwuid_r`, `getpwnam_r`),
/// recorded: `None` when there is no such entry. The caller holds whatever
/// lock keeps the environment still.
pub fn passwd(who: Account<'_>, field: PwField) -> Option<Vec<u8>> {
    let v = sys::passwd(who, field);
    note_fact(
        || match (who, field) {
            (Account::Uid(u), PwField::Name) => format!("pw-name:{u}"),
            (Account::Uid(u), PwField::Dir) => format!("pw-dir:{u}"),
            (Account::Name(n), PwField::Dir) => format!("pw-dir-of:{}", String::from_utf8_lossy(n)),
            (Account::Name(n), PwField::Name) => format!("pw-name-of:{}", String::from_utf8_lossy(n)),
        },
        || sys::maybe(v.as_deref()),
    );
    v
}

#[cfg(unix)]
/// The group database's name of `gid` (`getgrgid_r`), recorded.
pub fn group_name(gid: u32) -> Option<Vec<u8>> {
    let v = sys::group_name(gid);
    note_fact(|| format!("gr-name:{gid}"), || sys::maybe(v.as_deref()));
    v
}

#[cfg(unix)]
/// `glob(pattern, flags, NULL, buf)`, recorded: the matches this call adds
/// (a later start globs the pattern again and compares them).
///
/// # Safety
/// `buf` is zeroed, or what earlier calls filled in (with `GLOB_APPEND` in
/// `flags`); the caller frees it (`globfree`).
#[allow(unsafe_code)]
pub unsafe fn glob(pattern: &CStr, flags: libc::c_int, buf: &mut libc::glob_t) -> libc::c_int {
    let before = if flags & libc::GLOB_APPEND != 0 { buf.gl_pathc } else { 0 };
    // SAFETY: the caller's contract; `pattern` is NUL-terminated and there
    // is no error callback.
    let rc = unsafe { libc::glob(pattern.as_ptr(), flags, None, buf) };
    if recording() {
        let matches = match rc {
            // SAFETY: glob filled `buf` in
            0 | libc::GLOB_NOMATCH => Ok(record::names_digest(unsafe { sys::glob_paths(buf, before) })),
            e => Err(e),
        };
        let pattern = pattern.to_bytes().to_vec();
        with(|r| note(r, Entry::Glob { pattern, flags: flags & !libc::GLOB_APPEND, matches }));
    }
    rc
}

#[cfg(unix)]
/// `/bin/sh -c cmd`, as `system()` runs it, unstarted. Its caller records
/// what it got with [`note_command`]: the command is then an input a later
/// start compares by running it again (on a hit, in place of the start
/// that would have run it).
pub fn shell(cmd: &[u8]) -> std::process::Command {
    sys::shell(cmd)
}

/// `system(cmd, intern)` ran ([`shell`]): its status and, when `intern`,
/// its output, recorded.
pub fn note_command(cmd: &[u8], intern: bool, status: i32, output: &[u8]) {
    if recording() {
        let output = if intern { record::bytes_digest(output) } else { (0, 0) };
        with(|r| {
            r.record.add(Entry::Command { cmd: cmd.to_vec(), intern, status, output });
        });
    }
}

/// `std::process::Command::new(program)` for a child whose run is not a
/// recorded command: it is named as a volatile input (`why`), since what
/// it reads and does is outside the record.
#[track_caller]
pub fn command<S: AsRef<OsStr>>(program: S, why: Why) -> std::process::Command {
    volatile(Kind::Child, why);
    std::process::Command::new(program)
}

/// An observation made elsewhere, recorded as it is (its recomputation is
/// [`Entry::recompute`]'s for its kind, so the caller observes what that
/// does: `readlink`, `realpath`, ...). The caller makes the entry only
/// while [`recording`].
pub fn note_entry(e: Entry) {
    if recording() {
        with(|r| note(r, e));
    }
}

/// The time zone the C library's local-time conversions read: `TZ` and
/// `TZDIR`, and the zone file (`/etc/localtime` when `TZ` is unset or
/// empty), recorded. Called before a conversion that reads it.
#[inline]
pub fn note_time_zone() {
    if recording() {
        note_time_zone_slow();
    }
}

#[cold]
#[inline(never)]
fn note_time_zone_slow() {
    {
        let tz = var_os("TZ");
        let dir = var_os("TZDIR").filter(|d| !d.is_empty());
        // (glibc's tzset: unset or empty is /etc/localtime; else a name, a
        // leading ':' dropped, is a file under TZDIR unless absolute; a
        // POSIX rule that names no file is looked for as one all the same)
        let file: Vec<u8> = match tz.as_ref().map(|t| t.as_bytes()) {
            None | Some(b"") => b"/etc/localtime".to_vec(),
            Some(t) => {
                let t = t.strip_prefix(b":").unwrap_or(t);
                if t.first() == Some(&b'/') {
                    t.to_vec()
                } else {
                    let mut f = dir.map_or_else(|| b"/usr/share/zoneinfo".to_vec(), |d| d.into_encoded_bytes());
                    f.push(b'/');
                    f.extend_from_slice(t);
                    f
                }
            }
        };
        note_probe(&file, true, sys::probe(&file, true), true);
    }
}

#[cfg(unix)]
/// `newlocale(mask, name, NULL)`, recorded: the category names and observed
/// `nl_langinfo`/`localeconv` values it made (or that the C library has no
/// such locale), and for the environment's locale (`name` empty) the
/// variables the C library reads for it (`LC_ALL`, each category's, `LANG`,
/// `LOCPATH`). When any of `LC_ALL`, the category's `LC_*`, or `LANG` was
/// written by the start itself (`env_written`, e.g. from `Renviron` or
/// `Sys.setenv`), each category is recorded by its effective resolved locale
/// name so compare-side recomputation matches the record side instead of
/// reading the stale received environment. The caller frees a non-null result
/// (`freelocale`). "C" and "POSIX" are the C library's own and not recorded.
pub fn newlocale(mask: libc::c_int, name: &CStr) -> libc::locale_t {
    let l = sys::newlocale(mask, name);
    if recording() && !matches!(name.to_bytes(), b"C" | b"POSIX") {
        let mut wrote_locale_env = false;
        if name.is_empty() {
            let mut vars: Vec<&[u8]> = vec![b"LC_ALL"];
            vars.extend(sys::mask_categories(mask).map(|(_, v)| v.as_bytes()));
            vars.extend([b"LANG".as_slice(), b"LOCPATH"]);
            for v in &vars {
                // (read as the C library reads them)
                let val = std::env::var_os(OsStr::from_bytes(v));
                note_env_read(v, val.as_deref().map(OsStr::as_bytes));
            }
            with(|r| {
                wrote_locale_env = vars.iter().any(|v| *v != b"LOCPATH" && r.env_written.contains(*v));
            });
        }
        // the C library's locale data a name resolves to (glibc's default
        // LOCPATH): its archive, the directories of compiled locales, and
        // the alias file, so a locale installed, removed or rebuilt is seen
        // even where its names stay the same
        for (path, dir) in [
            (b"/usr/lib/locale/locale-archive".as_slice(), false),
            (b"/usr/lib/locale".as_slice(), true),
            (b"/usr/share/locale/locale.alias".as_slice(), false),
        ] {
            let e = if dir {
                Entry::Dir { path: path.to_vec(), listing: sys::listing(path) }
            } else {
                Entry::File { path: path.to_vec(), follow: true, probe: sys::probe(path, true) }
            };
            with(|r| {
                r.record.add(e);
            });
        }
        if name.is_empty() && wrote_locale_env {
            for (cat, var) in sys::mask_categories(mask) {
                let resolved = [b"LC_ALL".as_slice(), var.as_bytes(), b"LANG"]
                    .iter()
                    .find_map(|n| {
                        std::env::var_os(OsStr::from_bytes(n)).filter(|v| !v.is_empty()).map(|v| v.into_encoded_bytes())
                    })
                    .unwrap_or_else(|| b"C".to_vec());
                let cat_mask = 1 << cat;
                let cat_result = if !l.is_null() {
                    Some(locale_names_of(l, cat_mask))
                } else if mask == cat_mask {
                    None
                } else {
                    sys::locale_names(cat_mask, &resolved)
                };
                with(|r| {
                    r.record.add(Entry::Locale { mask: cat_mask, name: resolved, result: cat_result });
                });
            }
        } else {
            let result = (!l.is_null()).then(|| locale_names_of(l, mask));
            with(|r| {
                r.record.add(Entry::Locale { mask, name: name.to_bytes().to_vec(), result });
            });
        }
    }
    l
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn locale_names_of(l: libc::locale_t, mask: libc::c_int) -> Vec<u8> {
    // SAFETY: `l` is the live object newlocale just made (not null).
    unsafe { sys::names_of(l, mask) }
}

#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use super::*;

    /// A start records the reads of its own thread: the tests run side by
    /// side, each its own start.
    #[test]
    fn a_recorded_start_compares_equal_and_each_change_is_seen() {
        let dir = std::env::temp_dir().join(format!("robigo-inputs-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = std::env::temp_dir().join(format!("robigo-inputs-rec-{}.out", std::process::id()));
        let prof = dir.join("Rprofile");
        std::fs::write(&prof, b"1\n").unwrap();
        let absent = dir.join(".Rprofile");
        let start = StartInputs::record_into(out.clone());
        assert!(recording() && start.records());
        let home = var_os("HOME");
        let _ = var_os("ROBIGO_INPUTS_TEST_UNSET_VARIABLE");
        assert!(read(&prof).is_ok());
        assert!(!is_file(&absent));
        assert!(read_dir(&dir).is_ok());
        // the process's own variable is no input after it writes it
        // SAFETY: the test's own variable, which no other test reads.
        #[allow(unsafe_code)]
        unsafe {
            set_var("ROBIGO_INPUTS_TEST_WRITTEN", "1")
        };
        let _ = var_os("ROBIGO_INPUTS_TEST_WRITTEN");
        given("opt.vanilla", b"1");
        volatile(Kind::TempDir, Why::rebuilt("the temporary directory", "made by the front end"));
        // another thread's read (another isolate's) is not this start's
        std::thread::spawn(|| {
            assert!(!recording());
            let _ = var_os("ROBIGO_INPUTS_TEST_OTHER_THREAD");
        })
        .join()
        .unwrap();
        start.boundary("methods", false);
        let _ = is_terminal(0);
        start.boundary("start", true);
        assert!(!recording() && !start.records());
        // reads after the last boundary are not recorded
        let _ = var_os("ROBIGO_INPUTS_TEST_AFTER");
        let sections = record::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].0, "methods");
        let (_, rec) = &sections[1];
        let lines: Vec<String> = rec.entries().iter().map(Entry::to_line).collect();
        assert!(lines.iter().any(|l| l == "env-unset ROBIGO_INPUTS_TEST_UNSET_VARIABLE"), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("ROBIGO_INPUTS_TEST_WRITTEN")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("ROBIGO_INPUTS_TEST_AFTER")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("ROBIGO_INPUTS_TEST_OTHER_THREAD")), "{lines:#?}");
        assert!(lines.iter().any(|l| l.starts_with("tty 0 ")), "{lines:#?}");
        assert!(!sections[0].1.entries().iter().any(|e| matches!(e, Entry::Tty { .. })));
        assert!(rec.entries().iter().any(|e| matches!(e, Entry::Lib { .. })), "{lines:#?}");
        assert!(!rec.blocked());
        // the same inputs compare equal; each change is a difference
        let env: Vec<(Vec<u8>, Vec<u8>)> =
            std::env::vars_os().map(|(n, v)| (n.into_encoded_bytes(), v.into_encoded_bytes())).collect();
        let given = vec![("opt.vanilla".to_string(), b"1".to_vec())];
        let c = rec.compare(&Now::new(env.clone(), given.clone()));
        assert!(c.same(), "{:?}", c.report());
        let mut other = env.clone();
        other.retain(|(n, _)| n != b"HOME");
        if home.is_some() {
            assert_eq!(rec.compare(&Now::new(other, given.clone())).differ.len(), 1);
        }
        std::fs::write(&absent, b"").unwrap();
        // (.Rprofile made: its probe and the directory's listing)
        assert_eq!(rec.compare(&Now::new(env.clone(), given.clone())).differ.len(), 2);
        std::fs::remove_file(&absent).unwrap();
        std::fs::write(&prof, b"22\n").unwrap();
        assert_eq!(rec.compare(&Now::new(env.clone(), given)).differ.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&out);
    }

    /// The start owns its recording: dropping it ends the recording, and
    /// the record holds what was read until its last boundary only.
    #[test]
    fn a_dropped_start_records_no_more() {
        let out = std::env::temp_dir().join(format!("robigo-inputs-drop-{}.out", std::process::id()));
        let start = StartInputs::record_into(out.clone());
        let _ = var_os("ROBIGO_INPUTS_TEST_BEFORE_DROP");
        start.boundary("methods", false);
        drop(start);
        assert!(!recording());
        let _ = var_os("ROBIGO_INPUTS_TEST_AFTER_DROP");
        let sections = record::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let lines: Vec<String> = sections[0].1.entries().iter().map(Entry::to_line).collect();
        assert!(lines.iter().any(|l| l == "env-unset ROBIGO_INPUTS_TEST_BEFORE_DROP"), "{lines:#?}");
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn write_helpers_and_note_fopen_track_paths_written_only_on_success() {
        let dir = std::env::temp_dir().join(format!("robigo-inputs-writes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = std::env::temp_dir().join(format!("robigo-inputs-writes-{}.out", std::process::id()));
        let start = StartInputs::record_into(out.clone());

        // Successful writes mark paths_written so subsequent reads/listings are not inputs.
        let sub = dir.join("created_dir");
        create_dir(&sub).unwrap();
        note_dir_listed(&sub);
        let f1 = sub.join("written");
        write(&f1, b"hi").unwrap();
        assert!(read(&f1).is_ok());
        let f2 = sub.join("created");
        drop(create(&f2).unwrap());
        assert!(exists(&f2));
        let f3 = sub.join("renamed");
        rename(&f2, &f3).unwrap();
        assert!(exists(&f3));
        remove_file(&f3).unwrap();
        assert!(!exists(&f3));

        // w+ / a+ with ok=true mark paths_written; with ok=false do NOT.
        let wp_ok = dir.join("wp_ok");
        let wp_fail = dir.join("wp_fail");
        let ap_ok = dir.join("ap_ok");
        let wp_ok_c = std::ffi::CString::new(wp_ok.as_os_str().as_bytes()).unwrap();
        let wp_fail_c = std::ffi::CString::new(wp_fail.as_os_str().as_bytes()).unwrap();
        let ap_ok_c = std::ffi::CString::new(ap_ok.as_os_str().as_bytes()).unwrap();
        note_fopen(&wp_ok_c, c"w+", true);
        note_fopen(&wp_fail_c, c"w+", false);
        note_fopen(&ap_ok_c, c"a+", true);
        assert!(!exists(&wp_ok));
        assert!(!exists(&wp_fail));
        assert!(!exists(&ap_ok));

        start.boundary("start", true);
        let sections = record::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let lines: Vec<String> = sections[0].1.entries().iter().map(Entry::to_line).collect();
        // None of the succeeded writes (or note_dir_listed on created_dir) appear as outside inputs.
        for p in [&sub, &f1, &f2, &f3, &wp_ok, &ap_ok] {
            let pe = record::esc(p.as_os_str().as_bytes());
            assert!(!lines.iter().any(|l| l.contains(&pe)), "unexpected input for written path {pe}:\n{lines:#?}");
        }
        // Failed w+ fopen was NOT marked written, so the later exists() check WAS recorded.
        let fail_e = record::esc(wp_fail.as_os_str().as_bytes());
        assert!(
            lines.iter().any(|l| *l == format!("test exists {fail_e} 0")),
            "failed w+ fopen should not suppress later read:\n{lines:#?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn newlocale_after_written_env_compares_same() {
        let out = std::env::temp_dir().join(format!("robigo-inputs-loc-{}.out", std::process::id()));
        let env_before: Vec<(Vec<u8>, Vec<u8>)> =
            std::env::vars_os().map(|(n, v)| (n.into_encoded_bytes(), v.into_encoded_bytes())).collect();
        let old_lc_time = std::env::var_os("LC_TIME");
        let start = StartInputs::record_into(out.clone());
        // Simulate Renviron writing LC_TIME before newlocale(LC_TIME_MASK, "").
        // SAFETY: test-local env mutation, restored below.
        #[allow(unsafe_code)]
        unsafe {
            set_var("LC_TIME", "C");
        }
        let l = newlocale(libc::LC_TIME_MASK, c"");
        assert!(!l.is_null());
        // SAFETY: freeing the locale handle just created.
        #[allow(unsafe_code)]
        unsafe {
            libc::freelocale(l);
        }
        start.boundary("start", true);
        // Restore LC_TIME.
        // SAFETY: restoring prior value.
        #[allow(unsafe_code)]
        unsafe {
            match old_lc_time {
                Some(v) => std::env::set_var("LC_TIME", v),
                None => std::env::remove_var("LC_TIME"),
            }
        }
        let sections = record::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let c = sections[0].1.compare(&Now::new(env_before, vec![]));
        assert!(c.same(), "locale after env_written should compare equal: {:?}", c.report());
        let _ = std::fs::remove_file(&out);
    }
}
