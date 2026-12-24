//! The isolate and its capability (docs/g3.md §2.2, §11).
//!
//! An [`Isolate`] is all of one R session's mutable state. It is pinned
//! (boxed, never moved) and every field that changes lives in a `Cell` or
//! an `UnsafeCell`, so any number of shared references to it may coexist
//! with writes: a [`Cx`] holds a raw pointer to it, never a `&mut`. The
//! `UnsafeCell` fields are reached only through the accessors below, each
//! of which keeps its borrow inside one call that cannot reach the same
//! field again. That is the whole audit of the isolate's aliasing.
//!
//! Re-entry: [`Cx::call_out`] suspends a capability while foreign code runs
//! (C, a package ALTREP method), and [`Reentry::enter`] makes a fresh `Cx`
//! for a callback from it. The isolate's `active` flag allows one running
//! capability at a time, in every build, so no two `&mut Cx` of one isolate
//! are ever in use together (the rule `crates/robigo-capi/src/state.rs:124`
//! states in prose, enforced).

#![allow(unsafe_code)]

use crate::context::Contexts;
use crate::exit::{ExitRecord, PendingExits};
use crate::hooks::{Hooks, Warnings};
use crate::root::Globals;
use crate::vstack::{Slot, ValueStack};
use robigo_heap::types::{DOTSXP, ENVSXP, LANGSXP, LISTSXP};
use robigo_heap::{Core, HeapId, Persist, Sexp, Trace};
use robigo_numerics::policy::NumericPolicy;
use std::cell::{Cell, UnsafeCell};
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU32;

/// How to make an isolate.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Value-stack slots to reserve (16 bytes each; pages are committed as
    /// they are used).
    pub value_stack_slots: usize,
    /// Initial vector heap size in bytes (`R_VSize`, `R_SetParams`'s `vsize`);
    /// None keeps the environment/default.
    pub vsize: Option<usize>,
    /// Initial node heap size in nodes (`R_NSize`, `R_SetParams`'s `nsize`);
    /// None keeps the environment/default.
    pub nsize: Option<usize>,
    /// GNU R's vector memory limit in bytes (`mem.maxVSize()`), over the
    /// one the heap took from the environment (`R_MAX_VSIZE`, as GNU R's
    /// `R_SizeFromEnv` reads it); None keeps that one.
    pub max_vsize: Option<usize>,
    /// GNU R's node memory limit (`mem.maxNSize()`, `R_SetParams`'s
    /// `max_nsize`); None keeps unlimited.
    pub max_nsize: Option<usize>,
    /// Protect stack size (`R_PPStackSize`, `R_SetParams`'s `ppsize`): `None`
    /// or `Some(0)` keeps [`crate::capi::PPSTACK_SIZE`] (50,000); non-zero
    /// values are clamped to `1..=crate::capi::MAX_PPSTACK_SIZE` (500,000).
    pub ppsize: Option<usize>,
    /// The C library's locale as GNU R reads it.
    pub locale: Locale,
}

/// What GNU R reads from the C library's locale (`LC_CTYPE`,
/// `LC_COLLATE`). Per isolate (L6); GNU R reads it at startup and
/// `Sys.setlocale` changes it. The default is `C.UTF-8`, the oracle's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Persist)]
pub struct Locale {
    /// A UTF-8 `LC_CTYPE`: GNU R's `utf8locale`, `mbcslocale` and
    /// `known_to_be_utf8`. False is `C`/`POSIX` (single-byte ASCII); other
    /// locales are not modelled.
    pub utf8: bool,
    /// What `Scollate` compares with, as its first call after startup or
    /// the last `Sys.setlocale` of `LC_COLLATE` decided it (GNU R's
    /// `collationLocaleSet` and `collator`): `Unset` until then.
    pub collation: Collation,
}

/// What `Scollate` compares with (util.c): its first call after a reset
/// (`resetICUcollator`) decides from the environment and `getLocale()`,
/// and the choice holds until the next reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Persist)]
pub enum Collation {
    /// Not decided yet (`collationLocaleSet == 0`).
    #[default]
    Unset,
    /// No collator, in C or C.UTF-8: `strcoll` of the native translations
    /// is `strcmp` (code point order).
    C,
    /// No collator in another `LC_COLLATE` locale (the environment's
    /// `LC_ALL` or `R_ICU_LOCALE` is "C" while the session's name is not):
    /// the C library's `strcoll` in that locale.
    Strcoll,
    /// ICU's root collator (`C.UTF-8`'s and English's).
    IcuRoot,
    /// ICU's collator of the locale `R_ICU_LOCALE` names (not implemented).
    IcuLocale,
    /// ICU's collator of the session's `LC_COLLATE`, a locale that may
    /// tailor the root collation (not implemented).
    EnvLocale,
}

/// Per-isolate ICU collation mode, matching GNU R's `util.c:do_ICUset` states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Persist)]
pub enum IcuCollate {
    /// ICU collation has not been activated yet.
    NotInUse,
    /// ICU root (default) collator.
    Default,
    /// ICU ASCII collator (`icuSetCollate(locale = "ASCII")`).
    Ascii,
    /// Collation turned off (`icuSetCollate(locale = "none")`).
    None,
    /// Open system ICU collator (tailored locale or modified attributes).
    Custom,
}

impl Default for Locale {
    fn default() -> Locale {
        Locale { utf8: true, collation: Collation::Unset }
    }
}

impl Default for Options {
    fn default() -> Options {
        // 16 MiB of address space
        Options {
            value_stack_slots: 1 << 20,
            vsize: None,
            nsize: None,
            max_vsize: None,
            max_nsize: None,
            ppsize: None,
            locale: Locale::default(),
        }
    }
}

/// Health state of an [`Isolate`] (`#1276`).
///
/// An isolate starts [`IsolateHealth::Healthy`]. A recoverable Rust panic
/// caught at a transactional boundary ([`Cx::run_transactional`]) rolls back
/// evaluation state and leaves the isolate `Healthy`. An unrecoverable failure
/// (such as a panic inside GC collection or a corrupted `RCNTXT`/C boundary)
/// transitions the isolate to [`IsolateHealth::Poisoned`], after which reuse
/// and start-image capture are refused and the isolate may only be dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Persist)]
pub enum IsolateHealth {
    #[default]
    Healthy,
    Poisoned,
}

/// Poll-word bit set when an isolate transitions to [`IsolateHealth::Poisoned`]
/// so [`Cx::safepoint`] and JIT poll checks detect poisoning with zero extra
/// instructions on the healthy fast path.
pub(crate) const ISOLATE_POISONED_POLL: u32 = 1 << 31;

/// Expression-inspection operation observed by `ROBIGO_FRAME_PROFILE` (`#5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExprInspectOp {
    Substitute,
    MatchCall,
    SysCall,
}

/// Frame-reflection or frame-mutation operation observed by `ROBIGO_FRAME_PROFILE` (`#5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameReflectOp {
    Environment,
    SysFunction,
    SysFrame,
    ParentFrame,
    Eval,
    Assign,
    Get,
    Exists,
    Remove,
    ActiveBinding,
    EscapedClosure,
    EscapedReturn,
}

/// Event emitted to the opt-in per-closure frame/promise profiler (`#5`).
#[derive(Clone, Copy)]
pub enum FrameEvent<'g> {
    /// A closure formal argument slot (`sym` in `env`) is being forced.
    ForceArg { env: crate::Ref<'g>, sym: crate::Ref<'g> },
    /// A materialized `PROMSXP` is being forced.
    ForcePromise { promise: crate::Ref<'g> },
    /// An expression-inspecting operation (`substitute`, `match.call`, `sys.call`).
    ExprInspect { env: crate::Ref<'g>, sym: Option<crate::Ref<'g>>, op: ExprInspectOp },
    /// A frame-reflecting or frame-mutating operation targeting `env`.
    FrameReflect { env: crate::Ref<'g>, op: FrameReflectOp },
    /// An observable side effect (I/O, mutation, active binding, etc.) occurred.
    SideEffect,
}

/// Callback registered by `robigo-rt::frame_profile` when `ROBIGO_FRAME_PROFILE` is active.
pub type FrameEventHook = fn(&Cx, FrameEvent<'_>);

/// Non-forcing snapshot of a formal binding's entry state in a closure frame (`#5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormalEntryState {
    Missing,
    Defaulted,
    Delayed,
    AlreadyForced,
    Value,
}

/// One R session's state. Reached only through a [`Cx`].
#[derive(Persist)]
pub struct Isolate {
    /// The heap. Boxed because `Core::new` hands it out so; §11's embedded
    /// heap ("allocation is two loads off `cx`") is a heap API change for
    /// M2's layout work.
    #[persist(with = "crate::persist::core_field")]
    core: UnsafeCell<Box<Core>>,
    /// The poll word every safepoint loads (docs/g3.md §3 item 1): the heap
    /// sets `GC_DUE` here (`Core::set_poll_word`); interrupts and pending
    /// finalizers will add their bits. Declared after `core`, which points
    /// at it, so it outlives the core when the isolate is dropped.
    #[persist(rebuild = "AtomicU32::new(0)")]
    pub(crate) poll: AtomicU32,
    /// `core.id()`, for the owner checks
    #[persist(rebuild = "crate::persist::placeholder_heap_id()")]
    pub(crate) heap: HeapId,
    // the heap's immortal constants, copied so that reading one does not
    // touch the core
    pub(crate) nil: Sexp,
    pub(crate) na_string: Sexp,
    pub(crate) blank_string: Sexp,
    pub(crate) unbound: Sexp,
    pub(crate) missing_arg: Sexp,
    pub(crate) restart_token: Sexp,
    /// GNU R's pre-installed symbols ([`crate::RSym`]), immortal.
    pub(crate) rsyms: [Sexp; crate::sym::RSym::ALL.len()],
    /// The string [`Cx::mk_char`] refused for an embedded NUL, and its
    /// encoding: raised by [`Cx::need_gc`] when it answers the refusal.
    #[persist(rebuild = "Default::default()")]
    pub(crate) embedded_nul: std::cell::RefCell<Option<(Vec<u8>, crate::Encoding)>>,
    /// The innermost open root scope's serial number; `scope_serial` the
    /// last one handed out (never reused).
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) innermost: Cell<u64>,
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) scope_serial: Cell<u64>,
    /// A capability of this isolate is running (not suspended by
    /// [`Cx::call_out`]).
    #[persist(rebuild = "Cell::new(true)")]
    active: Cell<bool>,
    /// The layers' own per-isolate state (`robigo-rt`'s evaluator state,
    /// `robigo-rtapi`'s table of loaded objects), one value per type, which
    /// holds no object except through roots of this isolate (`Global`s,
    /// immortal symbols): dropped with the isolate ([`Cx::ext`]).
    #[persist(rebuild = "UnsafeCell::new(Vec::new())")]
    pub(crate) ext: UnsafeCell<Vec<Box<dyn std::any::Any>>>,
    /// Each state's type and address, in `ext`'s order, set with it: `ext`'s
    /// read compares types and casts, with no `Any::type_id` call (the
    /// evaluator reads its state on every call).
    #[persist(rebuild = "UnsafeCell::new(Vec::new())")]
    ext_index: UnsafeCell<Vec<(std::any::TypeId, *const ())>>,
    /// Parallel persistence vtables for `ext` (never touched on the hot
    /// `ext<T>()` lookup path; read only during snapshot/verify).
    #[persist(rebuild = "UnsafeCell::new(Vec::new())")]
    pub(crate) ext_meta: UnsafeCell<Vec<&'static crate::persist::ExtVtable>>,
    /// The start's input record ([`Cx::set_start_inputs`]), the isolate's
    /// for the start and dropped with it, which ends the recording. A slot
    /// of its own, not an `ext` entry: `ext`'s read scans the list, and an
    /// entry read twice a session would cost every hot read a step.
    #[persist(rebuild = "std::cell::OnceCell::new()")]
    start_inputs: std::cell::OnceCell<robigo_inputs::StartInputs>,
    /// The evaluator, dispatcher and condition system (`hooks.rs`).
    #[persist(rebuild = "Cell::new(Hooks::default())")]
    pub(crate) hooks: Cell<Hooks>,
    pub(crate) locale: Cell<Locale>,
    /// The locale's names per category (`Sys.getlocale`).
    #[persist(rebuild = "Default::default()")]
    pub(crate) locale_names: std::cell::RefCell<crate::clib::LocaleNames>,
    /// The names startup set (`setup_Rmainloop`'s `setlocale(cat, "")`):
    /// what `Sys.setlocale` may always restore.
    #[persist(rebuild = "Default::default()")]
    pub(crate) startup_locale_names: std::cell::RefCell<crate::clib::LocaleNames>,
    /// GNU R's `R_TempDir` (and `Sys_TempDir`): the session's temporary
    /// directory, made at startup (`InitTempDir`), removed at the end
    /// (`R_CleanTempDir`, [`Cx::clean_temp_dir`]).
    #[persist(rebuild = "Default::default()")]
    pub(crate) temp_dir: std::cell::RefCell<Option<(u32, Vec<u8>)>>,
    /// The embedder's grant of the process environment's writes
    /// (`clib::EnvWrites`, [`OwnedIsolate::grant_env_writes`]): without
    /// it `Sys.setenv`/`Sys.unsetenv` refuse.
    #[persist(rebuild = "std::cell::OnceCell::new()")]
    pub(crate) env_writes: std::cell::OnceCell<crate::clib::EnvWrites>,
    /// Nesting depth of `dlopen`/`dlclose` loader entries on this isolate
    /// (`loader::with_loader`, `#1266`).
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) loader_depth: Cell<u32>,
    /// Active native-boundary transition mode (`native::NativeTransition`, `#1272`).
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) transition_mode: Cell<Option<crate::native::NativeTransition>>,
    /// Whether this isolate owns the process-global interrupt symbols and
    /// `SIGINT` delivery (`limits::ProcessRuntime`, `#1272`). False by default
    /// so concurrent isolates never cross-talk on `R_interrupts_pending` or
    /// `R_interrupts_suspended`.
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) process_interrupts: Cell<bool>,
    /// Opt-in per-closure promise/frame event hook (`#5`, `ROBIGO_FRAME_PROFILE`).
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) frame_event_hook: Cell<Option<FrameEventHook>>,
    /// Nesting depth of [`crate::clib::with_env_shared`] holds on this isolate
    /// so reentrant `env_read()` calls reuse the outer shared `ENV` hold
    /// instead of blocking behind a queued writer.
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) env_shared_depth: Cell<u32>,
    /// GNU R's `R_warn_partial_match_args` (`options(warnPartialMatchArgs)`).
    pub(crate) warn_partial_match_args: Cell<bool>,
    /// The changes robigo-rt's JIT routing watches so far
    /// ([`Cx::watched_changes`]).
    pub(crate) watched_changes: Cell<u64>,
    /// The definitions of a watched method name so far
    /// ([`Cx::method_defs`]).
    pub(crate) method_defs: Cell<u64>,
    /// GNU R's `R_warn_partial_match_attr` (`options(warnPartialMatchAttr)`).
    pub(crate) warn_partial_match_attr: Cell<bool>,
    /// `ROBIGO_NO_INPLACE=1` (docs/g3.md §16): every in-place write copies.
    pub(crate) no_inplace: Cell<bool>,
    /// `ROBIGO_RETRY_TORTURE=1` ([`Cx::retry_torture`]).
    pub(crate) retry_torture: Cell<bool>,
    /// Which builds' first attempts it refuses (`ROBIGO_TORTURE_BUDGET`).
    /// Rebuilt on image load: `robigo-rt`'s `restore_after_load` re-derives
    /// retry torture and its budget from the loading process's environment, so
    /// an image never carries the writer's budget into another process.
    #[persist(rebuild = "Cell::new(robigo_heap::TortureBudget::UNLIMITED)")]
    pub(crate) retry_budget: Cell<robigo_heap::TortureBudget>,
    /// The numeric policy of reductions ([`Cx::numeric_policy`]).
    pub(crate) numeric_policy: Cell<NumericPolicy>,
    /// The code stamps and floors ([`Cx::next_code_stamp`]).
    pub(crate) code: CodeStamps,
    /// The C state `options()` sets for the error and warning reports.
    pub(crate) report_options: ReportOptions,
    /// `R_NoEcho` ([`Cx::no_echo`]).
    pub(crate) no_echo: Cell<bool>,
    /// `R_Quiet` ([`Cx::quiet`]).
    pub(crate) quiet: Cell<bool>,
    /// GNU R's `tracing_state` (`debug.c:92`, `R_current_trace_state()`).
    pub(crate) tracing_state: Cell<bool>,
    /// GNU R's `debugging_state` (`debug.c:92`, `R_current_debug_state()`).
    pub(crate) debugging_state: Cell<bool>,
    /// GNU R's `R_BrowserLastCommand` (`main.c`, default `'n'`).
    pub(crate) browser_last_command: Cell<u8>,
    /// Count of active `RDEBUG`/`RSTEP` flags in this isolate.
    pub(crate) debug_count: Cell<u32>,
    /// Count of active `RTRACE` flags on functions (`CLOSXP`/`BUILTINSXP`/`SPECIALSXP`).
    pub(crate) fun_trace_count: Cell<u32>,
    /// Sum of `debug_count + fun_trace_count` so closure entry pays a single load.
    pub(crate) debug_or_trace_count: Cell<u32>,
    /// Count of active `RTRACE` flags on all objects (for `tracemem` fast path).
    pub(crate) rtrace_count: Cell<u32>,
    /// `Core::collections()` at the last `resync_debug_trace_after_gc`, so
    /// `flush_gc_report` only rescans when a collection actually ran.
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) last_resync_gc: Cell<u64>,
    /// Per-isolate `tracemem` marks for process-shared immutable `SYMSXP`s (H5:
    /// symbols never have their header mutated after publication).
    #[persist(rebuild = "Default::default()")]
    pub(crate) traced_syms: std::cell::RefCell<Vec<usize>>,
    /// Where `Rprintf` and `REprintf` write (`console.rs`); holds no object.
    #[persist(rebuild = "std::cell::RefCell::new(crate::console::Console::std())")]
    pub(crate) console: std::cell::RefCell<crate::console::Console>,
    /// Active `sink()` hooks installed by the runtime (`console.rs`); `None`
    /// while no sink is active so the common path pays only a null check.
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) out_sink: Cell<Option<crate::console::SinkHook>>,
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) err_sink: Cell<Option<crate::console::SinkHook>>,
    /// Cold profiler safepoint callback (`Rprof`, `#138`), invoked by
    /// `Cx::serve_poll` when `PROF_DUE` is set (or after a GC while profiling).
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) prof_tick: Cell<Option<fn(&mut Cx)>>,
    /// Cold native JIT executable-code retirement callback (`#1332`), invoked
    /// by `Cx::serve_poll` when `JIT_RETIRE_DUE` is set (or after a GC).
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) jit_retire_tick: Cell<Option<fn(&mut Cx)>>,
    /// Cold allocation profiler callback (`Rprofmem`, `#138`), invoked from
    /// `Core::alloc_vector*` when an allocation exceeds `profmem_threshold`.
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) profmem_hook: Cell<Option<fn(&Cx, usize)>>,
    /// Every precise root the isolate holds: what a collection marks first
    /// (docs/g3.md §3, "What a collection marks", item 1). Derived `Trace`,
    /// so a root added here is traced or does not compile.
    #[persist(with = "crate::persist::roots_field")]
    roots: UnsafeCell<Roots>,
    /// Per-isolate ICU collation state (`NotInUse`, `Default`, `Ascii`, `None`, `Custom`).
    pub(crate) icu_collate: Cell<IcuCollate>,
    /// Open system ICU collator when `icu_collate == Custom`.
    #[persist(rebuild = "Default::default()")]
    pub(crate) icu_collator: std::cell::RefCell<Option<std::rc::Rc<crate::icu::Collator>>>,
    /// True after `icuSetCollate(locale = ...)` explicitly chose ICU or C
    /// collation, overriding the startup environment (`LC_ALL`/`LC_COLLATE`).
    pub(crate) icu_override: Cell<bool>,
    /// Whether `sequence()`'s once-per-session `recycle = TRUE` future-default warning has been issued.
    pub(crate) seq_recycle_warned: Cell<bool>,
    /// GNU R's `vrshft` function-static `relstp` in `complex.c`, kept per isolate.
    pub(crate) cpoly_relstp: Cell<f64>,
    /// True once `setTimeLimit`/`setSessionTimeLimit` has configured a limit.
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) time_limits_configured: Cell<bool>,
    /// GNU R's `StartTime` and `setTimeLimit`/`setSessionTimeLimit` state
    /// (`limits.rs`, `sysutils.c`). Kept at the tail so hot `Isolate` fields
    /// (`roots`, etc.) keep their offsets.
    #[persist(rebuild = "Cell::new(crate::limits::TimeLimits::new())")]
    pub(crate) time_limits: Cell<crate::limits::TimeLimits>,
    /// GNU R's `R_warn_partial_match_dollar` (`options(warnPartialMatchDollar)`).
    pub(crate) warn_partial_match_dollar: Cell<bool>,
    /// GNU R's `OutDec` (`options(OutDec)`): up to 10 bytes.
    pub(crate) out_dec: Cell<OutDec>,
    /// GNU R's `options(scipen)` penalty for scientific notation (default 0).
    pub(crate) scipen: Cell<i32>,
    /// Fast flags for transient per-isolate name/attribute hash indexes (`index_cache.rs`).
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) has_name_cache: Cell<bool>,
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) has_attr_cache: Cell<bool>,
    #[persist(rebuild = "std::cell::RefCell::new(crate::index_cache::IndexCache::new())")]
    pub(crate) index_cache: std::cell::RefCell<crate::index_cache::IndexCache>,
    /// Cached `!is_c_locale(LC_MESSAGES)` so error/warning hot paths skip
    /// gettext with one `Cell` load under C / C.UTF-8 locales (kept at tail).
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) nls_active: Cell<bool>,
    /// Incremented whenever `LC_MESSAGES` or `LC_CTYPE` changes so gettext's
    /// `known_translations` cache invalidates (matching glibc's `_nl_msg_cat_cntr`).
    #[persist(rebuild = "Cell::new(0)")]
    pub(crate) locale_gen: Cell<u64>,
    /// Per-isolate gettext lookup installed by `robigo-rt` (`errors::gettext_hook`).
    #[persist(rebuild = "Cell::new(crate::hooks::noop_gettext as crate::hooks::GettextFn)")]
    pub(crate) gettext: Cell<crate::hooks::GettextFn>,
    /// Health state of this isolate (`Healthy` or `Poisoned`). Start-image
    /// capture refuses `Poisoned` isolates, so persisted images always encode
    /// `Healthy`.
    pub(crate) health: Cell<IsolateHealth>,
    /// First reason recorded when transitioning to [`IsolateHealth::Poisoned`].
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) poison_reason: Cell<Option<&'static str>>,
    /// Optional higher-layer checkpoint hooks (`robigo-rt` Connections sinks / `RtState`).
    #[persist(rebuild = "Cell::new(None)")]
    pub(crate) checkpoint_hooks: Cell<Option<crate::checkpoint::CheckpointHooks>>,
    /// True while opt-in `G6_MARK` / `G6_FETCH_LOG` instrumentation is active (`#1223`).
    #[persist(rebuild = "Cell::new(false)")]
    pub(crate) g6_probe_active: Cell<bool>,
}

