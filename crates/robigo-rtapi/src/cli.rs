//! Shared CLI front end for `robigo` and `robigo-rt` over G3's runtime
//! (`docs/g3.md` §14.2): the isolate made, the evaluator and the C API
//! installed, R started GNU R's way from robigo's `R_HOME` tree
//! (`crate::boot::start`: base from its database, the profiles), and the
//! script run as Rscript runs it (`robigo_rt::repl`). `--quiet [--no-save] -f
//! FILE` runs it as `R -f FILE` does instead, echoing each line after its
//! prompt (R CMD check's transcripts), and with neither a FILE nor `-e`, a
//! stdin that is not a terminal is read the same way (`R --vanilla --no-echo <
//! script`, as GNU R's own build runs R). Exit status 0, or 1 after "Execution
//! halted"; 2 for a usage or start-up failure.

use robigo_rt::repl::run_session;
use robigo_rtcore::OwnedIsolate;
use robigo_rtcore::clib::{os_bytes, os_from_bytes};

/// Build identifier baked into `robigo-rtapi` (e.g. `dev-<sha>` or release tag).
pub const BUILD_ID: &str = env!("ROBIGO_BUILD_ID");

pub use robigo_session::{CliMeta, build_commit, r_version_banner};

/// Which front end invoked `run_main`: the binary itself (`Robigo`), the `R`
/// front (`--r-front` or an argv0 named `R`), or the `Rscript` front
/// (`--rscript-front`). Mutually exclusive by construction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrontEnd {
    Robigo,
    R,
    Rscript,
}

/// R's front-end script's usage (`echo "${usage}"`), for `R --help`.
// R: scripts/R.sh.in
const R_SH_USAGE: &str = concat!(
    "\n",
    "Usage: R [options] [< infile] [> outfile]\n",
    "   or: R CMD command [arguments]\n",
    "\n",
    "Start R, a system for statistical computation and graphics, with the\n",
    "specified options, or invoke an R tool via the 'R CMD' interface.\n",
    "\n",
    "Options:\n",
    "  -h, --help            Print short help message and exit\n",
    "  --version             Print version info and exit\n",
    "  --encoding=ENC        Specify encoding to be used for stdin\n",
    "  --encoding ENC\n",
    "  RHOME\t\t\tPrint path to R home directory and exit\n",
    "  --save                Do save workspace at the end of the session\n",
    "  --no-save             Don't save it\n",
    "  --no-environ          Don't read the site and user environment files\n",
    "  --no-site-file        Don't read the site-wide Rprofile\n",
    "  --no-init-file        Don't read the user R profile\n",
    "  --restore             Do restore previously saved objects at startup\n",
    "  --no-restore-data     Don't restore previously saved objects\n",
    "  --no-restore-history  Don't restore the R history file\n",
    "  --no-restore          Don't restore anything\n",
    "  --vanilla\t\tCombine --no-save, --no-restore, --no-site-file,\n",
    "\t\t\t--no-init-file and --no-environ\n",
    "  --no-readline         Don't use readline for command-line editing\n",
    "  --max-connections=N   Set max number of connections to N\n",
    "  --max-ppsize=N        Set max size of protect stack to N\n",
    "  --min-nsize=N         Set min number of fixed size obj's (\"cons cells\") to N\n",
    "  --min-vsize=N         Set vector heap minimum to N bytes; '4M' = 4 MegaB\n",
    "  -q, --quiet           Don't print startup message\n",
    "  --silent              Same as --quiet\n",
    "  -s, --no-echo         Make R run as quietly as possible\n",
    "  --interactive         Force an interactive session\n",
    "  --verbose             Print more information about progress\n",
    "  -d, --debugger=NAME   Run R through debugger NAME\n",
    "  --debugger-args=ARGS  Pass ARGS as arguments to the debugger\n",
    "  -g TYPE, --gui=TYPE\tUse TYPE as GUI; possible values are 'X11' (default)\n",
    "\t\t\tand 'Tk'.\n",
    "  --arch=NAME\t\tSpecify a sub-architecture\n",
    "  --args                Skip the rest of the command line\n",
    "  -f FILE, --file=FILE  Take input from 'FILE'\n",
    "  -e EXPR               Execute 'EXPR' and exit\n",
    "\n",
    "FILE may contain spaces but not shell metacharacters.\n",
    "\n",
    "Commands:\n",
    "  BATCH\t\t\tRun R in batch mode\n",
    "  COMPILE\t\tCompile files for use with R\n",
    "  SHLIB\t\t\tBuild shared library for dynamic loading\n",
    "  INSTALL\t\tInstall add-on packages\n",
    "  REMOVE\t\tRemove add-on packages\n",
    "  build\t\t\tBuild add-on packages\n",
    "  check\t\t\tCheck add-on packages\n",
    "  LINK\t\t\tFront-end for creating executable programs\n",
    "  Rprof\t\t\tPost-process R profiling files\n",
    "  Rdconv\t\tConvert Rd format to various other formats\n",
    "  Rd2pdf\t\tConvert Rd format to PDF\n",
    "  Rd2txt\t\tConvert Rd format to pretty text\n",
    "  Stangle\t\tExtract S/R code from Sweave documentation\n",
    "  Sweave\t\tProcess Sweave documentation\n",
    "  Rdiff\t\t\tDiff R output ignoring headers etc\n",
    "  config\t\tObtain configuration information about R\n",
    "  javareconf\t\tUpdate the Java configuration variables\n",
    "  rtags                 Create Emacs-style tag files from C, R, and Rd files\n",
    "\n",
    "Please use 'R CMD command --help' to obtain further information about\n",
    "the usage of 'command'.\n",
    "\n",
    "Options --arch, --no-environ, --no-init-file, --no-site-file and --vanilla\n",
    "can be placed between R and CMD, to apply to R processes run by 'command'\n",
    "\n",
    "Report bugs at <https://bugs.R-project.org>.\n",
);

#[cold]
#[inline(never)]
fn usage(name: &str, front: FrontEnd) -> String {
    match front {
        FrontEnd::R => R_SH_USAGE.to_string(),
        FrontEnd::Rscript => "Usage: Rscript [options] file [args]\n\
         \x20  or: Rscript [options] -e expr [-e expr2 ...] [args]\n"
            .to_string(),
        FrontEnd::Robigo => format!(
            "Usage: {name} [--vanilla] [options] file [args]\n\
             \x20  or: {name} [--vanilla] [options] -e expr [-e expr2 ...] [args]\n\
             \x20  or: {name} --quiet [options] -f file [--args args]\n\
             \x20  or: {name} parse [--check] file\n\
             \x20  or: {name} --list-builtins\n\
             \x20  or: {name} CMD command [args]\n"
        ),
    }
}

/// Entry point shared by `robigo` and `robigo-rt`.
///
/// # Safety
///
/// Must be called once at process startup from `main`, on the main thread,
/// before any other thread exists in the process. It mutates the process
/// environment (`init_r_home`, `process_*_renviron`, `EnvWrites::assume`) and
/// installs a `SIGINT` signal handler under that single-threaded precondition.
pub unsafe fn run_main(meta: CliMeta) -> ! {
    // ROBIGO_START_IMAGE=0|1|verify: parsed before reading any start input
    // (never an input itself); invalid values fail fast with exit 2.
    let start_image_mode = match crate::start_image::mode_from_env() {
        Ok(m) => m,
        Err(m) => {
            eprintln!("{}: {m}", meta.name);
            std::process::exit(2);
        }
    };
    // ROBIGO_START_INPUTS / ROBIGO_START_IMAGE: the start's inputs recorded
    // from here on (G6, docs/namespace-snapshot.md); first, before anything
    // reads one. The start owns them: `run` hands them to its isolate.
    let inputs =
        robigo_inputs::StartInputs::from_env_for_start_image(start_image_mode != crate::start_image::Mode::Off);
    let mut raw_args = std::env::args_os();
    let argv0 = raw_args.next().unwrap_or_else(|| std::ffi::OsString::from(meta.name));
    let mut args: Vec<std::ffi::OsString> = raw_args.collect();

    // Which front end ran: R_HOME's `bin/Rscript` passes `--rscript-front`
    // first; `bin/R` passes `--r-front` first; a link to the binary named `R`
    // or `Rscript` (the install prefix's `bin/R`, `bin/Rscript`:
    // scripts/dist.sh) is that front end; anything else is `robigo` /
    // `robigo-rt` itself.
    let argv0_name = std::path::Path::new(&argv0).file_name();
    let argv0_is = |want: &str| -> bool {
        let Some(n) = argv0_name else { return false };
        if cfg!(windows) {
            n.to_str().is_some_and(|s| {
                let stem = s.strip_suffix(".exe").or_else(|| s.strip_suffix(".EXE")).unwrap_or(s);
                stem.eq_ignore_ascii_case(want)
            })
        } else {
            n == want
        }
    };
    let front = if args.first().is_some_and(|a| a.as_encoded_bytes() == b"--rscript-front") {
        args.remove(0);
        FrontEnd::Rscript
    } else if args.first().is_some_and(|a| a.as_encoded_bytes() == b"--r-front") {
        args.remove(0);
        FrontEnd::R
    } else if cfg!(windows) && argv0_is("Rcmd") {
        args.insert(0, std::ffi::OsString::from("CMD"));
        FrontEnd::R
    } else if argv0_is("R") || (cfg!(windows) && argv0_is("Rterm")) {
        FrontEnd::R
    } else if argv0_is("Rscript") {
        FrontEnd::Rscript
    } else {
        FrontEnd::Robigo
    };

    // Robigo-only subcommands and metadata queries that do not need R_HOME or a session.
    if front == FrontEnd::Robigo {
        if let Some(first) = args.first().and_then(|a| a.to_str()) {
            match first {
                "parse" => std::process::exit(parse_cmd(meta.name, &args[1..])),
                "--list-builtins" => {
                    // (it installs the runtime, which reads ROBIGO_NUMERIC:
                    // an unknown value is refused here, as in `run`, not by
                    // `robigo_rt::numeric_policy_from_env`'s panic)
                    if let Err(m) = select_numeric_policy(None) {
                        eprintln!("{}: {m}", meta.name);
                        std::process::exit(2);
                    }
                    std::process::exit(list_builtins())
                }
                _ => {}
            }
        }
    }

    // For Rscript, handle top-level --version / -h / --help before boot/R_HOME.
    // For R and Robigo, -h/--help is handled inside r_sh_args's argument loop
    // (as in R.sh.in) so `R -d --help` reports -d's missing argument instead of
    // printing usage, and --version is checked after r_sh_args validates options.
    if front == FrontEnd::Rscript {
        let opts_end = opts_end_index(&args);
        if has_top_level_flag(&args, opts_end, |b| b == b"--version") {
            if args.len() == 1 {
                // R: unix/Rscript.c:main (`Rscript --version` alone)
                println!("Rscript (R) version 4.6.2 (2026-10-29)");
            } else {
                // R: CommandLineArgs.c:R_common_command_line -> version.c:PrintVersion
                print!("{}", r_version_banner());
            }
            std::process::exit(0);
        }
        if has_top_level_flag(&args, opts_end, |b| matches!(b, b"-h" | b"--help")) {
            print!("{}", usage(meta.name, front));
            std::process::exit(0);
        }
        set_boot_or_exit(meta.name);
        // (this command line's option, else the one an `R CMD` forwarded)
        let numeric = take_numeric_option(&mut args, opts_end)
            .or_else(|| robigo_inputs::var_os(NUMERIC_OPTION_VAR).map(|v| v.into_encoded_bytes()));
        let home = init_r_home();
        std::process::exit(run(
            meta.name,
            meta.build_id,
            argv0,
            args,
            numeric.as_deref(),
            &home,
            front,
            inputs,
            start_image_mode,
        ));
    }

    // Lazily resolve default R_HOME path if r_sh_args encounters `--arch`.
    let mut arch_home_cache: Option<std::path::PathBuf> = None;
    let RSh { then, env, debugger, gui } = r_sh_args_with(&args, front, || {
        arch_home_cache
            .get_or_insert_with(|| {
                set_boot_or_exit(meta.name);
                default_r_home().path().to_path_buf()
            })
            .clone()
    });
    match then {
        RShArgs::Help => {
            print!("{}", usage(meta.name, front));
            std::process::exit(0);
        }
        RShArgs::Error(m) => {
            eprintln!("ERROR: {m}");
            std::process::exit(1);
        }
        RShArgs::Home => {
            set_boot_or_exit(meta.name);
            let home = init_r_home();
            println!("{}", home.path().display());
            std::process::exit(0);
        }
        RShArgs::Cmd(at) => {
            // `CMD` replaces this process with GNU R's `bin/Rcmd` script;
            // no R start runs here and no start image is used. End any
            // active recording cleanly before exec.
            drop(inputs);
            set_boot_or_exit(meta.name);
            let cmd_args = args[at + 1..].to_vec();
            let mut pre = args[..at].to_vec();
            let pre_end = pre.len();
            let numeric = take_numeric_option(&mut pre, pre_end)
                .or_else(|| robigo_inputs::var_os(NUMERIC_OPTION_VAR).map(|v| v.into_encoded_bytes()));
            let home = init_r_home();
            // no Renviron has been read on this path: only the process
            // environment and the option are checked here. The tool's R
            // sessions (R_HOME's `bin/R`) read their Renviron files (the
            // system one even under --vanilla), which may set
            // ROBIGO_NUMERIC, so the option's choice goes on under
            // NUMERIC_OPTION_VAR, which each session applies as its own
            // option after them.
            match select_numeric_policy(numeric.as_deref()) {
                Err(m) => {
                    eprintln!("{}: {m}", meta.name);
                    std::process::exit(2);
                }
                // SAFETY: as in select_numeric_policy: no other thread yet.
                #[allow(unsafe_code)]
                Ok(Some(p)) => unsafe { robigo_inputs::set_var(NUMERIC_OPTION_VAR, p.name()) },
                Ok(None) => {}
            }
            std::process::exit(r_cmd(meta.name, env, &cmd_args, &home))
        }
        RShArgs::Session(mut session_args) => {
            // R: scripts/R.sh.in checks gui after the argument loop (lines 255-263)
            if let Some(g) = gui {
                refuse_gui_or_exit(meta.name, &g);
            }
            if let Some(opt) = debugger {
                refuse_debugger_or_exit(meta.name, opt);
            }
            let opts_end = opts_end_index(&session_args);
            if has_top_level_flag(&session_args, opts_end, |b| b == b"--version") {
                print_version_and_exit(&meta, front);
            }
            set_boot_or_exit(meta.name);
            let numeric = take_numeric_option(&mut session_args, opts_end)
                .or_else(|| robigo_inputs::var_os(NUMERIC_OPTION_VAR).map(|v| v.into_encoded_bytes()));
            let home = init_r_home();
            // the script's exports, for the session (`export R_ARCH`)
            for (k, v) in r_sh_exports(env) {
                // SAFETY: run_main's precondition: no other thread
                // exists yet to read the environment.
                #[allow(unsafe_code)]
                unsafe {
                    robigo_inputs::set_var(k, v)
                };
            }
            std::process::exit(run(
                meta.name,
                meta.build_id,
                argv0,
                session_args,
                numeric.as_deref(),
                &home,
                front,
                inputs,
                start_image_mode,
            ));
        }
    }
}

