//! The late freeze on an isolate (robigo-heap's `Core::freeze_late`,
//! docs/ledger/g3/2026-12-04-h-late-freeze.md): a value registered as
//! fetched (`Cx::note_fetched`, which `lazyLoadDBfetch` calls) that a frozen
//! base promise holds freezes at the next collection; its counts are the
//! ones it has with the late freeze off; `grow_in_place` grows a
//! late-frozen list and refuses a shrink; `end_call` clears a late-frozen
//! argument promise through the barrier.

#![allow(unsafe_code)]

use crate::{OwnedIsolate, RResult};

/// The freeze on for this isolate (the default, but `ROBIGO_GC_FREEZE=0`
/// may have turned it off), unless a moving mode leaves it off.
fn freeze_on(cx: &mut crate::Cx) -> bool {
    cx.set_freeze_enabled(true);
    cx.freeze_enabled()
}

/// An unforced promise bound in base under `name` (a lazy binding), the
/// boot boundary drawn and the freezing collection run: the promise is
/// frozen. The late freeze is on if `late`.
fn lazy_binding<'s>(cx: &mut crate::Cx, s: crate::Scope<'s>, name: &[u8], late: bool) -> RResult<crate::Root<'s>> {
    if late {
        cx.enable_late_freeze();
    }
    let base = s.root(cx, cx.base_env());
    let code = cx.install(b"late_freeze_test_code").expect("room");
    let p = s.root(cx, cx.mk_promise(code.as_ref(), cx.base_env()).expect("room"));
    let sym = cx.install_rooted(s, name)?;
    cx.define_var(sym, p, base)?;
    cx.freeze_boot_heap();
    cx.collect();
    assert!(cx.is_frozen(p.bind(cx)), "the lazy binding froze");
    Ok(p)
}

/// The promise forced with a fetched value: registered, then stored.
fn force(cx: &mut crate::Cx, p: crate::Root<'_>, v: crate::Root<'_>) {
    cx.note_fetched(v.bind(cx));
    cx.set_promise_value(p, v);
}

/// A fetched value a frozen promise holds freezes at the next collection,
/// with what it reaches; the counters say so.
#[test]
#[cfg(not(miri))]
fn a_fetched_value_a_frozen_promise_holds_freezes_at_the_next_collection() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let p = lazy_binding(cx, s, b"late_freeze_test_basic", true)?;
        let leaf = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
        let mut l = cx.alloc_vector::<crate::Ref<'_>>(1).unwrap();
        l.set(0, leaf.bind(cx));
        let v = s.root(cx, l.finish());
        force(cx, p, v);
        assert!(!cx.is_frozen(v.bind(cx)), "ordinary until the collection");
        cx.collect();
        assert!(cx.is_frozen(v.bind(cx)) && cx.is_frozen(leaf.bind(cx)), "frozen right after it");
        let st = cx.late_freeze_stats();
        assert_eq!((st.registrations, st.queued, st.batches, st.frozen), (1, 1, 1, 2));
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// The registration with the late freeze on and the boundary drawn: a
/// shared constant and a symbol register nothing (the immortal filter
/// before the heap's call); with the late freeze off nothing registers.
#[test]
#[cfg(not(miri))]
fn immortal_objects_and_a_switched_off_heap_register_nothing() {
    for late in [true, false] {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        if !freeze_on(cx) {
            return;
        }
        cx.scope(|cx, s| {
            lazy_binding(cx, s, b"late_freeze_test_register", late)?;
            assert_eq!(cx.late_freeze_enabled(), late);
            let nil = s.root(cx, cx.nil());
            let sym = cx.install_rooted(s, b"late_freeze_test_sym")?;
            cx.note_fetched(nil.bind(cx));
            cx.note_fetched(sym.bind(cx));
            assert_eq!(cx.late_freeze_stats().registrations, 0, "late {late}: immortal objects");
            let v = s.root(cx, cx.alloc_copy(&[1.0]).unwrap().finish());
            cx.note_fetched(v.bind(cx));
            assert_eq!(cx.late_freeze_stats().registrations, late as u64, "late {late}: an ordinary value");
            Ok::<(), crate::RError>(())
        })
        .unwrap();
    }
}

