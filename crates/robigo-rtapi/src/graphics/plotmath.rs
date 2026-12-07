//! Plotmath expression AST extraction, recursive bounding-box layout, and
//! rendering (`R-4.6.2/src/main/plotmath.c`): `GEExpressionWidth`,
//! `GEExpressionHeight`, `GEMathText`.
//!
//! Safety (S10): `enter_leaf` is used strictly to read the `SEXP` into a
//! pure-Rust `MathNode` AST with no device callbacks invoked inside
//! `enter_leaf`. All measurement and drawing callbacks (`GEStrWidth`,
//! `GEStrHeight`, `GEText`, `GELine`) happen outside `enter_leaf` using
//! fixed stack buffers, with any heap AST dropped before drawing.

use super::abi::{GEDevDesc, RGeGcontext};
use super::engine::{GELine, GEStrHeight, GEStrWidth, GEText};
use robigo_heap::types::*;
use robigo_rtcore::{Cons, Ref, Sexp, View};
use std::ffi::c_double;

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

/// Map R plotmath Greek / symbol names to Adobe Symbol font byte codes
/// (GNU R `plotmath.c`: `SymbolTable`, rendered with `fontface = 5`).
// R: plotmath.c:SymbolTable
fn plotmath_symbol(name: &str) -> Option<u8> {
    Some(match name {
        "Alpha" => 0x41,
        "Beta" => 0x42,
        "Chi" => 0x43,
        "Delta" => 0x44,
        "Epsilon" => 0x45,
        "Phi" => 0x46,
        "Gamma" => 0x47,
        "Eta" => 0x48,
        "Iota" => 0x49,
        "Kappa" => 0x4B,
        "Lambda" => 0x4C,
        "Mu" => 0x4D,
        "Nu" => 0x4E,
        "Omicron" => 0x4F,
        "Pi" => 0x50,
        "Theta" => 0x51,
        "Rho" => 0x52,
        "Sigma" => 0x53,
        "Tau" => 0x54,
        "Upsilon" => 0x55,
        "Omega" => 0x57,
        "Xi" => 0x58,
        "Psi" => 0x59,
        "Zeta" => 0x5A,
        "alpha" => 0x61,
        "beta" => 0x62,
        "chi" => 0x63,
        "delta" => 0x64,
        "epsilon" => 0x65,
        "phi" => 0x66,
        "gamma" => 0x67,
        "eta" => 0x68,
        "iota" => 0x69,
        "kappa" => 0x6B,
        "lambda" => 0x6C,
        "mu" => 0x6D,
        "nu" => 0x6E,
        "omicron" => 0x6F,
        "pi" => 0x70,
        "theta" => 0x71,
        "rho" => 0x72,
        "sigma" => 0x73,
        "tau" => 0x74,
        "upsilon" => 0x75,
        "omega" => 0x77,
        "xi" => 0x78,
        "psi" => 0x79,
        "zeta" => 0x7A,
        "infinity" => 0xA5,
        "partialdiff" => 0xB6,
        "degree" => 0xB0,
        "minute" => 0xA2,
        "second" => 0xB2,
        "ldots" => 0xBC,
        "cdots" => 0xBC,
        _ => return None,
    })
}

/// Pure-Rust AST extracted from an R plotmath `SEXP` inside `enter_leaf`.
enum MathNode {
    Text(String),
    /// Single byte in Adobe Symbol encoding (`fontface = 5`, `CE_NATIVE`).
    Symbol(u8),
    Frac(Box<MathNode>, Box<MathNode>, bool), // (num, den, draw_bar)
    Sup(Box<MathNode>, Box<MathNode>),
    Sub(Box<MathNode>, Box<MathNode>),
    Sqrt(Box<MathNode>),
    Seq(Vec<MathNode>),
}

