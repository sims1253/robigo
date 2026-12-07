//! Axis tick calculation (`Rf_GPretty`, `Rf_GAxisPars`, `Rf_CreateAtVector`)
//! and contour lines (`do_contourLines`).
//!
//! Ported from GNU R 4.6.2 `src/main/{engine.c, graphics.c, plot.c, plot3d.c}`.

use crate::entry;
use robigo_rtcore::{Char, Cons, Cx, Encoding, RResult, Ref, Sexp, View};
use std::ffi::{c_double, c_int};

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

const LPR_SMALL: i32 = 2;
const LPR_MEDIUM: i32 = 3;

/// `engine.c:GEPretty`: sets `*lo`, `*up`, `*ndiv` using `R_pretty`.
// R: engine.c:GEPretty
pub(crate) fn ge_pretty(cx: &mut Cx, lo: &mut f64, up: &mut f64, ndiv: &mut i32) -> RResult<()> {
    if *ndiv <= 0 {
        return Err(cx.error(&format!("invalid axis extents [GEPretty(.,.,n={})]", *ndiv)));
    }
    if !lo.is_finite() || !up.is_finite() {
        return Err(cx.error(&format!("non-finite axis extents [GEPretty({},{}, n={})]", *lo, *up, *ndiv)));
    }
    let mut ns = *lo;
    let mut nu = *up;
    let high_u_fact = [0.8, 1.7, 1.125];
    let unit = robigo_rtbuiltins::util::r_pretty(cx, &mut ns, &mut nu, ndiv, 1, 0.25, high_u_fact, 2, false)?;
    // Innermost ticks inside [*lo, *up]
    if nu >= ns + 1.0 {
        if ns * unit < *lo - 1e-10 * unit {
            ns += 1.0;
        }
        if nu * unit > *up + 1e-10 * unit {
            nu -= 1.0;
        }
        *ndiv = (nu - ns) as i32;
        if *ndiv < 1 {
            *ndiv = 1;
        }
        *lo = ns * unit;
        *up = nu * unit;
    } else {
        *lo = ns * unit;
        *up = nu * unit;
        *ndiv = 1;
    }
    Ok(())
}

/// `graphics.c:GLPretty`: pretty ticks for log-scale axes.
// R: graphics.c:GLPretty
fn gl_pretty(cx: &mut Cx, ul: &mut f64, uh: &mut f64, n: &mut i32) -> RResult<()> {
    let dl = *ul;
    let dh = *uh;
    let mut p1 = dl.log10().ceil() as i32;
    let mut p2 = dh.log10().floor() as i32;
    if p2 <= p1 && dh / dl > 10.0 {
        p1 = (dl.log10() - 0.5).ceil() as i32;
        p2 = (dh.log10() + 0.5).floor() as i32;
    }
    if p2 <= p1 {
        let mut l = *ul;
        let mut h = *uh;
        let mut nd = (*n).max(1);
        ge_pretty(cx, &mut l, &mut h, &mut nd)?;
        *ul = l;
        *uh = h;
        *n = -nd;
        return Ok(());
    }
    if p2 - p1 <= LPR_SMALL {
        *n = 3;
    } else if p2 - p1 <= LPR_MEDIUM {
        *n = 2;
    } else {
        *n = 1;
    }
    if p1 < -307 {
        p1 = -307;
    }
    if p2 > 308 {
        p2 = 308;
    }
    *ul = 10.0f64.powf(p1 as f64);
    *uh = 10.0f64.powf(p2 as f64);
    Ok(())
}

