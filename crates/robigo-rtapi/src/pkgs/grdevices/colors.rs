//! Color conversions, named colors, and per-isolate palette management
//! (`rgb`, `hsv`, `hcl`, `gray`, `col2rgb`, `RGB2hsv`, `colors`, `palette`,
//! `palette2`, `initPalette`, and `Rg_set_col_ptrs` callbacks).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/colors.c`.

use super::color_db::COLOR_DATABASE;
use super::run_native;
use super::state::{DEFAULT_PALETTE, MAX_PALETTE_SIZE, state};
use crate::graphics::abi::R_TRANWHITE;
use robigo_heap::{NA_INTEGER, NA_LOGICAL, NA_REAL};
use robigo_rtcore::types::{INTSXP, LGLSXP, NILSXP, REALSXP, STRSXP};
use robigo_rtcore::{Char, Cx, Encoding, RResult, RSym, Ref, Sexp};
use std::ffi::{CStr, c_char, c_int, c_uint};

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
const WHITE_Y: f64 = 100.000;
const WHITE_U: f64 = 0.197_839_8;
const WHITE_V: f64 = 0.468_336_3;
const GAMMA: f64 = 2.4;
const DEG2RAD: f64 = std::f64::consts::PI / 180.0;

#[inline]
const fn r_rgb(r: u32, g: u32, b: u32) -> u32 {
    (r & 0xff) | ((g & 0xff) << 8) | ((b & 0xff) << 16) | 0xff00_0000
}

#[inline]
const fn r_rgba(r: u32, g: u32, b: u32, a: u32) -> u32 {
    (r & 0xff) | ((g & 0xff) << 8) | ((b & 0xff) << 16) | ((a & 0xff) << 24)
}

#[inline]
const fn r_red(col: u32) -> i32 {
    (col & 0xff) as i32
}

#[inline]
const fn r_green(col: u32) -> i32 {
    ((col >> 8) & 0xff) as i32
}

#[inline]
const fn r_blue(col: u32) -> i32 {
    ((col >> 16) & 0xff) as i32
}

#[inline]
const fn r_alpha(col: u32) -> i32 {
    ((col >> 24) & 0xff) as i32
}

#[inline]
const fn r_opaque(col: u32) -> bool {
    ((col >> 24) & 0xff) == 0xff
}

#[inline]
const fn r_transparent(col: u32) -> bool {
    ((col >> 24) & 0xff) == 0
}

fn format_rgb(r: u32, g: u32, b: u32) -> [u8; 7] {
    [
        b'#',
        HEX_DIGITS[((r >> 4) & 15) as usize],
        HEX_DIGITS[(r & 15) as usize],
        HEX_DIGITS[((g >> 4) & 15) as usize],
        HEX_DIGITS[(g & 15) as usize],
        HEX_DIGITS[((b >> 4) & 15) as usize],
        HEX_DIGITS[(b & 15) as usize],
    ]
}

fn format_rgba(r: u32, g: u32, b: u32, a: u32) -> [u8; 9] {
    [
        b'#',
        HEX_DIGITS[((r >> 4) & 15) as usize],
        HEX_DIGITS[(r & 15) as usize],
        HEX_DIGITS[((g >> 4) & 15) as usize],
        HEX_DIGITS[(g & 15) as usize],
        HEX_DIGITS[((b >> 4) & 15) as usize],
        HEX_DIGITS[(b & 15) as usize],
        HEX_DIGITS[((a >> 4) & 15) as usize],
        HEX_DIGITS[(a & 15) as usize],
    ]
}

/// Format a C `%g`-compatible float for error messages.
fn fmt_g(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_owned();
    }
    if x.is_infinite() {
        return if x.is_sign_negative() { "-inf".to_owned() } else { "inf".to_owned() };
    }
    // Use libc snprintf("%g") for exact GNU R parity on error messages
    let mut buf = [0u8; 64];
    // SAFETY: valid format string and buffer.
    let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), c"%g".as_ptr(), x) };
    if n > 0 && (n as usize) < buf.len() {
        String::from_utf8_lossy(&buf[..n as usize]).into_owned()
    } else {
        format!("{x}")
    }
}

fn is_na_real(x: f64) -> bool {
    x.to_bits() == NA_REAL.to_bits()
}

fn scale_color(cx: &mut Cx, x: f64) -> RResult<u32> {
    if is_na_real(x) {
        return Err(cx.error("color intensity NA, not in [0,1]"));
    }
    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
        return Err(cx.error(&format!("color intensity {}, not in [0,1]", fmt_g(x))));
    }
    Ok((255.0 * x + 0.5) as u32)
}

fn check_color(cx: &mut Cx, x: i32) -> RResult<u32> {
    if x == NA_INTEGER {
        return Err(cx.error("color intensity NA, not in 0:255"));
    }
    if !(0..=255).contains(&x) {
        return Err(cx.error(&format!("color intensity {x}, not in 0:255")));
    }
    Ok(x as u32)
}

fn scale_alpha(cx: &mut Cx, x: f64) -> RResult<u32> {
    if is_na_real(x) {
        return Err(cx.error("alpha level NA, not in [0,1]"));
    }
    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
        return Err(cx.error(&format!("alpha level {}, not in [0,1]", fmt_g(x))));
    }
    Ok((255.0 * x + 0.5) as u32)
}

fn check_alpha(cx: &mut Cx, x: i32) -> RResult<u32> {
    if x == NA_INTEGER {
        return Err(cx.error("alpha level NA, not in 0:255"));
    }
    if !(0..=255).contains(&x) {
        return Err(cx.error(&format!("alpha level {x}, not in 0:255")));
    }
    Ok(x as u32)
}

