//! robigo-libr: robigo's runtime as GNU R's shared library, `libR.so`
//! (docs/distribution.md, "Run R", "In process"), for applications that
//! embed R: rpy2, `reticulate`-style launchers, plain C programs. They load
//! `libR.so`, call `Rf_initEmbeddedR(argc, argv)` (or `Rf_initialize_R`,
//! their settings, then `setup_Rmainloop`), the C API, and
//! `Rf_endEmbeddedR`.
//!
//! The library is built directly by Cargo as a `cdylib` (`librobigo_libr.so`
//! / `librobigo_libr.dylib`, staged to `libR.so` / `libR.dylib` by
//! `scripts/libr.sh`) using the exact generated export allowlists
//! (`libr-exports.{ver,exp,def}`) and section ordering (`rtapi-cold-text.ld`),
//! so that it exports the executable's C API plus the embedding API of GNU R's
//! `Rembedded.h` and `Rinterface.h` defined here (Rust) and in `embed.c` (C:
//! the globals the application sets, and the console it writes through). The
//! `robigo` executable links none of this.
//!
//! The start is shared with the CLI through [`robigo_session`] and
//! [`robigo_rtapi::boot::begin_session`]: `Rf_initialize_R` ports GNU R's
//! front-end settings and `setup_Rmainloop` hands a [`robigo_session::SessionBuilder`]
//! config to `begin_session`, then gives the isolate to the application's C
//! code ([`robigo_rtcore::OwnedIsolate::enter_host`]) on the thread that
//! started it, where it stays for the life of the process: GNU R's embedded R
//! is never taken down either (`Rf_endEmbeddedR` cleans up, and an
//! application may still `UNPROTECT` after it, as GNU R's own
//! `tests/Embedding` programs do).
//!
//! `unsafe`: the exports are C's (`extern "C"`, raw pointers from C), the
//! C globals of `embed.c` are read and written as GNU R's front end reads
//! and writes them, and the start writes the process environment as GNU
//! R's `Rf_initialize_R` does. Each block says what it relies on.

#![allow(unsafe_code)]

use robigo_rt::repl::SaveAction;
use robigo_rtcore::Console;
use robigo_rtcore::clib::os_bytes;
use robigo_session::{Begun, CliMeta, HeapParams, SessionBuilder, Started};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

// Rebuild when another checkout built last in a shared target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// GNU R's `SA_TYPE` (`R_ext/RStartup.h`).
const SA_RESTORE: c_int = 1;
const SA_DEFAULT: c_int = 2;
const SA_NOSAVE: c_int = 3;
const SA_SAVE: c_int = 4;
const SA_SAVEASK: c_int = 5;
const SA_SUICIDE: c_int = 6;

/// Internal Rust callbacks handed to `embed.c` via `robigo_libr_set_rust_hooks`
/// so no un-allowlisted `robigo_libr_*` symbols are exported by the `cdylib`.
#[repr(C)]
struct RustHooks {
    set_params: extern "C" fn(c_int, c_int, c_int, c_int, c_int, usize, usize, usize, usize, usize),
    sync_save_action: extern "C" fn(c_int),
    print_version: extern "C" fn(),
    suicide: unsafe extern "C" fn(*const c_char),
    clean_up: unsafe extern "C" fn(c_int, c_int, c_int),
}

