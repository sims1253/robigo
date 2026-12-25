use super::helpers::{
    alloc_int_matrix, alloc_real_root, as_int, as_real, coerce_int_vec, coerce_real_vec, ncols, nrows, read_real_vec,
};
use crate::util::try_real_slice;
use robigo_numerics::NA_REAL;
use robigo_numerics::blas::BlasMode;
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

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

/// Transpose column-major `x` (`nr x nc`) into row-major `xt` (`nr x nc`),
/// simultaneously tracking per-row finiteness and max absolute value.
fn transpose_with_meta(x: &[f64], nr: usize, nc: usize) -> (Vec<f64>, Vec<bool>, bool, f64) {
    let mut xt = vec![0.0f64; nr * nc];
    let mut row_finite = vec![true; nr];
    let mut max_abs = 0.0f64;
    const TILE: usize = 16;
    let mut c0 = 0usize;
    while c0 < nc {
        let c_end = (c0 + TILE).min(nc);
        let mut r0 = 0usize;
        while r0 < nr {
            let r_end = (r0 + TILE).min(nr);
            for c in c0..c_end {
                let col_off = c * nr;
                for r in r0..r_end {
                    let v = x[col_off + r];
                    xt[r * nc + c] = v;
                    if v.is_finite() {
                        let av = v.abs();
                        if av > max_abs {
                            max_abs = av;
                        }
                    } else {
                        row_finite[r] = false;
                    }
                }
            }
            r0 = r_end;
        }
        c0 = c_end;
    }
    let all_finite = row_finite.iter().all(|&ok| ok);
    (xt, row_finite, all_finite, max_abs)
}

#[inline]
fn euclidean_sq_finite(a: &[f64], b: &[f64]) -> f64 {
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let mut ca = a.chunks_exact(4);
    let mut cb = b.chunks_exact(4);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        let d0 = xa[0] - xb[0];
        let d1 = xa[1] - xb[1];
        let d2 = xa[2] - xb[2];
        let d3 = xa[3] - xb[3];
        s0 += d0 * d0;
        s1 += d1 * d1;
        s2 += d2 * d2;
        s3 += d3 * d3;
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
        let d = xa - xb;
        sum += d * d;
    }
    sum
}

#[inline]
fn euclidean_finite_4(rj: &[f64], r0: &[f64], r1: &[f64], r2: &[f64], r3: &[f64]) -> [f64; 4] {
    let mut a0 = [0.0f64; 4];
    let mut a1 = [0.0f64; 4];
    let mut a2 = [0.0f64; 4];
    let mut a3 = [0.0f64; 4];
    let n4 = rj.len() & !3;
    let mut k = 0usize;
    while k < n4 {
        let vj0 = rj[k];
        let vj1 = rj[k + 1];
        let vj2 = rj[k + 2];
        let vj3 = rj[k + 3];
        for (row, acc) in [(r0, &mut a0), (r1, &mut a1), (r2, &mut a2), (r3, &mut a3)] {
            let d0 = row[k] - vj0;
            let d1 = row[k + 1] - vj1;
            let d2 = row[k + 2] - vj2;
            let d3 = row[k + 3] - vj3;
            acc[0] += d0 * d0;
            acc[1] += d1 * d1;
            acc[2] += d2 * d2;
            acc[3] += d3 * d3;
        }
        k += 4;
    }
    let mut s0 = (a0[0] + a0[1]) + (a0[2] + a0[3]);
    let mut s1 = (a1[0] + a1[1]) + (a1[2] + a1[3]);
    let mut s2 = (a2[0] + a2[1]) + (a2[2] + a2[3]);
    let mut s3 = (a3[0] + a3[1]) + (a3[2] + a3[3]);
    while k < rj.len() {
        let vj = rj[k];
        let d0 = r0[k] - vj;
        let d1 = r1[k] - vj;
        let d2 = r2[k] - vj;
        let d3 = r3[k] - vj;
        s0 += d0 * d0;
        s1 += d1 * d1;
        s2 += d2 * d2;
        s3 += d3 * d3;
        k += 1;
    }
    [s0.sqrt(), s1.sqrt(), s2.sqrt(), s3.sqrt()]
}

