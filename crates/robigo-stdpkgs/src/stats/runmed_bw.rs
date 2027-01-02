use super::common::*;
use robigo_heap::NA_INTEGER;
use robigo_numerics::{M_1_SQRT_2PI, M_SQRT_PI};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

const BIG_DBL: f64 = 8.888_888_888e307;
const NA_BIG_ALTERNATE_P: i32 = 1;
const NA_BIG_ALTERNATE_M: i32 = 2;
const NA_OMIT: i32 = 3;
const NA_FAIL: i32 = 4;

struct TrTrace<'a> {
    level: i32,
    buf: String,
    emit: &'a mut dyn FnMut(&str),
}

impl TrTrace<'_> {
    #[inline]
    fn flush(&mut self) {
        if !self.buf.is_empty() {
            (self.emit)(&self.buf);
            self.buf.clear();
        }
    }
}

#[cold]
fn fmt_c_g(val: f64, width: usize, prec: usize, space: bool) -> String {
    if !val.is_finite() {
        let s = if val.is_nan() {
            "nan"
        } else if val.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        };
        return format!("{s:>width$}");
    }
    let p = prec.max(1);
    let prec_e = p - 1;
    let raw = format!("{val:.prec_e$e}");
    let (mant, exp_str) = raw.split_once('e').unwrap_or((&raw, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let body = if exp < -4 || exp >= p as i32 {
        let trimmed = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{trimmed}e{sign}{:02}", exp.abs())
    } else {
        let frac = (p as i32 - 1 - exp).max(0) as usize;
        let fixed = format!("{val:.frac$}");
        if fixed.contains('.') { fixed.trim_end_matches('0').trim_end_matches('.').to_string() } else { fixed }
    };
    let s = if space && !val.is_sign_negative() && body.len() >= width { format!(" {body}") } else { body };
    format!("{s:>width$}")
}

#[cold]
fn tr_print_4vec(out: &mut String, k: usize, window: &[f64], nrlist: &[i32], outlist: &[i32]) {
    use std::fmt::Write;
    let _ = write!(out, " {:>9}: ", "j");
    for j in 0..=(2 * k) {
        let _ = write!(out, "{j:6}");
    }
    out.push('\n');
    let _ = write!(out, " {:>9}: ", "window []");
    for &w in &window[..=(2 * k)] {
        if w == BIG_DBL {
            let _ = write!(out, "{:>6}", "+BIG");
        } else if w == -BIG_DBL {
            let _ = write!(out, "{:>6}", "-BIG");
        } else if w == 2.0 * BIG_DBL {
            let _ = write!(out, "{:>6}", "+2B");
        } else if w == -2.0 * BIG_DBL {
            let _ = write!(out, "{:>6}", "-2B");
        } else {
            let s = fmt_c_g(w, 6, 4, true);
            out.push_str(&s);
        }
    }
    out.push('\n');
    let _ = write!(out, " {:>9}: ", " nrlist[]");
    for &v in &nrlist[..=(2 * k)] {
        let _ = write!(out, "{v:6}");
    }
    out.push('\n');
    let _ = write!(out, " {:>9}: ", "outlist[]");
    for &v in &outlist[..=k] {
        let _ = write!(out, "{v:6}");
    }
    out.push('\n');
}

#[cold]
fn tr_swap(
    l: usize,
    r: usize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace
        && t.level >= 3
    {
        let _ = write!(t.buf, " SW({l},{r}) ");
    }
    window.swap(l, r);
    let nl = nrlist[l];
    let nr = nrlist[r];
    nrlist[l] = nr;
    outlist[nr as usize] = l as i32;
    nrlist[r] = nl;
    outlist[nl as usize] = r as i32;
}

#[cold]
fn tr_siftup(
    l: usize,
    r: usize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    let mut i = l;
    let nrold = nrlist[i];
    let x = window[i];
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let xs = fmt_c_g(x, 0, 6, false);
        let _ = write!(t.buf, "siftup({l},{r}): x={xs}: ");
    }
    loop {
        let mut j = 2 * i;
        if j > r {
            break;
        }
        if j < r && window[j] < window[j + 1] {
            j += 1;
        }
        if x >= window[j] {
            break;
        }
        window[i] = window[j];
        outlist[nrlist[j] as usize] = i as i32;
        nrlist[i] = nrlist[j];
        i = j;
    }
    window[i] = x;
    outlist[nrold as usize] = i as i32;
    nrlist[i] = nrold;
    if let Some(t) = trace
        && t.level >= 2
    {
        let _ = writeln!(t.buf, "-> nrlist[i={i}] := {nrold}");
    }
}

#[cold]
fn tr_heapsort(
    low: usize,
    up: usize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    let mut l = (up / 2) + 1;
    let mut u = up;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 1
    {
        let _ = writeln!(t.buf, "R_heapsort({low}, {up},..): l={l}:");
    }
    while l > low {
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 2
        {
            t.buf.push_str(" l > low: ");
        }
        l -= 1;
        tr_siftup(l, u, window, outlist, nrlist, trace.as_deref_mut());
    }
    while u > low {
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 2
        {
            t.buf.push_str(" u > low: ");
        }
        tr_swap(l, u, window, outlist, nrlist, trace.as_deref_mut());
        u -= 1;
        tr_siftup(l, u, window, outlist, nrlist, trace.as_deref_mut());
    }
}

