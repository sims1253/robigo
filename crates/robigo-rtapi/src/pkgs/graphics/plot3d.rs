//! 3D and 2D surface plotting (`C_contourDef`, `C_contour`, `C_filledcontour`,
//! `C_image`, `C_persp`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/plot3d.c`.

use super::engine::{
    g_check_state, g_line, g_map_win2fig, g_mode, g_polygon, g_polyline, g_rect, g_restore_pars, g_save_pars, g_scale,
    g_set_state, g_text,
};
use super::gpar::{GUnit, gpptr};
use super::helpers::{
    as_integer, as_logical, as_real, car_root, cdr_root, coerce_to_str, fixup_col, fixup_lty, fixup_lwd, fixup_vfont,
    is_na_col, list_len, mk_int_root, mk_lgl_scalar, mk_real_root, read_f64_vec, read_i32_vec, sexp_type,
};
use super::par::process_inline_pars;
use crate::graphics::abi::{GEDevDesc, LTY_DOTTED, LTY_SOLID, R_TRANWHITE, r_alpha};
use crate::graphics::axis_contour::{g_pretty_impl, grid_atom, trace_contour_level_pub};
use crate::graphics::devices::current_device_impl;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Root, Sexp};
use std::ffi::{c_char, c_int, c_uint};

const DEG2RAD: f64 = std::f64::consts::PI / 180.0;

fn matrix_dims(cx: &Cx, x: Root<'_>) -> Option<(usize, usize)> {
    let dv = robigo_rtbuiltins::attrib::dims(x.bind(cx))?;
    if dv.len() == 2 && dv[0] >= 0 && dv[1] >= 0 { Some((dv[0] as usize, dv[1] as usize)) } else { None }
}

// ---- C_contourDef -----------------------------------------------------------

/// `plot3d.c:C_contourDef(void)`.
// R: plot3d.c:C_contourDef
pub fn c_contour_def(cx: &mut Cx) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let v = unsafe { (*(*dd).dev).use_rotated_text_in_contour };
    mk_lgl_scalar(cx, (v != 0) as i32)
}

// ---- C_filledcontour --------------------------------------------------------

/// `plot3d.c:FindCutPoints`.
// R: plot3d.c:FindCutPoints
#[allow(clippy::too_many_arguments)]
fn find_cut_points(
    low: f64,
    high: f64,
    x1: f64,
    y1: f64,
    z1: f64,
    x2: f64,
    _y2: f64,
    z2: f64,
    x: &mut [f64; 8],
    y: &mut [f64; 8],
    z: &mut [f64; 8],
    npt: &mut usize,
) {
    if z1 > z2 {
        if z2 > high || z1 < low {
            return;
        }
        if z1 < high {
            x[*npt] = x1;
            y[*npt] = y1;
            z[*npt] = z1;
            *npt += 1;
        } else if z1 == f64::INFINITY {
            x[*npt] = x2;
            y[*npt] = y1;
            z[*npt] = z2;
            *npt += 1;
        } else {
            let c = (z1 - high) / (z1 - z2);
            x[*npt] = x1 + c * (x2 - x1);
            y[*npt] = y1;
            z[*npt] = z1 + c * (z2 - z1);
            *npt += 1;
        }
        if z2 == f64::NEG_INFINITY {
            x[*npt] = x1;
            y[*npt] = y1;
            z[*npt] = z1;
            *npt += 1;
        } else if z2 <= low {
            let c = (z2 - low) / (z2 - z1);
            x[*npt] = x2 - c * (x2 - x1);
            y[*npt] = y1;
            z[*npt] = z2 - c * (z2 - z1);
            *npt += 1;
        }
    } else if z1 < z2 {
        if z2 < low || z1 > high {
            return;
        }
        if z1 > low {
            x[*npt] = x1;
            y[*npt] = y1;
            z[*npt] = z1;
            *npt += 1;
        } else if z1 == f64::NEG_INFINITY {
            x[*npt] = x2;
            y[*npt] = y1;
            z[*npt] = z2;
            *npt += 1;
        } else {
            let c = (z1 - low) / (z1 - z2);
            x[*npt] = x1 + c * (x2 - x1);
            y[*npt] = y1;
            z[*npt] = z1 + c * (z2 - z1);
            *npt += 1;
        }
        if z2 < high {
            // Don't repeat corner vertices
        } else if z2 == f64::INFINITY {
            x[*npt] = x1;
            y[*npt] = y1;
            z[*npt] = z1;
            *npt += 1;
        } else {
            let c = (z2 - high) / (z2 - z1);
            x[*npt] = x2 - c * (x2 - x1);
            y[*npt] = y1;
            z[*npt] = z2 - c * (z2 - z1);
            *npt += 1;
        }
    } else if low <= z1 && z1 <= high {
        x[*npt] = x1;
        y[*npt] = y1;
        z[*npt] = z1;
        *npt += 1;
    }
}