#[inline]
fn euclidean_na(a: &[f64], b: &[f64]) -> f64 {
    let nc = a.len();
    let mut count = 0usize;
    let mut dist = 0.0;
    for k in 0..nc {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            let dev = x1 - x2;
            if !dev.is_nan() {
                dist += dev * dev;
                count += 1;
            }
        }
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist.sqrt()
}

#[inline]
fn maximum_finite(a: &[f64], b: &[f64]) -> f64 {
    let mut m0 = 0.0f64;
    let mut m1 = 0.0f64;
    let mut m2 = 0.0f64;
    let mut m3 = 0.0f64;
    let mut ca = a.chunks_exact(4);
    let mut cb = b.chunks_exact(4);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        let d0 = (xa[0] - xb[0]).abs();
        let d1 = (xa[1] - xb[1]).abs();
        let d2 = (xa[2] - xb[2]).abs();
        let d3 = (xa[3] - xb[3]).abs();
        if d0 > m0 {
            m0 = d0;
        }
        if d1 > m1 {
            m1 = d1;
        }
        if d2 > m2 {
            m2 = d2;
        }
        if d3 > m3 {
            m3 = d3;
        }
    }
    let mut m = m0.max(m1).max(m2.max(m3));
    for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
        let d = (xa - xb).abs();
        if d > m {
            m = d;
        }
    }
    m
}

#[inline]
fn maximum_finite_4(rj: &[f64], r0: &[f64], r1: &[f64], r2: &[f64], r3: &[f64]) -> [f64; 4] {
    let mut m0 = [0.0f64; 4];
    let mut m1 = [0.0f64; 4];
    let mut m2 = [0.0f64; 4];
    let mut m3 = [0.0f64; 4];
    let n4 = rj.len() & !3;
    let mut k = 0usize;
    while k < n4 {
        let vj0 = rj[k];
        let vj1 = rj[k + 1];
        let vj2 = rj[k + 2];
        let vj3 = rj[k + 3];
        for (row, acc) in [(r0, &mut m0), (r1, &mut m1), (r2, &mut m2), (r3, &mut m3)] {
            let d0 = (row[k] - vj0).abs();
            let d1 = (row[k + 1] - vj1).abs();
            let d2 = (row[k + 2] - vj2).abs();
            let d3 = (row[k + 3] - vj3).abs();
            if d0 > acc[0] {
                acc[0] = d0;
            }
            if d1 > acc[1] {
                acc[1] = d1;
            }
            if d2 > acc[2] {
                acc[2] = d2;
            }
            if d3 > acc[3] {
                acc[3] = d3;
            }
        }
        k += 4;
    }
    let mut out = [
        m0[0].max(m0[1]).max(m0[2].max(m0[3])),
        m1[0].max(m1[1]).max(m1[2].max(m1[3])),
        m2[0].max(m2[1]).max(m2[2].max(m2[3])),
        m3[0].max(m3[1]).max(m3[2].max(m3[3])),
    ];
    while k < rj.len() {
        let vj = rj[k];
        for (idx, row) in [r0, r1, r2, r3].iter().enumerate() {
            let d = (row[k] - vj).abs();
            if d > out[idx] {
                out[idx] = d;
            }
        }
        k += 1;
    }
    out
}

#[inline]
fn maximum_na(a: &[f64], b: &[f64]) -> f64 {
    let mut count = 0usize;
    let mut dist = -f64::MAX;
    for k in 0..a.len() {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            let dev = (x1 - x2).abs();
            if !dev.is_nan() {
                if dev > dist {
                    dist = dev;
                }
                count += 1;
            }
        }
    }
    if count == 0 { NA_REAL } else { dist }
}

#[inline]
fn manhattan_finite(a: &[f64], b: &[f64]) -> f64 {
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let mut ca = a.chunks_exact(4);
    let mut cb = b.chunks_exact(4);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        s0 += (xa[0] - xb[0]).abs();
        s1 += (xa[1] - xb[1]).abs();
        s2 += (xa[2] - xb[2]).abs();
        s3 += (xa[3] - xb[3]).abs();
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
        sum += (xa - xb).abs();
    }
    sum
}

