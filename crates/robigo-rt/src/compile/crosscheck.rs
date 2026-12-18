//! `ROBIGO_BC_CROSSCHECK` (V3): a closure's translated byte code compared
//! with what the from-source compiler (V2's port of cmp.R) makes of its
//! source, the two IRs normalized: each value numbered by its definition
//! and each read by the definition it reads (a `Move` forwards it),
//! `Clear`s, `Nop`s and the clear flags dropped, `LdScalar` read as
//! `LdConst`, constants compared by `identical()`, jump targets by the
//! instructions they land on. Equal decisions give equal code; the
//! first difference is reported, classed as a gap the plan expects (a
//! divergence of the from-source port to fix later) or not.
//!
//! A closure's [`Finding`] is its [`Verdict`] and its line of the report.
//! The report goes to the file `ROBIGO_BC_CROSSCHECK_REPORT` names (one
//! line per closure, `same:` for one that does not differ), else to
//! stderr: `scripts/rt-ci.py` runs the conformance suite with both set and
//! fails on an unexpected line, and base.rdb's test counts the verdicts.
//!
//! Under `ROBIGO_RT_COMPILER=auto` the compile from source is routed as the
//! JIT's is ([`crate::purity`], `crosscheck_run` in [`crate::compile`]): a
//! closure cmp.R compiled under a state robigo-rt does not follow (options
//! not the default, a base or compiler binding unlocked since start-up, a
//! fold not proven pure, any other trigger) is skipped, and the crosscheck
//! runs no code anyone can see; the lazy-load fetches its compile needs
//! are forced, as the routing forces them.

#![allow(unsafe_code)]

use crate::code::Built;
use crate::ir::{Ins, Op};
use robigo_heap::Sexp;
use robigo_rtcore::Cx;
use std::collections::HashMap;
use std::io::Write as _;

/// What the crosscheck of a closure found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The two codes are the same.
    Same,
    /// The first difference is of a class the plan expects.
    Expected,
    /// The first difference is of no expected class.
    Unexpected,
    /// The from-source compiler leaves the closure uncompiled, or its
    /// compile would force a binding.
    Skipped,
    /// The translation cannot follow the byte code.
    Untranslated,
    /// The translation refuses the byte code as malformed: never so for
    /// GNU R's compiler's code, so the report's line is an error.
    Malformed,
}

/// A closure's verdict and its line of the report.
pub struct Finding {
    pub verdict: Verdict,
    pub line: String,
}

impl Finding {
    pub fn new(verdict: Verdict, line: String) -> Finding {
        Finding { verdict, line }
    }

    /// The line, to the report.
    pub fn report(&self) {
        report(&self.line);
    }
}

/// Whether `ROBIGO_BC_CROSSCHECK` is set (read once).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *robigo_heap::once_excluding_fork(&ON, || {
        robigo_inputs::var_os("ROBIGO_BC_CROSSCHECK").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

/// What an instruction field holds.
#[derive(Clone, Copy, PartialEq)]
enum K {
    /// A register it reads.
    R,
    /// A register it writes.
    W,
    /// The first register of a window it reads (`c` values, two per
    /// value with names).
    Win,
    /// A pool index.
    C,
    /// A pool index, or 0 for none.
    C0,
    /// A value compared as it is.
    I,
    /// Not compared (a call site's number, a jump target's half, unused).
    X,
}
use K::*;

/// The kinds of `a, b, c, e, f, g` and whether `(f, g)` is a jump target.
fn kinds(op: Op) -> ([K; 6], bool) {
    match op {
        Op::LdConst | Op::LdScalar | Op::GetVar | Op::GetDdVar | Op::GetVarMissOk | Op::Quote | Op::EvalConst => {
            ([W, X, X, C, X, X], false)
        }
        Op::SetVar | Op::SetVar2 => ([R, X, X, C, X, X], false),
        Op::Jmp | Op::BackJmp => ([X; 6], true),
        Op::BrFalse => ([X, R, X, C, X, X], true),
        Op::Guard => ([C0, X, C, C, X, X], true),
        Op::GetFun => ([W, X, C, C, I, X], false),
        // (a translated call's promise codes, `CallCodes`' f: compared with
        // the codes the port cached on the call's arguments, [`walk`])
        Op::Call | Op::CallCodes => ([W, R, X, C, X, X], false),
        Op::CallBuiltin | Op::Internal => ([W, Win, I, C, C, C0], false),
        Op::Arith | Op::Relop | Op::Logic => ([W, R, R, C, C, I], false),
        Op::Arith1 | Op::Not => ([W, R, X, C, C, I], false),
        Op::AndOr1 => ([W, R, I, C, X, X], true),
        Op::AndOr2 => ([W, R, I, C, X, X], false),
        // b: the srcref constant, compared (cmp.R and the compile both
        // take the `function` call's fourth element; 0 when it is NULL)
        Op::MkClosure => ([W, C, C0, C, C, I], false),
        Op::Missing => ([W, X, X, C, C, X], false),
        // (g: an argument's code's RETURN, which ends the code it is part of)
        Op::Return => ([X, R, X, C0, X, I], false),
        Op::PpCheck => ([X, R, X, C0, X, X], false),
        Op::Ret => ([X, R, X, X, X, I], false),
        Op::Loop => ([X, X, X, X, X, X], true),
        Op::ForPrep => ([R, X, C, C, X, X], false),
        Op::ForStep => ([R, X, C, C, X, X], true),
        Op::ForDone => ([R, X, X, X, X, X], false),
        Op::SetVis => ([X, X, X, X, X, I], false),
        Op::SetSrcref => ([X, X, X, X, X, I], false),
        Op::ErrorCall => ([X, X, C0, C, C, I], false),
        Op::SpecialFn => ([W, X, C, C, X, X], false),
        Op::ComplexAssign => ([W, R, X, C, X, I], false),
        Op::BaseGuard => ([X, X, X, C, X, X], true),
        Op::BcAssign | Op::BcAssignTop => ([W, R, X, C, X, I], false),
        Op::Switch => ([X, R, C, C, I, X], false),
        Op::StartSubset => ([W, R, I, C, X, X], true),
        Op::DfltSubset => ([W, Win, I, C, X, I], false),
        Op::Dollar => ([W, R, C, C, X, X], false),
        Op::Math1 => ([W, Win, I, C, C0, I], false),
        Op::BreakJump => ([X, X, X, X, X, I], false),
        _ => ([X; 6], false),
    }
}

/// Whether the normal form drops `i`.
fn dropped(i: &Ins) -> bool {
    matches!(i.op, Op::Nop | Op::Clear | Op::ClearRange | Op::Move | Op::LoopEnd | Op::SetSrcref)
}

/// One instruction normalized: its op, flags (no clear flags), operands:
/// the values it reads (`regs`) and those it defines (`writes`), each by
/// its definition's number in its own code, which [`compare`] maps between
/// the two codes.
#[derive(PartialEq)]
struct Norm {
    op: Op,
    fl: u8,
    regs: Vec<u32>,
    writes: Vec<u32>,
    imm: Vec<u16>,
    consts: Vec<Sexp>,
    target: Option<usize>,
    /// A `MkClosure`'s body (`f`: the translation's byte code, the port's
    /// source) and the port's compiled code (`c`, or None): compared by
    /// [`compare`] inside, not as constants.
    closure: Option<(Sexp, Option<Sexp>)>,
    /// A call's constant and its promise codes (the translation's
    /// `CallCodes` `f`, a VECSXP by argument): each compared by [`walk`]
    /// with the code the port cached on that argument.
    prom: Option<(Sexp, Option<Sexp>)>,
}

/// The instructions control can reach from the first, a jump `returns`
/// says is a return ending its path.
fn reachable(ins: &[Ins], returns: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut live = vec![false; ins.len()];
    let mut todo = vec![0usize];
    while let Some(k) = todo.pop() {
        if k >= ins.len() || live[k] {
            continue;
        }
        live[k] = true;
        let i = &ins[k];
        let (_, jumps) = kinds(i.op);
        match i.op {
            Op::Jmp if returns(k) => {}
            Op::Jmp | Op::BackJmp => todo.push(i.target()),
            Op::Ret | Op::Return | Op::ErrorCall | Op::LoopEnd | Op::BreakJump => {}
            Op::Loop => {
                todo.push(k + 1);
                todo.push(i.target() + 1);
            }
            _ => {
                if jumps {
                    todo.push(i.target());
                }
                todo.push(k + 1);
            }
        }
        if i.op == Op::Switch {
            // (the jump tables after it: one is taken)
            let mut j = k + 1;
            while j < ins.len() && ins[j].op == Op::Jmp {
                todo.push(j);
                j += 1;
            }
        }
    }
    live
}

