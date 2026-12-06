//! Pure-Rust port of GNU R 4.6.2's `src/library/stats/src/lminfl.f`.
//!
//! Computes regression diagnostics: hat matrix diagonal and leave-one-out
//! residual standard deviations (`sigma`).

use robigo_numerics::linpack::{Qrsl, dqrsl};

/// Linear model influence diagnostics (`lminfl.f:lminfl`).
///
/// - `x`: `ldx x k` column-major QR decomposition from `dqrdc`/`dqrdc2`.
/// - `ldx`, `n`, `k`, `q`: dimensions (`ldx >= n`, `k <= n`).
/// - `qraux`: length `k` auxiliary QR information.
/// - `resid`: `n x q` column-major residuals.
/// - `hat`: length `n` output diagonal of the hat matrix.
/// - `sigma`: `n x q` column-major output leave-one-out residual standard deviations.
/// - `tol`: tolerance for snapping `hat[i]` to `1.0`.
// R: lminfl.f:lminfl
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn lminfl(
    x: &mut [f64],
    ldx: usize,
    n: usize,
    k: usize,
    q: usize,
    qraux: &[f64],
    resid: &[f64],
    hat: &mut [f64],
    sigma: &mut [f64],
    tol: f64,
) {
    for h in hat.iter_mut().take(n) {
        *h = 0.0;
    }

    let mut qy = vec![0.0_f64; n];
    let mut y_col = vec![0.0_f64; n];

    for j in 0..k {
        y_col.fill(0.0);
        y_col[j] = 1.0;
        let mut out = Qrsl { qy: Some(&mut qy), qty: None, b: None, rsd: None, xb: None };
        let _info = dqrsl(x, ldx, n, k, qraux, &y_col, &mut out, 10000);
        for i in 0..n {
            hat[i] += qy[i] * qy[i];
        }
    }

    for h in hat.iter_mut().take(n) {
        if *h >= 1.0 - tol {
            *h = 1.0;
        }
    }

    let denom = (n as isize - k as isize - 1) as f64;
    for j in 0..q {
        let col = j * n;
        let mut sum = 0.0;
        for i in 0..n {
            let r = resid[col + i];
            sum += r * r;
        }
        for i in 0..n {
            if hat[i] < 1.0 {
                let r = resid[col + i];
                sigma[col + i] = ((sum - r * r / (1.0 - hat[i])) / denom).sqrt();
            } else {
                sigma[col + i] = (sum / denom).sqrt();
            }
        }
    }
}
