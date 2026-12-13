//! GNU R's start after the front end's settings (`setup_Rmainloop`): base
//! (stage 0: R_ReplFile of `R_HOME`'s `library/base/R/base`, the source
//! tree's or baseloader.R's `..lazyLoad` from base.rdb), the system profile,
//! the rest of the start (`.OptRequireMethods`, the site and user profiles,
//! `.RData`, `.First`, `.First.sys`), the warnings deferred to its end,
//! `R_init_jit_enabled`, then the boot boundary and the arming of what
//! waits for the start to be over. One function, so that every caller that
//! starts R starts it the same way: the binary and the in-process test
//! sessions (robigo-rtapi's `tests/common`).

use robigo_rtcore::Cx;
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
    let vars = [
        ("R_HOME", home.to_path_buf()),
        ("R_SHARE_DIR", home.join("share")),
        ("R_INCLUDE_DIR", home.join("include")),
        ("R_DOC_DIR", home.join("doc")),
    ];
    for (var, value) in vars {
        // SAFETY: the caller's contract.
        unsafe { std::env::set_var(var, value) };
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
/// own) passes a made tree and calls this before [`start`].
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
    /// The locale categories `setlocale` failed for (`Rf_initialize_R`'s),
    /// reported as warnings at the start's end.
    pub failed_locales: Vec<&'static str>,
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

/// Start R in `cx` from the tree `home`, after `robigo_rt::install` and
/// `crate::install`: everything `setup_Rmainloop` does but run the
/// session. Halt and suicide are the caller's to carry out (the binary
/// exits). An `Err` is robigo's own failure to start (a stage 0 the
/// runtime could not run), not R's.
///
/// The caller prepares what `Rf_initialize_R` and the front end settle
/// first: the isolate's locale, `R_NoEcho` and `R_Quiet` (before
/// `robigo_rt::install`, whose `InitOptions` reads them), `R_Interactive`,
/// the temporary directory, the environment the start reads (`R_HOME`
/// naming `home`, which base's R code reads through `R.home()`; the
/// variables `etc/Renviron` sets), and the grant of environment writes the
/// system profile's `Sys.setenv` needs. It also holds the heap's torture
/// through the start, if it holds it (`Cx::hold_torture_until_armed`),
/// before `robigo_rt::install`, which samples the hold for retry torture;
/// this arms it at the start's end, where ROBIGO_FAIL_ALLOC_AT is armed.
pub fn start(cx: &mut Cx, home: &Path, o: Opts) -> Result<Started, String> {
    // the deferred warnings, decided before base and the profiles run (a
    // profile's Sys.unsetenv does not unqueue them): quiet when neither
    // LANG nor LC_ALL is set and not empty
    // R: main.c:setup_Rmainloop
    let set = |n: &str| std::env::var_os(n).is_some_and(|v| !v.is_empty());
    let deferred: Vec<String> = if set("LANG") || set("LC_ALL") {
        o.failed_locales.iter().map(|c| format!("Setting {c} failed, using \"C\"\n")).collect()
    } else {
        Vec::new()
    };
    match robigo_rt::base::stage0(cx, home)? {
        // an error in base's file or the system profile, and R halts
        // (check_session_exit: R_CleanUp(SA_NOSAVE, 1, 0), no .Last)
        robigo_rt::base::Stage0::Halt => {
            let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
            cx.reprintf(&halted);
            return Ok(Started::Halt);
        }
        // R_Suicide: base's file did not open
        robigo_rt::base::Stage0::Suicide => return Ok(Started::Suicide),
        robigo_rt::base::Stage0::Done { exprs, stubs } => {
            // setup_Rmainloop after the system profile: .OptRequireMethods,
            // the site and user profiles, .RData, .First, .First.sys; an
            // error there halts R (check_session_exit: R_CleanUp(SA_NOSAVE,
            // 1, 0), no .Last)
            let a =
                robigo_rt::base::AfterProfile { site_file: o.site_file, init_file: o.init_file, restore: o.restore };
            if !robigo_rt::base::after_profile(cx, home, a) {
                let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
                cx.reprintf(&halted);
                return Ok(Started::Halt);
            }
            if std::env::var_os("ROBIGO_BOOT_VERBOSE").is_some() {
                eprintln!("robigo-rt: stage 0: {exprs} expressions; {stubs} names.c entries not implemented");
            }
        }
    }
    Ok(finish(cx, &deferred))
}

/// The start's end, after base: the deferred `setlocale` failures as
/// warnings (`start` queued them; an error under `options(warn = 2)`,
/// [`robigo_rt::base::deferred_warnings`]), then
/// "During startup - " and every warning the start collected;
/// `R_init_jit_enabled` (the compiler loaded when the JIT is on); then the
/// boot boundary (with the freeze on, the first collection after it
/// freezes what the boot left reachable: robigo-heap's freeze.rs) and the
/// arming of ROBIGO_FAIL_ALLOC_AT and ROBIGO_TORTURE_AFTER_START's torture.
/// [`start`]'s end, its one caller.
// R: main.c:setup_Rmainloop
fn finish(cx: &mut Cx, deferred: &[String]) -> Started {
    // (an error there, under options(warn = 2), that halts R)
    if !robigo_rt::base::deferred_warnings(cx, deferred) {
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        return Started::Halt;
    }
    // (every warning the start collected: .First.sys's for a default
    // package not found, the profiles', the deferred ones)
    if !cx.collected_warnings().is_empty() {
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
    if late {
        cx.enable_late_freeze();
    }
    cx.freeze_boot_heap();
    // E9's ROBIGO_FAIL_ALLOC_AT counts the script's allocations, not base's;
    // ROBIGO_TORTURE_AFTER_START=1's torture starts here too
    cx.arm_fail_alloc();
    robigo_rt::arm_torture_after_start(cx);
    Started::Ready
}