/// Where control at `k` leaves the code, if it does without doing more
/// than jump, drop (the instructions the normal form drops) and set the
/// visibility: the register the `Ret` or `Return` it reaches returns,
/// read through the `Move`s on the way, the visibility it leaves (the
/// `Ret`'s, else the last `SetVis`'s: 1 visible, 2 invisible, 0 as it
/// was), the instructions on the way, and which of the two it is: a
/// `Ret` ends this code (cmp.R's RETURN), a `Return` searches for a
/// function's context (RETURNJMP), which differ in a loop's code compiled
/// at top level and in a loop's region.
fn exit(ins: &[Ins], k: usize) -> Option<(u16, u16, Vec<usize>, Op)> {
    // the Moves and Clears on the way, in order: (to, from) a Move, (lo, hi)
    // the registers lo..hi a Clear clears (`from` None)
    let (mut j, mut ops, mut vis, mut path) = (k, Vec::new(), 0u16, Vec::new());
    for _ in 0..=ins.len() {
        let i = ins.get(j)?;
        path.push(j);
        match i.op {
            Op::Ret | Op::Return => {
                // the value read back through the Moves; a Clear of it on
                // the way returns no value of the instructions before
                let mut r = i.b;
                for &(a, b, mv) in ops.iter().rev() {
                    if mv && a == r {
                        r = b;
                    } else if !mv && (a..b).contains(&r) {
                        return None;
                    }
                }
                let g = if i.op == Op::Ret { i.g } else { 0 };
                return Some((r, if g != 0 { g } else { vis }, path, i.op));
            }
            Op::Jmp => j = i.target(),
            Op::Nop => j += 1,
            Op::Clear => {
                ops.push((i.a, i.a + 1, false));
                j += 1;
            }
            Op::ClearRange => {
                ops.push((i.a, i.b, false));
                j += 1;
            }
            Op::Move => {
                ops.push((i.a, i.b, true));
                j += 1;
            }
            Op::SetVis => {
                vis = if i.g != 0 { 1 } else { 2 };
                j += 1;
            }
            // (a `{` block's srcref save/restore, dropped by the normal
            // form: it neither jumps nor defines a value the way out reads)
            Op::SetSrcref => j += 1,
            _ => return None,
        }
    }
    None
}

/// `b`'s instructions without the translation's bookkeeping for bcEval's
/// stale `INCLNKSTK` entry ([`crate::ir::F_LINK`]), each jump's target moved
/// to the instruction it then reaches, and the number of pieces passed
/// over; None when it has none (the port never has any: [`walk`] reports
/// one there, and reads only the translation's through this). A `break` or
/// `next` leaving a complex assignment's value is a jump in both codes,
/// compared as any; the translation also sets its loop's flag before it
/// (an `LdConst` of a logical), clears it where the loop's region starts,
/// and checks it at the loop's step and end (a `BrFalse` over the
/// `ErrorCall` that raises not-implemented, to the instruction after it),
/// where bcEval reads the loop's state with the entry above it and GNU R
/// fails, which the port does not. Nothing else is passed over: an
/// `F_LINK` instruction of another shape is compared, and differs.
// R: cmp.R:cmpComplexAssign, cmpBreak, cmpNext; eval.c:bcEval (GOTO,
// STEPFOR, ENDLOOPCNTXT)
fn unlinked(b: &Built) -> Option<(Vec<Ins>, usize)> {
    use crate::ir::F_LINK;
    let ins = &b.ins;
    if !ins.iter().any(|i| i.fl & F_LINK != 0) {
        return None;
    }
    let konst = |x: u16| b.consts.get((x as usize).wrapping_sub(crate::code::FIRST_CONST)).copied();
    let (mut drop, mut n) = (vec![false; ins.len()], 0);
    for k in 0..ins.len() {
        let i = &ins[k];
        if i.fl & F_LINK == 0 || drop[k] {
            continue;
        }
        // SAFETY: the pool's live constants.
        let logical =
            || konst(i.e).is_some_and(|c| unsafe { c.typ() == robigo_heap::types::LGLSXP && c.std_len() == 1 });
        let raise = ins.get(k + 1).is_some_and(|e| {
            e.op == Op::ErrorCall
                && e.fl & F_LINK != 0
                && konst(e.f).is_some_and(|m| {
                    // SAFETY: as above.
                    unsafe {
                        m.typ() == robigo_heap::types::CHARSXP
                            && String::from_utf8_lossy(m.char_bytes()).contains(super::bctrans::LINK_REGION_JUMP)
                    }
                })
        });
        match i.op {
            Op::LdConst if logical() => drop[k] = true,
            Op::BrFalse if raise && i.target() == k + 2 => {
                drop[k] = true;
                drop[k + 1] = true;
            }
            _ => continue,
        }
        n += 1;
    }
    // (the new position of each: a dropped one's is the next kept one's)
    let mut at = Vec::with_capacity(ins.len() + 2);
    let mut m = 0;
    for &d in &drop {
        at.push(m);
        m += !d as usize;
    }
    at.push(m);
    at.push(m + 1);
    let mut out = Vec::with_capacity(m);
    for (k, i) in ins.iter().enumerate() {
        if drop[k] {
            continue;
        }
        let mut i = *i;
        if kinds(i.op).1 || matches!(i.op, Op::TopLoop | Op::Resume | Op::LoopResume) {
            i.set_target(at.get(i.target()).copied().unwrap_or(usize::MAX));
        }
        out.push(i);
    }
    Some((out, n))
}

/// `ins` with cmp.R's `for` loops laid out as the port lays them, and the
/// number of loops so laid out ([`compare`]'s expected class "a `for`
/// loop's step laid after its body"). cmpForBody puts the step after the
/// body: a jump to it (`J`), the body, the step (`K`, its exit past the
/// loop) and a jump back to the body (`K + 1`); the port puts the step at
/// `J` and jumps back to it at `K`: the same instructions run in the same
/// order. Then each jump whose chain ends at a back edge is that back
/// edge (a `next`, cmp.R's `GOTO` to the step, the port's jump back to
/// it; the end of a branch of the body).
fn laid_out(ins: &[Ins]) -> (Vec<Ins>, usize) {
    let mut out = ins.to_vec();
    let mut laid = 0;
    for j in 0..ins.len() {
        let i = ins[j];
        if i.op != Op::Jmp {
            continue;
        }
        let k = i.target();
        if k <= j
            || ins.get(k).is_none_or(|s| s.op != Op::ForStep)
            || ins.get(k + 1).is_none_or(|b| b.op != Op::BackJmp || b.target() != j + 1)
        {
            continue;
        }
        out[j] = ins[k];
        let mut back = ins[k + 1];
        back.set_target(j);
        out[k] = back;
        out[k + 1] = Ins::new(Op::Nop);
        laid += 1;
    }
    // (a chain of `Jmp`s ending at a back edge: that back edge; but a
    // switch's jump tables, which [`reachable`] reads as its `Jmp`s)
    let mut table = vec![false; out.len()];
    for k in 0..out.len() {
        if out[k].op == Op::Switch {
            let mut j = k + 1;
            while j < out.len() && out[j].op == Op::Jmp {
                table[j] = true;
                j += 1;
            }
        }
    }
    for j in 0..out.len() {
        if out[j].op != Op::Jmp || table[j] {
            continue;
        }
        let mut k = out[j].target();
        for _ in 0..out.len() {
            match out.get(k) {
                Some(n) if n.op == Op::Jmp => k = n.target(),
                _ => break,
            }
        }
        if let Some(&n) = out.get(k)
            && n.op == Op::BackJmp
        {
            out[j] = n;
        }
    }
    (out, laid)
}

