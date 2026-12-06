//! Pure-Rust port of GNU R 4.6.2's `stats/src/deriv.c`:
//! Symbolic differentiation (`doD` and `deriv`).

use super::common::*;
use robigo_heap::NA_REAL;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

#[derive(Clone, Copy)]
struct DerivSyms<'s> {
    paren: Root<'s>,
    plus: Root<'s>,
    minus: Root<'s>,
    times: Root<'s>,
    divide: Root<'s>,
    power: Root<'s>,
    exp: Root<'s>,
    log: Root<'s>,
    sin: Root<'s>,
    cos: Root<'s>,
    tan: Root<'s>,
    sinh: Root<'s>,
    cosh: Root<'s>,
    tanh: Root<'s>,
    sqrt: Root<'s>,
    pnorm: Root<'s>,
    dnorm: Root<'s>,
    asin: Root<'s>,
    acos: Root<'s>,
    atan: Root<'s>,
    gamma: Root<'s>,
    lgamma: Root<'s>,
    digamma: Root<'s>,
    trigamma: Root<'s>,
    psi: Root<'s>,
    pi: Root<'s>,
    expm1: Root<'s>,
    log1p: Root<'s>,
    log2: Root<'s>,
    log10: Root<'s>,
    sinpi: Root<'s>,
    cospi: Root<'s>,
    tanpi: Root<'s>,
    factorial: Root<'s>,
    lfactorial: Root<'s>,
}

impl<'s> DerivSyms<'s> {
    #[cold]
    fn new(cx: &mut Cx, s: Scope<'s>) -> RResult<Self> {
        Ok(Self {
            paren: install(cx, s, b"(")?,
            plus: install(cx, s, b"+")?,
            minus: install(cx, s, b"-")?,
            times: install(cx, s, b"*")?,
            divide: install(cx, s, b"/")?,
            power: install(cx, s, b"^")?,
            exp: install(cx, s, b"exp")?,
            log: install(cx, s, b"log")?,
            sin: install(cx, s, b"sin")?,
            cos: install(cx, s, b"cos")?,
            tan: install(cx, s, b"tan")?,
            sinh: install(cx, s, b"sinh")?,
            cosh: install(cx, s, b"cosh")?,
            tanh: install(cx, s, b"tanh")?,
            sqrt: install(cx, s, b"sqrt")?,
            pnorm: install(cx, s, b"pnorm")?,
            dnorm: install(cx, s, b"dnorm")?,
            asin: install(cx, s, b"asin")?,
            acos: install(cx, s, b"acos")?,
            atan: install(cx, s, b"atan")?,
            gamma: install(cx, s, b"gamma")?,
            lgamma: install(cx, s, b"lgamma")?,
            digamma: install(cx, s, b"digamma")?,
            trigamma: install(cx, s, b"trigamma")?,
            psi: install(cx, s, b"psigamma")?,
            pi: install(cx, s, b"pi")?,
            expm1: install(cx, s, b"expm1")?,
            log1p: install(cx, s, b"log1p")?,
            log2: install(cx, s, b"log2")?,
            log10: install(cx, s, b"log10")?,
            sinpi: install(cx, s, b"sinpi")?,
            cospi: install(cx, s, b"cospi")?,
            tanpi: install(cx, s, b"tanpi")?,
            factorial: install(cx, s, b"factorial")?,
            lfactorial: install(cx, s, b"lfactorial")?,
        })
    }
}

#[inline]
fn same(cx: &Cx, a: Root<'_>, b: Root<'_>) -> bool {
    a.bind(cx).sexp() == b.bind(cx).sexp()
}

#[inline]
fn is_missing(cx: &Cx, x: Root<'_>) -> bool {
    x.bind(cx).sexp() == cx.missing_arg().sexp()
}

#[inline]
fn missing<'s>(cx: &Cx, s: Scope<'s>) -> Root<'s> {
    s.root(cx, cx.missing_arg())
}

#[inline]
fn car<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, x.bind(cx)))
}

#[inline]
fn cdr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_cdr(cx, x.bind(cx)))
}

#[inline]
fn cadr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, node_cdr(cx, x.bind(cx))))
}

#[inline]
fn caddr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, node_cdr(cx, node_cdr(cx, x.bind(cx)))))
}

#[cold]
fn is_zero(cx: &mut Cx, x: Root<'_>) -> bool {
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 0.0)
}

#[cold]
fn is_one(cx: &mut Cx, x: Root<'_>) -> bool {
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 1.0)
}

#[cold]
fn is_uminus(cx: &mut Cx, syms: &DerivSyms<'_>, x: Root<'_>) -> RResult<bool> {
    let is_minus_call = {
        let r = x.bind(cx);
        r.sexptype() == LANGSXP && node_car(cx, r).sexp() == syms.minus.bind(cx).sexp()
    };
    if is_minus_call {
        match xlength(cx, x)? {
            2 => Ok(true),
            3 => {
                let r = x.bind(cx);
                Ok(node_car(cx, node_cdr(cx, node_cdr(cx, r))).sexp() == cx.missing_arg().sexp())
            }
            _ => Err(cx.error("invalid form in unary minus check")),
        }
    } else {
        Ok(false)
    }
}

#[cold]
fn lang2<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1])
}

#[cold]
fn lang3<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>, a2: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1, a2])
}

#[cold]
fn lang4<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>, a2: Root<'_>, a3: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1, a2, a3])
}

#[cold]
fn lang5<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: Root<'_>,
    a1: Root<'_>,
    a2: Root<'_>,
    a3: Root<'_>,
    a4: Root<'_>,
) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1, a2, a3, a4])
}

