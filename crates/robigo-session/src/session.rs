//! Typed session configuration, builder, host bindings, and shared startup
//! primitives used by `robigo-rtapi::boot`, `robigo-cli`, and `robigo-libr`.

use robigo_rt::repl::SaveAction;
use robigo_rtbuiltins::sysutils::HostFlag;
use robigo_rtcore::clib::LocaleNames;
use robigo_rtcore::{Console, Cx, OwnedIsolate};
use std::fmt;
use std::path::Path;

/// What the front end settled before the start (its command line and
/// environment).
#[derive(Clone, Copy, Debug)]
pub struct BootOpts {
    /// `--no-site-file` not given.
    pub site_file: bool,
    /// `--no-init-file` not given.
    pub init_file: bool,
    /// `--restore` (`.RData` restored).
    pub restore: bool,
}

impl Default for BootOpts {
    /// GNU R's `R` front end restores the saved workspace unless told not to
    /// (its opt-outs are `--no-restore-data`/`--no-restore`/`--vanilla`);
    /// `Rscript` gets the same by passing `--no-restore` itself.
    fn default() -> Self {
        Self { site_file: true, init_file: true, restore: true }
    }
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

/// The evaluator's engine: `robigo_rt::install`'s, from the environment
/// (`ROBIGO_RT_PROFILE`), or one profile forced (the tests run both).
#[derive(Clone, Copy, Debug, Default)]
pub enum Engine {
    #[default]
    FromEnv,
    Forced(Option<robigo_rt::Profile>),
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

impl HeapParams {
    /// Convert startup heap/protect-stack parameters into `robigo_rtcore::Options`.
    pub fn to_options(self) -> robigo_rtcore::Options {
        robigo_rtcore::Options {
            vsize: self.vsize,
            nsize: self.nsize,
            max_vsize: self.max_vsize,
            max_nsize: self.max_nsize,
            ppsize: self.ppsize,
            ..robigo_rtcore::Options::default()
        }
    }
}

/// Optional live host bindings applied to a started isolate (used by
/// embedding hosts such as `libR` to keep `R_Interactive`, `R_DirtyImage`,
/// and `SaveAction` synchronized with the host's C globals).
#[derive(Clone, Copy, Default)]
pub struct HostBindings {
    pub interactive: Option<HostFlag>,
    pub dirty_image: Option<(fn() -> bool, fn(bool))>,
    pub save_action: Option<SaveAction>,
}

/// Why session startup made no session: the front end reports it.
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
    /// (`SessionConfig::process_runtime`).
    ProcessRuntime,
    /// Start-image refusal (`ROBIGO_GC_MOVE`) or `ROBIGO_START_IMAGE=verify`
    /// mismatch.
    StartImage(String),
}

impl StartError {
    /// Format this error for `R_Suicide` (embedding hosts like `libR`):
    /// `TempDir` already carries GNU R's verbatim fatal message; all other
    /// errors are prefixed with `"robigo: "`.
    pub fn format_for_suicide(&self) -> String {
        match self {
            StartError::TempDir(m) => m.clone(),
            other => format!("robigo: {other}"),
        }
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Codeset(c) => {
                write!(f, "a locale whose codeset is '{}' is not implemented yet", String::from_utf8_lossy(c))
            }
            StartError::Torture(m) | StartError::TempDir(m) | StartError::StartImage(m) => f.write_str(m),
            StartError::Stage0(e) => write!(f, "stage 0: {e}"),
            StartError::ProcessRuntime => f.write_str("another isolate of this process is its R"),
        }
    }
}

impl std::error::Error for StartError {}

/// A made session: its isolate, owned by the caller on this thread, and
/// how the start ended (halt and suicide are the caller's to carry out).
pub struct Begun {
    pub iso: OwnedIsolate,
    pub started: Started,
}

/// Validated environment locale resolved before session start.
pub struct EnvLocale {
    pub utf8: bool,
    pub names: LocaleNames,
    pub failed: Vec<&'static str>,
}