/// `plot3d.c:FindPolygonVertices`.
// R: plot3d.c:FindPolygonVertices
#[allow(clippy::too_many_arguments)]
fn find_polygon_vertices(
    low: f64,
    high: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
    z11: f64,
    z21: f64,
    z12: f64,
    z22: f64,
    x: &mut [f64; 8],
    y: &mut [f64; 8],
    z: &mut [f64; 8],
) -> usize {
    let mut npt = 0usize;
    find_cut_points(low, high, x1, y1, z11, x2, y1, z21, x, y, z, &mut npt);
    find_cut_points(low, high, y1, x2, z21, y2, x2, z22, y, x, z, &mut npt);
    find_cut_points(low, high, x2, y2, z22, x1, y2, z12, x, y, z, &mut npt);
    find_cut_points(low, high, y2, x1, z12, y1, x1, z11, y, x, z, &mut npt);
    npt
}

/// `plot3d.c:C_filledcontour(args)`.
// R: plot3d.c:C_filledcontour
pub fn c_filledcontour(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        let nx = x.len();
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        let ny = y.len();
        a = cdr_root(cx, s, a);
        if nx < 2 || ny < 2 {
            return Err(cx.error("insufficient 'x' or 'y' values"));
        }
        let sz = car_root(cx, s, a);
        let dims = matrix_dims(cx, sz);
        if dims != Some((nx, ny)) {
            return Err(cx.error("dimension mismatch"));
        }
        let z = read_f64_vec(cx, sz)?;
        a = cdr_root(cx, s, a);

        let levels = read_f64_vec(cx, car_root(cx, s, a))?;
        let nc = levels.len();
        if nc < 1 {
            return Err(cx.error("no contour values"));
        }
        a = cdr_root(cx, s, a);
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        let ncol = col.len();

        // Check grid coordinates: finite and strictly ascending
        if !x[0].is_finite() || !y[0].is_finite() {
            return Err(cx.error("invalid x / y values or limits"));
        }
        for i in 1..nx {
            if !x[i].is_finite() || x[i] <= x[i - 1] {
                return Err(cx.error("invalid x / y values or limits"));
            }
        }
        for j in 1..ny {
            if !y[j].is_finite() || y[j] <= y[j - 1] {
                return Err(cx.error("invalid x / y values or limits"));
            }
        }
        // Check contour levels: finite and strictly increasing
        if !levels[0].is_finite() {
            return Err(cx.error("invalid contour levels: must be strictly increasing"));
        }
        for k in 1..nc {
            if !levels[k].is_finite() || levels[k] <= levels[k - 1] {
                return Err(cx.error("invalid contour levels: must be strictly increasing"));
            }
        }

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (colsave, xpdsave) = unsafe {
            let gp = gpptr(cx, dd)?;
            let prev = ((*gp).col, (*gp).xpd);
            (*gp).xpd = 0;
            prev
        };

        g_mode(cx, 1, dd)?;
        let mut px = [0.0f64; 8];
        let mut py = [0.0f64; 8];
        let mut pz = [0.0f64; 8];
        for i in 1..nx {
            for j in 1..ny {
                for k in 1..nc {
                    let npt = find_polygon_vertices(
                        levels[k - 1],
                        levels[k],
                        x[i - 1],
                        x[i],
                        y[j - 1],
                        y[j],
                        z[i - 1 + (j - 1) * nx],
                        z[i + (j - 1) * nx],
                        z[i - 1 + j * nx],
                        z[i + j * nx],
                        &mut px,
                        &mut py,
                        &mut pz,
                    );
                    if npt > 2 {
                        g_polygon(cx, &px[..npt], &py[..npt], GUnit::User, col[(k - 1) % ncol], R_TRANWHITE, dd)?;
                    }
                }
            }
        }
        g_mode(cx, 0, dd)?;
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        unsafe {
            let gp = gpptr(cx, dd)?;
            (*gp).col = colsave;
            (*gp).xpd = xpdsave;
        }
        Ok(cx.nil().sexp())
    })
}

