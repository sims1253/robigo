//! robigo-libr: robigo's runtime as GNU R's shared library, `libR.so`
//! (docs/distribution.md, "Run R", "In process"), for applications that
//! embed R: rpy2, `reticulate`-style launchers, plain C programs. They load
//! `libR.so`, call `Rf_initEmbeddedR(argc, argv)` (or `Rf_initialize_R`,
//! their settings, then `setup_Rmainloop`), the C API, and
//! `Rf_endEmbeddedR`.
//!
//! The library is this crate's static archive (the whole runtime and the
//! C API, `robigo-rtapi`'s exports) linked as a shared object by
//! `scripts/libr.sh`, with the executable's version script, so that it
//! exports the executable's C API plus the embedding API of GNU R's
//! `Rembedded.h` and `Rinterface.h` defined here (Rust) and in `embed.c`
//! (C: the globals the application sets, and the console it writes
//! through). The `robigo` executable links none of this.
//!
//! The start is the binary's ([`robigo_rtapi::boot::begin`]): `Rf_initialize_R`
//! ports GNU R's front-end settings and `setup_Rmainloop` hands them to
//! `begin`, then gives the isolate to the application's C code
//! ([`robigo_rtcore::OwnedIsolate::enter_host`]) on the thread that started
//! it, where it stays for the life of the process: GNU R's embedded R is
//! never taken down either (`Rf_endEmbeddedR` cleans up, and an
//! application may still `UNPROTECT` after it, as GNU R's own
//! `tests/Embedding` programs do).
//!
//! `unsafe`: the exports are C's (`extern "C"`, raw pointers from C), the
//! C globals of `embed.c` are read and written as GNU R's front end reads
//! and writes them, and the start writes the process environment as GNU
//! R's `Rf_initialize_R` does. Each block says what it relies on.

#![allow(unsafe_code)]

use robigo_rt::repl::SaveAction;
use robigo_rtapi::boot::{Begun, Engine, Setup, StartError, Started};
use robigo_rtcore::Console;
use std::ffi::{CStr, CString, c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Mutex;

// Rebuild when another checkout built last in a shared target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// GNU R's `SA_TYPE` (`R_ext/RStartup.h`).
const SA_NORESTORE: c_int = 0;
const SA_RESTORE: c_int = 1;
const SA_DEFAULT: c_int = 2;
const SA_NOSAVE: c_int = 3;
const SA_SAVE: c_int = 4;
const SA_SAVEASK: c_int = 5;
const SA_SUICIDE: c_int = 6;

unsafe extern "C" {
    // embed.c's globals (Rinterface.h)
    static mut R_Interactive: c_int;
    static mut R_NoEcho: c_int;
    static mut R_SignalHandlers: c_int;
    static mut R_CStackLimit: usize;
    static mut R_CStackStart: usize;
    static mut R_Home: *mut c_char;
    static mut R_TempDir: *mut c_char;
    fn robigo_libr_std_callbacks();
    fn robigo_libr_std_files();
    fn robigo_libr_show_message(s: *const c_char);
    fn robigo_libr_fill_globals(g: *const std::ffi::c_void);
    fn robigo_libr_console_out(buf: *const u8, len: usize);
    fn robigo_libr_console_err(buf: *const u8, len: usize);
    fn robigo_libr_console_flush();
    fn robigo_libr_std_read_console() -> c_int;
    fn R_Suicide(s: *const c_char) -> !;
    // embed.c's front end (robigo_rtcore::FrontEnd)
    fn robigo_libr_fe_show_message(s: *const c_char);
    fn robigo_libr_fe_reset_console();
    fn robigo_libr_fe_flush_console();
    fn robigo_libr_fe_clearerr_console();
    fn robigo_libr_fe_busy(which: c_int);
    fn robigo_libr_fe_process_events();
    fn robigo_libr_fe_clean_up(saveact: c_int, status: c_int, run_last: c_int);
    fn robigo_libr_fe_read_console(
        prompt: *const c_char,
        buf: *mut std::ffi::c_void,
        len: c_int,
        hist: c_int,
        used: *mut c_int,
    ) -> c_int;
    fn robigo_libr_fe_reader_bypass() -> *const c_char;
    fn robigo_libr_fe_unhonoured(which: c_int) -> *const c_char;
}

/// The application's front end as the runtime calls it
/// ([`robigo_rtcore::FrontEnd`]): `embed.c`'s dispatchers, each reading
/// the application's `ptr_R_*` at the call. Installed by `Rf_initialize_R`
/// (GNU R's start calls them too: an error in a profile resets the
/// console through them), on R's thread, from which the runtime calls them.
fn install_front_end() {
    // (Each is embed.c's dispatcher, called on R's thread, as GNU R calls
    // the pointers.)
    fn show_message(s: &CStr) {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_show_message(s.as_ptr()) }
    }
    fn reset_console() {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_reset_console() }
    }
    fn flush_console() {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_flush_console() }
    }
    fn clearerr_console() {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_clearerr_console() }
    }
    fn busy(which: c_int) {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_busy(which) }
    }
    fn process_events() {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_process_events() }
    }
    fn clean_up(saveact: c_int, status: c_int, run_last: c_int) {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        unsafe { robigo_libr_fe_clean_up(saveact, status, run_last) }
    }
    fn name(p: *const c_char) -> Option<&'static str> {
        // SAFETY: embed.c's names are NUL-terminated static literals.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("callback"))
    }
    fn reader_bypass() -> Option<&'static str> {
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        name(unsafe { robigo_libr_fe_reader_bypass() })
    }
    fn unhonoured(which: robigo_rtcore::Unhonoured) -> Option<&'static str> {
        let w = match which {
            robigo_rtcore::Unhonoured::ShowFiles => 0,
            robigo_rtcore::Unhonoured::EditFile => 1,
        };
        // SAFETY: embed.c's dispatcher, on R's thread (strings NUL-terminated).
        name(unsafe { robigo_libr_fe_unhonoured(w) })
    }
    /// # Safety
    /// R_ReadConsole's contract.
    unsafe fn read_console(
        prompt: *const c_char,
        buf: *mut std::ffi::c_void,
        len: c_int,
        hist: c_int,
    ) -> Option<c_int> {
        let mut used: c_int = 0;
        // SAFETY: the caller's contract; `used` is a live local.
        let n = unsafe { robigo_libr_fe_read_console(prompt, buf, len, hist, &mut used) };
        (used != 0).then_some(n)
    }
    robigo_rtcore::set_front_end(robigo_rtcore::FrontEnd {
        show_message,
        reset_console,
        flush_console,
        clearerr_console,
        busy,
        process_events,
        clean_up,
        reader_bypass,
        read_console,
        unhonoured,
    });
}