unsafe extern "C" {
    // embed.c's globals (Rinterface.h)
    static mut R_Interactive: c_int;
    static mut R_NoEcho: c_int;
    static mut R_SignalHandlers: c_int;
    static mut R_Home: *mut c_char;
    static mut R_TempDir: *mut c_char;
    static mut R_DirtyImage: c_int;
    static mut SaveAction: c_int;
    fn robigo_libr_set_rust_hooks(h: *const RustHooks);
    fn robigo_libr_std_callbacks();
    fn robigo_libr_std_files();
    fn robigo_libr_show_message(s: *const c_char);
    fn robigo_libr_fill_globals(g: *const std::ffi::c_void);
    fn robigo_libr_console_out(buf: *const u8, len: usize);
    fn robigo_libr_console_err(buf: *const u8, len: usize);
    fn robigo_libr_console_flush();
    fn R_Suicide(s: *const c_char) -> !;
    fn R_setStartTime();
    fn R_setupHistory();
    fn R_DefParamsEx(rp: *mut StructRstart, version: c_int) -> c_int;
    fn R_SizeFromEnv(rp: *mut StructRstart);
    fn R_SetParams(rp: *mut StructRstart);
    fn R_common_command_line(pac: *mut c_int, argv: *mut *mut c_char, rp: *mut StructRstart);
    // embed.c's front end (robigo_rtcore::FrontEnd): HostFns
    fn robigo_libr_fe_show_message(data: *mut c_void) -> usize;
    fn robigo_libr_fe_reset_console(data: *mut c_void) -> usize;
    fn robigo_libr_fe_flush_console(data: *mut c_void) -> usize;
    fn robigo_libr_fe_clearerr_console(data: *mut c_void) -> usize;
    fn robigo_libr_fe_busy(data: *mut c_void) -> usize;
    fn robigo_libr_fe_process_events(data: *mut c_void) -> usize;
    fn robigo_libr_fe_has_process_events() -> c_int;
    fn robigo_libr_fe_clean_up(data: *mut c_void) -> usize;
    fn robigo_libr_fe_read_console(data: *mut c_void) -> usize;
    fn robigo_libr_fe_reader_bypass() -> *const c_char;
    fn robigo_libr_fe_unhonoured(which: c_int) -> *const c_char;
}

/// The application's front end as the runtime calls it
/// ([`robigo_rtcore::FrontEnd`]): `embed.c`'s dispatchers, each reading
/// the application's `ptr_R_*` at the call. Installed by `Rf_initialize_R`
/// (GNU R's start calls them too: an error in a profile resets the
/// console through them), on R's thread, from which the runtime calls them.
fn install_front_end() {
    fn name(p: *const c_char) -> Option<&'static str> {
        // SAFETY: embed.c's names are NUL-terminated static literals.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("callback"))
    }
    fn reader_bypass() -> Option<&'static str> {
        // SAFETY: embed.c's check of its pointers, on R's thread.
        name(unsafe { robigo_libr_fe_reader_bypass() })
    }
    fn unhonoured(which: robigo_rtcore::Unhonoured) -> Option<&'static str> {
        let w = match which {
            robigo_rtcore::Unhonoured::ShowFiles => 0,
            robigo_rtcore::Unhonoured::EditFile => 1,
        };
        // SAFETY: embed.c's check of its pointers, on R's thread.
        name(unsafe { robigo_libr_fe_unhonoured(w) })
    }
    fn has_process_events() -> bool {
        // SAFETY: embed.c's check of its pointers, on R's thread.
        unsafe { robigo_libr_fe_has_process_events() != 0 }
    }
    // (the callbacks are embed.c's dispatchers themselves, called from the
    // runtime's host transitions with the data words FrontEnd names)
    robigo_rtcore::set_front_end(robigo_rtcore::FrontEnd {
        show_message: robigo_libr_fe_show_message,
        reset_console: robigo_libr_fe_reset_console,
        flush_console: robigo_libr_fe_flush_console,
        clearerr_console: robigo_libr_fe_clearerr_console,
        busy: robigo_libr_fe_busy,
        process_events: robigo_libr_fe_process_events,
        has_process_events,
        clean_up: robigo_libr_fe_clean_up,
        reader_bypass,
        read_console: robigo_libr_fe_read_console,
        unhonoured,
    });
}

