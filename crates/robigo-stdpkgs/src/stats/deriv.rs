use super::common::*;
use robigo_heap::NA_REAL;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp, View};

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

#[inline]
fn is_zero(cx: &mut Cx, x: Root<'_>) -> bool {
    let r = x.bind(cx);
    if !r.is_object() {
        return match r.view() {
            View::Real(v) => !v.is_empty() && v.get(0) == 0.0,
            View::Int(v) => !v.is_empty() && v.get(0) == 0,
            View::Lgl(v) => !v.is_empty() && v.get(0).0 == 0,
            View::Alt(_) => is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 0.0),
            _ => false,
        };
    }
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 0.0)
}

#[inline]
fn is_one(cx: &mut Cx, x: Root<'_>) -> bool {
    let r = x.bind(cx);
    if !r.is_object() {
        return match r.view() {
            View::Real(v) => !v.is_empty() && v.get(0) == 1.0,
            View::Int(v) => !v.is_empty() && v.get(0) == 1,
            View::Lgl(v) => !v.is_empty() && v.get(0).0 == 1,
            View::Alt(_) => is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 1.0),
            _ => false,
        };
    }
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 1.0)
}

fn is_uminus(cx: &mut Cx, syms: &DerivSyms<'_>, x: Root<'_>) -> RResult<bool> {
    let r = x.bind(cx);
    if r.sexptype() == LANGSXP && node_car(cx, r).sexp() == syms.minus.bind(cx).sexp() {
        let c1 = node_cdr(cx, r);
        let c2 = node_cdr(cx, c1);
        if c2.sexptype() == NILSXP {
            Ok(true)
        } else if node_cdr(cx, c2).sexptype() == NILSXP {
            Ok(node_car(cx, c2).sexp() == cx.missing_arg().sexp())
        } else {
            Err(cx.error("invalid form in unary minus check"))
        }
    } else {
        Ok(false)
    }
}

fn lang2<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1])
}

fn lang3<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>, a2: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1, a2])
}

fn lang4<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a1: Root<'_>, a2: Root<'_>, a3: Root<'_>) -> RResult<Root<'s>> {
    make_call(cx, s, f, &[a1, a2, a3])
}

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

// R: stats/src/deriv.c:D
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
fn is_binop_ref(cx: &Cx, r: Ref<'_>, sym: Root<'_>) -> bool {
    if r.sexptype() != LANGSXP || node_car(cx, r).sexp() != sym.bind(cx).sexp() {
        return false;
    }
    let c1 = node_cdr(cx, r);
    let c2 = node_cdr(cx, c1);
    c1.sexptype() == LISTSXP && c2.sexptype() == LISTSXP && node_cdr(cx, c2).sexptype() == NILSXP
}

fn wrap_arg_in_parens(cx: &mut Cx, syms: &DerivSyms<'_>, expr: Root<'_>, second_arg: bool) -> RResult<()> {
    cx.scope(|cx, s| {
        let r = expr.bind(cx);
        let cell_ref = if second_arg { node_cdr(cx, node_cdr(cx, r)) } else { node_cdr(cx, r) };
        let cell = s.root(cx, cell_ref);
        let arg = s.root(cx, node_car(cx, cell_ref));
        let wrapped = lang2(cx, s, syms.paren, arg)?;
        cx.set_car(cell, wrapped);
        Ok(())
    })
}

