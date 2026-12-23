//! robigo-rt: G3's runtime (`docs/g3.md`): the evaluator and its two
//! profiles, contexts and unwinding, S3 dispatch, the condition system and
//! GNU R's start of base.
//!
//! # The evaluator (V1)
//!
//! One engine (§9.1): every call is compiled to the IR ([`ir`]) and run by
//! the VM ([`vm`]) over the isolate's value stack; there is no AST
//! interpreter. The compiler ([`compile`]) reproduces `eval.c`'s observable
//! behaviour in the `Eval` profile (functions found at run time behind
//! guards, GNU R's evaluation count and depth per evaluation point) and
//! bcEval's in the `Bc` profile. [`install`] makes an isolate's evaluator:
//! the primitives (B1's builtins and the VM's specials) bound in base, its
//! state, and the hooks (`eval`, `apply`, `force`) that code below `rt`
//! calls back through.
//!
//! # Base and the top level (L1)
//!
//! [`reader`] parses source text into language objects (`R_ParseVector`
//! for C callers, no srcrefs); [`base`] is GNU R's start of base: names.c's
//! primitives and internals robigo-rt lacks bound as "not implemented yet",
//! then `R_HOME`'s `library/base/R/base` (baseloader.R, which binds base
//! lazily from `base.rdb`) and the profiles; [`repl`] is Rscript's top level (the
//! console loop, printing through [`print`], error and warning reports),
//! which the `robigo-rt` binary runs.
//!
//! # Serialization and lazy-load databases (M3's L1)
//!
//! [`serialize`] is serialize.c: the formats, `WriteItem` and `ReadItem`,
//! the persistent-name hooks, `saveRDS`/`readRDS`'s internals and the
//! lazy-load database's (`lazyLoadDBfetch`, which base's databases are read
//! through). [`connections`] is the part of connections.c they need: the
//! isolate's connection table, `file`, `gzfile`, `gzcon` and `close`.
//!
//! The `robigo` binary does not depend on this crate (`scripts/rt-ci.py`
//! checks it), which is why pull requests that touch only the runtime's
//! crates run CI's `rt` slice.

#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![deny(unsafe_code)]

mod apply;
pub mod args;
mod assign;
pub mod base;
mod bcassign;
mod bind;
pub mod builtin;
mod call;
mod call_fn;
pub mod cenv;
pub mod code;
pub mod compile;
pub mod conditions;
pub mod connections;
pub mod dap;
pub mod debug;
mod declare;
pub mod deparse;
pub mod dispatch;
pub mod dispatch_log;
mod early;
pub mod eval;
pub mod feedback;
pub mod fin;
pub mod fold;
mod format;
pub mod frame_profile;
pub mod framestate;
pub mod g6probe;
pub mod history;
mod inline;
pub mod inspect;
mod intrinsic;
pub mod ir;
pub mod jit;
pub mod jitcache;
mod line_edit;
pub mod links;
pub mod lower;
pub mod memory;
mod missing;
pub mod native_jit;
mod ns;
pub mod ops;
pub mod parse_cond;
pub mod platform;
pub mod prims;
pub mod print;
pub mod printarray;
pub mod prof;
pub mod purity;
pub mod rconn;
pub mod reader;
pub mod ref_eval;
pub mod repl;
pub mod s4;
pub mod search;
pub mod serialize;
pub use serialize::fuzz_decode as rds_fuzz_decode;
pub mod source;
mod specials;
pub mod task_callbacks;
pub use specials::substitute_sexp;
pub(crate) mod srcref;
mod tailcall;
mod tcache;
pub mod witness;
/// The translation cache's writer: its files, written at the end of the
/// session that translated for it (`ROBIGO_TRANSLATION_CACHE_WRITE`).
/// Where a translation-cache file's build ID begins (its header's
/// layout): what a test damages to make a file another build's.
pub use tcache::format::BUILD_ID_AT as TRANSLATION_CACHE_BUILD_ID_AT;
pub use tcache::{
    fuzz_decode as translation_cache_fuzz_decode, mismatches as translation_cache_mismatches,
    report as report_translation_cache, restore_registry as restore_tcache_registry,
    snapshot_registry as snapshot_tcache_registry, verifying_all as verifying_translation_cache,
    write_files as write_translation_cache, writing as writing_translation_cache,
};
mod util;
pub mod vm;

