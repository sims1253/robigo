//! GNU R's JIT decisions (docs/g3.md §6.1, §9.1): which closures GNU R runs
//! as byte code, and when it compiles them. Which profile a code object is
//! compiled for follows from them: the `Bc` profile for what GNU R runs by
//! `bcEval`, the `Eval` profile for what its AST interpreter runs.
//!
//! - **Installed byte code.** GNU R byte-compiles every closure of base when
//!   base is built (`_R_COMPILE_PKGS_=1`: `makebasedb.R` writes each closure
//!   through `R_cmpfun1`, serialize.c:1040). The closures base's database
//!   holds have that byte code as their bodies (BCODESXPs), which robigo-rt
//!   translates at their first call ([`crate::compile`]).
//! - **The JIT.** A closure GNU R has not compiled is checked at every call
//!   (`R_CheckJIT`, eval.c:1569, from `R_execClosure`): by its score
//!   ([`score`], `JIT_score`), its environment and `R_JIT_STRATEGY`, it is
//!   compiled now, marked `MAYBEJIT` (compiled at its next call) or `NOJIT`
//!   (never). Compiling (`R_cmpfun`, eval.c:1849) first looks in the JIT
//!   cache for code of an identical body compiled for a compatible
//!   environment ([`Cache`]).
//! - **Code that compiled code makes.** A closure made by compiled code is
//!   compiled (cmp.R compiles a nested `function`'s body with its creator's,
//!   `MAKECLOSURE`); a promise made by compiled code holds byte code
//!   (`MAKEPROM`). A top-level loop evaluated in the global environment is
//!   compiled as it starts (`R_compileAndExecute`, eval.c:1928).
//!
//! # State
//!
//! A closure's `NOJIT` and `MAYBEJIT` are its gp bits 5 and 6 (GNU R's,
//! which `duplicate` copies, duplicate.c:309-310). Whether GNU R holds its
//! body as byte code is robigo's mark [`robigo_heap::extra::closure::BYTECODE`] in
//! the header (a closure robigo-rt compiles keeps its source body, where GNU
//! R's holds a BCODESXP): set when the closure is compiled,
//! copied by `duplicate` with the body (GNU R's copy shares the BCODESXP),
//! cleared by `environment<-` (builtin.c:323-325, which keeps the two gp
//! bits). The compiled code itself is the closure's code object in its 4th
//! word, compiled by the `Bc` profile with cmp.R's decisions at the moment
//! GNU R compiles ([`crate::compile`]).
//!
//! # Settings
//!
//! From the variables GNU R reads: `R_ENABLE_JIT` (the JIT level, default
//! 3; 0 is off), `R_JIT_STRATEGY` (0-4), `R_MIN_JIT_SCORE` (default 50) and
//! `R_DISABLE_BYTECODE` (no byte code at all, installed code included),
//! each parsed as C's `atoi`, once when the evaluator is installed (an
//! isolate without base, a test's, keeps them). Starting R, the JIT is off
//! while R starts ([`at_startup`]) and set up at the end of
//! `setup_Rmainloop` ([`init_jit_enabled`]).
//!
//! # The compiler
//!
//! Which compiler a JIT compile uses is robigo's switch `ROBIGO_RT_COMPILER`
//! ([`Compiler`], the council's ruling of 2026-12-01 on #1029): the routing
//! (`auto`, the default: robigo-rt's Rust compiler, V2, for a compile it
//! proves pure, GNU R's own path for any other, [`crate::purity`]),
//! robigo-rt's Rust compiler for every compile (`v2`), or GNU R's own path
//! for every compile (`always`): `compiler:::tryCmpfun` for a closure and
//! `compiler:::tryCompile` for a top-level loop, whose byte code robigo-rt
//! then translates. `ROBIGO_JIT_STATS` counts the compiles of each kind and
//! the hand-offs by reason ([`Stats`]); `ROBIGO_JIT_HANDOFF_REPORT` writes
//! each hand-off to a file.

#![allow(unsafe_code)]

use crate::ir::Profile;
use crate::prims;
use robigo_heap::types::*;
use robigo_heap::{Sexp, extra};
use robigo_rtcore::{Args, Cx, Out, RResult, Ref, Root};

/// `loadCompilerNamespace()`: the compiler package's namespace, loaded if
/// it is not yet.
// R: eval.c:loadCompilerNamespace
fn load_compiler_namespace(cx: &mut Cx) -> RResult<()> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        crate::ns::find_namespace(cx, b"compiler", o)
    })
}

/// `checkCompilerOptions(jitEnabled)`: `compiler:::checkCompilerOptions(
/// jitEnabled)` in base, `R_Visible` kept.
// R: eval.c:checkCompilerOptions
fn check_compiler_options(cx: &mut Cx, jit_enabled: i32) -> RResult<()> {
    let vis = cx.visible();
    cx.scope(|cx, s| {
        let tc = cx.install_rooted(s, b":::")?;
        let pk = cx.install_rooted(s, b"compiler")?;
        let fs = cx.install_rooted(s, b"checkCompilerOptions")?;
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let f = cx.lang3(tc.bind(cx), pk.bind(cx), fs.bind(cx))?;
                let a = cx.alloc_copy(&[jit_enabled])?.finish().into();
                cx.lang2(f, a)
            })
        })?;
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        crate::eval(cx, call, base, o)
    })?;
    cx.set_visible(vis);
    Ok(())
}

/// `R_cmpfun1(fun)`: `compiler:::tryCmpfun(fun)` evaluated in base, into
/// `out` (the compiled closure, or `fun` itself where the compile failed),
/// `R_Visible` kept; a full collection (`R_gc()`) when its body is not byte
/// code (GNU R's remedy for a compile that failed for want of memory).
/// What serialize's `R_compile_pkgs` compiles a closure by.
// R: eval.c:R_cmpfun1
pub fn cmpfun1(cx: &mut Cx, fun: Root<'_>, out: Out<'_>) -> RResult<()> {
    let vis = cx.visible();
    let val = out.root();
    cx.scope(|cx, s| {
        let tc = cx.install_rooted(s, b":::")?;
        let pk = cx.install_rooted(s, b"compiler")?;
        let fs = cx.install_rooted(s, b"tryCmpfun")?;
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let f = cx.lang3(tc.bind(cx), pk.bind(cx), fs.bind(cx))?;
                cx.lang2(f, fun.bind(cx))
            })
        })?;
        let base = s.root(cx, cx.base_env());
        crate::eval(cx, call, base, out)
    })?;
    // SAFETY: a rooted value; a closure's body is its CDR.
    let bc = unsafe {
        let v = val.bind(cx).sexp();
        v.typ() == CLOSXP && v.cdr().typ() == BCODESXP
    };
    if !bc {
        crate::fin::gc(cx);
    }
    cx.set_visible(vis);
    Ok(())
}

