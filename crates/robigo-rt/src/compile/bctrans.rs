//! V3: GNU R's byte code translated into the IR under the `Bc` profile
//! (docs/g3.md §6.1, §9.1; lead decision F9). A BCODESXP is GNU R's
//! compiler's (cmp.R's) code: its decisions (what it inlined, behind which
//! guard, what it folded) are in its opcodes, so the translation follows
//! them and never decides again.
//!
//! GNU R runs the code on a value stack (bcEval). The translation walks
//! the reachable opcodes in order, keeping that stack as registers
//! allocated in order, so code paths that join at a label meet with the
//! same registers. A call's frame (`GETFUN`, `GETBUILTIN`) holds its
//! arguments as the pushes made them. The IR it emits is the from-source
//! compiler's ([`Comp`]'s emitters) in its register layout: an operation's
//! value register is allocated before the code of its operands, below
//! them. The stack code does not say where an operand's code begins, so a
//! first pass follows the stack to learn it (an entry's *starts*) and the
//! second reserves the register there. Equal decisions give equal code,
//! which `ROBIGO_BC_CROSSCHECK` compares.
//!
//! Where the shapes differ:
//! - **`RETURN`** at the end of each branch of a tail `if` becomes a jump
//!   to the code's one `Ret`, the shape the from-source compiler emits.
//! - **A promise's code** (`MAKEPROM`'s BCODESXP) is the promise's, as
//!   GNU R's PRCODE: the call carries its arguments' codes
//!   ([`Op::CallCodes`]'s `f`)
//!   untranslated, each translated at its promise's first force with that
//!   frame's slot indices and kept on itself (`compile::bytecode_code`);
//!   what reads the promise's
//!   expression reads the code's first constant (`bytecodeExpr`). The
//!   from-source compiler's promises hold their expressions, its code
//!   cached on them.
//! - An opcode not translated yet raises "robigo: ... is not implemented
//!   yet" when it runs (AGENTS rule 6).

#![allow(unsafe_code)]

mod check;

use super::{Comp, Tail};
use crate::bcassign as ba;
use crate::cenv::{Cenv, Need};
use crate::ir::*;
use crate::prims::Kind;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::Cx;

/// GNU R 4.6.2's opcodes (eval.c's enum, C1-BC's table), by number.
#[allow(dead_code)]
pub(crate) mod opc {
    pub const RETURN: u8 = 1;
    pub const GOTO: u8 = 2;
    pub const BRIFNOT: u8 = 3;
    pub const POP: u8 = 4;
    pub const DUP: u8 = 5;
    pub const PRINTVALUE: u8 = 6;
    pub const STARTLOOPCNTXT: u8 = 7;
    pub const ENDLOOPCNTXT: u8 = 8;
    pub const DOLOOPNEXT: u8 = 9;
    pub const DOLOOPBREAK: u8 = 10;
    pub const STARTFOR: u8 = 11;
    pub const STEPFOR: u8 = 12;
    pub const ENDFOR: u8 = 13;
    pub const SETLOOPVAL: u8 = 14;
    pub const INVISIBLE: u8 = 15;
    pub const LDCONST: u8 = 16;
    pub const LDNULL: u8 = 17;
    pub const LDTRUE: u8 = 18;
    pub const LDFALSE: u8 = 19;
    pub const GETVAR: u8 = 20;
    pub const DDVAL: u8 = 21;
    pub const SETVAR: u8 = 22;
    pub const GETFUN: u8 = 23;
    pub const GETGLOBFUN: u8 = 24;
    pub const GETSYMFUN: u8 = 25;
    pub const GETBUILTIN: u8 = 26;
    pub const GETINTLBUILTIN: u8 = 27;
    pub const CHECKFUN: u8 = 28;
    pub const MAKEPROM: u8 = 29;
    pub const DOMISSING: u8 = 30;
    pub const SETTAG: u8 = 31;
    pub const DODOTS: u8 = 32;
    pub const PUSHARG: u8 = 33;
    pub const PUSHCONSTARG: u8 = 34;
    pub const PUSHNULLARG: u8 = 35;
    pub const PUSHTRUEARG: u8 = 36;
    pub const PUSHFALSEARG: u8 = 37;
    pub const CALL: u8 = 38;
    pub const CALLBUILTIN: u8 = 39;
    pub const CALLSPECIAL: u8 = 40;
    pub const MAKECLOSURE: u8 = 41;
    pub const UMINUS: u8 = 42;
    pub const UPLUS: u8 = 43;
    pub const ADD: u8 = 44;
    pub const SUB: u8 = 45;
    pub const MUL: u8 = 46;
    pub const DIV: u8 = 47;
    pub const EXPT: u8 = 48;
    pub const SQRT: u8 = 49;
    pub const EXP: u8 = 50;
    pub const EQ: u8 = 51;
    pub const NE: u8 = 52;
    pub const LT: u8 = 53;
    pub const LE: u8 = 54;
    pub const GE: u8 = 55;
    pub const GT: u8 = 56;
    pub const AND: u8 = 57;
    pub const OR: u8 = 58;
    pub const NOT: u8 = 59;
    pub const DOTSERR: u8 = 60;
    pub const STARTASSIGN: u8 = 61;
    pub const ENDASSIGN: u8 = 62;
    pub const STARTSUBSET: u8 = 63;
    pub const DFLTSUBSET: u8 = 64;
    pub const STARTSUBASSIGN: u8 = 65;
    pub const DFLTSUBASSIGN: u8 = 66;
    pub const STARTC: u8 = 67;
    pub const DFLTC: u8 = 68;
    pub const STARTSUBSET2: u8 = 69;
    pub const DFLTSUBSET2: u8 = 70;
    pub const STARTSUBASSIGN2: u8 = 71;
    pub const DFLTSUBASSIGN2: u8 = 72;
    pub const DOLLAR: u8 = 73;
    pub const DOLLARGETS: u8 = 74;
    pub const ISNULL: u8 = 75;
    pub const ISLOGICAL: u8 = 76;
    pub const ISINTEGER: u8 = 77;
    pub const ISDOUBLE: u8 = 78;
    pub const ISCOMPLEX: u8 = 79;
    pub const ISCHARACTER: u8 = 80;
    pub const ISSYMBOL: u8 = 81;
    pub const ISOBJECT: u8 = 82;
    pub const ISNUMERIC: u8 = 83;
    pub const VECSUBSET: u8 = 84;
    pub const MATSUBSET: u8 = 85;
    pub const VECSUBASSIGN: u8 = 86;
    pub const MATSUBASSIGN: u8 = 87;
    pub const AND1ST: u8 = 88;
    pub const AND2ND: u8 = 89;
    pub const OR1ST: u8 = 90;
    pub const OR2ND: u8 = 91;
    pub const GETVAR_MISSOK: u8 = 92;
    pub const DDVAL_MISSOK: u8 = 93;
    pub const VISIBLE: u8 = 94;
    pub const SETVAR2: u8 = 95;
    pub const STARTASSIGN2: u8 = 96;
    pub const ENDASSIGN2: u8 = 97;
    pub const SETTER_CALL: u8 = 98;
    pub const GETTER_CALL: u8 = 99;
    pub const SWAP: u8 = 100;
    pub const DUP2ND: u8 = 101;
    pub const SWITCH: u8 = 102;
    pub const RETURNJMP: u8 = 103;
    pub const STARTSUBSET_N: u8 = 104;
    pub const STARTSUBASSIGN_N: u8 = 105;
    pub const VECSUBSET2: u8 = 106;
    pub const MATSUBSET2: u8 = 107;
    pub const VECSUBASSIGN2: u8 = 108;
    pub const MATSUBASSIGN2: u8 = 109;
    pub const STARTSUBSET2_N: u8 = 110;
    pub const STARTSUBASSIGN2_N: u8 = 111;
    pub const SUBSET_N: u8 = 112;
    pub const SUBSET2_N: u8 = 113;
    pub const SUBASSIGN_N: u8 = 114;
    pub const SUBASSIGN2_N: u8 = 115;
    pub const LOG: u8 = 116;
    pub const LOGBASE: u8 = 117;
    pub const MATH1: u8 = 118;
    pub const DOTCALL: u8 = 119;
    pub const COLON: u8 = 120;
    pub const SEQALONG: u8 = 121;
    pub const SEQLEN: u8 = 122;
    pub const BASEGUARD: u8 = 123;
    pub const INCLNK: u8 = 124;
    pub const DECLNK: u8 = 125;
    pub const DECLNK_N: u8 = 126;
    pub const INCLNKSTK: u8 = 127;
    pub const DECLNKSTK: u8 = 128;
}

use opc::*;

/// One decoded instruction: its position in the code and its operands.
#[derive(Clone, Copy, Debug)]
struct BcIns {
    at: usize,
    op: u8,
    a: [i32; 4],
}

/// Code position → instruction index of a code's instructions (`dec`, whose
/// positions increase), dense from the first instruction's position. A
/// position where no instruction starts, or outside them, is None: up to one
/// past the last start (a target at the code's end) the table says so, and
/// beyond it the lookup does.
#[derive(Clone, Default)]
struct PosIndex {
    base: usize,
    ix: Vec<u32>,
}

impl PosIndex {
    fn of(dec: &[BcIns]) -> PosIndex {
        let base = dec.first().map_or(0, |i| i.at);
        let top = dec.last().map_or(base, |i| i.at);
        let mut ix = vec![u32::MAX; top - base + 2];
        for (k, i) in dec.iter().enumerate() {
            debug_assert!(k == 0 || dec[k - 1].at < i.at, "robigo: byte-code positions increase");
            ix[i.at - base] = u32::try_from(k).expect("robigo: a code of fewer than 2^32 instructions");
        }
        PosIndex { base, ix }
    }

    /// The instruction starting at position `p`.
    fn get(&self, p: usize) -> Option<usize> {
        let k = *self.ix.get(p.checked_sub(self.base)?)?;
        (k != u32::MAX).then_some(k as usize)
    }
}

/// Whether control at instruction `j` of `code` reaches a `RETURN` or
/// `RETURNJMP` at once or through `GOTO`s and assignments (`SETVAR`,
/// `SETVAR2`, a complex assignment from `STARTASSIGN` to its `ENDASSIGN`)
/// and `for` loops run no time (a `STARTFOR` to its `ENDFOR`) only: no
/// instruction that sets R_Visible between. An argument's appended
/// `RETURN` ([`Comp::slice_code`]) is one: its value's R_Visible is what
/// its builtin getter or setter leaves (bcEval's GETTER_CALL and
/// SETTER_CALL set none), and so what a `return()` of the assignment's
/// value returns, as V2's argument code has it (`Tail::Ret`,
/// [`Comp::arg_code`]).
// R: eval.c:bcEval (GETTER_CALL, SETTER_CALL, LDCONST, GETVAR, ...)
#[inline]
fn returns_after(code: &[BcIns], j: usize) -> bool {
    // (the translation asks at every instruction, whose next one is
    // seldom one the walk goes on through or ends at: one load then)
    code.get(j).is_some_and(|n| WALKS_TO_RETURN[n.op as usize]) && returns_after_walk(code, j)
}

/// The instructions [`returns_after_walk`] ends at or goes on through: at
/// any other, it is false at once.
const WALKS_TO_RETURN: [bool; 256] = {
    let mut t = [false; 256];
    let ops = [RETURN, RETURNJMP, STARTFOR, SETVAR, SETVAR2, STARTASSIGN, STARTASSIGN2, GOTO, DECLNKSTK];
    let mut k = 0;
    while k < ops.len() {
        t[ops[k] as usize] = true;
        k += 1;
    }
    t
};

/// [`returns_after`]'s walk, from an instruction in [`WALKS_TO_RETURN`].
#[inline(never)]
fn returns_after_walk(code: &[BcIns], mut j: usize) -> bool {
    for _ in 0..code.len() {
        match code.get(j) {
            Some(n) if matches!(n.op, RETURN | RETURNJMP) => return true,
            // (bcEval's STARTFOR, STEPFOR, STARTLOOPCNTXT, ENDLOOPCNTXT and
            // ENDFOR leave R_Visible: the sequence's load is the last to
            // set it when the loop runs no time)
            Some(n) if n.op == STARTFOR => match end_for(code, j) {
                Some(e) => j = e + 1,
                None => return false,
            },
            // (an assignment of `return()`'s operand: bcEval's SETVAR keeps
            // the value on the stack and R_Visible as its load set it)
            Some(n) if matches!(n.op, SETVAR | SETVAR2) => j += 1,
            // (the end of a complex assignment's value in an index's code,
            // `y[[return(z$a <- 9)]] <- 5`: bcEval's DECLNKSTK keeps the
            // value and R_Visible)
            // R: eval.c:bcEval (DECLNKSTK)
            Some(n) if n.op == DECLNKSTK => j += 1,
            // (a complex assignment of it: past its ENDASSIGN, which keeps
            // the value; a step that sets R_Visible after the value's load
            // sets it at run time)
            Some(n) if matches!(n.op, STARTASSIGN | STARTASSIGN2) => {
                let mut depth = 0;
                loop {
                    match code.get(j).map(|c| c.op) {
                        Some(STARTASSIGN | STARTASSIGN2) => depth += 1,
                        Some(ENDASSIGN | ENDASSIGN2) => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        Some(_) => {}
                        None => return false,
                    }
                    j += 1;
                }
                j += 1;
            }
            Some(n) if n.op == GOTO => match code.binary_search_by_key(&(n.a[0] as usize), |c| c.at) {
                Ok(p) => j = p,
                Err(_) => return false,
            },
            _ => return false,
        }
    }
    false
}

