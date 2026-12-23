//! Forced-deoptimization oracle and IR verification tests for G8's verified
//! effectful optimizing IR and multi-frame OSR/deoptimization materializer
//! (`#1277`, `docs/g3.md` §9.2–§9.3).

#![cfg(feature = "jit")]

mod common;

use common::*;
use robigo_rt::Profile;
use robigo_rt::native_jit::deopt::MaterializedSlot;
use robigo_rt::native_jit::opt_ir::{
    DeoptState, FrameSnapshot, OptFunction, OptOp, OptSlotValue, OptTerm, OptType, ValueId, VerifyError,
};
use robigo_rt::native_jit::opt_tier::{OptArgInput, compile_opt_closure_for_test, execute_opt_closure};
use robigo_rt::native_jit::{self, Config};
use robigo_rtcore::{Slot, ctxt};
use std::ptr::NonNull;

/// Verify that `OptFunction::verify()` enforces SSA dominance, multi-frame
/// `dst_reg` well-formedness, and the zero-replay effect-ordering invariant.
#[test]
fn opt_ir_verifier_enforces_ssa_dominance_and_zero_replay_effect_ordering() {
    let mut s = Session::new(Profile::Bc);
    let sym_x = s.cx().scope(|cx, sc| cx.install_rooted(sc, b"x").unwrap().bind(cx).sexp());

    // 1. Valid effectful IR: pre_deopt at PC 4, WriteSuperVar at PC 4, post_deopt at PC 5.
    let mut f = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
    let b0 = f.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
    let p0 = f.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
    let pre = f.add_deopt(DeoptState {
        frames: vec![FrameSnapshot {
            code_stamp: 1,
            depth: 0,
            vm_pc: 4,
            dst_reg: None,
            nargs: 1,
            nslots: 2,
            slots: vec![(0, OptSlotValue::Val(p0))],
            regs: vec![],
        }],
        visible: 1,
    });
    let post = f.add_deopt(DeoptState {
        frames: vec![FrameSnapshot {
            code_stamp: 1,
            depth: 0,
            vm_pc: 5,
            dst_reg: None,
            nargs: 1,
            nslots: 2,
            slots: vec![(0, OptSlotValue::Val(p0))],
            regs: vec![],
        }],
        visible: 1,
    });
    f.push_inst(
        b0,
        OptType::Void,
        4,
        0,
        OptOp::WriteSuperVar { sym: sym_x, val: p0, pre_deopt: pre, post_deopt: post },
    );
    f.blocks[b0.0 as usize].term = OptTerm::Return { val: p0, visible: 1 };
    assert_eq!(f.verify(), Ok(()));

    // 2. Effect replay violation: a deopt AFTER WriteSuperVar(pc=4) resuming at pc=4 MUST FAIL!
    let mut bad_replay = f.clone();
    bad_replay.deopts[post.0 as usize].frames[0].vm_pc = 4;
    assert!(
        matches!(
            bad_replay.verify(),
            Err(VerifyError::EffectReplayViolation { frame_depth: 0, effect_pc: 4, resume_pc: 4, .. })
        ),
        "expected EffectReplayViolation, got {:?}",
        bad_replay.verify()
    );

    // 3. Multi-frame invariant: outer frame missing `dst_reg` MUST FAIL!
    let mut bad_outer = f.clone();
    bad_outer.deopts[post.0 as usize].frames.push(FrameSnapshot {
        code_stamp: 2,
        depth: 1,
        vm_pc: 0,
        dst_reg: None,
        nargs: 1,
        nslots: 1,
        slots: vec![],
        regs: vec![],
    });
    assert!(
        matches!(bad_outer.verify(), Err(VerifyError::MissingOuterDstReg { frame_idx: 0, .. })),
        "expected MissingOuterDstReg, got {:?}",
        bad_outer.verify()
    );

    // 4. SSA use-before-def / undefined value MUST FAIL!
    let mut bad_ssa = f.clone();
    bad_ssa.blocks[b0.0 as usize].term = OptTerm::Return { val: ValueId(999), visible: 1 };
    assert!(
        matches!(bad_ssa.verify(), Err(VerifyError::UndefinedValue { val: ValueId(999), .. })),
        "expected UndefinedValue, got {:?}",
        bad_ssa.verify()
    );
}