/// The settings while R starts: `R_jit_enabled` 0 ("has to be 0 during R startup"),
/// `R_compile_pkgs` and `R_disable_bytecode` 0; the strategy and minimum
/// score as `R_CheckJIT`'s first call reads them, at base's first closure
/// call, the JIT still off (so `R_ENABLE_JIT=1` does not pick
/// `STRATEGY_NO_SMALL`). [`init_jit_enabled`] sets the rest at the end of
/// `setup_Rmainloop`.
// R: Defn.h (R_jit_enabled, R_compile_pkgs, R_disable_bytecode); eval.c:R_CheckJIT
pub fn at_startup(cx: &mut Cx) {
    let get = |n: &str| robigo_inputs::var_os(n).map(|v| atoi(v.as_encoded_bytes()));
    let st = prims::state(cx);
    st.jit.set(Config::from_vars(Some(0), get("R_JIT_STRATEGY"), get("R_MIN_JIT_SCORE"), None));
    st.compile_pkgs.set(0);
}

/// `R_init_jit_enabled()`, the last step of `setup_Rmainloop`: base's
/// `.ArgsEnv` promise forced; `R_ENABLE_JIT` (default 3) read, and when it
/// is not 0 the compiler's namespace loaded and `checkCompilerOptions`
/// called before the level is set; then `_R_COMPILE_PKGS_` (unless
/// `compilePKGS` set it) and `R_DISABLE_BYTECODE`. (`R_CHECK_CONSTANTS`:
/// robigo-rt does not check byte-code constants.)
// R: eval.c:R_init_jit_enabled
pub fn init_jit_enabled(cx: &mut Cx) -> RResult<()> {
    cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, b".ArgsEnv")?;
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        crate::eval(cx, sym, base, o)
    })?;
    crate::compile::crosscheck_deferred(cx)?;
    let get = |n: &str| robigo_inputs::var_os(n).map(|v| atoi(v.as_encoded_bytes()));
    let val = get("R_ENABLE_JIT").unwrap_or(3);
    // (the routing arms its watch of the compiler only on a namespace this
    // init loads: crate::purity::watch)
    // SAFETY: the registry, a live environment; a read allocates nothing.
    let loaded = unsafe { crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), b"compiler") };
    let fresh = matches!(loaded, Ok(None));
    if val != 0 {
        load_compiler_namespace(cx)?;
        check_compiler_options(cx, val)?;
    }
    crate::purity::watch(cx, fresh)?;
    let st = prims::state(cx);
    let mut cfg = st.jit.get();
    cfg.level = val;
    if st.compile_pkgs.get() <= 0
        && let Some(v) = get("_R_COMPILE_PKGS_")
    {
        st.compile_pkgs.set((v > 0) as i32);
    }
    if !cfg.disable_bytecode
        && let Some(v) = get("R_DISABLE_BYTECODE")
    {
        cfg.disable_bytecode = v > 0;
    }
    st.jit.set(cfg);
    crate::compile::crosscheck_deferred(cx)
}

/// `.Internal(enableJIT(level))`: the old level; a level of 0 or more is
/// set (above 0 after loading the compiler) once the compiler's options
/// allow it, a negative one only queries.
// R: eval.c:do_enablejit
pub fn do_enablejit(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), "enableJIT", 1, true)?;
    let old = prims::state(cx).jit.get().level;
    let new = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    if new >= 0 {
        if new > 0 {
            load_compiler_namespace(cx)?;
        }
        check_compiler_options(cx, new)?;
        let st = prims::state(cx);
        let mut cfg = st.jit.get();
        cfg.level = new;
        st.jit.set(cfg);
    }
    cx.build_scalar(out, old)
}

/// `.Internal(compilePKGS(enable))`: the old `R_compile_pkgs`; the new one
/// set (the compiler loaded when it is TRUE).
// R: eval.c:do_compilepkgs
pub fn do_compilepkgs(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), "compilePKGS", 1, true)?;
    let old = prims::state(cx).compile_pkgs.get();
    let new = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 0));
    if new != i32::MIN && new != 0 {
        load_compiler_namespace(cx)?;
    }
    prims::state(cx).compile_pkgs.set(new);
    cx.build_scalar(out, robigo_rtcore::Lgl(old))
}

/// `NOJIT_MASK` (Defn.h:373) and `MAYBEJIT_MASK` (Defn.h:376).
pub use robigo_heap::gp::closure::{MAYBEJIT as MAYBEJIT_MASK, NOJIT as NOJIT_MASK};

// R: eval.c, the JIT strategies
pub const STRATEGY_NO_SMALL: i32 = 0;
pub const STRATEGY_TOP_SMALL_MAYBE: i32 = 1;
pub const STRATEGY_ALL_SMALL_MAYBE: i32 = 2;
pub const STRATEGY_NO_SCORE: i32 = 3;
pub const STRATEGY_NO_CACHE: i32 = 4;

/// GNU R's JIT settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, robigo_rtcore::Persist)]
pub struct Config {
    /// `R_jit_enabled`.
    pub level: i32,
    /// `jit_strategy`.
    pub strategy: i32,
    /// `MIN_JIT_SCORE` (and `LOOP_JIT_SCORE`, which is the same).
    pub min_score: i32,
    /// `R_disable_bytecode`.
    pub disable_bytecode: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config { level: 3, strategy: STRATEGY_TOP_SMALL_MAYBE, min_score: 50, disable_bytecode: false }
    }
}

impl Config {
    /// The settings from the process environment, as GNU R reads them.
    // R: eval.c:R_init_jit_enabled; R_CheckJIT's first call
    pub fn from_env() -> Config {
        let get = |n: &str| robigo_inputs::var_os(n).map(|v| atoi(v.as_encoded_bytes()));
        Config::from_vars(get("R_ENABLE_JIT"), get("R_JIT_STRATEGY"), get("R_MIN_JIT_SCORE"), get("R_DISABLE_BYTECODE"))
    }

    /// The settings for these variables' values (None: unset).
    pub fn from_vars(
        enable: Option<i32>,
        strategy: Option<i32>,
        min_score: Option<i32>,
        disable: Option<i32>,
    ) -> Config {
        let level = enable.unwrap_or(3);
        let dflt = if level == 1 { STRATEGY_NO_SMALL } else { STRATEGY_TOP_SMALL_MAYBE };
        let strategy = match strategy {
            Some(v) if (0..=4).contains(&v) => v,
            _ => dflt,
        };
        Config { level, strategy, min_score: min_score.unwrap_or(50), disable_bytecode: disable.is_some_and(|v| v > 0) }
    }
}