fn parse_math(expr: Ref<'_>, depth: usize) -> MathNode {
    if depth > 64 {
        return MathNode::Text(String::new());
    }
    match expr.sexptype() {
        SYMSXP => {
            if let Some(sym) = expr.as_sym() {
                let name = std::str::from_utf8(sym.name_bytes()).unwrap_or("");
                if let Some(code) = plotmath_symbol(name) {
                    MathNode::Symbol(code)
                } else {
                    MathNode::Text(name.to_string())
                }
            } else {
                MathNode::Text(String::new())
            }
        }
        STRSXP => {
            if let Some(sv) = expr.as_vector::<robigo_rtcore::Char<'_>>()
                && !sv.is_empty()
            {
                MathNode::Text(String::from_utf8_lossy(sv.get(0).bytes()).into_owned())
            } else {
                MathNode::Text(String::new())
            }
        }
        REALSXP => {
            if let Some(rv) = expr.as_vector::<f64>()
                && !rv.is_empty()
            {
                let v = rv.get(0);
                let s = if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") };
                MathNode::Text(s)
            } else {
                MathNode::Text(String::new())
            }
        }
        INTSXP => {
            if let Some(iv) = expr.as_vector::<i32>()
                && !iv.is_empty()
            {
                let v = iv.get(0);
                let s = if v == robigo_heap::NA_INTEGER { "NA".to_string() } else { format!("{v}") };
                MathNode::Text(s)
            } else {
                MathNode::Text(String::new())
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
                MathNode::Text(s.to_string())
            } else {
                MathNode::Text(String::new())
            }
        }
        EXPRSXP => {
            if let Some(lv) = expr.as_vector::<Ref<'_>>()
                && !lv.is_empty()
            {
                parse_math(lv.get(0), depth + 1)
            } else {
                MathNode::Text(String::new())
            }
        }
        LANGSXP | LISTSXP => {
            let Some(p) = as_cons(expr) else {
                return MathNode::Text(String::new());
            };
            let head = p.car();
            let op_name = head.as_sym().and_then(|s| std::str::from_utf8(s.name_bytes()).ok()).unwrap_or("");
            let mut args = Vec::new();
            let mut cur = p.cdr();
            while let Some(ap) = as_cons(cur) {
                args.push(ap.car());
                cur = ap.cdr();
            }
            match (op_name, args.len()) {
                ("frac" | "over", 2) => MathNode::Frac(
                    Box::new(parse_math(args[0], depth + 1)),
                    Box::new(parse_math(args[1], depth + 1)),
                    true,
                ),
                ("atop", 2) => MathNode::Frac(
                    Box::new(parse_math(args[0], depth + 1)),
                    Box::new(parse_math(args[1], depth + 1)),
                    false,
                ),
                ("^", 2) => {
                    MathNode::Sup(Box::new(parse_math(args[0], depth + 1)), Box::new(parse_math(args[1], depth + 1)))
                }
                ("[", 2) => {
                    MathNode::Sub(Box::new(parse_math(args[0], depth + 1)), Box::new(parse_math(args[1], depth + 1)))
                }
                ("sqrt", 1) => MathNode::Sqrt(Box::new(parse_math(args[0], depth + 1))),
                ("paste", _) => MathNode::Seq(args.into_iter().map(|a| parse_math(a, depth + 1)).collect()),
                ("(", 1) => MathNode::Seq(vec![
                    MathNode::Text("(".to_string()),
                    parse_math(args[0], depth + 1),
                    MathNode::Text(")".to_string()),
                ]),
                ("+" | "-" | "/" | "=" | "<" | ">", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(format!(" {op_name} ")),
                    parse_math(args[1], depth + 1),
                ]),
                ("+" | "-", 1) => {
                    MathNode::Seq(vec![MathNode::Text(op_name.to_string()), parse_math(args[0], depth + 1)])
                }
                ("*", 2) => MathNode::Seq(vec![parse_math(args[0], depth + 1), parse_math(args[1], depth + 1)]),
                ("~", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                ("==", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" = ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                ("!=", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    MathNode::Symbol(0xB9),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                ("<=", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    MathNode::Symbol(0xA3),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                (">=", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    MathNode::Symbol(0xB3),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                ("%+-%", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    MathNode::Symbol(0xB1),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                ("%*%", 2) => MathNode::Seq(vec![
                    parse_math(args[0], depth + 1),
                    MathNode::Text(" ".to_string()),
                    MathNode::Symbol(0xB4),
                    MathNode::Text(" ".to_string()),
                    parse_math(args[1], depth + 1),
                ]),
                (
                    "plain" | "bold" | "italic" | "bolditalic" | "symbol" | "displaystyle" | "textstyle"
                    | "scriptstyle" | "scriptscriptstyle" | "phantom" | "hat" | "bar" | "tilde" | "dot" | "ring"
                    | "widebar" | "widehat" | "widetilde" | "underline",
                    1,
                ) => parse_math(args[0], depth + 1),
                _ => {
                    let mut items = vec![MathNode::Text(format!("{op_name}("))];
                    for (i, a) in args.into_iter().enumerate() {
                        if i > 0 {
                            items.push(MathNode::Text(", ".to_string()));
                        }
                        items.push(parse_math(a, depth + 1));
                    }
                    items.push(MathNode::Text(")".to_string()));
                    MathNode::Seq(items)
                }
            }
        }
        _ => MathNode::Text(String::new()),
    }
}

