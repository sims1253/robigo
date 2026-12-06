//! PORT optimizer core utilities, machine constants, callbacks, and parameter
//! checking (`port.c`, `portsrc.f:divset/dv7dfl/dr7mdc/dparck/drldst/...`).

use robigo_numerics::linpack::{ddot, dnrm2};

/// Callbacks for PORT optimizer trace output and user-interrupt checks.
///
/// Corresponds to `ditsum`, `dn2cvp`, `dn2rdp`, `ds7cpr`, and `stopx` in
/// GNU R's `port.c` / `portsrc.f`.
pub trait PortCallbacks {
    /// Iteration summary hook (`port.c:ditsum`).
    fn ditsum(&mut self, _d: &[f64], _g: &[f64], _iv: &mut [i32], _v: &mut [f64], _x: &[f64]) {}
    /// Covariance matrix print hook (`port.c:dn2cvp`).
    fn dn2cvp(&mut self, _iv: &[i32], _p: usize, _v: &[f64]) {}
    /// Regression diagnostics print hook (`port.c:dn2rdp`).
    fn dn2rdp(&mut self, _iv: &[i32], _n: usize, _rd: &[f64], _v: &[f64]) {}
    /// Linear parameters print hook (`port.c:ds7cpr`).
    fn ds7cpr(&mut self, _c: &[f64], _iv: &[i32], _l: usize) {}
    /// User-interrupt hook (`portsrc.f:stopx`); return `true` to stop early.
    fn stopx(&mut self) -> bool {
        false
    }
}

/// Default no-op callbacks for PORT optimizer routines.
#[derive(Default, Debug, Clone, Copy)]
pub struct NoopPortCallbacks;
impl PortCallbacks for NoopPortCallbacks {}

/// Machine-dependent constants used by PORT (`portsrc.f:DR7MDC`).
///
/// - `1`: smallest positive normal `f64` (`d1mach(1)`)
/// - `2`: `sqrt(256 * eta) / 16`
/// - `3`: unit roundoff `f64::EPSILON` (`d1mach(4)`)
/// - `4`: `sqrt(machep)`
/// - `5`: `sqrt(big / 256) * 16`
/// - `6`: largest finite `f64` (`d1mach(2)`)
// R: portsrc.f:DR7MDC
#[inline]
pub fn dr7mdc(k: i32) -> f64 {
    let big = f64::MAX;
    let eta = f64::MIN_POSITIVE;
    let machep = f64::EPSILON;
    match k {
        1 => eta,
        2 => (256.0 * eta).sqrt() / 16.0,
        3 => machep,
        4 => machep.sqrt(),
        5 => (big / 256.0).sqrt() * 16.0,
        6 => big,
        _ => 0.0,
    }
}

/// Inner product of two vectors (`port.c:dd7tpr`).
// R: port.c:dd7tpr
#[inline]
pub fn dd7tpr(p: usize, x: &[f64], y: &[f64]) -> f64 {
    ddot(p, x, y)
}

/// `w[i] = a * x[i] + y[i]` (`port.c:dv2axy`).
// R: port.c:dv2axy
#[inline]
pub fn dv2axy(n: usize, w: &mut [f64], a: f64, x: &[f64], y: &[f64]) {
    for i in 0..n {
        w[i] = a * x[i] + y[i];
    }
}

/// In-place `y[i] = a * x[i] + y[i]` (when `w` aliases `y` in `dv2axy`).
#[inline]
pub fn dv2axy_inplace_y(n: usize, a: f64, x: &[f64], y: &mut [f64]) {
    for i in 0..n {
        y[i] += a * x[i];
    }
}

/// Euclidean 2-norm of a vector (`port.c:dv2nrm`).
// R: port.c:dv2nrm
#[inline]
pub fn dv2nrm(n: usize, x: &[f64]) -> f64 {
    dnrm2(n, x)
}

/// Copy `n` doubles from `src` to `dest` (`port.c:dv7cpy`).
// R: port.c:dv7cpy
#[inline]
pub fn dv7cpy(n: usize, dest: &mut [f64], src: &[f64]) {
    if n > 0 {
        dest[..n].copy_from_slice(&src[..n]);
    }
}

