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
                // R: coerce.c:2872: ENSURE_NAMEDMAX(h)
                cx.mark_not_mutable(sub);
                items.push((tag_r, sub, lang_cell));
            }
            cur = next_r;
        }
        cx.build(out, |cx| {
            let mut acc = cx.nil();
            for (tag, val, lang) in items.iter().rev() {
                let v = val.bind(cx);
                let t = tag.map_or(cx.nil(), |t| t.bind(cx));
                // R: coerce.c:2877: SET_TAG(h, TAG(el)) preserves arbitrary tags.
                acc = if *lang { cx.lcons_with_tag(v, acc, t)? } else { cx.cons_with_tag(v, acc, t)? };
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
                            let unwrapped = s.root(cx, unwrap_prexpr(cx, v));
                            // R: coerce.c:2822: ENSURE_NAMEDMAX(t)
                            cx.mark_not_mutable(unwrapped);
                            out.set(cx, unwrapped.bind(cx));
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

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::OwnedIsolate;

    #[test]
    fn substitute_env_preserves_non_symbol_tags_and_marks_not_mutable() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"f")?.into()))).unwrap();
            let a = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"a")?.into()))).unwrap();
            let tag_int = s.capture(cx, |cx, o| cx.build_scalar(o, 99i32)).unwrap();
            let fresh_vec =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 2, 3])?.finish().into()))).unwrap();
            assert!(!cx.shared(fresh_vec.bind(cx)));

            let base = s.root(cx, cx.base_env());
            let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(base.bind(cx), false, 0))).unwrap();
            let nil = s.root(cx, cx.nil());
            let prom =
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_promise(fresh_vec.bind(cx), nil.bind(cx)))).unwrap();
            cx.define_var(a, prom, env).unwrap();

            // Build `f(a)` where the argument cell has a non-symbol tag (INTSXP 99L).
            let call = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let arg_cell = cx.cons_with_tag(a.bind(cx), cx.nil(), tag_int.bind(cx))?;
                        cx.lcons(f.bind(cx), arg_cell)
                    })
                })
                .unwrap();

            let res = s.capture(cx, |cx, o| substitute_env(cx, call, Some(env), o)).unwrap();
            let arg = res.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap();
            // Non-symbol tag preserved verbatim.
            assert_eq!(arg.tag().as_ints(), Some(&[99i32][..]));
            // Unwrapped promise expression marked not mutable (ENSURE_NAMEDMAX).
            assert!(cx.shared(arg.car()));
            assert!(cx.shared(fresh_vec.bind(cx)));
        });
    }

    #[test]
    fn substitute_env_matches_gnur_dots_tags_and_pairlists() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"f")?.into()))).unwrap();
            let x = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"x")?.into()))).unwrap();
            let dots = s.root(cx, cx.sym(RSym::Dots).as_ref());
            let one = s.capture(cx, |cx, o| cx.build_scalar(o, 1i32)).unwrap();

            let empty = s.root(cx, cx.empty_env());
            let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(empty.bind(cx), false, 0))).unwrap();
            cx.define_var(x, one, env).unwrap();

            // R: coerce.c:2861: unbound `...` (and `rho == R_NilValue`) produces
            // `LCONS(R_DotsSymbol, R_NilValue)` with TAG == R_NilValue (`SET_TAG`
            // on line 2877 is inside the `else` branch).
            let call_tagged_dots = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let arg_cell = cx.cons_with_tag(dots.bind(cx), cx.nil(), x.bind(cx))?;
                        cx.lcons(f.bind(cx), arg_cell)
                    })
                })
                .unwrap();
            for sub_env in [Some(empty), None] {
                let res = s.capture(cx, |cx, o| substitute_env(cx, call_tagged_dots, sub_env, o)).unwrap();
                let arg = res.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap();
                assert_eq!(arg.as_ref().sexptype(), LANGSXP);
                assert_eq!(arg.car(), cx.sym(RSym::Dots).as_ref());
                assert_eq!(arg.tag().sexptype(), NILSXP);
            }

            // R: coerce.c:2811-2835: `substitute()` switches on PROMSXP, SYMSXP,
            // LANGSXP, and `default: return (lang)`. Plain LISTSXP pairlists are
            // returned unchanged without substituting elements inside them.
            let pl =
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons_with_tag(x.bind(cx), cx.nil(), x.bind(cx)))).unwrap();
            let pl_res = s.capture(cx, |cx, o| substitute_env(cx, pl, Some(env), o)).unwrap();
            assert_eq!(pl_res.bind(cx), pl.bind(cx));
            assert_eq!(pl_res.bind(cx).as_cons().unwrap().car(), x.bind(cx));

            // Unbound bare `...` symbol returns `...` unchanged.
            let dots_res = s.capture(cx, |cx, o| substitute_env(cx, dots, Some(empty), o)).unwrap();
            assert_eq!(dots_res.bind(cx), cx.sym(RSym::Dots).as_ref());
        });
    }
}
