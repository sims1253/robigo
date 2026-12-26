//! Hot loops in `Eval` code, continued as byte code.
//!
//! GNU R's JIT compiles a closure outside the global environment at its
//! second call at the earliest, and a top-level loop only in the global
//! environment: a loop in `local()`, in a function a function made, or in
//! code `eval` runs in an environment of its own is interpreted, however
//! long it runs. Which profile runs a loop shows in `sys.calls()`, S3
//! dispatch, promises' records and the like, so only a loop where none of
//! those can happen may change its profile: every function it calls is one
//! of [`allowed`]'s base primitives, and every variable it reads holds an
//! atomic vector without a class. Those functions make only such vectors
//! from such vectors, so this holds until the loop ends.
//!
//! One back-edge in [`PERIOD`] looks at its loop ([`tick`], [`enter`]). The
//! switch is at an iteration boundary, where the loop's whole state is its
//! variables and, for `for`, the rest of the sequence: the rest is compiled
//! as a loop of its own. `error()` and `warning()` still report the
//! function's call, as from the AST ([`crate::vm::exec_as_eval`]).
//!
//! R code that a warning or an interrupt runs in the middle of the loop
//! could rebind an operator or give a variable a class, so a loop under a
//! calling handler stays ([`crate::conditions::may_call_back`]).
//!
//! Not kept: a finalizer that does the same, at whichever collection runs
//! it, is seen by byte code's rules.

use crate::code::View;
use crate::ir::{Op, R_CODE, R_ENV, Reg};
use crate::prims;
use crate::vm::Act;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Lookup, RResult, RawBinding, Ref, Root, Sexp, View as V};

/// Back-edges of `Eval` code between two looks (a power of two).
const PERIOD: u32 = 256;
/// The fewest iterations left that pay for a compile.
const MIN_LEFT: usize = 256;
// (a shorter rest ends within a period: `enter` sets the next look by it)
const _: () = assert!(MIN_LEFT <= PERIOD as usize);

/// The state of an isolate's looks.
#[derive(Default)]
pub struct State {
    /// `Eval` back-edges since the start.
    ticks: std::cell::Cell<u32>,
    /// The back-edge the last look is at.
    at: std::cell::Cell<usize>,
    /// Loops whose code can never qualify, by (stamp, pc): direct-mapped.
    rejected: std::cell::Cell<[(u64, u32); 8]>,
}

/// Counts the back-edge at `pc`; whether to look at the loop, which then waits
/// in [`State::at`] for [`back_edge`].
// (a test and a return in the VM loop: a call there shapes the loop's code)
#[inline(always)]
pub fn tick(cx: &Cx, pc: usize) -> bool {
    let st = &prims::state(cx).eval_tier;
    let n = st.ticks.get().wrapping_add(1);
    st.ticks.set(n);
    let look = n & (PERIOD - 1) == 0;
    if look {
        st.at.set(pc);
    }
    look
}

/// The look at the back-edge [`tick`] stopped `act` at: where the code goes on.
#[cold]
#[inline(never)]
#[allow(unsafe_code)]
pub fn back_edge(cx: &mut Cx, act: &Act) -> RResult<usize> {
    let pc = prims::state(cx).eval_tier.at.get();
    // SAFETY: the activation's rooted code, of which `pc` is an instruction.
    let (v, target) = unsafe {
        let v = View::of(act.obj(R_CODE));
        let target = v.at(pc).target();
        (v, target)
    };
    crate::vm::pp_point(cx, act, &v, pc);
    Ok(enter(cx, act, target)?.unwrap_or(target))
}

/// Why a loop stays where it is.
enum No {
    /// Its code does not qualify, and never will.
    Never,
    /// Not now: a variable's value, or too little left.
    Now,
}

/// The base primitives a loop may call: they run no R code and give an
/// unclassed atomic vector (or NULL) for such arguments.
fn allowed(name: &[u8]) -> bool {
    matches!(
        name,
        b"+" | b"-"
            | b"*"
            | b"/"
            | b"^"
            | b"%%"
            | b"%/%"
            | b"=="
            | b"!="
            | b"<"
            | b">"
            | b"<="
            | b">="
            | b"!"
            | b"&"
            | b"|"
            | b"&&"
            | b"||"
            | b"("
            | b"{"
            | b"if"
            | b"for"
            | b"while"
            | b"repeat"
            | b"break"
            | b"next"
            | b":"
            | b"["
            | b"[["
            | b"c"
            | b"length"
            | b"sum"
            | b"max"
            | b"min"
            | b"abs"
            | b"sqrt"
            | b"exp"
            | b"floor"
            | b"ceiling"
            | b"sin"
            | b"cos"
            | b"tan"
            | b"seq_len"
            | b"seq_along"
            | b"is.na"
            | b"as.integer"
            | b"as.double"
            | b"as.numeric"
    )
}

