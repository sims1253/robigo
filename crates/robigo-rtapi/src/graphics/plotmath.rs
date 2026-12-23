//! Plotmath expression AST extraction, TeX-style bounding-box layout, and
//! rendering (`R-4.6.2/src/main/plotmath.c`): `GEExpressionWidth`,
//! `GEExpressionHeight`, `GEExpressionMetric`, `GEMathText`.
//!
//! Safety (S10): `enter_leaf` is used strictly to read the `SEXP` into a
//! pure-Rust `MathExpr` AST with no device callbacks invoked inside
//! `enter_leaf`. All measurement and drawing callbacks (`metric_info`,
//! `GEStrWidth`, `GEText`, `GEPolyline`) happen outside `enter_leaf` using
//! fixed stack buffers.

use super::abi::{GE_INCHES, GEDevDesc, RGeGcontext};
use super::engine::{
    GEPolyline, GEStrWidth, GEText, fromDeviceHeight, fromDeviceX, fromDeviceY, toDeviceHeight, toDeviceWidth,
    toDeviceX, toDeviceY,
};
use robigo_heap::types::*;
use robigo_rtcore::{Cons, Ref, Sexp, View};
use std::ffi::{c_double, c_int};

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

/// Pure-Rust AST extracted from an R plotmath `SEXP` inside `enter_leaf`.
enum MathExpr {
    Sym(String),
    Str(String),
    Num(String),
    Call(Box<MathExpr>, Vec<MathExpr>),
    Empty,
}

impl MathExpr {
    fn is_call(&self) -> bool {
        matches!(self, MathExpr::Call(..))
    }

