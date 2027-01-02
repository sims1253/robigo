//! R1b: where collections happen (safepoints, `poll_alloc`,
//! `alloc_rooted`) and writes into existing objects (`shallow_duplicate`,
//! `unique_mut`, `unique_list`, `edit_pair`), with GNU R's reference counts
//! (docs/g3.md §2.4, §3 items 2 to 4, §4). The tests that collect are not
//! run under Miri: the collector calls the heap's C shim.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[cfg(not(miri))]
use robigo_rtcore::Safepoint;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, ExitKind, OwnedIsolate, Ref, Slot};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn panic_message<R>(f: impl FnOnce() -> R) -> String {
    let Err(p) = catch_unwind(AssertUnwindSafe(f)) else { panic!("expected a panic") };
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .expect("a panic whose payload is not a string")
}

fn error_message(cx: &mut Cx, e: robigo_rtcore::RError) -> String {
    assert_eq!(cx.exit_info(&e).kind, ExitKind::Error);
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let m = out.root();
        cx.resolve_exit(e, Some(out));
        String::from_utf8(m.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap()
    })
}

#[cfg(not(miri))]
fn make_due(cx: &mut Cx) {
    let mut n = 0;
    while !cx.gc_due() {
        let _ = cx.alloc_vector::<f64>(1 << 12).unwrap(); // 32 KiB
        n += 1;
        assert!(n < 100_000, "no collection came due");
    }
}

#[cfg(not(miri))]
fn by_kind(cx: &Cx, k: Safepoint) -> u64 {
    cx.gc_stats().collections_by_kind[k as usize]
}

#[cfg(not(miri))]
#[test]
fn a_safepoint_serves_a_due_collection() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let keep = s.root(cx, cx.alloc_with(100, |i| i as f64).unwrap().finish());
        make_due(cx);
        let before = by_kind(cx, Safepoint::Return);
        cx.safepoint(Safepoint::Return).unwrap();
        assert!(!cx.gc_due());
        assert_eq!(by_kind(cx, Safepoint::Return), before + 1);
        assert_eq!(keep.bind(cx).as_vector::<f64>().unwrap().get(99), 99.0);
        let n = cx.gc_stats().collections;
        cx.safepoint(Safepoint::Loop).unwrap();
        assert_eq!(cx.gc_stats().collections, n, "nothing was due");
    });
}

#[cfg(not(miri))]
#[test]
fn poll_alloc_keeps_a_loops_garbage_within_the_bound() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    for _ in 0..4000 {
        let _ = cx.alloc_vector::<f64>(1 << 12).unwrap(); // 32 KiB a chunk, 125 MiB in all
        cx.poll_alloc(1 << 15).unwrap();
    }
    let st = cx.gc_stats();
    assert!(st.collections_by_kind[Safepoint::PollAlloc as usize] >= 1);
    assert_eq!(st.overshoot_over_bound, 0, "max overshoot {} bytes", st.max_overshoot);
}

#[cfg(not(miri))]
#[test]
fn alloc_rooted_collects_before_a_large_request() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        make_due(cx);
        let (rooted, large) = (by_kind(cx, Safepoint::Rooted), cx.gc_stats().large_while_due);
        let out = s.out(cx);
        let res = out.root();
        let mut v = cx.alloc_rooted::<f64>(1 << 18).unwrap(); // 2 MiB
        let fill_cx = v.cx();
        v.as_mut_slice()[7] = 7.0;
        out.set(fill_cx, v.finish());
        assert_eq!(by_kind(cx, Safepoint::Rooted), rooted + 1);
        assert_eq!(cx.gc_stats().large_while_due, large);
        let r = res.bind(cx).as_vector::<f64>().unwrap();
        assert_eq!((r.len(), r.get(7), r.get(8)), (1 << 18, 7.0, 0.0));
    });
}