#[inline]
fn manhattan_finite_4(rj: &[f64], r0: &[f64], r1: &[f64], r2: &[f64], r3: &[f64]) -> [f64; 4] {
    let mut a0 = [0.0f64; 4];
    let mut a1 = [0.0f64; 4];
    let mut a2 = [0.0f64; 4];
    let mut a3 = [0.0f64; 4];
    let n4 = rj.len() & !3;
    let mut k = 0usize;
    while k < n4 {
        let vj0 = rj[k];
        let vj1 = rj[k + 1];
        let vj2 = rj[k + 2];
        let vj3 = rj[k + 3];
        for (row, acc) in [(r0, &mut a0), (r1, &mut a1), (r2, &mut a2), (r3, &mut a3)] {
            acc[0] += (row[k] - vj0).abs();
            acc[1] += (row[k + 1] - vj1).abs();
            acc[2] += (row[k + 2] - vj2).abs();
            acc[3] += (row[k + 3] - vj3).abs();
        }
        k += 4;
    }
    let mut s0 = (a0[0] + a0[1]) + (a0[2] + a0[3]);
    let mut s1 = (a1[0] + a1[1]) + (a1[2] + a1[3]);
    let mut s2 = (a2[0] + a2[1]) + (a2[2] + a2[3]);
    let mut s3 = (a3[0] + a3[1]) + (a3[2] + a3[3]);
    while k < rj.len() {
        let vj = rj[k];
        s0 += (r0[k] - vj).abs();
        s1 += (r1[k] - vj).abs();
        s2 += (r2[k] - vj).abs();
        s3 += (r3[k] - vj).abs();
        k += 1;
    }
    [s0, s1, s2, s3]
}

#[inline]
fn manhattan_na(a: &[f64], b: &[f64]) -> f64 {
    let nc = a.len();
    let mut count = 0usize;
    let mut dist = 0.0;
    for k in 0..nc {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            let dev = (x1 - x2).abs();
            if !dev.is_nan() {
                dist += dev;
                count += 1;
            }
        }
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist
}

#[inline]
fn canberra_row(a: &[f64], b: &[f64]) -> f64 {
    let nc = a.len();
    let mut count = 0usize;
    let mut dist = 0.0;
    for k in 0..nc {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            let sum = x1.abs() + x2.abs();
            let diff = (x1 - x2).abs();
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
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist
}

fn dist_binary_row(cx: &mut Cx, a: &[f64], b: &[f64]) -> RResult<f64> {
    let mut total = 0usize;
    let mut count = 0usize;
    let mut dist = 0usize;
    for k in 0..a.len() {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            if !(x1.is_finite() && x2.is_finite()) {
                cx.warning("treating non-finite values as NA")?;
            } else {
                if x1 != 0.0 || x2 != 0.0 {
                    count += 1;
                    if !(x1 != 0.0 && x2 != 0.0) {
                        dist += 1;
                    }
                }
                total += 1;
            }
        }
    }
    if total == 0 {
        return Ok(NA_REAL);
    }
    if count == 0 {
        return Ok(0.0);
    }
    Ok(dist as f64 / count as f64)
}

#[inline]
fn minkowski_finite(a: &[f64], b: &[f64], p: f64, inv_p: f64) -> f64 {
    let mut dist = 0.0;
    for k in 0..a.len() {
        dist += (a[k] - b[k]).abs().powf(p);
    }
    dist.powf(inv_p)
}

#[inline]
fn minkowski_na(a: &[f64], b: &[f64], p: f64, inv_p: f64) -> f64 {
    let nc = a.len();
    let mut count = 0usize;
    let mut dist = 0.0;
    for k in 0..nc {
        let x1 = a[k];
        let x2 = b[k];
        if both_non_na(x1, x2) {
            let dev = x1 - x2;
            if !dev.is_nan() {
                dist += dev.abs().powf(p);
                count += 1;
            }
        }
    }
    if count == 0 {
        return NA_REAL;
    }
    if count != nc {
        dist /= count as f64 / nc as f64;
    }
    dist.powf(inv_p)
}

