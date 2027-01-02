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
//! R code that a warning, an interrupt, a finalizer, or a front-end event
//! runs in the middle of the loop could rebind an operator or give a variable
//! a class, so a loop under a calling handler, `warning.expression`, active
//! finalizers, or pending front-end events stays interpreted.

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
/// Maximum elements / bytes copied by [`rest_vector`] for a non-compact
/// standard sequence (compact sequences are O(1) and uncapped).
const MAX_REST_ELEMS: usize = 65_536;
const MAX_REST_BYTES: usize = 512 * 1024;
/// Bounded direct-mapped cache of compiled `Eval` loop code objects (power of
/// two), keyed by `(stamp, head)` so repeated `eval(ex, e)` runs reuse one
/// code object and stamp without leaking `FeedbackVector` or JIT cache entries.
const CACHE_SIZE: usize = 64;

struct CacheEntry {
    stamp: u64,
    head: u32,
    code: robigo_rtcore::Global,
}

/// The state of an isolate's looks.
#[derive(Default)]
pub struct State {
    /// `Eval` back-edges since the start.
    ticks: std::cell::Cell<u32>,
    /// The back-edge the last look is at.
    at: std::cell::Cell<usize>,
    /// Loops whose code can never qualify, by (stamp, pc): direct-mapped.
    rejected: std::cell::Cell<[(u64, u32); 8]>,
    /// Compiled `Bc` code objects for taken-over `Eval` loops, rooted via
    /// `Global` and evicted cleanly on collision.
    compiled: std::cell::RefCell<Vec<Option<CacheEntry>>>,
    /// Number of fresh loop compilations performed (diagnostic / tests).
    compiles: std::cell::Cell<u64>,
}

pub(crate) fn compile_count(cx: &Cx) -> u64 {
    prims::state(cx).eval_tier.compiles.get()
}

/// Whether any cached `eval_tier` code object reads `name` via `Op::GetVar`
/// (diagnostic for tests verifying constant folding of `T`/`F`/`pi`).
#[allow(unsafe_code)]
pub(crate) fn cached_reads_sym(cx: &Cx, name: &[u8]) -> bool {
    let c = prims::state(cx).eval_tier.compiled.borrow();
    for entry in c.iter().flatten() {
        let code = entry.code.bind(cx).sexp();
        // SAFETY: `code` is a live rooted code object held by `Global`.
        unsafe {
            let v = View::of(code);
            for pc in 0..v.nins {
                let ins = v.at(pc);
                if ins.op == Op::GetVar
                    && Ref::from_sexp(v.k(ins.e), cx).as_sym().is_some_and(|s| s.name_bytes() == name)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Counts the back-edge at `pc`; whether to look at the loop, which then waits
/// in [`State::at`] for [`back_edge`].
///
/// Kept `#[cold]` and `#[inline(never)]` so `prims::state(cx)` and its panic
/// edge stay out of `vm::run`'s frame and register allocation (only `Eval`
/// loops hit this branch; `Bc` and `AsEval` loops never call it).
#[cold]
#[inline(never)]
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
    has_complex_assign: bool,
    max_depth: i32,
}

fn add(v: &mut Vec<Sexp>, s: Sexp) {
    if !v.contains(&s) {
        v.push(s);
    }
}

fn plain(x: Ref<'_>) -> bool {
    matches!(x.sexptype(), NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP)
        && !x.is_object()
        && !x.is_s4()
        && !x.needs_rooted_altrep()
}

/// Ordinary variable symbol: not missing, not `...`, not `..N` (`DDVAL`), and
/// not `..*`.
#[allow(unsafe_code)]
fn is_plain_sym(cx: &Cx, e: Ref<'_>) -> bool {
    e.sexptype() == SYMSXP
        && e != cx.missing_arg()
        && e.sexp() != prims::state(cx).syms.dots
        // SAFETY: `e` is a live SYMSXP.
        && unsafe { e.sexp().gp() } & robigo_rtcore::DDVAL == 0
        && !e.as_sym().is_some_and(|s| s.name(cx).bytes().starts_with(b".."))
}

/// Collects `e`'s names; false when something in it is not allowed.
fn scan<'g>(cx: &'g Cx, e: Ref<'g>, n: &mut Names) -> bool {
    scan_at(cx, e, n, 0) && !n.writes.iter().any(|w| n.calls.contains(w))
}

fn scan_at<'g>(cx: &'g Cx, e: Ref<'g>, n: &mut Names, depth: i32) -> bool {
    match e.sexptype() {
        SYMSXP => {
            // (`...`, `..1` and the empty argument)
            let ok = is_plain_sym(cx, e);
            add(&mut n.reads, e.sexp());
            ok
        }
        LANGSXP => {
            let d = depth + 1;
            if d > n.max_depth {
                n.max_depth = d;
            }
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
                (b"<-" | b"=", &[target, value]) => scan_at(cx, value, n, d) && scan_target(cx, target, n, d),
                (b"for", &[var, seq, body]) if is_plain_sym(cx, var) => {
                    add(&mut n.writes, var.sexp());
                    scan_at(cx, seq, n, d) && scan_at(cx, body, n, d)
                }
                (b"while", &[_, _]) | (b"repeat", &[_]) | (b"if", &[_, _] | &[_, _, _]) => {
                    args.iter().all(|&a| scan_at(cx, a, n, d))
                }
                (b"break" | b"next", args) => args.is_empty(),
                (b"for" | b"while" | b"repeat" | b"if", _) => false,
                (b"[", &[x, ref idx @ ..]) => scan_at(cx, x, n, d) && scan_index(cx, idx, n, d),
                (name, args) => allowed(name) && args.iter().all(|&a| scan_at(cx, a, n, d)),
            }
        }
        _ => plain(e),
    }
}