#[cold]
fn simplify<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    syms: &DerivSyms<'s>,
    fun: Root<'s>,
    arg1: Root<'s>,
    arg2: Root<'s>,
) -> RResult<Root<'s>> {
    if same(cx, fun, syms.plus) {
        if is_zero(cx, arg1) {
            Ok(arg2)
        } else if is_zero(cx, arg2) {
            Ok(arg1)
        } else if is_uminus(cx, syms, arg1)? {
            let inner = cadr(cx, s, arg1);
            simplify(cx, s, syms, syms.minus, arg2, inner)
        } else if is_uminus(cx, syms, arg2)? {
            let inner = cadr(cx, s, arg2);
            simplify(cx, s, syms, syms.minus, arg1, inner)
        } else {
            lang3(cx, s, syms.plus, arg1, arg2)
        }
    } else if same(cx, fun, syms.minus) {
        if is_missing(cx, arg2) {
            if is_zero(cx, arg1) {
                scalar_real(cx, s, 0.0)
            } else if is_uminus(cx, syms, arg1)? {
                Ok(cadr(cx, s, arg1))
            } else {
                lang2(cx, s, syms.minus, arg1)
            }
        } else if is_zero(cx, arg2) {
            Ok(arg1)
        } else if is_zero(cx, arg1) {
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, arg2, m)
        } else if is_uminus(cx, syms, arg1)? {
            let inner = cadr(cx, s, arg1);
            let sum = simplify(cx, s, syms, syms.plus, inner, arg2)?;
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, sum, m)
        } else if is_uminus(cx, syms, arg2)? {
            let inner = cadr(cx, s, arg2);
            simplify(cx, s, syms, syms.plus, arg1, inner)
        } else {
            lang3(cx, s, syms.minus, arg1, arg2)
        }
    } else if same(cx, fun, syms.times) {
        if is_zero(cx, arg1) || is_zero(cx, arg2) {
            scalar_real(cx, s, 0.0)
        } else if is_one(cx, arg1) {
            Ok(arg2)
        } else if is_one(cx, arg2) {
            Ok(arg1)
        } else if is_uminus(cx, syms, arg1)? {
            let inner = cadr(cx, s, arg1);
            let prod = simplify(cx, s, syms, syms.times, inner, arg2)?;
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, prod, m)
        } else if is_uminus(cx, syms, arg2)? {
            let inner = cadr(cx, s, arg2);
            let prod = simplify(cx, s, syms, syms.times, arg1, inner)?;
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, prod, m)
        } else {
            lang3(cx, s, syms.times, arg1, arg2)
        }
    } else if same(cx, fun, syms.divide) {
        if is_zero(cx, arg1) {
            scalar_real(cx, s, 0.0)
        } else if is_zero(cx, arg2) {
            scalar_real(cx, s, NA_REAL)
        } else if is_one(cx, arg2) {
            Ok(arg1)
        } else if is_uminus(cx, syms, arg1)? {
            let inner = cadr(cx, s, arg1);
            let q = simplify(cx, s, syms, syms.divide, inner, arg2)?;
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, q, m)
        } else if is_uminus(cx, syms, arg2)? {
            let inner = cadr(cx, s, arg2);
            let q = simplify(cx, s, syms, syms.divide, arg1, inner)?;
            let m = missing(cx, s);
            simplify(cx, s, syms, syms.minus, q, m)
        } else {
            lang3(cx, s, syms.divide, arg1, arg2)
        }
    } else if same(cx, fun, syms.power) {
        if is_zero(cx, arg2) {
            scalar_real(cx, s, 1.0)
        } else if is_zero(cx, arg1) {
            scalar_real(cx, s, 0.0)
        } else if is_one(cx, arg1) {
            scalar_real(cx, s, 1.0)
        } else if is_one(cx, arg2) {
            Ok(arg1)
        } else {
            lang3(cx, s, syms.power, arg1, arg2)
        }
    } else if same(cx, fun, syms.psi) {
        if is_missing(cx, arg2) { lang2(cx, s, syms.psi, arg1) } else { lang3(cx, s, syms.psi, arg1, arg2) }
    } else if same(cx, fun, syms.exp)
        || same(cx, fun, syms.log)
        || same(cx, fun, syms.cos)
        || same(cx, fun, syms.sin)
        || same(cx, fun, syms.tan)
        || same(cx, fun, syms.cosh)
        || same(cx, fun, syms.sinh)
        || same(cx, fun, syms.tanh)
        || same(cx, fun, syms.sqrt)
        || same(cx, fun, syms.pnorm)
        || same(cx, fun, syms.dnorm)
        || same(cx, fun, syms.asin)
        || same(cx, fun, syms.acos)
        || same(cx, fun, syms.atan)
        || same(cx, fun, syms.gamma)
        || same(cx, fun, syms.lgamma)
        || same(cx, fun, syms.digamma)
        || same(cx, fun, syms.trigamma)
        || same(cx, fun, syms.expm1)
        || same(cx, fun, syms.log2)
        || same(cx, fun, syms.log10)
        || same(cx, fun, syms.cospi)
        || same(cx, fun, syms.sinpi)
        || same(cx, fun, syms.tanpi)
        || same(cx, fun, syms.factorial)
        || same(cx, fun, syms.lfactorial)
    {
        lang2(cx, s, fun, arg1)
    } else {
        scalar_real(cx, s, NA_REAL)
    }
}