/// Apply forward permutation: `x[i] = x_old[ip[i] - 1]` (`port.c:dv7ipr`).
// R: port.c:dv7ipr
pub fn dv7ipr(n: usize, ip: &[i32], x: &mut [f64]) {
    let mut xcp = vec![0.0_f64; n];
    for i in 0..n {
        xcp[i] = x[(ip[i] - 1) as usize];
    }
    x[..n].copy_from_slice(&xcp);
}

/// Apply reverse permutation: `x[ip[i] - 1] = x_old[i]` (`port.c:dv7prm`).
// R: port.c:dv7prm
pub fn dv7prm(n: usize, ip: &[i32], x: &mut [f64]) {
    let mut xcp = vec![0.0_f64; n];
    for i in 0..n {
        xcp[(ip[i] - 1) as usize] = x[i];
    }
    x[..n].copy_from_slice(&xcp);
}

/// Scale `src` by `scal` into `dest` (`port.c:dv7scl`).
// R: port.c:dv7scl
#[inline]
pub fn dv7scl(n: usize, dest: &mut [f64], scal: f64, src: &[f64]) {
    for i in 0..n {
        dest[i] = scal * src[i];
    }
}

/// In-place scale `x[i] *= scal` (when `dest` aliases `src` in `dv7scl`).
#[inline]
pub fn dv7scl_inplace(n: usize, x: &mut [f64], scal: f64) {
    for v in x.iter_mut().take(n) {
        *v *= scal;
    }
}

/// Fill `dest[..n]` with constant `c` (`port.c:dv7scp`).
// R: port.c:dv7scp
#[inline]
pub fn dv7scp(n: usize, dest: &mut [f64], c: f64) {
    dest[..n].fill(c);
}

/// Swap `x[..n]` and `y[..n]` (`port.c:dv7swp`).
// R: port.c:dv7swp
#[inline]
pub fn dv7swp(n: usize, x: &mut [f64], y: &mut [f64]) {
    x[..n].swap_with_slice(&mut y[..n]);
}

/// Copy `n` integers from `src` to `dest` (`port.c:i7copy`).
// R: port.c:i7copy
#[inline]
pub fn i7copy(n: usize, dest: &mut [i32], src: &[i32]) {
    if n > 0 {
        dest[..n].copy_from_slice(&src[..n]);
    }
}

/// Invert 1-based permutation `y` into `x` (`port.c:i7pnvr`).
// R: port.c:i7pnvr
#[inline]
pub fn i7pnvr(n: usize, x: &mut [i32], y: &[i32]) {
    for i in 0..n {
        x[(y[i] - 1) as usize] = (i + 1) as i32;
    }
}

/// Shift `x[k-1..n]` left circularly by one position (`portsrc.f:DV7SHF`, `k` 1-based).
// R: portsrc.f:DV7SHF
pub fn dv7shf(n: usize, k: usize, x: &mut [f64]) {
    if k >= n || k == 0 {
        return;
    }
    let t = x[k - 1];
    for i in (k - 1)..(n - 1) {
        x[i] = x[i + 1];
    }
    x[n - 1] = t;
}

/// Shift `x[k-1..n]` left circularly if `k > 0`, or `x[-k-1..n]` right circularly if `k < 0`
/// (`portsrc.f:I7SHFT`).
// R: portsrc.f:I7SHFT
pub fn i7shft(n: usize, k: i32, x: &mut [i32]) {
    if k < 0 {
        let k1 = (-k) as usize;
        if k1 >= n {
            return;
        }
        let t = x[n - 1];
        for i in ((k1 - 1)..(n - 1)).rev() {
            x[i + 1] = x[i];
        }
        x[k1 - 1] = t;
    } else {
        let k1 = k as usize;
        if k1 >= n || k1 == 0 {
            return;
        }
        let t = x[k1 - 1];
        for i in (k1 - 1)..(n - 1) {
            x[i] = x[i + 1];
        }
        x[n - 1] = t;
    }
}

/// Set `x[i] = y[i] * z[i]^k` for `k = 1` or `-1` (`portsrc.f:DV7VMP`).
// R: portsrc.f:DV7VMP
#[inline]
pub fn dv7vmp(n: usize, x: &mut [f64], y: &[f64], z: &[f64], k: i32) {
    if k < 0 {
        for i in 0..n {
            x[i] = y[i] / z[i];
        }
    } else {
        for i in 0..n {
            x[i] = y[i] * z[i];
        }
    }
}