/// #1120's paired count test, late: a value fetched after the boundary and
/// late-frozen is counted as with the late freeze off, through a second
/// binding, its removal, a collection and `MARK_NOT_MUTABLE`.
#[test]
#[cfg(not(miri))]
fn a_late_frozen_value_is_counted_as_with_the_late_freeze_off() {
    fn run(late: bool) -> Option<Vec<u16>> {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        if !freeze_on(cx) {
            return None;
        }
        let mut counts = Vec::new();
        cx.scope(|cx, s| {
            let p = lazy_binding(cx, s, b"late_freeze_test_counts", late)?;
            let global = s.root(cx, cx.global_env());
            let sym2 = cx.install_rooted(s, b"late_freeze_test_alias")?;
            let v = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
            force(cx, p, v);
            counts.push(v.bind(cx).refcnt());
            cx.collect();
            assert_eq!(cx.is_frozen(v.bind(cx)), late, "late {late}");
            counts.push(v.bind(cx).refcnt());
            cx.define_var(sym2, v, global)?;
            counts.push(v.bind(cx).refcnt());
            cx.remove_variable(sym2, global)?;
            counts.push(v.bind(cx).refcnt());
            cx.collect();
            counts.push(v.bind(cx).refcnt());
            cx.mark_not_mutable(v);
            counts.push(v.bind(cx).refcnt());
            cx.check_frozen();
            Ok::<(), crate::RError>(())
        })
        .unwrap();
        Some(counts)
    }
    let Some(on) = run(true) else { return };
    let off = run(false).unwrap();
    assert_eq!(on, off, "the counts with the late freeze on and off");
    assert_eq!(on, [1, 1, 2, 1, 1, u16::MAX], "the promise's, two, one, MARK_NOT_MUTABLE");
}