/// Resolve and validate the process environment's locale (robigo supports
/// UTF-8 and ASCII codesets).
pub fn check_env_locale() -> Result<EnvLocale, StartError> {
    let loc = robigo_rtcore::clib::env_locale();
    let utf8 = if loc.codeset.eq_ignore_ascii_case(b"UTF-8") {
        true
    } else if matches!(loc.codeset.as_slice(), b"ANSI_X3.4-1968" | b"US-ASCII" | b"ASCII") {
        false
    } else {
        return Err(StartError::Codeset(loc.codeset));
    };
    Ok(EnvLocale { utf8, names: loc.names, failed: loc.failed })
}

/// Compute the deferred `setlocale` warnings (`Rf_initialize_R`), decided
/// before base and the profiles run: quiet when neither `LANG` nor `LC_ALL`
/// is set and non-empty.
// R: main.c:setup_Rmainloop
pub fn deferred_locale_warnings(failed_locales: &[&'static str]) -> Vec<String> {
    let set = |n: &str| robigo_inputs::var_os(n).is_some_and(|v| !v.is_empty());
    if set("LANG") || set("LC_ALL") {
        failed_locales.iter().map(|c| format!("Setting {c} failed, using \"C\"\n")).collect()
    } else {
        Vec::new()
    }
}

/// What a front end settled before R starts, shared by `robigo-cli`,
/// `robigo-rt`, `robigo-libr`, and in-process tests. Constructed via
/// [`SessionBuilder`].
pub struct SessionConfig<'a> {
    pub home: &'a Path,
    pub no_echo: bool,
    pub quiet: bool,
    pub interactive: bool,
    pub command_args: Option<Vec<Vec<u8>>>,
    pub engine: Engine,
    pub console: Option<Console>,
    pub sigint: bool,
    pub opts: BootOpts,
    pub c_stack: Option<CStack>,
    pub heap: Option<HeapParams>,
    pub process_runtime: bool,
    pub inputs: Option<robigo_inputs::StartInputs>,
    pub host: HostBindings,
}

/// Fluent builder for [`SessionConfig`].
pub struct SessionBuilder<'a> {
    cfg: SessionConfig<'a>,
}

impl<'a> SessionBuilder<'a> {
    /// Start configuring a session for the `R_HOME` tree at `home`.
    pub fn new(home: &'a Path) -> Self {
        Self {
            cfg: SessionConfig {
                home,
                no_echo: false,
                quiet: false,
                interactive: false,
                command_args: None,
                engine: Engine::FromEnv,
                console: None,
                sigint: false,
                opts: BootOpts::default(),
                c_stack: None,
                heap: None,
                process_runtime: false,
                inputs: None,
                host: HostBindings::default(),
            },
        }
    }

    pub fn no_echo(mut self, on: bool) -> Self {
        self.cfg.no_echo = on;
        self
    }

    pub fn quiet(mut self, on: bool) -> Self {
        self.cfg.quiet = on;
        self
    }

    pub fn interactive(mut self, on: bool) -> Self {
        self.cfg.interactive = on;
        self
    }

    pub fn command_args(mut self, args: Vec<Vec<u8>>) -> Self {
        self.cfg.command_args = Some(args);
        self
    }

    pub fn command_args_opt(mut self, args: Option<Vec<Vec<u8>>>) -> Self {
        self.cfg.command_args = args;
        self
    }

    pub fn engine(mut self, engine: Engine) -> Self {
        self.cfg.engine = engine;
        self
    }

    pub fn console(mut self, console: Console) -> Self {
        self.cfg.console = Some(console);
        self
    }

    pub fn console_opt(mut self, console: Option<Console>) -> Self {
        self.cfg.console = console;
        self
    }

    pub fn sigint(mut self, on: bool) -> Self {
        self.cfg.sigint = on;
        self
    }

    pub fn site_file(mut self, on: bool) -> Self {
        self.cfg.opts.site_file = on;
        self
    }

    pub fn init_file(mut self, on: bool) -> Self {
        self.cfg.opts.init_file = on;
        self
    }

    pub fn restore(mut self, on: bool) -> Self {
        self.cfg.opts.restore = on;
        self
    }

    pub fn c_stack(mut self, c_stack: CStack) -> Self {
        self.cfg.c_stack = Some(c_stack);
        self
    }

    pub fn c_stack_opt(mut self, c_stack: Option<CStack>) -> Self {
        self.cfg.c_stack = c_stack;
        self
    }

    pub fn heap(mut self, heap: HeapParams) -> Self {
        self.cfg.heap = Some(heap);
        self
    }