/// `R_ext/RStartup.h`'s `structRstart` (Unix layout, matching `embed.c`).
#[repr(C)]
struct StructRstart {
    r_quiet: c_int,
    r_no_echo: c_int,
    r_interactive: c_int,
    r_verbose: c_int,
    load_site_file: c_int,
    load_init_file: c_int,
    debug_init_file: c_int,
    restore_action: c_int,
    save_action: c_int,
    vsize: usize,
    nsize: usize,
    max_vsize: usize,
    max_nsize: usize,
    ppsize: usize,
    no_renviron_and_version: c_int,
    nconnections: c_int,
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

/// The application's `R_DirtyImage`, bound to the isolate so R global-env
/// mutations and C writes stay in sync in both directions.
fn host_dirty_image_get() -> bool {
    // SAFETY: embed.c's global on R's thread.
    unsafe { R_DirtyImage != 0 }
}

fn host_dirty_image_set(on: bool) {
    // SAFETY: embed.c's global on R's thread.
    unsafe { R_DirtyImage = c_int::from(on) }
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
    heap: Option<HeapParams>,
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

/// Format the diagnostic printed to stderr when [`contain_c_panic`] catches a
/// Rust panic at a `robigo-libr` C ABI boundary.
fn c_panic_message(entry: &str, payload: &(dyn std::any::Any + Send)) -> String {
    let msg = robigo_rtcore::panic_payload_message(payload);
    format!("robigo: fatal panic in {entry}: {msg}\n")
}

/// Contain any Rust panic inside a plain `extern "C"` entry point of
/// `robigo-libr` before it can cross the C ABI boundary (`#1276`).
///
/// `AssertUnwindSafe` is sound here solely because this helper never resumes
/// execution after catching a panic: the `Err` branch unconditionally calls
/// `std::process::abort()`. Destructors of captured state (`PARAMS` lock
/// guards, raw `argv` pointers) run during unwind, but their post-state is
/// never observed; a caught panic must never be rethrown or logged-and-continued
/// from this boundary.
fn contain_c_panic<R>(entry: &str, f: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(payload) => {
            use std::io::Write;
            let diag = c_panic_message(entry, payload.as_ref());
            let mut err = std::io::stderr();
            let _ = err.write_all(diag.as_bytes());
            let _ = err.flush();
            std::process::abort()
        }
    }
}

/// Entry point exported by `R.dll` on Windows (and available in `libR`) so
/// thin CLI launchers (`robigo.exe`, `R.exe`, `Rscript.exe`) run inside the
/// same `R.dll` runtime instance that native package `.dll`s link against.
///
/// # Safety
/// Must be called once as the process's main entry point on the initial
/// thread before any other thread exists (same precondition as
/// [`robigo_rtapi::cli::run_main`]).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_cli_main() -> ! {
    contain_c_panic("robigo_cli_main", || {
        // SAFETY: caller upholds `run_main`'s single-threaded process entry contract.
        unsafe {
            robigo_rtapi::cli::run_main(CliMeta {
                name: "robigo",
                version: env!("CARGO_PKG_VERSION"),
                build_id: robigo_rtapi::cli::BUILD_ID,
            })
        }
    })
}

/// `Rf_initialize_R(ac, av)`: the settings of GNU R's Unix front end from
/// its arguments and the environment, for `setup_Rmainloop`. Returns 0.
///
/// What robigo has not got is refused with `R_Suicide` (a start that went
/// on would not be the one asked for): `--verbose`, `-e`, `-f` and
/// `--file=` (the console's input; an embedded R reads its application's),
/// `--encoding` (with a value), and `--max-connections` with a value
/// greater than 128. The other GNU R options (`--save`, `--restore`,
/// `--min-vsize`, `--min-nsize`, `--max-ppsize`, `--max-connections` up to
/// 128, ...) are handled by `R_common_command_line` (`embed.c`).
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
    contain_c_panic("Rf_initialize_R", || {
        // SAFETY: caller upholds `Rf_initialize_R`'s `av`/`ac` and env contract.
        unsafe { rf_initialize_r_inner(ac, av) }
    })
}