/// `--numeric=`'s value among the options before `args[opts_end]` (the
/// last one given), removed from `args` so `commandArgs()` does not show
/// it; [`select_numeric_policy`] applies it.
fn take_numeric_option(args: &mut Vec<std::ffi::OsString>, opts_end: usize) -> Option<Vec<u8>> {
    let mut given = None;
    let mut end = opts_end;
    let mut k = 0;
    while k < end {
        if let Some(v) = args[k].as_encoded_bytes().strip_prefix(b"--numeric=") {
            given = Some(v.to_vec());
            args.remove(k);
            end -= 1;
        } else {
            k += 1;
        }
    }
    given
}

/// `R CMD`'s `--numeric=` choice, forwarded through the tool `bin/Rcmd`
/// runs to each session it starts (R_HOME's `bin/R`), which takes it as
/// its own `--numeric=` (unless its command line has one) and removes it,
/// so that it outranks the session's Renviron files as the option does in
/// `run`. The session's child processes inherit the choice as
/// `ROBIGO_NUMERIC`, as `run`'s do.
const NUMERIC_OPTION_VAR: &str = "ROBIGO_NUMERIC_OPTION";

/// The numeric policy (`docs/architecture.md`, "Numerics"): `--numeric=`'s
/// value `given`, else `ROBIGO_NUMERIC` as the environment holds it when
/// called. `run` calls it once the Renviron files have set the
/// environment; `R CMD` and `--list-builtins` call it before any Renviron
/// is read, so there it checks the process environment only (`R CMD`
/// forwards the option under [`NUMERIC_OPTION_VAR`]). A value other than
/// `exact` or `fast` is an error naming them. The option's choice is
/// exported as `ROBIGO_NUMERIC`, which the session reads
/// (`robigo_rt::numeric_policy_from_env`) and its child processes inherit,
/// and returned.
fn select_numeric_policy(given: Option<&[u8]>) -> Result<Option<robigo_numerics::policy::NumericPolicy>, String> {
    use robigo_numerics::policy::NumericPolicy;
    let Some(v) = given else {
        let v = robigo_inputs::var_os("ROBIGO_NUMERIC").unwrap_or_default();
        return match NumericPolicy::parse(v.as_encoded_bytes()) {
            Some(_) => Ok(None),
            None => Err(NumericPolicy::unknown("ROBIGO_NUMERIC", v.as_encoded_bytes())),
        };
    };
    let p = NumericPolicy::parse(v).ok_or_else(|| NumericPolicy::unknown("--numeric", v))?;
    // SAFETY: called before the isolate, before any other thread exists to
    // read the environment (as the Renviron files are processed, or before
    // them).
    #[allow(unsafe_code)]
    unsafe {
        robigo_inputs::set_var("ROBIGO_NUMERIC", p.name())
    };
    Ok(Some(p))
}

/// Validate `ROBIGO_RT_BOOT` and latch it in [`BOOT`], or print the error
/// and exit 2 (an unknown boot is a mistake, not the default boot).
fn set_boot_or_exit(name: &str) {
    match boot_checked() {
        Ok(b) => {
            let _ = BOOT.set(b);
        }
        Err(m) => {
            eprintln!("{name}: {m}");
            std::process::exit(2);
        }
    }
}

/// Whether `b` is one of `R_common_command_line`'s options that accepts a
/// separate value word (e.g. `--encoding latin1`, `--min-vsize 4M`).
fn is_common_value_option(b: &[u8]) -> bool {
    matches!(b, b"--encoding" | b"--min-nsize" | b"--min-vsize" | b"--max-ppsize" | b"--max-connections")
}

/// Index of the first non-option argument (or `-e`, `-f`, `--args`) where
/// top-level `--version` / `-h` / `--help` scanning stops. Skips the value
/// word of known space-form `R_common_command_line` options so e.g.
/// `R --encoding latin1 --version` still sees `--version`.
fn opts_end_index(args: &[std::ffi::OsString]) -> usize {
    let mut i = 0;
    while i < args.len() {
        let b = args[i].as_encoded_bytes();
        if matches!(b, b"-e" | b"-f" | b"--args") || !(b.starts_with(b"-") && b.len() > 1) {
            return i;
        }
        if is_common_value_option(b) && i + 1 < args.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    args.len()
}

/// Whether `pred` matches a top-level option before `args[opts_end]`,
/// skipping any word consumed as the value of a space-form
/// `R_common_command_line` option (`R --encoding --version` or
/// `R --min-vsize --version` consumes `--version` as the option's value
/// rather than printing the version banner; R: `CommandLineArgs.c:172-245`).
fn has_top_level_flag(args: &[std::ffi::OsString], opts_end: usize, pred: impl Fn(&[u8]) -> bool) -> bool {
    let mut i = 0;
    while i < opts_end {
        let b = args[i].as_encoded_bytes();
        if is_common_value_option(b) && i + 1 < opts_end {
            i += 2;
            continue;
        }
        if pred(b) {
            return true;
        }
        i += 1;
    }
    false
}

#[cold]
#[inline(never)]
fn refuse_gui_or_exit(name: &str, g: &std::ffi::OsStr) {
    match g.as_encoded_bytes() {
        b"" => {}
        b"Tk" | b"tk" | b"X11" | b"x11" => {
            eprintln!("{name}: 'R -g' (--gui) is not implemented yet");
            std::process::exit(2);
        }
        _ => {
            eprintln!("ERROR: unknown GUI {}", g.to_string_lossy());
            std::process::exit(1);
        }
    }
}

#[cold]
#[inline(never)]
fn refuse_debugger_or_exit(name: &str, opt: &str) -> ! {
    eprintln!("{name}: 'R -d' ({opt}) is not implemented yet");
    std::process::exit(2);
}

#[cold]
#[inline(never)]
fn print_version_and_exit(meta: &CliMeta, front: FrontEnd) -> ! {
    if front == FrontEnd::Robigo {
        println!("{} {} ({})", meta.name, meta.version, meta.build_id);
    } else {
        print!("{}", r_version_banner());
    }
    std::process::exit(0);
}

#[cold]
#[inline(never)]
fn refuse_unimplemented_option(bin_name: &str, a: &std::ffi::OsStr) -> i32 {
    let opt = a.to_string_lossy();
    let flag = opt.split('=').next().unwrap_or(&opt);
    eprintln!("{bin_name}: '{flag}' is not implemented yet");
    2
}

/// `robigo parse [--check] FILE`: print the parse tree in the oracle dump
/// format, or with `--check` exit 0/1 without printing the tree.
#[cold]
#[inline(never)]
fn parse_cmd(name: &str, args: &[std::ffi::OsString]) -> i32 {
    let mut check = false;
    let mut after_sep = false;
    let mut path: Option<&std::ffi::OsString> = None;
    for a in args {
        if !after_sep && a == "--" {
            after_sep = true;
        } else if !after_sep && a == "--check" {
            check = true;
        } else if !after_sep && a.as_encoded_bytes().starts_with(b"-") && a.len() > 1 {
            eprint!("{}", usage(name, FrontEnd::Robigo));
            return 2;
        } else if path.is_none() {
            path = Some(a);
        } else {
            eprint!("{}", usage(name, FrontEnd::Robigo));
            return 2;
        }
    }
    let Some(path) = path else {
        eprint!("{}", usage(name, FrontEnd::Robigo));
        return 2;
    };
    // (as parse(file) reads it, through a text connection)
    let raw = match robigo_inputs::read(path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{name}: cannot read '{}': {e}", path.to_string_lossy());
            return 1;
        }
    };
    let mut lines = robigo_syntax::text_connection_lines(&raw);
    if !lines.is_empty() && !lines.ends_with(b"\n") {
        // R: gram.y:con_getc appends a trailing newline when a connection
        // ends without one, completing any pending multibyte read.
        lines.to_mut().push(b'\n');
    }
    let text = robigo_syntax::lexable(&lines);
    let src = robigo_syntax::Source::new(&text, &lines);
    let arena = robigo_syntax::Arena::new();
    match robigo_syntax::parse_program(&arena, src) {
        Ok(exprs) => {
            if check {
                return 0;
            }
            use std::io::Write;
            // a parse dump: no isolate and no robigo lock while it is held
            #[allow(clippy::disallowed_methods)]
            let mut out = std::io::stdout().lock();
            for e in &exprs {
                if out.write_all(&robigo_syntax::dump::dump(e)).is_err() || out.write_all(b"\n").is_err() {
                    return 1;
                }
            }
            0
        }
        Err(e) => {
            if !check {
                use std::io::Write;
                let (line, col) = robigo_syntax::error_line_col(src, &e);
                #[allow(clippy::disallowed_methods)]
                let mut err = std::io::stderr().lock();
                let _ = write!(err, "{}:{}:{}: ", path.to_string_lossy(), line, col);
                let _ = err.write_all(e.message_bytes());
                let _ = err.write_all(b"\n");
            }
            1
        }
    }
}