/// The D9 deaths the evaluators that run compiled code outside the VM make
/// under `ROBIGO_POISON_DEAD` (tests/poison.rs).
#[cfg(feature = "poison-dead")]
#[doc(hidden)]
pub use early::poison_deaths;

use robigo_rtcore::Cx;

// (the apply hook by name: E6's cost probe, tests/hook_cost.rs)
pub use call::apply_hook;
pub use eval::eval;
pub use ir::Profile;

/// Make `cx`'s isolate an R session's: the primitives the VM knows bound
/// in base (and the `.Internal`s as their symbols' INTERNAL), the
/// evaluator's hooks installed (`eval`, `apply`, `force`), the profile `ROBIGO_RT_PROFILE`
/// forces on every code object (`eval` or `bc`; unset: GNU R's decisions,
/// [`jit`], with GNU R's JIT settings from the environment). Panics on any
/// other value of the variable.
pub fn install(cx: &mut Cx) {
    let forced = match robigo_inputs::var("ROBIGO_RT_PROFILE").as_deref() {
        Ok("eval") => Some(Profile::Eval),
        Ok("bc") => Some(Profile::Bc),
        Ok("") | Err(_) => None,
        Ok(other) => panic!("robigo: ROBIGO_RT_PROFILE={other:?} is neither \"eval\" nor \"bc\""),
    };
    install_with(cx, forced);
}

/// `ROBIGO_NUMERIC`'s policy (`exact` when unset or empty). Panics on any
/// other value: the CLI has refused it already (exit 2), so only an
/// embedder that skips the CLI gets here with one.
pub fn numeric_policy_from_env() -> robigo_rtcore::NumericPolicy {
    let v = robigo_inputs::var_os("ROBIGO_NUMERIC").unwrap_or_default();
    let v = v.as_encoded_bytes();
    robigo_rtcore::NumericPolicy::parse(v)
        .unwrap_or_else(|| panic!("robigo: {}", robigo_rtcore::NumericPolicy::unknown("ROBIGO_NUMERIC", v)))
}

fn retry_torture_from_env() -> bool {
    match robigo_inputs::var("ROBIGO_RETRY_TORTURE").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_RETRY_TORTURE={other:?} is neither \"0\" nor \"1\""),
    }
}