#[cold]
fn tr_inittree(
    n: usize,
    k: usize,
    k2: usize,
    data: &[f64],
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    for i in 1..=k {
        window[i] = data[i - 1];
        outlist[i] = i as i32;
        nrlist[i] = i as i32;
    }
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 1
    {
        nrlist[0] = -12345;
        window[0] = -80.08;
        for j in (k + 1)..=(2 * k) {
            nrlist[j] = -12345;
            window[j] = -80.08;
        }
    }
    tr_heapsort(1, k, window, outlist, nrlist, trace.as_deref_mut());

    let mut big = window[k].abs().max(window[1].abs());
    for i in (1..=k).rev() {
        window[i + k2] = window[i];
        nrlist[i + k2] = nrlist[i] - 1;
    }
    for i in 0..k {
        outlist[i] = outlist[i + 1] + k2 as i32;
    }
    for &di in &data[k..n] {
        let a = di.abs();
        if big < a {
            big = a;
        }
    }
    big = 1.0 + 2.0 * big;
    let k2p1 = k2 + 1;
    for i in 0..k2p1 {
        window[i] = -big;
        window[k + k2p1 + i] = big;
    }
    if let Some(t) = trace
        && t.level >= 1
    {
        tr_print_4vec(&mut t.buf, k, window, nrlist, outlist);
        t.flush();
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn tr_toroot(
    mut outvirt: isize,
    k: isize,
    nrnew: usize,
    outnext: i32,
    data: &[f64],
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, "  toroot({outvirt},{k}, nn={nrnew}, outn={outnext}) ");
    }
    loop {
        let father = outvirt / 2;
        let dst = (outvirt + k) as usize;
        let src = (father + k) as usize;
        window[dst] = window[src];
        outlist[nrlist[src] as usize] = dst as i32;
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 3
        {
            let _ = write!(t.buf, " nrl[{dst}] := nrl[{src}] = {};", nrlist[src]);
        }
        nrlist[dst] = nrlist[src];
        outvirt = father;
        if father == 0 {
            break;
        }
    }
    if let Some(t) = trace
        && t.level >= 2
    {
        t.buf.push_str("\n  ");
    }
    let ku = k as usize;
    window[ku] = data[nrnew];
    outlist[outnext as usize] = k as i32;
    nrlist[ku] = outnext;
}

#[cold]
fn tr_downtoleave(
    mut outvirt: isize,
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, " downtoleave({outvirt}, {k})  ");
    }
    loop {
        let mut childl = outvirt * 2;
        let childr = childl - 1;
        if window[(childl + k) as usize] < window[(childr + k) as usize] {
            childl = childr;
        }
        if window[(outvirt + k) as usize] >= window[(childl + k) as usize] {
            break;
        }
        tr_swap((outvirt + k) as usize, (childl + k) as usize, window, outlist, nrlist, trace.as_deref_mut());
        outvirt = childl;
    }
    if let Some(t) = trace
        && t.level >= 2
    {
        t.buf.push_str("\n ");
    }
}

#[cold]
fn tr_uptoleave(
    mut outvirt: isize,
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, " uptoleave({outvirt}, {k})  ");
    }
    loop {
        let mut childl = outvirt * 2;
        let childr = childl + 1;
        if window[(childl + k) as usize] > window[(childr + k) as usize] {
            childl = childr;
        }
        if window[(outvirt + k) as usize] <= window[(childl + k) as usize] {
            break;
        }
        tr_swap((outvirt + k) as usize, (childl + k) as usize, window, outlist, nrlist, trace.as_deref_mut());
        outvirt = childl;
    }
    if let Some(t) = trace
        && t.level >= 2
    {
        t.buf.push_str("\n ");
    }
}

#[cold]
fn tr_upperoutupperin(
    mut outvirt: isize,
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, "UpperoutUPPERin({outvirt}, {k})\n  ");
    }
    tr_uptoleave(outvirt, k, window, outlist, nrlist, trace.as_deref_mut());
    let mut father = outvirt / 2;
    while window[(outvirt + k) as usize] < window[(father + k) as usize] {
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 2
        {
            let _ = write!(t.buf, " UpperoutUP(win[{}]):  ", outvirt + k);
        }
        tr_swap((outvirt + k) as usize, (father + k) as usize, window, outlist, nrlist, trace.as_deref_mut());
        outvirt = father;
        father = outvirt / 2;
    }
    if let Some(t) = trace
        && t.level >= 2
    {
        t.buf.push('\n');
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn tr_upperoutdownin(
    outvirt: isize,
    k: isize,
    nrnew: usize,
    outnext: i32,
    data: &[f64],
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, "__upperoutDOWNin({outvirt}, {k}, ..)\n  ");
    }
    tr_toroot(outvirt, k, nrnew, outnext, data, window, outlist, nrlist, trace.as_deref_mut());
    let ku = k as usize;
    if window[ku] < window[ku - 1] {
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 2
        {
            let _ = write!(t.buf, " upperoutDN(win[{k}]):  ");
        }
        tr_swap(ku, ku - 1, window, outlist, nrlist, trace.as_deref_mut());
        tr_downtoleave(-1, k, window, outlist, nrlist, trace);
    }
}

#[cold]
fn tr_downoutdownin(
    mut outvirt: isize,
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, "DownoutDOWNin({outvirt}, {k})\n  ");
    }
    tr_downtoleave(outvirt, k, window, outlist, nrlist, trace.as_deref_mut());
    let mut father = outvirt / 2;
    while window[(outvirt + k) as usize] > window[(father + k) as usize] {
        tr_swap((outvirt + k) as usize, (father + k) as usize, window, outlist, nrlist, trace.as_deref_mut());
        outvirt = father;
        father = outvirt / 2;
    }
}

#[cold]
#[allow(clippy::too_many_arguments)]
fn tr_downoutupperin(
    outvirt: isize,
    k: isize,
    nrnew: usize,
    outnext: i32,
    data: &[f64],
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, "__downoutUPPERin({outvirt}, {k}, ..)\n  ");
    }
    tr_toroot(outvirt, k, nrnew, outnext, data, window, outlist, nrlist, trace.as_deref_mut());
    let ku = k as usize;
    if window[ku] > window[ku + 1] {
        tr_swap(ku, ku + 1, window, outlist, nrlist, trace.as_deref_mut());
        tr_uptoleave(1, k, window, outlist, nrlist, trace);
    }
}

