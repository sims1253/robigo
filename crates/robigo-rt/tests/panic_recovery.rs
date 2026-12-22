//! Deterministic fault-injection panic recovery and isolate health tests (`#1276`).
//!
//! Verifies:
//! 1. Recoverable evaluation panics roll back `PendingExits`, `PPACCT`,
//!    `RCNTXT` globals, `ValueStack` top, active sinks (`sink()` /
//!    `with_output_to`), and `RtState` transient flags without rolling back
//!    monotonic `scope_serial`, leaving the isolate `Healthy` for subsequent
//!    promise re-force, GC, and finalizers (preserving `#1282`).
//! 2. Unrecoverable heap collection panics promote `IsolateHealth::Poisoned`,
//!    refuse reuse and start-image snapshotting, and allow clean `Drop`.

mod common;

use robigo_rt::Profile;
use robigo_rtcore::{
    Console, Exit, ExitKind, IsolateHealth, NumericPolicy, Options, OwnedIsolate, Ref, SnapshotError,
    TransactionalPanic,
};

#[test]
fn recoverable_eval_panic_rolls_back_state_and_keeps_scope_serial_monotonic() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Eval));
    let (console, out_buf, _err_buf) = Console::capture();
    cx.replace_console(console);

    let serial_before = cx.scope_serial();

    let outcome = cx.run_transactional(|cx| {
        cx.scope(|cx, s| {
            // Mutate PPACCT, bc_activation, eval_depth, PendingExits, and sinks.
            cx.with_pp_excess(7, |cx| {
                cx.bc_activation(true, |cx| {
                    let _d = cx.eval_depth_enter().unwrap();
                    let _err = cx.exit(Exit::new(ExitKind::Error));
                    assert_eq!(cx.pending_exits(), 1);
                    // Divert output to an active sink (stdout -> stderr connection 2).
                    s.capture(cx, |cx, out| {
                        let two = s.root(cx, cx.alloc_copy(&[2i32]).unwrap().finish());
                        let f = s.root(cx, cx.alloc_copy(&[0i32]).unwrap().finish());
                        let args = s.args(cx, &[two.bind(cx), f.bind(cx), f.bind(cx), f.bind(cx)], None);
                        let call = s.root(cx, cx.nil());
                        let env = s.root(cx, cx.global_env());
                        robigo_rt::connections::do_sink(cx, call, args, env, out)
                    })
                    .expect("sink(2) must install an active output sink");
                    // Open an inner scope to advance monotonic `scope_serial`.
                    cx.scope(|_cx, _inner| {
                        panic!("fault-injected recoverable eval panic");
                    });
                });
            });
        });
    });

    match outcome {
        Err(TransactionalPanic::Recovered(msg)) => {
            assert!(msg.contains("fault-injected recoverable eval panic"), "unexpected message: {msg}");
        }
        other => panic!("expected Recovered panic, got {other:?}"),
    }

    // Isolate remains Healthy, all evaluation state rolled back, scope_serial monotonic!
    assert_eq!(cx.health(), IsolateHealth::Healthy);
    assert_eq!(cx.pending_exits(), 0, "PendingExits must be rolled back");
    assert_eq!(cx.pp_excess(), 0, "PPACCT pp_excess must be rolled back");
    assert_eq!(cx.eval_depth(), 0, "eval_depth must be rolled back");
    assert!(
        cx.scope_serial() > serial_before,
        "monotonic scope_serial must NOT be rolled back ({} <= {serial_before})",
        cx.scope_serial()
    );

    // Output sink was rolled back so Rprintf writes to console again.
    cx.rprintf(b"after-panic-ok");
    assert_eq!(out_buf.take(), b"after-panic-ok");

    // Subsequent GC and finalizer execution succeed cleanly.
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let e = s.capture(cx, |cx, out| cx.build(out, |cx| cx.new_env(global.bind(cx), true, 4))).unwrap();
        let parsed = s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, "function(x) fin_ran <<- 42L", out)).unwrap();
        let expr = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let fun = s.capture(cx, |cx, out| robigo_rt::eval::eval(cx, expr, global, out)).unwrap();
        robigo_rt::fin::register_finalizer(cx, e, fun, false).unwrap();
    });
    // `e` is now unreachable: GC + run_pending_finalizers must run the finalizer cleanly.
    robigo_rt::fin::gc(cx);
    cx.scope(|cx, s| {
        let sym = cx.install_rooted(s, b"fin_ran").unwrap();
        let global = s.root(cx, cx.global_env());
        let v = s.capture(cx, |cx, out| cx.find_var_in_frame3(global, sym, true, out)).unwrap();
        assert_eq!(v.bind(cx).as_vector::<i32>().unwrap().get(0), 42, "finalizer must run after recoverable panic");
    });
}