/// GNU R's `OutDec` (`options(OutDec)`): up to 10 bytes, `Copy` with no heap allocation.
#[derive(Clone, Copy, Persist)]
pub struct OutDec {
    buf: [u8; 10],
    len: u8,
}

impl OutDec {
    /// Construct from `options(OutDec)` bytes, truncated to 10 bytes as GNU R's `sdec[11]`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut buf = [0u8; 10];
        let n = bytes.len().min(buf.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        OutDec { buf, len: n as u8 }
    }
}

impl std::ops::Deref for OutDec {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
}

/// The isolate's precise roots: the live object slots of the value stack,
/// the global table, the pending-exit stack, the context chain with the
/// globals it saves (`context.rs`), the environments' state (the fixed
/// environments, base bindings and the global cache) and the deferred
/// warnings. Only [`Cx::need_gc`] takes `&mut` of it, for the collection it
/// hands it to; everything else reads it through the accessors below.
// (the freeze roots, [`Roots::trace_freeze_roots`], are a part of these: the
// boot heap's lazy freeze walks them inside the first collection after the
// boot boundary, robigo-heap's `freeze.rs`)
#[derive(Trace, Persist)]
#[trace(freeze = "trace_freeze_roots", search_path = "trace_search_path")]
pub(crate) struct Roots {
    #[persist(rebuild = "ValueStack::new(1 << 20)")]
    stack: ValueStack,
    globals: Globals,
    #[persist(rebuild = "PendingExits::default()")]
    exits: PendingExits,
    contexts: Contexts,
    envs: crate::env::EnvState,
    warnings: Warnings,
    /// the C API's globals: the protect stack, R_alloc's stack, the
    /// constants and symbols C reads (`capi.rs`)
    capi: crate::capi::CApi,
}

impl Roots {
    /// The freeze roots (`Cx::freeze_boot_heap`): the environments' state
    /// and the search path; not the `Globals` (roots only: what only they
    /// hold is never frozen, so releasing one takes no note, step 2), the
    /// value stack, the contexts, the pending exits or the warnings, which
    /// are the session's, nor the C API's constants: C may write their
    /// slots without a note (Rinternals.h makes them lvalues), and none of
    /// the objects they start with can freeze (each is immortal or
    /// SEEN_BY_C), so they are ordinary roots only (`Trace for CApi`;
    /// docs/ledger/g3/2026-12-04-h-late-freeze.md).
    /// The search path's environments reach the visitor as copies: an
    /// edge it writes back is not stored (a debug assertion refuses one),
    /// so the visitor must only read, as the freeze's does.
    pub(crate) fn trace_freeze_roots<V: robigo_heap::Visitor + ?Sized>(&mut self, v: &mut V) {
        self.envs.trace_freeze_roots(v);
        self.trace_search_path(v);
    }

    /// The search path's environments after the global one (amendment 4:
    /// the attached packages a start with default packages loaded): a part
    /// of the freeze roots, and the walk the frozen-reachability pass's
    /// deferred search-path test compares (`Trace::trace_search_path`).
    /// The one walk of it, so the two cannot differ.
    pub(crate) fn trace_search_path<V: robigo_heap::Visitor + ?Sized>(&mut self, v: &mut V) {
        let base = self.envs.base_raw();
        let mut e = self.envs.global_raw();
        // (a rewired chain may cycle: each environment once, Sol r3 S9; the
        // global environment itself is seen from the start, so a chain led
        // back to it, `parent.env(globalenv()) <- e` with e's parent the
        // global one in a profile, never offers it as a root)
        // address-key: stop-the-world GC/freeze root walk on Roots (no &Cx); non-moving visitor asserted below
        let mut seen = std::collections::HashSet::from([e.addr()]);
        loop {
            // SAFETY: the global environment and its enclosures are live
            // environments of this isolate (the search path's chain ends at
            // base, then the empty environment).
            e = unsafe { robigo_heap::env::enclos(e) };
            if e.is_null() || e == base || e == self.envs.empty_raw() || !seen.insert(e.addr()) {
                break;
            }
            // the visitor gets a copy: the chain is walked, never rewritten
            // (the freeze's visitor reads; a moving one would be refused,
            // the freeze being off under ROBIGO_GC_MOVE)
            let mut x = e;
            v.edge(&mut x);
            debug_assert_eq!(x, e, "robigo: the freeze roots' search-path walk does not take a moved edge");
        }
    }
}

/// What a frame (a scope, a native call, a callback) restores when it ends,
/// on every path: the value-stack top and the innermost scope.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub(crate) top: NonNull<Slot>,
    pub(crate) innermost: u64,
    /// Where the frame was opened (`poison-dead` feature): the line its
    /// restore's poisons name (`Cx::scope`'s, `call_out`'s and
    /// `enter_raw`'s callers), not the line of the guard that ends it.
    #[cfg(feature = "poison-dead")]
    pub(crate) at: &'static std::panic::Location<'static>,
}

impl Isolate {
    #[inline(always)]
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub(crate) fn frame(&self) -> Frame {
        Frame {
            top: self.stack().top(),
            innermost: self.innermost.get(),
            #[cfg(feature = "poison-dead")]
            at: std::panic::Location::caller(),
        }
    }

    #[inline(always)]
    pub(crate) fn restore(&self, f: Frame) {
        #[cfg(feature = "poison-dead")]
        self.stack().restore_at(f.top, f.at);
        #[cfg(not(feature = "poison-dead"))]
        self.stack().restore(f.top);
        self.innermost.set(f.innermost);
    }

    /// The heap, for one call into it.
    ///
    /// # Safety
    /// The result is dropped before anything else reaches the core: the
    /// caller makes no call with it that could get to another `core()`
    /// (the core calls nothing of ours: this crate registers no root hook).
    #[allow(clippy::mut_from_ref)]
    #[inline(always)]
    pub(crate) unsafe fn core(&self) -> &mut Core {
        // SAFETY: the caller's contract: no other reference into the core
        // is live while this one is.
        unsafe { &mut *self.core.get() }
    }

    /// The value stack. Its mutable parts are `Cell`s, so shared references
    /// to it may coexist.
    #[inline(always)]
    pub(crate) fn stack(&self) -> &ValueStack {
        // SAFETY: the only `&mut Roots` is `Cx::need_gc`'s, made while its
        // capability is exclusively borrowed (no reference from `iso()` of
        // it is live) and dropped before it returns; the collection it calls
        // reaches nothing of ours. References from guards are made and
        // dropped in their `drop`.
        unsafe { &(*self.roots.get()).stack }
    }

    /// The context chain and its globals. Every field is a `Cell` (as the
    /// value stack's), the detached segments' list a `RefCell` borrowed only
    /// for a push or a copy, so shared references may coexist.
    #[inline(always)]
    pub(crate) fn contexts(&self) -> &Contexts {
        // SAFETY: as in `stack`.
        unsafe { &(*self.roots.get()).contexts }
    }

    /// The C API's globals block (`capi.rs`). Its changing parts are cells,
    /// which C writes while no capability of the isolate runs.
    #[inline(always)]
    pub(crate) fn capi_globals(&self) -> &crate::capi::CGlobals {
        // SAFETY: as in `stack`: the only `&mut Roots` is `Cx::need_gc`'s
        // (a collection's), made while no reference from `iso()` is live.
        unsafe { &(*self.roots.get()).capi.g }
    }

