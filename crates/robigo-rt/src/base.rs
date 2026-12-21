//! GNU R's start of base (`setup_Rmainloop`, L5's boot): [`stage0`] reads
//! `R_HOME`'s `library/base/R/base` into the base namespace as
//! `R_ReplFile` does, then the system profile, and locks base; what the
//! file is decides the boot. The tree with base's database
//! (`scripts/rt-home-db.sh`, the default) has `baseloader.R` there, whose
//! `..lazyLoad` binds every name of base lazily from `base.rdb`, each a
//! promise of `lazyLoadDBfetch` as GNU R's are; the source tree
//! (`scripts/rt-home.sh`, `ROBIGO_RT_BOOT=stage0`) has base's whole R
//! code, every name bound eagerly. [`after_profile`] is the rest of
//! `setup_Rmainloop` (`.OptRequireMethods`, the site and user profiles,
//! `.RData`, `.First`, `.First.sys`), [`init_jit`] its last step;
//! robigo-rtapi's `boot::start` runs them in order.
//!
//! Before base's file, as `InitNames` and `InitGraphics` do: every primitive
//! and `.Internal` of names.c that robigo-rt does not implement bound to a
//! builtin that raises "robigo: ... is not implemented yet" (AGENTS rule
//! 6), so that reaching one says so instead of "could not find function",
//! and `.Device`/`.Devices`.
//!
//! [`source_dir`] is the extracted tree of the pinned GNU R 4.6.2 sources,
//! which the C API's tests compile their support code against
//! (robigo-rtapi's `tests/common`); nothing the start reads.

use crate::prims::{Kind, PrimDef};
use robigo_rtcore::{Args, Cx, Out, RResult, Ref, Root};
use std::path::{Path, PathBuf};

/// The sha256 of the pinned GNU R 4.6.2 tarball, `scripts/r-src.sh`'s pin
/// (a test checks the two agree).
pub const RSRC_SHA256: &str = "c297040f6392b1dac6e5c0eb398422cfdaedf540ae2205edb9ad0d10cb10ee00";

/// The extracted tree of the pinned GNU R 4.6.2 sources: `ROBIGO_RSRC` if
/// set, else where `scripts/r-src.sh` extracts it
/// (`${ROBIGO_RESEARCH_CACHE:-~/.cache/robigo-research}/rsrc/R-4.6.2-<sha256[..12]>`).
/// Either must carry `r-src.sh`'s stamp of the pinned hash.
pub fn source_dir() -> Result<PathBuf, String> {
    let dir = match robigo_inputs::var_os("ROBIGO_RSRC") {
        Some(d) => PathBuf::from(d),
        None => {
            let cache = match robigo_inputs::var_os("ROBIGO_RESEARCH_CACHE") {
                Some(c) => PathBuf::from(c),
                None => match robigo_inputs::var_os("HOME") {
                    Some(h) => Path::new(&h).join(".cache/robigo-research"),
                    None => return Err("neither ROBIGO_RSRC nor HOME is set".into()),
                },
            };
            cache.join("rsrc").join(format!("R-4.6.2-{}", &RSRC_SHA256[..12]))
        }
    };
    let stamp = dir.join(".rsrc-pinned");
    match robigo_inputs::read_to_string(&stamp) {
        Ok(s) if s.trim() == RSRC_SHA256 => Ok(dir),
        Ok(_) => Err(format!("{} is not the pinned GNU R 4.6.2 tree (its stamp differs)", dir.display())),
        Err(_) => Err(format!(
            "GNU R 4.6.2's sources are not at {} (run scripts/r-src.sh, or set ROBIGO_RSRC)",
            dir.display()
        )),
    }
}

/// `.Device` and `.Devices` in base, as GNU R's graphics startup makes
/// them (no device open).
// R: devices.c:InitGraphics
fn init_graphics(cx: &mut Cx) -> Result<(), String> {
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let dev = s.out(cx);
        let devr = dev.root();
        cx.build(dev, |cx| cx.mk_string(b"null device", robigo_rtcore::Encoding::Native)).map_err(|e| failed(cx, e))?;
        let sym = cx.install_rooted(s, b".Device").map_err(|e| failed(cx, e))?;
        cx.define_var(sym, devr, base).map_err(|e| failed(cx, e))?;
        let devs = s.out(cx);
        let devsr = devs.root();
        cx.build(devs, |cx| {
            let d = cx.mk_string(b"null device", robigo_rtcore::Encoding::Native)?;
            cx.cons(d, cx.nil())
        })
        .map_err(|e| failed(cx, e))?;
        let sym = cx.install_rooted(s, b".Devices").map_err(|e| failed(cx, e))?;
        cx.define_var(sym, devsr, base).map_err(|e| failed(cx, e))
    })
}