#[cfg(not(miri))]
#[test]
fn coerce_compact_to_real_preserves_expansion_ignores_data2_and_collects_before_large_request() {
    use robigo_rtcore::altrep::own::OwnClass;

    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let seq = s.capture(cx, |cx, o| cx.compact_intrange(1, 1 << 18, o)).unwrap();
        cx.materialize(seq).unwrap();
        // Mutate expanded data2 to confirm compact_intseq_Coerce ignores it,
        // matching GNU R 4.6.2 (COMPACT_INTSEQ_MUTABLE undefined).
        // SAFETY: `seq` is a materialized length-(1<<18) `CompactIntseq`.
        unsafe {
            let d2 = robigo_rtcore::altrep::own::expanded(seq.bind(cx).sexp()).unwrap();
            *(d2.std_data() as *mut i32).add(5) = robigo_heap::NA_INTEGER;
        }

        // 1. `coerce_compact_to_real_lazy` returns an unexpanded CompactRealseq
        // ignoring mutated data2 and without allocating a large expansion.
        make_due(cx);
        let large = cx.gc_stats().large_while_due;
        let lazy = s.capture(cx, |cx, o| cx.coerce_compact_to_real_lazy(seq, o)).unwrap();
        assert_eq!(cx.gc_stats().large_while_due, large, "lazy compact_intseq_Coerce must not allocate large data2");
        let lr = lazy.bind(cx);
        assert_eq!(lr.own_class(), Some(OwnClass::CompactRealseq));
        assert!(!lr.own_is_expanded(), "lazy coerced CompactRealseq must stay unexpanded (data2 == NULL)");
        let lv = lr.as_vector::<f64>().unwrap();
        assert_eq!(lv.dataptr_or_null(), None);
        assert_eq!(lv.len(), 1 << 18);
        assert_eq!(lv.get(0), 1.0);
        assert_eq!(lv.get(5), 6.0);
        assert_eq!(lv.get((1 << 18) - 1), (1 << 18) as f64);

        // 2. `coerce_compact_to_real` on an expanded CompactIntseq returns an
        // expanded CompactRealseq (so `as_slice::<f64>()` succeeds), computes
        // values from `(n, first, inc)` ignoring mutated data2, and collects
        // via `alloc_rooted` before the large request (0 `large_while_due`
        // overshoot).
        make_due(cx);
        let (rooted, large) = (by_kind(cx, Safepoint::Rooted), cx.gc_stats().large_while_due);
        let expanded = s.capture(cx, |cx, o| cx.coerce_compact_to_real(seq, o)).unwrap();
        assert_eq!(by_kind(cx, Safepoint::Rooted), rooted + 1);
        assert_eq!(cx.gc_stats().large_while_due, large, "large expanded coerce_compact_to_real must not overshoot");
        let er = expanded.bind(cx);
        assert_eq!(er.own_class(), Some(OwnClass::CompactRealseq));
        assert!(er.own_is_expanded(), "coercing an expanded CompactIntseq must stay expanded");
        let ev = er.as_vector::<f64>().unwrap();
        let esl = ev.as_slice().unwrap();
        assert_eq!(esl.len(), 1 << 18);
        assert_eq!(esl[0], 1.0);
        assert_eq!(esl[5], 6.0);
        assert_eq!(esl[(1 << 18) - 1], (1 << 18) as f64);

        // 3. `coerce_compact_to_real` on an unexpanded CompactIntseq returns an
        // unexpanded CompactRealseq in O(1).
        let unexp_seq = s.capture(cx, |cx, o| cx.compact_intrange(1, 1 << 18, o)).unwrap();
        assert!(!unexp_seq.bind(cx).own_is_expanded());
        make_due(cx);
        let large = cx.gc_stats().large_while_due;
        let unexp_coerced = s.capture(cx, |cx, o| cx.coerce_compact_to_real(unexp_seq, o)).unwrap();
        assert_eq!(cx.gc_stats().large_while_due, large, "unexpanded coerce_compact_to_real must allocate O(1)");
        let ur = unexp_coerced.bind(cx);
        assert_eq!(ur.own_class(), Some(OwnClass::CompactRealseq));
        assert!(!ur.own_is_expanded(), "coercing an unexpanded CompactIntseq must stay unexpanded");
        let uv = ur.as_vector::<f64>().unwrap();
        assert_eq!(uv.dataptr_or_null(), None);
        assert_eq!(uv.len(), 1 << 18);
        assert_eq!(uv.get(0), 1.0);
        assert_eq!(uv.get(5), 6.0);
        assert_eq!(uv.get((1 << 18) - 1), (1 << 18) as f64);

        // 4. Also verify `&Cx` `coerce_compact` keeps unexpanded inputs
        // unexpanded and expanded inputs expanded (ignoring mutated data2).
        let via_cx_unexp = s
            .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.coerce_compact(unexp_seq.bind(cx), REALSXP)?.unwrap())))
            .unwrap();
        let cu = via_cx_unexp.bind(cx);
        assert_eq!(cu.own_class(), Some(OwnClass::CompactRealseq));
        assert!(!cu.own_is_expanded());
        assert_eq!(cu.as_vector::<f64>().unwrap().dataptr_or_null(), None);
        assert_eq!(cu.as_vector::<f64>().unwrap().get(5), 6.0);

        let small = s.capture(cx, |cx, o| cx.compact_intrange(1, 16, o)).unwrap();
        cx.materialize(small).unwrap();
        // SAFETY: `small` is a materialized length-16 `CompactIntseq`.
        unsafe {
            let d2 = robigo_rtcore::altrep::own::expanded(small.bind(cx).sexp()).unwrap();
            *(d2.std_data() as *mut i32).add(5) = robigo_heap::NA_INTEGER;
        }
        let via_cx_exp =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.coerce_compact(small.bind(cx), REALSXP)?.unwrap()))).unwrap();
        let ce = via_cx_exp.bind(cx);
        assert_eq!(ce.own_class(), Some(OwnClass::CompactRealseq));
        assert!(ce.own_is_expanded());
        let cesl = ce.as_vector::<f64>().unwrap().as_slice().unwrap();
        assert_eq!(cesl.len(), 16);
        assert_eq!(cesl[5], 6.0);
    });
}