fn extract_ast(expr: Sexp) -> MathNode {
    if expr.is_null() {
        return MathNode::Text(String::new());
    }
    // SAFETY: called from C on this isolate's thread; read-only traversal, no callbacks.
    unsafe { robigo_rtcore::enter_leaf(|cx| parse_math(Ref::from_sexp(expr, cx), 0)) }
}

/// Bounding-box metrics `(width, ascent, descent)`.
#[derive(Clone, Copy, Debug)]
struct MathBox {
    width: f64,
    ascent: f64,
    descent: f64,
}

fn measure_text(s: &str, gc: &RGeGcontext, dd: *mut GEDevDesc) -> MathBox {
    let mut buf = [0u8; 4096];
    let bytes = s.as_bytes();
    let len = bytes.len().min(buf.len() - 1);
    buf[..len].copy_from_slice(&bytes[..len]);
    buf[len] = 0;
    // SAFETY: called outside `enter_leaf` with NUL-terminated stack buffer.
    let w = unsafe { GEStrWidth(buf.as_ptr().cast(), 1, gc, dd) };
    // SAFETY: called outside `enter_leaf` with NUL-terminated stack buffer.
    let h = unsafe { GEStrHeight(buf.as_ptr().cast(), 1, gc, dd) };
    MathBox { width: w, ascent: h * 0.8, descent: h * 0.2 }
}

/// R `cetype_t::CE_SYMBOL` (`R_ext/GraphicsEngine.h`, `plotmath.c:1085`).
const CE_SYMBOL: i32 = 5;
/// Adobe Symbol (`fontface = 5`) byte code for the square-root radical.
const SYM_RADICAL: u8 = 0xD6;

fn symbol_gc(gc: &RGeGcontext) -> RGeGcontext {
    let mut sym_gc = *gc;
    sym_gc.fontface = 5;
    sym_gc
}

fn measure_symbol(code: u8, gc: &RGeGcontext, dd: *mut GEDevDesc) -> MathBox {
    let sym_gc = symbol_gc(gc);
    let buf = [code, 0u8];
    // SAFETY: called outside `enter_leaf` with NUL-terminated Adobe Symbol byte.
    let w = unsafe { GEStrWidth(buf.as_ptr().cast(), CE_SYMBOL, &sym_gc, dd) };
    // SAFETY: called outside `enter_leaf` with NUL-terminated Adobe Symbol byte.
    let h = unsafe { GEStrHeight(buf.as_ptr().cast(), CE_SYMBOL, &sym_gc, dd) };
    MathBox { width: w, ascent: h * 0.8, descent: h * 0.2 }
}