// R: colors.c:hsv2rgb
fn hsv2rgb(cx: &mut Cx, h: f64, s: f64, v: f64) -> RResult<(f64, f64, f64)> {
    if !h.is_finite() || !s.is_finite() || !v.is_finite() {
        return Err(cx.error("inputs must be finite"));
    }
    let h6 = h * 6.0;
    let t_int = h6.trunc();
    let f = h6 - t_int;
    let i = (t_int as i32) % 6;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i {
        0 => Ok((v, t, p)),
        1 => Ok((q, v, p)),
        2 => Ok((p, v, t)),
        3 => Ok((p, q, v)),
        4 => Ok((t, p, v)),
        5 => Ok((v, p, q)),
        _ => Err(cx.error("bad hsv to rgb color conversion")),
    }
}

// R: colors.c:rgb2hsv
fn rgb2hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let mut min = r;
    let mut max = r;
    let mut r_max = true;
    let mut b_max = false;
    if min > g {
        if b < g {
            min = b;
        } else {
            min = g;
            if b > r {
                max = b;
                b_max = true;
                r_max = false;
            }
        }
    } else if b > g {
        max = b;
        b_max = true;
        r_max = false;
    } else {
        max = g;
        r_max = false;
        if b < r {
            min = b;
        }
    }
    let v = max;
    let delta = max - min;
    if max == 0.0 || delta == 0.0 {
        return (0.0, 0.0, v);
    }
    let s = delta / max;
    let mut h = if r_max {
        (g - b) / delta
    } else if b_max {
        4.0 + (r - g) / delta
    } else {
        2.0 + (b - r) / delta
    };
    h /= 6.0;
    if h < 0.0 {
        h += 1.0;
    }
    (h, s, v)
}

fn gtrans(u: f64) -> f64 {
    if u > 0.003_04 { 1.055 * u.powf(1.0 / GAMMA) - 0.055 } else { 12.92 * u }
}

fn fixup_color(r: &mut i32, g: &mut i32, b: &mut i32) -> bool {
    let mut fix = false;
    if *r < 0 {
        *r = 0;
        fix = true;
    } else if *r > 255 {
        *r = 255;
        fix = true;
    }
    if *g < 0 {
        *g = 0;
        fix = true;
    } else if *g > 255 {
        *g = 255;
        fix = true;
    }
    if *b < 0 {
        *b = 0;
        fix = true;
    } else if *b > 255 {
        *b = 255;
        fix = true;
    }
    fix
}

// R: colors.c:hcl2rgb
fn hcl2rgb(h: f64, c: f64, l: f64) -> (f64, f64, f64) {
    if l <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let h_rad = DEG2RAD * h;
    let u_cap = c * h_rad.cos();
    let v_cap = c * h_rad.sin();
    let (x, y, z) = if l <= 0.0 && u_cap == 0.0 && v_cap == 0.0 {
        (0.0, 0.0, 0.0)
    } else {
        let y = WHITE_Y * if l > 7.999_592 { ((l + 16.0) / 116.0).powi(3) } else { l / 903.3 };
        let u = u_cap / (13.0 * l) + WHITE_U;
        let v = v_cap / (13.0 * l) + WHITE_V;
        let x = 9.0 * y * u / (4.0 * v);
        let z = -x / 3.0 - 5.0 * y + 3.0 * y / v;
        (x, y, z)
    };
    (
        gtrans((3.240_479 * x - 1.537_150 * y - 0.498_535 * z) / WHITE_Y),
        gtrans((-0.969_256 * x + 1.875_992 * y + 0.041_556 * z) / WHITE_Y),
        gtrans((0.055_648 * x - 0.204_043 * y + 1.057_311 * z) / WHITE_Y),
    )
}

/// String comparison ignoring ASCII case and squeezing out ASCII spaces.
// R: colors.c:StrMatch
fn str_match(s: &[u8], t: &[u8]) -> bool {
    let mut si = 0;
    let mut ti = 0;
    loop {
        while si < s.len() && s[si] == b' ' {
            si += 1;
        }
        while ti < t.len() && t[ti] == b' ' {
            ti += 1;
        }
        if si == s.len() && ti == t.len() {
            return true;
        }
        if si == s.len() || ti == t.len() {
            return false;
        }
        if !s[si].eq_ignore_ascii_case(&t[ti]) {
            return false;
        }
        si += 1;
        ti += 1;
    }
}

fn hex_digit(cx: &mut Cx, b: u8) -> RResult<u32> {
    match b {
        b'0'..=b'9' => Ok((b - b'0') as u32),
        b'A'..=b'F' => Ok(10 + (b - b'A') as u32),
        b'a'..=b'f' => Ok(10 + (b - b'a') as u32),
        _ => Err(cx.error("invalid hex digit in 'color' or 'lty'")),
    }
}

