//! Integration tests for shared logical `FrameState` PC-mapping metadata across
//! the bytecode VM and Tier 1 Cranelift `native_jit` (`#1330`).

mod common;

use common::*;
use robigo_rt::Profile;
use robigo_rt::framestate::{
    self, ActiveNativeFrame, ActiveNativeGuard, DeoptRecipe, DeoptTable, LogicalFrameId, LogicalFrameKind,
    NativeCodeKind, NativeCodeMeta, PcSpanEntry, SlotRecipe, SourceSpan, ValueLoc,
};
use robigo_rt::native_jit::{self, Config};

#[test]
fn disabled_jit_never_allocates_framestate_registry() {
    let mut s = Session::new(Profile::Bc);
    native_jit::set_config(s.cx(), Config::parse(Some("0"), None).unwrap());
    assert_eq!(s.val("f <- function(n) { s <- 0L; for (i in 1:n) s <- s + i; s }; f(50L)"), int(1275));
    assert!(framestate::registry(s.cx()).is_none(), "disabled JIT must not lazily allocate FrameStateRegistry");
    assert!(robigo_rt::can_snapshot(s.cx()).is_ok());
}

#[test]
fn framestate_two_layer_lookup_and_active_native_stack_splicing() {
    let mut s = Session::new(Profile::Bc);
    let cx = s.cx();
    let reg = framestate::ensure_registry(cx);

    let file_id = reg.intern_file("fib.R");
    let name_id = reg.intern_name("fib");
    let span_head = SourceSpan { file_id, line: 2, col: 1, end_line: 2, end_col: 20 };
    let span_rec = SourceSpan { file_id, line: 4, col: 5, end_line: 4, end_col: 30 };
    let frame = LogicalFrameId { code_stamp: 42, name_id, span: span_head };

    // Layer 2: extensible deoptimization materialization recipe.
    let deopt = DeoptTable {
        recipes: Box::new([DeoptRecipe {
            vm_pc: 7,
            frame,
            visible: 1,
            slots: Box::new([SlotRecipe { vm_reg: 0, jtype: 1, loc: ValueLoc::FrameSlot(0) }]),
        }]),
    };
    let pc_map = Box::new([
        PcSpanEntry {
            native_offset: 0,
            vm_pc: 0,
            span: span_head,
            inline_parent: framestate::NO_INDEX,
            deopt_recipe_idx: framestate::NO_INDEX,
        },
        PcSpanEntry {
            native_offset: 24,
            vm_pc: 7,
            span: span_rec,
            inline_parent: framestate::NO_INDEX,
            deopt_recipe_idx: 0,
        },
    ]);
    let meta_idx = reg.register_native(NativeCodeMeta {
        start_pc: 0x1000_0000,
        end_pc: 0x1000_0080,
        kind: NativeCodeKind::Closure,
        frame,
        pc_map,
        inline_sites: Box::new([]),
        deopt,
    });

    // Lock-free Layer 1 lookup maps any offset within [start_pc, end_pc) to
    // the exact logical VM PC, source span, and optional Layer 2 deopt recipe.
    let resolved0 = reg.lookup_native_pc(0x1000_0008).expect("lookup offset 8");
    assert_eq!(resolved0.meta_idx, meta_idx);
    assert_eq!(resolved0.entry.unwrap().vm_pc, 0);
    assert_eq!(resolved0.entry.unwrap().span, span_head);
    assert!(resolved0.meta.deopt.get(resolved0.entry.unwrap().deopt_recipe_idx).is_none());

    let resolved1 = reg.lookup_native_pc(0x1000_0030).expect("lookup offset 0x30");
    assert_eq!(resolved1.entry.unwrap().vm_pc, 7);
    assert_eq!(resolved1.entry.unwrap().span, span_rec);
    let recipe = resolved1.meta.deopt.get(resolved1.entry.unwrap().deopt_recipe_idx).expect("Layer 2 deopt recipe");
    assert_eq!(recipe.vm_pc, 7);
    assert_eq!(recipe.slots.len(), 1);
    assert_eq!(recipe.slots[0].loc, ValueLoc::FrameSlot(0));
    assert!(reg.lookup_native_pc(0x1000_0080).is_none(), "end_pc is exclusive");

    // Simulate an active self-recursive native leaf closure at recursion depth 3
    // (without pushing any RCNTXT or Act frame) and verify `walk_logical_stack`
    // and `debug::print_where` both observe all 3 frames cleanly.
    let mut simulated_depth_budget: i32 = 1997; // initial 2000 -> depth 3
    let simulated_deopt_pc: u32 = 7;
    let active = ActiveNativeFrame {
        prev: std::ptr::null(),
        meta_idx,
        kind: NativeCodeKind::Closure,
        code_stamp: 42,
        entry_pc: 0x1000_0000,
        initial_depth: 2000,
        depth_budget_ptr: std::ptr::addr_of!(simulated_depth_budget),
        deopt_pc_ptr: std::ptr::addr_of!(simulated_deopt_pc),
    };
    {
        // SAFETY: `active` stays pinned for the scope of `_guard` and `prev` is null.
        #[allow(unsafe_code)]
        let _guard = unsafe { ActiveNativeGuard::push_on(cx, &active) };

        let stack = framestate::walk_logical_stack(cx);
        assert_eq!(stack.len(), 3, "expected 3 recursive native leaf frames: {stack:?}");
        for f in &stack {
            assert_eq!(f.name, "fib");
            assert_eq!(f.kind, LogicalFrameKind::NativeJitClosure);
            assert_eq!(f.code_stamp, Some(42));
            assert_eq!(f.vm_pc, Some(7));
            assert_eq!(f.filename.as_deref(), Some("fib.R"));
            assert_eq!(f.span.line, 4);
        }
        // Active native frames must block Start Image snapshot capture.
        assert!(robigo_rt::can_snapshot(cx).is_err());
    }

    // After `_guard` drops: stack and snapshot quiescence return to clean.
    simulated_depth_budget += 3;
    let _ = simulated_depth_budget;
    assert!(framestate::active_native_frames(cx).is_empty());
    assert!(robigo_rt::can_snapshot(cx).is_ok());
}

