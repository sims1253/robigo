pub type Reg = u16;

pub const R_ENV: Reg = 0;
/// The running code object (rooted here; the VM reloads its instruction
/// pointer from it after every safepoint).
pub const R_CODE: Reg = 1;
/// A scratch register for the raw layer's root arguments (a symbol, a
/// call), written just before the call that reads it and cleared after.
pub const R_SCRATCH: Reg = 2;
pub const R_SCRATCH2: Reg = 3;
pub const R_FIRST: Reg = 4;

pub const F_TICK: u8 = 1;
pub const F_DEPTH: u8 = 2;
pub const F_CLR_B: u8 = 4;
pub const F_CLR_C: u8 = 8;
pub const F_VIS: u8 = 16;
/// `CallBuiltin`: the argument window is followed by one name slot per
/// argument.
pub const F_NAMES: u8 = 32;
/// The translation's own bookkeeping, which runs as the op says and which
/// the crosscheck passes over: the flag of a loop a `break` or `next` left
/// `INCLNKSTK`'s entry under (bcEval's stale stack entry), set
/// (`LdConst`), and its check at the loop's step or end (`BrFalse` over
/// the `ErrorCall`) (`compile::bctrans`).
pub const F_LINK: u8 = 64;

/// [`Op::IsTest`] discriminants matching GNU R byte code's `ISNULL` ... `ISOBJECT`
/// (`DO_ISTEST` / `DO_ISTYPE`, returning the shared `R_TrueValue`/`R_FalseValue`).
pub const ISTEST_NULL: u16 = 0;
pub const ISTEST_LOGICAL: u16 = 1;
pub const ISTEST_INTEGER: u16 = 2;
pub const ISTEST_DOUBLE: u16 = 3;
pub const ISTEST_COMPLEX: u16 = 4;
pub const ISTEST_CHARACTER: u16 = 5;
pub const ISTEST_SYMBOL: u16 = 6;
pub const ISTEST_OBJECT: u16 = 7;

/// `Op::Internal`'s `c` for a special `.Internal`: its arguments are the
/// inner call's expressions, unevaluated (names.c's eval column Z = 0).
pub const SPECIAL_INTERNAL: u16 = u16::MAX - 1;