/// The application's `R_Interactive`, which the session reads and writes
/// at each use (`interactive()`; GNU R's is the one global).
fn host_interactive() -> robigo_rtbuiltins::sysutils::HostFlag {
    fn get() -> bool {
        // SAFETY: embed.c's global, read on R's thread (where the
        // application writes it, between calls into R).
        unsafe { R_Interactive != 0 }
    }
    fn set(on: bool) {
        // SAFETY: as `get`.
        unsafe { R_Interactive = c_int::from(on) }
    }
    robigo_rtbuiltins::sysutils::HostFlag { get, set }
}

/// What `Rf_initialize_R` settled for `setup_Rmainloop`: `R_SetParams`'
/// `Rstart` fields that are not globals of `Rinterface.h` (`R_Interactive`
/// and `R_NoEcho` are: the application may change them in between).
struct Params {
    home: PathBuf,
    quiet: bool,
    restore: bool,
    save: SaveAction,
    site_file: bool,
    init_file: bool,
    command_args: Vec<Vec<u8>>,
}

/// `Rf_initialize_R`'s settings, until `setup_Rmainloop` takes them.
static PARAMS: Mutex<Option<Params>> = Mutex::new(None);

/// `num_initialized` (unix/system.c): `Rf_initialize_R` runs once.
static INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `R_ShowMessage(msg)` through the application's callback, as GNU R's
/// front end shows its warnings.
fn show_message(msg: &str) {
    let c = CString::new(msg.replace('\0', "")).expect("no NUL left");
    // SAFETY: a NUL-terminated string; the callback is Rf_initialize_R's
    // default or the application's.
    unsafe { robigo_libr_show_message(c.as_ptr()) };
}

/// A start-up option robigo has not got: `R_Suicide` says so.
fn not_yet(a: &[u8]) -> ! {
    suicide(&format!("robigo: the option '{}' is not implemented yet", String::from_utf8_lossy(a)))
}

