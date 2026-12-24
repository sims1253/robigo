pub type Reg = u16;

pub const R_ENV: Reg = 0;
/// The running code object (rooted here; the VM reloads its instruction
/// pointer from it after every safepoint).
pub const R_CODE: Reg = 1;
pub const R_SCRATCH: Reg = 2;
pub const R_SCRATCH2: Reg = 3;
pub const R_FIRST: Reg = 4;

pub const F_TICK: u8 = 1;
pub const F_DEPTH: u8 = 2;
pub const F_CLR_B: u8 = 4;
pub const F_CLR_C: u8 = 8;
pub const F_VIS: u8 = 16;
pub const F_NAMES: u8 = 32;
pub const F_LINK: u8 = 64;

pub const SPECIAL_INTERNAL: u16 = u16::MAX - 1;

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
    Guard,
    GetFun,
    Call,
    CallBuiltin,
    Arith,
    Arith1,
    Relop,
    Not,
    Logic,
    AndOr1,
    AndOr2,
    MkClosure,
    Quote,
    Missing,
    Internal,
    /// `return(b)`: leave the closure whose body this is, or jump to the
    /// function context of `rho` (`findcontext`). With `g` 1, the RETURN of
    /// an argument's code (a complex assignment's index): end the code it
    /// is part of, at the record its [`Op::BcAssignTop`] runs the plan in
    /// (a code its step holds), whatever runs that code (a closure's call,
    /// a loop's compiled at top level, `eval` of byte code, a closure's
    /// body code run bare).
    Return,
    Ret,
    Loop,
    LoopEnd,
    ForPrep,
    ForStep,
    BackJmp,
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
    ErrorCall,
    ForDone,
    SpecialFn,
    ComplexAssign,
    BaseGuard,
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
    DfltSubset,
    Dollar,
    GetVarMissOk,
    TopLoop,
    PpCheck,
    PpRestore,
    PpSave,
    Resume,
    LoopResume,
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
    Pure,
    Fails,
    Any,
}

impl Op {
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
}

pub const MARK_SINGLE_READ: u8 = 1;
pub const MARK_EARLY_PURE: u8 = 2;
pub const MARK_NATIVE_REJECT: u8 = 4;
pub const MARK_HAS_BACKJMP: u8 = 8;
/// [`Header::marks`]: closure has a compiled Tier 1 native entry in
/// `Engine::closures`. Cleared by [`crate::code::copy_closure_code`] when it
/// copies the code under a new stamp (the copy has no entry yet).
pub const MARK_NATIVE_READY: u8 = 16;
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
