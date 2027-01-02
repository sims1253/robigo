#![cfg(feature = "jit")]

mod common;

use common::*;
use robigo_rt::Profile;
use robigo_rt::native_jit::deopt::MaterializedSlot;
use robigo_rt::native_jit::opt_ir::{
    BlockId, DeoptId, DeoptState, EffectKind, FrameSnapshot, OptFunction, OptInst, OptOp, OptSlotValue, OptTerm,
    OptType, RefinementError, TypeExpectation, ValueId, VerifyError, check_refinement,
};
use robigo_rt::native_jit::opt_tier::{
    OptArgInput, compile_opt_closure_for_test, execute_opt_closure, lower_opt_closure_for_test,
};
use robigo_rt::native_jit::{self, Config};
use robigo_rtcore::{Slot, ctxt};
use std::ptr::NonNull;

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
    assert_eq!(expected_ret, int(60));
    assert_eq!(expected_trace, int(1234));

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

fn lower_real_closure(s: &mut Session, fun_name: &str, arg_types: &[OptType]) -> OptFunction {
    s.cx().scope(|cx, sc| {
        let g = sc.root(cx, cx.global_env());
        let fsym = cx.install_rooted(sc, fun_name.as_bytes()).unwrap();
        let fun_out = sc.out(cx);
        let fun_root = fun_out.root();
        cx.find_var(fsym, g, fun_out).unwrap();
        let fun_sexp = fun_root.bind(cx).sexp();
        // SAFETY: `fun_sexp` is a rooted `CLOSXP` already compiled to `Profile::Bc`.
        let code_sexp = unsafe { fun_sexp.aux() };
        // SAFETY: `fun_sexp` and `code_sexp` are live rooted objects.
        unsafe { lower_opt_closure_for_test(cx, fun_sexp, code_sexp, arg_types, None) }
            .expect("lowering real closure to OptFunction must succeed")
    })
}