/// The `ENDFOR` of the `STARTFOR` at `s` (cmp.R lays a loop out nested:
/// its body's loops end before it).
fn end_for(code: &[BcIns], s: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (j, n) in code.iter().enumerate().skip(s) {
        match n.op {
            STARTFOR => depth += 1,
            ENDFOR => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
    }
    None
}

/// The instructions of `code` in the body of a `for` loop whose `ENDFOR`
/// reaches a `RETURN` ([`returns_after`]): ENDFOR leaves R_Visible as the
/// loop's last load or operator set it, a `break`'s too, so each of them
/// sets it there ([`Comp::vis_all`]).
// R: eval.c:bcEval (ENDFOR, LDCONST, GETVAR, ...)
fn vis_all_at(code: &[BcIns]) -> Vec<bool> {
    let mut at = vec![false; code.len()];
    for (s, n) in code.iter().enumerate() {
        if n.op == STARTFOR
            && !at[s]
            && let Some(e) = end_for(code, s)
            && returns_after(code, e + 1)
        {
            at[s + 1..e].fill(true);
        }
    }
    at
}

/// Decode the portable code `code` (the version word first) into
/// instructions, each checked by `check` as it is made: the instructions,
/// or why one is not.
fn decode(code: &[i32], check: Option<&check::Checker>) -> Result<Vec<BcIns>, Undecoded> {
    // (cmp.R's instructions average more than one operand: half the words
    // is room for all, so the vector does not grow)
    let mut out = Vec::with_capacity(code.len() / 2);
    let mut at = 1;
    while at < code.len() {
        let op = code[at];
        let Some(n) = robigo_rtbuiltins::bytecode::argc(op) else { return Err(Undecoded::At(at)) };
        if at + n >= code.len() {
            return Err(Undecoded::At(at));
        }
        let mut a = [0; 4];
        a[..n].copy_from_slice(&code[at + 1..at + 1 + n]);
        let i = BcIns { at, op: op as u8, a };
        // the operands, as each instruction is decoded, before anything
        // reads them (#976)
        if let Some(c) = check {
            // SAFETY: the checker's constants are live (its maker's
            // contract).
            unsafe { c.ins(&i) }.map_err(Undecoded::Operand)?;
        }
        out.push(i);
        at += 1 + n;
    }
    Ok(out)
}

/// Why [`decode`] stopped.
enum Undecoded {
    /// The instruction at this position is unknown or cut short.
    At(usize),
    /// An operand the check refuses ([`check::Checker`]).
    Operand(String),
}

/// Where a stack entry's computation begins: the instructions (one per
/// path to it) whose code first pushes toward it. Pass 2 reserves a
/// consumer's result register at its first operand's starts, below the
/// operands, where the from-source compiler allocates `dst` before it
/// compiles them: the IR's operations take their value's register outside
/// their operands' window ([`crate::code::Verified`] checks it).
type Starts = Vec<usize>;

/// Add `from`'s starts to `into`.
fn union(into: &mut Starts, from: &[usize]) {
    for &s in from {
        if !into.contains(&s) {
            into.push(s);
        }
    }
}

/// The two passes, or two paths to one label, disagree about the stack:
/// byte code GNU R's compiler does not make (hostile or damaged code can
/// reach it, so it is refused, never a panic), or a translator bug. GNU R's
/// own code never gets here: the rdb crosscheck reports a malformed
/// closure as an error, so a translator bug still fails CI.
fn mismatch() -> Need {
    Need::Malformed
}

/// A call's frame on GNU R's stack: what the function is, and its
/// arguments as pushed.
#[derive(Clone)]
struct Frame {
    fun: Fun,
    /// The register the call's value goes to, allocated first (the
    /// from-source compiler's `dst`).
    dst: Reg,
    /// The register a builtin's first argument goes to (the window), or
    /// the register the function is in (`GETFUN`).
    base: Reg,
    args: Vec<PArg>,
    /// `CHECKFUN`'s function's code (instruction indices from, to).
    fun_code: Option<(usize, usize)>,
}

#[derive(Clone, Copy)]
enum Fun {
    /// `GETFUN`'s function, in `base`, the `GetFun` instruction's index
    /// (its call is the `CALL`'s, written then) and the symbol; or
    /// `CHECKFUN`'s, a value computed into `base`.
    Found { get: Option<usize>, sym: Option<Sexp> },
    /// `GETBUILTIN`'s primitive, or `GETINTLBUILTIN`'s `.Internal`.
    Builtin { prim: Sexp, internal: bool },
    /// `STARTSUBSET`'s (`STARTSUBSET2`'s) arguments for `DFLTSUBSET`: the
    /// object first (in `base`), then the pushes, a window; its call.
    Dispatch { sub2: bool, call: Sexp },
    /// A complex assignment's `STARTSUBSET` (`[`'s getter) or
    /// `STARTSUBASSIGN` (`[<-`'s setter) with arguments for the default
    /// method: no registers (pass 1 notes their code).
    AssignDispatch { sub2: bool, call: Sexp },
}

impl Fun {
    /// Whether the pushes are values in a window from `base` (a builtin's
    /// arguments, or the default method's).
    fn window(&self) -> bool {
        matches!(self, Fun::Builtin { .. } | Fun::Dispatch { .. })
    }
}

/// An `_N` subset's `STARTSUBSET_N` for its `VECSUBSET`, `MATSUBSET` or
/// `SUBSET_N`: the value's register, the object's, `[[`'s or `[`'s.
#[derive(Clone, Copy)]
struct Sub {
    /// Its label: the position after the subset instruction that ends it.
    to: usize,
    dst: Reg,
    obj: Reg,
    sub2: bool,
    /// A complex assignment's getter or setter (on its stack's values).
    assign: bool,
}

/// A pushed argument.
#[derive(Clone, Copy)]
struct PArg {
    kind: PKind,
    tag: Option<Sexp>,
    /// A complex assignment's `PUSHARG`: its value's code (instruction
    /// indices from, to).
    code: Option<(usize, usize)>,
}

#[derive(Clone, Copy)]
enum PKind {
    /// `MAKEPROM`'s code (a BCODESXP, or an expression the compiler left).
    Prom(Sexp),
    /// A value in the builtin's window (`PUSHARG`, or a constant loaded).
    Val,
    /// `PUSHCONSTARG` and the like, in a closure call's frame (the call's
    /// own argument: the IR's call makes it from the call).
    Const,
    Missing,
    Dots,
}

/// An entry of GNU R's stack, and where its computation began.
#[derive(Clone)]
struct Item {
    what: What,
    starts: Starts,
}

#[derive(Clone)]
enum What {
    Val(Reg),
    Frame(Frame),
    /// `INCLNKSTK`'s entry (bcEval's saved protection offset), which
    /// `DECLNKSTK` drops from under the value: no register (the links it
    /// counts are `BcAssign`'s to commit, as in the from-source code).
    Mark,
    /// `STARTFOR`'s loop state: [`super::FOR_STATE`] registers from `state` (the
    /// sequence first), the loop variable and the `for` call.
    For {
        state: Reg,
        sym: Sexp,
        call: Sexp,
    },
    /// `STARTLOOPCNTXT`'s context: the `Loop` instruction's index, and
    /// the register of its flag when a `break` or `next` of the loop
    /// leaves an `INCLNKSTK` region ([`link_flagged`]).
    LoopCtx {
        at: usize,
        flag: Option<Reg>,
    },
    /// A complex assignment's value on GNU R's stack (the target's cell,
    /// a left-hand value, the right-hand side's copy): pass 1's only.
    Slot,
}

/// A complex assignment as pass 1 found it, `STARTASSIGN` to `ENDASSIGN`
/// (instruction indices): pass 2 translates it into [`Op::BcAssign`] of a
/// plan ([`crate::bcassign`]) made from its steps' opcodes.
#[derive(Clone)]
struct Assign {
    end: usize,
    sym: Sexp,
    getters: Vec<Step>,
    setters: Vec<Step>,
    /// Its getters' and setters' dispatch starts (`STARTSUBSET`,
    /// `STARTSUBASSIGN` and their `2` and `_N` forms): each records its
    /// step at its end instruction (a `_N` start's subset instruction, the
    /// others' `DFLTSUBSET` or `DFLTSUBASSIGN`), which pass 1 walks to when
    /// it is dead code ([`Tr::walk`]).
    begun: usize,
}

/// A getter or setter of a complex assignment: what its opcodes say.
#[derive(Clone)]
struct Step {
    /// [`crate::bcassign`]'s kind (`K_GENERIC`, `K_SUB`, ...).
    kind: u8,
    /// Its last instruction: the expression bcEval is at there is what
    /// `error()` reports.
    at: usize,
    /// Its call constant.
    call: Sexp,
    /// The function (a symbol, or an expression `CHECKFUN` checks), or
    /// `$`'s member.
    what: Sexp,
    /// A setter's value expression.
    vexpr: Option<Sexp>,
    /// The code of each argument after the object, in order.
    args: Vec<StepArg>,
    /// `CHECKFUN`'s function's code.
    fun_code: Option<(usize, usize)>,
}

/// An argument's code in a step.
#[derive(Clone, Copy)]
enum StepArg {
    /// Inline code (instruction indices from, to), which leaves its value.
    Code(usize, usize),
    /// `MAKEPROM`'s code.
    Prom(Sexp),
    /// None (a constant, a missing argument).
    None,
}

/// A label's state: the stack, the register count, and where the code
/// toward each depth's slot begins (`Tr::open`).
type Lab = (Vec<Item>, Reg, Vec<usize>);

/// What one instruction's translation keeps, by instruction index (one
/// record per instruction, one past the last too: an `open` start can be
/// the code's end), in one allocation per pass.
#[derive(Default)]
struct At {
    /// The state at a label a jump reached.
    label: Option<Lab>,
    /// The IR position of the instruction's translation (its first IR
    /// instruction).
    ir: Option<usize>,
    /// Pass 1: the consumer's first operand's starts.
    cons: Option<Starts>,
    /// Pass 2: the consumer's reserved value register.
    res: Option<Reg>,
    /// Pass 1: the complex assignment this `STARTASSIGN` begins (boxed:
    /// each pass makes a record per instruction, and few begin one).
    assigned: Option<Box<Assign>>,
    /// The plan: the consumers whose value registers this instruction
    /// reserves, outermost (lowest register) first ([`reserve_at`]).
    res_at: Vec<usize>,
}

/// What pass 1 learned for pass 2.
struct Plan {
    /// Pass 1's records, their reservations made ([`reserve_at`]) and
    /// their complex assignments.
    at: Vec<At>,
    /// The stack's depth at each instruction: pass 2 meets the same.
    depth: Vec<Option<usize>>,
    /// The code's positions' instruction indices, for pass 2.
    ix: PosIndex,
}

/// The translation state of one code object, in one pass.
struct Tr {
    code: Vec<BcIns>,
    /// The code's constants (a VECSXP).
    consts: Sexp,
    /// The code's positions' instruction indices.
    ix: PosIndex,
    /// Each instruction's record.
    at: Vec<At>,
    /// Jumps to patch: the IR instruction and the code position.
    patches: Vec<(usize, usize)>,
    /// `RETURN`s that jump to the code's end.
    returns: Vec<usize>,
    /// Base guards waiting for their label: (label, the guard's IR index,
    /// the call, the guard's starts, the state at the guard, the guard's
    /// instruction index).
    guards: Vec<(usize, usize, Sexp, Starts, Lab, usize)>,
    stack: Vec<Item>,
    /// The instruction being translated (its index).
    cur: usize,
    /// A base guard's starts at a depth: the first entry its inline code
    /// pushes there begins at the guard, as the fallback's value does.
    pending: Option<(usize, Starts)>,
    /// Pass 2's plan (`None` in pass 1).
    plan: Option<Plan>,
    /// Pass 1: the stack's depth at each instruction.
    depth: Vec<Option<usize>>,
    /// The `_N` subsets begun (`STARTSUBSET_N`), innermost last.
    subsets: Vec<Sub>,
    /// Where the code toward the slot at each depth begins (an
    /// instruction index): after the instruction that last wrote the slot
    /// below. A stack entry's code begins at `open[its depth]`.
    open: Vec<usize>,
    /// Pass 1: the complex assignments begun, innermost last (by their
    /// `STARTASSIGN`), and those ended.
    assigning: Vec<(usize, Assign)>,
    /// Pass 2: the last instruction of a complex assignment translated
    /// whole.
    skip_to: Option<usize>,
    /// Whether the code has an `INCLNKSTK` (a loop's `break` or `next` can
    /// leave its region: [`link_flagged`]).
    link: bool,
    /// Pass 1: the dead code it walks ([`Comp::pass`]), from a complex
    /// assignment's dispatch start to its end instruction (instruction
    /// indices, both included), when every path through the getter's or
    /// setter's indices leaves the code (a `return` in its index:
    /// `y[[return(5)]] <- 1`).
    walk: Option<(usize, usize)>,
    /// Pass 1: what the walks reach ([`reached_from`] from each walk's
    /// dispatch start, through its RETURNs, a loop's head on to its end).
    /// Empty until a walk starts.
    walked: Vec<bool>,
    /// Pass 1: each loop's head and end ([`loop_ends`]), found when a walk
    /// starts.
    loop_ends: Vec<(usize, usize)>,
    /// The code's expressions index, found the first time a forward `GOTO`
    /// could carry a value ([`Comp::goto_breaks`]).
    eindex: Option<Option<Sexp>>,
}

/// What a loop's step or end raises after a `break` or `next` of the loop
/// left an `INCLNKSTK` region ([`link_regions_left`]), where bcEval reads
/// its loop's state off a stack that still holds the region's entry: the
/// crosscheck's tests read the message.
pub(crate) const LINK_REGION_JUMP: &str = "a loop's step or end after a 'break' or 'next' left the value \
     of a complex assignment, in a loop of an argument";

/// How many `INCLNKSTK`…`DECLNKSTK` regions the `GOTO` at instruction `q`
/// leaves (0: none), their entries left on bcEval's stack. cmp.R emits the
/// two opcodes as nested pairs in code order (around a complex
/// assignment's value, cmpComplexAssign), so the regions around `q` are
/// the unmatched `INCLNKSTK`s before it, innermost first, paired with the
/// unmatched `DECLNKSTK`s after it; a jump to an `INCLNKSTK` or before it,
/// or past its `DECLNKSTK`, leaves that region and those inside it.
// R: cmp.R:cmpComplexAssign; eval.c:bcEval (GOTO, INCLNKSTK, DECLNKSTK)
fn link_regions_left(code: &[BcIns], q: usize) -> usize {
    let Some(&BcIns { op: GOTO, a, .. }) = code.get(q) else { return 0 };
    let to = a[0] as usize;
    // (the unmatched `open`s seen walking away from `q`, nearest first)
    let ends = |code: &mut dyn Iterator<Item = &BcIns>, open: u8, close: u8| {
        let (mut d, mut out) = (0usize, Vec::new());
        for c in code {
            match c.op {
                x if x == open && d == 0 => out.push(c.at),
                x if x == open => d -= 1,
                x if x == close => d += 1,
                _ => {}
            }
        }
        out
    };
    let lo = ends(&mut code[..q].iter().rev(), INCLNKSTK, DECLNKSTK);
    let hi = ends(&mut code[q + 1..].iter(), DECLNKSTK, INCLNKSTK);
    lo.iter().zip(&hi).take_while(|&(&lo, &hi)| to <= lo || to > hi).count()
}

/// Whether an unflagged `GOTO` leaving an `INCLNKSTK` region (no enclosing
/// flagged `STARTLOOPCNTXT`) is provably safe from exposing the leftover
/// `INCLNKSTK` stack entry to any outer operand-consuming instruction: only
/// back-edges (`to <= from_at`) whose entire reachable subgraph stays inside
/// the loop (`to..=loop_end`), never hits `STEPFOR`/`ENDFOR`/`ENDLOOPCNTXT`,
/// and exits only through `RETURN`/`RETURNJMP`.
fn unflagged_link_jump_safe(code: &[BcIns], ix: &PosIndex, to: usize, from_at: usize) -> bool {
    if to > from_at {
        return false;
    }
    let loop_end = code.iter().rev().find(|c| c.op == GOTO && c.a[0] as usize == to).map_or(from_at, |c| c.at);
    let Some(start) = ix.get(to) else { return false };
    let mut seen = vec![false; code.len()];
    let mut work = vec![start];
    seen[start] = true;
    let push = |k: usize, seen: &mut [bool], work: &mut Vec<usize>| {
        if !seen[k] {
            seen[k] = true;
            work.push(k);
        }
    };
    while let Some(k) = work.pop() {
        let c = &code[k];
        if c.at < to || c.at > loop_end {
            return false;
        }
        match c.op {
            STEPFOR | ENDFOR | ENDLOOPCNTXT | SWITCH => return false,
            RETURN | RETURNJMP => {}
            GOTO => {
                let Some(t) = ix.get(c.a[0] as usize) else { return false };
                push(t, &mut seen, &mut work);
            }
            BRIFNOT => {
                let Some(t) = ix.get(c.a[1] as usize) else { return false };
                push(t, &mut seen, &mut work);
                if k + 1 >= code.len() {
                    return false;
                }
                push(k + 1, &mut seen, &mut work);
            }
            STARTSUBSET | STARTSUBSET_N | STARTSUBSET2 | STARTSUBSET2_N | STARTSUBASSIGN | STARTSUBASSIGN_N
            | STARTSUBASSIGN2 | STARTSUBASSIGN2_N | STARTC | BASEGUARD => {
                let Some(t) = ix.get(c.a[1] as usize) else { return false };
                push(t, &mut seen, &mut work);
                if k + 1 >= code.len() {
                    return false;
                }
                push(k + 1, &mut seen, &mut work);
            }
            op if falls_through(op) => {
                if k + 1 >= code.len() {
                    return false;
                }
                push(k + 1, &mut seen, &mut work);
            }
            _ => return false,
        }
    }
    true
}

/// The innermost `STARTLOOPCNTXT` whose region holds instruction `q`
/// (its index): the loop a `break` or `next` there jumps in.
fn loop_of(code: &[BcIns], q: usize) -> Option<usize> {
    let at = code.get(q)?.at;
    (0..q).rev().find(|&p| code[p].op == STARTLOOPCNTXT && code[p].a[1] as usize > at)
}

/// Whether a `break` or `next` of the loop whose `STARTLOOPCNTXT` is
/// instruction `p` leaves an `INCLNKSTK` region (checkSkipLoopCntxt gives
/// any such loop a context: a jump in an assignment's value is not one in
/// a "loop top" call).
fn link_flagged(code: &[BcIns], p: usize) -> bool {
    let end = code[p].a[1] as usize;
    (p + 1..code.len())
        .take_while(|&q| code[q].at < end)
        .any(|q| link_regions_left(code, q) > 0 && loop_of(code, q) == Some(p))
}

impl Tr {
    /// The expression bcEval is at, at code position `at`: the constant
    /// the code's `expressionsIndex` names there (what
    /// `R_getBCInterpreterExpression` reports, and an opcode without a
    /// call constant is compiled from).
    ///
    /// # Safety
    /// The code's constants are live.
    unsafe fn expr_at(&self, cx: &Cx, at: usize) -> Option<Sexp> {
        // SAFETY: the caller's contract: live constants, read as a VECSXP's
        // only when they are one (mkCode takes any)
        unsafe {
            if self.consts.typ() != VECSXP {
                return None;
            }
            let n = self.consts.std_len() as usize;
            let p = self.consts.std_data() as *const Sexp;
            let index = (0..n).rev().map(|j| *p.add(j)).find(|&x| {
                x.typ() == INTSXP
                    && robigo_rtbuiltins::attrib::inherits(robigo_rtcore::Ref::from_sexp(x, cx), b"expressionsIndex")
            })?;
            self.expr_in(index, at)
        }
    }

    /// [`Tr::expr_at`] by the code's expressions index `index` (an INTSXP
    /// of the constants).
    ///
    /// # Safety
    /// As for [`Tr::expr_at`].
    unsafe fn expr_in(&self, index: Sexp, at: usize) -> Option<Sexp> {
        // SAFETY: the caller's contract.
        unsafe {
            if at >= index.std_len() as usize {
                return None;
            }
            let n = self.consts.std_len() as usize;
            let k = *(index.std_data() as *const i32).add(at);
            (0..n as i32).contains(&k).then(|| *(self.consts.std_data() as *const Sexp).add(k as usize))
        }
    }

    /// Pass 1's findings: each consumer's register reserved at each of
    /// its first operand's starts.
    fn plan(self) -> Plan {
        let mut at = self.at;
        reserve_at(&mut at);
        Plan { at, depth: self.depth, ix: self.ix }
    }
}

/// Pass 1's consumers (each record's `cons`, by consumer index) by the
/// instructions their first operands begin at: at each instruction, the
/// consumers whose value registers it reserves, outermost (the highest
/// index) first, into its `res_at`.
fn reserve_at(at: &mut [At]) {
    // (in index order: each vector is sorted below, its consumers distinct,
    // so the order of the pushes does not matter)
    for c in 0..at.len() {
        for s in at[c].cons.take().into_iter().flatten() {
            at[s].res_at.push(c);
        }
    }
    // of two consumers whose operands begin at one instruction, the later
    // one's encloses the other's: its register is the lower
    for a in at.iter_mut() {
        a.res_at.sort_unstable_by(|a, b| b.cmp(a));
    }
}

/// Meet the stack `from` (a path's, at a label) with `into` (the label's):
/// the same entries in the same registers, their starts joined.
fn merge(into: &mut [Item], from: &[Item]) -> Result<(), Need> {
    if into.len() != from.len() {
        return Err(mismatch());
    }
    for (a, b) in into.iter_mut().zip(from) {
        let same = match (&a.what, &b.what) {
            (What::Val(x), What::Val(y)) => x == y,
            (What::Frame(f), What::Frame(g)) => f.dst == g.dst && f.base == g.base && f.args.len() == g.args.len(),
            (What::Mark, What::Mark) => true,
            (What::For { state: a, .. }, What::For { state: b, .. }) => a == b,
            (What::LoopCtx { at: a, .. }, What::LoopCtx { at: b, .. }) => a == b,
            (What::Slot, What::Slot) => true,
            _ => false,
        };
        if !same {
            return Err(mismatch());
        }
        union(&mut a.starts, &b.starts);
    }
    Ok(())
}

/// A path reaching the label `to` with the stack `st` and `next`
/// registers: the label's state, or met with it. The stacks must be the
/// same; the register counts may differ above them: a `break` or `next`
/// GOTO leaves an expression whose consumers pass 2 has reserved value
/// registers for below their operands (`!sqrt(break)`: NOT's, reserved at
/// the guard), registers nothing on the stack holds, dead at the label,
/// which counts the fewer.
// R: eval.c:bcEval (GOTO: the stack as the jump leaves it)
fn meet(t: &mut Tr, to: usize, st: Vec<Item>, next: Reg) -> Result<(), Need> {
    // (a jump's target is one of its instruction's successors, which
    // `reachable` found to be an instruction's start)
    let k = t.ix.get(to).ok_or(Need::Fail)?;
    if let Some((have, n, open)) = t.at[k].label.as_mut() {
        merge(have, &st)?;
        *n = (*n).min(next);
        join_open(open, &t.open);
        Ok(())
    } else {
        t.at[k].label = Some((st, next, t.open.clone()));
        Ok(())
    }
}

/// A jump carrying the value on top of `st` to the label `to`, as
/// [`meet`]: the construct whose value it is ends at the label, so the
/// code toward the slot above begins there. A dispatch's jump past its
/// subset's or setter's end (`m[m[return(i), 1L], 2L] <- 9L`, whose inner
/// end is dead code: the outer index's code is the whole inner subset)
/// and the GOTO ending an arm of a switch or an if, right after the arm's
/// value (`m[switch(k, a = 1L, b = 2L), j] <- v`, whose last arm jumps
/// too, so no path falls into the label: the first index's code is the
/// whole switch, its last GOTO included).
// R: cmp.R:cmpSubsetDispatch, cmpSubassignDispatch, cmpSwitch, cmpIf
fn meet_carrying(t: &mut Tr, to: usize, st: Vec<Item>, next: Reg) -> Result<(), Need> {
    let k = t.ix.get(to).ok_or(Need::Fail)?;
    let saved = t.open.clone();
    carry_open(&mut t.open, st.len(), k);
    let r = meet(t, to, st, next);
    t.open = saved;
    r
}

/// A value at depth `d - 1` that the instruction `k` (a label) receives:
/// the code toward the slot above begins there.
fn carry_open(open: &mut Vec<usize>, d: usize, k: usize) {
    if open.len() <= d {
        open.resize(d + 1, 0);
    }
    open[d] = k;
}

/// The jump of the instruction being translated (`op`) to the label `to`,
/// with the stack `st`: [`meet_carrying`] or [`meet`], as [`jump_of`]'s
/// closed list says what `op` leaves there. Every jump of [`Comp::op`]
/// meets its label here (STARTFOR's fall into the body, the back-edge's
/// target, is not a jump).
fn meet_jump(t: &mut Tr, op: u8, to: usize, st: Vec<Item>, next: Reg) -> Result<(), Need> {
    let (_, carry) = jump_of(op).ok_or(Need::Fail)?;
    let carrying = match carry {
        Carry::Nothing => false,
        Carry::Top => true,
        // a forward jump right after the instruction that wrote the top
        Carry::ArmValue => to > t.code[t.cur].at && t.open.get(st.len()) == Some(&t.cur),
    };
    if carrying { meet_carrying(t, to, st, next) } else { meet(t, to, st, next) }
}

/// Two paths' `open` met: the code toward a slot begins after both paths'
/// last writes of the slot below (the join, in cmp.R's structured code).
fn join_open(into: &mut Vec<usize>, from: &[usize]) {
    if into.len() < from.len() {
        into.resize(from.len(), 0);
    }
    for (a, &b) in into.iter_mut().zip(from) {
        *a = (*a).max(b);
    }
}

/// The `_N` subset the instruction being translated (a `VECSUBSET`,
/// `MATSUBSET`, `SUBSET_N` or their assignments') ends: the one whose label
/// is the next instruction (cmpSubsetDispatch and cmpSubassignDispatch put
/// it there). Any begun inside it is over too: its own end was dead code
/// (`x[[x[[return(7L)]]]]`: the inner `VECSUBSET2` after the RETURN never
/// runs, and its label, where the outer one's is, is reached by the inner
/// dispatch's jump only). A complex assignment's getter or setter is not
/// dropped so: pass 1 walks to its end when it is dead code ([`Tr::walk`]),
/// and its assignment's end counts the steps ([`Assign::begun`]).
// R: cmp.R:cmpSubsetDispatch, cmpSubassignDispatch
fn end_subset(t: &mut Tr) -> Result<Sub, Need> {
    let next = t.code.get(t.cur + 1).map(|c| c.at).ok_or_else(mismatch)?;
    let j = t.subsets.iter().rposition(|s| s.to == next).ok_or_else(mismatch)?;
    t.subsets.truncate(j + 1);
    t.subsets.pop().ok_or_else(mismatch)
}

/// Note a getter or setter of the innermost complex assignment (its
/// getters come first).
fn record(t: &mut Tr, setter: bool, step: Step) -> Result<(), Need> {
    let (_, a) = t.assigning.last_mut().ok_or(Need::Fail)?;
    if setter {
        a.setters.push(step);
    } else {
        if !a.setters.is_empty() {
            return Err(Need::Fail);
        }
        a.getters.push(step);
    }
    Ok(())
}

/// The steps a dispatch start records ([`Assign::begun`]): its subset or
/// subassignment, `_N` (`K_SUB`, `K_SUB2`) or by the default method
/// (`K_SUB_PUNT`, `K_SUB2_PUNT`).
const SUB_KINDS: [u8; 4] = [ba::K_SUB, ba::K_SUB2, ba::K_SUB_PUNT, ba::K_SUB2_PUNT];

/// A frame's pushes as a step's arguments' code.
fn step_args(args: &[PArg]) -> Vec<StepArg> {
    args.iter()
        .map(|a| match (a.kind, a.code) {
            (_, Some((from, to))) => StepArg::Code(from, to),
            (PKind::Prom(c), None) => StepArg::Prom(c),
            _ => StepArg::None,
        })
        .collect()
}

/// A call's last argument (a setter call's `value = vexpr`).
///
/// # Safety
/// `call` is a live call.
unsafe fn last_arg(call: Sexp) -> Sexp {
    // SAFETY: the caller's contract.
    unsafe {
        let mut c = call;
        // (a piped call's first argument's cell is a LANGSXP: check.rs)
        while matches!(c.cdr().typ(), LISTSXP | LANGSXP) {
            c = c.cdr();
        }
        c.car()
    }
}

/// The starts of an entry pushed now: the instruction's own, or a base
/// guard's just before it at this depth.
fn starts_new(t: &mut Tr) -> Starts {
    match t.pending.take() {
        Some((d, s)) if d == t.stack.len() => s,
        p => {
            t.pending = p;
            vec![t.cur]
        }
    }
}

/// Whether control can fall from `op` into the next instruction.
fn falls_through(op: u8) -> bool {
    !matches!(op, RETURN | GOTO | RETURNJMP | SWITCH | STARTFOR)
}

/// What a jump leaves for the code at its label ([`jump_of`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Carry {
    /// The stack as it was: a test popped (`BRIFNOT`, `SWITCH`), or a
    /// loop's own state (`STARTFOR`, `STEPFOR`, `STARTLOOPCNTXT`).
    Nothing,
    /// The value on top is the value of the construct that ends at the
    /// label, so the code toward the slot above begins there
    /// ([`meet_carrying`]).
    Top,
    /// `GOTO`: the value on top when the instruction before it wrote it (an
    /// arm of an `if` or a `switch`, ending at the label); else nothing (a
    /// `break`, a `next`, a loop's back-edge).
    ArmValue,
}