/// `R_Suicide(msg)`: the application's `ptr_R_Suicide`, then status 2.
fn suicide(msg: &str) -> ! {
    let c = CString::new(msg.replace('\0', "")).expect("no NUL left");
    // SAFETY: a NUL-terminated string.
    unsafe { R_Suicide(c.as_ptr()) }
}

/// The calling thread's stack top (it grows down): `R_CStackStart` as
/// robigo's heap measures the thread whose isolate it is.
fn stack_top() -> usize {
    // SAFETY: an all-zero pthread_attr_t is storage for pthread_getattr_np
    // to fill; it is read only after that succeeded, and destroyed then.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return usize::MAX;
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let ok = libc::pthread_attr_getstack(&attr, &mut addr, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attr);
        if ok { addr as usize + size } else { usize::MAX }
    }
}

/// `Rf_initialize_R(ac, av)`: the settings of GNU R's Unix front end from
/// its arguments and the environment, for `setup_Rmainloop`. Returns 0.
///
/// What robigo has not got is refused with `R_Suicide` (a start that went
/// on would not be the one asked for): `--save`, `--verbose`, `-e`, `-f`
/// and `--file=` (the console's input; an embedded R reads its
/// application's), `--encoding`, `--min-nsize`, `--min-vsize`,
/// `--max-ppsize` and `--max-connections`.
///
/// # Safety
/// `av` holds `ac` NUL-terminated strings (`av[0]` the program's name).
/// As GNU R's, it writes the process environment (`R_HOME`'s directories
/// and the Renviron files): no other thread of the process reads or
/// writes the environment meanwhile, nor, until `Rf_endEmbeddedR`, while
/// R runs (the session is given the environment's writes:
/// `Sys.setenv`).
// R: unix/system.c:Rf_initialize_R, main/CommandLineArgs.c:R_common_command_line
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_initialize_R(ac: c_int, av: *mut *mut c_char) -> c_int {
    if INITIALIZED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        // SAFETY: a literal to the C library's stderr.
        unsafe { libc::write(2, c"R is already initialized\n".as_ptr().cast(), 25) };
        std::process::exit(1);
    }
    // the C stack: GNU R's limit is the soft RLIMIT_STACK, its start
    // __libc_stack_end's mapping; robigo's runtime measures the calling
    // thread's stack (pthread_getattr_np), the main thread's when the
    // application starts R there
    // SAFETY: getrlimit fills a local; the globals are embed.c's, written
    // on the thread starting R before anything reads them.
    unsafe {
        let mut rlim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_STACK, &mut rlim) == 0 && rlim.rlim_cur != libc::RLIM_INFINITY {
            R_CStackLimit = rlim.rlim_cur as usize;
        }
        R_CStackStart = stack_top();
        if R_CStackStart == usize::MAX {
            R_CStackLimit = usize::MAX; // never set
        }
        robigo_libr_std_callbacks();
    }
    install_front_end();
    let home = match std::env::var_os("R_HOME").filter(|h| !h.is_empty()) {
        Some(h) => PathBuf::from(h),
        None => suicide("R home directory is not defined"),
    };
    // R_set_command_line_arguments: every argument, before any is taken
    let mut args: Vec<Vec<u8>> = Vec::new();
    for i in 0..ac.max(0) as usize {
        // SAFETY: the caller's contract: `ac` NUL-terminated strings.
        let a = unsafe { *av.add(i) };
        if !a.is_null() {
            // SAFETY: as above.
            args.push(unsafe { CStr::from_ptr(a) }.to_bytes().to_vec());
        }
    }
    // the first task is to select the GUI: robigo has only "none" (no X11,
    // Tk or Aqua), and --gui/-g with its value is removed
    let mut rest: Vec<Vec<u8>> = args.iter().skip(1).cloned().collect();
    if let Some(i) = rest
        .iter()
        .take_while(|a| a.as_slice() != b"--args")
        .position(|a| a.starts_with(b"--gui") || a.starts_with(b"-g"))
    {
        let a = rest[i].clone();
        let (gui, n) = if a.starts_with(b"--gui") && a.len() >= 7 {
            (Some(a[6..].to_vec()), 1)
        } else if i + 1 < rest.len() {
            (Some(rest[i + 1].clone()), 2)
        } else {
            show_message("WARNING: --gui or -g without value ignored");
            (None, 1)
        };
        if let Some(g) = gui
            && !matches!(g.as_slice(), b"none" | b"X11" | b"x11" | b"Tk" | b"tk")
        {
            show_message(&format!("WARNING: unknown gui '{}', using none\n", String::from_utf8_lossy(&g)));
        }
        rest.drain(i..i + n);
    }
    // R_DefParams
    let (mut quiet, mut no_echo, mut interactive) = (false, false, true);
    let (mut restore, mut save) = (SA_RESTORE, SA_SAVEASK);
    let (mut site_file, mut init_file, mut no_renviron) = (true, true, false);
    // R_common_command_line: what it does not take stays for the loop below
    let mut left: Vec<Vec<u8>> = Vec::new();
    let mut processing = true;
    for a in rest {
        if !processing || !a.starts_with(b"-") {
            left.push(a);
            continue;
        }
        match a.as_slice() {
            b"--version" => {
                // (PrintVersion's text; R_ShowMessage adds its last newline)
                let v = robigo_rtapi::cli::r_version_banner();
                show_message(v.strip_suffix('\n').unwrap_or(&v));
                std::process::exit(0);
            }
            b"--args" => {
                left.push(a);
                processing = false;
            }
            b"--save" => not_yet(&a),
            b"--no-save" => save = SA_NOSAVE,
            b"--restore" => restore = SA_RESTORE,
            b"--no-restore" | b"--no-restore-data" => restore = SA_NORESTORE,
            b"--no-restore-history" => {}
            b"--silent" | b"--quiet" | b"-q" => quiet = true,
            b"--vanilla" => {
                save = SA_NOSAVE;
                restore = SA_NORESTORE;
                site_file = false;
                init_file = false;
                no_renviron = true;
            }
            b"--no-environ" => no_renviron = true,
            b"--verbose" => not_yet(&a),
            b"--no-echo" | b"--slave" | b"-s" => {
                quiet = true;
                no_echo = true;
                save = SA_NOSAVE;
            }
            b"--no-site-file" => site_file = false,
            b"--no-init-file" => init_file = false,
            b"-save" | b"-nosave" | b"-restore" | b"-norestore" | b"-noreadline" | b"-quiet" | b"-nsize"
            | b"-vsize" | b"-V" | b"-n" | b"-v" => {
                show_message(&format!("WARNING: option '{}' no longer supported", String::from_utf8_lossy(&a)))
            }
            _ if a.starts_with(b"--max-nsize") || a.starts_with(b"--max-vsize") => {
                show_message(&format!("WARNING: option '{}' no longer supported", String::from_utf8_lossy(&a)))
            }
            _ if a.starts_with(b"--encoding")
                || a.starts_with(b"--min-nsize")
                || a.starts_with(b"--min-vsize")
                || a.starts_with(b"--max-ppsize")
                || a.starts_with(b"--max-connections") =>
            {
                not_yet(&a)
            }
            _ => left.push(a),
        }
    }
    // the Unix front end's own options
    let mut force_interactive = false;
    for a in left {
        if a.starts_with(b"-") {
            match a.as_slice() {
                b"--no-readline" => {}
                b"-f" | b"-e" => not_yet(&a),
                _ if a.starts_with(b"--file=") => not_yet(&a),
                b"--args" => break,
                b"--interactive" => {
                    force_interactive = true;
                    break;
                }
                _ => show_message(&format!("WARNING: unknown option '{}'\n", String::from_utf8_lossy(&a))),
            }
        } else {
            show_message(&format!("ARGUMENT '{}' __ignored__\n", String::from_utf8_lossy(&a)));
        }
    }
    // the system Renviron, then (unless --no-environ) the site's and the
    // user's, with R_HOME's directories as R's script exports them
    // SAFETY: the caller's contract (the environment is this thread's).
    unsafe { robigo_rtapi::boot::prepare_env(&home, !no_renviron) };
    // R_SetParams, then R_Interactive as the console decides it
    // SAFETY: embed.c's globals, on the thread starting R.
    unsafe {
        R_NoEcho = no_echo as c_int;
        // SAFETY: isatty of fd 0 reads nothing of ours.
        let tty = libc::isatty(0) == 1;
        R_Interactive = (interactive && (force_interactive || tty)) as c_int;
        interactive = R_Interactive != 0;
        // (the path, for R_Home: leaked, as GNU R's getenv result lives on)
        R_Home = CString::new(home.as_os_str().as_bytes()).map_or(std::ptr::null_mut(), CString::into_raw);
        // on Unix the console is a file: stdio writes it
        robigo_libr_std_files();
    }
    // Since users' expectations for save/no-save will differ, they are
    // forced to specify in the non-interactive case.
    if !interactive && save != SA_SAVE && save != SA_NOSAVE {
        suicide("you must specify '--save', '--no-save' or '--vanilla'");
    }
    let save = match save {
        SA_NOSAVE => SaveAction::NoSave,
        SA_SAVE => SaveAction::Save,
        _ => SaveAction::Ask,
    };
    *PARAMS.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Params { home, quiet, restore: restore == SA_RESTORE, save, site_file, init_file, command_args: args });
    0
}

