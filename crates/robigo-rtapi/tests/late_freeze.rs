//! The late freeze in a session with base started GNU R's way
//! (docs/ledger/g3/2026-12-04-h-late-freeze.md; robigo-heap's
//! `Core::freeze_late`): a value base's lazy-load database returns
//! (`lazyLoadDBfetch`, which registers it) and a frozen base promise holds
//! freezes at the next collection, with what it reaches, and stays ordinary
//! with `ROBIGO_GC_LATE_FREEZE=0` or the freeze off. Package C code
//! (`tests/support/capi_test.c`) through `.Call`, with moving off:
//! - a native's store into a C API symbol slot is an ordinary root write;
//! - a writable `DATAPTR` keeps a fetched list ordinary before its
//!   promotion, and after it thaws it, with C's raw store traced;
//! - `SET_VECTOR_ELT` of a session vector into a fetched list freezes it
//!   with its count unchanged, and replacing it thaws it.
//!
//! Each test runs in a child of its own (`common::booted`), with the
//! collector's modes set by the test: a collection at every allocation
//! (gctorture) would promote a value before the test sees it ordinary.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]
#![allow(clippy::undocumented_unsafe_blocks)]

mod common;
use common::*;
use robigo_rt::Profile;
use robigo_rtcore::types::PROMSXP;
use robigo_rtcore::{Cx, Root, Scope, View};

/// `R_DeviceSymbol`'s index among the C API's symbol slots (robigo_capi.h's
/// `ROBIGO_CAPI_SYMBOLS`; checked by name where it is read).
const DEVICE_SLOT: usize = 8;

/// A session started with the collector's modes `env` and no others: no
/// gctorture, no mover, the freeze on, the late freeze's default, unless
/// `env` sets them.
fn session(env: &[(&str, &str)]) -> Session {
    // SAFETY: the booted child runs this test alone, on its one test
    // thread, before the isolate reads the variables
    unsafe {
        for &k in db_tree::MODE_VARS {
            std::env::remove_var(k);
        }
        for (k, v) in env {
            std::env::set_var(k, v);
        }
    }
    let mut ses = Session::new(Profile::Eval);
    // the boot heap's freeze, at the first collection after the boundary:
    // what is forced before it freezes with the boundary's walk
    ses.cx().collect();
    ses
}

fn r(cx: &mut Cx, src: &str) -> Val {
    run_in(cx, src).unwrap_or_else(|m| panic!("R error: {m}\nin:\n{src}"))
}

/// Base's lazy binding of `name`: its promise, not yet forced.
fn lazy_promise<'s>(cx: &mut Cx, s: Scope<'s>, name: &str) -> Root<'s> {
    let base = s.root(cx, cx.base_env());
    let sym = cx.install_rooted(s, name.as_bytes()).unwrap_or_else(|e| panic!("install {name:?}: {e:?}"));
    let o = s.out(cx);
    let p = o.root();
    cx.find_var_in_frame3(base, sym, true, o).unwrap_or_else(|e| panic!("find {name:?} in base: {e:?}"));
    assert_eq!(p.bind(cx).sexptype(), PROMSXP, "{name}: base binds a promise");
    let o = s.out(cx);
    assert!(
        !cx.promise_value(p, o).unwrap_or_else(|e| panic!("promise_value({name:?}): {e:?}")),
        "{name}: not forced by the start"
    );
    p
}

/// The value of the forced promise `p` bound to `name`.
fn value_of<'s>(cx: &mut Cx, s: Scope<'s>, p: Root<'_>, name: &str) -> Root<'s> {
    let o = s.out(cx);
    let v = o.root();
    assert!(
        cx.promise_value(p, o).unwrap_or_else(|e| panic!("promise_value({name:?}) on forced promise: {e:?}")),
        "{name}: forced"
    );
    v
}