/// `b`'s instructions normalized: unreachable ones dropped, a way out of
/// the code (a `Ret`, a jump or a `SetVis` that leads to one,
/// [`exit`]) read as a `Ret` of the value it returns with the visibility
/// it leaves, a `Return` as one that keeps the visibility, a jump to the
/// next instruction dropped; the translation's (`translated`) without its
/// `F_LINK` bookkeeping ([`unlinked`]).
fn normalize(b: &Built, part: bool, translated: bool) -> (Vec<Norm>, usize, usize, Vec<Vec<u32>>) {
    let unlinked = if translated { unlinked(b) } else { None };
    let (ins, laid) = laid_out(unlinked.as_ref().map_or(&b.ins[..], |(u, _)| &u[..]));
    let linked = unlinked.map_or(0, |(_, n)| n);
    let ins = &ins[..];
    // where a chain of jumps from `k` lands, past the clears before a
    // jump (a `break`'s dead temporaries: a switch arm that is a `break`
    // lands where the break's jump does)
    let land = |mut k: usize| {
        for _ in 0..2 * ins.len() {
            match ins.get(k) {
                Some(i) if i.op == Op::Jmp => k = i.target(),
                Some(i) if matches!(i.op, Op::Nop | Op::Clear | Op::ClearRange) => k += 1,
                _ => break,
            }
        }
        k
    };
    // a jump that leaves the code
    let ret = |k: usize| exit(ins, k).map(|(r, vis, _, op)| (r, vis, op));
    let live = reachable(ins, |k| ret(k).is_some());
    let mut keep: Vec<bool> = ins.iter().zip(&live).map(|(i, &l)| l && !dropped(i)).collect();
    // the instructions a jump lands on (one that leaves the code lands
    // nowhere: it is read as the way out)
    let mut targets = std::collections::HashSet::new();
    for (k, i) in ins.iter().enumerate() {
        if live[k] && kinds(i.op).1 && !(i.op == Op::Jmp && ret(k).is_some()) {
            targets.insert(i.target());
        }
    }
    // a `SetVis` on its way out is read as the `Ret`: the instructions it
    // falls through to on the way are its, but for one a jump lands on
    let mut vis_exit = vec![None; ins.len()];
    for (k, i) in ins.iter().enumerate() {
        if live[k]
            && i.op == Op::SetVis
            && let Some((r, vis, path, op)) = exit(ins, k)
        {
            vis_exit[k] = Some((r, vis, op));
            for (n, &j) in path.iter().enumerate().skip(1) {
                if j != k + n || targets.contains(&j) {
                    break;
                }
                keep[j] = false;
            }
        }
    }
    // the normal position of each instruction (a dropped one's: the next's)
    let positions = |keep: &[bool]| {
        let mut at = Vec::with_capacity(keep.len() + 1);
        let mut n = 0;
        for &k in keep {
            at.push(n);
            n += k as usize;
        }
        at.push(n);
        at
    };
    let at0 = positions(&keep);
    for (k, i) in ins.iter().enumerate() {
        if keep[k] && i.op == Op::Jmp && ret(k).is_none() && at0[land(k).min(ins.len())] == at0[k] + 1 {
            keep[k] = false;
        }
    }
    let at = positions(&keep);
    // each register's current value: a definition's number, or (never
    // written) the register itself
    let mut defs: HashMap<u16, u32> = HashMap::new();
    let mut ndefs = 0u32;
    let read = |defs: &HashMap<u16, u32>, r: u16| defs.get(&r).copied().unwrap_or(1 << 20 | r as u32);
    let mut out: Vec<Norm> = Vec::new();
    // the instruction the last normalized one was made of
    let mut last: Option<usize> = None;
    // the values at an instruction forward jumps land on, from each jump,
    // and whether control falls into the next instruction, whose values
    // are one more path's (the last, in the code's order as the jumps'):
    // where the paths agree, the values are theirs, not those the code
    // before left (a join only a jump reaches: `a && return(x)`'s); where
    // they disagree, a join of them ([`join`]). An `if` arm that writes
    // its value to another register than the arm falling in, or a short
    // circuit's or a dispatch's path that does, so reads as different.
    let mut landing: HashMap<usize, Vec<HashMap<u16, u32>>> = HashMap::new();
    // (not where a back edge lands too: its values are the loop's)
    let back: std::collections::HashSet<usize> = (0..ins.len())
        .filter(|&k| live[k] && kinds(ins[k].op).1 && ins[k].target() <= k)
        .map(|k| ins[k].target())
        .collect();
    // the values of a join's registers the jumps disagree about, by the
    // definitions that reach it ([`join`])
    let mut phis: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut fell = true;
    for (k, i) in ins.iter().enumerate() {
        if let Some(mut paths) = landing.remove(&k)
            && !back.contains(&k)
        {
            if fell {
                paths.push(defs.clone());
            }
            defs = join(paths, &mut phis);
        }
        'one: {
            if i.op == Op::Move && live[k] {
                // the value forwarded
                let v = read(&defs, i.b);
                defs.insert(i.a, v);
                break 'one;
            }
            if !keep[k] {
                break 'one;
            }
            // a way out: the value returned, the visibility left
            let r = match i.op {
                Op::Ret => Some((i.b, i.g, Op::Ret)),
                Op::Return => Some((i.b, 0, Op::Return)),
                Op::Jmp => ret(k),
                Op::SetVis => vis_exit[k],
                _ => None,
            };
            if let Some((r, mut vis, way)) = r {
                // the instruction before, when only it falls through to the
                // way out (no jump lands between) and runs no code after it
                // sets the visibility (a load of a constant or a closure, not a
                // variable, whose promise may be forced after): its F_VIS is the
                // way out's visibility, unless a SetVis or the Ret sets it
                if let Some(p) = last
                    && !(p + 1..=k).any(|j| targets.contains(&j))
                    && let Some(prev) = out.last_mut()
                    && matches!(prev.op, Op::LdConst | Op::Quote | Op::MkClosure)
                    && prev.fl & crate::ir::F_VIS != 0
                {
                    prev.fl &= !crate::ir::F_VIS;
                    if vis == 0 {
                        vis = 1;
                    }
                }
                // a part's end (an inline argument's code, [`parts`]): its
                // value is the operation's operand, whose visibility nothing
                // reads (cmp.R compiles it in an argument context, the port
                // as a code of its own)
                if part && way == Op::Ret {
                    vis = 0;
                }
                out.push(Norm {
                    op: way,
                    fl: 0,
                    regs: vec![read(&defs, r)],
                    writes: Vec::new(),
                    imm: vec![vis],
                    consts: Vec::new(),
                    target: None,
                    closure: None,
                    prom: None,
                });
                last = Some(k);
                break 'one;
            }
            let (ks, jumps) = kinds(i.op);
            let mut fields = [i.a, i.b, i.c, i.e, i.f, i.g];
            // an inlined simple `.Internal` wrapper (cmpSimpleInternal): the
            // port keeps the wrapper's call, the one an error reports, in `g`
            // beside the inlined call `e`; GNU R's byte code has the wrapper's
            // call as the call constant itself. Both report the same call, so
            // the call compared is the reported one (the builtin, `f`, and the
            // arguments' registers are compared as they are).
            if i.op == Op::Internal && i.g != 0 {
                fields[3] = i.g;
                fields[5] = 0;
            }
            let mut v = Norm {
                op: match i.op {
                    Op::LdScalar => Op::LdConst,
                    Op::CallCodes => Op::Call,
                    op => op,
                },
                fl: i.fl & !(crate::ir::F_CLR_B | crate::ir::F_CLR_C),
                regs: Vec::new(),
                writes: Vec::new(),
                imm: Vec::new(),
                consts: Vec::new(),
                target: None,
                closure: None,
                prom: None,
            };
            if matches!(i.op, Op::Call | Op::CallCodes) {
                let k = |x: u16| b.consts.get((x as usize).wrapping_sub(crate::code::FIRST_CONST)).copied();
                v.prom = k(i.e).map(|call| (call, if i.op == Op::CallCodes { k(i.f) } else { None }));
            }
            if i.op == Op::MkClosure {
                // (the body and the port's code: compared inside)
                let k = |x: u16| b.consts.get((x as usize).wrapping_sub(crate::code::FIRST_CONST)).copied();
                v.closure = k(i.f).map(|body| (body, if i.c == 0 { None } else { k(i.c) }));
                fields[2] = 0;
                fields[4] = 0;
            }
            for (j, (&k, &x)) in ks.iter().zip(&fields).enumerate() {
                if jumps && j >= 4 {
                    continue;
                }
                match k {
                    R => v.regs.push(read(&defs, x)),
                    W => {
                        // (after the reads: the operands come first)
                    }
                    Win => {
                        let n = if i.c == crate::ir::SPECIAL_INTERNAL || i.c == u16::MAX {
                            0
                        } else {
                            i.c as usize * if i.fl & crate::ir::F_NAMES != 0 { 2 } else { 1 }
                        };
                        for r in x..x + n as u16 {
                            v.regs.push(read(&defs, r));
                        }
                    }
                    C | C0 if x as usize >= crate::code::FIRST_CONST => {
                        if let Some(&c) = b.consts.get(x as usize - crate::code::FIRST_CONST) {
                            v.consts.push(c);
                        }
                    }
                    C | C0 => v.imm.push(x),
                    I => v.imm.push(x),
                    X => {}
                }
            }
            if jumps {
                // (a jump to a return lands where that return is)
                let t = if ret(i.target()).is_some() { i.target() } else { land(i.target()) };
                v.target = Some(at.get(t).copied().unwrap_or(usize::MAX));
            }
            for (&k, &x) in ks.iter().zip(&fields) {
                if k == W {
                    defs.insert(x, ndefs);
                    v.writes.push(ndefs);
                    ndefs += 1;
                }
            }
            out.push(v);
            last = Some(k);
        }
        fell = live[k]
            && !matches!(
                i.op,
                Op::Jmp | Op::BackJmp | Op::Ret | Op::Return | Op::ErrorCall | Op::LoopEnd | Op::BreakJump
            );
        // (a jump out of the code lands nowhere: its way out read the
        // values; a back edge's are the loop's)
        if live[k] && kinds(i.op).1 && i.op != Op::Loop && i.target() > k && !(i.op == Op::Jmp && ret(k).is_some()) {
            landing.entry(i.target()).or_default().push(defs.clone());
        }
    }
    let mut joins = vec![Vec::new(); phis.len()];
    for (vals, n) in phis {
        joins[(n & !JOIN) as usize] = vals;
    }
    (out, laid, linked, joins)
}

/// The registers' values at a join that only forward jumps reach, from
/// each jump's: a value the jumps agree about is theirs; one they do not
/// (a `switch`'s arms', `1 + switch(i, 10, 20, break)`: the last arm's
/// path leaves the switch elsewhere) is the join of the definitions that
/// reach it, numbered by them, which both codes number alike (in code
/// order), not by the register.
fn join(paths: Vec<HashMap<u16, u32>>, phis: &mut HashMap<Vec<u32>, u32>) -> HashMap<u16, u32> {
    const NONE: u32 = u32::MAX;
    let mut regs: Vec<u16> = paths.iter().flat_map(|p| p.keys().copied()).collect();
    regs.sort_unstable();
    regs.dedup();
    let mut out = HashMap::new();
    let mut open: Vec<(Vec<u32>, u16)> = Vec::new();
    for r in regs {
        let vals: Vec<u32> = paths.iter().map(|p| p.get(&r).copied().unwrap_or(NONE)).collect();
        if vals.iter().all(|&v| v == vals[0]) && vals[0] != NONE {
            out.insert(r, vals[0]);
        } else {
            open.push((vals, r));
        }
    }
    // (numbered in the order of the definitions, not of the registers,
    // which the two codes allocate differently)
    open.sort();
    for (vals, r) in open {
        let n = phis.len() as u32;
        let v = *phis.entry(vals).or_insert(JOIN | n);
        out.insert(r, v);
    }
    out
}

