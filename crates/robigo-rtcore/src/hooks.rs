//! The hook table (docs/g3.md §10, "Builtins below `rt` reach the
//! evaluator"): how code below `robigo-rt` (this crate's environments,
//! `robigo-rtbuiltins`) calls into the evaluator, the dispatcher and the
//! condition system, which live above it. `rt` installs one [`Hooks`] value
//! into the isolate at startup ([`Cx::install_hooks`]); every entry is a
//! plain function pointer, so a call through the table is one load from the
//! isolate and one indirect call (E6 measures that cost).
//!
//! | entry | GNU R | user here |
//! |---|---|---|
//! | [`Hooks::eval`] | `eval(expr, rho)` | active bindings, `findFun`'s promises, `paste`'s `as.character` |
//! | [`Hooks::eval_bytecode`] | `eval(BCODESXP, rho)`, `bcEval` | a promise compiled code made (its PRCODE GNU R's byte code) |
//! | [`Hooks::apply`] | `applyClosure` / `R_forceAndCall` of a function value | `lapply`, `do.call` (B2b) |
//! | [`Hooks::dispatch`] | `DispatchOrEval`, `DispatchGroup` | internal generics: `+`, `==`, `!`, `nchar`, `[` |
//! | [`Hooks::force`] | `forcePromise` | `get`, `mget` of a promise |
//! | [`Hooks::force_arg`] | `eval(prom, rho)` of an argument's promise | `findFun3` forcing an argument |
//! | [`Hooks::early_force`] | the counts of `eval(PRCODE(prom), PRENV(prom))` | [`Cx::force_arg`] taking a value computed early |
//! | [`Hooks::warning`] | `warningcall` (`vsignalWarning`, `vwarningcall_dflt`) | every warning site |
//! | [`Hooks::error`] | `errorcall` (`vsignalError`, `verrorcall_dflt`) | every error site ([`Cx::error_call`], [`Cx::error`]) |
//! | [`Hooks::exit_value`] | `R_FixupExitingHandlerResult` | `endcontext` at an exit's intermediate stop |
//! | [`Hooks::deparse`] | `deparse1line_ex(x, FALSE, opts)` | `as.character` of a list or call |
//!
//! Before `rt` installs its own, the table holds defaults: `eval`, `apply`,
//! `dispatch`, `force` and `deparse` raise "robigo: ... is not implemented yet" (AGENTS
//! rule 6), and `warning` collects the warning into the isolate's deferred
//! list, which is what GNU R's `vwarningcall_dflt` does with no handler
//! established and `options(warn = 0)` ([`Cx::collect_warning`]); `error`
//! records the error as an exit to the top level, with its message and
//! call and nothing reported ([`Cx::record_error_call`]); `exit_value` does
//! nothing. The condition system (S1, `robigo-rt`) replaces the last three
//! with GNU R's handler-stack walks and default handlers.

#![allow(unsafe_code)]

use crate::exit::{RError, RResult};
use crate::handle::{Char, Ref};
use crate::isolate::Cx;
use crate::root::{Args, Out, Root, Scope};
use robigo_heap::{Persist, Sexp, Trace};

/// `eval(expr, env)`, the result written to `out`.
pub type EvalFn = for<'a, 'b, 'c> fn(&mut Cx, Root<'a>, Root<'b>, Out<'c>) -> RResult<()>;

/// `R_forceAndCall(call, n, env)`: the call, its first `n` arguments
/// forced before a closure's body runs; the result written to `out`.
pub type ForceAndCallFn = for<'a, 'b, 'c> fn(&mut Cx, Root<'a>, i32, Root<'b>, Out<'c>) -> RResult<()>;

/// `R_forceAndCall(call, 1, env)` of base's lapply/vapply call
/// `FUN(X[[i]], ...)`, with `X`'s evaluated vector and the index vector
/// `i` binds: the runtime may give `X[[i]]`'s promise its value directly
/// when nothing the general force does can be observed.
pub type ForceAndCallIndexedFn =
    for<'a, 'b, 'c, 'd, 'e> fn(&mut Cx, Root<'a>, Root<'b>, Root<'c>, Root<'d>, Out<'e>) -> RResult<()>;

/// Call the function `fun` with the arguments in `args` (values, or
/// promises the callee forces), reporting `call` (`sys.call()`, error
/// messages) from the caller's environment `env`; the result written to
/// `out`. GNU R's `applyClosure` for a closure, `PRIMFUN` for a builtin.
pub type ApplyFn = for<'a, 'b, 'c, 'd, 'e> fn(&mut Cx, Root<'a>, Root<'b>, Args<'c>, Root<'d>, Out<'e>) -> RResult<()>;

/// Dispatch an internal generic: GNU R's `DispatchOrEval` or
/// `DispatchGroup` for the builtin named in [`Generic`], with its call,
/// arguments and environment. [`Dispatched::Done`] when a method ran (its
/// value is in `out`); [`Dispatched::Default`] hands `out` back when no
/// method applies and the builtin's default code runs.
pub type DispatchFn =
    for<'a, 'b, 'c, 'o> fn(&mut Cx, &'static Generic, Root<'a>, Args<'b>, Root<'c>, Out<'o>) -> RResult<Dispatched<'o>>;

/// Force the promise `prom` (GNU R's `forcePromise`), its value written to
/// `out`.
pub type ForceFn = for<'a, 'b> fn(&mut Cx, Root<'a>, Out<'b>) -> RResult<()>;

/// `eval(p, rho)` of the promise GNU R's binding in slot `index` of the
/// rooted slot frame would hold: `eval`'s evaluation count and depth for
/// the promise, then [`Cx::force_arg`]; the value written to `out`.
pub type ForceArgFn = for<'a, 'b> fn(&mut Cx, Root<'a>, usize, Out<'b>) -> RResult<()>;

/// The counts the evaluation of a delayed argument's expression would make
/// (`eval`'s `R_Visible`, depth and evaluation count, or `bcEval`'s entry
/// poll count for byte code), made in place by a force that takes the value
/// the caller computed early (docs/g3.md §6.2) instead of evaluating:
/// `bytecode` when the slot's expression is byte code's, and the
/// expression's SEXPTYPE (a symbol, a call, or a byte-code object: a
/// translated call's promise code). False, with nothing counted, when the
/// evaluation would poll (run finalizers, take an interrupt) or raise the
/// depth error: the force then evaluates the expression as usual.
pub type EarlyForceFn = fn(&mut Cx, bool, u8) -> bool;
/// [`Hooks::witness_closure`]: the closure a function record is for.
pub type WitnessFn = fn(&mut Cx, Sexp);
/// [`Hooks::witness_force`]: a promise's code and environment, as its
/// force evaluates them.
pub type WitnessForceFn = fn(&mut Cx, Sexp, Sexp);

/// `DispatchOrEval(call, op, generic, args, rho, &ans, dropmissing = 0,
/// argsevald = 0)`'s evaluation of a special's arguments (the call's) for
/// the default method: the values with their names, rooted in the scope,
/// each value linked until all are evaluated, as `evalListKeepMissing`
/// links them.
pub type EvalArgsFn = for<'s, 'a, 'b> fn(&mut Cx, Scope<'s>, Root<'a>, Root<'b>) -> RResult<Args<'s>>;