/// # Safety
/// As [`Rf_initialize_R`]: `av` holds `ac` NUL-terminated strings (`av[0]` is
/// the program's name), and no other thread reads or writes the process
/// environment meanwhile (nor until `Rf_endEmbeddedR`).
unsafe fn rf_initialize_r_inner(ac: c_int, av: *mut *mut c_char) -> c_int {
    if INITIALIZED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        // Avoid `eprintln!` panicking across the `extern "C"` ABI boundary on
        // a closed stderr pipe; report best-effort and exit cleanly.
        use std::io::Write;
        let _ = std::io::stderr().write_all(b"R is already initialized\n");
        std::process::exit(1);
    }
    // Populate `robigo-rtcore`'s process C-stack words (`R_CStackStart`,
    // `R_CStackLimit`) from this thread's stack bounds and soft RLIMIT_STACK so
    // the embedding host can inspect or override them before `setup_Rmainloop`.
    robigo_session::init_cstack_globals();
    let hooks = RustHooks {
        set_params: robigo_libr_set_params,
        sync_save_action: robigo_libr_sync_save_action,
        print_version: robigo_libr_print_version,
        suicide: robigo_libr_suicide,
        clean_up: robigo_libr_clean_up,
    };
    // SAFETY: embed.c's pointers, set on the thread starting R before
    // anything reads them.
    unsafe {
        robigo_libr_set_rust_hooks(&hooks);
        robigo_libr_std_callbacks();
        R_setStartTime();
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
    // R_DefParamsEx + R_common_command_line (single shared parser with embed.c)
    // SAFETY: `rp` is a zeroed `StructRstart` matching `embed.c`'s layout;
    // `c_args` holds NUL-terminated copies of argv[0] + remaining args.
    let mut rp: StructRstart = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    unsafe { R_DefParamsEx(&mut rp, 0) };
    let mut c_args: Vec<CString> = Vec::with_capacity(rest.len() + 1);
    let prog = args.first().map(Vec::as_slice).unwrap_or(b"R");
    c_args.push(CString::new(prog.iter().copied().take_while(|&b| b != 0).collect::<Vec<u8>>()).unwrap());
    for a in &rest {
        c_args.push(CString::new(a.iter().copied().take_while(|&b| b != 0).collect::<Vec<u8>>()).unwrap());
    }
    let mut c_ptrs: Vec<*mut c_char> = c_args.iter().map(|s| s.as_ptr().cast_mut()).collect();
    let mut c_ac = c_ptrs.len() as c_int;
    // SAFETY: `c_ptrs` has `c_ac` valid NUL-terminated pointers.
    unsafe { R_common_command_line(&mut c_ac, c_ptrs.as_mut_ptr(), &mut rp) };
    let left: Vec<Vec<u8>> = (1..c_ac.max(1) as usize)
        // SAFETY: `R_common_command_line` compacts surviving pointers from `c_ptrs`.
        .map(|i| unsafe { CStr::from_ptr(c_ptrs[i]) }.to_bytes().to_vec())
        .collect();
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
    // NoRenviron is the low 16 bits of `no_renviron_and_version` (little-endian).
    let no_renviron = (rp.no_renviron_and_version & 0xffff) != 0;
    // Seed PARAMS before R_SetParams (which writes into PARAMS).
    *PARAMS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Params {
        home: home.clone(),
        quiet: rp.r_quiet != 0,
        restore: rp.restore_action == SA_RESTORE,
        save: save_action(rp.save_action).unwrap_or(SaveAction::Ask),
        site_file: rp.load_site_file != 0,
        init_file: rp.load_init_file != 0,
        command_args: args,
        heap: None,
    });
    // the system Renviron, then (unless --no-environ) the site's and the
    // user's, with R_HOME's directories as R's script exports them
    // SAFETY: the caller's contract (the environment is this thread's).
    unsafe { robigo_session::prepare_env(&home, !no_renviron) };
    // R: unix/system.c:505-511 — apply params, and re-read env sizes after
    // site/user Renviron when enabled.
    // SAFETY: embed.c's globals, on the thread starting R.
    unsafe {
        if !no_renviron {
            R_SizeFromEnv(&mut rp);
        }
        R_SetParams(&mut rp);
        let tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
        R_Interactive = ((rp.r_interactive != 0) && (force_interactive || tty)) as c_int;
        let interactive = R_Interactive != 0;
        // (the path, for R_Home: leaked, as GNU R's getenv result lives on)
        R_Home = CString::new(os_bytes(home.as_os_str())).map_or(std::ptr::null_mut(), CString::into_raw);
        // on Unix the console is a file: stdio writes it
        robigo_libr_std_files();
        // Since users' expectations for save/no-save will differ, they are
        // forced to specify in the non-interactive case.
        if !interactive && SaveAction != SA_SAVE && SaveAction != SA_NOSAVE {
            suicide("you must specify '--save', '--no-save' or '--vanilla'");
        }
        R_setupHistory();
    }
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
    contain_c_panic("setup_Rmainloop", || {
        // SAFETY: caller upholds `setup_Rmainloop`'s thread and env contract.
        unsafe { setup_r_mainloop_inner() }
    })
}

