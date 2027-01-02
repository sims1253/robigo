#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_rtcore::types::*;
use robigo_rtcore::{Built, Char, Cx, Diag, Encoding, ExitKind, Lgl, OwnedIsolate, RError, RSym, Ref, View};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn error_of(cx: &mut Cx, e: RError) -> (String, bool) {
    assert_eq!(cx.exit_info(&e).kind, ExitKind::Error);
    let has_call = cx.exit_call(&e) != cx.nil();
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let m = out.root();
        cx.resolve_exit(e, Some(out));
        let msg = String::from_utf8(m.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap();
        (msg, has_call)
    })
}

#[test]
fn build_with_returns_the_successful_attempts_data() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = s.root(cx, cx.alloc_copy(&[1, i32::MAX, 3]).unwrap().finish());
        let out = s.out(cx);
        let res = out.root();
        let overflowed = cx
            .build_with(out, |cx| {
                let xs = x.bind(cx).as_vector::<i32>().unwrap().as_slice().unwrap();
                let mut overflowed = 0;
                let v = cx.alloc_with(xs.len(), |i| {
                    xs[i].checked_add(1).unwrap_or_else(|| {
                        overflowed += 1;
                        i32::MIN
                    })
                })?;
                Ok(Built::done(v.finish()).with(overflowed))
            })
            .unwrap();
        assert_eq!(overflowed, 1);
        assert_eq!(res.bind(cx).as_vector::<i32>().unwrap().as_slice(), Some(&[2, i32::MIN, 4][..]));
    });
}

#[test]
fn build_with_raises_the_diagnostic_after_the_interval() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let call = s.root(cx, cx.lcons(cx.install(b"f").unwrap().into(), cx.nil()).unwrap());
        for (with_call, d) in
            [(false, Diag::error("bad element 2")), (true, Diag::error_call(Some(call), "bad element 2"))]
        {
            let out = s.out(cx);
            let res = out.root();
            let e = cx.build_with(out, |_| Ok(Built::<'_, '_, ()>::fail(d.clone()))).unwrap_err();
            assert_eq!(error_of(cx, e), ("bad element 2".to_string(), with_call));
            assert!(!res.is_written(cx));
        }
        assert_eq!(Diag::error("m").message(), "m");
    });
}

#[test]
fn capture_roots_what_the_callee_writes() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let v = s.capture(cx, |cx, out| cx.build(out, |cx| Ok(cx.alloc_copy(&[7.0])?.finish().into()))).unwrap();
        assert_eq!(v.bind(cx).as_vector::<f64>().unwrap().get(0), 7.0);
        // an explicit NULL is a written result
        let n = s.capture(cx, |cx, out| {
            out.set(cx, cx.nil());
            Ok(())
        });
        assert_eq!(n.unwrap().bind(cx), cx.nil());
        // an error passes through, with nothing captured
        let e = s.capture(cx, |cx, out| {
            let _ = out;
            Err(cx.error("stop"))
        });
        let e = e.unwrap_err();
        assert_eq!(error_of(cx, e).0, "stop");
    });
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn capture_refuses_an_unwritten_result() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let p = catch_unwind(AssertUnwindSafe(|| {
        cx.scope(|cx, s| {
            let _ = s.capture(cx, |_, out| {
                let _ = out;
                Ok(())
            });
        })
    }));
    let p = p.unwrap_err();
    let msg = p.downcast_ref::<&str>().copied().expect("a panic whose payload is a string");
    assert!(msg.contains("without writing its Out"), "{msg}");
}

#[test]
fn replace_from_swaps_a_root_in_one_step() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let current = s.root(cx, cx.alloc_copy(&[1]).unwrap().finish());
        let next = s.root(cx, cx.alloc_copy(&[2]).unwrap().finish());
        let n = next.bind(cx).sexp();
        current.replace_from(cx, next);
        assert_eq!(current.bind(cx).sexp(), n);
        assert!(current.is_written(cx));
        // what the scope roots: both slots name the second vector now
        let mut seen = Vec::new();
        cx.for_each_root(&mut |x| seen.push(x));
        assert_eq!(seen.iter().filter(|&&x| x == n).count(), 2);
    });
}