/// The indices of `[`, which may be empty.
fn scan_index<'g>(cx: &'g Cx, idx: &[Ref<'g>], n: &mut Names, depth: i32) -> bool {
    idx.iter().all(|&a| a == cx.missing_arg() || scan_at(cx, a, n, depth))
}

/// The target of an assignment: `x`, `x[...]` or `x[[...]]`.
fn scan_target<'g>(cx: &'g Cx, t: Ref<'g>, n: &mut Names, depth: i32) -> bool {
    if t.sexptype() == SYMSXP {
        if !is_plain_sym(cx, t) {
            return false;
        }
        add(&mut n.writes, t.sexp());
        return true;
    }
    let Some(c) = t.as_cons().filter(|_| t.sexptype() == LANGSXP) else { return false };
    let Some(x) = c.cdr().as_cons() else { return false };
    if !matches!(c.car().as_sym().map(|f| f.name(cx).bytes()), Some(b"[" | b"[[")) || !is_plain_sym(cx, x.car()) {
        return false;
    }
    if !scan_at(cx, t, n, depth) {
        return false;
    }
    // the assignment function, looked up too
    let syms = &prims::state(cx).syms;
    let one = c.car().sexp() == syms.subset;
    add(&mut n.calls, if one { syms.subassign } else { syms.subassign2 });
    add(&mut n.writes, x.car().sexp());
    n.has_complex_assign = true;
    true
}

/// Whether any weak reference in this isolate has a registered finalizer or
/// pending finalizers are queued. (Internal DLL bookkeeping weak refs with a
/// `NULL` finalizer never run callbacks and do not block takeover.)
#[allow(unsafe_code)]
fn has_active_finalizer(cx: &Cx) -> bool {
    if cx.finalizers_pending() {
        return true;
    }
    let nil = cx.nil().sexp();
    cx.weak_refs_raw().into_iter().any(|w| {
        // SAFETY: `w` is a live WEAKREFSXP from the isolate's weak-ref list;
        // element 2 is `WEAKREF_FINALIZER`.
        unsafe { *(w.std_data() as *const Sexp).add(2) != nil }
    })
}