#[cold]
fn tr_wentoutone(
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, " wentOUT_1({k})\n  ");
    }
    let ku = k as usize;
    tr_swap(ku, ku + 1, window, outlist, nrlist, trace.as_deref_mut());
    tr_uptoleave(1, k, window, outlist, nrlist, trace);
}

#[cold]
fn tr_wentouttwo(
    k: isize,
    window: &mut [f64],
    outlist: &mut [i32],
    nrlist: &mut [i32],
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    if let Some(t) = trace.as_deref_mut()
        && t.level >= 2
    {
        let _ = write!(t.buf, " wentOUT_2({k})\n  ");
    }
    let ku = k as usize;
    tr_swap(ku, ku - 1, window, outlist, nrlist, trace.as_deref_mut());
    tr_downtoleave(-1, k, window, outlist, nrlist, trace);
}

#[cold]
fn trunmed_inner(
    x: &[f64],
    median: &mut [f64],
    n: usize,
    k: usize,
    end_rule: i32,
    mut trace: Option<&mut TrTrace<'_>>,
) {
    use std::fmt::Write;
    let k2 = (k - 1) / 2;
    let mut window = vec![0.0f64; 2 * k + 1];
    let mut nrlist = vec![0i32; 2 * k + 1];
    let mut outlist = vec![0i32; k + 1];

    tr_inittree(n, k, k2, x, &mut window, &mut outlist, &mut nrlist, trace.as_deref_mut());

    if end_rule != 0 {
        for m in &mut median[..=k2] {
            *m = window[k];
        }
    } else {
        median[..k2].copy_from_slice(&x[..k2]);
        median[k2] = window[k];
    }

    let every_i = if trace.as_deref().is_some_and(|t| t.level >= 2) { if n > 100 { n / 10 } else { 10 } } else { 1 };
    let ki = k as isize;
    let mut outnext = 0i32;
    for i in (k2 + 1)..(n - k2) {
        let out = outlist[outnext as usize] as isize;
        let nrnew = i + k2;
        window[out as usize] = x[nrnew];
        let outvirt = out - ki;
        if out > ki {
            if x[nrnew] >= window[k] {
                tr_upperoutupperin(outvirt, ki, &mut window, &mut outlist, &mut nrlist, trace.as_deref_mut());
            } else {
                tr_upperoutdownin(
                    outvirt,
                    ki,
                    nrnew,
                    outnext,
                    x,
                    &mut window,
                    &mut outlist,
                    &mut nrlist,
                    trace.as_deref_mut(),
                );
            }
        } else if out < ki {
            if x[nrnew] < window[k] {
                tr_downoutdownin(outvirt, ki, &mut window, &mut outlist, &mut nrlist, trace.as_deref_mut());
            } else {
                tr_downoutupperin(
                    outvirt,
                    ki,
                    nrnew,
                    outnext,
                    x,
                    &mut window,
                    &mut outlist,
                    &mut nrlist,
                    trace.as_deref_mut(),
                );
            }
        } else if window[k] > window[k + 1] {
            tr_wentoutone(ki, &mut window, &mut outlist, &mut nrlist, trace.as_deref_mut());
        } else if window[k] < window[k - 1] {
            tr_wentouttwo(ki, &mut window, &mut outlist, &mut nrlist, trace.as_deref_mut());
        }
        median[i] = window[k];
        outnext = (outnext + 1) % (k as i32);
        if let Some(t) = trace.as_deref_mut()
            && t.level >= 2
        {
            let med_s = fmt_c_g(median[i], 11, 6, false);
            let _ = writeln!(
                t.buf,
                "i={i:2} (out={out:2}, *virt={outvirt:2}): med[i] := window[k]={med_s}, outnext={outnext:3}"
            );
            if t.level >= 3 || i % every_i == 0 {
                tr_print_4vec(&mut t.buf, k, &window, &nrlist, &outlist);
            }
            t.flush();
        }
    }
    if let Some(t) = trace
        && t.level >= 2
    {
        t.buf.push('\n');
        t.flush();
    }

    if end_rule != 0 {
        for m in &mut median[(n - k2)..n] {
            *m = window[k];
        }
    } else {
        median[(n - k2)..n].copy_from_slice(&x[(n - k2)..n]);
    }
}

// R: Trunmed.c:Trunmed
#[cold]
fn trunmed(
    cx: &mut Cx,
    x: &[f64],
    median: &mut [f64],
    n: usize,
    k: usize,
    end_rule: i32,
    print_level: i32,
) -> RResult<()> {
    if k == 0 || k > n {
        return Err(cx.error("bandwidth/span of running medians is larger than n"));
    }
    if print_level >= 1 {
        let mut emit = |s: &str| cx.rprintf(s.as_bytes());
        let mut trace = TrTrace { level: print_level, buf: String::new(), emit: &mut emit };
        trunmed_inner(x, median, n, k, end_rule, Some(&mut trace));
    } else {
        trunmed_inner(x, median, n, k, end_rule, None);
    }
    Ok(())
}