/// Signal a warning with message `msg` reported against `call` (None:
/// GNU R's `R_NilValue`, no call). `Err` when a handler or
/// `options(warn = 2)` turned it into an exit.
pub type WarningFn = for<'a> fn(&mut Cx, Option<Root<'a>>, &[u8]) -> RResult<()>;

/// Signal an error with message `msg` reported against `call` (None:
/// GNU R's `R_NilValue`, no call): GNU R's `errorcall`. The handlers run
/// where the error is raised (calling handlers in place, an exiting
/// handler by a jump to its frame), then the default handling reports it
/// and jumps to the top level; the token returned stands for the exit
/// that leaves (that jump, a restart a handler invoked, ...).
pub type ErrorFn = for<'a> fn(&mut Cx, Option<Root<'a>>, &[u8]) -> RError;

/// A classed error condition as GNU R's `R_makeErrorCondition` makes it
/// (errors.c:R_vmakeErrorCondition): the list `(message, call, fields...)`
/// of class `c(subclass, class, "error", "condition")`, or
/// `c(class, "error", "condition")` without a subclass.
#[derive(Clone, Copy, Debug)]
pub struct ErrorCond<'a> {
    pub class: &'static str,
    pub subclass: Option<&'static str>,
    /// The message in the native encoding's bytes, verbatim (the hook cuts
    /// it at a NUL and at `BUFSIZE`, as `Rvsnprintf_mbcs` into `emsg_buf`
    /// does).
    pub msg: &'a [u8],
    /// The fields after `message` and `call`, in order
    /// (`R_setConditionField`).
    pub fields: &'a [(&'static str, Root<'a>)],
    /// `R_signalErrorConditionEx`'s `exitOnly`: calling handlers are not
    /// run (a C stack overflow's: they might overflow again).
    pub exit_only: bool,
}

/// Signal the classed error `cond` reported against `call` (None: GNU R's
/// `R_NilValue`): `R_makeErrorCondition` then `R_signalErrorConditionEx`,
/// so the handlers for its classes, then the default handling of its
/// message. The token returned stands for the exit that leaves, as
/// [`ErrorFn`]'s does.
pub type ErrorCondFn = for<'a, 'b> fn(&mut Cx, Option<Root<'a>>, &ErrorCond<'b>) -> RError;

/// A classed warning condition as GNU R's `R_makeWarningCondition` makes it
/// (errors.c:R_vmakeWarningCondition): the list `(message, call,
/// fields...)` of class `c(subclass, class, "warning", "condition")`, or
/// `c(class, "warning", "condition")` without a subclass. The warning
/// half of [`ErrorCond`].
#[derive(Clone, Copy, Debug)]
pub struct WarningCond<'a> {
    pub class: &'static str,
    pub subclass: Option<&'static str>,
    /// The message in the native encoding's bytes, verbatim (the hook cuts
    /// it at a NUL and at `BUFSIZE`, as `Rvsnprintf_mbcs` into `emsg_buf`
    /// does: robigo-rt's; the default, with no condition system, cuts it
    /// at a NUL only, as its warning hook does).
    pub msg: &'a [u8],
    /// The fields after `message` and `call`, in order
    /// (`R_setConditionField`).
    pub fields: &'a [(&'static str, Root<'a>)],
}

/// Signal the classed warning `cond` with the call `call` (None: GNU R's
/// `R_NilValue`): `R_makeWarningCondition` then `R_signalWarningCondition`,
/// base's `warning(cond)`.
pub type WarningCondFn = for<'a, 'b> fn(&mut Cx, Option<Root<'a>>, &WarningCond<'b>) -> RResult<()>;

/// Take a user interrupt (`onintr`): signal the `interrupt` condition,
/// then jump to the top level; `Ok` when a handler invoked the `resume`
/// restart and evaluation goes on.
pub type InterruptFn = fn(&mut Cx) -> RResult<()>;

/// GNU R's `R_FixupExitingHandlerResult(R_ReturnedValue)`: called with the
/// value an exit carries when it stops at a record to run its `on.exit`
/// code, before the code runs.
pub type ExitValueFn = for<'a> fn(&mut Cx, Root<'a>);
/// `deparse1line_ex(x, abbrev = FALSE, opts)`: the deparsed lines of `x`
/// joined by newlines, at deparse's widest cutoff; or the message of the
/// error to raise. Reads only (no R code runs), so a `&Cx` build phase may
/// call it.
pub type DeparseFn = for<'g> fn(&'g Cx, Ref<'g>, i32) -> Result<Vec<u8>, String>;

/// `EncodeString(s, 0, 0, Rprt_adj_none)` of the bytes of a string in
/// encoding `enc` (which may hold NULs): how an error message shows it.
pub type EncodeStringFn = fn(&Cx, &[u8], crate::Encoding) -> Vec<u8>;

/// `R_FindSymbol(name, "", NULL) != NULL`: whether an object loaded with
/// `dyn.load` (or the base one) has the native symbol `name`.
pub type FindSymbolFn = fn(&Cx, &[u8]) -> bool;

/// What an internal generic asks the dispatcher: a static descriptor
/// (builtins name theirs in a `const`), passed by reference so that the
/// hook call carries one word for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generic {
    /// The generic's name, the builtin's `PRIMNAME` (`"+"`, `"nchar"`).
    pub name: &'static str,
    /// The group for `DispatchGroup` (`"Ops"`, `"Math"`, `"Summary"`,
    /// `"Complex"`, `"matrixOps"`); None for `DispatchOrEval`.
    pub group: Option<&'static str>,
    /// `DispatchOrEval`'s `dropmissing`: drop `R_MissingArg` from the
    /// arguments it evaluates. GNU R reads it only for unevaluated
    /// arguments (a special's); `is.na` and `is.nan` set it as their
    /// `DispatchOrEval` calls do, with evaluated arguments, where it has no
    /// effect, so no dispatch here reads it.
    pub drop_missing: bool,
    /// `DispatchOrEval`'s `argsevald`: the window holds values (a
    /// builtin), not the call's argument expressions (a special).
    pub args_evaluated: bool,
}