fn measure_node(node: &MathNode, gc: &RGeGcontext, dd: *mut GEDevDesc) -> MathBox {
    let mut sub_gc = *gc;
    sub_gc.cex *= 0.7;
    match node {
        MathNode::Text(s) => measure_text(s, gc, dd),
        MathNode::Symbol(code) => measure_symbol(*code, gc, dd),
        MathNode::Frac(num, den, _) => {
            let nb = measure_node(num, &sub_gc, dd);
            let db = measure_node(den, &sub_gc, dd);
            let gap = (nb.ascent + nb.descent).max(db.ascent + db.descent) * 0.25;
            MathBox {
                width: nb.width.max(db.width),
                ascent: nb.ascent + nb.descent + gap,
                descent: db.ascent + db.descent + gap,
            }
        }
        MathNode::Sup(base, sup) => {
            let bb = measure_node(base, gc, dd);
            let sb = measure_node(sup, &sub_gc, dd);
            let shift = bb.ascent * 0.45;
            MathBox { width: bb.width + sb.width, ascent: bb.ascent.max(shift + sb.ascent), descent: bb.descent }
        }
        MathNode::Sub(base, sub) => {
            let bb = measure_node(base, gc, dd);
            let sb = measure_node(sub, &sub_gc, dd);
            let shift = bb.ascent * 0.25;
            MathBox { width: bb.width + sb.width, ascent: bb.ascent, descent: bb.descent.max(shift + sb.descent) }
        }
        MathNode::Sqrt(body) => {
            let bb = measure_node(body, gc, dd);
            let rad = measure_symbol(SYM_RADICAL, gc, dd);
            MathBox { width: rad.width + bb.width, ascent: bb.ascent * 1.15, descent: bb.descent }
        }
        MathNode::Seq(items) => {
            let mut w = 0.0;
            let mut a = 0.0f64;
            let mut d = 0.0f64;
            for item in items {
                let b = measure_node(item, gc, dd);
                w += b.width;
                a = a.max(b.ascent);
                d = d.max(b.descent);
            }
            MathBox { width: w, ascent: a, descent: d }
        }
    }
}