#[cold]
fn inherits_str(cx: &mut Cx, x: Root<'_>, what: &[u8]) -> RResult<bool> {
    if !x.bind(cx).is_object() {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let Some(cl) = get_attrib(cx, s, x, b"class")? else {
            return Ok(false);
        };
        if let Some(cv) = cl.bind(cx).as_vector::<Char<'_>>() {
            for i in 0..cv.len() {
                if cv.get(i).bytes() == what {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

/// Symbolic derivative table (`stats/src/deriv.c:D`).
// R: stats/src/deriv.c:D
#[cold]
fn deriv_d<'s>(cx: &mut Cx, s: Scope<'s>, syms: &DerivSyms<'s>, expr: Root<'s>, var: Root<'s>) -> RResult<Root<'s>> {
    let m = missing(cx, s);
    match expr.bind(cx).sexptype() {
        LGLSXP | INTSXP | REALSXP | CPLXSXP => scalar_real(cx, s, 0.0),
        SYMSXP => scalar_real(cx, s, if same(cx, expr, var) { 1.0 } else { 0.0 }),
        LISTSXP => {
            if inherits_str(cx, expr, b"expression")? {
                let first = car(cx, s, expr);
                deriv_d(cx, s, syms, first, var)
            } else {
                scalar_real(cx, s, NA_REAL)
            }
        }
        LANGSXP => {
            let head = car(cx, s, expr);
            if same(cx, head, syms.paren) {
                let a1 = cadr(cx, s, expr);
                deriv_d(cx, s, syms, a1, var)
            } else if same(cx, head, syms.plus) {
                let a1 = cadr(cx, s, expr);
                if xlength(cx, expr)? == 2 {
                    deriv_d(cx, s, syms, a1, var)
                } else {
                    let a2 = caddr(cx, s, expr);
                    let d1 = deriv_d(cx, s, syms, a1, var)?;
                    let d2 = deriv_d(cx, s, syms, a2, var)?;
                    simplify(cx, s, syms, syms.plus, d1, d2)
                }
            } else if same(cx, head, syms.minus) {
                let a1 = cadr(cx, s, expr);
                if xlength(cx, expr)? == 2 {
                    let d1 = deriv_d(cx, s, syms, a1, var)?;
                    simplify(cx, s, syms, syms.minus, d1, m)
                } else {
                    let a2 = caddr(cx, s, expr);
                    let d1 = deriv_d(cx, s, syms, a1, var)?;
                    let d2 = deriv_d(cx, s, syms, a2, var)?;
                    simplify(cx, s, syms, syms.minus, d1, d2)
                }
            } else if same(cx, head, syms.times) {
                let a1 = cadr(cx, s, expr);
                let a2 = caddr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let d2 = deriv_d(cx, s, syms, a2, var)?;
                let t1 = simplify(cx, s, syms, syms.times, d1, a2)?;
                let t2 = simplify(cx, s, syms, syms.times, a1, d2)?;
                simplify(cx, s, syms, syms.plus, t1, t2)
            } else if same(cx, head, syms.divide) {
                let a1 = cadr(cx, s, expr);
                let a2 = caddr(cx, s, expr);
                let e1 = deriv_d(cx, s, syms, a1, var)?;
                let e2 = deriv_d(cx, s, syms, a2, var)?;
                let lhs = simplify(cx, s, syms, syms.divide, e1, a2)?;
                let num = simplify(cx, s, syms, syms.times, a1, e2)?;
                let two = scalar_real(cx, s, 2.0)?;
                let den = simplify(cx, s, syms, syms.power, a2, two)?;
                let rhs = simplify(cx, s, syms, syms.divide, num, den)?;
                simplify(cx, s, syms, syms.minus, lhs, rhs)
            } else if same(cx, head, syms.power) {
                let a1 = cadr(cx, s, expr);
                let a2 = caddr(cx, s, expr);
                if a2.bind(cx).sexptype() == LGLSXP || is_numeric(cx, a2) {
                    let d1 = deriv_d(cx, s, syms, a1, var)?;
                    let a2_val = as_real(cx, a2)? - 1.0;
                    let exp_m1 = scalar_real(cx, s, a2_val)?;
                    let p = simplify(cx, s, syms, syms.power, a1, exp_m1)?;
                    let t = simplify(cx, s, syms, syms.times, d1, p)?;
                    simplify(cx, s, syms, syms.times, a2, t)
                } else {
                    let one = scalar_real(cx, s, 1.0)?;
                    let exp_m1 = simplify(cx, s, syms, syms.minus, a2, one)?;
                    let p1 = simplify(cx, s, syms, syms.power, a1, exp_m1)?;
                    let d1 = deriv_d(cx, s, syms, a1, var)?;
                    let t1 = simplify(cx, s, syms, syms.times, a2, d1)?;
                    let e1 = simplify(cx, s, syms, syms.times, p1, t1)?;

                    let p2 = simplify(cx, s, syms, syms.power, a1, a2)?;
                    let la1 = simplify(cx, s, syms, syms.log, a1, m)?;
                    let d2 = deriv_d(cx, s, syms, a2, var)?;
                    let t2 = simplify(cx, s, syms, syms.times, la1, d2)?;
                    let e2 = simplify(cx, s, syms, syms.times, p2, t2)?;
                    simplify(cx, s, syms, syms.plus, e1, e2)
                }
            } else if same(cx, head, syms.exp) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, expr, d1)
            } else if same(cx, head, syms.log) {
                if xlength(cx, expr)? != 2 {
                    return Err(cx.error(
                        "only single-argument calls to log() are supported;\n  maybe use log(x,a) = log(x)/log(a)",
                    ));
                }
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.divide, d1, a1)
            } else if same(cx, head, syms.cos) {
                let a1 = cadr(cx, s, expr);
                let sa1 = simplify(cx, s, syms, syms.sin, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let md1 = simplify(cx, s, syms, syms.minus, d1, m)?;
                simplify(cx, s, syms, syms.times, sa1, md1)
            } else if same(cx, head, syms.sin) {
                let a1 = cadr(cx, s, expr);
                let ca1 = simplify(cx, s, syms, syms.cos, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, ca1, d1)
            } else if same(cx, head, syms.tan) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let ca1 = simplify(cx, s, syms, syms.cos, a1, m)?;
                let two = scalar_real(cx, s, 2.0)?;
                let den = simplify(cx, s, syms, syms.power, ca1, two)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.cosh) {
                let a1 = cadr(cx, s, expr);
                let sa1 = simplify(cx, s, syms, syms.sinh, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, sa1, d1)
            } else if same(cx, head, syms.sinh) {
                let a1 = cadr(cx, s, expr);
                let ca1 = simplify(cx, s, syms, syms.cosh, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, ca1, d1)
            } else if same(cx, head, syms.tanh) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let ca1 = simplify(cx, s, syms, syms.cosh, a1, m)?;
                let two = scalar_real(cx, s, 2.0)?;
                let den = simplify(cx, s, syms, syms.power, ca1, two)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.sqrt) {
                let a1 = cadr(cx, s, expr);
                let half = scalar_real(cx, s, 0.5)?;
                let p = lang3(cx, s, syms.power, a1, half)?;
                deriv_d(cx, s, syms, p, var)
            } else if same(cx, head, syms.pnorm) {
                let a1 = cadr(cx, s, expr);
                let dn = simplify(cx, s, syms, syms.dnorm, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, dn, d1)
            } else if same(cx, head, syms.dnorm) {
                let a1 = cadr(cx, s, expr);
                let ma1 = simplify(cx, s, syms, syms.minus, a1, m)?;
                let dn = simplify(cx, s, syms, syms.dnorm, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let t = simplify(cx, s, syms, syms.times, dn, d1)?;
                simplify(cx, s, syms, syms.times, ma1, t)
            } else if same(cx, head, syms.asin) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_real(cx, s, 1.0)?;
                let two = scalar_real(cx, s, 2.0)?;
                let sq = simplify(cx, s, syms, syms.power, a1, two)?;
                let sub = simplify(cx, s, syms, syms.minus, one, sq)?;
                let den = simplify(cx, s, syms, syms.sqrt, sub, m)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.acos) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_real(cx, s, 1.0)?;
                let two = scalar_real(cx, s, 2.0)?;
                let sq = simplify(cx, s, syms, syms.power, a1, two)?;
                let sub = simplify(cx, s, syms, syms.minus, one, sq)?;
                let den = simplify(cx, s, syms, syms.sqrt, sub, m)?;
                let q = simplify(cx, s, syms, syms.divide, d1, den)?;
                simplify(cx, s, syms, syms.minus, q, m)
            } else if same(cx, head, syms.atan) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_real(cx, s, 1.0)?;
                let two = scalar_real(cx, s, 2.0)?;
                let sq = simplify(cx, s, syms, syms.power, a1, two)?;
                let den = simplify(cx, s, syms, syms.plus, one, sq)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.lgamma) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let dg = simplify(cx, s, syms, syms.digamma, a1, m)?;
                simplify(cx, s, syms, syms.times, d1, dg)
            } else if same(cx, head, syms.gamma) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let dg = simplify(cx, s, syms, syms.digamma, a1, m)?;
                let t = simplify(cx, s, syms, syms.times, expr, dg)?;
                simplify(cx, s, syms, syms.times, d1, t)
            } else if same(cx, head, syms.digamma) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let tg = simplify(cx, s, syms, syms.trigamma, a1, m)?;
                simplify(cx, s, syms, syms.times, d1, tg)
            } else if same(cx, head, syms.trigamma) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let two = scalar_int(cx, s, 2)?;
                let ps = simplify(cx, s, syms, syms.psi, a1, two)?;
                simplify(cx, s, syms, syms.times, d1, ps)
            } else if same(cx, head, syms.psi) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let ord = if xlength(cx, expr)? == 2 {
                    scalar_int(cx, s, 1)?
                } else {
                    let a2 = caddr(cx, s, expr);
                    if matches!(a2.bind(cx).sexptype(), INTSXP | REALSXP) {
                        let v = as_integer(cx, a2)? + 1;
                        scalar_int(cx, s, v)?
                    } else {
                        let one = scalar_int(cx, s, 1)?;
                        simplify(cx, s, syms, syms.plus, a2, one)?
                    }
                };
                let ps = simplify(cx, s, syms, syms.psi, a1, ord)?;
                simplify(cx, s, syms, syms.times, d1, ps)
            } else if same(cx, head, syms.expm1) {
                let a1 = cadr(cx, s, expr);
                let ea1 = simplify(cx, s, syms, syms.exp, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                simplify(cx, s, syms, syms.times, ea1, d1)
            } else if same(cx, head, syms.log1p) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_real(cx, s, 1.0)?;
                let den = simplify(cx, s, syms, syms.plus, one, a1)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.log2) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let two = scalar_real(cx, s, 2.0)?;
                let l2 = simplify(cx, s, syms, syms.log, two, m)?;
                let den = simplify(cx, s, syms, syms.times, a1, l2)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.log10) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let ten = scalar_real(cx, s, 10.0)?;
                let l10 = simplify(cx, s, syms, syms.log, ten, m)?;
                let den = simplify(cx, s, syms, syms.times, a1, l10)?;
                simplify(cx, s, syms, syms.divide, d1, den)
            } else if same(cx, head, syms.cospi) {
                let a1 = cadr(cx, s, expr);
                let sp = simplify(cx, s, syms, syms.sinpi, a1, m)?;
                let mpi = simplify(cx, s, syms, syms.minus, syms.pi, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let t = simplify(cx, s, syms, syms.times, mpi, d1)?;
                simplify(cx, s, syms, syms.times, sp, t)
            } else if same(cx, head, syms.sinpi) {
                let a1 = cadr(cx, s, expr);
                let cp = simplify(cx, s, syms, syms.cospi, a1, m)?;
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let t = simplify(cx, s, syms, syms.times, syms.pi, d1)?;
                simplify(cx, s, syms, syms.times, cp, t)
            } else if same(cx, head, syms.tanpi) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let num = simplify(cx, s, syms, syms.times, syms.pi, d1)?;
                let cp = simplify(cx, s, syms, syms.cospi, a1, m)?;
                let two = scalar_real(cx, s, 2.0)?;
                let den = simplify(cx, s, syms, syms.power, cp, two)?;
                simplify(cx, s, syms, syms.divide, num, den)
            } else if same(cx, head, syms.lfactorial) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_int(cx, s, 1)?;
                let p1 = simplify(cx, s, syms, syms.plus, a1, one)?;
                let dg = simplify(cx, s, syms, syms.digamma, p1, m)?;
                simplify(cx, s, syms, syms.times, d1, dg)
            } else if same(cx, head, syms.factorial) {
                let a1 = cadr(cx, s, expr);
                let d1 = deriv_d(cx, s, syms, a1, var)?;
                let one = scalar_int(cx, s, 1)?;
                let p1 = simplify(cx, s, syms, syms.plus, a1, one)?;
                let dg = simplify(cx, s, syms, syms.digamma, p1, m)?;
                let t = simplify(cx, s, syms, syms.times, expr, dg)?;
                simplify(cx, s, syms, syms.times, d1, t)
            } else {
                let fname = match cx.deparse1line(head.bind(cx), 0) {
                    Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                    Err(_) => "<unknown>".to_owned(),
                };
                Err(cx.error(&format!("Function '{fname}' is not in the derivatives table")))
            }
        }
        _ => scalar_real(cx, s, NA_REAL),
    }
}

