//! Pure-Rust port of GNU R 4.6.2 `src/appl/integrate.c` (QUADPACK):
//! `Rdqagi`, `Rdqags`.

use super::IntegrFn;
use std::ffi::{c_int, c_void};

#[inline]
fn fmax2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        y
    } else {
        x
    }
}

#[inline]
fn fmin2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        x
    } else {
        y
    }
}

/// `Rdqagi`: adaptive Gauss-Kronrod integration over infinite intervals.
// R: appl/integrate.c:Rdqagi
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn Rdqagi(
    f: IntegrFn,
    ex: *mut c_void,
    bound: *mut f64,
    inf: *mut c_int,
    epsabs: *mut f64,
    epsrel: *mut f64,
    result: *mut f64,
    abserr: *mut f64,
    neval: *mut c_int,
    ier: *mut c_int,
    limit: *mut c_int,
    lenw: *mut c_int,
    last: *mut c_int,
    iwork: *mut c_int,
    work: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *ier = 6;
        *neval = 0;
        *last = 0;
        *result = 0.0;
        *abserr = 0.0;
        if *limit < 1 || *lenw < (*limit << 2) {
            return;
        }
        let l1 = *limit as usize;
        let l2 = l1 + l1;
        let l3 = l1 + l2;
        rdqagie(
            f,
            ex,
            *bound,
            *inf,
            *epsabs,
            *epsrel,
            *limit,
            result,
            abserr,
            neval,
            ier,
            work,
            work.add(l1),
            work.add(l2),
            work.add(l3),
            iwork,
            last,
        );
    }
}

/// `Rdqags`: adaptive Gauss-Kronrod integration over finite intervals.
// R: appl/integrate.c:Rdqags
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn Rdqags(
    f: IntegrFn,
    ex: *mut c_void,
    a: *mut f64,
    b: *mut f64,
    epsabs: *mut f64,
    epsrel: *mut f64,
    result: *mut f64,
    abserr: *mut f64,
    neval: *mut c_int,
    ier: *mut c_int,
    limit: *mut c_int,
    lenw: *mut c_int,
    last: *mut c_int,
    iwork: *mut c_int,
    work: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *ier = 6;
        *neval = 0;
        *last = 0;
        *result = 0.0;
        *abserr = 0.0;
        if *limit < 1 || *lenw < (*limit << 2) {
            return;
        }
        let l1 = *limit as usize;
        let l2 = l1 + l1;
        let l3 = l1 + l2;
        rdqagse(
            f,
            ex,
            *a,
            *b,
            *epsabs,
            *epsrel,
            *limit,
            result,
            abserr,
            neval,
            ier,
            work,
            work.add(l1),
            work.add(l2),
            work.add(l3),
            iwork,
            last,
        );
    }
}