/// The global environment's binding of `name`.
fn global<'s>(cx: &mut Cx, s: Scope<'s>, name: &str) -> Root<'s> {
    let g = s.root(cx, cx.global_env());
    let sym = cx.install_rooted(s, name.as_bytes()).unwrap_or_else(|e| panic!("install {name:?}: {e:?}"));
    let o = s.out(cx);
    let x = o.root();
    cx.find_var_in_frame3(g, sym, true, o).unwrap_or_else(|e| panic!("find {name:?} in globalenv: {e:?}"));
    x
}

/// A list read from a lazy-load database of the test's own
/// (`lazyLoadDBfetch`, which registers it), stored into base's unforced
/// promise of `name` as a force stores its value: `SET_PRVALUE` through the
/// barrier, which queues the frozen promise. (No lazy base binding is a list
/// once the session has started: base's are closures, character vectors
/// and doubles.) The promise and the list.
fn fetched_list<'s>(cx: &mut Cx, s: Scope<'s>, name: &str, list: &str) -> (Root<'s>, Root<'s>) {
    let fetch = format!(
        "local({{ f <- tempfile(); k <- .Internal(lazyLoadDBinsertValue({list}, f, FALSE, TRUE, NULL)); \
         .fetched <<- lazyLoadDBfetch(k, f, TRUE, NULL) }})"
    );
    // (once before: base's closures it calls are fetched and stored then)
    r(cx, &fetch);
    r(cx, "rm(.fetched)");
    let p = lazy_promise(cx, s, name);
    assert!(cx.is_frozen(p.bind(cx)), "{name}: frozen at the boundary");
    let late = cx.late_freeze_enabled() as u64;
    let before = cx.late_freeze_stats();
    r(cx, &fetch);
    let v = global(cx, s, ".fetched");
    r(cx, "rm(.fetched)");
    let st = cx.late_freeze_stats();
    assert_eq!((st.registrations - before.registrations, st.queued - before.queued), (late, 0), "registered");
    cx.set_promise_value(p, v);
    assert_eq!(cx.late_freeze_stats().queued - before.queued, late, "queued");
    (p, v)
}

/// The positive promotion (Sol r4 finding 6): a real fetch of base's
/// database (a closure) is ordinary until the collection after it and
/// frozen right after it, with its formals; `ROBIGO_GC_LATE_FREEZE=0`
/// alone leaves it ordinary and registers nothing. The reader's
/// registration, the store into the frozen promise and the collector
/// together.
#[test]
fn a_fetched_base_value_freezes_at_the_next_collection_unless_switched_off() {
    booted(|| {
        for late in [true, false] {
            let mut ses = session(if late { &[] } else { &[("ROBIGO_GC_LATE_FREEZE", "0")] });
            let cx = ses.cx();
            assert!(cx.freeze_enabled());
            assert_eq!(cx.late_freeze_enabled(), late);
            cx.scope(|cx, s| {
                let p = lazy_promise(cx, s, "bitwAnd");
                assert!(cx.is_frozen(p.bind(cx)), "base's promise froze at the boundary");
                let before = cx.late_freeze_stats();
                r(cx, "invisible(bitwAnd)");
                let v = value_of(cx, s, p, "bitwAnd");
                let View::Closure(c) = v.bind(cx).view() else { panic!("bitwAnd is a closure") };
                let formals = s.root(cx, c.formals());
                let st = cx.late_freeze_stats();
                assert_eq!(st.registrations - before.registrations, late as u64, "late {late}: the fetch registered");
                assert_eq!(st.queued - before.queued, late as u64, "late {late}: the promise's store queued");
                assert_eq!(st.batches, before.batches, "no collection since the fetch");
                assert!(!cx.is_frozen(v.bind(cx)), "ordinary until the collection");
                cx.collect();
                assert_eq!(cx.is_frozen(v.bind(cx)), late, "late {late}: frozen right after it");
                assert_eq!(cx.is_frozen(formals.bind(cx)), late, "late {late}: with its formals");
                let st = cx.late_freeze_stats();
                assert_eq!(st.batches - before.batches, late as u64, "late {late}: one batch");
                cx.check_frozen();
            });
            drop(ses);
        }
    });
}