#[inline]
fn is_binop(cx: &Cx, expr: Root<'_>, sym: Root<'_>) -> bool {
    let r = expr.bind(cx);
    if r.sexptype() != LANGSXP || node_car(cx, r).sexp() != sym.bind(cx).sexp() {
        return false;
    }
    let c1 = node_cdr(cx, r);
    let c2 = node_cdr(cx, c1);
    c1.sexptype() == LISTSXP && c2.sexptype() == LISTSXP && node_cdr(cx, c2).sexptype() == NILSXP
}

#[cold]
fn add_parens<'s>(cx: &mut Cx, s: Scope<'s>, syms: &DerivSyms<'s>, expr: Root<'s>) -> RResult<Root<'s>> {
    if expr.bind(cx).sexptype() == LANGSXP {
        let mut e = cdr(cx, s, expr);
        while e.bind(cx).sexptype() != NILSXP {
            let cur = car(cx, s, e);
            let updated = add_parens(cx, s, syms, cur)?;
            cx.set_car(e, updated);
            e = cdr(cx, s, e);
        }
    }
    if is_binop(cx, expr, syms.plus) {
        let a2 = caddr(cx, s, expr);
        if is_binop(cx, a2, syms.plus) {
            let wrapped = lang2(cx, s, syms.paren, a2)?;
            let cell = cdr(cx, s, cdr(cx, s, expr));
            cx.set_car(cell, wrapped);
        }
    } else if is_binop(cx, expr, syms.minus) {
        let a2 = caddr(cx, s, expr);
        if is_binop(cx, a2, syms.plus) || is_binop(cx, a2, syms.minus) {
            let wrapped = lang2(cx, s, syms.paren, a2)?;
            let cell = cdr(cx, s, cdr(cx, s, expr));
            cx.set_car(cell, wrapped);
        }
    } else if is_binop(cx, expr, syms.times) || is_binop(cx, expr, syms.divide) {
        let a2 = caddr(cx, s, expr);
        if is_binop(cx, a2, syms.plus)
            || is_binop(cx, a2, syms.minus)
            || is_binop(cx, a2, syms.times)
            || is_binop(cx, a2, syms.divide)
        {
            let wrapped = lang2(cx, s, syms.paren, a2)?;
            let cell = cdr(cx, s, cdr(cx, s, expr));
            cx.set_car(cell, wrapped);
        }
        let a1 = cadr(cx, s, expr);
        if is_binop(cx, a1, syms.plus) || is_binop(cx, a1, syms.minus) {
            let wrapped = lang2(cx, s, syms.paren, a1)?;
            let cell = cdr(cx, s, expr);
            cx.set_car(cell, wrapped);
        }
    } else if is_binop(cx, expr, syms.power) {
        let a1 = cadr(cx, s, expr);
        if is_binop(cx, a1, syms.power) {
            let wrapped = lang2(cx, s, syms.paren, a1)?;
            let cell = cdr(cx, s, expr);
            cx.set_car(cell, wrapped);
        }
        let a2 = caddr(cx, s, expr);
        if is_binop(cx, a2, syms.plus)
            || is_binop(cx, a2, syms.minus)
            || is_binop(cx, a2, syms.times)
            || is_binop(cx, a2, syms.divide)
        {
            let wrapped = lang2(cx, s, syms.paren, a2)?;
            let cell = cdr(cx, s, cdr(cx, s, expr));
            cx.set_car(cell, wrapped);
        }
    }
    Ok(expr)
}