#[test]
fn opt_ir_mutation_tests_on_real_lowered_effectful_closure() {
    let mut s = Session::new(Profile::Bc);
    native_jit::set_config(s.cx(), Config::disabled());
    s.val(
        r#"
        hits <- 0L
        log_sum <- 0L
        f <- function(x) {
            a <- invisible(x) + 1L
            b <- invisible(a) + 2L
            hits <<- hits + b
            c <- invisible(b) + 3L
            log_sum <<- log_sum + c
            if (c > 10L) c + 100L else c - 1L
        }
        f(5L)
        "#,
    );

    let before = lower_real_closure(&mut s, "f", &[OptType::Int]);
    assert_eq!(before.verify(), Ok(()));

    let mut after = before.clone();
    after.optimize();
    assert_eq!(after.verify(), Ok(()));
    assert_eq!(check_refinement(&before, &after), Ok(()));

    // Confirm real optimization eliminated duplicate `GuardBase` ops while keeping
    // the required guards (first guard AND guards after `WriteSuperVar`).
    let guards_before: usize =
        before.blocks.iter().flat_map(|b| &b.insts).filter(|i| matches!(i.op, OptOp::GuardBase { .. })).count();
    let guards_after: usize =
        after.blocks.iter().flat_map(|b| &b.insts).filter(|i| matches!(i.op, OptOp::GuardBase { .. })).count();
    assert!(
        guards_after < guards_before && guards_after >= 2,
        "expected optimize() to remove redundant GuardBase while keeping required ones: before={guards_before}, after={guards_after}"
    );

    // Mutant 1: Drop the first required `GuardBase` in entry block -> Rejected!
    let mut drop_first_guard = after.clone();
    let g0_idx = drop_first_guard.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::GuardBase { .. }))
        .expect("entry block has GuardBase");
    let g0_id = drop_first_guard.blocks[0].insts[g0_idx].id;
    drop_first_guard.blocks[0].insts.remove(g0_idx);
    assert_eq!(
        check_refinement(&before, &drop_first_guard),
        Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: g0_id })
    );

    // Mutant 2: Drop a `GuardBase` that follows a `WriteSuperVar` -> Rejected!
    let mut drop_post_super_guard = after.clone();
    let first_sup_idx = drop_post_super_guard.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::WriteSuperVar { .. }))
        .expect("entry block has WriteSuperVar");
    let post_g_rel = drop_post_super_guard.blocks[0].insts[first_sup_idx + 1..]
        .iter()
        .position(|i| matches!(i.op, OptOp::GuardBase { .. }))
        .expect("GuardBase after WriteSuperVar must survive optimize()");
    let post_g_idx = first_sup_idx + 1 + post_g_rel;
    let post_g_id = drop_post_super_guard.blocks[0].insts[post_g_idx].id;
    drop_post_super_guard.blocks[0].insts.remove(post_g_idx);
    assert_eq!(
        check_refinement(&before, &drop_post_super_guard),
        Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: post_g_id })
    );

    // Mutant 3: Drop a required `GuardType` -> Rejected!
    let mut with_gt = before.clone();
    let p0 = with_gt.blocks[0].insts.iter().find(|i| matches!(i.op, OptOp::Param(0))).expect("Param(0)").id;
    let d0 = DeoptId(0);
    let gt_id = with_gt.alloc_val();
    with_gt.blocks[0].insts.insert(
        1,
        OptInst {
            id: gt_id,
            ty: OptType::Void,
            vm_pc: 0,
            frame_depth: 0,
            op: OptOp::GuardType { val: p0, expected: OptType::Int, deopt: d0 },
        },
    );
    assert_eq!(with_gt.verify(), Ok(()));
    let mut after_without_gt = with_gt.clone();
    after_without_gt.optimize();
    after_without_gt.blocks[0].insts.retain(|i| i.id != gt_id);
    assert_eq!(
        check_refinement(&with_gt, &after_without_gt),
        Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: gt_id })
    );

    // Mutant 4a: Swap two `WriteSuperVar` instructions where the second depends
    // on a value computed after the first -> SSA dominance fails `after.verify()`,
    // so `check_refinement()` rejects with `InvalidAfter(NonDominatingUse)`.
    let sup_indices: Vec<usize> = after.blocks[0]
        .insts
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| matches!(inst.op, OptOp::WriteSuperVar { .. }).then_some(i))
        .collect();
    assert!(sup_indices.len() >= 2, "expected >= 2 WriteSuperVar in entry block");
    let mut swapped_fx = after.clone();
    swapped_fx.blocks[0].insts.swap(sup_indices[0], sup_indices[1]);
    let res = check_refinement(&before, &swapped_fx);
    assert!(
        matches!(res, Err(RefinementError::InvalidAfter(VerifyError::NonDominatingUse { .. }))),
        "swapping dependent WriteSuperVar effects must fail verify() with NonDominatingUse, got {res:?}"
    );

    // Mutant 4b: Swap the target symbols of the two `WriteSuperVar` effects so
    // SSA and `verify()` stay valid -> `check_refinement()` specifically rejects
    // with `EffectOrderMismatch`.
    let mut swapped_syms = after.clone();
    let sym0 = match swapped_syms.blocks[0].insts[sup_indices[0]].op {
        OptOp::WriteSuperVar { sym, .. } => sym,
        _ => unreachable!(),
    };
    let sym1 = match swapped_syms.blocks[0].insts[sup_indices[1]].op {
        OptOp::WriteSuperVar { sym, .. } => sym,
        _ => unreachable!(),
    };
    assert_ne!(sym0, sym1);
    if let OptOp::WriteSuperVar { ref mut sym, .. } = swapped_syms.blocks[0].insts[sup_indices[0]].op {
        *sym = sym1;
    }
    if let OptOp::WriteSuperVar { ref mut sym, .. } = swapped_syms.blocks[0].insts[sup_indices[1]].op {
        *sym = sym0;
    }
    assert_eq!(swapped_syms.verify(), Ok(()));
    assert_eq!(
        check_refinement(&before, &swapped_syms),
        Err(RefinementError::EffectOrderMismatch {
            blk: BlockId(0),
            before_inst: Some(after.blocks[0].insts[sup_indices[0]].id),
            after_inst: Some(swapped_syms.blocks[0].insts[sup_indices[0]].id),
        })
    );

    // Mutant 5: Drop an effectful `WriteSuperVar` -> Rejected!
    let next_eff_id =
        after.blocks[0].insts[sup_indices[1] + 1..].iter().find(|i| i.op.effect() != EffectKind::Pure).map(|i| i.id);
    let mut dropped_fx = after.clone();
    let dropped_id = dropped_fx.blocks[0].insts[sup_indices[1]].id;
    dropped_fx.blocks[0].insts.remove(sup_indices[1]);
    assert_eq!(
        check_refinement(&before, &dropped_fx),
        Err(RefinementError::EffectOrderMismatch {
            blk: BlockId(0),
            before_inst: Some(dropped_id),
            after_inst: next_eff_id,
        })
    );

    // Mutant 6: Lower a post-effect `DeoptState` resume PC -> Rejected by both `verify()` and `check_refinement()`!
    let mut lowered_pc = after.clone();
    let (eff_pc, post_deopt) = match lowered_pc.blocks[0].insts[sup_indices[0]].op {
        OptOp::WriteSuperVar { post_deopt, .. } => (lowered_pc.blocks[0].insts[sup_indices[0]].vm_pc, post_deopt),
        _ => unreachable!(),
    };
    lowered_pc.deopts[post_deopt.0 as usize].frames[0].vm_pc = eff_pc;
    assert_eq!(
        lowered_pc.verify(),
        Err(VerifyError::EffectReplayViolation {
            deopt: post_deopt,
            frame_depth: 0,
            effect_pc: eff_pc,
            resume_pc: eff_pc,
        })
    );
    let res = check_refinement(&before, &lowered_pc);
    assert!(
        matches!(res, Err(RefinementError::InvalidAfter(VerifyError::EffectReplayViolation { .. }))),
        "expected InvalidAfter(EffectReplayViolation), got {res:?}"
    );

    // Mutant 7: Alter a `DeoptState` while staying `verify()`-valid -> Rejected by `check_refinement()`!
    let mut altered_deopt = after.clone();
    altered_deopt.deopts[0].visible = if altered_deopt.deopts[0].visible == 1 { 2 } else { 1 };
    assert_eq!(altered_deopt.verify(), Ok(()));
    assert_eq!(
        check_refinement(&before, &altered_deopt),
        Err(RefinementError::DeoptStateMismatch { deopt: DeoptId(0) })
    );

    // Mutant 8: Corrupt an operand type (`Arith` lhs -> Void) -> Rejected by `verify()`!
    let mut bad_op_ty = after.clone();
    let arith_idx = bad_op_ty.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::Arith { .. }))
        .expect("entry block has Arith");
    let guard_before_arith = bad_op_ty.blocks[0].insts[..arith_idx]
        .iter()
        .find(|i| i.ty == OptType::Void)
        .expect("Void guard before Arith")
        .id;
    if let OptOp::Arith { ref mut lhs, .. } = bad_op_ty.blocks[0].insts[arith_idx].op {
        *lhs = guard_before_arith;
    }
    let res = bad_op_ty.verify();
    assert!(
        matches!(
            res,
            Err(VerifyError::TypeMismatch {
                role: "lhs",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Void,
                ..
            })
        ),
        "expected lhs UnboxedScalar TypeMismatch, got {res:?}"
    );

    // Mutant 9: Corrupt a result type (`Arith` Int -> Real) -> Rejected by `verify()`!
    let mut bad_res_ty = after.clone();
    let res_arith_idx = bad_res_ty.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::Arith { .. }))
        .expect("entry block has Arith");
    let arith_id = bad_res_ty.blocks[0].insts[res_arith_idx].id;
    bad_res_ty.blocks[0].insts[res_arith_idx].ty = OptType::Real;
    let res = bad_res_ty.verify();
    assert!(
        matches!(
            res,
            Err(VerifyError::TypeMismatch {
                inst: Some(got),
                role: "result",
                expected: TypeExpectation::Exact(OptType::Int),
                actual: OptType::Real,
                ..
            }) if got == arith_id
        ),
        "expected result Exact(Int) TypeMismatch for {arith_id:?}, got {res:?}"
    );

    // Mutant 10: Corrupt `ret_ty` vs `Return` value -> Rejected by `verify()`!
    let mut bad_ret_ty = after.clone();
    bad_ret_ty.ret_ty = OptType::Real;
    let res = bad_ret_ty.verify();
    assert!(
        matches!(
            res,
            Err(VerifyError::TypeMismatch {
                inst: None,
                role: "return",
                expected: TypeExpectation::Exact(OptType::Real),
                actual: OptType::Int,
                ..
            })
        ),
        "expected return Exact(Real) TypeMismatch, got {res:?}"
    );

    // Mutant 11: Reference an undefined value -> Rejected by `verify()`!
    let mut undef = after.clone();
    let undef_arith_idx =
        undef.blocks[0].insts.iter().position(|i| matches!(i.op, OptOp::Arith { .. })).expect("entry block has Arith");
    if let OptOp::Arith { ref mut rhs, .. } = undef.blocks[0].insts[undef_arith_idx].op {
        *rhs = ValueId(9999);
    }
    assert_eq!(undef.verify(), Err(VerifyError::UndefinedValue { blk: BlockId(0), val: ValueId(9999) }));

    // Mutant 12: Mutate a surviving pure `ConstInt` payload -> Rejected by `check_refinement()`!
    let mut bad_const = after.clone();
    let c_idx = bad_const.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::ConstInt(_)))
        .expect("ConstInt in entry block");
    let c_id = bad_const.blocks[0].insts[c_idx].id;
    if let OptOp::ConstInt(ref mut v) = bad_const.blocks[0].insts[c_idx].op {
        *v += 1;
    }
    assert_eq!(bad_const.verify(), Ok(()));
    assert_eq!(
        check_refinement(&before, &bad_const),
        Err(RefinementError::InstructionMismatch { blk: BlockId(0), inst: c_id })
    );

    // Mutant 13: Mutate a `Return` terminator to return a different valid Int -> Rejected by `check_refinement()`!
    let mut bad_term = after.clone();
    let ret_bi =
        bad_term.blocks.iter().position(|b| matches!(b.term, OptTerm::Return { .. })).expect("has Return block");
    bad_term.blocks[ret_bi].term = OptTerm::Return { val: p0, visible: 1 };
    assert_eq!(bad_term.verify(), Ok(()));
    assert_eq!(
        check_refinement(&before, &bad_term),
        Err(RefinementError::TerminatorMismatch { blk: BlockId(ret_bi as u32) })
    );
}