// R: colors.c:rgb2col
fn rgb2col(cx: &mut Cx, rgb: &[u8]) -> RResult<u32> {
    if rgb.first() != Some(&b'#') {
        return Err(cx.error("invalid RGB specification"));
    }
    match rgb.len() {
        9 => {
            let a = 16 * hex_digit(cx, rgb[7])? + hex_digit(cx, rgb[8])?;
            let r = 16 * hex_digit(cx, rgb[1])? + hex_digit(cx, rgb[2])?;
            let g = 16 * hex_digit(cx, rgb[3])? + hex_digit(cx, rgb[4])?;
            let b = 16 * hex_digit(cx, rgb[5])? + hex_digit(cx, rgb[6])?;
            Ok(r_rgba(r, g, b, a))
        }
        7 => {
            let r = 16 * hex_digit(cx, rgb[1])? + hex_digit(cx, rgb[2])?;
            let g = 16 * hex_digit(cx, rgb[3])? + hex_digit(cx, rgb[4])?;
            let b = 16 * hex_digit(cx, rgb[5])? + hex_digit(cx, rgb[6])?;
            Ok(r_rgb(r, g, b))
        }
        5 => {
            let a = 17 * hex_digit(cx, rgb[4])?;
            let r = 17 * hex_digit(cx, rgb[1])?;
            let g = 17 * hex_digit(cx, rgb[2])?;
            let b = 17 * hex_digit(cx, rgb[3])?;
            Ok(r_rgba(r, g, b, a))
        }
        4 => {
            let r = 17 * hex_digit(cx, rgb[1])?;
            let g = 17 * hex_digit(cx, rgb[2])?;
            let b = 17 * hex_digit(cx, rgb[3])?;
            Ok(r_rgb(r, g, b))
        }
        _ => Err(cx.error("invalid RGB specification")),
    }
}

// R: colors.c:name2col
fn name2col(cx: &mut Cx, nm: &[u8]) -> RResult<u32> {
    if nm == b"NA" || nm == b"transparent" {
        return Ok(R_TRANWHITE);
    }
    for entry in COLOR_DATABASE {
        if str_match(entry.name.as_bytes(), nm) {
            return Ok(entry.code);
        }
    }
    Err(cx.error(&format!("invalid color name '{}'", String::from_utf8_lossy(nm))))
}

/// Convert internal `rcolor` to R color name or `#RRGGBB[AA]` string.
// R: colors.c:incol2name
pub(crate) fn in_col2name_str(col: u32) -> String {
    if r_opaque(col) {
        for entry in COLOR_DATABASE {
            if entry.code == col {
                return entry.name.to_owned();
            }
        }
        let buf = format_rgb(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff);
        String::from_utf8_lossy(&buf).into_owned()
    } else if r_transparent(col) {
        "transparent".to_owned()
    } else {
        let buf = format_rgba(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff, (col >> 24) & 0xff);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

// R: colors.c:str2col
fn str2col(cx: &mut Cx, s: &[u8], bg: u32) -> RResult<u32> {
    if s.first() == Some(&b'#') {
        rgb2col(cx, s)
    } else if s.first().is_some_and(|b| b.is_ascii_digit()) {
        // Parse as C strtod
        let Ok(cs) = std::ffi::CString::new(s) else {
            return Err(cx.error(&format!("invalid color specification \"{}\"", String::from_utf8_lossy(s))));
        };
        let mut end: *mut c_char = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated C string.
        let val = unsafe { libc::strtod(cs.as_ptr(), &mut end) };
        // SAFETY: `end` points into `cs`.
        if unsafe { *end } != 0 {
            return Err(cx.error(&format!("invalid color specification \"{}\"", String::from_utf8_lossy(s))));
        }
        let indx = val as i32;
        if indx == 0 {
            return Ok(bg);
        }
        let st = state(cx);
        let psize = st.palette_size.get();
        let pal = st.palette.borrow();
        Ok(pal[((indx - 1) as usize) % psize])
    } else {
        name2col(cx, s)
    }
}

// R: colors.c:inRGBpar3 (Rust internal version)
fn in_rgb_par3_impl(cx: &mut Cx, xr: robigo_rtcore::Root<'_>, i: usize, bg: u32) -> RResult<u32> {
    let x = xr.bind(cx);
    let indx = match x.sexptype() {
        STRSXP => {
            let v = x.as_vector::<Char<'_>>().unwrap();
            let c = v.get(i);
            let bytes = if c == cx.na_string() { b"NA".to_vec() } else { c.bytes().to_vec() };
            return str2col(cx, &bytes, bg);
        }
        LGLSXP => {
            let v = x.as_vector::<robigo_rtcore::Lgl>().unwrap().get(i).0;
            if v == NA_LOGICAL {
                return Ok(R_TRANWHITE);
            }
            v
        }
        INTSXP => {
            let v = x.as_vector::<i32>().unwrap().get(i);
            if v == NA_INTEGER {
                return Ok(R_TRANWHITE);
            }
            v
        }
        REALSXP => {
            let v = x.as_vector::<f64>().unwrap().get(i);
            if !v.is_finite() {
                return Ok(R_TRANWHITE);
            }
            v as i32
        }
        _ => {
            cx.warning("supplied color is neither numeric nor character")?;
            return Ok(bg);
        }
    };
    if indx < 0 {
        return Err(cx.error(&format!("numerical color values must be >= 0, found {indx}")));
    }
    if indx == 0 {
        Ok(bg)
    } else {
        let st = state(cx);
        let psize = st.palette_size.get();
        let pal = st.palette.borrow();
        Ok(pal[((indx - 1) as usize) % psize])
    }
}

// ---- Rg_set_col_ptrs C callbacks -------------------------------------------

unsafe extern "C" fn in_rgb_par3_cb(x: Sexp, i: c_int, bg: c_uint) -> c_uint {
    // SAFETY: registered via `Rg_set_col_ptrs`, called on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let xr = s.root(cx, Ref::from_sexp(x, cx));
                in_rgb_par3_impl(cx, xr, i as usize, bg)
            })
        })
    }
}