#[cold]
fn type_name_for_deriv(ty: u8) -> &'static str {
    match ty {
        NILSXP => "NULL",
        SYMSXP => "symbol",
        LISTSXP => "pairlist",
        CLOSXP => "closure",
        ENVSXP => "environment",
        PROMSXP => "promise",
        LANGSXP => "language",
        SPECIALSXP => "special",
        BUILTINSXP => "builtin",
        CHARSXP => "char",
        LGLSXP => "logical",
        INTSXP => "integer",
        REALSXP => "double",
        CPLXSXP => "complex",
        STRSXP => "character",
        VECSXP => "list",
        EXPRSXP => "expression",
        RAWSXP => "raw",
        _ => "unknown",
    }
}

/// `.External(C_doD, expr, name)`
// R: stats/src/deriv.c:doD
#[cold]
pub(super) fn do_d(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };
    let expr0 = args[0];
    let expr = if expr0.bind(cx).sexptype() == EXPRSXP {
        let ev = expr0.bind(cx).as_vector::<Ref<'_>>().unwrap();
        if ev.is_empty() {
            return Err(cx.error("attempt access index 0/0 in VECTOR_ELT"));
        }
        s.root(cx, ev.get(0))
    } else {
        expr0
    };
    let ety = expr.bind(cx).sexptype();
    if !(ety == LANGSXP || ety == SYMSXP || is_numeric(cx, expr) || ety == CPLXSXP) {
        return Err(cx.error(&format!("expression must not be type '{}'", type_name_for_deriv(ety))));
    }
    let var = args[1];
    if var.bind(cx).sexptype() != STRSXP || xlength(cx, var)? < 1 {
        return Err(cx.error("variable must be a character string"));
    }
    if xlength(cx, var)? > 1 {
        cx.warning("only the first element is used as variable name")?;
    }
    let var_bytes = {
        let vv = var.bind(cx).as_vector::<Char<'_>>().unwrap();
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(vv.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|m| m.to_string())
    };
    let var_bytes = match var_bytes {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };
    let var_sym = install(cx, s, &var_bytes)?;
    let syms = DerivSyms::new(cx, s)?;
    let d_expr = deriv_d(cx, s, &syms, expr, var_sym)?;
    let ans = add_parens(cx, s, &syms, d_expr)?;
    Ok(sexp(cx, ans))
}

// =========================================================================
// deriv()
// =========================================================================

#[cold]
fn expr_equal(cx: &mut Cx, s: Scope<'_>, e1: Root<'_>, e2: Root<'_>) -> RResult<bool> {
    let t1 = e1.bind(cx).sexptype();
    let t2 = e2.bind(cx).sexptype();
    if t1 != t2 {
        return Ok(false);
    }
    match t1 {
        NILSXP => Ok(true),
        SYMSXP => Ok(same(cx, e1, e2)),
        LGLSXP => Ok(read_lgl_vec(cx, e1)?[0] == read_lgl_vec(cx, e2)?[0]),
        INTSXP => Ok(read_int_vec(cx, e1)?[0] == read_int_vec(cx, e2)?[0]),
        REALSXP => Ok(read_real_vec(cx, e1)?[0] == read_real_vec(cx, e2)?[0]),
        CPLXSXP => Ok(read_cplx_vec(cx, e1)?[0] == read_cplx_vec(cx, e2)?[0]),
        LANGSXP | LISTSXP => {
            let (c1, d1) = (car(cx, s, e1), cdr(cx, s, e1));
            let (c2, d2) = (car(cx, s, e2), cdr(cx, s, e2));
            Ok(expr_equal(cx, s, c1, c2)? && expr_equal(cx, s, d1, d2)?)
        }
        _ => Err(cx.error("invalid expression in 'equal'")),
    }
}

#[cold]
fn accumulate(cx: &mut Cx, s: Scope<'_>, expr: Root<'_>, exprlist: Root<'_>) -> RResult<usize> {
    let mut e = exprlist;
    let mut k = 0usize;
    while cdr(cx, s, e).bind(cx).sexptype() != NILSXP {
        e = cdr(cx, s, e);
        k += 1;
        let cur = car(cx, s, e);
        if expr_equal(cx, s, expr, cur)? {
            return Ok(k);
        }
    }
    let cell_r = build_root(cx, s, |cx| cx.cons(expr.bind(cx), cx.nil()))?;
    cx.set_cdr(e, cell_r);
    Ok(k + 1)
}

#[cold]
fn accumulate2(cx: &mut Cx, s: Scope<'_>, expr: Root<'_>, exprlist: Root<'_>) -> RResult<usize> {
    let mut e = exprlist;
    let mut k = 0usize;
    while cdr(cx, s, e).bind(cx).sexptype() != NILSXP {
        e = cdr(cx, s, e);
        k += 1;
    }
    let cell_r = build_root(cx, s, |cx| cx.cons(expr.bind(cx), cx.nil()))?;
    cx.set_cdr(e, cell_r);
    Ok(k + 1)
}

