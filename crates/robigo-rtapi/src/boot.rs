//! GNU R's start after the front end's settings (`setup_Rmainloop`): base
//! (stage 0: R_ReplFile of `R_HOME`'s `library/base/R/base`, the source
//! tree's or baseloader.R's `..lazyLoad` from base.rdb), the system profile,
//! the rest of the start (`.OptRequireMethods`, the site and user profiles,
//! `.RData`, `.First`, `.First.sys`), the warnings deferred to its end,
//! `R_init_jit_enabled`, then the boot boundary and the arming of what
//! waits for the start to be over. [`begin`] is the whole sequence from
//! the isolate's creation, so that every caller that starts R starts it
//! the same way: the binary (`crate::cli`), the in-process test sessions
//! (robigo-rtapi's `tests/common`) and the embedding library
//! (`robigo-libr`'s `Rf_initEmbeddedR`).

use robigo_rtcore::{Cx, OwnedIsolate};
use std::path::Path;

/// The front end's `R_HOME` exported (m2m3-plan F7b), as GNU R's `R` script
/// exports its own `R_HOME_DIR` with `R_SHARE_DIR`, `R_INCLUDE_DIR` and
/// `R_DOC_DIR` under it: always the tree's.
///
/// # Safety
/// No other thread reads or writes the environment meanwhile, directly or
/// through libc (`getenv` in a library's code, `tzset`, `setlocale`): the
/// caller accounts for every other thread of the process (the binary: the
/// first thing its `main` does, before any thread exists).
// R: scripts/R.sh.in
pub unsafe fn export_r_home(home: &Path) {
    let norm = |p: std::path::PathBuf| -> std::ffi::OsString {
        #[cfg(windows)]
        {
            std::ffi::OsString::from(p.to_string_lossy().replace('\\', "/"))
        }
        #[cfg(not(windows))]
        {
            p.into_os_string()
        }
    };
    let vars = [
        ("R_HOME", norm(home.to_path_buf())),
        ("R_SHARE_DIR", norm(home.join("share"))),
        ("R_INCLUDE_DIR", norm(home.join("include"))),
        ("R_DOC_DIR", norm(home.join("doc"))),
    ];
    for (var, value) in vars {
        // SAFETY: the caller's contract.
        unsafe { robigo_inputs::set_var(var, value) };
    }
}

/// The environment the start reads, prepared as the binary's front end
/// prepares it for a start from a made `home` (a tree with base's files
/// and `etc/Renviron`): `R_HOME` and its directories ([`export_r_home`]),
/// then `Rf_initialize_R`'s system Renviron and, unless `--no-environ`
/// (`environ` false), the site and the user's (`crate::renviron`). The
/// binary does the same steps around its options, and more that a caller
/// of this does not need: it warns about an `R_HOME` the environment names
/// before replacing it, and from a tree that is not there it reads no
/// Renviron, so that its start stops with the missing tree's error alone.
/// An in-process test that starts R (a child of the test binary of its
/// own) passes a made tree and calls this before [`begin`].
///
/// # Safety
/// As for [`export_r_home`].
pub unsafe fn prepare_env(home: &Path, environ: bool) {
    // SAFETY: the caller's contract, for each call.
    unsafe {
        export_r_home(home);
        crate::renviron::process_system_renviron(home);
        if environ {
            crate::renviron::process_site_renviron(home);
            crate::renviron::process_user_renviron();
        }
    }
}

/// What the front end settled before the start (its command line and
/// environment).
pub struct Opts {
    /// `--no-site-file` not given.
    pub site_file: bool,
    /// `--no-init-file` not given.
    pub init_file: bool,
    /// `--restore` (`.RData` restored).
    pub restore: bool,
}

/// How the start ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Started {
    /// R is ready for the session.
    Ready,
    /// An error in base's file, a profile or the rest of the start, or in
    /// loading the compiler: R halts (`check_session_exit`'s
    /// `R_CleanUp(SA_NOSAVE, 1, 0)`, no `.Last`), "Execution halted" written.
    Halt,
    /// `R_Suicide`: base's file did not open, or the JIT's start could not
    /// go on (its message written).
    Suicide,
}