impl Generic {
    /// `DispatchGroup(group, call, op, args, rho, &ans)` for the builtin
    /// `name`.
    pub const fn group(group: &'static str, name: &'static str) -> Generic {
        Generic { name, group: Some(group), drop_missing: false, args_evaluated: true }
    }

    /// `DispatchOrEval(call, op, name, args, rho, &ans, 0, 1)`: a builtin
    /// whose arguments are evaluated, dispatching on its first.
    pub const fn builtin(name: &'static str) -> Generic {
        Generic { name, group: None, drop_missing: false, args_evaluated: true }
    }
}

/// What [`Cx::try_dispatch`] did.
#[must_use = "Default hands back the Out the builtin's own code must write"]
#[derive(Debug)]
pub enum Dispatched<'o> {
    /// A method ran; its value is in the `Out`.
    Done,
    /// No method applies: the builtin computes its result into this `Out`.
    Default(Out<'o>),
}

/// Look up a singular (`plural == None`) or plural (`plural == Some((msg2, n))`)
/// message translation for `domain` in the isolate's bound `.mo` catalogs.
/// Returns `None` when untranslated or when NLS is inactive.
pub type GettextFn = fn(&Cx, &[u8], &[u8], Option<(&[u8], u64)>) -> Option<Vec<u8>>;

/// Default no-op gettext hook before `robigo-rt` installs its `.mo` lookup.
pub(crate) fn noop_gettext(_: &Cx, _: &[u8], _: &[u8], _: Option<(&[u8], u64)>) -> Option<Vec<u8>> {
    None
}

/// The isolate's hooks: what `rt` installs.
#[derive(Clone, Copy, Debug)]
pub struct Hooks {
    pub eval: EvalFn,
    /// `eval` of an expression GNU R holds as byte code: the code of a
    /// promise that compiled code made (robigo keeps the expression and
    /// marks the promise, `robigo_heap::extra::promise::BYTECODE`; robigo-rt's
    /// compiler makes no BCODESXP). Defaults to `eval`'s default.
    pub eval_bytecode: EvalFn,
    /// `eval(call, rho)` of a call made at run time (`do.call`'s): eval's
    /// LANGSXP case, the function found and applied without the call
    /// compiler or its cache (the call is new each time; a language special
    /// still compiles its own form). Defaults to `eval`'s default.
    pub eval_call: EvalFn,
    /// `R_forceAndCall(call, n, rho)` for a call a builtin makes (`lapply`'s
    /// and `vapply`'s `FUN(X[[i]], ...)`, `mapply`'s) and for
    /// `forceAndCall`. Defaults to an error, as `eval`'s does.
    pub force_and_call: ForceAndCallFn,
    /// [`ForceAndCallIndexedFn`]; defaults to the general
    /// [`Hooks::force_and_call`].
    pub force_and_call_indexed: ForceAndCallIndexedFn,
    pub apply: ApplyFn,
    pub dispatch: DispatchFn,
    pub force: ForceFn,
    /// `eval(p, rho)` of a promise `p`: eval's `case PROMSXP` (the tick,
    /// the depth step, `R_BCIntActive = 0`, `forcePromise`). Defaults to
    /// the installed `force` (with no evaluator, a promise's eval is its
    /// force).
    pub eval_promise: ForceFn,
    pub force_arg: ForceArgFn,
    pub early_force: EarlyForceFn,
    pub eval_args: EvalArgsFn,
    pub warning: WarningFn,
    pub error: ErrorFn,
    pub error_condition: ErrorCondFn,
    pub warning_condition: WarningCondFn,
    pub interrupt: InterruptFn,
    pub exit_value: ExitValueFn,
    pub deparse: DeparseFn,
    pub encode_string: EncodeStringFn,
    /// `R_FindSymbol(name, "", NULL) != NULL` (rtapi's table of loaded objects). Defaults
    /// to none found: with no table, nothing is loaded.
    pub has_native_symbol: FindSymbolFn,
    /// Whether `path` names a built-in pure-Rust base package DLL (e.g.
    /// `R_HOME/library/methods/libs/methods.so`) so `file.exists()` succeeds
    /// in `library.dynam()` even when no `.so` file is present on disk.
    pub is_builtin_dll: FindSymbolFn,
    /// The JIT routing's witness (robigo-rt's `ROBIGO_JIT_WITNESS`): a
    /// function record of the closure `callfun` was pushed while the
    /// witness watches ([`Cx::set_witness`]). Defaults to nothing.
    pub witness_closure: WitnessFn,
    /// The witness too: a promise (or an argument's delayed slot) is
    /// forced while the witness watches, its code and environment about
    /// to be evaluated ([`Cx::eval_promise_code`], which every force that
    /// evaluates goes through). Defaults to nothing.
    pub witness_force: WitnessForceFn,
}

/// Evaluator, promise-forcing, deparse, and string-encoding hook layer
/// provided by `robigo-rt`.
#[derive(Clone, Copy, Debug)]
pub struct EvalHooks {
    pub eval: EvalFn,
    pub eval_bytecode: EvalFn,
    pub eval_call: EvalFn,
    pub force_and_call: ForceAndCallFn,
    pub force_and_call_indexed: ForceAndCallIndexedFn,
    pub apply: ApplyFn,
    pub force: ForceFn,
    pub eval_promise: ForceFn,
    pub force_arg: ForceArgFn,
    pub early_force: EarlyForceFn,
    pub eval_args: EvalArgsFn,
    pub deparse: DeparseFn,
    pub encode_string: EncodeStringFn,
}

/// Condition-handling and S3 internal-generic dispatch hook layer provided by
/// `robigo-rt::conditions`.
#[derive(Clone, Copy, Debug)]
pub struct ConditionHooks {
    pub error: ErrorFn,
    pub error_condition: ErrorCondFn,
    pub warning: WarningFn,
    pub warning_condition: WarningCondFn,
    pub interrupt: InterruptFn,
    pub exit_value: ExitValueFn,
    pub dispatch: DispatchFn,
}