unsafe extern "C" fn in_col2name_cb(col: c_uint) -> *const c_char {
    // SAFETY: leaf callback called on the isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            if r_opaque(col) {
                for entry in COLOR_DATABASE {
                    if entry.code == col {
                        return entry.cname.as_ptr();
                    }
                }
                let st = state(cx);
                let buf = &mut *st.col_buf.get();
                let rgb = format_rgb(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff);
                buf[..7].copy_from_slice(&rgb);
                buf[7] = 0;
                buf.as_ptr().cast()
            } else if r_transparent(col) {
                c"transparent".as_ptr()
            } else {
                let st = state(cx);
                let buf = &mut *st.col_buf.get();
                let rgba = format_rgba(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff, (col >> 24) & 0xff);
                buf[..9].copy_from_slice(&rgba);
                buf[9] = 0;
                buf.as_ptr().cast()
            }
        })
    }
}

unsafe extern "C" fn in_r_ge_str2col_cb(s: *const c_char) -> c_uint {
    // SAFETY: registered via `Rg_set_col_ptrs`, called on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let bytes = if s.is_null() { b"" } else { CStr::from_ptr(s).to_bytes() };
            if bytes == b"0" {
                return Err(cx.error("invalid color specification \"0\""));
            }
            str2col(cx, bytes, R_TRANWHITE)
        })
    }
}

unsafe extern "C" fn save_palette_cb(save: c_int) -> Sexp {
    // SAFETY: leaf callback called on the isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let st = state(cx);
            let n = st.palette_size.get();
            let mut pal = st.palette.borrow_mut();
            let mut pal0 = st.palette0.borrow_mut();
            if save != 0 {
                pal0[..n].copy_from_slice(&pal[..n]);
            } else {
                pal[..n].copy_from_slice(&pal0[..n]);
            }
            cx.nil().sexp()
        })
    }
}

/// Register per-isolate color callbacks with the graphics engine.
// R: colors.c:initPalette
pub(crate) fn init_palette(cx: &mut Cx) {
    super::state::install(cx);
    // Ensure GrDevicesState is initialized on this isolate.
    let _ = state(cx);
    let gs = crate::graphics::state::graphics_state(cx);
    gs.ptr_rgb_par3.set(Some(in_rgb_par3_cb));
    gs.ptr_col2name.set(Some(in_col2name_cb));
    gs.ptr_str2col.set(Some(in_r_ge_str2col_cb));
    gs.ptr_save_palette.set(Some(save_palette_cb));
}

// ---- .Call entry points ----------------------------------------------------