    /// `R_FalseValue`, `R_TrueValue`, `R_LogicalNAValue`.
    #[inline(always)]
    pub(crate) fn capi_logicals(&self) -> &[Sexp; 3] {
        // SAFETY: as in `capi_globals`.
        unsafe { &(*self.roots.get()).capi.logicals }
    }

    /// `R_RealPPStackSize`: length of the protect stack storage (with red zone).
    #[inline(always)]
    pub(crate) fn capi_stack_len(&self) -> usize {
        // SAFETY: as in `capi_globals`.
        let roots = unsafe { &*self.roots.get() };
        roots.capi.stack_len()
    }

    /// The environments' state (`env/mod.rs`). Its changing parts are
    /// cells, so shared references to it may coexist with their writes.
    #[inline(always)]
    pub(crate) fn envs(&self) -> &crate::env::EnvState {
        // SAFETY: as in `stack`: the only `&mut Roots` is `Cx::need_gc`'s,
        // made while no reference from `iso()` is live.
        unsafe { &(*self.roots.get()).envs }
    }

    /// All the roots, for a collection.
    ///
    /// # Safety
    /// No other reference into the roots is live while the result is, and
    /// nothing reaches this isolate meanwhile.
    #[allow(clippy::mut_from_ref)]
    #[inline(always)]
    pub(crate) unsafe fn roots_mut(&self) -> &mut Roots {
        // SAFETY: the caller's contract.
        unsafe { &mut *self.roots.get() }
    }

    // The global table and the pending-exit stack: each method borrows its
    // table for its own body only and calls nothing that reaches the isolate.

    // (out of line: its callers' fast paths reach it only on a miss, and
    // its table growth inlined there costs them registers)
    #[inline(never)]
    pub(crate) fn global_add(&self, x: Sexp) -> u32 {
        // SAFETY: the borrow ends with this call, which calls nothing of ours.
        unsafe { (*self.roots.get()).globals.add(x) }
    }
    pub(crate) fn global_get(&self, idx: u32) -> Sexp {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).globals.get(idx) }
    }
    pub(crate) fn global_remove(&self, idx: u32) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).globals.remove(idx) }
    }
    /// The global table's `i`th entry (None: free), of `global_slots()`.
    pub(crate) fn global_slot(&self, i: usize) -> Option<Sexp> {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).globals.slot(i) }
    }
    pub(crate) fn global_slots(&self) -> usize {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).globals.slots() }
    }
    pub(crate) fn exit_push(&self, r: ExitRecord) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).exits.records.push(r) }
    }
    pub(crate) fn exit_pop(&self) -> Option<ExitRecord> {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).exits.records.pop() }
    }
    /// The `i`th record from the bottom.
    pub(crate) fn exit_at(&self, i: usize) -> Option<ExitRecord> {
        // SAFETY: as in `global_add`.
        unsafe {
            let records = &(*self.roots.get()).exits.records;
            records.get(i).copied()
        }
    }
    pub(crate) fn exit_count(&self) -> usize {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).exits.records.len() }
    }
    /// Truncate the pending-exit stack back to `len` (`EvalCheckpoint` rollback).
    pub(crate) fn exit_truncate(&self, len: usize) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).exits.records.truncate(len) }
    }
    /// Promote this isolate to [`IsolateHealth::Poisoned`], keeping the first
    /// recorded reason and setting [`ISOLATE_POISONED_POLL`] in the poll word.
    #[cold]
    pub(crate) fn mark_poisoned(&self, reason: &'static str) {
        if self.poison_reason.get().is_none() {
            self.poison_reason.set(Some(reason));
        }
        self.health.set(IsolateHealth::Poisoned);
        self.poll.fetch_or(ISOLATE_POISONED_POLL, std::sync::atomic::Ordering::Relaxed);
    }
    /// Check isolate health, promoting heap collection poisoning automatically.
    #[inline]
    pub(crate) fn check_health(&self) -> IsolateHealth {
        if self.health.get() == IsolateHealth::Poisoned {
            return IsolateHealth::Poisoned;
        }
        // SAFETY: only called outside an active mutable `core` borrow (under
        // `&Cx`, `OwnedIsolate`, or `EvalCheckpoint` rollback).
        if unsafe {
            let core = self.core();
            core.is_poisoned() || core.is_collecting()
        } {
            self.mark_poisoned("heap collection panicked");
            return IsolateHealth::Poisoned;
        }
        IsolateHealth::Healthy
    }
    /// Set the top record's leg stop (`context.rs`).
    pub(crate) fn exit_set_stop(&self, stop: usize) {
        // SAFETY: as in `global_add`.
        unsafe {
            if let Some(r) = (*self.roots.get()).exits.records.last_mut() {
                r.stop = stop;
            }
        }
    }

    /// The layer state of type `T`, if one is installed.
    #[inline(always)]
    pub(crate) fn ext<T: 'static>(&self) -> Option<&T> {
        let t = std::any::TypeId::of::<T>();
        // SAFETY: the list and its index change only in `set_ext`, which
        // takes the capability's `&mut Cx`: no `&Cx`, so no reference from
        // here, is live then (a suspended capability's `&Cx` ended with
        // `call_out`'s `&mut`). An entry's address is that of the boxed `T`
        // the list holds at its position (set together by `set_ext`, its
        // type compared here); the values are boxed, so it stays valid while
        // the list grows.
        unsafe { (*self.ext_index.get()).iter().find(|e| e.0 == t).map(|e| &*(e.1 as *const T)) }
    }

    /// Mutable access to the layer state of type `T`, if installed.
    ///
    /// # Safety
    /// No other reference to any extension of this isolate is live.
    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn ext_mut<T: 'static>(&self) -> Option<&mut T> {
        let t = std::any::TypeId::of::<T>();
        // SAFETY: caller's contract (`&mut Cx` ends every `&Cx` borrow).
        unsafe { (*self.ext_index.get()).iter().find(|e| e.0 == t).map(|e| &mut *(e.1 as *mut T)) }
    }

    /// Install a layer state, replacing the one of its type.
    ///
    /// # Safety
    /// No reference returned by [`Isolate::ext`] is live.
    pub(crate) unsafe fn set_ext<T: crate::PersistExt>(&self, v: Box<T>) {
        let t = std::any::TypeId::of::<T>();
        let vt = crate::persist::vtable_of::<T>();
        // The new box in (replacing the state of its type, or added), its
        // address taken from where it is stored (a pointer taken before the
        // box moved would not be valid for it: moving a box reborrows its
        // contents), the index updated, and only then the old box dropped:
        // a destructor that panics leaves the index describing the boxes the
        // list holds.
        // SAFETY: the caller's contract.
        let old = unsafe {
            let list = &mut *self.ext.get();
            let index = &mut *self.ext_index.get();
            let meta = &mut *self.ext_meta.get();
            let at = index.iter().position(|e| e.0 == t);
            let old = match at {
                Some(i) => Some(std::mem::replace(&mut list[i], v as Box<dyn std::any::Any>)),
                None => {
                    list.push(v as Box<dyn std::any::Any>);
                    None
                }
            };
            let i = at.unwrap_or(list.len() - 1);
            let p = &*list[i] as *const dyn std::any::Any as *const ();
            match at {
                Some(i) => {
                    index[i].1 = p;
                    meta[i] = vt;
                }
                None => {
                    index.push((t, p));
                    meta.push(vt);
                }
            }
            old
        };
        drop(old);
    }

    pub(crate) fn warnings_len(&self) -> usize {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.len() }
    }
    pub(crate) fn warnings_push(&self, call: Sexp, msg: Sexp) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.push(call, msg) }
    }
    pub(crate) fn warnings_at(&self, i: usize) -> (Sexp, Sexp) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.at(i) }
    }
    pub(crate) fn warnings_clear(&self) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.clear() }
    }
    pub(crate) fn warnings_limit(&self) -> usize {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.limit() }
    }
    pub(crate) fn warnings_set_limit(&self, k: usize) {
        // SAFETY: as in `global_add`.
        unsafe { (*self.roots.get()).warnings.set_limit(k) }
    }

    /// Whether `x`, a live object of some heap, belongs to this isolate's.
    #[inline(always)]
    pub(crate) fn owns(&self, x: Sexp) -> bool {
        // SAFETY: the callers pass objects from `Ref`s and `Char`s, which
        // are live by the minting rule (lib.rs).
        let h = unsafe { x.heap_id() };
        if h == self.heap {
            return true;
        }
        // the shared constants are every isolate's (H5): R_NilValue, the
        // commonest object checked, by its address, the others by their
        // heap id (no call, which would cost every caller registers). A
        // symbol is the process's, so its identity is every isolate's; its
        // name is the isolate's only once it took it (`Cx::adopt_symbol`).
        x == self.nil || h.is_shared()
    }

    /// Panics unless `x` (a live object) belongs to this isolate: an object
    /// of another isolate must never be rooted or stored here, because that
    /// isolate's collector does not see our roots.
    #[inline(always)]
    pub(crate) fn check_owns(&self, x: Sexp) {
        if !self.owns(x) {
            foreign_object();
        }
    }
}

#[cold]
#[inline(never)]
fn foreign_object() -> ! {
    panic!("robigo: an object of another isolate")
}

#[cold]
#[inline(never)]
pub(crate) fn foreign_handle() -> ! {
    panic!("robigo: a handle of another isolate")
}

/// The capability to run on an isolate: `!Send`, `!Sync`, never `Copy`.
///
/// `&Cx` is a read interval: reads, allocation (which never collects),
/// rooting into an open scope, writing an `Out`. `&mut Cx` is everything
/// that may collect, run R or C code, signal, or mutate an existing object,
/// and taking it ends every [`crate::Ref`] and slice borrowed from the
/// `&Cx` (docs/g3.md §2.2).
///
/// A `Cx` holds only its isolate's pointer and caches nothing, so a
/// capability suspended by [`Cx::call_out`] needs no reload when it resumes.
///
/// `Cx` is unsized (a zero-length slice tail), so `&mut Cx` cannot be
/// swapped, replaced or taken (`std::mem::swap` and its kin need `Sized`):
/// a capability stays where it was made, in its owner or in a callback's
/// frame, and can never be moved to another owner or outlive its isolate.
/// The price is a two-word `&mut Cx` whose length word is always 0.
pub type Cx = Capability<[()]>;

/// The storage of a [`Cx`]; only this crate makes one, always with an
/// empty array tail, and hands it out unsized.
pub struct Capability<T: ?Sized> {
    /// (a raw pointer: this also makes `Cx` `!Send` and `!Sync`)
    iso: NonNull<Isolate>,
    _unsized: T,
}

/// A capability for `iso`, sized, to be handed out as `&mut Cx`.
#[inline(always)]
pub(crate) fn capability(iso: NonNull<Isolate>) -> Capability<[(); 0]> {
    Capability { iso, _unsized: [] }
}

impl Cx {
    /// The isolate.
    #[inline(always)]
    pub(crate) fn iso(&self) -> &Isolate {
        // SAFETY: a `Cx` is only reachable while its isolate is live: an
        // owner's is handed out only while it points at the owner's isolate,
        // which lives until the owner is dropped, and a callback's lives
        // within one call that `enter_raw`'s contract keeps the isolate alive
        // for. Shared references to the isolate may coexist with writes
        // because everything that changes is in a `Cell` or `UnsafeCell`.
        unsafe { self.iso.as_ref() }
    }

    #[inline(always)]
    pub(crate) fn iso_ptr(&self) -> NonNull<Isolate> {
        self.iso
    }

    /// Whether `other` is a capability of the same isolate.
    pub fn same_isolate(&self, other: &Cx) -> bool {
        self.iso == other.iso
    }

    /// The isolate's monotonic root-scope serial counter (never rolled back by
    /// [`crate::EvalCheckpoint`]).
    #[inline(always)]
    pub fn scope_serial(&self) -> u64 {
        self.iso().scope_serial.get()
    }

    /// Recompute the combined fast-path counter checked on closure entry.
    #[inline(always)]
    fn recompute_debug_or_trace_count(&self) {
        let iso = self.iso();
        let prof = u32::from(iso.frame_event_hook.get().is_some());
        iso.debug_or_trace_count
            .set(iso.debug_count.get().saturating_add(iso.fun_trace_count.get()).saturating_add(prof));
    }

    /// Set or clear the opt-in frame/promise profiler event hook (`#5`).
    pub fn set_frame_event_hook(&self, hook: Option<FrameEventHook>) {
        self.iso().frame_event_hook.set(hook);
        self.recompute_debug_or_trace_count();
    }

    /// Whether an opt-in frame/promise profiler event hook is installed (`#5`).
    #[inline(always)]
    pub fn has_frame_event_hook(&self) -> bool {
        self.iso().frame_event_hook.get().is_some()
    }

    /// Whether opt-in `G6_MARK` / `G6_FETCH_LOG` instrumentation is active (`#1223`).
    #[inline(always)]
    pub fn g6_probe_active(&self) -> bool {
        self.iso().g6_probe_active.get()
    }

    /// Enable or disable the `G6_MARK` / `G6_FETCH_LOG` fast-path flag (`#1223`).
    pub fn set_g6_probe_active(&self, active: bool) {
        self.iso().g6_probe_active.set(active);
    }

