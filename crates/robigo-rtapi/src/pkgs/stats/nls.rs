//! Pure-Rust port of GNU R 4.6.2's `stats/src/nls.c`:
//! `nls_iter` and `numeric_deriv`.

use super::common::*;
use robigo_heap::NA_LOGICAL;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

#[cold]
fn get_list_element<'s>(
    cx: &Cx,
    s: Scope<'s>,
    list: Root<'_>,
    names: Option<Root<'_>>,
    target: &[u8],
) -> Option<Root<'s>> {
    let names = names?;
    let nv = names.bind(cx).as_vector::<Char<'_>>()?;
    let lv = list.bind(cx).as_vector::<Ref<'_>>()?;
    let n = lv.len();
    for i in 0..n.min(nv.len()) {
        if nv.get(i).bytes() == target {
            return Some(s.root(cx, lv.get(i)));
        }
    }
    None
}

#[cold]
fn is_function(cx: &Cx, x: Root<'_>) -> bool {
    matches!(x.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP)
}

#[cold]
fn conv_info_msg<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    msg: &str,
    iter: i32,
    whystop: i32,
    conv_new: f64,
) -> RResult<Root<'s>> {
    let ans = alloc_list(cx, s, 5)?;
    set_names(cx, ans, &[b"isConv", b"finIter", b"finTol", b"stopCode", b"stopMessage"])?;
    let v0 = scalar_lgl(cx, s, i32::from(whystop == 0))?;
    let v1 = scalar_int(cx, s, iter)?;
    let v2 = scalar_real(cx, s, conv_new)?;
    let v3 = scalar_int(cx, s, whystop)?;
    let v4 = scalar_str(cx, s, msg.as_bytes())?;
    set_vec_elt(cx, ans, 0, v0)?;
    set_vec_elt(cx, ans, 1, v1)?;
    set_vec_elt(cx, ans, 2, v2)?;
    set_vec_elt(cx, ans, 3, v3)?;
    set_vec_elt(cx, ans, 4, v4)?;
    Ok(ans)
}

#[cold]
fn eval_in<'s>(cx: &mut Cx, s: Scope<'s>, expr: Root<'_>, env: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.eval(expr, env, o)?;
    Ok(r)
}