/// `.Call(C_hsv, h, s, v, alpha)`.
// R: colors.c:hsv
pub(super) extern "C" fn hsv(h: Sexp, s: Sexp, v: Sexp, a: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let hr = sc.root(cx, Ref::from_sexp(h, cx));
                let sr = sc.root(cx, Ref::from_sexp(s, cx));
                let vr = sc.root(cx, Ref::from_sexp(v, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let has_a = ar.bind(cx).sexptype() != NILSXP;

                let hv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, hr, REALSXP, o))?;
                let sv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, sr, REALSXP, o))?;
                let vv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, vr, REALSXP, o))?;
                let av = if has_a {
                    Some(sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, ar, REALSXP, o))?)
                } else {
                    None
                };

                let h_sl: Vec<f64> = hv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let s_sl: Vec<f64> = sv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let v_sl: Vec<f64> = vv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let a_sl: Option<Vec<f64>> = av.map(|x| {
                    x.bind(cx).as_vector::<f64>().map(|y| (0..y.len()).map(|i| y.get(i)).collect()).unwrap_or_default()
                });

                let nh = h_sl.len();
                let ns = s_sl.len();
                let nv = v_sl.len();
                let na = a_sl.as_ref().map_or(1, Vec::len);
                if nh == 0 || ns == 0 || nv == 0 || na == 0 {
                    let out = sc.out(cx);
                    let r = out.root();
                    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))?;
                    return Ok(r.bind(cx).sexp());
                }
                let max = nh.max(ns).max(nv).max(na);
                let mut res: Vec<[u8; 9]> = Vec::with_capacity(max);
                let len_bytes = if has_a { 9 } else { 7 };
                for i in 0..max {
                    let hh = h_sl[i % nh];
                    let ss = s_sl[i % ns];
                    let vv_val = v_sl[i % nv];
                    if let Some(ref asl) = a_sl {
                        let aa = asl[i % na];
                        if hh < 0.0
                            || hh > 1.0
                            || ss < 0.0
                            || ss > 1.0
                            || vv_val < 0.0
                            || vv_val > 1.0
                            || aa < 0.0
                            || aa > 1.0
                        {
                            return Err(cx.error("invalid hsv color"));
                        }
                        let (r, g, b) = hsv2rgb(cx, hh, ss, vv_val)?;
                        let buf = format_rgba(
                            scale_color(cx, r)?,
                            scale_color(cx, g)?,
                            scale_color(cx, b)?,
                            scale_alpha(cx, aa)?,
                        );
                        res.push(buf);
                    } else {
                        if hh < 0.0 || hh > 1.0 || ss < 0.0 || ss > 1.0 || vv_val < 0.0 || vv_val > 1.0 {
                            return Err(cx.error("invalid hsv color"));
                        }
                        let (r, g, b) = hsv2rgb(cx, hh, ss, vv_val)?;
                        let rgb = format_rgb(scale_color(cx, r)?, scale_color(cx, g)?, scale_color(cx, b)?);
                        let mut buf = [0u8; 9];
                        buf[..7].copy_from_slice(&rgb);
                        res.push(buf);
                    }
                }
                let out = sc.out(cx);
                let r = out.root();
                cx.build(out, |cx| {
                    let mut vec = cx.alloc_vector::<Char<'_>>(max)?;
                    for (i, buf) in res.iter().enumerate() {
                        vec.set(i, cx.mk_char(&buf[..len_bytes], Encoding::Native)?);
                    }
                    Ok(vec.finish().into())
                })?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_hcl, h, c, l, alpha, fixup)`.
// R: colors.c:hcl
pub(super) extern "C" fn hcl(h: Sexp, c: Sexp, l: Sexp, a: Sexp, sfixup: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let hr = sc.root(cx, Ref::from_sexp(h, cx));
                let cr = sc.root(cx, Ref::from_sexp(c, cx));
                let lr = sc.root(cx, Ref::from_sexp(l, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let fr = sc.root(cx, Ref::from_sexp(sfixup, cx));
                let has_a = ar.bind(cx).sexptype() != NILSXP;

                let hv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, hr, REALSXP, o))?;
                let cv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, cr, REALSXP, o))?;
                let lv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, lr, REALSXP, o))?;
                let av = if has_a {
                    Some(sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, ar, REALSXP, o))?)
                } else {
                    None
                };
                let fixup = robigo_rtbuiltins::util::as_logical(cx, fr.bind(cx)) != 0;

                let h_sl: Vec<f64> = hv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let c_sl: Vec<f64> = cv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let l_sl: Vec<f64> = lv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let a_sl: Option<Vec<f64>> = av.map(|x| {
                    x.bind(cx).as_vector::<f64>().map(|y| (0..y.len()).map(|i| y.get(i)).collect()).unwrap_or_default()
                });

                let nh = h_sl.len();
                let nc = c_sl.len();
                let nl = l_sl.len();
                let na = a_sl.as_ref().map_or(1, Vec::len);
                if nh == 0 || nc == 0 || nl == 0 || na == 0 {
                    let out = sc.out(cx);
                    let r = out.root();
                    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))?;
                    return Ok(r.bind(cx).sexp());
                }
                let max = nh.max(nc).max(nl).max(na);
                let len_bytes = if has_a { 9 } else { 7 };
                let mut res: Vec<Option<[u8; 9]>> = Vec::with_capacity(max);
                for i in 0..max {
                    let hh = h_sl[i % nh];
                    let cc = c_sl[i % nc];
                    let ll = l_sl[i % nl];
                    if let Some(ref asl) = a_sl {
                        let mut aa = asl[i % na];
                        if !aa.is_finite() {
                            aa = 1.0;
                        }
                        if hh.is_finite() && cc.is_finite() && ll.is_finite() {
                            if ll < 0.0 || ll > WHITE_Y || cc < 0.0 || !(0.0..=1.0).contains(&aa) {
                                return Err(cx.error("invalid hcl color"));
                            }
                            let (r, g, b) = hcl2rgb(hh, cc, ll);
                            let mut ir = (255.0 * r + 0.5) as i32;
                            let mut ig = (255.0 * g + 0.5) as i32;
                            let mut ib = (255.0 * b + 0.5) as i32;
                            if fixup_color(&mut ir, &mut ig, &mut ib) && !fixup {
                                res.push(None);
                            } else {
                                let sa = scale_alpha(cx, aa)?;
                                res.push(Some(format_rgba(ir as u32, ig as u32, ib as u32, sa)));
                            }
                        } else {
                            res.push(None);
                        }
                    } else if hh.is_finite() && cc.is_finite() && ll.is_finite() {
                        if ll < 0.0 || ll > WHITE_Y || cc < 0.0 {
                            return Err(cx.error("invalid hcl color"));
                        }
                        let (r, g, b) = hcl2rgb(hh, cc, ll);
                        let mut ir = (255.0 * r + 0.5) as i32;
                        let mut ig = (255.0 * g + 0.5) as i32;
                        let mut ib = (255.0 * b + 0.5) as i32;
                        if fixup_color(&mut ir, &mut ig, &mut ib) && !fixup {
                            res.push(None);
                        } else {
                            let rgb = format_rgb(ir as u32, ig as u32, ib as u32);
                            let mut buf = [0u8; 9];
                            buf[..7].copy_from_slice(&rgb);
                            res.push(Some(buf));
                        }
                    } else {
                        res.push(None);
                    }
                }
                let out = sc.out(cx);
                let r = out.root();
                cx.build(out, |cx| {
                    let mut vec = cx.alloc_vector::<Char<'_>>(max)?;
                    let na_str = cx.na_string();
                    for (i, item) in res.iter().enumerate() {
                        match item {
                            Some(buf) => vec.set(i, cx.mk_char(&buf[..len_bytes], Encoding::Native)?),
                            None => vec.set(i, na_str),
                        }
                    }
                    Ok(vec.finish().into())
                })?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_rgb, red, green, blue, alpha, maxColorValue, names)`.