/// The evaluator's engine for [`begin`]: `robigo_rt::install`'s, from the
/// environment (`ROBIGO_RT_PROFILE`), or one profile forced (the tests run
/// both).
#[derive(Clone, Copy, Debug)]
pub enum Engine {
    FromEnv,
    Forced(Option<robigo_rt::Profile>),
}

/// What the front end settled before R starts: `Rf_initialize_R`'s
/// results that [`begin`] hands to the isolate and `setup_Rmainloop`.
pub struct Setup<'a> {
    /// `R_HOME`, a made tree, which the environment already names
    /// ([`prepare_env`] or the front end's own steps).
    pub home: &'a Path,
    /// `R_NoEcho`.
    pub no_echo: bool,
    /// `R_Quiet`.
    pub quiet: bool,
    /// `R_Interactive`.
    pub interactive: bool,
    /// `commandArgs()`: `R_set_command_line_arguments`'s, or none.
    pub command_args: Option<Vec<Vec<u8>>>,
    /// The evaluator's profile: `FromEnv` reads `ROBIGO_RT_PROFILE`
    /// (`robigo_rt::install`, as the binary and libR.so start), `Forced`
    /// gives one (`robigo_rt::install_with`; `Forced(None)` is GNU R's JIT
    /// decisions, the in-process tests' `jit()` sessions).
    pub engine: Engine,
    /// The console, when not the process's standard streams.
    pub console: Option<robigo_rtcore::Console>,
    /// `setup_Rmainloop`'s `SIGINT` handler (`handleInterrupt`) installed.
    pub sigint: bool,
    /// `--no-site-file` not given.
    pub site_file: bool,
    /// `--no-init-file` not given.
    pub init_file: bool,
    /// `.RData` restored.
    pub restore: bool,
    /// An embedding application's C stack globals as it left them before
    /// `setup_Rmainloop`; `None` keeps the isolate's measurement of its
    /// thread's stack (the binary, the tests).
    pub c_stack: Option<CStack>,
    /// Startup heap and protect-stack sizes (`R_SetParams`'s `vsize`, `nsize`,
    /// `max_vsize`, `max_nsize`, `ppsize`); `None` keeps the environment and
    /// defaults.
    pub heap: Option<HeapParams>,
    /// The isolate is the process's R ([`robigo_rtcore::ProcessRuntime::claim`]):
    /// a SIGINT and the legacy C globals `R_interrupts_pending` and
    /// `R_interrupts_suspended` are its own (the binary and `libR.so`, which
    /// run one R per process as GNU R does; not the in-process tests).
    pub process_runtime: bool,
    /// The start's input record, when the front end opened one before
    /// reading anything (`ROBIGO_START_INPUTS`).
    pub inputs: Option<robigo_inputs::StartInputs>,
    /// Start-image configuration (`ROBIGO_START_IMAGE=1|verify`), when enabled
    /// by the front end.
    pub start_image: Option<crate::start_image::ConfigBox>,
}

/// `Rinterface.h`'s `R_CStackStart` and `R_CStackLimit` as an embedding
/// application set them (`usize::MAX` is their `(uintptr_t)-1`): applied
/// before the start evaluates anything, as GNU R's `setup_Rmainloop` reads
/// them first (a host disables the check with `R_CStackLimit =
/// (uintptr_t)-1` between `Rf_initialize_R` and `setup_Rmainloop`).
#[derive(Clone, Copy, Debug)]
pub struct CStack {
    pub start: usize,
    pub limit: usize,
}

/// Startup heap and protect-stack sizes from `R_SetParams` / command line
/// options (`--min-vsize`, `--min-nsize`, `--max-ppsize`).
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapParams {
    pub vsize: Option<usize>,
    pub nsize: Option<usize>,
    pub max_vsize: Option<usize>,
    pub max_nsize: Option<usize>,
    pub ppsize: Option<usize>,
}

