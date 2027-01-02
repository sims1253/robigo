use super::common::*;
use robigo_heap::{NA_INTEGER, NA_REAL, Rcomplex};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

const M_PI_4: f64 = std::f64::consts::FRAC_PI_4;
const M_SQRT_3: f64 = 1.732_050_807_568_877_2;

struct FftPlan {
    old_n: i32,
    nfac: [i32; 20],
    m_fac: i32,
    kt: i32,
    maxf: i32,
    maxp: i32,
}

struct FftScratch {
    at: Vec<f64>,
    ck: Vec<f64>,
    bt: Vec<f64>,
    sk: Vec<f64>,
    np: Vec<i32>,
}

impl FftScratch {
    fn new(maxf: usize, maxp: usize) -> Self {
        Self {
            at: vec![0.0f64; maxf + 1],
            ck: vec![0.0f64; maxf + 1],
            bt: vec![0.0f64; maxf + 1],
            sk: vec![0.0f64; maxf + 1],
            np: vec![0i32; maxp + 1],
        }
    }
}

impl FftPlan {
    fn factor(n: i32) -> Option<Self> {
        if n <= 0 {
            return None;
        }
        let mut plan = Self { old_n: n, nfac: [0; 20], m_fac: 0, kt: 0, maxf: 0, maxp: 0 };
        let mut k = n;
        if k == 1 {
            plan.maxf = 1;
            plan.maxp = 1;
            return Some(plan);
        }
        while k % 16 == 0 {
            plan.nfac[plan.m_fac as usize] = 4;
            plan.m_fac += 1;
            k /= 16;
        }
        let mut kchanged = false;
        let mut sqrtk = (k as f64).sqrt() as i32;
        let mut j = 3i32;
        while j <= sqrtk {
            let jj = j * j;
            while k % jj == 0 {
                plan.nfac[plan.m_fac as usize] = j;
                plan.m_fac += 1;
                k /= jj;
                kchanged = true;
            }
            if kchanged {
                kchanged = false;
                sqrtk = (k as f64).sqrt() as i32;
            }
            j += 2;
        }

        if k <= 4 {
            plan.kt = plan.m_fac;
            plan.nfac[plan.m_fac as usize] = k;
            if k != 1 {
                plan.m_fac += 1;
            }
        } else {
            if k % 4 == 0 {
                plan.nfac[plan.m_fac as usize] = 2;
                plan.m_fac += 1;
                k /= 4;
            }
            plan.kt = plan.m_fac;
            plan.maxp = (plan.kt + plan.kt + 2).max(k - 1);
            let mut d = 2i32;
            loop {
                if k % d == 0 {
                    plan.nfac[plan.m_fac as usize] = d;
                    plan.m_fac += 1;
                    k /= d;
                }
                if d > i32::MAX - 2 {
                    break;
                }
                d = ((d + 1) / 2) * 2 + 1;
                if d > k {
                    break;
                }
            }
        }

        if plan.m_fac <= plan.kt + 1 {
            plan.maxp = plan.m_fac + plan.kt + 1;
        }
        if plan.m_fac + plan.kt > 20 {
            return None;
        }
        if plan.kt != 0 {
            let mut jj = plan.kt;
            while jj != 0 {
                jj -= 1;
                plan.nfac[plan.m_fac as usize] = plan.nfac[jj as usize];
                plan.m_fac += 1;
            }
        }
        plan.maxf = plan.nfac[(plan.m_fac - plan.kt - 1) as usize];
        if plan.kt > 0 {
            plan.maxf = plan.maxf.max(plan.nfac[(plan.kt - 1) as usize]);
        }
        if plan.kt > 1 {
            plan.maxf = plan.maxf.max(plan.nfac[(plan.kt - 2) as usize]);
        }
        if plan.kt > 2 {
            plan.maxf = plan.maxf.max(plan.nfac[(plan.kt - 3) as usize]);
        }
        if plan.maxf == 0 {
            return None;
        }
        Some(plan)
    }

    fn work_with_scratch(
        &self,
        data: &mut [Rcomplex],
        nseg: i32,
        n: i32,
        nspn: i32,
        isn: i32,
        scratch: &mut FftScratch,
    ) -> bool {
        if self.old_n == 0 || n != self.old_n || nseg <= 0 || nspn <= 0 || isn == 0 {
            return false;
        }
        let nspan = n * nspn;
        let ntot = nspan * nseg;
        let mut nfac_copy = self.nfac;
        fftmx(
            data,
            ntot,
            n,
            nspan,
            isn,
            self.m_fac,
            self.kt,
            &mut scratch.at,
            &mut scratch.ck,
            &mut scratch.bt,
            &mut scratch.sk,
            &mut scratch.np,
            &mut nfac_copy,
        );
        true
    }
}

