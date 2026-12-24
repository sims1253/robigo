#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![deny(unsafe_code)]

const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

pub mod altrep;
mod capi;
mod checkpoint;
pub mod clib;
mod console;
mod context;
mod env;
mod exit;
mod fill;
mod frames;
mod fresh;
mod front_end;
mod handle;
mod hooks;
pub mod icu;
mod index_cache;
mod isolate;
pub mod lapack;
mod limits;
pub mod loader;
mod namebuf;
mod native;
mod outcome;
mod persist;
mod ppacct;
mod raw;
mod records;
mod root;
mod sym;
mod sys;
pub use sys::map_file_readonly;

// R: Rinternals.h:R_XLEN_T_MAX
#[cfg(target_pointer_width = "64")]
pub const R_XLEN_T_MAX: i64 = 4_503_599_627_370_496;
#[cfg(target_pointer_width = "32")]
pub const R_XLEN_T_MAX: i64 = i32::MAX as i64;
// (every length below it is a usize)
const _: () = assert!(R_XLEN_T_MAX as u64 <= usize::MAX as u64);
mod vstack;
// R1b: collection points and in-place writes
mod collect;
mod edit;
// (WASI and Windows have no fork)
#[cfg(all(test, unix, not(miri)))]
mod fork_tests;
#[cfg(all(test, not(miri)))]
mod freeze_tests;
#[cfg(all(test, not(miri)))]
mod image_tests;
#[cfg(all(test, not(miri)))]
mod late_freeze_tests;

pub use capi::{
    CGlobals, CParseState, PARSE_CONTEXT_SIZE, PARSE_ERROR_SIZE, PP_REDZONE, PPSTACK_SIZE, R_MB_CUR_MAX, mbcslocale,
    utf8locale,
};

// Package C's allocVector and ScalarLogical without a machine entry (api.c)
pub use native::{alloc_vector_for_c, logical_for_c};

pub use checkpoint::{CheckpointHooks, EvalCheckpoint, TransactionalPanic, panic_payload_message};
pub use console::{Console, SharedBuf, SinkHook};
pub use context::{
    Context, ContextId, CtxRef, FunctionContext, Left, OnExitEval, Promargs, PromargsFill, RawFunctionContext,
    SessionReset, c_layout, check_layout, ctxt,
};
pub use edit::UniqueList;
pub use env::{
    ArgLoc, ArgSlot, ArgValue, Binding, BindingType, BindingValue, HashProfile, Lookup, RawArg, RawBinding, Scalar,
    SetVarTarget, SlotInit, bytecode_expr,
};
pub use exit::{Exit, ExitInfo, ExitKind, RError, RResult};
pub use fill::{Fill, FillList, FillPairlist, FillPass, ListKind};
pub use frames::{Frame, WalkError};
pub use fresh::{DDVAL, EMBEDDED_NUL, FreshVec, Unique, dd_val, is_dd_name};
pub use front_end::{CleanUpArgs, FrontEnd, HostFn, ReadConsoleArgs, Unhonoured, front_end, set_front_end};
pub use handle::{
    AltVec, Bytecode, Char, Clo, Cons, Elt, Encoding, EnvRef, ExtPtr, Lgl, Plain, Prom, Ref, StdVec, Sym, Vector, View,
};
pub use hooks::{
    ApplyFn, ConditionHooks, DeparseFn, DispatchFn, Dispatched, EarlyForceFn, EncodeStringFn, ErrorCond, ErrorCondFn,
    ErrorFn, EvalArgsFn, EvalFn, EvalHooks, ExitValueFn, FindSymbolFn, ForceAndCallFn, ForceAndCallIndexedFn,
    ForceArgFn, ForceFn, Generic, GettextFn, Hooks, HooksBuilder, InterruptFn, MAX_WARNINGS, NativeDllHooks,
    WarningCond, WarningCondFn, WarningFn, WitnessFn, WitnessForceFn, WitnessHooks, c_str_bytes,
};
pub use isolate::{
    Capability, CodeSource, Collation, Cx, ExprInspectOp, FormalEntryState, FrameEvent, FrameEventHook, FrameReflectOp,
    Hosted, IcuCollate, Isolate, IsolateHealth, Locale, Options, OwnedIsolate, Reentry, ReportOptions,
    configure_kernels_from_env, enter_raw, live_isolate_count,
};
pub use limits::{
    CStackInfo, EXPR_SO, EXPR_SO_MSG, EvalDepth, NODE_SO, NODE_SO_MSG, PROT_SO, PROT_SO_MSG, ProcessRuntime,
    R_CStackDir, R_CStackLimit, R_CStackStart, R_interrupts_pending, R_interrupts_suspended, note_sigint,
    sigint_pending,
};
pub use namebuf::NameBuf;
pub use native::{
    CFn, CRet, CWord, ClosedSegments, Landing, NATIVE_MAX_ARGS, Native6, NativeTransition, closed_scan_segments,
    enter_export, enter_leaf, enter_leaf_mut, try_enter_native_leaf,
};
pub use outcome::{Built, Diag};
pub use persist::{ISOLATE_PERSIST_VERSION, PersistExt, RestoredExts, SnapshotError, diff_isolates, split_image_meta};
pub use ppacct::PpSave;
pub use records::{FILL_ALIGN, FILL_SIZE, Reserved};
pub use robigo_heap::unwind::{Ret6, Ret65};
pub use robigo_heap::{AllocError, AltrepStorage, CSexp, NeedGc, Rcomplex, Sexp, once_excluding_fork, types};
pub use robigo_heap::{GcStats, LARGE, Safepoint, ScanSegment};
pub use robigo_heap::{Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError};
pub use robigo_numerics::policy::NumericPolicy;
pub use root::{Args, Global, Out, Root, Scope};
pub use sym::{RSym, SymId};
pub use vstack::{Slot, Tag, poison_dead};

const _: () = {
    const WORD: usize = size_of::<usize>();
    // (an object word: a pointer, 8 bytes on every target: G5's D1)
    const OBJ: usize = size_of::<Sexp>();
    assert!(size_of::<Ref<'static>>() == OBJ && align_of::<Ref<'static>>() == align_of::<Sexp>());
    assert!(size_of::<Option<Ref<'static>>>() == OBJ);
    assert!(size_of::<RResult<Ref<'static>>>() == OBJ);
    assert!(size_of::<RResult<()>>() == 1);
    assert!(size_of::<RError>() == 0);
    assert!(size_of::<Root<'static>>() == WORD);
    assert!(size_of::<Out<'static>>() == WORD);
    assert!(size_of::<Char<'static>>() == OBJ);
    // an `align(16)` slot: a tag word and a payload word, 16 bytes
    assert!(size_of::<Slot>() == 16 && align_of::<Slot>() == 16);
    assert!(size_of::<ContextId>() == WORD);
    assert!(size_of::<RResult<ContextId>>() == WORD);
    assert!(size_of::<Landing>() == 2 * WORD);
    assert!(size_of::<RResult<bool>>() == 1);
    assert!(size_of::<RResult<i32>>() == 8);
    // (an ExitInfo: its kind and mask in 8 bytes, its target a word)
    assert!(size_of::<Result<(), Left>>() == 8 + WORD);
};