/// Why [`begin`] made no session: the front end reports it.
#[derive(Debug)]
pub enum StartError {
    /// The locale's codeset is not UTF-8 or ASCII (robigo has no other).
    Codeset(Vec<u8>),
    /// A test hook set without the mode it holds
    /// (`robigo_rt::torture_after_start_check`).
    Torture(String),
    /// `InitTempDir` failed: `R_Suicide`'s message.
    TempDir(String),
    /// robigo's own failure to run stage 0 (`start_with_boundaries`'s `Err`).
    Stage0(String),
    /// Another isolate of the process already is its R
    /// ([`Setup::process_runtime`]).
    ProcessRuntime,
    /// Start-image refusal (`ROBIGO_GC_MOVE`) or `ROBIGO_START_IMAGE=verify`
    /// mismatch.
    StartImage(String),
}

/// A made session: its isolate, owned by the caller on this thread, and
/// how the start ended (halt and suicide are the caller's to carry out).
pub struct Begun {
    pub iso: OwnedIsolate,
    pub started: Started,
}

unsafe extern "C" {
    /// api.c's: `ROBIGO_LIBR_STUB_ABORT` recorded into the stubs' trap.
    fn robigo_libr_stub_trap_init(on: libc::c_int);
}

/// Make the process's R session on this thread: the isolate, given the
/// process environment's writes, then the settings `Rf_initialize_R`
/// leaves (the locale, `R_NoEcho`, `R_Quiet`, the seed, the temporary
/// directory, `commandArgs()`, `R_Interactive`), the evaluator and the C
/// API installed, and `setup_Rmainloop` (`start_with_boundaries`). The one sequence
/// every front end runs: the binary's (`crate::cli`), the in-process test
/// sessions' and the embedding library's (`Rf_initEmbeddedR`,
/// `setup_Rmainloop`), so that R starts the same way in all three.
///
/// # Safety
/// [`robigo_rtcore::clib::EnvWrites::assume`]'s contract holds for the
/// whole life of the isolate (it is granted the process environment's
/// writes): every other thread of the process is accounted for. The
/// isolate is owned on this thread, whose stack it measures; with `sigint`,
/// the process's `SIGINT` handler becomes R's.
pub unsafe fn begin(mut s: Setup<'_>) -> Result<Begun, StartError> {
    // setup_Rmainloop's setlocale(<category>, "") calls and R_check_locale:
    // the isolate's locale is the environment's (the process's stays "C")
    let loc = robigo_rtcore::clib::env_locale();
    let utf8 = if loc.codeset.eq_ignore_ascii_case(b"UTF-8") {
        true
    } else if matches!(loc.codeset.as_slice(), b"ANSI_X3.4-1968" | b"US-ASCII" | b"ASCII") {
        false
    } else {
        return Err(StartError::Codeset(loc.codeset));
    };
    // the torture settings as the heap made below reads them, after every
    // Renviron (a test hook with nothing to hold would silently do nothing)
    robigo_rt::torture_after_start_check().map_err(StartError::Torture)?;
    // the libR stubs' trap (api.c), read through robigo-inputs on the thread
    // whose isolate will own the environment's writes, not where a stub is
    // called
    let stub_abort = robigo_inputs::var_os("ROBIGO_LIBR_STUB_ABORT").is_some_and(|v| !v.is_empty());
    // SAFETY: api.c writes a process-wide atomic int with no other invariant.
    unsafe { robigo_libr_stub_trap_init(libc::c_int::from(stub_abort)) };

    // Refuse start images under `ROBIGO_GC_MOVE` (docs/namespace-snapshot.md).
    let start_image_mode = s.start_image.as_ref().map_or(crate::start_image::Mode::Off, |c| c.mode);
    crate::start_image::check_mover_refusal(start_image_mode).map_err(StartError::StartImage)?;

    let start_image_eligible = s.start_image.as_ref().is_some_and(|c| {
        c.mode != crate::start_image::Mode::Off && crate::start_image::is_eligible(s.heap.is_some(), &c.received_env)
    });
    let numeric_for_image = if start_image_eligible { Some(robigo_rt::numeric_policy_from_env()) } else { None };
    let deferred = deferred_locale_warnings(&loc.failed);

    // Warm start-image hit (`ROBIGO_START_IMAGE=1`): try Boundary 2 (`Start`)
    // first, and fall back to Boundary 1 (`Methods`). Outlined into a `#[cold]`
    // helper so cold starts never touch or inline warm-load code.
    if start_image_eligible && start_image_mode == crate::start_image::Mode::On {
        let numeric = numeric_for_image.expect("start_image_eligible implies numeric_for_image");
        if let Some(res) = try_warm_start(&mut s, numeric, utf8, &loc.names, &deferred) {
            return res;
        }
    }

    let boundary = if !start_image_eligible {
        crate::start_image::Boundary::Methods
    } else if deferred.is_empty()
        && !crate::start_image::has_startup_profile_or_rdata(s.home, s.site_file, s.init_file, s.restore)
    {
        crate::start_image::Boundary::Start
    } else {
        crate::start_image::Boundary::Methods
    };

    let loc_names_for_boundary = if start_image_eligible { Some(loc.names.clone()) } else { None };
    let cmd_args_for_verify = if start_image_eligible && start_image_mode == crate::start_image::Mode::Verify {
        s.command_args.clone()
    } else {
        None
    };

    let mut iso = match s.heap {
        Some(h) => OwnedIsolate::with_options(robigo_rtcore::Options {
            vsize: h.vsize,
            nsize: h.nsize,
            max_vsize: h.max_vsize,
            max_nsize: h.max_nsize,
            ppsize: h.ppsize,
            ..robigo_rtcore::Options::default()
        }),
        None => OwnedIsolate::new(),
    };
    // Shared per-process isolate initialization (also used on warm start-image
    // hits so Setup fields stay in lockstep across cold and warm starts).
    apply_process_state_pre_rt(&mut iso, &mut s, loc.names, true)?;
    let cx = iso.cx();
    // (Scollate decides the collation at its first call, from the names)
    cx.set_locale(robigo_rtcore::Locale { utf8, ..robigo_rtcore::Locale::default() });
    match s.engine {
        Engine::FromEnv => robigo_rt::install(cx),
        Engine::Forced(p) => robigo_rt::install_with(cx, p),
    }
    // `.Call` and `dyn.load`, before base binds its stubs
    crate::install(cx);
    // CommandArgs/interactive/SIGINT after robigo_rt::install so RtState stays
    // at ext_index[0] (every hot `prims::state(cx)` lookup scans ext_index).
    apply_process_state_post_rt(cx, &mut s);
    let o = Opts { site_file: s.site_file, init_file: s.init_file, restore: s.restore };
    let boundary2_mode =
        (start_image_eligible && boundary == crate::start_image::Boundary::Start).then_some(start_image_mode);
    let mut boundary_err: Option<String> = None;
    let mut run_boundary = |b: crate::start_image::Boundary, cx: &mut Cx| {
        if !start_image_eligible || b != boundary {
            return;
        }
        let Some(ref si_cfg) = s.start_image else { return };
        let Some(ref ln) = loc_names_for_boundary else { return };
        let numeric = numeric_for_image.expect("start_image_eligible implies numeric_for_image");
        handle_start_image_boundary(
            b,
            cx,
            si_cfg,
            s.home,
            numeric,
            s.engine,
            s.no_echo,
            s.quiet,
            s.interactive,
            cmd_args_for_verify.as_deref(),
            utf8,
            ln,
            &mut boundary_err,
        );
    };
    let started = start_with_boundaries(cx, s.home, o, &deferred, boundary2_mode, &mut run_boundary)
        .map_err(StartError::Stage0)?;
    if let Some(e) = boundary_err {
        return Err(StartError::StartImage(e));
    }
    Ok(Begun { iso, started })
}