    fn as_sym(&self) -> Option<&str> {
        match self {
            MathExpr::Sym(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn name_match(&self, s: &str) -> bool {
        self.as_sym() == Some(s)
    }
}

fn extract_expr(expr: Ref<'_>, depth: usize) -> MathExpr {
    if depth > 64 {
        return MathExpr::Empty;
    }
    match expr.sexptype() {
        SYMSXP => expr
            .as_sym()
            .map(|s| MathExpr::Sym(String::from_utf8_lossy(s.name_bytes()).into_owned()))
            .unwrap_or(MathExpr::Empty),
        STRSXP => {
            if let Some(sv) = expr.as_vector::<robigo_rtcore::Char<'_>>()
                && !sv.is_empty()
            {
                MathExpr::Str(String::from_utf8_lossy(sv.get(0).bytes()).into_owned())
            } else {
                MathExpr::Str(String::new())
            }
        }
        REALSXP => {
            if let Some(rv) = expr.as_vector::<f64>()
                && !rv.is_empty()
            {
                let v = rv.get(0);
                let s = if v.is_nan() {
                    "NaN".to_string()
                } else if v.fract() == 0.0 && v.abs() < 1e15 {
                    format!("{}", v as i64)
                } else {
                    format!("{v}")
                };
                MathExpr::Num(s)
            } else {
                MathExpr::Num(String::new())
            }
        }
        INTSXP => {
            if let Some(iv) = expr.as_vector::<i32>()
                && !iv.is_empty()
            {
                let v = iv.get(0);
                let s = if v == robigo_heap::NA_INTEGER { "NA".to_string() } else { format!("{v}") };
                MathExpr::Num(s)
            } else {
                MathExpr::Num(String::new())
            }
        }
        LGLSXP => {
            if let Some(lv) = expr.as_vector::<robigo_rtcore::Lgl>()
                && !lv.is_empty()
            {
                let s = match lv.get(0).0 {
                    0 => "FALSE",
                    1 => "TRUE",
                    _ => "NA",
                };
                MathExpr::Num(s.to_string())
            } else {
                MathExpr::Num(String::new())
            }
        }
        EXPRSXP => {
            if let Some(lv) = expr.as_vector::<Ref<'_>>()
                && !lv.is_empty()
            {
                extract_expr(lv.get(0), depth + 1)
            } else {
                MathExpr::Empty
            }
        }
        LANGSXP => {
            let Some(p) = as_cons(expr) else {
                return MathExpr::Empty;
            };
            let head = extract_expr(p.car(), depth + 1);
            let mut args = Vec::new();
            let mut cur = p.cdr();
            while let Some(ap) = as_cons(cur) {
                args.push(extract_expr(ap.car(), depth + 1));
                cur = ap.cdr();
            }
            MathExpr::Call(Box::new(head), args)
        }
        _ => MathExpr::Empty,
    }
}

fn extract_ast(expr: Sexp) -> MathExpr {
    if expr.is_null() {
        return MathExpr::Empty;
    }
    // SAFETY: called from C on this isolate's thread; read-only traversal, no callbacks.
    unsafe { robigo_rtcore::enter_leaf(|cx| extract_expr(Ref::from_sexp(expr, cx), 0)) }
}

// ---------------------------------------------------------------------------
// GNU R plotmath.c constants & tables
// ---------------------------------------------------------------------------

const CE_NATIVE: c_int = 0;
const CE_SYMBOL: c_int = 5;

const PLAIN_FONT: c_int = 1;
const BOLD_FONT: c_int = 2;
const ITALIC_FONT: c_int = 3;
const BOLD_ITALIC_FONT: c_int = 4;
const SYMBOL_FONT: c_int = 5;

const ITALIC_FACTOR: f64 = 0.15;
const SUBS: f64 = 0.7;
const ACCENT_GAP: f64 = 0.2;
const HAT_HEIGHT: f64 = 0.3;
const OPERATOR_SYMBOL_MAG: f64 = 1.25;
const DELIM_SYMBOL_MAG: f64 = 1.25;
const RADICAL_GAP: f64 = 0.4;
const RADICAL_SPACE: f64 = 0.2;

const A_HAT: i32 = 94;
const A_TILDE: i32 = 126;
const S_SPACE: i32 = 32;
const S_PARENLEFT: i32 = 40;
const S_PARENRIGHT: i32 = 41;
const S_ASTERISKMATH: i32 = 42;
const S_COMMA: i32 = 44;
const S_SLASH: i32 = 47;
const S_ELLIPSIS: i32 = 188;
const S_INTERSECTION: i32 = 199;
const S_UNION: i32 = 200;
const S_PRODUCT: i32 = 213;
const S_RADICAL: i32 = 214;
const S_SUM: i32 = 229;
const S_INTEGRAL: i32 = 242;

const N_LIM: i32 = 1001;
const N_LIMINF: i32 = 1002;
const N_INF: i32 = 1004;
const N_SUP: i32 = 1005;
const N_MIN: i32 = 1006;
const N_MAX: i32 = 1007;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Style {
    SS1 = 1,
    SS = 2,
    S1 = 3,
    S = 4,
    T1 = 5,
    T = 6,
    D1 = 7,
    D = 8,
}

#[derive(Clone, Copy)]
struct MathContext {
    base_cex: f64,
    ref_x: f64,
    ref_y: f64,
    cur_x: f64,
    cur_y: f64,
    cur_angle: f64,
    cos_angle: f64,
    sin_angle: f64,
    cur_style: Style,
}

impl MathContext {
    fn new(base_cex: f64) -> Self {
        Self {
            base_cex,
            ref_x: 0.0,
            ref_y: 0.0,
            cur_x: 0.0,
            cur_y: 0.0,
            cur_angle: 0.0,
            cos_angle: 1.0,
            sin_angle: 0.0,
            cur_style: Style::D,
        }
    }

    fn converted_x(&self, dd: *mut GEDevDesc) -> f64 {
        let rx = self.ref_x + (self.cur_x - self.ref_x) * self.cos_angle - (self.cur_y - self.ref_y) * self.sin_angle;
        // SAFETY: live GEDevDesc.
        unsafe { toDeviceX(rx, GE_INCHES, dd) }
    }

    fn converted_y(&self, dd: *mut GEDevDesc) -> f64 {
        let ry = self.ref_y + (self.cur_y - self.ref_y) * self.cos_angle + (self.cur_x - self.ref_x) * self.sin_angle;
        // SAFETY: live GEDevDesc.
        unsafe { toDeviceY(ry, GE_INCHES, dd) }
    }

    fn move_across(&mut self, dx: f64) {
        self.cur_x += dx;
    }

    fn move_up(&mut self, dy: f64) {
        self.cur_y += dy;
    }

    fn move_to(&mut self, x: f64, y: f64) {
        self.cur_x = x;
        self.cur_y = y;
    }

    fn set_style(&mut self, style: Style, gc: &mut RGeGcontext) {
        gc.cex = match style {
            Style::D | Style::T | Style::D1 | Style::T1 => 1.0 * self.base_cex,
            Style::S | Style::S1 => 0.7 * self.base_cex,
            Style::SS | Style::SS1 => 0.5 * self.base_cex,
        };
        self.cur_style = style;
    }

    fn set_sup_style(&mut self, style: Style, gc: &mut RGeGcontext) {
        let next = match style {
            Style::D | Style::T => Style::S,
            Style::D1 | Style::T1 => Style::S1,
            Style::S | Style::SS => Style::SS,
            Style::S1 | Style::SS1 => Style::SS1,
        };
        self.set_style(next, gc);
    }

    fn set_sub_style(&mut self, style: Style, gc: &mut RGeGcontext) {
        let next = match style {
            Style::D | Style::T | Style::D1 | Style::T1 => Style::S1,
            Style::S | Style::SS | Style::S1 | Style::SS1 => Style::SS1,
        };
        self.set_style(next, gc);
    }

    fn set_num_style(&mut self, style: Style, gc: &mut RGeGcontext) {
        match style {
            Style::D => self.set_style(Style::T, gc),
            Style::D1 => self.set_style(Style::T1, gc),
            _ => self.set_sup_style(style, gc),
        }
    }

    fn set_denom_style(&mut self, style: Style, gc: &mut RGeGcontext) {
        if style > Style::T {
            self.set_style(Style::T1, gc);
        } else {
            self.set_sub_style(style, gc);
        }
    }
}

fn is_compact_style(style: Style) -> bool {
    matches!(style, Style::D1 | Style::T1 | Style::S1 | Style::SS1)
}

#[derive(Clone, Copy, Debug)]
struct BBox {
    height: f64,
    depth: f64,
    width: f64,
    italic: f64,
    simple: bool,
}

impl BBox {
    fn null() -> Self {
        Self { height: 0.0, depth: 0.0, width: 0.0, italic: 0.0, simple: false }
    }

    fn make(height: f64, depth: f64, width: f64) -> Self {
        Self { height, depth, width, italic: 0.0, simple: false }
    }

    fn shift(mut self, shift_v: f64) -> Self {
        self.height += shift_v;
        self.depth -= shift_v;
        self
    }

    fn enlarge(mut self, dh: f64, dd: f64, dw: f64) -> Self {
        self.height += dh;
        self.depth += dd;
        self.width += dw;
        self
    }

    fn combine(mut self, other: BBox) -> Self {
        self.height = self.height.max(other.height);
        self.depth = self.depth.max(other.depth);
        self.width += other.width;
        self.italic = other.italic;
        self.simple = other.simple;
        self
    }

    fn combine_aligned(mut self, other: BBox) -> Self {
        self.height = self.height.max(other.height);
        self.depth = self.depth.max(other.depth);
        self.width = self.width.max(other.width);
        self.italic = 0.0;
        self.simple = false;
        self
    }

    fn combine_offset(mut self, italic1: bool, other: BBox, italic2: bool, xoff: f64, yoff: f64) -> Self {
        let w1 = self.width + if italic1 { self.italic } else { 0.0 };
        let w2 = other.width + if italic2 { other.italic } else { 0.0 };
        self.width = w1.max(w2 + xoff);
        self.height = self.height.max(other.height + yoff);
        self.depth = self.depth.max(other.depth - yoff);
        self.italic = 0.0;
        self.simple = false;
        self
    }
}

// ---------------------------------------------------------------------------
// Device metrics & TeX layout parameters (R: plotmath.c:132-310)
// ---------------------------------------------------------------------------

fn dev_metric_info(chr: i32, gc: &RGeGcontext, dd: *mut GEDevDesc) -> (f64, f64, f64) {
    let mut ascent = 0.0f64;
    let mut descent = 0.0f64;
    let mut width = 0.0f64;
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        if !dd.is_null() {
            let dev = (*dd).dev;
            if !dev.is_null()
                && let Some(mi) = (*dev).metric_info
            {
                mi(chr as c_int, gc, &mut ascent, &mut descent, &mut width, dev);
            }
        }
    }
    (ascent, descent, width)
}

fn from_dev_h(val: f64, dd: *mut GEDevDesc) -> f64 {
    // SAFETY: live GEDevDesc.
    unsafe { fromDeviceHeight(val, GE_INCHES, dd) }
}

fn x_height(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h(dev_metric_info(b'x' as i32, gc, dd).0, dd)
}

fn cap_x_height(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h(dev_metric_info(b'X' as i32, gc, dd).0, dd)
}

fn axis_height(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h(0.5 * dev_metric_info(b'+' as i32, gc, dd).0, dd)
}

fn fig_height(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h(dev_metric_info(b'0' as i32, gc, dd).0, dd)
}

fn desc_depth(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h(dev_metric_info(b'g' as i32, gc, dd).1, dd)
}

fn rule_thickness() -> f64 {
    0.015
}

fn thin_space(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h((1.0 / 6.0) * dev_metric_info(b'M' as i32, gc, dd).2, dd)
}

fn medium_space(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h((2.0 / 9.0) * dev_metric_info(b'M' as i32, gc, dd).2, dd)
}

fn thick_space(gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    from_dev_h((5.0 / 18.0) * dev_metric_info(b'M' as i32, gc, dd).2, dd)
}

#[derive(Clone, Copy)]
enum TexPar {
    Sigma5,
    Sigma8,
    Sigma9,
    Sigma11,
    Sigma12,
    Sigma13,
    Sigma14,
    Sigma15,
    Sigma16,
    Sigma17,
    Sigma18,
    Sigma19,
    Sigma22,
    Xi8,
    Xi9,
    Xi10,
    Xi11,
    Xi12,
    Xi13,
}

// R: plotmath.c:TeX
fn tex_par(which: TexPar, gc: &RGeGcontext, dd: *mut GEDevDesc) -> f64 {
    match which {
        TexPar::Sigma5 => x_height(gc, dd),
        TexPar::Sigma8 => {
            axis_height(gc, dd) + 3.51 * rule_thickness() + 0.15 * cap_x_height(gc, dd) + SUBS * desc_depth(gc, dd)
        }
        TexPar::Sigma9 => axis_height(gc, dd) + 1.51 * rule_thickness() + 0.08333333 * cap_x_height(gc, dd),
        TexPar::Sigma11 => {
            -axis_height(gc, dd) + 3.51 * rule_thickness() + SUBS * fig_height(gc, dd) + 0.344444 * cap_x_height(gc, dd)
        }
        TexPar::Sigma12 => {
            -axis_height(gc, dd)
                + 1.51 * rule_thickness()
                + SUBS * fig_height(gc, dd)
                + 0.08333333 * cap_x_height(gc, dd)
        }
        TexPar::Sigma13 => 0.95 * x_height(gc, dd),
        TexPar::Sigma14 => 0.825 * x_height(gc, dd),
        TexPar::Sigma15 => 0.7 * x_height(gc, dd),
        TexPar::Sigma16 => 0.35 * x_height(gc, dd),
        TexPar::Sigma17 => 0.45 * cap_x_height(gc, dd),
        TexPar::Sigma18 => 0.3861111 * cap_x_height(gc, dd),
        TexPar::Sigma19 => 0.05 * cap_x_height(gc, dd),
        TexPar::Sigma22 => axis_height(gc, dd),
        TexPar::Xi8 => rule_thickness(),
        TexPar::Xi9 | TexPar::Xi10 | TexPar::Xi11 | TexPar::Xi12 | TexPar::Xi13 => 0.15 * cap_x_height(gc, dd),
    }
}

// ---------------------------------------------------------------------------
// Symbol, Operator, Binary, Relation, Accent tables (R: plotmath.c)
// ---------------------------------------------------------------------------

// R: plotmath.c:TranslatedSymbol
fn translated_symbol(name: &str) -> Option<i32> {
    Some(match name {
        "Alpha" => 65,
        "Beta" => 66,
        "Chi" => 67,
        "Delta" => 68,
        "Epsilon" => 69,
        "Phi" => 70,
        "Gamma" => 71,
        "Eta" => 72,
        "Iota" => 73,
        "theta1" | "vartheta" => 74,
        "Kappa" => 75,
        "Lambda" => 76,
        "Mu" => 77,
        "Nu" => 78,
        "Omicron" => 79,
        "Pi" => 80,
        "Theta" => 81,
        "Rho" => 82,
        "Sigma" => 83,
        "Tau" => 84,
        "Upsilon" => 85,
        "sigma1" | "varsigma" | "stigma" => 86,
        "Omega" => 87,
        "Xi" => 88,
        "Psi" => 89,
        "Zeta" => 90,
        "alpha" => 97,
        "beta" => 98,
        "chi" => 99,
        "delta" => 100,
        "epsilon" => 101,
        "phi" => 102,
        "gamma" => 103,
        "eta" => 104,
        "iota" => 105,
        "phi1" | "varphi" => 106,
        "kappa" => 107,
        "lambda" => 108,
        "mu" => 109,
        "nu" => 110,
        "omicron" => 111,
        "pi" => 112,
        "theta" => 113,
        "rho" => 114,
        "sigma" => 115,
        "tau" => 116,
        "upsilon" => 117,
        "omega1" => 118,
        "omega" => 119,
        "xi" => 120,
        "psi" => 121,
        "zeta" => 122,
        "Upsilon1" => 161,
        "minute" => 162,
        "infinity" => 165,
        "degree" => 176,
        "second" => 178,
        "partialdiff" => 182,
        "aleph" => 192,
        "nabla" => 209,
        _ => return None,
    })
}

fn bin_atom(name: &str) -> Option<i32> {
    Some(match name {
        "!" => 0o41,
        "*" => 0o52,
        "+" => 0o53,
        "-" => 0o55,
        "/" => 0o57,
        ":" => 0o72,
        "%+-%" => 0o261,
        "%*%" => 0o264,
        "%/%" => 0o270,
        "%intersection%" => 0o307,
        "%union%" => 0o310,
        "%.%" => 0o327,
        _ => return None,
    })
}

fn rel_atom(name: &str) -> Option<i32> {
    Some(match name {
        "<" => 60,
        "==" => 61,
        ">" => 62,
        "%=~%" => 64,
        "!=" => 185,
        "<=" => 163,
        ">=" => 179,
        "%==%" => 186,
        "%~~%" => 187,
        "%prop%" => 181,
        "%~%" => 126,
        "%<->%" => 171,
        "%<-%" => 172,
        "%up%" => 173,
        "%->%" => 174,
        "%down%" => 175,
        "%<=>%" => 219,
        "%<=%" => 220,
        "%dblup%" => 221,
        "%=>%" => 222,
        "%dbldown%" => 223,
        "%supset%" => 201,
        "%supseteq%" => 202,
        "%notsubset%" => 203,
        "%subset%" => 204,
        "%subseteq%" => 205,
        "%in%" => 206,
        "%notin%" => 207,
        _ => return None,
    })
}

fn op_atom(name: &str) -> Option<i32> {
    Some(match name {
        "prod" => S_PRODUCT,
        "sum" => S_SUM,
        "union" => S_UNION,
        "intersect" => S_INTERSECTION,
        "lim" => N_LIM,
        "liminf" | "limsup" => N_LIMINF,
        "inf" => N_INF,
        "sup" => N_SUP,
        "min" => N_MIN,
        "max" => N_MAX,
        _ => return None,
    })
}

fn accent_code(name: &str) -> Option<i32> {
    Some(match name {
        "hat" => 94,
        "ring" => 176,
        "tilde" => 126,
        "dot" => 215,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Glyph & primitive rendering (R: plotmath.c:882-1210)
// ---------------------------------------------------------------------------

fn using_italics(gc: &RGeGcontext) -> bool {
    gc.fontface == ITALIC_FONT || gc.fontface == BOLD_ITALIC_FONT
}

fn set_font(font: c_int, gc: &mut RGeGcontext) -> c_int {
    let prev = gc.fontface;
    gc.fontface = font;
    prev
}

fn glyph_bbox(chr: i32, gc: &RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let (h, d, w) = dev_metric_info(chr, gc, dd);
    BBox { height: from_dev_h(h, dd), depth: from_dev_h(d, dd), width: from_dev_h(w, dd), italic: 0.0, simple: true }
}

fn render_italic_corr(mut bbox: BBox, draw: bool, mc: &mut MathContext) -> BBox {
    if bbox.italic > 0.0 {
        if draw {
            mc.move_across(bbox.italic);
        }
        bbox.width += bbox.italic;
        bbox.italic = 0.0;
    }
    bbox
}

fn render_gap(gap: f64, draw: bool, mc: &mut MathContext) -> BBox {
    if draw {
        mc.move_across(gap);
    }
    BBox::make(0.0, 0.0, gap)
}

fn render_symbol_char(ascii: i32, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let prev = if ascii == A_HAT || ascii == A_TILDE { set_font(PLAIN_FONT, gc) } else { set_font(SYMBOL_FONT, gc) };
    let bbox = glyph_bbox(ascii, gc, dd);
    if draw {
        let buf = [ascii as u8, 0u8];
        // SAFETY: NUL-terminated stack buffer and live GEDevDesc.
        unsafe {
            GEText(
                mc.converted_x(dd),
                mc.converted_y(dd),
                buf.as_ptr().cast(),
                CE_SYMBOL,
                0.0,
                0.0,
                mc.cur_angle,
                gc,
                dd,
            );
        }
        mc.move_across(bbox.width);
    }
    set_font(prev, gc);
    bbox
}

fn render_char(ascii: i32, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let bbox = glyph_bbox(ascii, gc, dd);
    if draw {
        let mut buf = [0u8; 8];
        if let Some(ch) = char::from_u32(ascii as u32) {
            let s = ch.encode_utf8(&mut buf);
            let len = s.len();
            buf[len] = 0;
        } else {
            buf[0] = ascii as u8;
            buf[1] = 0;
        }
        // SAFETY: NUL-terminated stack buffer and live GEDevDesc.
        unsafe {
            GEText(
                mc.converted_x(dd),
                mc.converted_y(dd),
                buf.as_ptr().cast(),
                CE_NATIVE,
                0.0,
                0.0,
                mc.cur_angle,
                gc,
                dd,
            );
        }
        mc.move_across(bbox.width);
    }
    bbox
}

// R: plotmath.c:RenderSymbolStr
fn render_symbol_str(s: &str, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let mut result = BBox::null();
    let mut last_italic = 0.0;
    let prev_font = gc.fontface;
    let mut font = prev_font;
    for ch in s.chars() {
        if ch.is_ascii_digit() && font != PLAIN_FONT {
            font = PLAIN_FONT;
            set_font(PLAIN_FONT, gc);
        } else if !ch.is_ascii_digit() && font != prev_font {
            font = prev_font;
            set_font(prev_font, gc);
        }
        let code = if ch.is_ascii() { ch as i32 } else { -(ch as i32) };
        let mut g = glyph_bbox(code, gc, dd);
        g.italic = if using_italics(gc) { ITALIC_FACTOR * g.height } else { 0.0 };
        if draw {
            let mut buf = [0u8; 8];
            let enc_s = ch.encode_utf8(&mut buf);
            let len = enc_s.len();
            buf[len] = 0;
            mc.move_across(last_italic);
            // SAFETY: NUL-terminated stack buffer and live GEDevDesc.
            unsafe {
                GEText(
                    mc.converted_x(dd),
                    mc.converted_y(dd),
                    buf.as_ptr().cast(),
                    CE_NATIVE,
                    0.0,
                    0.0,
                    mc.cur_angle,
                    gc,
                    dd,
                );
            }
            mc.move_across(g.width);
        }
        result.width += last_italic;
        result = result.combine(g);
        last_italic = g.italic;
    }
    if font != prev_font {
        set_font(prev_font, gc);
    }
    result.simple = true;
    result
}

// R: plotmath.c:RenderStr
fn render_str(s: &str, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let mut glyph = BBox::null();
    let mut result = BBox::null();
    let mut nc = 0usize;
    let enc = if gc.fontface == SYMBOL_FONT { CE_SYMBOL } else { CE_NATIVE };
    if gc.fontface == SYMBOL_FONT {
        for &b in s.as_bytes() {
            glyph = glyph_bbox(b as i32, gc, dd);
            result = result.combine(glyph);
            nc += 1;
        }
    } else {
        for ch in s.chars() {
            let code = if ch.is_ascii() { ch as i32 } else { -(ch as i32) };
            glyph = glyph_bbox(code, gc, dd);
            result = result.combine(glyph);
            nc += 1;
        }
    }
    let mut buf = [0u8; 4096];
    let bytes = s.as_bytes();
    let len = bytes.len().min(buf.len() - 1);
    buf[..len].copy_from_slice(&bytes[..len]);
    buf[len] = 0;
    if nc > 1 {
        // SAFETY: NUL-terminated stack buffer and live GEDevDesc.
        let wd = unsafe { GEStrWidth(buf.as_ptr().cast(), enc, gc, dd) };
        result.width = from_dev_h(wd, dd);
    }
    if draw {
        // SAFETY: NUL-terminated stack buffer and live GEDevDesc.
        unsafe {
            GEText(mc.converted_x(dd), mc.converted_y(dd), buf.as_ptr().cast(), enc, 0.0, 0.0, mc.cur_angle, gc, dd);
        }
        mc.move_across(result.width);
    }
    result.italic = if using_italics(gc) { ITALIC_FACTOR * glyph.height } else { 0.0 };
    result.simple = true;
    result
}

fn draw_solid_polyline(xs: &mut [f64], ys: &mut [f64], gc: &mut RGeGcontext, dd: *mut GEDevDesc) {
    let saved_lty = gc.lty;
    let saved_lwd = gc.lwd;
    gc.lty = 0; // LTY_SOLID
    if gc.lwd > 1.0 {
        gc.lwd = 1.0;
    }
    // SAFETY: valid slices and live GEDevDesc.
    unsafe { GEPolyline(xs.len() as c_int, xs.as_mut_ptr(), ys.as_mut_ptr(), gc, dd) };
    gc.lty = saved_lty;
    gc.lwd = saved_lwd;
}

// ---------------------------------------------------------------------------
// Recursive plotmath layout & rendering (R: plotmath.c:1133-3055)
// ---------------------------------------------------------------------------

fn render_offset_element(
    expr: &MathExpr,
    x: f64,
    y: f64,
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    if draw {
        mc.cur_x += x;
        mc.cur_y += y;
    }
    let mut bbox = render_element(expr, draw, mc, gc, dd);
    bbox.width += x;
    bbox.height += y;
    bbox.depth -= y;
    mc.cur_x = saved_x;
    mc.cur_y = saved_y;
    bbox
}

fn render_dots(name: &str, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let bbox = render_symbol_char(S_ELLIPSIS, false, mc, gc, dd);
    if name == "cdots" || name == "..." {
        let shift = axis_height(gc, dd) - 0.5 * bbox.height;
        if draw {
            mc.move_up(shift);
            render_symbol_char(S_ELLIPSIS, true, mc, gc, dd);
            mc.move_up(-shift);
        }
        bbox.shift(shift)
    } else {
        if draw {
            render_symbol_char(S_ELLIPSIS, true, mc, gc, dd);
        }
        bbox
    }
}

fn render_atom(expr: &MathExpr, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    match expr {
        MathExpr::Sym(name) => {
            if matches!(name.as_str(), "cdots" | "..." | "ldots") {
                render_dots(name, draw, mc, gc, dd)
            } else if let Some(code) = translated_symbol(name) {
                render_symbol_char(code, draw, mc, gc, dd)
            } else {
                render_symbol_str(name, draw, mc, gc, dd)
            }
        }
        MathExpr::Num(s) => {
            let prev = set_font(PLAIN_FONT, gc);
            let bbox = render_str(s, draw, mc, gc, dd);
            set_font(prev, gc);
            bbox
        }
        MathExpr::Str(s) => render_str(s, draw, mc, gc, dd),
        _ => BBox::null(),
    }
}

fn render_slash(draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let depth = 0.5 * tex_par(TexPar::Sigma22, gc, dd);
    let height = cap_x_height(gc, dd) + 0.5 * tex_par(TexPar::Sigma22, gc, dd);
    let width = 0.5 * x_height(gc, dd);
    if draw {
        mc.move_across(0.5 * width);
        mc.move_up(-depth);
        let x0 = mc.converted_x(dd);
        let y0 = mc.converted_y(dd);
        mc.move_across(width);
        mc.move_up(depth + height);
        let x1 = mc.converted_x(dd);
        let y1 = mc.converted_y(dd);
        mc.move_up(-height);
        draw_solid_polyline(&mut [x0, x1], &mut [y0, y1], gc, dd);
        mc.move_across(0.5 * width);
    }
    BBox::make(height, depth, 2.0 * width)
}

fn render_bin(
    op: i32,
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.len() == 2 {
        if op == S_ASTERISKMATH {
            let bbox = render_element(&args[0], draw, mc, gc, dd);
            let bbox = render_italic_corr(bbox, draw, mc);
            bbox.combine(render_element(&args[1], draw, mc, gc, dd))
        } else if op == S_SLASH {
            let bbox = render_element(&args[0], draw, mc, gc, dd);
            let bbox = render_italic_corr(bbox, draw, mc);
            let bbox = bbox.combine(render_slash(draw, mc, gc, dd));
            bbox.combine(render_element(&args[1], draw, mc, gc, dd))
        } else {
            let gap = if mc.cur_style > Style::S { medium_space(gc, dd) } else { 0.0 };
            let bbox = render_element(&args[0], draw, mc, gc, dd);
            let bbox = render_italic_corr(bbox, draw, mc);
            let bbox = bbox.combine(render_gap(gap, draw, mc));
            let bbox = bbox.combine(render_symbol_char(op, draw, mc, gc, dd));
            let bbox = bbox.combine(render_gap(gap, draw, mc));
            bbox.combine(render_element(&args[1], draw, mc, gc, dd))
        }
    } else if args.len() == 1 {
        let gap = if mc.cur_style > Style::S { thin_space(gc, dd) } else { 0.0 };
        let bbox = render_symbol_char(op, draw, mc, gc, dd);
        let bbox = bbox.combine(render_gap(gap, draw, mc));
        bbox.combine(render_element(&args[0], draw, mc, gc, dd))
    } else {
        BBox::null()
    }
}

// R: plotmath.c:RenderSub
fn render_sub(args: &[MathExpr], draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    if args.len() < 2 {
        return BBox::null();
    }
    let style = mc.cur_style;
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let body_bbox = render_element(&args[0], draw, mc, gc, dd);
    let body_bbox = render_italic_corr(body_bbox, draw, mc);
    let mut v = if body_bbox.simple { 0.0 } else { body_bbox.depth + tex_par(TexPar::Sigma19, gc, dd) };
    let s16 = tex_par(TexPar::Sigma16, gc, dd);
    mc.set_sub_style(style, gc);
    let sub_bbox = render_element(&args[1], false, mc, gc, dd);
    v = v.max(s16).max(sub_bbox.height - 0.8 * tex_par(TexPar::Sigma5, gc, dd));
    let sub_bbox = render_offset_element(&args[1], 0.0, -v, draw, mc, gc, dd);
    let body_bbox = body_bbox.combine(sub_bbox);
    mc.set_style(style, gc);
    if draw {
        mc.move_to(saved_x + body_bbox.width, saved_y);
    }
    body_bbox
}

// R: plotmath.c:RenderSup
fn render_sup(args: &[MathExpr], draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    if args.len() < 2 {
        return BBox::null();
    }
    let (body, sub_opt) = match &args[0] {
        MathExpr::Call(head, sub_args) if head.name_match("[") && sub_args.len() >= 2 => {
            (&sub_args[0], Some(&sub_args[1]))
        }
        other => (other, None),
    };
    let sup = &args[1];
    let style = mc.cur_style;
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let body_bbox = render_element(body, draw, mc, gc, dd);
    let delta = body_bbox.italic;
    let mut body_bbox = render_italic_corr(body_bbox, draw, mc);
    let width = body_bbox.width;
    let (mut u, mut v) = if body_bbox.simple {
        (0.0, 0.0)
    } else {
        (body_bbox.height - tex_par(TexPar::Sigma18, gc, dd), body_bbox.depth + tex_par(TexPar::Sigma19, gc, dd))
    };
    let theta = tex_par(TexPar::Xi8, gc, dd);
    let s5 = tex_par(TexPar::Sigma5, gc, dd);
    let s17 = tex_par(TexPar::Sigma17, gc, dd);
    let p = if style == Style::D {
        tex_par(TexPar::Sigma13, gc, dd)
    } else if is_compact_style(style) {
        tex_par(TexPar::Sigma15, gc, dd)
    } else {
        tex_par(TexPar::Sigma14, gc, dd)
    };
    mc.set_sup_style(style, gc);
    let sup_bbox = render_element(sup, false, mc, gc, dd);
    u = u.max(p).max(sup_bbox.depth + 0.25 * s5);

    if let Some(sub) = sub_opt {
        mc.set_sub_style(style, gc);
        let sub_bbox = render_element(sub, false, mc, gc, dd);
        v = v.max(s17);
        if (u - sup_bbox.depth) - (sub_bbox.height - v) < 4.0 * theta {
            let psi = 0.8 * s5 - (u - sup_bbox.depth);
            if psi > 0.0 {
                u += psi;
                v -= psi;
            }
        }
        if draw {
            mc.move_to(saved_x, saved_y);
        }
        let sub_bbox = render_offset_element(sub, width, -v, draw, mc, gc, dd);
        if draw {
            mc.move_to(saved_x, saved_y);
        }
        mc.set_sup_style(style, gc);
        let sup_bbox = render_offset_element(sup, width + delta, u, draw, mc, gc, dd);
        body_bbox = body_bbox.combine_aligned(sub_bbox).combine_aligned(sup_bbox);
    } else {
        let sup_bbox = render_offset_element(sup, 0.0, u, draw, mc, gc, dd);
        body_bbox = body_bbox.combine(sup_bbox);
    }
    if draw {
        mc.move_to(saved_x + body_bbox.width, saved_y);
    }
    mc.set_style(style, gc);
    body_bbox
}

// R: plotmath.c:RenderBar
fn render_bar(args: &[MathExpr], draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let bbox = render_element(&args[0], draw, mc, gc, dd);
    let accent_gap = ACCENT_GAP * cap_x_height(gc, dd);
    if draw {
        mc.move_to(saved_x + bbox.italic, saved_y + bbox.height + accent_gap);
        let x0 = mc.converted_x(dd);
        let y0 = mc.converted_y(dd);
        mc.move_across(bbox.width);
        let x1 = mc.converted_x(dd);
        let y1 = mc.converted_y(dd);
        draw_solid_polyline(&mut [x0, x1], &mut [y0, y1], gc, dd);
        mc.move_to(saved_x + bbox.width, saved_y);
    }
    bbox.enlarge(accent_gap, 0.0, 0.0)
}

// R: plotmath.c:RenderWideHat
fn render_wide_hat(
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let bbox = render_element(&args[0], draw, mc, gc, dd);
    let accent_gap = ACCENT_GAP * cap_x_height(gc, dd);
    let hat_height = HAT_HEIGHT * cap_x_height(gc, dd);
    let total_width = bbox.width + bbox.italic;
    if draw {
        mc.move_to(saved_x, saved_y + bbox.height + accent_gap);
        let x0 = mc.converted_x(dd);
        let y0 = mc.converted_y(dd);
        mc.move_across(0.5 * total_width);
        mc.move_up(hat_height);
        let x1 = mc.converted_x(dd);
        let y1 = mc.converted_y(dd);
        mc.move_across(0.5 * total_width);
        mc.move_up(-hat_height);
        let x2 = mc.converted_x(dd);
        let y2 = mc.converted_y(dd);
        draw_solid_polyline(&mut [x0, x1, x2], &mut [y0, y1, y2], gc, dd);
        mc.move_to(saved_x + bbox.width, saved_y);
    }
    bbox.enlarge(accent_gap + hat_height, 0.0, 0.0)
}

// R: plotmath.c:RenderWideTilde
fn render_wide_tilde(
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let bbox = render_element(&args[0], draw, mc, gc, dd);
    let total_width = bbox.width + bbox.italic;
    let accent_gap = ACCENT_GAP * cap_x_height(gc, dd);
    let hat_height = 0.5 * HAT_HEIGHT * cap_x_height(gc, dd);
    if draw {
        const NTILDE: usize = 8;
        const DELTA: f64 = 0.05;
        let delta = total_width * (1.0 - 2.0 * DELTA) / NTILDE as f64;
        let start = DELTA * total_width;
        let c = std::f64::consts::TAU / NTILDE as f64;
        let mut xs = [0.0f64; NTILDE + 3];
        let mut ys = [0.0f64; NTILDE + 3];
        let base_x = saved_x;
        let base_y = saved_y + bbox.height + accent_gap;
        mc.move_to(base_x, base_y);
        xs[0] = mc.converted_x(dd);
        ys[0] = mc.converted_y(dd);
        for i in 0..=NTILDE {
            mc.move_to(base_x + start + i as f64 * delta, base_y + 0.5 * hat_height * ((c * i as f64).sin() + 1.0));
            xs[i + 1] = mc.converted_x(dd);
            ys[i + 1] = mc.converted_y(dd);
        }
        mc.move_to(base_x + total_width, base_y + hat_height);
        xs[NTILDE + 2] = mc.converted_x(dd);
        ys[NTILDE + 2] = mc.converted_y(dd);
        draw_solid_polyline(&mut xs, &mut ys, gc, dd);
        mc.move_to(saved_x + total_width, saved_y);
    }
    BBox::make(bbox.height + accent_gap + hat_height, bbox.depth, total_width)
}

// R: plotmath.c:RenderAccent
fn render_accent(
    code: i32,
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let body_bbox = render_element(&args[0], false, mc, gc, dd);
    let italic = body_bbox.italic;
    let accent_bbox = if code == 176 || code == 215 {
        render_symbol_char(code, false, mc, gc, dd)
    } else {
        render_char(code, false, mc, gc, dd)
    };
    let width = (body_bbox.width + body_bbox.italic).max(accent_bbox.width);
    let xoff = 0.5 * (width - body_bbox.width);
    let body_bbox = render_gap(xoff, draw, mc)
        .combine(render_element(&args[0], draw, mc, gc, dd))
        .combine(render_gap(xoff, draw, mc));
    mc.move_to(saved_x, saved_y);
    let xoff = 0.5 * (width - accent_bbox.width) + 0.9 * italic;
    let yoff = body_bbox.height + accent_bbox.depth + 0.1 * cap_x_height(gc, dd);
    if draw {
        mc.move_to(saved_x + xoff, saved_y + yoff);
        if code == 176 || code == 215 {
            render_symbol_char(code, true, mc, gc, dd);
        } else {
            render_char(code, true, mc, gc, dd);
        }
    }
    let body_bbox = body_bbox.combine_offset(false, accent_bbox, false, xoff, yoff);
    if draw {
        mc.move_to(saved_x + width, saved_y);
    }
    body_bbox
}

// R: plotmath.c:RenderFraction
fn render_fraction(
    args: &[MathExpr],
    rule: bool,
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.len() < 2 {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let style = mc.cur_style;
    mc.set_num_style(style, gc);
    let num_bbox = render_italic_corr(render_element(&args[0], false, mc, gc, dd), false, mc);
    mc.set_denom_style(style, gc);
    let denom_bbox = render_italic_corr(render_element(&args[1], false, mc, gc, dd), false, mc);
    mc.set_style(style, gc);

    let width = num_bbox.width.max(denom_bbox.width);
    let (n_hshift, d_hshift) = if num_bbox.width > denom_bbox.width {
        (0.0, (num_bbox.width - denom_bbox.width) / 2.0)
    } else {
        ((denom_bbox.width - num_bbox.width) / 2.0, 0.0)
    };
    let a = tex_par(TexPar::Sigma22, gc, dd);
    let theta = tex_par(TexPar::Xi8, gc, dd);
    let (mut u, mut v, phi) = if style > Style::T {
        (tex_par(TexPar::Sigma8, gc, dd), tex_par(TexPar::Sigma11, gc, dd), 3.0 * theta)
    } else {
        (tex_par(TexPar::Sigma9, gc, dd), tex_par(TexPar::Sigma12, gc, dd), theta)
    };
    let delta = (u - num_bbox.depth) - (a + 0.5 * theta);
    if delta < phi {
        u += phi - delta;
    }
    let delta = (a + 0.5 * theta) - (denom_bbox.height - v);
    if delta < phi {
        v += phi - delta;
    }

    mc.move_to(saved_x, saved_y);
    mc.set_num_style(style, gc);
    let num_bbox = render_offset_element(&args[0], n_hshift, u, draw, mc, gc, dd);
    mc.move_to(saved_x, saved_y);
    mc.set_denom_style(style, gc);
    let denom_bbox = render_offset_element(&args[1], d_hshift, -v, draw, mc, gc, dd);
    mc.set_style(style, gc);

    if draw {
        if rule {
            mc.move_to(saved_x, saved_y);
            mc.move_up(axis_height(gc, dd));
            let x0 = mc.converted_x(dd);
            let y0 = mc.converted_y(dd);
            mc.move_across(width);
            let x1 = mc.converted_x(dd);
            let y1 = mc.converted_y(dd);
            draw_solid_polyline(&mut [x0, x1], &mut [y0, y1], gc, dd);
            mc.move_up(-axis_height(gc, dd));
        }
        mc.move_to(saved_x + width, saved_y);
    }
    num_bbox.combine_aligned(denom_bbox)
}

// R: plotmath.c:RenderUnderline
fn render_underline(
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let width = render_italic_corr(render_element(&args[0], false, mc, gc, dd), false, mc).width;
    mc.move_to(saved_x, saved_y);
    let bbox = render_element(&args[0], draw, mc, gc, dd);
    let adepth = 0.1 * cap_x_height(gc, dd);
    let depth = bbox.depth + adepth;
    if draw {
        mc.move_to(saved_x, saved_y - depth);
        let x0 = mc.converted_x(dd);
        let y0 = mc.converted_y(dd);
        mc.move_across(width);
        let x1 = mc.converted_x(dd);
        let y1 = mc.converted_y(dd);
        draw_solid_polyline(&mut [x0, x1], &mut [y0, y1], gc, dd);
        mc.move_to(saved_x + width, saved_y);
    }
    bbox.enlarge(0.0, adepth, 0.0)
}

// R: plotmath.c:RenderOpSymbol & RenderOp
fn render_op_symbol(
    name: &str,
    op_id: i32,
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if matches!(op_id, S_SUM | S_PRODUCT | S_UNION | S_INTERSECTION) {
        if mc.cur_style > Style::T {
            let saved_cex = gc.cex;
            gc.cex *= OPERATOR_SYMBOL_MAG;
            let mut bbox = render_symbol_char(op_id, false, mc, gc, dd);
            let shift = 0.5 * (bbox.height - bbox.depth) - tex_par(TexPar::Sigma22, gc, dd);
            if draw {
                mc.move_up(-shift);
                bbox = render_symbol_char(op_id, true, mc, gc, dd);
                mc.move_up(shift);
            }
            gc.cex = saved_cex;
            bbox.shift(-shift)
        } else {
            render_symbol_char(op_id, draw, mc, gc, dd)
        }
    } else {
        let prev = set_font(PLAIN_FONT, gc);
        let bbox = render_str(name, draw, mc, gc, dd);
        set_font(prev, gc);
        bbox
    }
}

fn render_op(
    name: &str,
    op_id: i32,
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let style = mc.cur_style;
    let mut op_bbox = render_op_symbol(name, op_id, false, mc, gc, dd);
    let mut width = op_bbox.width;
    let mut lower_bbox = BBox::null();
    let mut upper_bbox = BBox::null();
    let mut lvshift = 0.0;
    let mut uvshift = 0.0;
    if args.len() > 1 {
        mc.set_sub_style(style, gc);
        lower_bbox = render_element(&args[1], false, mc, gc, dd);
        mc.set_style(style, gc);
        width = width.max(lower_bbox.width);
        lvshift = tex_par(TexPar::Xi10, gc, dd).max(tex_par(TexPar::Xi12, gc, dd) - lower_bbox.height);
        lvshift += op_bbox.depth + lower_bbox.height;
    }
    if args.len() > 2 {
        mc.set_sup_style(style, gc);
        upper_bbox = render_element(&args[2], false, mc, gc, dd);
        mc.set_style(style, gc);
        width = width.max(upper_bbox.width);
        uvshift = tex_par(TexPar::Xi9, gc, dd).max(tex_par(TexPar::Xi11, gc, dd) - upper_bbox.depth);
        uvshift += op_bbox.height + upper_bbox.depth;
    }
    let hshift = 0.5 * (width - op_bbox.width);
    op_bbox = render_gap(hshift, draw, mc).combine(render_op_symbol(name, op_id, draw, mc, gc, dd));
    mc.move_to(saved_x, saved_y);
    if args.len() > 1 {
        mc.set_sub_style(style, gc);
        let hshift = 0.5 * (width - lower_bbox.width);
        lower_bbox = render_offset_element(&args[1], hshift, -lvshift, draw, mc, gc, dd);
        mc.set_style(style, gc);
        op_bbox = op_bbox.combine_aligned(lower_bbox);
        mc.move_to(saved_x, saved_y);
    }
    if args.len() > 2 {
        mc.set_sup_style(style, gc);
        let hshift = 0.5 * (width - upper_bbox.width);
        upper_bbox = render_offset_element(&args[2], hshift, uvshift, draw, mc, gc, dd);
        mc.set_style(style, gc);
        op_bbox = op_bbox.combine_aligned(upper_bbox);
        mc.move_to(saved_x, saved_y);
    }
    let pad = tex_par(TexPar::Xi13, gc, dd);
    op_bbox = op_bbox.enlarge(pad, pad, 0.0);
    if draw {
        mc.move_across(width);
    }
    op_bbox = op_bbox.combine(render_gap(thin_space(gc, dd), draw, mc));
    let body_bbox = render_element(&args[0], draw, mc, gc, dd);
    op_bbox.combine(body_bbox)
}

// R: plotmath.c:RenderInt
fn render_int(args: &[MathExpr], draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let style = mc.cur_style;
    let int_sym = |d: bool, mc: &mut MathContext, gc: &mut RGeGcontext| -> BBox {
        if mc.cur_style > Style::T {
            let saved_cex = gc.cex;
            gc.cex *= OPERATOR_SYMBOL_MAG;
            let mut b = render_symbol_char(S_INTEGRAL, false, mc, gc, dd);
            let shift = 0.5 * (b.height - b.depth) - tex_par(TexPar::Sigma22, gc, dd);
            if d {
                mc.move_up(-shift);
                b = render_symbol_char(S_INTEGRAL, true, mc, gc, dd);
                mc.move_up(shift);
            }
            gc.cex = saved_cex;
            b.shift(-shift)
        } else {
            render_symbol_char(S_INTEGRAL, d, mc, gc, dd)
        }
    };
    let mut op_bbox = int_sym(draw, mc, gc);
    let saved_after_int = mc.cur_x;
    let mut limit_w = 0.0f64;
    if args.len() > 1 {
        mc.set_sub_style(style, gc);
        let b = render_offset_element(&args[1], 0.0, -op_bbox.depth, draw, mc, gc, dd);
        mc.set_style(style, gc);
        limit_w = limit_w.max(b.width);
        op_bbox.depth = op_bbox.depth.max(b.depth);
        mc.move_to(saved_after_int, saved_y);
    }
    if args.len() > 2 {
        mc.set_sup_style(style, gc);
        let b = render_offset_element(&args[2], 0.0, op_bbox.height, draw, mc, gc, dd);
        mc.set_style(style, gc);
        limit_w = limit_w.max(b.width);
        op_bbox.height = op_bbox.height.max(b.height);
        mc.move_to(saved_after_int, saved_y);
    }
    op_bbox.width += limit_w;
    if draw {
        mc.move_to(saved_x + op_bbox.width, saved_y);
    }
    op_bbox = op_bbox.combine(render_gap(thin_space(gc, dd), draw, mc));
    op_bbox.combine(render_element(&args[0], draw, mc, gc, dd))
}

// R: plotmath.c:RenderRadical
fn render_radical(
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.is_empty() {
        return BBox::null();
    }
    let body_bbox = render_element(&args[0], false, mc, gc, dd);
    let rad_bbox = render_symbol_char(S_RADICAL, false, mc, gc, dd);
    let gap = RADICAL_GAP * cap_x_height(gc, dd);
    let space = RADICAL_SPACE * cap_x_height(gc, dd);
    let saved_x = mc.cur_x;
    let saved_y = mc.cur_y;
    let mut bbox = BBox::make(body_bbox.height + gap, body_bbox.depth, rad_bbox.width + body_bbox.width + 2.0 * space);
    if draw {
        render_symbol_char(S_RADICAL, true, mc, gc, dd);
        mc.move_across(space);
        render_element(&args[0], true, mc, gc, dd);
        let x0 = {
            mc.move_to(saved_x + rad_bbox.width, saved_y + body_bbox.height + gap);
            mc.converted_x(dd)
        };
        let y0 = mc.converted_y(dd);
        mc.move_across(body_bbox.width + 2.0 * space);
        let x1 = mc.converted_x(dd);
        let y1 = mc.converted_y(dd);
        draw_solid_polyline(&mut [x0, x1], &mut [y0, y1], gc, dd);
        mc.move_to(saved_x + bbox.width, saved_y);
    }
    if args.len() > 1 {
        let style = mc.cur_style;
        mc.set_sup_style(style, gc);
        let root_bbox = render_element(&args[1], false, mc, gc, dd);
        mc.set_style(style, gc);
        bbox.height = bbox.height.max(root_bbox.height + 0.5 * body_bbox.height);
    }
    bbox
}

// R: plotmath.c:RenderRel
fn render_rel(
    op: i32,
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if args.len() != 2 {
        return BBox::null();
    }
    let gap = if mc.cur_style > Style::S { thick_space(gc, dd) } else { 0.0 };
    let bbox = render_element(&args[0], draw, mc, gc, dd);
    let bbox = render_italic_corr(bbox, draw, mc);
    let bbox = bbox.combine(render_gap(gap, draw, mc));
    let bbox = bbox.combine(render_symbol_char(op, draw, mc, gc, dd));
    let bbox = bbox.combine(render_gap(gap, draw, mc));
    bbox.combine(render_element(&args[1], draw, mc, gc, dd))
}

// R: plotmath.c:RenderCommaList
fn render_comma_list(
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    let mut bbox = BBox::null();
    let small = 0.4 * thin_space(gc, dd);
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            bbox = bbox.combine(render_symbol_char(S_COMMA, draw, mc, gc, dd));
            bbox = bbox.combine(render_symbol_char(S_SPACE, draw, mc, gc, dd));
        }
        if arg.name_match("...") {
            bbox = bbox.combine(render_symbol_char(S_ELLIPSIS, draw, mc, gc, dd));
            bbox = bbox.combine(render_gap(small, draw, mc));
        } else {
            bbox = bbox.combine(render_element(arg, draw, mc, gc, dd));
        }
    }
    bbox
}

fn render_delimiter(delim: i32, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    let saved_cex = gc.cex;
    gc.cex *= DELIM_SYMBOL_MAG;
    let bbox = render_symbol_char(delim, draw, mc, gc, dd);
    gc.cex = saved_cex;
    bbox
}

// R: plotmath.c:RenderFormula
fn render_formula(
    head: &MathExpr,
    args: &[MathExpr],
    draw: bool,
    mc: &mut MathContext,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> BBox {
    if let Some(name) = head.as_sym() {
        if name == "~" {
            return match args.len() {
                1 => render_symbol_char(S_SPACE, draw, mc, gc, dd).combine(render_element(&args[0], draw, mc, gc, dd)),
                2 => render_element(&args[0], draw, mc, gc, dd)
                    .combine(render_symbol_char(S_SPACE, draw, mc, gc, dd))
                    .combine(render_element(&args[1], draw, mc, gc, dd)),
                _ => BBox::null(),
            };
        }
        if let Some(op) = bin_atom(name) {
            return render_bin(op, args, draw, mc, gc, dd);
        }
        if name == "^" {
            return render_sup(args, draw, mc, gc, dd);
        }
        if name == "[" {
            return render_sub(args, draw, mc, gc, dd);
        }
        if name == "widetilde" {
            return render_wide_tilde(args, draw, mc, gc, dd);
        }
        if name == "widehat" {
            return render_wide_hat(args, draw, mc, gc, dd);
        }
        if name == "bar" || name == "widebar" {
            return render_bar(args, draw, mc, gc, dd);
        }
        if let Some(code) = accent_code(name) {
            return render_accent(code, args, draw, mc, gc, dd);
        }
        if name == "over" || name == "frac" {
            return render_fraction(args, true, draw, mc, gc, dd);
        }
        if name == "underline" {
            return render_underline(args, draw, mc, gc, dd);
        }
        if name == "atop" {
            return render_fraction(args, false, draw, mc, gc, dd);
        }
        if name == "(" && !args.is_empty() {
            let bbox = render_delimiter(S_PARENLEFT, draw, mc, gc, dd);
            let bbox = bbox.combine(render_element(&args[0], draw, mc, gc, dd));
            let bbox = render_italic_corr(bbox, draw, mc);
            return bbox.combine(render_delimiter(S_PARENRIGHT, draw, mc, gc, dd));
        }
        if name == "integral" {
            return render_int(args, draw, mc, gc, dd);
        }
        if let Some(op_id) = op_atom(name) {
            return render_op(name, op_id, args, draw, mc, gc, dd);
        }
        if name == "sqrt" || name == "root" {
            return render_radical(args, draw, mc, gc, dd);
        }
        if name == "{" && !args.is_empty() {
            return render_element(&args[0], draw, mc, gc, dd);
        }
        if let Some(op) = rel_atom(name) {
            return render_rel(op, args, draw, mc, gc, dd);
        }
        if name == "bold" && !args.is_empty() {
            let prev = set_font(BOLD_FONT, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            set_font(prev, gc);
            return b;
        }
        if (name == "italic" || name == "math") && !args.is_empty() {
            let prev = set_font(ITALIC_FONT, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            set_font(prev, gc);
            return b;
        }
        if name == "plain" && !args.is_empty() {
            let prev = set_font(PLAIN_FONT, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            set_font(prev, gc);
            return b;
        }
        if name == "symbol" && !args.is_empty() {
            let prev = set_font(SYMBOL_FONT, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            set_font(prev, gc);
            return b;
        }
        if (name == "bolditalic" || name == "boldmath") && !args.is_empty() {
            let prev = set_font(BOLD_ITALIC_FONT, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            set_font(prev, gc);
            return b;
        }
        if matches!(name, "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle") && !args.is_empty() {
            let prev = mc.cur_style;
            let next = match name {
                "displaystyle" => Style::D,
                "textstyle" => Style::T,
                "scriptstyle" => Style::S,
                _ => Style::SS,
            };
            mc.set_style(next, gc);
            let b = render_element(&args[0], draw, mc, gc, dd);
            mc.set_style(prev, gc);
            return b;
        }
        if (name == "phantom" || name == "vphantom") && !args.is_empty() {
            let mut b = render_element(&args[0], false, mc, gc, dd);
            if name == "vphantom" {
                b.width = 0.0;
                b.italic = 0.0;
            } else {
                render_gap(b.width, draw, mc);
            }
            return b;
        }
        if name == "paste" {
            let mut bbox = BBox::null();
            for (i, arg) in args.iter().enumerate() {
                bbox = bbox.combine(render_element(arg, draw, mc, gc, dd));
                if i + 1 != args.len() {
                    bbox = render_italic_corr(bbox, draw, mc);
                }
            }
            return bbox;
        }
        if name == "list" {
            return render_comma_list(args, draw, mc, gc, dd);
        }
    }
    // RenderExpression: general function call f(a, b, ...)
    let bbox = if let Some(name) = head.as_sym() {
        if let Some(code) = translated_symbol(name) {
            render_symbol_char(code, draw, mc, gc, dd)
        } else {
            render_str(name, draw, mc, gc, dd)
        }
    } else {
        render_element(head, draw, mc, gc, dd)
    };
    let bbox = render_italic_corr(bbox, draw, mc);
    let bbox = bbox.combine(render_delimiter(S_PARENLEFT, draw, mc, gc, dd));
    let bbox = bbox.combine(render_comma_list(args, draw, mc, gc, dd));
    let bbox = render_italic_corr(bbox, draw, mc);
    bbox.combine(render_delimiter(S_PARENRIGHT, draw, mc, gc, dd))
}

fn render_element(expr: &MathExpr, draw: bool, mc: &mut MathContext, gc: &mut RGeGcontext, dd: *mut GEDevDesc) -> BBox {
    if expr.is_call()
        && let MathExpr::Call(head, args) = expr
    {
        render_formula(head, args, draw, mc, gc, dd)
    } else {
        render_atom(expr, draw, mc, gc, dd)
    }
}

// ---------------------------------------------------------------------------
// Public C API entry points (R: plotmath.c:3061-3237)
// ---------------------------------------------------------------------------

/// `GEExpressionWidth(expr, gc, dd)`.
// R: plotmath.c:GEExpressionWidth
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEExpressionWidth(expr: Sexp, gc: *const RGeGcontext, dd: *mut GEDevDesc) -> c_double {
    if expr.is_null() || gc.is_null() || dd.is_null() {
        return 0.0;
    }
    let ast = extract_ast(expr);
    // SAFETY: `gc` is non-null.
    let mut g = unsafe { *gc };
    let mut mc = MathContext::new(g.cex);
    set_font(PLAIN_FONT, &mut g);
    let bbox = render_element(&ast, false, &mut mc, &mut g, dd);
    // SAFETY: live GEDevDesc.
    unsafe { toDeviceWidth(bbox.width, GE_INCHES, dd).abs() }
}

/// `GEExpressionHeight(expr, gc, dd)`.
// R: plotmath.c:GEExpressionHeight
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEExpressionHeight(expr: Sexp, gc: *const RGeGcontext, dd: *mut GEDevDesc) -> c_double {
    if expr.is_null() || gc.is_null() || dd.is_null() {
        return 0.0;
    }
    let ast = extract_ast(expr);
    // SAFETY: `gc` is non-null.
    let mut g = unsafe { *gc };
    let mut mc = MathContext::new(g.cex);
    set_font(PLAIN_FONT, &mut g);
    let bbox = render_element(&ast, false, &mut mc, &mut g, dd);
    // SAFETY: live GEDevDesc.
    unsafe { toDeviceHeight(bbox.height + bbox.depth, GE_INCHES, dd).abs() }
}

/// `GEExpressionMetric(expr, gc, ascent, descent, width, dd)`.
// R: plotmath.c:GEExpressionMetric
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEExpressionMetric(
    expr: Sexp,
    gc: *const RGeGcontext,
    ascent: *mut c_double,
    descent: *mut c_double,
    width: *mut c_double,
    dd: *mut GEDevDesc,
) {
    if !ascent.is_null() {
        // SAFETY: caller's output pointer.
        unsafe { *ascent = 0.0 };
    }
    if !descent.is_null() {
        // SAFETY: caller's output pointer.
        unsafe { *descent = 0.0 };
    }
    if !width.is_null() {
        // SAFETY: caller's output pointer.
        unsafe { *width = 0.0 };
    }
    if expr.is_null() || gc.is_null() || dd.is_null() {
        return;
    }
    let ast = extract_ast(expr);
    // SAFETY: `gc` is non-null.
    let mut g = unsafe { *gc };
    let mut mc = MathContext::new(g.cex);
    set_font(PLAIN_FONT, &mut g);
    let bbox = render_element(&ast, false, &mut mc, &mut g, dd);
    // SAFETY: caller's output pointers and live GEDevDesc.
    unsafe {
        if !width.is_null() {
            *width = toDeviceWidth(bbox.width, GE_INCHES, dd).abs();
        }
        if !ascent.is_null() {
            *ascent = toDeviceHeight(bbox.height, GE_INCHES, dd).abs();
        }
        if !descent.is_null() {
            *descent = toDeviceHeight(bbox.depth, GE_INCHES, dd).abs();
        }
    }
}

/// `GEMathText(x, y, expr, xc, yc, rot, gc, dd)`.
// R: plotmath.c:GEMathText
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn GEMathText(
    x: c_double,
    y: c_double,
    expr: Sexp,
    xc: c_double,
    yc: c_double,
    rot: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if expr.is_null() || gc.is_null() || dd.is_null() || !x.is_finite() || !y.is_finite() {
        return;
    }
    let ast = extract_ast(expr);
    // SAFETY: `gc` is non-null.
    let mut g = unsafe { *gc };
    let (a, d, w) = dev_metric_info(b'M' as i32, &g, dd);
    if a == 0.0 && d == 0.0 && w == 0.0 {
        return;
    }
    let mut mc = MathContext::new(g.cex);
    // SAFETY: live GEDevDesc.
    mc.ref_x = unsafe { fromDeviceX(x, GE_INCHES, dd) };
    // SAFETY: live GEDevDesc.
    mc.ref_y = unsafe { fromDeviceY(y, GE_INCHES, dd) };
    mc.cur_x = mc.ref_x;
    mc.cur_y = mc.ref_y;
    mc.cur_angle = rot;
    let rad = rot * std::f64::consts::PI / 180.0;
    mc.cos_angle = rad.cos();
    mc.sin_angle = rad.sin();
    set_font(PLAIN_FONT, &mut g);
    let bbox = render_element(&ast, false, &mut mc, &mut g, dd);
    let hadj = if xc.is_finite() { xc } else { 0.5 };
    let vadj = if yc.is_finite() { yc } else { 0.5 };
    mc.cur_x = mc.ref_x - hadj * bbox.width;
    mc.cur_y = mc.ref_y - vadj * (bbox.height + bbox.depth) + bbox.depth;
    let _ = render_element(&ast, true, &mut mc, &mut g, dd);
}