#[test]
fn opt_ir_mutation_tests_on_real_lowered_inlined_multi_frame_closure() {
    let mut s = Session::new(Profile::Bc);
    native_jit::set_config(s.cx(), Config::disabled());
    s.val(
        r#"
        trace_val <- 0L
        leaf <- function(b) {
            trace_val <<- trace_val + 1L
            invisible(b) + 5L
        }
        outer <- function(x) {
            u <- invisible(x) + 1L
            r <- leaf(u)
            r + u
        }
        outer(3L)
        "#,
    );

    let before = lower_real_closure(&mut s, "outer", &[OptType::Int]);
    assert_eq!(before.verify(), Ok(()));
    assert!(!before.inlined_callees.is_empty(), "expected leaf() to be inlined into outer()");

    let mut after = before.clone();
    after.optimize();
    assert_eq!(after.verify(), Ok(()));
    assert_eq!(check_refinement(&before, &after), Ok(()));

    // Mutant A: Missing outer `dst_reg` in a real multi-frame DeoptState -> Rejected!
    let mf_deopt_idx =
        after.deopts.iter().position(|ds| ds.frames.len() >= 2).expect("inlined closure has multi-frame DeoptState");
    let mut bad_outer_dst = after.clone();
    bad_outer_dst.deopts[mf_deopt_idx].frames[0].dst_reg = None;
    assert_eq!(
        bad_outer_dst.verify(),
        Err(VerifyError::MissingOuterDstReg { deopt: DeoptId(mf_deopt_idx as u32), frame_idx: 0 })
    );

    // Mutant B: Lower inner-frame resume PC after inlined `WriteSuperVar` -> Rejected!
    let mut bad_inner_replay = after.clone();
    let (inner_depth, inner_pc, inner_post) = bad_inner_replay.blocks[0]
        .insts
        .iter()
        .find_map(|inst| match inst.op {
            OptOp::WriteSuperVar { post_deopt, .. } if inst.frame_depth > 0 => {
                Some((inst.frame_depth, inst.vm_pc, post_deopt))
            }
            _ => None,
        })
        .expect("inlined leaf has WriteSuperVar at depth > 0");
    let inner_frame = bad_inner_replay.deopts[inner_post.0 as usize]
        .frames
        .iter_mut()
        .find(|fr| fr.depth == inner_depth)
        .expect("inner frame in post_deopt");
    inner_frame.vm_pc = inner_pc;
    assert_eq!(
        bad_inner_replay.verify(),
        Err(VerifyError::EffectReplayViolation {
            deopt: inner_post,
            frame_depth: inner_depth,
            effect_pc: inner_pc,
            resume_pc: inner_pc,
        })
    );

    // Mutant C: Drop required `GuardBase` inside inlined callee after its `WriteSuperVar` -> Rejected!
    let mut drop_inlined_guard = after.clone();
    let sup_idx = drop_inlined_guard.blocks[0]
        .insts
        .iter()
        .position(|i| matches!(i.op, OptOp::WriteSuperVar { .. }) && i.frame_depth > 0)
        .expect("inlined WriteSuperVar");
    let g_rel = drop_inlined_guard.blocks[0].insts[sup_idx + 1..]
        .iter()
        .position(|i| matches!(i.op, OptOp::GuardBase { .. }))
        .expect("GuardBase after inlined WriteSuperVar");
    let g_id = drop_inlined_guard.blocks[0].insts[sup_idx + 1 + g_rel].id;
    drop_inlined_guard.blocks[0].insts.remove(sup_idx + 1 + g_rel);
    assert_eq!(
        check_refinement(&before, &drop_inlined_guard),
        Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: g_id })
    );
}