/// Native DLL symbol-lookup hook layer provided by `robigo-rtapi::rdynload`.
#[derive(Clone, Copy, Debug)]
pub struct NativeDllHooks {
    pub has_native_symbol: FindSymbolFn,
    pub is_builtin_dll: FindSymbolFn,
}

/// Routing-witness overlay hooks installed temporarily by `robigo-rt::witness`.
#[derive(Clone, Copy, Debug)]
pub struct WitnessHooks {
    pub eval: EvalFn,
    pub eval_bytecode: EvalFn,
    pub witness_closure: WitnessFn,
    pub witness_force: WitnessForceFn,
}

/// Typed builder for assembling an isolate's [`Hooks`] table from cohesive
/// runtime layers ([`EvalHooks`], [`ConditionHooks`], [`NativeDllHooks`],
/// [`WitnessHooks`]) instead of piecemeal field-by-field mutation.
#[derive(Clone, Copy, Debug)]
pub struct HooksBuilder {
    hooks: Hooks,
}

impl HooksBuilder {
    /// Start from [`Hooks::default`].
    #[inline]
    pub fn new() -> Self {
        Self { hooks: Hooks::default() }
    }

    /// Start from an existing [`Hooks`] table to layer additional hooks on top.
    #[inline]
    pub const fn from_hooks(hooks: Hooks) -> Self {
        Self { hooks }
    }

    /// Install the evaluator / promise / deparse / encoding layer.
    #[inline]
    pub const fn with_eval(mut self, layer: EvalHooks) -> Self {
        self.hooks.eval = layer.eval;
        self.hooks.eval_bytecode = layer.eval_bytecode;
        self.hooks.eval_call = layer.eval_call;
        self.hooks.force_and_call = layer.force_and_call;
        self.hooks.force_and_call_indexed = layer.force_and_call_indexed;
        self.hooks.apply = layer.apply;
        self.hooks.force = layer.force;
        self.hooks.eval_promise = layer.eval_promise;
        self.hooks.force_arg = layer.force_arg;
        self.hooks.early_force = layer.early_force;
        self.hooks.eval_args = layer.eval_args;
        self.hooks.deparse = layer.deparse;
        self.hooks.encode_string = layer.encode_string;
        self
    }

    /// Install the condition-system and internal-generic dispatch layer.
    #[inline]
    pub const fn with_conditions(mut self, layer: ConditionHooks) -> Self {
        self.hooks.error = layer.error;
        self.hooks.error_condition = layer.error_condition;
        self.hooks.warning = layer.warning;
        self.hooks.warning_condition = layer.warning_condition;
        self.hooks.interrupt = layer.interrupt;
        self.hooks.exit_value = layer.exit_value;
        self.hooks.dispatch = layer.dispatch;
        self
    }

    /// Install the native DLL symbol / built-in DLL lookup layer.
    #[inline]
    pub const fn with_native_dll(mut self, layer: NativeDllHooks) -> Self {
        self.hooks.has_native_symbol = layer.has_native_symbol;
        self.hooks.is_builtin_dll = layer.is_builtin_dll;
        self
    }

    /// Overlay the JIT routing witness hooks.
    #[inline]
    pub const fn with_witness(mut self, layer: WitnessHooks) -> Self {
        self.hooks.eval = layer.eval;
        self.hooks.eval_bytecode = layer.eval_bytecode;
        self.hooks.witness_closure = layer.witness_closure;
        self.hooks.witness_force = layer.witness_force;
        self
    }

    /// Finalize the assembled [`Hooks`] table.
    #[inline]
    pub const fn build(self) -> Hooks {
        self.hooks
    }
}

impl Default for HooksBuilder {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hooks {
    /// Start a typed [`HooksBuilder`] from [`Hooks::default`].
    #[inline]
    pub fn builder() -> HooksBuilder {
        HooksBuilder::new()
    }

    /// Convert this [`Hooks`] table into a [`HooksBuilder`] to overlay
    /// additional typed hook layers.
    #[inline]
    pub const fn into_builder(self) -> HooksBuilder {
        HooksBuilder::from_hooks(self)
    }
}

impl Default for Hooks {
    /// The table before `rt` installs its own: see the module docs.
    fn default() -> Hooks {
        Hooks {
            eval: no_eval,
            eval_bytecode: no_eval,
            eval_call: no_eval,
            force_and_call: |cx, _, _, _, _| Err(not_yet(cx, "'forceAndCall'")),
            force_and_call_indexed: |cx, call, env, _, _, out| cx.force_and_call(call, 1, env, out),
            apply: no_apply,
            dispatch: no_dispatch,
            force: no_force,
            // (no evaluator: eval of a promise is its force, the
            // installed `force`)
            eval_promise: |cx, p, out| (cx.iso().hooks.get().force)(cx, p, out),
            force_arg: |cx, f, i, out| cx.force_arg(f, i, out),
            // (no evaluator to count for: an early value is not taken)
            early_force: |_, _, _| false,
            eval_args: |cx, _, _, _| Err(not_yet(cx, "'evalListKeepMissing'")),
            warning: collect,
            error: |cx, call, msg| cx.record_error_call(call, msg),
            // (no condition system: the message, as `errorcall`'s default)
            error_condition: |cx, call, c| cx.record_error_call(call, c.msg),
            // (no condition system: the message, as `warningcall`'s)
            warning_condition: |cx, call, c| (cx.iso().hooks.get().warning)(cx, call, c.msg),
            // (no condition system: straight to the top level)
            interrupt: |cx| Err(cx.interrupt_exit()),
            exit_value: |_, _| {},
            deparse: |_, _, _| Err("robigo: 'deparse' is not implemented yet (no evaluator is registered)".to_owned()),
            // (before `rt` installs EncodeString: NULs escaped, the rest as
            // it is)
            encode_string: |_, b, _| b.iter().flat_map(|&c| if c == 0 { b"\\0".to_vec() } else { vec![c] }).collect(),
            has_native_symbol: |_, _| false,
            is_builtin_dll: |_, _| false,
            witness_closure: |_, _| {},
            witness_force: |_, _, _| {},
        }
    }
}

fn not_yet(cx: &mut Cx, what: &str) -> RError {
    cx.error(&format!("robigo: {what} is not implemented yet (no evaluator is registered)"))
}

fn no_eval(cx: &mut Cx, _: Root<'_>, _: Root<'_>, _: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "'eval'"))
}

fn no_apply(cx: &mut Cx, _: Root<'_>, _: Root<'_>, _: Args<'_>, _: Root<'_>, _: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "calling a function"))
}