/// The console of the embedded session: GNU R's `Rprintf` and `REprintf`
/// ends (`R_Outputfile` and `R_Consolefile`, else the application's
/// `ptr_R_WriteConsole`/`ptr_R_WriteConsoleEx`), read at every write as
/// GNU R reads them (`embed.c`).
struct HostOut;
struct HostErr;

impl std::io::Write for HostOut {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        // SAFETY: `b` is `b.len()` readable bytes.
        unsafe { robigo_libr_console_out(b.as_ptr(), b.len()) };
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        // SAFETY: fflush of embed.c's R_Outputfile.
        unsafe { robigo_libr_console_flush() };
        Ok(())
    }
}

impl std::io::Write for HostErr {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        // SAFETY: `b` is `b.len()` readable bytes.
        unsafe { robigo_libr_console_err(b.as_ptr(), b.len()) };
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The embedded session, given to the application's C code for the life
/// of the process (leaked: never dropped, as GNU R's state is never
/// freed).
struct Session {
    _iso: robigo_rtcore::OwnedIsolate,
    _hosted: robigo_rtcore::Hosted,
}

/// `setup_Rmainloop()`: R started with `Rf_initialize_R`'s settings and
/// the globals as the application left them (`R_Interactive`, `R_NoEcho`,
/// `R_SignalHandlers`, `R_CStackLimit`, the console's), by the binary's
/// start ([`robigo_rtapi::boot::begin`]); then the session is the
/// application's C code's, on this thread. An error in the start halts R
/// as GNU R's `check_session_exit` does (the process ends with status 1),
/// a suicide with status 2.
///
/// # Safety
/// After `Rf_initialize_R`, on the thread that called it, with
/// `Rf_initialize_R`'s contract on the environment.
// R: main/main.c:setup_Rmainloop
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setup_Rmainloop() {
    let Some(p) = PARAMS.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        suicide("robigo: setup_Rmainloop without Rf_initialize_R, or a second time")
    };
    // SAFETY: embed.c's globals, on the thread starting R.
    let (no_echo, interactive, sigint, c_stack) = unsafe {
        let c_stack = robigo_rtapi::boot::CStack { start: R_CStackStart, limit: R_CStackLimit };
        (R_NoEcho != 0, R_Interactive != 0, R_SignalHandlers != 0, c_stack)
    };
    let setup = Setup {
        home: &p.home,
        no_echo,
        quiet: p.quiet,
        interactive,
        command_args: Some(p.command_args),
        engine: Engine::FromEnv,
        console: Some(Console::new(Box::new(HostOut), Box::new(HostErr))),
        sigint,
        site_file: p.site_file,
        init_file: p.init_file,
        restore: p.restore,
        c_stack: Some(c_stack),
        // the process's one R, as GNU R's embedded R is: SIGINT (with
        // R_SignalHandlers) and R_interrupts_pending/R_interrupts_suspended,
        // which embed.c's R_SelectEx reads and writes, are the session's
        process_runtime: true,
    };
    // SAFETY: Rf_initialize_R's contract, which the application upholds
    // for the session's life: EnvWrites::assume's.
    let Begun { mut iso, started } = match unsafe { robigo_rtapi::boot::begin(setup) } {
        Ok(b) => b,
        Err(StartError::Codeset(c)) => suicide(&format!(
            "robigo: a locale whose codeset is '{}' is not implemented yet",
            String::from_utf8_lossy(&c)
        )),
        Err(StartError::Torture(m)) => suicide(&format!("robigo: {m}")),
        Err(StartError::TempDir(m)) => suicide(&m),
        Err(StartError::Stage0(e)) => suicide(&format!("robigo: stage 0: {e}")),
        Err(StartError::ProcessRuntime) => suicide("robigo: another isolate of this process is its R"),
    };
    let cx = iso.cx();
    // R_Interactive: the application's global from here on, read at each
    // use (begin set the session's from it, which the start alone used)
    robigo_rtbuiltins::sysutils::bind_interactive(cx, host_interactive());
    match started {
        Started::Ready => {}
        // check_session_exit: R_CleanUp(SA_NOSAVE, 1, 0)
        Started::Halt => match robigo_rt::repl::r_clean_up(cx, SaveAction::NoSave, 1, false) {
            Ok(never) => match never {},
            Err(_) => unreachable!("robigo: SA_NOSAVE saves nothing"),
        },
        Started::Suicide => match robigo_rt::repl::clean_up(cx, SaveAction::Suicide, 2, false) {
            Ok(never) => match never {},
            Err(_) => unreachable!("robigo: SA_SUICIDE saves nothing"),
        },
    }
    robigo_rt::repl::set_save_action(cx, p.save);
    // R_CStackLimit with setup_Rmainloop's adjustments (begin applied the
    // application's before the start), written back as GNU R leaves it
    let limit = cx.c_stack_info().limit;
    // R_TempDir, the session's (InitTempDir); the SEXP globals' data copies
    let tmp = cx.temp_dir().and_then(|d| CString::new(d).ok());
    // SAFETY: embed.c's globals on the thread that owns R; the block is the
    // isolate's, live for the process (the session is never dropped).
    unsafe {
        R_CStackLimit = limit.unwrap_or(usize::MAX);
        R_TempDir = tmp.map_or(std::ptr::null_mut(), CString::into_raw);
        robigo_libr_fill_globals(cx.cglobals_ptr().cast());
    }
    // SAFETY: this thread made the isolate (begin, above), its capability
    // is not borrowed past here, and the owner is leaked below, so it is
    // reached only through the exports from now on.
    let hosted = unsafe { iso.enter_host() };
    let _session: &'static mut Session = Box::leak(Box::new(Session { _iso: iso, _hosted: hosted }));
}