/// In-place `x[i] = x[i] * z[i]^k` (when `x` aliases `y` in `dv7vmp`).
#[inline]
pub fn dv7vmp_inplace_y(n: usize, x: &mut [f64], z: &[f64], k: i32) {
    if k < 0 {
        for i in 0..n {
            x[i] /= z[i];
        }
    } else {
        for i in 0..n {
            x[i] *= z[i];
        }
    }
}

/// Relative difference between `x` and `x0` scaled by `d` (`portsrc.f:DRLDST`).
// R: portsrc.f:DRLDST
pub fn drldst(p: usize, d: &[f64], x: &[f64], x0: &[f64]) -> f64 {
    let mut emax = 0.0;
    let mut xmax = 0.0;
    for i in 0..p {
        let t = (d[i] * (x[i] - x0[i])).abs();
        if emax < t {
            emax = t;
        }
        let tx = d[i] * (x[i].abs() + x0[i].abs());
        if xmax < tx {
            xmax = tx;
        }
    }
    if xmax > 0.0 { emax / xmax } else { 0.0 }
}

/// Supply default values to `v` (`portsrc.f:DV7DFL`).
///
/// `alg == 1` for regression (`nls`), `alg == 2` for general optimization (`nlminb`).
// R: portsrc.f:DV7DFL
#[cold]
pub fn dv7dfl(alg: i32, _lv: usize, v: &mut [f64]) {
    let machep = dr7mdc(3);
    v[30] = if machep > 1.0e-10 { machep * machep } else { 1.0e-20 }; // AFCTOL = 31
    v[21] = 0.5; // DECFAC = 22
    let sqteps = dr7mdc(4);
    v[40] = 0.6; // DFAC = 41
    v[38] = 1.0e-6; // DTINIT = 39
    let mepcrt = machep.powf(1.0 / 3.0);
    v[39] = 1.0; // D0INIT = 40
    v[18] = 0.1; // EPSLON = 19
    v[22] = 2.0; // INCFAC = 23
    v[34] = 1.0; // LMAX0 = 35
    v[35] = 1.0; // LMAXS = 36
    v[19] = -0.1; // PHMNFC = 20
    v[20] = 0.1; // PHMXFC = 21
    v[23] = 0.1; // RDFCMN = 24
    v[24] = 4.0; // RDFCMX = 25
    v[31] = (1.0e-10_f64).max(mepcrt * mepcrt); // RFCTOL = 32
    v[36] = v[31]; // SCTOL = 37
    v[25] = 0.1; // TUNER1 = 26
    v[26] = 1.0e-4; // TUNER2 = 27
    v[27] = 0.75; // TUNER3 = 28
    v[28] = 0.5; // TUNER4 = 29
    v[29] = 0.75; // TUNER5 = 30
    v[32] = sqteps; // XCTOL = 33
    v[33] = 100.0 * machep; // XFTOL = 34

    if alg == 1 {
        v[46] = (1.0e-6_f64).max(100.0 * machep); // COSMIN = 47
        v[37] = 0.0; // DINIT = 38
        v[43] = sqteps; // DELTA0 = 44
        v[41] = mepcrt; // DLTFDC = 42
        v[42] = sqteps; // DLTFDJ = 43
        v[44] = 1.5; // FUZZ = 45
        v[45] = dr7mdc(5); // RLIMIT = 46
        v[48] = 1.0e-3; // RSPTOL = 49
        v[49] = 1.0e-4; // SIGMIN = 50
    } else {
        v[42] = 0.8; // BIAS = 43
        v[37] = -1.0; // DINIT = 38
        v[41] = 1000.0 * machep; // ETA0 = 42
    }
}