/// Helper: invoke a compiled `opt_tier` closure on `(fun_name, call_src, args)`
/// and return its evaluated `Val`.
fn run_opt_invocation(
    s: &mut Session,
    fun_name: &str,
    call_src: &str,
    arg_specs: &[(OptType, u64, Option<&str>)],
    force_deopt_step: Option<usize>,
) -> (Val, usize, bool) {
    let mut eligible_steps = 0usize;
    let mut did_deopt = false;
    let val = s.cx().scope(|cx, sc| {
        let g = sc.root(cx, cx.global_env());
        let fsym = cx.install_rooted(sc, fun_name.as_bytes()).unwrap();
        let fun_out = sc.out(cx);
        let fun_root = fun_out.root();
        cx.find_var(fsym, g, fun_out).unwrap();

        // Parse `call_src` into a live `LANGSXP` call expression.
        let call_out = sc.out(cx);
        let call_root = call_out.root();
        {
            let exprs_out = sc.out(cx);
            let exprs_root = exprs_out.root();
            robigo_rt::lower::parse(cx, call_src, exprs_out).unwrap();
            let first = exprs_root.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(0);
            call_out.set(cx, first);
        }

        // Obtain the closure's compiled `Profile::Bc` `Code` object.
        let fun_sexp = fun_root.bind(cx).sexp();
        // SAFETY: `fun_sexp` is a rooted `CLOSXP` already compiled to `Profile::Bc`.
        let code_sexp = unsafe { fun_sexp.aux() };
        let call_sexp = call_root.bind(cx).sexp();

        // Prepare argument inputs (including unforced delayed expressions when provided).
        let mut arg_types = Vec::with_capacity(arg_specs.len());
        let mut arg_inputs = Vec::with_capacity(arg_specs.len());
        for &(ty, raw_bits, delayed_src) in arg_specs {
            arg_types.push(ty);
            let slot_state = if let Some(dsrc) = delayed_src {
                let d_out = sc.out(cx);
                let d_root = d_out.root();
                let ev_out = sc.out(cx);
                let ev_root = ev_out.root();
                robigo_rt::lower::parse(cx, dsrc, ev_out).unwrap();
                let expr = ev_root.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(0);
                d_out.set(cx, expr);
                MaterializedSlot::Delayed { expr: d_root.bind(cx).sexp(), precomputed: None, bytecode: false }
            } else {
                let sl = match ty {
                    OptType::Real => Slot::real(f64::from_bits(raw_bits)),
                    OptType::Int => Slot::int(raw_bits as u32 as i32),
                    OptType::Lgl => Slot::logical(raw_bits as u32 as i32),
                    // SAFETY: `cx.nil().sexp()` is the immortal `R_NilValue`.
                    _ => unsafe { Slot::object(cx.nil().sexp()) },
                };
                MaterializedSlot::Value(sl)
            };
            arg_inputs.push(OptArgInput { ty, raw_bits, slot_state });
        }

        // SAFETY: `fun_sexp`, `code_sexp`, `call_sexp` are live rooted objects.
        let compiled = unsafe {
            compile_opt_closure_for_test(cx, fun_sexp, code_sexp, Some(call_sexp), &arg_types, force_deopt_step)
        }
        .expect("opt_tier compilation must succeed");
        eligible_steps = compiled.eligible_deopt_steps;

        let res_out = sc.out(cx);
        let res_root = res_out.root();
        let res_ptr = NonNull::new(res_root.as_ptr() as *mut Slot).unwrap();
        let caller_rho = g.bind(cx).sexp();
        // SAFETY: all objects live and rooted in `sc`; `res_ptr` is empty live slot.
        did_deopt = unsafe {
            execute_opt_closure(
                cx,
                &compiled,
                fun_root.bind(cx).sexp(),
                code_sexp,
                call_root.bind(cx).sexp(),
                caller_rho,
                &arg_inputs,
                res_ptr,
            )
        }
        .expect("opt_tier execution must succeed");

        // Box unboxed return slot if needed and convert to `Val`.
        // SAFETY: `res_ptr` holds the result written by `execute_opt_closure`.
        let final_slot = unsafe { res_ptr.read() };
        let final_obj = if let Some(o) = final_slot.as_object() {
            o
        } else {
            cx.retry_alloc(|cx| robigo_rt::vm::box_slot(cx, final_slot)).unwrap()
        };
        let _ = ctxt::RETURN;
        // SAFETY: `final_obj` is live in `cx`.
        common::describe(unsafe { robigo_rtcore::Ref::from_sexp(final_obj, cx) })
    });
    (val, eligible_steps, did_deopt)
}