/// A GNU R entry point robigo's embedded R does not have yet: `R_Suicide`
/// says so.
fn not_implemented(name: &str) -> ! {
    suicide(&format!("robigo: '{name}' is not implemented yet"))
}

/// `R_ReplDLLinit()`: not implemented (robigo's console runs a whole
/// session, `run_Rmainloop`, not one statement at a time).
// R: main/main.c:R_ReplDLLinit
#[unsafe(no_mangle)]
pub extern "C" fn R_ReplDLLinit() {
    not_implemented("R_ReplDLLinit")
}

/// `R_ReplDLLdo1()`: not implemented (as [`R_ReplDLLinit`]).
// R: main/main.c:R_ReplDLLdo1
#[unsafe(no_mangle)]
pub extern "C" fn R_ReplDLLdo1() -> c_int {
    not_implemented("R_ReplDLLdo1")
}

/// `R_SetParams`' settings that are not `Rinterface.h` globals (embed.c,
/// which ports `R_SetParams` and refuses what robigo cannot set), for
/// `setup_Rmainloop`. Between `Rf_initialize_R` and `setup_Rmainloop`
/// only: elsewhere `R_Suicide` says it is not implemented.
// R: main/startup.c:R_SetParams
#[unsafe(no_mangle)]
pub extern "C" fn robigo_libr_set_params(quiet: c_int, site: c_int, init: c_int, restore: c_int, save: c_int) {
    let mut params = PARAMS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = params.as_mut() else {
        drop(params);
        suicide("robigo: R_SetParams other than between Rf_initialize_R and setup_Rmainloop is not implemented yet")
    };
    p.quiet = quiet != 0;
    p.site_file = site != 0;
    p.init_file = init != 0;
    p.restore = restore == SA_RESTORE;
    p.save = save_action(save).unwrap_or(SaveAction::Ask);
}