/// Supply default values for `iv` and `v` (`port.c:Rf_divset` / `divset`).
///
/// `alg == 1` for regression (`nls`), `alg == 2` for general optimization (`nlminb`).
// R: port.c:Rf_divset
#[cold]
pub fn divset(alg: i32, iv: &mut [i32], liv: usize, lv: usize, v: &mut [f64]) -> Result<(), &'static str> {
    const MINIV: [usize; 5] = [0, 82, 59, 103, 103];
    const MINV: [usize; 5] = [0, 98, 71, 101, 85];

    if 21 <= liv {
        iv[20] = 0; // PRUNIT = 21
    }
    if 51 <= liv {
        iv[50] = alg; // ALGSAV = 51
    }
    if !(1..=4).contains(&alg) {
        return Err("Rf_divset: alg must be 1, 2, 3, or 4");
    }
    let miv = MINIV[alg as usize];
    if liv < miv {
        iv[0] = 15;
        return Ok(());
    }
    let mv = MINV[alg as usize];
    if lv < mv {
        iv[0] = 16;
        return Ok(());
    }
    let alg1 = (alg - 1) % 2 + 1;
    dv7dfl(alg1, lv, v);
    iv[0] = 12;
    if alg > 2 {
        return Err("port algorithms 3 or higher are not supported");
    }
    iv[2] = 0; // IVNEED = 3
    iv[43] = miv as i32; // LASTIV = 44
    iv[44] = mv as i32; // LASTV = 45
    iv[41] = (mv + 1) as i32; // LMAT = 42
    iv[16] = 200; // MXFCAL = 17
    iv[17] = 150; // MXITER = 18
    iv[18] = 0; // OUTLEV = 19
    iv[19] = 1; // PARPRT = 20
    iv[57] = (miv + 1) as i32; // PERM = 58
    iv[21] = 0; // SOLPRT = 22
    iv[22] = 0; // STATPR = 23
    iv[3] = 0; // VNEED = 4
    iv[23] = 1; // X0PRT = 24

    if alg1 >= 2 {
        iv[15] = 0; // DTYPE = 16
        iv[24] = 1; // INITS = 25
        iv[51] = 0; // NFCOV = 52
        iv[52] = 0; // NGCOV = 53
        iv[49] = 25; // NVDFLT = 50
        iv[48] = if alg > 2 { 61 } else { 47 }; // PARSAV = 49
        v[30] = 0.0; // AFCTOL = 31 (R 2.12.0+: skip |f(x)| test)
    } else {
        iv[13] = 3; // COVPRT = 14
        iv[14] = 1; // COVREQ = 15
        iv[15] = 1; // DTYPE = 16
        iv[70] = 0; // HC = 71
        iv[74] = 0; // IERR = 75
        iv[24] = 0; // INITH = 25
        iv[75] = 0; // IPIVOT = 76
        iv[49] = 32; // NVDFLT = 50
        iv[59] = if alg > 2 { 61 } else { 58 }; // VSAVE = 60
        iv[48] = iv[59] + 9; // PARSAV = 49
        iv[79] = 1; // QRTYP = 80
        iv[56] = 3; // RDREQ = 57
        iv[77] = 0; // RMAT = 78
    }
    Ok(())
}