/// Whether two constants are the same: `identical()` (a complex
/// assignment's plan but for the translation's promise codes,
/// [`crate::bcassign::same_but_codes`]).
fn same_consts(cx: &Cx, op: Op, a: &[Sexp], b: &[Sexp]) -> bool {
    let eq = |x: Sexp, y: Sexp| {
        x == y || {
            // SAFETY: the pools' live constants (or their live elements).
            let (x, y) = unsafe { (robigo_rtcore::Ref::from_sexp(x, cx), robigo_rtcore::Ref::from_sexp(y, cx)) };
            robigo_rtbuiltins::identical::compute_identical(cx, x, y, 0).unwrap_or(false)
        }
    };
    a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| {
            if matches!(op, Op::BcAssign | Op::BcAssignTop) {
                // SAFETY: `BcAssign`'s constant is its plan, live.
                unsafe { crate::bcassign::same_but_codes(x, y, &eq) }
            } else {
                eq(x, y)
            }
        })
}

/// A join's value ([`join`]): this bit and its number.
const JOIN: u32 = 1 << 21;

/// The walk's correspondence of the two codes' values: each definition of
/// the translation's read as the port's it was paired with; a join's
/// value ([`join`]: the translation's, then the port's, by number) as one
/// whose definitions are the other's; a value neither code defines (a
/// register never written) only as itself.
#[derive(Default)]
struct Values(HashMap<u32, u32>, Vec<Vec<u32>>, Vec<Vec<u32>>);

impl Values {
    /// Whether the translation's reads `a` read what the port's `b` read.
    fn reads(&self, a: &[u32], b: &[u32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| self.read(x, y, 0))
    }

    fn read(&self, x: u32, y: u32, depth: usize) -> bool {
        fn join(v: u32, of: &[Vec<u32>]) -> Option<&Vec<u32>> {
            if v != u32::MAX && v & JOIN != 0 { of.get((v & !JOIN) as usize) } else { None }
        }
        match (join(x, &self.1), join(y, &self.2)) {
            // (joins reach only earlier ones: no loop's. Deeper than any
            // code cmp.R makes for source, two joins are different: their
            // numbers, each code's own, say nothing of what they join)
            (Some(_), _) | (_, Some(_)) if depth >= 64 => false,
            (Some(a), Some(b)) => a.len() == b.len() && a.iter().zip(b).all(|(&p, &q)| self.read(p, q, depth + 1)),
            // a join one code has where the other's paths agree (the
            // translation's guard of a declined inline handler, whose
            // failure path's value is the guarded call's, falling into
            // the label the call jumps to): the same value when each of
            // its incoming values is the other's
            (Some(a), None) => a.iter().all(|&p| self.read(p, y, depth + 1)),
            (None, Some(b)) => b.iter().all(|&q| self.read(x, q, depth + 1)),
            // (a definition paired, read as the port's; else a value
            // neither code defines, as itself)
            (None, None) => self.0.get(&x).map_or(x == y, |&m| m == y),
        }
    }

    /// `a`'s definitions are `b`'s.
    fn define(&mut self, a: &[u32], b: &[u32]) {
        for (&x, &y) in a.iter().zip(b) {
            self.0.insert(x, y);
        }
    }
}

/// Whether the translation's `a` does what the port's `b` does: the same
/// op, flags, immediates and constants, its reads the port's ([`Values`]),
/// as many definitions (jump targets are compared after the walk, nested
/// code after that).
fn same(cx: &Cx, v: &Values, a: &Norm, b: &Norm) -> bool {
    a.op == b.op
        && a.fl == b.fl
        && a.imm == b.imm
        && a.writes.len() == b.writes.len()
        && a.target.is_some() == b.target.is_some()
        && a.closure.is_some() == b.closure.is_some()
        && v.reads(&a.regs, &b.regs)
        && same_consts(cx, a.op, &a.consts, &b.consts)
}

/// An expected difference at the walk's place: its class, and the
/// instructions of each code it covers (the walk passes over them).
#[derive(Default)]
struct Cover {
    class: &'static str,
    /// The translation's instructions it covers.
    t: Vec<usize>,
    /// The port's.
    s: Vec<usize>,
    /// Instructions of the two that do the same though their op differs,
    /// or that are laid out elsewhere: their definitions paired, their
    /// targets compared as the walk's pairs' are.
    pairs: Vec<(usize, usize)>,
    /// Positions a jump of each may land on that are the same place
    /// (a loop laid out otherwise).
    alias: Vec<(usize, usize)>,
    /// Translation instructions whose definitions are those of another
    /// translation instruction, paired before the walk reaches them
    /// (`(covered, same_as)`: a guard's failure path, whose value joins
    /// the guarded code's).
    same_as: Vec<(usize, usize)>,
    /// The port's values a covered instruction redefines in place, as
    /// (before, after): the translation's values paired with `before`
    /// are read as `after` from here on (an `&&`'s join, the AND2ND the
    /// translation does not have).
    renames: Vec<(u32, u32)>,
}

/// Whether one of `n`'s constants is a string (an `ErrorCall`'s message,
/// a CHARSXP) that contains `needle`.
fn says(n: &Norm, needle: &str) -> bool {
    n.consts.iter().any(|&c| {
        // SAFETY: the pool's live constant.
        unsafe { c.typ() == robigo_heap::types::CHARSXP && String::from_utf8_lossy(c.char_bytes()).contains(needle) }
    })
}

/// Whether `code` (a guard's guarded code, up to its way on) is the
/// generic call of call `call`: GETFUN of its function first, the CALL of
/// the call constant last.
fn generic_call_of(code: &[Norm], call: Sexp) -> bool {
    // SAFETY: the guard's live call constant, read as a call only when it
    // is one.
    let head = unsafe { (call.typ() == robigo_heap::types::LANGSXP).then(|| call.car()) };
    let (Some(first), Some(last), Some(head)) = (code.first(), code.last(), head) else { return false };
    first.op == Op::GetFun && first.consts.contains(&head) && last.op == Op::Call && last.consts.first() == Some(&call)
}