/// §6: a late-frozen growable list (count 1: not shared since #1120) grows
/// in place; its new elements are immortal fill; a later store into it
/// takes the barrier, so the stored object survives; growing to its own
/// length is allowed; a shrink panics.
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
#[cfg(not(miri))]
fn a_late_frozen_growable_list_grows_in_place_and_refuses_a_shrink() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let p = lazy_binding(cx, s, b"late_freeze_test_grow", true)?;
        let e: Vec<crate::Ref<'_>> = (0..4).map(|i| cx.alloc_copy(&[i as f64]).unwrap().finish().into()).collect();
        let mut l = cx.alloc_vector::<crate::Ref<'_>>(8).unwrap();
        for (i, &x) in e.iter().enumerate() {
            l.set(i, x);
        }
        l.set_growable(4);
        let l = s.root(cx, l.finish());
        force(cx, p, l);
        cx.collect();
        assert!(cx.is_frozen(l.bind(cx)) && l.bind(cx).refcnt() == 1, "late-frozen, held once");
        assert!(cx.grow_in_place(l, 6), "grown in place");
        let r = l.bind(cx);
        assert_eq!(r.len(), Some(6));
        let xs = r.as_vector::<crate::Ref<'_>>().unwrap().as_slice().unwrap();
        assert!(xs[4..].iter().all(|x| x.sexp() == cx.nil().sexp()), "immortal fill");
        assert!(cx.grow_in_place(l, 6), "no expansion");
        // a later store takes the barrier: the new element (an external
        // pointer, a weak reference's key), rooted only while it is stored,
        // is then only the frozen list's, and survives the collection: its
        // reference stays unready (the collector's view of its liveness,
        // Sol code r2 finding 4), and the list still shows it (read through
        // the list: a mover may move it)
        assert!(!cx.finalizers_pending());
        cx.scope(|cx, s2| {
            let x = s2.root(cx, cx.extptr(9, cx.nil(), cx.nil()).unwrap());
            let nil = cx.nil().sexp();
            // SAFETY: `x` is rooted; the reference is rooted by the collector.
            unsafe { cx.new_weak_ref_raw(x.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
            cx.set_vector_elt_shared(l, 5, x)
        })?;
        cx.collect();
        assert!(!cx.finalizers_pending(), "the frozen list alone keeps its new element");
        cx.check_frozen();
        let r = l.bind(cx);
        let xs = r.as_vector::<crate::Ref<'_>>().unwrap().as_slice().unwrap();
        assert!(matches!(xs[5].view(), crate::View::ExtPtr(e) if e.addr() as usize == 9));
        let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cx.grow_in_place(l, 3)))
            .expect_err("a shrink panics");
        let msg = msg.downcast_ref::<&str>().map(|m| m.to_string()).unwrap_or_default();
        assert_eq!(msg, "robigo: grow_in_place shrinks a vector");
        assert_eq!(l.bind(cx).len(), Some(6), "and changes nothing");
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// §4, `end_call`'s residues (Sol r4 finding 5, r5 finding 4): an argument
/// promise the call materialized, stored into a fetched value through an
/// uncounted edge and late-frozen with it, its PRENV an ordinary
/// environment and its PRCODE a late-frozen object only it reaches. With
/// the frame's binding released its count is the residue's 1, so
/// `end_call` clears it: PRENV cleared, the count 0, the clear of the
/// frozen PRCODE noted, and the next pass thaws PRCODE.
#[test]
#[cfg(not(miri))]
fn end_call_clears_a_late_frozen_argument_promise_at_count_one() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let p = lazy_binding(cx, s, b"late_freeze_test_residue", true)?;
        let a = cx.install_rooted(s, b"late_freeze_test_arg")?;
        let shape = s.root(cx, cx.new_shape(&[cx.install(b"late_freeze_test_arg").expect("room")]).expect("room"));
        let g = s.root(cx, cx.global_env());
        let code = s.root(cx, cx.alloc_copy(&[7.0]).unwrap().finish());
        let o = s.out(cx);
        let f = o.root();
        let arg = crate::SlotInit::Delayed { expr: code, value: None, bytecode: false };
        cx.new_closure_frame(shape, g, g, &[arg], o)?;
        cx.begin_call(f);
        // the callee reads the argument as an object: its promise
        let o = s.out(cx);
        let q = o.root();
        cx.find_var_in_frame3(f, a, true, o)?;
        assert_eq!(q.bind(cx).sexptype(), crate::types::PROMSXP);
        // a fetched value holds it through an uncounted edge
        let holder = s.root(cx, cx.cons(cx.nil(), q.bind(cx)).expect("room"));
        cx.disable_binding_refcnt(holder);
        force(cx, p, holder);
        cx.collect();
        assert!(cx.is_frozen(holder.bind(cx)) && cx.is_frozen(q.bind(cx)), "late-frozen");
        assert!(cx.is_frozen(code.bind(cx)), "and its code");
        assert!(!cx.is_frozen(g.bind(cx)), "its environment is not");
        // the frame's binding released: the residue's count is left
        let one = s.root(cx, cx.alloc_copy(&[1.0]).unwrap().finish());
        cx.define_var(a, one, f)?;
        assert_eq!(q.bind(cx).refcnt(), 1, "the residue's");
        let before = cx.frozen_passes();
        cx.end_call(f, true);
        let nil = cx.nil().sexp();
        // SAFETY: a rooted promise of this isolate.
        unsafe { assert_eq!(q.bind(cx).sexp().tag(), nil, "PRENV cleared") };
        assert_eq!(q.bind(cx).refcnt(), 0, "the count dropped");
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "the clear of the frozen PRCODE was noted");
        assert!(!cx.is_frozen(code.bind(cx)), "the pass thawed PRCODE");
        assert!(cx.is_frozen(q.bind(cx)), "the promise is still reached");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}