// R: appl/integrate.c:rdqagie
#[allow(clippy::too_many_arguments)]
unsafe fn rdqagie(
    f: IntegrFn,
    ex: *mut c_void,
    bound: f64,
    inf: c_int,
    epsabs: f64,
    epsrel: f64,
    limit: c_int,
    result: *mut f64,
    abserr: *mut f64,
    neval: *mut c_int,
    ier: *mut c_int,
    alist_p: *mut f64,
    blist_p: *mut f64,
    rlist_p: *mut f64,
    elist_p: *mut f64,
    iord_p: *mut c_int,
    last: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let al = |i: c_int| alist_p.add((i - 1) as usize);
        let bl = |i: c_int| blist_p.add((i - 1) as usize);
        let rl = |i: c_int| rlist_p.add((i - 1) as usize);
        let el = |i: c_int| elist_p.add((i - 1) as usize);
        let io = |i: c_int| iord_p.add((i - 1) as usize);

        let epmach = f64::EPSILON;
        *ier = 0;
        *neval = 0;
        *last = 0;
        *result = 0.0;
        *abserr = 0.0;
        *al(1) = 0.0;
        *bl(1) = 1.0;
        *rl(1) = 0.0;
        *el(1) = 0.0;
        *io(1) = 0;
        if epsabs <= 0.0 && epsrel < fmax2(epmach * 50.0, 5e-29) {
            *ier = 6;
            return;
        }

        let boun = if inf == 2 { 0.0 } else { bound };
        let mut defabs = 0.0;
        let mut resabs = 0.0;
        rdqk15i(f, ex, boun, inf, 0.0, 1.0, result, abserr, &mut defabs, &mut resabs);

        *last = 1;
        *rl(1) = *result;
        *el(1) = *abserr;
        *io(1) = 1;
        let dres = (*result).abs();
        let mut errbnd = fmax2(epsabs, epsrel * dres);
        if *abserr <= epmach * 100.0 * defabs && *abserr > errbnd {
            *ier = 2;
        }
        if limit == 1 {
            *ier = 1;
        }
        let early = *ier != 0 || (*abserr <= errbnd && *abserr != resabs) || *abserr == 0.0;
        if !early {
            let uflow = f64::MIN_POSITIVE;
            let oflow = f64::MAX;
            let mut rlist2 = [0.0f64; 52];
            let mut res3la = [0.0f64; 3];
            rlist2[0] = *result;
            let mut errmax = *abserr;
            let mut maxerr: c_int = 1;
            let mut area = *result;
            let mut errsum = *abserr;
            *abserr = oflow;
            let mut nrmax: c_int = 1;
            let mut nres: c_int = 0;
            let mut ktmin: c_int = 0;
            let mut numrl2: c_int = 2;
            let mut extrap = false;
            let mut noext = false;
            let mut ierro: c_int = 0;
            let mut iroff1: c_int = 0;
            let mut iroff2: c_int = 0;
            let mut iroff3: c_int = 0;
            let ksgn: c_int = if dres >= (1.0 - epmach * 50.0) * defabs { 1 } else { -1 };
            let mut small = 0.0;
            let mut erlarg = 0.0;
            let mut ertest = 0.0;
            let mut correc = 0.0;
            let mut goto_global_sum = false;

            *last = 2;
            while *last <= limit {
                let a1 = *al(maxerr);
                let b1 = (*al(maxerr) + *bl(maxerr)) * 0.5;
                let a2 = b1;
                let b2 = *bl(maxerr);
                let erlast = errmax;
                let (mut area1, mut error1, mut defab1) = (0.0, 0.0, 0.0);
                let (mut area2, mut error2, mut defab2) = (0.0, 0.0, 0.0);
                rdqk15i(f, ex, boun, inf, a1, b1, &mut area1, &mut error1, &mut resabs, &mut defab1);
                rdqk15i(f, ex, boun, inf, a2, b2, &mut area2, &mut error2, &mut resabs, &mut defab2);

                let area12 = area1 + area2;
                let erro12 = error1 + error2;
                errsum = errsum + erro12 - errmax;
                area = area + area12 - *rl(maxerr);
                if !(defab1 == error1 || defab2 == error2) {
                    if (*rl(maxerr) - area12).abs() <= area12.abs() * 1e-5 && erro12 >= errmax * 0.99 {
                        if extrap {
                            iroff2 += 1;
                        } else {
                            iroff1 += 1;
                        }
                    }
                    if *last > 10 && erro12 > errmax {
                        iroff3 += 1;
                    }
                }
                *rl(maxerr) = area1;
                *rl(*last) = area2;
                errbnd = fmax2(epsabs, epsrel * area.abs());

                if iroff1 + iroff2 >= 10 || iroff3 >= 20 {
                    *ier = 2;
                }
                if iroff2 >= 5 {
                    ierro = 3;
                }
                if *last == limit {
                    *ier = 1;
                }
                if fmax2(a1.abs(), b2.abs()) <= (epmach * 100.0 + 1.0) * (a2.abs() + uflow * 1e3) {
                    *ier = 4;
                }

                if error2 <= error1 {
                    *al(*last) = a2;
                    *bl(maxerr) = b1;
                    *bl(*last) = b2;
                    *el(maxerr) = error1;
                    *el(*last) = error2;
                } else {
                    *al(maxerr) = a2;
                    *al(*last) = a1;
                    *bl(*last) = b1;
                    *rl(maxerr) = area2;
                    *rl(*last) = area1;
                    *el(maxerr) = error2;
                    *el(*last) = error1;
                }

                rdqpsrt(limit, *last, &mut maxerr, &mut errmax, elist_p, iord_p, &mut nrmax);
                if errsum <= errbnd {
                    goto_global_sum = true;
                    break;
                }
                if *ier != 0 {
                    break;
                }
                if *last == 2 {
                    small = 0.375;
                    erlarg = errsum;
                    ertest = errbnd;
                    rlist2[1] = area;
                    *last += 1;
                    continue;
                }
                if noext {
                    *last += 1;
                    continue;
                }
                erlarg -= erlast;
                if (b1 - a1).abs() > small {
                    erlarg += erro12;
                }
                if !extrap {
                    if (*bl(maxerr) - *al(maxerr)).abs() > small {
                        *last += 1;
                        continue;
                    }
                    extrap = true;
                    nrmax = 2;
                }
                let mut skip_extrap = false;
                if ierro != 3 && erlarg > ertest {
                    let id = nrmax;
                    let jupbnd = if *last > limit / 2 + 2 { limit + 3 - *last } else { *last };
                    for _k in id..=jupbnd {
                        maxerr = *io(nrmax);
                        errmax = *el(maxerr);
                        if (*bl(maxerr) - *al(maxerr)).abs() > small {
                            skip_extrap = true;
                            break;
                        }
                        nrmax += 1;
                    }
                }
                if !skip_extrap {
                    numrl2 += 1;
                    rlist2[(numrl2 - 1) as usize] = area;
                    let (mut reseps, mut abseps) = (0.0, 0.0);
                    rdqelg(&mut numrl2, &mut rlist2, &mut reseps, &mut abseps, &mut res3la, &mut nres);
                    ktmin += 1;
                    if ktmin > 5 && *abserr < errsum * 0.001 {
                        *ier = 5;
                    }
                    if abseps < *abserr {
                        ktmin = 0;
                        *abserr = abseps;
                        *result = reseps;
                        correc = erlarg;
                        ertest = fmax2(epsabs, epsrel * reseps.abs());
                        if *abserr <= ertest {
                            break;
                        }
                    }
                    if numrl2 == 1 {
                        noext = true;
                    }
                    if *ier == 5 {
                        break;
                    }
                    maxerr = *io(1);
                    errmax = *el(maxerr);
                    nrmax = 1;
                    extrap = false;
                    small *= 0.5;
                    erlarg = errsum;
                }
                *last += 1;
            }
            if *last > limit {
                *last = limit;
            }

            if !goto_global_sum && *abserr == oflow {
                goto_global_sum = true;
            }
            let mut skip_divergence = false;
            if !goto_global_sum && *ier + ierro != 0 {
                if ierro == 3 {
                    *abserr += correc;
                }
                if *ier == 0 {
                    *ier = 3;
                }
                if *result == 0.0 || area == 0.0 {
                    if *abserr > errsum {
                        goto_global_sum = true;
                    } else if area == 0.0 {
                        skip_divergence = true;
                    }
                } else if *abserr / (*result).abs() > errsum / area.abs() {
                    goto_global_sum = true;
                }
            }
            if !goto_global_sum && !skip_divergence {
                if !(ksgn == -1 && fmax2((*result).abs(), area.abs()) <= defabs * 0.01)
                    && (0.01 > *result / area || *result / area > 100.0 || errsum > area.abs())
                {
                    *ier = 6;
                }
            }
            if goto_global_sum {
                *result = 0.0;
                for k in 1..=*last {
                    *result += *rl(k);
                }
                *abserr = errsum;
            }
        }

        *neval = *last * 30 - 15;
        if inf == 2 {
            *neval <<= 1;
        }
        if *ier > 2 {
            *ier -= 1;
        }
    }
}