#[test]
fn recoverable_panic_inside_promise_allows_subsequent_reforce_and_preserves_oom_no_mid_alloc_finalizer() {
    let mut iso = OwnedIsolate::with_options(Options { max_vsize: Some(64 * 1024 * 1024), ..Options::default() });
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Eval));

    // Create a promise whose first force panics via a temporary panicking eval hook,
    // exercising `PendingPromiseForce`'s Drop guard + `EvalCheckpoint` rollback.
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let parsed = s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, "10L + 32L", out)).unwrap();
        let expr = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let prom = s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_promise(expr.bind(cx), global.bind(cx)))).unwrap();

        let saved_hooks = cx.hooks();
        let outcome = cx.run_transactional(|cx| {
            let mut h = saved_hooks;
            h.eval = |_cx, _expr, _env, _out| panic!("fault-injected promise eval panic");
            cx.install_hooks(h);
            let out = s.out(cx);
            let _ = cx.force_promise(prom, out);
        });
        cx.install_hooks(saved_hooks);
        assert!(matches!(outcome, Err(TransactionalPanic::Recovered(_))));
        assert_eq!(cx.health(), IsolateHealth::Healthy);

        // Re-forcing the interrupted promise must succeed (returns 42L, not "recursive default argument reference").
        let val = s.capture(cx, |cx, out| cx.force_promise(prom, out)).expect("promise re-force after panic");
        assert_eq!(val.bind(cx).as_vector::<i32>().unwrap().get(0), 42);
    });

    // Preserve #1282: an OOM allocation failure must NOT run pending finalizers mid-allocation.
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let parsed =
            s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, "function(x) oom_fin_ran <<- TRUE", out)).unwrap();
        let expr = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let fun = s.capture(cx, |cx, out| robigo_rt::eval::eval(cx, expr, global, out)).unwrap();
        cx.scope(|cx, inner| {
            let dead = inner.capture(cx, |cx, out| cx.build(out, |cx| cx.new_env(global.bind(cx), true, 4))).unwrap();
            robigo_rt::fin::register_finalizer(cx, dead, fun, false).unwrap();
        });
        // Trigger OOM by requesting a vector past `max_vsize` (64 MiB).
        let oom_err = cx.alloc_rooted::<f64>(16 * 1024 * 1024).err().expect("expected OOM refusal past max_vsize");
        cx.resolve_exit(oom_err, None);
        // Finalizer must NOT have executed during OOM handling (#1282)!
        let sym = cx.install_rooted(s, b"oom_fin_ran").unwrap();
        let found = s.capture(cx, |cx, out| cx.find_var_in_frame3(global, sym, true, out)).unwrap();
        assert_eq!(found.bind(cx), cx.unbound(), "OOM must not run pending finalizers mid-allocation (#1282)");
        // Now explicit finalizer pass runs it cleanly.
        robigo_rt::fin::run_pending_finalizers(cx);
        let found_after = s.capture(cx, |cx, out| cx.find_var_in_frame3(global, sym, true, out)).unwrap();
        assert_eq!(found_after.bind(cx).as_vector::<robigo_rtcore::Lgl>().unwrap().get(0).0, 1);
    });
}

#[test]
fn heap_collection_panic_poisons_isolate_prevents_reuse_and_drops_cleanly() {
    let mut iso = OwnedIsolate::new();
    {
        let cx = iso.cx();
        robigo_rt::install_with(cx, Some(Profile::Eval));
        assert_eq!(cx.health(), IsolateHealth::Healthy);

        // Arm deterministic fault injection so the next GC panics mid-collection.
        cx.set_fault_panic_on_collect(true);
        let outcome = cx.run_transactional(|cx| {
            cx.collect();
        });
        match outcome {
            Err(TransactionalPanic::Poisoned { reason, message }) => {
                assert_eq!(reason, "heap collection panicked");
                assert!(message.contains("fault-injected panic during GC collection"), "unexpected: {message}");
            }
            other => panic!("expected Poisoned panic, got {other:?}"),
        }

        // Isolate is now Poisoned and refuses further transactional runs or snapshotting.
        assert_eq!(cx.health(), IsolateHealth::Poisoned);
        assert!(cx.is_poisoned());
        let again = cx.run_transactional(|_cx| 123);
        assert!(matches!(again, Err(TransactionalPanic::Poisoned { .. })));

        let snap = cx.snapshot_image(
            &robigo_heap::image::Spec {
                base: 0x1000_0000,
                span: 64 * 1024 * 1024,
                build_id: [0; 32],
                key: [0; 16],
                numeric: NumericPolicy::Exact,
            },
            &robigo_heap::image::RebuiltAdmit::default(),
            &[],
            b"",
            |_, _| {},
        );
        assert_eq!(snap, Err(SnapshotError::Poisoned("heap collection panicked")));
    }

    // OwnedIsolate also observes Poisoned and refuses `cx()` / `try_cx()`.
    assert_eq!(iso.health(), IsolateHealth::Poisoned);
    assert!(iso.is_poisoned());
    assert!(iso.try_cx().is_err());
    let reuse = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = iso.cx();
    }));
    assert!(reuse.is_err(), "OwnedIsolate::cx() must refuse reuse once poisoned");

    // Dropping the poisoned isolate must succeed cleanly!
    drop(iso);
}