/// [`install`] with the profile given (tests run both).
pub fn install_with(cx: &mut Cx, forced: Option<Profile>) {
    // the parser's reads of the environment (`_R_USE_PIPEBIND_`) through
    // robigo-inputs, which records them (robigo-syntax, published, does not
    // depend on it); the first isolate's install sets it for the process
    robigo_syntax::set_env_reader(|name| robigo_inputs::var(name).ok());
    let syms = prims::Syms::new(cx);
    let ref_eval = match robigo_inputs::var("ROBIGO_REF_EVAL").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_REF_EVAL={other:?} is neither \"0\" nor \"1\""),
    };
    let materialize = match robigo_inputs::var("ROBIGO_MATERIALIZE").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_MATERIALIZE={other:?} is neither \"0\" nor \"1\""),
    };
    let no_inline = match robigo_inputs::var("ROBIGO_NO_INLINE").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_NO_INLINE={other:?} is neither \"0\" nor \"1\""),
    };
    let no_inplace = match robigo_inputs::var("ROBIGO_NO_INPLACE").as_deref() {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(other) => panic!("robigo: ROBIGO_NO_INPLACE={other:?} is neither \"0\" nor \"1\""),
    };
    cx.set_no_inplace(no_inplace);
    cx.set_numeric_policy(numeric_policy_from_env());
    let retry_torture = retry_torture_from_env();
    // (refused without its feature, and with ROBIGO_FAIL_ALLOC_AT); held
    // with the heap's torture when the embedder holds it (robigo-rt's front
    // end under ROBIGO_TORTURE_AFTER_START=1), armed where the program under
    // test starts ([`arm_torture_after_start`]): never held by an embedder
    // that does not arm
    let after_start = cx.torture_held();
    if retry_torture && after_start {
        // held, but refused now as it would be (no feature, or
        // ROBIGO_FAIL_ALLOC_AT too): its setter's checks, then off until
        // arm_torture_after_start
        cx.set_retry_torture(true);
        cx.set_retry_torture(false);
    } else {
        cx.set_retry_torture(retry_torture);
    }
    let cond = conditions::CondState::new(cx);
    let defs = prims::base_defs();
    // (a later name for the same symbol replaces the earlier)
    let mut by_sym = prims::BySym::default();
    let (objs, names) = prims::make_prims(cx, &defs, 0, &mut by_sym, prims::Policy::Replace);
    let native_jit_cfg = native_jit::Config::from_env();
    cx.set_native_loop_mask(native_jit::loop_mask(native_jit_cfg));
    cx.set_ext(prims::RtState {
        forced,
        ref_eval: std::cell::Cell::new(ref_eval),
        jit: std::cell::Cell::new(jit::Config::from_env()),
        compile_pkgs: std::cell::Cell::new(jit::compile_pkgs_from_env()),
        read_item_depth: std::cell::Cell::new((0, 0)),
        jit_cache: Default::default(),
        syms,
        defs,
        objs,
        names,
        by_sym,
        running_finalizers: std::cell::Cell::new(false),
        retry_held: std::cell::Cell::new(retry_torture && after_start),
        materialize: std::cell::Cell::new(materialize),
        inline: std::cell::Cell::new(!no_inline),
        inline_runs: std::cell::Cell::new(0),
        early_bytecode: std::cell::Cell::new(true),
        inline_writes: Default::default(),
        tagbuf: Default::default(),
        cond: std::rc::Rc::new(cond),
        links: Default::default(),
        assign_fns: Default::default(),
        folds: Default::default(),
        scratch: Default::default(),
        cfg_scratch: Default::default(),
        compile_warnings: Default::default(),
        tcache: Default::default(),
        compiler: std::cell::Cell::new(jit::Compiler::from_env()),
        jit_stats: jit::Stats::from_env(),
        routing_baseline: Default::default(),
        early_baseline: Default::default(),
        watched_fetches: Default::default(),
        witness: witness::Witness::from_env(),
        console_input: std::cell::Cell::new(std::ptr::null_mut()),
        crosscheck_deferred: Default::default(),
        part_host: Default::default(),
        native_jit_cfg: std::cell::Cell::new(native_jit_cfg),
        native_hot: Default::default(),
        feedback: feedback::FeedbackVector::new(),
        restoring_defs: std::cell::Cell::new(false),
        intrinsics: crate::intrinsic::Cache::new(),
        checkpoints: Default::default(),
        active_native: std::cell::Cell::new(std::ptr::null()),
        frame_profile_active: std::cell::Cell::new(false),
        prof_active: std::cell::Cell::new(false),
    });
    g6probe::enable_from_env(cx);
    // the connection table, lazy-load databases' cache (L1), and S4 state
    cx.set_ext(connections::Connections::new());
    cx.set_ext(repl::ConsoleStdin::default());
    cx.set_ext(serialize::RdbCache::default());
    cx.set_ext(s4::S4State::default());
    // Install evaluator, condition-system, dispatch, and gettext hooks in one
    // typed assembly step (preserving any native-DLL hooks already installed).
    install_runtime_hooks(cx, ref_eval);
    // `.Options` in base (options.c's InitOptions; the system profile,
    // which the start runs later, sets the rest)
    robigo_rtbuiltins::options::init_options(cx).expect("robigo: no room for the options");
    // `.Machine` (machine.c's Init_R_Machine, over machar) and `.Platform`
    // (platform.c's Init_R_Platform) in base
    // R: platform.c:Init_R_Variables (.Machine, then .Platform)
    platform::init_machine(cx).expect("robigo: no room for .Machine");
    platform::init(cx).expect("robigo: no room for .Platform");
    robigo_rtbuiltins::platform::set_soft_versions(cx, env!("ROBIGO_LIBDEFLATE_VERSION"), pcre2_version_string);
    // the message domains (main.c's BindDomain, in setup_Rmainloop); its
    // failure is R_Suicide's (stdout this early, status 2)
    if let Err(msg) = robigo_rtbuiltins::errors::bind_domain(cx) {
        println!("Fatal error: {msg}");
        // R_Suicide's R_CleanUp(SA_SUICIDE, 2, 0): an embedding
        // application's ptr_R_CleanUp, and the temporary directory
        // InitTempDir made goes too
        repl::start_clean_up(cx, repl::SaveAction::Suicide, 2);
    }
}