/// `argv[0..argc]` as the session's command-line arguments.
///
/// # Safety
/// `argv` holds `argc` NUL-terminated strings.
unsafe fn args_of(argc: c_int, argv: *mut *mut c_char) -> Vec<Vec<u8>> {
    (0..usize::try_from(argc).unwrap_or(0))
        // SAFETY: the caller's contract.
        .map(|i| unsafe { std::ffi::CStr::from_ptr(*argv.add(i)) }.to_bytes().to_vec())
        .collect()
}

/// `R_set_command_line_arguments(argc, argv)`: what `commandArgs()`
/// returns. Before `Rf_initialize_R` there is nothing to set (it sets its
/// own arguments, as GNU R's does); before `setup_Rmainloop` they are kept
/// for the session; after, the session's are replaced.
///
/// # Safety
/// `argv` holds `argc` NUL-terminated strings; after `setup_Rmainloop`, on
/// R's thread.
// R: main/CommandLineArgs.c:R_set_command_line_arguments
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_set_command_line_arguments(argc: c_int, argv: *mut *mut c_char) {
    // SAFETY: the caller's contract.
    let args = unsafe { args_of(argc, argv) };
    if !INITIALIZED.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let mut params = PARAMS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = params.as_mut() {
        p.command_args = args;
        return;
    }
    drop(params);
    let len = args.len();
    let mut joined = Vec::new();
    for a in args {
        joined.extend_from_slice(&a);
        joined.push(0);
    }
    // SAFETY: `len` NUL-terminated strings in `joined`; R's thread (the
    // caller's contract).
    unsafe { robigo_libr_session_command_args(joined.as_ptr().cast(), joined.len(), len) };
}

