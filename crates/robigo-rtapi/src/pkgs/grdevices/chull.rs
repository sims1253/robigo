//! Planar convex hull (`chull`, Eddy's ACM TOMS algorithm 523).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/chull.c`.

use super::run_native;
use robigo_rtcore::{Ref, Sexp};

/// Partition the `m` points of `x` whose 1-based subscripts are in `in_idx`
/// by the line joining points `ii` and `jj` (1-based).
// R: chull.c:split
#[allow(clippy::too_many_arguments)]
fn split(
    n: usize,
    x: &[f64],
    m: usize,
    in_idx: &[i32],
    ii: i32,
    jj: i32,
    s: i32,
    iabv: &mut [i32],
    na: &mut usize,
    maxa: &mut usize,
    ibel: &mut [i32],
    nb: &mut usize,
    maxb: &mut usize,
) {
    let ii_u = (ii - 1) as usize;
    let jj_u = (jj - 1) as usize;
    let xt = x[ii_u];
    let vert = x[jj_u] == xt;
    let d1 = x[jj_u + n] - x[ii_u + n];
    let mut neg_dir = false;
    let mut a = 0.0;
    let mut b = 0.0;
    if vert {
        neg_dir = (s > 0 && d1 < 0.0) || (s < 0 && d1 > 0.0);
    } else {
        a = d1 / (x[jj_u] - xt);
        b = x[ii_u + n] - a * xt;
    }
    let mut up = 0.0;
    *na = 0;
    *maxa = 0;
    let mut down = 0.0;
    *nb = 0;
    *maxb = 0;
    for &is in &in_idx[..m] {
        let is_u = (is - 1) as usize;
        let z = if vert { if neg_dir { xt - x[is_u] } else { x[is_u] - xt } } else { x[is_u + n] - a * x[is_u] - b };
        if z > 0.0 {
            if s == -2 {
                continue;
            }
            iabv[*na] = is;
            *na += 1;
            if z >= up {
                up = z;
                *maxa = *na;
            }
        } else if s != 2 && z < 0.0 {
            ibel[*nb] = is;
            *nb += 1;
            if z <= down {
                down = z;
                *maxb = *nb;
            }
        }
    }
}