/// Marching squares contour line tracing on a regular `(nx, ny)` grid.
// R: plot3d.c:contourLines / contour-common.h
fn trace_contour_level(x: &[f64], y: &[f64], z: &[f64], nx: usize, ny: usize, level: f64) -> Vec<(Vec<f64>, Vec<f64>)> {
    // Collect undirected segments from each cell (i, j) where all 4 corners are finite.
    let mut segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let interp = |v0: f64, v1: f64, c0: f64, c1: f64| -> f64 {
        let d = v1 - v0;
        if d.abs() < 1e-300 { 0.5 * (c0 + c1) } else { c0 + ((level - v0) / d) * (c1 - c0) }
    };
    for j in 0..(ny - 1) {
        for i in 0..(nx - 1) {
            let z00 = z[i + j * nx];
            let z10 = z[(i + 1) + j * nx];
            let z11 = z[(i + 1) + (j + 1) * nx];
            let z01 = z[i + (j + 1) * nx];
            if !z00.is_finite() || !z10.is_finite() || !z11.is_finite() || !z01.is_finite() {
                continue;
            }
            let b0 = usize::from(z00 >= level);
            let b1 = usize::from(z10 >= level);
            let b2 = usize::from(z11 >= level);
            let b3 = usize::from(z01 >= level);
            let case = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
            if case == 0 || case == 15 {
                continue;
            }
            let e_bottom = (interp(z00, z10, x[i], x[i + 1]), y[j]);
            let e_right = (x[i + 1], interp(z10, z11, y[j], y[j + 1]));
            let e_top = (interp(z01, z11, x[i], x[i + 1]), y[j + 1]);
            let e_left = (x[i], interp(z00, z01, y[j], y[j + 1]));
            match case {
                1 | 14 => segs.push((e_left, e_bottom)),
                2 | 13 => segs.push((e_bottom, e_right)),
                3 | 12 => segs.push((e_left, e_right)),
                4 | 11 => segs.push((e_right, e_top)),
                5 => {
                    let avg = 0.25 * (z00 + z10 + z11 + z01);
                    if avg >= level {
                        segs.push((e_left, e_top));
                        segs.push((e_bottom, e_right));
                    } else {
                        segs.push((e_left, e_bottom));
                        segs.push((e_right, e_top));
                    }
                }
                6 | 9 => segs.push((e_bottom, e_top)),
                7 | 8 => segs.push((e_left, e_top)),
                10 => {
                    let avg = 0.25 * (z00 + z10 + z11 + z01);
                    if avg >= level {
                        segs.push((e_left, e_bottom));
                        segs.push((e_right, e_top));
                    } else {
                        segs.push((e_left, e_top));
                        segs.push((e_bottom, e_right));
                    }
                }
                _ => {}
            }
        }
    }
    // Chain segments into polylines.
    let close_pt = |a: (f64, f64), b: (f64, f64)| -> bool { (a.0 - b.0).abs() <= 1e-12 && (a.1 - b.1).abs() <= 1e-12 };
    let mut used = vec![false; segs.len()];
    let mut paths: Vec<(Vec<f64>, Vec<f64>)> = Vec::new();
    for start in 0..segs.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut pts = vec![segs[start].0, segs[start].1];
        loop {
            let tail = *pts.last().unwrap();
            let mut extended = false;
            for (k, &(p0, p1)) in segs.iter().enumerate() {
                if used[k] {
                    continue;
                }
                if close_pt(tail, p0) {
                    used[k] = true;
                    pts.push(p1);
                    extended = true;
                    break;
                } else if close_pt(tail, p1) {
                    used[k] = true;
                    pts.push(p0);
                    extended = true;
                    break;
                }
            }
            if !extended {
                break;
            }
        }
        // Also try extending from the head
        loop {
            let head = pts[0];
            let mut extended = false;
            for (k, &(p0, p1)) in segs.iter().enumerate() {
                if used[k] {
                    continue;
                }
                if close_pt(head, p1) {
                    used[k] = true;
                    pts.insert(0, p0);
                    extended = true;
                    break;
                } else if close_pt(head, p0) {
                    used[k] = true;
                    pts.insert(0, p1);
                    extended = true;
                    break;
                }
            }
            if !extended {
                break;
            }
        }
        let xs: Vec<f64> = pts.iter().map(|p| p.0).collect();
        let ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
        paths.push((xs, ys));
    }
    paths
}