/// The text of the error `e`, which is resolved.
fn failed(cx: &mut Cx, e: robigo_rtcore::RError) -> String {
    let m = crate::repl::error_text(cx, &e);
    cx.resolve_exit(e, None);
    m.trim_end().to_owned()
}

/// Bind the primitives and internals of these that robigo-rt does not
/// define to the not-implemented builtins; how many. Each stub has names.c's
/// `eval` column: a special's stub is a SPECIALSXP (its arguments not
/// evaluated), as `typeof()` and cmp.R see it.
fn stubs_for(cx: &mut Cx, primitives: &[&'static str], internals: &[&'static str]) -> usize {
    use robigo_rtbuiltins::names::{internal_eval, primitive_eval};
    let st = crate::prims::state(cx);
    // (the defined names once, not a scan of the definitions per name:
    // names.c has some 1,500 entries; a NameSet, not SipHash: the keys are
    // compiled-in names, never R's; sized at once, so it does not rehash
    // while it fills)
    let mut defined = crate::compile::NameSet::with_capacity_and_hasher(st.defs.len(), Default::default());
    defined.extend(st.defs.iter().map(|d| (crate::compile::Name(d.name), d.internal())));
    let have = |name: &'static str, internal: bool| defined.contains(&(crate::compile::Name(name), internal));
    let stub = |name: &'static str, eval: i32, internal: bool| {
        let kind = match (eval % 10 == 1, internal) {
            (true, false) => Kind::Builtin(not_yet_primitive, crate::prims::Inline::None),
            (true, true) => Kind::Builtin(not_yet_internal, crate::prims::Inline::None),
            (false, false) => Kind::Fn(not_yet_primitive_special),
            (false, true) => Kind::Fn(not_yet_internal_special),
        };
        PrimDef { name, kind, eval, arity: -1 }
    };
    let mut defs = Vec::new();
    for &p in primitives {
        if !have(p, false) {
            defs.push(stub(p, primitive_eval(p.as_bytes()).map_or(1, i32::from), false));
        }
    }
    for &p in internals {
        if !have(p, true) {
            defs.push(stub(p, internal_eval(p.as_bytes()).map_or(11, i32::from), true));
        }
    }
    let n = defs.len();
    crate::define_builtins(cx, &defs);
    n
}

/// The name a stub was called by: the call's function when it is a symbol.
fn called_name(cx: &Cx, call: Root<'_>) -> String {
    match call.bind(cx).as_cons().and_then(|c| c.car().as_sym()) {
        Some(s) => String::from_utf8_lossy(s.name_bytes()).into_owned(),
        None => "?".into(),
    }
}

/// A primitive of the bound that robigo-rt does not implement yet.
fn not_yet_primitive(cx: &mut Cx, call: Root<'_>, _: Args<'_>, _: Root<'_>, _: Out<'_>) -> RResult<()> {
    let msg = format!("robigo: the primitive '{}' is not implemented yet", called_name(cx, call));
    Err(cx.error_call(Some(call), &msg))
}

/// A special primitive of the bound that robigo-rt does not implement yet.
fn not_yet_primitive_special(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let _ = out;
    cx.scope(|cx, s| {
        let ac = match crate::specials::arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        eval_stub_args(cx, ac, rho)
    })?;
    let msg = format!("robigo: the primitive '{}' is not implemented yet", called_name(cx, call));
    Err(cx.error_call(Some(call), &msg))
}

/// A special `.Internal` of the bound that robigo-rt does not implement yet.
fn not_yet_internal_special(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let _ = out;
    cx.scope(|cx, s| {
        let ac = match crate::specials::arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        eval_stub_args(cx, ac, rho)
    })?;
    let msg = format!("robigo: .Internal({}()) is not implemented yet", called_name(cx, call));
    Err(cx.error_call(Some(call), &msg))
}