/// Where a jump's labels are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Label {
    /// The instruction's operand of this index.
    Operand(usize),
    /// `SWITCH`'s two tables of offsets (constants: operands 2 and 3).
    Tables,
}

/// bcEval's jumping instructions, each with its labels and what it leaves
/// there: the closed list. [`successors`] reads it, and so does every jump
/// the translation meets: through [`meet_jump`], except `BASEGUARD`'s,
/// whose carry is made at its label (the last row). A jumping opcode is in
/// it or is not translated (`Need::Fail`).
///
/// | opcode | label | carries |
/// |---|---|---|
/// | `GOTO` | operand 0 | an arm's value ([`Carry::ArmValue`]) |
/// | `BRIFNOT` | operand 1 | nothing (the test popped) |
/// | `SWITCH` | its offset tables | nothing (the value popped) |
/// | `STARTFOR` | operand 2 | nothing (the loop's state) |
/// | `STEPFOR` | operand 0 | nothing (back to the body) |
/// | `STARTLOOPCNTXT` | operand 1 | nothing (a `break`'s landing) |
/// | `AND1ST`, `OR1ST` | operand 1 | the first operand's value, the result |
/// | `STARTSUBSET`, `STARTSUBSET2` and their `_N` | operand 1 | a method's value |
/// | `STARTSUBASSIGN`, `STARTSUBASSIGN2` and their `_N` | operand 1 | a method's value |
/// | `BASEGUARD` | operand 1 | the call's value `eval` pushes, where its label is reached ([`Comp::guard_joins`]; the failed guard's path alone: [`carry_open`]) |
///
/// Not in it, as they jump to no label:
/// - `RETURNJMP` leaves through the function's context (`findcontext`);
///   it is translated, and [`falls_through`] says it does not fall
///   through;
/// - `DOLOOPNEXT` and `DOLOOPBREAK` leave through the loop's context;
///   cmp.R never emits them, they are not translated, and
///   [`falls_through`] counts them as falling through.
///
/// `STARTC` (bcEval: "no longer used") jumps to a label; cmp.R never emits
/// it, and it is not translated.
// R: eval.c:bcEval (every `pc = codebase + label`), DO_STARTDISPATCH,
// DO_START_ASSIGN_DISPATCH and their _N forms, DO_BASEGUARD
fn jump_of(op: u8) -> Option<(Label, Carry)> {
    use Label::Operand;
    Some(match op {
        GOTO => (Operand(0), Carry::ArmValue),
        STEPFOR => (Operand(0), Carry::Nothing),
        STARTFOR => (Operand(2), Carry::Nothing),
        BRIFNOT | STARTLOOPCNTXT => (Operand(1), Carry::Nothing),
        SWITCH => (Label::Tables, Carry::Nothing),
        AND1ST | OR1ST | BASEGUARD | STARTSUBSET | STARTSUBSET2 | STARTSUBSET_N | STARTSUBSET2_N | STARTSUBASSIGN
        | STARTSUBASSIGN2 | STARTSUBASSIGN_N | STARTSUBASSIGN2_N => (Operand(1), Carry::Top),
        _ => return None,
    })
}

/// The code positions an INTSXP of offsets (`SWITCH`'s) names; R_NilValue
/// names none.
///
/// # Safety
/// `x` is live.
unsafe fn offsets(x: Sexp) -> Result<Vec<usize>, Need> {
    // SAFETY: the caller's contract.
    unsafe {
        match x.typ() {
            NILSXP => Ok(Vec::new()),
            INTSXP => {
                let v = std::slice::from_raw_parts(x.std_data() as *const i32, x.std_len() as usize);
                v.iter().map(|&o| usize::try_from(o).map_err(|_| Need::Fail)).collect()
            }
            _ => Err(Need::Fail),
        }
    }
}

/// The code positions each instruction may go to.
///
/// # Safety
/// `consts` are the code's live constants.
// (inlined into [`reachable`]'s loop, which every translation runs:
// scripts/perf.py rt-starts' rdb-nocache start counts it)
#[inline(always)]
unsafe fn successors(i: &BcIns, next: Option<usize>, consts: Sexp) -> Result<Vec<usize>, Need> {
    let mut s = Vec::new();
    // SAFETY: the caller's contract: a VECSXP's elements.
    let k = |x: i32| unsafe { *(consts.std_data() as *const Sexp).add(x as usize) };
    match jump_of(i.op) {
        // SAFETY: as above.
        Some((Label::Tables, _)) => unsafe {
            s.extend(offsets(k(i.a[2]))?);
            s.extend(offsets(k(i.a[3]))?);
        },
        Some((Label::Operand(l), _)) => s.push(i.a[l] as usize),
        None => {}
    }
    // (STARTFOR's body, which STEPFOR jumps back to)
    if i.op == STARTFOR {
        s.extend(next);
    }
    if falls_through(i.op)
        && let Some(n) = next
    {
        s.push(n);
    }
    Ok(s)
}

/// What control reaches from the first instruction ([`reachable`]).
struct Reach {
    /// Each instruction: reached.
    live: Vec<bool>,
    /// The instructions a reached jump goes back to (a loop's head, a for
    /// body), ascending, each once: none in code without a loop, which then
    /// allocates nothing.
    back: Vec<usize>,
    /// Whether any instruction, reached or not, is a `STARTFOR`
    /// ([`vis_all_at`] finds none to mark in code without one) or an
    /// `INCLNKSTK` ([`Tr::link`]): read once for the two passes.
    has_for: bool,
    has_link: bool,
    /// Whether any instruction is dead code: only then can pass 1 walk
    /// ([`Tr::walk`]; [`Comp::pass`]'s `WALK`).
    has_dead: bool,
}

/// The instructions control reaches from instruction `start`, and the
/// targets of the jumps among them that go back (ascending, each once);
/// with `ends` (pass 1's walk of dead code, [`Tr::walk`]), a `RETURN` or
/// `RETURNJMP` goes on to the instruction after it, and a loop's head
/// (each pair's first, [`loop_ends`]) reaches its end too, which a
/// `break` reaches with the head's stack: `repeat return(1)`'s, or
/// `repeat next`'s, whose closing `GOTO` nothing reaches.
///
/// # Safety
/// `consts` are the code's live constants.
// (as [`successors`]: [`reachable`]'s copy has no `ends`)
#[inline(always)]
unsafe fn reached_from(
    dec: &[BcIns],
    index: &PosIndex,
    consts: Sexp,
    start: usize,
    ends: Option<&[(usize, usize)]>,
) -> Result<(Vec<bool>, Vec<usize>), Need> {
    let mut live = vec![false; dec.len()];
    let mut back = Vec::new();
    let mut todo = vec![start];
    while let Some(k) = todo.pop() {
        if k >= dec.len() || live[k] {
            continue;
        }
        live[k] = true;
        let next = dec.get(k + 1).map(|i| i.at);
        // SAFETY: the caller's contract.
        let mut succ = unsafe { successors(&dec[k], next, consts)? };
        if let Some(ends) = ends {
            if matches!(dec[k].op, RETURN | RETURNJMP) {
                succ.extend(next);
            }
            todo.extend(ends.iter().filter(|&&(h, _)| h == k).map(|&(_, e)| e));
        }
        for p in succ {
            match index.get(p) {
                Some(j) => {
                    if p <= dec[k].at {
                        back.push(j);
                    }
                    todo.push(j);
                }
                None => return Err(Need::Fail),
            }
        }
    }
    back.sort_unstable();
    back.dedup();
    Ok((live, back))
}

/// The loops of `t`'s code by their closing `GOTO`s, the `GOTO` back to a
/// head whose expression (the code's `expressionsIndex`) is the
/// `repeat` or `while` call, which cmp.R emits after the body, the
/// loop's end label after it (a `next`'s `GOTO` back to the same head is
/// the `next` call's; nested loops can share a head): each as the head's
/// instruction and the end's. `loops`: the symbols `repeat` and `while`.
///
/// # Safety
/// `t`'s constants are live.
// R: cmp.R:cmpRepeatBody, cmpWhileBody
unsafe fn loop_ends(t: &Tr, cx: &Cx, loops: [Sexp; 2]) -> Vec<(usize, usize)> {
    let mut ends = Vec::new();
    for (k, i) in t.code.iter().enumerate() {
        if i.op != GOTO || i.a[0] as usize > i.at || k + 1 >= t.code.len() {
            continue;
        }
        // SAFETY: the caller's contract.
        let Some(e) = (unsafe { t.expr_at(cx, i.at) }) else { continue };
        // SAFETY: as above: a constant of the code.
        let looping = unsafe { e.typ() == LANGSXP && loops.contains(&e.car()) };
        if looping && let Some(h) = t.ix.get(i.a[0] as usize) {
            ends.push((h, k + 1));
        }
    }
    ends
}

/// The instructions control reaches from the first, and the targets of
/// the jumps among them that go back.
///
/// # Safety
/// `consts` are the code's live constants.
unsafe fn reachable(dec: &[BcIns], index: &PosIndex, consts: Sexp) -> Result<Reach, Need> {
    // SAFETY: the caller's contract.
    let (live, back) = unsafe { reached_from(dec, index, consts, 0, None)? };
    let (mut has_for, mut has_link) = (false, false);
    for c in dec {
        has_for |= c.op == STARTFOR;
        has_link |= c.op == INCLNKSTK;
    }
    let has_dead = live.contains(&false);
    Ok(Reach { live, back, has_for, has_link, has_dead })
}