/// Which compiler a JIT compile uses: `ROBIGO_RT_COMPILER`, read once when
/// the evaluator is installed. A closure's compile follows `R_execClosure`
/// and `R_cmpfun` either way (the JIT cache first, `R_jit_enabled` 0 during
/// the compile); what compiles on a cache miss is the switch's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Compiler {
    /// robigo-rt's Rust compiler (V2) for every JIT compile, decided where
    /// robigo-rt decides it before step 2 (before the call's arguments are
    /// matched).
    V2,
    /// The routing of the council's ruling (2026-12-01, step 3, #1029): V2
    /// for a compile it proves pure, cmp.R for any other
    /// ([`crate::purity`]), decided where GNU R decides it
    /// ([`check_in_call`]).
    #[default]
    Auto,
    /// GNU R's: every JIT compile is cmp.R's (`R_cmpfun1`'s `tryCmpfun`,
    /// `R_compileExpr`'s `tryCompile`), its byte code translated.
    Always,
}

impl Compiler {
    /// `ROBIGO_RT_COMPILER`'s compiler: `auto` (also when unset or empty),
    /// `v2` or `always`. Panics on any other value: a typo must not choose
    /// a compiler silently.
    pub fn from_env() -> Compiler {
        Compiler::parse(robigo_inputs::var_os("ROBIGO_RT_COMPILER").as_deref())
    }

    /// [`Compiler::from_env`]'s reading of the value, as bytes: one that is
    /// not UTF-8 is unknown too.
    fn parse(v: Option<&std::ffi::OsStr>) -> Compiler {
        match v.map(std::ffi::OsStr::as_encoded_bytes) {
            None | Some(b"auto" | b"") => Compiler::Auto,
            Some(b"v2") => Compiler::V2,
            Some(b"always") => Compiler::Always,
            Some(other) => panic!(
                "robigo: ROBIGO_RT_COMPILER={:?} is none of \"v2\", \"auto\" and \"always\"",
                String::from_utf8_lossy(other)
            ),
        }
    }

    /// Whether a JIT compile that misses the cache is cmp.R's whatever it
    /// is (`Auto` routes each).
    #[inline]
    pub fn cmp_r(self) -> bool {
        self == Compiler::Always
    }

    /// Whether the JIT decides a closure's compile where GNU R does, in the
    /// call's record with its arguments matched ([`check_in_call`]): when
    /// any compile may be cmp.R's.
    #[inline]
    pub fn checks_in_call(self) -> bool {
        self != Compiler::V2
    }
}

/// `f`, a routed compile of a top-level loop, with `R_jit_enabled` 0 as
/// `R_compileAndExecute` has it around `R_compileExpr`, set back after it
/// (not when an exit leaves the compile: GNU R's longjmp skips it).
// R: eval.c:R_compileAndExecute
pub(crate) fn routed<T>(cx: &mut Cx, f: impl FnOnce(&mut Cx) -> RResult<T>) -> RResult<T> {
    let jit = &prims::state(cx).jit;
    let old_enabled = jit.get().level;
    jit.set(Config { level: 0, ..jit.get() });
    let r = f(cx)?;
    let jit = &prims::state(cx).jit;
    jit.set(Config { level: old_enabled, ..jit.get() });
    Ok(r)
}

/// Count a routed compile V2 finished ([`Stats`]): a closure's or a loop's.
pub(crate) fn count_pure(cx: &Cx, closure: bool) {
    if let Some(s) = &prims::state(cx).jit_stats {
        let c = if closure { &s.pure_closures } else { &s.pure_loops };
        c.set(c.get() + 1);
    }
}

/// Count a routed compile handed to cmp.R for `why` ([`Stats`]), and write
/// it to `ROBIGO_JIT_HANDOFF_REPORT`'s file when that is set: one line,
/// the script (the process's first argument) and the reason, tab-separated,
/// appended in one write.
pub(crate) fn count_handoff(cx: &Cx, why: crate::purity::Reason) {
    let Some(s) = &prims::state(cx).jit_stats else { return };
    let c = &s.handoffs[why.index()];
    c.set(c.get() + 1);
    report_line(s, why.name());
}

/// A V2 compile for the `Bc` profile that no routing decided, made under
/// `ROBIGO_RT_COMPILER=auto` without a forced profile ([`Stats`]): at
/// `site`, `closure` (a closure whose kept code is gone, recompiled from
/// its source: [`crate::compile::compile_closure_bc`]) or `promise` (a
/// promise's code compiled lazily: [`crate::compile::compile`]). Such a
/// compile may evaluate a fold the classifier did not prove pure (#1029's
/// class), so none may happen: each is a line `unrouted-SITE` of
/// `ROBIGO_JIT_HANDOFF_REPORT`'s file, which rt-ci's census fails on, and
/// a `debug_assert!` failure.
pub(crate) fn count_unrouted(cx: &Cx, site: &'static str) {
    let st = prims::state(cx);
    if !crate::purity::routes(st) || st.forced.is_some() {
        return;
    }
    if let Some(s) = &st.jit_stats {
        s.unrouted.set(s.unrouted.get() + 1);
        report_line(s, &format!("unrouted-{site}"));
    }
    debug_assert!(false, "robigo: an unrouted V2 compile ({site}) under ROBIGO_RT_COMPILER=auto");
}

/// The script path passed to this process (the first non-option argument, or
/// the argument after `--`), for diagnostic reports.
pub(crate) fn script_arg() -> std::ffi::OsString {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        let b = a.as_encoded_bytes();
        if b == b"--args" {
            return std::ffi::OsString::new();
        }
        if b == b"-e" || b == b"-f" {
            let _ = args.next();
            continue;
        }
        if b == b"--" {
            return args.next().unwrap_or_default();
        }
        if !b.starts_with(b"-") {
            return a;
        }
    }
    std::ffi::OsString::new()
}

/// A line of `ROBIGO_JIT_HANDOFF_REPORT`'s file, when it is set: the script
/// (the process's first non-option argument) and `what`, tab-separated,
/// appended in one write.
fn report_line(s: &Stats, what: &str) {
    if let Some(path) = &s.report {
        use std::io::Write;
        let script = script_arg();
        let mut line = script.as_encoded_bytes().to_vec();
        line.push(b'\t');
        line.extend_from_slice(what.as_bytes());
        line.push(b'\n');
        let f = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), path, false);
        if let Err(e) = f.and_then(|mut f| f.write_all(&line)) {
            panic!("robigo: ROBIGO_JIT_HANDOFF_REPORT {}: {e}", path.display());
        }
    }
}

/// Count a translation of installed byte code (a BCODESXP body: base's,
/// a package's, or cmp.R's from a hand-off or `always`).
pub(crate) fn count_translation(cx: &Cx) {
    if let Some(s) = &prims::state(cx).jit_stats {
        s.translations.set(s.translations.get() + 1);
    }
}