/// A fetch whose stream names an environment that a reference callback
/// resolves to something else registers nothing: the persistence hook
/// (`PERSISTSXP`) and the namespace lookup (`..getNamespace`, a registry
/// entry that is not an environment). The same fetches with environments
/// register their values.
#[test]
fn a_fetch_whose_reference_callback_returns_no_environment_registers_nothing() {
    booted(|| {
        let mut ses = session(&[]);
        let cx = ses.cx();
        r(
            cx,
            r#"f1 <- tempfile(); f2 <- tempfile(); f3 <- tempfile()
e0 <- new.env()
k1 <- .Internal(lazyLoadDBinsertValue(list(1, e0), f1, FALSE, TRUE, function(e) if (identical(e, e0)) "e0" else NULL))
fake <- function(name) { ns <- new.env(); ns$.__NAMESPACE__. <- new.env(); ns$.__NAMESPACE__.$spec <- c(name = name, version = "1.0"); ns }
k2 <- .Internal(lazyLoadDBinsertValue(list(2, fake("latefreezeA")), f2, FALSE, TRUE, NULL))
k3 <- .Internal(lazyLoadDBinsertValue(list(3, fake("latefreezeB")), f3, FALSE, TRUE, NULL))
invisible(.Internal(registerNamespace("latefreezeA", 42)))
invisible(.Internal(registerNamespace("latefreezeB", new.env())))"#,
        );
        let mut fetch = |src: &str| {
            let n = cx.late_freeze_stats().registrations;
            let v = r(cx, src);
            (cx.late_freeze_stats().registrations - n, v)
        };
        let env = fetch("v <- lazyLoadDBfetch(k1, f1, TRUE, function(n) new.env()); is.environment(v[[2]])");
        assert_eq!(env, (1, Val::Lgl(vec![1])), "a hook's environment");
        let other = fetch("v <- lazyLoadDBfetch(k1, f1, TRUE, function(n) 42); v[[2]]");
        assert_eq!(other, (0, Val::Real(vec![42.0])), "a hook's number");
        let other = fetch("v <- lazyLoadDBfetch(k2, f2, TRUE, NULL); v[[2]]");
        assert_eq!(other, (0, Val::Real(vec![42.0])), "a registry entry that is a number");
        let env = fetch("v <- lazyLoadDBfetch(k3, f3, TRUE, NULL); is.environment(v[[2]])");
        assert_eq!(env, (1, Val::Lgl(vec![1])), "a registry entry that is an environment");
    });
}

/// The freeze off, a mover on (§7): a fetched value is ordinary and moves,
/// with nothing registered and nothing late-frozen.
#[test]
fn with_the_freeze_off_a_fetched_value_moves_and_nothing_registers() {
    booted(|| {
        let mut ses = session(&[("ROBIGO_GC_FREEZE", "0"), ("ROBIGO_GC_MOVE", "1")]);
        let cx = ses.cx();
        assert!(!cx.freeze_enabled() && !cx.late_freeze_enabled());
        cx.scope(|cx, s| {
            let p = lazy_promise(cx, s, "bitwAnd");
            r(cx, "invisible(bitwAnd)");
            let v = value_of(cx, s, p, "bitwAnd");
            let View::Closure(c) = v.bind(cx).view() else { panic!("bitwAnd is a closure") };
            let formals = s.root(cx, c.formals());
            let at = formals.bind(cx).sexp();
            cx.collect();
            assert_ne!(formals.bind(cx).sexp(), at, "the formals moved");
            assert!(!cx.is_frozen(v.bind(cx)));
            assert_eq!(r(cx, "names(formals(bitwAnd))"), Val::Str(vec!["a".into(), "b".into()]));
            let st = cx.late_freeze_stats();
            assert_eq!((st.registrations, st.queued, st.batches, st.frozen), (0, 0, 0, 0));
        });
    });
}