/// Declare [`Op`] and [`Op::ALL`] from one list of its operations, so
/// [`Op::from_u8`]'s decode table cannot miss one (#979's bot).
macro_rules! operations {
    ($(#[$m:meta])* pub enum Op { $($(#[$vm:meta])* $v:ident,)* }) => {
        $(#[$m])*
        pub enum Op {
            $($(#[$vm])* $v,)*
        }

        impl Op {
            pub const ALL: [Op; [$(Op::$v),*].len()] = [$(Op::$v),*];
        }
    };
}

operations! {
/// The operations. Operand fields of [`Ins`]: `a` is the destination (or
/// the source of a store), `b` and `c` operands, `e`, `f` constant-pool
/// indices; a jump target is `(f, g)` as one `u32` ([`Ins::target`]).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    LdConst,
    /// `a <- consts[e]` as an unboxed scalar (a plain length-1 double,
    /// integer or logical constant consumed by arithmetic: its identity is
    /// not observable there).
    LdScalar,
    GetVar,
    GetDdVar,
    SetVar,
    SetVar2,
    Jmp,
    BrFalse,
    /// The guard of an inlined base function: `consts[e]` (a symbol) names
    /// `consts[f2]` (`c` holds that index) from `rho` (`findFun3`, run no
    /// code); otherwise jump to the generic call. With `a` (not 0) it is
    /// a check site's (`eval`'s `int save = R_PPStackTop` for a builtin or
    /// special): the protect stack's top into register `a` as an integer,
    /// for its [`Op::PpCheck`].
    Guard,
    GetFun,
    Call,
    /// A builtin `consts[f]` called with the evaluated arguments in
    /// registers `b..b+c` (and their names after them with [`F_NAMES`]),
    /// for the call `consts[e]`.
    CallBuiltin,
    /// Binary arithmetic `a <- b OP c` (`OP` in `g`: arith.c's codes), the
    /// scalar kernel inline, else the builtin `consts[f]` for the call
    /// `consts[e]` (`b`, `c` consecutive).
    Arith,
    Arith1,
    Relop,
    Not,
    /// Byte code's dedicated `is.*` opcodes (`ISNULL` ... `ISOBJECT`, `g` in
    /// `ISTEST_NULL..=ISTEST_OBJECT`): `a <- test(b)` as an unboxed shared
    /// logical (`R_TrueValue`/`R_FalseValue`), setting `R_Visible = TRUE`.
    // R: eval.c:DO_ISTEST, DO_ISTYPE
    IsTest,
    Logic,
    /// `&&` (`c` = 1) / `||` (2), first operand: `a <- asLogical2(b)` with
    /// do_logic2's checks for the call `consts[e]`; jump to `(f, g)` when it
    /// decides the result (`&&` FALSE, `||` TRUE). [`F_VIS`] on either
    /// path, as bcEval's AND1ST sets R_Visible jumping or not.
    AndOr1,
    AndOr2,
    /// `a <- function(formals = consts[e]) body = consts[f]` in `rho`
    /// (`mkCLOSXP`). With `c` (not 0) the closure is compiled code made by
    /// compiled code (`MAKECLOSURE`): its code is `consts[c]`. With
    /// `b` (not 0) its "srcref" attribute is `consts[b]` (keep.source = TRUE:
    /// the `function` call's 4th element, MAKECLOSURE's constant's third).
    MkClosure,
    /// `quote(consts[e])`: `a <- consts[e]`, marked not mutable.
    Quote,
    Missing,
    /// `.Internal(consts[e])`: `a <-` the internal named by the call's
    /// function, its arguments evaluated as a builtin's. With `g` (not 0)
    /// it stands for the call `consts[g]` of a wrapper the `Bc` profile
    /// inlined (cmp.R's `cmpSimpleInternal`): the expression `error()`
    /// reports.
    Internal,
    /// `return(b)`: leave the closure whose body this is, or jump to the
    /// function context of `rho` (`findcontext`). With `g` 1, the RETURN of
    /// an argument's code (a complex assignment's index): end the code it
    /// is part of, at the record its [`Op::BcAssignTop`] runs the plan in
    /// (a code its step holds), whatever runs that code (a closure's call,
    /// a loop's compiled at top level, `eval` of byte code, a closure's
    /// body code run bare).
    Return,
    /// The end of a code object: its value is `b`. `g`: the visibility of
    /// the value (0 keep, 1 visible, 2 invisible).
    Ret,
    Loop,
    LoopEnd,
    /// `for`'s set-up for the call `consts[c]`: the sequence in `a`
    /// (checked, link count raised), `defineVar(consts[e], R_NilValue)`;
    /// `a..a+5` become the loop's state (the sequence or the pairlist node,
    /// the index, the length, the loop variable's value, its binding cell).
    ForPrep,
    ForStep,
    BackJmp,
    /// `break`/`next` in code whose loop is not lexically enclosing
    /// (`g` = CTXT_BREAK or CTXT_NEXT): `findcontext(g, rho)`.
    BreakJump,
    Clear,
    ClearRange,
    Move,
    SetVis,
    /// Statement srcref tracking for `{` blocks (`do_begin`):
    /// `g == 0`: save `R_Srcref` into register `a`;
    /// `g == 1`: set `R_Srcref` to `consts[e - 1]` (or `R_NilValue` if `e == 0`);
    /// `g == 2`: restore `R_Srcref` from register `b`.
    SetSrcref,
    Nop,
    EvalConst,
    /// Raise GNU R's error `consts[f]` (a CHARSXP) for the call `consts[e]`
    /// (`errorcall` if `g` != 0, else `error`): a static error of a
    /// special's arguments, raised when the special runs, or an `.Internal`'s
    /// checkArity error. Under byte code an `error` is reported as at the
    /// expression `consts[c]` when `c` is not 0 (the site's, as
    /// [`Op::Internal`]'s `g`).
    ErrorCall,
    ForDone,
    /// A special that is a function over its call (`[`, `$<-`, `switch`,
    /// `on.exit`, ...): `a <- PRIMFUN(consts[c])(consts[e], rho)`, as
    /// `eval`'s SPECIALSXP case calls it (its guard emitted). With `g` 1
    /// it is an `.Internal` (`NextMethod`): `do_internal` calls it, under
    /// its PROTECT(args) and with its `check_stack_balance`.
    SpecialFn,
    /// A complex assignment (`f(x) <- value`, `x[i] <- value`, `x$a <<-
    /// value`): `a <- applydefine(consts[e])` with the right-hand side's
    /// value in `b` (`g`: do_set's code, 1 `<-`, 2 `<<-`, 3 `=`).
    ComplexAssign,
    /// bcEval's `BASEGUARD` for the call `consts[e]` of an inlined base
    /// function: unless `findFun(CAR(call), rho)` is base's binding of it
    /// (`SymbolValue`), jump to `(f, g)`, where the call is evaluated as
    /// `eval` does ([`Op::EvalConst`]).
    BaseGuard,
    /// A complex assignment compiled as cmp.R compiles it
    /// (`cmpComplexAssign`): the right-hand side's value in `b`, the plan
    /// `consts[e]` ([`crate::bcassign`]) run as bcEval's `STARTASSIGN`,
    /// getter calls, setter calls and `ENDASSIGN` do (`g` 1: `<<-`'s
    /// `STARTASSIGN2`, `ENDASSIGN2`); `a <-` the value, invisible.
    BcAssign,
    /// bcEval's `SWITCH` for the call `consts[e]` (cmp.R's `switch`
    /// handler): the value of `EXPR` in `b` (cleared) selects an entry of
    /// the jump tables that follow, one [`Op::Jmp`] each: the character
    /// table, one per name of `consts[c]` (NULL for none; the last name is
    /// "", the default), then the numeric table of `f` entries (the last
    /// the default).
    Switch,
    /// bcEval's `STARTSUBSET_N` and `STARTSUBSET` (cmp.R's `[` and `[[`
    /// handlers) for the call `consts[e]`: the object in `b`; an object
    /// that dispatches on `[` (`c` = 1) or `[[` (2) (`tryDispatch`, its
    /// other arguments the call's, promised) leaves the method's value in
    /// `a` and jumps to `(f, g)`.
    StartSubset,
    /// The default subset after [`Op::StartSubset`]: `a <-
    /// do_subset_dflt` (`g` = 1) or `do_subset2_dflt` (2) for the call
    /// `consts[e]` with the `c` arguments in `b..` (the object first; names
    /// after them with [`F_NAMES`]); `R_Visible` on.
    DfltSubset,
    Dollar,
    GetVarMissOk,
    TopLoop,
    /// `eval`'s `check_stack_balance(op, save)` in the `Eval` profile, at
    /// the end of an inlined builtin's or special's code: the protect
    /// stack's top against register `b` (its guard saved it), reported
    /// for the primitive `consts[e]` with GNU R's top at the site, the
    /// activation's root protections plus the instruction's protect
    /// offset (robigo_rtcore's ppacct).
    PpCheck,
    /// `break` and `next` in the `Eval` profile: the `longjmp` to the
    /// loop's context restores the protect stack's top it saved
    /// (`R_restore_globals`; the VM jumps there instead).
    PpRestore,
    PpSave,
    /// A statement boundary of a `{` in the `Eval` profile (docs/g3.md
    /// §9.3): GNU R's `do_begin` reads each next statement from the live
    /// list, so when a write into the code's source has made this code
    /// stale, the rest of the `{` is `do_begin`'s from the cell after
    /// `consts[e]` (the `{` call at its start, else the cell of the
    /// statement just done), with the value so far in `b` ([`NO_REG`]:
    /// none, NULL), each statement evaluated by `eval` at depth `d`: `a <-`
    /// its value, and a jump to `(f, g)`, past the `{`'s own code; `c` 1:
    /// the statement done was an assignment, invisible should it be the
    /// last. Byte code has none: GNU R's keeps running.
    Resume,
    /// A loop iteration boundary in the `Eval` profile (§9.3): when a write
    /// into the code's source has made this code stale, the iteration is
    /// GNU R's: for `while` (`c` its call, else [`NO_CONST`]) the condition
    /// `CAR(consts[b])` (`do_while`'s `args`, read at each iteration)
    /// evaluated into `a`, FALSE ending the loop (the instruction after
    /// `(f, g)`); then the body `consts[e]` (the object the loop read when
    /// it started) evaluated into `a`, and a jump to the back-edge `(f, g)`.
    /// Both at depth `d`.
    LoopResume,
    /// bcEval's scalar math (`MATH1`, `SQRT`, `EXP`, `LOG`, `LOGBASE`;
    /// eval.c's `FastMath1`, `DO_MATH1`, `DO_LOG`, `DO_LOGBASE`): `c`
    /// operands from `b` (1, or 2 for `LOGBASE`), kind `g` ([`MATH_SQRT`]
    /// ..., or a `math1funs` index), the call `consts[e]`. A plain scalar
    /// operand's value is the C function's, its NaN of a non-NaN operand
    /// warning "NaNs produced" against the call; anything else calls the
    /// builtin `consts[f]` (0: `log`'s, `do_log_builtin`) on the window.
    /// The value into `a`, visible.
    Math1,
    /// [`Op::Call`] of a translated call whose promises hold their own
    /// code: `consts[f]`, its arguments' `MAKEPROM` BCODESXPs (a list by
    /// argument, R_NilValue for one that has none; `args::arg_code`), each
    /// promise's code as GNU R's PRCODE. Its own op, so that `Call`, the
    /// from-source compiler's, stays as it is on the hot path.
    ///
    /// Not inlined yet: `crate::inline` runs `Call` only (`qualifies`, the
    /// fused `GetFun`+`Call` step, the run's op match), so a translated
    /// closure whose body calls with codes is no candidate, and a call
    /// with codes is always the real call. It comes back with an entry of
    /// its own once translated code is the common path (V4 step 3, after
    /// L5; docs/ledger/g3/2026-11-17-v4-2-promise-code.md).
    CallCodes,
    /// [`Op::BcAssign`] whose argument codes hold a RETURN
    /// (`y[[return(5)]] <- 1`): the plan runs in a
    /// record that RETURN ([`Op::Return`]'s `g` 1) ends, and the code ends
    /// there with its value, as bcEval's RETURN, inline in the code, ends
    /// the code.
    BcAssignTop,
}
}

pub const MATH_SQRT: u16 = 100;
pub const MATH_EXP: u16 = 101;
pub const MATH_LOG: u16 = 102;
pub const MATH_LOGBASE: u16 = 103;

pub const NO_REG: Reg = Reg::MAX;
pub const NO_CONST: u16 = u16::MAX;

/// What an operation may do that a native tier must keep in order.
///
/// Note on instruction flags (`Ins::fl`): [`Op::effect`] classifies only the
/// opcode's intrinsic behaviour. Any instruction — including an [`Effect::Pure`]
/// opcode such as [`Op::LdConst`] or [`Op::Nop`] — may still carry `F_TICK`
/// (interrupt/GC poll, `vm.rs`), `F_DEPTH` (evaluation-depth check), or `F_VIS`
/// (setting `R_Visible`). Callers inspecting a full instruction should use
/// [`Ins::effect`] so those flag-driven effects are never dropped or reordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// No intrinsic effect beyond its destination register (barring `F_TICK` /
    /// `F_DEPTH` / `F_VIS` flags on the enclosing [`Ins`]): may be moved or
    /// redone when its flags are clear.
    Pure,
    /// May raise an error (an exit) or depend on mutable runtime state
    /// (`Op::Guard` reads frame bindings and protect-stack depth; `Op::Quote`
    /// bumps `NAMED` on its constant), without running user code or allocating.
    Fails,
    /// May run code, signal, store or collect: committed exactly once, in
    /// order.
    Any,
}

impl Op {
    /// The operation whose discriminant is `x`, or None: how an
    /// instruction read from outside the process (the translation cache,
    /// `crate::tcache`) is decoded, never by reinterpreting its bytes.
    pub const fn from_u8(x: u8) -> Option<Op> {
        if (x as usize) < Op::ALL.len() { Some(Op::ALL[x as usize]) } else { None }
    }
}

impl Op {
    /// The operation's intrinsic effect class (docs/g3.md §9.2).
    ///
    /// Note that `Op::Not` falls back to `do_logic` (S3/S4 `!` dispatch) on
    /// classed or non-scalar values, and `Op::BrFalse` falls back to package
    /// ALTREP C callbacks (`as_logical_no_na_package_altrep`), so both are
    /// [`Effect::Any`]. See [`Ins::effect`] for the full instruction effect
    /// including `F_TICK` / `F_DEPTH` / `F_VIS`.
    pub const fn effect(self) -> Effect {
        match self {
            Op::LdConst | Op::LdScalar | Op::Jmp | Op::LoopEnd | Op::Clear | Op::ClearRange | Op::Move | Op::Nop => {
                Effect::Pure
            }
            Op::Quote | Op::Guard => Effect::Fails,
            _ => Effect::Any,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ins {
    pub op: Op,
    pub fl: u8,
    pub d: u16,
    pub a: Reg,
    pub b: Reg,
    pub c: u16,
    pub e: u16,
    pub f: u16,
    pub g: u16,
}

const _: () = assert!(size_of::<Ins>() == 16);

impl Ins {
    pub const fn new(op: Op) -> Ins {
        Ins { op, fl: 0, d: 0, a: 0, b: 0, c: 0, e: 0, f: 0, g: 0 }
    }

    pub const fn effect(&self) -> Effect {
        if self.fl & (F_TICK | F_VIS) != 0 {
            return Effect::Any;
        }
        match self.op.effect() {
            Effect::Any => Effect::Any,
            Effect::Fails => Effect::Fails,
            Effect::Pure if self.fl & F_DEPTH != 0 => Effect::Fails,
            Effect::Pure => Effect::Pure,
        }
    }

    #[inline(always)]
    pub fn target(&self) -> usize {
        self.f as usize | (self.g as usize) << 16
    }

    pub fn set_target(&mut self, t: usize) {
        assert!(t <= u32::MAX as usize, "robigo: a code object too large to compile");
        self.f = t as u16;
        self.g = (t >> 16) as u16;
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, robigo_rtcore::Persist)]
pub enum Profile {
    Eval = 0,
    Bc = 1,
    /// `Bc`-compiled code run in place of `Eval` code ([`crate::eval_tier`]):
    /// executes compiled bytecode instructions (and Tier 1 native loops) while
    /// preserving `Eval` semantics (`R_BCIntActive == 0`, AST arithmetic NaN/NA
    /// order, single active-binding reads, AST error/warning context).
    AsEval = 2,
}

impl Profile {
    /// Whether this code object was compiled as bytecode (`Bc` or `AsEval`),
    /// as opposed to `Eval` AST code.
    #[inline(always)]
    pub const fn is_bc_compiled(self) -> bool {
        !matches!(self, Profile::Eval)
    }
}

/// A code object's header, the first bytes of its instruction blob.
/// [`Header::marks`]: the code is one variable read and its return,
/// nothing else, `[GetVar a=R_FIRST, Ret b=R_FIRST]` of the `Bc` profile (a
/// byte-code promise of a plain symbol). [`crate::eval`]'s single-read path
/// runs it with no activation ([`crate::code::single_read`]).
pub const MARK_SINGLE_READ: u8 = 1;
/// [`Header::marks`]: every instruction is one `crate::early`'s evaluator
/// runs without running code (constant loads, variable reads, arithmetic,
/// `Ret`), within its registers: an argument of this code may be computed
/// early ([`crate::code::early_pure`]); without the mark it never is, and
/// nothing is read to find that out.
pub const MARK_EARLY_PURE: u8 = 2;
pub const MARK_NATIVE_REJECT: u8 = 4;
pub const MARK_HAS_BACKJMP: u8 = 8;
/// [`Header::marks`]: closure has a compiled Tier 1 native entry in
/// `Engine::closures`. Cleared by [`crate::code::copy_closure_code`] when it
/// copies the code under a new stamp (the copy has no entry yet).
pub const MARK_NATIVE_READY: u8 = 16;
/// [`Header::marks`]: closure has at least one compiled G8 optimizing-tier
/// contextual version in `Engine::opt_closures` (`#1299`). Cleared by
/// [`crate::code::copy_closure_code`] when copied under a new stamp.
pub const MARK_OPT_READY: u8 = 32;
/// [`Header::marks`]: Tier 1 pure closure JIT rejected this code, while the G8
/// optimizing tier may still specialize it once it reaches
/// `OPT_CLOSURE_THRESHOLD`. Cleared by [`crate::code::copy_closure_code`].
pub const MARK_TIER1_REJECT: u8 = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub magic: u32,
    pub profile: Profile,
    /// Whether a compiled caller may run this closure code inline
    /// ([`crate::inline`]): 0 not yet decided, then [`crate::inline`]'s
    /// verdict, decided once for the code's formals (a copy for other
    /// formals, [`crate::code::reshape`], starts at 0 again).
    pub inline: u8,
    pub inline_formals: u8,
    pub marks: u8,
    pub nregs: u32,
    pub nins: u32,
    pub max_depth: u32,
    pub nsites: u32,
    /// This code object's identity for caches that must not key on an
    /// address (docs/g3.md §9.3): a per-isolate counter that never repeats.
    pub stamp: u64,
}

pub const MAGIC: u32 = 0x5247_3176; // "v1GR"

pub const NO_SITE: u16 = u16::MAX;

const _: () = assert!(size_of::<Header>() == 32 && size_of::<Header>() <= INS_OFFSET);

/// The instructions start at this byte offset of the blob (16-aligned).
pub const INS_OFFSET: usize = 32;

#[cfg(test)]
mod op_tests {
    use super::{Effect, F_DEPTH, F_TICK, F_VIS, Ins, Op};

    #[test]
    fn from_u8_round_trips() {
        for (i, &op) in Op::ALL.iter().enumerate() {
            assert_eq!(op as u8 as usize, i);
            assert_eq!(Op::from_u8(i as u8), Some(op));
        }
        assert_eq!(Op::from_u8(Op::ALL.len() as u8), None);
        assert_eq!(Op::from_u8(u8::MAX), None);
    }

    #[test]
    fn effect_classification_accounts_for_dispatch_and_flags() {
        assert_eq!(Op::Not.effect(), Effect::Any);
        assert_eq!(Op::BrFalse.effect(), Effect::Any);
        assert_eq!(Op::LdConst.effect(), Effect::Pure);

        let mut ins = Ins::new(Op::LdConst);
        assert_eq!(ins.effect(), Effect::Pure);
        ins.fl = F_DEPTH;
        assert_eq!(ins.effect(), Effect::Fails);
        ins.fl = F_VIS;
        assert_eq!(ins.effect(), Effect::Any);
        ins.fl = F_TICK;
        assert_eq!(ins.effect(), Effect::Any);
    }
}