#[test]
fn std_vector_admits_what_has_a_total_length() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let cx: &Cx = cx;
    assert_eq!(cx.nil().std_vector().map(|v| v.len()), Some(0));
    let v = cx.alloc_copy(&[1.0, 2.0]).unwrap().finish().as_ref();
    assert_eq!(v.std_vector().map(|v| (v.len(), v.sexptype())), Some((2, REALSXP)));
    let l = cx.alloc_vector::<Ref<'_>>(3).unwrap().finish().as_ref();
    assert_eq!(l.std_vector().map(|v| v.len()), Some(3));
    let s = cx.install(b"x").unwrap().as_ref();
    assert_eq!(s.std_vector(), None, "a symbol has no vector length");
    assert_eq!(cx.mk_char(b"x", robigo_rtcore::Encoding::Native).unwrap().as_ref().std_vector(), None, "nor a CHARSXP");
    // a package ALTREP vector, in its real shape (a node with nil fields)
    let alt = cx.cons(cx.nil(), cx.nil()).unwrap();
    // SAFETY: fresh and node-sized: flagged ALTREP, then typed INTSXP, it is
    // a well-formed ALTREP vector whose four node words are R_NilValue.
    unsafe {
        alt.sexp().set_flag(robigo_heap::flags::ALTREP, true);
        alt.sexp().set_typ(INTSXP);
    }
    assert_eq!(alt.std_vector(), None, "its length needs &mut Cx");
}

#[test]
fn r_visible_is_the_isolates() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    assert!(cx.visible());
    cx.set_visible(false);
    assert!(!cx.visible());
}

#[test]
fn replace_with_walks_in_place() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        // a chain of 100 environments below the global one
        let e = s.root(cx, cx.global_env());
        for _ in 0..100 {
            e.replace_with(cx, |cx| cx.new_env(e.bind(cx), false, 0)).unwrap();
        }
        let before = cx.stack_depth();
        let mut depth = 0;
        while e.bind(cx) != cx.global_env() {
            e.replace_with(cx, |cx| match e.bind(cx).view() {
                View::Env(r) => Ok(r.enclos()),
                _ => unreachable!(),
            })
            .unwrap();
            depth += 1;
        }
        assert_eq!(depth, 100);
        assert_eq!(cx.stack_depth(), before);
    });
}

#[test]
fn as_scalar_reads_one_element() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let d = s.root(cx, cx.alloc_copy(&[2.5]).unwrap().finish());
        let i = s.root(cx, cx.alloc_copy(&[7]).unwrap().finish());
        let two = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
        let st = s.root(cx, cx.mk_string(b"ab", Encoding::Native).unwrap());
        assert_eq!(d.bind(cx).as_scalar::<f64>(), Some(2.5));
        assert_eq!(i.bind(cx).as_scalar::<i32>(), Some(7));
        assert_eq!(d.bind(cx).as_scalar::<i32>(), None);
        assert_eq!(two.bind(cx).as_scalar::<f64>(), None);
        assert_eq!(st.bind(cx).as_scalar::<Char<'_>>().map(|c| c.bytes().to_vec()), Some(b"ab".to_vec()));
        assert_eq!(st.bind(cx).as_scalar::<Lgl>(), None);
    });
}

#[test]
fn scalar_results_and_calls() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let r = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(1))).unwrap();
        assert_eq!(r.bind(cx).sexptype(), LGLSXP);
        assert_eq!(r.bind(cx).as_scalar::<Lgl>(), Some(Lgl(1)));
        let c = s
            .capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let f = cx.sym(RSym::AsCharacter).into();
                    let a = cx.mk_string(b"x", Encoding::Native)?;
                    let inner = cx.lang1(f)?;
                    cx.lang3(f, a, inner)
                })
            })
            .unwrap();
        let c = c.bind(cx);
        assert_eq!(c.sexptype(), LANGSXP);
        let cell = c.as_cons().unwrap();
        assert_eq!(cell.car().as_sym().unwrap().name_bytes(), b"as.character");
        let a1 = cell.cdr().as_cons().unwrap();
        assert_eq!(cell.cdr().sexptype(), LISTSXP);
        assert_eq!(a1.car().as_scalar::<Char<'_>>().unwrap().bytes(), b"x");
        let a2 = a1.cdr().as_cons().unwrap();
        assert_eq!(a2.car().sexptype(), LANGSXP);
        assert_eq!(a2.car().as_cons().unwrap().cdr(), cx.nil());
        assert_eq!(a2.cdr(), cx.nil());
    });
}