/// The symbols a loop reads, writes and calls.
#[derive(Default)]
struct Names {
    reads: Vec<Sexp>,
    writes: Vec<Sexp>,
    calls: Vec<Sexp>,
    /// Inside an assignment's target, whose indices run as byte code of
    /// their own: `warning()` there (`as.integer`'s of a string) would not
    /// report the assignment.
    in_target: bool,
}

fn add(v: &mut Vec<Sexp>, s: Sexp) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn plain(x: Ref<'_>) -> bool {
    matches!(x.sexptype(), NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP) && !x.is_object()
}

/// Collects `e`'s names; false when something in it is not allowed.
fn scan<'g>(cx: &'g Cx, e: Ref<'g>, n: &mut Names) -> bool {
    match e.sexptype() {
        SYMSXP => {
            // (`...`, `..1` and the empty argument)
            let ok = e != cx.missing_arg() && !e.as_sym().is_some_and(|s| s.name(cx).bytes().starts_with(b".."));
            add(&mut n.reads, e.sexp());
            ok
        }
        LANGSXP => {
            let c = e.as_cons().expect("robigo: a call is a cons");
            let Some(f) = c.car().as_sym() else { return false };
            let mut args = Vec::new();
            let mut a = c.cdr();
            while let Some(p) = a.as_cons() {
                if p.tag() != cx.nil() {
                    return false;
                }
                args.push(p.car());
                a = p.cdr();
            }
            add(&mut n.calls, c.car().sexp());
            match (f.name(cx).bytes(), &args[..]) {
                // (the byte code's calls are `<-`'s, which a warning shows)
                (b"=", &[target, _]) if target.sexptype() != SYMSXP => false,
                (b"<-" | b"=", &[target, value]) => scan(cx, value, n) && scan_target(cx, target, n),
                (b"for", &[var, seq, body]) if var.sexptype() == SYMSXP => {
                    add(&mut n.writes, var.sexp());
                    scan(cx, seq, n) && scan(cx, body, n)
                }
                (b"while", &[_, _]) | (b"repeat", &[_]) | (b"if", &[_, _] | &[_, _, _]) => {
                    args.iter().all(|&a| scan(cx, a, n))
                }
                (b"break" | b"next", args) => args.is_empty(),
                (b"for" | b"while" | b"repeat" | b"if", _) => false,
                (b"[", &[x, ref idx @ ..]) => scan(cx, x, n) && scan_index(cx, idx, n),
                (name, _) if n.in_target && name.starts_with(b"as.") => false,
                (name, args) => allowed(name) && args.iter().all(|&a| scan(cx, a, n)),
            }
        }
        _ => plain(e),
    }
}

/// The indices of `[`, which may be empty.
fn scan_index<'g>(cx: &'g Cx, idx: &[Ref<'g>], n: &mut Names) -> bool {
    idx.iter().all(|&a| a == cx.missing_arg() || scan(cx, a, n))
}

/// The target of an assignment: `x`, `x[...]` or `x[[...]]`.
fn scan_target<'g>(cx: &'g Cx, t: Ref<'g>, n: &mut Names) -> bool {
    if t.sexptype() == SYMSXP {
        add(&mut n.writes, t.sexp());
        return true;
    }
    let Some(c) = t.as_cons().filter(|_| t.sexptype() == LANGSXP) else { return false };
    let Some(x) = c.cdr().as_cons() else { return false };
    if !matches!(c.car().as_sym().map(|f| f.name(cx).bytes()), Some(b"[" | b"[[")) || x.car().sexptype() != SYMSXP {
        return false;
    }
    // (an index may hold an assignment, with a target of its own)
    let outer = std::mem::replace(&mut n.in_target, true);
    let ok = scan(cx, t, n);
    n.in_target = outer;
    if !ok {
        return false;
    }
    // the assignment function, looked up too
    let syms = &prims::state(cx).syms;
    let one = c.car().sexp() == syms.subset;
    add(&mut n.calls, if one { syms.subassign } else { syms.subassign2 });
    add(&mut n.writes, x.car().sexp());
    true
}