/// Singleton's mixed-radix FFT (`stats/src/fft.c:fftmx`) operating directly on
/// `&mut [Rcomplex]` with `inc = |isn| = 2`, where 1-based `a[2*k + 1]` is `ab[k].r`
/// and `b[2*k + 1]` is `ab[k].i`.
// R: stats/src/fft.c:fftmx
#[allow(clippy::too_many_arguments, clippy::many_single_char_names)]
fn fftmx(
    ab: &mut [Rcomplex],
    ntot: i32,
    n: i32,
    nspan: i32,
    isn: i32,
    m: i32,
    mut kt: i32,
    at: &mut [f64],
    ck: &mut [f64],
    bt: &mut [f64],
    sk: &mut [f64],
    np: &mut [i32],
    nfac: &mut [i32; 20],
) {
    #[inline(always)]
    fn fft_idx(idx: i32) -> usize {
        debug_assert_eq!((idx - 1) & 1, 0);
        ((idx - 1) >> 1) as usize
    }

    // 1-based indexing helpers matching Singleton's `a--; b--;` with `inc = 2`.
    macro_rules! a {
        ($idx:expr) => {
            ab[fft_idx($idx)].r
        };
    }
    macro_rules! b {
        ($idx:expr) => {
            ab[fft_idx($idx)].i
        };
    }

    let inc = isn.abs();
    let mut nt = inc * ntot;
    let ks = inc * nspan;
    let mut rad = M_PI_4;
    let mut s72 = rad / 0.625;
    let c72 = s72.cos();
    s72 = s72.sin();
    let mut s120 = 0.5 * M_SQRT_3;
    if isn <= 0 {
        s72 = -s72;
        s120 = -s120;
        rad = -rad;
    }

    let mut kspan = ks;
    let mut nn = nt - inc;
    let mut jc = ks / n;

    let lim = 32;
    let klim = lim * jc;
    let mut i = 0i32;
    let mut jf = 0i32;
    let mut maxf = nfac[(m - kt - 1) as usize];
    if kt > 0 {
        maxf = maxf.max(nfac[(kt - 1) as usize]);
    }

    let (mut c1, mut c2, mut c3): (f64, f64, f64);
    let (mut s1, mut s2, mut s3): (f64, f64, f64);
    let mut k3: i32 = 0;

    'transform: loop {
        // L_start:
        let dr = (8.0 * jc as f64) / kspan as f64;
        let cd_sin = (0.5 * dr * rad).sin();
        let cd = 2.0 * cd_sin * cd_sin;
        let sd = (dr * rad).sin();
        let mut kk = 1i32;
        i += 1;

        if nfac[(i - 1) as usize] == 2 {
            // Factor of 2
            kspan /= 2;
            let mut k1 = kspan + 2;
            loop {
                loop {
                    let k2 = kk + kspan;
                    let ak = a!(k2);
                    let bk = b!(k2);
                    a!(k2) = a!(kk) - ak;
                    b!(k2) = b!(kk) - bk;
                    a!(kk) += ak;
                    b!(kk) += bk;
                    kk = k2 + kspan;
                    if kk > nn {
                        break;
                    }
                }
                kk -= nn;
                if kk > jc {
                    break;
                }
            }
            if kk > kspan {
                break 'transform; // goto L_fin
            }
            'f2_l60: loop {
                c1 = 1.0 - cd;
                s1 = sd;
                let mut mm = (k1 / 2).min(klim);
                loop {
                    // L80:
                    loop {
                        let k2 = kk + kspan;
                        let ak = a!(kk) - a!(k2);
                        let bk = b!(kk) - b!(k2);
                        a!(kk) += a!(k2);
                        b!(kk) += b!(k2);
                        a!(k2) = c1 * ak - s1 * bk;
                        b!(k2) = s1 * ak + c1 * bk;
                        kk = k2 + kspan;
                        if kk >= nt {
                            break;
                        }
                    }
                    let k2 = kk - nt;
                    c1 = -c1;
                    kk = k1 - k2;
                    if kk > k2 {
                        continue; // goto L80
                    }
                    kk += jc;
                    if kk <= mm {
                        // L70:
                        let ak = c1 - (cd * c1 + sd * s1);
                        s1 = (sd * c1 - cd * s1) + s1;
                        c1 = ak;
                        continue; // goto L80
                    }
                    if kk >= k2 {
                        k1 = k1 + inc + inc;
                        kk = (k1 - kspan) / 2 + jc;
                        if kk <= jc + jc {
                            continue 'f2_l60;
                        }
                        continue 'transform; // goto L_start
                    }
                    s1 = ((kk - 1) / jc) as f64 * dr * rad;
                    c1 = s1.cos();
                    s1 = s1.sin();
                    mm = (k1 / 2).min(mm + klim);
                }
            }
        } else if nfac[(i - 1) as usize] == 4 {
            // Factor of 4
            kspan /= 4;
            'f4_l120: loop {
                c1 = 1.0;
                s1 = 0.0;
                c2 = 0.0;
                c3 = 0.0;
                s2 = 0.0;
                s3 = 0.0;
                let mut mm = kspan.min(klim);
                let mut compute_c23 = false;
                loop {
                    if compute_c23 {
                        // L140:
                        c2 = c1 * c1 - s1 * s1;
                        s2 = c1 * s1 * 2.0;
                        c3 = c2 * c1 - s2 * s1;
                        s3 = c2 * s1 + s2 * c1;
                    }
                    // L150:
                    loop {
                        let k1 = kk + kspan;
                        let k2 = k1 + kspan;
                        k3 = k2 + kspan;
                        let akp = a!(kk) + a!(k2);
                        let akm = a!(kk) - a!(k2);
                        let ajp = a!(k1) + a!(k3);
                        let ajm = a!(k1) - a!(k3);
                        a!(kk) = akp + ajp;
                        let ajp = akp - ajp;
                        let bkp = b!(kk) + b!(k2);
                        let bkm = b!(kk) - b!(k2);
                        let bjp = b!(k1) + b!(k3);
                        let bjm = b!(k1) - b!(k3);
                        b!(kk) = bkp + bjp;
                        let bjp = bkp - bjp;
                        let (akp2, akm2, bkp2, bkm2) = if isn < 0 {
                            (akm + bjm, akm - bjm, bkm - ajm, bkm + ajm)
                        } else {
                            (akm - bjm, akm + bjm, bkm + ajm, bkm - ajm)
                        };
                        if s1 == 0.0 {
                            a!(k1) = akp2;
                            b!(k1) = bkp2;
                            a!(k2) = ajp;
                            b!(k2) = bjp;
                            a!(k3) = akm2;
                            b!(k3) = bkm2;
                        } else {
                            a!(k1) = akp2 * c1 - bkp2 * s1;
                            b!(k1) = akp2 * s1 + bkp2 * c1;
                            a!(k2) = ajp * c2 - bjp * s2;
                            b!(k2) = ajp * s2 + bjp * c2;
                            a!(k3) = akm2 * c3 - bkm2 * s3;
                            b!(k3) = akm2 * s3 + bkm2 * c3;
                        }
                        kk = k3 + kspan;
                        if kk > nt {
                            break;
                        }
                    }
                    // L170:
                    kk = kk - nt + jc;
                    if kk <= mm {
                        // L130:
                        c2 = c1 - (cd * c1 + sd * s1);
                        s1 = (sd * c1 - cd * s1) + s1;
                        c1 = c2;
                        compute_c23 = true;
                        continue;
                    }
                    if kk < kspan {
                        // L200:
                        s1 = ((kk - 1) / jc) as f64 * dr * rad;
                        c1 = s1.cos();
                        s1 = s1.sin();
                        mm = kspan.min(mm + klim);
                        compute_c23 = true;
                        continue;
                    }
                    kk = kk - kspan + inc;
                    if kk <= jc {
                        continue 'f4_l120;
                    }
                    if kspan == jc {
                        break 'transform; // goto L_fin
                    }
                    continue 'transform; // goto L_start
                }
            }
        } else {
            // Odd factors (3, 5, or general odd k)
            let mut k = nfac[(i - 1) as usize];
            let kspnn = kspan;
            kspan /= k;
            if k == 3 {
                loop {
                    let k1 = kk + kspan;
                    let k2 = k1 + kspan;
                    let ak0 = a!(kk);
                    let bk0 = b!(kk);
                    let aj = a!(k1) + a!(k2);
                    let bj = b!(k1) + b!(k2);
                    a!(kk) = ak0 + aj;
                    b!(kk) = bk0 + bj;
                    let ak = -0.5 * aj + ak0;
                    let bk = -0.5 * bj + bk0;
                    let aj = (a!(k1) - a!(k2)) * s120;
                    let bj = (b!(k1) - b!(k2)) * s120;
                    a!(k1) = ak - bj;
                    b!(k1) = bk + aj;
                    a!(k2) = ak + bj;
                    b!(k2) = bk - aj;
                    kk = k2 + kspan;
                    if kk < nn {
                        continue;
                    }
                    kk -= nn;
                    if kk > kspan {
                        break;
                    }
                }
            } else if k == 5 {
                c2 = c72 * c72 - s72 * s72;
                s2 = 2.0 * c72 * s72;
                loop {
                    let k1 = kk + kspan;
                    let k2 = k1 + kspan;
                    k3 = k2 + kspan;
                    let k4 = k3 + kspan;
                    let akp = a!(k1) + a!(k4);
                    let akm = a!(k1) - a!(k4);
                    let bkp = b!(k1) + b!(k4);
                    let bkm = b!(k1) - b!(k4);
                    let ajp = a!(k2) + a!(k3);
                    let ajm = a!(k2) - a!(k3);
                    let bjp = b!(k2) + b!(k3);
                    let bjm = b!(k2) - b!(k3);
                    let aa = a!(kk);
                    let bb = b!(kk);
                    a!(kk) = aa + akp + ajp;
                    b!(kk) = bb + bkp + bjp;
                    let ak = akp * c72 + ajp * c2 + aa;
                    let bk = bkp * c72 + bjp * c2 + bb;
                    let aj = akm * s72 + ajm * s2;
                    let bj = bkm * s72 + bjm * s2;
                    a!(k1) = ak - bj;
                    a!(k4) = ak + bj;
                    b!(k1) = bk + aj;
                    b!(k4) = bk - aj;
                    let ak = akp * c2 + ajp * c72 + aa;
                    let bk = bkp * c2 + bjp * c72 + bb;
                    let aj = akm * s2 - ajm * s72;
                    let bj = bkm * s2 - bjm * s72;
                    a!(k2) = ak - bj;
                    a!(k3) = ak + bj;
                    b!(k2) = bk + aj;
                    b!(k3) = bk - aj;
                    kk = k4 + kspan;
                    if kk < nn {
                        continue;
                    }
                    kk -= nn;
                    if kk > kspan {
                        break;
                    }
                }
            } else {
                if k != jf {
                    jf = k;
                    s1 = rad / (k as f64 / 8.0);
                    c1 = s1.cos();
                    s1 = s1.sin();
                    ck[jf as usize] = 1.0;
                    sk[jf as usize] = 0.0;
                    let mut j = 1i32;
                    while j < k {
                        ck[j as usize] = ck[k as usize] * c1 + sk[k as usize] * s1;
                        sk[j as usize] = ck[k as usize] * s1 - sk[k as usize] * c1;
                        k -= 1;
                        ck[k as usize] = ck[j as usize];
                        sk[k as usize] = -sk[j as usize];
                        j += 1;
                    }
                }
                // L250:
                loop {
                    let mut k1 = kk;
                    let mut k2 = kk + kspnn;
                    let aa = a!(kk);
                    let bb = b!(kk);
                    let mut ak = aa;
                    let mut bk = bb;
                    let mut j = 1usize;
                    k1 += kspan;
                    loop {
                        k2 -= kspan;
                        j += 1;
                        at[j] = a!(k1) + a!(k2);
                        ak += at[j];
                        bt[j] = b!(k1) + b!(k2);
                        bk += bt[j];
                        j += 1;
                        at[j] = a!(k1) - a!(k2);
                        bt[j] = b!(k1) - b!(k2);
                        k1 += kspan;
                        if k1 >= k2 {
                            break;
                        }
                    }
                    a!(kk) = ak;
                    b!(kk) = bk;
                    k1 = kk;
                    k2 = kk + kspnn;
                    let mut j = 1i32;
                    loop {
                        k1 += kspan;
                        k2 -= kspan;
                        let mut jj = j;
                        let mut ak = aa;
                        let mut bk = bb;
                        let mut aj = 0.0;
                        let mut bj = 0.0;
                        let mut kk_idx = 2i32;
                        while kk_idx < jf {
                            ak += at[kk_idx as usize] * ck[jj as usize];
                            bk += bt[kk_idx as usize] * ck[jj as usize];
                            kk_idx += 1;
                            aj += at[kk_idx as usize] * sk[jj as usize];
                            bj += bt[kk_idx as usize] * sk[jj as usize];
                            jj += j;
                            if jj > jf {
                                jj -= jf;
                            }
                            kk_idx += 1;
                        }
                        let k_lim = jf - j;
                        a!(k1) = ak - bj;
                        b!(k1) = bk + aj;
                        a!(k2) = ak + bj;
                        b!(k2) = bk - aj;
                        j += 1;
                        if j >= k_lim {
                            break;
                        }
                    }
                    kk += kspnn;
                    if kk <= nn {
                        continue;
                    }
                    kk -= nn;
                    if kk > kspan {
                        break;
                    }
                }
            }

            // L290: multiply by rotation factor
            if i == m {
                break 'transform; // goto L_fin
            }
            kk = jc + 1;
            'l300: loop {
                c2 = 1.0 - cd;
                s1 = sd;
                let mut mm = kspan.min(klim);
                loop {
                    c1 = c2;
                    s2 = s1;
                    kk += kspan;
                    loop {
                        loop {
                            let ak = a!(kk);
                            a!(kk) = c2 * ak - s2 * b!(kk);
                            b!(kk) = s2 * ak + c2 * b!(kk);
                            kk += kspnn;
                            if kk > nt {
                                break;
                            }
                        }
                        let ak = s1 * s2;
                        s2 = s1 * c2 + c1 * s2;
                        c2 = c1 * c2 - ak;
                        kk += -nt + kspan;
                        if kk > kspnn {
                            break;
                        }
                    }
                    kk += -kspnn + jc;
                    if kk <= mm {
                        c2 = c1 - (cd * c1 + sd * s1);
                        s1 += sd * c1 - cd * s1;
                        continue;
                    }
                    if kk >= kspan {
                        kk = kk - kspan + jc + inc;
                        if kk <= jc + jc {
                            continue 'l300;
                        }
                        continue 'transform; // goto L_start
                    }
                    s1 = ((kk - 1) / jc) as f64 * dr * rad;
                    c2 = s1.cos();
                    s1 = s1.sin();
                    mm = kspan.min(mm + klim);
                }
            }
        }
    }

    // L_fin: permute results to normal order
    np[1] = ks;
    if kt != 0 {
        let mut k = kt + kt + 1;
        if m < k {
            k -= 1;
        }
        np[(k + 1) as usize] = jc;
        let mut j = 1i32;
        while j < k {
            np[(j + 1) as usize] = np[j as usize] / nfac[(j - 1) as usize];
            np[k as usize] = np[(k + 1) as usize] * nfac[(j - 1) as usize];
            j += 1;
            k -= 1;
        }
        k3 = np[(k + 1) as usize];
        kspan = np[2];
        let mut kk = jc + 1;
        let mut k2 = kspan + 1;
        let mut j = 1i32;

        if n == ntot {
            'l370: loop {
                loop {
                    ab.swap(fft_idx(kk), fft_idx(k2));
                    kk += inc;
                    k2 += kspan;
                    if k2 >= ks {
                        break;
                    }
                }
                loop {
                    loop {
                        k2 -= np[j as usize];
                        j += 1;
                        k2 += np[(j + 1) as usize];
                        if k2 <= np[j as usize] {
                            break;
                        }
                    }
                    j = 1;
                    loop {
                        if kk < k2 {
                            continue 'l370;
                        }
                        kk += inc;
                        k2 += kspan;
                        if k2 >= ks {
                            break;
                        }
                    }
                    if kk >= ks {
                        break 'l370;
                    }
                }
            }
            jc = k3;
        } else {
            'l400: loop {
                loop {
                    let k = kk + jc;
                    while kk < k {
                        ab.swap(fft_idx(kk), fft_idx(k2));
                        kk += inc;
                        k2 += inc;
                    }
                    kk += ks - jc;
                    k2 += ks - jc;
                    if kk < nt {
                        continue;
                    }
                    k2 += -nt + kspan;
                    kk += -nt + jc;
                    if k2 >= ks {
                        break;
                    }
                }
                loop {
                    loop {
                        k2 -= np[j as usize];
                        j += 1;
                        k2 += np[(j + 1) as usize];
                        if k2 <= np[j as usize] {
                            break;
                        }
                    }
                    j = 1;
                    loop {
                        if kk < k2 {
                            continue 'l400;
                        }
                        kk += jc;
                        k2 += kspan;
                        if k2 >= ks {
                            break;
                        }
                    }
                    if kk >= ks {
                        break 'l400;
                    }
                }
            }
            jc = k3;
        }
    }

    // L440:
    if 2 * kt + 1 >= m {
        return;
    }
    let kspnn = np[(kt + 1) as usize];

    // Permutation for square-free factors of n
    nn = m - kt;
    nfac[nn as usize] = 1;
    let mut j = nn;
    while j > kt {
        nfac[(j - 1) as usize] *= nfac[j as usize];
        j -= 1;
    }
    kt += 1;
    nn = nfac[(kt - 1) as usize] - 1;
    let mut jj = 0i32;
    let mut j = 0i32;
    loop {
        let mut k2 = nfac[(kt - 1) as usize];
        let mut k = kt + 1;
        let mut kk = nfac[(k - 1) as usize];
        j += 1;
        if j > nn {
            break;
        }
        loop {
            jj += kk;
            if jj < k2 {
                break;
            }
            jj -= k2;
            k2 = kk;
            k += 1;
            kk = nfac[(k - 1) as usize];
        }
        np[j as usize] = jj;
    }

    // Determine permutation cycles of length > 1
    let mut j = 0i32;
    loop {
        loop {
            j += 1;
            let mut kk = np[j as usize];
            if kk < 0 {
                continue;
            }
            if kk != j {
                loop {
                    let k = kk;
                    kk = np[k as usize];
                    np[k as usize] = -kk;
                    if kk == j {
                        break;
                    }
                }
                k3 = kk;
            } else {
                np[j as usize] = -j;
                break;
            }
        }
        if j == nn {
            break;
        }
    }
    maxf *= inc;

    // L570 / L_ord: reorder a and b
    loop {
        let mut j = k3 + 1;
        nt -= kspnn;
        let i_ord = nt - inc + 1;
        if nt < 0 {
            break;
        }
        loop {
            loop {
                j -= 1;
                if np[j as usize] >= 0 {
                    break;
                }
            }
            let mut jj = jc;
            loop {
                kspan = jj.min(maxf);
                jj -= kspan;
                let mut k = np[j as usize];
                let mut kk = jc * k + i_ord + jj;
                let mut k1 = kk + kspan;
                let mut k2 = 1usize;
                while k1 != kk {
                    at[k2] = a!(k1);
                    bt[k2] = b!(k1);
                    k1 -= inc;
                    k2 += 1;
                }
                loop {
                    let mut k1 = kk + kspan;
                    let mut k2 = k1 - jc * (k + np[k as usize]);
                    k = -np[k as usize];
                    loop {
                        a!(k1) = a!(k2);
                        b!(k1) = b!(k2);
                        k1 -= inc;
                        k2 -= inc;
                        if k1 == kk {
                            break;
                        }
                    }
                    kk = k2;
                    if k == j {
                        break;
                    }
                }
                let mut k1 = kk + kspan;
                let mut k2 = 1usize;
                while k1 > kk {
                    a!(k1) = at[k2];
                    b!(k1) = bt[k2];
                    k1 -= inc;
                    k2 += 1;
                }
                if jj == 0 {
                    break;
                }
            }
            if j == 1 {
                break;
            }
        }
    }
}