/// `EncodeString(c, 0, 0, Rprt_adj_none)` of a string's bytes (which may
/// hold NULs), at the isolate's locale: the hook rtcore's messages use
/// (mkCharLenCE's "embedded nul in string").
// R: printutils.c:EncodeString
fn encode_string_hook(cx: &robigo_rtcore::Cx, b: &[u8], enc: robigo_rtcore::Encoding) -> Vec<u8> {
    use robigo_rtcore::Encoding;
    let e = match enc {
        Encoding::Native => robigo_text::Enc::Native,
        Encoding::Utf8 => robigo_text::Enc::Utf8,
        Encoding::Latin1 => robigo_text::Enc::Latin1,
        Encoding::Bytes => robigo_text::Enc::Bytes,
    };
    // (a "bytes" string is read up to its first NUL: EncodeString's
    // `strlen(CHAR(s))`)
    let b = if enc == Encoding::Bytes { &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())] } else { b };
    let mut pp = robigo_text::PrintParams::DEFAULT;
    pp.locale = robigo_rtbuiltins::text::ctype(cx.locale());
    let mut out = Vec::new();
    robigo_text::string::encode_string(
        &mut out,
        Some(robigo_text::Str::new(b, e)),
        0,
        0,
        robigo_text::string::Justify::None,
        false,
        &pp,
    );
    out
}

/// Turn `ROBIGO_MATERIALIZE` mode on or off for later calls (tests run both
/// modes in one process).
pub fn set_materialize(cx: &mut Cx, on: bool) {
    prims::state(cx).materialize.set(on);
}

/// The compiler of later JIT compiles (`ROBIGO_RT_COMPILER`'s choice): for
/// a session without base's R code and the compiler package, which only V2
/// can compile in (tests).
pub fn set_compiler(cx: &mut Cx, c: jit::Compiler) {
    prims::state(cx).compiler.set(c);
}

/// Turn pure-closure inlining on or off for later calls (`ROBIGO_NO_INLINE`;
/// tests compare both).
pub fn set_inline(cx: &mut Cx, on: bool) {
    prims::state(cx).inline.set(on);
}

/// Turn early evaluation of a translated call's promise code on or off (for
/// tests: the counts a force makes must not differ).
pub fn set_early_bytecode(cx: &mut Cx, on: bool) {
    prims::state(cx).early_bytecode.set(on);
}

/// The calls run inline so far (for tests).
pub fn inline_runs(cx: &Cx) -> u64 {
    prims::state(cx).inline_runs.get()
}

/// Define a builtin in base (until B1's registry): `name` bound to a new
/// primitive whose function is `f`, with names.c's `eval` column and
/// `arity`. For embedders and tests.
pub fn define_builtin(cx: &mut Cx, name: &'static str, f: prims::BuiltinFn, eval: i32, arity: i32) {
    define_builtins(cx, &[prims::PrimDef { name, kind: prims::Kind::Builtin(f, prims::Inline::None), eval, arity }]);
}

/// [`define_builtin`] for several definitions at once: each bound in base,
/// or as its symbol's INTERNAL when its `eval` column says `.Internal`.
pub fn define_builtins(cx: &mut Cx, defs: &[prims::PrimDef]) {
    if defs.is_empty() {
        return;
    }
    if prims::state(cx).restoring_defs.get() {
        cx.ext_mut::<prims::RtState>().expect("robigo-rt: RtState installed").defs.extend_from_slice(defs);
        return;
    }
    let first = prims::state(cx).defs.len();
    let mut by_sym = prims::state(cx).by_sym.clone();
    let (objs, names) = prims::make_prims(cx, defs, first, &mut by_sym, prims::Policy::InternalKeeps);
    // the state is replaced whole: `ext` hands out shared references only
    let mut st = take_state(cx, defs.len());
    st.by_sym = by_sym;
    st.defs.extend_from_slice(defs);
    st.objs.extend(objs);
    st.names.extend(names);
    // `take_state` installed a fresh `FeedbackVector`; clear the isolate's
    // inline hot-loop Bloom filter in tandem so stale hot bits from the old
    // state do not perturb new activations' `backjmp_mask`.
    cx.set_native_hot_bloom(0);
    cx.set_ext(st);
}