    /// Emit a frame/promise profiling event if a hook is installed (`#5`).
    #[inline(always)]
    pub fn emit_frame_event<'g>(&'g self, ev: FrameEvent<'g>) {
        if let Some(h) = self.iso().frame_event_hook.get() {
            h(self, ev);
        }
    }

    /// Current health of this isolate ([`IsolateHealth::Healthy`] or
    /// [`IsolateHealth::Poisoned`]), automatically promoting heap collection
    /// poisoning.
    #[inline]
    pub fn health(&self) -> IsolateHealth {
        self.iso().check_health()
    }

    /// Whether this isolate is [`IsolateHealth::Healthy`].
    #[inline]
    pub fn is_healthy(&self) -> bool {
        self.health() == IsolateHealth::Healthy
    }

    /// Whether this isolate is [`IsolateHealth::Poisoned`].
    #[inline]
    pub fn is_poisoned(&self) -> bool {
        self.health() == IsolateHealth::Poisoned
    }

    /// First reason recorded when this isolate became poisoned, if any.
    #[inline]
    pub fn poison_reason(&self) -> Option<&'static str> {
        let _ = self.health();
        self.iso().poison_reason.get()
    }

    /// Explicitly transition this isolate to [`IsolateHealth::Poisoned`] (and
    /// poison its heap) so further evaluation/re-entry is refused and the
    /// isolate may only be dropped.
    #[cold]
    pub fn poison(&self, reason: &'static str) {
        let iso = self.iso();
        iso.mark_poisoned(reason);
        // SAFETY: `&Cx` guarantees no mutable borrow of `core` is live.
        unsafe { iso.core().mark_poisoned() };
    }

    /// Panic immediately if this isolate is [`IsolateHealth::Poisoned`].
    #[inline]
    pub fn assert_healthy(&self) {
        if self.is_poisoned() {
            poisoned_isolate(self.poison_reason().unwrap_or("isolate poisoned"));
        }
    }

    /// Arm deterministic fault injection so the next GC collection panics
    /// mid-collection (leaving the heap and isolate poisoned). Compiled only
    /// under the `test-support` feature (never in builds that ship).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    #[cold]
    pub fn set_fault_panic_on_collect(&mut self, armed: bool) {
        // SAFETY: `&mut Cx` guarantees exclusive access to `core`.
        unsafe { self.iso().core().set_fault_panic_on_collect(armed) };
    }

    /// Run `f` with this capability suspended ([`crate::NativeTransition::Leaf`]):
    /// no `ScanSegment`/`JmpBuf` is opened (so C-API allocating exports abort),
    /// while Rust-side callers may still re-enter via the [`Reentry`] token.
    ///
    /// Prefer [`Cx::transition_leaf`], [`Cx::transition_reentrant`], or
    /// [`Cx::transition_host`] so every native boundary declares its protocol
    /// explicitly (`#1272`).
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub fn call_out<R>(&mut self, f: impl FnOnce(Reentry<'_>) -> R) -> R {
        self.transition_leaf(f)
    }

    /// Low-level capability suspension primitive shared by all three
    /// [`crate::NativeTransition`] modes (`Leaf`, `Reentrant`, `Host`).
    #[cfg_attr(feature = "poison-dead", track_caller)]
    pub(crate) fn suspend_for_transition<R>(
        &mut self,
        mode: crate::native::NativeTransition,
        f: impl FnOnce(Reentry<'_>) -> R,
    ) -> R {
        struct RestoreMode {
            iso: NonNull<Isolate>,
            prev: Option<crate::native::NativeTransition>,
        }
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                // SAFETY: isolate outlives this frame.
                unsafe { self.iso.as_ref() }.transition_mode.set(self.prev);
            }
        }
        let iso = self.iso();
        debug_assert!(iso.active.get(), "robigo: a suspended capability in use");
        let prev = iso.transition_mode.replace(Some(mode));
        let _restore_mode = RestoreMode { iso: self.iso_ptr(), prev };
        // the C API's thread-local names this isolate while its foreign code
        // runs (docs/g3.md §11), and the previous one again after
        let g = self.cglobals_ptr();
        let cg = crate::capi::set_current(g);
        let was_home = crate::capi::is_home(cg);
        let _restore = Suspend { iso: self.iso_ptr(), frame: iso.frame(), cg, was_home, g };
        iso.active.set(false);
        f(Reentry { iso: self.iso_ptr(), _c: PhantomData })
    }

    /// Whether this isolate (or the thread's active C isolate) is inside a
    /// `dlopen`/`dlclose` loader entry (`loader::with_loader`).
    #[inline]
    pub fn under_loader(&self) -> bool {
        self.iso().loader_depth.get() > 0 || crate::loader::under_loader()
    }

    /// GNU R's `R_Visible`: whether the value just computed prints at top
    /// level. The builtin dispatch sets it from names.c's eval column around
    /// each call; a builtin whose column says it decides
    /// (`Visibility::Custom`, X = 2) sets it itself before returning, as
    /// GNU R's `do_invisible` sets `R_Visible = FALSE`. One flag, in the
    /// context state, which exits save and restore as GNU R's
    /// `R_jumpctxt` and `endcontext` do (`context.rs`).
    #[inline(always)]
    pub fn visible(&self) -> bool {
        self.ctxs().visible.get()
    }

    /// Set `R_Visible`.
    #[inline(always)]
    pub fn set_visible(&mut self, on: bool) {
        self.ctxs().visible.set(on);
    }

    /// GNU R's `R_current_trace_state()` (`debug.c:121`).
    #[inline(always)]
    pub fn tracing_state(&self) -> bool {
        self.iso().tracing_state.get()
    }

    /// Set GNU R's `tracing_state` (`debug.c:108`).
    #[inline(always)]
    pub fn set_tracing_state(&self, on: bool) {
        self.iso().tracing_state.set(on);
    }

    /// GNU R's `R_current_debug_state()` (`debug.c:119`).
    #[inline(always)]
    pub fn debugging_state(&self) -> bool {
        self.iso().debugging_state.get()
    }

    /// Set GNU R's `debugging_state` (`debug.c:109`).
    #[inline(always)]
    pub fn set_debugging_state(&self, on: bool) {
        self.iso().debugging_state.set(on);
    }

    /// GNU R's `R_BrowserLastCommand` (`'n'`, `'s'`, `'f'`).
    #[inline(always)]
    pub fn browser_last_command(&self) -> u8 {
        self.iso().browser_last_command.get()
    }

    /// True only when the last browser command was `'s'` (step-into).
    #[inline(always)]
    pub fn step_in(&self) -> bool {
        self.iso().browser_last_command.get() == b's'
    }

    /// True while any `RDEBUG`/`RSTEP` flag is active in this isolate.
    #[inline(always)]
    pub fn any_debug(&self) -> bool {
        self.iso().debug_count.get() != 0
    }

    /// True while any function (`CLOSXP`/`BUILTINSXP`/`SPECIALSXP`) has `RTRACE` set.
    #[inline(always)]
    pub fn any_fun_trace(&self) -> bool {
        self.iso().fun_trace_count.get() != 0
    }

    /// True while any `RDEBUG`/`RSTEP` or function `RTRACE` flag is active.
    #[inline(always)]
    pub fn any_debug_or_fun_trace(&self) -> bool {
        self.iso().debug_or_trace_count.get() != 0
    }

    /// True while any object has `RTRACE` set (`tracemem` or `.primTrace`).
    #[inline(always)]
    pub fn any_rtrace(&self) -> bool {
        self.iso().rtrace_count.get() != 0
    }

    /// Set GNU R's `R_BrowserLastCommand`.
    #[inline(always)]
    pub fn set_browser_last_command(&self, cmd: u8) {
        self.iso().browser_last_command.set(cmd);
    }

    /// Adjust `debug_count` when a caller flips `env::DEBUG` directly.
    #[inline(always)]
    pub fn adjust_debug_count(&self, inc: bool) {
        let iso = self.iso();
        let d = if inc { iso.debug_count.get().saturating_add(1) } else { iso.debug_count.get().saturating_sub(1) };
        iso.debug_count.set(d);
        self.recompute_debug_or_trace_count();
        self.sync_ast_resume_floor();
    }

    /// Safe wrapper for `SET_RDEBUG(x, on)`.
    #[inline(always)]
    pub fn set_rdebug(&self, x: crate::Ref<'_>, on: bool) {
        let s = x.sexp();
        // SAFETY: `s` is a live object of this isolate.
        let was = unsafe { s.rdebug() };
        // SAFETY: `s` is a live object of this isolate.
        if on != was && unsafe { s.set_rdebug(on) } {
            self.adjust_debug_count(on);
        }
    }

    /// Safe wrapper for `SET_RSTEP(x, on)`.
    #[inline(always)]
    pub fn set_rstep(&self, x: crate::Ref<'_>, on: bool) {
        let s = x.sexp();
        // SAFETY: `s` is a live object of this isolate.
        let was = unsafe { s.rstep() };
        // SAFETY: `s` is a live object of this isolate.
        if on != was && unsafe { s.set_rstep(on) } {
            self.adjust_debug_count(on);
        }
    }

    /// Safe wrapper for `RTRACE(x)`, including per-isolate `SYMSXP` marks
    /// (H5: symbols are shared and immutable, so their trace state is stored
    /// per isolate rather than in the symbol header).
    #[inline(always)]
    pub fn rtrace(&self, x: crate::Ref<'_>) -> bool {
        let s = x.sexp();
        // SAFETY: `s` is a live object of this isolate.
        if unsafe { s.typ() } == robigo_heap::types::SYMSXP {
            let list = self.iso().traced_syms.borrow();
            !list.is_empty() && list.contains(&(s.as_ptr() as usize))
        } else {
            // SAFETY: `s` is a live object of this isolate.
            unsafe { s.rtrace() }
        }
    }

    /// Safe wrapper for `SET_RTRACE(x, on)`.
    #[inline(always)]
    pub fn set_rtrace(&self, x: crate::Ref<'_>, on: bool) {
        let s = x.sexp();
        // SAFETY: `s` is a live object of this isolate.
        let typ = unsafe { s.typ() };
        if typ == robigo_heap::types::SYMSXP {
            let addr = s.as_ptr() as usize;
            let mut list = self.iso().traced_syms.borrow_mut();
            if on {
                if !list.contains(&addr) {
                    list.push(addr);
                }
            } else if let Some(pos) = list.iter().position(|&a| a == addr) {
                list.swap_remove(pos);
            }
            return;
        }
        // SAFETY: `s` is a live object of this isolate.
        let was = unsafe { s.rtrace() };
        // SAFETY: `s` is a live object of this isolate.
        if on != was && unsafe { s.set_rtrace(on) } {
            let iso = self.iso();
            if matches!(
                typ,
                robigo_heap::types::CLOSXP | robigo_heap::types::BUILTINSXP | robigo_heap::types::SPECIALSXP
            ) {
                let c = &iso.fun_trace_count;
                let next = if on { c.get().saturating_add(1) } else { c.get().saturating_sub(1) };
                c.set(next);
                self.recompute_debug_or_trace_count();
                iso.envs().set_fun_trace_active(next != 0);
            } else {
                let rc = &iso.rtrace_count;
                rc.set(if on { rc.get().saturating_add(1) } else { rc.get().saturating_sub(1) });
            }
        }
    }

    /// Re-sync debug/trace fast-path counters after a GC collection so
    /// collected debugged or traced objects do not keep slow paths active.
    #[inline(always)]
    pub(crate) fn maybe_resync_debug_trace_after_gc(&self) {
        let iso = self.iso();
        if (iso.debug_count.get() | iso.fun_trace_count.get() | iso.rtrace_count.get()) != 0 {
            // SAFETY: one read of the core's collection counter.
            let gc = unsafe { iso.core() }.collections();
            if gc != iso.last_resync_gc.get() {
                iso.last_resync_gc.set(gc);
                self.resync_debug_trace_after_gc();
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn resync_debug_trace_after_gc(&self) {
        let iso = self.iso();
        // SAFETY: one read of the core after collection; no other borrow is live.
        let (debug, fun_trace, rtrace) = unsafe { iso.core() }.count_debug_trace_flags();
        iso.debug_count.set(debug);
        iso.fun_trace_count.set(fun_trace);
        self.recompute_debug_or_trace_count();
        iso.rtrace_count.set(rtrace);
        iso.envs().set_fun_trace_active(fun_trace != 0);
        self.sync_ast_resume_floor();
    }

    /// Value-stack slots in use.
    pub fn stack_depth(&self) -> usize {
        self.iso().stack().depth()
    }

    /// Value-stack slots still free: R entries compare this with their
    /// margin to raise GNU R's depth errors before the stack overflows.
    pub fn stack_headroom(&self) -> usize {
        self.iso().stack().headroom()
    }

    /// The value stack's reserved slot range `[lo, hi)`; the guard page
    /// starts at `hi`.
    pub fn stack_bounds(&self) -> (usize, usize) {
        self.iso().stack().bounds()
    }

    /// Every object this isolate's precise roots reach directly, in §3's
    /// order of kinds: live value-stack object slots, globals, the
    /// pending-exit stack, the context chain. H2's typed root providers
    /// walk the same list.
    pub fn for_each_root(&self, f: &mut dyn FnMut(Sexp)) {
        let iso = self.iso();
        // `f` may use this isolate (push a root, add a global): every table
        // is read one entry at a time, with no borrow across the call
        iso.stack().for_each_object(f);
        for i in 0..iso.global_slots() {
            if let Some(x) = iso.global_slot(i) {
                f(x);
            }
        }
        for i in 0..iso.exit_count() {
            if let Some(r) = iso.exit_at(i) {
                f(r.value);
                f(r.condition);
                f(r.call);
            }
        }
        iso.contexts().for_each_object(f);
        iso.envs().for_each_root(f);
        for i in 0..iso.warnings_len() {
            let (c, m) = iso.warnings_at(i);
            f(c);
            f(m);
        }
    }

    /// The embedder's grant of the process environment's writes, if it
    /// gave this isolate one ([`OwnedIsolate::grant_env_writes`]).
    pub fn env_writes(&self) -> Option<&crate::clib::EnvWrites> {
        self.iso().env_writes.get()
    }

    /// The locale GNU R reads ([`Locale`]).
    #[inline(always)]
    pub fn locale(&self) -> Locale {
        self.iso().locale.get()
    }

    /// Change the locale (`Sys.setlocale`).
    pub fn set_locale(&mut self, l: Locale) {
        self.iso().locale.set(l);
        // the C globals that read it (Defn.h's mbcslocale, R_MB_CUR_MAX)
        self.cglobals().set_locale(l);
    }

    /// The locale's names per category, as `setlocale(category, NULL)`
    /// gives them (`Sys.getlocale`).
    pub fn locale_names(&self) -> crate::clib::LocaleNames {
        self.iso().locale_names.borrow().clone()
    }

    /// One category's locale name, `setlocale(cat, NULL)`
    /// ([`crate::clib::LocaleNames::get`]).
    pub fn locale_name(&self, cat: crate::clib::category::c_int) -> Vec<u8> {
        self.iso().locale_names.borrow().get(cat)
    }

    /// Set the locale's names (startup's, `Sys.setlocale`'s).
    pub fn set_locale_names(&mut self, n: crate::clib::LocaleNames) {
        let new_msg = n.get(crate::clib::category::LC_MESSAGES);
        let new_ctype = n.get(crate::clib::category::LC_CTYPE);
        let changed = {
            let old = self.iso().locale_names.borrow();
            old.get(crate::clib::category::LC_MESSAGES) != new_msg
                || old.get(crate::clib::category::LC_CTYPE) != new_ctype
        };
        if changed {
            let g = &self.iso().locale_gen;
            g.set(g.get().wrapping_add(1));
        }
        self.iso().nls_active.set(!is_c_messages_locale(&new_msg));
        *self.iso().locale_names.borrow_mut() = n;
    }

    /// Hand the start's input record ([`robigo_inputs::StartInputs`]) to
    /// this isolate: its boundaries ([`Cx::start_inputs`]) write the record,
    /// and the isolate's drop ends the recording. Once per isolate.
    pub fn set_start_inputs(&mut self, inputs: robigo_inputs::StartInputs) {
        if self.iso().start_inputs.set(inputs).is_err() {
            panic!("robigo: an isolate's start inputs are set once");
        }
    }

    /// The start's input record, if the front end handed one over.
    pub fn start_inputs(&self) -> Option<&robigo_inputs::StartInputs> {
        self.iso().start_inputs.get()
    }

    /// The session's names at startup, which become the current ones too.
    pub fn set_startup_locale_names(&mut self, n: crate::clib::LocaleNames) {
        self.iso().nls_active.set(!is_c_messages_locale(&n.get(crate::clib::category::LC_MESSAGES)));
        *self.iso().startup_locale_names.borrow_mut() = n.clone();
        *self.iso().locale_names.borrow_mut() = n;
    }

    /// Whether message translation is potentially active (i.e. `LC_MESSAGES`
    /// is not a C/POSIX locale). Fast path: one `Cell` load.
    #[inline]
    pub fn nls_active(&self) -> bool {
        self.iso().nls_active.get()
    }

    /// Generation counter incremented whenever `LC_MESSAGES` or `LC_CTYPE` changes.
    #[inline]
    pub fn locale_generation(&self) -> u64 {
        self.iso().locale_gen.get()
    }

    /// One category's name as startup set it.
    pub fn startup_locale_name(&self, cat: crate::clib::category::c_int) -> Vec<u8> {
        self.iso().startup_locale_names.borrow().get(cat)
    }

    /// Record `Scollate`'s decision ([`Collation`]) until the next reset.
    /// Only the collation changes, so the C globals stay as they are.
    pub fn cache_collation(&self, c: Collation) {
        let l = self.iso().locale.get();
        self.iso().locale.set(Locale { collation: c, ..l });
    }

    /// Per-isolate ICU collation mode.
    pub fn icu_collate(&self) -> IcuCollate {
        self.iso().icu_collate.get()
    }

    /// Set the per-isolate ICU collation mode.
    pub fn set_icu_collate(&mut self, mode: IcuCollate) {
        if mode != IcuCollate::Custom {
            *self.iso().icu_collator.borrow_mut() = None;
        }
        self.iso().icu_collate.set(mode);
    }

    /// The open custom system ICU collator, if any (`None` on the default fast path).
    #[inline]
    pub fn icu_collator(&self) -> Option<std::rc::Rc<crate::icu::Collator>> {
        if self.iso().icu_collate.get() == IcuCollate::Custom { self.iso().icu_collator.borrow().clone() } else { None }
    }

    /// Install an open custom system ICU collator and switch mode to `Custom`.
    #[cold]
    #[inline(never)]
    pub fn set_icu_collator(&mut self, coll: crate::icu::Collator) {
        *self.iso().icu_collator.borrow_mut() = Some(std::rc::Rc::new(coll));
        self.iso().icu_collate.set(IcuCollate::Custom);
    }

    /// Whether `icuSetCollate(locale = ...)` explicitly overrode startup collation.
    pub fn icu_override(&self) -> bool {
        self.iso().icu_override.get()
    }

    /// Set whether `icuSetCollate(locale = ...)` overrides startup collation.
    pub fn set_icu_override(&mut self, v: bool) {
        self.iso().icu_override.set(v);
    }

    /// Lazily transition ICU collation from `NotInUse` to `Default` when
    /// `Scollate` selects the ICU root collator.
    pub fn mark_icu_default(&self) {
        if self.iso().icu_collate.get() == IcuCollate::NotInUse {
            self.iso().icu_collate.set(IcuCollate::Default);
        }
    }

    /// Whether `sequence()` has already issued its once-per-session recycle warning.
    pub fn seq_recycle_warned(&self) -> bool {
        self.iso().seq_recycle_warned.get()
    }

    /// Record that `sequence()` has issued its once-per-session recycle warning.
    pub fn mark_seq_recycle_warned(&self) {
        self.iso().seq_recycle_warned.set(true);
    }

    /// Last `vrshft` relative step size (`complex.c:vrshft` static `relstp`).
    pub fn cpoly_relstp(&self) -> f64 {
        self.iso().cpoly_relstp.get()
    }

    /// Update the per-isolate `vrshft` relative step size.
    pub fn set_cpoly_relstp(&mut self, v: f64) {
        self.iso().cpoly_relstp.set(v);
    }

    /// GNU R's `R_TempDir`: the session's temporary directory, if made.
    pub fn temp_dir(&self) -> Option<Vec<u8>> {
        self.iso().temp_dir.borrow().as_ref().map(|(_, d)| d.clone())
    }

    /// Set `R_TempDir` (and `Sys_TempDir`) to the directory `dir` this
    /// process made, or forget it (`R_TempDir = NULL`, for
    /// `tempdir(check = TRUE)`'s remaking: the old one is then left as it is,
    /// as GNU R leaves it). The current one is removed at the end
    /// ([`Cx::clean_temp_dir`]: robigo-rt's R_CleanUp, which every orderly
    /// end goes through, or the isolate's drop; a panic past the session's
    /// reset or an abort removes nothing, as a crash of GNU R's does not).
    pub fn set_temp_dir(&self, dir: Option<Vec<u8>>) {
        *self.iso().temp_dir.borrow_mut() = dir.map(|d| {
            (
                robigo_inputs::pid(robigo_inputs::Why::process(
                    "the temporary directory's owner",
                    "a fork check: only the process that made it removes it",
                )),
                d,
            )
        });
    }

    /// `R_CleanTempDir()`: the session's temporary directory removed, once
    /// (a second call does nothing), and only by the process that made it:
    /// a forked child shares its parent's session directory
    /// (sysutils.c's note on `R_tmpnam2`) and leaves it.
    // R: platform.c:R_CleanTempDir
    pub fn clean_temp_dir(&self) {
        let d = self.iso().temp_dir.borrow_mut().take();
        if let Some((pid, d)) = d
            && pid
                == robigo_inputs::pid(robigo_inputs::Why::process(
                    "the temporary directory's owner",
                    "a fork check: only the process that made it removes it",
                ))
        {
            crate::clib::remove_temp_dir(&d);
        }
    }

    /// GNU R's `R_warn_partial_match_args`: argument matching warns of
    /// partial matches (`options(warnPartialMatchArgs = TRUE)`).
    #[inline(always)]
    pub fn warn_partial_match_args(&self) -> bool {
        self.iso().warn_partial_match_args.get()
    }

    /// Set `R_warn_partial_match_args` (`options()` does).
    pub fn set_warn_partial_match_args(&mut self, on: bool) {
        self.iso().warn_partial_match_args.set(on);
    }

    /// How many changes robigo-rt's JIT routing watches were made so far:
    /// a write in base (its namespace and environment share their
    /// bindings) that can change a compile: of a function-like binding
    /// (created, changed or removed, its value before or after a closure, a
    /// primitive, an active binding, or a promise not forced yet; a forced
    /// promise is judged by its value) or of a symbol marked
    /// `extra::sym::WATCH_BASE` ([`Cx::watch_base_writes`]); an
    /// `unlockBinding` ([`Cx::unlock_binding`]) of a binding of an
    /// environment marked `extra::env::WATCH_UNLOCK`
    /// ([`Cx::watch_unlocks`]), and a change of such an environment's
    /// enclosure; and any write into an environment marked
    /// `extra::env::WATCH_WRITE` ([`Cx::watch_writes`]): a binding
    /// created, changed (its value, or an active binding's function) or
    /// removed, or its enclosure changed. A locked binding is replaced only
    /// after an unlock, so robigo-rt's JIT routing reads a count that has
    /// not moved as "the compiler's entry points, and the tables cmp.R
    /// reads, are base's and the compiler's own". Base's own writes after
    /// an unlock of a value no compile reads (`Sys.timezone()`'s cache)
    /// are not counted, and neither are C's `SET_SYMVALUE`s
    /// ([`Cx::set_symvalue`]: `.Last.value`, `.Traceback`). Never
    /// decremented.
    pub fn watched_changes(&self) -> u64 {
        self.iso().watched_changes.get()
    }

    /// Count the unlocks of `env`'s bindings, and changes of its
    /// enclosure, from now on ([`Cx::watched_changes`]); the mark stays
    /// with the environment.
    pub fn watch_unlocks(&mut self, env: crate::Root<'_>) {
        let e = env.bind(self);
        if e.sexptype() == ENVSXP {
            // SAFETY: a rooted environment; `extra` is header state.
            unsafe { e.sexp().set_extra(e.sexp().extra() | robigo_heap::extra::env::WATCH_UNLOCK) };
        }
    }

    /// Count every write into `env` from now on ([`Cx::watched_changes`]):
    /// its binding cells are marked `gp::cell::WATCHED`, which sends a
    /// store into one past `SET_BINDING_VALUE`'s fast path to the one that
    /// counts, and a binding added later is marked as it is made. Only a
    /// hashed environment can be watched so (its bindings are cells):
    /// false, and nothing marked, for another.
    pub fn watch_writes(&mut self, env: crate::Root<'_>) -> bool {
        let e = env.bind(self);
        if e.sexptype() != ENVSXP {
            return false;
        }
        // SAFETY: a rooted environment.
        unsafe { crate::env::watch_writes(self.iso(), e.sexp()) }
    }

    /// How many function-like bindings (a closure, a primitive, a promise,
    /// an active binding, `R_MissingArg`) of a symbol marked
    /// `extra::sym::WATCH_DEF` ([`Cx::watch_defs`]) were created, changed
    /// or removed so far, in any environment: robigo-rt's JIT routing
    /// watches the names of the S3 methods cmp.R's dispatches may find so.
    /// Never decremented: a removal counts too.
    pub fn method_defs(&self) -> u64 {
        self.iso().method_defs.get()
    }

    /// Count the writes of base's binding of `sym` from now on
    /// ([`Cx::watched_changes`]), whatever the value; the mark stays with
    /// the symbol (symbols are never collected).
    pub fn watch_base_writes(&mut self, sym: crate::Root<'_>) {
        let s = sym.bind(self);
        if s.sexptype() == robigo_heap::types::SYMSXP {
            // SAFETY: a rooted symbol; `extra` is header state.
            unsafe { s.sexp().set_extra(s.sexp().extra() | robigo_heap::extra::sym::WATCH_BASE) };
        }
    }

    /// Count the definitions of `sym` from now on ([`Cx::method_defs`]);
    /// the mark stays with the symbol (symbols are never collected).
    pub fn watch_defs(&mut self, sym: crate::Root<'_>) {
        let s = sym.bind(self);
        if s.sexptype() == robigo_heap::types::SYMSXP {
            // SAFETY: a rooted symbol; `extra` is header state.
            unsafe { s.sexp().set_extra(s.sexp().extra() | robigo_heap::extra::sym::WATCH_DEF) };
        }
    }

    /// GNU R's `R_warn_partial_match_attr`: `attr()` warns of a partial
    /// match of the attribute's name (`options(warnPartialMatchAttr = TRUE)`).
    #[inline(always)]
    pub fn warn_partial_match_attr(&self) -> bool {
        self.iso().warn_partial_match_attr.get()
    }

    /// Set `R_warn_partial_match_attr` (`options()` does).
    pub fn set_warn_partial_match_attr(&mut self, on: bool) {
        self.iso().warn_partial_match_attr.set(on);
    }

    /// GNU R's `R_warn_partial_match_dollar`: `$` warns of a partial
    /// name match.
    pub fn warn_partial_match_dollar(&self) -> bool {
        self.iso().warn_partial_match_dollar.get()
    }

    /// Set `R_warn_partial_match_dollar` (`options()` does).
    pub fn set_warn_partial_match_dollar(&mut self, on: bool) {
        self.iso().warn_partial_match_dollar.set(on);
    }

    /// GNU R's `OutDec` (`options(OutDec)`): decimal point bytes (at most 10),
    /// returned by value with no heap allocation.
    pub fn out_dec(&self) -> OutDec {
        self.iso().out_dec.get()
    }

    /// Set `OutDec` (`options()` does); truncated to 10 bytes as GNU R's `sdec[11]`.
    pub fn set_out_dec(&mut self, bytes: &[u8]) {
        self.iso().out_dec.set(OutDec::from_bytes(bytes));
    }

    /// GNU R's `options(scipen)` penalty for scientific notation (default 0).
    pub fn scipen(&self) -> i32 {
        self.iso().scipen.get()
    }

    /// Set `options(scipen)` (`options()` does).
    pub fn set_scipen(&mut self, scipen: i32) {
        self.iso().scipen.set(scipen);
    }

    /// `ROBIGO_NO_INPLACE=1` (docs/g3.md §16): every write that would
    /// modify an object in place copies it first, so a run compared with a
    /// normal one finds an in-place write that an uncounted reference (a
    /// value on the stack, a C local) sees.
    #[inline(always)]
    pub fn no_inplace(&self) -> bool {
        self.iso().no_inplace.get()
    }

    /// Turn [`Cx::no_inplace`] mode on or off (`robigo-rt` reads
    /// `ROBIGO_NO_INPLACE`; tests run both modes).
    pub fn set_no_inplace(&mut self, on: bool) {
        self.iso().no_inplace.set(on);
    }

    /// The numeric policy every order- or long-double-dependent reduction
    /// follows (`ROBIGO_NUMERIC`, `--numeric=`; `docs/architecture.md`,
    /// "Numerics"): [`NumericPolicy::Exact`], GNU R's results bit for bit,
    /// unless the session chose [`NumericPolicy::Fast`]. A kernel reads it
    /// once at its entry and runs a loop monomorphized for it
    /// ([`robigo_numerics::policy::Accumulator`]), never a check per element.
    #[inline(always)]
    pub fn numeric_policy(&self) -> NumericPolicy {
        self.iso().numeric_policy.get()
    }

    /// Set [`Cx::numeric_policy`] at start-up, before any code exists:
    /// `robigo-rt`'s install sets it from `ROBIGO_NUMERIC`, and R code cannot
    /// change it. Panics once a code object has been made: code compiled
    /// under one policy cannot follow a switch (cmp.R folds `sum` and `prod`
    /// of constants into byte code, an object closures and R code hold).
    pub fn set_numeric_policy(&mut self, p: NumericPolicy) {
        assert_eq!(
            self.iso().code.last.get(),
            0,
            "robigo: the numeric policy must be set before any code is compiled (a code object exists)"
        );
        self.iso().numeric_policy.set(p);
    }

    /// Switch [`Cx::numeric_policy`] after code exists, for tests of the
    /// compiled-code caches only: the caches never hand code compiled under
    /// one policy to a compile under the other, but code compiled already
    /// (a closure's, byte code an R object holds) keeps what its compile
    /// made under the old one.
    #[doc(hidden)]
    pub fn switch_numeric_policy_for_tests(&mut self, p: NumericPolicy) {
        self.iso().numeric_policy.set(p);
    }

    /// `ROBIGO_RETRY_TORTURE=1` (docs/g3.md §16, E9): the first allocation
    /// of every [`Cx::build_with`] and [`Cx::retry_alloc`] call is refused
    /// once, so each build's retry runs (a collection, then the attempt
    /// again from the start). It catches what a refusal at that point
    /// would: an object read outside the build and used inside it after
    /// the collection (unrooted: freed; under `ROBIGO_GC_MOVE=1`: moved),
    /// and an effect a retried attempt repeats.
    ///
    /// Each refusal is one E9's `ROBIGO_FAIL_ALLOC_AT=n` makes: the knob's,
    /// refusing that allocation as a request past a limit is refused; so
    /// the mode reaches no state the heap cannot. It makes many in one run,
    /// as a run near a vector limit does, where `ROBIGO_FAIL_ALLOC_AT` makes
    /// one. It shares the knob, so it is not combined with
    /// `ROBIGO_FAIL_ALLOC_AT` ([`Cx::set_retry_torture`] refuses both).
    /// `ROBIGO_TORTURE_BUDGET=N,G` refuses the first `N` builds, then every
    /// `G`-th ([`robigo_heap::TortureBudget`]).
    ///
    /// It is compiled in only with the crate's `retry-torture` feature
    /// (`cargo build --release -p robigo-rtapi --features
    /// robigo-rtcore/retry-torture`): without it this is false, and the
    /// builds' check is compiled out.
    #[inline(always)]
    pub fn retry_torture(&self) -> bool {
        cfg!(feature = "retry-torture") && self.iso().retry_torture.get()
    }

    fn set_retry_torture_flag(&mut self, on: bool) {
        assert!(
            !on || cfg!(feature = "retry-torture"),
            "robigo: ROBIGO_RETRY_TORTURE needs robigo-rtcore built with its retry-torture feature \
             (cargo build --release -p robigo-rtapi --features robigo-rtcore/retry-torture)"
        );
        assert!(
            !on || !self.fail_alloc_set(),
            "robigo: ROBIGO_RETRY_TORTURE and ROBIGO_FAIL_ALLOC_AT both use E9's knob: set one"
        );
        self.iso().retry_torture.set(on);
    }

    /// Turn [`Cx::retry_torture`] mode on or off (`robigo-rt` reads
    /// `ROBIGO_RETRY_TORTURE`). Turning it on panics in a build without
    /// the `retry-torture` feature, which could not honor it, and with
    /// `ROBIGO_FAIL_ALLOC_AT` set (as the heap reads it), whose knob it
    /// would take over.
    pub fn set_retry_torture(&mut self, on: bool) {
        self.set_retry_torture_flag(on);
        if on {
            self.iso().retry_budget.set(robigo_heap::TortureBudget::from_env());
        }
    }

    /// Arm a held `ROBIGO_RETRY_TORTURE` after startup without reading
    /// `ROBIGO_TORTURE_BUDGET` again: the budget captured when
    /// [`Cx::set_retry_torture`] ran at install or restore stays in place.
    pub fn arm_retry_torture(&mut self) {
        self.set_retry_torture_flag(true);
    }

    /// GNU R's `MAYBE_SHARED(x)` where the answer decides whether `x` is
    /// written in place: always true under [`Cx::no_inplace`].
    #[inline(always)]
    pub fn shared(&self, x: crate::Ref<'_>) -> bool {
        self.no_inplace() || x.maybe_shared()
    }

    /// GNU R's `MAYBE_REFERENCED(x)` where the answer decides whether `x` is
    /// written in place: always true under [`Cx::no_inplace`].
    #[inline(always)]
    pub fn referenced(&self, x: crate::Ref<'_>) -> bool {
        self.no_inplace() || x.maybe_referenced()
    }

    /// The C state `options()` sets for the error and warning reports
    /// (errors.c's globals), which the condition system reads.
    #[inline(always)]
    pub fn report_options(&self) -> &ReportOptions {
        &self.iso().report_options
    }

    /// GNU R's `R_NoEcho`: whether the console, when R is not interactive,
    /// writes neither its prompt nor the lines it reads. The start-up
    /// options set it (`--no-echo`; true for Rscript, this default, false
    /// for `R -f FILE`), `options()`' initial `echo` is its negation, and
    /// `options(echo = )` sets it from then on.
    #[inline(always)]
    pub fn no_echo(&self) -> bool {
        self.iso().no_echo.get()
    }

    /// Set `R_NoEcho` ([`Cx::no_echo`]).
    pub fn set_no_echo(&self, on: bool) {
        self.iso().no_echo.set(on);
    }

    /// GNU R's `R_Quiet`: no greeting at the start, and `.RData` restored
    /// quietly. The start-up options set it (`--quiet`, or `--no-echo`:
    /// true for Rscript, this default, false for `R -f FILE`), `options()`'
    /// initial `quiet` is it, and `options(quiet = )` sets it from then on.
    #[inline(always)]
    pub fn quiet(&self) -> bool {
        self.iso().quiet.get()
    }

    /// Set `R_Quiet` ([`Cx::quiet`]).
    pub fn set_quiet(&self, on: bool) {
        self.iso().quiet.set(on);
    }

    /// A new stamp for a code object an evaluator made from R objects:
    /// never 0, never repeated in the isolate, increasing.
    #[inline]
    pub fn next_code_stamp(&self) -> u64 {
        let c = &self.iso().code;
        let s = c.last.get() + 1;
        c.last.set(s);
        s
    }

    /// Whether the code object stamped `stamp` still stands for what GNU R
    /// would run (docs/g3.md §9.3). `ast`: it was made for GNU R's AST walk
    /// of its source, so a write into a cell of the source
    /// ([`Cx::mark_code_source`] with [`CodeSource::Ast`]) makes it stale.
    /// `closure`: it is a closure's (its frame and argument handling come
    /// from the formals), so a write into any closure's formals
    /// ([`CodeSource::Formals`]) makes it stale. Code GNU R holds as byte
    /// code is never made stale by a write into its source: GNU R's byte
    /// code is an object of its own.
    #[inline(always)]
    pub fn code_is_current(&self, stamp: u64, ast: bool, closure: bool) -> bool {
        let c = &self.iso().code;
        // one load and compare: the floor of each kind is kept
        stamp >= c.floors[(ast as usize) | ((closure as usize) << 1)].get()
    }

    /// Fast check for `Op::Resume` / `Op::LoopResume`: equals
    /// `code_is_current(stamp, true, false)` when no frame/closure has
    /// `RDEBUG` set, and returns `false` while `debug_count != 0` so
    /// `boundary` can check `act.rho().rdebug()` out of line.
    #[inline(always)]
    pub fn ast_resume_is_current(&self, stamp: u64) -> bool {
        stamp >= self.iso().code.ast_resume_floor.get()
    }

    #[inline]
    fn sync_ast_resume_floor(&self) {
        let iso = self.iso();
        let f = if iso.debug_count.get() != 0 { u64::MAX } else { iso.code.floors[1].get() };
        iso.code.ast_resume_floor.set(f);
    }

    /// Mark the cells `x`'s code is made from as a source of code: from now
    /// on a write into one through a setter (`set_car`, `set_cdr`,
    /// `set_tag`, the C API's `SETCAR`, `SETCDR`, `SET_TAG`) makes the code
    /// [`Cx::code_is_current`] says depends on it stale.
    ///
    /// - [`CodeSource::Ast`]: `x` is an expression compiled for GNU R's AST
    ///   walk. Marked are a call's own cells (its function and argument
    ///   cells), and those of the calls among its arguments, at any depth,
    ///   `quote()`'s too: a write of a new head can make a quoted call code.
    ///   Not a pairlist or any other object a call holds as a value, which
    ///   code holds as a constant (a write into it is the same object's in
    ///   the AST and in the code, and §9.3's untracked raw writes cover the
    ///   rest).
    /// - [`CodeSource::Formals`]: `x` is a closure's formals. Marked are its
    ///   cells, and the cells of the calls among the defaults (as above).
    ///
    /// A marked call's whole tree is marked, always: a tracked write into a
    /// marked cell marks what it stores ([`Cx::note_code_write`]). So the
    /// walk stops at a call already marked: code made again from the same
    /// expression walks nothing, and a tree that reaches itself ends.
    pub fn mark_code_source(&self, x: crate::Ref<'_>, kind: CodeSource) {
        let bit = kind.bit();
        // SAFETY: `x` is a live object of this isolate; the cells reached
        // are live (traced fields of live cells), and the walk writes only
        // their `extra` header word, which no reader holds a borrow of.
        unsafe {
            match kind {
                CodeSource::Ast => mark_call(x.sexp(), bit),
                CodeSource::Formals => mark_cells(x.sexp(), bit),
            }
        }
    }

    /// The write of `v` into cell `x` that a setter is about to make
    /// (rtcore's `set_car`, `set_cdr`, `set_tag`; the C API's setters): if
    /// code was made from `x`, the code it stands for becomes stale, and
    /// `v`, now part of the same source, is marked as `x` is.
    #[inline(always)]
    pub fn note_code_write(&self, x: crate::Ref<'_>, v: crate::Ref<'_>) {
        // SAFETY: a `Ref`'s object is live: its header is readable.
        let e = unsafe { x.sexp().extra() };
        if e & (robigo_heap::extra::cell::AST_SOURCE | robigo_heap::extra::cell::FORMALS_SOURCE) != 0 {
            self.code_write_slow(e, v.sexp());
        }
    }

    #[cold]
    #[inline(never)]
    fn code_write_slow(&self, e: u16, v: Sexp) {
        let c = &self.iso().code;
        let floor = c.last.get() + 1;
        // a kind's floor rises with a write into a source it depends on
        for (kind, f) in c.floors.iter().enumerate() {
            let (ast, closure) = (kind & 1 != 0, kind & 2 != 0);
            if (ast && e & robigo_heap::extra::cell::AST_SOURCE != 0)
                || (closure && e & robigo_heap::extra::cell::FORMALS_SOURCE != 0)
            {
                f.set(floor);
            }
        }
        self.sync_ast_resume_floor();
        for bit in [robigo_heap::extra::cell::AST_SOURCE, robigo_heap::extra::cell::FORMALS_SOURCE] {
            if e & bit != 0 {
                // SAFETY: `v` is a live object (a `Ref`'s, from the caller);
                // as in `mark_code_source`. A new CAR is a call or a value,
                // a new CDR further cells of the same list: either is marked
                // throughout.
                unsafe { mark_cells(v, bit) }
            }
        }
    }

    /// The floors [`Cx::code_is_current`] compares with, (AST, closure): a
    /// test reads them to check that a run made no tracked write.
    pub fn code_floors(&self) -> (u64, u64) {
        let c = &self.iso().code;
        (c.floors[1].get(), c.floors[2].get())
    }
}

/// [`Cx::mark_code_source`]'s walk of the call `e` (anything else is not
/// walked): [`mark_cells`] of it, if it is not marked already.
///
/// # Safety
/// `e` is a live object; no reader holds a borrow of the headers of the
/// cells reached.
#[inline]
unsafe fn mark_call(e: Sexp, bit: u16) {
    // SAFETY: the caller's contract.
    unsafe {
        if e.typ() == LANGSXP && e.extra() & bit == 0 {
            mark_cells(e, bit);
        }
    }
}

/// The cells of the list from `c` along the CDRs (to the first one marked
/// already, or the end; `c` may be a call, a new CAR, or any value), and of
/// the calls among their CARs at any depth. A call already
/// marked is marked throughout and is not entered, so a call that reaches
/// itself ends the walk. The calls still to walk are a worklist, not the
/// native stack: data C nested deeply (and quoted) cannot overflow it, and
/// the worklist stays on the stack for the depths code has.
///
/// # Safety
/// As [`mark_call`]; `c` is any live object.
unsafe fn mark_cells(c: Sexp, bit: u16) {
    const INLINE: usize = 32;
    let mut inline = [Sexp::NULL; INLINE];
    let (mut n, mut spill) = (0usize, Vec::new());
    let mut next = Some(c);
    // SAFETY: the caller's contract; a cell's CAR and CDR are live.
    unsafe {
        while let Some(mut c) = next {
            while matches!(c.typ(), LANGSXP | LISTSXP | DOTSXP) && c.extra() & bit == 0 {
                c.set_extra(c.extra() | bit);
                let a = c.car();
                if a.typ() == LANGSXP && a.extra() & bit == 0 {
                    if n < INLINE {
                        inline[n] = a;
                        n += 1;
                    } else {
                        spill.push(a);
                    }
                }
                c = c.cdr();
            }
            next = spill.pop().or_else(|| {
                n = n.checked_sub(1)?;
                Some(inline[n])
            });
        }
    }
}

/// What a cell marked by [`Cx::mark_code_source`] is a source of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeSource {
    /// An expression compiled for GNU R's AST walk.
    Ast,
    /// A closure's formals.
    Formals,
}

impl CodeSource {
    fn bit(self) -> u16 {
        match self {
            CodeSource::Ast => robigo_heap::extra::cell::AST_SOURCE,
            CodeSource::Formals => robigo_heap::extra::cell::FORMALS_SOURCE,
        }
    }
}

/// The isolate's code stamps (docs/g3.md §9.3): the last one handed out,
/// and the floors below which code of each kind is stale, indexed by
/// `ast | closure << 1` (the floor of AST closure code is the higher of the
/// other two).
#[derive(Default, Persist)]
pub(crate) struct CodeStamps {
    last: Cell<u64>,
    floors: [Cell<u64>; 4],
    ast_resume_floor: Cell<u64>,
}

/// errors.c's globals that `options()` sets (options.c's `do_options`) and
/// the error and warning reports read: `R_WarnLength`
/// (`warning.length`), `R_ShowErrorMessages` (`show.error.messages`;
/// `R_tryEvalSilent` turns it off for its evaluation), `R_ShowErrorCalls`
/// (`showErrorCalls`), `R_ShowWarnCalls` (`showWarnCalls`) and
/// `R_NShowCalls` (`showNCalls`). The defaults are GNU R's (Defn.h),
/// which `InitOptions` copies into `options()`' list: the system profile's
/// `Common.R` then sets `showErrorCalls` when R is not interactive.
#[derive(Debug, Persist)]
pub struct ReportOptions {
    pub warn_length: Cell<usize>,
    pub show_error_messages: Cell<bool>,
    pub show_error_calls: Cell<bool>,
    pub show_warn_calls: Cell<bool>,
    pub n_show_calls: Cell<usize>,
}

impl Default for ReportOptions {
    fn default() -> ReportOptions {
        ReportOptions {
            warn_length: Cell::new(1000),
            show_error_messages: Cell::new(true),
            show_error_calls: Cell::new(false),
            show_warn_calls: Cell::new(false),
            n_show_calls: Cell::new(50),
        }
    }
}

/// Restores a suspended capability's frame and the C API's thread-local,
/// and resumes it.
struct Suspend {
    iso: NonNull<Isolate>,
    frame: Frame,
    /// the thread-local's value before (whether it was the home block),
    /// and this isolate's block
    cg: *mut crate::capi::CGlobals,
    was_home: bool,
    g: *mut crate::capi::CGlobals,
}

impl Drop for Suspend {
    fn drop(&mut self) {
        // SAFETY: made in `call_out` from a live capability, whose borrow
        // keeps the isolate alive until this guard is dropped.
        let iso = unsafe { self.iso.as_ref() };
        debug_assert!(!iso.active.get(), "robigo: a callback did not end before its native call returned");
        iso.restore(self.frame);
        crate::capi::restore_current(self.cg, self.was_home, self.g);
        if iso.has_name_cache.get() || iso.has_attr_cache.get() {
            iso.index_cache.borrow_mut().clear(&iso.has_name_cache, &iso.has_attr_cache);
        }
        // the native code may have set R_CStackLimit (rJava after the JVM's
        // guard pages)
        iso.contexts().sync_c_stack();
        iso.active.set(true);
    }
}

/// The way back into an isolate whose capability is suspended by
/// [`Cx::call_out`]: what a C export uses to obtain its `Cx` (A1 reaches the
/// isolate through the one C-export thread-local, L6). `Copy`, `!Send`.
#[derive(Clone, Copy)]
pub struct Reentry<'c> {
    iso: NonNull<Isolate>,
    /// the suspended capability's borrow (a `fn` type: only the lifetime
    /// matters; `iso` makes `Reentry` `!Send`)
    _c: PhantomData<fn() -> &'c mut Cx>,
}

