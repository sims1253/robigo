//! Direct calls of base primitives in lapply and scalar vapply. A batch
//! stops *before* an observable call, including an evaluation-count poll.
//! The caller executes that element normally and rechecks every binding.
use super::{Active, Tier, X_I_DEPTH, X_I_STACK, prims, x_i_guards};
use robigo_heap::types::*;
use robigo_rtbuiltins::attrib;
use robigo_rtcore::{BindingValue, Cx, Lgl, Lookup, RResult, RSym, Ref, Root, View};

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Length,
    IsNull,
    Names,
    Dim,
    Sum,
    Min,
    Max,
    Any,
    All,
}

fn primitive(cx: &Cx, call: Root<'_>, rho: Root<'_>) -> Option<Op> {
    let env = crate::dispatch::env_ref(rho.bind(cx))?;
    let local = |sym| {
        let Lookup::Bound(b) = cx.frame_binding(env, sym) else { return None };
        let BindingValue::Value(v) = b.get(cx) else { return None };
        Some(v)
    };
    let fun = local(call.bind(cx).as_cons()?.car().as_sym()?)?;
    if fun.sexptype() != BUILTINSXP || cx.any_fun_trace() || cx.rtrace(fun) {
        return None;
    }
    let dots = local(cx.sym(RSym::Dots))?;
    if dots != cx.missing_arg() && dots != cx.nil() {
        return None;
    }
    // R: names.c. typeof is an R closure over .Internal, not a primitive.
    Some(match prims::prim_name(cx, fun)? {
        "length" => Op::Length,
        "is.null" => Op::IsNull,
        "names" => Op::Names,
        "dim" => Op::Dim,
        "sum" => Op::Sum,
        "min" => Op::Min,
        "max" => Op::Max,
        "any" => Op::Any,
        "all" => Op::All,
        _ => return None,
    })
}

impl Op {
    fn logical(self) -> bool {
        matches!(self, Self::IsNull | Self::Any | Self::All)
    }