/// The state, moved out of the isolate (to grow it), its primitive tables
/// with room for `more` entries (one allocation each, no growth when the
/// caller extends them).
fn take_state(cx: &mut Cx, more: usize) -> prims::RtState {
    let st = prims::state(cx);
    let mut objs = Vec::with_capacity(st.objs.len() + more);
    objs.extend(st.objs.iter().map(|g| cx.global(g.bind(cx))));
    let mut defs = Vec::with_capacity(st.defs.len() + more);
    defs.extend_from_slice(&st.defs);
    let mut names = Vec::with_capacity(st.names.len() + more);
    names.extend_from_slice(&st.names);
    prims::RtState {
        forced: st.forced,
        ref_eval: st.ref_eval.clone(),
        jit: st.jit.clone(),
        compile_pkgs: st.compile_pkgs.clone(),
        read_item_depth: st.read_item_depth.clone(),
        jit_cache: std::cell::RefCell::new(st.jit_cache.borrow_mut().take()),
        syms: st.syms,
        defs,
        objs,
        names,
        // (define_builtins, the only caller, puts its own updated table here)
        by_sym: Default::default(),
        running_finalizers: std::cell::Cell::new(st.running_finalizers.get()),
        retry_held: std::cell::Cell::new(st.retry_held.get()),
        materialize: std::cell::Cell::new(st.materialize.get()),
        inline: std::cell::Cell::new(st.inline.get()),
        early_bytecode: std::cell::Cell::new(st.early_bytecode.get()),
        inline_runs: std::cell::Cell::new(st.inline_runs.get()),
        inline_writes: Default::default(),
        tagbuf: std::cell::RefCell::new(st.tagbuf.borrow().clone()),
        cond: st.cond.clone(),
        links: st.links.clone(),
        assign_fns: st.assign_fns.clone(),
        folds: st.folds.copy(cx),
        // (the spare buffers stay behind: the new state starts with none)
        scratch: Default::default(),
        cfg_scratch: Default::default(),
        compile_warnings: Default::default(),
        tcache: Default::default(),
        compiler: st.compiler.clone(),
        jit_stats: st.jit_stats.clone(),
        routing_baseline: st.routing_baseline.clone(),
        early_baseline: st.early_baseline.clone(),
        watched_fetches: st.watched_fetches.clone(),
        witness: st.witness.clone(),
        // (`'static`-cast borrow of `run_console`'s frame: valid only while
        // the `eval_statement_with_input` that installed it is on the stack;
        // `ConsoleInputScope`'s Drop guard restores the previous pointer on
        // every exit, including unwinding)
        console_input: std::cell::Cell::new(st.console_input.get()),
        // (another isolate's globals: the new state defers its own)
        crosscheck_deferred: Default::default(),
        part_host: Default::default(),
        native_jit_cfg: st.native_jit_cfg.clone(),
        native_hot: Default::default(),
        // (`Cx::native_hot_bloom` lives on `Contexts` outside `RtState`;
        // `define_builtins` clears it in tandem when installing this state.)
        feedback: feedback::FeedbackVector::new(),
        restoring_defs: std::cell::Cell::new(st.restoring_defs.get()),
        intrinsics: crate::intrinsic::Cache::new(),
        checkpoints: std::cell::RefCell::new(st.checkpoints.borrow().clone()),
        active_native: {
            assert!(
                st.active_native.get().is_null(),
                "robigo: define_builtins cannot replace RtState while a native JIT frame is active"
            );
            std::cell::Cell::new(std::ptr::null())
        },
        frame_profile_active: std::cell::Cell::new(st.frame_profile_active.get()),
        prof_active: std::cell::Cell::new(st.prof_active.get()),
    }
}

/// Check that `robigo-rt` state is clean and snapshottable at boundary 1.
pub fn can_snapshot(cx: &Cx) -> Result<(), &'static str> {
    let st = prims::state(cx);
    if st.running_finalizers.get() {
        return Err("finalizers running");
    }
    if !st.checkpoints.borrow().is_empty() {
        return Err("active eval checkpoints");
    }
    if !st.active_native.get().is_null() {
        return Err("active native JIT frames");
    }
    if task_callbacks::is_running(cx) {
        return Err("top-level task callbacks running");
    }
    if !st.crosscheck_deferred.borrow().is_empty() {
        return Err("deferred bytecode crosschecks present");
    }
    connections::can_snapshot(cx)?;
    if s4::has_foreign_dispatch_ptrs(cx) {
        return Err("foreign S4 dispatch pointers");
    }
    Ok(())
}