impl<'g> Comp<'g> {
    /// Whether the `GOTO` at code position `at` is a `break`'s (its
    /// expression the `break` call: cmp.R's expressions index).
    ///
    /// # Safety
    /// `t`'s constants are live.
    #[inline(never)]
    unsafe fn goto_breaks(&self, t: &mut Tr, at: usize) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            let index = match t.eindex {
                Some(x) => x,
                None => {
                    let x = (t.consts.typ() == VECSXP)
                        .then(|| {
                            let p = t.consts.std_data() as *const Sexp;
                            (0..t.consts.std_len() as usize).rev().map(|j| *p.add(j)).find(|&x| {
                                x.typ() == INTSXP
                                    && robigo_rtbuiltins::attrib::inherits(
                                        robigo_rtcore::Ref::from_sexp(x, self.cx),
                                        b"expressionsIndex",
                                    )
                            })
                        })
                        .flatten();
                    t.eindex = Some(x);
                    x
                }
            };
            index.and_then(|ix| t.expr_in(ix, at)).is_some_and(|e| e.typ() == LANGSXP && e.car() == self.st.syms.break_)
        }
    }

    /// Pass 1: a complex assignment's getter or setter whose dispatch start
    /// is instruction `k` has its end instruction `end` in dead code: walk
    /// to it ([`Tr::walk`]), through what [`reached_from`] reaches from the
    /// start (the code's loops found the first time: [`loop_ends`]).
    ///
    /// # Safety
    /// `t`'s constants are live.
    #[cold]
    #[inline(never)]
    unsafe fn start_walk(&self, t: &mut Tr, k: usize, end: usize) -> Result<(), Need> {
        t.walk = Some(t.walk.map_or((k, end), |(from, e)| (from.min(k), e.max(end))));
        if t.walked.is_empty() {
            // SAFETY: the caller's contract.
            t.loop_ends = unsafe { loop_ends(t, self.cx, [self.st.syms.repeat, self.st.syms.while_]) };
            t.walked = vec![false; t.code.len()];
        }
        // SAFETY: as above.
        let (reached, _) = unsafe { reached_from(&t.code, &t.ix, t.consts, k, Some(&t.loop_ends))? };
        for (w, r) in t.walked.iter_mut().zip(reached) {
            *w |= r;
        }
        Ok(())
    }

    /// Translate the byte code `bc` (a live BCODESXP) into this code, its
    /// value into `dst` (the code object's result). A malformed code
    /// vector is a compiler error (GNU R's `bcEval` would misread it).
    ///
    /// Two passes: the first, on a scratch compiler, follows the stack to
    /// learn where each operation's operands begin; the second emits the
    /// code, each operation's value register reserved there.
    ///
    /// # Safety
    /// `bc` is a live BCODESXP of the closure or expression being
    /// compiled.
    pub(super) unsafe fn translate(&mut self, bc: Sexp, dst: Reg) -> Result<(), Need> {
        // SAFETY: the caller's contract; a BCODESXP's code and constants.
        let (code, consts) = unsafe {
            let c = bc.car();
            if c.typ() != INTSXP {
                return self.malformed("its code is not an integer vector".to_owned());
            }
            (std::slice::from_raw_parts(c.std_data() as *const i32, c.std_len() as usize).to_vec(), bc.cdr())
        };
        // SAFETY: as above: the byte code's constants, live while it is.
        let checker = unsafe { check::Checker::new(consts, code.len()) };
        let dec = match decode(&code, Some(&checker)) {
            Ok(d) => d,
            Err(Undecoded::Operand(what)) => return self.malformed(what),
            Err(Undecoded::At(at)) => {
                let what = match code.get(at) {
                    Some(&op) if robigo_rtbuiltins::bytecode::argc(op).is_none() => {
                        format!("an unknown instruction code {op} at position {at}")
                    }
                    _ => format!("an instruction cut short at position {at}"),
                };
                return self.malformed(what);
            }
        };
        // SAFETY: as above.
        unsafe { self.translate_ins(&dec, consts, dst)? };
        // (byte code GNU R ran, past the IR's 16-bit operands: not
        // translated, which says so when it runs)
        if let Some(what) = self.too_large.take() {
            self.bc_untranslated = Some(format!("byte code of {what}"));
            return Err(Need::Fail);
        }
        Ok(())
    }

    /// Translate the instructions `dec` (a code's, or an argument's slice
    /// of one ending in a RETURN) with the constants `consts`, the value
    /// into `dst`: the two passes.
    ///
    /// # Safety
    /// `consts` are the live byte code's constants.
    unsafe fn translate_ins(&mut self, dec: &[BcIns], consts: Sexp, dst: Reg) -> Result<(), Need> {
        let ix = PosIndex::of(dec);
        // SAFETY: the caller's contract.
        let reach = unsafe { reachable(dec, &ix, consts)? };
        debug_assert_eq!(dst, R_FIRST);
        // (a check's first pass is a check's too)
        let cenv =
            if self.bc.as_ref().is_some_and(|c| c.is_check()) { Cenv::for_check() } else { Cenv::for_translation() };
        let mut p = Comp::new(self.cx, self.st, Profile::Bc, Some(cenv));
        // (the constants pool grows as constants are used, not sized from
        // the code's constants: `mkCode` takes any, and a code may use few
        // of a long list's)
        let r = p.alloc();
        // SAFETY: the caller's contract.
        let plan = match unsafe {
            if reach.has_dead {
                p.pass::<true>(dec, &reach, consts, ix, None, r)
            } else {
                p.pass::<false>(dec, &reach, consts, ix, None, r)
            }
        } {
            Ok(t) => t.plan(),
            Err(e) => {
                self.bc_untranslated = p.bc_untranslated.take();
                return Err(e);
            }
        };
        // SAFETY: as above.
        unsafe { self.pass::<false>(dec, &reach, consts, PosIndex::default(), Some(plan), dst) }.map(drop)
    }

    /// The code of instructions `from..to` of `t`'s code (an argument's,
    /// which leaves its value), a code object for `arg`, kept on it as a
    /// call's argument code is ([`crate::code::cache_on`]: what
    /// [`crate::bcassign`]'s evaluation of the argument runs). A code with
    /// a RETURN that ends this code (its own or a part's inside it,
    /// [`Comp::part_returns`]) is returned instead, for the step to hold
    /// (`S_PARTS`): another compile of the same expression (a promise's,
    /// whose RETURN is RETURNJMP) would replace it on the expression. A
    /// RETURN counts whether or not it is reachable, as V2 counts each
    /// `return` it compiles (`{ repeat stop(); return(1) }`).
    ///
    /// # Safety
    /// `t`'s constants are live; `arg` is a live call.
    unsafe fn slice_code(&mut self, t: &Tr, from: usize, to: usize, arg: Sexp) -> Result<Option<Sexp>, Need> {
        if from >= to || to >= t.code.len() {
            return Err(mismatch());
        }
        let mut dec = t.code[from..to].to_vec();
        // (the slice's RETURNs: each a part's, the end of code this is part
        // of, reachable or not; nested parts' included)
        let returns = dec.iter().filter(|c| c.op == RETURN).count() as u32;
        // the value left: the code's, at the position after it
        dec.push(BcIns { at: t.code[to].at, op: RETURN, a: [0; 4] });
        let cenv = self.bc.take().expect("robigo: byte code outside the Bc profile");
        let mut sub = Comp::new(self.cx, self.st, Profile::Bc, Some(cenv));
        // (a RETURN before the slice's own: the end of the code the slice
        // is part of)
        sub.part = true;
        sub.check_parts = self.check_parts.as_ref().map(|_| Vec::new());
        let r = sub.alloc();
        // SAFETY: the caller's contract.
        let res = unsafe { sub.translate_ins(&dec, t.consts, r) };
        let res = res.and_then(|()| {
            if let Some(what) = sub.too_large.take() {
                sub.bc_untranslated = Some(format!("byte code of {what}"));
                return Err(Need::Fail);
            }
            let mut i = Ins::new(Op::Ret);
            i.b = r;
            sub.emit(i);
            Ok(sub.finish())
        });
        self.bc = sub.bc.take();
        debug_assert!(sub.part_returns <= returns, "robigo: a part RETURN outside its slice");
        self.part_returns += returns;
        if res.is_err() && sub.bc_untranslated.is_some() {
            self.bc_untranslated = sub.bc_untranslated.take();
        }
        let b = res?;
        // (an argument's code the verifier refuses: malformed byte code,
        // never a panic: #976)
        let v = match sub.verify(b) {
            Ok(v) => v,
            Err(m) => {
                self.bc_untranslated = Some(format!("an argument's translation fails the verifier ({})", m.why));
                return Err(Need::Malformed);
            }
        };
        // SAFETY: as above.
        unsafe {
            if returns > 0 {
                // (the step's own: neither on the expression nor in the
                // translation cache, whose plans hold no code; a check's
                // parts inside it are checked)
                let built = sub.build_verified(v, arg, None)?;
                if let (Some(parts), Some(inner)) = (self.check_parts.as_mut(), sub.check_parts.as_mut()) {
                    parts.append(inner);
                }
                self.arg_codes.push(built);
                self.arg_codes.append(&mut sub.arg_codes);
                return Ok(Some(built));
            }
            if let Some(parts) = self.check_parts.as_mut() {
                // (a check's: beside the expression, which keeps V2's)
                let built = sub.build_verified(v, arg, None)?;
                parts.push((arg, built));
                parts.append(sub.check_parts.as_mut().expect("robigo: a check's part"));
                self.arg_codes.push(built);
                self.arg_codes.append(&mut sub.arg_codes);
                return Ok(None);
            }
            // (the translation cache's writer keeps it with the translation)
            crate::tcache::writer_arg(self.cx, arg, v.built());
            let built = sub.build_verified(v, arg, None)?;
            crate::code::cache_on(arg, built);
            self.arg_codes.push(built);
            self.arg_codes.append(&mut sub.arg_codes);
        }
        Ok(None)
    }

    /// One pass over the reachable instructions, in order: pass 1 (no
    /// `plan`) learns where operands begin, pass 2 emits the code. `WALK`:
    /// pass 1 of code with dead instructions, which may walk them
    /// ([`Tr::walk`]); the rest skip that bookkeeping.
    ///
    /// # Safety
    /// `consts` are the live byte code's constants.
    // (its own function, as the hot loop of every translation: inlined
    // into [`Comp::translate_ins`] it costs the rdb-nocache start ~1%)
    #[inline(never)]
    unsafe fn pass<const WALK: bool>(
        &mut self,
        dec: &[BcIns],
        reach: &Reach,
        consts: Sexp,
        ix: PosIndex,
        mut plan: Option<Plan>,
        dst: Reg,
    ) -> Result<Tr, Need> {
        let pass2 = plan.is_some();
        // (only pass 1 walks)
        debug_assert!(!(WALK && pass2), "robigo: a walking pass 2");
        // (pass 2's index is pass 1's, carried by the plan)
        let ix = match plan.as_mut() {
            Some(p) => std::mem::take(&mut p.ix),
            None => ix,
        };
        // (by instruction index; one past the last for what an `open`
        // start, the code's end, can key)
        let n = dec.len();
        let mut t = Tr {
            code: dec.to_vec(),
            consts,
            ix,
            at: (0..=n).map(|_| At::default()).collect(),
            patches: Vec::new(),
            returns: Vec::new(),
            guards: Vec::new(),
            stack: Vec::new(),
            cur: 0,
            pending: None,
            plan,
            // (pass 1's, which its plan carries: pass 2 checks against
            // that and keeps none)
            depth: if pass2 { Vec::new() } else { vec![None; dec.len()] },
            subsets: Vec::new(),
            open: vec![0],
            assigning: Vec::new(),
            skip_to: None,
            link: reach.has_link,
            walk: None,
            walked: Vec::new(),
            loop_ends: Vec::new(),
            eindex: None,
        };
        // the instructions a jump reaches backwards (a loop's head, a for
        // body): reached first by falling in, their stack is kept as their
        // label, so the back-edge's `meet` checks the stack it brings
        // against the one the instruction was translated with, as it does
        // for a forward jump (#976: a mutated STEPFOR jumping elsewhere ran
        // the loop's step on another stack)
        // ([`reachable`] found them, as it walked the reached jumps: in
        // ascending order, with a cursor the walk below advances)
        let (live, back) = (&reach.live, &reach.back);
        // (empty, allocating nothing, in code without a `for` loop)
        let vis_all = if reach.has_for { vis_all_at(&t.code) } else { Vec::new() };
        // (set at each instruction in code with a loop; false throughout
        // otherwise, whatever a pass that failed before left)
        self.vis_all = false;
        // the first target not yet passed (usize::MAX: none left), so an
        // instruction that is not one costs a compare
        let mut back_at = 0;
        let mut next_back = back.first().copied().unwrap_or(usize::MAX);
        // `dst` is the code's value (the first register)
        self.free_to(dst);
        let mut fell = true;
        for k in 0..t.code.len() {
            // (dead code pass 1 walks: [`Tr::walk`], what it reaches)
            let walking = WALK
                && match t.walk {
                    Some((from, end)) if k <= end => k > from,
                    Some(_) => {
                        t.walk = None;
                        false
                    }
                    None => false,
                };
            if !live[k] && !(walking && t.walked[k]) {
                fell = false;
                continue;
            }
            // (a complex assignment translated whole)
            if let Some(end) = t.skip_to {
                if k <= end {
                    continue;
                }
                t.skip_to = None;
            }
            let i = t.code[k];
            t.cur = k;
            // a base guard's label that its inline code never falls into
            // (it ends in a jump: `sqrt(break)`, whose GOTO cmp.R's
            // cmpPrim1 emits in the loop's context, before SQRT): only the
            // failed guard's path reaches it, the guard's stack with the
            // value its `eval` pushes. bcEval runs such code; so does the
            // translation.
            // R: eval.c:bcEval (BASEGUARD), cmp.R:tryInline
            // (no guard waits in most code: one test)
            if !fell
                && !t.guards.is_empty()
                && t.at[k].label.is_none()
                && let Some(g) = t.guards.iter().find(|g| g.0 == i.at)
            {
                let ((st, next, open), starts) = (g.4.clone(), g.3.clone());
                t.stack = st;
                self.next = next;
                t.open = open;
                t.pending = None;
                let r = self.alloc();
                t.stack.push(Item { what: What::Val(r), starts });
                // (BASEGUARD carries the value here: [`jump_of`])
                carry_open(&mut t.open, t.stack.len(), k);
                fell = true;
            }
            // a label: the stack a jump left there, met by control falling in
            match (t.at[k].label.clone(), fell) {
                // a path falling in with values the label's state lacks: a
                // non-tail numeric switch's empty alternative, whose stop()
                // call cmp.R lets fall into the default. Should `stop`
                // return (a redefinition), bcEval goes on with that value
                // left on its stack, a later operation's operand: that path
                // raises "not implemented yet" instead (AGENTS rule 6);
                // the jumps to the label go on as the code says
                (Some((st, next, open)), true)
                    if st.len() < t.stack.len()
                        && next <= self.next
                        && t.stack[st.len()..].iter().all(|e| matches!(e.what, What::Val(_))) =>
                {
                    let nil = self.nil();
                    self.unimplemented(
                        nil,
                        "a stack left unbalanced where the byte code joins (a 'switch' whose stop() returned)",
                    )?;
                    t.stack = st;
                    self.next = next;
                    t.open = open;
                    t.pending = None;
                }
                (Some((st, next, open)), true) => {
                    // (as [`meet`]: the same stack, the fewer registers)
                    merge(&mut t.stack, &st)?;
                    self.next = self.next.min(next);
                    join_open(&mut t.open, &open);
                }
                (Some((st, next, open)), false) => {
                    t.stack = st;
                    self.next = next;
                    t.open = open;
                    t.pending = None;
                }
                (None, true)
                    if k >= next_back && {
                        while next_back < k {
                            back_at += 1;
                            next_back = back.get(back_at).copied().unwrap_or(usize::MAX);
                        }
                        next_back == k
                    } =>
                {
                    t.at[k].label = Some((t.stack.clone(), self.next, t.open.clone()));
                }
                (None, true) => {}
                // the target of a back-edge yet to come (a loop body after
                // the jump into its loop): the stack the jump before left
                // there, which that back-edge meets
                (None, false) => {
                    t.at[k].label = Some((t.stack.clone(), self.next, t.open.clone()));
                }
            }
            // a loop's head the walk goes through: its end, dead code a
            // `break` would reach (reached from the head alone when no
            // `break`, loop context or `while` test labels it:
            // [`loop_ends`]), has the head's stack. What the walk's last
            // instruction before the end left is not that stack when it is
            // a `next` out of a complex assignment's value (`O[[1L]] <- for
            // (i in next) 1`: the GOTO meets the head with the region cut,
            // its own stack keeps the region's mark)
            // R: eval.c:bcEval (GOTO, INCLNKSTK), cmp.R:cmpRepeatBody
            if walking && !t.loop_ends.is_empty() {
                let ends: Vec<usize> = t.loop_ends.iter().filter(|&&(h, _)| h == k).map(|&(_, e)| e).collect();
                for e in ends {
                    if !live[e] {
                        let (st, at) = (t.stack.clone(), t.code[e].at);
                        meet(&mut t, at, st, self.next)?;
                    }
                }
            }
            match &t.plan {
                None => t.depth[k] = Some(t.stack.len()),
                Some(p) if p.depth[k] != Some(t.stack.len()) => return Err(mismatch()),
                Some(_) => {}
            }
            // base guards whose label this is: their fallbacks
            self.guard_joins(&mut t, i.at)?;
            t.at[k].ir = Some(self.pc());
            // the value registers of the operations whose operands begin here
            if let Some(cs) = t.plan.as_ref().map(|p| &p.at[k].res_at).filter(|v| !v.is_empty()).cloned() {
                for c in cs {
                    let r = self.alloc();
                    if *t.at[c].res.get_or_insert(r) != r {
                        return Err(mismatch());
                    }
                }
            }
            // (a value `RETURN` or `RETURNJMP` returns, next or through
            // GOTOs: `return(x)`'s operand is in tail position, its
            // visibility the function's, though cmp.R compiles it outside
            // the tail (make.nonTailCallContext), so a branch of
            // `return(if ...)` jumps to the RETURN; bcEval's loads set
            // R_Visible either way)
            let tail = returns_after(&t.code, k + 1);
            if reach.has_for {
                self.vis_all = vis_all[k];
            }
            // a complex assignment's getter or setter whose end instruction
            // is dead code, every path through its indices leaving the code
            // (`y[[return(5)]] <- 1`, `mm[1L, sqrt(return(i))] <- 9L`):
            // pass 1 walks on through the dead code to that end, the code a
            // RETURN would fall into were it not one (what [`reached_from`]
            // reaches from the dispatch start through the RETURNs: a jump's
            // path goes where the jump goes), as if each RETURN left its
            // operand, the value cmp.R's code after it assumes, and the end
            // records the step as it does when it is reached, each index's
            // code where cmp.R compiled it, the one with the RETURN up to
            // the end (its RETURN ends the code it is part of when the
            // plan's evaluation of the index runs it). Pass 2 translates the
            // assignment whole ([`Op::BcAssign`]), skipping the code walked.
            // A jump out of the indices cmp.R never compiles there: a
            // `break` or `next` in an index is a call (make.argContext's
            // `gotoOK` FALSE), a loop's in it jumps within it.
            // R: cmp.R:cmpIndices, cmpReturn, cmpBreak, make.argContext;
            // eval.c:bcEval (RETURN)
            let exit = walking
                && match i.op {
                    RETURN | RETURNJMP => true,
                    GOTO => {
                        let (from, end) = t.walk.ok_or_else(mismatch)?;
                        if t.ix.get(i.a[0] as usize).is_none_or(|j| j <= from || j > end + 1) {
                            return Err(mismatch());
                        }
                        false
                    }
                    _ => false,
                };
            // (a getter's or setter's dispatch start, pass 1: its end dead
            // code?)
            let begun = if WALK
                && !pass2
                && matches!(
                    i.op,
                    STARTSUBSET_N
                        | STARTSUBSET2_N
                        | STARTSUBSET
                        | STARTSUBSET2
                        | STARTSUBASSIGN_N
                        | STARTSUBASSIGN2_N
                        | STARTSUBASSIGN
                        | STARTSUBASSIGN2
                ) {
                t.assigning.last().map(|a| (t.assigning.len(), a.1.begun))
            } else {
                None
            };
            if !exit {
                // SAFETY: constants of the live byte code.
                unsafe { self.op(&mut t, i, tail)? };
            }
            fell = exit || falls_through(i.op);
            if let Some((n, b)) = begun
                && t.assigning.last().map(|a| (t.assigning.len(), a.1.begun)) == Some((n, b + 1))
            {
                let end = t.ix.get(i.a[1] as usize).ok_or_else(mismatch)?.checked_sub(1).ok_or_else(mismatch)?;
                if !live[end] {
                    // SAFETY: constants of the live byte code.
                    unsafe { self.start_walk(&mut t, k, end)? };
                }
            }
            // the code toward the next slot begins after an instruction that
            // wrote the top one (not after a pop or a jump; a RETURN walked
            // past leaves its operand: the next index's code begins after
            // it)
            if exit || !matches!(i.op, POP | BRIFNOT | SWITCH | RETURN | RETURNJMP | ENDLOOPCNTXT | GOTO | BASEGUARD) {
                let d = t.stack.len();
                if t.open.len() <= d {
                    t.open.resize(d + 1, 0);
                }
                t.open[d] = k + 1;
            }
        }
        self.vis_all = false;
        if !t.guards.is_empty() {
            return Err(mismatch());
        }
        // the end: every RETURN jumps here
        let end = self.pc();
        for &j in &t.returns {
            self.patch(j, end);
        }
        for &(at, pos) in &t.patches {
            let target = t.ix.get(pos).and_then(|k| t.at[k].ir).ok_or(Need::Fail)?;
            self.patch(at, target);
        }
        Ok(t)
    }

    /// The fallback code of the base guards whose label is `at`, before
    /// it: the inline code's value is the stack's top, and a failed guard
    /// evaluates the call as `eval` does into the same register (bcEval's
    /// `DO_BASEGUARD`).
    // (inlined into [`Comp::pass`]'s loop: rdb-nocache, as above)
    #[inline(always)]
    fn guard_joins(&mut self, t: &mut Tr, at: usize) -> Result<(), Need> {
        let mut k = 0;
        while k < t.guards.len() {
            if t.guards[k].0 != at {
                k += 1;
                continue;
            }
            let (_, g, call, starts, _, from) = t.guards.remove(k);
            let to = t.cur;
            let Some(Item { what: What::Val(r), starts: s }) = t.stack.last_mut() else { return Err(mismatch()) };
            // the value begins at the guard on both paths: the starts of the
            // inline code's (a label's in it, `sqrt(if (c) break)`'s NULL)
            // are on the guard's path, after it (cmp.R lays the inline
            // code out between the guard and its label, entered only at
            // the guard), so a consumer reserves its register once
            s.retain(|&x| !(from < x && x < to));
            union(s, &starts);
            let r = *r;
            let j = self.emit(Ins::new(Op::Jmp));
            let fallback = self.pc();
            self.patch(g, fallback);
            let mut ev = Ins::new(Op::EvalConst);
            ev.a = r;
            ev.e = self.k(call);
            self.emit(ev);
            let end = self.pc();
            self.patch(j, end);
        }
        Ok(())
    }

    /// Push a new value register.
    fn push(&mut self, t: &mut Tr) -> Reg {
        let starts = starts_new(t);
        let r = self.alloc();
        t.stack.push(Item { what: What::Val(r), starts });
        r
    }

    /// Pop a value register (it and those above are free).
    fn pop(&mut self, t: &mut Tr) -> Result<Reg, Need> {
        match t.stack.pop() {
            Some(Item { what: What::Val(r), .. }) => {
                self.free_to(r);
                Ok(r)
            }
            _ => Err(Need::Fail),
        }
    }

    /// The top value register.
    fn top(&self, t: &Tr) -> Result<Reg, Need> {
        match t.stack.last() {
            Some(Item { what: What::Val(r), .. }) => Ok(*r),
            _ => Err(Need::Fail),
        }
    }

    /// The innermost call frame.
    fn frame<'t>(&self, t: &'t mut Tr) -> Result<&'t mut Frame, Need> {
        t.stack
            .iter_mut()
            .rev()
            .find_map(|i| match &mut i.what {
                What::Frame(f) => Some(f),
                _ => None,
            })
            .ok_or(Need::Fail)
    }

    /// Whether the entry `j` below the top is a complex assignment's value.
    fn top_slot(&self, t: &Tr, j: usize) -> bool {
        t.stack.len() > j && matches!(t.stack[t.stack.len() - 1 - j].what, What::Slot)
    }

    /// Push a complex assignment's value (no register).
    fn push_slot(&mut self, t: &mut Tr) {
        let starts = starts_new(t);
        t.stack.push(Item { what: What::Slot, starts });
    }

    /// A complex assignment's `STARTSUBSET` or `STARTSUBASSIGN` frame.
    fn push_dispatch(&mut self, t: &mut Tr, sub2: bool, call: Sexp) {
        let starts = starts_new(t);
        let fun = Fun::AssignDispatch { sub2, call };
        let f = Frame { fun, dst: self.next, base: self.next, args: Vec::new(), fun_code: None };
        t.stack.push(Item { what: What::Frame(f), starts });
    }

    /// The code of the `n` values on top of the stack (indices), in order:
    /// each from where its code began to where the next one's did (the
    /// last's to the instruction being translated).
    fn index_codes(&self, t: &Tr, n: usize) -> Result<Vec<StepArg>, Need> {
        let len = t.stack.len();
        if len < n {
            return Err(Need::Fail);
        }
        let at = |d: usize| t.open.get(d).copied().ok_or(Need::Fail);
        (0..n)
            .map(|j| {
                let from = at(len - n + j)?;
                let to = if j + 1 < n { at(len - n + j + 1)? } else { t.cur };
                Ok(StepArg::Code(from, to))
            })
            .collect()
    }

    /// The plan of the complex assignment `a` (what
    /// [`Comp::bc_assign_plan`] makes from source): its steps as their
    /// opcodes say: an argument's inline code (`StepArg::Code`) translated
    /// now, a code object kept on its expression or, with a RETURN, by the
    /// step ([`Comp::slice_code`]); a
    /// promise's code (`StepArg::Prom`, `MAKEPROM`'s) kept untranslated in
    /// the plan (`S_CODES`), translated at its first force
    /// (`compile::bytecode_code`).
    ///
    /// # Safety
    /// `t`'s constants are live.
    // R: cmp.R:cmpComplexAssign, cmpGetterCall, cmpSetterCall
    unsafe fn assign_plan(&mut self, t: &Tr, a: &Assign) -> Result<Sexp, Need> {
        let cx = self.cx;
        // SAFETY: the caller's contract; every object made here is reached
        // from the plan, which the code's pool keeps, and nothing collects.
        unsafe {
            let mut g = Vec::with_capacity(a.getters.len());
            for s in &a.getters {
                g.push(self.step(t, s, false)?);
            }
            let mut st = Vec::with_capacity(a.setters.len());
            for s in &a.setters {
                st.push(self.step(t, s, true)?);
            }
            let getters = cx.alloc_vector_raw(VECSXP, g.len())?;
            for (j, &x) in g.iter().enumerate() {
                getters.set_elt(j, x);
            }
            let setters = cx.alloc_vector_raw(VECSXP, st.len())?;
            for (j, &x) in st.iter().enumerate() {
                setters.set_elt(j, x);
            }
            let plan = cx.alloc_vector_raw(VECSXP, ba::PLAN_LEN)?;
            plan.set_elt(ba::P_SYM, a.sym);
            plan.set_elt(ba::P_GETTERS, getters);
            plan.set_elt(ba::P_SETTERS, setters);
            Ok(plan)
        }
    }

    /// A plan's step ([`ba::make_step`]): the expression `error()` reports
    /// the one bcEval is at (a setter call's inflated into its assignment,
    /// `R_getBCInterpreterExpression`'s).
    ///
    /// # Safety
    /// As for [`Comp::assign_plan`].
    unsafe fn step(&mut self, t: &Tr, s: &Step, setter: bool) -> Result<Sexp, Need> {
        let cx = self.cx;
        // SAFETY: the caller's contract: live constants.
        unsafe {
            // the arguments after the object, in order (a setter's `value`
            // after them)
            let first = s.call.cdr();
            if first.typ() != LISTSXP {
                return Err(Need::Fail);
            }
            let mut cell = first.cdr();
            // (the promises' codes by argument: the step's, as `Call`'s;
            // the index codes it holds likewise)
            let nil = self.nil();
            let mut codes = Vec::new();
            let mut parts = Vec::new();
            for arg in &s.args {
                if cell.typ() != LISTSXP {
                    return Err(Need::Fail);
                }
                let e = cell.car();
                codes.push(nil);
                parts.push(nil);
                match *arg {
                    StepArg::Code(from, to) if e.typ() == LANGSXP => {
                        if let Some(own) = self.slice_code(t, from, to, e)? {
                            // (only a subset or subassignment's default
                            // arguments run a step's own code)
                            if !SUB_KINDS.contains(&s.kind) {
                                self.bc_untranslated = Some(
                                    "a RETURN in a getter's or setter's argument code that is not an index".to_owned(),
                                );
                                return Err(Need::Fail);
                            }
                            *parts.last_mut().unwrap() = own;
                        }
                    }
                    // (translated at its first force, as a call's)
                    StepArg::Prom(code) if code.typ() == BCODESXP => *codes.last_mut().unwrap() = code,
                    _ => {}
                }
                cell = cell.cdr();
            }
            let codes = self.codes_vector(&codes)?;
            let parts = self.codes_vector(&parts)?;
            if let Some((from, to)) = s.fun_code
                && s.what.typ() == LANGSXP
                && self.slice_code(t, from, to, s.what)?.is_some()
            {
                // (a `pkg::f` head, the only one cmp.R takes, has no RETURN)
                self.bc_untranslated = Some("a RETURN in a getter's or setter's function code".to_owned());
                return Err(Need::Fail);
            }
            let Some(cexpr) = t.expr_at(cx, t.code[s.at].at) else {
                self.bc_untranslated = Some("byte code without its expressions index".to_owned());
                return Err(Need::Fail);
            };
            let fin = setter && s.call.car().typ() == SYMSXP;
            let report = if fin { ba::inflate_assignment_call(cx, cexpr)? } else { cexpr };
            ba::make_step(cx, s.kind, s.call, s.what, s.vexpr, report, fin, codes, parts)
        }
    }

    /// The `n` values on top of the stack, popped: the first one's
    /// register (they are consecutive: a window) and starts.
    fn pop_window(&mut self, t: &mut Tr, n: usize) -> Result<(Reg, Starts), Need> {
        let mut x: Option<Reg> = None;
        let mut starts = Vec::new();
        for _ in 0..n {
            match t.stack.pop() {
                Some(Item { what: What::Val(r), starts: s }) => {
                    if x.is_some_and(|above| r + 1 != above) {
                        return Err(mismatch());
                    }
                    x = Some(r);
                    starts = s;
                }
                _ => return Err(Need::Fail),
            }
        }
        Ok((x.ok_or(Need::Fail)?, starts))
    }

    /// The value register of the instruction being translated, whose
    /// first operand (in `x`) begins at `starts`: pass 2's reservation,
    /// below the operands; pass 1 notes the starts and gives `x`
    /// (registers do not matter there).
    fn reserve(&mut self, t: &mut Tr, x: Reg, starts: &Starts) -> Result<Reg, Need> {
        match &t.plan {
            None => {
                t.at[t.cur].cons = Some(starts.clone());
                Ok(x)
            }
            Some(_) => match t.at[t.cur].res {
                Some(r) if r < x => Ok(r),
                _ => Err(mismatch()),
            },
        }
    }

    /// Push the value in `dst`, the top register.
    fn push_at(&mut self, t: &mut Tr, dst: Reg, starts: Starts) {
        self.next = dst + 1;
        t.stack.push(Item { what: What::Val(dst), starts });
    }

    /// The `n` operands on top of the stack, popped for the instruction
    /// being translated, whose value then is the top: the register it goes
    /// to ([`Comp::reserve`]) and the operands' window.
    fn consume(&mut self, t: &mut Tr, n: usize) -> Result<(Reg, Reg), Need> {
        let (x, starts) = self.pop_window(t, n)?;
        let dst = self.reserve(t, x, &starts)?;
        self.push_at(t, dst, starts);
        Ok((dst, x))
    }

    /// The IR jump `ins` of the instruction being translated (`op`) to code
    /// position `to`, patched at the end; the stack there is this one
    /// ([`meet_jump`]).
    fn jump(&mut self, t: &mut Tr, op: u8, ins: Ins, to: usize) -> Result<(), Need> {
        let at = self.emit(ins);
        t.patches.push((at, to));
        let st = t.stack.clone();
        meet_jump(t, op, to, st, self.next)
    }

    /// A loop's flag `f` set to `on` (a `break` or `next` leaving an
    /// `INCLNKSTK` region: bcEval's stale entry on the stack), or cleared
    /// where the loop's region starts (`F_LINK`: the crosscheck's).
    fn link_flag(&mut self, f: Reg, on: bool) {
        let mut ld = Ins::new(Op::LdConst);
        ld.a = f;
        ld.e = self.k(self.cx.logical_value(on as i32).sexp());
        ld.fl |= F_LINK;
        self.emit(ld);
    }

    /// At a loop's STEPFOR or ENDLOOPCNTXT, which read the loop's state
    /// off bcEval's stack from its top: with the loop's flag `f` set, a
    /// region's entry is above it, and GNU R fails (an empty error, a C
    /// stack overflow, a segfault); that path raises "not implemented
    /// yet" (AGENTS rule 6). The `BrFalse` and the `ErrorCall` are
    /// `F_LINK` (the crosscheck's).
    // R: eval.c:bcEval (STEPFOR, ENDLOOPCNTXT: GET_FOR_LOOP_INFO,
    // POP_LOOP_LOCALS, BCNPOP_AND_END_CNTXT)
    fn link_check(&mut self, f: Reg) -> Result<(), Need> {
        let nil = self.nil();
        let mut br = Ins::new(Op::BrFalse);
        br.b = f;
        br.e = self.k(nil);
        br.fl |= F_LINK;
        let at = self.emit(br);
        self.unimplemented(nil, LINK_REGION_JUMP)?;
        let raise = self.pc() - 1;
        self.ins[raise].fl |= F_LINK;
        let on = self.pc();
        self.patch(at, on);
        Ok(())
    }

    /// The primitive named by symbol `sym` (a builtin or special of the
    /// table), its `PRIMOFFSET`.
    fn prim_of(&self, sym: Sexp) -> Option<usize> {
        // SAFETY: `sym` is a live object of the byte code's pool.
        unsafe { self.st.by_sym.get(sym) }
    }

    /// Translate one instruction.
    ///
    /// # Safety
    /// `t`'s constants are live.
    unsafe fn op(&mut self, t: &mut Tr, i: BcIns, tail: bool) -> Result<(), Need> {
        let consts = t.consts;
        // SAFETY: the caller's contract: a VECSXP's element.
        let k = |x: i32| unsafe { *(consts.std_data() as *const Sexp).add(x as usize) };
        let planning = t.plan.is_none();
        match i.op {
            // a RETURN of an argument's code that cmp.R compiles inline (a
            // subassignment's index, [`Comp::part`]) ends the code it is
            // part of (`g` 1), whatever runs that code (bcEval's RETURN
            // returns from the bcEval of the code: a function's body, a
            // top-level loop's, byte code `eval` or a promise runs, or a
            // body's run bare): at the record its [`Op::BcAssignTop`] runs
            // the plan in (for a loop, R_compileAndExecute's bcEval is over
            // and the loop's value NULL)
            // R: eval.c:bcEval (RETURN), R_compileAndExecute
            RETURN if self.part && t.cur + 1 < t.code.len() => {
                let r = self.pop(t)?;
                let mut ret = Ins::new(Op::Return);
                ret.b = r;
                ret.g = 1;
                self.part_returns += 1;
                self.emit(ret);
            }
            RETURN => {
                let r = self.top(t)?;
                if r != R_FIRST {
                    let mut m = Ins::new(Op::Move);
                    m.a = R_FIRST;
                    m.b = r;
                    self.emit(m);
                }
                // the last instruction falls into the end's Ret
                if t.code.last().is_some_and(|l| l.at != i.at) {
                    let j = self.emit(Ins::new(Op::Jmp));
                    t.returns.push(j);
                }
                self.pop(t)?;
            }
            GOTO => {
                // a back-edge: a safepoint and bcEval's poll; a forward
                // jump plain, as the from-source code's (bcEval's GOTO
                // counts toward its poll either way)
                let to = i.a[0] as usize;
                // a `break` or `next` in a complex assignment's value, in a
                // loop that is an argument's code (cmp.R's INCLNKSTK before
                // the value, its loop context `gotoOK`): bcEval's GOTO
                // jumps, the regions' entries left on its stack, which
                // nothing reads but the loop's own step or end
                // (STEPFOR, ENDLOOPCNTXT), where GNU R fails; left by
                // `return` or an error, the loop has its value. So the
                // jump is a jump, the stack at the label the one the
                // regions began on, and it sets the loop's flag, which
                // the step and the end check ([`Comp::link_check`])
                // R: cmp.R:cmpComplexAssign, cmpBreak, cmpNext; eval.c:bcEval (GOTO)
                let left = if t.link { link_regions_left(&t.code, t.cur) } else { 0 };
                if left > 0 {
                    let cut = (t.stack.iter().enumerate().rev())
                        .filter(|(_, e)| matches!(e.what, What::Mark))
                        .nth(left - 1)
                        .map(|(k, _)| k)
                        .ok_or(Need::Fail)?;
                    let st = t.stack[..cut].to_vec();
                    if let Some(Some(f)) = st.iter().rev().find_map(|e| match e.what {
                        What::LoopCtx { flag, .. } => Some(flag),
                        _ => None,
                    }) {
                        self.link_flag(f, true);
                    } else if !unflagged_link_jump_safe(&t.code, &t.ix, to, i.at) {
                        // Jumping out of an `INCLNKSTK` region without a flagged
                        // `LoopCtx` to a path that can reach `STEPFOR`/`ENDFOR`
                        // or leave the loop exposes the leftover link sentinel to
                        // GNU R's stack-consuming ops; refuse rather than diverge.
                        return Err(Need::Fail);
                    }
                    let at = self.emit(Ins::new(if to <= i.at { Op::BackJmp } else { Op::Jmp }));
                    t.patches.push((at, to));
                    // (no value carried: the loop's label)
                    return meet(t, to, st, self.next);
                }
                let op = if to <= i.at { Op::BackJmp } else { Op::Jmp };
                // a `break` carries no value, even right after a value
                // another construct wrote (a dispatch start's frame, an
                // index before it): `y[[{ repeat { break; return(1) }; 2 }]]`,
                // whose index's code begins at the loop
                // R: cmp.R:cmpBreak
                if to > i.at && t.open.get(t.stack.len()) == Some(&t.cur) && {
                    // SAFETY: `t`'s constants are live.
                    unsafe { self.goto_breaks(t, i.at) }
                } {
                    let at = self.emit(Ins::new(op));
                    t.patches.push((at, to));
                    let st = t.stack.clone();
                    return meet(t, to, st, self.next);
                }
                self.jump(t, GOTO, Ins::new(op), to)?;
            }
            BRIFNOT => {
                let r = self.pop(t)?;
                let mut br = Ins::new(Op::BrFalse);
                br.b = r;
                br.fl |= F_CLR_B;
                br.e = self.k(k(i.a[0]));
                self.jump(t, BRIFNOT, br, i.a[1] as usize)?;
            }
            POP => {
                let r = self.pop(t)?;
                self.clear(r);
            }
            INVISIBLE => self.set_vis(false),
            VISIBLE => self.set_vis(true),
            LDCONST => {
                let r = self.push(t);
                // SAFETY: a constant of the byte code.
                unsafe { self.const_value(k(i.a[0]), r, 0, tail.into()) };
            }
            LDNULL => {
                let r = self.push(t);
                self.ld_nil(r, tail || self.vis_all);
            }
            LDTRUE | LDFALSE => {
                let r = self.push(t);
                let v = self.cx.logical_value((i.op == LDTRUE) as i32).sexp();
                // SAFETY: an immortal constant.
                unsafe { self.const_value(v, r, 0, tail.into()) };
            }
            GETVAR | DDVAL | GETVAR_MISSOK | DDVAL_MISSOK => {
                let r = self.push(t);
                let mut g = Ins::new(match i.op {
                    DDVAL => Op::GetDdVar,
                    // (a `..n` too, as the from-source code's missing-OK
                    // read)
                    GETVAR_MISSOK | DDVAL_MISSOK => Op::GetVarMissOk,
                    _ => Op::GetVar,
                });
                g.a = r;
                g.e = self.k(k(i.a[0]));
                if tail || self.vis_all {
                    g.fl |= F_VIS;
                }
                self.emit(g);
            }
            SETVAR | SETVAR2 => {
                let r = self.top(t)?;
                let sym = k(i.a[0]);
                let mut s = Ins::new(if i.op == SETVAR2 { Op::SetVar2 } else { Op::SetVar });
                s.a = r;
                s.e = self.k(sym);
                if i.op == SETVAR && !self.locals.contains(&sym) {
                    self.locals.push(sym);
                }
                self.emit(s);
            }
            GETFUN => {
                let sym = k(i.a[0]);
                let starts = starts_new(t);
                let dst = self.alloc();
                let r = self.alloc();
                let mut g = Ins::new(Op::GetFun);
                g.a = r;
                g.e = self.k(sym);
                let get = self.emit(g);
                let fun = Fun::Found { get: Some(get), sym: Some(sym) };
                let f = Frame { fun, dst, base: r, args: Vec::new(), fun_code: None };
                t.stack.push(Item { what: What::Frame(f), starts });
            }
            GETBUILTIN | GETINTLBUILTIN => {
                let sym = k(i.a[0]);
                let prim = if i.op == GETINTLBUILTIN {
                    // SAFETY: a live symbol: its INTERNAL.
                    unsafe { robigo_rtcore::Ref::from_sexp(sym, self.cx) }.as_sym().map(|s| self.cx.internal(s).sexp())
                } else {
                    // getPrimitive: the symbol's value, which for a name base
                    // binds to a primitive of another name is that one's
                    // (`as.numeric`, base's `as.double`: robigo-rt's table
                    // has a row of the name too)
                    // SAFETY: a live symbol.
                    let alias = unsafe { crate::cenv::alias_of(self.cx, sym) }
                        .and_then(|t| self.st.defs.iter().position(|d| d.name == t && !d.internal()));
                    alias.or_else(|| self.prim_of(sym)).map(|off| self.st.objs[off].bind(self.cx).sexp())
                };
                // SAFETY: a live primitive.
                let Some(prim) = prim.filter(|p| unsafe { p.typ() } == BUILTINSXP) else {
                    return self.untranslated(i, "byte code calling a builtin robigo-rt lacks");
                };
                // SAFETY: `prim` is a live primitive of this isolate.
                if i.op == GETBUILTIN {
                    // R: eval.c:7952 (GETBUILTIN traces before argument evaluation;
                    // when immediately guarded by BASEGUARD for this same symbol,
                    // mark that guard so mid-activation `.primTrace()` toggles are
                    // also observed live. Check `c == 0` and `car == sym` so an
                    // unguarded inner GETBUILTIN such as `c(n %% 6)` or
                    // `seq_len(n %% 6)` does not mistakenly attach to an enclosing
                    // call's BASEGUARD.)
                    if let Some(bg) = self.ins.last_mut().filter(|ins| {
                        ins.op == Op::BaseGuard
                            && ins.c == 0
                            && self
                                .consts
                                .get((ins.e as usize).wrapping_sub(crate::code::FIRST_CONST))
                                // SAFETY: constants in `self.consts` are live SEXPs.
                                .is_some_and(|&c| unsafe { c.typ() == LANGSXP && c.car() == sym })
                    }) {
                        bg.c = 1;
                    } else {
                        // Unguarded GETBUILTIN (e.g. languageFuns or optimize = 3):
                        // always emit a live pre-argument trace check (fast no-op
                        // when no function is traced).
                        self.emit_prim_trace(sym, prim);
                    }
                }
                let starts = starts_new(t);
                let dst = self.alloc();
                let fun = Fun::Builtin { prim, internal: i.op == GETINTLBUILTIN };
                let f = Frame { fun, dst, base: self.next, args: Vec::new(), fun_code: None };
                t.stack.push(Item { what: What::Frame(f), starts });
            }
            MAKEPROM | PUSHCONSTARG | PUSHNULLARG | PUSHTRUEARG | PUSHFALSEARG | DOMISSING | DODOTS => {
                let fun = self.frame(t)?.fun;
                let missing = self.cx.missing_arg().sexp();
                let constant = match i.op {
                    PUSHCONSTARG => Some(k(i.a[0])),
                    PUSHNULLARG => Some(self.nil()),
                    PUSHTRUEARG | PUSHFALSEARG => Some(self.cx.logical_value((i.op == PUSHTRUEARG) as i32).sexp()),
                    // the default method's empty argument (cmpBuiltinArgs'
                    // missingOK): R_MissingArg
                    DOMISSING if matches!(fun, Fun::Dispatch { .. }) => Some(missing),
                    _ => None,
                };
                let kind = match (i.op, constant) {
                    (_, Some(v)) if fun.window() => {
                        // a window: the constant loaded into its register
                        let r = self.alloc();
                        let f = self.frame(t)?;
                        if r != f.base + f.args.len() as Reg {
                            return Err(mismatch());
                        }
                        if v == missing {
                            let mut l = Ins::new(Op::LdConst);
                            l.a = r;
                            l.e = self.k(v);
                            self.emit(l);
                        } else {
                            // SAFETY: a constant of the byte code.
                            unsafe { self.const_value(v, r, 0, Tail::No) };
                        }
                        PKind::Val
                    }
                    (MAKEPROM, _) => PKind::Prom(k(i.a[0])),
                    (DOMISSING, _) => PKind::Missing,
                    (DODOTS, _) => PKind::Dots,
                    _ => PKind::Const,
                };
                self.frame(t)?.args.push(PArg { kind, tag: None, code: None });
            }
            PUSHARG => {
                // the value stays in its register: the builtin's window (a
                // complex assignment's default method's: its code noted)
                let from = t.open.get(t.stack.len().wrapping_sub(1)).copied().unwrap_or(0);
                let Some(Item { what: What::Val(r), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let cur = t.cur;
                let f = self.frame(t)?;
                if f.fun.window() && r != f.base + f.args.len() as Reg {
                    return Err(mismatch());
                }
                let code = matches!(f.fun, Fun::AssignDispatch { .. }).then_some((from, cur));
                f.args.push(PArg { kind: PKind::Val, tag: None, code });
                if !f.fun.window() {
                    self.free_to(r);
                }
            }
            SETTAG => {
                let tag = k(i.a[0]);
                let f = self.frame(t)?;
                match f.args.last_mut() {
                    Some(a) => a.tag = Some(tag),
                    None => return Err(Need::Fail),
                }
            }
            CALL => {
                let call = k(i.a[0]);
                let Some(Item { what: What::Frame(f), starts }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::Found { get, .. } = f.fun else { return Err(Need::Fail) };
                // SAFETY: a constant call of the byte code.
                unsafe { self.call_found(&f, get, call, planning)? };
                self.push_at(t, f.dst, starts);
            }
            CALLBUILTIN => {
                let call = k(i.a[0]);
                let Some(Item { what: What::Frame(f), starts }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::Builtin { prim, internal } = f.fun else { return Err(Need::Fail) };
                // SAFETY: a live constant.
                if !unsafe { check::proper_call(call) } {
                    // cmpBuiltin's `e` of `.Internal(list(f, ...))` is the
                    // list (cmpDotInternalCall), and bcEval hands the
                    // builtin that list as its call; robigo-rt's builtins
                    // take a call. The instruction raises; the rest of the
                    // code runs as GNU R's
                    self.unimplemented(call, "CALLBUILTIN of a constant that is not a call")?;
                    self.push_at(t, f.dst, starts);
                    return Ok(());
                }
                // SAFETY: as above.
                unsafe { self.call_builtin(&f, prim, internal, call)? };
                // the expression bcEval is at, for error() and warning():
                // the expressions index's (a `.Internal` wrapper's call)
                // SAFETY: the code's live constants.
                if let Some(e) = unsafe { t.expr_at(self.cx, i.at) }
                    && e != call
                {
                    let ke = self.k(e);
                    if internal {
                        self.set_internal_site(ke);
                    } else {
                        let at = self.ins.len() - 1;
                        self.ins[at].g = ke;
                    }
                }
                self.push_at(t, f.dst, starts);
            }
            CALLSPECIAL => {
                let call = k(i.a[0]);
                let r = self.push(t);
                // SAFETY: as above: a call whose function is a symbol.
                let off = unsafe { self.prim_of(call.car()) };
                // (a special of the registry, `rep`, is a function over its
                // call too)
                // SAFETY: a live primitive.
                let special = |o: usize| unsafe { self.st.objs[o].bind(self.cx).sexp().typ() } == SPECIALSXP;
                match off.map(|o| (o, self.st.defs[o].kind)) {
                    // pass 1 wants the stack only (a special's code caches
                    // its arguments' code on them)
                    Some((o, _)) if planning && special(o) => {}
                    // a language special: what its PRIMFUN does, compiled
                    // (except `quote`, so CALLSPECIAL keeps live RTRACE(quote))
                    // SAFETY: as above.
                    Some((_, Kind::Special(s))) if s != crate::prims::Special::Quote => unsafe {
                        self.special(s, call, call.cdr(), r, 0, tail.into())?
                    },
                    // getPrimitive(symbol, SPECIALSXP) on the call
                    Some((o, _)) if special(o) => {
                        let prim = self.st.objs[o].bind(self.cx).sexp();
                        let mut s = Ins::new(Op::SpecialFn);
                        s.a = r;
                        s.e = self.k(call);
                        s.c = self.k(prim);
                        s.fl |= F_DEPTH;
                        self.emit(s);
                    }
                    _ => return self.untranslated(i, "byte code calling a special robigo-rt lacks"),
                }
            }
            MAKECLOSURE => {
                let fb = k(i.a[0]);
                let nil = self.nil();
                // check.rs's K::Closure refused anything else before this
                // reads the operand: kept, so the two cannot disagree
                // SAFETY: a live constant; its type is tested first.
                let short = unsafe { fb.typ() != VECSXP || fb.std_len() < 2 };
                debug_assert!(!short, "MAKECLOSURE's constant passed check.rs's K::Closure");
                if short {
                    return self
                        .malformed(format!("MAKECLOSURE's constant {} is not a closure's formals and body", i.a[0]));
                }
                // SAFETY: MAKECLOSURE's constant: list(formals, body, srcref?),
                // a list of at least two, tested above
                let (formals, body, srcref) = unsafe {
                    let p = fb.std_data() as *const Sexp;
                    // R: eval.c:bcEval MAKECLOSURE: "if (LENGTH(fb) > 2)", any
                    // non-NULL third element becomes the closure's "srcref"
                    // attribute, the object itself (setAttrib does not check it)
                    (*p, *p.add(1), if fb.std_len() > 2 { *p.add(2) } else { nil })
                };
                let r = self.push(t);
                // SAFETY: a live constant.
                if !unsafe { check::proper_pairlist(formals) } {
                    // GNU R's MAKECLOSURE makes a closure of any formals
                    // (mkCLOSXP checks only the body: cmp.R compiles
                    // `function`(x, body) so); robigo-rt's closures take a
                    // pairlist. The instruction raises; the rest of the code
                    // runs as GNU R's
                    return self.unimplemented(fb, "MAKECLOSURE of formals that are not a pairlist");
                }
                let mut m = Ins::new(Op::MkClosure);
                m.a = r;
                m.e = self.k(formals);
                m.f = self.k(body);
                if srcref != nil {
                    m.b = self.k(srcref);
                }
                if tail || self.vis_all {
                    m.fl |= F_VIS;
                }
                self.emit(m);
            }
            ADD | SUB | MUL | DIV | EXPT | EQ | NE | LT | LE | GE | GT | AND | OR => {
                let call = k(i.a[0]);
                let (kind, code, name): (Op, u8, &[u8]) = match i.op {
                    ADD => (Op::Arith, 1, b"+"),
                    SUB => (Op::Arith, 2, b"-"),
                    MUL => (Op::Arith, 3, b"*"),
                    DIV => (Op::Arith, 4, b"/"),
                    EXPT => (Op::Arith, 5, b"^"),
                    EQ => (Op::Relop, 1, b"=="),
                    NE => (Op::Relop, 2, b"!="),
                    LT => (Op::Relop, 3, b"<"),
                    LE => (Op::Relop, 4, b"<="),
                    GE => (Op::Relop, 5, b">="),
                    GT => (Op::Relop, 6, b">"),
                    AND => (Op::Logic, 1, b"&"),
                    _ => (Op::Logic, 2, b"|"),
                };
                let (dst, x) = self.consume(t, 2)?;
                self.inline_op(kind, code, name, call, dst, x, true, tail)?;
            }
            UMINUS | UPLUS | NOT => {
                let call = k(i.a[0]);
                let (dst, x) = self.consume(t, 1)?;
                match i.op {
                    NOT => self.inline_op(Op::Not, 0, b"!", call, dst, x, false, tail)?,
                    UPLUS => self.inline_op(Op::Arith1, 1, b"+", call, dst, x, false, tail)?,
                    _ => self.inline_op(Op::Arith1, 2, b"-", call, dst, x, false, tail)?,
                }
            }
            SQRT | EXP => {
                // FastMath1: a number's value at once, else the builtin
                let call = k(i.a[0]);
                let name: &[u8] = if i.op == SQRT { b"sqrt" } else { b"exp" };
                let Ok(prim) = self.prim_named(name) else {
                    return self.untranslated(i, "byte code calling a builtin robigo-rt lacks");
                };
                let (dst, x) = self.consume(t, 1)?;
                let kind = if i.op == SQRT { MATH_SQRT } else { MATH_EXP };
                self.math1(call, Some(prim), dst, x, 1, kind);
            }
            ISNULL | ISLOGICAL | ISINTEGER | ISDOUBLE | ISCOMPLEX | ISCHARACTER | ISSYMBOL | ISOBJECT => {
                // DO_ISTEST, DO_ISTYPE: the builtin's test, no dispatch; the
                // call is the expression the code is at (the opcode has none)
                let name: &[u8] = match i.op {
                    ISNULL => b"is.null",
                    ISLOGICAL => b"is.logical",
                    ISINTEGER => b"is.integer",
                    ISDOUBLE => b"is.double",
                    ISCOMPLEX => b"is.complex",
                    ISCHARACTER => b"is.character",
                    ISSYMBOL => b"is.symbol",
                    _ => b"is.object",
                };
                // SAFETY: the code's live constants.
                let Some(call) = (unsafe { t.expr_at(self.cx, i.at) }) else {
                    return self.untranslated(i, "byte code without its expressions index");
                };
                let (dst, x) = self.consume(t, 1)?;
                self.builtin_on(i, name, call, dst, x, 1)?;
            }
            SEQLEN | SEQALONG | COLON => {
                // a compact sequence for plain operands, else the builtin:
                // the builtin's value either way
                let call = k(i.a[0]);
                let (name, n): (&[u8], usize) = match i.op {
                    SEQLEN => (b"seq_len", 1),
                    SEQALONG => (b"seq_along", 1),
                    _ => (b":", 2),
                };
                let (dst, x) = self.consume(t, n)?;
                self.builtin_on(i, name, call, dst, x, n as u16)?;
            }
            MATH1 => {
                // a plain double's value (the table's C function), else the
                // builtin the call names (DO_MATH1's getPrimitive(CAR(call)));
                // getMath1Fun's check that the two agree
                let call = k(i.a[0]);
                let idx = i.a[1] as usize;
                // SAFETY: a call constant: its function, a symbol.
                let fname = unsafe { robigo_rtcore::Ref::from_sexp(call.car(), self.cx) }
                    .as_sym()
                    .map(|s| s.name_bytes().to_vec());
                let table = robigo_rtbuiltins::math::BC_MATH1.get(idx).map(|e| e.0.as_bytes());
                if fname.as_deref() != table {
                    return self.untranslated(
                        i,
                        "byte code whose MATH1 does not match its call (math1 compiler/interpreter mismatch)",
                    );
                }
                // SAFETY: a call constant.
                let prim = unsafe { self.prim_of(call.car()) }
                    .map(|o| self.st.objs[o].bind(self.cx).sexp())
                    // SAFETY: a live primitive.
                    .filter(|p| unsafe { p.typ() } == BUILTINSXP);
                let Some(prim) = prim else {
                    return self.untranslated(i, "byte code calling a builtin robigo-rt lacks");
                };
                let (dst, x) = self.consume(t, 1)?;
                self.math1(call, Some(prim), dst, x, 1, idx as u16);
            }
            DOTCALL => {
                // `.Call` on the function and the arguments (DO_DOTCALL's
                // do_dotcall)
                let call = k(i.a[0]);
                let n = i.a[1] as usize + 1;
                let (dst, x) = self.consume(t, n)?;
                self.builtin_on(i, b".Call", call, dst, x, n as u16)?;
            }
            LOG | LOGBASE => {
                // R_log or logbase of numbers at once, else log's evaluated
                // form (do_log_builtin)
                let call = k(i.a[0]);
                let n = if i.op == LOG { 1 } else { 2 };
                let (dst, x) = self.consume(t, n as usize)?;
                self.math1(call, None, dst, x, n, if i.op == LOG { MATH_LOG } else { MATH_LOGBASE });
            }
            DOLLAR if self.top_slot(t, 0) => {
                // a complex assignment's `$` getter
                let (call, sym) = (k(i.a[0]), k(i.a[1]));
                t.stack.pop();
                self.push_slot(t);
                let step = Step {
                    kind: ba::K_DOLLAR,
                    at: t.cur,
                    call,
                    what: sym,
                    vexpr: None,
                    args: Vec::new(),
                    fun_code: None,
                };
                record(t, false, step)?;
            }
            DOLLAR => {
                let (call, sym) = (k(i.a[0]), k(i.a[1]));
                let (dst, x) = self.consume(t, 1)?;
                let mut d = Ins::new(Op::Dollar);
                d.a = dst;
                d.b = x;
                d.e = self.k(call);
                d.c = self.k(sym);
                self.emit(d);
            }
            STARTSUBSET_N | STARTSUBSET2_N | STARTSUBSET | STARTSUBSET2 if self.top_slot(t, 0) => {
                // a complex assignment's `[` or `[[` getter: a method's
                // value at the label in the copy's place, as here
                let call = k(i.a[0]);
                let sub2 = matches!(i.op, STARTSUBSET2_N | STARTSUBSET2);
                let st = t.stack.clone();
                meet_jump(t, i.op, i.a[1] as usize, st, self.next)?;
                t.assigning.last_mut().ok_or(Need::Fail)?.1.begun += 1;
                if matches!(i.op, STARTSUBSET_N | STARTSUBSET2_N) {
                    t.subsets.push(Sub { to: i.a[1] as usize, dst: 0, obj: 0, sub2, assign: true });
                } else {
                    self.push_dispatch(t, sub2, call);
                }
            }
            STARTSUBSET_N | STARTSUBSET2_N | STARTSUBSET | STARTSUBSET2 => {
                // an object dispatches, its method's value going to the
                // label in the object's place; else the default method
                let call = k(i.a[0]);
                let to = i.a[1] as usize;
                let sub2 = matches!(i.op, STARTSUBSET2_N | STARTSUBSET2);
                let Some(Item { what: What::Val(x), starts }) = t.stack.last().cloned() else { return Err(Need::Fail) };
                let dst = self.reserve(t, x, &starts)?;
                let mut s = Ins::new(Op::StartSubset);
                s.a = dst;
                s.b = x;
                s.e = self.k(call);
                s.c = 1 + sub2 as u16;
                let at = self.emit(s);
                t.patches.push((at, to));
                let mut st = t.stack.clone();
                *st.last_mut().unwrap() = Item { what: What::Val(dst), starts: starts.clone() };
                meet_jump(t, i.op, to, st, dst + 1)?;
                if matches!(i.op, STARTSUBSET_N | STARTSUBSET2_N) {
                    // the indices follow as values
                    t.subsets.push(Sub { to, dst, obj: x, sub2, assign: false });
                } else {
                    // the default method's arguments: the object (its tag
                    // the call's), then the pushes (DO_STARTDISPATCH)
                    let nil = self.nil();
                    // SAFETY: a call constant.
                    let rest = unsafe { call.cdr() };
                    if rest == nil {
                        return Err(Need::Fail);
                    }
                    // SAFETY: as above.
                    let tag = unsafe { rest.tag() };
                    let obj = PArg { kind: PKind::Val, tag: (tag != nil).then_some(tag), code: None };
                    let f = Frame { fun: Fun::Dispatch { sub2, call }, dst, base: x, args: vec![obj], fun_code: None };
                    t.stack.push(Item { what: What::Frame(f), starts });
                }
            }
            VECSUBSET | MATSUBSET | SUBSET_N | VECSUBSET2 | MATSUBSET2 | SUBSET2_N => {
                let call = k(i.a[0]);
                let sub2 = matches!(i.op, VECSUBSET2 | MATSUBSET2 | SUBSET2_N);
                let nidx = match i.op {
                    VECSUBSET | VECSUBSET2 => 1,
                    MATSUBSET | MATSUBSET2 => 2,
                    _ => i.a[1] as usize,
                };
                let s = end_subset(t)?;
                if s.assign {
                    // a complex assignment's getter: its indices' code
                    if s.sub2 != sub2 {
                        return Err(mismatch());
                    }
                    let args = self.index_codes(t, nidx)?;
                    for _ in 0..nidx {
                        self.pop(t)?;
                    }
                    if !self.top_slot(t, 0) {
                        return Err(mismatch());
                    }
                    t.stack.pop();
                    self.push_slot(t);
                    let kind = if sub2 { ba::K_SUB2 } else { ba::K_SUB };
                    // SAFETY: a call constant.
                    let what = unsafe { call.car() };
                    record(t, false, Step { kind, at: t.cur, call, what, vexpr: None, args, fun_code: None })?;
                    return Ok(());
                }
                let (x, starts) = self.pop_window(t, 1 + nidx)?;
                if x != s.obj || s.sub2 != sub2 {
                    return Err(mismatch());
                }
                self.dflt_subset(call, s.dst, x, 1 + nidx, sub2, &[]);
                self.push_at(t, s.dst, starts);
            }
            DFLTSUBSET | DFLTSUBSET2 if matches!(t.stack.last().map(|e| &e.what), Some(What::Frame(f)) if matches!(f.fun, Fun::AssignDispatch { .. })) =>
            {
                // a complex assignment's `[` or `[[` getter, for the default
                // method
                let Some(Item { what: What::Frame(f), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::AssignDispatch { sub2, call } = f.fun else { return Err(Need::Fail) };
                if sub2 != (i.op == DFLTSUBSET2) || !self.top_slot(t, 0) {
                    return Err(mismatch());
                }
                t.stack.pop();
                self.push_slot(t);
                let kind = if sub2 { ba::K_SUB2_PUNT } else { ba::K_SUB_PUNT };
                // SAFETY: a call constant.
                let what = unsafe { call.car() };
                let args = step_args(&f.args);
                record(t, false, Step { kind, at: t.cur, call, what, vexpr: None, args, fun_code: None })?;
            }
            DFLTSUBSET | DFLTSUBSET2 => {
                let Some(Item { what: What::Frame(f), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::Dispatch { sub2, call } = f.fun else { return Err(Need::Fail) };
                let Some(Item { what: What::Val(x), starts }) = t.stack.pop() else { return Err(Need::Fail) };
                if x != f.base || sub2 != (i.op == DFLTSUBSET2) {
                    return Err(mismatch());
                }
                if f.args.iter().any(|a| !matches!(a.kind, PKind::Val)) {
                    return self.untranslated(i, "byte code subsetting with '...'");
                }
                let tags: Vec<Option<Sexp>> = f.args.iter().map(|a| a.tag).collect();
                self.dflt_subset(call, f.dst, x, f.args.len(), sub2, &tags);
                self.push_at(t, f.dst, starts);
            }
            CHECKFUN => {
                // the function computed into its register: a call's frame,
                // its value's register below it (`attempt to apply
                // non-function` is the call's to raise, before any
                // argument is evaluated)
                let from = t.open.get(t.stack.len().wrapping_sub(1)).copied().unwrap_or(0);
                let Some(Item { what: What::Val(r), starts }) = t.stack.pop() else { return Err(Need::Fail) };
                let dst = self.reserve(t, r, &starts)?;
                self.next = r + 1;
                let fun = Fun::Found { get: None, sym: None };
                let f = Frame { fun, dst, base: r, args: Vec::new(), fun_code: Some((from, t.cur)) };
                t.stack.push(Item { what: What::Frame(f), starts });
            }
            INCLNKSTK => {
                let starts = starts_new(t);
                t.stack.push(Item { what: What::Mark, starts });
            }
            DECLNKSTK => {
                // the value takes the mark's place, and its starts
                let Some(Item { what: v @ What::Val(_), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let Some(Item { what: What::Mark, starts }) = t.stack.pop() else { return Err(Need::Fail) };
                t.stack.push(Item { what: v, starts });
            }
            SWITCH => {
                // EXPR popped; its value picks a jump of the tables that
                // follow (the names', then the numeric offsets')
                let (call, names) = (k(i.a[0]), k(i.a[1]));
                // SAFETY: constants of the byte code.
                let (co, io) = unsafe { (offsets(k(i.a[2]))?, offsets(k(i.a[3]))?) };
                // SAFETY: as above.
                let nn = unsafe { if names.typ() == STRSXP { names.std_len() as usize } else { 0 } };
                if io.is_empty() || nn != co.len() || (nn == 0 && self.nil() != names) {
                    return self.untranslated(i, "a malformed switch");
                }
                let r = self.pop(t)?;
                let mut sw = Ins::new(Op::Switch);
                sw.b = r;
                sw.e = self.k(call);
                sw.c = self.k(names);
                sw.f = u16::try_from(io.len()).map_err(|_| Need::Fail)?;
                self.emit(sw);
                for &to in co.iter().chain(&io) {
                    self.jump(t, SWITCH, Ins::new(Op::Jmp), to)?;
                }
            }
            STARTFOR => {
                // the sequence is the first of the loop's state registers
                let (call, sym, to) = (k(i.a[0]), k(i.a[1]), i.a[2] as usize);
                let Some(Item { what: What::Val(s), starts }) = t.stack.pop() else { return Err(Need::Fail) };
                self.next = s + 1;
                if self.alloc_n(super::FOR_STATE - 1) != s + 1 {
                    return Err(mismatch());
                }
                if !self.locals.contains(&sym) {
                    self.locals.push(sym);
                }
                let mut p = Ins::new(Op::ForPrep);
                p.a = s;
                p.e = self.k(sym);
                p.c = self.k(call);
                self.emit(p);
                t.stack.push(Item { what: What::For { state: s, sym, call }, starts });
                // to the label (STEPFOR, or a loop context's start); the
                // body after this is STEPFOR's jump's
                let body = t.code.get(t.cur + 1).map(|n| n.at).ok_or(Need::Fail)?;
                if to != body {
                    self.jump(t, STARTFOR, Ins::new(Op::Jmp), to)?;
                }
                // (the fall into the body, which STEPFOR's back-edge meets:
                // not a jump, so not [`meet_jump`]'s)
                let st = t.stack.clone();
                meet(t, body, st, self.next)?;
            }
            STEPFOR => {
                // the next element, back to the body (a back-edge); the
                // end falls through
                let (state, sym, call) = t
                    .stack
                    .iter()
                    .rev()
                    .find_map(|e| match e.what {
                        What::For { state, sym, call } => Some((state, sym, call)),
                        _ => None,
                    })
                    .ok_or(Need::Fail)?;
                // (a `for` loop's own context, above its state: its flag)
                let ctx = t.stack.iter().rposition(|e| matches!(e.what, What::LoopCtx { .. }));
                let state_at = t.stack.iter().rposition(|e| matches!(e.what, What::For { .. }));
                if let (Some(c), Some(s)) = (ctx, state_at)
                    && c > s
                    && let What::LoopCtx { flag: Some(f), .. } = t.stack[c].what
                {
                    self.link_check(f)?;
                }
                let mut s = Ins::new(Op::ForStep);
                s.a = state;
                s.e = self.k(sym);
                s.c = self.k(call);
                let at = self.emit(s);
                let after = t.code.get(t.cur + 1).map(|n| n.at).ok_or(Need::Fail)?;
                t.patches.push((at, after));
                self.jump(t, STEPFOR, Ins::new(Op::BackJmp), i.a[0] as usize)?;
            }
            ENDFOR => {
                // the loop's value, NULL, in the sequence's place
                let Some(Item { what: What::For { state, .. }, starts }) = t.stack.pop() else {
                    return Err(Need::Fail);
                };
                let mut d = Ins::new(Op::ForDone);
                d.a = state;
                self.emit(d);
                for r in state..state + super::FOR_STATE as Reg {
                    self.clear(r);
                }
                self.next = state;
                let r = self.alloc();
                self.ld_nil(r, false);
                t.stack.push(Item { what: What::Val(r), starts });
            }
            STARTLOOPCNTXT => {
                // the loop's context: its region runs inside the record; a
                // `break` lands at the label (ENDLOOPCNTXT), a `next` here
                let mut l = Ins::new(Op::Loop);
                // SAFETY: the code's live constants.
                if let Some(e) = unsafe { t.expr_at(self.cx, i.at) } {
                    l.e = self.k(e);
                }
                // (registers from here are the region's temporaries)
                l.a = self.next;
                let at = self.emit(l);
                // a loop a `break` or `next` of which leaves an INCLNKSTK
                // region: its flag, the first of the region's temporaries,
                // cleared where the region starts (where a `next` from
                // other code lands too: findcontext's landing restores
                // bcEval's stack, the stale entries off it)
                // R: eval.c:bcEval (STARTLOOPCNTXT, CTXT_NEXT)
                let flag = (t.link && link_flagged(&t.code, t.cur)).then(|| {
                    let f = self.alloc();
                    self.link_flag(f, false);
                    f
                });
                let starts = starts_new(t);
                t.stack.push(Item { what: What::LoopCtx { at, flag }, starts });
                let st = t.stack.clone();
                meet_jump(t, STARTLOOPCNTXT, i.a[1] as usize, st, self.next)?;
            }
            ENDLOOPCNTXT => {
                let Some(Item { what: What::LoopCtx { at, flag }, .. }) = t.stack.pop() else {
                    return Err(Need::Fail);
                };
                // (a `break` from other code lands past the end: its
                // findcontext restored the stack)
                if let Some(f) = flag {
                    self.link_check(f)?;
                }
                let end = self.emit(Ins::new(Op::LoopEnd));
                self.patch(at, end);
                if let Some(f) = flag {
                    self.free_to(f);
                }
            }
            STARTASSIGN | STARTASSIGN2 if !planning => {
                // pass 2: the assignment whole, `BcAssign` of the plan its
                // opcodes make, the right-hand side's register its value
                let a = t.plan.as_ref().and_then(|p| p.at[t.cur].assigned.clone()).ok_or_else(mismatch)?;
                let r = self.top(t)?;
                let returns = self.part_returns;
                // SAFETY: the code's live constants.
                let plan = unsafe { self.assign_plan(t, &a)? };
                // (its parts' RETURNs end this code, at the record of its
                // own op, which ends the code; never in a loop's context,
                // where cmp.R compiles a RETURNJMP instead, its region's
                // end not the code's)
                let top = !self.part && self.part_returns > returns;
                if top && t.stack.iter().any(|e| matches!(e.what, What::LoopCtx { .. })) {
                    return self.untranslated(i, "a RETURN in an argument's code inside a loop's context");
                }
                let mut b = Ins::new(if top { Op::BcAssignTop } else { Op::BcAssign });
                b.a = r;
                b.b = r;
                b.e = self.k(plan);
                b.g = (i.op == STARTASSIGN2) as u16;
                self.emit(b);
                t.skip_to = Some(a.end);
            }
            STARTASSIGN | STARTASSIGN2 => {
                // pass 1: above the right-hand side, the target's cell, its
                // value and the right-hand side's copy
                if !matches!(t.stack.last().map(|e| &e.what), Some(What::Val(_))) {
                    return Err(Need::Fail);
                }
                for _ in 0..3 {
                    self.push_slot(t);
                }
                let a = Assign { end: 0, sym: k(i.a[0]), getters: Vec::new(), setters: Vec::new(), begun: 0 };
                t.assigning.push((t.cur, a));
            }
            ENDASSIGN | ENDASSIGN2 => {
                // the cell and the new value off: the right-hand side's left
                if !planning || !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                t.stack.truncate(t.stack.len() - 2);
                // each dispatch start records one step, `_N` or not, its end
                // reached or walked to ([`Tr::walk`]): a step lost is code
                // the walk does not follow
                let (start, mut a) = t.assigning.pop().ok_or(Need::Fail)?;
                let ended = a.getters.iter().chain(&a.setters).filter(|s| SUB_KINDS.contains(&s.kind)).count();
                if ended != a.begun {
                    return self.untranslated(
                        i,
                        "a complex assignment with a getter or setter whose end the translation's walk does not reach",
                    );
                }
                if a.sym != k(i.a[0]) || a.setters.len() != a.getters.len() + 1 {
                    return self.untranslated(i, "a complex assignment of a shape cmp.R does not make");
                }
                a.end = t.cur;
                t.at[start].assigned = Some(Box::new(a));
            }
            DUP2ND if !t.assigning.is_empty() && self.top_slot(t, 1) => self.push_slot(t),
            SWAP if !t.assigning.is_empty() && t.stack.len() >= 2 => {
                let n = t.stack.len();
                t.stack.swap(n - 1, n - 2);
            }
            GETTER_CALL | SETTER_CALL if !t.assigning.is_empty() => {
                // a generic getter or setter: its frame's function and
                // promises, on the left-hand value (and the right-hand side)
                let call = k(i.a[0]);
                let Some(Item { what: What::Frame(f), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::Found { sym, .. } = f.fun else { return Err(Need::Fail) };
                let setter = i.op == SETTER_CALL;
                // (below the frame: the left-hand value and the right-hand
                // side, which a setter's value replaces, a getter's goes
                // above)
                if !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                if setter {
                    t.stack.truncate(t.stack.len() - 2);
                }
                self.next = f.dst;
                self.push_slot(t);
                // SAFETY: a call constant.
                let what = sym.unwrap_or_else(|| unsafe { call.car() });
                // (the first argument is `*tmp*`'s PUSHNULLARG)
                let args = step_args(f.args.get(1..).unwrap_or(&[]));
                let vexpr = setter.then(|| k(i.a[1]));
                let step = Step { kind: ba::K_GENERIC, at: t.cur, call, what, vexpr, args, fun_code: f.fun_code };
                record(t, setter, step)?;
            }
            DOLLARGETS if !t.assigning.is_empty() => {
                let (call, sym) = (k(i.a[0]), k(i.a[1]));
                if !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                t.stack.truncate(t.stack.len() - 2);
                self.push_slot(t);
                // SAFETY: a call constant.
                let vexpr = Some(unsafe { last_arg(call) });
                let step =
                    Step { kind: ba::K_DOLLAR, at: t.cur, call, what: sym, vexpr, args: Vec::new(), fun_code: None };
                record(t, true, step)?;
            }
            STARTSUBASSIGN_N | STARTSUBASSIGN2_N | STARTSUBASSIGN | STARTSUBASSIGN2 if !t.assigning.is_empty() => {
                // a `[<-` or `[[<-` setter: a method's value at the label in
                // the left-hand value's place, the right-hand side off
                let call = k(i.a[0]);
                let sub2 = matches!(i.op, STARTSUBASSIGN2_N | STARTSUBASSIGN2);
                if !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                let mut st = t.stack.clone();
                st.pop();
                meet_jump(t, i.op, i.a[1] as usize, st, self.next)?;
                t.assigning.last_mut().ok_or(Need::Fail)?.1.begun += 1;
                if matches!(i.op, STARTSUBASSIGN_N | STARTSUBASSIGN2_N) {
                    t.subsets.push(Sub { to: i.a[1] as usize, dst: 0, obj: 0, sub2, assign: true });
                } else {
                    self.push_dispatch(t, sub2, call);
                }
            }
            VECSUBASSIGN | MATSUBASSIGN | SUBASSIGN_N | VECSUBASSIGN2 | MATSUBASSIGN2 | SUBASSIGN2_N
                if !t.assigning.is_empty() =>
            {
                let call = k(i.a[0]);
                let sub2 = matches!(i.op, VECSUBASSIGN2 | MATSUBASSIGN2 | SUBASSIGN2_N);
                let nidx = match i.op {
                    VECSUBASSIGN | VECSUBASSIGN2 => 1,
                    MATSUBASSIGN | MATSUBASSIGN2 => 2,
                    _ => i.a[1] as usize,
                };
                let s = end_subset(t)?;
                if !s.assign || s.sub2 != sub2 {
                    return Err(mismatch());
                }
                let args = self.index_codes(t, nidx)?;
                for _ in 0..nidx {
                    self.pop(t)?;
                }
                if !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                t.stack.truncate(t.stack.len() - 2);
                self.push_slot(t);
                let kind = if sub2 { ba::K_SUB2 } else { ba::K_SUB };
                // SAFETY: a call constant.
                let (what, vexpr) = unsafe { (call.car(), Some(last_arg(call))) };
                record(t, true, Step { kind, at: t.cur, call, what, vexpr, args, fun_code: None })?;
            }
            DFLTSUBASSIGN | DFLTSUBASSIGN2 if !t.assigning.is_empty() => {
                let Some(Item { what: What::Frame(f), .. }) = t.stack.pop() else { return Err(Need::Fail) };
                let Fun::AssignDispatch { sub2, call } = f.fun else { return Err(Need::Fail) };
                if sub2 != (i.op == DFLTSUBASSIGN2) || !self.top_slot(t, 0) || !self.top_slot(t, 1) {
                    return Err(mismatch());
                }
                t.stack.truncate(t.stack.len() - 2);
                self.push_slot(t);
                let kind = if sub2 { ba::K_SUB2_PUNT } else { ba::K_SUB_PUNT };
                // SAFETY: a call constant.
                let (what, vexpr) = unsafe { (call.car(), Some(last_arg(call))) };
                let args = step_args(&f.args);
                record(t, true, Step { kind, at: t.cur, call, what, vexpr, args, fun_code: None })?;
            }
            DOTSERR => {
                // `...` evaluated as a value (cmpSym): bcEval's error(),
                // reported against the context's call (so no call of its
                // own: R_NilValue fills the operand); the value it never
                // pushes keeps the stack's shape for what follows
                let nil = self.nil();
                self.error_op(nil, "'...' used in an incorrect context", false)?;
                self.push(t);
            }
            RETURNJMP => {
                // `return` in a promise or loop with a context: out of the
                // function's context; carry the bytecode expression so a
                // top-level error reports `Error in return(...)` like
                // `R_getBCInterpreterExpression()` (R: errors.c:getCurrentCall).
                let r = self.pop(t)?;
                let mut ret = Ins::new(Op::Return);
                ret.b = r;
                // SAFETY: `t`'s constants are live.
                if let Some(call) = unsafe { t.expr_at(self.cx, i.at) } {
                    ret.e = self.k(call);
                }
                self.emit(ret);
            }
            AND1ST | OR1ST => {
                let call = k(i.a[0]);
                let r = self.top(t)?;
                let mut a = Ins::new(Op::AndOr1);
                a.a = r;
                a.b = r;
                a.c = if i.op == AND1ST { 1 } else { 2 };
                a.e = self.k(call);
                // a tail `&&` (its join a way to the RETURN): bcEval's
                // AND1ST sets R_Visible on the path it jumps too, which is
                // the only one when its AND2ND is unreachable
                // (`a && return(x)`)
                let join = t.code.binary_search_by_key(&(i.a[1] as usize), |c| c.at);
                if self.vis_all || join.is_ok_and(|j| returns_after(&t.code, j)) {
                    a.fl |= F_VIS;
                }
                self.jump(t, i.op, a, i.a[1] as usize)?;
            }
            AND2ND | OR2ND => {
                // the value replaces the first operand's (bcEval's
                // SETSTACK(-2)), where AND1ST's jump leaves it
                let call = k(i.a[0]);
                let y = self.pop(t)?;
                let x = self.top(t)?;
                let mut a = Ins::new(Op::AndOr2);
                a.a = x;
                a.b = y;
                a.c = if i.op == AND2ND { 1 } else { 2 };
                a.e = self.k(call);
                a.fl |= F_CLR_B;
                // (bcEval's AND2ND sets R_Visible; its AND1ST's jump the
                // same, above)
                if tail || self.vis_all {
                    a.fl |= F_VIS;
                }
                self.emit(a);
            }
            BASEGUARD => {
                let call = k(i.a[0]);
                // the guarded code's value begins here, on both paths
                let depth = t.stack.len();
                let starts = match t.pending.take() {
                    Some((d, s)) if d == depth => s,
                    _ => vec![t.cur],
                };
                t.pending = Some((depth, starts.clone()));
                let mut g = Ins::new(Op::BaseGuard);
                g.e = self.k(call);
                // (a register for the function the guard finds)
                g.a = self.alloc();
                self.free_to(g.a);
                let at = self.emit(g);
                // the failed guard's value, where only it reaches the label
                // (`m[sqrt(return(i)), 1L]`), takes the register the guarded
                // code's value would: the lowest of those reserved at the
                // value's start for operations inside the guarded code (the
                // guarded operation's; its own and any nested guard's are
                // reserved there, after the enclosing ones: [`reserve_at`]),
                // dead at the label
                let mut next = self.next;
                if let (Some(p), Some(l)) = (t.plan.as_ref(), t.ix.get(i.a[1] as usize)) {
                    for &s in &starts {
                        for &c in p.at[s].res_at.iter().filter(|&&c| t.cur < c && c < l) {
                            next = next.min(t.at[c].res.ok_or_else(mismatch)?);
                        }
                    }
                }
                let state = (t.stack.clone(), next, t.open.clone());
                t.guards.push((i.a[1] as usize, at, call, starts, state, t.cur));
            }
            _ => return self.untranslated(i, "this byte-code opcode"),
        }
        Ok(())
    }

    /// An opcode the translation does not know: the translation stops,
    /// and the code raises "robigo: ... is not implemented yet" when it
    /// runs ([`Comp::untranslated`]'s message, AGENTS rule 6).
    /// Refuse malformed byte code ([`Need::Malformed`]): the code raises
    /// "robigo: malformed byte code: `what`" when it runs.
    fn malformed(&mut self, what: String) -> Result<(), Need> {
        self.bc_untranslated = Some(what);
        Err(Need::Malformed)
    }

    fn untranslated(&mut self, i: BcIns, what: &str) -> Result<(), Need> {
        let name = robigo_rtbuiltins::bytecode::OPCODES.get(i.op as usize).map_or("?", |o| o.0);
        self.bc_untranslated = Some(format!("{what} ({name})"));
        Err(Need::Fail)
    }

    /// An inlined arithmetic, comparison or logic operation on the window
    /// from `x` (two operands if `binary`), its value into `dst`.
    #[allow(clippy::too_many_arguments)]
    fn inline_op(
        &mut self,
        kind: Op,
        code: u8,
        name: &[u8],
        call: Sexp,
        dst: Reg,
        x: Reg,
        binary: bool,
        tail: bool,
    ) -> Result<(), Need> {
        let prim = self.prim_named(name)?;
        let mut i = Ins::new(kind);
        i.a = dst;
        i.b = x;
        i.c = x + 1;
        i.g = code as u16;
        i.e = self.k(call);
        i.f = self.k(prim);
        i.fl |= F_DEPTH | F_CLR_B | if binary { F_CLR_C } else { 0 };
        if tail || self.vis_all {
            i.fl |= F_VIS;
        }
        self.emit(i);
        Ok(())
    }

    /// The primitive named `name`.
    fn prim_named(&self, name: &[u8]) -> Result<Sexp, Need> {
        let off = self.st.defs.iter().position(|d| d.name.as_bytes() == name && !d.internal()).ok_or(Need::Fail)?;
        Ok(self.st.objs[off].bind(self.cx).sexp())
    }

    /// The builtin `name` called on the `n` values from register `x` for
    /// `call`, its value into `dst`.
    fn builtin_on(&mut self, op: BcIns, name: &[u8], call: Sexp, dst: Reg, x: Reg, n: u16) -> Result<(), Need> {
        let Ok(prim) = self.prim_named(name) else {
            let what = format!("byte code calling '{}', which robigo-rt lacks", String::from_utf8_lossy(name));
            return self.untranslated(op, &what);
        };
        self.builtin_call(prim, call, dst, x, n);
        Ok(())
    }

    /// bcEval's scalar math ([`Op::Math1`]) of kind `kind` on the `n`
    /// operands from `x` for `call`, the builtin `prim` its slow path (None:
    /// `log`'s), its value into `dst`.
    fn math1(&mut self, call: Sexp, prim: Option<Sexp>, dst: Reg, x: Reg, n: u16, kind: u16) {
        let mut i = Ins::new(Op::Math1);
        i.a = dst;
        i.b = x;
        i.c = n;
        i.e = self.k(call);
        i.f = prim.map_or(0, |p| self.k(p));
        i.g = kind;
        i.fl |= F_DEPTH;
        self.emit(i);
    }

    /// The builtin `prim` called on the `n` values from register `x` for
    /// `call`, its value into `dst`.
    fn builtin_call(&mut self, prim: Sexp, call: Sexp, dst: Reg, x: Reg, n: u16) {
        let mut i = Ins::new(Op::CallBuiltin);
        i.a = dst;
        i.b = x;
        i.c = n;
        i.e = self.k(call);
        i.f = self.k(prim);
        i.fl |= F_DEPTH;
        self.emit(i);
    }

    /// The default subset method (`[`, or `[[` if `sub2`) on the window of
    /// `n` values from `x` (the object first) for `call`, its value into
    /// `dst`; `tags`, if any is a name, the arguments' names (after the
    /// window).
    fn dflt_subset(&mut self, call: Sexp, dst: Reg, x: Reg, n: usize, sub2: bool, tags: &[Option<Sexp>]) {
        let named = tags.iter().any(Option::is_some);
        if named {
            for (j, tag) in tags.iter().enumerate() {
                let r = self.alloc();
                debug_assert_eq!(r, x + (n + j) as Reg);
                let mut l = Ins::new(Op::LdConst);
                l.a = r;
                l.e = self.k(tag.unwrap_or_else(|| self.nil()));
                self.emit(l);
            }
        }
        let mut df = Ins::new(Op::DfltSubset);
        df.a = dst;
        df.b = x;
        df.c = n as u16;
        df.e = self.k(call);
        df.g = 1 + sub2 as u16;
        if named {
            df.fl |= F_NAMES;
        }
        self.emit(df);
    }

    /// `CALL` of `GETFUN`'s function: the generic call of `call`
    /// ([`Comp::generic_call`]'s shape), with its arguments' promise codes
    /// (`MAKEPROM`'s BCODESXPs, by argument: [`Op::CallCodes`]'s `f`),
    /// kept untranslated: each is translated at its promise's first force
    /// (`compile::bytecode_code`). Pass 1 (`planning`), whose code and pool
    /// are discarded, makes no vector of them.
    ///
    /// # Safety
    /// `call` is a live call constant of the byte code.
    unsafe fn call_found(&mut self, f: &Frame, get: Option<usize>, call: Sexp, planning: bool) -> Result<(), Need> {
        if f.args.iter().any(|a| matches!(a.kind, PKind::Val)) {
            // a value pushed into a closure call's frame: the IR's call
            // makes its arguments from the call alone
            self.bc_untranslated = Some("byte code pushing a value into a call's frame (PUSHARG)".to_owned());
            return Err(Need::Fail);
        }
        let mut codes_k = 0;
        // SAFETY: the caller's contract.
        unsafe {
            // GetFun reports against the call (findFun3's)
            if let Some(get) = get {
                self.ins[get].c = self.k(call);
            }
            // each MAKEPROM's code, by argument (the pushes are the call's
            // arguments, in order): the promise holds it, as GNU R's PRCODE
            let mut cell = call.cdr();
            let nil = self.nil();
            let mut codes = Vec::new();
            for a in &f.args {
                if cell == nil {
                    return Err(Need::Fail);
                }
                codes.push(match a.kind {
                    // the promise holds MAKEPROM's BCODESXP; its code is
                    // translated at its first force (compile::bytecode_code),
                    // as GNU R's bcEval runs it only then
                    PKind::Prom(code) if code.typ() == BCODESXP => code,
                    _ => nil,
                });
                cell = cell.cdr();
            }
            // (pass 1's code and pool are discarded: no vector for them)
            if !planning && let Some(v) = self.codes_vector(&codes)? {
                codes_k = self.k(v);
            }
        }
        let mut i = Ins::new(if codes_k != 0 { Op::CallCodes } else { Op::Call });
        i.a = f.dst;
        i.b = f.base;
        i.e = self.k(call);
        i.f = codes_k;
        i.c = if self.sites < NO_SITE {
            self.sites += 1;
            self.sites - 1
        } else {
            NO_SITE
        };
        // (the function's register cleared after, as the from-source
        // compiler's call)
        i.fl |= F_DEPTH | F_CLR_B;
        self.emit(i);
        Ok(())
    }

    /// The promise codes of a call's arguments, by argument
    /// (R_NilValue where an argument has none), as one VECSXP: a
    /// translated call's (`Op::CallCodes`'s `f`) or a step's (`S_CODES`,
    /// and its own index codes, `S_PARTS`, V2's too). None when no
    /// argument has one.
    pub(super) fn codes_vector(&self, codes: &[Sexp]) -> Result<Option<Sexp>, Need> {
        let nil = self.nil();
        if codes.iter().all(|&c| c == nil) {
            return Ok(None);
        }
        let v = self.cx.alloc_vector_raw(VECSXP, codes.len())?;
        for (j, &c) in codes.iter().enumerate() {
            // SAFETY: element `j` of a fresh vector of `codes.len()`, each a
            // live code object or R_NilValue (no collection since: the
            // allocation does not collect).
            unsafe { v.set_elt(j, c) };
        }
        Ok(Some(v))
    }

    /// `CALLBUILTIN`: the builtin `prim` on the frame's argument window.
    ///
    /// # Safety
    /// `call` is a live call constant of the byte code.
    unsafe fn call_builtin(&mut self, f: &Frame, prim: Sexp, internal: bool, call: Sexp) -> Result<(), Need> {
        let n = f.args.len();
        let mut i = Ins::new(if internal { Op::Internal } else { Op::CallBuiltin });
        i.a = f.dst;
        i.e = self.k(call);
        i.f = self.k(prim);
        i.fl |= F_DEPTH;
        if f.args.iter().any(|a| !matches!(a.kind, PKind::Val)) {
            // `...`, a missing argument or a promise in a builtin's frame:
            // its window holds values only (cmp.R calls such a builtin
            // through CALL)
            self.bc_untranslated = Some("byte code calling a builtin with '...' or a missing argument".to_owned());
            return Err(Need::Fail);
        }
        // SAFETY: `prim` is a live primitive of this isolate (the frame's).
        let off = unsafe { crate::prims::offset(prim) };
        if internal && !crate::call::internal_arity_ok(&self.st.defs[off], n) {
            // an .Internal of the wrong count: the VM's register call does
            // not check it, so the arguments (evaluated above, as GNU R's
            // frame holds them) are followed by checkArity's error, against
            // the context as for every .Internal (Rf_checkArityCall's error())
            // R: util.c:Rf_checkArityCall
            let def = &self.st.defs[off];
            let msg = crate::prims::arity_message(n, def.name, def.arity as usize, true);
            return self.error_op(call, &msg, false);
        }
        let named = f.args.iter().any(|a| a.tag.is_some());
        if named {
            for (j, a) in f.args.iter().enumerate() {
                let r = self.alloc();
                debug_assert_eq!(r, f.base + (n + j) as Reg);
                let mut l = Ins::new(Op::LdConst);
                l.a = r;
                l.e = self.k(a.tag.unwrap_or_else(|| self.nil()));
                self.emit(l);
            }
            i.fl |= F_NAMES;
        }
        i.b = f.base;
        i.c = n as u16;
        self.emit(i);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::opc::*;
    use super::{At, BcIns, PosIndex, WALKS_TO_RETURN, decode, reachable, reserve_at, returns_after_walk};

    /// `returns_after`'s one-load test hides no walk that is true: from an
    /// instruction outside [`WALKS_TO_RETURN`] the walk is false at once,
    /// whatever follows it (here, the `RETURN` it would reach next).
    #[test]
    fn the_return_walk_starts_only_where_its_table_says() {
        for op in 0..=255u8 {
            let code = [BcIns { at: 1, op, a: [0; 4] }, BcIns { at: 2, op: RETURN, a: [0; 4] }];
            if !WALKS_TO_RETURN[op as usize] {
                assert!(!returns_after_walk(&code, 0), "opcode {op}");
            }
        }
        assert!(returns_after_walk(&[BcIns { at: 1, op: RETURN, a: [0; 4] }], 0));
    }

    /// A jump to the code's end position (one past its last word) or into
    /// an operand is no instruction's start: `reachable` fails as the
    /// hashed index's miss failed (`Need::Fail`), not out of bounds.
    #[test]
    fn a_jump_to_the_end_or_an_operand_fails_as_before() {
        // version, GOTO 4 (the end: no word there), RETURN
        let to_end = [12, GOTO as i32, 4, RETURN as i32];
        // version, GOTO 2 (its own operand), RETURN
        let to_operand = [12, GOTO as i32, 2, RETURN as i32];
        // version, GOTO 3 (the RETURN), RETURN: translatable
        let ok = [12, GOTO as i32, 3, RETURN as i32];
        for (code, fails) in [(&to_end, true), (&to_operand, true), (&ok, false)] {
            let dec = decode(code, None).ok().unwrap();
            let ix = PosIndex::of(&dec);
            assert_eq!(ix.get(4), None);
            // SAFETY: GOTO and RETURN read no constant.
            let r = unsafe { reachable(&dec, &ix, robigo_heap::Sexp::NULL) }.map(|r| r.live);
            assert_eq!(r.is_err(), fails, "{code:?}");
            if let Err(e) = r {
                assert!(matches!(e, crate::compile::Need::Fail), "{code:?}");
            }
        }
        // a slice's positions start where it does (an argument's code):
        // positions below and past it miss
        let slice = [BcIns { at: 40, op: RETURN, a: [0; 4] }];
        let ix = PosIndex::of(&slice);
        assert_eq!((ix.get(39), ix.get(40), ix.get(41), ix.get(1000)), (None, Some(0), None, None));
    }

    /// A consumer whose operand begins at the code's end (an `open` start
    /// equal to the instruction count) is reserved there, as the hashed
    /// plan keyed it, in bounds.
    #[test]
    fn a_start_at_the_codes_end_is_reserved_there() {
        // three instructions: consumers 0 and 2 begin at 3 (the end), 1 at 1
        let mut at: Vec<At> = (0..4).map(|_| At::default()).collect();
        for (c, s) in [(0, 3), (1, 1), (2, 3)] {
            at[c].cons = Some(vec![s]);
        }
        reserve_at(&mut at);
        let r: Vec<Vec<usize>> = at.iter().map(|a| a.res_at.clone()).collect();
        assert_eq!(r, vec![vec![], vec![1], vec![], vec![2, 0]]);
    }

    #[test]
    fn the_opcode_numbers_are_eval_cs() {
        let at = |n: &str| robigo_rtbuiltins::bytecode::OPCODES.iter().position(|&(m, _)| m == n).unwrap() as u8;
        for (n, v) in [
            ("RETURN", RETURN),
            ("LDCONST", LDCONST),
            ("GETFUN", GETFUN),
            ("CALL", CALL),
            ("MAKECLOSURE", MAKECLOSURE),
            ("ISNULL", ISNULL),
            ("ISNUMERIC", ISNUMERIC),
            ("AND1ST", AND1ST),
            ("SWITCH", SWITCH),
            ("SUBASSIGN2_N", SUBASSIGN2_N),
            ("BASEGUARD", BASEGUARD),
            ("DECLNKSTK", DECLNKSTK),
        ] {
            assert_eq!(at(n), v, "{n}");
        }
    }
}