#[cold]
fn make_variable<'s>(cx: &mut Cx, s: Scope<'s>, k: usize, tag: &str) -> RResult<Root<'s>> {
    let name = format!("{tag}{k}");
    if name.len() >= 64 {
        return Err(cx.error("too many variables"));
    }
    install(cx, s, name.as_bytes())
}

#[cold]
fn find_subexprs(
    cx: &mut Cx,
    s: Scope<'_>,
    syms: &DerivSyms<'_>,
    expr: Root<'_>,
    exprlist: Root<'_>,
    tag: &str,
) -> RResult<usize> {
    match expr.bind(cx).sexptype() {
        SYMSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP => Ok(0),
        LISTSXP => {
            if inherits_str(cx, expr, b"expression")? {
                let c = car(cx, s, expr);
                find_subexprs(cx, s, syms, c, exprlist, tag)
            } else {
                Err(cx.error("invalid expression in 'FindSubexprs'"))
            }
        }
        LANGSXP => {
            let head = car(cx, s, expr);
            if same(cx, head, syms.paren) {
                let inner = cadr(cx, s, expr);
                find_subexprs(cx, s, syms, inner, exprlist, tag)
            } else {
                let mut e = cdr(cx, s, expr);
                while e.bind(cx).sexptype() != NILSXP {
                    let cur = car(cx, s, e);
                    let k = find_subexprs(cx, s, syms, cur, exprlist, tag)?;
                    if k != 0 {
                        let v = make_variable(cx, s, k, tag)?;
                        cx.set_car(e, v);
                    }
                    e = cdr(cx, s, e);
                }
                accumulate(cx, s, expr, exprlist)
            }
        }
        _ => Err(cx.error("invalid expression in 'FindSubexprs'")),
    }
}

#[cold]
fn count_occurrences(cx: &Cx, s: Scope<'_>, sym: Root<'_>, lst: Root<'_>) -> usize {
    match lst.bind(cx).sexptype() {
        SYMSXP => usize::from(same(cx, lst, sym)),
        LISTSXP | LANGSXP => {
            let c = car(cx, s, lst);
            let d = cdr(cx, s, lst);
            count_occurrences(cx, s, sym, c) + count_occurrences(cx, s, sym, d)
        }
        _ => 0,
    }
}

#[cold]
fn replace_sym<'s>(cx: &mut Cx, s: Scope<'s>, sym: Root<'_>, expr: Root<'s>, lst: Root<'s>) -> Root<'s> {
    match lst.bind(cx).sexptype() {
        SYMSXP => {
            if same(cx, lst, sym) {
                expr
            } else {
                lst
            }
        }
        LISTSXP | LANGSXP => {
            let c = car(cx, s, lst);
            let nc = replace_sym(cx, s, sym, expr, c);
            cx.set_car(lst, nc);
            let d = cdr(cx, s, lst);
            let nd = replace_sym(cx, s, sym, expr, d);
            cx.set_cdr(lst, nd);
            lst
        }
        _ => lst,
    }
}

#[cold]
fn scalar_char<'s>(cx: &mut Cx, s: Scope<'s>, ch: Root<'_>) -> RResult<Root<'s>> {
    let out = alloc_str(cx, s, 1)?;
    set_str_char(cx, out, 0, ch)?;
    Ok(out)
}

#[cold]
fn create_grad<'s>(cx: &mut Cx, s: Scope<'s>, names: Root<'_>) -> RResult<Root<'s>> {
    let n = xlength(cx, names)?;
    let c_sym = install(cx, s, b"c")?;
    let mut name_args = Vec::with_capacity(n);
    for i in 0..n {
        let ch = {
            let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
            s.root(cx, nv.get(i).as_ref())
        };
        name_args.push(scalar_char(cx, s, ch)?);
    }
    let c_call = make_call(cx, s, c_sym, &name_args)?;
    let nil = s.root(cx, cx.nil());
    let list_sym = install(cx, s, b"list")?;
    let dimnames = lang3(cx, s, list_sym, nil, c_call)?;

    let len_sym = install(cx, s, b"length")?;
    let val_sym = install(cx, s, b".value")?;
    let len_call = lang2(cx, s, len_sym, val_sym)?;
    let n_int = scalar_int(cx, s, n as i32)?;
    let dim = lang3(cx, s, c_sym, len_call, n_int)?;

    let data = scalar_real(cx, s, 0.0)?;
    let arr_sym = install(cx, s, b"array")?;
    let arr = lang4(cx, s, arr_sym, data, dim, dimnames)?;
    let assign_sym = install(cx, s, b"<-")?;
    let grad_sym = install(cx, s, b".grad")?;
    lang3(cx, s, assign_sym, grad_sym, arr)
}

#[cold]
fn create_hess<'s>(cx: &mut Cx, s: Scope<'s>, names: Root<'_>) -> RResult<Root<'s>> {
    let n = xlength(cx, names)?;
    let c_sym = install(cx, s, b"c")?;
    let mut name_args = Vec::with_capacity(n);
    for i in 0..n {
        let ch = {
            let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
            s.root(cx, nv.get(i).as_ref())
        };
        name_args.push(scalar_char(cx, s, ch)?);
    }
    let c_call = make_call(cx, s, c_sym, &name_args)?;
    let o = s.out(cx);
    let c_call2 = o.root();
    cx.duplicate(c_call, o)?;
    let nil = s.root(cx, cx.nil());
    let list_sym = install(cx, s, b"list")?;
    let dimnames = lang4(cx, s, list_sym, nil, c_call, c_call2)?;

    let len_sym = install(cx, s, b"length")?;
    let val_sym = install(cx, s, b".value")?;
    let len_call = lang2(cx, s, len_sym, val_sym)?;
    let n_int1 = scalar_int(cx, s, n as i32)?;
    let n_int2 = scalar_int(cx, s, n as i32)?;
    let dim = lang4(cx, s, c_sym, len_call, n_int1, n_int2)?;

    let data = scalar_real(cx, s, 0.0)?;
    let arr_sym = install(cx, s, b"array")?;
    let arr = lang4(cx, s, arr_sym, data, dim, dimnames)?;
    let assign_sym = install(cx, s, b"<-")?;
    let hess_sym = install(cx, s, b".hessian")?;
    lang3(cx, s, assign_sym, hess_sym, arr)
}

#[cold]
fn deriv_assign<'s>(cx: &mut Cx, s: Scope<'s>, name_ch: Root<'_>, expr: Root<'_>) -> RResult<Root<'s>> {
    let newname = scalar_char(cx, s, name_ch)?;
    let bracket = install(cx, s, b"[")?;
    let grad = install(cx, s, b".grad")?;
    let m = missing(cx, s);
    let lhs = lang4(cx, s, bracket, grad, m, newname)?;
    let assign = install(cx, s, b"<-")?;
    lang3(cx, s, assign, lhs, expr)
}