/// Restore `robigo-rt`'s persisted and rebuilt per-isolate state onto `cx`
/// after loading a start image. Leaves `RtState::restoring_defs` enabled so
/// `robigo-rtapi`'s rebuild pass can replay its `define_builtins` calls into
/// `RtState::defs` without allocating heap objects; the caller then calls
/// [`finish_restore_defs`].
pub fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    robigo_syntax::set_env_reader(|name| robigo_inputs::var(name).ok());
    let mut st =
        restored.take_tagged::<prims::RtState>()?.ok_or(robigo_rtcore::PersistError::Invalid("missing rt::RtState"))?;
    st.defs = prims::base_defs();
    st.compiler.set(jit::Compiler::from_env());
    st.jit_stats = jit::Stats::from_env();
    st.witness = witness::Witness::from_env();
    let native_jit_cfg = native_jit::Config::from_env();
    st.native_jit_cfg.set(native_jit_cfg);
    let retry_torture = retry_torture_from_env();
    let after_start = cx.torture_held() || robigo_heap::torture_after_start_from_env();
    if retry_torture && after_start {
        cx.set_retry_torture(true);
        cx.set_retry_torture(false);
    } else {
        cx.set_retry_torture(retry_torture);
    }
    st.retry_held.set(retry_torture && after_start);
    st.restoring_defs.set(true);
    let ref_eval = st.ref_eval.get();
    cx.set_native_loop_mask(native_jit::loop_mask(native_jit_cfg));
    cx.set_ext(st);
    if cx.ext::<g6probe::G6ProbeState>().is_none() {
        g6probe::enable_from_env(cx);
    }
    let conns = restored
        .take_tagged::<connections::Connections>()?
        .ok_or(robigo_rtcore::PersistError::Invalid("missing rt::Connections"))?;
    cx.set_ext(conns);
    cx.set_ext(repl::ConsoleStdin::default());
    cx.set_ext(serialize::RdbCache::default());
    let s4_state =
        restored.take_tagged::<s4::S4State>()?.ok_or(robigo_rtcore::PersistError::Invalid("missing rt::S4State"))?;
    s4::restore_builtin_non_generic(&s4_state);
    cx.set_ext(s4_state);
    if let Some(tc) = restored.take_tagged::<task_callbacks::TaskCallbacks>()? {
        cx.set_ext(tc);
    }

    install_runtime_hooks(cx, ref_eval);
    robigo_rtbuiltins::platform::set_soft_versions(cx, env!("ROBIGO_LIBDEFLATE_VERSION"), pcre2_version_string);
    Ok(())
}

/// Typed evaluator hook layer (`robigo-rt`) for [`robigo_rtcore::HooksBuilder`].
pub const fn eval_hooks(ref_eval: bool) -> robigo_rtcore::EvalHooks {
    let (eval, eval_bytecode, eval_call, force_and_call_indexed): (
        robigo_rtcore::EvalFn,
        robigo_rtcore::EvalFn,
        robigo_rtcore::EvalFn,
        robigo_rtcore::ForceAndCallIndexedFn,
    ) = if ref_eval {
        (ref_eval::eval, ref_eval::eval, ref_eval::eval_call, ref_eval::force_and_call_indexed)
    } else {
        (eval::eval, eval::eval_bytecode, apply::eval_call, apply::force_and_call_indexed)
    };
    robigo_rtcore::EvalHooks {
        eval,
        eval_bytecode,
        eval_call,
        force_and_call: apply::force_and_call,
        force_and_call_indexed,
        apply: call::apply_hook,
        force: eval::force,
        eval_promise: eval::eval_promise,
        force_arg: eval::force_arg_eval,
        early_force: early::early_force,
        eval_args: specials::eval_args_hook,
        deparse: |cx, x, opts| deparse::deparse1line(cx, x, false, opts),
        encode_string: encode_string_hook,
    }
}