impl Reentry<'_> {
    /// Run `f` with a fresh capability (a callback). Panics if a capability
    /// of the isolate is running: a callback needs the outer one suspended.
    pub fn enter<R>(self, f: impl FnOnce(&mut Cx) -> R) -> R {
        // SAFETY: the suspended capability's borrow (`'c`) keeps the isolate
        // alive, and `Reentry` is `!Send`, so this is its thread.
        unsafe { enter_raw(self.iso.as_ptr(), f) }
    }

    /// The isolate, for the C side: what [`enter_raw`] takes back.
    pub fn as_ptr(self) -> *mut Isolate {
        self.iso.as_ptr()
    }
}

/// [`Reentry::enter`] from a raw isolate pointer: the C exports' way in.
///
/// # Safety
/// `iso` comes from [`Reentry::as_ptr`] of a capability that stays
/// suspended for this whole call (so the isolate is live), on this thread.
#[cfg_attr(feature = "poison-dead", track_caller)]
pub unsafe fn enter_raw<R>(iso: *mut Isolate, f: impl FnOnce(&mut Cx) -> R) -> R {
    // SAFETY: the caller's contract: `iso` is a live isolate.
    let iso = unsafe { NonNull::new_unchecked(iso) };
    // SAFETY: as above.
    let i = unsafe { iso.as_ref() };
    // First: C that enters while R code runs (a signal handler) is refused
    // before the entry touches the isolate's caches or its limit field.
    if i.active.replace(true) {
        reentered_while_active();
    }
    if i.check_health() == IsolateHealth::Poisoned {
        i.active.set(false);
        poisoned_isolate(i.poison_reason.get().unwrap_or("isolate poisoned"));
    }
    // Native C code may have mutated a cached STRSXP/attrib before calling
    // back into R (e.g. `Rf_eval`): clear transient caches on reentry as well
    // as on native return (`Suspend::drop`).
    if i.has_name_cache.get() || i.has_attr_cache.get() {
        i.index_cache.borrow_mut().clear(&i.has_name_cache, &i.has_attr_cache);
    }
    // ... and R_CStackLimit, before code that checks it
    i.contexts().sync_c_stack_limit();
    let _end = EndCallback { iso, frame: i.frame() };
    // No scope is open in the callback: a scope of the suspended capability
    // cannot root anything here, where the callback's end would drop it.
    i.innermost.set(0);
    let mut cx = capability(iso);
    f(&mut cx)
}