fn no_dispatch<'o>(
    cx: &mut Cx,
    _: &'static Generic,
    _: Root<'_>,
    _: Args<'_>,
    _: Root<'_>,
    _: Out<'o>,
) -> RResult<Dispatched<'o>> {
    Err(not_yet(cx, "S3 dispatch"))
}

fn no_force(cx: &mut Cx, _: Root<'_>, _: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "forcing a promise"))
}

fn collect(cx: &mut Cx, call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
    cx.collect_warning(call, msg)
}

/// GNU R's `R_nwarnings` at startup, `options(nwarnings)`'s default: how
/// many warnings the deferred list keeps.
pub const MAX_WARNINGS: usize = 50;

/// GNU R's `R_Warnings`: the deferred warnings, each (call, message), in
/// the order signalled, at most `limit` of them (`R_nwarnings`). A precise
/// root.
#[derive(Trace, Persist)]
pub(crate) struct Warnings {
    list: Vec<(Sexp, Sexp)>,
    #[trace(skip = "a count: no object")]
    limit: usize,
}

impl Default for Warnings {
    fn default() -> Warnings {
        Warnings { list: Vec::new(), limit: MAX_WARNINGS }
    }
}

impl Cx {
    /// GNU R's `EncodeChar(c)`, `EncodeString(c, 0, 0, Rprt_adj_left)`, of
    /// a string's bytes in encoding `enc`, through the text layer's hook:
    /// how a message shows a name. Control characters are escaped (`\n`,
    /// `\001`), and so, where the locale is not UTF-8, are non-ASCII bytes
    /// (`\303\251`).
    // R: printutils.c:EncodeChar
    pub fn encode_char(&self, bytes: &[u8], enc: crate::Encoding) -> String {
        let b = (self.iso().hooks.get().encode_string)(self, bytes, enc);
        String::from_utf8_lossy(&b).into_owned()
    }

    /// `EncodeChar(PRINTNAME(sym))`: a symbol's name as GNU R's messages
    /// show it where its C encodes it. (Where the C has
    /// `CHAR(PRINTNAME(sym))`, a message takes the name's bytes as they
    /// are.)
    // R: printutils.c:EncodeChar
    pub fn encode_sym_name(&self, sym: crate::Sym<'_>) -> String {
        let c = sym.name(self);
        self.encode_char(c.bytes(), c.enc())
    }

    /// Install `rt`'s hooks (replacing the whole table).
    pub fn install_hooks(&mut self, hooks: Hooks) {
        self.iso().hooks.set(hooks);
    }

    /// Update the isolate's hooks via a typed [`HooksBuilder`].
    pub fn update_hooks(&mut self, build: impl FnOnce(HooksBuilder) -> HooksBuilder) {
        let next = build(self.iso().hooks.get().into_builder()).build();
        self.iso().hooks.set(next);
    }

    /// `R_FindSymbol(name, "", NULL) != NULL` through the hook
    /// ([`Hooks::has_native_symbol`]).
    #[inline]
    pub fn has_native_symbol(&self, name: &[u8]) -> bool {
        (self.iso().hooks.get().has_native_symbol)(self, name)
    }

    /// Whether `path` names a built-in pure-Rust package DLL
    /// ([`Hooks::is_builtin_dll`]).
    #[inline]
    pub fn is_builtin_dll(&self, path: &[u8]) -> bool {
        (self.iso().hooks.get().is_builtin_dll)(self, path)
    }

    /// The installed hooks (to wrap or restore one).
    pub fn hooks(&self) -> Hooks {
        self.iso().hooks.get()
    }