fn prepare_complex<'s>(cx: &mut Cx, s: Scope<'s>, z: Root<'_>) -> RResult<Root<'s>> {
    match z.bind(cx).sexptype() {
        INTSXP | LGLSXP | REALSXP => coerce_vec(cx, s, z, CPLXSXP),
        CPLXSXP => {
            let o = s.out(cx);
            let dup = o.root();
            cx.duplicate(z, o)?;
            Ok(dup)
        }
        _ => Err(cx.error("non-numeric argument")),
    }
}

// R: stats/src/fourier.c:fft
pub fn fft(cx: &mut Cx, s: Scope<'_>, z: Root<'_>, inverse: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let z = prepare_complex(cx, s, z)?;
    let inv_lgl = as_logical(cx, inverse)?;
    let inv = if inv_lgl == NA_INTEGER || inv_lgl == 0 { -2 } else { 2 };

    let len = xlength(cx, z)?;
    if len > 1 {
        let maxsize = usize::MAX / 4;
        if let Some(d) = get_attrib(cx, s, z, b"dim")? {
            let dims = read_int_vec(cx, d)?;
            let mut maxmaxf = 1i32;
            let mut maxmaxp = 1i32;
            let mut plans: Vec<(i32, FftPlan)> = Vec::with_capacity(dims.len());
            for &di in &dims {
                if di > 1 {
                    let Some(plan) = FftPlan::factor(di) else {
                        return Err(cx.error("fft factorization error"));
                    };
                    if plan.maxf > maxmaxf {
                        maxmaxf = plan.maxf;
                    }
                    if plan.maxp > maxmaxp {
                        maxmaxp = plan.maxp;
                    }
                    plans.push((di, plan));
                }
            }
            if (maxmaxf as usize) > maxsize {
                return Err(cx.error("fft too large"));
            }
            let mut scratch = FftScratch::new(maxmaxf as usize, maxmaxp.max(1) as usize);
            let mut owned = cx.owned_mut::<Rcomplex>(z)?;
            let data = owned.as_mut_slice();
            let mut nseg = len as i32;
            let mut n = 1i32;
            let mut nspn = 1i32;
            for (di, plan) in plans {
                nspn *= n;
                n = di;
                nseg /= n;
                plan.work_with_scratch(data, nseg, n, nspn, inv, &mut scratch);
            }
        } else {
            let n = len as i32;
            let plan = FftPlan::factor(n).ok_or_else(|| cx.error("fft factorization error"))?;
            if (plan.maxf as usize) > maxsize {
                return Err(cx.error("fft too large"));
            }
            let mut scratch = FftScratch::new(plan.maxf as usize, plan.maxp.max(1) as usize);
            let mut owned = cx.owned_mut::<Rcomplex>(z)?;
            plan.work_with_scratch(owned.as_mut_slice(), 1, n, 1, inv, &mut scratch);
        }
    }

    Ok(sexp(cx, z))
}