/// The same request under `&Cx` while due is counted. Under
/// `ROBIGO_GC_STATS=check` (the gctorture pass of `scripts/rt-ci.py`) it
/// panics where it is made instead, which is that check's point, so this
/// test skips there and says so in the log: the release pass counts it.
#[cfg(not(miri))]
#[test]
fn a_large_cx_request_while_due_is_counted() {
    if std::env::var("ROBIGO_GC_STATS").as_deref() == Ok("check") {
        // to the stream itself: libtest captures `eprintln!` of a passing test
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "a_large_cx_request_while_due_is_counted: skipped, under ROBIGO_GC_STATS=check a large &Cx request while due panics"
        );
        return;
    }
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    make_due(cx);
    let before = cx.gc_stats().large_while_due;
    let _ = cx.alloc_vector::<f64>(1 << 18).unwrap();
    assert_eq!(cx.gc_stats().large_while_due, before + 1);
}

#[test]
fn alloc_rooted_refuses_with_gnu_rs_message() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let e = cx.alloc_rooted::<f64>(usize::MAX / 4).map(|_| ()).unwrap_err();
    let m = error_message(cx, e);
    assert!(m.starts_with("cannot allocate vector of size ") && m.ends_with(" Gb"), "{m}");
}

#[cfg(not(miri))]
#[test]
fn a_build_refused_a_page_again_is_memory_exhausted() {
    // (the mover's policy: unset, "" and "0" are off)
    if std::env::var("ROBIGO_GC_MOVE").is_ok_and(|v| !v.is_empty() && v != "0") {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "a_build_refused_a_page_again_is_memory_exhausted: skipped under ROBIGO_GC_MOVE"
        );
        return;
    }
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.set_refuse_chunks(true);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cx.scope(|cx, s| {
            for _ in 0..20_000 {
                let o = s.out(cx);
                if let Err(e) = cx.build(o, |cx| Ok(cx.alloc_vector::<f64>(1000)?.finish().into())) {
                    return e;
                }
            }
            panic!("no page was needed");
        })
    }));
    // the knob off on every path, a panic's too: the isolate's teardown
    // must not run with its pages refused
    cx.set_refuse_chunks(false);
    let e = r.unwrap_or_else(|p| std::panic::resume_unwind(p));
    assert_eq!(error_message(cx, e), "memory exhausted");
}

// ---- duplicates and in-place writes (no collection: Miri runs these) ----