fn add_parens(cx: &mut Cx, syms: &DerivSyms<'_>, expr: Root<'_>) -> RResult<()> {
    if expr.bind(cx).sexptype() != LANGSXP {
        return Ok(());
    }
    // Recurse only into LANGSXP arguments using a local scope so temporary
    // roots never accumulate on the caller's outer scope.
    let mut arg_idx = 0usize;
    loop {
        let next_lang = {
            let mut cur = node_cdr(cx, expr.bind(cx));
            let mut k = 0usize;
            while k < arg_idx && cur.sexptype() != NILSXP {
                cur = node_cdr(cx, cur);
                k += 1;
            }
            if cur.sexptype() == NILSXP {
                break;
            }
            let c = node_car(cx, cur);
            c.sexptype() == LANGSXP
        };
        if next_lang {
            cx.scope(|cx, s| {
                let mut cur = node_cdr(cx, expr.bind(cx));
                for _ in 0..arg_idx {
                    cur = node_cdr(cx, cur);
                }
                let child = s.root(cx, node_car(cx, cur));
                add_parens(cx, syms, child)
            })?;
        }
        arg_idx += 1;
    }

    let r = expr.bind(cx);
    if is_binop_ref(cx, r, syms.plus) {
        let a2 = node_car(cx, node_cdr(cx, node_cdr(cx, r)));
        if is_binop_ref(cx, a2, syms.plus) {
            wrap_arg_in_parens(cx, syms, expr, true)?;
        }
    } else if is_binop_ref(cx, r, syms.minus) {
        let a2 = node_car(cx, node_cdr(cx, node_cdr(cx, r)));
        if is_binop_ref(cx, a2, syms.plus) || is_binop_ref(cx, a2, syms.minus) {
            wrap_arg_in_parens(cx, syms, expr, true)?;
        }
    } else if is_binop_ref(cx, r, syms.times) || is_binop_ref(cx, r, syms.divide) {
        let a2 = node_car(cx, node_cdr(cx, node_cdr(cx, r)));
        let wrap_a2 = is_binop_ref(cx, a2, syms.plus)
            || is_binop_ref(cx, a2, syms.minus)
            || is_binop_ref(cx, a2, syms.times)
            || is_binop_ref(cx, a2, syms.divide);
        let a1 = node_car(cx, node_cdr(cx, r));
        let wrap_a1 = is_binop_ref(cx, a1, syms.plus) || is_binop_ref(cx, a1, syms.minus);
        if wrap_a2 {
            wrap_arg_in_parens(cx, syms, expr, true)?;
        }
        if wrap_a1 {
            wrap_arg_in_parens(cx, syms, expr, false)?;
        }
    } else if is_binop_ref(cx, r, syms.power) {
        let a1 = node_car(cx, node_cdr(cx, r));
        let wrap_a1 = is_binop_ref(cx, a1, syms.power);
        let a2 = node_car(cx, node_cdr(cx, node_cdr(cx, r)));
        let wrap_a2 = is_binop_ref(cx, a2, syms.plus)
            || is_binop_ref(cx, a2, syms.minus)
            || is_binop_ref(cx, a2, syms.times)
            || is_binop_ref(cx, a2, syms.divide);
        if wrap_a1 {
            wrap_arg_in_parens(cx, syms, expr, false)?;
        }
        if wrap_a2 {
            wrap_arg_in_parens(cx, syms, expr, true)?;
        }
    }
    Ok(())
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

// R: stats/src/deriv.c:doD
pub fn do_d(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
    add_parens(cx, &syms, d_expr)?;
    Ok(sexp(cx, d_expr))
}

enum ExprEqErr {
    Invalid,
    AltRep,
}

fn expr_equal_ref<'g>(cx: &'g Cx, mut e1: Ref<'g>, mut e2: Ref<'g>) -> Result<bool, ExprEqErr> {
    loop {
        let t1 = e1.sexptype();
        let t2 = e2.sexptype();
        if t1 != t2 {
            return Ok(false);
        }
        match t1 {
            NILSXP => return Ok(true),
            SYMSXP => return Ok(e1.sexp() == e2.sexp()),
            LGLSXP => match (e1.view(), e2.view()) {
                (View::Lgl(v1), View::Lgl(v2)) if !v1.is_empty() && !v2.is_empty() => {
                    return Ok(v1.get(0).0 == v2.get(0).0);
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            INTSXP => match (e1.view(), e2.view()) {
                (View::Int(v1), View::Int(v2)) if !v1.is_empty() && !v2.is_empty() => {
                    return Ok(v1.get(0) == v2.get(0));
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            REALSXP => match (e1.view(), e2.view()) {
                (View::Real(v1), View::Real(v2)) if !v1.is_empty() && !v2.is_empty() => {
                    return Ok(v1.get(0) == v2.get(0));
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            CPLXSXP => match (e1.view(), e2.view()) {
                (View::Cplx(v1), View::Cplx(v2)) if !v1.is_empty() && !v2.is_empty() => {
                    let (c1, c2) = (v1.get(0), v2.get(0));
                    return Ok(c1.r == c2.r && c1.i == c2.i);
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            LANGSXP | LISTSXP => {
                if !expr_equal_ref(cx, node_car(cx, e1), node_car(cx, e2))? {
                    return Ok(false);
                }
                e1 = node_cdr(cx, e1);
                e2 = node_cdr(cx, e2);
            }
            _ => return Err(ExprEqErr::Invalid),
        }
    }
}

#[cold]
fn expr_equal_slow(cx: &mut Cx, e1: Root<'_>, e2: Root<'_>) -> RResult<bool> {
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
        LANGSXP | LISTSXP => cx.scope(|cx, s| {
            let (c1, d1) = (car(cx, s, e1), cdr(cx, s, e1));
            let (c2, d2) = (car(cx, s, e2), cdr(cx, s, e2));
            Ok(expr_equal_slow(cx, c1, c2)? && expr_equal_slow(cx, d1, d2)?)
        }),
        _ => Err(cx.error("invalid expression in 'equal'")),
    }
}

#[inline]
fn mix64(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^ (h >> 32)
}

fn expr_hash_ref<'g>(cx: &'g Cx, mut e: Ref<'g>) -> Result<u64, ExprEqErr> {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    loop {
        let ty = e.sexptype();
        h = mix64(h, ty as u64);
        match ty {
            NILSXP => return Ok(h),
            SYMSXP => {
                let id = e.as_sym().unwrap().id().0 as u64;
                return Ok(mix64(h, id));
            }
            LGLSXP => match e.view() {
                View::Lgl(v) if !v.is_empty() => return Ok(mix64(h, v.get(0).0 as u64)),
                _ => return Err(ExprEqErr::AltRep),
            },
            INTSXP => match e.view() {
                View::Int(v) if !v.is_empty() => return Ok(mix64(h, v.get(0) as u64)),
                _ => return Err(ExprEqErr::AltRep),
            },
            REALSXP => match e.view() {
                View::Real(v) if !v.is_empty() => {
                    let x = v.get(0);
                    let bits = if x == 0.0 { 0u64 } else { x.to_bits() };
                    return Ok(mix64(h, bits));
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            CPLXSXP => match e.view() {
                View::Cplx(v) if !v.is_empty() => {
                    let c = v.get(0);
                    let rb = if c.r == 0.0 { 0u64 } else { c.r.to_bits() };
                    let ib = if c.i == 0.0 { 0u64 } else { c.i.to_bits() };
                    return Ok(mix64(mix64(h, rb), ib));
                }
                _ => return Err(ExprEqErr::AltRep),
            },
            LANGSXP | LISTSXP => {
                let ch = expr_hash_ref(cx, node_car(cx, e))?;
                h = mix64(h, ch);
                e = node_cdr(cx, e);
            }
            _ => return Err(ExprEqErr::Invalid),
        }
    }
}

struct ExprList<'s> {
    head: Root<'s>,
    tail: Root<'s>,
    entries: Vec<Root<'s>>,
    hashes: Vec<u64>,
    var_syms: Vec<Option<Root<'s>>>,
    buckets: Vec<u32>,
    next: Vec<u32>,
}

impl<'s> ExprList<'s> {
    fn new(head: Root<'s>) -> Self {
        Self {
            head,
            tail: head,
            entries: Vec::with_capacity(32),
            hashes: Vec::with_capacity(32),
            var_syms: Vec::with_capacity(32),
            buckets: vec![u32::MAX; 64],
            next: Vec::with_capacity(32),
        }
    }

    fn append_cell(&mut self, cx: &mut Cx, s: Scope<'s>, expr: Root<'_>) -> RResult<()> {
        let cell = build_root(cx, s, |cx| cx.cons(expr.bind(cx), cx.nil()))?;
        cx.set_cdr(self.tail, cell);
        self.tail = cell;
        Ok(())
    }

    fn rehash(&mut self) {
        let new_len = self.buckets.len() * 2;
        let mask = new_len - 1;
        self.buckets.clear();
        self.buckets.resize(new_len, u32::MAX);
        for (idx, &h) in self.hashes.iter().enumerate() {
            let slot = (h as usize) & mask;
            self.next[idx] = self.buckets[slot];
            self.buckets[slot] = idx as u32;
        }
    }

    fn accumulate(&mut self, cx: &mut Cx, s: Scope<'s>, expr: Root<'s>) -> RResult<usize> {
        match expr_hash_ref(cx, expr.bind(cx)) {
            Ok(h) => {
                let mask = self.buckets.len() - 1;
                let slot = (h as usize) & mask;
                let mut cur = self.buckets[slot];
                while cur != u32::MAX {
                    let idx = cur as usize;
                    if self.hashes[idx] == h {
                        let eq = match expr_equal_ref(cx, expr.bind(cx), self.entries[idx].bind(cx)) {
                            Ok(b) => b,
                            Err(ExprEqErr::Invalid) => return Err(cx.error("invalid expression in 'equal'")),
                            Err(ExprEqErr::AltRep) => expr_equal_slow(cx, expr, self.entries[idx])?,
                        };
                        if eq {
                            return Ok(idx + 1);
                        }
                    }
                    cur = self.next[idx];
                }
                self.append_cell(cx, s, expr)?;
                let idx = self.entries.len();
                self.entries.push(expr);
                self.hashes.push(h);
                self.var_syms.push(None);
                self.next.push(self.buckets[slot]);
                self.buckets[slot] = idx as u32;
                if self.entries.len() * 2 > self.buckets.len() {
                    self.rehash();
                }
                Ok(idx + 1)
            }
            Err(ExprEqErr::Invalid) => Err(cx.error("invalid expression in 'equal'")),
            Err(ExprEqErr::AltRep) => {
                for (idx, &existing) in self.entries.iter().enumerate() {
                    if expr_equal_slow(cx, expr, existing)? {
                        return Ok(idx + 1);
                    }
                }
                self.append_cell(cx, s, expr)?;
                self.entries.push(expr);
                self.hashes.push(0);
                self.var_syms.push(None);
                self.next.push(u32::MAX);
                Ok(self.entries.len())
            }
        }
    }

    fn var_sym(&mut self, cx: &mut Cx, s: Scope<'s>, k: usize, tag: &str) -> RResult<Root<'s>> {
        if let Some(sym) = self.var_syms[k - 1] {
            return Ok(sym);
        }
        let sym = make_variable(cx, s, k, tag)?;
        self.var_syms[k - 1] = Some(sym);
        Ok(sym)
    }
}

fn make_variable<'s>(cx: &mut Cx, s: Scope<'s>, k: usize, tag: &str) -> RResult<Root<'s>> {
    let mut buf = [0u8; 64];
    let tlen = tag.len();
    let mut digits = [0u8; 20];
    let mut dlen = 0usize;
    let mut n = k;
    loop {
        digits[dlen] = b'0' + (n % 10) as u8;
        dlen += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if tlen + dlen >= 64 {
        return Err(cx.error("too many variables"));
    }
    buf[..tlen].copy_from_slice(tag.as_bytes());
    for i in 0..dlen {
        buf[tlen + i] = digits[dlen - 1 - i];
    }
    install(cx, s, &buf[..tlen + dlen])
}

fn find_subexprs<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    syms: &DerivSyms<'s>,
    expr: Root<'s>,
    exprlist: &mut ExprList<'s>,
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
            if node_car(cx, expr.bind(cx)).sexp() == syms.paren.bind(cx).sexp() {
                let inner = cadr(cx, s, expr);
                find_subexprs(cx, s, syms, inner, exprlist, tag)
            } else {
                let mut e = cdr(cx, s, expr);
                while e.bind(cx).sexptype() != NILSXP {
                    let cur = car(cx, s, e);
                    let k = find_subexprs(cx, s, syms, cur, exprlist, tag)?;
                    if k != 0 {
                        let v = exprlist.var_sym(cx, s, k, tag)?;
                        cx.set_car(e, v);
                    }
                    e = cdr(cx, s, e);
                }
                exprlist.accumulate(cx, s, expr)
            }
        }
        _ => Err(cx.error("invalid expression in 'FindSubexprs'")),
    }
}

fn expr_has_tag_prefix<'g>(cx: &'g Cx, mut e: Ref<'g>, prefix: &[u8]) -> bool {
    loop {
        match e.sexptype() {
            SYMSXP => return e.as_sym().is_some_and(|sym| sym.name_bytes().starts_with(prefix)),
            LISTSXP | LANGSXP => {
                if expr_has_tag_prefix(cx, node_car(cx, e), prefix) {
                    return true;
                }
                e = node_cdr(cx, e);
            }
            _ => return false,
        }
    }
}

fn count_occurrences_capped<'g>(cx: &'g Cx, sym: Sexp, mut lst: Ref<'g>, mut count: usize) -> usize {
    loop {
        match lst.sexptype() {
            SYMSXP => return count + usize::from(lst.sexp() == sym),
            LISTSXP | LANGSXP => {
                count = count_occurrences_capped(cx, sym, node_car(cx, lst), count);
                if count >= 2 {
                    return count;
                }
                lst = node_cdr(cx, lst);
            }
            _ => return count,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_var_uses<'g, 's>(
    cx: &'g Cx,
    s: Scope<'s>,
    mut node: Ref<'g>,
    mut parent: Ref<'g>,
    mut is_car: bool,
    cell_idx: usize,
    sym_table: &[(u32, u32)],
    counts: &mut [u32],
    first_use: &mut [Option<(Root<'s>, bool)>],
) {
    let mask = sym_table.len() - 1;
    loop {
        match node.sexptype() {
            SYMSXP => {
                let sid = node.as_sym().unwrap().id().0;
                let mut slot = ((sid.wrapping_mul(0x9e37_79b9)) as usize) & mask;
                loop {
                    let (k, v) = sym_table[slot];
                    if k == u32::MAX {
                        break;
                    }
                    if k == sid {
                        let idx = v as usize;
                        if cell_idx > idx {
                            counts[idx] += 1;
                            if counts[idx] == 1 {
                                first_use[idx] = Some((s.root(cx, parent), is_car));
                            }
                        }
                        break;
                    }
                    slot = (slot + 1) & mask;
                }
                return;
            }
            LISTSXP | LANGSXP => {
                let c = node_car(cx, node);
                scan_var_uses(cx, s, c, node, true, cell_idx, sym_table, counts, first_use);
                parent = node;
                is_car = false;
                node = node_cdr(cx, node);
            }
            _ => return,
        }
    }
}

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

fn scalar_char<'s>(cx: &mut Cx, s: Scope<'s>, ch: Root<'_>) -> RResult<Root<'s>> {
    let out = alloc_str(cx, s, 1)?;
    set_str_char(cx, out, 0, ch)?;
    Ok(out)
}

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

fn deriv_assign<'s>(cx: &mut Cx, s: Scope<'s>, name_ch: Root<'_>, expr: Root<'_>) -> RResult<Root<'s>> {
    let newname = scalar_char(cx, s, name_ch)?;
    let bracket = install(cx, s, b"[")?;
    let grad = install(cx, s, b".grad")?;
    let m = missing(cx, s);
    let lhs = lang4(cx, s, bracket, grad, m, newname)?;
    let assign = install(cx, s, b"<-")?;
    lang3(cx, s, assign, lhs, expr)
}

fn hess_assign1<'s>(cx: &mut Cx, s: Scope<'s>, name_ch: Root<'_>, expr: Root<'_>) -> RResult<Root<'s>> {
    let newname = scalar_char(cx, s, name_ch)?;
    let bracket = install(cx, s, b"[")?;
    let hess = install(cx, s, b".hessian")?;
    let m = missing(cx, s);
    let lhs = lang5(cx, s, bracket, hess, m, newname, newname)?;
    let assign = install(cx, s, b"<-")?;
    lang3(cx, s, assign, lhs, expr)
}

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

fn add_attr_assign<'s>(cx: &mut Cx, s: Scope<'s>, attr_name: &[u8], rhs_name: &[u8]) -> RResult<Root<'s>> {
    let attr_str = scalar_str(cx, s, attr_name)?;
    let attr_sym = install(cx, s, b"attr")?;
    let val_sym = install(cx, s, b".value")?;
    let lhs = lang3(cx, s, attr_sym, val_sym, attr_str)?;
    let assign = install(cx, s, b"<-")?;
    let rhs = install(cx, s, rhs_name)?;
    lang3(cx, s, assign, lhs, rhs)
}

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

