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
use std::os::unix::ffi::OsStrExt;

/// Identity of the binary invoking [`run_main`] (`robigo` or `robigo-rt`).
#[derive(Clone, Copy)]
pub struct CliMeta {
    pub name: &'static str,
    pub version: &'static str,
    pub build_id: &'static str,
}

/// `robigo-rt-commit:<commit>\n`, then NULs, in 64 bytes (a 40-digit commit
/// fits; a longer value is cut). Embedded by each binary in a `#[used] static`
/// so `scripts/rt-builder.sh` can identify what built an `R_HOME` tree.
pub const fn build_commit(commit: &str) -> [u8; 64] {
    let mut out = [0u8; 64];
    let head = b"robigo-rt-commit:";
    let c = commit.as_bytes();
    let mut i = 0;
    while i < head.len() {
        out[i] = head[i];
        i += 1;
    }
    let mut j = 0;
    while j < c.len() && i < 63 {
        out[i] = c[j];
        i += 1;
        j += 1;
    }
    out[i] = b'\n';
    out
}

/// Target platform triple matching GNU R's `Platform:` banner line
/// (same config.guess rule as `robigo_rtbuiltins::version::platform()`).
fn r_platform() -> std::borrow::Cow<'static, str> {
    if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            std::borrow::Cow::Borrowed("x86_64-pc-linux-gnu")
        } else {
            std::borrow::Cow::Owned(format!("{}-unknown-linux-gnu", std::env::consts::ARCH))
        }
    } else if cfg!(target_os = "macos") {
        std::borrow::Cow::Owned(format!("{}-apple-darwin", std::env::consts::ARCH))
    } else {
        std::borrow::Cow::Owned(format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS))
    }
}

/// `R --version` (R: version.c:PrintVersion, shown with R_ShowMessage, which
/// adds the final newline). Matches GNU R 4.6.2. The embedding library's
/// `Rf_initialize_R` shows it for `--version` too.
pub fn r_version_banner() -> String {
    let platform = r_platform();
    format!(
        "R version 4.6.2 (2026-10-29) -- \"Diversified Portfolio\"\n\
         Copyright (C) 2026 The R Foundation for Statistical Computing\n\
         Platform: {platform}\n\
         \n\
         R is free software and comes with ABSOLUTELY NO WARRANTY.\n\
         You are welcome to redistribute it under the terms of the\n\
         GNU General Public License versions 2 or 3.\n\
         For more information about these matters see\n\
         https://www.gnu.org/licenses/.\n\
         \n"
    )
}

/// Which front end invoked `run_main`: the binary itself (`Robigo`), the `R`
/// front (`--r-front` or an argv0 named `R`), or the `Rscript` front
/// (`--rscript-front`). Mutually exclusive by construction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrontEnd {
    Robigo,
    R,
    Rscript,
}