// R: stats/src/fourier.c:mvfft
pub fn mvfft(cx: &mut Cx, s: Scope<'_>, z: Root<'_>, inverse: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let Some(d) = get_attrib(cx, s, z, b"dim")? else {
        return Err(cx.error("vector-valued (multivariate) series required"));
    };
    if xlength(cx, d)? > 2 {
        return Err(cx.error("vector-valued (multivariate) series required"));
    }
    let dims = read_int_vec(cx, d)?;
    let n = dims[0];
    let p = dims[1];

    let z = prepare_complex(cx, s, z)?;
    let inv_lgl = as_logical(cx, inverse)?;
    let inv = if inv_lgl == NA_INTEGER || inv_lgl == 0 { -2 } else { 2 };

    if n > 1 {
        let maxsize = usize::MAX / 4;
        let plan = FftPlan::factor(n).ok_or_else(|| cx.error("fft factorization error"))?;
        if (plan.maxf as usize) > maxsize {
            return Err(cx.error("fft too large"));
        }
        if p > 0 {
            let mut scratch = FftScratch::new(plan.maxf as usize, plan.maxp.max(1) as usize);
            let mut owned = cx.owned_mut::<Rcomplex>(z)?;
            let data = owned.as_mut_slice();
            let nu = n as usize;
            for col in 0..(p as usize) {
                let off = col * nu;
                plan.work_with_scratch(&mut data[off..off + nu], 1, n, 1, inv, &mut scratch);
            }
        }
    }

    Ok(sexp(cx, z))
}