// ---- C_image ----------------------------------------------------------------

/// `plot3d.c:C_image(args)`.
// R: plot3d.c:C_image
pub fn c_image(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        let nx = x.len();
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        let ny = y.len();
        a = cdr_root(cx, s, a);
        let z = read_i32_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        let nc = col.len() as i32;

        if nx <= 1 || ny <= 1 {
            return Err(cx.error("invalid 'x' or 'y' values"));
        }
        for i in 1..nx {
            if !x[i - 1].is_finite() || !x[i].is_finite() || x[i] < x[i - 1] {
                return Err(cx.error("increasing 'x' and 'y' values expected"));
            }
        }
        for j in 1..ny {
            if !y[j - 1].is_finite() || !y[j].is_finite() || y[j] < y[j - 1] {
                return Err(cx.error("increasing 'x' and 'y' values expected"));
            }
        }

        g_save_pars(cx, dd)?;
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        unsafe { (*gpptr(cx, dd)?).xpd = 0 };
        g_mode(cx, 1, dd)?;

        let nx1 = nx - 1;
        let ny1 = ny - 1;
        for i in 0..nx1 {
            for j in 0..ny1 {
                let idx = i + j * nx1;
                if idx >= z.len() {
                    continue;
                }
                let zi = z[idx];
                if zi != robigo_heap::NA_INTEGER && zi >= 0 && zi < nc {
                    g_rect(cx, x[i], y[j], x[i + 1], y[j + 1], GUnit::User, col[zi as usize], R_TRANWHITE, dd)?;
                }
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_contour --------------------------------------------------------------

/// `plot3d.c:C_contour(args)`.
// R: plot3d.c:C_contour
pub fn c_contour(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 12 {
            return Err(cx.error("too few arguments"));
        }
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        let nx = x.len();
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        let ny = y.len();
        a = cdr_root(cx, s, a);
        let z = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let levels = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let labels = coerce_to_str(cx, s, car_root(cx, s, a))?;
        let nlab = labels.bind(cx).len().unwrap_or(0);
        a = cdr_root(cx, s, a);
        let labcex = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let draw_labels = as_logical(cx, car_root(cx, s, a).bind(cx)) != 0;
        a = cdr_root(cx, s, a);
        let _method = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let vfont = fixup_vfont(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let rawcol = car_root(cx, s, a);
        let col = fixup_col(cx, rawcol, R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_lty, gp_lwd) = unsafe { ((*gpptr(cx, dd)?).lty, (*gpptr(cx, dd)?).lwd) };
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        if nx < 2 || ny < 2 {
            return Err(cx.error("insufficient 'x' or 'y' values"));
        }
        if z.len() != nx.saturating_mul(ny) {
            return Err(cx.error("x, y, z are not conformable"));
        }

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        if let Some((tf, fi)) = vfont {
            let mut fam = [0 as c_char; 201];
            for (i, &b) in b"Hershey ".iter().enumerate() {
                fam[i] = b as c_char;
            }
            fam[7] = tf as c_char;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*gpptr(cx, dd)?).family = fam;
                (*gpptr(cx, dd)?).font = fi;
            }
        }

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let colsave = unsafe { (*gpptr(cx, dd)?).col };
        g_mode(cx, 1, dd)?;

        let atom = grid_atom(&z);
        for (k, &lvl) in levels.iter().enumerate() {
            if !lvl.is_finite() {
                continue;
            }
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = if is_na_col(cx, rawcol, k, col.len()) { colsave } else { col[k % col.len()] };
                gp.lty = lty[k % lty.len()];
                gp.lwd = lwd[k % lwd.len()];
                if labcex.is_finite() && labcex > 0.0 {
                    gp.cex = labcex * gp.cexbase;
                }
            }
            let paths = trace_contour_level_pub(&x, &y, &z, nx, ny, lvl, atom);
            let lab_str: Option<String> = if draw_labels && nlab > 0 {
                labels.bind(cx).as_vector::<Char<'_>>().and_then(|sv| {
                    let ch = sv.get(k % nlab);
                    (ch != cx.na_string()).then(|| String::from_utf8_lossy(ch.bytes()).into_owned())
                })
            } else {
                None
            };
            for (px, py) in &paths {
                if px.len() >= 2 {
                    g_polyline(cx, px, py, GUnit::User, dd)?;
                    if let Some(ref ls) = lab_str {
                        let mid = px.len() / 2;
                        let (mx, my) = (px[mid], py[mid]);
                        let _ = g_text(cx, mx, my, GUnit::User, ls, 0, 0.5, 0.5, 0.0, dd);
                    }
                }
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_persp ----------------------------------------------------------------

type Matrix4 = [[f64; 4]; 4];
type Vec4 = [f64; 4];

struct PerspState {
    vt: Matrix4,
    light: Vec4,
    shade: f64,
    do_lighting: bool,
}

impl PerspState {
    fn new() -> Self {
        Self {
            vt: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
            light: [0.0, 0.0, 1.0, 1.0],
            shade: 1.0,
            do_lighting: false,
        }
    }

    fn mult(&mut self, b: &Matrix4) {
        let mut c = [[0.0; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                let mut s = 0.0;
                for k in 0..4 {
                    s += self.vt[i][k] * b[k][j];
                }
                c[i][j] = s;
            }
        }
        self.vt = c;
    }

    fn translate(&mut self, x: f64, y: f64, z: f64) {
        let mut m = [[0.0; 4]; 4];
        for i in 0..4 {
            m[i][i] = 1.0;
        }
        m[3][0] = x;
        m[3][1] = y;
        m[3][2] = z;
        self.mult(&m);
    }

    fn scale(&mut self, x: f64, y: f64, z: f64) {
        let mut m = [[0.0; 4]; 4];
        m[0][0] = x;
        m[1][1] = y;
        m[2][2] = z;
        m[3][3] = 1.0;
        self.mult(&m);
    }

    fn x_rotate(&mut self, angle: f64) {
        let rad = angle * DEG2RAD;
        let c = rad.cos();
        let s = rad.sin();
        let m = [[1.0, 0.0, 0.0, 0.0], [0.0, c, s, 0.0], [0.0, -s, c, 0.0], [0.0, 0.0, 0.0, 1.0]];
        self.mult(&m);
    }

    fn y_rotate(&mut self, angle: f64) {
        let rad = angle * DEG2RAD;
        let c = rad.cos();
        let s = rad.sin();
        let m = [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]];
        self.mult(&m);
    }

    fn perspective(&mut self, d: f64) {
        let m = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, -1.0 / d], [0.0, 0.0, 0.0, 1.0]];
        self.mult(&m);
    }

    fn trans_vec(&self, u: Vec4) -> Vec4 {
        let mut v = [0.0; 4];
        for i in 0..4 {
            let mut s = 0.0;
            for j in 0..4 {
                s += u[j] * self.vt[j][i];
            }
            v[i] = s;
        }
        v
    }

    fn set_up_light(&mut self, ltheta: f64, lphi: f64) {
        let u = [0.0, -1.0, 0.0, 1.0];
        let mut st = PerspState::new();
        st.x_rotate(-90.0);
        st.y_rotate(-ltheta);
        st.x_rotate(lphi);
        self.light = st.trans_vec(u);
    }

    fn shade_color(&self, col: c_uint, normal: [f64; 3]) -> c_uint {
        if !self.do_lighting {
            return col;
        }
        let len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
        let mut f = if len > 0.0 {
            let dot = (normal[0] * self.light[0] + normal[1] * self.light[1] + normal[2] * self.light[2]) / len;
            0.5 * (1.0 + dot)
        } else {
            0.5
        };
        f = f.clamp(0.0, 1.0).powf(self.shade);
        let r = ((col & 0xff) as f64 * f).round().clamp(0.0, 255.0) as u32;
        let g = (((col >> 8) & 0xff) as f64 * f).round().clamp(0.0, 255.0) as u32;
        let b = (((col >> 16) & 0xff) as f64 * f).round().clamp(0.0, 255.0) as u32;
        let a = (col >> 24) & 0xff;
        r | (g << 8) | (b << 16) | (a << 24)
    }
}