/// Evaluate a special stub's argument expressions in `rho`, in order,
/// discarding the values: a missing or unbound argument reports GNU R's
/// error before the stub's not-implemented refusal. A special's stub
/// cannot know which arguments its implementation would force, so it
/// forces all but `...` (expanded by the callee, never forced here);
/// argument evaluation may run arbitrary code, as reaching any error
/// below already may. This is what the stubs did before they had
/// names.c's kind (as builtins their arguments arrived evaluated), and
/// what the recorded cases expect (`eapply` with its `env` missing
/// errors that way instead of reporting the unported internal).
///
/// The walk keeps every not-yet-evaluated expression rooted: `eval` may
/// collect (including under the moving debug collector), so no raw
/// `Sexp` is held across a call.
fn eval_stub_args(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<()> {
    let dots = crate::prims::state(cx).syms.dots;
    cx.scope(|cx, s| {
        let nil = cx.nil();
        let mut a = s.root(cx, call.bind(cx).as_cons().map_or(nil, |c| c.cdr()));
        while let Some(cell) = a.bind(cx).as_cons() {
            let e = s.root(cx, cell.car());
            let next = s.root(cx, cell.cdr());
            if e.bind(cx).sexp() != dots {
                let o = s.out(cx);
                cx.eval(e, rho, o)?;
            }
            a = next;
        }
        Ok(())
    })
}

/// An `.Internal` of the bound that robigo-rt does not implement yet.
fn not_yet_internal(cx: &mut Cx, call: Root<'_>, _: Args<'_>, _: Root<'_>, _: Out<'_>) -> RResult<()> {
    let msg = format!("robigo: .Internal({}()) is not implemented yet", called_name(cx, call));
    Err(cx.error_call(Some(call), &msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `RSRC_SHA256` is the tarball scripts/r-src.sh pins.
    #[test]
    fn the_pin_is_r_src_sh_s() {
        let sh = robigo_inputs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/r-src.sh")).unwrap();
        assert!(sh.contains(&format!("sha256={RSRC_SHA256}\n")), "scripts/r-src.sh pins another tarball");
    }

    /// `R_OpenLibraryFile("base") == NULL` is `R_Suicide("unable to open the
    /// base package\n")`: runs under root too (CI's containers can read a
    /// mode-000 file, and `has_base` stops a missing file before `stage0`).
    #[test]
    fn stage0_suicides_when_base_file_does_not_open() {
        let dir = robigo_inputs::temp_dir().join(format!(
            "robigo-stage0-missing-base-{}",
            robigo_inputs::pid(robigo_inputs::Why::blocks("test temp dir"))
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);
        let (c, out, err) = robigo_rtcore::Console::capture();
        let old = cx.replace_console(c);
        let res = stage0(cx, &dir);
        cx.replace_console(old);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res, Ok(Stage0::Suicide));
        assert_eq!(String::from_utf8(out.take()).unwrap(), "");
        assert_eq!(String::from_utf8(err.take()).unwrap(), "Fatal error: unable to open the base package\n\n");
    }
}

/// How [`stage0`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage0 {
    /// base's file and the system profile read (an error in one, in an
    /// interactive R, ended that file only): the top-level expressions
    /// evaluated, and names.c's primitives and internals bound to the
    /// not-implemented builtins, for
    /// `ROBIGO_BOOT_VERBOSE`'s record.
    Done { exprs: usize, stubs: usize },
    /// An error in either file, and `check_session_exit` says R halts:
    /// "Execution halted" and `R_CleanUp(SA_NOSAVE, 1, 0)` are the caller's.
    Halt,
    /// base's file did not open: `R_Suicide`'s message written, its
    /// `R_CleanUp(SA_SUICIDE, 2, 0)` the caller's.
    Suicide,
}

/// GNU R's boot of base (m2m3-plan §B L2's stage 0, L5's boot):
/// `setup_Rmainloop`'s `R_ReplFile(fp, R_BaseNamespace)` of
/// `home/library/base/R/base`, each top-level expression evaluated in the
/// base namespace at the top level, its value printed if visible. What the
/// file is decides the boot, as in GNU R: a build that has no databases yet
/// has base's whole source there (`scripts/rt-home.sh`: eager, every name
/// of base's files bound); after base's database rule it is
/// `baseloader.R`, whose `..lazyLoad` binds base from `base.rdb`
/// (`scripts/rt-home-db.sh`). Before it, as `InitNames` and `InitGraphics`
/// do: names.c's primitives and internals robigo-rt lacks bound to the
/// not-implemented builtins, and `.Device`/`.Devices`.
///
/// Each file is read under a top-level `SETJMP` of its own
/// (`setup_Rmainloop`'s for base's file, `R_LoadProfile`'s for the system
/// profile; R_ReplFile has none): an error, a syntax error included, ends
/// that file and is `check_session_exit`'s, which halts a script
/// ([`Stage0::Halt`]) and, in an interactive R, goes on to the next step.
/// The site and user profiles are [`after_profile`]'s.
// R: main.c:setup_Rmainloop, R_LoadProfile, R_ReplFile, startup.c:R_OpenLibraryFile,
// R_OpenSysInitFile, unix/sys-std.c:Rstd_Suicide
pub fn stage0(cx: &mut Cx, home: &Path) -> Result<Stage0, String> {
    // the JIT off while R starts (R_init_jit_enabled, at the end, sets it)
    crate::jit::at_startup(cx);
    // InitNames: every primitive and internal of names.c's table bound
    let prims: Vec<&'static str> = robigo_rtbuiltins::names::PRIMITIVES.iter().map(|p| p.0).collect();
    let internals: Vec<&'static str> = robigo_rtbuiltins::names::INTERNALS.iter().map(|p| p.0).collect();
    let stubs = stubs_for(cx, &prims, &internals);
    init_graphics(cx).map_err(|e| format!("binding .Device: {e}"))?;
    let mut exprs = 0;
    // R_OpenLibraryFile("base"), R_Suicide(_("unable to open the base
    // package\n")) when it does not open ("Fatal error: %s\n")
    let Ok(bytes) = robigo_inputs::read(home.join("library/base/R/base")) else {
        cx.reprintf(b"Fatal error: unable to open the base package\n\n");
        return Ok(Stage0::Suicide);
    };
    // (base's lazy-load frame is recorded while this file runs, and only
    // then: robigo-rtcore's Cx::note_lazy_load_frame)
    if !cx.while_reading_base_file(|cx| repl_file(cx, &bytes, |cx| cx.base_namespace(), &mut exprs)) {
        return Ok(Stage0::Halt);
    }
    // R_LoadProfile(R_OpenSysInitFile(), baseNSenv): the system profile,
    // in the base namespace, the same way; a file that does not open is no
    // profile (setup_Rmainloop's next steps, the locks, .OptRequireMethods,
    // the site and user profiles, .First.sys and the JIT, are L5's boot)
    if let Ok(bytes) = robigo_inputs::read(home.join("library/base/R/Rprofile"))
        && !repl_file(cx, &bytes, |cx| cx.base_namespace(), &mut exprs)
    {
        return Ok(Stage0::Halt);
    }
    lock_base(cx).map_err(|e| failed(cx, e))?;
    Ok(Stage0::Done { exprs, stubs })
}

/// `PrintGreeting`: a blank line, `PrintVersion_part_1`, and the notices on
/// the licence, the contributors and help, to stdout (`Rprintf`). robigo
/// translates no message, so these are GNU R's in English.
// R: version.c:PrintGreeting
pub fn print_greeting(cx: &mut Cx) {
    let Some(v) = robigo_rtbuiltins::version::print_version_part_1() else {
        return;
    };
    let text = format!(
        "\n{v}\n\
R is free software and comes with ABSOLUTELY NO WARRANTY.\n\
You are welcome to redistribute it under certain conditions.\n\
Type 'license()' or 'licence()' for distribution details.\n\n\
R is a collaborative project with many contributors.\n\
Type 'contributors()' for more information and\n\
'citation()' on how to cite R or R packages in publications.\n\n\
Type 'demo()' for some demos, 'help()' for on-line help, or\n\
'help.start()' for an HTML browser interface to help.\n\
Type 'q()' to quit R.\n\n"
    );
    cx.rprintf(text.as_bytes());
}

/// Replay `stage0`'s `stubs_for` definitions into `RtState::defs` while
/// restoring a start image (`restoring_defs == true`).
pub fn restore_stubs(cx: &mut Cx) {
    let st = crate::prims::state(cx);
    if st.defs.len() >= st.objs.len() {
        return;
    }
    let prims: Vec<&'static str> = robigo_rtbuiltins::names::PRIMITIVES.iter().map(|p| p.0).collect();
    let internals: Vec<&'static str> = robigo_rtbuiltins::names::INTERNALS.iter().map(|p| p.0).collect();
    let _ = stubs_for(cx, &prims, &internals);
}

/// What `setup_Rmainloop` does after the system profile and the locks,
/// as R_common_command_line's options leave it: whether to read the site
/// profile (`LoadSiteFile`) and the user's (`LoadInitFile`), and to restore
/// `.RData` (`RestoreAction`). `R_Quiet` is the isolate's ([`Cx::quiet`]).
#[derive(Clone, Copy, Debug)]
pub struct AfterProfile {
    pub site_file: bool,
    pub init_file: bool,
    pub restore: bool,
}

/// `setup_Rmainloop` after the system profile and the locks: the call of
/// `.OptRequireMethods()`, the site profile (`R_PROFILE`, else
/// `R_HOME/etc/Rprofile.site`) in the global environment, `.Library.site`
/// removed from it, the user's profile (`R_PROFILE_USER`, else
/// `./.Rprofile`, else `$HOME/.Rprofile`), `R_InitialData` (`.RData`
/// restored), then `.First()` and `.First.sys()`. Each runs inside its
/// own `SETJMP`: an error (in a profile, its parse too: R_ReplFile has no
/// jump of its own) is `check_session_exit`'s, false when R halts; with
/// `options(error)` or `options(catch.script.errors)` R goes on to the next
/// step, the rest of that profile not read. The greeting (unless
/// `R_Quiet`) comes before the site profile; the JIT's start is
/// [`init_jit`], after the deferred warnings.
// R: main.c:setup_Rmainloop, startup.c:R_OpenSiteFile, sys-unix.c:R_OpenInitFile,
// startup.c:R_RestoreGlobalEnv, saveload.c:R_RestoreGlobalEnvFromFile
/// Result of [`after_boundary1`]: whether the startup succeeded (`ok`) and
/// whether any site profile, user profile, `.RData`, or `.First` actually ran
/// (`ran_user_code`, which precludes capturing a Boundary-2 image).
#[derive(Clone, Copy, Debug)]
pub struct AfterBoundary1 {
    pub ok: bool,
    pub ran_user_code: bool,
}

pub fn after_profile(cx: &mut Cx, home: &Path, a: AfterProfile) -> bool {
    after_profile_with_boundary(cx, home, a, |_| {}).ok
}

/// Like [`after_profile`], invoking `on_boundary1` right after
/// `.OptRequireMethods()` completes (boundary 1 of start-image capture).
pub fn after_profile_with_boundary(
    cx: &mut Cx,
    home: &Path,
    a: AfterProfile,
    on_boundary1: impl FnOnce(&mut Cx),
) -> AfterBoundary1 {
    // .OptRequireMethods: found from the global environment, called in base
    if !call_startup(cx, b".OptRequireMethods", |cx| cx.global_env(), |cx| cx.base_env()) {
        return AfterBoundary1 { ok: false, ran_user_code: false };
    }
    // the start's first boundary (docs/namespace-snapshot.md): base, the
    // system profile and methods when it is a default package; the inputs
    // read so far written under ROBIGO_START_INPUTS
    if let Some(i) = cx.start_inputs() {
        i.boundary("methods", false);
    }
    on_boundary1(cx);
    after_boundary1(cx, home, a)
}

/// The second half of [`after_profile`], starting immediately after boundary 1
/// (`.OptRequireMethods()`): greeting, site profile, `.Library.site` removal,
/// user profile, `.RData`, `.First`, `.First.sys`. Used both by the normal
/// start and by a start-image hit loaded at boundary 1.
pub fn after_boundary1(cx: &mut Cx, home: &Path, a: AfterProfile) -> AfterBoundary1 {
    let mut ran_user_code = false;
    // R: main.c:setup_Rmainloop, `if(!R_Quiet) PrintGreeting();`
    if !cx.quiet() {
        print_greeting(cx);
    }
    // the file a set R_PROFILE or R_PROFILE_USER names (None: unset; an
    // empty value is no file): R_ExpandFileName's, whose warning, an error
    // under options(warn = 2), lands outside R_LoadProfile's SETJMP on the
    // one before it, check_session_exit's (Err(halts) when it does; going
    // on, that profile is not read)
    enum Named {
        Unset,
        File(Option<std::path::PathBuf>),
        Halt,
    }
    let named = |cx: &mut Cx, var: &str| -> Named {
        let Some(v) = robigo_inputs::var_os(var) else { return Named::Unset };
        if v.is_empty() {
            return Named::File(None);
        }
        let vb = robigo_rtcore::clib::os_bytes(v.as_os_str());
        match crate::connections::r_expand_file_name(cx, vb) {
            Ok(e) => Named::File(Some(robigo_rtcore::clib::path_from_bytes(&e).into_owned())),
            Err(e) => {
                cx.resolve_exit(e, None);
                if crate::repl::check_session_exit(cx) { Named::File(None) } else { Named::Halt }
            }
        }
    };
    // R_LoadProfile(fp, R_GlobalEnv) of a file that opens (R_fopen's NULL
    // is no profile, startup.c:115, sys-unix.c:77, main.c:723)
    let mut run = |cx: &mut Cx, f: Option<std::path::PathBuf>| -> bool {
        match f.and_then(|f| robigo_inputs::read(&f).ok()) {
            Some(bytes) => {
                ran_user_code = true;
                repl_file(cx, &bytes, |cx| cx.global_env(), &mut 0)
            }
            None => true,
        }
    };
    if a.site_file {
        let f = match named(cx, "R_PROFILE") {
            Named::Unset => Some(home.join("etc/Rprofile.site")),
            Named::File(f) => f,
            Named::Halt => return AfterBoundary1 { ok: false, ran_user_code },
        };
        if !run(cx, f) {
            return AfterBoundary1 { ok: false, ran_user_code };
        }
    }
    // the system profile's active binding for .Library.site in the global
    // environment goes (its writes in the site profile reached base's)
    let removed = cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, b".Library.site")?;
        let g = s.root(cx, cx.global_env());
        cx.remove_var_from_frame(sym, g)
    });
    if let Err(e) = removed {
        cx.resolve_exit(e, None);
        if !crate::repl::check_session_exit(cx) {
            return AfterBoundary1 { ok: false, ran_user_code };
        }
    }
    if a.init_file {
        let f = match named(cx, "R_PROFILE_USER") {
            Named::Unset => Some(std::path::PathBuf::from(".Rprofile"))
                .filter(|f| robigo_inputs::is_file(f))
                .or_else(|| robigo_inputs::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".Rprofile"))),
            Named::File(f) => f,
            Named::Halt => return AfterBoundary1 { ok: false, ran_user_code },
        };
        if !run(cx, f) {
            return AfterBoundary1 { ok: false, ran_user_code };
        }
    }
    // R_InitialData: R_RestoreGlobalEnvFromFile(".RData", R_Quiet)
    if a.restore {
        if robigo_inputs::is_file(Path::new(".RData")) {
            ran_user_code = true;
        }
        if !restore_global_env(cx, cx.quiet()) {
            return AfterBoundary1 { ok: false, ran_user_code };
        }
    }
    // Check whether `.First` is defined before invoking it so Boundary 2
    // never captures user `.First()` side effects.
    let has_first = cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, b".First").ok()?;
        let g = s.root(cx, cx.global_env());
        let o = s.out(cx);
        let r = o.root();
        cx.find_var(sym, g, o).ok()?;
        Some(r.bind(cx).sexp() != cx.unbound().sexp())
    });
    if has_first == Some(true) {
        ran_user_code = true;
    }
    // .First: found from and called in the global environment; .First.sys:
    // found in base's namespace, called in base
    let ok = call_startup(cx, b".First", |cx| cx.global_env(), |cx| cx.global_env())
        && call_startup(cx, b".First.sys", |cx| cx.base_namespace(), |cx| cx.base_env());
    AfterBoundary1 { ok, ran_user_code }
}