    /// `deparse1line_ex(x, FALSE, opts)` through the hook ([`DeparseFn`]).
    #[inline]
    pub fn deparse1line<'g>(&'g self, x: Ref<'g>, opts: i32) -> Result<Vec<u8>, String> {
        (self.iso().hooks.get().deparse)(self, x, opts)
    }

    /// `eval(expr, env)` through the hook, the result written to `out`.
    #[inline]
    pub fn eval(&mut self, expr: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().eval)(self, expr, env, out)
    }

    /// `eval(call, env)` of a call made at run time, through
    /// [`Hooks::eval_call`]: not compiled.
    #[inline]
    pub fn eval_call(&mut self, call: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().eval_call)(self, call, env, out)
    }

    /// `eval` of the expression a byte-code promise holds, through
    /// [`Hooks::eval_bytecode`] when `bytecode`, else [`Cx::eval`]:
    /// `forcePromise`'s `eval(PRCODE(e), PRENV(e))` under its `PROTECT(e)`
    /// (byte code's `eval` nests a level for it, so its excess stays;
    /// the AST's code starts one protection deeper, [`crate::ppacct`]).
    // R: eval.c:forcePromise
    #[inline]
    pub fn eval_promise_code(&mut self, expr: Root<'_>, env: Root<'_>, bytecode: bool, out: Out<'_>) -> RResult<()> {
        if self.ctxs().record_mode.get() & crate::context::record_mode::WITNESS != 0 {
            self.witness_force(expr, env);
        }
        let h = self.iso().hooks.get();
        if bytecode {
            (h.eval_bytecode)(self, expr, env, out)
        } else {
            self.with_pp_excess(1, |cx| (h.eval)(cx, expr, env, out))
        }
    }

    /// `R_forceAndCall(call, n, env)` through the hook
    /// ([`Hooks::force_and_call`]), the result written to `out`.
    #[inline]
    pub fn force_and_call(&mut self, call: Root<'_>, n: i32, env: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().force_and_call)(self, call, n, env, out)
    }

    /// lapply's `R_forceAndCall(call, 1, env)` through the hook
    /// ([`Hooks::force_and_call_indexed`]): `x` the evaluated `X`, `ind` the
    /// vector `i` binds.
    #[inline]
    pub fn force_and_call_indexed(
        &mut self,
        call: Root<'_>,
        env: Root<'_>,
        x: Root<'_>,
        ind: Root<'_>,
        out: Out<'_>,
    ) -> RResult<()> {
        (self.iso().hooks.get().force_and_call_indexed)(self, call, env, x, ind, out)
    }

    /// A special's arguments evaluated for its default method, as GNU R's
    /// `DispatchOrEval(..., 0, 0)` evaluates them when the first is no
    /// object, through the hook ([`EvalArgsFn`]): the call's arguments,
    /// missing ones kept, linked while the later ones run.
    #[inline]
    pub fn eval_args_keep_missing<'s>(&mut self, s: Scope<'s>, call: Root<'_>, rho: Root<'_>) -> RResult<Args<'s>> {
        (self.iso().hooks.get().eval_args)(self, s, call, rho)
    }

    /// Call `fun` with `args` through the hook ([`ApplyFn`]).
    #[inline]
    pub fn apply(&mut self, call: Root<'_>, fun: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().apply)(self, call, fun, args, env, out)
    }

    /// Force a promise through the hook.
    #[inline]
    pub fn force(&mut self, prom: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().force)(self, prom, out)
    }

    /// `eval(p, rho)` of the promise `p` through the hook: C code's
    /// evaluation of a promise, a level deeper than [`Cx::force`].
    // R: eval.c:eval (PROMSXP)
    #[inline]
    pub fn eval_promise(&mut self, prom: Root<'_>, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().eval_promise)(self, prom, out)
    }

    /// `eval` of an argument slot's promise through the hook
    /// ([`ForceArgFn`]).
    #[inline]
    pub fn force_arg_eval(&mut self, frame: Root<'_>, index: usize, out: Out<'_>) -> RResult<()> {
        (self.iso().hooks.get().force_arg)(self, frame, index, out)
    }

    /// An internal generic's dispatch: GNU R's pre-test first, in this
    /// crate (no call when it fails), then the hook. The pre-test is
    /// `DispatchGroup`'s (neither of the first two arguments is an object)
    /// or `DispatchOrEval`'s for evaluated arguments (the first is not).
    // R: eval.c:DispatchGroup (its pre-test), eval.c:DispatchOrEval
    #[inline]
    pub fn try_dispatch<'o>(
        &mut self,
        generic: &'static Generic,
        call: Root<'_>,
        args: Args<'_>,
        env: Root<'_>,
        out: Out<'o>,
    ) -> RResult<Dispatched<'o>> {
        let object = |i: usize| i < args.len() && args.get(self, i).is_object();
        let any = match generic.group {
            Some(_) => object(0) || object(1),
            None => object(0),
        };
        if !any {
            return Ok(Dispatched::Default(out));
        }
        (self.iso().hooks.get().dispatch)(self, generic, call, args, env, out)
    }

    /// GNU R's `warningcall(call, msg)`: translates `msg` in domain `"R"` when
    /// NLS is active, then signals through the warning hook.
    #[inline]
    pub fn warning_call(&mut self, call: Option<Root<'_>>, msg: &str) -> RResult<()> {
        if self.nls_active()
            && let std::borrow::Cow::Owned(tr) = self.tr_r_bytes(msg.as_bytes())
        {
            return (self.iso().hooks.get().warning)(self, call, &tr);
        }
        (self.iso().hooks.get().warning)(self, call, msg.as_bytes())
    }

    /// Signal the classed warning `cond` with the call `call` (`None`:
    /// `R_NilValue`): GNU R's `R_makeWarningCondition(call, ...)` with its
    /// fields, signalled by `R_signalWarningCondition` (base's
    /// `warning(cond)`), through the isolate's hook
    /// ([`crate::Hooks::warning_condition`]).
    // R: errors.c:R_makeWarningCondition, R_signalWarningCondition
    pub fn warning_condition_call(&mut self, call: Option<Root<'_>>, cond: &WarningCond<'_>) -> RResult<()> {
        let hook = self.iso().hooks.get().warning_condition;
        hook(self, call, cond)
    }

    /// GNU R's `R_makePartialMatchWarningCondition(call, argument, formal)`
    /// signalled by `R_signalWarningCondition`: the `partialMatchWarning`
    /// "partial argument match of '%s' to '%s'" with the fields `argument`
    /// and `formal` (symbols, `argument` the supplied tag). Every partial
    /// match GNU R warns of goes through it: `matchArgs`, `check1arg`,
    /// `attr()`.
    // R: errors.c:R_makePartialMatchWarningCondition
    pub fn partial_match_warning(&mut self, call: Option<Root<'_>>, argument: &[u8], formal: &[u8]) -> RResult<()> {
        let msg = self.tr_r_fmt("partial argument match of '%s' to '%s'", &[argument, formal]);
        self.scope(|cx, s| {
            let a = cx.install_rooted(s, argument)?;
            let f = cx.install_rooted(s, formal)?;
            let fields = [("argument", a), ("formal", f)];
            let cond = WarningCond { class: "partialMatchWarning", subclass: None, msg: &msg, fields: &fields };
            cx.warning_condition_call(call, &cond)
        })
    }

    /// [`Cx::warning_call`] of a message in the native encoding's bytes
    /// ([`Cx::error_call_bytes`]).
    #[inline]
    pub fn warning_call_bytes(&mut self, call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        (self.iso().hooks.get().warning)(self, call, msg)
    }

    /// GNU R's `warning(msg)`: translates `msg` in domain `"R"` when NLS is
    /// active, then reports against the context's call, one trailing newline
    /// removed.
    // R: errors.c:Rf_warning
    pub fn warning(&mut self, msg: &str) -> RResult<()> {
        if self.nls_active()
            && let std::borrow::Cow::Owned(tr) = self.tr_r_bytes(msg.as_bytes())
        {
            return self.warning_bytes(&tr);
        }
        self.warning_bytes(msg.as_bytes())
    }

    /// [`Cx::warning`] with raw (already-translated or non-UTF-8) message bytes.
    // R: errors.c:Rf_warning
    pub fn warning_bytes(&mut self, msg: &[u8]) -> RResult<()> {
        // Rvsnprintf_mbcs(buf, psize = min(BUFSIZE, R_WarnLength + 1), ...)
        let psize = crate::exit::ERROR_BUFSIZE.min(self.report_options().warn_length.get() + 1);
        let mut buf = crate::exit::vsnprintf_cut(msg, psize, self.locale().utf8).to_vec();
        // a message ending in a newline loses it
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        // RprintTrunc(buf, pval >= psize)
        if msg.len() >= psize {
            let t = b"[... truncated]";
            if buf.len() + 1 + t.len() < crate::exit::ERROR_BUFSIZE {
                buf.push(b' ');
                buf.extend_from_slice(t);
            }
        }
        let call = self.error_context_call().sexp();
        self.scope(|cx, s| {
            // SAFETY: a field of a live record, read in this interval.
            let c = s.root(cx, unsafe { Ref::from_sexp(call, cx) });
            cx.warning_call_bytes(Some(c), &buf)
        })
    }

    /// Install the per-isolate gettext lookup hook (kept outside `Hooks` so
    /// hot `hooks.get()` copies stay unchanged).
    pub fn set_gettext_hook(&mut self, f: GettextFn) {
        self.iso().gettext.set(f);
    }

    /// Look up `msgid` in `domain` (`dgettext`), returning `msgid` unchanged
    /// when NLS is inactive or the message is untranslated.
    #[inline]
    pub fn dgettext<'a>(&self, domain: &[u8], msgid: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        if !self.nls_active() || msgid.is_empty() {
            return std::borrow::Cow::Borrowed(msgid);
        }
        match (self.iso().gettext.get())(self, domain, msgid, None) {
            Some(v) => std::borrow::Cow::Owned(v),
            None => std::borrow::Cow::Borrowed(msgid),
        }
    }

    /// Look up `(msg1, msg2, n)` in `domain` (`dngettext`).
    #[inline]
    pub fn dngettext<'a>(&self, domain: &[u8], msg1: &'a [u8], msg2: &'a [u8], n: u64) -> std::borrow::Cow<'a, [u8]> {
        if !self.nls_active() || msg1.is_empty() {
            return std::borrow::Cow::Borrowed(if n == 1 { msg1 } else { msg2 });
        }
        match (self.iso().gettext.get())(self, domain, msg1, Some((msg2, n))) {
            Some(v) => std::borrow::Cow::Owned(v),
            None => std::borrow::Cow::Borrowed(if n == 1 { msg1 } else { msg2 }),
        }
    }

    /// Translate `msgid` in GNU R's `"R"` domain.
    #[inline]
    pub fn tr_r_bytes<'a>(&self, msgid: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        self.dgettext(b"R", msgid)
    }

    /// Translate `msgid` in GNU R's `"R"` domain as UTF-8 text.
    #[inline]
    pub fn tr_r<'a>(&self, msgid: &'a str) -> std::borrow::Cow<'a, str> {
        match self.tr_r_bytes(msgid.as_bytes()) {
            std::borrow::Cow::Borrowed(_) => std::borrow::Cow::Borrowed(msgid),
            std::borrow::Cow::Owned(v) => std::borrow::Cow::Owned(String::from_utf8_lossy(&v).into_owned()),
        }
    }

    /// Translate a C `printf` message template in domain `"R"` and substitute
    /// sequential (`%s`, `%d`, ...) or positional (`%1$s`, ...) arguments.
    pub fn tr_r_fmt(&self, template: &str, args: &[&[u8]]) -> Vec<u8> {
        let tr = self.tr_r_bytes(template.as_bytes());
        format_c_template(&tr, args)
    }

    /// Translate a plural C `printf` message template in domain `"R"` via
    /// `dngettext` and substitute arguments.
    pub fn tr_r_nfmt(&self, msg1: &str, msg2: &str, n: u64, args: &[&[u8]]) -> Vec<u8> {
        let tr = self.dngettext(b"R", msg1.as_bytes(), msg2.as_bytes(), n);
        format_c_template(&tr, args)
    }

    /// [`Cx::warning`] under a `CTXT_CCODE` context begun with the call
    /// R_NilValue ([`Cx::ccode_context_call`]).
    pub fn warning_in_ccode_context(&mut self, msg: &str) -> RResult<()> {
        let msg = msg.strip_suffix('\n').unwrap_or(msg);
        let call = self.ccode_context_call().sexp();
        self.scope(|cx, s| {
            // SAFETY: the nil value or a live call of the context state, read
            // in this interval.
            let c = s.root(cx, unsafe { Ref::from_sexp(call, cx) });
            cx.warning_call(Some(c), msg)
        })
    }

    /// Add a warning to the deferred list (GNU R's `vwarningcall_dflt` with
    /// `warn = 0`): its call and message, unless the list already holds
    /// [`Cx::nwarnings`]. The message's allocation is retried after a
    /// collection, and a refusal is the error GNU R's `mkChar` raises.
    // R: errors.c:vwarningcall_dflt
    pub fn collect_warning(&mut self, call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        if self.iso().warnings_len() >= self.nwarnings() {
            return Ok(());
        }
        let msg = c_str_bytes(msg);
        let m = self.retry_alloc(|cx| cx.mk_char(msg, crate::Encoding::Native).map(|m| m.as_ref().sexp()))?;
        let iso = self.iso();
        let call = call.map_or(iso.nil, |c| c.bind(self).sexp());
        iso.check_owns(call);
        iso.warnings_push(call, m);
        Ok(())
    }

    /// `R_nwarnings`: how many warnings the deferred list keeps.
    pub fn nwarnings(&self) -> usize {
        self.iso().warnings_limit()
    }

    /// `options(nwarnings = k)`: keep `k` warnings (at least 1) from now
    /// on, the list emptied (`R_CollectWarnings = 0`, a reset).
    // R: options.c:do_options ("nwarnings")
    pub fn set_nwarnings(&mut self, k: usize) {
        assert!(k >= 1, "robigo: options(nwarnings) checks for a positive value first");
        let iso = self.iso();
        iso.warnings_clear();
        iso.warnings_set_limit(k);
    }

    /// The deferred warnings: (call, message) in the order signalled.
    pub fn collected_warnings(&self) -> Vec<(Ref<'_>, Char<'_>)> {
        let iso = self.iso();
        (0..iso.warnings_len())
            .map(|i| {
                let (c, m) = iso.warnings_at(i);
                // SAFETY: both rooted by the list (a precise root) for as
                // long as this `&Cx` interval, which cannot clear it.
                unsafe { (Ref::from_sexp(c, self), Ref::from_sexp(m, self).as_char().unwrap()) }
            })
            .collect()
    }

    /// Empty the deferred list (GNU R after printing it).
    pub fn clear_warnings(&mut self) {
        self.iso().warnings_clear();
    }
}

