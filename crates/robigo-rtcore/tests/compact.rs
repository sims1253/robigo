//! robigo-rt's own ALTREP classes (`altrep::own`, GNU R's altclasses.c):
//! base's compact integer and real sequences as `R_compact_intrange` makes
//! them, read through the typed views without expanding, expanded once by
//! `materialize` (the class's `Dataptr`), copied to a standard vector by
//! `shallow_duplicate` (`Duplicate`), and their methods' answers.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_rtcore::altrep::own::{OwnClass, SORTED_DECR, SORTED_INCR};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, ExitKind, OwnedIsolate, Ref, Root, Scope};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The message an `RError` carries.
fn error_message(cx: &mut Cx, e: robigo_rtcore::RError) -> String {
    assert_eq!(cx.exit_info(&e).kind, ExitKind::Error);
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let m = out.root();
        cx.resolve_exit(e, Some(out));
        String::from_utf8(m.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap()
    })
}

/// `n1:n2` as `:` makes it.
fn range<'s>(cx: &mut Cx, s: Scope<'s>, n1: i64, n2: i64) -> Root<'s> {
    s.capture(cx, |cx, o| cx.compact_intrange(n1, n2, o)).unwrap()
}

#[test]
fn a_compact_sequence_is_read_without_expanding() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = range(cx, s, 1, 10);
        let r = x.bind(cx);
        assert_eq!(r.own_class(), Some(OwnClass::CompactIntseq));
        assert_eq!((r.sexptype(), r.len()), (INTSXP, Some(10)));
        assert!(!r.own_is_expanded());
        let v = r.as_vector::<i32>().unwrap();
        assert_eq!((v.len(), v.get(0), v.get(9)), (10, 1, 10));
        assert_eq!(&*v.elements(), &(1..=10).collect::<Vec<_>>()[..]);
        assert_eq!(v.dataptr_or_null(), None);
        assert_eq!(r.compact_info(), (10, 1.0, 1.0));
        assert_eq!((r.own_is_sorted(), r.own_no_na(), r.own_sum()), (Some(SORTED_INCR), Some(true), Some(Ok(55))));
        assert!(!r.maybe_shared() || r.refcnt() > 1, "marked not mutable");
        assert!(!x.bind(cx).own_is_expanded(), "the reads expanded nothing");

        let d = range(cx, s, 5, -2);
        let dv = d.bind(cx).as_vector::<i32>().unwrap();
        assert_eq!(&*dv.elements(), &[5, 4, 3, 2, 1, 0, -1, -2][..]);
        assert_eq!(d.bind(cx).own_is_sorted(), Some(SORTED_DECR));
        assert_eq!(d.bind(cx).own_sum(), Some(Ok(12)));

        // a range past the integer range is a compact real sequence; a
        // length-1 range is the standard scalar
        let big = range(cx, s, 2147483647, 2147483650);
        assert_eq!(big.bind(cx).own_class(), Some(OwnClass::CompactRealseq));
        assert_eq!(big.bind(cx).as_vector::<f64>().unwrap().get(3), 2147483650.0);
        assert_eq!(big.bind(cx).own_sum(), Some(Err(8589934594.0)));
        let one = range(cx, s, 7, 7);
        assert_eq!((one.bind(cx).is_altrep(), one.bind(cx).as_ints()), (false, Some(&[7][..])));
    });
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn a_slice_of_an_unexpanded_sequence_panics() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = range(cx, s, 1, 3);
        let r = x.bind(cx);
        let p = catch_unwind(AssertUnwindSafe(|| r.as_ints().map(|s| s.len()))).unwrap_err();
        let msg = p.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("was read as a slice: materialize it first"), "{msg}");
    });
}