#[test]
fn opt_tier_logic_with_real_operands_deopts_safely_under_verify() {
    // Include `<<-` so Tier 1 rejects `f` and routes it through `opt_tier`,
    // and include a native-returning branch so `(Real, Real)` actually compiles
    // in `opt_tier` and deopts at `x & y` (without replaying `hits <<- ...`),
    // while `(Lgl, Lgl)` specializes `OptOp::Logic` natively!
    let prog = r#"
        hits <- 0L
        f <- function(x, y) {
            hits <<- hits + 1L
            if (x < 0) FALSE else (x & y)
        }
        c(f(-1.0, 2.0), f(1.5, 2.0), f(0.0, 2.0), f(TRUE, FALSE), hits)
    "#;
    let mut vm = Session::new(Profile::Bc);
    native_jit::set_config(vm.cx(), Config::disabled());
    let expected = vm.val(prog);

    let mut jit = Session::new(Profile::Bc);
    native_jit::set_config(jit.cx(), Config { eager: true, verify: true, ..Config::default() });
    let got = jit.val(prog);
    assert_eq!(got, expected);

    let materialize = std::env::var("ROBIGO_MATERIALIZE").is_ok_and(|v| !v.is_empty() && v != "0");
    // Under `ROBIGO_GCTORTURE=1`, allocations leave a safepoint pending on
    // entry to `opt_tier::try_call_contextual`, which retries in the VM before
    // compiling the second specialized version.
    let gc_torture = std::env::var("ROBIGO_GCTORTURE").is_ok_and(|v| !v.is_empty() && v != "0");
    if !materialize && !gc_torture {
        let opt_versions = robigo_rt::prims::state(jit.cx()).feedback.total_opt_versions();
        assert!(opt_versions >= 2, "expected >= 2 specialized opt-tier versions (Real and Lgl), got {opt_versions}");
        let st = native_jit::stats(jit.cx());
        assert!(st.closure_entries >= 4, "expected >= 4 native opt-tier closure entries, got {st:?}");
    }

    // Also compile & execute the `(Real, Real)` lowering directly under `verify: true`
    // to confirm lowering `Op::Logic` on `Real` emits a verified deopt and matches VM.
    let mut direct = Session::new(Profile::Bc);
    native_jit::set_config(direct.cx(), Config { eager: true, verify: true, ..Config::default() });
    direct.val("f <- function(x, y) x & y; f(TRUE, TRUE)");
    let (v_real, _, did_deopt) = run_opt_invocation(
        &mut direct,
        "f",
        "f(1.5, 2.0)",
        &[(OptType::Real, 1.5f64.to_bits(), None), (OptType::Real, 2.0f64.to_bits(), None)],
        None,
    );
    assert!(did_deopt, "Real operands to Op::Logic must deopt safely");
    assert_eq!(v_real, lgl(true));
}