/// `ROBIGO_JIT_STATS`'s counts: the JIT's compiles by cmp.R (calls of
/// `tryCmpfun` for a closure, of `tryCompile` for a top-level loop),
/// whatever their outcome; the routed compiles V2 finished, the ones cmp.R
/// declines without a trace, the hand-offs by reason; the translations of
/// byte code; written to stderr when R ends ([`stats_report`]).
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Routed closure compiles V2 finished (cache misses).
    pub pure_closures: std::cell::Cell<u64>,
    /// Routed top-level loop compiles V2 finished.
    pub pure_loops: std::cell::Cell<u64>,
    /// Routed compiles handed to cmp.R, by [`crate::purity::Reason::index`].
    pub handoffs: [std::cell::Cell<u64>; crate::purity::Reason::ALL.len()],
    /// Translations of byte code a closure's BODY holds.
    pub translations: std::cell::Cell<u64>,
    /// `ROBIGO_JIT_HANDOFF_REPORT`'s file.
    pub report: Option<std::path::PathBuf>,
    /// `R_cmpfun1` calls from `R_cmpfun` (cache misses).
    pub closures: std::cell::Cell<u64>,
    /// `R_compileExpr` calls from `R_compileAndExecute`.
    pub loops: std::cell::Cell<u64>,
    /// robigo-rt's own lazy compiles for the `Bc` profile
    /// ([`crate::compile::compile`]; the ruling's point 5c): of an
    /// expression compiled code holds as byte code and robigo-rt keeps as
    /// source, a promise's code or code bcEval runs in place (a subscript,
    /// a builtin's argument in a complex assignment). GNU R has none
    /// (cmp.R compiles that code with its closure's), so under
    /// [`Compiler::Always`] the count says whether the path is dead. An
    /// AST `eval` (cmp.R's own calls among them) is not counted.
    pub promise_codes: std::cell::Cell<u64>,
    /// V2 compiles for the `Bc` profile no routing decided under `auto`
    /// ([`count_unrouted`]): none may happen.
    pub unrouted: std::cell::Cell<u64>,
}

impl Stats {
    /// The counts, when `ROBIGO_JIT_STATS` is set and not empty or `0`, or
    /// `ROBIGO_JIT_HANDOFF_REPORT` names a file.
    pub fn from_env() -> Option<Stats> {
        let report = robigo_inputs::var_os("ROBIGO_JIT_HANDOFF_REPORT").filter(|v| !v.is_empty()).map(Into::into);
        let on = matches!(robigo_inputs::var_os("ROBIGO_JIT_STATS"), Some(v) if !v.is_empty() && v != "0");
        (on || report.is_some()).then(|| Stats { report, ..Stats::default() })
    }
}

/// `ROBIGO_JIT_STATS`'s report, when it is set: one line.
pub fn stats_report(cx: &Cx) -> Option<String> {
    if !matches!(robigo_inputs::var_os("ROBIGO_JIT_STATS"), Some(v) if !v.is_empty() && v != "0") {
        return None;
    }
    let s = prims::state(cx).jit_stats.as_ref()?;
    let (c, l, p) = (s.closures.get(), s.loops.get(), s.promise_codes.get());
    let (pc, pl) = (s.pure_closures.get(), s.pure_loops.get());
    let h: u64 = s.handoffs.iter().map(|c| c.get()).sum();
    let mut by = String::new();
    for r in crate::purity::Reason::ALL {
        let n = s.handoffs[r.index()].get();
        if n > 0 {
            by.push_str(&format!(" {} {n}", r.name()));
        }
    }
    Some(format!(
        "robigo: ROBIGO_JIT_STATS: cmp.R compiles {}: closures {c}, loops {l}; V2 compiles {}: closures {pc}, \
         loops {pl}; hand-offs {h}:{by}; translations {}; promise codes compiled {p}; unrouted {}\n",
        c + l,
        pc + pl,
        s.translations.get(),
        s.unrouted.get(),
    ))
}

/// `R_compile_pkgs` as `R_init_jit_enabled` sets it: `_R_COMPILE_PKGS_`
/// above 0 is TRUE, any other value FALSE, unset FALSE.
// R: eval.c:R_init_jit_enabled
pub fn compile_pkgs_from_env() -> i32 {
    match robigo_inputs::var_os("_R_COMPILE_PKGS_") {
        Some(v) => (atoi(v.as_encoded_bytes()) > 0) as i32,
        None => 0,
    }
}

/// C's `atoi`: optional blanks, a sign, the digits that follow; 0 if none.
fn atoi(s: &[u8]) -> i32 {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let neg = i < s.len() && s[i] == b'-';
    if i < s.len() && matches!(s[i], b'-' | b'+') {
        i += 1;
    }
    let mut n: i64 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        n = (n * 10 + (s[i] - b'0') as i64).min(i64::from(i32::MAX) + 1);
        i += 1;
    }
    let n = if neg { -n } else { n };
    n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

// ---- closure state ----------------------------------------------------------------

/// Whether GNU R holds closure `f`'s body as byte code.
///
/// # Safety
/// `f` is a live closure.
#[inline(always)]
pub unsafe fn compiled(f: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { f.extra() & extra::closure::BYTECODE != 0 }
}

/// GNU R's JIT state of a closure, as `R_CheckJIT` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not compiled, no mark: the JIT decides at its next call.
    Unseen,
    /// `MAYBEJIT`: compiled at its next call.
    Maybe,
    /// `NOJIT`: never compiled.
    No,
    /// Its body is byte code.
    Compiled,
}

/// The JIT state of closure `f` (None for anything else).
pub fn state(f: Ref<'_>) -> Option<State> {
    if f.sexptype() != CLOSXP {
        return None;
    }
    let x = f.sexp();
    // SAFETY: a `Ref` is live.
    let (c, gp) = unsafe { (compiled(x), x.gp()) };
    Some(if c {
        State::Compiled
    } else if gp & NOJIT_MASK != 0 {
        State::No
    } else if gp & MAYBEJIT_MASK != 0 {
        State::Maybe
    } else {
        State::Unseen
    })
}

/// Whether closure `f`'s body is byte code: robigo's mark ([`compiled`]),
/// or a BCODESXP body (`bcClose`, cmp.R's `cmpfun`) not yet run.
pub fn is_compiled(f: Ref<'_>) -> bool {
    // SAFETY: a `Ref` is live.
    f.sexptype() == CLOSXP && (unsafe { compiled(f.sexp()) } || bytecode_body(f))
}