/// How `setup_Rmainloop`'s last step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitStart {
    /// The JIT is set up.
    Done,
    /// An error, and `check_session_exit` halted R.
    Halt,
    /// An error that `check_session_exit` let pass: `R_Suicide("unable
    /// to initialize the JIT\n")`, its message printed here (the caller
    /// exits with status 2, R_CleanUp(SA_SUICIDE, 2, 0): no warnings).
    Suicide,
}

/// `setup_Rmainloop`'s deferred warnings, after `.First.sys`: `warning(m)`
/// for each of `msgs` (`Rf_initialize_R`'s failed `setlocale`s), under
/// `.First.sys`'s `SETJMP`. True when they were all raised. Under
/// `options(warn = 2)` one is an error that lands on the top level, where
/// `check_session_exit` decides: a script halts (false: the caller writes
/// "Execution halted"); when R goes on (interactive, `options(error)`,
/// `options(catch.script.errors)`), it comes back after that `SETJMP`,
/// where `doneit` guards only `.First.sys`, and raises them all again from
/// the first: until they pass (an error handler that lowers `warn`), or
/// without end.
// R: main.c:setup_Rmainloop
pub fn deferred_warnings(cx: &mut Cx, msgs: &[String]) -> bool {
    // (none, as at almost every start: no top-level record to make)
    if msgs.is_empty() {
        return true;
    }
    loop {
        let ok = cx.scope(|cx, s| {
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            cx.repl_toplevel(g, base, |cx| msgs.iter().try_for_each(|m| cx.warning(m)))
                .expect("robigo: an exit that passed the top level")
        });
        if ok {
            return true;
        }
        if !crate::repl::check_session_exit(cx) {
            return false;
        }
    }
}