#[test]
fn materialize_expands_once_and_duplicate_makes_a_standard_vector() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let x = range(cx, s, 3, 6);
        cx.materialize(x).unwrap();
        assert!(x.bind(cx).own_is_expanded());
        let e = x.bind(cx).sexp();
        assert_eq!(x.bind(cx).as_ints(), Some(&[3, 4, 5, 6][..]));
        // again: the same expansion
        cx.materialize(x).unwrap();
        assert_eq!(x.bind(cx).sexp(), e);
        assert_eq!(x.bind(cx).as_vector::<i32>().unwrap().get(2), 5);
        // a standard vector is left alone
        let plain = s.root(cx, cx.alloc_copy(&[1i32, 2]).unwrap().finish());
        cx.materialize(plain).unwrap();
        assert!(!plain.bind(cx).is_altrep());

        let y = range(cx, s, 10, 8);
        let d = s.capture(cx, |cx, o| cx.shallow_duplicate(y, o)).unwrap();
        let dr = d.bind(cx);
        assert!(!dr.is_altrep());
        assert_eq!(dr.as_ints(), Some(&[10, 9, 8][..]));
        assert!(!y.bind(cx).own_is_expanded(), "Duplicate reads by region");
        let dd = s.capture(cx, |cx, o| cx.duplicate(y, o)).unwrap();
        assert_eq!(dd.bind(cx).as_ints(), Some(&[10, 9, 8][..]));
    });
}

#[test]
fn materialize_nested_expands_the_elements_of_a_list() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let a = range(cx, s, 1, 4);
        let b = range(cx, s, 2, 5);
        let inner = {
            let mut l = cx.alloc_vector::<Ref<'_>>(1).unwrap();
            l.set(0, b.bind(cx));
            s.root(cx, l.finish())
        };
        let outer = {
            let mut l = cx.alloc_vector::<Ref<'_>>(2).unwrap();
            l.set(0, a.bind(cx));
            l.set(1, inner.bind(cx));
            s.root(cx, l.finish())
        };
        // one level: the direct elements only
        cx.materialize_nested(outer, Some(1)).unwrap();
        assert!(a.bind(cx).own_is_expanded());
        assert!(!b.bind(cx).own_is_expanded());
        cx.materialize_nested(outer, None).unwrap();
        assert!(b.bind(cx).own_is_expanded());
    });
}

#[test]
fn unserialize_refuses_an_increment_other_than_one() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    let e = cx.scope(|cx, s| {
        s.capture(cx, |cx, o| cx.compact_unserialize(OwnClass::CompactIntseq, 3, 1.0, 2.0, o)).unwrap_err()
    });
    assert_eq!(error_message(cx, e), "compact sequences with increment 2 not supported yet");
    cx.scope(|cx, s| {
        let x = s.capture(cx, |cx, o| cx.compact_unserialize(OwnClass::CompactRealseq, 3, 0.5, -1.0, o)).unwrap();
        assert_eq!(&*x.bind(cx).as_vector::<f64>().unwrap().elements(), &[0.5, -0.5, -1.5][..]);
    });
}