/// # Safety
/// As [`setup_Rmainloop`]: called after [`Rf_initialize_R`] on the thread that
/// called it, upholding [`Rf_initialize_R`]'s environment contract.
unsafe fn setup_r_mainloop_inner() {
    let Some(p) = PARAMS.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        suicide("robigo: setup_Rmainloop without Rf_initialize_R, or a second time")
    };
    // SAFETY: embed.c's globals, on the thread starting R.
    let (no_echo, interactive, sigint) = unsafe { (R_NoEcho != 0, R_Interactive != 0, R_SignalHandlers != 0) };
    // the C stack words as the application left them, read before the
    // isolate takes them over (it writes its own measurement to them)
    let c_stack = robigo_session::read_cstack_globals();
    let cfg = SessionBuilder::new(&p.home)
        .no_echo(no_echo)
        .quiet(p.quiet)
        .interactive(interactive)
        .command_args(p.command_args)
        .console(Console::new(Box::new(HostOut), Box::new(HostErr)))
        .sigint(sigint)
        .site_file(p.site_file)
        .init_file(p.init_file)
        .restore(p.restore)
        .c_stack(c_stack)
        .heap_opt(p.heap)
        // the process's one R, as GNU R's embedded R is: SIGINT (with
        // R_SignalHandlers) and R_interrupts_pending/R_interrupts_suspended,
        // which embed.c's R_SelectEx reads and writes, are the session's
        .process_runtime(true)
        // R_Interactive, R_DirtyImage, and SaveAction bound live to embed.c's globals.
        .host_interactive(host_interactive())
        .host_dirty_image(host_dirty_image_get, host_dirty_image_set)
        .save_action(p.save)
        .build();
    // SAFETY: Rf_initialize_R's contract, which the application upholds
    // for the session's life: EnvWrites::assume's.
    let Begun { mut iso, started } = match unsafe { robigo_rtapi::boot::begin_session(cfg, None) } {
        Ok(b) => b,
        Err(e) => suicide(&e.format_for_suicide()),
    };
    let cx = iso.cx();
    match started {
        Started::Ready => {}
        // check_session_exit: R_CleanUp(SA_NOSAVE, 1, 0)
        // (an R error from the application's ptr_R_CleanUp, which then did
        // not end the process: robigo's clean-up does)
        Started::Halt => robigo_rt::repl::start_clean_up(cx, SaveAction::NoSave, 1),
        // R_Suicide's R_CleanUp(SA_SUICIDE, 2, 0), the application's
        // ptr_R_CleanUp included (the message is the start's)
        Started::Suicide => robigo_rt::repl::start_clean_up(cx, SaveAction::Suicide, 2),
    }
    // (R_CStackLimit with setup_Rmainloop's adjustments is the isolate's
    // word already: begin applied the application's before the start)
    // R_TempDir, the session's (InitTempDir); the SEXP globals' data copies
    let tmp = cx.temp_dir().and_then(|d| CString::new(d).ok());
    // SAFETY: embed.c's globals on the thread that owns R; the block is the
    // isolate's, live for the process (the session is never dropped).
    unsafe {
        R_TempDir = tmp.map_or(std::ptr::null_mut(), CString::into_raw);
        robigo_libr_fill_globals(cx.cglobals_ptr().cast());
    }
    // SAFETY: this thread made the isolate (begin, above), its capability
    // is not borrowed past here, and the owner is leaked below, so it is
    // reached only through the exports from now on.
    let hosted = unsafe { iso.enter_host() };
    let _session: &'static mut Session = Box::leak(Box::new(Session { _iso: iso, _hosted: hosted }));
}

/// `R_SetParams`' settings that are not `Rinterface.h` globals (embed.c,
/// which ports `R_SetParams` and validates heap/protect-stack sizes), for
/// `setup_Rmainloop`. Between `Rf_initialize_R` and `setup_Rmainloop`
/// only: elsewhere `R_Suicide` says it is not implemented.
// R: main/startup.c:R_SetParams
#[allow(clippy::too_many_arguments)]
extern "C" fn robigo_libr_set_params(
    quiet: c_int,
    site: c_int,
    init: c_int,
    restore: c_int,
    save: c_int,
    vsize: usize,
    nsize: usize,
    max_vsize: usize,
    max_nsize: usize,
    ppsize: usize,
) {
    contain_c_panic("R_SetParams", || {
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
        p.heap = Some(HeapParams {
            vsize: Some(vsize),
            nsize: Some(nsize),
            max_vsize: Some(max_vsize),
            max_nsize: Some(max_nsize),
            ppsize: Some(ppsize),
        });
    });
}