fn usage(name: &str, front: FrontEnd) -> String {
    match front {
        FrontEnd::R => "Usage: R [options] [< infile] [> outfile]\n\
         \x20  or: R CMD command [arguments]\n"
            .to_string(),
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
    // ROBIGO_START_INPUTS: the start's inputs recorded from here on (G6,
    // docs/namespace-snapshot.md); first, before anything reads one. The
    // start owns them: `run` hands them to its isolate.
    let inputs = robigo_inputs::StartInputs::from_env();
    let mut raw_args = std::env::args_os();
    let argv0 = raw_args.next().unwrap_or_else(|| std::ffi::OsString::from(meta.name));
    let mut args: Vec<std::ffi::OsString> = raw_args.collect();

    // Which front end ran: R_HOME's `bin/Rscript` passes `--rscript-front`
    // first; `bin/R` passes `--r-front` first (or is invoked via a symlink
    // named `R`); anything else is `robigo` / `robigo-rt` itself.
    let front = if args.first().is_some_and(|a| a.as_encoded_bytes() == b"--rscript-front") {
        args.remove(0);
        FrontEnd::Rscript
    } else if args.first().is_some_and(|a| a.as_encoded_bytes() == b"--r-front") {
        args.remove(0);
        FrontEnd::R
    } else if std::path::Path::new(&argv0).file_name().is_some_and(|n| n == "R") {
        FrontEnd::R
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

    // Check `--version` / `-h` / `--help` in options before any positional
    // argument, `-e`, `-f`, or `--args`.
    let opts_end = opts_end_index(&args);
    if args[..opts_end].iter().any(|a| a.as_encoded_bytes() == b"--version") {
        match front {
            FrontEnd::Rscript if args.len() == 1 => {
                // R: unix/Rscript.c:main (`Rscript --version` alone)
                println!("Rscript (R) version 4.6.2 (2026-10-29)");
            }
            FrontEnd::Rscript | FrontEnd::R => {
                // R: CommandLineArgs.c:R_common_command_line -> version.c:PrintVersion
                print!("{}", r_version_banner());
            }
            FrontEnd::Robigo => {
                println!("{} {} ({})", meta.name, meta.version, meta.build_id);
            }
        }
        std::process::exit(0);
    }
    if args[..opts_end].iter().any(|a| matches!(a.as_encoded_bytes(), b"-h" | b"--help")) {
        print!("{}", usage(meta.name, front));
        std::process::exit(0);
    }

    // an unknown boot is a mistake, not the default boot; read once,
    // before anything (an Renviron's ROBIGO_RT_BOOT changes nothing)
    match boot_checked() {
        Ok(b) => {
            let _ = BOOT.set(b);
        }
        Err(m) => {
            eprintln!("{}: {m}", meta.name);
            std::process::exit(2);
        }
    }
    // (this command line's option, else the one an `R CMD` forwarded)
    let numeric = take_numeric_option(&mut args, opts_end)
        .or_else(|| robigo_inputs::var_os(NUMERIC_OPTION_VAR).map(|v| v.into_encoded_bytes()));
    let home = init_r_home();

    if front != FrontEnd::Rscript && args.first().is_some_and(|a| a.as_encoded_bytes() == b"CMD") {
        // no Renviron has been read on this path: only the process
        // environment and the option are checked here. The exec'd `bin/R`
        // runs a session that reads its Renviron files (the system one even
        // under --vanilla), which may set ROBIGO_NUMERIC, so the option's
        // choice goes on under NUMERIC_OPTION_VAR, which that session
        // applies as its own option after them.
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
        std::process::exit(r_cmd(meta.name, &args[1..], &home));
    }

    std::process::exit(run(meta.name, meta.build_id, argv0, args, numeric.as_deref(), &home, front, inputs));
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

/// `R CMD`'s `--numeric=` choice, forwarded through the exec'd `bin/R` to
/// the session it runs, which takes it as its own `--numeric=` (unless its
/// command line has one) and removes it, so that it outranks the session's
/// Renviron files as the option does in `run`. The session's child
/// processes inherit the choice as `ROBIGO_NUMERIC`, as `run`'s do.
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

/// Index of the first non-option argument (or `-e`, `-f`, `--args`) where
/// top-level `--version` / `-h` / `--help` scanning stops.
fn opts_end_index(args: &[std::ffi::OsString]) -> usize {
    for (i, a) in args.iter().enumerate() {
        let b = a.as_encoded_bytes();
        if matches!(b, b"-e" | b"-f" | b"--args") || !(b.starts_with(b"-") && b.len() > 1) {
            return i;
        }
    }
    args.len()
}

/// `robigo parse [--check] FILE`: print the parse tree in the oracle dump
/// format, or with `--check` exit 0/1 without printing the tree.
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

/// `robigo CMD command args`: invoke `<R_HOME>/bin/R CMD ...` against G3's
/// `R_HOME` (`.robigo/rt-home-db` or installed `<prefix>/lib/robigo`).
fn r_cmd(name: &str, args: &[std::ffi::OsString], home: &RHome) -> i32 {
    if let Some(e) = missing_tree(home, boot()) {
        eprintln!("{name}: {e}");
        return 2;
    }
    let r_bin = home.path().join("bin/R");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        #[allow(clippy::disallowed_methods)] // inputs: `CMD` replaces this process with R's script; no start runs
        let err = std::process::Command::new(&r_bin).arg("CMD").args(args).exec();
        eprintln!("{name}: cannot run {}: {err}", r_bin.display());
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        eprintln!("{name}: 'CMD' is only supported on Unix (needs {})", r_bin.display());
    }
    1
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
    if robigo_inputs::var_os("R_HOME").is_some_and(|h| !h.is_empty() && h != home.path().as_os_str()) {
        println!("WARNING: ignoring environment value of R_HOME");
    }
    // SAFETY: the first thing main does, before any other thread exists
    // to read the environment.
    #[allow(unsafe_code)]
    unsafe {
        crate::boot::export_r_home(home.path());
        if let Ok(exe) = robigo_inputs::current_exe() {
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
    let installed = robigo_inputs::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.parent()?.join("lib/robigo")))
        .filter(|h| has_base(h));
    if let Some(h) = installed {
        return RHome::Given(std::path::absolute(&h).unwrap_or(h));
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
    let h = std::path::absolute(&h).unwrap_or(h);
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
            | b"--restore"
            | b"--verbose"
            | b"--args"
    ) || b.starts_with(b"--default-packages=")
}

/// Build the `commandArgs()` vector for R or Rscript mode.
// R: unix/Rscript.c:main, CommandLineArgs.c:R_set_command_line_arguments
fn build_command_args(argv0: &std::ffi::OsStr, raw: &[std::ffi::OsString], r_mode: bool) -> Vec<Vec<u8>> {
    let mut out = vec![argv0.as_bytes().to_vec()];
    if !r_mode {
        out.push(b"--no-echo".to_vec());
        out.push(b"--no-restore".to_vec());
        let mut e_mode = false;
        let mut i0: isize = -1;
        let mut k = 0usize;
        while k < raw.len() {
            let b = raw[k].as_bytes();
            if b == b"-e" {
                e_mode = true;
                out.push(b"-e".to_vec());
                if let Some(e) = raw.get(k + 1) {
                    out.push(e.as_bytes().to_vec());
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
            f.extend_from_slice(raw[(i0 + 1) as usize].as_bytes());
            out.push(f);
        }
        let user = (if e_mode { i0 + 1 } else { i0 + 2 }) as usize;
        if user < raw.len() {
            out.push(b"--args".to_vec());
            out.extend(raw[user..].iter().map(|a| a.as_bytes().to_vec()));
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
            let b = raw[k].as_bytes();
            if b == b"--args" {
                out.extend(raw[k..].iter().map(|a| a.as_bytes().to_vec()));
                break;
            }
            if b == b"-e"
                && let Some(e) = raw.get(k + 1)
            {
                out.push(b.to_vec());
                out.push(esc_expr(e.as_bytes()));
                k += 2;
                continue;
            }
            if b == b"-f"
                && let Some(f) = raw.get(k + 1)
            {
                out.push(b.to_vec());
                out.push(esc_spaces(f.as_bytes()));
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

fn run(
    bin_name: &str,
    build_id: &str,
    argv0: std::ffi::OsString,
    args: Vec<std::ffi::OsString>,
    numeric: Option<&[u8]>,
    home: &RHome,
    front: FrontEnd,
    inputs: robigo_inputs::StartInputs,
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
    // R_Quiet and R_NoEcho (R_common_command_line), and whether the save
    // action is given (SA_NOSAVE: --vanilla, --no-save, --no-echo)
    let (mut quiet, mut no_echo, mut save_given) = (false, false, false);
    // --verbose before the script: R's R_Verbose, or Rscript's own
    let mut verbose = false;
    // --interactive (force_interactive); --no-readline is robigo's only
    // console (it has no readline)
    let mut force_interactive = false;
    // R_common_command_line's NoRenviron, LoadSiteFile, LoadInitFile and
    // RestoreAction (--vanilla is all four, with --no-save)
    let mut st = Startup { environ: true, site_file: true, init_file: true, restore: true };
    // the restore action as the options leave it, in their order (None:
    // the mode's, R's restore or Rscript's --no-restore, which Rscript puts
    // before the user's options)
    let mut restore: Option<bool> = None;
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
                let f = std::ffi::OsStr::from_bytes(&b[b"--file=".len()..]).to_os_string();
                r_file = Some((f != "-").then_some(f));
            }
            b"--help" | b"-h" => {
                print!("{}", usage(bin_name, front));
                return 0;
            }
            // R: CommandLineArgs.c:R_common_command_line
            b"--quiet" | b"--silent" | b"-q" => quiet = true,
            b"--no-echo" | b"--slave" | b"-s" => (quiet, no_echo, save_given) = (true, true, true),
            b"--save" => {
                eprintln!("{bin_name}: --save (the workspace saved at the end) is not implemented yet");
                return 2;
            }
            // start-up options that change nothing robigo has
            b"--vanilla" => {
                save_given = true;
                st = Startup { environ: false, site_file: false, init_file: false, restore: false };
                restore = Some(false);
            }
            b"--no-save" => save_given = true,
            b"--no-environ" => st.environ = false,
            b"--no-site-file" => st.site_file = false,
            b"--no-init-file" => st.init_file = false,
            b"--no-restore" | b"--no-restore-data" => restore = Some(false),
            b"--restore" => restore = Some(true),
            // refused below, by mode
            b"--verbose" => verbose = true,
            b"--interactive" => (force_interactive, after_interactive) = (true, true),
            b"--no-readline" => {}
            _ if b.starts_with(b"--default-packages=") => {}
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
        interactive = force_interactive || robigo_inputs::is_terminal(0);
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
        if !interactive && !save_given {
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
    {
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
            ("R_HOME".into(), home.path().as_os_str().as_bytes().to_vec()),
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
        // `-e` or script still compares equal
        given.push(("argv".into(), command_args.join(&0u8)));
        inputs.compare_if_asked(&given);
    }
    let setup = crate::boot::Setup {
        home: home.path(),
        no_echo: !echo,
        quiet: r_quiet,
        interactive,
        command_args: Some(command_args),
        engine: crate::boot::Engine::FromEnv,
        console: None,
        sigint: true,
        site_file: st.site_file,
        init_file: st.init_file,
        restore: st.restore,
        c_stack: None,
        process_runtime: true,
        inputs: Some(inputs),
    };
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
    let begun = match unsafe { crate::boot::begin(setup) } {
        Ok(b) => b,
        Err(crate::boot::StartError::Codeset(c)) => {
            eprintln!("{bin_name}: a locale whose codeset is '{}' is not implemented yet", String::from_utf8_lossy(&c));
            return 2;
        }
        Err(crate::boot::StartError::Torture(m)) => {
            eprintln!("{bin_name}: {m}");
            return 2;
        }
        // R_Suicide's R_CleanUp(SA_SUICIDE, 2, 0)
        Err(crate::boot::StartError::TempDir(m)) => {
            eprintln!("Fatal error: {m}");
            std::process::exit(2);
        }
        Err(crate::boot::StartError::ProcessRuntime) => {
            eprintln!("{bin_name}: another isolate of this process is its R");
            return 2;
        }
        Err(crate::boot::StartError::Stage0(e)) => {
            robigo_rt::report_translation_cache();
            eprintln!("{bin_name}: stage 0: {e}");
            return 2;
        }
    };
    let mut iso = begun.iso;
    let cx = iso.cx();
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
        // R: main.c:check_session_exit
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        halt(cx);
    }
    // end_Rmainloop's R_CleanUp(SA_DEFAULT, 0, 1): .Last ran in run_session;
    // the save action, the exit finalizers, the warnings .Last left
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::Default, 0, false) {
        Ok(never) => match never {},
        Err(e) => {
            // (an error saving the image, reported where it was raised:
            // check_session_exit's halt)
            cx.resolve_exit(e, None);
            let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
            cx.reprintf(&halted);
            halt(cx)
        }
    }
}

/// `strerror` for the usual cases, as GNU R prints it.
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
fn halt(cx: &mut robigo_rtcore::Cx) -> ! {
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::NoSave, 1, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: SA_NOSAVE saves nothing"),
    }
}

/// R_Suicide's `R_CleanUp(SA_SUICIDE, 2, 0)`, its message written: the exit
/// finalizers, no warnings, status 2.
// R: unix/sys-std.c:Rstd_Suicide
fn suicide(cx: &mut robigo_rtcore::Cx) -> ! {
    match robigo_rt::repl::clean_up(cx, robigo_rt::repl::SaveAction::Suicide, 2, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: SA_SUICIDE saves nothing"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