#[cold]
fn hess_assign1<'s>(cx: &mut Cx, s: Scope<'s>, name_ch: Root<'_>, expr: Root<'_>) -> RResult<Root<'s>> {
    let newname = scalar_char(cx, s, name_ch)?;
    let bracket = install(cx, s, b"[")?;
    let hess = install(cx, s, b".hessian")?;
    let m = missing(cx, s);
    let lhs = lang5(cx, s, bracket, hess, m, newname, newname)?;
    let assign = install(cx, s, b"<-")?;
    lang3(cx, s, assign, lhs, expr)
}

#[cold]
fn hess_assign2<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    name1_ch: Root<'_>,
    name2_ch: Root<'_>,
    expr: Root<'_>,
) -> RResult<Root<'s>> {
    let n1 = scalar_char(cx, s, name1_ch)?;
    let n2 = scalar_char(cx, s, name2_ch)?;
    let bracket = install(cx, s, b"[")?;
    let hess = install(cx, s, b".hessian")?;
    let m = missing(cx, s);
    let tmp1 = lang5(cx, s, bracket, hess, m, n1, n2)?;
    let tmp2 = lang5(cx, s, bracket, hess, m, n2, n1)?;
    let assign = install(cx, s, b"<-")?;
    let tmp3 = lang3(cx, s, assign, tmp2, expr)?;
    lang3(cx, s, assign, tmp1, tmp3)
}

#[cold]
fn add_attr_assign<'s>(cx: &mut Cx, s: Scope<'s>, attr_name: &[u8], rhs_name: &[u8]) -> RResult<Root<'s>> {
    let attr_str = scalar_str(cx, s, attr_name)?;
    let attr_sym = install(cx, s, b"attr")?;
    let val_sym = install(cx, s, b".value")?;
    let lhs = lang3(cx, s, attr_sym, val_sym, attr_str)?;
    let assign = install(cx, s, b"<-")?;
    let rhs = install(cx, s, rhs_name)?;
    lang3(cx, s, assign, lhs, rhs)
}

#[cold]
fn prune<'s>(cx: &mut Cx, s: Scope<'s>, lst: Root<'s>) -> Root<'s> {
    if lst.bind(cx).sexptype() == NILSXP {
        return lst;
    }
    let d = cdr(cx, s, lst);
    let pruned_d = prune(cx, s, d);
    cx.set_cdr(lst, pruned_d);
    let c = car(cx, s, lst);
    if is_missing(cx, c) { pruned_d } else { lst }
}

#[cold]
fn dup<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.duplicate(x, o)?;
    Ok(r)
}

#[cold]
fn install_char<'s>(cx: &mut Cx, s: Scope<'s>, names: Root<'_>, idx: usize) -> RResult<Root<'s>> {
    let bytes = {
        let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(nv.get(idx)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|m| m.to_string())
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };
    install(cx, s, &bytes)
}

#[cold]
fn mk_closure<'s>(cx: &mut Cx, s: Scope<'s>, formals: Root<'_>, body: Root<'_>, rho: Root<'_>) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        // SAFETY: rooted objects of this isolate; CLOSXP has car = formals, cdr = body, tag = rho.
        let x =
            unsafe { cx.alloc_node_raw(CLOSXP, formals.bind(cx).sexp(), body.bind(cx).sexp(), rho.bind(cx).sexp()) }?;
        // SAFETY: fresh node of this isolate.
        Ok(unsafe { Ref::from_sexp(x, cx) })
    })
}