/// Closure `f`'s BODY.
fn body_of(f: Ref<'_>) -> Ref<'_> {
    match f.view() {
        robigo_rtcore::View::Closure(c) => c.body(),
        _ => unreachable!("robigo: the body of a closure"),
    }
}

/// Whether `f` is a closure whose BODY is a BCODESXP.
#[inline]
pub fn bytecode_body(f: Ref<'_>) -> bool {
    matches!(f.view(), robigo_rtcore::View::Closure(c) if c.body().sexptype() == BCODESXP)
}

/// Closure `f` is compiled, its code `code` (a `Bc` closure code object for
/// its formals): GNU R's `SET_BODY(fun, BODY(val))` (eval.c:1903).
///
/// # Safety
/// `f` is a live closure and `code` a live code object of the same heap.
pub unsafe fn set_compiled(f: Sexp, code: Sexp) {
    // SAFETY: the caller's contract; the 4th word is traced.
    unsafe {
        f.set_extra(f.extra() | extra::closure::BYTECODE);
        f.set_aux(code);
    }
}

/// `SET_BODY(s, R_ClosureExpr(s))`: closure `f`'s body is its source again
/// (`environment<-`, builtin.c:323-325); `NOJIT` and `MAYBEJIT` stay.
///
/// # Safety
/// `f` is a live closure.
pub unsafe fn decompile(cx: &Cx, f: Sexp) {
    // SAFETY: the caller's contract.
    unsafe {
        if compiled(f) {
            f.set_extra(f.extra() & !extra::closure::BYTECODE);
            f.set_aux(cx.nil().sexp());
        }
    }
}

/// `R_CheckJIT(fun)`: true when the call about to run closure `f`'s body
/// compiles it first. Sets `MAYBEJIT` or `NOJIT` as GNU R does.
///
/// # Safety
/// `f` is a live closure of `cx`'s isolate.
// R: eval.c:R_CheckJIT
pub unsafe fn check(cx: &Cx, cfg: &Config, f: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let gp = f.gp();
        // TYPEOF(body) != BCODESXP: a byte-code BODY (cmp.R's, the cache's,
        // even of a version bcEval runs as its source) is never compiled
        // again; robigo's mark stands for one robigo-rt keeps as source
        if cfg.level > 0 && !compiled(f) && f.cdr().typ() != BCODESXP && !cfg.disable_bytecode && gp & NOJIT_MASK == 0 {
            if gp & MAYBEJIT_MASK != 0 {
                // "function marked as MAYBEJIT the first time now seen
                // twice, so go ahead and compile"
                f.set_gp(gp & !MAYBEJIT_MASK);
                return true;
            }
            if cfg.strategy == STRATEGY_NO_SCORE || cfg.strategy == STRATEGY_NO_CACHE {
                return true;
            }
            let s = score(cx, f.cdr(), cfg.min_score);
            if cfg.strategy == STRATEGY_ALL_SMALL_MAYBE && s < cfg.min_score {
                f.set_gp(gp | MAYBEJIT_MASK);
                return false;
            }
            if f.tag() == cx.global_env().sexp() {
                // "top level functions are only compiled if score is high
                // enough"
                if s < cfg.min_score {
                    let bit = if cfg.strategy == STRATEGY_TOP_SMALL_MAYBE { MAYBEJIT_MASK } else { NOJIT_MASK };
                    f.set_gp(gp | bit);
                    return false;
                }
                return true;
            }
            // "only compile non-top-level function if score is high enough
            // and seen twice"
            f.set_gp(gp | if s < cfg.min_score { NOJIT_MASK } else { MAYBEJIT_MASK });
            return false;
        }
        false
    }
}

/// Read-only predicate matching [`check`]: true iff `check(cx, cfg, f)` would
/// return `true` for closure `f` right now, without mutating `f`'s JIT flags.
///
/// # Safety
/// `f` is a live closure of `cx`'s isolate.
// R: eval.c:R_CheckJIT
pub unsafe fn would_compile(cx: &Cx, cfg: &Config, f: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let gp = f.gp();
        if cfg.level > 0 && !compiled(f) && f.cdr().typ() != BCODESXP && !cfg.disable_bytecode && gp & NOJIT_MASK == 0 {
            if gp & MAYBEJIT_MASK != 0 || cfg.strategy == STRATEGY_NO_SCORE || cfg.strategy == STRATEGY_NO_CACHE {
                return true;
            }
            if f.tag() == cx.global_env().sexp() {
                return score(cx, f.cdr(), cfg.min_score) >= cfg.min_score;
            }
        }
        false
    }
}

/// `JIT_score(e)`: a call's score is one plus its arguments' (an `if`'s
/// the larger of its branches'), a loop's `LOOP_JIT_SCORE`, anything else 1.
///
/// # Safety
/// `e` is live.
// R: eval.c:JIT_score
pub unsafe fn score(cx: &Cx, e: Sexp, loop_score: i32) -> i32 {
    let st = prims::state(cx);
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract; the walk only reads.
    unsafe {
        if e.typ() != LANGSXP {
            return 1;
        }
        let fun = e.car();
        // CADR, CADDR with CAR(R_NilValue) = R_NilValue
        let nth = |mut l: Sexp, n: usize| {
            for _ in 0..n {
                if l == nil {
                    return nil;
                }
                l = l.cdr();
            }
            if l == nil { nil } else { l.car() }
        };
        if fun == st.syms.if_ {
            let cons = score(cx, nth(e, 1), loop_score);
            let alt = score(cx, nth(e, 2), loop_score);
            return cons.max(alt);
        }
        if fun == st.syms.for_ || fun == st.syms.while_ || fun == st.syms.repeat {
            return loop_score;
        }
        let mut s: i32 = 1;
        let mut a = e.cdr();
        while a != nil && matches!(a.typ(), LISTSXP | LANGSXP | DOTSXP) {
            s = s.wrapping_add(score(cx, a.car(), loop_score));
            a = a.cdr();
        }
        s
    }
}