/// Issue #1277 exit gate (single-frame side-effecting closure):
/// Force deoptimization at EVERY eligible instruction boundary across a closure
/// performing multiple `<<-` super-assignments, local writes, arithmetic,
/// branches, and unforced delayed-argument inspection (`substitute(y)`).
/// Every forced-deopt step must match the `ROBIGO_JIT=0` VM oracle bit-for-bit
/// with ZERO replayed `<<-` stores and ZERO prematurely forced promises!
#[test]
fn forced_deopt_every_step_single_frame_effectful_closure_matches_vm() {
    let setup = r#"
        hits <- 0L
        log_sum <- 0L
        side_boom <- 0L
        f <- function(x, y) {
            hits <<- hits + 1L
            a <- x * 2L
            b <- a + 3L
            log_sum <<- log_sum + b
            if (b > 10L) {
                hits <<- hits + 10L
                c <- b + 100L
            } else {
                c <- b - 1L
            }
            # Inspect `y` via `substitute` (never forcing `y` so `side_boom` stays 0!)
            nm <- as.character(substitute(y))
            if (nm == "stop_if_forced") c + 1000L else c
        }
        stop_if_forced <- function() { side_boom <<- side_boom + 1L; 999L }
    "#;

    // 1. VM oracle (`ROBIGO_JIT=0`).
    let mut vm = Session::new(Profile::Bc);
    native_jit::set_config(vm.cx(), Config::disabled());
    vm.val(setup);
    let expected_ret = vm.val("f(7L, stop_if_forced())");
    let expected_state = vm.val("c(hits, log_sum, side_boom)");
    // x=7 -> a=14 -> b=17 (>10) -> hits=11, log_sum=17, c=117 -> nm matches -> 1117, side_boom=0!
    assert_eq!(expected_ret, int(1117));
    assert_eq!(expected_state, Val::Int(vec![11, 17, 0]));

    // 2. Discover total eligible forced-deopt steps with `force_deopt_step = None`.
    let mut probe = Session::new(Profile::Bc);
    native_jit::set_config(probe.cx(), Config { eager: true, verify: true, ..Config::default() });
    probe.val(setup);
    // Warm up `f` once so it has `Profile::Bc` `Code` cached, then reset globals.
    probe.val("f(1L, stop_if_forced()); hits <- 0L; log_sum <- 0L; side_boom <- 0L");
    let (v0, total_steps, deopted0) = run_opt_invocation(
        &mut probe,
        "f",
        "f(7L, stop_if_forced())",
        &[(OptType::Int, 7u32 as u64, None), (OptType::Boxed, 0, Some("stop_if_forced()"))],
        None,
    );
    assert!(deopted0, "expected natural mid-closure deopt at deparse(substitute(y))");
    assert_eq!(v0, expected_ret);
    assert_eq!(probe.val("c(hits, log_sum, side_boom)"), expected_state);
    assert!(total_steps >= 6, "expected >= 6 eligible deopt steps, got {total_steps}");

    // 3. Exhaustively force deoptimization at EVERY single step `0..total_steps`!
    for step in 0..total_steps {
        let mut s = Session::new(Profile::Bc);
        native_jit::set_config(s.cx(), Config { eager: true, verify: true, ..Config::default() });
        s.val(setup);
        s.val("f(1L, stop_if_forced()); hits <- 0L; log_sum <- 0L; side_boom <- 0L");
        let (got_ret, _, did_deopt) = run_opt_invocation(
            &mut s,
            "f",
            "f(7L, stop_if_forced())",
            &[(OptType::Int, 7u32 as u64, None), (OptType::Boxed, 0, Some("stop_if_forced()"))],
            Some(step),
        );
        let got_state = s.val("c(hits, log_sum, side_boom)");
        assert!(did_deopt, "step {step} must trigger deopt");
        assert_eq!(got_ret, expected_ret, "return value mismatch at forced-deopt step {step}");
        assert_eq!(
            got_state, expected_state,
            "side-effect state mismatch (replayed store or forced promise!) at forced-deopt step {step}"
        );
    }
}