/// `process_system_Renviron()`: `R_HOME/etc/Renviron`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_system_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_system_Renviron() {
    if let Some(h) = std::env::var_os("R_HOME") {
        // SAFETY: the caller's contract.
        unsafe { robigo_rtapi::renviron::process_system_renviron(std::path::Path::new(&h)) };
    }
}

/// `process_site_Renviron()`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_site_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_site_Renviron() {
    if let Some(h) = std::env::var_os("R_HOME") {
        // SAFETY: the caller's contract.
        unsafe { robigo_rtapi::renviron::process_site_renviron(std::path::Path::new(&h)) };
    }
}

/// `process_user_Renviron()`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_user_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_user_Renviron() {
    // SAFETY: the caller's contract.
    unsafe { robigo_rtapi::renviron::process_user_renviron() };
}

/// GNU R's `SA_TYPE` as robigo's save action (`R_CleanUp`'s first
/// argument): `SA_NORESTORE` and `SA_RESTORE` are no save actions.
fn save_action(sa: c_int) -> Option<SaveAction> {
    Some(match sa {
        SA_DEFAULT => SaveAction::Default,
        SA_NOSAVE => SaveAction::NoSave,
        SA_SAVE => SaveAction::Save,
        SA_SAVEASK => SaveAction::Ask,
        SA_SUICIDE => SaveAction::Suicide,
        _ => return None,
    })
}