fn named_list<'g>(cx: &'g Cx, a: Ref<'g>) -> Ref<'g> {
    let mut l = cx.alloc_vector::<Ref<'_>>(2).unwrap();
    l.set(0, a);
    l.set(1, a);
    let l = l.finish().as_ref();
    let mut n = cx.alloc_vector::<Char<'_>>(2).unwrap();
    n.set(0, cx.mk_char(b"x", Encoding::Native).unwrap());
    n.set(1, cx.mk_char(b"y", Encoding::Native).unwrap());
    let cell = cx.cons(n.finish().into(), cx.nil()).unwrap();
    // SAFETY: `cell` and `l` are fresh objects of this heap, unpublished;
    // the stores keep the counts.
    unsafe {
        cell.sexp().set_tag(cx.install(b"names").unwrap().as_ref().sexp());
        l.sexp().set_attrib(cell.sexp());
        l.sexp().set_object(true);
        l.sexp().set_truelen(5);
    }
    l
}

#[test]
fn a_shallow_duplicate_copies_the_spine_and_counts_the_elements() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let a = cx.alloc_copy(&[1.0]).unwrap().finish().as_ref();
        let x = s.root(cx, named_list(cx, a));
        let a = s.root(cx, a);
        assert_eq!(a.bind(cx).refcnt(), 2);
        let out = s.out(cx);
        let d = out.root();
        cx.shallow_duplicate(x, out).unwrap();
        let (xr, dr) = (x.bind(cx), d.bind(cx));
        assert_ne!(xr, dr);
        let (xl, dl) = (xr.as_vector::<Ref<'_>>().unwrap(), dr.as_vector::<Ref<'_>>().unwrap());
        assert_eq!(dl.as_slice(), xl.as_slice(), "the same elements");
        assert_eq!(a.bind(cx).refcnt(), 4, "each gained a reference");
        assert!(dr.is_object());
        // SAFETY: a live vector.
        assert_eq!(unsafe { dr.sexp().truelen() }, 5);
        let (xa, da) = (xr.attrib().unwrap().as_cons().unwrap(), dr.attrib().unwrap().as_cons().unwrap());
        assert_ne!(xa, da, "a new attribute cell");
        assert_eq!((da.car(), da.tag(), da.cdr()), (xa.car(), xa.tag(), cx.nil()));
    });
}

#[test]
fn a_shallow_duplicate_of_a_call_keeps_cars_tags_and_type() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let arg = cx.alloc_copy(&[2]).unwrap().finish().as_ref();
        let tail = cx.cons(arg, cx.nil()).unwrap();
        // SAFETY: a fresh cell.
        unsafe { tail.sexp().set_tag(cx.install(b"n").unwrap().as_ref().sexp()) };
        let call = s.root(cx, cx.lcons(cx.install(b"f").unwrap().into(), tail).unwrap());
        let out = s.out(cx);
        let d = out.root();
        cx.shallow_duplicate(call, out).unwrap();
        let (c, dc) = (call.bind(cx).as_cons().unwrap(), d.bind(cx).as_cons().unwrap());
        assert_ne!(c, dc);
        assert_eq!(d.bind(cx).sexptype(), LANGSXP);
        assert_eq!(dc.car(), c.car());
        let (t, dt) = (c.cdr().as_cons().unwrap(), dc.cdr().as_cons().unwrap());
        assert_ne!(t, dt);
        assert_eq!(dt.as_ref().sexptype(), LISTSXP);
        assert_eq!((dt.car(), dt.tag(), dt.cdr()), (t.car(), t.tag(), cx.nil()));
        // the types GNU R does not copy come back as they are
        let sym = s.root(cx, cx.install(b"f").unwrap());
        let out = s.out(cx);
        let same = out.root();
        cx.shallow_duplicate(sym, out).unwrap();
        assert_eq!(same.bind(cx), sym.bind(cx));
    });
}