/// Issue #1277 exit gate (multi-frame inlined closures + RCNTXT/parent.frame):
/// Compiles a 3-frame inlined call stack (`outer -> mid -> leaf`) where every
/// frame commits ordered `<<-` side effects and binds locals, and `leaf`
/// reflects on `parent.frame()` bindings from BOTH `mid` and `outer`!
/// Forces deoptimization at EVERY eligible step across all 3 frames and asserts
/// bit-identical results and side-effect ordering against the VM oracle.
#[test]
fn forced_deopt_every_step_multi_frame_inlined_closures_match_vm() {
    let setup = r#"
        parent.frame <- function(n = 1L) .Internal(parent.frame(n))
        trace_val <- 0L
        leaf <- function(b) {
            trace_val <<- trace_val * 10L + 3L
            w <- b + 5L
            # Reflect on materialized `mid` (parent.frame(1)) and `outer` (parent.frame(2))!
            pf1_v <- parent.frame(1L)$v
            pf2_u <- parent.frame(2L)$u
            w + pf1_v + pf2_u
        }
        mid <- function(a) {
            trace_val <<- trace_val * 10L + 2L
            v <- a * 3L
            r <- leaf(v)
            r + v
        }
        outer <- function(x) {
            trace_val <<- trace_val * 10L + 1L
            u <- x + 1L
            res <- mid(u)
            trace_val <<- trace_val * 10L + 4L
            res + u
        }
    "#;

    // 1. VM oracle (`ROBIGO_JIT=0`).
    let mut vm = Session::new(Profile::Bc);
    native_jit::set_config(vm.cx(), Config::disabled());
    vm.val(setup);
    let expected_ret = vm.val("outer(4L)");
    let expected_trace = vm.val("trace_val");
    // outer(4): trace=1, u=5
    // mid(5):   trace=12, v=15
    // leaf(15): trace=123, w=20, pf1_v=15, pf2_u=5 -> returns 40
    // mid:      returns 40 + 15 = 55
    // outer:    trace=1234 -> returns 55 + 5 = 60
    assert_eq!(expected_ret, int(60));
    assert_eq!(expected_trace, int(1234));

    // 2. Natural multi-frame execution (deopts inside `leaf` at `parent.frame(1)`,
    //    materializing all 3 frames `outer -> mid -> leaf` cleanly!).
    let mut probe = Session::new(Profile::Bc);
    native_jit::set_config(probe.cx(), Config { eager: true, verify: true, ..Config::default() });
    probe.val(setup);
    probe.val("outer(1L); trace_val <- 0L");
    let (v0, total_steps, deopted0) =
        run_opt_invocation(&mut probe, "outer", "outer(4L)", &[(OptType::Int, 4u32 as u64, None)], None);
    assert!(deopted0, "expected multi-frame deopt inside inlined leaf at parent.frame(1)");
    assert_eq!(v0, expected_ret);
    assert_eq!(probe.val("trace_val"), expected_trace);
    assert!(total_steps >= 10, "expected >= 10 eligible multi-frame steps, got {total_steps}");

    // Verify FrameStateRegistry recorded Layer 1 inline_sites for `mid` and `leaf`!
    let reg = robigo_rt::framestate::registry(probe.cx()).expect("FrameStateRegistry populated");
    let mut saw_inlined = false;
    for idx in 0..reg.native_count() as u32 {
        if let Some(mptr) = reg.meta_by_index(idx) {
            // SAFETY: live metadata owned by `reg`.
            #[allow(unsafe_code)]
            let meta = unsafe { &*mptr };
            if meta.inline_sites.len() >= 2 {
                saw_inlined = true;
            }
        }
    }
    assert!(saw_inlined, "expected FrameStateRegistry to record >= 2 InlineSites (mid & leaf)");

    // 3. Exhaustively force deoptimization at EVERY single step `0..total_steps`
    //    across `outer`, `mid`, AND `leaf`!
    for step in 0..total_steps {
        let mut s = Session::new(Profile::Bc);
        native_jit::set_config(s.cx(), Config { eager: true, verify: true, ..Config::default() });
        s.val(setup);
        s.val("outer(1L); trace_val <- 0L");
        let (got_ret, _, did_deopt) =
            run_opt_invocation(&mut s, "outer", "outer(4L)", &[(OptType::Int, 4u32 as u64, None)], Some(step));
        let got_trace = s.val("trace_val");
        assert!(did_deopt, "step {step} must deopt");
        assert_eq!(got_ret, expected_ret, "multi-frame return mismatch at forced-deopt step {step}");
        assert_eq!(
            got_trace, expected_trace,
            "multi-frame side-effect order/replay mismatch at forced-deopt step {step}"
        );
    }

    // 4. Pure-native multi-frame fast path (no reflection in leaf -> completes
    //    entire 3-frame inlined execution natively with `did_deopt == false`,
    //    AND still matches bit-for-bit when forced to deopt at every step!).
    let fast_setup = r#"
        trace_val <- 0L
        leaf2 <- function(b) {
            trace_val <<- trace_val * 10L + 3L
            b + 5L
        }
        mid2 <- function(a) {
            trace_val <<- trace_val * 10L + 2L
            v <- a * 3L
            r <- leaf2(v)
            r + v
        }
        outer2 <- function(x) {
            trace_val <<- trace_val * 10L + 1L
            u <- x + 1L
            res <- mid2(u)
            trace_val <<- trace_val * 10L + 4L
            res + u
        }
    "#;
    let mut s_fast = Session::new(Profile::Bc);
    native_jit::set_config(s_fast.cx(), Config { eager: true, verify: true, ..Config::default() });
    s_fast.val(fast_setup);
    s_fast.val("outer2(1L); trace_val <- 0L");
    let (fast_ret, fast_steps, fast_deopted) =
        run_opt_invocation(&mut s_fast, "outer2", "outer2(4L)", &[(OptType::Int, 4u32 as u64, None)], None);
    // Under `ROBIGO_GCTORTURE=1`, every scalar `<<-` allocation intentionally
    // triggers a safe pre-commit deopt so GC can run cleanly; under normal GC,
    // all 3 inlined frames complete 100% natively with `did_deopt == false`!
    let gc_torture = std::env::var("ROBIGO_GCTORTURE").is_ok_and(|v| !v.is_empty() && v != "0");
    if !gc_torture {
        assert!(!fast_deopted, "pure effectful 3-frame inlined call should complete 100% natively without deopt!");
    }
    // outer2(4): u=5, mid2(5): v=15, leaf2(15): 20, mid2: 35, outer2: 40; trace=1234
    assert_eq!(fast_ret, int(40));
    assert_eq!(s_fast.val("trace_val"), int(1234));
    for step in 0..fast_steps {
        let mut s = Session::new(Profile::Bc);
        native_jit::set_config(s.cx(), Config { eager: true, verify: true, ..Config::default() });
        s.val(fast_setup);
        s.val("outer2(1L); trace_val <- 0L");
        let (got_ret, _, did_deopt) =
            run_opt_invocation(&mut s, "outer2", "outer2(4L)", &[(OptType::Int, 4u32 as u64, None)], Some(step));
        assert!(did_deopt);
        assert_eq!(got_ret, int(40), "fast multi-frame mismatch at step {step}");
        assert_eq!(s.val("trace_val"), int(1234), "fast multi-frame trace mismatch at step {step}");
    }
}