    // R: builtin.c:do_length, coerce.c:do_is, summary.c:do_summary,
    // logic.c:do_logic3. Only warning-free integer/logical results. In
    // particular leave NA, empty min/max and promotion to real to R.
    fn scalar(self, x: Ref<'_>, i: usize) -> Option<i32> {
        if let Some(list) = x.as_vector::<Ref<'_>>() {
            let v = list.get(i);
            if self == Self::IsNull {
                return Some(i32::from(v.sexptype() == NILSXP));
            }
            if v.is_object() || v.is_s4() || v.needs_rooted_altrep() {
                return None;
            }
            if self == Self::Length && (attrib::is_vector(v) || v.sexptype() == NILSXP) {
                return i32::try_from(v.len()?).ok();
            }
            if v.is_compact_seq() {
                return match self {
                    Self::Sum => v.own_sum()?.ok(),
                    Self::Min | Self::Max if v.sexptype() == INTSXP => {
                        let seq = v.as_vector::<i32>()?;
                        let last = seq.get(seq.len().checked_sub(1)?);
                        let first = seq.get(0);
                        Some(if self == Self::Min { first.min(last) } else { first.max(last) })
                    }
                    _ => None,
                };
            }
            let xs = v.as_ints()?;
            // Bound work between polls. This also keeps the sum in i64.
            if xs.len() > 256 || xs.contains(&i32::MIN) {
                return None;
            }
            return match self {
                Self::Sum => {
                    i32::try_from(xs.iter().map(|&x| i64::from(x)).sum::<i64>()).ok().filter(|&x| x != i32::MIN)
                }
                Self::Min => xs.iter().copied().min(),
                Self::Max => xs.iter().copied().max(),
                Self::Any => Some(i32::from(xs.iter().any(|&v| v != 0))),
                Self::All => Some(i32::from(!xs.contains(&0))),
                _ => None,
            };
        }
        // [[ on a plain atomic vector returns a scalar without attributes.
        match self {
            Self::IsNull => Some(0),
            Self::Length => Some(1),
            _ => {
                let v = match x.view() {
                    View::Int(v) => v.get(i),
                    View::Lgl(v) => v.get(i).0,
                    _ => return None,
                };
                (v != i32::MIN).then_some(if self.logical() { i32::from(v != 0) } else { v })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
    ans: Root<'_>,
    ty: Option<u8>,
    start: usize,
    n: usize,
) -> RResult<usize> {
    let Some(op) = primitive(cx, call, rho) else {
        let Some(batch) = <Active as Tier>::apply_batch() else { return Ok(start) };
        return match ty {
            Some(t) => (batch.vapply)(cx, call, rho, x, ind, ans, t, start, n),
            None => (batch.lapply)(cx, call, rho, x, ind, ans, start, n),
        };
    };
    let xv = x.bind(cx);
    let attr = matches!(op, Op::Names | Op::Dim);
    if ty.is_some_and(|t| attr || t != if op.logical() { LGLSXP } else { INTSXP })
        || xv.needs_rooted_altrep()
        || xv.sexptype() == EXPRSXP
        || xv.len() != Some(n)
        || !attrib::is_vector(xv)
        || xv.is_s4()
        || cx.safepoint_pending()
        || cx.has_pending_interrupt()
        || cx.finalizers_pending()
        || cx.gc_torture_on()
        || cx.eval_depth() + X_I_DEPTH + 1 > cx.expressions()
        || !cx.c_stack_headroom(X_I_STACK)
        || !x_i_guards(cx, call, rho, x, ind)
    {
        return Ok(start);
    }
    // R: eval.c:R_forceAndCall. Builtins evaluate X[[i]], X and i,
    // without the closure's extra promise force.
    const TICKS: i32 = 3;
    const MAX: usize = 333;
    let count = ((1000 - cx.evalcount().get()).max(0) / TICKS) as usize;
    let end = n.min(start + count.min(MAX));
    let mut next = start;
    if ty.is_some() {
        let mut buf = [0i32; MAX];
        while next < end {
            let Some(v) = op.scalar(xv, next) else { break };
            buf[next - start] = v;
            next += 1;
        }
        let src = &buf[..next - start];
        if op.logical() {
            let mut dst = cx.owned_mut::<Lgl>(ans)?;
            for (d, &v) in dst.as_mut_slice()[start..next].iter_mut().zip(src) {
                *d = Lgl(v);
            }
        } else {
            cx.owned_mut::<i32>(ans)?.as_mut_slice()[start..next].copy_from_slice(src);
        }
    } else {
        cx.scope(|cx, s| -> RResult<()> {
            let slot = s.out(cx).root();
            while next < end && !cx.safepoint_pending() {
                let out = slot.reset(cx);
                let x = x.bind(cx);
                if attr {
                    let v = match x.as_vector::<Ref<'_>>() {
                        Some(list) => {
                            let elt = list.get(next);
                            if elt.is_object() || elt.is_s4() || !attrib::is_vector(elt) || elt.needs_rooted_altrep() {
                                break;
                            }
                            if op == Op::Names { attrib::names(elt) } else { attrib::get_value(elt, b"dim") }
                        }
                        None => None,
                    };
                    out.set(cx, v.unwrap_or_else(|| cx.nil()));
                    if v.is_some() {
                        cx.mark_not_mutable(slot);
                    }
                } else {
                    let Some(v) = op.scalar(x, next) else { break };
                    match op {
                        // R: logic.c:do_logic3 (ScalarLogical)
                        Op::Any | Op::All => cx.scalar_logical(out, v)?,
                        // R: coerce.c:do_is (allocVector)
                        Op::IsNull => cx.build_scalar(out, Lgl(v))?,
                        _ => cx.build_scalar(out, v)?,
                    }
                }
                cx.owned_list(ans)?.set(next, slot);
                next += 1;
            }
            Ok(())
        })?;
    }
    if next > start {
        cx.evalcount().set(cx.evalcount().get() + TICKS * (next - start) as i32);
        cx.set_plain_shared(ind, 0, next as i32)?;
        cx.set_visible(true);
    }
    Ok(next)
}

pub(super) fn hooks() -> robigo_rtbuiltins::apply::ApplyBatch {
    robigo_rtbuiltins::apply::ApplyBatch {
        lapply: |cx, call, rho, x, ind, ans, start, n| run(cx, call, rho, x, ind, ans, None, start, n),
        vapply: |cx, call, rho, x, ind, ans, t, start, n| run(cx, call, rho, x, ind, ans, Some(t), start, n),
    }
}