/// `robigo --list-builtins`: print every registered `.Primitive` and
/// `.Internal` in `NAME\tKIND` tab-separated format.
#[cold]
#[inline(never)]
fn list_builtins() -> i32 {
    let mut iso = OwnedIsolate::new();
    // Standalone CLI isolate owns process-wide SIGINT and legacy
    // R_interrupts_pending / R_interrupts_suspended C symbols (#1272).
    robigo_rtcore::ProcessRuntime::claim(&mut iso);
    let cx = iso.cx();
    robigo_rt::install(cx);
    crate::install(cx);
    let mut order: Vec<&'static str> = Vec::new();
    let mut kinds: std::collections::HashMap<&'static str, bool> = std::collections::HashMap::new();
    for d in &robigo_rt::prims::state(cx).defs {
        if !kinds.contains_key(d.name) {
            order.push(d.name);
        }
        kinds.insert(d.name, d.internal());
    }
    for name in order {
        let kind = if kinds[name] { "internal" } else { "primitive" };
        println!("{name}\t{kind}");
    }
    0
}

/// What R's front-end script makes of its arguments before it starts R.
#[derive(Debug, PartialEq)]
enum RShArgs {
    /// Start R with these arguments: the ones the script hands to R (it
    /// keeps `--arch`, `-d`/`--debugger`, and `-g`/`--gui` to itself).
    Session(Vec<std::ffi::OsString>),
    /// `-h` or `--help`: print usage and exit 0.
    Help,
    /// `RHOME` or `--print-home`: print R_HOME.
    Home,
    /// `CMD` at this index: run the R tool after it.
    Cmd(usize),
    /// An option the script refuses (its `error`, printed as `ERROR: ...`).
    Error(String),
}

/// The script's argument loop: what it does, and the variables its options
/// export on the way (`R_ENVIRON=''`, ..., `R_ARCH="/NAME"`), in order, for
/// the session or the `CMD` that follows, plus any debugger or GUI option
/// requested for the session.
#[derive(Debug, PartialEq)]
struct RSh {
    then: RShArgs,
    env: Vec<(&'static str, std::ffi::OsString)>,
    debugger: Option<&'static str>,
    gui: Option<std::ffi::OsString>,
}

/// The options of the script's loop that take the next word as their
/// value, with the end of the `error` it gives when there is none.
// R: scripts/R.sh.in (-g|--gui, -d|--debugger, --arch, -e, -f)
fn r_sh_value_option(o: &[u8]) -> Option<&'static str> {
    match o {
        b"-g" | b"--gui" | b"-d" | b"--debugger" | b"--arch" => Some("requires an argument"),
        b"-e" => Some("requires a non-empty argument"),
        b"-f" => Some("requires a filename argument"),
        _ => None,
    }
}

/// The script's test for an option's value, `test -n "`echo ${2} | ${SED}
/// 's/^-.*//'`"`: `${2}` unquoted is split into words (none: empty) and
/// echoed joined, and the line goes when it starts with "-": a value is
/// there when its first word does not start with "-".
fn r_sh_is_value(v: Option<&std::ffi::OsString>) -> bool {
    v.and_then(|v| v.as_encoded_bytes().split(|b| matches!(b, b' ' | b'\t' | b'\n')).find(|w| !w.is_empty()))
        .is_some_and(|w| w[0] != b'-')
}

/// R's front-end script's argument loop, for what it does itself: `RHOME`
/// and `--print-home`, `-h`/`--help`, `CMD`, each where the loop meets it,
/// before `--args`; its `error`s for an option without its value and for a
/// sub-architecture R_HOME has not; `-d`/`--debugger` and `-g`/`--gui`; and
/// the variables its options export. The other start-up options are the
/// binary's, as the script hands them to R. robigo's own front end, which is
/// not the script, follows the same loop for its start-up options before its
/// FILE, `-e` or `-f` (what follows those is the script's or the binary's
/// own: its `-e` and `-f` are checked by `run`), and has no `RHOME`.
// R: scripts/R.sh.in (the argument loop)
#[cfg(test)]
fn r_sh_args(args: &[std::ffi::OsString], front: FrontEnd, home: &std::path::Path) -> RSh {
    r_sh_args_with(args, front, || home.to_path_buf())
}