/// Typed condition-system and S3 dispatch hook layer (`robigo-rt`) for
/// [`robigo_rtcore::HooksBuilder`].
pub const fn condition_hooks() -> robigo_rtcore::ConditionHooks {
    conditions::hooks()
}

/// Transactional checkpoint hooks for `robigo-rt` (`Connections` sinks and
/// `RtState` transient flags, `#1276`).
pub fn rt_checkpoint_hooks() -> robigo_rtcore::CheckpointHooks {
    fn begin(cx: &Cx) -> u64 {
        let Some(st) = cx.ext::<prims::RtState>() else { return u64::MAX };
        let (sinks_depth, error_con) = connections::sink_checkpoint(cx);
        let frame = prims::RtCheckpointFrame {
            sinks_depth,
            error_con,
            running_finalizers: st.running_finalizers.get(),
            tagbuf_len: st.tagbuf.borrow().len(),
            links: st.links.snapshot(),
            read_item_depth: st.read_item_depth.get(),
            inline_writes_len: st.inline_writes.len(),
            compile_warnings_len: st.compile_warnings.len(),
            tcache_verifying: st.tcache.is_verifying(),
        };
        let mut stack = st.checkpoints.borrow_mut();
        let idx = stack.len() as u64;
        stack.push(frame);
        idx
    }

    fn commit(cx: &Cx, token: u64) {
        if token == u64::MAX {
            return;
        }
        if let Some(st) = cx.ext::<prims::RtState>() {
            let mut stack = st.checkpoints.borrow_mut();
            stack.truncate(token as usize);
        }
    }

    fn rollback(cx: &mut Cx, token: u64) {
        if token == u64::MAX {
            return;
        }
        let frame = {
            let Some(st) = cx.ext::<prims::RtState>() else { return };
            let mut stack = st.checkpoints.borrow_mut();
            let idx = token as usize;
            let f = stack.get(idx).copied();
            stack.truncate(idx);
            f
        };
        let Some(frame) = frame else { return };
        if let Some(st) = cx.ext::<prims::RtState>() {
            st.running_finalizers.set(frame.running_finalizers);
            st.tagbuf.borrow_mut().truncate(frame.tagbuf_len);
            st.links.restore(frame.links);
            st.read_item_depth.set(frame.read_item_depth);
            st.inline_writes.truncate(frame.inline_writes_len);
            st.compile_warnings.truncate(frame.compile_warnings_len);
            if !frame.tcache_verifying {
                st.tcache.reset_under_way();
            }
        }
        connections::rollback_sinks_to(cx, frame.sinks_depth, frame.error_con);
    }

    robigo_rtcore::CheckpointHooks { begin, commit, rollback }
}

/// Install `robigo-rt`'s typed evaluator, condition/dispatch, gettext, and
/// transactional checkpoint hooks into `cx` in a single atomic table update.
pub fn install_runtime_hooks(cx: &mut Cx, ref_eval: bool) {
    cx.update_hooks(|b| b.with_eval(eval_hooks(ref_eval)).with_conditions(condition_hooks()));
    cx.set_gettext_hook(robigo_rtbuiltins::errors::gettext_hook);
    cx.set_checkpoint_hooks(Some(rt_checkpoint_hooks()));
}

/// Complete `RtState::defs` replay after `robigo-rtapi` has re-registered its
/// builtins and `base::restore_stubs` has appended names.c stubs: verifies the
/// table length and symbol names against the persisted `objs`/`names`, rebuilds
/// `BySym` for this process's symbol IDs, and exits `restoring_defs` mode.
pub fn finish_restore_defs(cx: &mut Cx) -> Result<(), robigo_rtcore::PersistError> {
    let base_len = prims::base_defs().len();
    let st = cx.ext_mut::<prims::RtState>().ok_or(robigo_rtcore::PersistError::Invalid("missing rt::RtState"))?;
    st.restoring_defs.set(false);
    if st.defs.len() != st.objs.len() || st.defs.len() != st.names.len() {
        return Err(robigo_rtcore::PersistError::Invalid("primitive table length mismatch"));
    }
    let mut by_sym = prims::BySym::default();
    for (i, (def, &sym)) in st.defs.iter().zip(st.names.iter()).enumerate() {
        if sym.is_null() {
            return Err(robigo_rtcore::PersistError::Invalid("null symbol in RtState::names"));
        }
        // SAFETY: `sym` is a live relocated immortal symbol of this isolate.
        #[allow(unsafe_code)]
        let (name_bytes, id) = unsafe { (sym.sym_name_bytes(), sym.sym_id()) };
        if name_bytes != def.name.as_bytes() {
            return Err(robigo_rtcore::PersistError::Invalid("primitive table name mismatch"));
        }
        let policy = if i < base_len { prims::Policy::Replace } else { prims::Policy::InternalKeeps };
        by_sym.set(id, i, policy, def.internal());
    }
    st.by_sym = by_sym;
    Ok(())
}