/// The last step of `setup_Rmainloop`: `R_init_jit_enabled()` inside its
/// own top-level `SETJMP` ([`crate::jit::init_jit_enabled`]).
// R: main.c:setup_Rmainloop
pub fn init_jit(cx: &mut Cx) -> JitStart {
    let ok = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, crate::jit::init_jit_enabled).expect("robigo: an exit that passed the top level")
    });
    if ok {
        JitStart::Done
    } else if !crate::repl::check_session_exit(cx) {
        JitStart::Halt
    } else {
        // R: unix/sys-std.c:Rstd_Suicide
        cx.reprintf(b"Fatal error: unable to initialize the JIT\n\n");
        JitStart::Suicide
    }
}

/// `R_findVar(name, from)`, and when it is a closure `eval(lang1(name),
/// rho)`, both inside one top-level `SETJMP` (repl.rs's `call_if_closure`,
/// `R_dot_Last`'s step): false when an error ended it and
/// `check_session_exit` says R halts.
fn call_startup(
    cx: &mut Cx,
    name: &[u8],
    from: for<'g> fn(&'g Cx) -> Ref<'g>,
    rho: for<'g> fn(&'g Cx) -> Ref<'g>,
) -> bool {
    let ok = cx.scope(|cx, s| {
        let f = s.root(cx, from(cx));
        let r = s.root(cx, rho(cx));
        crate::repl::call_if_closure(cx, name, f, r)
    });
    ok || crate::repl::check_session_exit(cx)
}