/// Issue #1299: Ř-style contextual dispatch specializes whole closures across
/// default args, named args, string-literal specialization (compiling distinct
/// versions for distinct literal contexts), 0-arg closures, and effectful `<<-`
/// + `invisible()`, matching `ROBIGO_JIT=0` bit-for-bit!
#[test]
fn contextual_dispatch_specializes_defaults_named_strings_and_effects() {
    let prog = r#"
        scale_by <- function(x, scale = 1, label = "a") { if (label == "zz") x else x * scale }
        weigh <- function(x, y) { z <- x * y; z + 1 }
        tag <- function(x, label) { if (label == "bc") x * 2 else x }
        f0 <- function() 7
        fnil <- function() NULL
        fstr <- function() "ok"
        bal <- 0
        dep <- function(x) { bal <<- bal + x; invisible(bal) }
        run <- function(n) {
            s <- 0
            for (i in 1:n) {
                s <- s + scale_by(i * 0.5) + scale_by(i * 0.5, scale = 3)
                s <- s + weigh(y = 2, x = i)
                s <- s + tag(i * 0.25, "bc") + tag(i * 0.25, "other")
                s <- s + f0() + (if (is.null(fnil()) && fstr() == "ok") 1 else 0)
                dep(i)
            }
            c(s, bal)
        }
        run(40L)
    "#;

    let mut vm = Session::new(Profile::Bc);
    native_jit::set_config(vm.cx(), Config::disabled());
    let expected = vm.val(prog);

    let mut jit = Session::new(Profile::Bc);
    native_jit::set_config(jit.cx(), Config { eager: true, verify: true, ..Config::default() });
    let got = jit.val(prog);
    assert_eq!(got, expected, "contextual dispatch result must match VM bit-for-bit");

    let materialize = std::env::var("ROBIGO_MATERIALIZE").is_ok_and(|v| !v.is_empty() && v != "0");
    if !materialize {
        let opt_versions = robigo_rt::prims::state(jit.cx()).feedback.total_opt_versions();
        assert!(
            opt_versions >= 6,
            "expected >= 6 contextually specialized opt-tier versions (scale_by x2, weigh, tag x2, f0/fnil/fstr, dep), got {opt_versions}"
        );
        let st = native_jit::stats(jit.cx());
        assert!(st.closure_entries >= 100, "expected >= 100 native closure entries, got {st:?}");
    }
}