// R: colors.c:rgb
pub(super) extern "C" fn rgb(r: Sexp, g: Sexp, b: Sexp, a: Sexp, mcv: Sexp, nam: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let rr = sc.root(cx, Ref::from_sexp(r, cx));
                let gr = sc.root(cx, Ref::from_sexp(g, cx));
                let br = sc.root(cx, Ref::from_sexp(b, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let mr = sc.root(cx, Ref::from_sexp(mcv, cx));
                let nr_nam = sc.root(cx, Ref::from_sexp(nam, cx));

                let mv = robigo_rtbuiltins::coerce::vector::as_real(cx, mr.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0;
                if !mv.is_finite() || mv == 0.0 {
                    return Err(cx.error("invalid value of 'maxColorValue'"));
                }
                let has_a = ar.bind(cx).sexptype() != NILSXP;
                let is_255 = mv == 255.0;
                let target_type = if is_255 { INTSXP } else { REALSXP };

                let rv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, rr, target_type, o))?;
                let gv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, gr, target_type, o))?;
                let bv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, br, target_type, o))?;
                let av = if has_a {
                    Some(sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, ar, target_type, o))?)
                } else {
                    None
                };

                let nr = rv.bind(cx).len().unwrap_or(0);
                let ng = gv.bind(cx).len().unwrap_or(0);
                let nb = bv.bind(cx).len().unwrap_or(0);
                let na = av.as_ref().map_or(1, |x| x.bind(cx).len().unwrap_or(0));
                if nr == 0 || ng == 0 || nb == 0 || na == 0 {
                    let out = sc.out(cx);
                    let res = out.root();
                    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))?;
                    return Ok(res.bind(cx).sexp());
                }
                let l_max = nr.max(ng).max(nb).max(na);

                let nam_v = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, nr_nam, STRSXP, o))?;
                let nam_len = nam_v.bind(cx).len().unwrap_or(0);
                if nam_len != 0 && nam_len != l_max {
                    return Err(cx.error("invalid 'names' vector"));
                }

                let len_bytes = if has_a { 9 } else { 7 };
                let mut out_bufs: Vec<[u8; 9]> = Vec::with_capacity(l_max);
                if is_255 {
                    let r_sl: Vec<i32> = rv
                        .bind(cx)
                        .as_vector::<i32>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let g_sl: Vec<i32> = gv
                        .bind(cx)
                        .as_vector::<i32>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let b_sl: Vec<i32> = bv
                        .bind(cx)
                        .as_vector::<i32>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let a_sl: Option<Vec<i32>> = av.map(|x| {
                        x.bind(cx)
                            .as_vector::<i32>()
                            .map(|y| (0..y.len()).map(|i| y.get(i)).collect())
                            .unwrap_or_default()
                    });
                    for i in 0..l_max {
                        let rc = check_color(cx, r_sl[i % nr])?;
                        let gc = check_color(cx, g_sl[i % ng])?;
                        let bc = check_color(cx, b_sl[i % nb])?;
                        if let Some(ref asl) = a_sl {
                            let ac = check_alpha(cx, asl[i % na])?;
                            out_bufs.push(format_rgba(rc, gc, bc, ac));
                        } else {
                            let rgb = format_rgb(rc, gc, bc);
                            let mut buf = [0u8; 9];
                            buf[..7].copy_from_slice(&rgb);
                            out_bufs.push(buf);
                        }
                    }
                } else {
                    let max_1 = mv == 1.0;
                    let r_sl: Vec<f64> = rv
                        .bind(cx)
                        .as_vector::<f64>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let g_sl: Vec<f64> = gv
                        .bind(cx)
                        .as_vector::<f64>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let b_sl: Vec<f64> = bv
                        .bind(cx)
                        .as_vector::<f64>()
                        .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                        .unwrap_or_default();
                    let a_sl: Option<Vec<f64>> = av.map(|x| {
                        x.bind(cx)
                            .as_vector::<f64>()
                            .map(|y| (0..y.len()).map(|i| y.get(i)).collect())
                            .unwrap_or_default()
                    });
                    for i in 0..l_max {
                        let (rv_i, gv_i, bv_i) = if max_1 {
                            (r_sl[i % nr], g_sl[i % ng], b_sl[i % nb])
                        } else {
                            (r_sl[i % nr] / mv, g_sl[i % ng] / mv, b_sl[i % nb] / mv)
                        };
                        let rc = scale_color(cx, rv_i)?;
                        let gc = scale_color(cx, gv_i)?;
                        let bc = scale_color(cx, bv_i)?;
                        if let Some(ref asl) = a_sl {
                            let av_i = if max_1 { asl[i % na] } else { asl[i % na] / mv };
                            let ac = scale_alpha(cx, av_i)?;
                            out_bufs.push(format_rgba(rc, gc, bc, ac));
                        } else {
                            let rgb = format_rgb(rc, gc, bc);
                            let mut buf = [0u8; 9];
                            buf[..7].copy_from_slice(&rgb);
                            out_bufs.push(buf);
                        }
                    }
                }

                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut vec = cx.alloc_vector::<Char<'_>>(l_max)?;
                    for (i, buf) in out_bufs.iter().enumerate() {
                        vec.set(i, cx.mk_char(&buf[..len_bytes], Encoding::Native)?);
                    }
                    if nam_len != 0 {
                        let attrs = cx.cons_tagged(nam_v.bind(cx), cx.nil(), cx.sym(RSym::Names))?;
                        vec.set_attrib(attrs);
                    }
                    Ok(vec.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_gray, level, alpha)`.
// R: colors.c:gray
pub(super) extern "C" fn gray(lev: Sexp, a: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let lr = sc.root(cx, Ref::from_sexp(lev, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let has_a = ar.bind(cx).sexptype() != NILSXP;

                let lv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, lr, REALSXP, o))?;
                let l_sl: Vec<f64> = lv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let nlev = l_sl.len();
                if nlev == 0 {
                    let out = sc.out(cx);
                    let r = out.root();
                    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))?;
                    return Ok(r.bind(cx).sexp());
                }

                let a_sl: Option<Vec<f64>> = if has_a {
                    let av = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, ar, REALSXP, o))?;
                    Some(
                        av.bind(cx)
                            .as_vector::<f64>()
                            .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                            .unwrap_or_default(),
                    )
                } else {
                    None
                };

                let len_bytes = if has_a { 9 } else { 7 };
                let loop_len = match &a_sl {
                    Some(asl) if !asl.is_empty() => nlev.max(asl.len()),
                    Some(_) => 0,
                    None => nlev,
                };
                let mut res: Vec<[u8; 9]> = Vec::with_capacity(nlev);
                for i in 0..loop_len {
                    let level = l_sl[i % nlev];
                    if level.is_nan() || !(0.0..=1.0).contains(&level) {
                        return Err(cx.error("invalid gray level, must be in [0,1]."));
                    }
                    let ilevel = (255.0 * level + 0.5) as u32;
                    let buf = if let Some(ref asl) = a_sl {
                        let aa = asl[i % asl.len()];
                        format_rgba(ilevel, ilevel, ilevel, scale_alpha(cx, aa)?)
                    } else {
                        let rgb = format_rgb(ilevel, ilevel, ilevel);
                        let mut b = [0u8; 9];
                        b[..7].copy_from_slice(&rgb);
                        b
                    };
                    // R: colors.c:gray allocates ans of length nlev; when na > nlev,
                    // SET_STRING_ELT(ans, i, ...) errors at i == nlev.
                    if i >= nlev {
                        return Err(cx.error(&format!("attempt to set index {i}/{nlev} in SET_STRING_ELT")));
                    }
                    res.push(buf);
                }
                let out = sc.out(cx);
                let r = out.root();
                cx.build(out, |cx| {
                    let mut vec = cx.alloc_vector::<Char<'_>>(nlev)?;
                    for (i, buf) in res.iter().enumerate() {
                        vec.set(i, cx.mk_char(&buf[..len_bytes], Encoding::Native)?);
                    }
                    Ok(vec.finish().into())
                })?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_RGB2hsv, rgb)`.