/// Whether the loop's functions are base's and its variables hold plain
/// values, each written one bound in the frame `rho` and writable.
#[allow(unsafe_code)]
fn holds(cx: &Cx, n: &Names, rho: Sexp) -> bool {
    n.calls.iter().all(|&f| crate::native_jit::base_guard_ok(cx, f, rho))
        && n.reads.iter().all(|&s| {
            // SAFETY: an immortal symbol and the activation's environment.
            match unsafe { cx.var_lookup_raw(s, rho) } {
                RawBinding::Scalar(_) => true,
                // SAFETY: a live value.
                b => crate::bcassign::forced_value(cx, b).is_some_and(|v| plain(unsafe { Ref::from_sexp(v, cx) })),
            }
        })
        && n.writes.iter().all(|&s| {
            // SAFETY: as above.
            let (s, rho) = unsafe { (Ref::from_sexp(s, cx), Ref::from_sexp(rho, cx)) };
            let (Some(s), V::Env(rho)) = (s.as_sym(), rho.view()) else { return false };
            matches!(cx.frame_binding(rho, s), Lookup::Bound(b) if !b.is_active(cx) && !b.is_locked(cx))
        })
}

/// Where a `for` loop stands: `left` elements from `next` of the object in
/// `reg`.
struct Rest {
    reg: Reg,
    next: usize,
    left: usize,
    /// Whether byte code can take the elements ([`rest_vector`]).
    plain: bool,
}

/// Reads `for_prep`'s registers from `a` ([`crate::compile::FOR_STATE`]).
#[allow(unsafe_code)]
fn rest(cx: &Cx, act: &Act, a: Reg) -> Option<Rest> {
    let real = |r: Reg| act.get(r).as_real().map(|x| x as usize);
    let (i, n) = (real(a + 1)?, real(a + 2)?);
    let compact = act.get(a + 5).as_object().filter(|&s| s != cx.nil().sexp());
    let (reg, next, left) = match compact {
        Some(s) if act.obj(a) != s => {
            // SAFETY: the compact sequence `for_prep` keeps there.
            let len = unsafe { robigo_rtcore::altrep::own::own_len(s) };
            let next = real(a + 6)? + i;
            (a + 5, next, len.checked_sub(next)?)
        }
        _ => (a, i, n.checked_sub(i)?),
    };
    // SAFETY: a register's object is live.
    let x = unsafe { Ref::from_sexp(act.obj(reg), cx) };
    Some(Rest { reg, next, left, plain: plain(x) && (reg == a + 5 || !x.is_altrep()) })
}

/// The elements `r` says are left, as a vector of their own.
#[allow(unsafe_code)]
fn rest_vector(cx: &mut Cx, act: &Act, r: &Rest, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    let seq = act.obj(r.reg);
    // SAFETY: a live sequence.
    let (t, altrep) = unsafe { (seq.typ(), seq.is_altrep()) };
    if altrep {
        use robigo_rtcore::altrep::own::{OwnClass, compact_info};
        // SAFETY: a compact sequence ([`rest`]).
        let (_, n1, inc) = unsafe { compact_info(seq) };
        // (compact too, and of the same type: it may be longer than memory)
        let class = if t == INTSXP { OwnClass::CompactIntseq } else { OwnClass::CompactRealseq };
        return cx.compact_unserialize(class, r.left, n1 + inc * r.next as f64, inc, out);
    }
    cx.build(out, |cx| {
        let v = cx.alloc_vector_raw(t, r.left)?;
        let seq = act.obj(r.reg);
        // SAFETY: a fresh vector of `left` elements of the sequence's type,
        // and the live sequence, `next + left` long, neither an ALTREP.
        unsafe {
            if t == STRSXP {
                for k in 0..r.left {
                    v.set_elt(k, *(seq.std_data() as *const Sexp).add(r.next + k));
                }
            } else {
                let size = match t {
                    LGLSXP | INTSXP => 4,
                    REALSXP => 8,
                    CPLXSXP => 16,
                    _ => 1,
                };
                std::ptr::copy_nonoverlapping(seq.std_data().add(r.next * size), v.std_data(), r.left * size);
            }
            Ok(Ref::from_sexp(v, cx))
        }
    })
}