// R: appl/integrate.c:rdqagse
#[allow(clippy::too_many_arguments)]
unsafe fn rdqagse(
    f: IntegrFn,
    ex: *mut c_void,
    a: f64,
    b: f64,
    epsabs: f64,
    epsrel: f64,
    limit: c_int,
    result: *mut f64,
    abserr: *mut f64,
    neval: *mut c_int,
    ier: *mut c_int,
    alist_p: *mut f64,
    blist_p: *mut f64,
    rlist_p: *mut f64,
    elist_p: *mut f64,
    iord_p: *mut c_int,
    last: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let al = |i: c_int| alist_p.add((i - 1) as usize);
        let bl = |i: c_int| blist_p.add((i - 1) as usize);
        let rl = |i: c_int| rlist_p.add((i - 1) as usize);
        let el = |i: c_int| elist_p.add((i - 1) as usize);
        let io = |i: c_int| iord_p.add((i - 1) as usize);

        let epmach = f64::EPSILON;
        *ier = 0;
        *neval = 0;
        *last = 0;
        *result = 0.0;
        *abserr = 0.0;
        *al(1) = a;
        *bl(1) = b;
        *rl(1) = 0.0;
        *el(1) = 0.0;
        if epsabs <= 0.0 && epsrel < fmax2(epmach * 50.0, 5e-29) {
            *ier = 6;
            return;
        }

        let uflow = f64::MIN_POSITIVE;
        let oflow = f64::MAX;
        let mut ierro: c_int = 0;
        let (mut defabs, mut resabs) = (0.0, 0.0);
        rdqk21(f, ex, a, b, result, abserr, &mut defabs, &mut resabs);

        let dres = (*result).abs();
        let mut errbnd = fmax2(epsabs, epsrel * dres);
        *last = 1;
        *rl(1) = *result;
        *el(1) = *abserr;
        *io(1) = 1;
        if *abserr <= epmach * 100.0 * defabs && *abserr > errbnd {
            *ier = 2;
        }
        if limit == 1 {
            *ier = 1;
        }
        let early = *ier != 0 || (*abserr <= errbnd && *abserr != resabs) || *abserr == 0.0;
        if !early {
            let mut rlist2 = [0.0f64; 52];
            let mut res3la = [0.0f64; 3];
            rlist2[0] = *result;
            let mut errmax = *abserr;
            let mut maxerr: c_int = 1;
            let mut area = *result;
            let mut errsum = *abserr;
            *abserr = oflow;
            let mut nrmax: c_int = 1;
            let mut nres: c_int = 0;
            let mut numrl2: c_int = 2;
            let mut ktmin: c_int = 0;
            let mut extrap = false;
            let mut noext = false;
            let mut iroff1: c_int = 0;
            let mut iroff2: c_int = 0;
            let mut iroff3: c_int = 0;
            let ksgn: c_int = if dres >= (1.0 - epmach * 50.0) * defabs { 1 } else { -1 };
            let mut small = 0.0;
            let mut erlarg = 0.0;
            let mut ertest = 0.0;
            let mut correc = 0.0;
            let mut goto_global_sum = false;

            *last = 2;
            while *last <= limit {
                let a1 = *al(maxerr);
                let b1 = (*al(maxerr) + *bl(maxerr)) * 0.5;
                let a2 = b1;
                let b2 = *bl(maxerr);
                let erlast = errmax;
                let (mut area1, mut error1, mut defab1) = (0.0, 0.0, 0.0);
                let (mut area2, mut error2, mut defab2) = (0.0, 0.0, 0.0);
                rdqk21(f, ex, a1, b1, &mut area1, &mut error1, &mut resabs, &mut defab1);
                rdqk21(f, ex, a2, b2, &mut area2, &mut error2, &mut resabs, &mut defab2);

                let area12 = area1 + area2;
                let erro12 = error1 + error2;
                errsum = errsum + erro12 - errmax;
                area = area + area12 - *rl(maxerr);
                if !(defab1 == error1 || defab2 == error2) {
                    if (*rl(maxerr) - area12).abs() <= area12.abs() * 1e-5 && erro12 >= errmax * 0.99 {
                        if extrap {
                            iroff2 += 1;
                        } else {
                            iroff1 += 1;
                        }
                    }
                    if *last > 10 && erro12 > errmax {
                        iroff3 += 1;
                    }
                }
                *rl(maxerr) = area1;
                *rl(*last) = area2;
                errbnd = fmax2(epsabs, epsrel * area.abs());

                if iroff1 + iroff2 >= 10 || iroff3 >= 20 {
                    *ier = 2;
                }
                if iroff2 >= 5 {
                    ierro = 3;
                }
                if *last == limit {
                    *ier = 1;
                }
                if fmax2(a1.abs(), b2.abs()) <= (epmach * 100.0 + 1.0) * (a2.abs() + uflow * 1e3) {
                    *ier = 4;
                }

                if error2 > error1 {
                    *al(maxerr) = a2;
                    *al(*last) = a1;
                    *bl(*last) = b1;
                    *rl(maxerr) = area2;
                    *rl(*last) = area1;
                    *el(maxerr) = error2;
                    *el(*last) = error1;
                } else {
                    *al(*last) = a2;
                    *bl(maxerr) = b1;
                    *bl(*last) = b2;
                    *el(maxerr) = error1;
                    *el(*last) = error2;
                }

                rdqpsrt(limit, *last, &mut maxerr, &mut errmax, elist_p, iord_p, &mut nrmax);
                if errsum <= errbnd {
                    goto_global_sum = true;
                    break;
                }
                if *ier != 0 {
                    break;
                }
                if *last == 2 {
                    small = (b - a).abs() * 0.375;
                    erlarg = errsum;
                    ertest = errbnd;
                    rlist2[1] = area;
                    *last += 1;
                    continue;
                }
                if noext {
                    *last += 1;
                    continue;
                }
                erlarg -= erlast;
                if (b1 - a1).abs() > small {
                    erlarg += erro12;
                }
                if !extrap {
                    if (*bl(maxerr) - *al(maxerr)).abs() > small {
                        *last += 1;
                        continue;
                    }
                    extrap = true;
                    nrmax = 2;
                }
                let mut skip_extrap = false;
                if ierro != 3 && erlarg > ertest {
                    let id = nrmax;
                    let jupbnd = if *last > limit / 2 + 2 { limit + 3 - *last } else { *last };
                    for _k in id..=jupbnd {
                        maxerr = *io(nrmax);
                        errmax = *el(maxerr);
                        if (*bl(maxerr) - *al(maxerr)).abs() > small {
                            skip_extrap = true;
                            break;
                        }
                        nrmax += 1;
                    }
                }
                if !skip_extrap {
                    numrl2 += 1;
                    rlist2[(numrl2 - 1) as usize] = area;
                    let (mut reseps, mut abseps) = (0.0, 0.0);
                    rdqelg(&mut numrl2, &mut rlist2, &mut reseps, &mut abseps, &mut res3la, &mut nres);
                    ktmin += 1;
                    if ktmin > 5 && *abserr < errsum * 0.001 {
                        *ier = 5;
                    }
                    if abseps < *abserr {
                        ktmin = 0;
                        *abserr = abseps;
                        *result = reseps;
                        correc = erlarg;
                        ertest = fmax2(epsabs, epsrel * reseps.abs());
                        if *abserr <= ertest {
                            break;
                        }
                    }
                    if numrl2 == 1 {
                        noext = true;
                    }
                    if *ier == 5 {
                        break;
                    }
                    maxerr = *io(1);
                    errmax = *el(maxerr);
                    nrmax = 1;
                    extrap = false;
                    small *= 0.5;
                    erlarg = errsum;
                }
                *last += 1;
            }
            if *last > limit {
                *last = limit;
            }

            if !goto_global_sum && *abserr == oflow {
                goto_global_sum = true;
            }
            let mut skip_divergence = false;
            if !goto_global_sum && *ier + ierro != 0 {
                if ierro == 3 {
                    *abserr += correc;
                }
                if *ier == 0 {
                    *ier = 3;
                }
                if *result == 0.0 || area == 0.0 {
                    if *abserr > errsum {
                        goto_global_sum = true;
                    } else if area == 0.0 {
                        skip_divergence = true;
                    }
                } else if *abserr / (*result).abs() > errsum / area.abs() {
                    goto_global_sum = true;
                }
            }
            if !goto_global_sum && !skip_divergence {
                if !(ksgn == -1 && fmax2((*result).abs(), area.abs()) <= defabs * 0.01)
                    && (0.01 > *result / area || *result / area > 100.0 || errsum > area.abs())
                {
                    *ier = 5;
                }
            }
            if goto_global_sum {
                *result = 0.0;
                for k in 1..=*last {
                    *result += *rl(k);
                }
                *abserr = errsum;
            }
        }

        *neval = *last * 42 - 21;
    }
}

