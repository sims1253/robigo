//! Pure-Rust port of GNU R 4.6.2's `stats/src/loglin.c` (Algorithm AS 51):
//! `LogLin` (iterative proportional fitting of contingency table marginals).

use super::common::*;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

#[cold]
fn collap(nvar: usize, x: &[f64], y: &mut [f64], locy: usize, dim: &[i32], config: &[i32]) {
    let mut size = vec![0usize; nvar + 1];
    let mut coord = vec![0i32; nvar];

    size[0] = 1;
    let mut n = nvar;
    for k in 1..=nvar {
        let l = config[k - 1];
        if l == 0 {
            n = k - 1;
            break;
        }
        size[k] = size[k - 1] * (dim[(l - 1) as usize] as usize);
    }

    let locu = locy + size[n] - 1;
    for yj in &mut y[(locy - 1)..locu] {
        *yj = 0.0;
    }

    let mut i = 0usize;
    loop {
        let mut j = locy - 1;
        for k in 0..n {
            let l = (config[k] - 1) as usize;
            j += (coord[l] as usize) * size[k];
        }
        y[j] += x[i];
        i += 1;

        let mut advanced = false;
        for k in 0..nvar {
            coord[k] += 1;
            if coord[k] < dim[k] {
                advanced = true;
                break;
            }
            coord[k] = 0;
        }
        if !advanced {
            break;
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn adjust(nvar: usize, x: &mut [f64], y: &[f64], z: &[f64], locz: usize, dim: &[i32], config: &[i32], d: &mut f64) {
    let mut size = vec![0usize; nvar + 1];
    let mut coord = vec![0i32; nvar];

    size[0] = 1;
    let mut n = nvar;
    for k in 1..=nvar {
        let l = config[k - 1];
        if l == 0 {
            n = k - 1;
            break;
        }
        size[k] = size[k - 1] * (dim[(l - 1) as usize] as usize);
    }

    let l = size[n];
    for idx in 0..l {
        let e = (z[locz - 1 + idx] - y[idx]).abs();
        if e > *d {
            *d = e;
        }
    }

    let mut i = 0usize;
    loop {
        let mut j = 0usize;
        for k in 0..n {
            let l_idx = (config[k] - 1) as usize;
            j += (coord[l_idx] as usize) * size[k];
        }
        let kz = locz - 1 + j;
        if y[j] <= 0.0 {
            x[i] = 0.0;
        } else {
            x[i] = x[i] * z[kz] / y[j];
        }
        i += 1;

        let mut advanced = false;
        for k in 0..nvar {
            coord[k] += 1;
            if coord[k] < dim[k] {
                advanced = true;
                break;
            }
            coord[k] = 0;
        }
        if !advanced {
            break;
        }
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn loglin_core(
    cx: &mut Cx,
    nvar: usize,
    dim: &[i32],
    ncon: usize,
    config: &[i32],
    ntab: usize,
    table: &[f64],
    fit: &mut [f64],
    locmar: &mut [usize],
    nmar: usize,
    marg: &mut [f64],
    nu: usize,
    u: &mut [f64],
    maxdev: f64,
    maxit: usize,
    dev: &mut [f64],
) -> RResult<(i32, i32)> {
    if nvar == 0 {
        return Err(cx.error("no variables"));
    }
    if maxit == 0 {
        return Ok((0, 4));
    }
    let mut size = 1usize;
    for &dj in dim.iter().take(nvar) {
        if dj <= 0 {
            return Ok((0, 4));
        }
        size *= dj as usize;
    }
    if size > ntab {
        return Ok((0, 2));
    }
    let mut x = 0.0;
    let mut y = 0.0;
    for i in 0..size {
        if table[i] < 0.0 || fit[i] < 0.0 {
            return Ok((0, 4));
        }
        x += table[i];
        y += fit[i];
    }
    if y == 0.0 {
        return Ok((0, 4));
    }
    x /= y;
    for fi in &mut fit[..size] {
        *fi *= x;
    }
    if ncon == 0 || config[0] == 0 {
        return Ok((0, 0));
    }

    let mut point = 1usize;
    let mut check = vec![false; nvar];
    let mut n = ncon;
    for i in 0..ncon {
        if config[i * nvar] == 0 {
            n = i;
            break;
        }
        let mut sz = 1usize;
        check.fill(false);
        for j in 0..nvar {
            let k = config[i * nvar + j];
            if k == 0 {
                break;
            }
            if k < 0 || (k as usize) > nvar {
                return Ok((0, 1));
            }
            let ku = (k - 1) as usize;
            if check[ku] {
                return Ok((0, 1));
            }
            check[ku] = true;
            sz *= dim[ku] as usize;
        }
        if sz > nu {
            return Ok((0, 2));
        }
        locmar[i] = point;
        point += sz;
    }
    if point > nmar + 1 {
        return Ok((0, 2));
    }

    let mut icon = vec![0i32; nvar];
    for i in 0..n {
        icon.copy_from_slice(&config[i * nvar..(i + 1) * nvar]);
        collap(nvar, table, marg, locmar[i], dim, &icon);
    }

    for k in 0..maxit {
        let mut xmax = 0.0;
        for i in 0..n {
            icon.copy_from_slice(&config[i * nvar..(i + 1) * nvar]);
            collap(nvar, fit, u, 1, dim, &icon);
            adjust(nvar, fit, u, marg, locmar[i], dim, &icon, &mut xmax);
        }
        dev[k] = xmax;
        if xmax < maxdev {
            return Ok(((k + 1) as i32, 0));
        }
    }
    if maxit > 1 { Ok((maxit as i32, 3)) } else { Ok((1, 0)) }
}

/// `.Call(C_LogLin, dtab, conf, table, start, snmar, eps, iter)`
// R: stats/src/loglin.c:LogLin
#[cold]
#[allow(clippy::too_many_arguments)]
pub(super) fn log_lin(
    cx: &mut Cx,
    s: Scope<'_>,
    dtab: Root<'_>,
    conf: Root<'_>,
    table: Root<'_>,
    start: Root<'_>,
    snmar: Root<'_>,
    eps: Root<'_>,
    iter: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let nvar = xlength(cx, dtab)?;
    let ncon = ncols(cx, conf)?;
    let ntab = xlength(cx, table)?;
    let nmar = as_integer(cx, snmar)?.max(0) as usize;
    let maxit = as_integer(cx, iter)?.max(0) as usize;
    let maxdev = as_real(cx, eps)?;

    let fit_r = if start.bind(cx).sexptype() == REALSXP {
        let o = s.out(cx);
        let dup = o.root();
        cx.duplicate(start, o)?;
        dup
    } else {
        coerce_vec(cx, s, start, REALSXP)?
    };
    let dtab_r = coerce_vec(cx, s, dtab, INTSXP)?;
    let conf_r = coerce_vec(cx, s, conf, INTSXP)?;
    let table_r = coerce_vec(cx, s, table, REALSXP)?;

    let dim_v = read_int_vec(cx, dtab_r)?;
    let conf_v = read_int_vec(cx, conf_r)?;
    let table_v = read_real_vec(cx, table_r)?;
    let mut fit_v = read_real_vec(cx, fit_r)?;
    let mut locmar = vec![0usize; ncon];
    let mut marg = vec![0.0f64; nmar];
    let mut u = vec![0.0f64; ntab];
    let mut dev = vec![0.0f64; maxit];

    let (nlast, ifault) = loglin_core(
        cx,
        nvar,
        &dim_v,
        ncon,
        &conf_v,
        ntab,
        &table_v,
        &mut fit_v,
        &mut locmar,
        nmar,
        &mut marg,
        ntab,
        &mut u,
        maxdev,
        maxit,
        &mut dev,
    )?;

    match ifault {
        1 | 2 => return Err(cx.error("this should not happen")),
        3 => cx.warning("algorithm did not converge")?,
        4 => return Err(cx.error("incorrect specification of 'table' or 'start'")),
        _ => {}
    }

    write_real_vec(cx, fit_r, &fit_v);
    let dev_r = alloc_real_copy(cx, s, &dev)?;
    let nlast_r = scalar_int(cx, s, nlast)?;
    let ans = alloc_list(cx, s, 3)?;
    set_vec_elt(cx, ans, 0, fit_r)?;
    set_vec_elt(cx, ans, 1, dev_r)?;
    set_vec_elt(cx, ans, 2, nlast_r)?;
    set_names(cx, ans, &[b"fit", b"dev", b"nlast"])?;
    Ok(sexp(cx, ans))
}