/// Outlined warm-start load and finish path (`ROBIGO_START_IMAGE=1`) so cold
/// starts (`=0`) keep [`begin`] compact in hot `.text`.
#[cold]
#[inline(never)]
fn try_warm_start(
    s: &mut Setup<'_>,
    numeric: robigo_rtcore::NumericPolicy,
    utf8: bool,
    loc_names: &robigo_rtcore::clib::LocaleNames,
    deferred: &[String],
) -> Option<Result<Begun, StartError>> {
    let si_cfg = s.start_image.as_ref()?;
    let loaded_hit = if deferred.is_empty() {
        crate::start_image::try_load(
            crate::start_image::Boundary::Start,
            si_cfg,
            s.home,
            numeric,
            s.engine,
            s.no_echo,
            s.quiet,
            s.interactive,
            utf8,
            loc_names,
        )
        .map(|iso| (crate::start_image::Boundary::Start, iso))
    } else {
        None
    }
    .or_else(|| {
        crate::start_image::try_load(
            crate::start_image::Boundary::Methods,
            si_cfg,
            s.home,
            numeric,
            s.engine,
            s.no_echo,
            s.quiet,
            s.interactive,
            utf8,
            loc_names,
        )
        .map(|iso| (crate::start_image::Boundary::Methods, iso))
    });

    let (hit_boundary, mut iso) = loaded_hit?;
    if let Some(inputs) = s.inputs.take() {
        inputs.stop();
    }
    // Warm isolates already carry the captured `Locale` (including collation
    // state) and restored `robigo_rt`/`crate` extensions, so apply the shared
    // per-process setup without re-running `set_locale` or `install`.
    if let Err(e) = apply_process_state_pre_rt(&mut iso, s, loc_names.clone(), false) {
        return Some(Err(e));
    }
    let cx = iso.cx();
    apply_process_state_post_rt(cx, s);
    if hit_boundary == crate::start_image::Boundary::Start {
        if !cx.quiet() {
            robigo_rt::base::print_greeting(cx);
        }
        arm_post_boundary(cx);
        return Some(Ok(Begun { iso, started: Started::Ready }));
    }
    let a = robigo_rt::base::AfterProfile { site_file: s.site_file, init_file: s.init_file, restore: s.restore };
    if !robigo_rt::base::after_boundary1(cx, s.home, a).ok {
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        return Some(Ok(Begun { iso, started: Started::Halt }));
    }
    let started = finish(cx, deferred, None, |_| {});
    Some(Ok(Begun { iso, started }))
}