/// The back-edge to `head` of the running `Eval` code: its loop run to the
/// end as byte code if it qualifies, and then where the code goes on (the
/// loop's end); None when the loop goes on as it is.
#[cold]
#[inline(never)]
#[allow(unsafe_code)]
fn enter(cx: &mut Cx, act: &Act, head: usize) -> RResult<Option<usize>> {
    let st = prims::state(cx);
    // SAFETY: the activation's rooted code.
    let (v, stamp) = unsafe { (View::of(act.obj(R_CODE)), crate::code::stamp(act.obj(R_CODE))) };
    if st.forced.is_some()
        || st.jit.get().level <= 0
        || st.jit.get().disable_bytecode
        || !st.native_jit_cfg.get().loops
        || st.materialize.get()
        || st.frame_profile_active.get()
        || st.witness.is_some()
        || cx.any_debug_or_fun_trace()
        || cx.any_rtrace()
        || !cx.ast_resume_is_current(stamp)
    {
        return Ok(None);
    }
    let key = (stamp, head as u32);
    let slot = (stamp as usize ^ head) & 7;
    if st.eval_tier.rejected.get()[slot] == key {
        return Ok(None);
    }
    // SAFETY: a back-edge's target is an instruction of the code, after its
    // loop's `Loop` (`Comp::loop_begin`; `Eval` code always has one).
    let (lp, first) = unsafe { (v.at(head - 1), v.at(head)) };
    if lp.op != Op::Loop {
        return Ok(None);
    }
    let rest = if first.op == Op::ForStep {
        match rest(cx, act, first.a) {
            Some(r) if r.left < MIN_LEFT => {
                // too few left, and never more: look again at the first
                // back-edge after the loop's own `left`, likely an outer
                // loop's
                st.eval_tier.ticks.set(PERIOD - 1 - r.left as u32);
                return Ok(None);
            }
            Some(r) if r.plain => Some(r),
            _ => return Ok(None),
        }
    } else {
        None
    };
    let left = cx.scope(|cx, s| {
        // SAFETY: the loop's call, a constant of the rooted code.
        let call = s.root(cx, unsafe { Ref::from_sexp(v.k(lp.e), cx) });
        let mut names = Names::default();
        if !scan(cx, call.bind(cx), &mut names) {
            return Ok(Err(No::Never));
        }
        if !holds(cx, &names, act.rho()) || crate::conditions::may_call_back(cx)? {
            return Ok(Err(No::Now));
        }
        let call = match &rest {
            None => call,
            Some(r) => {
                let seq = s.capture(cx, |cx, o| rest_vector(cx, act, r, o))?;
                s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        // for (var in <the rest>) body
                        let c = call.bind(cx).as_cons().unwrap();
                        let var = c.cdr().as_cons().unwrap();
                        let body = var.cdr().as_cons().unwrap().cdr().as_cons().unwrap().car();
                        let tail = cx.cons(body, cx.nil())?;
                        let tail = cx.cons(seq.bind(cx), tail)?;
                        let tail = cx.cons(var.car(), tail)?;
                        cx.lcons(c.car(), tail)
                    })
                })?
            }
        };
        let rho: Root<'_> = act.root(R_ENV);
        let Some(code) = crate::compile::compile_loop_pure(cx, call, rho)? else { return Ok(Err(No::Never)) };
        // SAFETY: the compile's fresh code, rooted at once; the rooted
        // environment; an empty out slot of this scope.
        unsafe {
            let code = s.root(cx, Ref::from_sexp(code, cx));
            let depth = cx.eval_depth();
            let out = s.out(cx);
            let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut robigo_rtcore::Slot).unwrap();
            crate::vm::exec_as_eval(cx, code.bind(cx).sexp(), act.rho(), slot)?;
            cx.set_eval_depth(depth);
        }
        Ok(Ok(()))
    })?;
    match left {
        Ok(()) => Ok(Some(lp.target())),
        Err(no) => {
            if matches!(no, No::Never) {
                let r = &prims::state(cx).eval_tier.rejected;
                let mut t = r.get();
                t[slot] = key;
                r.set(t);
            }
            Ok(None)
        }
    }
}