/// Core Eddy ACM TOMS 523 convex hull algorithm.
/// Uses 1-based indexing in `in_arr`, `ia`, `ib`, `ih`, `il` (each of length `n + 1`,
/// with index 0 unused) to preserve exact parity with GNU R's `chull.c:in_chull`.
// R: chull.c:in_chull
fn in_chull(n: usize, x: &[f64]) -> Vec<i32> {
    if n == 0 {
        return Vec::new();
    }
    let m = n;
    let mut in_arr = vec![0i32; m + 1];
    for i in 1..=m {
        in_arr[i] = i as i32;
    }
    let mut ia = vec![0i32; m + 1];
    let mut ib = vec![0i32; m + 1];
    let mut ih = vec![0i32; m + 1];
    let mut il = vec![0usize; m + 1];

    let x_at = |k: i32| -> f64 { x[(k - 1) as usize] };
    let y_at = |k: i32| -> f64 { x[(k - 1) as usize + n] };

    let finish = |nh_plus1: usize, ih: &mut [i32], ia: &mut [i32], il: &[usize]| -> Vec<i32> {
        let nh = nh_plus1 - 1;
        ia[1..=nh].copy_from_slice(&ih[1..=nh]);
        let mut j = il[1];
        for slot in &mut ih[2..=nh] {
            *slot = ia[j];
            j = il[j];
        }
        // GNU R reverses ih[0..nh] when writing ans
        (0..nh).map(|i| ih[nh - i]).collect()
    };

    if m == 1 {
        ih[1] = in_arr[1];
        il[1] = 1;
        return finish(2, &mut ih, &mut ia, &il);
    }

    il[1] = 2;
    il[2] = 1;
    let mut kn = in_arr[1];
    let mut kx = in_arr[2];
    if m == 2 {
        ih[1] = kx;
        ih[2] = kn;
        let nh = if x_at(kn) == x_at(kx) && y_at(kn) == y_at(kx) { 2 } else { 3 };
        return finish(nh, &mut ih, &mut ia, &il);
    }

    let mp1 = m + 1;
    let mut min_idx = 1usize;
    let mut mx_idx = 1usize;
    kx = in_arr[1];
    let mut maxe = false;
    let mut mine = false;
    for i in 2..=m {
        let j = in_arr[i];
        let d1 = x_at(j) - x_at(kx);
        if d1 > 0.0 {
            maxe = false;
            mx_idx = i;
            kx = j;
        } else if d1 == 0.0 {
            maxe = true;
        }
        let d2 = x_at(j) - x_at(kn);
        if d2 < 0.0 {
            mine = false;
            min_idx = i;
            kn = j;
        } else if d2 == 0.0 {
            mine = true;
        }
    }

    if kx == kn {
        // All m points lie on a vertical line
        kx = in_arr[1];
        kn = in_arr[1];
        for &j in &in_arr[1..=m] {
            if y_at(j) > y_at(kx) {
                kx = j;
            }
            if y_at(j) < y_at(kn) {
                kn = j;
            }
        }
        if kx == kn {
            ih[1] = in_arr[1];
            il[1] = 1;
            return finish(2, &mut ih, &mut ia, &il);
        }
        ih[1] = kx;
        ih[2] = kn;
        let nh = if x_at(kn) == x_at(kx) && y_at(kn) == y_at(kx) { 2 } else { 3 };
        return finish(nh, &mut ih, &mut ia, &il);
    }

    if maxe {
        for (i, &j) in in_arr.iter().enumerate().take(m + 1).skip(1) {
            if x_at(j) != x_at(kx) {
                continue;
            }
            if y_at(j) <= y_at(kx) {
                continue;
            }
            mx_idx = i;
            kx = j;
        }
    }
    if mine {
        for (i, &j) in in_arr.iter().enumerate().take(m + 1).skip(1) {
            if x_at(j) != x_at(kn) {
                continue;
            }
            if y_at(j) >= y_at(kn) {
                continue;
            }
            min_idx = i;
            kn = j;
        }
    }

    ih[1] = kx;
    ih[2] = kn;
    let mut nh = 3usize;
    let mut inh = 1usize;
    let mut nib = 1usize;
    let mut ma = m;
    in_arr[mx_idx] = in_arr[m];
    in_arr[m] = kx;
    let mm = m - 2;
    if min_idx == m {
        min_idx = mx_idx;
    }
    in_arr[min_idx] = in_arr[m - 1];
    in_arr[m - 1] = kn;

    let mut mb = 0usize;
    let mut mxa = 0usize;
    let mut nb_root = 0usize;
    let mut mxbb = 0usize;
    split(
        n,
        x,
        mm,
        &in_arr[1..],
        ih[1],
        ih[2],
        0,
        &mut ia[1..],
        &mut mb,
        &mut mxa,
        &mut ib[1..],
        &mut nb_root,
        &mut mxbb,
    );
    ia[ma] = nb_root as i32;

    // First traverse the LEFT HALF of the tree
    'left_outer: loop {
        nib += ia[ma] as usize;
        ma -= 1;
        loop {
            if mxa != 0 {
                il[nh] = il[inh];
                il[inh] = nh;
                ih[nh] = ia[mxa];
                ia[mxa] = ia[mb];
                mb -= 1;
                nh += 1;
                if mb != 0 {
                    let ilinh = il[inh];
                    let mut mbb = 0usize;
                    let mut nb_tmp = 0usize;
                    let mut mxb_tmp = 0usize;
                    // Copy input slice because ia[1..] is both input and output
                    let ia_in: Vec<i32> = ia[1..=mb].to_vec();
                    split(
                        n,
                        x,
                        mb,
                        &ia_in,
                        ih[inh],
                        ih[ilinh],
                        1,
                        &mut ia[1..],
                        &mut mbb,
                        &mut mxa,
                        &mut ib[nib..],
                        &mut nb_tmp,
                        &mut mxb_tmp,
                    );
                    ia[ma] = nb_tmp as i32;
                    mb = mbb;
                    continue 'left_outer;
                }
                inh = il[inh];
            }

            loop {
                inh = il[inh];
                ma += 1;
                nib -= ia[ma] as usize;
                if ma >= m {
                    break 'left_outer;
                }
                if ia[ma] != 0 {
                    break;
                }
            }
            let ilinh = il[inh];
            let cnt = ia[ma] as usize;
            let ib_in: Vec<i32> = ib[nib..nib + cnt].to_vec();
            let mut mbb = 0usize;
            let mut mxb_tmp = 0usize;
            split(
                n,
                x,
                cnt,
                &ib_in,
                ih[inh],
                ih[ilinh],
                2,
                &mut ia[1..],
                &mut mb,
                &mut mxa,
                &mut ib[nib..],
                &mut mbb,
                &mut mxb_tmp,
            );
            ia[ma] = mbb as i32;
        }
    }

    // Now traverse the RIGHT HALF of the tree
    let mut mxb = mxbb;
    ma = m;
    mb = ia[ma] as usize;
    let mut nia = 1usize;
    ia[ma] = 0;

    'right_outer: loop {
        nia += ia[ma] as usize;
        ma -= 1;
        loop {
            if mxb != 0 {
                il[nh] = il[inh];
                il[inh] = nh;
                ih[nh] = ib[mxb];
                ib[mxb] = ib[mb];
                mb -= 1;
                nh += 1;
                if mb != 0 {
                    let ilinh = il[inh];
                    let ib_in: Vec<i32> = ib[nib..nib + mb].to_vec();
                    let mut na_tmp = 0usize;
                    let mut mxa_tmp = 0usize;
                    let mut mbb = 0usize;
                    split(
                        n,
                        x,
                        mb,
                        &ib_in,
                        ih[inh],
                        ih[ilinh],
                        -1,
                        &mut ia[nia..],
                        &mut na_tmp,
                        &mut mxa_tmp,
                        &mut ib[nib..],
                        &mut mbb,
                        &mut mxb,
                    );
                    ia[ma] = na_tmp as i32;
                    mb = mbb;
                    continue 'right_outer;
                }
                inh = il[inh];
            }

            loop {
                inh = il[inh];
                ma += 1;
                if ma == mp1 {
                    break 'right_outer;
                }
                nia -= ia[ma] as usize;
                if ia[ma] != 0 {
                    break;
                }
            }
            let ilinh = il[inh];
            let cnt = ia[ma] as usize;
            let ia_in: Vec<i32> = ia[nia..nia + cnt].to_vec();
            let mut mbb = 0usize;
            let mut mxa_tmp = 0usize;
            split(
                n,
                x,
                cnt,
                &ia_in,
                ih[inh],
                ih[ilinh],
                -2,
                &mut ia[nia..],
                &mut mbb,
                &mut mxa_tmp,
                &mut ib[nib..],
                &mut mb,
                &mut mxb,
            );
        }
    }

    finish(nh, &mut ih, &mut ia, &il)
}

/// `.Call(C_chull, x)`.
// R: chull.c:chull
pub(super) extern "C" fn chull(x: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let xr = s.root(cx, Ref::from_sexp(x, cx));
                let n = robigo_rtbuiltins::attrib::get_value(xr.bind(cx), b"dim")
                    .and_then(|d| d.as_vector::<i32>())
                    .and_then(|v| (!v.is_empty()).then(|| v.get(0)))
                    .unwrap_or(0) as usize;
                let xv = s.capture(cx, |cx, o| {
                    robigo_rtbuiltins::coerce::coerce_vector(cx, xr, robigo_rtcore::types::REALSXP, o)
                })?;
                let coords: Vec<f64> = match xv.bind(cx).as_vector::<f64>() {
                    Some(v) => (0..v.len()).map(|i| v.get(i)).collect(),
                    None => Vec::new(),
                };
                let ans = if n == 0 || coords.len() < 2 * n { Vec::new() } else { in_chull(n, &coords) };
                let out = s.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}