/// The profile closure `op`'s body runs in at this call, deciding GNU R's
/// JIT state first (`R_execClosure`'s `R_CheckJIT` and `R_cmpfun`): `Bc`
/// for a closure whose body GNU R holds as byte code (compiled now if the
/// JIT says so), else `Eval`. A forced profile (`ROBIGO_RT_PROFILE`) is the
/// profile of every code object, and GNU R's state is not tracked.
///
/// When the JIT's compiles are cmp.R's ([`Compiler::Always`]) the decision
/// is not made here, before the call's arguments are matched, but where
/// GNU R makes it, in each call's record with its frame made: the closure
/// is marked ([`extra::closure::JIT_CHECK`], which stays), and its calls
/// run it as it is (`Eval`) unless [`check_in_call`] decides otherwise
/// there.
// R: eval.c:R_execClosure
pub fn closure_profile(cx: &mut Cx, op: Root<'_>) -> RResult<Profile> {
    // the JIT state is a closure's gp bits: never another object's (NULL's
    // would be every isolate's, H5)
    assert_eq!(op.bind(cx).sexptype(), CLOSXP, "robigo: the JIT profile of an object that is not a closure");
    let st = prims::state(cx);
    if let Some(p) = st.forced {
        return Ok(p);
    }
    let cfg = st.jit.get();
    let f = op.bind(cx).sexp();
    // SAFETY: a rooted closure.
    unsafe {
        if compiled(f) {
            return Ok(if cfg.disable_bytecode { Profile::Eval } else { Profile::Bc });
        }
        if bytecode_body(op.bind(cx)) {
            // bcEval, or its fallback to the source (R_disable_bytecode, a
            // version mismatch)
            let bc = robigo_rtbuiltins::bytecode::version_ok(body_of(op.bind(cx)));
            return Ok(if cfg.disable_bytecode || !bc { Profile::Eval } else { Profile::Bc });
        }
        if st.compiler.get().checks_in_call() {
            // R_CheckJIT where R_execClosure calls it: check_in_call
            if f.gp() & NOJIT_MASK == 0 {
                f.set_extra(f.extra() | extra::closure::JIT_CHECK);
            }
            return Ok(Profile::Eval);
        }
        if !check(cx, &cfg, f) {
            return Ok(Profile::Eval);
        }
    }
    crate::jitcache::cmpfun(cx, op, cfg.strategy)?;
    // SAFETY: as above.
    Ok(if unsafe { compiled(op.bind(cx).sexp()) } { Profile::Bc } else { Profile::Eval })
}

/// `R_execClosure`'s JIT decision for a call of closure `op` marked by
/// [`closure_profile`] ([`Compiler::Always`]), whose code is `code`, made
/// in the call's record with the arguments matched and the frame made, as
/// GNU R makes it before the body runs, from the closure's state then:
/// `R_CheckJIT`, and when it says compile, `R_cmpfun` with
/// `R_jit_enabled` 0, set back after it. There is no cleanup: an exit that
/// leaves the compile (an error of R code it runs that cmp.R does not
/// catch, a jump to an outer handler or restart) leaves the JIT off, as
/// GNU R's longjmp skips the restore (eval.c:2340-2349). Then the body
/// `R_execClosure` reads, BODY(op) now: when it is byte code (compiled by
/// this call, by the cache, or by another call while this one matched its
/// arguments: a warning's handler that calls the closure) and its code
/// ([`crate::call::closure_code`]: its translation, or bcEval's fallback
/// to the source for a version it does not run) is not `code`, that code,
/// fresh and kept by the closure; else None, and the call runs `code`.
///
/// The mark is the closure's, not the call's, so it stays: each call of a
/// marked closure decides here for itself, and none takes another's
/// decision. The frame `rho` was made for `code`'s shape, as GNU R's one
/// `newrho` serves both. So that a call that compiles its closure (a
/// loop's only call) does not read every variable by name, the routed
/// compile gives the new code that shape when it has the same symbols
/// ([`crate::code::adopt_shape`]); code of another shape (a cache hit, a
/// translation) runs as a copy whose slot indices are the frame's
/// ([`crate::code::indexed_for`]).
// R: eval.c:R_execClosure, R_CheckJIT, R_cmpfun
#[cold]
#[inline(never)]
pub fn check_in_call(cx: &mut Cx, op: Root<'_>, code: Root<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    let f = op.bind(cx).sexp();
    let st = prims::state(cx);
    if st.forced.is_some() {
        return Ok(None);
    }
    let cfg = st.jit.get();
    // SAFETY: a rooted closure.
    if unsafe { check(cx, &cfg, f) } {
        let jit = &st.jit;
        let old_enabled = cfg.level;
        jit.set(Config { level: 0, ..jit.get() });
        crate::jitcache::cmpfun_in_frame(cx, op, cfg.strategy, Some(rho))?;
        let jit = &prims::state(cx).jit;
        jit.set(Config { level: old_enabled, ..jit.get() });
    }
    let deferred = code.bind(cx).sexp() == cx.nil().sexp();
    // SAFETY: a rooted closure.
    if !deferred && !(unsafe { compiled(op.bind(cx).sexp()) } || bytecode_body(op.bind(cx))) {
        return Ok(None);
    }
    let now = crate::call::closure_code(cx, op)?;
    if !deferred && now == code.bind(cx).sexp() {
        return Ok(None);
    }
    // SAFETY: a rooted environment and the closure's live code object.
    let other = unsafe { cx.frame_shape_raw(rho.bind(cx).sexp()).filter(|&s| !crate::code::has_shape(now, s)) };
    if other.is_none() {
        return Ok(Some(now));
    }
    cx.scope(|cx, s| {
        // SAFETY: the closure's code object, live.
        let now = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(now, cx) });
        cx.retry_alloc(|cx| {
            // SAFETY: rooted objects, read again after a collection; the
            // frame's shape is a slot frame's (it does not change).
            unsafe {
                let shape = cx.frame_shape_raw(rho.bind(cx).sexp()).expect("robigo: a slot frame's shape");
                crate::code::indexed_for(cx, now.bind(cx).sexp(), shape)
            }
        })
        .map(Some)
    })
}

/// `R_compileAndExecute(call, rho)`'s compile when the JIT's compiles are
/// cmp.R's ([`Compiler::Always`]): `R_jit_enabled` 0 while `R_compileExpr`
/// runs `compiler:::tryCompile`, set back before the byte code runs (not
/// when an exit leaves the compile: GNU R's longjmp skips it); the code of
/// its byte code ([`crate::compile::bytecode_code`]: its translation, made
/// for `rho`; for byte code of a version bcEval does not run, the code of
/// its source expression, bcEval's fallback), or None when cmp.R leaves the loop uncompiled (`tryCompile`
/// returns the call), which then runs as it is.
// R: eval.c:R_compileAndExecute (eval.c:1928-1946)
#[cold]
#[inline(never)]
pub fn compile_top_loop(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    if let Some(s) = &prims::state(cx).jit_stats {
        s.loops.set(s.loops.get() + 1);
    }
    cx.scope(|cx, s| {
        let jit = &prims::state(cx).jit;
        let old_enabled = jit.get().level;
        jit.set(Config { level: 0, ..jit.get() });
        let o = s.out(cx);
        let code = o.root();
        compile_expr(cx, call, rho, o)?;
        let jit = &prims::state(cx).jit;
        jit.set(Config { level: old_enabled, ..jit.get() });
        if code.bind(cx).sexptype() != BCODESXP {
            return Ok(None);
        }
        // bcEval(code, rho): its translation, or, for byte code it does not
        // run (another version), its fallback, the source evaluated
        if !robigo_rtbuiltins::bytecode::version_ok(code.bind(cx)) {
            let src = s.root(cx, robigo_rtbuiltins::bytecode::expr(cx, code.bind(cx)));
            return crate::compile::compile(cx, src, rho, Profile::Eval).map(Some);
        }
        crate::compile::bytecode_code(cx, code, rho).map(Some)
    })
}