/// Apply per-process isolate state required before `robigo_rt::install` on cold
/// starts and immediately after image restore on warm starts.
fn apply_process_state_pre_rt(
    iso: &mut OwnedIsolate,
    s: &mut Setup<'_>,
    loc_names: robigo_rtcore::clib::LocaleNames,
    cold_boot: bool,
) -> Result<(), StartError> {
    // (before anything polls: the process's interrupt words are this
    // isolate's from its start, #1272)
    if s.process_runtime && !robigo_rtcore::ProcessRuntime::claim(iso) {
        return Err(StartError::ProcessRuntime);
    }
    // The process environment is this isolate's to write (Sys.setenv,
    // Sys.unsetenv), as it is GNU R's.
    // SAFETY: the caller's contract is `EnvWrites::assume`'s.
    iso.grant_env_writes(unsafe { robigo_rtcore::clib::EnvWrites::assume() });
    let cx = iso.cx();
    if cold_boot && let Some(inputs) = s.inputs.take() {
        // the start's inputs are the isolate's from here: its boundaries write
        // the record (boot.rs, robigo-rt base.rs), and its drop ends it
        cx.set_start_inputs(inputs);
    }
    // setup_Rmainloop's first step: R_CStackStart and R_CStackLimit, with
    // its adjustments (a limit above 100,000,000 is none, one kept is cut
    // to 95%), before anything evaluates
    // R: main.c:setup_Rmainloop
    if let Some(c) = s.c_stack {
        cx.set_cstack_start((c.start != usize::MAX).then_some(c.start));
        cx.set_cstack_limit((c.limit != usize::MAX).then_some(c.limit));
    }
    // an embedding application's R_ProcessEvents callbacks at every poll
    // (R_CheckUserInterrupt), when it has a front end
    if robigo_rtcore::front_end().is_some() {
        cx.arm_front_end_events();
    }
    if cold_boot && robigo_heap::torture_after_start_from_env() {
        // ROBIGO_TORTURE_AFTER_START=1: hold torture through the start and arm
        // it at `finish`.
        cx.hold_torture_until_armed();
    }
    if let Some(c) = s.console.take() {
        cx.replace_console(c);
    }
    cx.set_startup_locale_names(loc_names);
    // R_NoEcho and R_Quiet before InitOptions, whose `echo` is the first's
    // negation and `quiet` the second
    cx.set_no_echo(s.no_echo);
    cx.set_quiet(s.quiet);
    // srand(TimeToSeed()), then InitTempDir, before the rest of the boot;
    // its failure is R_Suicide's (R_CleanUp(SA_SUICIDE, 2, 0))
    robigo_rtbuiltins::sysutils::seed_rand();
    robigo_rtbuiltins::sysutils::init_temp_dir(cx, true).map_err(StartError::TempDir)?;
    Ok(())
}