/// `R_RestoreGlobalEnvFromFile(name, quiet)`: `sys.load.image(name, quiet)`
/// evaluated in the global environment, as saveload.c builds it.
// R: saveload.c:R_RestoreGlobalEnvFromFile
pub fn restore_global_env_from_file(cx: &mut Cx, name: &[u8], quiet: bool) -> RResult<()> {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let call = s.out(cx);
        let callr = call.root();
        let f = s.out(cx);
        let fr = f.root();
        let o = s.out(cx);
        cx.scope(|cx, t| {
            let sym = cx.install_rooted(t, b"sys.load.image")?;
            cx.find_var(sym, g, f)?;
            if fr.bind(cx).sexp() == cx.unbound().sexp() {
                return Err(cx.error(
                    "robigo: restoring .RData without base's sys.load.image (R_LoadSavedData) is not implemented yet",
                ));
            }
            cx.build(call, |cx| {
                let q = cx.alloc_copy(&[robigo_rtcore::Lgl(quiet as i32)])?.finish().into();
                let nil = cx.nil();
                let args = cx.lcons(q, nil)?;
                let name = cx.mk_string(name, robigo_rtcore::Encoding::Native)?;
                let args = cx.lcons(name, args)?;
                cx.lcons(sym.bind(cx), args)
            })
        })?;
        crate::eval(cx, callr, g, o)
    })
}

