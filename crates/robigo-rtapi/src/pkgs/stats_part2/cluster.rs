//! Pure-Rust port of GNU R 4.6.2's clustering & distance C routines:
//! - `distance.c` (`Cdist`)
//! - `dblcen.c` (`DoubleCentre`)
//! - `hclust-utils.c` (`cutree`)
//! - `kmeans.c` (`kmeans_Lloyd`, `kmeans_MacQueen`)

use super::helpers::{
    alloc_int_matrix, alloc_real_root, as_int, as_real, coerce_int_vec, coerce_real_vec, ncols, nrows, read_real_vec,
};
use robigo_numerics::NA_REAL;
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

// =========================================================================
// distance.c: Cdist
// =========================================================================

const EUCLIDEAN: i32 = 1;
const MAXIMUM: i32 = 2;
const MANHATTAN: i32 = 3;
const CANBERRA: i32 = 4;
const BINARY: i32 = 5;
const MINKOWSKI: i32 = 6;

#[inline]
fn both_non_na(a: f64, b: f64) -> bool {
    !a.is_nan() && !b.is_nan()
}

fn r_euclidean(x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize) -> f64 {
    let mut count = 0usize;
    let mut dist = 0.0;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            let dev = x[i1] - x[i2];
            if !dev.is_nan() {
                dist += dev * dev;
                count += 1;
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist.sqrt()
}

fn r_maximum(x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize) -> f64 {
    let mut count = 0usize;
    let mut dist = -f64::MAX;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            let dev = (x[i1] - x[i2]).abs();
            if !dev.is_nan() {
                if dev > dist {
                    dist = dev;
                }
                count += 1;
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if count == 0 { NA_REAL } else { dist }
}

fn r_manhattan(x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize) -> f64 {
    let mut count = 0usize;
    let mut dist = 0.0;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            let dev = (x[i1] - x[i2]).abs();
            if !dev.is_nan() {
                dist += dev;
                count += 1;
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist
}

fn r_canberra(x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize) -> f64 {
    let mut count = 0usize;
    let mut dist = 0.0;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            let sum = x[i1].abs() + x[i2].abs();
            let diff = (x[i1] - x[i2]).abs();
            if sum > f64::MIN_POSITIVE || diff > f64::MIN_POSITIVE {
                let mut dev = diff / sum;
                if !dev.is_nan() {
                    dist += dev;
                    count += 1;
                } else if !diff.is_finite() && diff == sum {
                    dev = 1.0;
                    dist += dev;
                    count += 1;
                }
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist
}

fn r_dist_binary(cx: &mut Cx, x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize) -> RResult<f64> {
    let mut total = 0usize;
    let mut count = 0usize;
    let mut dist = 0usize;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            if !(x[i1].is_finite() && x[i2].is_finite()) {
                cx.warning("treating non-finite values as NA")?;
            } else {
                if x[i1] != 0.0 || x[i2] != 0.0 {
                    count += 1;
                    if !(x[i1] != 0.0 && x[i2] != 0.0) {
                        dist += 1;
                    }
                }
                total += 1;
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if total == 0 {
        return Ok(NA_REAL);
    }
    if count == 0 {
        return Ok(0.0);
    }
    Ok(dist as f64 / count as f64)
}

fn r_minkowski(x: &[f64], nr: usize, nc: usize, mut i1: usize, mut i2: usize, p: f64) -> f64 {
    let mut count = 0usize;
    let mut dist = 0.0;
    for _ in 0..nc {
        if both_non_na(x[i1], x[i2]) {
            let dev = x[i1] - x[i2];
            if !dev.is_nan() {
                dist += dev.abs().powf(p);
                count += 1;
            }
        }
        i1 += nr;
        i2 += nr;
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist.powf(1.0 / p)
}

/// `.Call(C_Cdist, x, method, attrs, p)`
// R: stats/src/distance.c:Cdist
#[cold]
pub(crate) fn cdist(
    cx: &mut Cx,
    s: Scope<'_>,
    sx: Root<'_>,
    smethod: Root<'_>,
    attrs: Root<'_>,
    sp: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let nr = nrows(cx, sx)?.max(0) as usize;
    let nc = ncols(cx, sx)?.max(0) as usize;
    let method = as_int(cx, smethod)?;
    let rp = as_real(cx, sp)?;

    if method == MINKOWSKI && (!rp.is_finite() || rp <= 0.0) {
        return Err(cx.error("distance(): invalid p"));
    }
    if !(EUCLIDEAN..=MINKOWSKI).contains(&method) {
        return Err(cx.error("distance(): invalid distance"));
    }

    let x = if sx.bind(cx).sexptype() != REALSXP { coerce_real_vec(cx, s, sx)? } else { read_real_vec(cx, sx)? };

    let n_out = nr * nr.saturating_sub(1) / 2;
    let mut d = vec![0.0f64; n_out];
    let mut ij = 0usize;
    for j in 0..nr {
        for i in (j + 1)..nr {
            d[ij] = match method {
                EUCLIDEAN => r_euclidean(&x, nr, nc, i, j),
                MAXIMUM => r_maximum(&x, nr, nc, i, j),
                MANHATTAN => r_manhattan(&x, nr, nc, i, j),
                CANBERRA => r_canberra(&x, nr, nc, i, j),
                BINARY => r_dist_binary(cx, &x, nr, nc, i, j)?,
                MINKOWSKI => r_minkowski(&x, nr, nc, i, j, rp),
                _ => unreachable!(),
            };
            ij += 1;
        }
    }

    let ans = alloc_real_root(cx, s, &d)?;
    let attr_names = robigo_rtbuiltins::attrib::get_value(attrs.bind(cx), b"names").map(|r| s.root(cx, r));
    if let Some(names_root) = attr_names {
        let n_attrs = attrs.bind(cx).len().unwrap_or(0);
        for i in 0..n_attrs {
            let name_bytes = {
                let nms = names_root.bind(cx).as_vector::<Char<'_>>();
                nms.map(|v| v.get(i).bytes().to_vec())
            };
            let val_root = {
                let lv = attrs.bind(cx).as_vector::<Ref<'_>>();
                lv.map(|v| s.root(cx, v.get(i)))
            };
            if let (Some(nb), Some(vr)) = (name_bytes, val_root) {
                robigo_rtbuiltins::attrib::set_attrib(cx, ans, &nb, vr)?;
            }
        }
    }
    Ok(ans.bind(cx).sexp())
}

// =========================================================================
// dblcen.c: DoubleCentre
// =========================================================================

/// `.Call(C_DoubleCentre, A)` — mutates `A` in place, matching GNU R.
// R: stats/src/dblcen.c:DoubleCentre
#[cold]
pub(crate) fn double_centre(cx: &mut Cx, _s: Scope<'_>, sa: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = nrows(cx, sa)?.max(0) as usize;
    let mut a = read_real_vec(cx, sa)?;
    for i in 0..n {
        let mut sum = 0.0;
        for j in 0..n {
            sum += a[i + j * n];
        }
        sum /= n as f64;
        for j in 0..n {
            a[i + j * n] -= sum;
        }
    }
    for j in 0..n {
        let mut sum = 0.0;
        for i in 0..n {
            sum += a[i + j * n];
        }
        sum /= n as f64;
        for i in 0..n {
            a[i + j * n] -= sum;
        }
    }
    for (idx, &v) in a.iter().enumerate() {
        cx.set_plain_shared::<f64>(sa, idx, v)?;
    }
    Ok(sa.bind(cx).sexp())
}

// =========================================================================
// hclust-utils.c: cutree
// =========================================================================

/// `.Call(C_cutree, merge, which)`
// R: stats/src/hclust-utils.c:cutree
#[cold]
pub(crate) fn cutree(cx: &mut Cx, s: Scope<'_>, smerge: Root<'_>, swhich: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = (nrows(cx, smerge)?.max(0) as usize) + 1;
    let i_merge = coerce_int_vec(cx, s, smerge)?;
    let i_which = coerce_int_vec(cx, s, swhich)?;
    let nw = i_which.len();

    let mut sing = vec![true; n + 1];
    let mut m_nr = vec![0usize; n + 1];
    let mut z = vec![0i32; n + 1];
    let mut i_ans = vec![0i32; n * nw];

    for k in 1..n {
        let m1 = i_merge[k - 1];
        let m2 = i_merge[n - 1 + k - 1];

        if m1 < 0 && m2 < 0 {
            let a = (-m1) as usize;
            let b = (-m2) as usize;
            m_nr[a] = k;
            m_nr[b] = k;
            sing[a] = false;
            sing[b] = false;
        } else if m1 < 0 || m2 < 0 {
            let (atom, cl) = if m1 < 0 { ((-m1) as usize, m2 as usize) } else { ((-m2) as usize, m1 as usize) };
            for l in 1..=n {
                if m_nr[l] == cl {
                    m_nr[l] = k;
                }
            }
            m_nr[atom] = k;
            sing[atom] = false;
        } else {
            let c1 = m1 as usize;
            let c2 = m2 as usize;
            for l in 1..=n {
                if m_nr[l] == c1 || m_nr[l] == c2 {
                    m_nr[l] = k;
                }
            }
        }

        let mut found_j = false;
        let mut mm = 0usize;
        for j in 0..nw {
            if i_which[j] == (n - k) as i32 {
                if !found_j {
                    found_j = true;
                    z[1..=n].fill(0);
                    let mut nclust = 0i32;
                    mm = j * n;
                    for l in 1..=n {
                        let dst = mm + (l - 1);
                        if sing[l] {
                            nclust += 1;
                            i_ans[dst] = nclust;
                        } else {
                            if z[m_nr[l]] == 0 {
                                nclust += 1;
                                z[m_nr[l]] = nclust;
                            }
                            i_ans[dst] = z[m_nr[l]];
                        }
                    }
                } else {
                    let dst = j * n;
                    for l in 0..n {
                        i_ans[dst + l] = i_ans[mm + l];
                    }
                }
            }
        }
    }

    for j in 0..nw {
        if i_which[j] == n as i32 {
            let base = j * n;
            for l in 1..=n {
                i_ans[base + l - 1] = l as i32;
            }
        }
    }

    let mat = alloc_int_matrix(cx, s, n, nw, &i_ans)?;
    Ok(mat.bind(cx).sexp())
}

// =========================================================================
// kmeans.c: kmeans_Lloyd, kmeans_MacQueen (.C entries)
// =========================================================================

// R: stats/src/kmeans.c:kmeans_Lloyd
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn kmeans_lloyd_impl(
    x: &[f64],
    n: usize,
    p: usize,
    cen: &mut [f64],
    k: usize,
    cl: &mut [i32],
    maxiter: &mut i32,
    nc: &mut [i32],
    wss: &mut [f64],
) {
    let max_it = *maxiter;
    cl[..n].fill(-1);
    let mut iter = 0i32;
    while iter < max_it {
        let mut updated = false;
        let mut inew = 0i32;
        for i in 0..n {
            let mut best = f64::INFINITY;
            for j in 0..k {
                let mut dd = 0.0;
                for c in 0..p {
                    let tmp = x[i + n * c] - cen[j + k * c];
                    dd += tmp * tmp;
                }
                if dd < best {
                    best = dd;
                    inew = (j + 1) as i32;
                }
            }
            if cl[i] != inew {
                updated = true;
                cl[i] = inew;
            }
        }
        if !updated {
            break;
        }
        cen[..k * p].fill(0.0);
        nc[..k].fill(0);
        for i in 0..n {
            let it = (cl[i] - 1) as usize;
            nc[it] += 1;
            for c in 0..p {
                cen[it + c * k] += x[i + c * n];
            }
        }
        for j in 0..(k * p) {
            cen[j] /= nc[j % k] as f64;
        }
        iter += 1;
    }
    *maxiter = iter + 1;
    wss[..k].fill(0.0);
    for i in 0..n {
        let it = (cl[i] - 1) as usize;
        for c in 0..p {
            let tmp = x[i + n * c] - cen[it + k * c];
            wss[it] += tmp * tmp;
        }
    }
}

// R: stats/src/kmeans.c:kmeans_MacQueen
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn kmeans_macqueen_impl(
    x: &[f64],
    n: usize,
    p: usize,
    cen: &mut [f64],
    k: usize,
    cl: &mut [i32],
    maxiter: &mut i32,
    nc: &mut [i32],
    wss: &mut [f64],
) {
    let max_it = *maxiter;
    let mut inew = 0usize;
    for i in 0..n {
        let mut best = f64::INFINITY;
        for j in 0..k {
            let mut dd = 0.0;
            for c in 0..p {
                let tmp = x[i + n * c] - cen[j + k * c];
                dd += tmp * tmp;
            }
            if dd < best {
                best = dd;
                inew = j + 1;
            }
        }
        if cl[i] != inew as i32 {
            cl[i] = inew as i32;
        }
    }
    cen[..k * p].fill(0.0);
    nc[..k].fill(0);
    for i in 0..n {
        let it = (cl[i] - 1) as usize;
        nc[it] += 1;
        for c in 0..p {
            cen[it + c * k] += x[i + c * n];
        }
    }
    for j in 0..(k * p) {
        cen[j] /= nc[j % k] as f64;
    }

    let mut iter = 0i32;
    while iter < max_it {
        let mut updated = false;
        for i in 0..n {
            let mut best = f64::INFINITY;
            for j in 0..k {
                let mut dd = 0.0;
                for c in 0..p {
                    let tmp = x[i + n * c] - cen[j + k * c];
                    dd += tmp * tmp;
                }
                if dd < best {
                    best = dd;
                    inew = j;
                }
            }
            let iold = (cl[i] - 1) as usize;
            if iold != inew {
                updated = true;
                cl[i] = (inew + 1) as i32;
                nc[iold] -= 1;
                nc[inew] += 1;
                for c in 0..p {
                    cen[iold + k * c] += (cen[iold + k * c] - x[i + n * c]) / nc[iold] as f64;
                    cen[inew + k * c] += (x[i + n * c] - cen[inew + k * c]) / nc[inew] as f64;
                }
            }
        }
        if !updated {
            break;
        }
        iter += 1;
    }

    *maxiter = iter + 1;
    wss[..k].fill(0.0);
    for i in 0..n {
        let it = (cl[i] - 1) as usize;
        for c in 0..p {
            let tmp = x[i + n * c] - cen[it + k * c];
            wss[it] += tmp * tmp;
        }
    }
}