/// Whether `v` is base's exact canonical unattributed scalar for a
/// `cenv::CONST_NAMES` symbol (`T`, `F`, `pi`).
#[allow(unsafe_code)]
unsafe fn is_canonical_const(cx: &Cx, sym: Sexp, v: Sexp) -> bool {
    // SAFETY: `sym` is an immortal symbol and `v` is a live object of this isolate.
    // Check `v.typ()` FIRST (before `attrib_raw()` or `std_len()`): for `CHARSXP`
    // the attrib slot holds the string hash rather than a `Sexp`, and `std_len`
    // requires a non-ALTREP vector.
    unsafe {
        let name = Ref::from_sexp(sym, cx).as_sym().map(|s| s.name_bytes());
        let want_typ = match name {
            Some(b"T" | b"F") => LGLSXP,
            Some(b"pi") => REALSXP,
            _ => return false,
        };
        if v.typ() != want_typ
            || v.is_object()
            || Ref::from_sexp(v, cx).is_s4()
            || v.is_altrep()
            || v.attrib_raw() != cx.nil().sexp()
            || v.std_len() != 1
        {
            return false;
        }
        match name {
            Some(b"T") => *(v.std_data() as *const i32) == 1,
            Some(b"F") => *(v.std_data() as *const i32) == 0,
            Some(b"pi") => (*(v.std_data() as *const f64)).to_bits() == std::f64::consts::PI.to_bits(),
            _ => unreachable!(),
        }
    }
}