/// The expected differences ([`Cover`]) the walk can be at, `t[i]` and
/// `s[j]` not the same: known gaps of the from-source port (V2) the
/// translation does not share, each naming the instructions it covers, so
/// the walk compares on past it. A difference of no class is unexpected.
fn expected(cx: &Cx, v: &Values, t: &[Norm], s: &[Norm], i: usize, j: usize) -> Option<Cover> {
    let (a, b) = (t.get(i), s.get(j));
    // a non-tail numeric switch's empty alternative: should its stop()
    // return, the translation raises not-implemented where bcEval goes on
    // with its stack unbalanced; the port falls into the default
    if let Some(x) = a
        && x.op == Op::ErrorCall
        && says(x, "a stack left unbalanced where the byte code joins")
    {
        return Some(Cover {
            class: "an unbalanced join the translation refuses (a switch's stop())",
            t: vec![i],
            ..Cover::default()
        });
    }
    // a `break` or `next` leaving a complex assignment's value (`INCLNKSTK`)
    // that cannot be guarded by a loop's `F_LINK` flag: the translation refuses
    // it at runtime (`ErrorCall` with `F_LINK`) where bcEval leaks the link
    // entry on `R_BCNodeStackTop`; the port emits the jump directly
    if let (Some(x), Some(y)) = (a, b)
        && x.op == Op::ErrorCall
        && x.fl & crate::ir::F_LINK != 0
        && says(x, super::bctrans::LINK_REGION_JUMP)
        && matches!(y.op, Op::Jmp | Op::BackJmp)
    {
        return Some(Cover {
            class: "an unflagged INCLNKSTK-leaving jump the translation refuses",
            t: vec![i],
            s: vec![j],
            ..Cover::default()
        });
    }
    // tryInline guards a base function whose handler then declines
    // (`sum(...)`: cmpBuiltin with `...`) and calls it; the port calls it
    // unguarded. The guarded code is the generic call of the guard's own
    // call (its function by GETFUN, the CALL of that call constant); the
    // guard, and its failure path: in a tail its `eval` and way out; else
    // the jump over it and its `eval`, whose value is the call's; or, the
    // value dropped (a statement), the jump on from the call and the
    // failure path's own jump to the same place
    // R: cmp.R:tryInline, cmpCall
    if let Some(g) = a
        && g.op == Op::BaseGuard
        && b.is_none_or(|b| b.op != Op::BaseGuard)
        && let Some(f) = g.target
        && f >= 3
        && f - 2 > i
        && t.get(f).is_some_and(|e| e.op == Op::EvalConst && e.writes.len() == 1 && e.consts == g.consts)
        && let Some(&gcall) = g.consts.first()
        && generic_call_of(&t[i + 1..f - 1], gcall)
    {
        let call = &t[f - 2];
        let tail = t[f - 1].op == Op::Ret
            && t.get(f + 1).is_some_and(|r| r.op == Op::Ret && r.regs == t[f].writes && r.imm == t[f - 1].imm);
        let jump = t[f - 1].op == Op::Jmp && t[f - 1].target == Some(f + 1) && call.writes.len() == 1;
        let dropped = t[f - 1].op == Op::Jmp
            && t.get(f + 1).is_some_and(|j| j.op == Op::Jmp && j.target == t[f - 1].target)
            && call.writes.len() == 1;
        if tail {
            return Some(Cover {
                class: "guard of a declined inline handler (tryInline)",
                t: vec![i, f, f + 1],
                ..Cover::default()
            });
        }
        if jump {
            return Some(Cover {
                class: "guard of a declined inline handler (tryInline)",
                t: vec![i, f - 1, f],
                same_as: vec![(f, f - 2)],
                ..Cover::default()
            });
        }
        if dropped {
            return Some(Cover {
                class: "guard of a declined inline handler (tryInline)",
                t: vec![i, f, f + 1],
                same_as: vec![(f, f - 2)],
                ..Cover::default()
            });
        }
    }
    // `%%` and `%/%`: bcEval has no opcode for them, so cmp.R calls the
    // builtin (cmpBuiltin, CALLBUILTIN); the port's Arith computes
    // do_arith's MODOP and IDIVOP, the same value and conditions
    if let (Some(x), Some(y)) = (a, b)
        && x.op == Op::CallBuiltin
        && y.op == Op::Arith
        && modulus_call(cx, v, x, y)
    {
        return Some(Cover {
            class: "`%%` or `%/%` as cmp.R's CALLBUILTIN, the port's Arith",
            t: vec![i],
            s: vec![j],
            pairs: vec![(i, j)],
            ..Cover::default()
        });
    }
    // after `...` evaluated as a value (cmpSym's DOTSERR, the port's
    // error alike, both paired): the port's code after it, up to where a
    // jump from before it lands, never runs, and the translation drops it
    // (the jumps in it are as dead: an `&&`'s, a `while`'s back edge)
    let dots =
        |n: Option<&Norm>| n.is_some_and(|n| n.op == Op::ErrorCall && says(n, "'...' used in an incorrect context"));
    if i > 0 && j > 0 && dots(t.get(i - 1)) && dots(s.get(j - 1)) {
        let landed: std::collections::HashSet<usize> = s[..j].iter().filter_map(|n| n.target).collect();
        let mut dead = Vec::new();
        let mut k = j;
        while k < s.len() && !landed.contains(&k) {
            dead.push(k);
            k += 1;
        }
        if !dead.is_empty() {
            // (a dead AndOr2 redefines its AndOr1's value in place, read at
            // the join: the translation, with no AND2ND, reads the AndOr1's)
            let renames = dead
                .iter()
                .filter(|&&d| s[d].op == Op::AndOr2)
                .filter_map(|&d| {
                    let first = s[..j].iter().rev().find(|n| n.op == Op::AndOr1 && n.target == Some(k))?;
                    Some((*first.writes.first()?, *s[d].writes.first()?))
                })
                .collect();
            return Some(Cover {
                class: "the dead code after `...`'s error (cmpSym's DOTSERR), dropped by the translation",
                s: dead,
                renames,
                ..Cover::default()
            });
        }
    }
    None
}

/// Whether the translation's `t` calls the builtin `%%` (or `%/%`) where
/// the port's `s` computes it (`Arith` with MODOP, IDIVOP): the same
/// primitive (the port's fallback), the same call and flags, the same
/// two operands, the same value defined. In a tail the port's Arith carries
/// F_VIS where the translation's CallBuiltin does not: bcEval's CALLBUILTIN
/// sets R_Visible from the builtin's PRIMPRINT, visible for both.
fn modulus_call(cx: &Cx, v: &Values, t: &Norm, s: &Norm) -> bool {
    use robigo_rtbuiltins::kernel::arith::{IDIVOP, MODOP};
    let name = match s.imm.as_slice() {
        [g] if *g == MODOP as u16 => "%%",
        [g] if *g == IDIVOP as u16 => "%/%",
        _ => return false,
    };
    // (CallBuiltin: two arguments and no `g`, the call, the builtin;
    // Arith: the call, the builtin)
    let ([e, f], [se, sf]) = (t.consts.as_slice(), s.consts.as_slice()) else { return false };
    // SAFETY: the pool's live constant.
    let prim = unsafe { robigo_rtcore::Ref::from_sexp(*f, cx) };
    t.imm == [2, 0]
        && (t.fl == s.fl || t.fl | crate::ir::F_VIS == s.fl)
        && v.reads(&t.regs, &s.regs)
        && t.writes.len() == s.writes.len()
        && f == sf
        && crate::prims::prim_name(cx, prim) == Some(name)
        && {
            // SAFETY: the pools' live constants.
            let (x, y) = unsafe { (robigo_rtcore::Ref::from_sexp(*e, cx), robigo_rtcore::Ref::from_sexp(*se, cx)) };
            robigo_rtbuiltins::identical::compute_identical(cx, x, y, 0).unwrap_or(false)
        }
}

/// How deep nested functions are compared ([`compare`] inside a
/// `MkClosure`): deeper ones are counted as compared to here.
const NESTED_DEPTH: usize = 32;