#[test]
fn inlined_callee_returning_null_deopts_safely_under_verify() {
    let setup = r#"
        fnull <- function() NULL
        outer <- function(x) {
            z <- fnull()
            if (is.null(z)) x + 1L else 0L
        }
    "#;

    let mut vm = Session::new(Profile::Bc);
    native_jit::set_config(vm.cx(), Config::disabled());
    vm.val(setup);
    let expected = vm.val("outer(41L)");
    assert_eq!(expected, int(42));

    // Confirm `fnull` is genuinely inlined and the lowered IR passes `verify()`
    // (including `TypeExpectation::DeoptMaterializable`) and `check_refinement()`.
    let mut s_ir = Session::new(Profile::Bc);
    native_jit::set_config(s_ir.cx(), Config::disabled());
    s_ir.val(setup);
    s_ir.val("outer(1L)");
    let before = lower_real_closure(&mut s_ir, "outer", &[OptType::Int]);
    assert!(!before.inlined_callees.is_empty(), "expected fnull() to be inlined into outer()");
    assert_eq!(before.verify(), Ok(()));
    let mut after = before.clone();
    after.optimize();
    assert_eq!(check_refinement(&before, &after), Ok(()));

    // Execute naturally and with forced deopt at every step under `verify: true`.
    let mut probe = Session::new(Profile::Bc);
    native_jit::set_config(probe.cx(), Config { eager: true, verify: true, ..Config::default() });
    probe.val(setup);
    probe.val("outer(1L)");
    let (v0, total_steps, deopted0) =
        run_opt_invocation(&mut probe, "outer", "outer(41L)", &[(OptType::Int, 41u32 as u64, None)], None);
    assert!(deopted0, "expected deopt after inlined NULL-returning callee");
    assert_eq!(v0, expected);
    assert!(total_steps >= 2, "expected >= 2 eligible deopt steps, got {total_steps}");

    for step in 0..total_steps {
        let mut s = Session::new(Profile::Bc);
        native_jit::set_config(s.cx(), Config { eager: true, verify: true, ..Config::default() });
        s.val(setup);
        s.val("outer(1L)");
        let (got, _, did_deopt) =
            run_opt_invocation(&mut s, "outer", "outer(41L)", &[(OptType::Int, 41u32 as u64, None)], Some(step));
        assert!(did_deopt, "step {step} must trigger deopt");
        assert_eq!(got, expected, "inlined NULL return mismatch at forced-deopt step {step}");
    }
}