#[cfg(not(miri))]
#[test]
fn a_raw_sexp_kept_across_a_collection_reads_poison_under_gc_move() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    // (the mover alone: the freeze's check, which rt-ci's check step turns
    // on, is refused under it)
    cx.set_freeze_enabled(false);
    // SAFETY: a new isolate: C holds only its constants (its C globals),
    // which are immortal and never move.
    unsafe { cx.set_gc_move(true) };
    cx.scope(|cx, s| {
        let x = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
        let raw = x.bind(cx).sexp();
        cx.collect();
        assert_ne!(x.bind(cx).sexp(), raw, "the object moved");
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().as_slice(), Some(&[1.0, 2.0][..]));
        // SAFETY: reads the header of the stale copy's slot, which the heap
        // keeps mapped; this is the use the check exists to expose
        let t = unsafe { raw.typ() };
        assert_eq!(t, robigo_heap::POISON_TYPE, "the stale raw Sexp reads poison");
    });
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn unique_mut_writes_in_place_unless_shared() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        // unshared: the same object, written in place
        let x = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
        let addr = x.bind(cx).sexp();
        cx.unique_mut::<f64>(x).unwrap().as_mut_slice()[0] = 10.0;
        assert_eq!(x.bind(cx).sexp(), addr);
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().as_slice(), Some(&[10.0, 2.0][..]));
        let mut l = cx.alloc_vector::<Ref<'_>>(2).unwrap();
        l.set(0, x.bind(cx));
        l.set(1, x.bind(cx));
        let l = s.root(cx, l.finish());
        assert!(x.bind(cx).maybe_shared());
        // (identity through the list's slots, not an address kept across
        // `unique_mut`, which may collect: ROBIGO_GC_MOVE=1 moves objects)
        cx.unique_mut::<f64>(x).unwrap().as_mut_slice()[1] = 20.0;
        let lv = l.bind(cx).as_vector::<Ref<'_>>().unwrap();
        assert_ne!(x.bind(cx).sexp(), lv.get(0).sexp());
        assert_eq!(lv.get(0).sexp(), lv.get(1).sexp(), "the list's object is unchanged");
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().as_slice(), Some(&[10.0, 20.0][..]));
        let old = lv.get(0);
        assert_eq!(old.as_vector::<f64>().unwrap().as_slice(), Some(&[10.0, 2.0][..]));
        assert_eq!(x.bind(cx).refcnt(), 0, "the duplicate is referenced by no one");
        // the wrong handle for the type
        assert!(panic_message(|| cx.unique_mut::<i32>(x).map(|_| ())).contains("the wrong handle"));
    });
}

#[test]
fn unique_mut_of_a_traced_shared_vector_duplicates_and_keeps_rtrace() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = s.root(cx, cx.alloc_copy(&[1]).unwrap().finish());
        let orig = x.bind(cx).sexp();
        let mut l = cx.alloc_vector::<Ref<'_>>(2).unwrap();
        l.set(0, x.bind(cx));
        l.set(1, x.bind(cx));
        s.root(cx, l.finish());
        cx.set_rtrace(x.bind(cx), true);
        {
            let mut u = cx.unique_mut::<i32>(x).unwrap();
            u.as_mut_slice()[0] = 42;
        }
        assert_ne!(x.bind(cx).sexp(), orig);
        assert!(x.bind(cx).rtrace());
    });
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn unique_list_stores_with_gnu_rs_counts() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let a = s.root(cx, cx.alloc_copy(&[1]).unwrap().finish());
        let b = s.root(cx, cx.alloc_copy(&[2]).unwrap().finish());
        let mut l = cx.alloc_vector::<Ref<'_>>(1).unwrap();
        l.set(0, a.bind(cx));
        let l = s.root(cx, l.finish());
        let b_obj = b.bind(cx).sexp();
        {
            let mut u = cx.unique_list(l).unwrap();
            u.set(0, b);
            assert_eq!(u.get(0).sexp(), b_obj);
        }
        assert_eq!((a.bind(cx).refcnt(), b.bind(cx).refcnt()), (0, 1));
        // a character vector takes CHARSXPs only
        let sv = s.root(cx, cx.alloc_vector::<Char<'_>>(1).unwrap().finish());
        let c = s.root(cx, cx.mk_char(b"z", Encoding::Native).unwrap());
        cx.unique_list(sv).unwrap().set(0, c);
        assert_eq!(sv.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes(), b"z");
        assert!(panic_message(|| cx.unique_list(sv).unwrap().set(0, a)).contains("must be a CHARSXP"));
    });
}