fn dup<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.duplicate(x, o)?;
    Ok(r)
}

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

fn mk_closure<'s>(cx: &mut Cx, s: Scope<'s>, formals: Root<'_>, body: Root<'_>, rho: Root<'_>) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.closure(formals.bind(cx), body.bind(cx), rho.bind(cx)))
}

// R: stats/src/deriv.c:deriv
pub fn deriv(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };
    let syms = DerivSyms::new(cx, s)?;
    let brace = install(cx, s, b"{")?;
    let exprlist_head = build_root(cx, s, |cx| cx.lcons(brace.bind(cx), cx.nil()))?;
    let mut exprlist = ExprList::new(exprlist_head);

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
    let has_tag_collision = expr_has_tag_prefix(cx, expr.bind(cx), tag.as_bytes());

    let mut name_syms = Vec::with_capacity(nderiv);
    for i in 0..nderiv {
        name_syms.push(install_char(cx, s, names, i)?);
    }

    let ans = dup(cx, s, expr)?;
    let f_index = find_subexprs(cx, s, &syms, ans, &mut exprlist, &tag)?;
    let mut d_index = vec![0usize; nderiv];
    let mut d2_index = if hessian { vec![0usize; (nderiv * (1 + nderiv)) / 2] } else { Vec::new() };
    let mut da_copies = Vec::with_capacity(nderiv);

    let mut k = 0usize;
    for i in 0..nderiv {
        let vi = name_syms[i];
        let a = dup(cx, s, expr)?;
        let da = deriv_d(cx, s, &syms, a, vi)?;
        let da_copy = dup(cx, s, da)?;
        da_copies.push(da_copy);
        d_index[i] = find_subexprs(cx, s, &syms, da, &mut exprlist, &tag)?;
        if hessian {
            for j in i..nderiv {
                let vj = name_syms[j];
                let a2 = dup(cx, s, da_copy)?;
                let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                d2_index[k] = find_subexprs(cx, s, &syms, d2a, &mut exprlist, &tag)?;
                k += 1;
            }
        }
    }

    let nexpr = exprlist.entries.len();
    if f_index != 0 {
        let v = exprlist.var_sym(cx, s, f_index, &tag)?;
        exprlist.append_cell(cx, s, v)?;
    } else {
        let _ = dup(cx, s, expr)?;
        exprlist.append_cell(cx, s, expr)?;
    }
    let nil = s.root(cx, cx.nil());
    exprlist.append_cell(cx, s, nil)?;
    if hessian {
        exprlist.append_cell(cx, s, nil)?;
    }

    let m = missing(cx, s);
    k = 0;
    for i in 0..nderiv {
        if d_index[i] != 0 {
            let v = exprlist.var_sym(cx, s, d_index[i], &tag)?;
            exprlist.append_cell(cx, s, v)?;
            if hessian {
                let da = da_copies[i];
                for j in i..nderiv {
                    if d2_index[k] != 0 {
                        let v2 = exprlist.var_sym(cx, s, d2_index[k], &tag)?;
                        exprlist.append_cell(cx, s, v2)?;
                    } else {
                        let vj = name_syms[j];
                        let a2 = dup(cx, s, da)?;
                        let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                        exprlist.append_cell(cx, s, d2a)?;
                    }
                    k += 1;
                }
            }
        } else {
            let da = da_copies[i];
            exprlist.append_cell(cx, s, da)?;
            if hessian {
                for j in i..nderiv {
                    if d2_index[k] != 0 {
                        let v2 = exprlist.var_sym(cx, s, d2_index[k], &tag)?;
                        exprlist.append_cell(cx, s, v2)?;
                    } else {
                        let vj = name_syms[j];
                        let a2 = dup(cx, s, da)?;
                        let d2a = deriv_d(cx, s, &syms, a2, vj)?;
                        if is_zero(cx, d2a) {
                            exprlist.append_cell(cx, s, m)?;
                        } else {
                            exprlist.append_cell(cx, s, d2a)?;
                        }
                    }
                    k += 1;
                }
            }
        }
    }

    exprlist.append_cell(cx, s, nil)?;
    exprlist.append_cell(cx, s, nil)?;
    if hessian {
        exprlist.append_cell(cx, s, nil)?;
    }

    let assign_sym = install(cx, s, b"<-")?;
    let mut cur = cdr(cx, s, exprlist.head);
    if !has_tag_collision && nexpr > 0 {
        for i in 0..nexpr {
            let _ = exprlist.var_sym(cx, s, i + 1, &tag)?;
        }
        let tsize = (nexpr * 2).next_power_of_two().max(16);
        let tmask = tsize - 1;
        let mut sym_table = vec![(u32::MAX, u32::MAX); tsize];
        for i in 0..nexpr {
            let sid = exprlist.var_syms[i].unwrap().bind(cx).as_sym().unwrap().id().0;
            let mut slot = ((sid.wrapping_mul(0x9e37_79b9)) as usize) & tmask;
            while sym_table[slot].0 != u32::MAX {
                slot = (slot + 1) & tmask;
            }
            sym_table[slot] = (sid, i as u32);
        }
        let mut counts = vec![0u32; nexpr];
        let mut first_use: Vec<Option<(Root<'_>, bool)>> = vec![None; nexpr];
        {
            let mut cell = node_cdr(cx, exprlist.head.bind(cx));
            let mut cell_idx = 0usize;
            while cell.sexptype() != NILSXP {
                scan_var_uses(cx, s, node_car(cx, cell), cell, true, cell_idx, &sym_table, &mut counts, &mut first_use);
                cell = node_cdr(cx, cell);
                cell_idx += 1;
            }
        }
        for i in 0..nexpr {
            let var_i = exprlist.var_syms[i].unwrap();
            if counts[i] < 2 {
                if let Some((parent, is_car)) = first_use[i] {
                    let val = car(cx, s, cur);
                    if is_car {
                        cx.set_car(parent, val);
                    } else {
                        cx.set_cdr(parent, val);
                    }
                }
                cx.set_car(cur, m);
            } else {
                let val = car(cx, s, cur);
                add_parens(cx, &syms, val)?;
                let stmt = lang3(cx, s, assign_sym, var_i, val)?;
                cx.set_car(cur, stmt);
            }
            cur = cdr(cx, s, cur);
        }
    } else {
        for i in 0..nexpr {
            let var_i = exprlist.var_sym(cx, s, i + 1, &tag)?;
            let rest = cdr(cx, s, cur);
            if count_occurrences_capped(cx, var_i.bind(cx).sexp(), rest.bind(cx), 0) < 2 {
                let val = car(cx, s, cur);
                let replaced = replace_sym(cx, s, var_i, val, rest);
                cx.set_cdr(cur, replaced);
                cx.set_car(cur, m);
            } else {
                let val = car(cx, s, cur);
                add_parens(cx, &syms, val)?;
                let stmt = lang3(cx, s, assign_sym, var_i, val)?;
                cx.set_car(cur, stmt);
            }
            cur = cdr(cx, s, cur);
        }
    }

    // .value <- ...
    let val_sym = install(cx, s, b".value")?;
    let v_expr = car(cx, s, cur);
    add_parens(cx, &syms, v_expr)?;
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
        let pe = car(cx, s, cur);
        add_parens(cx, &syms, pe)?;
        let da = deriv_assign(cx, s, ni, pe)?;
        cx.set_car(cur, da);
        cur = cdr(cx, s, cur);
        if hessian {
            for j in i..nderiv {
                let c = car(cx, s, cur);
                if !is_missing(cx, c) {
                    add_parens(cx, &syms, c)?;
                    let stmt = if i == j {
                        hess_assign1(cx, s, ni, c)?
                    } else {
                        let nj = {
                            let nv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
                            s.root(cx, nv.get(j).as_ref())
                        };
                        hess_assign2(cx, s, ni, nj, c)?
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

    let pruned = prune(cx, s, cdr(cx, s, exprlist.head));
    cx.set_cdr(exprlist.head, pruned);

    let funarg = if funarg.bind(cx).sexptype() == LGLSXP && read_lgl_vec(cx, funarg)?.first().copied().unwrap_or(0) != 0
    {
        names
    } else {
        funarg
    };

    let result = if funarg.bind(cx).sexptype() == CLOSXP {
        let formals = s.root(cx, node_car(cx, funarg.bind(cx)));
        let rho = s.root(cx, node_tag(cx, funarg.bind(cx)));
        mk_closure(cx, s, formals, exprlist.head, rho)?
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
        mk_closure(cx, s, formals, exprlist.head, global)?
    } else {
        let ev = build_root(cx, s, |cx| cx.alloc_expression(1).map(|v| v.finish().as_ref()))?;
        set_vec_elt(cx, ev, 0, exprlist.head)?;
        ev
    };

    Ok(sexp(cx, result))
}