/// Compare the translation `t` of closure `what`'s byte code with the
/// from-source code `s`. The two codes are walked side by side: an
/// instruction the same as the other's is a pair, its definitions paired
/// with the other's ([`Values`]); where they differ, an expected class
/// ([`expected`]) names the instructions of each it covers and the walk
/// goes on past them; a difference of no class is unexpected, the first
/// one reported. Then the pairs' jump targets, through the pairing; then
/// the code of each nested function, its byte code translated against the
/// port's compiled code, the same way. The line lists the expected classes
/// the walk passed, or says where the first unexpected difference is.
pub fn compare(cx: &Cx, what: &str, t: &super::Checked, s: &Built) -> Result<Finding, crate::cenv::Need> {
    let mut classes: Vec<(&'static str, usize)> = Vec::new();
    let mut exprs = Exprs::default();
    let r = walk(cx, &t.built, s, &mut classes, 0, &mut exprs, false)?;
    let r = match r {
        None => parts(cx, &t.parts, &mut exprs, &mut classes, 0)?,
        r => r,
    };
    let listed =
        || classes.iter().map(|(c, n)| if *n > 1 { format!("{c} x{n}") } else { (*c).to_owned() }).collect::<Vec<_>>();
    Ok(match r {
        None if classes.is_empty() => Finding::new(Verdict::Same, format!("same: {what}")),
        None => Finding::new(Verdict::Expected, format!("expected ({}): {what}", listed().join("; "))),
        Some(diff) => {
            let after = if classes.is_empty() { String::new() } else { format!(" (after {})", listed().join("; ")) };
            Finding::new(Verdict::Unexpected, format!("unexpected: {what}: {diff}{after}"))
        }
    })
}

/// An `F_LINK` instruction in the code from source `s`, described: the
/// flag marks the translation's bookkeeping only ([`unlinked`], which reads
/// the translation's code alone), so in the port's code it is a difference,
/// whatever its shape.
fn linked_from_source(s: &Built) -> Option<String> {
    let k = s.ins.iter().position(|i| i.fl & crate::ir::F_LINK != 0)?;
    Some(format!("the code from source has an F_LINK instruction at {k} (the translation's bookkeeping)"))
}

/// [`compare`]'s walk of one code (`depth` its nesting): the first
/// unexpected difference, described, or None; the expected classes passed
/// counted into `classes`.
fn walk(
    cx: &Cx,
    t: &Built,
    s: &Built,
    classes: &mut Vec<(&'static str, usize)>,
    depth: usize,
    exprs: &mut Exprs,
    part: bool,
) -> Result<Option<String>, crate::cenv::Need> {
    if let Some(d) = linked_from_source(s) {
        return Ok(Some(d));
    }
    let ((nt, laid, linked, joins_t), (ns, _, _, joins_s)) = (normalize(t, part, true), normalize(s, part, false));
    // (the translation's complex assignments kept: their inline codes are
    // the parts [`parts`] must pair)
    for n in nt.iter().filter(|n| matches!(n.op, Op::BcAssign | Op::BcAssignTop)) {
        if let Some(&plan) = n.consts.first() {
            // SAFETY: the pool's live plan.
            exprs.kept.extend(unsafe { crate::bcassign::part_exprs(cx, plan) });
        }
    }
    for _ in 0..laid {
        count(classes, "a `for` loop's step laid after its body (cmpForBody)");
    }
    for _ in 0..linked {
        count(
            classes,
            "the translation's flag for bcEval's stale INCLNKSTK entry, set, cleared or checked at the loop's step or end",
        );
    }
    let mut v = Values(HashMap::new(), joins_t, joins_s);
    let (mut skip_t, mut skip_s) = (vec![false; nt.len()], vec![false; ns.len()]);
    let mut same_as: HashMap<usize, usize> = HashMap::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut alias: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    loop {
        // (covered instructions passed; a guard's failure value is the
        // guarded call's)
        while i < nt.len() && skip_t[i] {
            if let Some(&o) = same_as.get(&i)
                && let Some(m) = nt[o].writes.first().and_then(|w| v.0.get(w)).copied()
            {
                v.define(&nt[i].writes, &[m]);
            }
            i += 1;
        }
        while j < ns.len() && skip_s[j] {
            j += 1;
        }
        if i == nt.len() && j == ns.len() {
            break;
        }
        if let (Some(a), Some(b)) = (nt.get(i), ns.get(j))
            && same(cx, &v, a, b)
        {
            v.define(&a.writes, &b.writes);
            pairs.push((i, j));
            i += 1;
            j += 1;
            continue;
        }
        let Some(c) = expected(cx, &v, &nt, &ns, i, j) else {
            return Ok(Some(differs(cx, &nt, &ns, i, j)));
        };
        count(classes, c.class);
        for &k in &c.t {
            skip_t[k] = true;
        }
        for &k in &c.s {
            skip_s[k] = true;
        }
        for &(a, b) in &c.pairs {
            v.define(&nt[a].writes, &ns[b].writes);
            pairs.push((a, b));
        }
        alias.extend(c.alias);
        same_as.extend(c.same_as);
        for (before, after) in c.renames {
            for m in v.0.values_mut() {
                if *m == before {
                    *m = after;
                }
            }
        }
    }
    // the jump targets: where each pair's lands, the next instruction of
    // a pair at or after it in each code, the same pair (or an alias)
    let mut t2s: HashMap<usize, usize> = HashMap::new();
    for &(a, b) in &pairs {
        t2s.insert(a, b);
    }
    let land = |paired: &dyn Fn(usize) -> bool, n: usize, k: usize| (k..n).find(|&x| paired(x)).unwrap_or(n);
    let paired_s: std::collections::HashSet<usize> = pairs.iter().map(|p| p.1).collect();
    let mut sorted = pairs.clone();
    sorted.sort();
    for &(a, b) in &sorted {
        let (Some(x), Some(y)) = (nt[a].target, ns[b].target) else { continue };
        let lt = land(&|k| t2s.contains_key(&k), nt.len(), x);
        let ls = land(&|k| paired_s.contains(&k), ns.len(), y);
        let to = if lt == nt.len() { ns.len() } else { t2s[&lt] };
        if to != ls && !alias.contains(&(x, y)) && !alias.contains(&(lt, ls)) {
            return Ok(Some(format!(
                "the jump at {a} (from source {b}) lands elsewhere: translated at {x}, from source at {y}; {}",
                listing(cx, &nt, &ns)
            )));
        }
    }
    // the nested functions
    for &(a, b) in &sorted {
        let (Some((bc, _)), Some((_, code))) = (nt[a].closure, ns[b].closure) else { continue };
        if depth >= NESTED_DEPTH {
            continue;
        }
        let Some(code) = code else {
            return Ok(Some(format!("the nested function at {a} is compiled by cmp.R and not by the port")));
        };
        // SAFETY: the pools' live constants: the translation's body is
        // cmp.R's byte code (MAKECLOSURE's), the port's a code object.
        let (inner_t, inner_s) = unsafe {
            if bc.typ() != robigo_heap::types::BCODESXP {
                return Ok(Some(format!("the nested function at {a}'s body is not byte code")));
            }
            match super::translate_for_check(cx, bc)? {
                Ok(mut it) => {
                    // (the port's code decoded: its slot indices are 0)
                    for i in &mut it.built.ins {
                        if matches!(i.op, Op::GetVar | Op::SetVar | Op::GetFun) {
                            i.f = 0;
                        }
                    }
                    (it, crate::code::decode(code))
                }
                Err((_, why)) => return Ok(Some(format!("the nested function at {a} is not translated: {why}"))),
            }
        };
        let mut inner = Exprs::default();
        if let Some(d) = walk(cx, &inner_t.built, &inner_s, classes, depth + 1, &mut inner, false)? {
            return Ok(Some(format!("in the nested function at {a}: {d}")));
        }
        if let Some(d) = parts(cx, &inner_t.parts, &mut inner, classes, depth + 1)? {
            return Ok(Some(format!("in the nested function at {a}: {d}")));
        }
    }
    // the promise codes: each argument's code a translated call carries
    // (MAKEPROM's), against the code the port cached on that argument
    // (`arg_code`), and a complex assignment's steps' likewise; an
    // argument that is a symbol has cmpSym's code, which the port leaves
    // to the AST (its check alone)
    // R: cmp.R:cmpCallArgs, make.promiseContext
    for &(a, b) in &sorted {
        if depth >= NESTED_DEPTH {
            break;
        }
        let mut pairs: Vec<(String, Sexp, Sexp)> = Vec::new();
        let mut own: Vec<(String, Sexp, Sexp)> = Vec::new();
        // SAFETY: the pools' live constants: a call, a VECSXP of codes, a plan.
        unsafe {
            if let (Some((_, Some(codes))), Some((call, _))) = (nt[a].prom, ns[b].prom)
                && codes.typ() == robigo_heap::types::VECSXP
            {
                let args = crate::cenv::elements(cx, call, true);
                for (k, &(arg, _)) in args.iter().enumerate().take(codes.std_len() as usize) {
                    pairs.push((format!("argument {}", k + 1), *(codes.std_data() as *const Sexp).add(k), arg));
                }
            }
            if matches!(nt[a].op, Op::BcAssign | Op::BcAssignTop)
                && matches!(ns[b].op, Op::BcAssign | Op::BcAssignTop)
                && let (Some(&x), Some(&y)) = (nt[a].consts.first(), ns[b].consts.first())
            {
                pairs.extend(crate::bcassign::code_args(cx, x, y));
                own = crate::bcassign::own_codes(cx, x, y);
                // (the expressions of its inline codes, for [`parts`])
                exprs.paired.extend(crate::bcassign::part_args(cx, x, y).into_iter().map(|(_, u, v, c)| (u, v, c)));
            }
        }
        // the steps' own index codes (a RETURN in them), walked as a
        // part's against the port's (`arg_code`'s own)
        for (what, code_t, code_s) in own {
            // SAFETY: the plans' live elements: code objects or R_NilValue.
            let (mut it, mut is) = unsafe {
                let nil = robigo_heap::types::NILSXP;
                match (code_t.typ() == nil, code_s.typ() == nil) {
                    (false, false) => (crate::code::decode(code_t), crate::code::decode(code_s)),
                    // (the port keeps every inline index code in `S_PARTS`;
                    // the translation's non-RETURN slices are in `parts`)
                    (true, _) => continue,
                    (_, true) => {
                        return Ok(Some(format!(
                            "the translation's step holds the code of {what} at {a}, the port's not"
                        )));
                    }
                }
            };
            // (slot indices: the port's are its frame's, the translation's not)
            for i in it.ins.iter_mut().chain(is.ins.iter_mut()) {
                if matches!(i.op, Op::GetVar | Op::SetVar | Op::GetFun) {
                    i.f = 0;
                }
            }
            if let Some(d) = walk(cx, &it, &is, classes, depth + 1, exprs, true)? {
                return Ok(Some(format!("in the step's own code of {what} at {a}: {d}")));
            }
        }
        for (what, bc, arg) in pairs {
            // SAFETY: as above.
            let (inner_t, inner_s) = unsafe {
                if bc.typ() != robigo_heap::types::BCODESXP || arg.typ() != robigo_heap::types::LANGSXP {
                    continue;
                }
                let Some(code) = crate::code::cached(cx, arg.aux(), crate::ir::Profile::Bc) else {
                    return Ok(Some(format!(
                        "the promise code of {what} of the call at {a} is cmp.R's, and the port has none"
                    )));
                };
                match super::translate_for_check(cx, bc)? {
                    Ok(mut it) => {
                        let mut is = crate::code::decode(code);
                        // (slot indices: a promise's code is indexed for
                        // the frame it is forced in, the translation's not)
                        for i in it.built.ins.iter_mut().chain(is.ins.iter_mut()) {
                            if matches!(i.op, Op::GetVar | Op::SetVar | Op::GetFun) {
                                i.f = 0;
                            }
                        }
                        (it, is)
                    }
                    Err((_, why)) => {
                        return Ok(Some(format!("the promise code of {what} at {a} is not translated: {why}")));
                    }
                }
            };
            let mut inner = Exprs::default();
            if let Some(d) = walk(cx, &inner_t.built, &inner_s, classes, depth + 1, &mut inner, false)? {
                return Ok(Some(format!("in the promise code of {what} of the call at {a}: {d}")));
            }
            if let Some(d) = parts(cx, &inner_t.parts, &mut inner, classes, depth + 1)? {
                return Ok(Some(format!("in the promise code of {what} of the call at {a}: {d}")));
            }
        }
    }
    Ok(None)
}

/// The codes of the arguments cmp.R compiles inline (a subassignment's
/// index, a getter's or setter's `pkg::f` head; the translation's slices of
/// its code, [`super::Checked::parts`]), each against the code the port
/// compiled for the same expression of its plan and keeps on it
/// ([`Comp::arg_code`]), walked as a promise's code is. `exprs` holds the
/// walks' complex assignments ([`Exprs`]), each part's code's among them,
/// which come before the parts inside it.
// R: cmp.R:cmpSubassignDispatch, cmpIndices, cmpSetterDispatch, cmpGetterDispatch
fn parts(
    cx: &Cx,
    parts: &[(Sexp, Sexp)],
    exprs: &mut Exprs,
    classes: &mut Vec<(&'static str, usize)>,
    depth: usize,
) -> Result<Option<String>, crate::cenv::Need> {
    if depth >= NESTED_DEPTH {
        return Ok(None);
    }
    let nil = cx.nil().sexp();
    for &(arg, code_t) in parts {
        let Some(&(_, arg_s, code_s_own)) =
            exprs.paired.iter().find(|p| p.0 == arg && p.2 != nil).or_else(|| exprs.paired.iter().find(|p| p.0 == arg))
        else {
            // (a part of a complex assignment in dead code, which the
            // translation drops as the port does: both arms of its value
            // leave, `O[[i]] <- if (c) break else return(v)` outside a
            // loop. Its code runs nowhere)
            if !exprs.kept.contains(&arg) {
                continue;
            }
            return Ok(Some(format!(
                "the inline code of the argument {} is not in a complex assignment the walk paired",
                deparsed(cx, arg)
            )));
        };
        // SAFETY: the translation's live code object and the source's
        // live call; the port's code, when there is one, a code object.
        let (mut it, mut is) = unsafe {
            let Some(code_s) = (code_s_own.typ() != robigo_heap::types::NILSXP).then_some(code_s_own).or_else(|| {
                (arg_s.typ() == robigo_heap::types::LANGSXP)
                    .then(|| crate::code::cached(cx, arg_s.aux(), crate::ir::Profile::Bc))
                    .flatten()
            }) else {
                return Ok(Some(format!(
                    "the inline code of the argument {} is cmp.R's, and the port has none",
                    deparsed(cx, arg)
                )));
            };
            (crate::code::decode(code_t), crate::code::decode(code_s))
        };
        // (slot indices: the port's are its frame's, the translation's not)
        for i in it.ins.iter_mut().chain(is.ins.iter_mut()) {
            if matches!(i.op, Op::GetVar | Op::SetVar | Op::GetFun) {
                i.f = 0;
            }
        }
        if let Some(d) = walk(cx, &it, &is, classes, depth + 1, exprs, true)? {
            return Ok(Some(format!("in the inline code of the argument {}: {d}", deparsed(cx, arg))));
        }
    }
    Ok(None)
}

/// The expressions of the complex assignments' inline codes the walks met
/// ([`parts`] pairs each part by its expression).
#[derive(Default)]
struct Exprs {
    /// The translated plans' expressions with the port's and the port
    /// step's own index code (or R_NilValue): the paired complex
    /// assignments'.
    paired: Vec<(Sexp, Sexp, Sexp)>,
    /// The translated plans' expressions: every complex assignment the
    /// translation's code keeps, paired or not.
    kept: Vec<Sexp>,
}

/// One more of expected class `c` in `classes`.
fn count(classes: &mut Vec<(&'static str, usize)>, c: &'static str) {
    match classes.iter_mut().find(|(x, _)| *x == c) {
        Some((_, n)) => *n += 1,
        None => classes.push((c, 1)),
    }
}

/// An unexpected difference at `t[i]`, `s[j]`, described for triage.
fn differs(cx: &Cx, nt: &[Norm], ns: &[Norm], i: usize, j: usize) -> String {
    // (the same instruction but for its constants: the first that differs,
    // both deparsed)
    let consts = match (nt.get(i), ns.get(j)) {
        (Some(a), Some(b)) if a.op == b.op && a.consts.len() == b.consts.len() => a
            .consts
            .iter()
            .zip(&b.consts)
            .position(|(&x, &y)| !same_consts(cx, a.op, &[x], &[y]))
            .map(|k| {
                let (x, y) = (a.consts[k], b.consts[k]);
                format!(
                    "; constant {k}: translated {}, from source {}{}",
                    deparsed(cx, x),
                    deparsed(cx, y),
                    where_differ(cx, x, y, 0).unwrap_or_default()
                )
            })
            .unwrap_or_default(),
        _ => String::new(),
    };
    format!(
        "at {i} (from source {j}): translated {}; from source {}{consts}{}",
        show(cx, nt.get(i)),
        show(cx, ns.get(j)),
        listing(cx, nt, ns)
    )
}

/// Where constants `x` and `y` differ ([`same_consts`]'s `identical()`), for
/// the report: the path down lists and calls to the first parts that do,
/// with their types (and attributes); none when they are the same.
fn where_differ(cx: &Cx, x: Sexp, y: Sexp, depth: usize) -> Option<String> {
    use robigo_heap::types::{LANGSXP, LISTSXP, VECSXP};
    if same_consts(cx, Op::LdConst, &[x], &[y]) {
        return None;
    }
    // SAFETY: the pools' live constants and their live parts.
    unsafe {
        let (tx, ty) = (x.typ(), y.typ());
        let top = format!(
            " (differing at depth {depth}: types {tx} and {ty}{})",
            if x.attrib_raw() == cx.nil().sexp() && y.attrib_raw() == cx.nil().sexp() {
                ""
            } else {
                ", with attributes"
            }
        );
        if tx != ty || depth > 16 {
            return Some(top);
        }
        let parts = |v: Sexp| -> Vec<Sexp> {
            match v.typ() {
                VECSXP => (0..v.std_len() as usize).map(|i| *(v.std_data() as *const Sexp).add(i)).collect(),
                LISTSXP | LANGSXP => {
                    let mut out = Vec::new();
                    let mut n = v;
                    while n != cx.nil().sexp() && out.len() < 1000 {
                        out.push(n.car());
                        n = n.cdr();
                    }
                    out
                }
                _ => Vec::new(),
            }
        };
        let (px, py) = (parts(x), parts(y));
        if px.len() != py.len() || px.is_empty() {
            return Some(top);
        }
        Some(
            px.iter()
                .zip(&py)
                .enumerate()
                .find_map(|(i, (&a, &b))| where_differ(cx, a, b, depth + 1).map(|w| format!(" [{i}]{w}")))
                .unwrap_or(top),
        )
    }
}

/// Constant `c` deparsed on one line as `dput()` would ("all"), its first
/// 300 characters.
fn deparsed(cx: &Cx, c: Sexp) -> String {
    use crate::deparse::{DIGITS17, KEEPINTEGER, KEEPNA, NICE_NAMES, SHOWATTRIBUTES};
    // SAFETY: the pools' live constant.
    let r = unsafe { robigo_rtcore::Ref::from_sexp(c, cx) };
    // (the options deparse can take for this constant)
    let d = [KEEPINTEGER | SHOWATTRIBUTES | KEEPNA | DIGITS17 | NICE_NAMES, KEEPINTEGER | KEEPNA | DIGITS17, 0]
        .into_iter()
        .find_map(|o| crate::deparse::deparse1line(cx, r, false, o).ok())
        .unwrap_or_default();
    format!("{{{}}}", String::from_utf8_lossy(&d).chars().take(300).collect::<String>())
}

/// Both codes listed, one line each, under ROBIGO_BC_CROSSCHECK_DUMP.
fn listing(cx: &Cx, nt: &[Norm], ns: &[Norm]) -> String {
    let mut out = String::new();
    if robigo_inputs::var_os("ROBIGO_BC_CROSSCHECK_DUMP").is_some() {
        for j in 0..nt.len().max(ns.len()) {
            out.push_str(&format!("\n    {j}: {} | {}", show(cx, nt.get(j)), show(cx, ns.get(j))));
        }
    }
    out
}

/// One normalized instruction, for the report: a symbol constant by its
/// name, a loaded constant deparsed.
fn show(cx: &Cx, x: Option<&Norm>) -> String {
    let Some(x) = x else { return "the end".to_owned() };
    let syms = x
        .consts
        .iter()
        .filter_map(|&c| {
            // SAFETY: the pools' live constants.
            let r = unsafe { robigo_rtcore::Ref::from_sexp(c, cx) };
            if let Some(s) = r.as_sym() {
                return Some(format!(" `{}`", String::from_utf8_lossy(s.name_bytes())));
            }
            if matches!(r.sexptype(), robigo_heap::types::BUILTINSXP | robigo_heap::types::SPECIALSXP) {
                return crate::prims::prim_name(cx, r).map(|n| format!(" .Primitive({n})"));
            }
            (x.op == Op::LdConst).then(|| {
                let d = crate::deparse::deparse1line(cx, r, false, 0).unwrap_or_default();
                format!(" {{{}}}", String::from_utf8_lossy(&d).chars().take(40).collect::<String>())
            })
        })
        .collect::<String>();
    format!(
        "{:?} fl {:#x} regs {:?} writes {:?} imm {:?} consts {}{} target {:?}",
        x.op,
        x.fl,
        x.regs,
        x.writes,
        x.imm,
        x.consts.len(),
        syms,
        x.target
    )
}

/// A line of the report. The conformance runner's parallel cases append to
/// one file: `writeln!` on an unbuffered `File` wrote the record and its
/// newline apart, another process's record landed between them, and two
/// lines merged into one (rt-ci counted 87,318 closures compared instead of
/// 97,485 with 24 jobs). So the whole record, newline and DUMP lines
/// included, is written under the file's exclusive lock: a short write's
/// remainder still follows it at once. A record that cannot be written
/// leaves `<report>.lost` (an empty file, which a full disk still allows),
/// which rt-ci's check of the report fails on whatever case lost it, and
/// is said on stderr; when even that cannot be made, the stderr line says
/// "record lost", which the conformance runner fails the run on.
/// The start of the stderr line that says a record is gone: neither the
/// report nor `<report>.lost` could be written. The conformance runner fails
/// the run on it (robigo-conformance's `UNWRITTEN_REPORT`, the same string;
/// robigo-rtapi's tests/conformance.rs ties the two together end to end).
pub const RECORD_LOST: &str = "robigo: bc crosscheck: record lost:";

/// [`RECORD_LOST`]'s whole line: the paths and why each write failed.
fn record_lost_line(
    report: &std::ffi::OsStr,
    e: &std::io::Error,
    lost: &std::ffi::OsStr,
    e2: &std::io::Error,
) -> String {
    format!(
        "{RECORD_LOST} cannot write the report {} ({e}) nor {} ({e2})",
        report.to_string_lossy(),
        lost.to_string_lossy()
    )
}

pub fn report(line: &str) {
    match robigo_inputs::var_os("ROBIGO_BC_CROSSCHECK_REPORT") {
        Some(p) => {
            let mut record = String::with_capacity(line.len() + 1);
            record.push_str(line);
            record.push('\n');
            let written = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), &p, false)
                .and_then(|mut f| {
                    f.lock()?;
                    let r = f.write_all(record.as_bytes());
                    let _ = f.unlock();
                    r
                });
            if let Err(e) = written {
                let mut lost = p.clone();
                lost.push(".lost");
                match robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), &lost, false) {
                    Ok(_) => eprintln!("robigo: bc crosscheck: cannot write the report {}: {e}", p.to_string_lossy()),
                    // neither file: only this line says the record is gone,
                    // and the conformance runner fails the run on it
                    // (robigo-conformance's UNWRITTEN_REPORT)
                    Err(e2) => eprintln!("{}", record_lost_line(&p, &e, &lost, &e2)),
                }
            }
        }
        None => eprintln!("robigo: bc crosscheck: {line}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lost_record_says_so_with_the_runners_marker() {
        let e = std::io::Error::from_raw_os_error(20);
        let line = super::record_lost_line("/x/report".as_ref(), &e, "/x/report.lost".as_ref(), &e);
        assert!(line.starts_with(super::RECORD_LOST), "{line}");
        assert!(line.contains("/x/report.lost"), "{line}");
    }

    use super::*;

    fn ins(op: Op, a: u16, b: u16, g: u16) -> Ins {
        let mut i = Ins::new(op);
        (i.a, i.b, i.g) = (a, b, g);
        i
    }

    fn jmp(to: usize) -> Ins {
        let mut i = Ins::new(Op::Jmp);
        i.set_target(to);
        i
    }

    #[test]
    fn an_f_link_instruction_from_source_is_a_difference() {
        let built = |ins: Vec<Ins>| Built {
            ins,
            consts: Vec::new(),
            nregs: 4,
            max_depth: 0,
            profile: crate::ir::Profile::Bc,
            locals: Vec::new(),
            nsites: 0,
            ppk: Vec::new(),
        };
        let mut flag = ins(Op::LdConst, 3, 0, 0);
        assert_eq!(linked_from_source(&built(vec![flag, ins(Op::Ret, 0, 1, 0)])), None);
        let plain = built(vec![ins(Op::Nop, 0, 0, 0), flag, ins(Op::Ret, 0, 1, 0)]);
        flag.fl |= crate::ir::F_LINK;
        let linked = built(vec![ins(Op::Nop, 0, 0, 0), flag, ins(Op::Ret, 0, 1, 0)]);
        let got = linked_from_source(&linked);
        assert!(got.is_some_and(|d| d.contains("F_LINK instruction at 1")));
        // the comparison's walk reports it: the translation's flag is its
        // bookkeeping, the code from source's a difference
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        let walked = |t: &Built, s: &Built| {
            let mut exprs = Exprs { paired: Vec::new(), kept: Vec::new() };
            walk(cx, t, s, &mut Vec::new(), 0, &mut exprs, false).ok().flatten()
        };
        assert_eq!(walked(&plain, &plain), None);
        assert!(walked(&plain, &linked).is_some_and(|d| d.contains("F_LINK instruction at 1")));
    }

    /// The register and the visibility a way out from 0 returns.
    fn out(code: &[Ins]) -> Option<(u16, u16)> {
        exit(code, 0).map(|(r, vis, _, _)| (r, vis))
    }

    #[test]
    fn a_way_out_reads_its_value_through_moves_and_clears() {
        // a Clear of the value returned: no value of the code before
        assert_eq!(out(&[jmp(1), ins(Op::Clear, 1, 0, 0), ins(Op::Ret, 0, 1, 0)]), None);
        assert_eq!(out(&[ins(Op::ClearRange, 0, 2, 0), ins(Op::Ret, 0, 1, 0)]), None);
        // of another register, or past the range's end: the value
        assert_eq!(out(&[jmp(1), ins(Op::Clear, 2, 0, 0), ins(Op::Ret, 0, 1, 0)]), Some((1, 0)));
        assert_eq!(out(&[ins(Op::ClearRange, 0, 1, 0), ins(Op::Ret, 0, 1, 0)]), Some((1, 0)));
        // a Move's source read before a Clear of it: the source's value
        let moved = [ins(Op::Move, 3, 1, 0), ins(Op::Clear, 1, 0, 0), ins(Op::Ret, 0, 3, 0)];
        assert_eq!(out(&moved), Some((1, 0)));
        // a Move of a register cleared before it: none
        let cleared = [ins(Op::Clear, 1, 0, 0), ins(Op::Move, 3, 1, 0), ins(Op::Ret, 0, 3, 0)];
        assert_eq!(out(&cleared), None);
        // anything else on the way: no way out
        assert_eq!(out(&[ins(Op::GetVar, 1, 0, 0), ins(Op::Ret, 0, 1, 0)]), None);
    }

    #[test]
    fn a_way_out_leaves_the_last_visibility_set() {
        assert_eq!(out(&[ins(Op::SetVis, 0, 0, 0), ins(Op::Ret, 0, 1, 0)]), Some((1, 2)));
        assert_eq!(out(&[ins(Op::SetVis, 0, 0, 1), jmp(2), ins(Op::Ret, 0, 1, 0)]), Some((1, 1)));
        // the Ret's own visibility sets it last
        assert_eq!(out(&[ins(Op::SetVis, 0, 0, 1), ins(Op::Ret, 0, 1, 2)]), Some((1, 2)));
        // a Return keeps it
        assert_eq!(out(&[ins(Op::Return, 0, 4, 0)]), Some((4, 0)));
    }

    #[test]
    fn joins_past_the_depth_cap_are_different() {
        // join j joins join j - 1 and a plain value: two codes' chains of
        // the same shape are the same below the cap, different past it
        // (their numbers are each code's own)
        let chain = |n: u32| -> Vec<Vec<u32>> {
            (0..n).map(|j| if j == 0 { vec![1, 2] } else { vec![JOIN | (j - 1), 3] }).collect()
        };
        let both = |n: u32| Values(HashMap::new(), chain(n), chain(n));
        assert!(both(10).read(JOIN | 9, JOIN | 9, 0));
        assert!(!both(70).read(JOIN | 69, JOIN | 69, 0));
        // below the cap, what they join decides
        let mut other = chain(10);
        other[0] = vec![1, 4];
        assert!(!Values(HashMap::new(), chain(10), other).read(JOIN | 9, JOIN | 9, 0));
    }

    #[test]
    fn a_join_one_code_has_is_the_others_value_when_every_path_is() {
        // the translation's join 0 of its definitions 1 and 2, the port's
        // plain 7
        let mut v = Values(HashMap::from([(1, 7), (2, 7)]), vec![vec![1, 2]], Vec::new());
        assert!(v.read(JOIN, 7, 0));
        assert!(!v.read(JOIN, 8, 0));
        // one path's value is another
        v.0.insert(2, 8);
        assert!(!v.read(JOIN, 7, 0));
        // the port's join of the translation's plain value, alike
        let v = Values(HashMap::from([(5, 7)]), Vec::new(), vec![vec![7, 7]]);
        assert!(v.read(5, JOIN, 0));
        let v = Values(HashMap::from([(5, 7)]), Vec::new(), vec![vec![7, 9]]);
        assert!(!v.read(5, JOIN, 0));
    }

    #[test]
    fn a_way_out_is_a_ret_or_a_return() {
        // cmp.R's RETURN ends the code, its RETURNJMP searches for a
        // function's context: they differ in a loop compiled at top level
        let way = |code: &[Ins]| exit(code, 0).map(|e| e.3);
        assert_eq!(way(&[jmp(1), ins(Op::Ret, 0, 1, 0)]), Some(Op::Ret));
        assert_eq!(way(&[jmp(1), ins(Op::Return, 0, 1, 0)]), Some(Op::Return));
    }
}