#[cold]
fn srunmed(
    cx: &mut Cx,
    y: &[f64],
    smo: &mut [f64],
    n: usize,
    bw: usize,
    end_rule: i32,
    print_level: i32,
) -> RResult<()> {
    if bw == 0 || bw > n {
        return Err(cx.error("bandwidth/span of running medians is larger than n"));
    }
    let mut scrat: Vec<f64> = y[..bw].to_vec();
    let mut rmin = scrat[0];
    let mut imin = 0usize;
    for i in 1..bw {
        if scrat[i] < rmin {
            rmin = scrat[i];
            imin = i;
        }
    }
    scrat.swap(0, imin);
    for i in 2..bw {
        if scrat[i] < scrat[i - 1] {
            let temp = scrat[i];
            let mut j = i;
            while scrat[j - 1] > temp {
                scrat[j] = scrat[j - 1];
                j -= 1;
            }
            scrat[j] = temp;
        }
    }

    let mut band2 = bw / 2;
    let mut rmed = scrat[band2];

    if print_level >= 1 {
        let msg = format!("(bw,b2)= ({bw},{band2})\n");
        cx.reprintf(msg.as_bytes());
    }

    if end_rule == 0 {
        smo[..band2].copy_from_slice(&y[..band2]);
    } else {
        smo[..band2].fill(rmed);
    }
    smo[band2] = rmed;
    band2 += 1;

    let mut first = 1usize;
    let mut last = bw;
    let mut ismo = band2;
    while last < n {
        let yin = y[last];
        let yout = y[first - 1];
        let mut rnew = rmed;
        if print_level >= 2 {
            let msg = format!(" is={ismo}, y(in/out)= {yin:10}, {yout:10}");
            cx.reprintf(msg.as_bytes());
        }

        if yin < rmed {
            if yout >= rmed {
                let mut kminus = 0usize;
                if yout > rmed {
                    rnew = yin;
                    for &yi in &y[first..=last] {
                        if yi < rmed {
                            kminus += 1;
                            if yi > rnew {
                                rnew = yi;
                            }
                        }
                    }
                    if kminus < band2 {
                        rnew = rmed;
                    }
                } else {
                    let mut rse = yin;
                    let mut rts = yin;
                    for &yi in &y[first..=last] {
                        if yi <= rmed {
                            if yi < rmed {
                                kminus += 1;
                                if yi > rts {
                                    rts = yi;
                                }
                                if yi > rse {
                                    rse = yi;
                                }
                            } else {
                                rse = yi;
                            }
                        }
                    }
                    rnew = if kminus == band2 { rts } else { rse };
                }
            }
        } else if yin != rmed && yout <= rmed {
            let mut kplus = 0usize;
            if yout < rmed {
                rnew = yin;
                for &yi in &y[first..=last] {
                    if yi > rmed {
                        kplus += 1;
                        if yi < rnew {
                            rnew = yi;
                        }
                    }
                }
                if kplus < band2 {
                    rnew = rmed;
                }
            } else {
                let mut rbe = yin;
                let mut rtb = yin;
                for &yi in &y[first..=last] {
                    if yi >= rmed {
                        if yi > rmed {
                            kplus += 1;
                            if yi < rtb {
                                rtb = yi;
                            }
                            if yi < rbe {
                                rbe = yi;
                            }
                        } else {
                            rbe = yi;
                        }
                    }
                }
                rnew = if kplus == band2 { rtb } else { rbe };
            }
        }

        rmed = rnew;
        smo[ismo] = rmed;
        first += 1;
        last += 1;
        ismo += 1;
    }

    if end_rule == 0 {
        smo[ismo..n].copy_from_slice(&y[ismo..n]);
    } else {
        smo[ismo..n].fill(rmed);
    }
    Ok(())
}

// R: stats/src/Srunmed.c:runmed
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn runmed(
    cx: &mut Cx,
    s: Scope<'_>,
    sx: Root<'_>,
    stype: Root<'_>,
    sk: Root<'_>,
    end: Root<'_>,
    na_act: Root<'_>,
    print_lev: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let sx = if sx.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, sx, REALSXP)? } else { sx };
    let x = read_real_vec(cx, sx)?;
    let n = x.len();
    let ty = as_integer(cx, stype)?;
    let k = as_integer(cx, sk)? as usize;
    let end_rule = as_integer(cx, end)?;
    let na_action = as_integer(cx, na_act)?;
    let print_level = as_integer(cx, print_lev)?;

    let first_na = x.iter().position(|v| v.is_nan()).map_or(0usize, |p| p + 1);
    if print_level != 0 {
        let suffix = if first_na == 0 { " <=> *no* NA/NaN" } else { "" };
        let msg = format!("firstNA = {first_na}{suffix}.\n");
        cx.rprintf(msg.as_bytes());
    }
    let mut nn = n;
    let xx_owned: Option<Vec<f64>> = if first_na != 0 {
        match na_action {
            NA_BIG_ALTERNATE_P | NA_BIG_ALTERNATE_M => {
                let mut na_pos = na_action == NA_BIG_ALTERNATE_P;
                let mut v = Vec::with_capacity(n);
                for &xi in &x {
                    if xi.is_nan() {
                        v.push(if na_pos { BIG_DBL } else { -BIG_DBL });
                        na_pos = !na_pos;
                    } else {
                        v.push(xi);
                    }
                }
                Some(v)
            }
            NA_OMIT => {
                let mut v = Vec::with_capacity(n);
                for &xi in &x {
                    if xi.is_nan() {
                        nn -= 1;
                    } else {
                        v.push(xi);
                    }
                }
                Some(v)
            }
            NA_FAIL => {
                return Err(
                    cx.error(&format!("runmed(x, .., na.action=\"na.fail\"): have NAs starting at x[{first_na}]"))
                );
            }
            _ => return Err(cx.error("runmed(): invalid 'na.action'")),
        }
    } else {
        None
    };

    let xx: &[f64] = xx_owned.as_deref().unwrap_or(&x);
    let mut median = vec![0.0f64; n];

    if ty == 1 {
        if n > i32::MAX as usize {
            return Err(cx.error("long vectors are not supported for algorithm = \"Turlach\""));
        }
        if n > 0 || k > 0 {
            trunmed(cx, xx, &mut median, nn, k, end_rule, print_level)?;
        }
    } else if n > 0 || k > 0 {
        srunmed(cx, xx, &mut median, nn, k, end_rule, print_level)?;
    }

    if first_na != 0 {
        match na_action {
            NA_BIG_ALTERNATE_P | NA_BIG_ALTERNATE_M => {
                for i in (first_na - 1)..n {
                    if x[i].is_nan() && !median[i].is_nan() && median[i].abs() == BIG_DBL {
                        median[i] = x[i];
                    }
                }
            }
            NA_OMIT => {
                if print_level != 0 {
                    let msg = format!("na.omit: reduced n = nn = {nn}.\n");
                    cx.rprintf(msg.as_bytes());
                }
                let med = median[..nn].to_vec();
                let mut ix = first_na - 1;
                for i in (first_na - 1)..n {
                    if x[i].is_nan() {
                        median[i] = x[i];
                    } else {
                        median[i] = med[ix];
                        ix += 1;
                    }
                }
            }
            _ => return Err(cx.error(&format!("na_action logic error ({na_action}), please report!"))),
        }
    }

    let ans = alloc_real_copy(cx, s, &median)?;
    Ok(sexp(cx, ans))
}