// R: appl/integrate.c:rdqk15i
#[allow(clippy::too_many_arguments)]
unsafe fn rdqk15i(
    f: IntegrFn,
    ex: *mut c_void,
    boun: f64,
    inf: c_int,
    a: f64,
    b: f64,
    result: *mut f64,
    abserr: *mut f64,
    resabs: *mut f64,
    resasc: *mut f64,
) {
    const WG: [f64; 8] = [
        0.0,
        0.129484966168869693270611432679082,
        0.0,
        0.27970539148927666790146777142378,
        0.0,
        0.381830050505118944950369775488975,
        0.0,
        0.417959183673469387755102040816327,
    ];
    const XGK: [f64; 8] = [
        0.991455371120812639206854697526329,
        0.949107912342758524526189684047851,
        0.864864423359769072789712788640926,
        0.741531185599394439863864773280788,
        0.58608723546769113029414483825873,
        0.405845151377397166906606412076961,
        0.207784955007898467600689403773245,
        0.0,
    ];
    const WGK: [f64; 8] = [
        0.02293532201052922496373200805897,
        0.063092092629978553290700663189204,
        0.104790010322250183839876322541518,
        0.140653259715525918745189590510238,
        0.16900472663926790282658342659855,
        0.190350578064785409913256402421014,
        0.204432940075298892414161999234649,
        0.209482141084727828012999174891714,
    ];

    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let epmach = f64::EPSILON;
        let uflow = f64::MIN_POSITIVE;
        let dinf = inf.min(1) as f64;
        let centr = (a + b) * 0.5;
        let hlgth = (b - a) * 0.5;
        let tabsc1 = boun + dinf * (1.0 - centr) / centr;
        let mut vec = [0.0f64; 15];
        let mut vec2 = [0.0f64; 15];
        let mut fv1 = [0.0f64; 7];
        let mut fv2 = [0.0f64; 7];
        vec[0] = tabsc1;
        if inf == 2 {
            vec2[0] = -tabsc1;
        }
        for j in 1..=7 {
            let absc = hlgth * XGK[j - 1];
            let absc1 = centr - absc;
            let absc2 = centr + absc;
            let t1 = boun + dinf * (1.0 - absc1) / absc1;
            let t2 = boun + dinf * (1.0 - absc2) / absc2;
            vec[(j << 1) - 1] = t1;
            vec[j * 2] = t2;
            if inf == 2 {
                vec2[(j << 1) - 1] = -t1;
                vec2[j * 2] = -t2;
            }
        }
        f(vec.as_mut_ptr(), 15, ex);
        if inf == 2 {
            f(vec2.as_mut_ptr(), 15, ex);
        }
        let mut fval1 = vec[0];
        if inf == 2 {
            fval1 += vec2[0];
        }
        let fc = fval1 / centr / centr;
        let mut resg = WG[7] * fc;
        let mut resk = WGK[7] * fc;
        *resabs = resk.abs();
        for j in 1..=7 {
            let absc = hlgth * XGK[j - 1];
            let absc1 = centr - absc;
            let absc2 = centr + absc;
            let mut fv1j = vec[(j << 1) - 1];
            let mut fv2j = vec[j * 2];
            if inf == 2 {
                fv1j += vec2[(j << 1) - 1];
                fv2j += vec2[j * 2];
            }
            fv1j = fv1j / absc1 / absc1;
            fv2j = fv2j / absc2 / absc2;
            fv1[j - 1] = fv1j;
            fv2[j - 1] = fv2j;
            let fsum = fv1j + fv2j;
            resg += WG[j - 1] * fsum;
            resk += WGK[j - 1] * fsum;
            *resabs += WGK[j - 1] * (fv1j.abs() + fv2j.abs());
        }
        let reskh = resk * 0.5;
        *resasc = WGK[7] * (fc - reskh).abs();
        for j in 1..=7 {
            *resasc += WGK[j - 1] * ((fv1[j - 1] - reskh).abs() + (fv2[j - 1] - reskh).abs());
        }
        *result = resk * hlgth;
        *resasc *= hlgth;
        *resabs *= hlgth;
        *abserr = ((resk - resg) * hlgth).abs();
        if *resasc != 0.0 && *abserr != 0.0 {
            *abserr = *resasc * fmin2(1.0, (*abserr * 200.0 / *resasc).powf(1.5));
        }
        if *resabs > uflow / (epmach * 50.0) {
            *abserr = fmax2(epmach * 50.0 * *resabs, *abserr);
        }
    }
}