// The checkout this crate is built from (.cargo/config.toml): cargo then
// rebuilds the crate when another worktree built it last in a shared
// target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// `ROBIGO_TORTURE_AFTER_START=1` (a test hook, not a GNU R setting: see
/// robigo-heap's `torture_after_start_from_env`) with no torture mode to
/// hold is a mistake that would do nothing silently: the error, or `Ok`.
/// The modes: gctorture (`R_GCTORTURE`, `ROBIGO_GCTORTURE`, a positive gap),
/// `ROBIGO_GC_MOVE`, `ROBIGO_RETRY_TORTURE=1`.
pub fn torture_after_start_check() -> Result<(), String> {
    if !robigo_heap::torture_after_start_from_env() {
        return Ok(());
    }
    let set = |n: &str| robigo_inputs::var(n).is_ok_and(|v| !v.is_empty() && v != "0");
    // (gctorture as the heap will read it, not a parse of our own)
    if robigo_heap::gctorture_from_env()
        || set("ROBIGO_GC_MOVE")
        || robigo_inputs::var("ROBIGO_RETRY_TORTURE").is_ok_and(|v| v == "1")
    {
        Ok(())
    } else {
        Err("ROBIGO_TORTURE_AFTER_START=1 holds torture until the start is over, but no torture mode is set \
             (R_GCTORTURE or ROBIGO_GCTORTURE, ROBIGO_GC_MOVE, ROBIGO_RETRY_TORTURE=1)"
            .into())
    }
}

/// Arm what `ROBIGO_TORTURE_AFTER_START=1` held through the start: the
/// heap's gctorture and moves, and `ROBIGO_RETRY_TORTURE`, as they were
/// decided when the heap was made and robigo-rt installed (the environment
/// is not read again: a profile or `.First` may have changed it). The
/// embedder calls it where the program under test starts (robigo-rt:
/// beside `Cx::arm_fail_alloc`); with nothing held it changes nothing.
pub fn arm_torture_after_start(cx: &mut Cx) {
    if prims::state(cx).retry_held.replace(false) {
        cx.arm_retry_torture();
    }
    cx.arm_torture_after_start();
}

/// Query the linked PCRE2 library's version string (`pcre2_config_8(PCRE2_CONFIG_VERSION, ...)`).
// R: platform.c:do_eSoftVersion (PCRE2_CONFIG_VERSION)
fn pcre2_version_string() -> String {
    const PCRE2_CONFIG_VERSION: u32 = 11;
    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn pcre2_config_8(what: u32, where_: *mut std::ffi::c_void) -> std::ffi::c_int;
    }
    // SAFETY: `pcre2-sys` is linked through `robigo-rtbuiltins`; passing a null
    // pointer to `pcre2_config_8(PCRE2_CONFIG_VERSION, NULL)` returns the
    // required buffer size including the trailing NUL.
    #[allow(unsafe_code)]
    let needed = unsafe { pcre2_config_8(PCRE2_CONFIG_VERSION, std::ptr::null_mut()) };
    if needed <= 0 {
        return String::new();
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` has length `needed` as returned by `pcre2_config_8`.
    #[allow(unsafe_code)]
    let n = unsafe { pcre2_config_8(PCRE2_CONFIG_VERSION, buf.as_mut_ptr().cast()) };
    if n <= 0 {
        return String::new();
    }
    if let Some(last) = buf.last_mut() {
        *last = 0;
    }
    // SAFETY: `buf` is NUL-terminated.
    #[allow(unsafe_code)]
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr().cast()) }.to_string_lossy().into_owned()
}