#[test]
fn edit_pair_reads_a_snapshot_when_x_is_y() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        // distinct vectors: x += y
        let x = s.root(cx, cx.alloc_copy(&[1.0, 2.0, 3.0]).unwrap().finish());
        let y = s.root(cx, cx.alloc_copy(&[10.0, 20.0, 30.0]).unwrap().finish());
        cx.edit_pair::<f64, f64, _>(x, y, |xs, ys| xs.iter_mut().zip(ys).for_each(|(a, b)| *a += b)).unwrap();
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().as_slice(), Some(&[11.0, 22.0, 33.0][..]));
        // the same vector: reversed into itself, which needs the snapshot
        let n = cx.edit_pair::<f64, f64, _>(x, x, |xs, ys| {
            let n = ys.len();
            for i in 0..n {
                xs[i] = ys[n - 1 - i];
            }
            n
        });
        assert_eq!(n.unwrap(), 3);
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().as_slice(), Some(&[33.0, 22.0, 11.0][..]));
        // a shared x is duplicated first, and y (the old x) is untouched
        let mut l = cx.alloc_vector::<Ref<'_>>(2).unwrap();
        l.set(0, x.bind(cx));
        l.set(1, x.bind(cx));
        s.root(cx, l.finish());
        let old = s.root(cx, x.bind(cx));
        cx.edit_pair::<f64, f64, _>(x, old, |xs, ys| xs[0] = ys[0] * 2.0).unwrap();
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().get(0), 66.0);
        assert_eq!(old.bind(cx).as_vector::<f64>().unwrap().get(0), 33.0);
        // other element types
        let i = s.root(cx, cx.alloc_copy(&[1, 2]).unwrap().finish());
        cx.edit_pair::<f64, i32, _>(x, i, |xs, ys| xs[2] = ys[1] as f64).unwrap();
        assert_eq!(x.bind(cx).as_vector::<f64>().unwrap().get(2), 2.0);
    });
}

#[test]
fn roots_and_stack_slots_count_nothing() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = cx.alloc_copy(&[1]).unwrap().finish();
        let r = s.root(cx, x);
        let o = s.out(cx);
        o.set(cx, r.bind(cx));
        let _ = s.args(cx, &[r.bind(cx), r.bind(cx)], None);
        let _g = cx.global(r.bind(cx));
        assert_eq!(r.bind(cx).refcnt(), 0);
    });
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn stack_slots_read_in_place() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = cx.alloc_copy(&[1]).unwrap().finish();
        let r = s.root(cx, x);
        let f = s.frame(cx, 2);
        // SAFETY: the first of two fresh empty slots of this scope; a mark
        // is no object.
        unsafe { f.write(Slot::mark(7)) };
        let d = cx.stack_depth();
        // SAFETY: nothing writes the slots while the slice lives.
        let st = unsafe { cx.stack_slots(0, d) };
        assert_eq!(st.len(), d);
        assert_eq!(st[d - 2].as_mark(), Some(7));
        assert_eq!(st[d - 1].as_mark(), None);
        let objs: Vec<_> = st.iter().filter_map(|s| s.as_object()).collect();
        assert!(objs.contains(&r.bind(cx).sexp()));
        // SAFETY: live objects of this heap; each increment is undone.
        unsafe {
            objs.iter().for_each(|o| o.incref());
            assert_eq!(r.bind(cx).refcnt(), 1);
            objs.iter().for_each(|o| o.decref());
        }
        assert_eq!(r.bind(cx).refcnt(), 0);
        // SAFETY: as above (an empty range).
        assert!(unsafe { cx.stack_slots(d, d) }.is_empty());
        // SAFETY: (panics before reading) a range past the depth.
        let past = catch_unwind(AssertUnwindSafe(|| unsafe { cx.stack_slots(0, d + 1) }.len()));
        assert!(past.is_err());
    });
}

