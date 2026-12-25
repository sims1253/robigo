use robigo_rtcore::types::NILSXP;
use robigo_rtcore::{Char, Cx, NeedGc, RError, RResult, Ref, Root, Safepoint, Scope, Sexp, Vector, View};

pub(crate) fn copy_vec<'g, T: robigo_rtcore::Elt<'g> + Copy>(v: Vector<'g, T>) -> Vec<T> {
    if !v.as_ref().is_altrep()
        && let Some(s) = v.as_slice()
    {
        s.to_vec()
    } else {
        (0..v.len()).map(|i| v.get(i)).collect()
    }
}

/// Zero-copy slice borrow for standard `REALSXP` storage (or expanded compact
/// sequence), returning `None` for unexpanded ALTREP or non-`REALSXP`.
#[inline]
pub(crate) fn try_real_slice<'g>(cx: &'g Cx, x: Root<'_>) -> Option<&'g [f64]> {
    match x.bind(cx).view() {
        View::Real(v) => v.dataptr_or_null(),
        _ => None,
    }
}

/// Zero-copy slice borrow for standard `INTSXP` storage (or expanded compact
/// sequence), returning `None` for unexpanded ALTREP or non-`INTSXP`.
#[inline]
pub(crate) fn try_int_slice<'g>(cx: &'g Cx, x: Root<'_>) -> Option<&'g [i32]> {
    match x.bind(cx).view() {
        View::Int(v) => v.dataptr_or_null(),
        _ => None,
    }
}

#[inline]
pub(crate) fn safepoint(cx: &mut Cx) -> RResult<()> {
    cx.safepoint(Safepoint::Export)
}

#[inline]
pub(crate) fn build_sexp<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, NeedGc>,
) -> RResult<Sexp> {
    let r = s.capture(cx, |cx, o| cx.build(o, f))?;
    Ok(r.bind(cx).sexp())
}

#[cold]
pub(crate) fn not_yet(cx: &mut Cx, what: &str) -> RError {
    cx.error(&format!("robigo: '{what}' is not implemented yet"))
}

/// `installAttrib(vec, name, val)` with `R_FixupRHS` when replacing an existing
/// attribute with a different value (R: `attrib.c:installAttrib`).
fn install_attrib_fixup(cx: &mut Cx, x: Root<'_>, name: Root<'_>, val: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let v = s.root(cx, val.bind(cx));
        let fixup = {
            let (xv, n, vv) = (x.bind(cx), name.bind(cx), v.bind(cx));
            vv.maybe_referenced()
                && match cx.get_attrib_cached(xv, n) {
                    Some(cur) => cur.is_some_and(|c| c != vv),
                    None => robigo_rtbuiltins::attrib::attrs(xv)
                        .find(|a| a.tag.as_ref() == n)
                        .is_some_and(|a| a.value != vv),
                }
        };
        if fixup {
            robigo_rtbuiltins::subassign::fixup_rhs(cx, x, v)?;
        }
        cx.install_attrib(x, name, v)
    })
}

/// Safe port of GNU R's `copyMostAttrib` / `copyMostAttribNoTs`.
///
/// The single port of this logic: `robigo-rtapi` delegates here rather than
/// keeping a second copy in sync.
// R: attrib.c:copyMostAttrib, copyMostAttribNoTs
pub fn copy_most_attrib(cx: &mut Cx, s: Scope<'_>, inp: Root<'_>, ans: Root<'_>, skip_tsp: bool) -> RResult<()> {
    if ans.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("attempt to set an attribute on NULL"));
    }
    let mut is_object = inp.bind(cx).is_object();
    let mut is_s4_object = inp.bind(cx).is_s4();
    let mut cur = inp.bind(cx).attrib().filter(|a| a.sexptype() != NILSXP).map(|a| s.root(cx, a));
    while let Some(cell_r) = cur {
        let (tag_r, val_r, next_r) = {
            let c = cell_r.bind(cx).as_cons().expect("robigo: an attribute list cell is a pairlist");
            let t = c.tag();
            let v = c.car();
            let n = c.cdr();
            let t_root = t.as_sym().map(|sym| s.root(cx, sym));
            let v_root = s.root(cx, v);
            let n_root = (n.sexptype() != NILSXP).then(|| s.root(cx, n));
            (t_root, v_root, n_root)
        };
        if let Some(tag_r) = tag_r {
            let name = tag_r.bind(cx).as_sym().expect("robigo: an attribute's tag is a symbol").name_bytes();
            if skip_tsp && name == b"class" {
                let has_ts = {
                    let cl = val_r.bind(cx);
                    cl.as_vector::<Char<'_>>().is_some_and(|sv| (0..sv.len()).any(|i| sv.get(i).bytes() == b"ts"))
                };
                if !has_ts {
                    install_attrib_fixup(cx, ans, tag_r, val_r)?;
                } else if val_r.bind(cx).len().unwrap_or(0) <= 1 {
                    is_object = false;
                    is_s4_object = false;
                } else {
                    let new_cl = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let sv = val_r
                                .bind(cx)
                                .as_vector::<Char<'_>>()
                                .expect("robigo: class containing \"ts\" is a character vector");
                            let l = sv.len();
                            let blank = cx.blank_string();
                            let mut v = cx.alloc_vector::<Char<'_>>(l - 1)?;
                            for i in 0..l - 1 {
                                v.set(i, blank);
                            }
                            let mut j = 0;
                            for i in 0..l {
                                let el = sv.get(i);
                                if el.bytes() != b"ts" {
                                    v.set(j, el);
                                    j += 1;
                                }
                            }
                            Ok(v.finish().into())
                        })
                    })?;
                    install_attrib_fixup(cx, ans, tag_r, new_cl)?;
                }
            } else {
                let skip = matches!(name, b"names" | b"dim" | b"dimnames") || (skip_tsp && name == b"tsp");
                if !skip {
                    install_attrib_fixup(cx, ans, tag_r, val_r)?;
                }
            }
        }
        cur = next_r;
    }
    if skip_tsp {
        cx.set_object_bit(ans, is_object);
    } else if is_object {
        cx.set_object_bit(ans, true);
    }
    cx.set_s4_bit(ans, is_s4_object);
    Ok(())
}