/// Apply per-process isolate state that must follow `robigo_rt::install` so
/// `RtState` stays at `Isolate::ext_index[0]`.
fn apply_process_state_post_rt(cx: &mut Cx, s: &mut Setup<'_>) {
    if let Some(args) = s.command_args.take() {
        robigo_rtbuiltins::sysutils::set_command_args(cx, args);
    }
    // R_Interactive, as Rf_initialize_R left it, before base and the profiles
    robigo_rtbuiltins::sysutils::set_interactive(cx, s.interactive);
    // R: main.c:setup_Rmainloop installs SIGINT before startup R code runs (#1086)
    if s.sigint {
        install_sigint();
    }
}

/// Outlined start-image boundary handler (`capture`, `write-tree`, `verify`)
/// kept in `.text.cold`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn handle_start_image_boundary(
    b: crate::start_image::Boundary,
    cx: &mut Cx,
    si_cfg: &crate::start_image::Config,
    home: &Path,
    numeric: robigo_rtcore::NumericPolicy,
    engine: Engine,
    no_echo: bool,
    quiet: bool,
    interactive: bool,
    cmd_args_for_verify: Option<&[Vec<u8>]>,
    utf8: bool,
    ln: &robigo_rtcore::clib::LocaleNames,
    boundary_err: &mut Option<String>,
) {
    match si_cfg.mode {
        crate::start_image::Mode::Off => {}
        crate::start_image::Mode::On => {
            crate::start_image::capture_forked(
                b,
                cx,
                si_cfg,
                home,
                numeric,
                engine,
                no_echo,
                quiet,
                interactive,
                utf8,
                ln,
            );
        }
        crate::start_image::Mode::WriteTree => {
            if let Err(e) = crate::start_image::write_tree_at_boundary(
                b,
                cx,
                si_cfg,
                home,
                numeric,
                engine,
                no_echo,
                quiet,
                interactive,
                utf8,
                ln,
            ) {
                *boundary_err = Some(e);
            }
        }
        crate::start_image::Mode::Verify => {
            if let Err(e) = crate::start_image::verify_at_boundary(
                b,
                cx,
                si_cfg,
                home,
                numeric,
                engine,
                no_echo,
                quiet,
                interactive,
                cmd_args_for_verify,
                utf8,
                ln,
            ) {
                *boundary_err = Some(e);
            }
        }
    }
}

/// GNU R's `handleInterrupt` (main.c), the SIGINT handler:
/// `R_interrupts_pending = 1`, which the next poll takes.
extern "C" fn handle_interrupt(_sig: libc::c_int) {
    robigo_rtcore::note_sigint();
}

#[cfg(windows)]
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

/// setup_Rmainloop's `if (signal(SIGINT, handleInterrupt) == SIG_IGN)
/// signal(SIGINT, SIG_IGN)`: SIGINT is the user interrupt, unless the
/// process started with it ignored. On Windows, also register a console
/// Ctrl-C / Ctrl-Break handler via `SetConsoleCtrlHandler`.
// R: main.c:setup_Rmainloop
fn install_sigint() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        }
        // SAFETY: `console_ctrl_handler` performs only an atomic store.
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
        }
    }
    // SAFETY: the handler is async-signal-safe (one atomic store), and
    // signal() changes the process's disposition, which [`begin`]'s caller
    // gave R.
    unsafe {
        if libc::signal(libc::SIGINT, handle_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t)
            == libc::SIG_IGN
        {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
        }
    }
}