fn cdist_euclidean_all_finite(xt: &[f64], nr: usize, nc: usize, max_abs: f64, d: &mut [f64]) {
    // Use multi-threaded blocked AVX2 `dsyrk_upper` for well-conditioned
    // matrices, with a strict per-pair cancellation guard (d2 >= 0.25 * s ->
    // at most 2 bits of cancellation, >= 51 bits of mantissa precision). Any
    // ill-conditioned pair (such as `1e8 + rnorm`, duplicates, `1e160`, or
    // `1e-160`) falls back to exact row-major SIMD `sum((a - b)^2)`.
    if nr >= 64 && nc >= 16 && max_abs < 1.0e140 {
        let mut norm2 = vec![0.0f64; nr];
        for r in 0..nr {
            let row = &xt[r * nc..(r + 1) * nc];
            let mut s0 = 0.0;
            let mut s1 = 0.0;
            let mut s2 = 0.0;
            let mut s3 = 0.0;
            let mut chunks = row.chunks_exact(4);
            for c in chunks.by_ref() {
                s0 += c[0] * c[0];
                s1 += c[1] * c[1];
                s2 += c[2] * c[2];
                s3 += c[3] * c[3];
            }
            let mut sum = (s0 + s1) + (s2 + s3);
            for &v in chunks.remainder() {
                sum += v * v;
            }
            norm2[r] = sum;
        }
        // Quick 3-pair probe to skip `dsyrk` completely on heavily shifted
        // data like `1e8 + rnorm(n)` where nearly all pairs would fall back.
        let probe_pairs = [(0, 1), (0, nr - 1), (nr / 3, (2 * nr) / 3)];
        let any_well_conditioned = probe_pairs.iter().any(|&(a, b)| {
            let s = norm2[a] + norm2[b];
            if !(s > 1.0e-280 && s < 1.0e280) {
                return false;
            }
            let exact_sq = euclidean_sq_finite(&xt[a * nc..(a + 1) * nc], &xt[b * nc..(b + 1) * nc]);
            exact_sq >= 0.25 * s && exact_sq.is_finite()
        });
        if any_well_conditioned {
            let mut gram = vec![0.0f64; nr * nr];
            // `xt` (row-major `nr x nc`) is column-major `X^T` (`nc x nr`), so
            // `dsyrk_upper(trans=true)` computes the upper triangle of `X * X^T`.
            robigo_kernels::blas::dsyrk_upper(BlasMode::Finite, true, nr, nc, xt, nc, &mut gram, nr, None);
            let mut ij = 0usize;
            for j in 0..nr {
                let nj = norm2[j];
                let rj = &xt[j * nc..(j + 1) * nc];
                for i in (j + 1)..nr {
                    let s = nj + norm2[i];
                    let d2 = s - 2.0 * gram[j + i * nr];
                    d[ij] = if d2 >= 0.25 * s && s > 1.0e-280 && s < 1.0e280 && d2.is_finite() {
                        d2.sqrt()
                    } else {
                        euclidean_sq_finite(rj, &xt[i * nc..(i + 1) * nc]).sqrt()
                    };
                    ij += 1;
                }
            }
            return;
        }
    }

    let mut ij = 0usize;
    for j in 0..nr {
        let rj = &xt[j * nc..(j + 1) * nc];
        let mut i = j + 1;
        while i + 4 <= nr {
            let res = euclidean_finite_4(
                rj,
                &xt[i * nc..(i + 1) * nc],
                &xt[(i + 1) * nc..(i + 2) * nc],
                &xt[(i + 2) * nc..(i + 3) * nc],
                &xt[(i + 3) * nc..(i + 4) * nc],
            );
            d[ij] = res[0];
            d[ij + 1] = res[1];
            d[ij + 2] = res[2];
            d[ij + 3] = res[3];
            ij += 4;
            i += 4;
        }
        while i < nr {
            d[ij] = euclidean_sq_finite(rj, &xt[i * nc..(i + 1) * nc]).sqrt();
            ij += 1;
            i += 1;
        }
    }
}