#[test]
fn altrep_storage_is_decoupled_from_own_ownership_and_deferred_string_routes_rooted() {
    use robigo_rtcore::{AltrepStorage, Char, View};

    let mut owned = OwnedIsolate::new();
    let cx = owned.cx();

    cx.scope(|cx, s| {
        // Tier 1: standard contiguous vector.
        let std_v =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[10i32, 20, 30])?.finish().into()))).unwrap();
        let sv = std_v.bind(cx);
        assert_eq!(sv.altrep_storage(), AltrepStorage::Contiguous);
        assert!(!sv.is_own_altrep());
        assert!(!sv.is_compact_seq());
        assert!(!sv.needs_rooted_altrep());
        assert!(!sv.is_package_altrep());
        let vec_std = sv.as_vector::<i32>().unwrap();
        assert_eq!(vec_std.as_contiguous_slice(), Some(&[10, 20, 30][..]));
        let mut buf = [0i32; 2];
        assert_eq!(vec_std.read_region(1, &mut buf), 2);
        assert_eq!(buf, [20, 30]);

        // Tier 2: runtime-owned non-allocating CompactSeq.
        let seq = s.capture(cx, |cx, o| cx.compact_intrange(1, 5, o)).unwrap();
        let sr = seq.bind(cx);
        assert_eq!(sr.altrep_storage(), AltrepStorage::CompactSeq);
        assert!(sr.is_own_altrep());
        assert!(sr.is_compact_seq());
        assert!(!sr.needs_rooted_altrep());
        assert!(!sr.is_package_altrep());
        assert_eq!(sr.len(), Some(5));
        let vec_seq = sr.as_vector::<i32>().unwrap();
        assert_eq!(vec_seq.as_contiguous_slice(), None);
        let mut reg = [0i32; 3];
        assert_eq!(vec_seq.read_region(1, &mut reg), 3);
        assert_eq!(reg, [2, 3, 4]);

        // Tier 3: runtime-owned allocating DeferredString backed by CompactSeq.
        // Carries OWN_ALTREP for class ownership, NOT CompactSeq storage.
        let ds = s.capture(cx, |cx, o| cx.new_deferred_string(seq, o)).unwrap();
        let dr = ds.bind(cx);
        assert!(dr.is_altrep());
        assert!(dr.is_own_altrep());
        assert_eq!(dr.own_class(), Some(OwnClass::DeferredString));
        assert_eq!(dr.altrep_storage(), AltrepStorage::DeferredString);
        assert!(!dr.is_compact_seq());
        assert!(dr.needs_rooted_altrep());
        assert!(!dr.is_package_altrep());
        // Must NEVER be read via non-allocating length/view/vector/compact fast paths.
        assert_eq!(dr.len(), None);
        assert!(matches!(dr.view(), View::Alt(_)));
        assert!(dr.as_vector::<Char<'_>>().is_none());
        assert!(dr.std_vector().is_none());
        assert_eq!(dr.own_is_sorted(), None);
        assert_eq!(dr.own_no_na(), None);
        assert_eq!(dr.own_sum(), None);

        // Tier 3 rooted fallible reads allocate CHARSXPs cleanly across GC.
        assert_eq!(cx.altrep_length(ds).unwrap(), 5);
        assert!(cx.altvec_dataptr_or_null(ds).unwrap().is_null());
        let mut got = Vec::new();
        for i in 0..5 {
            #[cfg(not(miri))]
            cx.collect();
            let ch = s.capture(cx, |cx, o| cx.altstring_elt_root(ds, i, o)).unwrap();
            got.push(String::from_utf8_lossy(ch.bind(cx).as_char().unwrap().bytes()).into_owned());
        }
        assert_eq!(got, vec!["1", "2", "3", "4", "5"]);

        // Materialization via altrep_to_std_vec and set_elt.
        let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec(ds, false, o)).unwrap();
        let mv = mat.bind(cx).as_vector::<Char<'_>>().unwrap();
        assert_eq!(mv.len(), 5);
        assert_eq!(mv.get(4).bytes(), b"5");

        let repl = s
            .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b"ninety", robigo_rtcore::Encoding::Native)?.into())))
            .unwrap();
        cx.altstring_set_elt(ds, 2, repl).unwrap();
        assert!(!cx.altvec_dataptr_or_null(ds).unwrap().is_null());
        let ch2 = s.capture(cx, |cx, o| cx.altstring_elt_root(ds, 2, o)).unwrap();
        assert_eq!(ch2.bind(cx).as_char().unwrap().bytes(), b"ninety");

        // Duplicate produces an independent standard STRSXP copy.
        let dup = s
            .capture(cx, |cx, o| {
                assert!(cx.altrep_duplicate_ex(ds, true, o)?);
                Ok(())
            })
            .unwrap();
        assert!(!dup.bind(cx).is_altrep());
        let dv = dup.bind(cx).as_vector::<Char<'_>>().unwrap();
        assert_eq!(dv.get(0).bytes(), b"1");
        assert_eq!(dv.get(2).bytes(), b"ninety");
        // Verify independence: mutating the duplicate does not affect `ds`.
        let other = s
            .capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b"other", robigo_rtcore::Encoding::Native)?.into())))
            .unwrap();
        cx.owned_list(dup).unwrap().set(0, other);
        let ds0 = s.capture(cx, |cx, o| cx.altstring_elt_root(ds, 0, o)).unwrap();
        assert_eq!(ds0.bind(cx).as_char().unwrap().bytes(), b"1");

        // DeferredString with NA_INTEGER formats NA as NA_STRING.
        let na_src = s
            .capture(cx, |cx, o| {
                cx.build(o, |cx| Ok(cx.alloc_copy(&[7i32, robigo_heap::NA_INTEGER, -3])?.finish().into()))
            })
            .unwrap();
        let ds_na = s.capture(cx, |cx, o| cx.new_deferred_string(na_src, o)).unwrap();
        // S1: capturing `na_src` must mark it immutable so `unique_mut` copies
        // rather than mutating the deferred string's backing data1.
        assert!(na_src.bind(cx).maybe_shared());
        {
            let mut copy = cx.unique_mut::<i32>(na_src).unwrap();
            copy.as_mut_slice()[0] = 999;
        }
        assert_eq!(na_src.bind(cx).as_ints(), Some(&[999, robigo_heap::NA_INTEGER, -3][..]));
        let ch0 = s.capture(cx, |cx, o| cx.altstring_elt_root(ds_na, 0, o)).unwrap();
        let ch1 = s.capture(cx, |cx, o| cx.altstring_elt_root(ds_na, 1, o)).unwrap();
        let ch2_na = s.capture(cx, |cx, o| cx.altstring_elt_root(ds_na, 2, o)).unwrap();
        assert_eq!(ch0.bind(cx).as_char().unwrap().bytes(), b"7");
        assert_eq!(ch1.bind(cx), cx.na_string().as_ref());
        assert_eq!(ch2_na.bind(cx).as_char().unwrap().bytes(), b"-3");

        // S1: materialization releases `data1` (`car` -> NILSXP) and length is
        // derived from the expanded `data2` backing vector.
        cx.materialize(ds_na).unwrap();
        #[cfg(not(miri))]
        cx.collect();
        assert_eq!(cx.altrep_length(ds_na).unwrap(), 3);
        assert!(!cx.altvec_dataptr_or_null(ds_na).unwrap().is_null());
        let ch0_after = s.capture(cx, |cx, o| cx.altstring_elt_root(ds_na, 0, o)).unwrap();
        assert_eq!(ch0_after.bind(cx).as_char().unwrap().bytes(), b"7");

        // S2: non-integer sources (e.g. REALSXP) are explicitly rejected rather
        // than diverging from GNU R's scipen/OutDec real formatting.
        let real_src =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[100_000.0f64])?.finish().into()))).unwrap();
        let err = s.capture(cx, |cx, o| cx.new_deferred_string(real_src, o)).unwrap_err();
        let msg = error_message(cx, err);
        assert!(msg.contains("deferred_string from non-integer source"), "unexpected error: {msg}");
    });
}

/// A range of `R_XLEN_T_MAX` elements is GNU R's error on every target: on a
/// 32-bit one (no long vectors) its limit is `INT_MAX`, so that `1:5e9` is
/// never a vector of a truncated length.
#[test]
fn a_range_past_the_longest_vector_is_an_error() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let max = robigo_rtcore::R_XLEN_T_MAX;
        let mut cases = vec![(1, max), (max, 1), (0, max)];
        if cfg!(target_pointer_width = "32") {
            cases.push((-1, 5_000_000_000));
        }
        for (n1, n2) in cases {
            let e = s.capture(cx, |cx, o| cx.compact_intrange(n1, n2, o)).unwrap_err();
            assert_eq!(error_message(cx, e), "result would be too long a vector", "{n1}:{n2}");
        }
        let fits = range(cx, s, 2, max);
        assert_eq!(fits.bind(cx).len(), Some((max - 1) as usize));
    });
}