/// `.External(C_deriv, expr, namevec, function.arg, tag, hessian)`
// R: stats/src/deriv.c:deriv
#[cold]
pub(super) fn deriv(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };
    let syms = DerivSyms::new(cx, s)?;
    let brace = install(cx, s, b"{")?;
    let exprlist = build_root(cx, s, |cx| cx.lcons(brace.bind(cx), cx.nil()))?;

    let expr0 = args[0];
    let expr = if expr0.bind(cx).sexptype() == EXPRSXP {
        let ev = expr0.bind(cx).as_vector::<Ref<'_>>().unwrap();
        if ev.is_empty() {
            return Err(cx.error("attempt access index 0/0 in VECTOR_ELT"));
        }
        s.root(cx, ev.get(0))
    } else {
        expr0
    };
    let names = args[1];
    let nderiv = xlength(cx, names)?;
    if names.bind(cx).sexptype() != STRSXP || nderiv < 1 {
        return Err(cx.error("invalid variable names"));
    }
    let funarg = args[2];
    let stag = args[3];
    if stag.bind(cx).sexptype() != STRSXP || xlength(cx, stag)? < 1 {
        return Err(cx.error("invalid tag"));
    }
    let tag_bytes = {
        let tv = stag.bind(cx).as_vector::<Char<'_>>().unwrap();
        if tv.get(0).bytes().is_empty() {
            return Err(cx.error("invalid tag"));
        }
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(tv.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|m| m.to_string())
    };
    let tag_bytes = match tag_bytes {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };
    if tag_bytes.len() > 60 {
        return Err(cx.error("invalid tag"));
    }
    let tag = String::from_utf8_lossy(&tag_bytes).into_owned();
    let hessian = as_logical(cx, args[4])? != 0;

    let ans = dup(cx, s, expr)?;
    let f_index = find_subexprs(cx, s, &syms, ans, exprlist, &tag)?;
    let mut d_index = vec![0usize; nderiv];
    let mut d2_index = if hessian { vec![0usize; (nderiv * (1 + nderiv)) / 2] } else { Vec::new() };

    let mut k = 0usize;
    for i in 0..nderiv {
        let vi = install_char(cx, s, names, i)?;
        let a = dup(cx, s, expr)?;
        let da = deriv_d(cx, s, &syms, a, vi)?;
        let da_copy = dup(cx, s, da)?;
        d_index[i] = find_subexprs(cx, s, &syms, da, exprlist, &tag)?;
        if hessian {
            for j in i..nderiv {
                let vj = install_char(cx, s, names, j)?;
                let a2 = dup(cx, s, da_copy)?;
                let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                d2_index[k] = find_subexprs(cx, s, &syms, d2a, exprlist, &tag)?;
                k += 1;
            }
        }
    }

    let nexpr = xlength(cx, exprlist)? - 1;
    if f_index != 0 {
        let v = make_variable(cx, s, f_index, &tag)?;
        accumulate2(cx, s, v, exprlist)?;
    } else {
        let _ = dup(cx, s, expr)?;
        accumulate2(cx, s, expr, exprlist)?;
    }
    let nil = s.root(cx, cx.nil());
    accumulate2(cx, s, nil, exprlist)?;
    if hessian {
        accumulate2(cx, s, nil, exprlist)?;
    }

    let m = missing(cx, s);
    k = 0;
    for i in 0..nderiv {
        if d_index[i] != 0 {
            let v = make_variable(cx, s, d_index[i], &tag)?;
            accumulate2(cx, s, v, exprlist)?;
            if hessian {
                let vi = install_char(cx, s, names, i)?;
                let a = dup(cx, s, expr)?;
                let da = deriv_d(cx, s, &syms, a, vi)?;
                for j in i..nderiv {
                    if d2_index[k] != 0 {
                        let v2 = make_variable(cx, s, d2_index[k], &tag)?;
                        accumulate2(cx, s, v2, exprlist)?;
                    } else {
                        let vj = install_char(cx, s, names, j)?;
                        let a2 = dup(cx, s, da)?;
                        let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                        accumulate2(cx, s, d2a, exprlist)?;
                    }
                    k += 1;
                }
            }
        } else {
            let vi = install_char(cx, s, names, i)?;
            let a = dup(cx, s, expr)?;
            let da = deriv_d(cx, s, &syms, a, vi)?;
            accumulate2(cx, s, da, exprlist)?;
            if hessian {
                for j in i..nderiv {
                    if d2_index[k] != 0 {
                        let v2 = make_variable(cx, s, d2_index[k], &tag)?;
                        accumulate2(cx, s, v2, exprlist)?;
                    } else {
                        let vj = install_char(cx, s, names, j)?;
                        let a2 = dup(cx, s, da)?;
                        let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                        if is_zero(cx, d2a) {
                            accumulate2(cx, s, m, exprlist)?;
                        } else {
                            accumulate2(cx, s, d2a, exprlist)?;
                        }
                    }
                    k += 1;
                }
            }
        }
    }

    accumulate2(cx, s, nil, exprlist)?;
    accumulate2(cx, s, nil, exprlist)?;
    if hessian {
        accumulate2(cx, s, nil, exprlist)?;
    }

    let assign_sym = install(cx, s, b"<-")?;
    let mut cur = cdr(cx, s, exprlist);
    for i in 0..nexpr {
        let var_i = make_variable(cx, s, i + 1, &tag)?;
        let rest = cdr(cx, s, cur);
        if count_occurrences(cx, s, var_i, rest) < 2 {
            let val = car(cx, s, cur);
            let replaced = replace_sym(cx, s, var_i, val, rest);
            cx.set_cdr(cur, replaced);
            cx.set_car(cur, m);
        } else {
            let val = car(cx, s, cur);
            let pval = add_parens(cx, s, &syms, val)?;
            let stmt = lang3(cx, s, assign_sym, var_i, pval)?;
            cx.set_car(cur, stmt);
        }
        cur = cdr(cx, s, cur);
    }

    // .value <- ...
    let val_sym = install(cx, s, b".value")?;
    let v_expr = add_parens(cx, s, &syms, car(cx, s, cur))?;
    let v_stmt = lang3(cx, s, assign_sym, val_sym, v_expr)?;
    cx.set_car(cur, v_stmt);
    cur = cdr(cx, s, cur);

    // .grad <- ...
    let cg = create_grad(cx, s, names)?;
    cx.set_car(cur, cg);
    cur = cdr(cx, s, cur);

    // .hessian <- ...
    if hessian {
        let ch = create_hess(cx, s, names)?;
        cx.set_car(cur, ch);
        cur = cdr(cx, s, cur);
    }

    // .grad[, "..."] <- ...
    for i in 0..nderiv {
        let ni = {
            let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
            s.root(cx, nv.get(i).as_ref())
        };
        let pe = add_parens(cx, s, &syms, car(cx, s, cur))?;
        let da = deriv_assign(cx, s, ni, pe)?;
        cx.set_car(cur, da);
        cur = cdr(cx, s, cur);
        if hessian {
            for j in i..nderiv {
                let c = car(cx, s, cur);
                if !is_missing(cx, c) {
                    let pe2 = add_parens(cx, s, &syms, c)?;
                    let stmt = if i == j {
                        hess_assign1(cx, s, ni, pe2)?
                    } else {
                        let nj = {
                            let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
                            s.root(cx, nv.get(j).as_ref())
                        };
                        hess_assign2(cx, s, ni, nj, pe2)?
                    };
                    cx.set_car(cur, stmt);
                }
                cur = cdr(cx, s, cur);
            }
        }
    }

    // attr(.value, "gradient") <- .grad
    let ag = add_attr_assign(cx, s, b"gradient", b".grad")?;
    cx.set_car(cur, ag);
    cur = cdr(cx, s, cur);
    if hessian {
        let ah = add_attr_assign(cx, s, b"hessian", b".hessian")?;
        cx.set_car(cur, ah);
        cur = cdr(cx, s, cur);
    }
    cx.set_car(cur, val_sym);

    let pruned = prune(cx, s, cdr(cx, s, exprlist));
    cx.set_cdr(exprlist, pruned);

    let funarg = if funarg.bind(cx).sexptype() == LGLSXP && read_lgl_vec(cx, funarg)?.first().copied().unwrap_or(0) != 0
    {
        names
    } else {
        funarg
    };

    let result = if funarg.bind(cx).sexptype() == CLOSXP {
        let formals = s.root(cx, node_car(cx, funarg.bind(cx)));
        let rho = s.root(cx, node_tag(cx, funarg.bind(cx)));
        mk_closure(cx, s, formals, exprlist, rho)?
    } else if funarg.bind(cx).sexptype() == STRSXP {
        let fn_names = dup(cx, s, funarg)?;
        let n_fn = xlength(cx, fn_names)?;
        let mut formals = s.root(cx, cx.nil());
        for i in (0..n_fn).rev() {
            let cell_r = build_root(cx, s, |cx| cx.cons(cx.missing_arg(), formals.bind(cx)))?;
            let sym_i = install_char(cx, s, fn_names, i)?;
            cx.set_tag(cell_r, sym_i);
            formals = cell_r;
        }
        let global = s.root(cx, cx.global_env());
        mk_closure(cx, s, formals, exprlist, global)?
    } else {
        let ev = build_root(cx, s, |cx| cx.alloc_expression(1).map(|v| v.finish().as_ref()))?;
        set_vec_elt(cx, ev, 0, exprlist)?;
        ev
    };

    Ok(sexp(cx, result))
}