fn r_sh_args_with(args: &[std::ffi::OsString], front: FrontEnd, mut home: impl FnMut() -> std::path::PathBuf) -> RSh {
    let robigo = front == FrontEnd::Robigo;
    let mut env: Vec<(&'static str, std::ffi::OsString)> = Vec::new();
    let mut session = Vec::new();
    let mut debugger: Option<&'static str> = None;
    let mut gui: Option<std::ffi::OsString> = None;
    let mut i = 0;
    // `while test -n "${1}"`: an empty word ends the loop, as `--args` and
    // (robigo's) a FILE, `-e` or `-f` do; the rest goes to R as it is
    while let Some(a) = args.get(i).filter(|a| !a.is_empty()) {
        let b = a.as_encoded_bytes();
        match b {
            b"RHOME" | b"--print-home" if !robigo => return RSh { then: RShArgs::Home, env, debugger, gui },
            b"CMD" => return RSh { then: RShArgs::Cmd(i), env, debugger, gui },
            b"-h" | b"--help" => return RSh { then: RShArgs::Help, env, debugger, gui },
            b"--args" => break,
            b"-e" | b"-f" if robigo => break,
            _ if robigo && !b.starts_with(b"-") => break,
            _ => {}
        }
        // `--arch NAME` or `--arch=NAME`: `R_ARCH="/NAME"` if R_HOME has
        // `etc/NAME` (by concatenation: `test -d ${R_HOME}/etc${R_ARCH}`).
        // robigo has one architecture: a sub-architecture whose `etc/NAME`
        // is there is exported as R_ARCH (for `R CMD`'s `etc${R_ARCH}/ldpaths`
        // and the tools that read R_ARCH), and the session runs this binary.
        // `-d`/`--debugger`, `--debugger-args` and `-g`/`--gui` are recorded
        // and checked after the loop (so `CMD` / `RHOME` / `--help` take
        // precedence, as in R.sh.in, and a session reports them explicitly).
        let arch = if let Some(msg) = r_sh_value_option(b) {
            if !r_sh_is_value(args.get(i + 1)) {
                return RSh {
                    then: RShArgs::Error(format!("option '{}' {msg}", a.to_string_lossy())),
                    env,
                    debugger,
                    gui,
                };
            }
            i += 1;
            match b {
                b"--arch" => Some(args[i].as_encoded_bytes()),
                b"-d" | b"--debugger" => {
                    debugger = Some(if b == b"-d" { "-d" } else { "--debugger" });
                    None
                }
                b"-g" | b"--gui" => {
                    gui = Some(args[i].clone());
                    None
                }
                _ => {
                    session.extend_from_slice(&args[i - 1..=i]);
                    None
                }
            }
        } else if let Some(name) = b.strip_prefix(b"--arch=") {
            Some(name)
        } else if let Some(val) = b.strip_prefix(b"--debugger=") {
            debugger = if val.is_empty() { None } else { Some("--debugger") };
            None
        } else if let Some(val) = b.strip_prefix(b"--debugger-args=") {
            if !val.is_empty() && debugger.is_none() {
                debugger = Some("--debugger-args");
            }
            None
        } else if b == b"--debugger-args" {
            // Bare space form (`--debugger-args -q`): consume the following
            // value word so debugger flags cannot leak into session options.
            if debugger.is_none() {
                debugger = Some("--debugger-args");
            }
            if i + 1 < args.len() {
                i += 1;
            }
            None
        } else if let Some(val) = b.strip_prefix(b"--gui=") {
            gui = Some(os_from_bytes(val).into_owned());
            None
        } else if is_common_value_option(b) {
            session.push(a.clone());
            if let Some(val) = args.get(i + 1) {
                session.push(val.clone());
                i += 1;
            }
            None
        } else {
            let cleared: &[&'static str] = match b {
                b"--no-environ" => &["R_ENVIRON", "R_ENVIRON_USER"],
                b"--no-site-file" => &["R_PROFILE"],
                b"--no-init-file" => &["R_PROFILE_USER"],
                b"--vanilla" => &["R_ENVIRON", "R_ENVIRON_USER", "R_PROFILE", "R_PROFILE_USER"],
                _ => &[],
            };
            env.extend(cleared.iter().map(|v| (*v, std::ffi::OsString::new())));
            session.push(a.clone());
            None
        };
        if let Some(name) = arch {
            let mut r_arch = std::ffi::OsString::from("/");
            r_arch.push(&*os_from_bytes(name));
            let mut etc = home().into_os_string();
            etc.push("/etc");
            etc.push(&r_arch);
            if !robigo_inputs::is_dir(std::path::Path::new(&etc)) {
                let name = String::from_utf8_lossy(name);
                return RSh {
                    then: RShArgs::Error(format!("sub-architecture '{name}' is not installed")),
                    env,
                    debugger,
                    gui,
                };
            }
            env.push(("R_ARCH", r_arch));
        }
        i += 1;
    }
    session.extend_from_slice(&args[i..]);
    RSh { then: RShArgs::Session(session), env, debugger, gui }
}

/// What the script exports for whatever it runs: `SED=@SED@` (an inherited
/// SED, else `sed` found on PATH: configure's absolute path is not on every
/// machine a tarball runs on), `: ${R_ARCH=@R_ARCH@}` (an inherited R_ARCH,
/// else none), and then the loop's own (`env`).
// R: scripts/R.sh.in (SED, R_ARCH, `export R_ARCH`)
fn r_sh_exports(env: Vec<(&'static str, std::ffi::OsString)>) -> Vec<(&'static str, std::ffi::OsString)> {
    let sed = robigo_inputs::var_os("SED").filter(|s| !s.is_empty()).unwrap_or_else(|| "sed".into());
    let mut out = vec![("SED", sed), ("R_ARCH", robigo_inputs::var_os("R_ARCH").unwrap_or_default())];
    out.extend(env);
    out
}

/// `R CMD command args` (and `robigo CMD ...`): R's front-end script's
/// `CMD`, which runs R_HOME's `bin/Rcmd` (GNU R's own, as are the tools it
/// runs: scripts/rt-home.sh installs them) with `etc${R_ARCH}/ldpaths` read,
/// with the variables the loop's options before `CMD` exported (`env`).
// R: scripts/R.sh.in (CMD)
#[cold]
#[inline(never)]
fn r_cmd(name: &str, env: Vec<(&'static str, std::ffi::OsString)>, args: &[std::ffi::OsString], home: &RHome) -> i32 {
    if let Some(e) = missing_tree(home, boot()) {
        eprintln!("{name}: {e}");
        return 2;
    }
    if let Some(e) = needs_make_without_spaces(args.first().map(|a| a.as_os_str()), home.path()) {
        eprintln!("{name}: {e}");
        return 1;
    }
    #[allow(clippy::disallowed_methods)] // inputs: `CMD` replaces this process with R's script; no start runs
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(r#". "${R_HOME}/etc${R_ARCH}/ldpaths"; exec sh "${R_HOME}/bin/Rcmd" "$@""#).arg("sh").args(args);
    cmd.envs(r_sh_exports(env));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("{name}: cannot run sh for R CMD: {err}");
        1
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => s.code().unwrap_or(1),
            Err(err) => {
                eprintln!("{name}: cannot run sh for R CMD: {err}");
                1
            }
        }
    }
}

/// The `R CMD` tools that run `make` on R_HOME's `etc/Makeconf`, and so
/// need an R_HOME without blanks: GNU make cannot name a file with one in
/// an `include` or a target, and GNU R's scripts pass `$(R_HOME)` through
/// make and `eval` unquoted (GNU R's configure refuses such a prefix). Their
/// failures there are word-split paths; this says why at once.
/// (docs/distribution.md, Install.)
const MAKE_TOOLS: [&str; 6] = ["INSTALL", "SHLIB", "COMPILE", "config", "check", "build"];

/// The error for `R CMD tool` when `tool` needs make and R_HOME has a blank
/// (its caller prefixes the binary's name, as for [`missing_tree`]).
#[cold]
#[inline(never)]
fn needs_make_without_spaces(tool: Option<&std::ffi::OsStr>, home: &std::path::Path) -> Option<String> {
    let tool = tool?.to_str()?;
    if !MAKE_TOOLS.contains(&tool) || !os_bytes(home.as_os_str()).iter().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(format!(
        "R_HOME '{}' contains spaces; 'R CMD {tool}' and installing packages need a prefix without them",
        home.display()
    ))
}

/// The `R_HOME` in effect, and where it came from.
enum RHome {
    /// The install's or the checkout's tree, with base's files.
    Given(std::path::PathBuf),
    /// Neither an install's tree nor the checkout's has base's files: the
    /// checkout's, which `scripts/rt-home.sh` makes.
    MissingDefault(std::path::PathBuf),
}

impl RHome {
    fn path(&self) -> &std::path::Path {
        match self {
            RHome::Given(p) | RHome::MissingDefault(p) => p,
        }
    }

    /// Whether the tree is there (an install's or the checkout's, with
    /// base's files), so that a start may read it.
    fn is_made(&self) -> bool {
        matches!(self, RHome::Given(_))
    }
}

/// The front end's `R_HOME` (m2m3-plan F7b): robigo's own R_HOME tree, as GNU
/// R's `R` script exports its own `R_HOME_DIR` with `R_SHARE_DIR`,
/// `R_INCLUDE_DIR` and `R_DOC_DIR` under it. An installed binary's is
/// `<prefix>/lib/robigo` (the binary in `<prefix>/bin`); else the tree of the
/// checkout it was built from, `.robigo/rt-home-db` (`scripts/rt-home-db.sh`),
/// as an uninstalled GNU R's is its build directory. As the script does, an
/// `R_HOME` the environment has that is another (GNU R's own, say) is ignored
/// with GNU R's warning (to stdout: the script's `echo`), and the three
/// directories are always the tree's. Returns that `R_HOME`.
// R: scripts/R.sh.in
fn init_r_home() -> RHome {
    let home = default_r_home();
    let norm = |p: std::path::PathBuf| {
        let p = robigo_session::env::win_forward_slashes(robigo_session::env::strip_win_verbatim(p));
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
            let lower: Vec<u16> = p
                .as_os_str()
                .encode_wide()
                .map(|c| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c })
                .collect();
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&lower))
        }
        #[cfg(not(windows))]
        {
            p
        }
    };
    if robigo_inputs::var_os("R_HOME")
        .is_some_and(|h| !h.is_empty() && norm(std::path::PathBuf::from(h)) != norm(home.path().to_path_buf()))
    {
        println!("WARNING: ignoring environment value of R_HOME");
    }
    // SAFETY: the first thing main does, before any other thread exists
    // to read the environment.
    #[allow(unsafe_code)]
    unsafe {
        crate::boot::export_r_home(home.path());
        if let Ok(exe) = robigo_inputs::current_exe() {
            let exe = robigo_session::env::win_forward_slashes(robigo_session::env::strip_win_verbatim(
                robigo_inputs::canonicalize(&exe).unwrap_or(exe),
            ));
            if robigo_inputs::var_os("ROBIGO_RT_BIN").is_none() {
                robigo_inputs::set_var("ROBIGO_RT_BIN", &exe);
            }
            if robigo_inputs::var_os("ROBIGO").is_none() {
                robigo_inputs::set_var("ROBIGO", &exe);
            }
        }
    };
    home
}

/// robigo's R_HOME tree when the environment names none: an install's, else
/// the build checkout's, each only when it has base's files. `MissingDefault`
/// with the checkout's when neither has: it is still exported (so that
/// `R.home()` names where the tree belongs), and what reads the tree says it
/// is missing ([`missing_tree`]).
fn default_r_home() -> RHome {
    // Canonicalize `current_exe()` so symlinked installs (and macOS
    // `_NSGetExecutablePath()`, which does not dereference symlinks the way
    // Linux's `/proc/self/exe` does) resolve to the real prefix's `lib/robigo`.
    // Also recognize launchers placed directly inside `<R_HOME>/bin/` (e.g.
    // Windows `lib/robigo/bin/{R,Rterm,Rscript,Rcmd}.exe`).
    let installed = robigo_inputs::current_exe()
        .ok()
        .map(|e| robigo_session::env::strip_win_verbatim(robigo_inputs::canonicalize(&e).unwrap_or(e)))
        .and_then(|e| {
            let parent2 = e.parent()?.parent()?;
            let sibling = parent2.join("lib/robigo");
            if has_base(&sibling) {
                Some(sibling)
            } else if has_base(parent2) {
                Some(parent2.to_path_buf())
            } else {
                None
            }
        });
    if let Some(h) = installed {
        return RHome::Given(robigo_session::env::strip_win_verbatim(std::path::absolute(&h).unwrap_or(h)));
    }
    // the build checkout, or the one `ROBIGO_RT_CHECKOUT` names (robigo's
    // own control, not GNU R's R_HOME: a relocated binary, a test)
    let checkout = match robigo_inputs::var_os("ROBIGO_RT_CHECKOUT").filter(|c| !c.is_empty()) {
        Some(c) => std::path::PathBuf::from(c),
        None => match option_env!("ROBIGO_WORKTREE") {
            Some(w) if !w.is_empty() => std::path::PathBuf::from(w),
            _ => std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        },
    };
    // the tree with base's database (scripts/rt-home-db.sh), or with
    // ROBIGO_RT_BOOT=stage0 the source tree (scripts/rt-home.sh)
    let rdb = boot() == Boot::Rdb;
    let h = checkout.join(if rdb { ".robigo/rt-home-db" } else { ".robigo/rt-home" });
    let h = robigo_session::env::strip_win_verbatim(std::path::absolute(&h).unwrap_or(h));
    let whole = if rdb { has_base_db(&h) } else { has_base(&h) };
    if whole { RHome::Given(h) } else { RHome::MissingDefault(h) }
}

/// What `R_common_command_line`'s start-up options leave for
/// `Rf_initialize_R` and `setup_Rmainloop`: whether the site and user
/// Renviron files are read (`NoRenviron`), the site and user profiles
/// (`LoadSiteFile`, `LoadInitFile`), and the saved workspace restored
/// (`RestoreAction`).
#[derive(Clone, Copy)]
struct Startup {
    environ: bool,
    site_file: bool,
    init_file: bool,
    restore: bool,
}

/// Which of the checkout's trees base boots from (`ROBIGO_RT_BOOT`): GNU
/// R's boot, `R_ReplFile` of R_HOME's `library/base/R/base`, of the tree
/// with base's database (`rdb`, the default) or of the checkout's source
/// tree (`stage0`). An installed tree is what it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Boot {
    Stage0,
    Rdb,
}

/// `ROBIGO_RT_BOOT`'s boot; unset or empty is GNU R's from base's
/// database (`rdb`), any other value than `rdb` or `stage0` an error (a
/// typo must not choose a boot silently).
fn boot_checked() -> Result<Boot, String> {
    match robigo_inputs::var_os("ROBIGO_RT_BOOT") {
        None => Ok(Boot::Rdb),
        Some(v) if v.is_empty() || v == "rdb" => Ok(Boot::Rdb),
        Some(v) if v == "stage0" => Ok(Boot::Stage0),
        Some(v) => Err(format!(
            "ROBIGO_RT_BOOT is '{}': it is 'rdb' (the default, also when unset) or 'stage0'",
            v.to_string_lossy()
        )),
    }
}

/// The boot `main` read at the start ([`boot_checked`]).
static BOOT: std::sync::OnceLock<Boot> = std::sync::OnceLock::new();

/// The boot `main` read at the start.
fn boot() -> Boot {
    *BOOT.get().expect("robigo: the boot is read first in main")
}

/// Whether `h` holds base's tree: the file stage 0 reads first,
/// `library/base/R/base`.
fn has_base(h: &std::path::Path) -> bool {
    robigo_inputs::is_file(h.join("library/base/R/base"))
}

/// Whether the checkout's database tree is whole: its base file
/// (baseloader.R) and the database it loads.
fn has_base_db(h: &std::path::Path) -> bool {
    has_base(h) && ["base.rdb", "base.rdx"].iter().all(|f| robigo_inputs::is_file(h.join("library/base/R").join(f)))
}

