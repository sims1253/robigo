//! Pure-Rust port of GNU R 4.6.2's `src/library/stats/src/eureka.f`.
//!
//! Solves the Toeplitz matrix equation `toep(r) * f = g(1 + .)` using
//! Levinson-Durbin recursion.

/// Levinson-Durbin Toeplitz solver (`eureka.f:eureka`).
///
/// - `lr`: number of equations (`>= 1`).
/// - `r`: autocorrelation/autocovariance vector of length `>= lr + 1`.
/// - `g`: right-hand side vector of length `>= lr + 1`.
/// - `f`: column-major `lr x lr` output matrix (length `>= lr * lr`); row `l`,
///   column `j` (1-based) is stored at `(j - 1) * lr + (l - 1)`.
/// - `var`: output innovations variance vector of length `>= lr`.
/// - `a`: scratch workspace of length `>= lr`.
// R: eureka.f:eureka
#[cold]
pub fn eureka(lr: usize, r: &[f64], g: &[f64], f: &mut [f64], var: &mut [f64], a: &mut [f64]) {
    if lr == 0 {
        return;
    }
    let mut v = r[0];
    let mut d = r[1];
    a[0] = 1.0;
    f[0] = g[1] / v;
    let mut q = f[0] * r[1];
    var[0] = (1.0 - f[0] * f[0]) * r[0];
    if lr == 1 {
        return;
    }
    for l in 2..=lr {
        a[l - 1] = -d / v;
        if l > 2 {
            let l1 = (l - 2) / 2;
            let l2 = l1 + 1;
            for j in 2..=l2 {
                let hold = a[j - 1];
                let k = l - j + 1;
                a[j - 1] += a[l - 1] * a[k - 1];
                a[k - 1] += a[l - 1] * hold;
            }
            if 2 * l1 != l - 2 {
                a[l2] *= 1.0 + a[l - 1];
            }
        }
        v += a[l - 1] * d;
        // f(l, l) at col l-1, row l-1
        let f_ll = (g[l] - q) / v;
        f[(l - 1) * lr + (l - 1)] = f_ll;
        for j in 1..l {
            let prev = f[(j - 1) * lr + (l - 2)];
            f[(j - 1) * lr + (l - 1)] = prev + f_ll * a[l - j];
        }
        var[l - 1] = var[l - 2] * (1.0 - f_ll * f_ll);
        if l == lr {
            return;
        }
        d = 0.0;
        q = 0.0;
        for i in 1..=l {
            let k = l - i + 2;
            d += a[i - 1] * r[k - 1];
            q += f[(i - 1) * lr + (l - 1)] * r[k - 1];
        }
    }
}
