//! The boot heap's freeze (robigo-heap's `freeze.rs`), on an isolate: what
//! the freeze roots reach is frozen, the global environment's frame is
//! not, a finalizer on a frozen object unfreezes it at the next collection
//! (and runs once its last reference is gone), and the invariant holds
//! throughout.

#![allow(unsafe_code)]

use crate::{OwnedIsolate, RResult};

/// The freeze on for this isolate (the default, but `ROBIGO_GC_FREEZE=0`
/// may have turned it off), unless a moving mode leaves it off.
fn freeze_on(cx: &mut crate::Cx) -> bool {
    cx.set_freeze_enabled(true);
    cx.freeze_enabled()
}

/// The boot boundary, then the collection that freezes (the lazy freeze).
fn freeze_now(cx: &mut crate::Cx) -> usize {
    cx.freeze_boot_heap();
    cx.collect();
    cx.frozen_count()
}

#[test]
#[cfg(not(miri))]
fn a_frozen_object_with_a_finalizer_dies_after_its_last_reference_goes() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        // (ROBIGO_GC_MOVE's modes leave the freeze off)
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let global = s.root(cx, cx.global_env());
        let sym = cx.install_rooted(s, b"freeze_test_env")?;
        let gsym = cx.install_rooted(s, b"freeze_test_global")?;
        // an environment bound in base (a boot object) and one in the global
        // environment (the session's)
        let o = s.out(cx);
        let e = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        cx.define_var(sym, e, base)?;
        let o = s.out(cx);
        let g = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        cx.define_var(gsym, g, global)?;
        let n = freeze_now(cx);
        assert!(n > 0, "the freeze froze nothing");
        assert!(cx.is_frozen(e.bind(cx)), "an environment base binds is frozen");
        assert!(!cx.is_frozen(g.bind(cx)), "the global environment's are not");
        cx.check_frozen();
        // a finalizer on the frozen environment: ordinary at the next collection
        let nil = cx.nil().sexp();
        // SAFETY: `e` is rooted; the reference is rooted by the collector.
        unsafe { cx.new_weak_ref_raw(e.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        assert!(!cx.is_frozen(e.bind(cx)), "the finalizer's key is ordinary after the next collection");
        cx.check_frozen();
        // its last reference gone: the next collection finds it dead
        let nilr = s.root(cx, cx.nil());
        cx.define_var(sym, nilr, base)?;
        let o = e.reset(cx);
        o.set(cx, cx.nil());
        cx.collect();
        assert!(cx.finalizers_pending(), "the unfrozen environment died, and its finalizer is ready");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A frozen list that base binds holds an environment, a finalizer is put
/// on the environment, and the list's binding goes: the environment dies at
/// a collection (Sol S3). The next collection's frozen-reachability pass
/// thaws the environment; the list stays frozen and logged while base binds
/// it (the environment is reachable then, in GNU R too). Rebinding the base
/// binding is a dirty event, so the next pass thaws the list, and only
/// reachability decides: no log entry keeps the environment.
#[test]
#[cfg(not(miri))]
fn a_frozen_container_does_not_keep_an_unfrozen_object_alive() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let sym = cx.install_rooted(s, b"freeze_test_list")?;
        let o = s.out(cx);
        let e = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let o = s.out(cx);
        let l = o.root();
        cx.build(o, |cx| cx.cons(e.bind(cx), cx.nil()))?;
        cx.define_var(sym, l, base)?;
        freeze_now(cx);
        assert!(cx.is_frozen(e.bind(cx)) && cx.is_frozen(l.bind(cx)));
        let nil = cx.nil().sexp();
        // SAFETY: `e` is rooted; the reference is rooted by the collector.
        unsafe { cx.new_weak_ref_raw(e.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        assert!(!cx.is_frozen(e.bind(cx)), "the key thawed");
        assert!(cx.is_frozen(l.bind(cx)), "its referrer stays frozen (logged) while base binds it");
        cx.check_frozen();
        let nilr = s.root(cx, cx.nil());
        cx.define_var(sym, nilr, base)?;
        let o = e.reset(cx);
        o.set(cx, cx.nil());
        let o = l.reset(cx);
        o.set(cx, cx.nil());
        cx.collect();
        assert!(cx.finalizers_pending(), "the environment died with its list");
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A global lookup fills a symbol's global cache with a binding cell of the
/// global environment before the freeze: the cell is not frozen (Sol S2).
#[test]
#[cfg(not(miri))]
fn a_global_cache_entry_does_not_freeze_the_global_environment() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let sym = cx.install_rooted(s, b"freeze_test_cached")?;
        let o = s.out(cx);
        let v = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        cx.define_var(sym, v, global)?;
        let o = s.out(cx);
        let found = o.root();
        cx.find_var(sym, global, o)?;
        assert_eq!(found.bind(cx).sexp(), v.bind(cx).sexp());
        freeze_now(cx);
        assert!(!cx.is_frozen(v.bind(cx)), "a value only the global environment binds is not frozen");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A profile's `parent.env(globalenv()) <- e`, with e's parent the global
/// environment, leads the search path back to the global environment before
/// the freeze: the walk stops there, and the global environment is not
/// frozen (#959's review).
#[test]
#[cfg(not(miri))]
fn a_search_path_led_back_to_the_global_environment_does_not_freeze_it() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let o = s.out(cx);
        let e = o.root();
        cx.build(o, |cx| cx.new_env(cx.global_env(), true, 0))?;
        // the search-path walk itself (Sol r6 S12): the global environment
        // is offered as often after the rewiring as before it (never: the
        // C API's constants, which hold it, are not freeze roots; the
        // freeze's predicate would refuse it anyway)
        let offered = |cx: &mut crate::Cx| {
            struct Count(robigo_heap::Sexp, usize);
            impl robigo_heap::Visitor for Count {
                fn edge(&mut self, x: &mut robigo_heap::Sexp) {
                    if *x == self.0 {
                        self.1 += 1;
                    }
                }
            }
            let iso = cx.iso();
            let mut c = Count(iso.envs().global_raw(), 0);
            // SAFETY: `&mut Cx`: no other reference into the roots is live,
            // and the visitor only reads.
            unsafe { iso.roots_mut() }.trace_freeze_roots(&mut c);
            c.1
        };
        let before = offered(cx);
        cx.set_enclos(global, e);
        assert_eq!(offered(cx), before, "the walk offers the global environment again");
        freeze_now(cx);
        assert!(cx.is_frozen(e.bind(cx)), "the attached environment is a freeze root");
        assert!(!cx.is_frozen(global.bind(cx)), "the global environment is not frozen");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A frame pooled before the boot boundary is not handed out after it
/// (Sol r9 S15): it would be a session's frame at a boot object's address,
/// and the lazy freeze would make it immortal.
#[test]
#[cfg(not(miri))]
fn a_frame_pooled_before_the_boundary_is_not_reused_after_it() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let sh = s.root(cx, cx.new_shape(&[]).expect("room"));
        let g = s.root(cx, cx.global_env());
        // the pool works: a recycled frame is the next one of its capacity
        let out = s.out(cx);
        let a = out.root();
        cx.new_closure_frame(sh, g, g, &[], out)?;
        let a_addr = a.bind(cx).sexp().addr();
        cx.cleanup_envir(a, None);
        cx.recycle_frame(a, None);
        let out = s.out(cx);
        let b = out.root();
        cx.new_closure_frame(sh, g, g, &[], out)?;
        let b_addr = b.bind(cx).sexp().addr();
        // (ROBIGO_FRAME_QUARANTINE=1 holds every recycled frame back: none
        // is reused, before the boundary or after it)
        let quarantine = robigo_inputs::var("ROBIGO_FRAME_QUARANTINE").is_ok_and(|v| !v.is_empty() && v != "0");
        if quarantine {
            assert_ne!(b_addr, a_addr, "a quarantined frame was handed out again");
        } else {
            assert_eq!(b_addr, a_addr, "the pool hands the recycled frame out again");
        }
        cx.cleanup_envir(b, None);
        cx.recycle_frame(b, None);
        // across the boundary it does not
        cx.freeze_boot_heap();
        let out = s.out(cx);
        let c = out.root();
        cx.new_closure_frame(sh, g, g, &[], out)?;
        assert_ne!(c.bind(cx).sexp().addr(), b_addr, "a frame pooled before the boundary was reused after it");
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// The deferred search-path test (the pass's bar, (b)): an environment
/// attached before the freeze is frozen; attaching and detaching an
/// ordinary one in front of it keeps it on the search path, so it stays
/// frozen; detaching it takes it off, and the next collection's pass thaws
/// it. The test and the freeze roots walk the search path with one function
/// (`Roots::trace_search_path`).
#[test]
#[cfg(not(miri))]
fn a_detached_frozen_environment_thaws_and_one_still_attached_does_not() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        // attach `f` behind the global environment, as attach() does
        // SAFETY: the global environment is live, and so is its ENCLOS.
        let old = s.root(cx, unsafe { crate::Ref::from_sexp(robigo_heap::env::enclos(global.bind(cx).sexp()), cx) });
        let o = s.out(cx);
        let f = o.root();
        cx.build(o, |cx| cx.new_env(old.bind(cx), true, 0))?;
        cx.set_enclos(global, f);
        freeze_now(cx);
        assert!(cx.is_frozen(f.bind(cx)), "an attached environment is a freeze root");
        // an ordinary environment attached in front of it and detached,
        // attach()'s and detach()'s order of writes, several times: the path
        // is written each time, and its frozen members never change, so no
        // pass runs (Sol r1 S7)
        cx.collect();
        let passes = cx.frozen_passes();
        for _ in 0..3 {
            let o = s.out(cx);
            let u = o.root();
            cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
            cx.set_enclos(global, u);
            cx.set_enclos(u, f);
            cx.collect();
            assert!(cx.is_frozen(f.bind(cx)), "still on the search path behind an attached one: still frozen");
            cx.set_enclos(global, f);
            cx.collect();
            assert!(cx.is_frozen(f.bind(cx)), "and after it is detached");
        }
        assert_eq!(cx.frozen_passes(), passes, "attaching and detaching in front of it ran no pass");
        cx.check_frozen();
        // `f` detached behind an ordinary environment that stays attached:
        // the global environment is not the one written
        let o = s.out(cx);
        let u = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        cx.set_enclos(global, u);
        cx.set_enclos(u, f);
        cx.collect();
        assert!(cx.is_frozen(f.bind(cx)));
        cx.set_enclos(u, old);
        cx.collect();
        assert!(!cx.is_frozen(f.bind(cx)), "a frozen environment detached behind an attached one thaws");
        assert_eq!(cx.frozen_passes(), passes + 1, "one pass, for the one loss");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A forced argument of a frozen closure frame, rebound: the slot's words
/// are cleared raw (`retire_arg`), so the cleared expression and value are
/// noted, and the next collection's pass thaws them (Sol r2 S9). Under the
/// check, I2 would report them otherwise.
#[test]
#[cfg(not(miri))]
fn a_retired_argument_of_a_frozen_frame_thaws() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let x = cx.install(b"freeze_test_arg").unwrap();
        let sh = s.root(cx, cx.new_shape(&[x]).expect("room"));
        let expr = s.root(cx, cx.alloc_copy(&[1.0]).unwrap().finish());
        let value = s.root(cx, cx.alloc_copy(&[2.0]).unwrap().finish());
        let o = s.out(cx);
        let frame = o.root();
        cx.new_closure_frame(sh, base, base, &[crate::SlotInit::Forced { expr, value }], o)?;
        let fsym = cx.install_rooted(s, b"freeze_test_frame")?;
        cx.define_var(fsym, frame, base)?;
        freeze_now(cx);
        assert!(cx.is_frozen(frame.bind(cx)) && cx.is_frozen(value.bind(cx)) && cx.is_frozen(expr.bind(cx)));
        // the argument rebound in the frozen frame
        let xsym = cx.install_rooted(s, b"freeze_test_arg")?;
        let nil = s.root(cx, cx.nil());
        cx.define_var(xsym, nil, frame)?;
        let o = value.reset(cx);
        o.set(cx, cx.nil());
        let o = expr.reset(cx);
        o.set(cx, cx.nil());
        let before = cx.frozen_passes();
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "the cleared argument words were noted");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Step 2's Globals (superseding the bar's (a)): globals are roots but not
/// freeze roots. What only a global holds is never frozen; a frozen object
/// a global also holds, its freeze-root path cut (a noted write), thaws at
/// the next pass and lives on through the global; releasing a global takes
/// no note whatever it holds, so no pass runs.
#[test]
#[cfg(not(miri))]
fn globals_are_roots_but_not_freeze_roots() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        // bound in base and held by a global: frozen (through base)
        let kept = s.root(cx, cx.alloc_copy(&[1.0]).unwrap().finish());
        let ksym = cx.install_rooted(s, b"freeze_test_kept")?;
        cx.define_var(ksym, kept, base)?;
        let both = cx.global(kept.bind(cx));
        // held only by a global: never frozen
        let only = cx.alloc_copy(&[2.0]).unwrap().finish();
        let g = cx.global(only);
        freeze_now(cx);
        assert!(cx.is_frozen(kept.bind(cx)));
        assert!(!cx.is_frozen(g.bind(cx)), "what only a global holds is not frozen");
        // releasing a global over a frozen value: no note, no pass
        let tmp = cx.global(kept.bind(cx));
        cx.release_global(tmp);
        let before = cx.frozen_passes();
        cx.collect();
        assert_eq!(cx.frozen_passes(), before, "a global's release takes no note");
        // base's binding goes (noted): the pass thaws `kept`, the global keeps it
        let nil = s.root(cx, cx.nil());
        cx.define_var(ksym, nil, base)?;
        let o = kept.reset(cx);
        o.set(cx, cx.nil());
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1);
        assert!(!cx.is_frozen(both.bind(cx)), "thawed: only the global reaches it");
        assert_eq!(both.bind(cx).as_vector::<f64>().unwrap().get(0), 1.0, "and alive");
        // a finalizer on it: once the global goes, it dies (an ordinary
        // object, no frozen referrer keeps it)
        let nilx = cx.nil().sexp();
        // SAFETY: a live object of this isolate (the global holds it) as the key.
        unsafe { cx.new_weak_ref_raw(both.bind(cx).sexp(), nilx, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        assert!(!cx.finalizers_pending(), "the global keeps the thawed object alive");
        cx.release_global(both);
        cx.release_global(g);
        cx.collect();
        assert!(cx.finalizers_pending(), "released, the thawed object died");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// The step 2 bar's (b): the environment base's promises are to be
/// evaluated in (under the rdb boot, `..lazyLoad`'s frame) is a pinned
/// frame from the boot boundary, so forcing one of its promises, which
/// clears the promise's PRENV over that frozen environment, needs no pass
/// while another promise still uses it. The last one's clear is noted, and
/// the next pass lets the frame and what only it holds die, as in GNU R:
/// a finalizer on an environment the frame binds becomes ready (Sol step 2
/// r4 S15).
#[test]
#[cfg(not(miri))]
fn a_lazy_load_frame_is_exempt_until_its_last_promise_is_forced() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let lazy = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        // an environment only the frame holds, with a finalizer later
        let o = s.out(cx);
        let child = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let csym = cx.install_rooted(s, b"freeze_test_child")?;
        cx.define_var(csym, child, lazy)?;
        let expr = s.root(cx, cx.alloc_copy(&[3.0]).unwrap().finish());
        let p = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let q = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let psym = cx.install_rooted(s, b"freeze_test_lazy")?;
        let qsym = cx.install_rooted(s, b"freeze_test_lazy_q")?;
        cx.define_var(psym, p, base)?;
        cx.define_var(qsym, q, base)?;
        // what `makeLazy(vars, vals, expr, lazy, baseenv())` records while
        // base's file is read
        cx.while_reading_base_file(|cx| {
            cx.note_lazy_load_frame(lazy, base);
        });
        freeze_now(cx);
        assert!(cx.is_frozen(lazy.bind(cx)) && cx.is_frozen(p.bind(cx)) && cx.is_frozen(child.bind(cx)));
        // a finalizer on the child: ordinary at the next collection
        let nil = cx.nil().sexp();
        // SAFETY: a rooted environment of this isolate as the key.
        unsafe { cx.new_weak_ref_raw(child.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        let o = child.reset(cx);
        o.set(cx, cx.nil());
        let before = cx.frozen_passes();
        // what forcing it does to PRENV (`force_promise`: SET_PRENV(R_NilValue),
        // through the store barrier); rtcore has no evaluator to force it
        // SAFETY: a rooted promise of this isolate, and its nil.
        unsafe { p.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before, "another promise still uses the frame: no pass");
        assert!(!cx.finalizers_pending(), "the frame still holds the child");
        // the last promise forced
        // SAFETY: as above.
        unsafe { q.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        let o = lazy.reset(cx);
        o.set(cx, cx.nil());
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "the last promise's clear is noted");
        cx.collect();
        assert!(cx.finalizers_pending(), "the frame died, and the child with it");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Sol step 2 r1 S2, S3: only `makeLazy`'s frame for base is pinned (another
/// assign environment's is not); a second boundary call keeps the pins; a
/// weak reference keyed on a pinned environment unpins it, so its next
/// PRENV clear is noted again and a pass decides it.
#[test]
#[cfg(not(miri))]
fn only_base_lazy_load_frames_are_pinned_and_a_weak_key_unpins_one() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        fn mk<'s>(
            cx: &mut crate::Cx,
            s: crate::Scope<'s>,
            name: &[u8],
        ) -> Result<(crate::Root<'s>, crate::Root<'s>), crate::RError> {
            let o = s.out(cx);
            let env = o.root();
            cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
            let expr = s.root(cx, cx.alloc_copy(&[3.0]).unwrap().finish());
            let p = s.root(cx, cx.mk_promise(expr.bind(cx), env.bind(cx)).expect("room"));
            let sym = cx.install_rooted(s, name)?;
            let base = s.root(cx, cx.base_env());
            cx.define_var(sym, p, base)?;
            Ok((env, p))
        }
        let (lazy, p) = mk(cx, s, b"freeze_test_lazy2")?;
        // a second promise on the frame: the first one's clear is exempt
        let expr2 = s.root(cx, cx.alloc_copy(&[4.0]).unwrap().finish());
        let p2 = s.root(cx, cx.mk_promise(expr2.bind(cx), lazy.bind(cx)).expect("room"));
        let p2sym = cx.install_rooted(s, b"freeze_test_lazy2b")?;
        cx.define_var(p2sym, p2, base)?;
        let (other, q) = mk(cx, s, b"freeze_test_other")?;
        let elsewhere = s.root(cx, cx.global_env());
        let (late, r) = mk(cx, s, b"freeze_test_late")?;
        cx.while_reading_base_file(|cx| {
            cx.note_lazy_load_frame(other, elsewhere);
            cx.note_lazy_load_frame(lazy, base);
        });
        // base's file no longer read (the system profile's makeLazy): not
        // pinned (Sol step 2 r3 S12)
        cx.note_lazy_load_frame(late, base);
        freeze_now(cx);
        // a second boundary call is refused and changes nothing (S3)
        cx.freeze_boot_heap();
        let before = cx.frozen_passes();
        // SAFETY: rooted promises of this isolate, and its nil.
        unsafe { p.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before, "the base lazy-load frame stays pinned");
        // SAFETY: as above.
        unsafe { q.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "another assign environment's frame is not pinned (S2)");
        let before = cx.frozen_passes();
        // SAFETY: as above.
        unsafe { r.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "a frame noted outside base's file is not pinned (S12)");
        // a weak reference keyed on the pinned frame unpins it (S2)
        let nil = cx.nil().sexp();
        // SAFETY: a rooted environment of this isolate as the key.
        unsafe { cx.new_weak_ref_raw(lazy.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        assert!(!cx.is_frozen(lazy.bind(cx)), "keyed by a weak reference: unpinned and thawed");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Sol step 2 r2 S7: a weak reference keyed on a pinned lazy-load frame
/// between the boot boundary and the freeze unpins it (the frame is still
/// ordinary then), so once its last reference goes it dies and its
/// finalizer is ready.
#[test]
#[cfg(not(miri))]
fn a_weak_key_registered_before_the_freeze_unpins_a_lazy_load_frame() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let lazy = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let expr = s.root(cx, cx.alloc_copy(&[3.0]).unwrap().finish());
        let p = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let psym = cx.install_rooted(s, b"freeze_test_lazy3")?;
        cx.define_var(psym, p, base)?;
        cx.while_reading_base_file(|cx| {
            cx.note_lazy_load_frame(lazy, base);
        });
        cx.freeze_boot_heap();
        // keyed before the first collection: the frame is ordinary yet
        let nil = cx.nil().sexp();
        // SAFETY: a rooted environment of this isolate as the key.
        unsafe { cx.new_weak_ref_raw(lazy.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        assert!(!cx.is_frozen(lazy.bind(cx)), "a weak key is never frozen");
        // its last references gone: the promise's binding and our roots
        let nilr = s.root(cx, cx.nil());
        cx.define_var(psym, nilr, base)?;
        let o = p.reset(cx);
        o.set(cx, cx.nil());
        let o = lazy.reset(cx);
        o.set(cx, cx.nil());
        cx.collect();
        assert!(cx.finalizers_pending(), "unpinned, the frame died and its finalizer is ready");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Sol step 2 r5 S18: only the promises base binds count for a lazy-load
/// frame's exemption. A promise the frame binds itself (a cycle) does not,
/// so clearing base's one promise's PRENV is noted, and the next pass lets
/// the frame, its own promise and the child it holds die.
#[test]
#[cfg(not(miri))]
fn a_promise_the_frame_binds_does_not_count_for_its_exemption() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let lazy = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let o = s.out(cx);
        let child = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let csym = cx.install_rooted(s, b"freeze_test_child2")?;
        cx.define_var(csym, child, lazy)?;
        let expr = s.root(cx, cx.alloc_copy(&[3.0]).unwrap().finish());
        let p = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let q = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let psym = cx.install_rooted(s, b"freeze_test_cycle_p")?;
        let qsym = cx.install_rooted(s, b"freeze_test_cycle_q")?;
        cx.define_var(psym, p, base)?;
        // q in the frame itself: the frame and q form a cycle
        cx.define_var(qsym, q, lazy)?;
        cx.while_reading_base_file(|cx| {
            cx.note_lazy_load_frame(lazy, base);
        });
        freeze_now(cx);
        assert!(cx.is_frozen(lazy.bind(cx)) && cx.is_frozen(q.bind(cx)));
        let nil = cx.nil().sexp();
        // SAFETY: a rooted environment of this isolate as the key.
        unsafe { cx.new_weak_ref_raw(child.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        cx.collect();
        for r in [child, lazy, q] {
            let o = r.reset(cx);
            o.set(cx, cx.nil());
        }
        let before = cx.frozen_passes();
        // SAFETY: a rooted promise of this isolate, and its nil.
        unsafe { p.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "base's only counted promise cleared: noted");
        cx.collect();
        assert!(cx.finalizers_pending(), "the frame, its own promise and the child died");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Sol step 2 r6 S22: the cycle of S18 with no pass between the freeze and
/// the clear, so only phase 1's count decides: the child is a weak key
/// before the freeze (never frozen; the frame is logged), and clearing
/// base's one promise must be noted at once.
#[test]
#[cfg(not(miri))]
fn phase_one_does_not_count_a_promise_the_frame_binds() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let lazy = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let o = s.out(cx);
        let child = o.root();
        cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
        let csym = cx.install_rooted(s, b"freeze_test_child3")?;
        cx.define_var(csym, child, lazy)?;
        let nil = cx.nil().sexp();
        // SAFETY: a rooted environment of this isolate as the key.
        unsafe { cx.new_weak_ref_raw(child.bind(cx).sexp(), nil, cx.base_env().sexp(), false) }.expect("room");
        let expr = s.root(cx, cx.alloc_copy(&[3.0]).unwrap().finish());
        let p = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let q = s.root(cx, cx.mk_promise(expr.bind(cx), lazy.bind(cx)).expect("room"));
        let psym = cx.install_rooted(s, b"freeze_test_cycle3_p")?;
        let qsym = cx.install_rooted(s, b"freeze_test_cycle3_q")?;
        cx.define_var(psym, p, base)?;
        cx.define_var(qsym, q, lazy)?;
        cx.while_reading_base_file(|cx| {
            cx.note_lazy_load_frame(lazy, base);
        });
        let before = cx.frozen_passes();
        freeze_now(cx);
        assert!(cx.is_frozen(lazy.bind(cx)) && cx.is_frozen(q.bind(cx)) && !cx.is_frozen(child.bind(cx)));
        assert_eq!(cx.frozen_passes(), before, "no pass yet: phase 1's count stands");
        for r in [child, lazy, q] {
            let o = r.reset(cx);
            o.set(cx, cx.nil());
        }
        // SAFETY: a rooted promise of this isolate, and its nil.
        unsafe { p.bind(cx).sexp().set_tag(cx.nil().sexp()) };
        cx.collect();
        assert_eq!(cx.frozen_passes(), before + 1, "phase 1 counted base's promise only: the clear is noted");
        cx.collect();
        assert!(cx.finalizers_pending(), "the cycle died, and the child with it");
        cx.check_frozen();
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// A frozen object keeps its reference count, and the counts go on as with
/// the freeze off (docs/ledger/g3/2026-12-03-h-frozen-counts.md): the same
/// counts, read on an isolate with the freeze and on one without, through
/// the freeze, a second binding (the global environment's), its removal and GNU R's
/// `MARK_NOT_MUTABLE`. (Until then the freeze set the count to the
/// maximum, so a value base binds once read as shared, and `comment<-`
/// wrote into a copy where GNU R writes into it: tests/rt/memory/
/// freeze-counts.R.)
#[test]
#[cfg(not(miri))]
fn a_frozen_object_is_counted_as_with_the_freeze_off() {
    fn run(freeze: bool) -> Option<Vec<u16>> {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        if freeze && !freeze_on(cx) {
            // (ROBIGO_GC_MOVE's modes leave the freeze off)
            return None;
        }
        if !freeze {
            cx.set_freeze_enabled(false);
        }
        let mut counts = Vec::new();
        cx.scope(|cx, s| {
            let base = s.root(cx, cx.base_env());
            let global = s.root(cx, cx.global_env());
            let sym = cx.install_rooted(s, b"freeze_counts_value")?;
            let sym2 = cx.install_rooted(s, b"freeze_counts_alias")?;
            let v = s.root(cx, cx.alloc_copy(&[1.0, 2.0]).unwrap().finish());
            cx.define_var(sym, v, base)?;
            counts.push(v.bind(cx).refcnt());
            freeze_now(cx);
            assert_eq!(cx.is_frozen(v.bind(cx)), freeze, "base's value is frozen with the freeze on");
            counts.push(v.bind(cx).refcnt());
            // a second binding, the session's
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
    assert_eq!(on, off, "the counts with the freeze on and off");
    assert_eq!(on, [1, 1, 2, 1, 1, u16::MAX], "one binding, two, one, MARK_NOT_MUTABLE");
}

/// A frozen promise whose PRENV is a frozen frame, reachable from base only
/// through an uncounted edge (a NO_TRACKREFS cell, as GNU R's
/// `DISABLE_REFCNT`): its count after the freeze is 0, so the one counted
/// holder a test gives it makes it 1. Its code is a symbol and its value
/// R_UnboundValue (immortal), so clearing it removes one frozen edge, PRENV.
/// Returns the promise and the frame, rooted.
fn frozen_promise_held_uncounted<'s>(
    cx: &mut crate::Cx,
    s: crate::Scope<'s>,
    name: &[u8],
) -> RResult<(crate::Root<'s>, crate::Root<'s>)> {
    let base = s.root(cx, cx.base_env());
    let o = s.out(cx);
    let frame = o.root();
    cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
    let code = cx.install(b"freeze_test_promise_code").expect("room");
    let p = s.root(cx, cx.mk_promise(code.as_ref(), frame.bind(cx)).expect("room"));
    let holder = s.root(cx, cx.cons(cx.nil(), p.bind(cx)).expect("room"));
    cx.disable_binding_refcnt(holder);
    let sym = cx.install_rooted(s, name)?;
    cx.define_var(sym, holder, base)?;
    freeze_now(cx);
    assert!(cx.is_frozen(p.bind(cx)) && cx.is_frozen(frame.bind(cx)));
    assert_eq!(p.bind(cx).refcnt(), 0, "held by the uncounted cell only");
    Ok((p, frame))
}

/// After the PRENV clear of a frozen promise, the next collection's pass
/// thaws the frame (held by a Rust root, not by a freeze root), and the
/// promise, still reached through its uncounted cell, stays frozen. Only
/// the clear can have queued the pass.
fn assert_prenv_clear_noted(cx: &mut crate::Cx, p: crate::Root<'_>, frame: crate::Root<'_>, before: u64) {
    let nil = cx.nil().sexp();
    // SAFETY: a rooted promise of this isolate.
    unsafe { assert_eq!(p.bind(cx).sexp().tag(), nil, "PRENV cleared") };
    assert!(cx.is_frozen(frame.bind(cx)), "still frozen until the pass");
    cx.collect();
    assert_eq!(cx.frozen_passes(), before + 1, "the clear of the frozen PRENV edge is noted");
    assert!(!cx.is_frozen(frame.bind(cx)), "the pass thawed the frame");
    assert!(cx.is_frozen(p.bind(cx)), "the promise is still reached");
    cx.check_frozen();
}

/// Sol's PR (i) code review, finding 6 (r2 finding 3): with frozen objects
/// counted, a frozen promise that only an argument list holds reads 1, so
/// GNU R's `unpromiseArgs` now clears it (until 2026-12-03 its count was the
/// maximum and nothing cleared it). The clear writes through the barrier:
/// the frame its PRENV held is unreachable from the frozen set after it,
/// and the next pass thaws it.
#[test]
#[cfg(not(miri))]
fn unpromise_args_clears_a_frozen_promise_at_count_one() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let (p, frame) = frozen_promise_held_uncounted(cx, s, b"freeze_test_unpromise_holder")?;
        // the argument list, made after the freeze: ordinary, p's one count
        let args = s.root(cx, cx.cons(p.bind(cx), cx.nil()).expect("room"));
        assert_eq!(p.bind(cx).refcnt(), 1);
        cx.collect();
        let before = cx.frozen_passes();
        cx.unpromise_args(args);
        // SAFETY: a rooted list of this isolate.
        unsafe { assert_eq!(args.bind(cx).sexp().car(), cx.nil().sexp(), "the list dropped the promise") };
        assert_eq!(p.bind(cx).refcnt(), 0, "and its count");
        assert_prenv_clear_noted(cx, p, frame, before);
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}

/// Sol's PR (i) code review r2, finding 2: a closure frame made after the
/// boot can bind a frozen value. `R_CleanupEnvir` releases a promise only
/// that frame holds (count 1), through the barrier, as `unpromiseArgs` does.
#[test]
#[cfg(not(miri))]
fn cleanup_envir_clears_a_frozen_promise_at_count_one() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    if !freeze_on(cx) {
        return;
    }
    cx.scope(|cx, s| {
        let (p, frame) = frozen_promise_held_uncounted(cx, s, b"freeze_test_cleanup_holder")?;
        let a = cx.install(b"freeze_test_cleanup_a").expect("room");
        let shape = s.root(cx, cx.new_shape(&[a]).expect("room"));
        let g = s.root(cx, cx.global_env());
        let o = s.out(cx);
        let call = o.root();
        cx.new_closure_frame(shape, g, g, &[crate::SlotInit::Value(p)], o)?;
        assert_eq!(p.bind(cx).refcnt(), 1, "the call's frame's binding");
        cx.collect();
        let before = cx.frozen_passes();
        cx.cleanup_envir(call, None);
        assert_eq!(p.bind(cx).refcnt(), 0, "the binding dropped it");
        assert_prenv_clear_noted(cx, p, frame, before);
        Ok::<(), crate::RError>(())
    })
    .unwrap();
}