/// Draw a `MathNode` at baseline origin `(ox, oy)` rotated by `rot` degrees
/// using the exact same recursive layout as [`measure_node`].
#[allow(clippy::too_many_arguments)]
fn draw_node(
    node: &MathNode,
    ox: f64,
    oy: f64,
    cos_r: f64,
    sin_r: f64,
    rot: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> MathBox {
    let mut sub_gc = *gc;
    sub_gc.cex *= 0.7;
    let pt = |dx: f64, dy: f64| (ox + dx * cos_r - dy * sin_r, oy + dx * sin_r + dy * cos_r);
    match node {
        MathNode::Text(s) => {
            let b = measure_text(s, gc, dd);
            let mut buf = [0u8; 4096];
            let bytes = s.as_bytes();
            let len = bytes.len().min(buf.len() - 1);
            buf[..len].copy_from_slice(&bytes[..len]);
            buf[len] = 0;
            // SAFETY: called outside `enter_leaf` with NUL-terminated stack buffer.
            unsafe { GEText(ox, oy, buf.as_ptr().cast(), 1, 0.0, 0.0, rot, gc, dd) };
            b
        }
        MathNode::Symbol(code) => {
            let sym_gc = symbol_gc(gc);
            let b = measure_symbol(*code, gc, dd);
            let buf = [*code, 0u8];
            // SAFETY: called outside `enter_leaf` with NUL-terminated Adobe Symbol byte.
            unsafe { GEText(ox, oy, buf.as_ptr().cast(), CE_SYMBOL, 0.0, 0.0, rot, &sym_gc, dd) };
            b
        }
        MathNode::Frac(num, den, draw_bar) => {
            let nb = measure_node(num, &sub_gc, dd);
            let db = measure_node(den, &sub_gc, dd);
            let w = nb.width.max(db.width);
            let gap = (nb.ascent + nb.descent).max(db.ascent + db.descent) * 0.25;
            let (nx, ny) = pt((w - nb.width) * 0.5, gap + nb.descent);
            draw_node(num, nx, ny, cos_r, sin_r, rot, &sub_gc, dd);
            if *draw_bar {
                let (lx0, ly0) = pt(0.0, gap * 0.5);
                let (lx1, ly1) = pt(w, gap * 0.5);
                // SAFETY: live GEDevDesc.
                unsafe { GELine(lx0, ly0, lx1, ly1, gc, dd) };
            }
            let (dx, dy) = pt((w - db.width) * 0.5, -(gap + db.ascent));
            draw_node(den, dx, dy, cos_r, sin_r, rot, &sub_gc, dd);
            MathBox { width: w, ascent: nb.ascent + nb.descent + gap, descent: db.ascent + db.descent + gap }
        }
        MathNode::Sup(base, sup) => {
            let bb = draw_node(base, ox, oy, cos_r, sin_r, rot, gc, dd);
            let shift = bb.ascent * 0.45;
            let (sx, sy) = pt(bb.width, shift);
            let sb = draw_node(sup, sx, sy, cos_r, sin_r, rot, &sub_gc, dd);
            MathBox { width: bb.width + sb.width, ascent: bb.ascent.max(shift + sb.ascent), descent: bb.descent }
        }
        MathNode::Sub(base, sub) => {
            let bb = draw_node(base, ox, oy, cos_r, sin_r, rot, gc, dd);
            let shift = bb.ascent * 0.25;
            let (sx, sy) = pt(bb.width, -shift);
            let sb = draw_node(sub, sx, sy, cos_r, sin_r, rot, &sub_gc, dd);
            MathBox { width: bb.width + sb.width, ascent: bb.ascent, descent: bb.descent.max(shift + sb.descent) }
        }
        MathNode::Sqrt(body) => {
            let rad = draw_node(&MathNode::Symbol(SYM_RADICAL), ox, oy, cos_r, sin_r, rot, gc, dd);
            let (bx, by) = pt(rad.width, 0.0);
            let bb = draw_node(body, bx, by, cos_r, sin_r, rot, gc, dd);
            let (lx0, ly0) = pt(rad.width, bb.ascent * 1.1);
            let (lx1, ly1) = pt(rad.width + bb.width, bb.ascent * 1.1);
            // SAFETY: live GEDevDesc.
            unsafe { GELine(lx0, ly0, lx1, ly1, gc, dd) };
            MathBox { width: rad.width + bb.width, ascent: bb.ascent * 1.15, descent: bb.descent }
        }
        MathNode::Seq(items) => {
            let mut w = 0.0;
            let mut a = 0.0f64;
            let mut d = 0.0f64;
            for item in items {
                let (ix, iy) = pt(w, 0.0);
                let b = draw_node(item, ix, iy, cos_r, sin_r, rot, gc, dd);
                w += b.width;
                a = a.max(b.ascent);
                d = d.max(b.descent);
            }
            MathBox { width: w, ascent: a, descent: d }
        }
    }
}

/// `GEExpressionWidth(expr, gc, dd)`.
// R: plotmath.c:GEExpressionWidth
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEExpressionWidth(expr: Sexp, gc: *const RGeGcontext, dd: *mut GEDevDesc) -> c_double {
    if expr.is_null() || gc.is_null() || dd.is_null() {
        return 0.0;
    }
    let ast = extract_ast(expr);
    // SAFETY: `gc` is non-null.
    let g = unsafe { *gc };
    measure_node(&ast, &g, dd).width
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
    let g = unsafe { *gc };
    let b = measure_node(&ast, &g, dd);
    b.ascent + b.descent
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
    let g = unsafe { *gc };
    let b = measure_node(&ast, &g, dd);
    // SAFETY: caller's output pointers.
    unsafe {
        if !ascent.is_null() {
            *ascent = b.ascent;
        }
        if !descent.is_null() {
            *descent = b.descent;
        }
        if !width.is_null() {
            *width = b.width;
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
    let g = unsafe { *gc };
    let b = measure_node(&ast, &g, dd);
    let hadj = if xc.is_finite() { xc } else { 0.5 };
    let vadj = if yc.is_finite() { yc } else { 0.5 };
    let rad = rot * std::f64::consts::PI / 180.0;
    let cos_r = rad.cos();
    let sin_r = rad.sin();
    let dx = -hadj * b.width;
    let dy = -vadj * (b.ascent + b.descent) + b.descent;
    let ox = x + dx * cos_r - dy * sin_r;
    let oy = y + dx * sin_r + dy * cos_r;
    let _ = draw_node(&ast, ox, oy, cos_r, sin_r, rot, &g, dd);
}