/// The start-up error when robigo's tree is not there: GNU R's script's
/// "R_HOME ('...') not found" (it checks its own home at start-up; robigo
/// checks it where stage 0 is to read it), with the command that makes the
/// tree: for the database tree the default boot needs, with this binary
/// named.
// R: scripts/R.sh.in ("R_HOME may have moved, so check")
#[cold]
#[inline(never)]
fn missing_tree(home: &RHome, boot: Boot) -> Option<String> {
    match home {
        RHome::Given(_) => None,
        RHome::MissingDefault(p) => Some(format!(
            "R_HOME ('{}') not found: no installed tree (<prefix>/lib/robigo) has library/base/R/base, \
             and the checkout's is not made ({})",
            p.display(),
            if boot == Boot::Rdb {
                // (a path the shell reads back as one word; BIN for one that is
                // not text)
                let exe = robigo_inputs::current_exe()
                    .ok()
                    .and_then(|e| e.to_str().map(shell_word))
                    .unwrap_or_else(|| "BIN".into());
                format!("scripts/rt-home-db.sh --robigo-rt {exe}")
            } else {
                "scripts/rt-home.sh".to_string()
            }
        )),
    }
}

/// `s` as one word for a POSIX shell: as it is when every byte is one the
/// shell leaves alone, else single-quoted (a `'` as `'\''`).
#[cold]
#[inline(never)]
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+,:@%=".contains(&b));
    if plain { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Whether `b` is one of R_common_command_line's options that robigo reads
/// (those it processes wherever they stand), or `--default-packages=`, which
/// the R script reads before the front end runs.
// R: CommandLineArgs.c:R_common_command_line; unix/R.sh.in
fn common_option(b: &[u8]) -> bool {
    matches!(
        b,
        b"--quiet"
            | b"--silent"
            | b"-q"
            | b"--no-echo"
            | b"--slave"
            | b"-s"
            | b"--save"
            | b"--no-save"
            | b"--vanilla"
            | b"--no-environ"
            | b"--no-site-file"
            | b"--no-init-file"
            | b"--no-restore"
            | b"--no-restore-data"
            | b"--no-restore-history"
            | b"--restore"
            | b"--verbose"
            | b"--args"
            | b"--encoding"
            | b"--min-nsize"
            | b"--min-vsize"
            | b"--max-ppsize"
            | b"--max-connections"
    ) || b.starts_with(b"--default-packages=")
        || b.starts_with(b"--encoding=")
        || b.starts_with(b"--min-nsize=")
        || b.starts_with(b"--min-vsize=")
        || b.starts_with(b"--max-ppsize=")
        || b.starts_with(b"--max-connections=")
}

/// Build the `commandArgs()` vector for R or Rscript mode.
// R: unix/Rscript.c:main, CommandLineArgs.c:R_set_command_line_arguments
fn build_command_args(argv0: &std::ffi::OsStr, raw: &[std::ffi::OsString], r_mode: bool) -> Vec<Vec<u8>> {
    let mut out = vec![os_bytes(argv0).to_vec()];
    if !r_mode {
        out.push(b"--no-echo".to_vec());
        out.push(b"--no-restore".to_vec());
        let mut e_mode = false;
        let mut i0: isize = -1;
        let mut k = 0usize;
        while k < raw.len() {
            let b = os_bytes(raw[k].as_os_str());
            if b == b"-e" {
                e_mode = true;
                out.push(b"-e".to_vec());
                if let Some(e) = raw.get(k + 1) {
                    out.push(os_bytes(e.as_os_str()).to_vec());
                }
                i0 = k as isize + 1;
                k += 2;
                continue;
            }
            if e_mode {
                break;
            }
            if !b.starts_with(b"--") {
                break;
            }
            if b == b"--verbose" || b.starts_with(b"--default-packages=") {
                i0 = k as isize;
                k += 1;
                continue;
            }
            out.push(b.to_vec());
            i0 = k as isize;
            k += 1;
        }
        if !e_mode && i0 + 1 < raw.len() as isize {
            let mut f = b"--file=".to_vec();
            f.extend_from_slice(os_bytes(raw[(i0 + 1) as usize].as_os_str()));
            out.push(f);
        }
        let user = (if e_mode { i0 + 1 } else { i0 + 2 }) as usize;
        if user < raw.len() {
            out.push(b"--args".to_vec());
            out.extend(raw[user..].iter().map(|a| os_bytes(a.as_os_str()).to_vec()));
        }
    } else {
        // R: scripts/R.sh.in escapes spaces as `~+~` in `-f`/`--file=`, and
        // spaces/newlines/tabs as `~+~`/`~n~`/`~t~` in `-e`, before `--args`.
        let esc_spaces = |b: &[u8]| -> Vec<u8> {
            let mut v = Vec::with_capacity(b.len());
            for &c in b {
                if c == b' ' {
                    v.extend_from_slice(b"~+~");
                } else {
                    v.push(c);
                }
            }
            v
        };
        let esc_expr = |b: &[u8]| -> Vec<u8> {
            let mut v = Vec::with_capacity(b.len());
            for &c in b {
                match c {
                    b' ' => v.extend_from_slice(b"~+~"),
                    b'\n' => v.extend_from_slice(b"~n~"),
                    b'\t' => v.extend_from_slice(b"~t~"),
                    _ => v.push(c),
                }
            }
            v
        };
        let mut k = 0usize;
        while k < raw.len() {
            let b = os_bytes(raw[k].as_os_str());
            if b == b"--args" {
                out.extend(raw[k..].iter().map(|a| os_bytes(a.as_os_str()).to_vec()));
                break;
            }
            if b == b"-e"
                && let Some(e) = raw.get(k + 1)
            {
                out.push(b.to_vec());
                out.push(esc_expr(os_bytes(e.as_os_str())));
                k += 2;
                continue;
            }
            if b == b"-f"
                && let Some(f) = raw.get(k + 1)
            {
                out.push(b.to_vec());
                out.push(esc_spaces(os_bytes(f.as_os_str())));
                k += 2;
                continue;
            }
            if let Some(rest) = b.strip_prefix(b"--file=") {
                let mut v = b"--file=".to_vec();
                v.extend_from_slice(&esc_spaces(rest));
                out.push(v);
                k += 1;
                continue;
            }
            out.push(b.to_vec());
            k += 1;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run(
    bin_name: &str,
    build_id: &str,
    argv0: std::ffi::OsString,
    args: Vec<std::ffi::OsString>,
    numeric: Option<&[u8]>,
    home: &RHome,
    front: FrontEnd,
    inputs: robigo_inputs::StartInputs,
    start_image_mode: crate::start_image::Mode,
) -> i32 {
    let r_front = front == FrontEnd::R;
    let rscript_front = front == FrontEnd::Rscript;
    let raw_args = args.clone();
    // Rf_initialize_R's system Renviron, before the options are read
    // (not read from a tree that is not there: the start stops at the
    // check below, after the options as R's script checks R_HOME after its
    // argument loop, with that error alone)
    if home.is_made() {
        // SAFETY: before the isolate, before any other thread exists.
        #[allow(unsafe_code)]
        unsafe {
            crate::renviron::process_system_renviron(home.path())
        };
    }
    // Rscript's options: R's start-up options, then FILE or -e EXPR, then
    // the script's arguments. Or R's: start-up options with -f FILE among
    // them, then --args.
    let mut exprs: Vec<Vec<u8>> = Vec::new();
    let mut file = None;
    // -f FILE or --file=FILE: None for stdin (`-f -`)
    let mut r_file: Option<Option<std::ffi::OsString>> = None;
    // R_Quiet and R_NoEcho (R_common_command_line), and the explicit save
    // action (`--save`, `--no-save`, `--vanilla`, `--no-echo`)
    let (mut quiet, mut no_echo) = (false, false);
    let mut save_action: Option<robigo_rt::repl::SaveAction> = None;
    // --verbose before the script: R's R_Verbose, or Rscript's own
    let mut verbose = false;
    // --interactive (force_interactive) and --no-readline (clears UsingReadline)
    let mut force_interactive = false;
    let mut no_readline = false;
    enum DapMode {
        Stdio,
        Tcp(String),
    }
    let mut dap_mode: Option<DapMode> = None;
    // R_common_command_line's NoRenviron, LoadSiteFile, LoadInitFile and
    // RestoreAction (--vanilla is all four, with --no-save)
    let mut st = Startup { environ: true, site_file: true, init_file: true, restore: true };
    // the restore action as the options leave it, in their order (None:
    // the mode's, R's restore or Rscript's --no-restore, which Rscript puts
    // before the user's options)
    let mut restore: Option<bool> = None;
    let mut restore_history: Option<bool> = None;
    // after --interactive only R_common_command_line's options count: the
    // unix front end's own loop stops there (`-f`, `--file=`, `-e` and a
    // FILE after it are not seen, and R reads stdin)
    // R: unix/system.c:Rf_initialize_R ("--interactive": force_interactive, break)
    let mut after_interactive = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let b = a.as_encoded_bytes();
        if after_interactive && !common_option(b) {
            continue;
        }
        // Rscript's e_mode (PR#18102): once `-e` has been seen (in Rscript or
        // robigo mode, without a prior `-f`/`--file=`), only additional `-e`
        // options are parsed; the first non-`-e` argument and everything after
        // it belong to the script (`commandArgs(TRUE)`).
        // R: unix/Rscript.c:main
        if !r_front && r_file.is_none() && !exprs.is_empty() && b != b"-e" {
            break;
        }
        match b {
            b"-e" => match it.next() {
                Some(e) => exprs.push(e.as_encoded_bytes().to_vec()),
                None => {
                    eprintln!("-e not followed by an expression");
                    return 2;
                }
            },
            // the R front end's `-f FILE` is `--file=FILE` for a FILE that
            // does not start with "-" (R: unix/R.sh.in)
            b"-f" => match it.next() {
                Some(f) if !f.is_empty() && !f.as_encoded_bytes().starts_with(b"-") => r_file = Some(Some(f)),
                _ => {
                    eprintln!("ERROR: option '-f' requires a filename argument");
                    return 1;
                }
            },
            // R: unix/system.c:Rf_initialize_R, R_INIT_TREAT_F (`-`: stdin)
            _ if b.starts_with(b"--file=") => {
                let f = os_from_bytes(&b[b"--file=".len()..]).into_owned();
                r_file = Some((f != "-").then_some(f));
            }
            b"--help" | b"-h" => {
                print!("{}", usage(bin_name, front));
                return 0;
            }
            // R: CommandLineArgs.c:R_common_command_line
            b"--quiet" | b"--silent" | b"-q" => quiet = true,
            b"--no-echo" | b"--slave" | b"-s" => {
                (quiet, no_echo) = (true, true);
                save_action = Some(robigo_rt::repl::SaveAction::NoSave);
            }
            b"--save" => save_action = Some(robigo_rt::repl::SaveAction::Save),
            // start-up options
            b"--vanilla" => {
                save_action = Some(robigo_rt::repl::SaveAction::NoSave);
                st = Startup { environ: false, site_file: false, init_file: false, restore: false };
                restore = Some(false);
                restore_history = Some(false);
            }
            b"--no-save" => save_action = Some(robigo_rt::repl::SaveAction::NoSave),
            b"--no-environ" => st.environ = false,
            b"--no-site-file" => st.site_file = false,
            b"--no-init-file" => st.init_file = false,
            b"--no-restore" => {
                restore = Some(false);
                restore_history = Some(false);
            }
            b"--no-restore-data" => restore = Some(false),
            b"--no-restore-history" => restore_history = Some(false),
            b"--restore" => {
                restore = Some(true);
                restore_history = Some(true);
            }
            // refused below, by mode
            b"--verbose" => verbose = true,
            b"--interactive" => (force_interactive, after_interactive) = (true, true),
            b"--no-readline" => no_readline = true,
            b"--dap" => {
                dap_mode = Some(DapMode::Stdio);
                save_action.get_or_insert(robigo_rt::repl::SaveAction::NoSave);
                no_echo = true;
                quiet = true;
            }
            _ if b.starts_with(b"--dap=") => {
                let addr = String::from_utf8_lossy(&b[b"--dap=".len()..]).into_owned();
                dap_mode = Some(DapMode::Tcp(addr));
                save_action.get_or_insert(robigo_rt::repl::SaveAction::NoSave);
                no_echo = true;
                quiet = true;
            }
            _ if b.starts_with(b"--default-packages=") => {}
            // Known R_common_command_line options listed in R --help that robigo
            // does not implement yet: fail explicitly rather than warning as unknown.
            _ if matches!(
                b,
                b"--encoding" | b"--min-nsize" | b"--min-vsize" | b"--max-ppsize" | b"--max-connections"
            ) || b.starts_with(b"--encoding=")
                || b.starts_with(b"--min-nsize=")
                || b.starts_with(b"--min-vsize=")
                || b.starts_with(b"--max-ppsize=")
                || b.starts_with(b"--max-connections=") =>
            {
                return refuse_unimplemented_option(bin_name, &a);
            }
            // R: the rest are commandArgs()'s, whatever the mode (an
            // Rscript's FILE ends the options before it)
            b"--args" => break,
            _ if (r_front || r_file.is_some() || (rscript_front && exprs.is_empty() && file.is_none()))
                && b.starts_with(b"-") =>
            {
                // R: CommandLineArgs.c:R_common_command_line, by R_ShowMessage
                // (Rscript forwards options before `-e`/FILE to R; options after
                // `-e` belong to `commandArgs(TRUE)` without a warning.)
                println!("WARNING: unknown option '{}'\n", a.to_string_lossy());
            }
            _ if b.starts_with(b"-") && exprs.is_empty() && file.is_none() => {
                eprintln!("{bin_name}: unknown option '{}'", a.to_string_lossy());
                return 2;
            }
            _ if r_file.is_some() || r_front => {
                // R: unix/system.c:Rf_initialize_R, by R_ShowMessage (to
                // stdout this early)
                println!("ARGUMENT '{}' __ignored__\n", a.to_string_lossy());
            }
            _ => {
                if exprs.is_empty() && file.is_none() {
                    file = Some(a);
                }
                // the rest are the script's arguments
                break;
            }
        }
    }
    // R with neither a file nor -e: stdin is the console. R_Interactive is
    // TRUE but for -f, --file and -e, then `R_Interactive && (force_interactive
    // || R_isatty(0))`: `R --vanilla --no-echo < script`, as GNU R's own build
    // runs R_EXE, is not interactive; a terminal, or --interactive, is (the
    // console without readline, as `--no-readline`)
    // R: unix/system.c:Rf_initialize_R
    let mut interactive = false;
    if exprs.is_empty() && file.is_none() && r_file.is_none() {
        interactive = dap_mode.is_none() && (force_interactive || robigo_inputs::is_terminal(0));
        r_file = Some(None);
    }
    // R (invoked as `R` / `--r-front`, or `-f`, `--file`, stdin), not Rscript
    // (a positional FILE or `-e`, with `--no-echo`)
    let r_mode = r_front || r_file.is_some();
    // Rscript runs R with --no-echo; R -f echoes unless told not to
    let echo = r_mode && !no_echo;
    let mut stdin = false;
    if let Some(f) = r_file {
        if !exprs.is_empty() {
            // R: unix/system.c:Rf_initialize_R, R_Suicide (to stdout this
            // early)
            println!("Fatal error: cannot use -e with -f or --file");
            return 2;
        }
        stdin = f.is_none();
        file = f;
    }
    // R's --verbose is R_Verbose (R_common_command_line): options(verbose)
    // TRUE, and the start's, the console's and the collector's reports.
    // Rscript's is its own (it prints the R command it runs, and R starts
    // without it). robigo has neither.
    // R: CommandLineArgs.c:R_common_command_line; unix/Rscript.c:main
    if verbose {
        let what = if r_mode { "R_Verbose" } else { "Rscript's report of the R command it runs" };
        eprintln!("{bin_name}: --verbose ({what}) is not implemented yet");
        return 2;
    }
    // Rscript runs R with --no-restore before the user's options (a FILE or
    // -e); R restores unless told not to
    st.restore = restore.unwrap_or(r_mode);
    // Rf_initialize_R's site and user Renviron, after the options and
    // before any input is read, unless --no-environ
    if st.environ {
        // SAFETY: as for the system Renviron above.
        #[allow(unsafe_code)]
        unsafe {
            crate::renviron::process_site_renviron(home.path());
            crate::renviron::process_user_renviron();
        }
    }
    if let Err(m) = select_numeric_policy(numeric) {
        eprintln!("{bin_name}: {m}");
        return 2;
    }
    if let Err(m) = robigo_rtcore::configure_kernels_from_env() {
        eprintln!("{bin_name}: {m}");
        return 2;
    }
    // a forwarded option (taken as `numeric`) is this session's alone, and
    // an Renviron's is none
    // SAFETY: as for the Renviron files above.
    #[allow(unsafe_code)]
    unsafe {
        robigo_inputs::remove_var(NUMERIC_OPTION_VAR)
    };
    enum ScriptInput {
        Bytes(Vec<u8>),
        File(std::fs::File),
        Stdin,
    }
    let script_input = if !exprs.is_empty() {
        // R -e: the expressions, one per line
        let mut s = Vec::new();
        for e in exprs {
            s.extend_from_slice(&e);
            s.push(b'\n');
        }
        ScriptInput::Bytes(s)
    } else if stdin {
        // non-interactive R needs the save action named, which a FILE
        // implies (`if (ifp && ...) SaveAction = SA_NOSAVE`) and stdin does
        // not: checked before anything is read (an open pipe does not hold
        // it up)
        // R: unix/system.c:Rf_initialize_R, R_Suicide
        if !interactive
            && !matches!(save_action, Some(robigo_rt::repl::SaveAction::Save | robigo_rt::repl::SaveAction::NoSave))
        {
            eprintln!("Fatal error: you must specify '--save', '--no-save' or '--vanilla'");
            return 2;
        }
        // the console input is stdin, read as the session goes (below)
        ScriptInput::Stdin
    } else {
        // (a start with neither -e nor a FILE reads stdin: the console
        // branch above made it `stdin`). Open the file here (matching GNU R's
        // Rf_initialize_R) and stream it once the session begins (#1087).
        let f = file.expect("robigo: a start with no -e and no FILE is the console's");
        // (the script is read after the start's boundary, and its open
        // decides only whether the start runs: no input of the start)
        #[allow(clippy::disallowed_methods)] // inputs: the script, read after the start's last boundary
        let opened = std::fs::File::open(&f);
        match opened {
            Ok(file) => ScriptInput::File(file),
            Err(e) => {
                // R: unix/system.c:Rf_initialize_R, R_INIT_TREAT_F's
                // R_Suicide (to stdout this early)
                println!("Fatal error: cannot open file '{}': {}", f.to_string_lossy(), io_reason(&e));
                return 2;
            }
        }
    };
    // R_Quiet: --quiet, or --no-echo (which Rscript passes)
    let r_quiet = quiet || !r_mode;
    // GNU R's start (crate::boot::begin: base from R_HOME's
    // library/base/R/base, the source tree's, ROBIGO_RT_BOOT=stage0, or
    // baseloader.R's ..lazyLoad from base.rdb, ROBIGO_RT_BOOT=rdb; the
    // profiles; the JIT's start; the boot boundary), from a tree that is
    // there
    if let Some(e) = missing_tree(home, boot()) {
        eprintln!("{bin_name}: {e}");
        return 2;
    }
    // what the front end settled, which the start's R code sees (its
    // command line's options, the boot, the tree, the build): the start's
    // inputs from the front end (robigo-inputs), and where a start image
    // would be looked for (ROBIGO_START_INPUTS_COMPARE compares there)
    let command_args = build_command_args(&argv0, &raw_args, r_mode);
    let given = {
        let b = |v: bool| if v { b"1".to_vec() } else { b"0".to_vec() };
        let mut given: Vec<(String, Vec<u8>)> = vec![
            ("build".into(), format!("{} {}", build_id, env!("CARGO_PKG_VERSION")).into_bytes()),
            (
                "front".into(),
                match front {
                    FrontEnd::Robigo => b"robigo".to_vec(),
                    FrontEnd::R => b"R".to_vec(),
                    FrontEnd::Rscript => b"Rscript".to_vec(),
                },
            ),
            ("boot".into(), if boot() == Boot::Rdb { b"rdb".to_vec() } else { b"stage0".to_vec() }),
            ("R_HOME".into(), os_bytes(home.path().as_os_str()).to_vec()),
            ("opt.environ".into(), b(st.environ)),
            ("opt.site-file".into(), b(st.site_file)),
            ("opt.init-file".into(), b(st.init_file)),
            ("opt.restore".into(), b(st.restore)),
            ("opt.quiet".into(), b(r_quiet)),
            ("opt.echo".into(), b(echo)),
            ("opt.interactive".into(), b(interactive)),
            ("opt.r-mode".into(), b(r_mode)),
        ];
        for (k, v) in &given {
            robigo_inputs::given(k, v);
        }
        // the whole command line is an input only where `commandArgs()`
        // reads it before a boundary (that read records it), so another
        // `-e` or script still compares equal.
        // Note: opt-in `ROBIGO_START_INPUTS` record files and
        // `ROBIGO_START_INPUTS_COMPARE` reports store/print verbatim `argv`
        // (including `-e` script text) and read environment values; keep
        // records private if credentials are passed via argv or the env.
        given.push(("argv".into(), command_args.join(&0u8)));
        inputs.compare_if_asked(&given);
        given
    };
    let start_image = if start_image_mode != crate::start_image::Mode::Off {
        crate::start_image::build_config(start_image_mode, build_id, &inputs, given)
    } else {
        None
    };
    let session_cfg = robigo_session::SessionBuilder::new(home.path())
        .no_echo(!echo)
        .quiet(r_quiet)
        .interactive(interactive)
        .command_args(command_args)
        .sigint(true)
        .site_file(st.site_file)
        .init_file(st.init_file)
        .restore(st.restore)
        .process_runtime(true)
        .inputs(inputs)
        .build();
    // ROBIGO_NATIVE_TRACE's crash handlers, before R starts (the binary's
    // alone: an embedding application's signal handlers are its own)
    // SAFETY: the main thread, which runs R, before any other thread exists
    // (run_main's contract).
    #[allow(unsafe_code)]
    unsafe {
        crate::native_trace::init()
    };
    // SAFETY: EnvWrites::assume's contract holds for this binary. It runs
    // this one isolate, on the main thread, and starts no threads of its
    // own (the rt crates spawn none), so every write happens on that
    // thread, and so do its own C readers of the environment outside clib,
    // which are therefore sequential with the writes: RC_fopen's `fopen`
    // with a `ccs=` mode reads GCONV_PATH (rtapi sysutils.rs); `dlerror`
    // reads LANGUAGE through gettext, and `dlopen`, `dlclose` and `dlsym`
    // run a library's constructors, destructors and IFUNC resolvers (rtapi
    // rdynload.rs). On a glibc older than 2.41 it also assumes, as the
    // contract asks, that no thread started by loaded native code reads the
    // environment while this isolate may write: GNU R's rule that R's API
    // belongs to the one R thread does not cover such threads, so this is
    // an assumption about the packages it loads, not a consequence. The
    // process's SIGINT disposition is R's.
    #[allow(unsafe_code)]
    let begun = match unsafe { crate::boot::begin_session(session_cfg, start_image) } {
        Ok(b) => b,
        // R_Suicide's R_CleanUp(SA_SUICIDE, 2, 0)
        Err(robigo_session::StartError::TempDir(m)) => {
            eprintln!("Fatal error: {m}");
            std::process::exit(2);
        }
        Err(e @ robigo_session::StartError::Stage0(_)) => {
            robigo_rt::report_translation_cache();
            eprintln!("{bin_name}: {e}");
            return 2;
        }
        Err(e) => {
            eprintln!("{bin_name}: {e}");
            return 2;
        }
    };
    // R: unix/system.c:Rf_initialize_R (`if (ifp && Rp->SaveAction != SA_SAVE) Rp->SaveAction = SA_NOSAVE;`)
    let session_save = if !stdin {
        if save_action == Some(robigo_rt::repl::SaveAction::Save) {
            robigo_rt::repl::SaveAction::Save
        } else {
            robigo_rt::repl::SaveAction::NoSave
        }
    } else {
        save_action.unwrap_or(robigo_rt::repl::SaveAction::Ask)
    };
    let mut iso = begun.iso;
    let cx = iso.cx();
    robigo_rt::frame_profile::enable_from_env(cx);
    robigo_rt::repl::set_save_action(cx, session_save);
    robigo_rt::history::set_using_readline(cx, !no_readline);
    if restore_history.unwrap_or(r_mode) {
        robigo_rt::history::restore_startup_history(cx);
    }
    match begun.started {
        crate::boot::Started::Ready => {}
        crate::boot::Started::Halt => {
            robigo_rt::report_translation_cache();
            halt(cx);
        }
        crate::boot::Started::Suicide => {
            robigo_rt::report_translation_cache();
            suicide(cx);
        }
    }
    if let Some(mode) = dap_mode {
        match mode {
            DapMode::Stdio => robigo_rt::dap::attach_stdio(cx),
            DapMode::Tcp(addr) => {
                if let Err(e) = robigo_rt::dap::attach_tcp(cx, &addr) {
                    eprintln!("{bin_name}: --dap={addr}: {e}");
                    return 2;
                }
            }
        }
        let launch_prog = match robigo_rt::dap::handshake(cx) {
            Ok(p) => p,
            Err(e) => {
                cx.resolve_exit(e, None);
                robigo_rt::dap::finish_session(cx, 1);
                return 1;
            }
        };
        if robigo_rt::dap::is_terminated(cx) {
            robigo_rt::dap::finish_session(cx, 0);
            return 0;
        }
        let ok = if let Some(prog) = launch_prog {
            let escaped = prog.replace('\\', "\\\\").replace('"', "\\\"");
            let code = format!("source(\"{escaped}\", keep.source = TRUE)\n");
            run_session(cx, &mut robigo_rt::repl::Input::Bytes(code.as_bytes()))
        } else {
            match script_input {
                ScriptInput::Bytes(src) => run_session(cx, &mut robigo_rt::repl::Input::Bytes(&src)),
                ScriptInput::File(file) => run_session(cx, &mut robigo_rt::repl::Input::File(Some(file))),
                ScriptInput::Stdin => true,
            }
        };
        let exit_code = if ok { 0 } else { 1 };
        robigo_rt::dap::finish_session(cx, exit_code);
        return exit_code;
    }
    // end_Rmainloop's R_CleanUp(SA_DEFAULT, 0, 1) runs .Last; after an
    // error, check_session_exit's R_CleanUp(SA_NOSAVE, 1, 0) does not
    // (end_Rmainloop's newline unless R_NoEcho, then .Last: run_session)
    let mut ok = match script_input {
        ScriptInput::Stdin => run_session(cx, &mut robigo_rt::repl::Input::Stdin(robigo_rt::repl::StdinBuf::new())),
        ScriptInput::Bytes(src) => run_session(cx, &mut robigo_rt::repl::Input::Bytes(&src)),
        ScriptInput::File(file) => run_session(cx, &mut robigo_rt::repl::Input::File(Some(file))),
    };
    // the translation cache's writer (scripts/rt-home-db.sh): every closure
    // of base's and the compiler's databases translated, then the files
    if ok && robigo_rt::writing_translation_cache() {
        ok = robigo_rt::compile::translate_for_cache(cx).is_ok() && robigo_rt::write_translation_cache(cx);
    }
    // its verify pass: every closure's cached translation compared with a
    // fresh one (each hit verified); any difference fails the run
    if ok && robigo_rt::verifying_translation_cache() {
        // (a writer's own run never reads the cache, so its verify pass
        // would find every body already translated by the write pass and
        // compare nothing: the combination is refused, not faked)
        if robigo_rt::writing_translation_cache() {
            cx.reprintf(
                b"robigo: ROBIGO_TRANSLATION_CACHE_WRITE and ROBIGO_TRANSLATION_CACHE=verify together verify nothing: \
                  write the cache, then verify it in a run of its own\n",
            );
            ok = false;
        } else {
            ok = robigo_rt::compile::translate_for_cache(cx).is_ok() && robigo_rt::translation_cache_mismatches() == 0;
        }
    }
    // (the translation cache's counts, under ROBIGO_TRANSLATION_CACHE_STATS:
    // before the exits below, which do not return)
    robigo_rt::report_translation_cache();
    if !ok {
        if !cx.is_healthy() {
            // Isolate was poisoned by an unrecoverable panic (`#1276`): drop
            // cleanly without touching the R heap, finalizers, or `.Last`.
            drop(iso);
            return 1;
        }
        // R: main.c:check_session_exit
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        halt(cx);
    }
    // end_Rmainloop's R_CleanUp(SA_DEFAULT, 0, 1): save-ask, .Last, and
    // workspace saving already ran in run_session's interactive recovery loop;
    // finish with exit finalizers, devices, tempdir, deferred warnings, and exit(0).
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::NoSave, 0, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: SA_NOSAVE saves nothing"),
    }
}

/// `strerror` for the usual cases, as GNU R prints it.
#[cold]
#[inline(never)]
fn io_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory".into(),
        std::io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => e.to_string(),
    }
}