/// `R_compileExpr(expr, rho)`: `compiler:::tryCompile(quote(expr), rho,
/// NULL, R_getCurrentSrcref())` evaluated in base, into `out` (byte code,
/// or the expression where cmp.R fails), `R_Visible` kept.
///
/// INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the
/// 2026-12-02 tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md):
/// `R_getCurrentSrcref()` is `R_Srcref`, which robigo-rt leaves NULL until
/// S3 lands its writers (`do_eval`, `do_begin`, `eval`'s save and
/// restore, `applyClosure`, bcEval's `srcrefsIndex`) with its readers
/// (traceback, `sys.call`, error locations) together; GNU R passes the
/// srcref of the statement running (`tests/rt/srcref/`).
// R: eval.c:R_compileExpr, R_getCurrentSrcref
pub(crate) fn compile_expr(cx: &mut Cx, expr: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let vis = cx.visible();
    let r = cx.scope(|cx, s| {
        let tc = cx.install_rooted(s, b":::")?;
        let pk = cx.install_rooted(s, b"compiler")?;
        let fs = cx.install_rooted(s, b"tryCompile")?;
        let quote = cx.install_rooted(s, b"quote")?;
        let srcref = s.root(cx, cx.srcref());
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let f = cx.lang3(tc.bind(cx), pk.bind(cx), fs.bind(cx))?;
                let q = cx.lang2(quote.bind(cx), expr.bind(cx))?;
                // lang5(fcall, qexpr, rho, R_NilValue, srcref)
                let nil = cx.nil();
                let tail = cx.cons(srcref.bind(cx), nil)?;
                let tail = cx.cons(nil, tail)?;
                let tail = cx.cons(rho.bind(cx), tail)?;
                let tail = cx.cons(q, tail)?;
                cx.lcons(f, tail)
            })
        })?;
        let base = s.root(cx, cx.base_env());
        crate::eval(cx, call, base, out)
    });
    // (on both paths, as conditions.rs's eval_keep_vis)
    cx.set_visible(vis);
    r
}

/// Whether a top-level loop `do_for`, `do_while` or `do_repeat` meets in
/// `rho` is compiled and run as byte code (`R_compileAndExecute`): the JIT
/// level is above 2, byte code is enabled and `rho` is the global
/// environment (the caller has checked the loop's function is base's).
// R: eval.c:do_for, do_while, do_repeat
pub fn compiles_top_loop(cx: &Cx, rho: Ref<'_>) -> bool {
    let st = prims::state(cx);
    st.forced.is_none()
        && st.jit.get().level > 2
        && !st.jit.get().disable_bytecode
        && !rho.rdebug()
        && rho.sexp() == cx.global_env().sexp()
}