// R: appl/integrate.c:rdqelg
fn rdqelg(
    n: &mut c_int,
    epstab: &mut [f64; 52],
    result: &mut f64,
    abserr: &mut f64,
    res3la: &mut [f64; 3],
    nres: &mut c_int,
) {
    let epmach = f64::EPSILON;
    let oflow = f64::MAX;
    *nres += 1;
    *abserr = oflow;
    *result = epstab[(*n - 1) as usize];
    if *n < 3 {
        *abserr = fmax2(*abserr, epmach * 5.0 * (*result).abs());
        return;
    }
    let limexp = 50;
    epstab[(*n + 1) as usize] = epstab[(*n - 1) as usize];
    let newelm = (*n - 1) / 2;
    epstab[(*n - 1) as usize] = oflow;
    let num = *n;
    let mut k1 = *n;
    let mut converged = false;
    for i in 1..=newelm {
        let k2 = k1 - 1;
        let k3 = k1 - 2;
        let mut res = epstab[(k1 + 1) as usize];
        let e0 = epstab[(k3 - 1) as usize];
        let e1 = epstab[(k2 - 1) as usize];
        let e2 = res;
        let e1abs = e1.abs();
        let delta2 = e2 - e1;
        let err2 = delta2.abs();
        let tol2 = fmax2(e2.abs(), e1abs) * epmach;
        let delta3 = e1 - e0;
        let err3 = delta3.abs();
        let tol3 = fmax2(e1abs, e0.abs()) * epmach;
        if err2 <= tol2 && err3 <= tol3 {
            *result = res;
            *abserr = err2 + err3;
            converged = true;
            break;
        }
        let e3 = epstab[(k1 - 1) as usize];
        epstab[(k1 - 1) as usize] = e1;
        let delta1 = e1 - e3;
        let err1 = delta1.abs();
        let tol1 = fmax2(e1abs, e3.abs()) * epmach;
        let mut ok = false;
        let mut ss = 0.0;
        if err1 > tol1 && err2 > tol2 && err3 > tol3 {
            ss = 1.0 / delta1 + 1.0 / delta2 - 1.0 / delta3;
            let epsinf = (ss * e1).abs();
            if epsinf > 1e-4 {
                ok = true;
            }
        }
        if !ok {
            *n = i + i - 1;
            break;
        }
        res = e1 + 1.0 / ss;
        epstab[(k1 - 1) as usize] = res;
        k1 -= 2;
        let erra = err2 + (res - e2).abs() + err3;
        if erra <= *abserr {
            *abserr = erra;
            *result = res;
        }
    }
    if !converged {
        if *n == limexp {
            *n = ((limexp / 2) << 1) - 1;
        }
        let mut ib = if ((num / 2) << 1) == num { 2 } else { 1 };
        let ie = newelm + 1;
        for _i in 1..=ie {
            let ib2 = ib + 2;
            epstab[(ib - 1) as usize] = epstab[(ib2 - 1) as usize];
            ib = ib2;
        }
        if num != *n {
            for (indx, i) in (num - *n + 1..).zip(1..=*n) {
                epstab[(i - 1) as usize] = epstab[(indx - 1) as usize];
            }
        }
        if *nres >= 4 {
            *abserr = (*result - res3la[2]).abs() + (*result - res3la[1]).abs() + (*result - res3la[0]).abs();
            res3la[0] = res3la[1];
            res3la[1] = res3la[2];
            res3la[2] = *result;
        } else {
            res3la[(*nres - 1) as usize] = *result;
            *abserr = oflow;
        }
    }
    *abserr = fmax2(*abserr, epmach * 5.0 * (*result).abs());
}