robigo_rtapi::entry! {
    /// `Rf_endEmbeddedR(fatal)`: the exit finalizers, the devices closed
    /// unless `fatal`, the session's temporary directory removed, and the
    /// warnings printed unless `fatal`. R stays as it is for the
    /// application's last calls; the process is the application's to end.
    // R: unix/Rembedded.c:Rf_endEmbeddedR
    [1] fn Rf_endEmbeddedR(fatal: c_int) -> () => |cx, _s| {
        robigo_rt::repl::clean_up_tail(cx, fatal != 0);
        Ok(())
    }

    /// `R_dot_Last()`: `.Last()` and `.Last.sys()` at the top level, as a
    /// session's end runs them (an embedding application's own end: rpy2's
    /// `endr`). An error in either is reported, and the rest is skipped.
    // R: main/main.c:R_dot_Last
    [0] fn R_dot_Last() -> () => |cx, _s| {
        robigo_rt::repl::dot_last(cx);
        Ok(())
    }

    /// The running session's `commandArgs()`: `n` NUL-terminated strings
    /// in `buf[0..len]` (`R_set_command_line_arguments` after the start).
    // R: main/CommandLineArgs.c:R_set_command_line_arguments
    [3] fn robigo_libr_session_command_args(buf: *const c_char, len: usize, n: usize) -> () => |cx, _s| {
        // SAFETY: R_set_command_line_arguments' buffer, alive for the call.
        let bytes = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
        let args: Vec<Vec<u8>> = bytes.split(|&b| b == 0).take(n).map(<[u8]>::to_vec).collect();
        robigo_rtbuiltins::sysutils::set_command_args(cx, args);
        Ok(())
    }

    /// `R_RunExitFinalizers()`.
    // R: main/memory.c:R_RunExitFinalizers
    [0] fn R_RunExitFinalizers() -> () => |cx, _s| {
        robigo_rt::fin::run_exit_finalizers(cx);
        Ok(())
    }

    /// `R_CleanTempDir()`.
    // R: main/sysutils.c:R_CleanTempDir
    [0] fn R_CleanTempDir() -> () => |cx, _s| {
        robigo_rtbuiltins::sysutils::clean_temp_dir(cx);
        Ok(())
    }

    /// `Rf_KillAllDevices()`: the open graphics devices closed (the
    /// session's exit hook, which `R_CleanUp` runs too).
    // R: main/devices.c:KillAllDevices
    [0] fn Rf_KillAllDevices() -> () => |cx, _s| {
        if let Some(hook) = cx.ext::<robigo_rt::repl::ExitCleanupHook>().map(|h| h.0) {
            hook(cx);
        }
        Ok(())
    }

    /// `run_Rmainloop()`: the console's read-eval-print loop over the
    /// process's standard input, then `end_Rmainloop`'s `R_CleanUp`, which
    /// ends the process. An application's own `ptr_R_ReadConsole` is not
    /// read (not implemented: robigo's console reads standard input).
    // R: main/main.c:run_Rmainloop, end_Rmainloop
    [0] fn run_Rmainloop() -> () => |cx, _s| {
        if !std_read_console() {
            not_implemented("run_Rmainloop with an application's ptr_R_ReadConsole");
        }
        let input = robigo_rt::repl::StdinBuf::new();
        if !robigo_rt::repl::run_session(cx, &mut robigo_rt::repl::Input::Stdin(input)) {
            // R: main.c:check_session_exit
            cx.reprintf(b"Execution halted\n");
            match robigo_rt::repl::r_clean_up(cx, SaveAction::NoSave, 1, false) {
                Ok(never) => match never {},
                Err(e) => return Err(e),
            }
        }
        // end_Rmainloop's R_CleanUp(SA_DEFAULT, 0, 1): .Last ran in run_session
        match robigo_rt::repl::r_clean_up(cx, SaveAction::Default, 0, false) {
            Ok(never) => match never {},
            Err(e) => Err(e),
        }
    }

    /// The session's `Rstd_Suicide` (`embed.c`'s, once R is up): the
    /// message, then `R_CleanUp(SA_SUICIDE, 2, 0)`.
    // R: unix/sys-std.c:Rstd_Suicide
    [1] fn robigo_libr_suicide(s: *const c_char) -> () => |cx, _s| {
        let mut m = b"Fatal error: ".to_vec();
        if !s.is_null() {
            // SAFETY: C's contract: a NUL-terminated message.
            m.extend_from_slice(unsafe { CStr::from_ptr(s) }.to_bytes());
        }
        m.push(b'\n');
        cx.reprintf(&m);
        // R_CleanUp(SA_SUICIDE, 2, 0)
        match robigo_rt::repl::r_clean_up(cx, SaveAction::Suicide, 2, false) {
            Ok(never) => match never {},
            Err(e) => Err(e),
        }
    }

    /// robigo's `Rstd_CleanUp`, `ptr_R_CleanUp`'s default (`R_CleanUp`):
    /// the save action, `.Last` with `runLast`, the exit finalizers, the
    /// temporary directory, the warnings, and the process's end with
    /// `status`. An error saving the image is the caller's.
    // R: unix/sys-std.c:Rstd_CleanUp
    [3] fn robigo_libr_clean_up(saveact: c_int, status: c_int, run_last: c_int) -> () => |cx, _s| {
        let Some(sa) = save_action(saveact) else {
            return Err(cx.error("robigo: R_CleanUp of a restore action"));
        };
        match robigo_rt::repl::clean_up(cx, sa, status, run_last != 0) {
            Ok(never) => match never {},
            Err(e) => Err(e),
        }
    }
}

/// Whether `ptr_R_ReadConsole` is still `Rf_initialize_R`'s default, the
/// console robigo reads (`embed.c`).
fn std_read_console() -> bool {
    // SAFETY: a read of embed.c's pointer on R's thread.
    unsafe { robigo_libr_std_read_console() != 0 }
}