/// Check PORT parameters (`portsrc.f:DPARCK`).
// R: portsrc.f:DPARCK
pub fn dparck(alg: i32, d: &[f64], iv: &mut [i32], liv: usize, lv: usize, n: usize, v: &mut [f64]) {
    const ALGSAV: usize = 51;
    const DINIT: usize = 38;
    const DTYPE: usize = 16;
    const DTYPE0: usize = 54;
    const EPSLON: usize = 19;
    const IVNEED: usize = 3;
    const LASTIV: usize = 44;
    const LASTV: usize = 45;
    const LMAT: usize = 42;
    const NEXTIV: usize = 46;
    const NEXTV: usize = 47;
    const NVDFLT: usize = 50;
    const OLDN: usize = 38;
    const PARPRT: usize = 20;
    const PARSAV: usize = 49;
    const PERM: usize = 58;
    const PRUNIT: usize = 21;
    const VNEED: usize = 4;

    const IJMP: usize = 33;
    const JLIM: [usize; 4] = [0, 24, 0, 24];
    const NDFLT: [usize; 4] = [32, 25, 32, 25];
    const MINIV: [usize; 4] = [82, 59, 103, 103];

    let tiny = dr7mdc(1);
    let machep = dr7mdc(3);
    let big = dr7mdc(6);
    let bigrt = dr7mdc(5);

    let vm: [f64; 34] = [
        1.0e-3, -0.99, 1.0e-3, 1.0e-2, 1.2, 1.0e-2, 1.2, 0.0, 0.0, 1.0e-3, -1.0, machep, 0.0, machep, 0.0, 0.0, tiny,
        tiny, 0.0, -10.0, 0.0, 0.0, 0.0, machep, machep, machep, 1.01, 1.0e10, machep, 0.0, 0.0, 0.0, machep, 0.0,
    ];
    let vx: [f64; 34] = [
        0.9, -1.0e-3, 10.0, 0.8, 100.0, 0.8, 100.0, 0.5, 0.5, 1.0, 1.0, big, big, 0.1, 1.0, 1.0, big, big, 1.0, big,
        big, big, 1.0, 1.0, 1.0, 1.0, 1.0e10, bigrt, 1.0, big, 1.0, 1.0, 1.0, 1.0,
    ];

    let pu = if PRUNIT <= liv { iv[PRUNIT - 1] } else { 0 };
    if ALGSAV <= liv && alg != iv[ALGSAV - 1] {
        iv[0] = 67;
        return;
    }
    if !(1..=4).contains(&alg) {
        iv[0] = 67;
        return;
    }
    let mut miv1 = MINIV[(alg - 1) as usize];
    if iv[0] == 15 {
        if LASTIV <= liv {
            iv[LASTIV - 1] = miv1 as i32;
        }
        if LASTV <= liv {
            iv[LASTV - 1] = 0;
        }
        return;
    }
    let alg1 = ((alg - 1) % 2 + 1) as usize;
    if iv[0] == 0 {
        let _ = divset(alg, iv, liv, lv, v);
    }
    let mut iv1 = iv[0];
    if iv1 == 13 || iv1 == 12 {
        if PERM <= liv {
            miv1 = miv1.max((iv[PERM - 1] - 1).max(0) as usize);
        }
        let miv2 = if IVNEED <= liv { miv1 + iv[IVNEED - 1].max(0) as usize } else { miv1 };
        if LASTIV <= liv {
            iv[LASTIV - 1] = miv2 as i32;
        }
        if liv < miv1 {
            iv[0] = 15;
            return;
        }
        iv[IVNEED - 1] = 0;
        iv[LASTV - 1] = iv[VNEED - 1].max(0) + iv[LMAT - 1] - 1;
        iv[VNEED - 1] = 0;
        if liv < miv2 {
            iv[0] = 15;
            if pu != 0 && (lv as i32) < iv[LASTV - 1] {
                iv[0] = 16;
            }
            return;
        }
        if (lv as i32) < iv[LASTV - 1] {
            iv[0] = 16;
            return;
        }
    }

    if (12..=14).contains(&iv1) {
        if n < 1 {
            iv[0] = 81;
            return;
        }
        if iv1 != 14 {
            iv[NEXTIV - 1] = iv[PERM - 1];
            iv[NEXTV - 1] = iv[LMAT - 1];
        }
        if iv1 == 13 {
            return;
        }
        let k = (iv[PARSAV - 1] as usize) - EPSLON;
        dv7dfl(alg1 as i32, lv - k, &mut v[k..]);
        iv[DTYPE0 - 1] = 2 - alg1 as i32;
        iv[OLDN - 1] = n as i32;
    } else {
        if n as i32 != iv[OLDN - 1] {
            iv[0] = 17;
            return;
        }
        if !(1..=11).contains(&iv1) {
            iv[0] = 80;
            return;
        }
    }

    if iv1 == 14 {
        iv1 = 12;
    }

    let mut m = 0i32;
    let mut i = 1usize;
    let j = JLIM[alg1 - 1];
    let ndfalt = NDFLT[alg1 - 1];
    for (k, _l) in (EPSLON..).zip(1..=ndfalt) {
        let vk = v[k - 1];
        if !(vk >= vm[i - 1] && vk <= vx[i - 1]) {
            m = k as i32;
        }
        i += 1;
        if i == j {
            i = IJMP;
        }
    }

    if iv[NVDFLT - 1] != ndfalt as i32 {
        iv[0] = 51;
        return;
    }

    if !((iv[DTYPE - 1] > 0 || v[DINIT - 1] > 0.0) && iv1 == 12) {
        for &di in d.iter().take(n) {
            if di <= 0.0 {
                m = 18;
            }
        }
    }
    if m != 0 {
        iv[0] = m;
        return;
    }

    if pu == 0 || iv[PARPRT - 1] == 0 {
        return;
    }

    iv[DTYPE0 - 1] = iv[DTYPE - 1];
    let parsv1 = (iv[PARSAV - 1] - 1) as usize;
    let nvdflt = iv[NVDFLT - 1] as usize;
    let eps_copy: Vec<f64> = v[(EPSLON - 1)..(EPSLON - 1 + nvdflt)].to_vec();
    v[parsv1..parsv1 + nvdflt].copy_from_slice(&eps_copy);
}