/// `.Call(C_nls_iter, m, control, doTrace)`
// R: stats/src/nls.c:nls_iter
#[cold]
pub(super) fn nls_iter(
    cx: &mut Cx,
    s: Scope<'_>,
    m: Root<'_>,
    control: Root<'_>,
    do_trace_arg: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let do_trace = as_logical(cx, do_trace_arg)? != 0;

    if control.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("'control' must be a list"));
    }
    if m.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("'m' must be a list"));
    }

    let ctrl_names = get_attrib(cx, s, control, b"names")?;

    let max_iter = match get_list_element(cx, s, control, ctrl_names, b"maxiter") {
        Some(v) if is_numeric(cx, v) => as_integer(cx, v)?,
        _ => return Err(cx.error("'control$maxiter' absent")),
    };
    let tolerance = match get_list_element(cx, s, control, ctrl_names, b"tol") {
        Some(v) if is_numeric(cx, v) => as_real(cx, v)?,
        _ => return Err(cx.error("'control$tol' absent")),
    };
    let min_fac = match get_list_element(cx, s, control, ctrl_names, b"minFactor") {
        Some(v) if is_numeric(cx, v) => as_real(cx, v)?,
        _ => return Err(cx.error("'control$minFactor' absent")),
    };
    let warn_only = match get_list_element(cx, s, control, ctrl_names, b"warnOnly") {
        Some(v) if v.bind(cx).sexptype() == LGLSXP => as_logical(cx, v)? != 0,
        _ => return Err(cx.error("'control$warnOnly' absent")),
    };
    let print_eval = match get_list_element(cx, s, control, ctrl_names, b"printEval") {
        Some(v) if v.bind(cx).sexptype() == LGLSXP => robigo_rtbuiltins::util::as_bool(cx, v)?,
        _ => return Err(cx.error("'control$printEval' absent")),
    };

    let m_names = get_attrib(cx, s, m, b"names")?;
    let conv_fn = match get_list_element(cx, s, m, m_names, b"conv") {
        Some(v) if is_function(cx, v) => make_call(cx, s, v, &[])?,
        _ => return Err(cx.error("'m$conv()' absent")),
    };
    let incr_fn = match get_list_element(cx, s, m, m_names, b"incr") {
        Some(v) if is_function(cx, v) => make_call(cx, s, v, &[])?,
        _ => return Err(cx.error("'m$incr()' absent")),
    };
    let dev_fn = match get_list_element(cx, s, m, m_names, b"deviance") {
        Some(v) if is_function(cx, v) => make_call(cx, s, v, &[])?,
        _ => return Err(cx.error("'m$deviance()' absent")),
    };
    let trace_fn = match get_list_element(cx, s, m, m_names, b"trace") {
        Some(v) if is_function(cx, v) => make_call(cx, s, v, &[])?,
        _ => return Err(cx.error("'m$trace()' absent")),
    };
    let set_pars_fn = match get_list_element(cx, s, m, m_names, b"setPars") {
        Some(v) if is_function(cx, v) => v,
        _ => return Err(cx.error("'m$setPars()' absent")),
    };
    let get_pars_fn = match get_list_element(cx, s, m, m_names, b"getPars") {
        Some(v) if is_function(cx, v) => make_call(cx, s, v, &[])?,
        _ => return Err(cx.error("'m$getPars()' absent")),
    };

    let global_env = s.root(cx, cx.global_env());
    let mut pars = eval_in(cx, s, get_pars_fn, global_env)?;
    let n_pars = xlength(cx, pars)?;

    let dev_val = eval_in(cx, s, dev_fn, global_env)?;
    let mut dev = as_real(cx, dev_val)?;
    if do_trace {
        let _ = eval_in(cx, s, trace_fn, global_env)?;
    }

    let mut fac = 1.0f64;
    let mut has_converged = false;
    let mut new_pars = alloc_real(cx, s, n_pars)?;
    let mut eval_tot_cnt = 1i32;
    let mut conv_new = -1.0f64;
    let mut iter = 0i32;

    for i in 0..max_iter {
        iter = i;
        let conv_res = eval_in(cx, s, conv_fn, global_env)?;
        conv_new = as_real(cx, conv_res)?;
        if conv_new <= tolerance {
            has_converged = true;
            break;
        }

        let new_incr = eval_in(cx, s, incr_fn, global_env)?;
        let par_vec = read_real_vec(cx, pars)?;
        let incr_vec = read_real_vec(cx, new_incr)?;
        let mut eval_cnt = if print_eval { 1i32 } else { -1 };

        while fac >= min_fac {
            if print_eval {
                let line = format!(
                    "  It. {:3}, fac= {:>11}, eval (no.,total): ({:2},{:3}):",
                    i + 1,
                    robigo_numerics::fmt_g(fac),
                    eval_cnt,
                    eval_tot_cnt
                );
                cx.rprintf(line.as_bytes());
                eval_cnt += 1;
                eval_tot_cnt += 1;
            }
            let mut np = vec![0.0f64; n_pars];
            for j in 0..n_pars {
                np[j] = par_vec[j] + fac * incr_vec[j];
            }
            write_real_vec(cx, new_pars, &np);

            let set_call = make_call(cx, s, set_pars_fn, &[new_pars])?;
            let sing = eval_in(cx, s, set_call, global_env)?;
            if as_logical(cx, sing)? != 0 {
                let msg = "singular gradient";
                if warn_only {
                    cx.warning(msg)?;
                    let ans = conv_info_msg(cx, s, msg, iter, 1, conv_new)?;
                    return Ok(sexp(cx, ans));
                }
                return Err(cx.error(msg));
            }

            let new_dev_val = eval_in(cx, s, dev_fn, global_env)?;
            let new_dev = as_real(cx, new_dev_val)?;
            if print_eval {
                let line = format!(" new dev = {}\n", robigo_numerics::fmt_g(new_dev));
                cx.rprintf(line.as_bytes());
            }
            if new_dev <= dev {
                dev = new_dev;
                std::mem::swap(&mut new_pars, &mut pars);
                fac = (2.0 * fac).min(1.0);
                break;
            }
            fac /= 2.0;
        }

        if do_trace {
            let _ = eval_in(cx, s, trace_fn, global_env)?;
        }
        if fac < min_fac {
            let msg = format!(
                "step factor {} reduced below 'minFactor' of {}",
                robigo_numerics::fmt_g(fac),
                robigo_numerics::fmt_g(min_fac)
            );
            if warn_only {
                cx.warning(&msg)?;
                let ans = conv_info_msg(cx, s, &msg, iter, 2, conv_new)?;
                return Ok(sexp(cx, ans));
            }
            return Err(cx.error(&msg));
        }
    }

    if !has_converged {
        if max_iter > 0 {
            iter = max_iter;
        }
        let msg = format!("number of iterations exceeded maximum of {max_iter}");
        if warn_only {
            cx.warning(&msg)?;
            let ans = conv_info_msg(cx, s, &msg, iter, 3, conv_new)?;
            return Ok(sexp(cx, ans));
        }
        return Err(cx.error(&msg));
    }

    let ans = conv_info_msg(cx, s, "converged", iter, 0, conv_new)?;
    Ok(sexp(cx, ans))
}