pub(crate) fn g_pretty_impl(cx: &mut Cx, lo: &mut f64, up: &mut f64, ndiv: &mut i32) -> RResult<()> {
    ge_pretty(cx, lo, up, ndiv)
}

pub(crate) fn g_axis_pars_impl(cx: &mut Cx, min: &mut f64, max: &mut f64, n: &mut i32, log: bool) -> RResult<()> {
    let swap = *min > *max;
    if swap {
        std::mem::swap(min, max);
    }
    if log {
        if *max > 308.0 {
            *max = 308.0;
            if *min > *max {
                *min = *max;
            }
        }
        if *min < -307.0 {
            *min = -307.0;
            if *max < *min {
                *max = *min;
            }
        }
        *min = 10.0f64.powf(*min);
        *max = 10.0f64.powf(*max);
        gl_pretty(cx, min, max, n)?;
    } else {
        ge_pretty(cx, min, max, n)?;
    }
    if swap {
        std::mem::swap(min, max);
    }
    Ok(())
}

pub(crate) fn create_at_vector_vals(
    cx: &mut Cx,
    ax: &[f64; 3],
    usr: Option<[f64; 2]>,
    nint: i32,
    logflag: bool,
) -> RResult<Vec<f64>> {
    if !logflag || ax[2] < 0.0 {
        if !ax[2].is_finite() || ax[2].abs() > 1_000_000.0 {
            return Err(cx.error(&format!("invalid 'axp[2]' = {} in CreateAtVector", ax[2])));
        }
        let n = (ax[2].abs() + 0.25) as usize;
        let dn = (n.max(1)) as f64;
        let rng = ax[1] - ax[0];
        let mut v = Vec::with_capacity(n + 1);
        if !rng.is_finite() {
            let r_step = ax[1] / dn - ax[0] / dn;
            if !r_step.is_finite() {
                return Err(cx.error("invalid 'axp[0]' or 'axp[1]'"));
            }
            let small = r_step.abs() / 100.0;
            for i in 0..=n {
                let a_i = ax[0] + (i as f64) * r_step;
                v.push(if a_i.abs() < small { 0.0 } else { a_i });
            }
        } else {
            let small = rng.abs() / 100.0 / dn;
            for i in 0..=n {
                let a_i = ax[0] + (i as f64 / dn) * rng;
                v.push(if a_i.abs() < small { 0.0 } else { a_i });
            }
        }
        Ok(v)
    } else {
        let (mut a0, mut a1) = (ax[0], ax[1]);
        let [mut umin, mut umax] = usr.unwrap_or([a0, a1]);
        let mut reversed = false;
        if umin > umax {
            reversed = a0 > a1;
            if reversed {
                std::mem::swap(&mut umin, &mut umax);
                std::mem::swap(&mut a0, &mut a1);
            } else {
                return Err(cx.error("protocol error CreateAtVector"));
            }
        }
        if (umin * (1.0 - 1e-12)).abs() > 0.0 {
            umin *= 1.0 - 1e-12;
        }
        if (umax * (1.0 + 1e-12)).abs() <= f64::MAX {
            umax *= 1.0 + 1e-12;
        }
        if a0 <= 0.0 {
            return Err(cx.error(&format!("CreateAtVector [log-axis()]: axp[0] = {a0} < 0!")));
        }
        let mode = (ax[2] + 0.5) as i32;
        let mut v = Vec::new();
        match mode {
            1 => {
                let i_exp = (a1.log10().floor() - a0.log10().ceil() + 0.25) as i32;
                let mut ne = i_exp / nint.max(1);
                let d0_span = umax.log10() - a0.log10();
                if ne < 1 {
                    ne = 1;
                } else {
                    while ne > 1 && (nint * ne) as f64 > d0_span {
                        ne -= 1;
                    }
                }
                let k = 1 + ne / 308;
                if k > 1 {
                    ne = k * (ne / k);
                }
                let d1 = d0_span - (nint * ne) as f64;
                let mut dn = if d1 > 5.0 { a0 * 10.0f64.powf((d1 / 2.0).floor()) } else { a0 };
                let step = 10.0f64.powf((ne as f64) / (k as f64));
                while dn < umax && dn.is_finite() && v.len() < 10000 {
                    v.push(dn);
                    for _ in 0..k {
                        dn *= step;
                    }
                }
            }
            2 => {
                let mut dn = a0;
                if 0.5 * dn >= umin {
                    v.push(0.5 * dn);
                }
                while dn <= umax && dn.is_finite() && v.len() < 10000 {
                    v.push(dn);
                    if 5.0 * dn <= umax {
                        v.push(5.0 * dn);
                    }
                    dn *= 10.0;
                }
            }
            3 => {
                let mut dn = a0;
                if 0.2 * dn >= umin {
                    v.push(0.2 * dn);
                }
                if 0.5 * dn >= umin {
                    v.push(0.5 * dn);
                }
                while dn <= umax && dn.is_finite() && v.len() < 10000 {
                    v.push(dn);
                    if 2.0 * dn <= umax {
                        v.push(2.0 * dn);
                    }
                    if 5.0 * dn <= umax {
                        v.push(5.0 * dn);
                    }
                    dn *= 10.0;
                }
            }
            _ => {
                return Err(cx.error(&format!("invalid 'axp[3]' = {} in CreateAtVector", ax[2])));
            }
        }
        if reversed {
            v.reverse();
        }
        Ok(v)
    }
}