#[test]
fn interactive_repl_converts_recoverable_panic_to_r_error_and_continues() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static PANIC_ONCE: AtomicBool = AtomicBool::new(false);
    static mut SAVED_EVAL: Option<
        fn(
            &mut robigo_rtcore::Cx,
            robigo_rtcore::Root<'_>,
            robigo_rtcore::Root<'_>,
            robigo_rtcore::Out<'_>,
        ) -> robigo_rtcore::RResult<()>,
    > = None;

    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    robigo_rt::install_with(cx, Some(Profile::Eval));
    robigo_rtbuiltins::sysutils::set_interactive(cx, true);
    let (console, out_buf, err_buf) = Console::capture();
    cx.replace_console(console);

    // Bind a promise `p` in `.GlobalEnv` so evaluating `p` invokes `cx.force_promise` -> `hooks().eval`.
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let parsed = s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, "99L", out)).unwrap();
        let expr = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let prom = s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_promise(expr.bind(cx), global.bind(cx)))).unwrap();
        let sym = cx.install_rooted(s, b"p").unwrap();
        cx.define_var(sym, prom, global).unwrap();
    });
    let _ = out_buf.take();
    let _ = err_buf.take();

    let saved = cx.hooks();
    PANIC_ONCE.store(true, Ordering::SeqCst);
    #[allow(unsafe_code)]
    // SAFETY: single-threaded test; `SAVED_EVAL` is initialized before hook use.
    unsafe {
        SAVED_EVAL = Some(saved.eval);
    }
    let mut hooked = saved;
    hooked.eval = |cx, expr, env, out| {
        if PANIC_ONCE.swap(false, Ordering::SeqCst) {
            panic!("fault-injected interactive repl panic");
        }
        #[allow(unsafe_code)]
        // SAFETY: `SAVED_EVAL` was set above and remains valid throughout this call.
        let orig = unsafe { SAVED_EVAL.expect("saved eval hook") };
        orig(cx, expr, env, out)
    };
    cx.install_hooks(hooked);

    let mut input = robigo_rt::repl::Input::Bytes(b"p\n20L + 22L\n");
    let ok = robigo_rt::repl::run_console(cx, &mut input);
    cx.install_hooks(saved);

    let stdout = String::from_utf8_lossy(&out_buf.take()).into_owned();
    let stderr = String::from_utf8_lossy(&err_buf.take()).into_owned();
    assert!(ok, "interactive REPL should recover from panic and reach EOF; stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(cx.health(), IsolateHealth::Healthy);
    assert!(
        stderr.contains("robigo internal panic (recovered): fault-injected interactive repl panic"),
        "stderr:\n{stderr}"
    );
    assert!(stdout.contains("[1] 42"), "subsequent statement must run cleanly; stdout:\n{stdout}");
}

#[test]
fn interactive_repl_stops_and_drops_cleanly_when_poisoned() {
    let mut iso = OwnedIsolate::new();
    {
        let cx = iso.cx();
        robigo_rt::install_with(cx, Some(Profile::Eval));
        robigo_rtbuiltins::sysutils::set_interactive(cx, true);
        let (console, out_buf, _err_buf) = Console::capture();
        cx.replace_console(console);

        cx.scope(|cx, s| {
            let global = s.root(cx, cx.global_env());
            let parsed = s.capture(cx, |cx, out| robigo_rt::lower::parse(cx, "99L", out)).unwrap();
            let expr = s.root(cx, parsed.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
            let prom =
                s.capture(cx, |cx, out| cx.build(out, |cx| cx.mk_promise(expr.bind(cx), global.bind(cx)))).unwrap();
            let sym = cx.install_rooted(s, b"p").unwrap();
            cx.define_var(sym, prom, global).unwrap();
        });
        let _ = out_buf.take();

        let saved = cx.hooks();
        let mut hooked = saved;
        hooked.eval = |cx, _expr, _env, _out| {
            cx.set_fault_panic_on_collect(true);
            cx.collect();
            Ok(())
        };
        cx.install_hooks(hooked);

        let mut input = robigo_rt::repl::Input::Bytes(b"p\n20L + 22L\n");
        let ok = robigo_rt::repl::run_console(cx, &mut input);

        assert!(!ok, "poisoned isolate must stop the REPL loop immediately");
        assert_eq!(cx.health(), IsolateHealth::Poisoned);
        let stdout = String::from_utf8_lossy(&out_buf.take()).into_owned();
        assert!(!stdout.contains("[1] 42"), "poisoned isolate must not evaluate subsequent statements: {stdout:?}");
    }
    drop(iso);
}