// The checkout this crate is built from (.cargo/config.toml): cargo then
// rebuilds the crate when another worktree built it last in a shared
// target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// check_session_exit's `R_CleanUp(SA_NOSAVE, 1, 0)`, its "Execution
/// halted" written: the exit finalizers, the warnings, status 1.
// R: main.c:check_session_exit
#[cold]
#[inline(never)]
fn halt(cx: &mut robigo_rtcore::Cx) -> ! {
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::NoSave, 1, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: SA_NOSAVE saves nothing"),
    }
}

/// R_Suicide's `R_CleanUp(SA_SUICIDE, 2, 0)`, its message written: the exit
/// finalizers, no warnings, status 2.
// R: unix/sys-std.c:Rstd_Suicide
#[cold]
#[inline(never)]
fn suicide(cx: &mut robigo_rtcore::Cx) -> ! {
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::Suicide, 2, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: SA_SUICIDE saves nothing"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<std::ffi::OsString> {
        v.iter().map(std::ffi::OsString::from).collect()
    }

    /// An R_HOME with `etc/sub` (a sub-architecture) and nothing else, of
    /// its own (the tests run in parallel), removed when dropped.
    struct ArchHome(std::path::PathBuf);

    impl std::ops::Deref for ArchHome {
        type Target = std::path::Path;
        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for ArchHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn arch_home() -> ArchHome {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let h = std::env::temp_dir().join(format!("robigo-r-sh-{}-{n}", std::process::id()));
        std::fs::create_dir_all(h.join("etc/sub")).unwrap();
        ArchHome(h)
    }

    fn sh(v: &[&str], f: FrontEnd) -> RShArgs {
        r_sh_args(&os(v), f, &arch_home()).then
    }

    fn err(m: &str) -> RShArgs {
        RShArgs::Error(m.into())
    }

    #[test]
    fn the_front_end_scripts_loop_finds_rhome_and_cmd_where_r_sh_does() {
        let cmd = |v: &[&str], f| match sh(v, f) {
            RShArgs::Cmd(i) => Some(i),
            _ => None,
        };
        assert_eq!(cmd(&["CMD", "INSTALL", "x"], FrontEnd::R), Some(0));
        assert_eq!(cmd(&["--vanilla", "CMD", "config", "CC"], FrontEnd::R), Some(1));
        assert_eq!(cmd(&["--vanilla", "CMD", "config"], FrontEnd::Robigo), Some(1));
        // an option's argument is not CMD; after --args nothing is the script's
        assert_eq!(cmd(&["-e", "CMD", "--args", "CMD"], FrontEnd::R), None);
        assert_eq!(cmd(&["--args", "CMD"], FrontEnd::R), None);
        assert_eq!(sh(&["--quiet", "RHOME"], FrontEnd::R), RShArgs::Home);
        assert_eq!(sh(&["--print-home"], FrontEnd::R), RShArgs::Home);
        // robigo's own front end runs a script named RHOME, and gives what
        // follows its FILE or -e to the script
        assert_eq!(sh(&["RHOME"], FrontEnd::Robigo), RShArgs::Session(os(&["RHOME"])));
        assert_eq!(cmd(&["x.R", "CMD"], FrontEnd::Robigo), None);
        assert_eq!(cmd(&["-e", "1", "CMD"], FrontEnd::Robigo), None);
        // `*) args="${args} ${1}" ;;` does not end the loop (R.sh.in:244-245)
        assert_eq!(cmd(&["x.R", "CMD"], FrontEnd::R), Some(1));
        assert_eq!(sh(&["-f", "x.R"], FrontEnd::R), RShArgs::Session(os(&["-f", "x.R"])));
        // `while test -n "${1}"` (R.sh.in:136): an empty word ends the loop
        assert_eq!(sh(&["", "CMD"], FrontEnd::R), RShArgs::Session(os(&["", "CMD"])));
    }

    /// `-g|--gui`, `-d|--debugger`, `--arch`, `-e` and `-f` take the next
    /// word if `echo ${2} | sed 's/^-.*//'` leaves something, else `error`
    /// (R.sh.in:145-153, 158-164, 173-179, 193-203, 204-211).
    #[test]
    fn the_front_end_scripts_options_refuse_a_missing_value() {
        for f in [FrontEnd::R, FrontEnd::Robigo] {
            for o in ["-g", "--gui", "-d", "--debugger", "--arch"] {
                let e = err(&format!("option '{o}' requires an argument"));
                assert_eq!(sh(&[o], f), e);
                assert_eq!(sh(&[o, "--vanilla", "CMD", "config", "CC"], f), e);
                assert_eq!(sh(&[o, "", "CMD"], f), e);
                // echo drops the blanks of an unquoted ${2}
                assert_eq!(sh(&[o, " -x"], f), e);
            }
            // the value is skipped, the options after it count
            let r = r_sh_args(&os(&["-d", "gdb", "--vanilla", "CMD", "config", "CC"]), f, &arch_home());
            assert_eq!(r.then, RShArgs::Cmd(3));
            assert!(r.env.contains(&("R_PROFILE_USER", "".into())));
            assert_eq!(sh(&["-g", "Tk", "CMD"], f), RShArgs::Cmd(2));
            // `-d CMD` consumes CMD as the debugger name, not as R CMD
            let r = r_sh_args(&os(&["-d", "CMD"]), f, &arch_home());
            assert_eq!(r.then, RShArgs::Session(os(&[])));
            assert_eq!(r.debugger, Some("-d"));
            // a value is a word that does not start with "-", blanks and all
            let r = r_sh_args(&os(&["-g", "a -b"]), f, &arch_home());
            assert_eq!(r.then, RShArgs::Session(os(&[])));
            assert_eq!(r.gui, Some("a -b".into()));
            // `R -d --help` reports -d's missing argument instead of printing usage
            assert_eq!(sh(&["-d", "--help"], f), err("option '-d' requires an argument"));
            assert_eq!(sh(&["-g", "--help"], f), err("option '-g' requires an argument"));
            assert_eq!(sh(&["-d", "gdb", "--help"], f), RShArgs::Help);
            assert_eq!(sh(&["--help"], f), RShArgs::Help);
            // `--debugger-args` space form consumes its argument so `-q` does not leak
            let r = r_sh_args(&os(&["--debugger-args", "-q", "-e", "1"]), f, &arch_home());
            assert_eq!(r.debugger, Some("--debugger-args"));
            assert_eq!(r.then, RShArgs::Session(os(&["-e", "1"])));
            // value-taking binary options do not cut off `-h` or `--version` scanning
            assert_eq!(sh(&["--encoding", "latin1", "-h"], f), RShArgs::Help);
            let mv = os(&["--min-vsize", "4M", "--version"]);
            assert_eq!(opts_end_index(&mv), 3);
            assert!(has_top_level_flag(&mv, 3, |b| b == b"--version"));
            // words consumed as values of space-form binary options are never
            // matched as top-level `--version` / `-h` / `--help` flags
            for swallowed in [&["--encoding", "--version"][..], &["--min-vsize", "--version"][..]] {
                let a = os(swallowed);
                let end = opts_end_index(&a);
                assert!(!has_top_level_flag(&a, end, |b| b == b"--version"));
            }
            for swallowed in [&["--encoding", "-h"][..], &["--max-connections", "--help"][..]] {
                let a = os(swallowed);
                let end = opts_end_index(&a);
                assert!(!has_top_level_flag(&a, end, |b| matches!(b, b"-h" | b"--help")));
            }
        }
        // the R front end's -e and -f (robigo's are `run`'s)
        for v in [&["-e"][..], &["-e", ""], &["-e", "-1"], &["-e", " -1", "CMD"]] {
            assert_eq!(sh(v, FrontEnd::R), err("option '-e' requires a non-empty argument"));
            assert_eq!(sh(v, FrontEnd::Robigo), RShArgs::Session(os(v)));
        }
        for v in [&["-f"][..], &["-f", "--vanilla", "CMD"]] {
            assert_eq!(sh(v, FrontEnd::R), err("option '-f' requires a filename argument"));
            assert_eq!(sh(v, FrontEnd::Robigo), RShArgs::Session(os(v)));
        }
        assert_eq!(sh(&["-e", "1", "-f", "x"], FrontEnd::R), RShArgs::Session(os(&["-e", "1", "-f", "x"])));
        // the loop's order: an error before CMD, none after it
        assert_eq!(sh(&["CMD", "-d"], FrontEnd::R), RShArgs::Cmd(0));
    }

    /// `--arch NAME` and `--arch=NAME`: `R_ARCH="/NAME"`, refused unless
    /// `test -d ${R_HOME}/etc${R_ARCH}`, the message quoting NAME
    /// (`${1}` after the `shift`; `${r_arch}`) (R.sh.in:173-192); R gets
    /// neither (no `args=`), and R_ARCH is exported (R.sh.in:142, 253).
    #[test]
    fn the_front_end_scripts_arch_is_checked_in_the_loop() {
        let h = arch_home();
        for f in [FrontEnd::R, FrontEnd::Robigo] {
            let not = |n: &str| err(&format!("sub-architecture '{n}' is not installed"));
            assert_eq!(sh(&["--arch", "foo", "-e", "1"], f), not("foo"));
            assert_eq!(sh(&["--arch=foo", "-e", "1"], f), not("foo"));
            assert_eq!(sh(&["--arch", "foo", "CMD", "config"], f), not("foo"));
            // concatenated: R_HOME/etc//tmp is not /tmp
            assert_eq!(sh(&["--arch=/tmp"], f), not("/tmp"));
            assert_eq!(sh(&["--arch", "../etc/nope"], f), not("../etc/nope"));
            let r = r_sh_args(&os(&["--arch", "sub", "--vanilla", "-e", "1"]), f, &h);
            assert_eq!(r.then, RShArgs::Session(os(&["--vanilla", "-e", "1"])));
            assert_eq!(r.env[0], ("R_ARCH", "/sub".into()));
            let r = r_sh_args(&os(&["--arch=sub", "CMD", "config"]), f, &h);
            assert_eq!((r.then, r.env), (RShArgs::Cmd(1), vec![("R_ARCH", "/sub".into())]));
            // `--arch=`: R_ARCH="/", and R_HOME/etc/ is there
            assert_eq!(r_sh_args(&os(&["--arch="]), f, &h).env, vec![("R_ARCH", "/".into())]);
        }
        // after robigo's FILE, the script's own arguments
        assert_eq!(sh(&["x.R", "--arch", "foo"], FrontEnd::Robigo), RShArgs::Session(os(&["x.R", "--arch", "foo"])));
    }

    #[test]
    fn the_make_tools_refuse_an_r_home_with_spaces() {
        fn tool(t: &str) -> Option<&std::ffi::OsStr> {
            Some(std::ffi::OsStr::new(t))
        }
        let spaced = std::path::Path::new("/opt/my R/lib/robigo");
        let plain = std::path::Path::new("/opt/robigo/lib/robigo");
        for t in MAKE_TOOLS {
            assert_eq!(
                needs_make_without_spaces(tool(t), spaced).as_deref(),
                Some(
                    format!(
                        "R_HOME '/opt/my R/lib/robigo' contains spaces; 'R CMD {t}' and installing packages need a prefix without them"
                    )
                    .as_str()
                )
            );
            assert_eq!(needs_make_without_spaces(tool(t), plain), None);
        }
        for t in ["REMOVE", "Rdconv", "Rprof", "Stangle", "Sweave", "Rd2pdf", "Rdiff", "BATCH"] {
            assert_eq!(needs_make_without_spaces(tool(t), spaced), None, "{t}");
        }
        assert_eq!(needs_make_without_spaces(None, spaced), None);
    }

    #[test]
    fn a_shell_word_is_one_word() {
        assert_eq!(shell_word("/home/u/.cache/release/robigo-rt"), "/home/u/.cache/release/robigo-rt");
        assert_eq!(shell_word("/tmp/a b/robigo-rt"), "'/tmp/a b/robigo-rt'");
        assert_eq!(shell_word("/tmp/it's/robigo-rt"), "'/tmp/it'\\''s/robigo-rt'");
    }

    /// The unmade checkout's message (no installed tree either), which an
    /// integration test cannot reach: it depends on the machine's trees.
    #[test]
    fn a_missing_default_tree_says_how_to_make_it() {
        let h = std::path::PathBuf::from("/nonexistent/robigo/.robigo/rt-home");
        assert_eq!(
            missing_tree(&RHome::MissingDefault(h.clone()), Boot::Stage0).as_deref(),
            Some(
                "R_HOME ('/nonexistent/robigo/.robigo/rt-home') not found: no installed tree \
                 (<prefix>/lib/robigo) has library/base/R/base, and the checkout's is not made (scripts/rt-home.sh)"
            )
        );
        let exe = robigo_inputs::current_exe().unwrap();
        assert!(
            missing_tree(&RHome::MissingDefault(h.clone()), Boot::Rdb)
                .unwrap()
                .ends_with(&format!("(scripts/rt-home-db.sh --robigo-rt {})", shell_word(exe.to_str().unwrap())))
        );
        assert_eq!(missing_tree(&RHome::Given(h), Boot::Rdb), None);
    }

    #[test]
    fn build_command_args_shapes_rscript_and_r_modes() {
        let os = |xs: &[&str]| -> Vec<std::ffi::OsString> { xs.iter().map(std::ffi::OsString::from).collect() };
        let strs = |v: Vec<Vec<u8>>| -> Vec<String> { v.into_iter().map(|b| String::from_utf8(b).unwrap()).collect() };

        // Rscript -e mode with user trailing args
        assert_eq!(
            strs(build_command_args(std::ffi::OsStr::new("R"), &os(&["--vanilla", "-e", "1+1", "a", "b"]), false)),
            vec!["R", "--no-echo", "--no-restore", "--vanilla", "-e", "1+1", "--args", "a", "b"]
        );
        // Rscript file mode drops --verbose and --default-packages=, emits --file= and --args
        assert_eq!(
            strs(build_command_args(
                std::ffi::OsStr::new("R"),
                &os(&["--verbose", "--default-packages=base", "script.R", "x", "y"]),
                false
            )),
            vec!["R", "--no-echo", "--no-restore", "--file=script.R", "--args", "x", "y"]
        );
        // R mode escapes spaces/tabs/newlines in -e, spaces only in -f/--file=, stops at --args
        assert_eq!(
            strs(build_command_args(
                std::ffi::OsStr::new("R"),
                &os(&["-e", "a b\tc\nd", "-f", "my file.R", "--file=a b.R", "--args", "k v"]),
                true
            )),
            vec!["R", "-e", "a~+~b~t~c~n~d", "-f", "my~+~file.R", "--file=a~+~b.R", "--args", "k v"]
        );
    }
}