pub(crate) fn trace_contour_level_pub(
    x: &[f64],
    y: &[f64],
    z: &[f64],
    nx: usize,
    ny: usize,
    level: f64,
) -> Vec<(Vec<f64>, Vec<f64>)> {
    trace_contour_level(x, y, z, nx, ny, level)
}

entry! {
    /// `Rf_GPretty(lo, up, ndiv)`.
    // R: graphics.c:GPretty
    [3] fn Rf_GPretty(lo: *mut c_double, up: *mut c_double, ndiv: *mut c_int) -> () => |cx, _s| {
        if lo.is_null() || up.is_null() || ndiv.is_null() {
            return Ok(());
        }
        // SAFETY: caller's output pointers.
        let (mut l, mut u, mut n) = unsafe { (*lo, *up, *ndiv) };
        g_pretty_impl(cx, &mut l, &mut u, &mut n)?;
        // SAFETY: caller's output pointers.
        unsafe {
            *lo = l;
            *up = u;
            *ndiv = n;
        }
        Ok(())
    }

    /// `Rf_GAxisPars(min, max, n, log, axis)`.
    // R: graphics.c:GAxisPars
    [5] fn Rf_GAxisPars(
        min: *mut c_double,
        max: *mut c_double,
        n: *mut c_int,
        log: c_int,
        _axis: c_int,
    ) -> () => |cx, _s| {
        if min.is_null() || max.is_null() || n.is_null() {
            return Ok(());
        }
        // SAFETY: caller's pointers.
        let (mut mn, mut mx, mut nd) = unsafe { (*min, *max, *n) };
        g_axis_pars_impl(cx, &mut mn, &mut mx, &mut nd, log != 0)?;
        // SAFETY: caller's pointers.
        unsafe {
            *min = mn;
            *max = mx;
            *n = nd;
        }
        Ok(())
    }

    /// `Rf_CreateAtVector(axp, usr, nint, logflag)`.
    // R: plot.c:CreateAtVector
    [4] fn Rf_CreateAtVector(
        axp: *mut c_double,
        usr: *const c_double,
        nint: c_int,
        logflag: c_int,
    ) -> Sexp => |cx, s| {
        if axp.is_null() {
            return Err(cx.error("invalid 'axp' in CreateAtVector"));
        }
        // SAFETY: caller provides 3-element `axp` and (if log) 2-element `usr`.
        let ax = unsafe { std::slice::from_raw_parts(axp, 3) };
        let vals: Vec<f64> = if logflag == 0 || ax[2] < 0.0 {
            let n = (ax[2].abs() + 0.25) as usize;
            let dn = (n.max(1)) as f64;
            let rng = ax[1] - ax[0];
            let mut v = Vec::with_capacity(n + 1);
            if !rng.is_finite() {
                let r_step = ax[1] / dn - ax[0] / dn;
                let small = r_step.abs() / 100.0;
                for i in 0..=n {
                    let a_i = ax[0] + (i as f64) * r_step;
                    v.push(if a_i.abs() < small { 0.0 } else { a_i });
                }
            } else {
                let small = rng.abs() / 100.0 / dn;
                for i in 0..=n {
                    let a_i = ax[0] + (i as f64 / dn) * rng;
                    v.push(if a_i.abs() < small { 0.0 } else { a_i });
                }
            }
            v
        } else {
            // Log axis ticks (R: plot.c:CreateAtVector):
            // `usr[0:1]` is already in original (non-log10) scale!
            let (mut a0, mut a1) = (ax[0], ax[1]);
            let (mut umin, mut umax) = if usr.is_null() {
                (a0, a1)
            } else {
                // SAFETY: caller provides 2-element `usr`.
                unsafe { (*usr, *usr.add(1)) }
            };
            let mut reversed = false;
            if umin > umax {
                reversed = a0 > a1;
                if reversed {
                    std::mem::swap(&mut umin, &mut umax);
                    std::mem::swap(&mut a0, &mut a1);
                }
            }
            if (umin * (1.0 - 1e-12)).abs() > 0.0 {
                umin *= 1.0 - 1e-12;
            }
            if (umax * (1.0 + 1e-12)).abs() <= f64::MAX {
                umax *= 1.0 + 1e-12;
            }
            if a0 <= 0.0 {
                return Err(cx.error(&format!("CreateAtVector [log-axis()]: axp[0] = {a0} < 0!")));
            }
            let mode = (ax[2] + 0.5) as i32;
            let mut v = Vec::new();
            match mode {
                1 => {
                    // Large range: 1 * 10^k
                    let i_exp = (a1.log10().floor() - a0.log10().ceil() + 0.25) as i32;
                    let mut ne = i_exp / nint.max(1);
                    let d0_span = umax.log10() - a0.log10();
                    if ne < 1 {
                        ne = 1;
                    } else {
                        while ne > 1 && (nint * ne) as f64 > d0_span {
                            ne -= 1;
                        }
                    }
                    let k = 1 + ne / 308;
                    if k > 1 {
                        ne = k * (ne / k);
                    }
                    let d1 = d0_span - (nint * ne) as f64;
                    let mut dn = if d1 > 5.0 { a0 * 10.0f64.powf((d1 / 2.0).floor()) } else { a0 };
                    let step = 10.0f64.powf((ne as f64) / (k as f64));
                    while dn < umax && dn.is_finite() && v.len() < 10000 {
                        v.push(dn);
                        for _ in 0..k {
                            dn *= step;
                        }
                    }
                }
                2 => {
                    // Medium range: 1, 5 * 10^k
                    let mut dn = a0;
                    if 0.5 * dn >= umin {
                        v.push(0.5 * dn);
                    }
                    while dn <= umax && dn.is_finite() && v.len() < 10000 {
                        v.push(dn);
                        if 5.0 * dn <= umax {
                            v.push(5.0 * dn);
                        }
                        dn *= 10.0;
                    }
                }
                3 => {
                    // Small range: 1, 2, 5 * 10^k
                    let mut dn = a0;
                    if 0.2 * dn >= umin {
                        v.push(0.2 * dn);
                    }
                    if 0.5 * dn >= umin {
                        v.push(0.5 * dn);
                    }
                    while dn <= umax && dn.is_finite() && v.len() < 10000 {
                        v.push(dn);
                        if 2.0 * dn <= umax {
                            v.push(2.0 * dn);
                        }
                        if 5.0 * dn <= umax {
                            v.push(5.0 * dn);
                        }
                        dn *= 10.0;
                    }
                }
                _ => {
                    v.push(a0);
                    v.push(a1);
                }
            }
            if v.is_empty() {
                v.push(a0);
                v.push(a1);
            }
            if reversed {
                v.reverse();
            }
            v
        };
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&vals)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `do_contourLines(call, op, args, env)`: `.External2(C_contourLines, x, y, z, levels)`.
    // R: plot3d.c:do_contourLines
    [4] fn do_contourLines(_call: Sexp, _op: Sexp, args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        // Extract (x, y, z, levels) from pairlist `args`.
        let mut cur = args.bind(cx);
        let mut items = Vec::with_capacity(4);
        while let Some(p) = as_cons(cur) {
            items.push(s.root(cx, p.car()));
            cur = p.cdr();
            if items.len() == 4 {
                break;
            }
        }
        if items.len() < 4 {
            return Err(cx.error("4 arguments required in contourLines"));
        }
        let x_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, items[0], robigo_heap::types::REALSXP, o))?;
        let y_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, items[1], robigo_heap::types::REALSXP, o))?;
        let z_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, items[2], robigo_heap::types::REALSXP, o))?;
        let l_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, items[3], robigo_heap::types::REALSXP, o))?;

        let x = x_r.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap_or(&[]).to_vec();
        let y = y_r.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap_or(&[]).to_vec();
        let z = z_r.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap_or(&[]).to_vec();
        let levels = l_r.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap_or(&[]).to_vec();

        let nx = x.len();
        let ny = y.len();
        if nx < 2 || ny < 2 || z.len() != nx * ny {
            return Err(cx.error("invalid 'x', 'y', or 'z' dimensions in contourLines"));
        }

        let mut all_lines: Vec<(f64, Vec<f64>, Vec<f64>)> = Vec::new();
        for &lvl in &levels {
            if !lvl.is_finite() {
                continue;
            }
            for (xs, ys) in trace_contour_level(&x, &y, &z, nx, ny, lvl) {
                all_lines.push((lvl, xs, ys));
            }
        }

        let mut entry_roots = Vec::with_capacity(all_lines.len());
        for (lvl, xs, ys) in all_lines {
            let item = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let lvl_v: Ref<'_> = cx.alloc_copy(&[lvl])?.finish().into();
                    let x_v: Ref<'_> = cx.alloc_copy(&xs)?.finish().into();
                    let y_v: Ref<'_> = cx.alloc_copy(&ys)?.finish().into();
                    let mut lst = cx.alloc_vector::<Ref<'_>>(3)?;
                    lst.set(0, lvl_v);
                    lst.set(1, x_v);
                    lst.set(2, y_v);
                    let mut nms = cx.alloc_vector::<Char<'_>>(3)?;
                    nms.set(0, cx.mk_char(b"level", Encoding::Native)?);
                    nms.set(1, cx.mk_char(b"x", Encoding::Native)?);
                    nms.set(2, cx.mk_char(b"y", Encoding::Native)?);
                    let attr = cx.cons_tagged(nms.finish().into(), cx.nil(), cx.sym(robigo_rtcore::RSym::Names))?;
                    lst.set_attrib(attr);
                    Ok(lst.finish().into())
                })
            })?;
            entry_roots.push(item);
        }

        let res = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut out = cx.alloc_vector::<Ref<'_>>(entry_roots.len())?;
                for (i, r) in entry_roots.iter().enumerate() {
                    out.set(i, r.bind(cx));
                }
                Ok(out.finish().into())
            })
        })?;
        Ok(res.bind(cx).sexp())
    }
}