#[cold]
#[inline(never)]
fn reentered_while_active() -> ! {
    panic!("robigo: re-entry into an isolate whose capability is running (suspend it with Cx::call_out)")
}

#[cold]
#[inline(never)]
pub(crate) fn poisoned_isolate(reason: &'static str) -> ! {
    panic!("robigo: isolate is poisoned ({reason}); dispose of the isolate cleanly")
}

/// Ends a callback: restores its frame and suspends the isolate again.
struct EndCallback {
    iso: NonNull<Isolate>,
    frame: Frame,
}

impl Drop for EndCallback {
    fn drop(&mut self) {
        // SAFETY: `enter_raw`'s contract keeps the isolate alive for the call
        // this guard belongs to.
        let iso = unsafe { self.iso.as_ref() };
        iso.restore(self.frame);
        iso.active.set(false);
    }
}

/// The process's live isolates, counted under this lock (an isolate is
/// counted from before its construction does anything fallible until its
/// teardown is over: [`Registration`]). `clib::env_writer` holds it, with
/// clib's environment lock, for a whole `Sys.setenv`/`Sys.unsetenv` call,
/// so on a glibc older than `clib::MIN_GLIBC` no second isolate starts (and
/// so no other robigo thread can be inside `getenv`) while the environment
/// changes. It is first in the process's lock order, and the fork handlers
/// hold it across a `fork` (robigo-heap's `fork.rs`). In a forked child
/// the count still includes the other threads' isolates, which the child
/// does not have; on an older glibc that only refuses environment writes
/// there.
static LIVE_ISOLATES: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