#[inline]
fn ok_n(mut n: i32, f: &[i32]) -> bool {
    for &fi in f {
        while n % fi == 0 {
            n /= fi;
            if n == 1 {
                return true;
            }
        }
    }
    n == 1
}

#[inline]
fn ok_n_64(mut n: u64, f: &[i32]) -> bool {
    for &fi in f {
        let fi64 = fi as u64;
        while n.is_multiple_of(fi64) {
            n /= fi64;
            if n == 1 {
                return true;
            }
        }
    }
    n == 1
}

#[cold]
fn nextn0(cx: &mut Cx, mut n: i32, f: &[i32]) -> RResult<i32> {
    while !ok_n(n, f) && n < i32::MAX {
        n += 1;
    }
    if n == i32::MAX {
        cx.warning(&format!(
            "nextn() found no solution < {} = INT_MAX (the maximal integer); pass '0+ n' instead of 'n'",
            i32::MAX
        ))?;
        Ok(NA_INTEGER)
    } else {
        Ok(n)
    }
}

#[cold]
fn nextn0_64(cx: &mut Cx, mut n: u64, f: &[i32]) -> RResult<u64> {
    while !ok_n_64(n, f) && n < u64::MAX {
        n += 1;
    }
    if n == u64::MAX {
        cx.warning(&format!("nextn<64>() found no solution < {} = UINT64_MAX (the maximal integer)", u64::MAX))?;
        Ok(0)
    } else {
        Ok(n)
    }
}