/// Whether the loop's functions are base's and its variables hold plain
/// values, each written one bound in the frame `rho` and writable.
#[allow(unsafe_code)]
fn holds(cx: &Cx, n: &Names, rho: Sexp) -> bool {
    if n.has_complex_assign {
        // R: eval.c:applydefine binds `*tmp*` in `rho`, which errors if `rho`
        // is locked or already has a non-unbound `*tmp*` binding.
        // SAFETY: `rho` is the rooted activation environment.
        if unsafe { rho.gp() } & robigo_heap::gp::env::FRAME_LOCK != 0 {
            return false;
        }
        // SAFETY: immortal `*tmp*` symbol and rooted `rho`.
        let (tmp, env) = unsafe { (Ref::from_sexp(prims::state(cx).syms.tmpval, cx), Ref::from_sexp(rho, cx)) };
        let (Some(tmp), V::Env(env)) = (tmp.as_sym(), env.view()) else { return false };
        if !matches!(cx.frame_binding(env, tmp), Lookup::Unbound) {
            return false;
        }
    }
    n.calls.iter().all(|&f| crate::native_jit::base_guard_ok(cx, f, rho))
        && n.reads.iter().all(|&s| {
            // SAFETY: an immortal symbol and the activation's environment.
            let b = unsafe { cx.var_lookup_raw(s, rho) };
            // Bc compilation constant-folds `cenv::CONST_NAMES` (`pi`, `T`, `F`)
            // from base, so decline takeover (`No::Now`) if any read const name
            // does not currently resolve to base's exact canonical unattributed
            // scalar (covering both local shadowing and `baseenv()` rebinds).
            // SAFETY: `s` is an immortal symbol.
            if unsafe { crate::cenv::is_const_name(cx, s) } {
                // SAFETY: `s` is an immortal symbol and `base_env()` is rooted.
                let base_b = unsafe { cx.var_lookup_raw(s, cx.base_env().sexp()) };
                let matches_base =
                    match (crate::bcassign::forced_value(cx, b), crate::bcassign::forced_value(cx, base_b)) {
                        (Some(v), Some(bv)) if v == bv => {
                            // SAFETY: `s` is an immortal symbol and `v` is a live binding value.
                            unsafe { is_canonical_const(cx, s, v) }
                        }
                        _ => false,
                    };
                if !matches_base {
                    return false;
                }
            }
            match b {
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
    let compact_seq = reg == a + 5;
    let elem_size = match x.sexptype() {
        RAWSXP => 1,
        LGLSXP | INTSXP => 4,
        REALSXP | STRSXP => 8,
        CPLXSXP => 16,
        _ => 8,
    };
    let rest_ok =
        compact_seq || (!x.is_altrep() && left <= MAX_REST_ELEMS && left.saturating_mul(elem_size) <= MAX_REST_BYTES);
    Some(Rest { reg, next, left, plain: plain(x) && rest_ok })
}

/// Entry point `(start_pc, state_reg)` for a cached `for (var in NULL) body`
/// bytecode object: skips the placeholder `LdConst(NULL)` (and an optional
/// leading `BaseGuard` for `for`, already verified by [`holds`]) and starts
/// directly at `Op::ForPrep` with `state_reg` seeded from [`rest_vector`].
#[allow(unsafe_code)]
fn for_entry(v: &View) -> Option<(usize, Reg)> {
    // SAFETY: all indices checked against `v.nins`.
    unsafe {
        if v.nins >= 2 && v.at(0).op == Op::LdConst && v.at(1).op == Op::ForPrep && v.at(0).a == v.at(1).a {
            Some((1, v.at(1).a))
        } else if v.nins >= 3
            && v.at(0).op == Op::BaseGuard
            && v.at(1).op == Op::LdConst
            && v.at(2).op == Op::ForPrep
            && v.at(1).a == v.at(2).a
        {
            Some((2, v.at(2).a))
        } else {
            None
        }
    }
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
                    RAWSXP => 1,
                    _ => unreachable!("robigo: `plain` admits atomic vectors only"),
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
    let loop_depth = act.depth() + lp.d as i32;
    let cslot = (stamp as usize ^ head) & (CACHE_SIZE - 1);
    let left = cx.scope(|cx, s| {
        // SAFETY: the loop's call, a constant of the rooted code.
        let call = s.root(cx, unsafe { Ref::from_sexp(v.k(lp.e), cx) });
        let mut names = Names::default();
        if !scan(cx, call.bind(cx), &mut names) {
            return Ok(Err(No::Never));
        }
        if loop_depth + names.max_depth > cx.expressions()
            || !holds(cx, &names, act.rho())
            || cx.has_front_end_events()
            || has_active_finalizer(cx)
            || crate::conditions::may_call_back(cx)?
        {
            return Ok(Err(No::Now));
        }
        // SAFETY: `act.rho()` is the rooted activation environment.
        let cur_shape = unsafe { cx.frame_shape_raw(act.rho()) }.unwrap_or(cx.nil().sexp());
        let cached = {
            let c = prims::state(cx).eval_tier.compiled.borrow();
            c.get(cslot).and_then(|e| e.as_ref()).and_then(|e| {
                if e.stamp == stamp && e.head == head as u32 {
                    let code_ref = e.code.bind(cx);
                    // SAFETY: `code_ref` is a live rooted code object.
                    if unsafe { View::of(code_ref.sexp()).shape } == cur_shape {
                        Some(s.root(cx, code_ref))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
        };
        let code = match cached {
            Some(c) => c,
            None => {
                // For `for` loops, compile once with a `NULL` placeholder
                // sequence so the compiled code object and stamp are reused
                // across calls; [`rest_vector`] seeds `Op::ForPrep`'s register
                // at run time.
                let compile_call = if rest.is_some() {
                    s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let c = call.bind(cx).as_cons().unwrap();
                            let var = c.cdr().as_cons().unwrap();
                            let body = var.cdr().as_cons().unwrap().cdr().as_cons().unwrap().car();
                            let tail = cx.cons(body, cx.nil())?;
                            let tail = cx.cons(cx.nil(), tail)?;
                            let tail = cx.cons(var.car(), tail)?;
                            cx.lcons(c.car(), tail)
                        })
                    })?
                } else {
                    call
                };
                let rho: Root<'_> = act.root(R_ENV);
                // Transient `compile_loop_pure` handoffs (warnings, options,
                // depth, active bindings, dispatch) must not poison `rejected`.
                let Some(raw_code) = crate::compile::compile_loop_pure(cx, compile_call, rho)? else {
                    return Ok(Err(No::Now));
                };
                // SAFETY: the compile's fresh code, rooted at once.
                let code = s.root(cx, unsafe { Ref::from_sexp(raw_code, cx) });
                // SAFETY: `code` is a live rooted code object.
                if rest.is_some() && for_entry(&unsafe { View::of(code.bind(cx).sexp()) }).is_none() {
                    return Ok(Err(No::Now));
                }
                let global = cx.global(code.bind(cx));
                let old = {
                    let st = &prims::state(cx).eval_tier;
                    st.compiles.set(st.compiles.get() + 1);
                    let mut c = st.compiled.borrow_mut();
                    if c.is_empty() {
                        c.resize_with(CACHE_SIZE, || None);
                    }
                    c[cslot].replace(CacheEntry { stamp, head: head as u32, code: global })
                };
                if let Some(old) = old {
                    cx.release_global(old.code);
                }
                code
            }
        };
        let seq = match &rest {
            None => None,
            Some(r) => Some(s.capture(cx, |cx, o| rest_vector(cx, act, r, o))?),
        };
        // SAFETY: `code` and `seq` (if any) are rooted in `s`; `act.rho()` is
        // rooted; `out` is an empty slot of this scope.
        unsafe {
            let entry = seq.map(|seq| {
                let (start_pc, state_reg) =
                    for_entry(&View::of(code.bind(cx).sexp())).expect("robigo: cached for loop prologue verified");
                (start_pc, state_reg, seq.bind(cx).sexp())
            });
            let out = s.out(cx);
            let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut robigo_rtcore::Slot).unwrap();
            crate::vm::exec_as_eval(cx, code.bind(cx).sexp(), act.rho(), slot, loop_depth, entry)?;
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

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use robigo_rtcore::{OwnedIsolate, Slot};

    fn new_jit_isolate() -> OwnedIsolate {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        crate::install_with(cx, None);
        crate::set_compiler(cx, crate::jit::Compiler::V2);
        iso
    }

    fn eval_src(cx: &mut Cx, src: &str) -> Result<f64, String> {
        cx.scope(|cx, s| {
            let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, src, o)).map_err(|e| format!("{e:?}"))?;
            let n = ex.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            let mut last = 0.0;
            for i in 0..n {
                let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                let mut msg = None;
                let out = s.out(cx);
                let out_r = out.root();
                let ok = cx
                    .toplevel(g, base, |cx| match crate::eval::eval(cx, e, g, out) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            msg = Some(format!("{e:?}"));
                            Err(e)
                        }
                    })
                    .expect("toplevel");
                if !ok {
                    return Err(msg.unwrap_or_default());
                }
                if let Some(x) = out_r.bind(cx).as_scalar::<f64>() {
                    last = x;
                } else if let Some(x) = out_r.bind(cx).as_scalar::<i32>() {
                    last = x as f64;
                }
            }
            Ok(last)
        })
    }

    #[test]
    fn plain_rejects_needs_rooted_altrep() {
        let mut iso = new_jit_isolate();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let seq = s.capture(cx, |cx, o| cx.compact_intrange(1, 5, o)).unwrap();
            assert!(plain(seq.bind(cx)), "compact intseq is plain");
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(seq, o)).unwrap();
            assert!(ds.bind(cx).needs_rooted_altrep(), "deferred_string needs rooted altrep");
            assert!(!plain(ds.bind(cx)), "plain() must reject needs_rooted_altrep objects");
        });
    }

    #[test]
    fn exec_as_eval_active_binding_reads_once_and_multistep_assign_does_not_panic() {
        let mut iso = new_jit_isolate();
        let cx = iso.cx();
        // Verify active-binding read under `exec_as_eval` invokes the active
        // function once (AST semantics), not twice (bytecode GETVAR semantics).
        eval_src(
            cx,
            "
            hits <- 0L
            .Internal(makeActiveBinding(quote(act_v), function(v) { hits <<- hits + 1L; 7 }, globalenv()))
            ",
        )
        .unwrap();
        cx.scope(|cx, s| {
            let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, "act_v + 1", o)).unwrap();
            let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
            let g = s.root(cx, cx.global_env());
            let code = crate::compile::compile(cx, e, g, crate::Profile::AsEval).unwrap();
            // SAFETY: fresh code object from `compile`, rooted immediately.
            let code = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
            let out = s.out(cx);
            let res = out.root();
            let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
            let depth = cx.eval_depth();
            // SAFETY: `code` and `g` are rooted in `s`; `slot` is an empty slot of `s`.
            unsafe { crate::vm::exec_as_eval(cx, code.bind(cx).sexp(), g.bind(cx).sexp(), slot, depth, None) }.unwrap();
            assert_eq!(res.bind(cx).as_scalar::<f64>(), Some(8.0));
        });
        assert_eq!(eval_src(cx, "hits").unwrap(), 1.0, "AS_EVAL must read active bindings once");

        // Verify multi-step assignment `z[[1L]][[2L]] <- 99` under `exec_as_eval`
        // does not panic in `bcassign::body_as_eval`.
        eval_src(cx, "z <- .Primitive('list')(.Primitive('c')(1, 2))").unwrap();
        cx.scope(|cx, s| {
            let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, "z[[1L]][[2L]] <- 99", o)).unwrap();
            let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
            let g = s.root(cx, cx.global_env());
            let code = crate::compile::compile(cx, e, g, crate::Profile::AsEval).unwrap();
            // SAFETY: fresh code object from `compile`, rooted immediately.
            let code = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
            let out = s.out(cx);
            let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
            let depth = cx.eval_depth();
            // SAFETY: `code` and `g` are rooted in `s`; `slot` is an empty slot of `s`.
            unsafe { crate::vm::exec_as_eval(cx, code.bind(cx).sexp(), g.bind(cx).sexp(), slot, depth, None) }.unwrap();
        });
        assert_eq!(eval_src(cx, "z[[1L]][[2L]]").unwrap(), 99.0);
        // Verify failing multi-step assignment `z[[1L]][[2L]] <- 1:2` under
        // `exec_as_eval` reports the same `CTXT_CCODE` error call and message
        // as `Profile::Eval` (the full assignment call, not NULL/inner step).
        let run_err = |cx: &mut Cx, as_eval: bool| -> (String, String) {
            cx.scope(|cx, s| {
                let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, "z[[1L]][[2L]] <- 1:2", o)).unwrap();
                let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                let g = s.root(cx, cx.global_env());
                let base = s.root(cx, cx.base_env());
                let mut got = None;
                let _ = cx
                    .toplevel(g, base, |cx| {
                        cx.scope(|cx, inner| {
                            let out = inner.out(cx);
                            let res = if as_eval {
                                let code = crate::compile::compile(cx, e, g, crate::Profile::AsEval).unwrap();
                                // SAFETY: fresh code object from `compile`, rooted immediately.
                                let code = inner.root(cx, unsafe { Ref::from_sexp(code, cx) });
                                let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
                                let depth = cx.eval_depth();
                                // SAFETY: `code` and `g` are rooted; `slot` is an empty slot of `inner`.
                                unsafe {
                                    crate::vm::exec_as_eval(
                                        cx,
                                        code.bind(cx).sexp(),
                                        g.bind(cx).sexp(),
                                        slot,
                                        depth,
                                        None,
                                    )
                                }
                                .map(|_| ())
                            } else {
                                let code = crate::compile::compile(cx, e, g, crate::Profile::Eval).unwrap();
                                // SAFETY: fresh code object from `compile`, rooted immediately.
                                let code = inner.root(cx, unsafe { Ref::from_sexp(code, cx) });
                                let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
                                // SAFETY: `code` and `g` are rooted; `slot` is an empty slot of `inner`.
                                unsafe {
                                    crate::vm::exec(cx, code.bind(cx).sexp(), g.bind(cx).sexp(), slot, false, false)
                                }
                                .map(|_| ())
                            };
                            if let Err(err) = res {
                                let (v, _, call) = cx.exit_objects(&err);
                                let msg = v
                                    .as_vector::<robigo_rtcore::Char<'_>>()
                                    .map(|c| String::from_utf8_lossy(c.get(0).bytes()).into_owned())
                                    .unwrap_or_default();
                                let call_str = crate::repl::deparse_call_line(cx, call);
                                got = Some((call_str, msg));
                                Err(err)
                            } else {
                                Ok(())
                            }
                        })
                    })
                    .unwrap();
                got.expect("expected multi-step subassign error")
            })
        };
        let eval_err = run_err(cx, false);
        let as_eval_err = run_err(cx, true);
        assert_eq!(eval_err.0, "z[[1L]][[2L]] <- 1:2", "Eval must report full assignment call");
        assert_eq!(as_eval_err, eval_err, "exec_as_eval multi-step error call/message must match Eval");

        // Verify direct `exec_as_eval` VM `Op::Arith` (`Profile::AsEval`'s
        // `ops::arith2(..., false)` path) preserves AST NaN/NA operand ordering.
        eval_src(cx, "a_nan <- NaN; b_na <- NA_integer_").unwrap();
        let eval_as_eval_f64 = |cx: &mut Cx, src: &str| -> f64 {
            cx.scope(|cx, s| {
                let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, src, o)).unwrap();
                let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                let g = s.root(cx, cx.global_env());
                let code = crate::compile::compile(cx, e, g, crate::Profile::AsEval).unwrap();
                // SAFETY: fresh code object from `compile`, rooted immediately.
                let code = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                let out = s.out(cx);
                let res = out.root();
                let slot = std::ptr::NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
                let depth = cx.eval_depth();
                // SAFETY: `code` and `g` are rooted in `s`; `slot` is an empty slot of `s`.
                unsafe { crate::vm::exec_as_eval(cx, code.bind(cx).sexp(), g.bind(cx).sexp(), slot, depth, None) }
                    .unwrap();
                res.bind(cx).as_scalar::<f64>().unwrap()
            })
        };
        let r1 = eval_as_eval_f64(cx, "a_nan + b_na");
        let r2 = eval_as_eval_f64(cx, "b_na + a_nan");
        let r3 = eval_as_eval_f64(cx, "a_nan * b_na");
        let r4 = eval_as_eval_f64(cx, "b_na * a_nan");
        assert!(robigo_text::is_na(r1), "AS_EVAL VM: NaN + NA_integer_ must be NA");
        assert!(r2.is_nan() && !robigo_text::is_na(r2), "AS_EVAL VM: NA_integer_ + NaN must be NaN");
        assert!(robigo_text::is_na(r3), "AS_EVAL VM: NaN * NA_integer_ must be NA");
        assert!(r4.is_nan() && !robigo_text::is_na(r4), "AS_EVAL VM: NA_integer_ * NaN must be NaN");
    }

    #[test]
    fn eval_tier_caches_for_and_while_loops_and_caps_std_rest_vector() {
        let mut iso = new_jit_isolate();
        let cx = iso.cx();
        if prims::state(cx).materialize.get() || !prims::state(cx).native_jit_cfg.get().loops {
            return;
        }
        // Repeated `eval(ex, e)` of a `for` loop and a `while` loop must reuse
        // one cached code object per loop rather than recompiling every call.
        eval_src(
            cx,
            "
            e <- .Internal(new.env(TRUE, globalenv(), 29L))
            ex_for <- quote({ s <- 0; for (i in 1:600) s <- s + i; s })
            ex_while <- quote({ s <- 0; i <- 1L; while (i <= 600L) { s <- s + i; i <- i + 1L }; s })
            ",
        )
        .unwrap();
        let c0 = compile_count(cx);
        for _ in 0..5 {
            assert_eq!(eval_src(cx, ".Internal(eval(ex_for, e, NULL))").unwrap(), 180300.0);
        }
        let c1 = compile_count(cx);
        assert_eq!(c1 - c0, 1, "repeated eval(ex_for, e) must reuse cached loop code");
        for _ in 0..5 {
            assert_eq!(eval_src(cx, ".Internal(eval(ex_while, e, NULL))").unwrap(), 180300.0);
        }
        let c2 = compile_count(cx);
        assert_eq!(c2 - c1, 1, "repeated eval(ex_while, e) must reuse cached while-loop code");

        // Huge non-compact standard vector (> MAX_REST_ELEMS) must NOT copy or
        // trigger takeover; compact ALTREP sequence of the same length DOES.
        cx.scope(|cx, s| {
            let big = s
                .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_with(70_000, |i| (i + 1) as f64)?.finish().into())))
                .unwrap();
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"big_std")?.into()))).unwrap();
            let g = s.root(cx, cx.global_env());
            cx.define_var(sym, big, g).unwrap();
        });
        let c3 = compile_count(cx);
        assert_eq!(
            eval_src(
                cx,
                ".Internal(eval(quote({ s <- 0; for (v in big_std) { s <- s + v; if (v >= 300) break }; s }), e, NULL))"
            )
            .unwrap(),
            45150.0
        );
        assert_eq!(compile_count(cx), c3, "oversized non-compact rest_vector must decline takeover");

        // Compact ALTREP sequence of 100,000 elements is O(1) and qualifies.
        assert_eq!(
            eval_src(cx, ".Internal(eval(quote({ s <- 0; for (v in 1:100000) s <- s + v; s }), e, NULL))").unwrap(),
            5000050000.0
        );
        assert_eq!(compile_count(cx), c3 + 1, "compact ALTREP sequence must still take over in O(1)");
    }

    #[test]
    fn eval_tier_guards_finalizers_and_transient_handoffs() {
        let mut iso = new_jit_isolate();
        let cx = iso.cx();
        if prims::state(cx).materialize.get() || !prims::state(cx).native_jit_cfg.get().loops {
            return;
        }
        eval_src(
            cx,
            "
            e <- .Internal(new.env(TRUE, globalenv(), 29L))
            ",
        )
        .unwrap();

        // 1. Active weak-ref finalizer -> decline with No::Now, then take over once finalized.
        eval_src(
            cx,
            "
            ex2 <- quote({ s <- 0; i <- 1L; while (i <= 600L) { s <- s + i; i <- i + 1L }; s })
            k <- .Internal(new.env(TRUE, globalenv(), 29L))
            .Internal(reg.finalizer(k, function(x) NULL, FALSE))
            ",
        )
        .unwrap();
        let c1 = compile_count(cx);
        assert_eq!(eval_src(cx, ".Internal(eval(ex2, e, NULL))").unwrap(), 180300.0);
        assert_eq!(compile_count(cx), c1, "active finalizer must prevent takeover");
        // Drop key, collect, and run pending finalizer so no active finalizers remain.
        eval_src(cx, "k <- NULL; .Internal(gc(FALSE, TRUE, TRUE))").unwrap();
        crate::fin::run_pending_finalizers(cx);
        assert_eq!(eval_src(cx, ".Internal(eval(ex2, e, NULL))").unwrap(), 180300.0);
        assert_eq!(compile_count(cx), c1 + 1, "declining for active finalizer must not permanently reject loop");

        // 2. Transient `compile_loop_pure` handoff (simulated via `routing_baseline`
        // mismatch) must return No::Now, not No::Never.
        eval_src(
            cx,
            "
            ex3 <- quote({ s <- 0; i <- 1L; while (i <= 600L) { s <- s + i; i <- i + 1L }; s })
            ",
        )
        .unwrap();
        let c2 = compile_count(cx);
        let saved_base = prims::state(cx).routing_baseline.get();
        // Force `purity::entry` to return `Need::Handoff` transiently.
        let fake = crate::purity::Baseline { changes: u64::MAX, defs: u64::MAX };
        prims::state(cx).routing_baseline.set(Some(fake));
        assert_eq!(eval_src(cx, ".Internal(eval(ex3, e, NULL))").unwrap(), 180300.0);
        assert_eq!(compile_count(cx), c2, "transient compile_loop_pure handoff must not compile");
        prims::state(cx).routing_baseline.set(saved_base);
        assert_eq!(eval_src(cx, ".Internal(eval(ex3, e, NULL))").unwrap(), 180300.0);
        assert_eq!(compile_count(cx), c2 + 1, "transient handoff must not permanently poison rejected table");
    }

    #[test]
    fn forced_as_eval_profile_and_expr_code_do_not_panic() {
        // 1. Public `install_with(cx, Some(Profile::AsEval))` followed by
        //    evaluating `1 + 1` must succeed without hitting `code::other`'s
        //    `AsEval` branch.
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        crate::install_with(cx, Some(crate::Profile::AsEval));
        assert_eq!(eval_src(cx, "1 + 1").unwrap(), 2.0);
        assert_eq!(eval_src(cx, "f <- function(x) x + 1; f(1)").unwrap(), 2.0);

        // 2. Direct public `eval::expr_code(cx, e, rho, Profile::AsEval)` must
        //    compile and return without caching on `e` or panicking.
        cx.scope(|cx, s| {
            let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, "1 + 1", o)).unwrap();
            let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
            let g = s.root(cx, cx.global_env());
            let code = crate::eval::expr_code(cx, e, g, crate::Profile::AsEval).unwrap();
            // SAFETY: fresh code object and rooted `LANGSXP`.
            unsafe {
                assert_eq!(View::of(code).profile, crate::Profile::AsEval);
                assert_eq!(e.bind(cx).sexp().aux(), cx.nil().sexp(), "AsEval code must not be cached on AST");
            }
        });
    }
}