/// [`LIVE_ISOLATES`] locked (a panic while it was held left a count that
/// is still right: nothing panics between its reads and writes).
/// [`LIVE_ISOLATES`]' address, for a fork test's report of a hung child.
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) fn live_isolates_addr() -> *const () {
    (&raw const LIVE_ISOLATES).cast()
}

pub(crate) fn live_isolates() -> std::sync::MutexGuard<'static, usize> {
    LIVE_ISOLATES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The guards `fork_take` holds across a fork, released by `fork_release`
/// on both sides: only the forking thread touches them, between the two
/// handlers.
type ForkHeld = (
    std::sync::MutexGuard<'static, usize>,
    std::sync::RwLockWriteGuard<'static, ()>,
    (std::sync::MutexGuard<'static, ()>, u32),
    robigo_kernels::ForkGuard,
);

struct ForkGuards(std::cell::UnsafeCell<Option<ForkHeld>>);

// SAFETY: written by a fork's `prepare` handler and read by the same fork's
// `parent` or `child` handler, on the forking thread (the C library runs
// them around `fork`). Two forks on two threads never overlap here:
// robigo-heap's `FORK` lock, taken first in `prepare` and released last
// after `parent`/`child`, serializes whole forks, so one fork's handlers
// alone reach the slot at a time.
unsafe impl Sync for ForkGuards {}

static FORK_GUARDS: ForkGuards = ForkGuards(std::cell::UnsafeCell::new(None));

/// The fork handlers' `prepare` for this crate's locks, in the process's
/// order (robigo-heap's `fork.rs`): the live isolates, the environment's
/// lock exclusive, the time zone session's, then the kernel worker pool's
/// (`DISPATCH_GATE` -> `POOL_STATE`, leaf with respect to locks 0–4).
fn fork_take() {
    let live = live_isolates();
    let env = crate::clib::env_write_lock();
    let tz = crate::clib::tz_session_fork_take();
    let kernels = robigo_kernels::fork_prepare();
    // SAFETY: as for `ForkGuards`: this fork alone, under `FORK`; the slot
    // is empty (the previous fork's `fork_release` took it). That relies on
    // the C library running `parent` after every `prepare`, a fork that
    // fails included: glibc does (verified on 2.44: a fork refused with
    // EAGAIN runs prepare, then parent; `fork_tests`'
    // `a_failed_fork_releases_the_locks`).
    unsafe { *FORK_GUARDS.0.get() = Some((live, env, tz, kernels)) };
}

/// The fork handlers' `parent` and `child` for this crate's locks: the
/// reverse order (the kernel worker pool's, the time zone session's, `ENV`,
/// then the live isolates). In the child the forking thread is the guards'
/// owner, so unlocking is its own, and the kernel pool marks the child
/// permanently sequential.
fn fork_release() {
    // SAFETY: as for `ForkGuards`.
    if let Some((live, env, (tz, pid), kernels)) = unsafe { (*FORK_GUARDS.0.get()).take() } {
        robigo_kernels::fork_release(kernels);
        crate::clib::tz_session_fork_release(tz, pid);
        drop(env);
        drop(live);
    }
}

/// Read `ROBIGO_THREADS` and `ROBIGO_PAR_MIN` through `robigo-inputs` and
/// apply them to `robigo-kernels`. Returns `Err(msg)` on an invalid setting.
pub fn configure_kernels_from_env() -> Result<(), String> {
    let threads_raw = robigo_inputs::var_os("ROBIGO_THREADS");
    let par_min_raw = robigo_inputs::var_os("ROBIGO_PAR_MIN");
    // Fast path for the default unset case: avoids faulting `.text.cold`
    // (`robigo_kernels`) into RSS on single-threaded startups.
    if threads_raw.as_ref().is_none_or(|v| v.is_empty())
        && par_min_raw.as_ref().is_none_or(|v| v.is_empty())
        && robigo_kernels::effective_threads() == 1
        && robigo_kernels::par_min_override() == 0
    {
        return Ok(());
    }
    configure_kernels_from_env_slow(threads_raw, par_min_raw)
}

#[cold]
#[inline(never)]
fn configure_kernels_from_env_slow(
    threads_raw: Option<std::ffi::OsString>,
    par_min_raw: Option<std::ffi::OsString>,
) -> Result<(), String> {
    let threads_raw = threads_raw.unwrap_or_default();
    let threads = robigo_kernels::parse_threads_spec(threads_raw.as_encoded_bytes(), || {
        robigo_inputs::available_parallelism(robigo_inputs::Why::process(
            "available_parallelism",
            "kernel pool thread count only; outputs are bit-identical",
        ))
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
    })?;
    let par_min_raw = par_min_raw.unwrap_or_default();
    let par_min = robigo_kernels::parse_par_min(par_min_raw.as_encoded_bytes())?;
    robigo_kernels::configure(robigo_kernels::Config { threads, par_min });
    Ok(())
}

/// The constructor: this crate's locks given to the fork handlers before
/// `main`, while the process has one thread, so no fork can see one held
/// before the handlers know it.
#[cfg(all(any(target_os = "linux", target_os = "macos"), not(miri)))]
extern "C" fn set_fork_locks_at_load() {
    robigo_heap::set_fork_locks(fork_take, fork_release);
}

// SAFETY: an `.init_array` entry is a function of no arguments that the
// loader calls once, before `main`; `set_fork_locks_at_load` stores two
// atomics and needs nothing of std's runtime.
#[cfg(all(target_os = "linux", not(miri)))]
#[used]
#[unsafe(link_section = ".init_array")]
static SET_FORK_LOCKS_AT_LOAD: extern "C" fn() = set_fork_locks_at_load;

// SAFETY: a `__DATA,__mod_init_func` entry on Mach-O is a function of no
// arguments that dyld calls once, before `main`; `set_fork_locks_at_load`
// stores two atomics and needs nothing of std's runtime.
#[cfg(all(target_os = "macos", not(miri)))]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func,mod_init_funcs")]
static SET_FORK_LOCKS_AT_LOAD: extern "C" fn() = set_fork_locks_at_load;

/// [`LIVE_ISOLATES`] if no one holds it (a test's probe).
#[cfg(test)]
pub(crate) fn live_isolates_try_lock() -> Option<std::sync::MutexGuard<'static, usize>> {
    LIVE_ISOLATES.try_lock().ok()
}

/// How many isolates the process has now (constructions under way
/// included).
pub fn live_isolate_count() -> usize {
    *live_isolates()
}

/// One isolate's place in [`LIVE_ISOLATES`]: made before the isolate's
/// construction does anything that can fail and owned by the isolate, so
/// that a panic in construction or teardown takes it out exactly once,
/// and the isolate stays counted throughout its teardown.
struct Registration(());