    pub fn heap_opt(mut self, heap: Option<HeapParams>) -> Self {
        self.cfg.heap = heap;
        self
    }

    pub fn process_runtime(mut self, on: bool) -> Self {
        self.cfg.process_runtime = on;
        self
    }

    pub fn inputs(mut self, inputs: robigo_inputs::StartInputs) -> Self {
        self.cfg.inputs = Some(inputs);
        self
    }

    pub fn inputs_opt(mut self, inputs: Option<robigo_inputs::StartInputs>) -> Self {
        self.cfg.inputs = inputs;
        self
    }

    pub fn host_interactive(mut self, flag: HostFlag) -> Self {
        self.cfg.host.interactive = Some(flag);
        self
    }

    pub fn host_dirty_image(mut self, get: fn() -> bool, set: fn(bool)) -> Self {
        self.cfg.host.dirty_image = Some((get, set));
        self
    }

    pub fn save_action(mut self, save: SaveAction) -> Self {
        self.cfg.host.save_action = Some(save);
        self
    }

    pub fn build(self) -> SessionConfig<'a> {
        self.cfg
    }
}

/// Create a fresh [`OwnedIsolate`] applying optional startup [`HeapParams`].
pub fn new_isolate(heap: Option<HeapParams>) -> OwnedIsolate {
    match heap {
        Some(h) => OwnedIsolate::with_options(h.to_options()),
        None => OwnedIsolate::new(),
    }
}

/// Per-process isolate state applied before `robigo_rt::install` on cold starts
/// and immediately after image restore on warm starts.
pub struct PreRtState {
    pub process_runtime: bool,
    pub inputs: Option<robigo_inputs::StartInputs>,
    pub c_stack: Option<CStack>,
    pub console: Option<Console>,
    pub loc_names: LocaleNames,
    pub no_echo: bool,
    pub quiet: bool,
    pub cold_boot: bool,
}

/// Apply per-process isolate state required before `robigo_rt::install` on cold
/// starts and immediately after image restore on warm starts.
///
/// # Safety
/// [`robigo_rtcore::clib::EnvWrites::assume`]'s contract holds for the life of
/// `iso`.
#[allow(unsafe_code)]
pub unsafe fn apply_process_state_pre_rt(iso: &mut OwnedIsolate, state: PreRtState) -> Result<(), StartError> {
    // (before anything polls: the process's interrupt words are this
    // isolate's from its start, #1272)
    if state.process_runtime && !robigo_rtcore::ProcessRuntime::claim(iso) {
        return Err(StartError::ProcessRuntime);
    }
    // The process environment is this isolate's to write (Sys.setenv,
    // Sys.unsetenv), as it is GNU R's.
    // SAFETY: the caller's contract is `EnvWrites::assume`'s.
    #[allow(unsafe_code)]
    iso.grant_env_writes(unsafe { robigo_rtcore::clib::EnvWrites::assume() });
    let cx = iso.cx();
    if state.cold_boot
        && let Some(inputs) = state.inputs
    {
        // the start's inputs are the isolate's from here: its boundaries write
        // the record (boot.rs, robigo-rt base.rs), and its drop ends it
        cx.set_start_inputs(inputs);
    }
    // setup_Rmainloop's first step: R_CStackStart and R_CStackLimit, with
    // its adjustments (a limit above 100,000,000 is none, one kept is cut
    // to 95%), before anything evaluates
    // R: main.c:setup_Rmainloop
    if let Some(c) = state.c_stack {
        cx.set_cstack_start((c.start != usize::MAX).then_some(c.start));
        cx.set_cstack_limit((c.limit != usize::MAX).then_some(c.limit));
    }
    // an embedding application's R_ProcessEvents callbacks at every poll
    // (R_CheckUserInterrupt), when it has a front end
    if robigo_rtcore::front_end().is_some() {
        cx.arm_front_end_events();
    }
    if state.cold_boot && robigo_heap::torture_after_start_from_env() {
        // ROBIGO_TORTURE_AFTER_START=1: hold torture through the start and arm
        // it at `finish`.
        cx.hold_torture_until_armed();
    }
    if let Some(c) = state.console {
        cx.replace_console(c);
    }
    cx.set_startup_locale_names(state.loc_names);
    // R_NoEcho and R_Quiet before InitOptions, whose `echo` is the first's
    // negation and `quiet` the second
    cx.set_no_echo(state.no_echo);
    cx.set_quiet(state.quiet);
    // srand(TimeToSeed()), then InitTempDir, before the rest of the boot;
    // its failure is R_Suicide's (R_CleanUp(SA_SUICIDE, 2, 0))
    robigo_rtbuiltins::sysutils::seed_rand();
    robigo_rtbuiltins::sysutils::init_temp_dir(cx, true).map_err(StartError::TempDir)?;
    Ok(())
}