/// A native's store into a C API symbol slot (`R_DeviceSymbol`, which
/// robigo-rt's own code never reads back) is an ordinary root write (§3):
/// overwriting the slot's original notes nothing; the stored closure
/// late-freezes through its base binding; rebinding that binding cuts the
/// frozen path, and the next pass thaws the closure, which lives on through
/// the slot. Once the counters show the thaw and nothing on the Rust side
/// holds it, a weak reference keyed on its compiled body (only the closure
/// reaches it) watches it: a collection with the slot still set keeps it
/// (the slot alone holds the thawed closure); with the slot's original
/// back, it dies.
#[test]
fn a_closure_a_native_stored_in_a_symbol_slot_thaws_at_a_cut_and_dies_after_the_restore() {
    booted(|| {
        let mut ses = session(&[]);
        let cx = ses.cx();
        let orig = cx.capi_symbol(DEVICE_SLOT).sexp();
        let View::Sym(sym) = cx.capi_symbol(DEVICE_SLOT).view() else { panic!("R_DeviceSymbol's slot holds a symbol") };
        assert_eq!(sym.name(cx).bytes(), b".Device");
        cx.scope(|cx, s| {
            let p = lazy_promise(cx, s, "bitwAnd");
            let passes = cx.frozen_passes();
            let batches = cx.late_freeze_stats().batches;
            r(cx, ".Call(\"rt_slot_store\", bitwAnd)");
            let v = value_of(cx, s, p, "bitwAnd");
            assert_eq!(cx.capi_symbol(DEVICE_SLOT).sexp(), v.bind(cx).sexp(), "the slot holds the closure");
            cx.collect();
            assert!(cx.is_frozen(v.bind(cx)), "late-frozen through its binding");
            assert_eq!(cx.late_freeze_stats().batches, batches + 1, "by the late step");
            assert_eq!(cx.frozen_passes(), passes, "overwriting the slot's original noted nothing");
            r(cx, "unlockBinding(\"bitwAnd\", baseenv()); assign(\"bitwAnd\", NULL, envir = baseenv())");
            cx.collect();
            assert_eq!(cx.frozen_passes(), passes + 1, "the cut noted, a pass ran");
            assert!(!cx.is_frozen(v.bind(cx)), "the pass thawed the closure");
            assert_eq!(cx.capi_symbol(DEVICE_SLOT).sexp(), v.bind(cx).sexp(), "the slot still holds it");
            cx.check_frozen();
        });
        assert_eq!(r(cx, ".Call(\"rt_slot_watch\")"), Val::Lgl(vec![1]), "base's bitwAnd is compiled");
        // (`gc()`: the collection readies a dead key's reference, and the
        // pending finalizers' run after it clears the key, as GNU R's do_gc)
        r(cx, "invisible(gc())");
        assert_eq!(r(cx, ".Call(\"rt_slot_watched_dead\")"), Val::Lgl(vec![0]), "the slot keeps the closure");
        cx.check_frozen();
        r(cx, ".Call(\"rt_slot_restore\")");
        assert_eq!(cx.capi_symbol(DEVICE_SLOT).sexp(), orig);
        r(cx, "invisible(gc())");
        assert_eq!(r(cx, ".Call(\"rt_slot_watched_dead\")"), Val::Lgl(vec![1]), "the closure died");
        r(cx, ".Call(\"rt_slot_unwatch\")");
        cx.check_frozen();
    });
}

/// C's writable `DATAPTR` of a fetched character vector (a real force of
/// base's `month.name`) before its collection marks it C's, moving off too,
/// so the late step leaves it ordinary and logs its promise (§6).
#[test]
fn dataptr_before_the_promotion_keeps_a_fetched_value_ordinary() {
    booted(|| {
        let mut ses = session(&[]);
        let cx = ses.cx();
        cx.scope(|cx, s| {
            let p = lazy_promise(cx, s, "month.name");
            let before = cx.late_freeze_stats();
            r(cx, ".Call(\"rt_dataptr_touch\", month.name)");
            let v = value_of(cx, s, p, "month.name");
            let st = cx.late_freeze_stats();
            assert_eq!((st.registrations - before.registrations, st.queued - before.queued), (1, 1));
            cx.collect();
            let st = cx.late_freeze_stats();
            assert_eq!((st.batches - before.batches, st.frozen - before.frozen), (1, 0), "the batch froze nothing");
            assert!(!cx.is_frozen(v.bind(cx)) && cx.is_frozen(p.bind(cx)));
            cx.check_frozen();
        });
    });
}