const DELMAX: f64 = 1000.0;

#[inline]
fn dot_f64(a: &[f64], b: &[f64]) -> f64 {
    debug_assert_eq!(a.len(), b.len());
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let mut ca = a.chunks_exact(4);
    let mut cb = b.chunks_exact(4);
    for (xa, xb) in ca.by_ref().zip(cb.by_ref()) {
        s0 += xa[0] * xb[0];
        s1 += xa[1] * xb[1];
        s2 += xa[2] * xb[2];
        s3 += xa[3] * xb[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
        sum += xa * xb;
    }
    sum
}

/// In-place radix-2 Cooley-Tukey FFT (`re.len() == im.len() == N`, power of two).
fn fft_radix2(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && n == im.len());
    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // Butterfly stages with twiddle recurrence re-normalized every 16 steps.
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let step = -2.0 * std::f64::consts::PI / (len as f64);
        let (wstep_im, wstep_re) = step.sin_cos();
        let mut base = 0usize;
        while base < n {
            let mut wr = 1.0;
            let mut wi = 0.0;
            for k in 0..half {
                if k & 15 == 0 && k != 0 {
                    let (s, c) = (step * (k as f64)).sin_cos();
                    wr = c;
                    wi = s;
                }
                let i0 = base + k;
                let i1 = i0 + half;
                let ur = re[i0];
                let ui = im[i0];
                let vr = re[i1] * wr - im[i1] * wi;
                let vi = re[i1] * wi + im[i1] * wr;
                re[i0] = ur + vr;
                im[i0] = ui + vi;
                re[i1] = ur - vr;
                im[i1] = ui - vi;
                let next_wr = wr * wstep_re - wi * wstep_im;
                wi = wr * wstep_im + wi * wstep_re;
                wr = next_wr;
            }
            base += len;
        }
        len <<= 1;
    }
}

/// Compute pairwise bin-distance counts `cnt[0] = sum h*(h-1)/2` and
/// `cnt[d] = sum_b hist[b] * hist[b + d]` for `1 <= d < hist.len().min(cnt.len())`.
fn autocorrelate_counts(hist: &[f64], cnt: &mut [f64]) {
    let m = hist.len();
    let max_d = m.min(cnt.len());
    if max_d == 0 {
        return;
    }
    let mut c0 = 0.0;
    let mut sum_sq = 0.0;
    let mut all_non_neg = true;
    for &h in hist {
        if h < 0.0 {
            all_non_neg = false;
        }
        c0 += h * (h - 1.0);
        sum_sq += h * h;
    }
    cnt[0] = 0.5 * c0;
    if max_d <= 1 {
        return;
    }
    // For larger non-negative bin counts whose squared L2 norm guarantees FFT
    // rounding error << 0.001 (far below 0.5), radix-2 FFT + round() recovers
    // exact integer counts in O(m log m) instead of O(m^2).
    if m > 512 && all_non_neg && sum_sq <= 1.0e10 {
        let fft_len = (2 * m).next_power_of_two();
        let mut re = vec![0.0f64; fft_len];
        let mut im = vec![0.0f64; fft_len];
        re[..m].copy_from_slice(hist);
        fft_radix2(&mut re, &mut im);
        for k in 0..fft_len {
            re[k] = re[k] * re[k] + im[k] * im[k];
            im[k] = 0.0;
        }
        // Power spectrum is real and even, so its forward FFT equals its
        // unnormalized inverse FFT.
        fft_radix2(&mut re, &mut im);
        let inv_n = 1.0 / (fft_len as f64);
        for d in 1..max_d {
            cnt[d] = (re[d] * inv_n).max(0.0).round();
        }
        return;
    }
    for d in 1..max_d {
        cnt[d] = dot_f64(&hist[..m - d], &hist[d..m]);
    }
}

// R: stats/src/bandwidths.c:bw_ucv
pub fn bw_ucv(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sd: Root<'_>, cnt: Root<'_>, sh: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let h = as_real(cx, sh)?;
    let d = as_real(cx, sd)?;
    let n = as_integer(cx, sn)?;
    let x_owned = if crate::util::try_real_slice(cx, cnt).is_none() { Some(read_real_vec(cx, cnt)?) } else { None };
    let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, cnt).unwrap());
    let mut sum = 0.0;
    let sqrt8 = 8.0_f64.sqrt();
    for (i, &xi) in x.iter().enumerate() {
        let mut delta = (i as f64) * d / h;
        delta *= delta;
        if delta >= DELMAX {
            break;
        }
        let term = (-delta / 4.0).exp() - sqrt8 * (-delta / 2.0).exp();
        sum += term * xi;
    }
    let u = (0.5 + sum / (n as f64)) / ((n as f64) * h * M_SQRT_PI);
    let ans = scalar_real(cx, s, u)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/bandwidths.c:bw_bcv