#[test]
fn a_duplicate_keeps_object_and_s4_without_attributes() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = s.root(cx, cx.alloc_copy(&[1, 2]).unwrap().finish());
        // SAFETY: a live vector of this heap; OBJECT and S4 change no body.
        unsafe {
            let o = x.bind(cx).sexp();
            o.set_object(true);
            o.set_gp(o.gp() | (1 << 4));
        }
        let out = s.out(cx);
        let d = out.root();
        cx.shallow_duplicate(x, out).unwrap();
        assert_ne!(d.bind(cx), x.bind(cx));
        assert_eq!(d.bind(cx).attrib(), Some(cx.nil()));
        assert!(d.bind(cx).is_object() && d.bind(cx).is_s4());
    });
}

fn long_pairlist(cx: &mut Cx, n: usize, marked: usize) -> robigo_rtcore::Global {
    let cx = &*cx;
    let nil = cx.nil();
    let mut l = nil;
    for i in (0..n).rev() {
        let v = cx.alloc_copy(&[i as i32]).unwrap().finish();
        l = cx.cons(v.into(), l).unwrap();
        if i == marked {
            let attr = cx.cons(cx.install(b"label").unwrap().into(), nil).unwrap();
            // SAFETY: fresh cells of this heap, unpublished.
            unsafe {
                attr.sexp().set_tag(cx.install(b"note").unwrap().as_ref().sexp());
                l.sexp().set_tag(cx.install(b"t").unwrap().as_ref().sexp());
                l.sexp().set_attrib(attr.sexp());
            }
        }
    }
    cx.global(l)
}

#[test]
fn a_long_pairlist_is_copied_in_chunks() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let g = long_pairlist(cx, 2500, 1500);
    cx.scope(|cx, s| {
        let x = s.root(cx, g.bind(cx));
        let out = s.out(cx);
        let d = out.root();
        cx.shallow_duplicate(x, out).unwrap();
        let (mut a, mut b) = (x.bind(cx), d.bind(cx));
        let mut n = 0;
        while let (Some(ca), Some(cb)) = (a.as_cons(), b.as_cons()) {
            assert_ne!(ca, cb, "cell {n} is new");
            assert_eq!((ca.car(), ca.tag()), (cb.car(), cb.tag()), "cell {n}");
            let (aa, ab) = (ca.as_ref().attrib().unwrap(), cb.as_ref().attrib().unwrap());
            if n == 1500 {
                let (aa, ab) = (aa.as_cons().unwrap(), ab.as_cons().unwrap());
                assert_ne!(aa, ab, "the attribute cell is copied");
                assert_eq!((aa.car(), aa.tag()), (ab.car(), ab.tag()));
            } else {
                assert_eq!(ab, cx.nil());
            }
            a = ca.cdr();
            b = cb.cdr();
            n += 1;
        }
        assert_eq!((n, b), (2500, cx.nil()));
    });
    cx.release_global(g);
}

#[cfg(not(miri))]
#[test]
fn a_long_pairlist_copy_serves_a_due_collection() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let g = long_pairlist(cx, 3000, 10);
    cx.scope(|cx, s| {
        let x = s.root(cx, g.bind(cx));
        make_due(cx);
        let before = by_kind(cx, Safepoint::PollAlloc);
        let out = s.out(cx);
        let d = out.root();
        cx.shallow_duplicate(x, out).unwrap();
        assert!(by_kind(cx, Safepoint::PollAlloc) > before);
        assert_eq!(d.bind(cx).len(), Some(3000));
    });
    cx.release_global(g);
}