#[cold]
fn check_fn_val<'s>(cx: &mut Cx, s: Scope<'s>, val: Root<'s>) -> RResult<(Root<'s>, Vec<f64>)> {
    let val = if val.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, val, REALSXP)? } else { val };
    let r = read_real_vec(cx, val)?;
    for &v in &r {
        if !v.is_finite() {
            return Err(cx.error("Missing value or an infinity produced when evaluating the model"));
        }
    }
    Ok((val, r))
}

/// `.Call(C_numeric_deriv, expr, theta, rho, dir, eps, central)`
// R: stats/src/nls.c:numeric_deriv
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn numeric_deriv(
    cx: &mut Cx,
    s: Scope<'_>,
    expr: Root<'_>,
    theta: Root<'_>,
    rho: Root<'_>,
    dir: Root<'_>,
    eps_: Root<'_>,
    centr: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if theta.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("'theta' should be of type character"));
    }
    if rho.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("use of NULL environment is defunct"));
    }
    if rho.bind(cx).sexptype() != ENVSXP {
        return Err(cx.error("'rho' should be an environment"));
    }
    let dir = if dir.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, dir, REALSXP)? } else { dir };
    let n_theta = xlength(cx, theta)?;
    if xlength(cx, dir)? != n_theta {
        return Err(cx.error("'dir' is not a numeric vector of the correct length"));
    }
    let centr_lgl = as_logical(cx, centr)?;
    if centr_lgl == NA_LOGICAL {
        return Err(cx.error("'central' is NA, but must be TRUE or FALSE"));
    }
    let central = centr_lgl != 0;

    let rho1 = build_root(cx, s, |cx| cx.new_env(rho.bind(cx), false, 0))?;
    let pars = alloc_list(cx, s, n_theta)?;

    let eval0 = eval_in(cx, s, expr, rho1)?;
    let o = s.out(cx);
    let ans_dup = o.root();
    cx.duplicate(eval0, o)?;
    let (ans, res) = check_fn_val(cx, s, ans_dup)?;
    let n_ans = res.len();

    let r_dir = read_real_vec(cx, dir)?;
    let mut length_theta = 0usize;

    for i in 0..n_theta {
        let name_bytes = {
            let tv = theta.bind(cx).as_vector::<Char<'_>>().unwrap();
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(tv.get(i)), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|m| m.to_string())
        };
        let name_bytes = match name_bytes {
            Ok(b) => b,
            Err(m) => return Err(cx.error(&m)),
        };
        let s_name = install(cx, s, &name_bytes)?;
        let val_o = s.out(cx);
        let temp = val_o.root();
        cx.find_var(s_name, rho1, val_o)?;
        if temp.bind(cx).sexptype() == PROMSXP {
            let po = s.out(cx);
            let forced = po.root();
            cx.eval(temp, rho1, po)?;
            let name_str = String::from_utf8_lossy(&name_bytes);
            if forced.bind(cx).sexptype() == INTSXP {
                return Err(cx.error(&format!("variable '{name_str}' is integer, not numeric")));
            }
            if forced.bind(cx).sexptype() != REALSXP {
                return Err(cx.error(&format!("variable '{name_str}' is not numeric")));
            }
            let du = s.out(cx);
            let dup = du.root();
            cx.duplicate(forced, du)?;
            cx.define_var(s_name, dup, rho1)?;
            cx.mark_not_mutable(dup);
            set_vec_elt(cx, pars, i, dup)?;
            length_theta += xlength(cx, dup)?;
        } else if temp.bind(cx).sexptype() == cx.unbound().sexptype() && temp.bind(cx).sexp() == cx.unbound().sexp() {
            let name_str = String::from_utf8_lossy(&name_bytes);
            return Err(cx.error(&format!("object '{name_str}' not found")));
        } else {
            let name_str = String::from_utf8_lossy(&name_bytes);
            if temp.bind(cx).sexptype() == INTSXP {
                return Err(cx.error(&format!("variable '{name_str}' is integer, not numeric")));
            }
            if temp.bind(cx).sexptype() != REALSXP {
                return Err(cx.error(&format!("variable '{name_str}' is not numeric")));
            }
            let du = s.out(cx);
            let dup = du.root();
            cx.duplicate(temp, du)?;
            cx.define_var(s_name, dup, rho1)?;
            cx.mark_not_mutable(dup);
            set_vec_elt(cx, pars, i, dup)?;
            length_theta += xlength(cx, dup)?;
        }
    }

    let eps = as_real(cx, eps_)?;
    let mut grad = vec![0.0f64; n_ans * length_theta];
    let mut start = 0usize;

    for i in 0..n_theta {
        let par_i = {
            let pv = pars.bind(cx).as_vector::<Ref<'_>>().unwrap();
            s.root(cx, pv.get(i))
        };
        let par_len = xlength(cx, par_i)?;
        for j in 0..par_len {
            let orig_par = read_real_vec(cx, par_i)?[j];
            let xx = orig_par.abs();
            let delta = if xx == 0.0 { eps } else { xx * eps };
            let delta_val = orig_par + r_dir[i] * delta;
            let _ = cx.set_plain_shared(par_i, j, delta_val);

            let r_del = cx.scope(|cx, s2| {
                let ans_del = eval_in(cx, s2, expr, rho1)?;
                let (_, v) = check_fn_val(cx, s2, ans_del)?;
                Ok(v)
            })?;

            if central {
                let delta_val2 = orig_par - r_dir[i] * delta;
                let _ = cx.set_plain_shared(par_i, j, delta_val2);
                let r_d2 = cx.scope(|cx, s2| {
                    let ans_de2 = eval_in(cx, s2, expr, rho1)?;
                    let (_, v) = check_fn_val(cx, s2, ans_de2)?;
                    Ok(v)
                })?;
                for k in 0..n_ans {
                    grad[start + k] = r_dir[i] * (r_del[k] - r_d2[k]) / (2.0 * delta);
                }
            } else {
                for k in 0..n_ans {
                    grad[start + k] = r_dir[i] * (r_del[k] - res[k]) / delta;
                }
            }

            let _ = cx.set_plain_shared(par_i, j, orig_par);
            start += n_ans;
        }
    }

    let gradient = alloc_matrix_real(cx, s, n_ans, length_theta)?;
    write_real_vec(cx, gradient, &grad);
    set_attrib(cx, ans, b"gradient", gradient)?;
    let _ = is_na_real;
    Ok(sexp(cx, ans))
}