/// `R_RestoreGlobalEnvFromFile(".RData", quiet)` inside its top-level
/// `SETJMP`: `sys.load.image(".RData", quiet)` evaluated in the global
/// environment, the call built as saveload.c builds it (base binds
/// `sys.load.image`, so GNU R's `R_LoadSavedData` branch is not taken
/// here; without it robigo-rt says so). False when an error ended it and
/// `check_session_exit` says R halts.
// R: saveload.c:R_RestoreGlobalEnvFromFile
fn restore_global_env(cx: &mut Cx, quiet: bool) -> bool {
    let ok = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| restore_global_env_from_file(cx, b".RData", quiet))
            .expect("robigo: an exit that passed the top level")
    });
    ok || crate::repl::check_session_exit(cx)
}

/// `R_ReplFile(fp, rho)` under its caller's top-level `SETJMP`
/// (`R_LoadProfile`'s, or `setup_Rmainloop`'s for base's file): the file's
/// statements one after another as `R_Parse1File` reads them (those before
/// a syntax error run), each evaluated in `rho` at the top level and
/// printed if visible, `exprs` counting them. An error, the parse's
/// included, lands on the `SETJMP`: the rest of the file is not read, and
/// the result is `check_session_exit`'s (false: R halts).
// R: main.c:R_LoadProfile, R_ReplFile
fn repl_file(cx: &mut Cx, bytes: &[u8], rho: for<'g> fn(&'g Cx) -> Ref<'g>, exprs: &mut usize) -> bool {
    // R_Parse1File reads the file with R_fgetc, which drops the CR of a
    // CR LF (a lone CR stays, and the lexer rejects it)
    let bytes = robigo_syntax::r_fgetc_lines(bytes);
    let bytes = &bytes[..];
    let text = robigo_syntax::lexable(bytes);
    let source = robigo_syntax::Source::new(&text, bytes);
    let arena = robigo_syntax::Arena::new();
    // parseError(R_NilValue, R_ParseError) of a grammar error, with the
    // failing statement's context; raiseLexError's condition (its
    // `(<input>:line:col)` suffix) and an R error as they are
    let message = |e: &robigo_syntax::ParseError, start: usize| match e.style {
        robigo_syntax::ErrorStyle::Grammar => robigo_syntax::format_parse_error_since(source, "", e, start),
        _ => crate::repl::parse_error_message(source, e),
    };
    // Parse every statement before evaluating so the parser's token buffer
    // (`Parser::toks`, ~75 KiB on base's Rprofile) is freed before base's
    // own allocations reach peak malloc (rt-startup's rdb-nojit bar).
    // Statements before a parse error still run first, and an error in an
    // earlier statement stops before the parse error is raised.
    let mut stmts = Vec::new();
    let mut parse_err = None;
    {
        let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
        let mut p = match robigo_syntax::parser::Parser::new(&arena, source) {
            Ok(p) => p.with_stack_check(&stack_ok),
            Err(e) => {
                crate::repl::parse_error_at_top_after(cx, &[], source, &e, &message(&e, 0));
                return crate::repl::check_session_exit(cx);
            }
        };
        // the lexer's warnings (R_Parse1File generates code: all of them), each
        // raised with the statement whose tokens it came from
        let lexed: Vec<(usize, String)> = p.warnings.iter().map(|w| (w.at as usize, w.message.clone())).collect();
        let between = |from: usize, to: usize| -> Vec<String> {
            lexed.iter().filter(|(at, _)| *at >= from && *at < to).map(|(_, m)| m.clone()).collect()
        };
        loop {
            // the statement's context starts where the last one ended
            let start = p.consumed_end();
            match p.program_n(1) {
                Ok(mut v) if !v.is_empty() => {
                    stmts.push((v.remove(0), between(start, p.consumed_end())));
                }
                Ok(_) => break,
                Err(e) => {
                    // the warnings of the tokens lexed by then (the raise
                    // site's frontier, as the console's parse counts them)
                    let frontier = p.error_frontier() + 1;
                    parse_err = Some((e, between(start, frontier), start));
                    break;
                }
            }
        }
    }
    let savestack = cx.pp_top();
    for (e, ws) in &stmts {
        *exprs += 1;
        if !repl_eval_toplevel(cx, e, None, ws, rho, savestack, (1, 0)) {
            return crate::repl::check_session_exit(cx);
        }
    }
    if let Some((e, ws, start)) = parse_err {
        crate::repl::parse_error_at_top_after(cx, &ws, source, &e, &message(&e, start));
        return crate::repl::check_session_exit(cx);
    }
    true
}