// R: stats/src/distance.c:Cdist
pub fn cdist(
    cx: &mut Cx,
    s: Scope<'_>,
    sx: Root<'_>,
    smethod: Root<'_>,
    attrs: Root<'_>,
    sp: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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

    // Always validate/coerce `sx` before checking `n_out` or `nc`, matching
    // GNU R's `Cdist` (`coerceVector(x, REALSXP)` runs even for 1-row / 0-col
    // matrices like `dist(matrix("a", 1, 1))`).
    let x_owned = if sx.bind(cx).sexptype() != REALSXP {
        Some(coerce_real_vec(cx, s, sx)?)
    } else if try_real_slice(cx, sx).is_none() {
        Some(read_real_vec(cx, sx)?)
    } else {
        None
    };

    let n_out = nr * nr.saturating_sub(1) / 2;
    let mut d = vec![0.0f64; n_out];

    if n_out > 0 {
        if nc == 0 {
            d.fill(NA_REAL);
        } else {
            let (xt, row_finite, all_finite, max_abs) = {
                let x = x_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, sx).unwrap());
                transpose_with_meta(x, nr, nc)
            };

            match method {
                EUCLIDEAN => {
                    if all_finite {
                        cdist_euclidean_all_finite(&xt, nr, nc, max_abs, &mut d);
                    } else {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let fj = row_finite[j];
                            for i in (j + 1)..nr {
                                let ri = &xt[i * nc..(i + 1) * nc];
                                d[ij] = if fj && row_finite[i] {
                                    euclidean_sq_finite(ri, rj).sqrt()
                                } else {
                                    euclidean_na(ri, rj)
                                };
                                ij += 1;
                            }
                        }
                    }
                }
                MAXIMUM => {
                    if all_finite {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let mut i = j + 1;
                            while i + 4 <= nr {
                                let res = maximum_finite_4(
                                    rj,
                                    &xt[i * nc..(i + 1) * nc],
                                    &xt[(i + 1) * nc..(i + 2) * nc],
                                    &xt[(i + 2) * nc..(i + 3) * nc],
                                    &xt[(i + 3) * nc..(i + 4) * nc],
                                );
                                d[ij] = res[0];
                                d[ij + 1] = res[1];
                                d[ij + 2] = res[2];
                                d[ij + 3] = res[3];
                                ij += 4;
                                i += 4;
                            }
                            while i < nr {
                                d[ij] = maximum_finite(&xt[i * nc..(i + 1) * nc], rj);
                                ij += 1;
                                i += 1;
                            }
                        }
                    } else {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let fj = row_finite[j];
                            for i in (j + 1)..nr {
                                let ri = &xt[i * nc..(i + 1) * nc];
                                d[ij] = if fj && row_finite[i] { maximum_finite(ri, rj) } else { maximum_na(ri, rj) };
                                ij += 1;
                            }
                        }
                    }
                }
                MANHATTAN => {
                    if all_finite {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let mut i = j + 1;
                            while i + 4 <= nr {
                                let res = manhattan_finite_4(
                                    rj,
                                    &xt[i * nc..(i + 1) * nc],
                                    &xt[(i + 1) * nc..(i + 2) * nc],
                                    &xt[(i + 2) * nc..(i + 3) * nc],
                                    &xt[(i + 3) * nc..(i + 4) * nc],
                                );
                                d[ij] = res[0];
                                d[ij + 1] = res[1];
                                d[ij + 2] = res[2];
                                d[ij + 3] = res[3];
                                ij += 4;
                                i += 4;
                            }
                            while i < nr {
                                d[ij] = manhattan_finite(&xt[i * nc..(i + 1) * nc], rj);
                                ij += 1;
                                i += 1;
                            }
                        }
                    } else {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let fj = row_finite[j];
                            for i in (j + 1)..nr {
                                let ri = &xt[i * nc..(i + 1) * nc];
                                d[ij] =
                                    if fj && row_finite[i] { manhattan_finite(ri, rj) } else { manhattan_na(ri, rj) };
                                ij += 1;
                            }
                        }
                    }
                }
                CANBERRA => {
                    let mut ij = 0usize;
                    for j in 0..nr {
                        let rj = &xt[j * nc..(j + 1) * nc];
                        for i in (j + 1)..nr {
                            d[ij] = canberra_row(&xt[i * nc..(i + 1) * nc], rj);
                            ij += 1;
                        }
                    }
                }
                BINARY => {
                    if all_finite {
                        let nwords = nc.div_ceil(64);
                        let mut bits = vec![0u64; nr * nwords];
                        for r in 0..nr {
                            let row = &xt[r * nc..(r + 1) * nc];
                            let bw = &mut bits[r * nwords..(r + 1) * nwords];
                            for (k, &v) in row.iter().enumerate() {
                                if v != 0.0 {
                                    bw[k >> 6] |= 1u64 << (k & 63);
                                }
                            }
                        }
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let bj = &bits[j * nwords..(j + 1) * nwords];
                            for i in (j + 1)..nr {
                                let bi = &bits[i * nwords..(i + 1) * nwords];
                                let mut count = 0u32;
                                let mut dist = 0u32;
                                for w in 0..nwords {
                                    count += (bi[w] | bj[w]).count_ones();
                                    dist += (bi[w] ^ bj[w]).count_ones();
                                }
                                d[ij] = if count == 0 { 0.0 } else { dist as f64 / count as f64 };
                                ij += 1;
                            }
                        }
                    } else {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            for i in (j + 1)..nr {
                                d[ij] = dist_binary_row(cx, &xt[i * nc..(i + 1) * nc], rj)?;
                                ij += 1;
                            }
                        }
                    }
                }
                MINKOWSKI => {
                    let inv_p = 1.0 / rp;
                    if all_finite && rp == 1.0 {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            for i in (j + 1)..nr {
                                d[ij] = manhattan_finite(&xt[i * nc..(i + 1) * nc], rj);
                                ij += 1;
                            }
                        }
                    } else if all_finite && rp == 2.0 {
                        cdist_euclidean_all_finite(&xt, nr, nc, max_abs, &mut d);
                    } else if all_finite {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            for i in (j + 1)..nr {
                                d[ij] = minkowski_finite(&xt[i * nc..(i + 1) * nc], rj, rp, inv_p);
                                ij += 1;
                            }
                        }
                    } else {
                        let mut ij = 0usize;
                        for j in 0..nr {
                            let rj = &xt[j * nc..(j + 1) * nc];
                            let fj = row_finite[j];
                            for i in (j + 1)..nr {
                                let ri = &xt[i * nc..(i + 1) * nc];
                                d[ij] = if fj && row_finite[i] {
                                    minkowski_finite(ri, rj, rp, inv_p)
                                } else {
                                    minkowski_na(ri, rj, rp, inv_p)
                                };
                                ij += 1;
                            }
                        }
                    }
                }
                _ => unreachable!(),
            }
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