// R: appl/integrate.c:rdqk21
#[allow(clippy::too_many_arguments)]
unsafe fn rdqk21(
    f: IntegrFn,
    ex: *mut c_void,
    a: f64,
    b: f64,
    result: *mut f64,
    abserr: *mut f64,
    resabs: *mut f64,
    resasc: *mut f64,
) {
    const WG: [f64; 5] = [
        0.066671344308688137593568809893332,
        0.149451349150580593145776339657697,
        0.219086362515982043995534934228163,
        0.269266719309996355091226921569469,
        0.295524224714752870173892994651338,
    ];
    const XGK: [f64; 11] = [
        0.995657163025808080735527280689003,
        0.973906528517171720077964012084452,
        0.930157491355708226001207180059508,
        0.865063366688984510732096688423493,
        0.780817726586416897063717578345042,
        0.679409568299024406234327365114874,
        0.562757134668604683339000099272694,
        0.433395394129247190799265943165784,
        0.294392862701460198131126603103866,
        0.14887433898163121088482600112972,
        0.0,
    ];
    const WGK: [f64; 11] = [
        0.011694638867371874278064396062192,
        0.03255816230796472747881897245939,
        0.05475589657435199603138130024458,
        0.07503967481091995276704314091619,
        0.093125454583697605535065465083366,
        0.109387158802297641899210590325805,
        0.123491976262065851077958109831074,
        0.134709217311473325928054001771707,
        0.142775938577060080797094273138717,
        0.147739104901338491374841515972068,
        0.149445554002916905664936468389821,
    ];

    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let epmach = f64::EPSILON;
        let uflow = f64::MIN_POSITIVE;
        let centr = (a + b) * 0.5;
        let hlgth = (b - a) * 0.5;
        let dhlgth = hlgth.abs();
        let mut resg = 0.0;
        let mut vec = [0.0f64; 21];
        let mut fv1 = [0.0f64; 10];
        let mut fv2 = [0.0f64; 10];
        vec[0] = centr;
        for j in 1..=5 {
            let jtw = j << 1;
            let absc = hlgth * XGK[jtw - 1];
            vec[(j << 1) - 1] = centr - absc;
            vec[j * 2] = centr + absc;
        }
        for j in 1..=5 {
            let jtwm1 = (j << 1) - 1;
            let absc = hlgth * XGK[jtwm1 - 1];
            vec[(j << 1) + 9] = centr - absc;
            vec[(j << 1) + 10] = centr + absc;
        }
        f(vec.as_mut_ptr(), 21, ex);
        let fc = vec[0];
        let mut resk = WGK[10] * fc;
        *resabs = resk.abs();
        for j in 1..=5 {
            let jtw = j << 1;
            let fval1 = vec[(j << 1) - 1];
            let fval2 = vec[j * 2];
            fv1[jtw - 1] = fval1;
            fv2[jtw - 1] = fval2;
            let fsum = fval1 + fval2;
            resg += WG[j - 1] * fsum;
            resk += WGK[jtw - 1] * fsum;
            *resabs += WGK[jtw - 1] * (fval1.abs() + fval2.abs());
        }
        for j in 1..=5 {
            let jtwm1 = (j << 1) - 1;
            let fval1 = vec[(j << 1) + 9];
            let fval2 = vec[(j << 1) + 10];
            fv1[jtwm1 - 1] = fval1;
            fv2[jtwm1 - 1] = fval2;
            let fsum = fval1 + fval2;
            resk += WGK[jtwm1 - 1] * fsum;
            *resabs += WGK[jtwm1 - 1] * (fval1.abs() + fval2.abs());
        }
        let reskh = resk * 0.5;
        *resasc = WGK[10] * (fc - reskh).abs();
        for j in 1..=10 {
            *resasc += WGK[j - 1] * ((fv1[j - 1] - reskh).abs() + (fv2[j - 1] - reskh).abs());
        }
        *result = resk * hlgth;
        *resabs *= dhlgth;
        *resasc *= dhlgth;
        *abserr = ((resk - resg) * hlgth).abs();
        if *resasc != 0.0 && *abserr != 0.0 {
            *abserr = *resasc * fmin2(1.0, (*abserr * 200.0 / *resasc).powf(1.5));
        }
        if *resabs > uflow / (epmach * 50.0) {
            *abserr = fmax2(epmach * 50.0 * *resabs, *abserr);
        }
    }
}