/// `environment(fun) <- env`: a closure gets `env` as its environment (a
/// copy of it, when it may be shared or the call is not an assignment's),
/// its body its source again if it was compiled (`NOJIT` and `MAYBEJIT`
/// stay); anything else gets `env` as its `.Environment` attribute.
// R: builtin.c:do_envirgets
pub fn do_envirgets(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "environment<-", 2, false)?;
    let res = out.root();
    out.set(cx, args.get(cx, 0));
    cx.scope(|cx, sc| {
        let mut env = sc.root(cx, args.get(cx, 1));
        if env.bind(cx).sexptype() == OBJSXP && env.bind(cx).is_s4() {
            if let Some(e) = robigo_rtbuiltins::attrib::simple_as_environment(env.bind(cx)) {
                env = sc.root(cx, e);
            }
        }
        let et = env.bind(cx).sexptype();
        let (is_env, is_null) = (et == ENVSXP, et == NILSXP);
        let st = res.bind(cx).sexptype();
        if st == CLOSXP && (is_env || is_null) {
            if is_null {
                return Err(cx.error("use of NULL environment is defunct"));
            }
            let s = res.bind(cx);
            if cx.shared(s) || (!call.bind(cx).is_assignment_call() && cx.referenced(s)) {
                // "this copies but does not duplicate args or code"
                let x = sc.root(cx, s);
                let o = res.reset(cx);
                cx.duplicate(x, o)?;
            }
            if bytecode_body(res.bind(cx)) {
                // "switch to interpreted version if compiled":
                // SET_BODY(s, R_ClosureExpr(s))
                let src = sc.root(cx, robigo_rtbuiltins::bytecode::expr(cx, body_of(res.bind(cx))));
                // SAFETY: a rooted closure and its source: BODY is its cdr,
                // the store keeps counts and the barrier.
                unsafe { res.bind(cx).sexp().set_cdr(src.bind(cx).sexp()) };
            }
            let f = res.bind(cx).sexp();
            // SAFETY: a rooted closure and a rooted environment: CLOENV is
            // its tag, the store keeps counts and the barrier.
            unsafe {
                decompile(cx, f);
                f.set_tag(env.bind(cx).sexp());
            }
            return Ok(());
        }
        if !(is_env || is_null) {
            return Err(cx.error("replacement object is not an environment"));
        }
        if !is_null && matches!(st, BUILTINSXP | SPECIALSXP) {
            // "temporary, to become error()"
            return cx.warning("setting environment(<primitive function>) is not possible and trying it is deprecated");
        }
        // setAttrib(s, R_DotEnvSymbol, env)
        let name = sc.out(cx);
        let nr = name.root();
        cx.build(name, |cx| Ok(cx.install(b".Environment")?.as_ref()))?;
        if is_null {
            return cx.remove_attrib(res, nr);
        }
        if st == NILSXP {
            return Err(cx.error("attempt to set an attribute on NULL"));
        }
        cx.install_attrib(res, nr, env)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoi_is_cs() {
        assert_eq!(atoi(b"3"), 3);
        assert_eq!(atoi(b"  -2x"), -2);
        assert_eq!(atoi(b"+7"), 7);
        assert_eq!(atoi(b""), 0);
        assert_eq!(atoi(b"abc"), 0);
        assert_eq!(atoi(b"99999999999"), i32::MAX);
    }

    #[test]
    fn settings_follow_r_check_jit() {
        assert_eq!(Config::from_vars(None, None, None, None), Config::default());
        // level 1: no small functions compiled
        assert_eq!(Config::from_vars(Some(1), None, None, None).strategy, STRATEGY_NO_SMALL);
        // an out-of-range strategy is the default one
        assert_eq!(Config::from_vars(None, Some(7), None, None).strategy, STRATEGY_TOP_SMALL_MAYBE);
        assert_eq!(Config::from_vars(None, Some(-1), None, None).strategy, STRATEGY_TOP_SMALL_MAYBE);
        assert_eq!(Config::from_vars(None, Some(4), None, None).strategy, STRATEGY_NO_CACHE);
        assert_eq!(Config::from_vars(None, None, Some(10), None).min_score, 10);
        assert!(Config::from_vars(None, None, None, Some(1)).disable_bytecode);
        assert!(!Config::from_vars(None, None, None, Some(0)).disable_bytecode);
        assert_eq!(Config::from_vars(Some(0), None, None, None).level, 0);
    }

    /// #1110: `closure_frame_shape` collects quoted assignment targets
    /// (`"total" <- ...`, `"x"[1] <- ...`) alongside symbol and `for` targets
    /// so deferred first calls preserve fixed frame slots for native loops.
    #[test]
    fn closure_frame_shape_includes_quoted_targets() {
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);
        cx.scope(|cx, s| {
            let parsed = s.out(cx);
            let parsed_r = parsed.root();
            crate::lower::parse(
                cx,
                r#"f <- function(n) { "total" <- 0L; "arr"[1] <- 1L; for (i in 1:n) "total" <- total + i; total }"#,
                parsed,
            )
            .expect("parse");
            let global = s.root(cx, cx.global_env());
            let expr_r = s.root(cx, parsed_r.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
            let out = s.out(cx);
            crate::eval::eval(cx, expr_r, global, out).expect("eval");
            let sym = cx.install(b"f").expect("install");
            let sym_r = s.root(cx, sym.as_ref());
            let f_out = s.out(cx);
            let f_r = f_out.root();
            cx.find_var_in_frame3(global, sym_r, true, f_out).expect("lookup");
            let sh = cx
                .retry_alloc(|cx| {
                    // SAFETY: `f_r` roots a live closure of `cx`'s isolate.
                    unsafe { crate::compile::closure_frame_shape(cx, f_r.bind(cx).sexp()) }
                })
                .expect("shape");
            // SAFETY: `sh` is a fresh live VECSXP of symbols; nothing allocates
            // while reading its elements.
            let syms: Vec<Sexp> =
                unsafe { (0..sh.std_len() as usize).map(|i| *(sh.std_data() as *const Sexp).add(i)).collect() };
            for expected in [b"n".as_slice(), b"total", b"arr", b"i", b"*tmp*"] {
                let s = cx.install(expected).expect("install").as_ref().sexp();
                assert!(syms.contains(&s), "shape missing {:?}", std::str::from_utf8(expected));
            }
        });
    }

    /// #1110: `would_compile` is a read-only predicate that matches `check`'s
    /// boolean decision across strategies, levels, flags, and environments
    /// without mutating the closure's `gp` bits.
    #[test]
    fn would_compile_matches_check() {
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);
        cx.scope(|cx, s| {
            let parsed = s.out(cx);
            let parsed_r = parsed.root();
            crate::lower::parse(
                cx,
                "f_big <- function(x) { a <- x + 1L; b <- a * 2L; c <- b - 1L; a + b + c }; f_small <- function(x) x",
                parsed,
            )
            .expect("parse");
            let global = s.root(cx, cx.global_env());
            let n = parsed_r.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
            for i in 0..n {
                let expr_r = s.root(cx, parsed_r.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                let out = s.out(cx);
                crate::eval::eval(cx, expr_r, global, out).expect("eval");
            }
            let get_fn = |cx: &mut Cx, name: &[u8]| {
                let sym = cx.install(name).expect("install");
                let sym_r = s.root(cx, sym.as_ref());
                let out = s.out(cx);
                let out_r = out.root();
                cx.find_var_in_frame3(global, sym_r, true, out).expect("lookup");
                out_r
            };
            let f_big = get_fn(cx, b"f_big");
            let f_small = get_fn(cx, b"f_small");
            let base = cx.base_env().sexp();
            for f_root in [f_big, f_small] {
                for level in [0, 1, 2, 3] {
                    for strategy in [
                        STRATEGY_NO_SMALL,
                        STRATEGY_TOP_SMALL_MAYBE,
                        STRATEGY_ALL_SMALL_MAYBE,
                        STRATEGY_NO_SCORE,
                        STRATEGY_NO_CACHE,
                    ] {
                        for disable_bytecode in [false, true] {
                            for gp_init in [0u16, MAYBEJIT_MASK, NOJIT_MASK] {
                                for top in [true, false] {
                                    let cfg = Config { level, strategy, min_score: 10, disable_bytecode };
                                    let f = f_root.bind(cx).sexp();
                                    // SAFETY: `f` is a rooted closure of `cx`'s isolate.
                                    unsafe {
                                        let saved_env = f.tag();
                                        let saved_gp = f.gp();
                                        f.set_tag(if top { global.bind(cx).sexp() } else { base });
                                        f.set_gp(gp_init);
                                        let peek = would_compile(cx, &cfg, f);
                                        assert_eq!(f.gp(), gp_init, "would_compile must not mutate gp");
                                        let actual = check(cx, &cfg, f);
                                        assert_eq!(
                                            peek, actual,
                                            "mismatch for level={level} strategy={strategy} disable={disable_bytecode} gp={gp_init:#x} top={top}"
                                        );
                                        f.set_gp(saved_gp);
                                        f.set_tag(saved_env);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod compiler_switch_tests {
    use super::Compiler;
    use std::ffi::OsStr;

    #[test]
    fn the_switch_reads_its_three_names_and_defaults_to_auto() {
        assert_eq!(Compiler::parse(None), Compiler::Auto);
        assert_eq!(Compiler::parse(Some(OsStr::new(""))), Compiler::Auto);
        assert_eq!(Compiler::parse(Some(OsStr::new("auto"))), Compiler::Auto);
        assert_eq!(Compiler::parse(Some(OsStr::new("v2"))), Compiler::V2);
        assert_eq!(Compiler::parse(Some(OsStr::new("always"))), Compiler::Always);
    }

    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[should_panic(expected = "ROBIGO_RT_COMPILER=\"V2\" is none of")]
    fn an_unknown_name_panics() {
        Compiler::parse(Some(OsStr::new("V2")));
    }

    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "ROBIGO_RT_COMPILER=\"v\u{fffd}2\" is none of")]
    fn a_value_that_is_not_utf8_panics_too() {
        use std::os::unix::ffi::OsStrExt;
        Compiler::parse(Some(OsStr::from_bytes(b"v\xff2")));
    }

    #[cfg(windows)]
    #[test]
    #[should_panic(expected = "ROBIGO_RT_COMPILER=\"v\u{fffd}2\" is none of")]
    fn a_value_that_is_not_utf8_panics_too_windows() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        // Unpaired UTF-16 surrogate -> invalid UTF-8 on Windows
        let s = OsString::from_wide(&['v' as u16, 0xD800, '2' as u16]);
        Compiler::parse(Some(s.as_os_str()));
    }
}