/// Called by `embed.c`'s `R_SetSaveAction` to keep `PARAMS.save` (before
/// `setup_Rmainloop`) or the running session's save action in sync.
extern "C" fn robigo_libr_sync_save_action(save: c_int) {
    contain_c_panic("R_SetSaveAction", || {
        let Some(sa) = save_action(save) else {
            show_message("WARNING: invalid save action ignored");
            return;
        };
        let mut params = PARAMS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = params.as_mut() {
            p.save = sa;
            return;
        }
        drop(params);
        if INITIALIZED.load(std::sync::atomic::Ordering::SeqCst) {
            // SAFETY: after setup_Rmainloop, on R's thread.
            unsafe { robigo_libr_session_set_save_action(save) };
        }
    });
}

/// Called by `embed.c`'s `R_common_command_line` for `--version`.
extern "C" fn robigo_libr_print_version() {
    contain_c_panic("R_common_command_line(--version)", || {
        let v = robigo_session::r_version_banner();
        show_message(v.strip_suffix('\n').unwrap_or(&v));
    });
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
    contain_c_panic("R_set_command_line_arguments", || {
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
    });
}

/// `process_system_Renviron()`: `R_HOME/etc/Renviron`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_system_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_system_Renviron() {
    contain_c_panic("process_system_Renviron", || {
        if let Some(h) = std::env::var_os("R_HOME") {
            // SAFETY: the caller's contract.
            unsafe { robigo_session::renviron::process_system_renviron(std::path::Path::new(&h)) };
        }
    });
}

/// `process_site_Renviron()`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_site_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_site_Renviron() {
    contain_c_panic("process_site_Renviron", || {
        if let Some(h) = std::env::var_os("R_HOME") {
            // SAFETY: the caller's contract.
            unsafe { robigo_session::renviron::process_site_renviron(std::path::Path::new(&h)) };
        }
    });
}

