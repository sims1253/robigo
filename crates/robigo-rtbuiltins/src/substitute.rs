//! coerce.c: pure environment substitution (`substitute`, `substituteList`).
//!
//! Shared by `identical()` on `PROMSXP` (`identical.c:350-360`), `Rf_substitute`,
//! and `robigo-rt`'s `substitute_sexp`.
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, Out, RResult, RSym, Ref, Root, View};

// R: eval.c:R_PromiseExpr + coerce.c:substitute
fn unwrap_prexpr<'g>(cx: &'g Cx, mut r: Ref<'g>) -> Ref<'g> {
    while let View::Promise(pr) = r.view() {
        r = crate::bytecode::expr(cx, pr.code());
    }
    r
}

/// Recursive `substituteList(el, rho)` (`coerce.c:substituteList`), looking up
/// each symbol occurrence on demand so repeated active bindings are invoked each time.
// R: coerce.c:substituteList
fn substitute_list_env(cx: &mut Cx, el: Root<'_>, env: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    cx.check_c_stack()?;
    cx.scope(|cx, s| {
        if el.bind(cx).sexptype() == NILSXP {
            out.set(cx, cx.nil());
            return Ok(());
        }
        let mut items: Vec<(Option<Root<'_>>, Root<'_>, bool)> = Vec::new();
        let mut cur = Some(el);
        while let Some(cell_r) = cur {
            let lang_cell = cell_r.bind(cx).sexptype() == LANGSXP;
            let (car_r, tag_r, next_r) = {
                let Some(c) = cell_r.bind(cx).as_cons() else {
                    break;
                };
                let car = s.root(cx, c.car());
                let tag = (c.tag().sexptype() != NILSXP).then(|| s.root(cx, c.tag()));
                let next = (c.cdr().sexptype() != NILSXP).then(|| s.root(cx, c.cdr()));
                (car, tag, next)
            };
            let is_dots = car_r.bind(cx) == cx.sym(RSym::Dots).as_ref();
            if is_dots {
                // `...` splice
                if let Some(env_r) = env {
                    let v = s.capture(cx, |cx, o| cx.find_var_in_frame3(env_r, car_r, true, o))?;
                    let vt = v.bind(cx).sexptype();
                    if v.bind(cx) == cx.unbound() {
                        // R: coerce.c:2861: unbound `...` becomes `LCONS(R_DotsSymbol, R_NilValue)`.
                        items.push((None, car_r, true));
                    } else if vt == DOTSXP {
                        // R: coerce.c:2866: h = substituteList(h, R_NilValue)
                        let spliced = s.capture(cx, |cx, o| substitute_list_env(cx, v, None, o))?;
                        let mut dcur = Some(spliced);
                        while let Some(dc_r) = dcur {
                            let (dcar, dtag, dlang, dnext) = {
                                let Some(dc) = dc_r.bind(cx).as_cons() else {
                                    break;
                                };
                                (
                                    s.root(cx, dc.car()),
                                    (dc.tag().sexptype() != NILSXP).then(|| s.root(cx, dc.tag())),
                                    dc.as_ref().sexptype() == LANGSXP,
                                    (dc.cdr().sexptype() != NILSXP).then(|| s.root(cx, dc.cdr())),
                                )
                            };
                            items.push((dtag, dcar, dlang));
                            dcur = dnext;
                        }
                    } else if vt == NILSXP || v.bind(cx) == cx.missing_arg() {
                        // empty ... splices nothing
                    } else {
                        return Err(cx.error("'...' used in an incorrect context"));
                    }
                } else {
                    // R: coerce.c:2856-2861: rho == R_NilValue -> LCONS(R_DotsSymbol, R_NilValue).
                    items.push((None, car_r, true));
                }
            } else {
                let sub = s.capture(cx, |cx, o| substitute_env(cx, car_r, env, o))?;
                items.push((tag_r, sub, lang_cell));
            }
            cur = next_r;
        }
        cx.build(out, |cx| {
            let mut acc = cx.nil();
            for (tag, val, lang) in items.iter().rev() {
                let v = val.bind(cx);
                let sym = tag.and_then(|t| t.bind(cx).as_sym());
                acc = match (*lang, sym) {
                    (true, Some(t)) => cx.lcons_tagged(v, acc, t)?,
                    (true, None) => cx.lcons(v, acc)?,
                    (false, Some(t)) => cx.cons_tagged(v, acc, t)?,
                    (false, None) => cx.cons(v, acc)?,
                };
            }
            Ok(acc)
        })
    })
}

/// Pure environment substitution (`coerce.c:substitute(lang, rho)`).
///
/// `env: None` corresponds to `rho == R_NilValue` (extract promise expressions
/// without substituting symbols). When `env` is `Some(global_env)`, promise
/// bindings are still unwrapped and misplaced `...` still errors, while normal
/// bindings are left unsubstituted (matching GNU R `coerce.c:2815-2830`).
// R: coerce.c:substitute
pub fn substitute_env(cx: &mut Cx, lang: Root<'_>, env: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    cx.check_c_stack()?;
    cx.scope(|cx, s| {
        let cur = if lang.bind(cx).sexptype() == PROMSXP {
            let unwrapped = unwrap_prexpr(cx, lang.bind(cx));
            s.root(cx, unwrapped)
        } else {
            lang
        };
        match cur.bind(cx).sexptype() {
            SYMSXP => {
                if let Some(env_r) = env {
                    let o = s.out(cx);
                    let r = o.root();
                    cx.find_var_in_frame3(env_r, cur, true, o)?;
                    let v = r.bind(cx);
                    if v != cx.unbound() {
                        if v.sexptype() == PROMSXP {
                            let unwrapped = unwrap_prexpr(cx, v);
                            out.set(cx, unwrapped);
                            return Ok(());
                        } else if v.sexptype() == DOTSXP {
                            return Err(cx.error("'...' used in an incorrect context"));
                        }
                        if env_r.bind(cx) != cx.global_env() {
                            out.set(cx, v);
                            return Ok(());
                        }
                    }
                }
                out.set(cx, cur.bind(cx));
                Ok(())
            }
            LANGSXP => substitute_list_env(cx, cur, env, out),
            _ => {
                out.set(cx, cur.bind(cx));
                Ok(())
            }
        }
    })
}