/// Apply per-process isolate state that must follow `robigo_rt::install` so
/// `RtState` stays at `Isolate::ext_index[0]`.
pub fn apply_process_state_post_rt(cx: &mut Cx, command_args: Option<Vec<Vec<u8>>>, interactive: bool, sigint: bool) {
    if let Some(args) = command_args {
        robigo_rtbuiltins::sysutils::set_command_args(cx, args);
    }
    // R_Interactive, as Rf_initialize_R left it, before base and the profiles
    robigo_rtbuiltins::sysutils::set_interactive(cx, interactive);
    // R: main.c:setup_Rmainloop installs SIGINT before startup R code runs (#1086)
    if sigint {
        crate::platform::install_sigint();
    }
}

/// Bind optional host callbacks (`R_Interactive`, `R_DirtyImage`, `SaveAction`)
/// onto a started isolate.
pub fn bind_host(cx: &mut Cx, host: &HostBindings) {
    if let Some(flag) = host.interactive {
        robigo_rtbuiltins::sysutils::bind_interactive(cx, flag);
    }
    if let Some((get, set)) = host.dirty_image {
        cx.bind_dirty_image(get, set);
    }
    if let Some(save) = host.save_action {
        robigo_rt::repl::set_save_action(cx, save);
    }
}

/// Post-boundary tail shared by cold boot and warm start-image hits: validate
/// `ROBIGO_GC_LATE_FREEZE`, freeze the boot heap when not already frozen by an
/// image, and arm `ROBIGO_FAIL_ALLOC_AT` and `ROBIGO_TORTURE_AFTER_START`.
pub fn arm_post_boundary(cx: &mut Cx) {
    let late = robigo_heap::env_bool_default_on("ROBIGO_GC_LATE_FREEZE", "the late freeze on");
    if cx.frozen_count() == 0 {
        if late {
            cx.enable_late_freeze();
        }
        cx.freeze_boot_heap();
    }
    cx.arm_fail_alloc();
    robigo_rt::arm_torture_after_start(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_defaults_and_overrides() {
        let home = Path::new("/tmp/fake-r-home");
        let defaults = SessionBuilder::new(home).build();
        assert!(defaults.opts.site_file);
        assert!(defaults.opts.init_file);
        assert!(defaults.opts.restore);

        let cfg = SessionBuilder::new(home)
            .no_echo(true)
            .quiet(true)
            .interactive(false)
            .sigint(true)
            .site_file(false)
            .init_file(false)
            .restore(false)
            .process_runtime(true)
            .heap(HeapParams { vsize: Some(64 * 1024 * 1024), ..HeapParams::default() })
            .build();
        assert_eq!(cfg.home, home);
        assert!(cfg.no_echo);
        assert!(cfg.quiet);
        assert!(!cfg.interactive);
        assert!(cfg.sigint);
        assert!(!cfg.opts.site_file);
        assert!(!cfg.opts.init_file);
        assert!(!cfg.opts.restore);
        assert!(cfg.process_runtime);
        assert_eq!(cfg.heap.unwrap().vsize, Some(64 * 1024 * 1024));
    }

    #[test]
    fn start_error_formatting_matches_front_ends() {
        assert_eq!(
            StartError::Codeset(b"ISO-8859-1".to_vec()).to_string(),
            "a locale whose codeset is 'ISO-8859-1' is not implemented yet"
        );
        assert_eq!(
            StartError::TempDir("cannot create 'R_TempDir'".into()).format_for_suicide(),
            "cannot create 'R_TempDir'"
        );
        assert_eq!(StartError::ProcessRuntime.format_for_suicide(), "robigo: another isolate of this process is its R");
        assert_eq!(StartError::Stage0("boom".into()).format_for_suicide(), "robigo: stage 0: boom");
    }
}