fn limit_check(lim: &[f64]) -> Option<(f64, f64)> {
    if lim.len() < 2 || !lim[0].is_finite() || !lim[1].is_finite() || lim[0] >= lim[1] {
        return None;
    }
    let c = 0.5 * (lim[1] + lim[0]);
    let s = 0.5 * (lim[1] - lim[0]);
    Some((c, s))
}

const VERTEX: [[usize; 3]; 8] =
    [[0, 0, 0], [0, 0, 1], [0, 1, 0], [0, 1, 1], [1, 0, 0], [1, 0, 1], [1, 1, 0], [1, 1, 1]];

const FACE: [[usize; 4]; 6] = [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];

const EDGE: [[usize; 2]; 12] =
    [[0, 1], [1, 3], [3, 2], [2, 0], [4, 5], [5, 7], [7, 6], [6, 4], [0, 4], [1, 5], [2, 6], [3, 7]];

fn persp_box(
    cx: &mut Cx,
    st: &PerspState,
    front: bool,
    xlim: &[f64],
    ylim: &[f64],
    zlim: &[f64],
    edge_done: &mut [bool; 12],
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let mut u = [[0.0; 2]; 8];
    for i in 0..8 {
        let p = st.trans_vec([xlim[VERTEX[i][0]], ylim[VERTEX[i][1]], zlim[VERTEX[i][2]], 1.0]);
        u[i] = [p[0] / p[3], p[1] / p[3]];
    }
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let lty_save = unsafe { (*gpptr(cx, dd)?).lty };
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    unsafe { (*gpptr(cx, dd)?).lty = if front { LTY_DOTTED } else { LTY_SOLID } };
    for f in &FACE {
        let (x0, y0) = (u[f[0]][0], u[f[0]][1]);
        let (x1, y1) = (u[f[1]][0], u[f[1]][1]);
        let (x2, y2) = (u[f[2]][0], u[f[2]][1]);
        let d = (x1 - x0) * (y2 - y1) - (y1 - y0) * (x2 - x1);
        let is_front = d > 0.0;
        if is_front == front {
            for e_idx in 0..4 {
                let a = f[e_idx];
                let b = f[(e_idx + 1) % 4];
                if let Some(ei) = EDGE.iter().position(|&[p, q]| (p == a && q == b) || (p == b && q == a))
                    && !edge_done[ei]
                {
                    g_line(cx, u[a][0], u[a][1], u[b][0], u[b][1], GUnit::User, dd)?;
                    edge_done[ei] = true;
                }
            }
        }
    }
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    unsafe { (*gpptr(cx, dd)?).lty = lty_save };
    Ok(())
}