// R: colors.c:RGB2hsv
pub(super) extern "C" fn rgb2hsv_call(rgb: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let rr = sc.root(cx, Ref::from_sexp(rgb, cx));
                let rv = sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, rr, REALSXP, o))?;
                let dim = robigo_rtbuiltins::attrib::get_value(rv.bind(cx), b"dim");
                let (nrow, ncol) = match dim.and_then(|d| d.as_vector::<i32>()) {
                    Some(v) if v.len() == 2 => (v.get(0), v.get(1)),
                    _ => return Err(cx.error("rgb is not a matrix (internally)")),
                };
                if nrow != 3 {
                    return Err(cx.error("rgb must have 3 rows (internally)"));
                }
                let n = ncol as usize;
                let col_names = robigo_rtbuiltins::attrib::get_value(rv.bind(cx), b"dimnames")
                    .and_then(|dn| dn.as_vector::<Ref<'_>>())
                    .filter(|v| v.len() >= 2)
                    .map(|v| v.get(1))
                    .filter(|c| c.sexptype() != NILSXP)
                    .map(|c| sc.root(cx, c));

                let data: Vec<f64> = rv
                    .bind(cx)
                    .as_vector::<f64>()
                    .map(|x| (0..x.len()).map(|i| x.get(i)).collect())
                    .unwrap_or_default();
                let mut ans = vec![0.0f64; 3 * n];
                for i in 0..n {
                    let i3 = 3 * i;
                    let (h, s, v) = rgb2hsv(data[i3], data[i3 + 1], data[i3 + 2]);
                    ans[i3] = h;
                    ans[i3 + 1] = s;
                    ans[i3 + 2] = v;
                }

                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut mat = cx.alloc_copy(&ans)?;
                    let dim_v = cx.alloc_copy(&[3i32, ncol])?.finish();
                    let mut rn = cx.alloc_vector::<Char<'_>>(3)?;
                    rn.set(0, cx.mk_char(b"h", Encoding::Native)?);
                    rn.set(1, cx.mk_char(b"s", Encoding::Native)?);
                    rn.set(2, cx.mk_char(b"v", Encoding::Native)?);
                    let mut dmns = cx.alloc_vector::<Ref<'_>>(2)?;
                    dmns.set(0, rn.finish().into());
                    dmns.set(1, col_names.map_or_else(|| cx.nil(), |c| c.bind(cx)));
                    let mut attrs = cx.cons_tagged(dmns.finish().into(), cx.nil(), cx.sym(RSym::DimNames))?;
                    attrs = cx.cons_tagged(dim_v.into(), attrs, cx.sym(RSym::Dim))?;
                    mat.set_attrib(attrs);
                    Ok(mat.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_col2rgb, col, alpha)`.
// R: colors.c:col2rgb
pub(super) extern "C" fn col2rgb(colors: Sexp, alpha: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let cr = sc.root(cx, Ref::from_sexp(colors, cx));
                let ar = sc.root(cx, Ref::from_sexp(alpha, cx));
                let alph = robigo_rtbuiltins::util::as_logical(cx, ar.bind(cx));
                if alph == NA_LOGICAL {
                    return Err(cx.error("invalid 'alpha' value"));
                }
                let alph_u = usize::from(alph != 0);
                let cv = match cr.bind(cx).sexptype() {
                    INTSXP | STRSXP => cr,
                    REALSXP => sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, cr, INTSXP, o))?,
                    _ => sc.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, cr, STRSXP, o))?,
                };
                let n = cv.bind(cx).len().unwrap_or(0);
                let col_names = robigo_rtbuiltins::attrib::get_value(cv.bind(cx), b"names")
                    .filter(|x| x.sexptype() != NILSXP)
                    .map(|x| sc.root(cx, x));

                let nrow = 3 + alph_u;
                let mut ans = Vec::with_capacity(nrow * n);
                for i in 0..n {
                    let icol = in_rgb_par3_impl(cx, cv, i, R_TRANWHITE)?;
                    ans.push(r_red(icol));
                    ans.push(r_green(icol));
                    ans.push(r_blue(icol));
                    if alph_u != 0 {
                        ans.push(r_alpha(icol));
                    }
                }

                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut mat = cx.alloc_copy(&ans)?;
                    let dim_v = cx.alloc_copy(&[nrow as i32, n as i32])?.finish();
                    let mut rn = cx.alloc_vector::<Char<'_>>(nrow)?;
                    rn.set(0, cx.mk_char(b"red", Encoding::Native)?);
                    rn.set(1, cx.mk_char(b"green", Encoding::Native)?);
                    rn.set(2, cx.mk_char(b"blue", Encoding::Native)?);
                    if alph_u != 0 {
                        rn.set(3, cx.mk_char(b"alpha", Encoding::Native)?);
                    }
                    let mut dmns = cx.alloc_vector::<Ref<'_>>(2)?;
                    dmns.set(0, rn.finish().into());
                    dmns.set(1, col_names.map_or_else(|| cx.nil(), |c| c.bind(cx)));
                    let mut attrs = cx.cons_tagged(dmns.finish().into(), cx.nil(), cx.sym(RSym::DimNames))?;
                    attrs = cx.cons_tagged(dim_v.into(), attrs, cx.sym(RSym::Dim))?;
                    mat.set_attrib(attrs);
                    Ok(mat.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_colors)`.
// R: colors.c:colors
pub(super) extern "C" fn colors() -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(COLOR_DATABASE.len())?;
                    for (i, entry) in COLOR_DATABASE.iter().enumerate() {
                        v.set(i, cx.mk_char(entry.name.as_bytes(), Encoding::Native)?);
                    }
                    Ok(v.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_palette, value)`.
// R: colors.c:palette
pub(super) extern "C" fn palette(val: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let vr = sc.root(cx, Ref::from_sexp(val, cx));
                if vr.bind(cx).sexptype() != STRSXP {
                    return Err(cx.error("invalid argument type"));
                }
                let prev_names: Vec<String> = {
                    let st = state(cx);
                    let n = st.palette_size.get();
                    let pal = st.palette.borrow();
                    pal[..n].iter().map(|&c| in_col2name_str(c)).collect()
                };

                let inputs: Vec<Vec<u8>> = {
                    let v = vr.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let na = cx.na_string();
                    (0..v.len())
                        .map(|i| {
                            let c = v.get(i);
                            if c == na { b"NA".to_vec() } else { c.bytes().to_vec() }
                        })
                        .collect()
                };
                if inputs.len() == 1 {
                    if str_match(b"default", &inputs[0]) {
                        let st = state(cx);
                        let mut pal = st.palette.borrow_mut();
                        pal[..8].copy_from_slice(&DEFAULT_PALETTE);
                        st.palette_size.set(8);
                    } else {
                        return Err(cx.error("unknown palette (need >= 2 colors)"));
                    }
                } else if inputs.len() > 1 {
                    if inputs.len() > MAX_PALETTE_SIZE {
                        return Err(cx.error(&format!("maximum number of colors is {MAX_PALETTE_SIZE}")));
                    }
                    let mut parsed = Vec::with_capacity(inputs.len());
                    for s in &inputs {
                        let c = if s.first() == Some(&b'#') { rgb2col(cx, s)? } else { name2col(cx, s)? };
                        parsed.push(c);
                    }
                    let st = state(cx);
                    let mut pal = st.palette.borrow_mut();
                    pal[..parsed.len()].copy_from_slice(&parsed);
                    st.palette_size.set(parsed.len());
                }

                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(prev_names.len())?;
                    for (i, nm) in prev_names.iter().enumerate() {
                        v.set(i, cx.mk_char(nm.as_bytes(), Encoding::Native)?);
                    }
                    Ok(v.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_palette2, value)`.
// R: colors.c:palette2
pub(super) extern "C" fn palette2(val: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let vr = sc.root(cx, Ref::from_sexp(val, cx));
                let prev: Vec<i32> = {
                    let st = state(cx);
                    let n = st.palette_size.get();
                    let pal = st.palette.borrow();
                    pal[..n].iter().map(|&c| c as i32).collect()
                };
                let n = vr.bind(cx).len().unwrap_or(0);
                if n > 0 {
                    if vr.bind(cx).sexptype() != INTSXP {
                        return Err(cx.error("requires INTSXP argument"));
                    }
                    if n > MAX_PALETTE_SIZE {
                        return Err(cx.error(&format!("maximum number of colors is {MAX_PALETTE_SIZE}")));
                    }
                    let new_vals: Vec<u32> = vr
                        .bind(cx)
                        .as_vector::<i32>()
                        .map(|v| (0..v.len()).map(|i| v.get(i) as u32).collect())
                        .unwrap_or_default();
                    let st = state(cx);
                    let mut pal = st.palette.borrow_mut();
                    pal[..n].copy_from_slice(&new_vals);
                    st.palette_size.set(n);
                }
                let out = sc.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| Ok(cx.alloc_copy(&prev)?.finish().into()))?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}