/// Compute the deferred `setlocale` warnings (`Rf_initialize_R`), decided
/// before base and the profiles run: quiet when neither `LANG` nor `LC_ALL`
/// is set and non-empty.
// R: main.c:setup_Rmainloop
fn deferred_locale_warnings(failed_locales: &[&'static str]) -> Vec<String> {
    let set = |n: &str| robigo_inputs::var_os(n).is_some_and(|v| !v.is_empty());
    if set("LANG") || set("LC_ALL") {
        failed_locales.iter().map(|c| format!("Setting {c} failed, using \"C\"\n")).collect()
    } else {
        Vec::new()
    }
}

/// Start R in `cx` from the tree `home`, after `robigo_rt::install` and
/// `crate::install`: everything `setup_Rmainloop` does but run the
/// session. Halt and suicide are the caller's to carry out (the binary
/// exits). An `Err` is robigo's own failure to start (a stage 0 the
/// runtime could not run), not R's.
///
/// [`begin`], its one caller, prepares what `Rf_initialize_R` and the
/// front end settle first: the isolate's locale, `R_NoEcho` and `R_Quiet` (before
/// `robigo_rt::install`, whose `InitOptions` reads them), `R_Interactive`,
/// the temporary directory, the environment the start reads (`R_HOME`
/// naming `home`, which base's R code reads through `R.home()`; the
/// variables `etc/Renviron` sets), and the grant of environment writes the
/// system profile's `Sys.setenv` needs. It also holds the heap's torture
/// through the start, if it holds it (`Cx::hold_torture_until_armed`),
/// before `robigo_rt::install`, which samples the hold for retry torture;
/// this arms it at the start's end, where ROBIGO_FAIL_ALLOC_AT is armed.
fn start_with_boundaries(
    cx: &mut Cx,
    home: &Path,
    o: Opts,
    deferred: &[String],
    boundary2_mode: Option<crate::start_image::Mode>,
    on_boundary: &mut dyn FnMut(crate::start_image::Boundary, &mut Cx),
) -> Result<Started, String> {
    match robigo_rt::base::stage0(cx, home)? {
        // an error in base's file or the system profile, and R halts
        // (check_session_exit: R_CleanUp(SA_NOSAVE, 1, 0), no .Last)
        robigo_rt::base::Stage0::Halt => {
            let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
            cx.reprintf(&halted);
            Ok(Started::Halt)
        }
        // R_Suicide: base's file did not open
        robigo_rt::base::Stage0::Suicide => Ok(Started::Suicide),
        robigo_rt::base::Stage0::Done { exprs, stubs } => {
            // setup_Rmainloop after the system profile: .OptRequireMethods,
            // the site and user profiles, .RData, .First, .First.sys; an
            // error there halts R (check_session_exit: R_CleanUp(SA_NOSAVE,
            // 1, 0), no .Last)
            let a =
                robigo_rt::base::AfterProfile { site_file: o.site_file, init_file: o.init_file, restore: o.restore };
            let ab1 = robigo_rt::base::after_profile_with_boundary(cx, home, a, |cx| {
                on_boundary(crate::start_image::Boundary::Methods, cx);
            });
            if !ab1.ok {
                let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
                cx.reprintf(&halted);
                return Ok(Started::Halt);
            }
            if robigo_inputs::var_os("ROBIGO_BOOT_VERBOSE").is_some() {
                eprintln!("robigo-rt: stage 0: {exprs} expressions; {stubs} names.c entries not implemented");
            }
            let effective_b2 = (!ab1.ran_user_code).then_some(boundary2_mode).flatten();
            Ok(finish(cx, deferred, effective_b2, |cx| {
                if !ab1.ran_user_code {
                    on_boundary(crate::start_image::Boundary::Start, cx);
                }
            }))
        }
    }
}

/// Post-boundary tail shared by [`finish`] and the warm-hit `Boundary::Start`
/// path: validate `ROBIGO_GC_LATE_FREEZE`, freeze the boot heap when not
/// already frozen by an image, and arm `ROBIGO_FAIL_ALLOC_AT` and
/// `ROBIGO_TORTURE_AFTER_START`.
fn arm_post_boundary(cx: &mut Cx) {
    // the boot is over. With the freeze on (the default; ROBIGO_GC_FREEZE=0
    // turns it off) this is the boot boundary: the first collection after
    // it freezes what the boot left reachable, so no later collection traces
    // it (robigo-heap's freeze.rs,
    // docs/ledger/g3/2026-11-21-h-boot-freeze-check.md). The late freeze,
    // on unless ROBIGO_GC_LATE_FREEZE=0, then also freezes a value fetched
    // from a lazy-load database after it where a frozen promise holds it
    // (docs/ledger/g3/2026-12-04-h-late-freeze.md); turned on before the
    // boundary, so that the first collection's walk offers its candidates
    // (read as ROBIGO_GC_FREEZE is, robigo-heap gc.rs's freeze_from_env:
    // anything but unset, empty, 1 or 0 is refused, so a typo never leaves
    // the late freeze on unseen)
    let late = robigo_heap::env_bool_default_on("ROBIGO_GC_LATE_FREEZE", "the late freeze on");
    if cx.frozen_count() == 0 {
        if late {
            cx.enable_late_freeze();
        }
        cx.freeze_boot_heap();
    }
    // E9's ROBIGO_FAIL_ALLOC_AT counts the script's allocations, not base's;
    // ROBIGO_TORTURE_AFTER_START=1's torture starts here too
    cx.arm_fail_alloc();
    robigo_rt::arm_torture_after_start(cx);
}

/// The start's end, after base: the deferred `setlocale` failures as
/// warnings (`deferred_locale_warnings` queued them; an error under
/// `options(warn = 2)`, [`robigo_rt::base::deferred_warnings`]), then
/// "During startup - " and every warning the start collected;
/// `R_init_jit_enabled` (the compiler loaded when the JIT is on); then the
/// boot boundary and post-boundary arming ([`arm_post_boundary`]).
// R: main.c:setup_Rmainloop
fn finish(
    cx: &mut Cx,
    deferred: &[String],
    boundary2_mode: Option<crate::start_image::Mode>,
    on_boundary2: impl FnOnce(&mut Cx),
) -> Started {
    // (an error there, under options(warn = 2), that halts R)
    if !robigo_rt::base::deferred_warnings(cx, deferred) {
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        return Started::Halt;
    }
    // (every warning the start collected: .First.sys's for a default
    // package not found, the profiles', the deferred ones)
    let had_warnings = !cx.collected_warnings().is_empty();
    if had_warnings {
        let startup = cx.tr_r_bytes(b"During startup - ").into_owned();
        cx.reprintf(&startup);
        robigo_rt::repl::print_warnings(cx);
    }
    // setup_Rmainloop's last step: R_init_jit_enabled
    match robigo_rt::base::init_jit(cx) {
        robigo_rt::base::JitStart::Done => {}
        robigo_rt::base::JitStart::Halt => {
            let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
            cx.reprintf(&halted);
            return Started::Halt;
        }
        robigo_rt::base::JitStart::Suicide => return Started::Suicide,
    }
    // Boundary 2 capture/verify (when no startup warnings were emitted, while
    // `start_inputs` is still recording and before `freeze_boot_heap`).
    if !had_warnings && cx.collected_warnings().is_empty() {
        on_boundary2(cx);
    } else if let Some(mode) = boundary2_mode {
        warn_boundary2_skipped(mode);
    }
    // the start's second boundary (docs/namespace-snapshot.md): the whole
    // start, where GNU R's R_init_jit_enabled ends setup_Rmainloop; the
    // inputs it read written under ROBIGO_START_INPUTS, and no more recorded
    if let Some(i) = cx.start_inputs() {
        i.boundary("start", true);
    }
    arm_post_boundary(cx);
    Started::Ready
}

#[cold]
#[inline(never)]
fn warn_boundary2_skipped(mode: crate::start_image::Mode) {
    match mode {
        crate::start_image::Mode::Verify => {
            eprintln!("robigo: ROBIGO_START_IMAGE=verify skipped boundary-2 verification due to startup warnings");
        }
        crate::start_image::Mode::On if crate::start_image::debug_enabled() => {
            eprintln!("robigo start-image: capture skipped at boundary 2 due to startup warnings");
        }
        crate::start_image::Mode::WriteTree => {
            eprintln!("robigo: ROBIGO_START_IMAGE_WRITE_TREE skipped tree-image capture due to startup warnings");
        }
        _ => {}
    }
}