/// `plot3d.c:C_persp(args)`.
// R: plot3d.c:C_persp
pub fn c_persp(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 24 {
            return Err(cx.error("too few parameters"));
        }
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        if x.len() < 2 {
            return Err(cx.error("invalid 'x' argument"));
        }
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        if y.len() < 2 {
            return Err(cx.error("invalid 'y' argument"));
        }
        a = cdr_root(cx, s, a);
        let z_r = car_root(cx, s, a);
        let z_dims = matrix_dims(cx, z_r);
        if z_dims != Some((x.len(), y.len())) {
            return Err(cx.error("invalid 'z' argument"));
        }
        let z = read_f64_vec(cx, z_r)?;
        a = cdr_root(cx, s, a);

        let xlim = read_f64_vec(cx, car_root(cx, s, a))?;
        if xlim.len() != 2 {
            return Err(cx.error("invalid 'xlim' argument"));
        }
        a = cdr_root(cx, s, a);
        let ylim = read_f64_vec(cx, car_root(cx, s, a))?;
        if ylim.len() != 2 {
            return Err(cx.error("invalid 'ylim' argument"));
        }
        a = cdr_root(cx, s, a);
        let zlim = read_f64_vec(cx, car_root(cx, s, a))?;
        if zlim.len() != 2 {
            return Err(cx.error("invalid 'zlim' argument"));
        }
        a = cdr_root(cx, s, a);

        let Some((xc, mut xs)) = limit_check(&xlim) else {
            return Err(cx.error("invalid 'x' limits"));
        };
        let Some((yc, mut ys)) = limit_check(&ylim) else {
            return Err(cx.error("invalid 'y' limits"));
        };
        let Some((zc, mut zs)) = limit_check(&zlim) else {
            return Err(cx.error("invalid 'z' limits"));
        };

        let theta = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let phi = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let r = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let d = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let scale_lgl = as_logical(cx, car_root(cx, s, a).bind(cx));
        let scale = scale_lgl == 1;
        a = cdr_root(cx, s, a);
        let expand = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let col_r = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let border_r = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let ltheta = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let lphi = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let mut shade = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let dobox = as_logical(cx, car_root(cx, s, a).bind(cx)) == 1;
        a = cdr_root(cx, s, a);
        let doaxes = as_logical(cx, car_root(cx, s, a).bind(cx)) == 1;
        a = cdr_root(cx, s, a);
        let n_ticks = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let tick_type = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let xlab = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let ylab = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let zlab = car_root(cx, s, a);
        a = cdr_root(cx, s, a);

        if sexp_type(xlab.bind(cx)) != STRSXP || xlab.bind(cx).len().unwrap_or(0) < 1 {
            return Err(cx.error("'xlab' must be a character vector of length 1"));
        }
        if sexp_type(ylab.bind(cx)) != STRSXP || ylab.bind(cx).len().unwrap_or(0) < 1 {
            return Err(cx.error("'ylab' must be a character vector of length 1"));
        }
        if sexp_type(zlab.bind(cx)) != STRSXP || zlab.bind(cx).len().unwrap_or(0) < 1 {
            return Err(cx.error("'zlab' must be a character vector of length 1"));
        }

        if shade.is_finite() && shade <= 0.0 {
            shade = 1.0;
        }
        let mut do_lighting = ltheta.is_finite() && lphi.is_finite() && shade.is_finite();

        if !scale {
            let s_max = xs.max(ys).max(zs);
            xs = s_max;
            ys = s_max;
            zs = s_max;
        }

        if !theta.is_finite() || !phi.is_finite() || !r.is_finite() || !d.is_finite() || d < 0.0 || r < 0.0 {
            return Err(cx.error("invalid viewing parameters"));
        }
        if !expand.is_finite() || expand < 0.0 {
            return Err(cx.error("invalid 'expand' value"));
        }
        if n_ticks == robigo_heap::NA_INTEGER || n_ticks < 0 {
            return Err(cx.error("invalid 'nticks' value"));
        }
        if tick_type == robigo_heap::NA_INTEGER || !(1..=2).contains(&tick_type) {
            return Err(cx.error("invalid 'ticktype' value"));
        }

        let dd = current_device_impl(cx)?;
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_bg, gp_fg) = unsafe { ((*gpptr(cx, dd)?).bg, (*gpptr(cx, dd)?).fg) };
        let col = fixup_col(cx, col_r, gp_bg)?;
        if col.is_empty() {
            return Err(cx.error("invalid 'col' specification"));
        }
        if r_alpha(col[0] as c_int) != 255 {
            do_lighting = false;
        }
        let border = fixup_col(cx, border_r, gp_fg)?;
        if border.is_empty() {
            return Err(cx.error("invalid 'border' specification"));
        }

        g_set_state(cx, 1, dd)?;
        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;
        if border.len() > 1 {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).fg = border[0] };
        }
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            gp.xlog = 0;
            gp.ylog = 0;
        }

        let mut st = PerspState::new();
        st.shade = shade;
        st.do_lighting = do_lighting;
        if do_lighting {
            st.set_up_light(ltheta, lphi);
        }

        st.translate(-xc, -yc, -zc);
        st.scale(1.0 / xs, 1.0 / ys, expand / zs);
        st.x_rotate(-90.0);
        st.y_rotate(-theta);
        st.x_rotate(phi);
        st.translate(0.0, 0.0, -r - d);
        st.perspective(d);

        // PerspWindow: project 8 corners of bounding box
        let mut xmin = f64::MAX;
        let mut xmax = -f64::MAX;
        let mut ymin = f64::MAX;
        let mut ymax = -f64::MAX;
        for &v in &VERTEX {
            let p = st.trans_vec([xlim[v[0]], ylim[v[1]], zlim[v[2]], 1.0]);
            let px = p[0] / p[3];
            let py = p[1] / p[3];
            if px < xmin {
                xmin = px;
            }
            if px > xmax {
                xmax = px;
            }
            if py < ymin {
                ymin = py;
            }
            if py > ymax {
                ymax = py;
            }
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let pin = unsafe { (*gpptr(cx, dd)?).pin };
        let xscale = pin[0] / (xmax - xmin);
        let yscale = pin[1] / (ymax - ymin);
        let sc = xscale.min(yscale);
        let xadd = 0.5 * (pin[0] / sc - (xmax - xmin));
        let yadd = 0.5 * (pin[1] / sc - (ymax - ymin));
        g_scale(cx, xmin - xadd, xmax + xadd, 1, dd)?;
        g_scale(cx, ymin - yadd, ymax + yadd, 2, dd)?;
        g_map_win2fig(cx, dd)?;

        // DepthOrder: sort facets back-to-front
        let nx = x.len();
        let ny = y.len();
        let nx1 = nx - 1;
        let ny1 = ny - 1;
        let n_facets = nx1 * ny1;
        let mut order: Vec<(f64, usize)> = Vec::with_capacity(n_facets);
        for k in 0..n_facets {
            let i = k % nx1;
            let j = k / nx1;
            let z00 = z[i + j * nx];
            let z10 = z[(i + 1) + j * nx];
            let z11 = z[(i + 1) + (j + 1) * nx];
            let z01 = z[i + (j + 1) * nx];
            let dval = if z00.is_finite() && z10.is_finite() && z11.is_finite() && z01.is_finite() {
                let p = st.trans_vec([
                    0.5 * (x[i] + x[i + 1]),
                    0.5 * (y[j] + y[j + 1]),
                    0.25 * (z00 + z10 + z11 + z01),
                    1.0,
                ]);
                p[2] / p[3]
            } else {
                f64::NAN
            };
            order.push((dval, k));
        }
        order.sort_by(|a, b| match (a.0.is_finite(), b.0.is_finite()) {
            (true, true) => a.0.total_cmp(&b.0),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => std::cmp::Ordering::Equal,
        });

        let mut edge_done = [false; 12];
        g_mode(cx, 1, dd)?;

        if dobox {
            persp_box(cx, &st, false, &xlim, &ylim, &zlim, &mut edge_done, dd)?;
            if doaxes {
                // Draw axis labels on front-bottom edges
                let draw_lab = |cx: &mut Cx, p0: Vec4, p1: Vec4, label: Root<'_>| -> RResult<()> {
                    let s_opt = label.bind(cx).as_vector::<Char<'_>>().and_then(|sv| {
                        let ch = sv.get(0);
                        (ch != cx.na_string()).then(|| String::from_utf8_lossy(ch.bytes()).into_owned())
                    });
                    if let Some(ls) = s_opt
                        && !ls.is_empty()
                    {
                        let q0 = st.trans_vec(p0);
                        let q1 = st.trans_vec(p1);
                        let mx = 0.5 * (q0[0] / q0[3] + q1[0] / q1[3]);
                        let my = 0.5 * (q0[1] / q0[3] + q1[1] / q1[3]);
                        g_text(cx, mx, my, GUnit::User, &ls, 0, 0.5, 0.5, 0.0, dd)?;
                    }
                    Ok(())
                };
                let _ = (n_ticks, tick_type);
                draw_lab(cx, [xlim[0], ylim[0], zlim[0], 1.0], [xlim[1], ylim[0], zlim[0], 1.0], xlab)?;
                draw_lab(cx, [xlim[1], ylim[0], zlim[0], 1.0], [xlim[1], ylim[1], zlim[0], 1.0], ylab)?;
                draw_lab(cx, [xlim[0], ylim[0], zlim[0], 1.0], [xlim[0], ylim[0], zlim[1], 1.0], zlab)?;
                let mut dummy_lo = xlim[0];
                let mut dummy_hi = xlim[1];
                let mut dummy_n = n_ticks.max(1);
                let _ = g_pretty_impl(cx, &mut dummy_lo, &mut dummy_hi, &mut dummy_n);
            }
        }

        // DrawFacets
        let xscale_f = 1.0 / xs;
        let yscale_f = 1.0 / ys;
        let zscale_f = expand / zs;
        for &(dval, k) in &order {
            if !dval.is_finite() {
                continue;
            }
            let i = k % nx1;
            let j = k / nx1;
            let z00 = z[i + j * nx];
            let z10 = z[(i + 1) + j * nx];
            let z11 = z[(i + 1) + (j + 1) * nx];
            let z01 = z[i + (j + 1) * nx];
            let p0 = st.trans_vec([x[i], y[j], z00, 1.0]);
            let p1 = st.trans_vec([x[i + 1], y[j], z10, 1.0]);
            let p2 = st.trans_vec([x[i + 1], y[j + 1], z11, 1.0]);
            let p3 = st.trans_vec([x[i], y[j + 1], z01, 1.0]);
            let px = [p0[0] / p0[3], p1[0] / p1[3], p2[0] / p2[3], p3[0] / p3[3]];
            let py = [p0[1] / p0[3], p1[1] / p1[3], p2[1] / p2[3], p3[1] / p3[3]];
            let base_col = col[k % col.len()];
            let fill = if st.do_lighting {
                let dx1 = (x[i + 1] - x[i]) * xscale_f;
                let dy1 = (y[j + 1] - y[j]) * yscale_f;
                let dz1 = (z11 - z00) * zscale_f;
                let dx2 = (x[i] - x[i + 1]) * xscale_f;
                let dy2 = (y[j + 1] - y[j]) * yscale_f;
                let dz2 = (z01 - z10) * zscale_f;
                let nx_v = dy1 * dz2 - dz1 * dy2;
                let ny_v = dz1 * dx2 - dx1 * dz2;
                let nz_v = dx1 * dy2 - dy1 * dx2;
                st.shade_color(base_col, [nx_v, ny_v, nz_v])
            } else {
                base_col
            };
            g_polygon(cx, &px, &py, GUnit::User, fill, border[0], dd)?;
        }

        if dobox {
            persp_box(cx, &st, true, &xlim, &ylim, &zlim, &mut edge_done, dd)?;
        }

        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;

        // Return 4x4 VT matrix (column-major: VT[i][j] at index i + j * 4)
        let mut flat = [0.0f64; 16];
        for i in 0..4 {
            for j in 0..4 {
                flat[i + j * 4] = st.vt[i][j];
            }
        }
        let mat = mk_real_root(cx, s, &flat)?;
        let dim = mk_int_root(cx, s, &[4, 4])?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, mat, b"dim", dim)?;
        Ok(mat.bind(cx).sexp())
    })
}