// R: stats/src/fourier.c:nextn
#[cold]
pub fn nextn(cx: &mut Cx, s: Scope<'_>, n: Root<'_>, f: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if n.bind(cx).sexptype() == NILSXP {
        let ans = alloc_int(cx, s, 0)?;
        return Ok(sexp(cx, ans));
    }
    let f = if f.bind(cx).sexptype() != INTSXP { coerce_vec(cx, s, f, INTSXP)? } else { f };
    let fv = read_int_vec(cx, f)?;
    if fv.is_empty() {
        return Err(cx.error("no factors"));
    }
    for &fi in &fv {
        if fi == NA_INTEGER || fi <= 1 {
            return Err(cx.error("invalid factors"));
        }
    }

    let n_ty = n.bind(cx).sexptype();
    let mut use_int = n_ty == INTSXP;
    if !use_int && n_ty != REALSXP {
        return Err(cx.error("'n' must have typeof(.) \"integer\" or \"double\""));
    }
    let nn = xlength(cx, n)?;
    let n = if !use_int && nn > 0 {
        let dn = read_real_vec(cx, n)?;
        let mut n_max = -1.0f64;
        for &v in &dn {
            if !v.is_nan() && v > n_max {
                n_max = v;
            }
        }
        if n_max <= (i32::MAX / fv[0]) as f64 {
            use_int = true;
            coerce_vec(cx, s, n, INTSXP)?
        } else {
            n
        }
    } else {
        n
    };

    if nn == 0 {
        let ans = if use_int { alloc_int(cx, s, 0)? } else { alloc_real(cx, s, 0)? };
        return Ok(sexp(cx, ans));
    }

    if use_int {
        let nv = read_int_vec(cx, n)?;
        let mut out = vec![0i32; nn];
        for i in 0..nn {
            out[i] = if nv[i] == NA_INTEGER {
                NA_INTEGER
            } else if nv[i] <= 1 {
                1
            } else {
                nextn0(cx, nv[i], &fv)?
            };
        }
        let ans = alloc_int_copy(cx, s, &out)?;
        Ok(sexp(cx, ans))
    } else {
        let nv = read_real_vec(cx, n)?;
        let mut out = vec![0.0f64; nn];
        const MAX_DBL_INT: u64 = 9_007_199_254_740_992; // 2^53
        for i in 0..nn {
            if nv[i].is_nan() {
                out[i] = NA_REAL;
            } else if nv[i] <= 1.0 {
                out[i] = 1.0;
            } else {
                let nn64 = nextn0_64(cx, nv[i] as u64, &fv)?;
                if nn64 > MAX_DBL_INT {
                    cx.warning(&format!(
                        "nextn() = {nn64} > 2^53 may not be exactly representable in R (as \"double\")"
                    ))?;
                }
                out[i] = nn64 as f64;
            }
        }
        let ans = alloc_real_copy(cx, s, &out)?;
        Ok(sexp(cx, ans))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_fft_1d(data: &mut [Rcomplex], inv: i32) {
        let n = data.len() as i32;
        let plan = FftPlan::factor(n).expect("factorization failed");
        let mut scratch = FftScratch::new(plan.maxf as usize, plan.maxp.max(1) as usize);
        assert!(plan.work_with_scratch(data, 1, n, 1, inv, &mut scratch));
    }

    fn dft_ref(x: &[Rcomplex], inv: bool) -> Vec<Rcomplex> {
        let n = x.len();
        let sign = if inv { 1.0 } else { -1.0 };
        let mut out = vec![Rcomplex { r: 0.0, i: 0.0 }; n];
        for (k, slot) in out.iter_mut().enumerate() {
            let mut sum_r = 0.0;
            let mut sum_i = 0.0;
            for (j, xj) in x.iter().enumerate() {
                let angle = sign * 2.0 * std::f64::consts::PI * ((j * k) % n) as f64 / n as f64;
                let (s, c) = angle.sin_cos();
                sum_r += xj.r * c - xj.i * s;
                sum_i += xj.r * s + xj.i * c;
            }
            slot.r = sum_r;
            slot.i = sum_i;
        }
        out
    }

    #[test]
    fn fft_roundtrip_and_dft_parity_for_inc2_regression_lengths() {
        // Lengths that previously hung in L300 (99, 195, 297, 495) or L170 (132)
        // when inv was +/-1 instead of GNU R's +/-2.
        for &n in &[99usize, 132, 195, 297, 495] {
            let orig: Vec<Rcomplex> = (1..=n).map(|i| Rcomplex { r: i as f64, i: 0.0 }).collect();
            let mut buf = orig.clone();
            run_fft_1d(&mut buf, -2);

            let expected = dft_ref(&orig, false);
            for (k, (got, exp)) in buf.iter().zip(&expected).enumerate() {
                assert!(
                    (got.r - exp.r).abs() < 1e-8 && (got.i - exp.i).abs() < 1e-8,
                    "n={n} bin={k}: got ({}, {}), expected ({}, {})",
                    got.r,
                    got.i,
                    exp.r,
                    exp.i
                );
            }

            run_fft_1d(&mut buf, 2);
            for (k, (got, orig_k)) in buf.iter().zip(&orig).enumerate() {
                let rr = got.r / n as f64;
                let ri = got.i / n as f64;
                assert!(
                    (rr - orig_k.r).abs() < 1e-10 && (ri - orig_k.i).abs() < 1e-10,
                    "roundtrip n={n} k={k}: got ({rr}, {ri}), expected ({}, {})",
                    orig_k.r,
                    orig_k.i
                );
            }
        }
    }

    #[test]
    fn fft_2d_99_by_3_roundtrip_and_dft_parity() {
        let dims = [99i32, 3i32];
        let total = (dims[0] * dims[1]) as usize;
        let orig: Vec<Rcomplex> = (1..=total).map(|i| Rcomplex { r: i as f64, i: (i % 7) as f64 }).collect();
        let mut buf = orig.clone();

        let apply_2d = |data: &mut [Rcomplex], inv: i32| {
            let mut maxmaxf = 1i32;
            let mut maxmaxp = 1i32;
            let mut plans = Vec::with_capacity(dims.len());
            for &di in &dims {
                let plan = FftPlan::factor(di).expect("factorization failed");
                maxmaxf = maxmaxf.max(plan.maxf);
                maxmaxp = maxmaxp.max(plan.maxp);
                plans.push((di, plan));
            }
            let mut scratch = FftScratch::new(maxmaxf as usize, maxmaxp.max(1) as usize);
            let mut nseg = total as i32;
            let mut n = 1i32;
            let mut nspn = 1i32;
            for (di, plan) in plans {
                nspn *= n;
                n = di;
                nseg /= n;
                assert!(plan.work_with_scratch(data, nseg, n, nspn, inv, &mut scratch));
            }
        };

        apply_2d(&mut buf, -2);

        // Compare against separable DFT (columns of length 99, then rows of length 3).
        let (rows, cols) = (dims[0] as usize, dims[1] as usize);
        let mut expected = orig.clone();
        for c in 0..cols {
            let off = c * rows;
            let col_dft = dft_ref(&expected[off..off + rows], false);
            expected[off..off + rows].copy_from_slice(&col_dft);
        }
        for r in 0..rows {
            let row_in: Vec<Rcomplex> = (0..cols).map(|c| expected[c * rows + r]).collect();
            let row_dft = dft_ref(&row_in, false);
            for c in 0..cols {
                expected[c * rows + r] = row_dft[c];
            }
        }
        for (k, (got, exp)) in buf.iter().zip(&expected).enumerate() {
            assert!(
                (got.r - exp.r).abs() < 1e-8 && (got.i - exp.i).abs() < 1e-8,
                "2D idx={k}: got ({}, {}), expected ({}, {})",
                got.r,
                got.i,
                exp.r,
                exp.i
            );
        }

        apply_2d(&mut buf, 2);
        for (k, (got, orig_k)) in buf.iter().zip(&orig).enumerate() {
            let rr = got.r / total as f64;
            let ri = got.i / total as f64;
            assert!(
                (rr - orig_k.r).abs() < 1e-10 && (ri - orig_k.i).abs() < 1e-10,
                "2D roundtrip idx={k}: got ({rr}, {ri}), expected ({}, {})",
                orig_k.r,
                orig_k.i
            );
        }
    }
}