/// Under Miri a collection panics with its reason (the collector calls the
/// heap's C shim) rather than failing inside it: the tests that collect are
/// `cfg(not(miri))`, and this one checks that the rule is enforced.
#[cfg(miri)]
#[test]
#[should_panic(expected = "a collection under Miri")]
fn under_miri_a_collection_panics_with_its_reason() {
    let mut iso = OwnedIsolate::new();
    let _ = iso.cx().need_gc(robigo_rtcore::NeedGc::new(REALSXP, 1));
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn a_panicking_old_state_leaves_the_new_one_installed() {
    struct Bomb(u64);
    robigo_rtcore::impl_rebuilt_ext!(Bomb);
    struct Num(u64);
    robigo_rtcore::impl_rebuilt_ext!(Num);
    struct Label(String);
    robigo_rtcore::impl_rebuilt_ext!(Label);
    impl Drop for Bomb {
        fn drop(&mut self) {
            if self.0 == 1 {
                panic!("the old state's destructor");
            }
        }
    }
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.set_ext(Bomb(1));
    cx.set_ext(Num(7));
    assert_eq!(cx.ext::<Bomb>().map(|b| b.0), Some(1));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cx.set_ext(Bomb(2))));
    assert!(r.is_err(), "the old state's destructor panicked");
    assert_eq!(cx.ext::<Bomb>().map(|b| b.0), Some(2));
    assert_eq!(cx.ext::<Num>().map(|n| n.0), Some(7));
    cx.set_ext(Label(String::from("a third state")));
    assert_eq!(cx.ext::<Bomb>().map(|b| b.0), Some(2));
    assert_eq!(cx.ext::<Num>().map(|n| n.0), Some(7));
    assert_eq!(cx.ext::<Label>().map(|s| s.0.as_str()), Some("a third state"));
}

#[test]
fn deep_duplicate_does_not_trace_nested_children() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let child = s.root(cx, cx.alloc_copy(&[1i32, 2]).unwrap().finish());
        cx.set_rtrace(child.bind(cx), true);
        let mut l = cx.alloc_vector::<Ref<'_>>(1).unwrap();
        l.set(0, child.bind(cx));
        let l = s.root(cx, l.finish());
        let dup_out = s.out(cx);
        let dup = dup_out.root();
        cx.duplicate(l, dup_out).unwrap();
        let dup_child = dup.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0);
        assert_ne!(dup_child, child.bind(cx), "deep duplicate copies child");
        assert!(!dup_child.rtrace(), "deep duplicate must not propagate RTRACE to nested children");
    });
}

#[cfg(not(miri))]
#[test]
fn minor_gc_decrements_debug_and_rtrace_counts_when_young_objects_die() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    // Run initial major GC so subsequent safepoints can run as minor GCs.
    cx.collect();
    cx.scope(|cx, s| {
        // Keep one live traced vector and one ephemeral young traced vector.
        let kept = s.root(cx, cx.alloc_copy(&[1i32, 2, 3]).unwrap().finish());
        cx.set_rtrace(kept.bind(cx), true);
        assert!(cx.any_rtrace());

        {
            let tmp = cx.alloc_copy(&[4i32, 5, 6]).unwrap().finish();
            cx.set_rtrace(tmp.into(), true);
            // `tmp` is unrooted after this inner block.
        }
        // Allocate enough young garbage (~20 MiB, > GNU R's 6 MiB initial v_size)
        // to trigger minor GC(s) (or major under ROBIGO_GC_MOVE=1).
        let before_rtrace_gc = cx.gc_stats().collections;
        for _ in 0..350_000 {
            let _ = cx.alloc_copy(&[0i32; 16]);
            cx.safepoint(Safepoint::PollAlloc).unwrap();
        }
        assert!(cx.gc_stats().collections > before_rtrace_gc, "allocation loop must trigger a collection");
        // `kept` is still alive and traced.
        assert!(cx.any_rtrace(), "kept traced object must keep any_rtrace() true");
        cx.set_rtrace(kept.bind(cx), false);
        assert!(!cx.any_rtrace(), "once tmp was collected and kept untraced, any_rtrace() must be false");

        // Also test a young debugged closure (with both rdebug and rstep) collected by minor GC.
        {
            let clo = cx.closure(cx.nil(), cx.nil(), cx.global_env()).unwrap();
            cx.set_rdebug(clo, true);
            cx.set_rstep(clo, true);
            assert!(cx.any_debug());
        }
        let before_debug_gc = cx.gc_stats().collections;
        for _ in 0..350_000 {
            let _ = cx.alloc_copy(&[0i32; 16]);
            cx.safepoint(Safepoint::PollAlloc).unwrap();
        }
        assert!(cx.gc_stats().collections > before_debug_gc, "allocation loop must trigger a collection");
        assert!(!cx.any_debug(), "minor-collected debug/step closure must clear any_debug() without explicit gc()");
    });
}