/// `process_user_Renviron()`.
///
/// # Safety
/// As `Rf_initialize_R`'s, on the environment.
// R: main/Renviron.c:process_user_Renviron
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process_user_Renviron() {
    contain_c_panic("process_user_Renviron", || {
        // SAFETY: the caller's contract.
        unsafe { robigo_session::renviron::process_user_renviron() };
    });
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
        robigo_rt::report_translation_cache();
        robigo_rt::repl::clean_up_tail(cx, fatal != 0);
        Ok(())
    }

    /// `R_ReplDLLinit()`: initialize/reset the application's per-statement
    /// REPL (`DLLbuf`, `R_ConsoleIob`, `prompt_type = 1`).
    // R: main/main.c:R_ReplDLLinit
    [0] fn R_ReplDLLinit() -> () => |cx, _s| {
        robigo_rt::repl::repl_dll_init(cx);
        Ok(())
    }

    /// `R_ReplDLLdo1()`: run one iteration of the application's REPL,
    /// driving `ptr_R_ReadConsole`, `ptr_R_WriteConsole`/`Ex`, `ptr_R_Busy`,
    /// `ptr_R_ResetConsole`, `ptr_R_FlushConsole`, `ptr_R_ClearerrConsole`.
    // R: main/main.c:R_ReplDLLdo1
    [0] fn R_ReplDLLdo1() -> c_int => |cx, _s| {
        robigo_rt::repl::repl_dll_do1(cx)
    }

    /// `Rf_jump_to_toplevel()`: jump directly to `R_ToplevelContext`.
    // R: main/errors.c:jump_to_toplevel
    [0] fn Rf_jump_to_toplevel() -> () => |cx, _s| {
        Err(robigo_rt::conditions::jump_to_toplevel(cx))
    }

    /// `Rf_onintrNoResume()`: raise a non-resumable user interrupt.
    // R: main/errors.c:onintrNoResume
    [0] fn Rf_onintrNoResume() -> () => |cx, _s| {
        Err(robigo_rt::conditions::onintr_no_resume(cx))
    }

    /// `R_SaveGlobalEnvToFile(name)`.
    // R: main/saveload.c:R_SaveGlobalEnvToFile
    [1] fn R_SaveGlobalEnvToFile(name: *const c_char) -> () => |cx, _s| {
        if name.is_null() {
            return Err(cx.error("invalid file name"));
        }
        // SAFETY: C's contract: NUL-terminated file name.
        let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
        robigo_rt::repl::save_global_env_to_file(cx, bytes)
    }

    /// `R_RestoreGlobalEnvFromFile(name, quiet)`.
    // R: main/saveload.c:R_RestoreGlobalEnvFromFile
    [2] fn R_RestoreGlobalEnvFromFile(name: *const c_char, quiet: c_int) -> () => |cx, _s| {
        if name.is_null() {
            return Err(cx.error("invalid file name"));
        }
        // SAFETY: C's contract: NUL-terminated file name.
        let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
        robigo_rt::base::restore_global_env_from_file(cx, bytes, quiet != 0)
    }

    /// `R_dot_Last()`: `.Last()` and `.Last.sys()` at the top level, as a
    /// session's end runs them (an embedding application's own end: rpy2's
    /// `endr`). An error in either is reported, and the rest is skipped.
    // R: main/main.c:R_dot_Last
    [0] fn R_dot_Last() -> () => |cx, _s| {
        robigo_rt::repl::dot_last(cx);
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

    /// `run_Rmainloop()`: the console's read-eval-print loop (driving
    /// `ptr_R_ReadConsole` when replaced, else stdin), then `end_Rmainloop`'s
    /// trailing newline (unless `R_NoEcho`) and `R_CleanUp(SA_DEFAULT, 0, 1)`
    /// (which invokes `ptr_R_CleanUp` if replaced, else robigo's clean-up).
    /// When `R_CleanUp` recovers to top level (e.g. `.Last`/save error or `'c'`
    /// at the save prompt while `check_session_exit` allows continuing), loop
    /// back into `R_ReplConsole` matching `main.c:run_Rmainloop` (`#1331`).
    // R: main/main.c:run_Rmainloop, end_Rmainloop
    [0] fn run_Rmainloop() -> () => |cx, _s| {
        let mut input = robigo_rt::repl::Input::Stdin(robigo_rt::repl::StdinBuf::new());
        let mut first = true;
        loop {
            let ok = robigo_rt::repl::run_console_opts(cx, &mut input, first);
            first = false;
            robigo_rt::report_translation_cache();
            if !ok {
                if !cx.is_healthy() {
                    return Ok(());
                }
                // R: main.c:check_session_exit
                cx.reprintf(b"Execution halted\n");
                match robigo_rt::repl::r_clean_up(cx, SaveAction::NoSave, 1, false) {
                    Ok(never) => match never {},
                    Err(e) => return Err(e),
                }
            }
            // R: main.c:end_Rmainloop — `if (!R_NoEcho) Rprintf("\n"); R_CleanUp(SA_DEFAULT, 0, 1);`
            if !cx.no_echo() {
                cx.rprintf(b"\n");
            }
            match robigo_rt::repl::r_clean_up(cx, SaveAction::Default, 0, true) {
                Ok(never) => match never {},
                Err(e) => {
                    // Clean-up jumped back to top level (e.g., interactive `.Last`/save
                    // error or 'c' at save prompt): recover into the main loop when
                    // `check_session_exit` permits, else propagate/halt.
                    cx.resolve_exit(e, None);
                    if !robigo_rt::repl::check_session_exit(cx) {
                        cx.reprintf(b"Execution halted\n");
                        match robigo_rt::repl::r_clean_up(cx, SaveAction::NoSave, 1, false) {
                            Ok(never) => match never {},
                            Err(e) => return Err(e),
                        }
                    }
                    robigo_rt::repl::clear_console_tty_eof(cx);
                }
            }
        }
    }
}

robigo_rtapi::entry_internal! {
    /// Update the running session's `SaveAction` (`R_SetSaveAction`).
    [1] fn robigo_libr_session_set_save_action(save: c_int) -> () => |cx, _s| {
        if let Some(sa) = save_action(save) {
            robigo_rt::repl::set_save_action(cx, sa);
        }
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
        // `cx.dirty_image()` is live-bound to `embed.c`'s `R_DirtyImage`
        // (both before and after `.Last`), so `clean_up` consults it directly.
        match robigo_rt::repl::clean_up(cx, sa, status, run_last != 0) {
            Ok(never) => match never {},
            Err(e) => Err(e),
        }
    }
}