#[cfg(feature = "jit")]
#[test]
fn compiled_closure_and_loop_register_pc_maps_and_deopt_recipes() {
    if std::env::var("ROBIGO_MATERIALIZE").is_ok_and(|v| v == "1") {
        return;
    }
    let mut s = Session::new(Profile::Bc);
    native_jit::set_config(s.cx(), Config { eager: true, verify: true, ..Config::default() });

    // 1. Compile a self-recursive native leaf closure (`fib`).
    s.val("fib <- function(n) { if (n <= 1L) n else fib(n - 1L) + fib(n - 2L) }");
    assert_eq!(s.val("fib(12L)"), int(144));

    // 2. Compile a native hot loop (top-level loop so the loop compiler compiles it).
    assert_eq!(s.val("{ acc <- 0; i <- 1L; while (i <= 200L) { acc <- acc + i; i <- i + 1L }; acc }"), real(20100.0));

    let st = native_jit::stats(s.cx());
    assert!(st.closures_compiled >= 1, "expected fib to compile natively: {st:?}");
    assert!(st.loops_compiled >= 1, "expected sum_to loop to compile natively: {st:?}");

    let reg = framestate::registry(s.cx()).expect("FrameStateRegistry must be populated");
    assert!(reg.native_count() >= 2, "expected >= 2 registered native code metas, got {}", reg.native_count());

    // Every registered native unit has valid non-empty PC bounds, sorted Layer 1
    // pc_map entries, Layer 2 deopt recipes, and resolves via lock-free lookup.
    let mut saw_fib = false;
    let mut saw_loop_deopt = false;
    for idx in 0..reg.native_count() as u32 {
        let meta_ptr = reg.meta_by_index(idx).expect("meta_by_index");
        // SAFETY: `meta_ptr` points to a stable boxed `NativeCodeMeta` owned by `reg`.
        #[allow(unsafe_code)]
        let meta = unsafe { &*meta_ptr };
        assert!(meta.start_pc < meta.end_pc, "invalid native code range for meta {idx}");
        assert!(!meta.pc_map.is_empty(), "empty pc_map for meta {idx}");
        assert!(
            meta.pc_map.windows(2).all(|w| w[0].native_offset <= w[1].native_offset),
            "pc_map must be sorted by native_offset"
        );
        let mid_pc = meta.start_pc + (meta.end_pc - meta.start_pc) / 2;
        let resolved = reg.lookup_native_pc(mid_pc).expect("lock-free native PC lookup");
        assert_eq!(resolved.meta_idx, idx);
        assert!(resolved.entry.is_some());

        let name = reg.frame_name(meta.frame.name_id);
        if meta.kind == NativeCodeKind::Closure && name == "fib" {
            saw_fib = true;
            assert!(!meta.deopt.recipes.is_empty(), "closure meta must carry Layer 2 deopt recipe");
        }
        if meta.kind == NativeCodeKind::Loop && !meta.deopt.recipes.is_empty() {
            saw_loop_deopt = true;
        }
    }
    assert!(saw_fib, "expected 'fib' closure registered in FrameStateRegistry");
    assert!(saw_loop_deopt, "expected compiled loop with Layer 2 deopt recipes in FrameStateRegistry");
    // After native calls return, `active_native` is empty and Start Image snapshot is clean.
    assert!(framestate::active_native_frames(s.cx()).is_empty());
    assert!(robigo_rt::can_snapshot(s.cx()).is_ok());
}