pub fn bw_bcv(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sd: Root<'_>, cnt: Root<'_>, sh: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let h = as_real(cx, sh)?;
    let d = as_real(cx, sd)?;
    let n = as_integer(cx, sn)?;
    let x_owned = if crate::util::try_real_slice(cx, cnt).is_none() { Some(read_real_vec(cx, cnt)?) } else { None };
    let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, cnt).unwrap());
    let mut sum = 0.0;
    for (i, &xi) in x.iter().enumerate() {
        let mut delta = (i as f64) * d / h;
        delta *= delta;
        if delta >= DELMAX {
            break;
        }
        let term = (-delta / 4.0).exp() * (delta * delta - 12.0 * delta + 12.0);
        sum += term * xi;
    }
    let u = (1.0 + sum / (32.0 * n as f64)) / (2.0 * (n as f64) * h * M_SQRT_PI);
    let ans = scalar_real(cx, s, u)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/bandwidths.c:bw_phi4
pub fn bw_phi4(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sd: Root<'_>, cnt: Root<'_>, sh: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let h = as_real(cx, sh)?;
    let d = as_real(cx, sd)?;
    let n = as_integer(cx, sn)?;
    let x_owned = if crate::util::try_real_slice(cx, cnt).is_none() { Some(read_real_vec(cx, cnt)?) } else { None };
    let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, cnt).unwrap());
    let mut sum = 0.0;
    for (i, &xi) in x.iter().enumerate() {
        let mut delta = (i as f64) * d / h;
        delta *= delta;
        if delta >= DELMAX {
            break;
        }
        let term = (-delta / 2.0).exp() * (delta * delta - 6.0 * delta + 3.0);
        sum += term * xi;
    }
    sum = 2.0 * sum + (n as f64) * 3.0;
    let u = sum / ((n as f64) * ((n - 1) as f64) * h.powi(5)) * M_1_SQRT_2PI;
    let ans = scalar_real(cx, s, u)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/bandwidths.c:bw_phi6
pub fn bw_phi6(cx: &mut Cx, s: Scope<'_>, sn: Root<'_>, sd: Root<'_>, cnt: Root<'_>, sh: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let h = as_real(cx, sh)?;
    let d = as_real(cx, sd)?;
    let n = as_integer(cx, sn)?;
    let x_owned = if crate::util::try_real_slice(cx, cnt).is_none() { Some(read_real_vec(cx, cnt)?) } else { None };
    let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, cnt).unwrap());
    let mut sum = 0.0;
    for (i, &xi) in x.iter().enumerate() {
        let mut delta = (i as f64) * d / h;
        delta *= delta;
        if delta >= DELMAX {
            break;
        }
        let term = (-delta / 2.0).exp() * (delta * delta * delta - 15.0 * delta * delta + 45.0 * delta - 15.0);
        sum += term * xi;
    }
    sum = 2.0 * sum - 15.0 * (n as f64);
    let u = sum / ((n as f64) * ((n - 1) as f64) * h.powi(7)) * M_1_SQRT_2PI;
    let ans = scalar_real(cx, s, u)?;
    Ok(sexp(cx, ans))
}

/// Core computation for `bw_den`, separated for unit testing against GNU R's O(n^2) spec.
fn bw_den_compute(nb: usize, x: &[f64]) -> Result<(f64, Vec<f64>), usize> {
    let n = x.len();
    let mut xmin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    for (i, &xi) in x.iter().enumerate() {
        if !xi.is_finite() {
            return Err(i + 1);
        }
        if xi < xmin {
            xmin = xi;
        }
        if xi > xmax {
            xmax = xi;
        }
    }
    let rang = (xmax - xmin) * 1.01;
    if rang == 0.0 {
        return Err(0);
    }
    let dd = rang / (nb as f64);
    let mut cnt = vec![0.0f64; nb];
    if n <= 1 || nb == 0 {
        return Ok((dd, cnt));
    }

    let shifted = xmin / dd < (i32::MIN as f64) || xmax / dd > (i32::MAX as f64);
    let mut bins = Vec::with_capacity(n);
    let mut b_min = i32::MAX;
    let mut b_max = i32::MIN;
    if shifted {
        for &xi in x {
            let b = ((xi - xmin) / dd) as i32;
            bins.push(b);
            if b < b_min {
                b_min = b;
            }
            if b > b_max {
                b_max = b;
            }
        }
    } else {
        for &xi in x {
            let b = (xi / dd) as i32;
            bins.push(b);
            if b < b_min {
                b_min = b;
            }
            if b > b_max {
                b_max = b;
            }
        }
    }

    let span_i64 = (b_max as i64) - (b_min as i64) + 1;
    let use_hist = span_i64 > 0
        && (span_i64 as usize) <= nb.saturating_add(4)
        && (n as u64).saturating_mul(n as u64) > 8u64.saturating_mul(span_i64 as u64);

    if use_hist {
        let span = span_i64 as usize;
        let mut hist = vec![0.0f64; span];
        for &b in &bins {
            hist[((b as i64) - (b_min as i64)) as usize] += 1.0;
        }
        autocorrelate_counts(&hist, &mut cnt);
    } else {
        for i in 1..n {
            let ii = bins[i];
            for &jj in &bins[..i] {
                let d = ii.abs_diff(jj) as usize;
                if d < nb {
                    cnt[d] += 1.0;
                }
            }
        }
    }
    Ok((dd, cnt))
}

// R: stats/src/bandwidths.c:bw_den
pub fn bw_den(cx: &mut Cx, s: Scope<'_>, nbin: Root<'_>, sx: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nb = as_integer(cx, nbin)? as usize;
    let x_owned = if crate::util::try_real_slice(cx, sx).is_none() { Some(read_real_vec(cx, sx)?) } else { None };
    let res = {
        let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, sx).unwrap());
        bw_den_compute(nb, x)
    };
    let (dd, cnt) = match res {
        Ok(v) => v,
        Err(0) => return Err(cx.error("data are constant in bandwidth calculation")),
        Err(idx) => return Err(cx.error(&format!("non-finite x[{idx}] in bandwidth calculation"))),
    };

    let ans = alloc_list(cx, s, 2)?;
    let d_s = scalar_real(cx, s, dd)?;
    let c_s = alloc_real_copy(cx, s, &cnt)?;
    set_vec_elt(cx, ans, 0, d_s)?;
    set_vec_elt(cx, ans, 1, c_s)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/bandwidths.c:bw_den_binned