impl Warnings {
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }
    pub(crate) fn push(&mut self, call: Sexp, msg: Sexp) {
        self.list.push((call, msg));
    }
    pub(crate) fn at(&self, i: usize) -> (Sexp, Sexp) {
        self.list[i]
    }
    pub(crate) fn clear(&mut self) {
        self.list.clear();
    }
    pub(crate) fn limit(&self) -> usize {
        self.limit
    }
    pub(crate) fn set_limit(&mut self, k: usize) {
        self.limit = k;
    }
}

/// A message's bytes as a C string reads them: up to the first NUL, as
/// GNU R's `%s` into its message buffer (`Rvsnprintf_mbcs`) stops there.
#[inline]
pub fn c_str_bytes(msg: &[u8]) -> &[u8] {
    let end = msg.iter().position(|&b| b == 0).unwrap_or(msg.len());
    &msg[..end]
}

/// Substitute sequential (`%s`, `%d`, `%ld`, ...) or POSIX positional
/// (`%1$s`, `%2$d`, ...) specifiers in a translated C message template,
/// honoring flags (`-`, `+`, `' '`, `0`), minimum width, and `.precision`.
pub fn format_c_template(fmt: &[u8], args: &[&[u8]]) -> Vec<u8> {
    const MAX_PAD: usize = 8192;
    let mut out = Vec::with_capacity(fmt.len() + args.iter().map(|a| a.len()).sum::<usize>());
    let mut i = 0;
    let mut next_arg = 0usize;
    while i < fmt.len() {
        if fmt[i] != b'%' {
            out.push(fmt[i]);
            i += 1;
            continue;
        }
        if i + 1 >= fmt.len() {
            out.push(b'%');
            break;
        }
        if fmt[i + 1] == b'%' {
            out.push(b'%');
            i += 2;
            continue;
        }
        let start = i;
        i += 1;
        let mut pos_idx: Option<usize> = None;
        let dstart = i;
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            i += 1;
        }
        if i > dstart && i < fmt.len() && fmt[i] == b'$' {
            if let Ok(n) = std::str::from_utf8(&fmt[dstart..i]).unwrap_or("").parse::<usize>()
                && n >= 1
            {
                pos_idx = Some(n - 1);
            }
            i += 1;
        } else {
            i = dstart;
        }
        let (mut left_align, mut plus_sign, mut space_sign, mut zero_pad) = (false, false, false, false);
        while i < fmt.len() && matches!(fmt[i], b'-' | b'+' | b' ' | b'#' | b'0') {
            match fmt[i] {
                b'-' => left_align = true,
                b'+' => plus_sign = true,
                b' ' => space_sign = true,
                b'0' => zero_pad = true,
                _ => {}
            }
            i += 1;
        }
        let wstart = i;
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            i += 1;
        }
        let width: Option<usize> = if i > wstart {
            std::str::from_utf8(&fmt[wstart..i]).ok().and_then(|s| s.parse::<usize>().ok()).map(|w| w.min(MAX_PAD))
        } else {
            None
        };
        let precision: Option<usize> = if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            let pstart = i;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                i += 1;
            }
            if i > pstart {
                std::str::from_utf8(&fmt[pstart..i]).ok().and_then(|s| s.parse::<usize>().ok()).map(|p| p.min(MAX_PAD))
            } else {
                Some(0)
            }
        } else {
            None
        };
        while i < fmt.len() && matches!(fmt[i], b'l' | b'h' | b'z' | b't' | b'j') {
            i += 1;
        }
        if i < fmt.len() && matches!(fmt[i], b's' | b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'f' | b'g' | b'e' | b'c')
        {
            let spec = fmt[i];
            i += 1;
            let idx = pos_idx.unwrap_or_else(|| {
                let cur = next_arg;
                next_arg += 1;
                cur
            });
            if let Some(&arg) = args.get(idx) {
                match spec {
                    b's' => {
                        let s = match precision {
                            Some(p) if p < arg.len() => &arg[..p],
                            _ => arg,
                        };
                        let pad = width.unwrap_or(0).saturating_sub(s.len());
                        if !left_align {
                            out.resize(out.len() + pad, b' ');
                        }
                        out.extend_from_slice(s);
                        if left_align {
                            out.resize(out.len() + pad, b' ');
                        }
                    }
                    b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                        let signed = matches!(spec, b'd' | b'i');
                        let (sign, digits) = if signed && arg.first() == Some(&b'-') {
                            (Some(b'-'), &arg[1..])
                        } else if signed && plus_sign {
                            (Some(b'+'), arg)
                        } else if signed && space_sign {
                            (Some(b' '), arg)
                        } else {
                            (None, arg)
                        };
                        let digits = if precision == Some(0) && digits == b"0" { b"".as_slice() } else { digits };
                        let prec_zeros = precision.unwrap_or(0).saturating_sub(digits.len());
                        let sign_len = usize::from(sign.is_some());
                        let body_len = sign_len + prec_zeros + digits.len();
                        let pad = width.unwrap_or(0).saturating_sub(body_len);
                        let use_zero = zero_pad && !left_align && precision.is_none();
                        if !left_align && !use_zero {
                            out.resize(out.len() + pad, b' ');
                        }
                        if let Some(sb) = sign {
                            out.push(sb);
                        }
                        if use_zero {
                            out.resize(out.len() + pad, b'0');
                        }
                        out.resize(out.len() + prec_zeros, b'0');
                        out.extend_from_slice(digits);
                        if left_align {
                            out.resize(out.len() + pad, b' ');
                        }
                    }
                    _ => {
                        let pad = width.unwrap_or(0).saturating_sub(arg.len());
                        if !left_align {
                            out.resize(out.len() + pad, b' ');
                        }
                        out.extend_from_slice(arg);
                        if left_align {
                            out.resize(out.len() + pad, b' ');
                        }
                    }
                }
            } else {
                out.extend_from_slice(&fmt[start..i]);
            }
        } else {
            out.extend_from_slice(&fmt[start..i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_message_ends_at_its_first_nul() {
        assert_eq!(super::c_str_bytes(b"ab\0cd\0"), b"ab");
        assert_eq!(super::c_str_bytes(b"\0x"), b"");
        assert_eq!(super::c_str_bytes(b"abc"), b"abc");
        assert_eq!(super::c_str_bytes(b""), b"");
    }

    #[test]
    fn format_c_template_width_precision_and_positional() {
        assert_eq!(
            super::format_c_template(b"Objekt '%s' mit Modus '%s' nicht gefunden", &[b"x", b"function"]),
            b"Objekt 'x' mit Modus 'function' nicht gefunden"
        );
        assert_eq!(super::format_c_template(b"%2$s needs %1$d (100%%)", &[b"3", b"foo"]), b"foo needs 3 (100%)");
        assert_eq!(super::format_c_template(b"[%10.3s]", &[b"abcdef"]), b"[       abc]");
        assert_eq!(super::format_c_template(b"[%-10.3s]", &[b"abcdef"]), b"[abc       ]");
        assert_eq!(
            super::format_c_template(b"[%05d][%-5d][%+d][%.0d]", &[b"42", b"42", b"7", b"0"]),
            b"[00042][42   ][+7][]"
        );
    }
}