/// C's writable `DATAPTR` of a late-frozen list queues its thaw (§6): a raw
/// store then puts a new element in it, that element's only strong edge;
/// the next collection thaws the list and traces the element, which lives:
/// a weak reference keyed on it stays set through R's `gc()` (the
/// collector's view, Sol code r2 finding 4), and its value reads back.
#[test]
fn dataptr_after_the_promotion_thaws_the_list_and_its_raw_store_is_traced() {
    booted(|| {
        let mut ses = session(&[]);
        let cx = ses.cx();
        cx.scope(|cx, s| {
            let (_, v) = fetched_list(cx, s, "month.abb", "list(1, 2)");
            cx.collect();
            assert!(cx.is_frozen(v.bind(cx)), "late-frozen");
            let passes = cx.frozen_passes();
            r(cx, ".Call(\"rt_dataptr_write_fresh\", month.abb, 42.5)");
            cx.collect();
            assert_eq!(cx.frozen_passes(), passes + 1, "the queued thaw's pass");
            assert!(!cx.is_frozen(v.bind(cx)), "thawed");
            cx.check_frozen();
            r(cx, "invisible(gc())");
            assert_eq!(r(cx, ".Call(\"rt_dataptr_fresh_dead\")"), Val::Lgl(vec![0]), "the new element lived");
            assert_eq!(r(cx, ".Call(\"rt_extptr_prot\", month.abb[[1]])"), Val::Real(vec![42.5]));
        });
    });
}

/// `SET_VECTOR_ELT` of a session vector into a fetched list before the
/// collection (§6): the vector freezes with the list, its count the one it
/// has with the late freeze off; replacing it notes the cut, and the next
/// pass thaws it.
#[test]
fn a_session_vector_set_into_a_fetched_list_freezes_with_its_count_and_thaws_when_replaced() {
    booted(|| {
        let mut counts = Vec::new();
        for late in [true, false] {
            let mut ses = session(if late { &[] } else { &[("ROBIGO_GC_LATE_FREEZE", "0")] });
            let cx = ses.cx();
            r(cx, "x <- c(1.5, 2.5)");
            cx.scope(|cx, s| {
                let (_, v) = fetched_list(cx, s, "month.abb", "list(1, 2)");
                r(cx, ".Call(\"rt_set_first\", month.abb, x)");
                let x = global(cx, s, "x");
                let mut c = vec![x.bind(cx).refcnt()];
                cx.collect();
                assert_eq!(cx.is_frozen(v.bind(cx)), late, "late {late}: the list");
                assert_eq!(cx.is_frozen(x.bind(cx)), late, "late {late}: the vector");
                c.push(x.bind(cx).refcnt());
                let passes = cx.frozen_passes();
                r(cx, ".Call(\"rt_set_first\", month.abb, NULL)");
                c.push(x.bind(cx).refcnt());
                cx.collect();
                assert_eq!(cx.frozen_passes() - passes, late as u64, "late {late}: the replacement's pass");
                assert!(!cx.is_frozen(x.bind(cx)), "late {late}: ordinary after it");
                assert!(cx.is_frozen(v.bind(cx)) == late, "late {late}: the list stays");
                c.push(x.bind(cx).refcnt());
                cx.check_frozen();
                counts.push(c);
            });
            drop(ses);
        }
        assert_eq!(counts[0], counts[1], "the counts with the late freeze on and off");
        assert_eq!(counts[0], [2, 2, 1, 1], "the binding's and the list's, then the binding's");
    });
}