#[test]
fn pre_installed_symbols_are_the_installed_ones() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    for (s, name) in [
        (RSym::Names, &b"names"[..]),
        (RSym::Dim, b"dim"),
        (RSym::DimNames, b"dimnames"),
        (RSym::Class, b"class"),
        (RSym::Tsp, b"tsp"),
        (RSym::Levels, b"levels"),
        (RSym::RowNames, b"row.names"),
        (RSym::Comment, b"comment"),
        (RSym::Srcref, b"srcref"),
        (RSym::Dots, b"..."),
        (RSym::AsCharacter, b"as.character"),
    ] {
        assert_eq!(cx.sym(s).name_bytes(), name);
        assert_eq!(s.name(), name);
        assert!(cx.sym(s) == cx.install(name).unwrap(), "{s:?}");
    }
}

#[test]
fn an_embedded_nul_is_gnu_rs_error() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let e = cx.build(out, |cx| cx.mk_string(b"a\0b", Encoding::Native)).unwrap_err();
        let (msg, _) = error_of(cx, e);
        assert_eq!(msg, "embedded nul in string: 'a\\0b'");
        // a later string without one is made
        let r = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"ab", Encoding::Native))).unwrap();
        assert_eq!(r.bind(cx).as_scalar::<Char<'_>>().unwrap().bytes(), b"ab");
    });
}

#[test]
fn scalar_logical_uses_shared_singletons_and_build_scalar_stays_fresh() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        for (input, expected) in [(0, 0), (1, 1), (42, 1), (-7, 1), (robigo_heap::NA_LOGICAL, robigo_heap::NA_LOGICAL)]
        {
            let r = s.capture(cx, |cx, o| cx.scalar_logical(o, input)).unwrap();
            assert_eq!(r.bind(cx), cx.logical_value(expected));
            assert_eq!(r.bind(cx).refcnt(), u16::MAX);
            assert!(r.bind(cx).maybe_shared());

            // `build_scalar(..., Lgl(_))` matches GNU R's `allocVector(LGLSXP, 1)` (fresh).
            let fresh = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(input))).unwrap();
            assert_ne!(fresh.bind(cx), cx.logical_value(expected));
            assert_eq!(fresh.bind(cx).refcnt(), 0);
            assert!(!fresh.bind(cx).maybe_shared());
            assert_eq!(fresh.bind(cx).as_scalar::<Lgl>(), Some(Lgl(input)));
        }
        // Integer and real scalars stay freshly allocated (unshared).
        let i = s.capture(cx, |cx, o| cx.build_scalar(o, 1i32)).unwrap();
        let d = s.capture(cx, |cx, o| cx.build_scalar(o, 1.0f64)).unwrap();
        assert_eq!(i.bind(cx).refcnt(), 0);
        assert_eq!(d.bind(cx).refcnt(), 0);

        // `Slot::logical` vs `Slot::logical_fresh` preserve the low 32-bit value.
        for v in [0, 1, robigo_heap::NA_LOGICAL] {
            let sh = robigo_rtcore::Slot::logical(v);
            let fr = robigo_rtcore::Slot::logical_fresh(v);
            assert!(!sh.is_fresh_logical());
            assert!(fr.is_fresh_logical());
            assert_eq!(sh.as_int(), Some(v));
            assert_eq!(fr.as_int(), Some(v));
        }

        // Copy-on-modify via `unique_mut` duplicates instead of mutating R_TrueValue.
        let t = s.capture(cx, |cx, o| cx.scalar_logical(o, 1)).unwrap();
        {
            let mut u = cx.unique_mut::<Lgl>(t).unwrap();
            u.as_mut_slice()[0] = Lgl::FALSE;
        }
        assert_ne!(t.bind(cx), cx.logical_value(1));
        assert_eq!(t.bind(cx).as_scalar::<Lgl>(), Some(Lgl::FALSE));
        assert_eq!(cx.logical_value(1).as_scalar::<Lgl>(), Some(Lgl::TRUE));

        // Shared singletons survive GC (including moving GC under ROBIGO_GC_MOVE=1).
        let held = s.capture(cx, |cx, o| cx.scalar_logical(o, robigo_heap::NA_LOGICAL)).unwrap();
        let before = cx.gc_stats().collections;
        cx.gc_torture(1, 0);
        let _ = cx.alloc_vector::<f64>(1);
        cx.safepoint(robigo_rtcore::Safepoint::Return).unwrap();
        cx.gc_torture(0, 0);
        assert!(cx.gc_stats().collections > before);
        assert_eq!(held.bind(cx), cx.logical_value(robigo_heap::NA_LOGICAL));
        assert_eq!(held.bind(cx).as_scalar::<Lgl>(), Some(Lgl::NA));
    });
}