/// Embedding functions and data globals exported exclusively by `libR.so`
/// (in addition to `robigo-rtapi`'s C API exports and the 41 symbol-shortcut
/// `SEXP` globals from `ROBIGO_CAPI_SYMBOLS` in `robigo_capi.h`), parsed by
/// `scripts/gen-exports.py` to generate `libr-exports.{ver,exp,def}`.
macro_rules! libr_exports {
    (funcs => $($f:ident)*; data => $($d:ident)*;) => {
        pub static LIBR_FUNC_EXPORTS: &[&str] = &[$(stringify!($f),)*];
        pub static LIBR_DATA_EXPORTS: &[&str] = &[$(stringify!($d),)*];
    };
}

libr_exports! {
    funcs =>
        // lib.rs (Rembedded.h, Rinterface.h, main.c, Renviron.c, saveload.c)
        Rf_initialize_R setup_Rmainloop R_set_command_line_arguments
        process_system_Renviron process_site_Renviron process_user_Renviron
        Rf_endEmbeddedR R_ReplDLLinit R_ReplDLLdo1 Rf_jump_to_toplevel Rf_onintrNoResume
        R_SaveGlobalEnvToFile R_RestoreGlobalEnvFromFile R_dot_Last R_RunExitFinalizers
        R_CleanTempDir Rf_KillAllDevices run_Rmainloop robigo_cli_main
        // embed.c (unix/system.c, unix/sys-std.c, unix/Rembedded.c, main/startup.c, eventloop.h)
        R_Suicide R_WriteConsole R_WriteConsoleEx R_ResetConsole R_CleanUp R_HomeDir
        fpu_setup Rf_CleanEd Rf_initEmbeddedR Rf_mainloop
        R_SizeFromEnv R_DefParamsEx R_DefParams R_SetParams
        R_GetSaveAction R_SetSaveAction R_SaveGlobalEnv R_RestoreGlobalEnv
        R_setupHistory R_common_command_line
        addInputHandler removeInputHandler getInputHandler
        R_SelectEx R_checkActivity R_runHandlers getSelectedHandler R_setStartTime;
    data =>
        // embed.c: Rinterface.h / Rembedded.h / eventloop.h / Defn.h globals
        R_Interactive R_NoEcho R_Consolefile R_Outputfile R_running_as_main_program
        R_SignalHandlers R_Home R_TempDir R_DirtyImage R_GUIType
        R_HistoryFile R_HistorySize R_RestoreHistory SaveAction RestoreAction
        ptr_R_Suicide ptr_R_ShowMessage ptr_R_ReadConsole ptr_R_WriteConsole ptr_R_WriteConsoleEx
        ptr_R_ResetConsole ptr_R_FlushConsole ptr_R_ClearerrConsole ptr_R_Busy ptr_R_CleanUp
        ptr_R_ShowFiles ptr_R_ChooseFile ptr_R_EditFile ptr_R_EditFiles ptr_R_ProcessEvents
        R_timeout_handler R_timeout_val
        R_InputHandlers R_PolledEvents R_wait_usec Rg_PolledEvents Rg_wait_usec
        R_GlobalContext
        // embed.c: fixed SEXP globals (ROBIGO_CAPI_SYMBOLS adds the 41 symbol shortcuts)
        R_GlobalEnv R_EmptyEnv R_BaseEnv R_BaseNamespace R_NamespaceRegistry
        R_UnboundValue R_MissingArg R_NaString R_BlankString R_BlankScalarString R_Srcref;
}

#[cfg(test)]
mod tests {
    use super::{c_panic_message, contain_c_panic};

    #[test]
    fn contain_c_panic_passes_normal_values_and_formats_diagnostics() {
        assert_eq!(contain_c_panic("test_entry", || 42), 42);
        let static_msg: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(
            c_panic_message("Rf_initialize_R", static_msg.as_ref()),
            "robigo: fatal panic in Rf_initialize_R: boom\n"
        );
        let owned_msg: Box<dyn std::any::Any + Send> = Box::new(String::from("bad arg"));
        assert_eq!(
            c_panic_message("setup_Rmainloop", owned_msg.as_ref()),
            "robigo: fatal panic in setup_Rmainloop: bad arg\n"
        );
        let non_str: Box<dyn std::any::Any + Send> = Box::new(123u32);
        assert_eq!(
            c_panic_message("R_SetParams", non_str.as_ref()),
            "robigo: fatal panic in R_SetParams: unknown panic payload\n"
        );
    }
}