pub fn bw_den_binned(cx: &mut Cx, s: Scope<'_>, sx: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let x_owned = if crate::util::try_int_slice(cx, sx).is_none() { Some(read_int_vec(cx, sx)?) } else { None };
    let cnt = {
        let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_int_slice(cx, sx).unwrap());
        let nb = x.len();
        let hist: Vec<f64> = x.iter().map(|&v| v as f64).collect();
        let mut cnt = vec![0.0f64; nb];
        autocorrelate_counts(&hist, &mut cnt);
        cnt
    };
    let ans = alloc_real_copy(cx, s, &cnt)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/massdist.c:BinDist
#[allow(clippy::too_many_arguments)]
pub fn bin_dist(
    cx: &mut Cx,
    s: Scope<'_>,
    sx: Root<'_>,
    sw: Root<'_>,
    slo: Root<'_>,
    shi: Root<'_>,
    sn: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let sx = if sx.bind(cx).sexptype() == REALSXP { sx } else { coerce_vec(cx, s, sx, REALSXP)? };
    let sw = if sw.bind(cx).sexptype() == REALSXP { sw } else { coerce_vec(cx, s, sw, REALSXP)? };
    let n = as_integer(cx, sn)?;
    if n == NA_INTEGER || n <= 0 {
        return Err(cx.error("invalid 'n' argument"));
    }
    let nu = n as usize;
    let xlo = as_real(cx, slo)?;
    let xhi = as_real(cx, shi)?;
    let x_owned = if crate::util::try_real_slice(cx, sx).is_none() { Some(read_real_vec(cx, sx)?) } else { None };
    let w_owned = if crate::util::try_real_slice(cx, sw).is_none() { Some(read_real_vec(cx, sw)?) } else { None };

    let y = {
        let x = x_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, sx).unwrap());
        let w = w_owned.as_deref().unwrap_or_else(|| crate::util::try_real_slice(cx, sw).unwrap());

        let ixmin = 0i32;
        let ixmax = n - 2;
        let xdelta = (xhi - xlo) / ((n - 1) as f64);
        let mut y = vec![0.0f64; 2 * nu];

        for i in 0..x.len() {
            let xi = x[i];
            if xi.is_finite() {
                let xpos = (xi - xlo) / xdelta;
                // Unlike C where `(int) floor(NaN)` produces `INT_MIN` and misses
                // every bin below, Rust's `NaN as i32` saturates to `0` and would
                // poison `y[0]`/`y[1]`. Skip non-finite `xpos` too.
                if !xpos.is_finite() || xpos > (i32::MAX as f64) || xpos < (i32::MIN as f64) {
                    continue;
                }
                let ix = xpos.floor() as i32;
                let fx = xpos - (ix as f64);
                let wi = w[i];
                if ixmin <= ix && ix <= ixmax {
                    y[ix as usize] += (1.0 - fx) * wi;
                    y[(ix + 1) as usize] += fx * wi;
                } else if ix == -1 {
                    y[0] += fx * wi;
                } else if ix == ixmax + 1 {
                    y[ix as usize] += (1.0 - fx) * wi;
                }
            }
        }
        y
    };

    let ans = alloc_real_copy(cx, s, &y)?;
    Ok(sexp(cx, ans))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bw_den_ref(nb: usize, x: &[f64]) -> (f64, Vec<f64>) {
        let n = x.len();
        let mut xmin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        for &xi in x {
            if xi < xmin {
                xmin = xi;
            }
            if xi > xmax {
                xmax = xi;
            }
        }
        let dd = (xmax - xmin) * 1.01 / (nb as f64);
        let mut cnt = vec![0.0f64; nb];
        if xmin / dd < (i32::MIN as f64) || xmax / dd > (i32::MAX as f64) {
            for i in 1..n {
                let ii = ((x[i] - xmin) / dd) as i32;
                for j in 0..i {
                    let jj = ((x[j] - xmin) / dd) as i32;
                    if let Some(slot) = cnt.get_mut((ii - jj).unsigned_abs() as usize) {
                        *slot += 1.0;
                    }
                }
            }
        } else {
            for i in 1..n {
                let ii = (x[i] / dd) as i32;
                for j in 0..i {
                    let jj = (x[j] / dd) as i32;
                    if let Some(slot) = cnt.get_mut((ii - jj).unsigned_abs() as usize) {
                        *slot += 1.0;
                    }
                }
            }
        }
        (dd, cnt)
    }

    #[test]
    fn bw_den_matches_reference_dense_and_fft() {
        let mut rng = 0x1234_5678_9abc_def0u64;
        let mut next_f64 = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 11) as f64) * (1.0 / ((1u64 << 53) as f64)) * 10.0 - 5.0
        };
        for &(nb, n) in &[(1, 10), (16, 200), (256, 400), (1000, 1200), (2048, 800)] {
            let x: Vec<f64> = (0..n).map(|_| next_f64()).collect();
            let (dd_ref, cnt_ref) = bw_den_ref(nb, &x);
            let (dd_fast, cnt_fast) = bw_den_compute(nb, &x).unwrap();
            assert_eq!(dd_ref.to_bits(), dd_fast.to_bits(), "dd mismatch for nb={nb}, n={n}");
            assert_eq!(cnt_ref, cnt_fast, "cnt mismatch for nb={nb}, n={n}");
        }
        // Shifted far from zero (triggers shifted branch)
        let x_far: Vec<f64> = (0..600).map(|i| 1.0e15 + (i as f64) * 1e-3).collect();
        let (dd_ref, cnt_ref) = bw_den_ref(1000, &x_far);
        let (dd_fast, cnt_fast) = bw_den_compute(1000, &x_far).unwrap();
        assert_eq!(dd_ref.to_bits(), dd_fast.to_bits());
        assert_eq!(cnt_ref, cnt_fast);
    }

    #[test]
    fn autocorrelate_counts_negative_bins_not_clamped() {
        let nb = 600usize;
        let mut hist = vec![0.0f64; nb];
        hist[0] = 2.0;
        hist[1] = -3.0;
        hist[10] = 5.0;
        hist[11] = -4.0;
        hist[599] = -2.0;

        let mut expected = vec![0.0f64; nb];
        for ii in 0..nb {
            let w = hist[ii];
            expected[0] += w * (w - 1.0);
            for jj in 0..ii {
                expected[ii - jj] += w * hist[jj];
            }
        }
        expected[0] *= 0.5;

        let mut got = vec![0.0f64; nb];
        autocorrelate_counts(&hist, &mut got);
        assert_eq!(got, expected);
        assert!(got[1] < 0.0, "expected negative correlation at lag 1, got {}", got[1]);
    }

    fn capture_trunmed_trace(x: &[f64], k: usize, print_level: i32) -> (Vec<f64>, String) {
        let mut median = vec![0.0f64; x.len()];
        let mut out = String::new();
        if print_level >= 1 {
            let mut emit = |s: &str| out.push_str(s);
            let mut trace = TrTrace { level: print_level, buf: String::new(), emit: &mut emit };
            trunmed_inner(x, &mut median, x.len(), k, 1, Some(&mut trace));
        } else {
            trunmed_inner(x, &mut median, x.len(), k, 1, None);
        }
        (median, out)
    }

    #[test]
    fn trunmed_print_level_traces_match_gnu_r() {
        let x = [5.0, 2.0, 8.0, 1.0, 9.0, 3.0];

        let (med0, out0) = capture_trunmed_trace(&x, 3, 0);
        assert!(out0.is_empty(), "print_level = 0 must emit no trace");
        assert_eq!(med0, vec![5.0, 5.0, 2.0, 8.0, 3.0, 3.0]);

        let (med1, out1) = capture_trunmed_trace(&x, 3, 1);
        assert_eq!(med1, med0);
        assert_eq!(
            out1,
            concat!(
                "R_heapsort(1, 3,..): l=2:\n",
                "         j:      0     1     2     3     4     5     6\n",
                " window []:    -19   -19     2     5     8    19    19\n",
                "  nrlist[]: -12345     2     1     0     2-12345-12345\n",
                " outlist[]:      3     2     4     3\n",
            )
        );

        let (med2, out2) = capture_trunmed_trace(&x, 3, 2);
        assert_eq!(med2, med0);
        assert_eq!(
            out2,
            concat!(
                "R_heapsort(1, 3,..): l=2:\n",
                " l > low: siftup(1,3): x=5: -> nrlist[i=3] := 1\n",
                " u > low: siftup(1,2): x=5: -> nrlist[i=1] := 1\n",
                " u > low: siftup(1,1): x=2: -> nrlist[i=1] := 2\n",
                "         j:      0     1     2     3     4     5     6\n",
                " window []:    -19   -19     2     5     8    19    19\n",
                "  nrlist[]: -12345     2     1     0     2-12345-12345\n",
                " outlist[]:      3     2     4     3\n",
                " wentOUT_2(3)\n",
                "   downtoleave(-1, 3)  \n",
                " i= 2 (out= 3, *virt= 0): med[i] := window[k]=          2, outnext=  1\n",
                " wentOUT_1(3)\n",
                "   uptoleave(1, 3)  \n",
                " i= 3 (out= 3, *virt= 0): med[i] := window[k]=          8, outnext=  2\n",
                "i= 4 (out= 3, *virt= 0): med[i] := window[k]=          3, outnext=  0\n",
                "\n",
            )
        );

        let (med3, out3) = capture_trunmed_trace(&x, 3, 3);
        assert_eq!(med3, med0);
        assert!(out3.contains(" SW(1,3) "), "expected swap trace at print_level = 3, got:\n{out3}");
        assert!(out3.contains(" SW(1,2) "), "expected swap trace at print_level = 3, got:\n{out3}");
        assert!(out3.contains("i= 2 (out= 3, *virt= 0): med[i] := window[k]=          2, outnext=  1\n         j:"));

        // Also cover toroot / upperout / downout branches at print_level = 3.
        let x2 = [1.0, 5.0, 2.0, 8.0, 3.0, 0.0, 9.0, 4.0];
        let (_med_t, out_t) = capture_trunmed_trace(&x2, 5, 3);
        assert!(out_t.contains("toroot("), "expected toroot trace, got:\n{out_t}");
        assert!(out_t.contains(" nrl["), "expected nrl trace at print_level = 3, got:\n{out_t}");
    }

    #[test]
    fn fmt_c_g_matches_printf_semantics() {
        assert_eq!(fmt_c_g(1.23456, 6, 4, true), " 1.235");
        assert_eq!(fmt_c_g(123456.0, 6, 4, true), " 1.235e+05");
        assert_eq!(fmt_c_g(-123456.0, 6, 4, true), "-1.235e+05");
        assert_eq!(fmt_c_g(9.9999, 6, 4, true), "    10");
        assert_eq!(fmt_c_g(9999.9, 6, 4, true), " 1e+04");
        assert_eq!(fmt_c_g(0.0, 6, 4, true), "     0");
        assert_eq!(fmt_c_g(2.0, 11, 6, false), "          2");
    }
}