/// `.Call(C_DoubleCentre, A)` — mutates `A` in place, matching GNU R.
// R: stats/src/dblcen.c:DoubleCentre
#[cold]
pub fn double_centre(cx: &mut Cx, _s: Scope<'_>, sa: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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

// R: stats/src/hclust-utils.c:cutree
#[cold]
pub fn cutree(cx: &mut Cx, s: Scope<'_>, smerge: Root<'_>, swhich: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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

// R: stats/src/kmeans.c:kmeans_Lloyd
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn kmeans_lloyd_impl(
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
pub fn kmeans_macqueen_impl(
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

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Encoding, OwnedIsolate};

    #[test]
    fn cdist_coerces_one_row_and_zero_col_matrices() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let method =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[EUCLIDEAN])?.finish().into()))).unwrap();
            let attrs =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(0)?.finish().into()))).unwrap();
            let p = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[2.0f64])?.finish().into()))).unwrap();

            // 1x1 character matrix `matrix("a", 1, 1)`: coercion runs and returns 0-length real vector
            // (and emits the coercion warning rather than short-circuiting before coerce).
            let x_str = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"a", Encoding::Native))).unwrap();
            let dim11 =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 1i32])?.finish().into()))).unwrap();
            robigo_rtbuiltins::attrib::set_attrib(cx, x_str, b"dim", dim11).unwrap();
            cx.clear_warnings();
            let _ = cdist(cx, s, x_str, method, attrs, p).unwrap();
            let warns: Vec<Vec<u8>> = cx.collected_warnings().into_iter().map(|(_, m)| m.bytes().to_vec()).collect();
            assert_eq!(warns, vec![b"NAs introduced by coercion".to_vec()]);

            // 1x1 list matrix (non-coercible to double): must error even when n_out == 0.
            let x_list =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(1)?.finish().into()))).unwrap();
            robigo_rtbuiltins::attrib::set_attrib(cx, x_list, b"dim", dim11).unwrap();
            let err = cdist(cx, s, x_list, method, attrs, p).unwrap_err();
            cx.resolve_exit(err, None);
        });
    }
}