// R: appl/integrate.c:rdqpsrt
unsafe fn rdqpsrt(
    limit: c_int,
    last: c_int,
    maxerr: &mut c_int,
    ermax: &mut f64,
    elist_p: *mut f64,
    iord_p: *mut c_int,
    nrmax: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let el = |i: c_int| elist_p.add((i - 1) as usize);
        let io = |i: c_int| iord_p.add((i - 1) as usize);

        if last <= 2 {
            *io(1) = 1;
            *io(2) = 2;
            *maxerr = *io(*nrmax);
            *ermax = *el(*maxerr);
            return;
        }
        let errmax = *el(*maxerr);
        if *nrmax > 1 {
            let ido = *nrmax - 1;
            for _i in 1..=ido {
                let isucc = *io(*nrmax - 1);
                if errmax <= *el(isucc) {
                    break;
                }
                *io(*nrmax) = isucc;
                *nrmax -= 1;
            }
        }
        let jupbn = if last > limit / 2 + 2 { limit + 3 - last } else { last };
        let errmin = *el(last);
        let jbnd = jupbn - 1;
        let mut inserted = false;
        for i in (*nrmax + 1)..=jbnd {
            let isucc = *io(i);
            if errmax >= *el(isucc) {
                *io(i - 1) = *maxerr;
                let mut k = jbnd;
                let mut placed = false;
                for _j in i..=jbnd {
                    let isucc2 = *io(k);
                    if errmin < *el(isucc2) {
                        *io(k + 1) = last;
                        placed = true;
                        break;
                    }
                    *io(k + 1) = isucc2;
                    k -= 1;
                }
                if !placed {
                    *io(i) = last;
                }
                inserted = true;
                break;
            }
            *io(i - 1) = isucc;
        }
        if !inserted {
            *io(jbnd) = *maxerr;
            *io(jupbn) = last;
        }
        *maxerr = *io(*nrmax);
        *ermax = *el(*maxerr);
    }
}