impl Registration {
    fn new() -> Registration {
        let mut live = live_isolates();
        if *live == 0 {
            crate::limits::R_interrupts_suspended.store(0, std::sync::atomic::Ordering::Relaxed);
            crate::limits::R_interrupts_pending.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        *live += 1;
        Registration(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        *live_isolates() -= 1;
    }
}

/// An isolate and its first capability: what an embedder (the `robigo-rt`
/// binary, a test) creates. Dropping it frees the isolate and its heap.
///
/// It stays on the thread that made it: the C API's thread-locals
/// (`robigo_cg`, the home block) name that thread's isolate, so it is not
/// `Send`:
///
/// ```compile_fail,E0277
/// let iso = robigo_rtcore::OwnedIsolate::new();
/// std::thread::spawn(move || drop(iso));
/// ```
pub struct OwnedIsolate {
    // dropped after `Drop::drop`'s teardown (or during its unwinding)
    _registration: Registration,
    cx: Capability<[(); 0]>,
}

impl OwnedIsolate {
    /// Create an isolate with default [`Options`].
    ///
    /// # Panics
    /// Panics if `ROBIGO_THREADS` or `ROBIGO_PAR_MIN` is set to a value that
    /// [`configure_kernels_from_env`] rejects; callers that want a typed error
    /// (as the CLI does before exiting with status 2) can call
    /// [`configure_kernels_from_env`] first.
    pub fn new() -> OwnedIsolate {
        OwnedIsolate::with_options(Options::default())
    }

    /// Create an isolate with explicit [`Options`].
    ///
    /// # Panics
    /// Panics if `ROBIGO_THREADS` or `ROBIGO_PAR_MIN` is set to a value that
    /// [`configure_kernels_from_env`] rejects (call
    /// [`configure_kernels_from_env`] first to handle invalid values without
    /// panicking), or if `opts.max_vsize` is below the initial vector heap size.
    pub fn with_options(opts: Options) -> OwnedIsolate {
        // the fork handlers know this crate's locks before this isolate
        // takes one. The constructor did it before `main`; this repeats it
        // in case a linker dropped the constructor. That fallback is
        // best-effort: another thread that already held one of these locks
        // before this first call could still be caught by a fork.
        robigo_heap::set_fork_locks(fork_take, fork_release);
        if let Err(m) = configure_kernels_from_env() {
            panic!("robigo: {m}");
        }
        // counted before it can run anything (an environment write waits);
        // a panic below takes the count back
        let registration = Registration::new();
        // a new symbol's bits come from its name (H5): before any install
        robigo_heap::set_symbol_bits(crate::sym::symbol_bits);
        // The heap's allocation never collects (H2), and no C segment is open
        // until a native call opens one, so no Rust frame is ever scanned
        // (docs/g3.md §3).
        let mut core = Core::with_heap_sizes(robigo_heap::HeapSizeOverrides {
            vsize: opts.vsize,
            nsize: opts.nsize,
            max_vsize: None,
            max_nsize: opts.max_nsize,
        });
        // R: memory.c:R_SetMaxVSize refuses a limit below the current size
        if let Some(limit) = opts.max_vsize {
            assert!(core.set_max_vsize(Some(limit)), "robigo: a vector memory limit below the vector heap's size");
        }
        let contexts = Contexts::new(core.nil(), core.stack_bounds());
        let envs = crate::env::EnvState::new(&mut core);
        let rsyms = crate::sym::install_rsyms(&mut core);
        // R: names.c:InitNames, R_RestartToken = mkSymMarker(mkChar(""))
        let restart_token = core.new_marker_symbol().expect("robigo: no room for R_RestartToken");
        crate::capi::check_layout();
        let capi = crate::capi::CApi::new(
            crate::capi::constants(&mut core, &envs),
            crate::capi::symbols(&rsyms),
            crate::capi::logicals(&mut core),
            opts.ppsize.unwrap_or(crate::capi::PPSTACK_SIZE),
        );
        let iso = Box::new(Isolate {
            heap: core.id(),
            nil: core.nil(),
            na_string: core.na_string(),
            blank_string: core.blank_string(),
            unbound: core.unbound(),
            missing_arg: core.missing_arg(),
            restart_token,
            rsyms,
            embedded_nul: Default::default(),
            core: UnsafeCell::new(core),
            poll: AtomicU32::new(0),
            innermost: Cell::new(0),
            scope_serial: Cell::new(0),
            active: Cell::new(true),
            ext: UnsafeCell::new(Vec::new()),
            ext_index: UnsafeCell::new(Vec::new()),
            ext_meta: UnsafeCell::new(Vec::new()),
            start_inputs: std::cell::OnceCell::new(),
            hooks: Cell::new(Hooks::default()),
            locale: Cell::new(opts.locale),
            locale_names: Default::default(),
            startup_locale_names: Default::default(),
            icu_collate: Cell::new(IcuCollate::NotInUse),
            icu_collator: Default::default(),
            icu_override: Cell::new(false),
            seq_recycle_warned: Cell::new(false),
            cpoly_relstp: Cell::new(0.0),
            temp_dir: Default::default(),
            env_writes: std::cell::OnceCell::new(),
            loader_depth: Cell::new(0),
            transition_mode: Cell::new(None),
            process_interrupts: Cell::new(false),
            frame_event_hook: Cell::new(None),
            env_shared_depth: Cell::new(0),
            warn_partial_match_args: Cell::new(false),
            watched_changes: Cell::new(0),
            method_defs: Cell::new(0),
            warn_partial_match_attr: Cell::new(false),
            warn_partial_match_dollar: Cell::new(false),
            out_dec: Cell::new(OutDec::from_bytes(b".")),
            scipen: Cell::new(0),
            has_name_cache: Cell::new(false),
            has_attr_cache: Cell::new(false),
            index_cache: std::cell::RefCell::new(crate::index_cache::IndexCache::new()),
            no_inplace: Cell::new(false),
            retry_torture: Cell::new(false),
            retry_budget: Cell::new(robigo_heap::TortureBudget::UNLIMITED),
            numeric_policy: Cell::new(NumericPolicy::Exact),
            code: CodeStamps::default(),
            report_options: ReportOptions::default(),
            no_echo: Cell::new(true),
            quiet: Cell::new(true),
            tracing_state: Cell::new(true),
            debugging_state: Cell::new(true),
            browser_last_command: Cell::new(b'n'),
            debug_count: Cell::new(0),
            fun_trace_count: Cell::new(0),
            debug_or_trace_count: Cell::new(0),
            rtrace_count: Cell::new(0),
            last_resync_gc: Cell::new(0),
            traced_syms: std::cell::RefCell::new(Vec::new()),
            console: std::cell::RefCell::new(crate::console::Console::std()),
            out_sink: Cell::new(None),
            err_sink: Cell::new(None),
            roots: UnsafeCell::new(Roots {
                stack: ValueStack::new(opts.value_stack_slots),
                globals: Globals::default(),
                exits: PendingExits::default(),
                contexts,
                envs,
                warnings: Warnings::default(),
                capi,
            }),
            time_limits_configured: Cell::new(false),
            time_limits: Cell::new(crate::limits::TimeLimits::new()),
            nls_active: Cell::new(false),
            locale_gen: Cell::new(0),
            gettext: Cell::new(|_, _, _, _| None),
            health: Cell::new(IsolateHealth::Healthy),
            poison_reason: Cell::new(None),
            checkpoint_hooks: Cell::new(None),
            g6_probe_active: Cell::new(false),
            prof_tick: Cell::new(None),
            jit_retire_tick: Cell::new(None),
            profmem_hook: Cell::new(None),
        });
        let iso = NonNull::from(Box::leak(iso));
        // SAFETY: the isolate is boxed and never moves; nothing else refers
        // to its roots yet.
        // (ROBIGO_GC_MOVE=1, read by the core when it was made: the exports
        // mark what they hand to C from the start)
        unsafe {
            let i = iso.as_ref();
            let moving = i.core().gc_move();
            let capi = &mut (*i.roots.get()).capi;
            capi.set_isolate(iso.as_ptr());
            capi.g.gc_move.set(moving as std::ffi::c_int);
            capi.g.set_locale(i.locale.get());
        }
        // SAFETY: the isolate is boxed and never moves, and its `poll` field
        // outlives its core (declared after it); nothing else refers to the
        // core yet.
        unsafe {
            let i = iso.as_ref();
            i.core().set_poll_word(NonNull::from(&i.poll));
        }
        // SAFETY: the contexts are in the leaked isolate, which never
        // moves, and nothing has read their limit word yet.
        unsafe { iso.as_ref().contexts().cstack_words.place() };
        let owned = OwnedIsolate { _registration: registration, cx: capability(iso) };
        adopt_home(&owned.cx);
        owned
    }

    /// Finalize a decoded `Isolate` (from [`OwnedIsolate::from_image`]) with
    /// per-process wiring: fork lock handlers, registration, `heap` id, C
    /// globals (`isolate`, `gc_move`, `locale`), poll word, C stack bounds,
    /// value stack capacity, and `adopt_home`.
    pub(crate) fn finish_from_decoded(mut iso: Isolate, opts: Options) -> OwnedIsolate {
        robigo_heap::set_fork_locks(fork_take, fork_release);
        if let Err(m) = configure_kernels_from_env() {
            panic!("robigo: {m}");
        }
        let registration = Registration::new();
        robigo_heap::set_symbol_bits(crate::sym::symbol_bits);
        crate::capi::check_layout();
        // SAFETY: `iso` is owned exclusively here before leaking.
        let (heap_id, nil, stack_bounds, moving) = unsafe {
            let core = &mut *iso.core.get();
            if let Some(limit) = opts.max_vsize {
                assert!(core.set_max_vsize(Some(limit)), "robigo: a vector memory limit below the vector heap's size");
            }
            (core.id(), core.nil(), core.stack_bounds(), core.gc_move())
        };
        iso.heap = heap_id;
        // SAFETY: exclusive ownership of `iso` before leaking.
        unsafe {
            let roots = &mut *iso.roots.get();
            if opts.value_stack_slots != (1 << 20) {
                roots.stack = ValueStack::new(opts.value_stack_slots);
            }
            roots.contexts.rebind_after_load(nil, stack_bounds);
        }
        let iso = NonNull::from(Box::leak(Box::new(iso)));
        // SAFETY: the isolate is boxed and never moves; nothing else refers to
        // its roots or core yet.
        unsafe {
            let i = iso.as_ref();
            let capi = &mut (*i.roots.get()).capi;
            capi.set_isolate(iso.as_ptr());
            capi.g.gc_move.set(moving as std::ffi::c_int);
            capi.g.set_locale(i.locale.get());
            i.core().set_poll_word(NonNull::from(&i.poll));
            i.contexts().cstack_words.place();
        }
        let owned = OwnedIsolate { _registration: registration, cx: capability(iso) };
        adopt_home(&owned.cx);
        owned
    }

    /// Give this isolate the process environment's writes (`Sys.setenv`,
    /// `Sys.unsetenv`): the embedder's [`crate::clib::EnvWrites`], whose
    /// `assume` stated the contract. Once: a second grant is ignored.
    pub fn grant_env_writes(&mut self, w: crate::clib::EnvWrites) {
        let cx: &Cx = &self.cx;
        let _ = cx.iso().env_writes.set(w);
    }

    /// Current health of this isolate ([`IsolateHealth::Healthy`] or
    /// [`IsolateHealth::Poisoned`]). Safe to inspect even when poisoned.
    #[inline]
    pub fn health(&self) -> IsolateHealth {
        let cx: &Cx = &self.cx;
        cx.health()
    }

    /// Whether this isolate has been poisoned and may only be dropped.
    #[inline]
    pub fn is_poisoned(&self) -> bool {
        self.health() == IsolateHealth::Poisoned
    }

    /// Reason recorded when this isolate was poisoned, if any.
    #[inline]
    pub fn poison_reason(&self) -> Option<&'static str> {
        let cx: &Cx = &self.cx;
        cx.poison_reason()
    }

    /// Borrow the capability if the isolate is healthy, or return the poison
    /// reason if it has been poisoned.
    #[inline]
    pub fn try_cx(&mut self) -> Result<&mut Cx, &'static str> {
        if self.is_poisoned() {
            return Err(self.poison_reason().unwrap_or("isolate poisoned"));
        }
        Ok(&mut self.cx)
    }

    /// The capability. One at a time: it is borrowed from the owner.
    ///
    /// # Panics
    /// Panics if the isolate is [`IsolateHealth::Poisoned`]; inspect
    /// [`OwnedIsolate::health`] or use [`OwnedIsolate::try_cx`] before reusing
    /// an isolate after a caught panic, and drop it cleanly when poisoned.
    pub fn cx(&mut self) -> &mut Cx {
        if self.is_poisoned() {
            poisoned_isolate(self.poison_reason().unwrap_or("isolate poisoned"));
        }
        &mut self.cx
    }

    /// Internal unchecked capability access for teardown paths (`Drop`,
    /// `ProcessRuntime::release`) that must succeed even when poisoned.
    #[inline]
    pub(crate) fn cx_unchecked(&mut self) -> &mut Cx {
        &mut self.cx
    }

    /// Hand the isolate to the C code of an application that embeds R
    /// (GNU R's embedded R: `Rf_initEmbeddedR` returns and the application
    /// calls the C API from its own frames). Every frame of the thread is
    /// C's from here: the capability is suspended as a native transition
    /// suspends it, in [`crate::NativeTransition::Host`] mode, the C API's
    /// thread-local names this isolate, and a C segment is open from the
    /// thread's stack top, so the application's frames are scanned
    /// conservatively whenever an export it calls collects.
    ///
    /// Where a host-driven session's top level lives: at this boundary.
    /// There is no native entry under the application's frames, so each
    /// export the application calls runs as its own top level. An exit
    /// that lands on a record the application made through the API
    /// (`R_tryEval`, `R_ToplevelExec`, `R_UnwindProtect`) ends there; one
    /// that would reach the application's frames (an error outside them)
    /// has nowhere to land and aborts, where GNU R jumps to the
    /// `R_Toplevel` frame `setup_Rmainloop` left (#1246). The application's
    /// callbacks that the session calls (the front end's `ptr_R_*`) are
    /// bounded [`crate::NativeTransition::Host`] transitions of their own
    /// ([`Cx::transition_host`]): each opens a record and a C segment at the
    /// call, so a callback that calls back into R through the API, or
    /// raises an R error, lands there. [`OwnedIsolate::leave_host`] takes
    /// the isolate back.
    ///
    /// # Safety
    /// The thread is the one the isolate was made on (the core measured its
    /// stack), no capability of the isolate is borrowed, and until
    /// `leave_host` the isolate is reached only through C API exports
    /// called on this thread: the owner is neither used nor dropped.
    pub unsafe fn enter_host(&mut self) -> Hosted {
        let cx: &Cx = &self.cx;
        let iso = cx.iso();
        // (checked before anything changes: a refused hand-over leaves the
        // thread as it was)
        assert!(iso.active.get(), "robigo: a suspended capability handed to the host");
        // SAFETY: no other reference into the core is live (the caller's
        // contract: no capability is borrowed).
        let core = unsafe { iso.core() };
        assert_eq!(core.scan_top(), 0, "robigo: the host's C segment opened inside another");
        let g = cx.cglobals_ptr();
        let cg = crate::capi::set_current(g);
        let was_home = crate::capi::is_home(cg);
        let frame = iso.frame();
        core.set_scan_top(core.stack_bounds().1);
        let mode = iso.transition_mode.replace(Some(crate::native::NativeTransition::Host));
        iso.active.set(false);
        Hosted { iso: cx.iso_ptr(), frame, cg, was_home, g, mode, _thread: std::marker::PhantomData }
    }

    /// Take the isolate back from the host ([`OwnedIsolate::enter_host`]):
    /// the C segment closed, the thread-local restored (the thread's home
    /// block, if the host found it there, as a native entry's end restores
    /// it), the transition mode and the capability resumed.
    ///
    /// # Safety
    /// `h` is the token `enter_host` returned for this isolate, on this
    /// thread, and no export of the isolate is running.
    pub unsafe fn leave_host(&mut self, h: Hosted) {
        let cx: &Cx = &self.cx;
        assert!(h.iso == cx.iso_ptr(), "robigo: a host's token taken back by another isolate");
        let iso = cx.iso();
        assert!(!iso.active.get(), "robigo: the host left an isolate whose capability runs");
        // SAFETY: no capability runs, so no other reference into the core.
        unsafe { iso.core() }.set_scan_top(0);
        iso.restore(h.frame);
        crate::capi::restore_current(h.cg, h.was_home, h.g);
        iso.transition_mode.set(h.mode);
        if iso.has_name_cache.get() || iso.has_attr_cache.get() {
            iso.index_cache.borrow_mut().clear(&iso.has_name_cache, &iso.has_attr_cache);
        }
        // the application's code may have set R_CStackLimit or
        // R_CStackStart: read them back, as a native call's end does
        // (`Suspend`'s drop)
        iso.contexts().sync_c_stack();
        iso.active.set(true);
    }
}

/// An isolate handed to the embedding application's C code
/// ([`OwnedIsolate::enter_host`]): what [`OwnedIsolate::leave_host`]
/// restores. `!Send`: it belongs to the thread that made it.
#[must_use = "the host's isolate is taken back with OwnedIsolate::leave_host"]
pub struct Hosted {
    /// the isolate handed over
    iso: NonNull<Isolate>,
    frame: Frame,
    /// the thread-local's value before, whether that was the thread's home
    /// block, and this isolate's block
    cg: *mut crate::capi::CGlobals,
    was_home: bool,
    g: *mut crate::capi::CGlobals,
    /// the transition mode before
    mode: Option<crate::native::NativeTransition>,
    _thread: std::marker::PhantomData<*mut ()>,
}

impl Default for OwnedIsolate {
    fn default() -> Self {
        Self::new()
    }
}

/// POSIX/glibc rule: `C`, `POSIX`, `C.*`, `POSIX.*` suppress NLS translation
/// and ignore `LANGUAGE`.
fn is_c_messages_locale(lc_messages: &[u8]) -> bool {
    lc_messages.is_empty()
        || lc_messages == b"C"
        || lc_messages == b"POSIX"
        || lc_messages.starts_with(b"C.")
        || lc_messages.starts_with(b"POSIX.")
}

/// Make a new isolate its thread's home if the thread has none: the C
/// API's thread-local names it on its thread between native calls too
/// (docs/g3.md §11), and a home takes the process's C stack words over if
/// no isolate holds them (`limits::CStackWords`). Also publishes the
/// process-wide fallback C API constants block (`capi::register_fallback`,
/// `#1306`) so foreign worker threads (OpenMP) never see a null `robigo_cg`.
/// The one place that assigns these; [`release_home`] releases them.
fn adopt_home(cx: &Cx) {
    let g = cx.cglobals_ptr();
    crate::capi::register_fallback(g);
    if crate::capi::adopt_home(g) {
        cx.iso().contexts().claim_c_stack_words();
    }
}

/// Undo [`adopt_home`] when the isolate ends: the thread has no home, the
/// C stack words (if it held them) return to GNU R's initial values, and any
/// per-isolate fallback C globals owned by this isolate are cleared so no
/// dangling heap pointers outlive it. An isolate of the thread that lives on
/// is not promoted to either.
fn release_home(cx: &Cx) {
    let g = cx.cglobals_ptr();
    crate::capi::unregister_fallback(g);
    cx.iso().contexts().release_c_stack_words();
    crate::capi::release_home(g);
}

impl Drop for OwnedIsolate {
    fn drop(&mut self) {
        crate::limits::ProcessRuntime::release(self);
        // Rf_endEmbeddedR's R_CleanTempDir — bypass `self.cx()` health check
        // so dropping a poisoned isolate always succeeds cleanly.
        let cx: &Cx = &self.cx;
        cx.clean_temp_dir();
        release_home(cx);
        // SAFETY: made by `Box::leak` in `with_options` and freed once, here.
        // A capability cannot be moved out of its storage (`Cx` is
        // unsized), so this owner's still names its isolate, and every
        // capability of the isolate was borrowed from this owner or lived
        // inside a callback of one that was: those have ended.
        drop(unsafe { Box::from_raw(self.cx.iso.as_ptr()) });
        // (the registration is dropped after this, with the fields)
    }
}