/// `setup_Rmainloop`'s locks right after the system profile: base's
/// namespace and its bindings (one set, shared with `baseenv()`), then
/// `baseenv()` itself, then `.Device` and `.Devices` unlocked again for
/// graphics.
// R: main.c:setup_Rmainloop
pub fn lock_base(cx: &mut Cx) -> RResult<()> {
    cx.scope(|cx, s| {
        let ns = s.root(cx, cx.base_namespace());
        cx.lock_environment(ns, true)?;
        let base = s.root(cx, cx.base_env());
        cx.lock_environment(base, false)?;
        for name in [&b".Device"[..], b".Devices"] {
            let sym = cx.install_rooted(s, name)?;
            cx.unlock_binding(sym, base)?;
        }
        Ok(())
    })?;
    // (robigo-rt's: the JIT routing's watch of base, before any user code)
    crate::purity::watch_base(cx)
}

/// The PARSE_OK body `R_ReplFile` and `Rf_ReplIteration` share, for one
/// parsed top-level expression: `R_PPStackTop = savestack`, then at the top
/// level `R_Visible = FALSE`, `eval(expr, rho)`, `.Last.value`, the value
/// printed by `PrintValueEnv(value, rho)` if visible, then the deferred
/// warnings (`PrintWarnings`). `warnings` are the parse's (the lexer's),
/// raised first. `pp` is the protections GNU R's loop holds
/// during the evaluation and during the print (robigo-rtcore's ppacct).
/// False when an error or top-level jump ended it (reported where it was
/// raised).
// R: main.c:Rf_ReplIteration, R_ReplFile
pub(crate) fn repl_eval_toplevel(
    cx: &mut Cx,
    expr: &robigo_syntax::Expr<'_>,
    src: Option<&[u8]>,
    warnings: &[String],
    rho: for<'g> fn(&'g Cx) -> Ref<'g>,
    savestack: i32,
    pp: (i32, i32),
) -> bool {
    // a C routine's imbalance does not outlive its statement
    cx.set_pp_top(savestack);
    cx.scope(|cx, s| {
        let e = s.out(cx);
        let er = e.root();
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let env = s.root(cx, rho(cx));
        let o = s.out(cx);
        let or = o.root();
        let mut was_displayed = false;
        // R_Toplevel, the session's record: the handler and restart stacks
        // kept (the global calling handlers last from one expression to the
        // next), and an error's jump lands on it
        let done = cx
            .repl_toplevel(g, base, |cx| {
                // the parse's objects are made at the top level
                // (R_Parse1Buffer, R_Parse1File), so an error there lands on it;
                // so are the lexer's warnings (`warning()`, no call), which
                // print with the statement's own
                warnings.iter().try_for_each(|w| cx.warning(w))?;
                match src {
                    Some(b) => {
                        crate::reader::lower_console(cx, b, expr, e)?;
                        cx.set_visible(false);
                        cx.r_busy(1)?;
                    }
                    None => {
                        crate::reader::lower_one(cx, expr, e)?;
                        cx.set_visible(false);
                    }
                }
                cx.with_pp_excess(pp.0, |cx| crate::eval(cx, er, env, o))?;
                cx.set_last_value(or)?;
                was_displayed = cx.visible();
                if was_displayed {
                    cx.with_pp_excess(pp.1, |cx| crate::print::print_value_env(cx, or, env))?;
                }
                Ok(())
            })
            .expect("robigo: an exit that passed the top level");
        if !done {
            // a jump to the top level: the error (or restart) reported
            // where it was raised
            return false;
        }
        crate::repl::print_warnings(cx);
        // R: main.c:410 — Rf_callToplevelHandlers(lastExpr, R_CurrentExpr, TRUE, wasDisplayed)
        crate::task_callbacks::call_toplevel_handlers(cx, er, or, true, was_displayed);
        true
    })
}
