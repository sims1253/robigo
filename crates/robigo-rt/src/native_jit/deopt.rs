//! General multi-frame OSR / deoptimization materializer for G8 (`#1277`,
//! `docs/g3.md` §9.2–§9.3).
//!
//! Reconstructs an arbitrary stack of logical R closure frames (outermost to
//! innermost) from `#1330`'s `FrameState` / `OptFunction` deoptimization
//! snapshots:
//! - exact `RCNTXT` (`ctxt::RETURN`) chain with `call`, `cloenv`, `sysparent`,
//!   `callfun`, `promargs`, and `on.exit` handling,
//! - slot frames (`cx.new_closure_frame` + `cx.bind_frame_slots`) preserving
//!   delayed unforced argument promises, forced bindings, missing/default
//!   formals, and exact local-variable definition order,
//! - live VM `Act` register windows resumed at exact `vm_pc` via
//!   [`crate::vm::exec_from_pc`],
//! - `R_Visible` and `R_EvalDepth`.
//!
//! Because outer frames are materialized and pushed onto `R_GlobalContext`
//! BEFORE recursively materializing and resuming inner inlined frames,
//! `sys.frames()`, `sys.calls()`, `sys.nframe()`, `parent.frame()`, `on.exit()`,
//! `return()`, `tryCatch()`, warnings, and moving GC all behave identically to
//! running unoptimized bytecode in the VM — without ever replaying a committed
//! side effect.

#![allow(unsafe_code)]

use crate::ir::Reg;
use crate::vm;
use robigo_heap::Sexp;
use robigo_rtcore::{Cx, RResult, RawFunctionContext, Root, Slot, SlotInit, ctxt};
use std::ptr::NonNull;

/// Materialization state of one formal or local binding in a deoptimized
/// closure frame.
#[derive(Clone, Copy, Debug)]
pub enum MaterializedSlot {
    /// Bound plain value (unboxed scalar or boxed `Sexp`).
    Value(Slot),
    /// Bound constant ASCII string (index into `const_strings`), allocated
    /// after all raw `Sexp`s are rooted so moving GC is safe (`#1299`).
    ConstStr(u32),
    /// Unforced delayed argument promise (`expr` evaluated in caller's env,
    /// optional precomputed value, `bytecode` flag).
    Delayed { expr: Sexp, precomputed: Option<Slot>, bytecode: bool },
    /// Forced argument promise keeping its original `expr` for `substitute()`.
    Forced { expr: Sexp, value: Slot },
    /// Omitted formal with a default expression (delayed in callee's own frame,
    /// `MISSING = 2`).
    Default(Sexp),
    /// Omitted formal with no default (`R_MissingArg`, `MISSING = 1`).
    Missing,
    /// Local slot not yet assigned before `resume_pc` (stays unbound).
    Unbound,
}

/// Complete materialization description for one logical closure frame in a
/// multi-frame deoptimization stack (`outermost -> innermost`).
#[derive(Clone, Debug)]
pub struct DeoptFrame {
    /// The `CLOSXP` closure being resumed.
    pub fun: Sexp,
    /// Its verified `Code` object (whose `shape` defines the slot frame).
    pub code: Sexp,
    /// The `LANGSXP` call expression for `RCNTXT::call`.
    pub call: Sexp,
    /// Bytecode PC where the VM will resume this frame.
    pub resume_pc: usize,
    /// For non-innermost frames: the VM register that receives the inner
    /// frame's return value before resuming at `resume_pc`.
    pub dst_reg: Option<Reg>,
    /// Formal parameter states (`0..nargs`), in formal order.
    pub formals: Vec<MaterializedSlot>,
    /// Modified local slot bindings `(slot_index, slot_value)` in exact
    /// definition order (`slot_index >= formals.len()`).
    pub locals: Vec<(usize, Slot)>,
    /// Modified local slots holding constant strings `(slot_index, str_idx)`.
    pub str_locals: Vec<(usize, u32)>,
    /// Live VM registers `(reg, slot)` required at `resume_pc`.
    pub regs: Vec<(Reg, Slot)>,
    /// Live VM registers holding constant strings `(reg, str_idx)`.
    pub str_regs: Vec<(Reg, u32)>,
    /// Visibility flag to restore on resume (`0` keep, `1` visible, `2` invisible).
    pub visible: u8,
}

/// Box `slot` into a rooted `Root<'s>` inside `s` (handles both unboxed
/// scalars and already-boxed `Sexp`s safely across moving GC).
fn root_slot<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, slot: Slot) -> RResult<Root<'s>> {
    if let Some(obj) = slot.as_object() {
        // SAFETY: `obj` is a live `Sexp` rooted by the caller before this call.
        Ok(s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(obj, cx) }))
    } else {
        let x = cx.retry_alloc(|cx| vm::box_slot(cx, slot))?;
        // SAFETY: `x` was just allocated on `cx` and immediately rooted in `s`.
        Ok(s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(x, cx) }))
    }
}

/// Materialize `frames[0..]` (outermost first) onto the live `RCNTXT` stack,
/// resume the innermost frame in the VM at its exact `resume_pc`, unwind back
/// through each outer frame's continuation PC (`dst_reg` receiving the inner
/// return value), and write the outermost return value into `out_slot`.
///
/// # Safety
/// Every `Sexp` inside `frames` and `caller_rho` must be live in `cx`'s
/// isolate at entry (they are immediately rooted in a `Scope` before any
/// allocation occurs). `out_slot` must be a live empty value-stack slot of
/// this isolate.
#[cold]
#[inline(never)]
pub unsafe fn materialize_and_resume(
    cx: &mut Cx,
    frames: &[DeoptFrame],
    const_strings: &[String],
    caller_rho: Sexp,
    out_slot: NonNull<Slot>,
    unboxed_out: bool,
) -> RResult<bool> {
    assert!(!frames.is_empty(), "robigo: materialize_and_resume called with empty frame stack");
    cx.scope(|cx, s| {
        // Root EVERY Sexp across the ENTIRE frame chain BEFORE any allocation
        // so moving GC (`ROBIGO_GC_MOVE=1`) can safely relocate everything!
        let caller_rho_root =
            // SAFETY: caller's contract on `caller_rho`.
            s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(caller_rho, cx) });
        let mut rooted: Vec<RootedDeoptFrame<'_>> = Vec::with_capacity(frames.len());
        let mut pending_formal_strs: Vec<(usize, usize, u32)> = Vec::new();
        for (fi, f) in frames.iter().enumerate() {
            // SAFETY: caller's contract on all Sexps in `frames`.
            let fun = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(f.fun, cx) });
            // SAFETY: caller's contract.
            let code = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(f.code, cx) });
            // SAFETY: caller's contract.
            let call = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(f.call, cx) });
            // Root every formal's Sexps.
            let mut formals = Vec::with_capacity(f.formals.len());
            for (slot_i, &ms) in f.formals.iter().enumerate() {
                let rf = match ms {
                    MaterializedSlot::Value(sl) => RootedFormal::Value(sl, root_opt_obj(cx, s, sl)),
                    MaterializedSlot::ConstStr(str_idx) => {
                        pending_formal_strs.push((fi, slot_i, str_idx));
                        RootedFormal::Missing
                    }
                    MaterializedSlot::Delayed { expr, precomputed, bytecode } => {
                        // SAFETY: caller's contract.
                        let er = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(expr, cx) });
                        let pr = precomputed.map(|ps| (ps, root_opt_obj(cx, s, ps)));
                        RootedFormal::Delayed { expr: er, precomputed: pr, bytecode }
                    }
                    MaterializedSlot::Forced { expr, value } => {
                        // SAFETY: caller's contract.
                        let er = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(expr, cx) });
                        RootedFormal::Forced { expr: er, value, obj: root_opt_obj(cx, s, value) }
                    }
                    MaterializedSlot::Default(expr) => {
                        // SAFETY: caller's contract.
                        let er = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(expr, cx) });
                        RootedFormal::Default(er)
                    }
                    MaterializedSlot::Missing => RootedFormal::Missing,
                    MaterializedSlot::Unbound => RootedFormal::Missing,
                };
                formals.push(rf);
            }
            let locals = f.locals.iter().map(|&(idx, sl)| (idx, sl, root_opt_obj(cx, s, sl))).collect();
            let regs = f.regs.iter().map(|&(r, sl)| (r, sl, root_opt_obj(cx, s, sl))).collect();
            rooted.push(RootedDeoptFrame {
                fun,
                code,
                call,
                resume_pc: f.resume_pc,
                dst_reg: f.dst_reg,
                formals,
                locals,
                regs,
                visible: f.visible,
            });
        }
        // Now that every raw `Sexp` is rooted in `s`, safely allocate any
        // `STRSXP` values for constant-string formals, locals, and VM registers.
        for (fi, slot_i, str_idx) in pending_formal_strs {
            let Some(s_val) = const_strings.get(str_idx as usize) else {
                return Err(cx.error("robigo: opt-tier deopt string constant index out of range"));
            };
            let bytes = s_val.as_bytes();
            let sexp = cx.retry_alloc(|cx| Ok(cx.mk_string(bytes, robigo_rtcore::Encoding::Native)?.sexp()))?;
            // SAFETY: `sexp` was just allocated on `cx`.
            let r = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(sexp, cx) });
            // SAFETY: `sexp` is rooted in `r`.
            let sl = unsafe { Slot::object(sexp) };
            rooted[fi].formals[slot_i] = RootedFormal::Value(sl, Some(r));
        }
        for (fi, f) in frames.iter().enumerate() {
            for &(slot_idx, str_idx) in &f.str_locals {
                let Some(s_val) = const_strings.get(str_idx as usize) else {
                    return Err(cx.error("robigo: opt-tier deopt string constant index out of range"));
                };
                let bytes = s_val.as_bytes();
                let sexp = cx.retry_alloc(|cx| Ok(cx.mk_string(bytes, robigo_rtcore::Encoding::Native)?.sexp()))?;
                // SAFETY: `sexp` was just allocated on `cx`.
                let r = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(sexp, cx) });
                // SAFETY: `sexp` is rooted in `r`.
                let sl = unsafe { Slot::object(sexp) };
                rooted[fi].locals.push((slot_idx, sl, Some(r)));
            }
            for &(reg, str_idx) in &f.str_regs {
                let Some(s_val) = const_strings.get(str_idx as usize) else {
                    return Err(cx.error("robigo: opt-tier deopt string constant index out of range"));
                };
                let bytes = s_val.as_bytes();
                let sexp = cx.retry_alloc(|cx| Ok(cx.mk_string(bytes, robigo_rtcore::Encoding::Native)?.sexp()))?;
                // SAFETY: `sexp` was just allocated on `cx`.
                let r = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(sexp, cx) });
                // SAFETY: `sexp` is rooted in `r`.
                let sl = unsafe { Slot::object(sexp) };
                rooted[fi].regs.push((reg, sl, Some(r)));
            }
        }
        resume_chain(cx, &rooted, 0, caller_rho_root, out_slot, unboxed_out)
    })
}

fn root_opt_obj<'s>(cx: &Cx, s: robigo_rtcore::Scope<'s>, slot: Slot) -> Option<Root<'s>> {
    slot.as_object().map(|obj| {
        // SAFETY: `obj` is live in `cx`'s isolate at materialization entry.
        s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(obj, cx) })
    })
}

fn refresh_slot(cx: &Cx, raw: Slot, rooted: Option<Root<'_>>) -> Slot {
    match rooted {
        // SAFETY: `r.bind(cx).sexp()` is a live rooted `Sexp` of `cx`'s isolate.
        Some(r) => unsafe { Slot::object(r.bind(cx).sexp()) },
        None => raw,
    }
}

enum RootedFormal<'s> {
    Value(Slot, Option<Root<'s>>),
    Delayed { expr: Root<'s>, precomputed: Option<(Slot, Option<Root<'s>>)>, bytecode: bool },
    Forced { expr: Root<'s>, value: Slot, obj: Option<Root<'s>> },
    Default(Root<'s>),
    Missing,
}

struct RootedDeoptFrame<'s> {
    fun: Root<'s>,
    code: Root<'s>,
    call: Root<'s>,
    resume_pc: usize,
    dst_reg: Option<Reg>,
    formals: Vec<RootedFormal<'s>>,
    locals: Vec<(usize, Slot, Option<Root<'s>>)>,
    regs: Vec<(Reg, Slot, Option<Root<'s>>)>,
    visible: u8,
}

fn resume_chain(
    cx: &mut Cx,
    frames: &[RootedDeoptFrame<'_>],
    idx: usize,
    caller_rho: Root<'_>,
    out_slot: NonNull<Slot>,
    unboxed_out: bool,
) -> RResult<bool> {
    let f = &frames[idx];
    let is_innermost = idx + 1 == frames.len();

    cx.scope(|cx, s| {
        // 1. Extract frame shape (`code`'s shape) and closure enclosure (`CLOENV(fun)`).
        let (shape, enclos) = {
            let code_sexp = f.code.bind(cx).sexp();
            let fun_sexp = f.fun.bind(cx).sexp();
            // SAFETY: `code_sexp` is a live rooted Code object; `fun_sexp` is a live rooted CLOSXP.
            let v = unsafe { crate::code::View::of(code_sexp) };
            // SAFETY: `v.shape` is live in `code_sexp`; `fun_sexp.tag()` is live `CLOENV`.
            let sh = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(v.shape, cx) });
            // SAFETY: `fun_sexp.tag()` is live `CLOENV`.
            let en = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(fun_sexp.tag(), cx) });
            (sh, en)
        };

        // 2. Build formal `SlotInit` descriptors, boxing unboxed scalars safely.
        let mut slot_inits: Vec<SlotInit<'_>> = Vec::with_capacity(f.formals.len());
        for rf in &f.formals {
            match rf {
                RootedFormal::Value(raw, obj) => {
                    let sl = refresh_slot(cx, *raw, *obj);
                    let r = root_slot(cx, s, sl)?;
                    slot_inits.push(SlotInit::Value(r));
                }
                RootedFormal::Delayed { expr, precomputed, bytecode } => {
                    let val = match precomputed {
                        Some((raw, obj)) => {
                            let sl = refresh_slot(cx, *raw, *obj);
                            Some(root_slot(cx, s, sl)?)
                        }
                        None => None,
                    };
                    slot_inits.push(SlotInit::Delayed { expr: *expr, value: val, bytecode: *bytecode });
                }
                RootedFormal::Forced { expr, value, obj } => {
                    let sl = refresh_slot(cx, *value, *obj);
                    let vr = root_slot(cx, s, sl)?;
                    slot_inits.push(SlotInit::Forced { expr: *expr, value: vr });
                }
                RootedFormal::Default(expr) => {
                    slot_inits.push(SlotInit::Default(*expr));
                }
                RootedFormal::Missing => {
                    slot_inits.push(SlotInit::Missing);
                }
            }
        }

        // 3. Allocate the slot frame (`newrho`) with exact formal states.
        let newrho_out = s.out(cx);
        let newrho = newrho_out.root();
        cx.new_closure_frame(shape, enclos, caller_rho, &slot_inits, newrho_out)?;

        // 4. Bind any local slots modified before deoptimization in exact
        //    definition order so `ls(sorted = FALSE)` and reads match GNU R.
        if !f.locals.is_empty() {
            let mut binds: Vec<(usize, Root<'_>)> = Vec::with_capacity(f.locals.len());
            for &(slot_idx, raw, obj) in &f.locals {
                let sl = refresh_slot(cx, raw, obj);
                let r = root_slot(cx, s, sl)?;
                binds.push((slot_idx, r));
            }
            cx.bind_frame_slots(newrho, &binds)?;
        }

        // 5. Push a real GNU R `RCNTXT` (`ctxt::RETURN`) on the context chain!
        let res_out = s.out(cx);
        let res_root = res_out.root();
        let nil = cx.nil().sexp();
        let mut on_exit = |cx: &mut Cx, expr: Root<'_>, env: Root<'_>| -> RResult<()> {
            cx.scope(|cx, s| {
                let o = s.out(cx);
                crate::eval::eval(cx, expr, env, o)
            })
        };

        let ctx_res = cx.with_reserved(move |cx, rec_slot: robigo_rtcore::Reserved<'_, ()>| {
            let g = cx.global_context();
            let sysparent =
                if g.callflag() == ctxt::GENERIC { g.sysparent().sexp() } else { caller_rho.bind(cx).sexp() };
            let spec = RawFunctionContext {
                callflag: ctxt::RETURN,
                call: f.call.bind(cx).sexp(),
                cloenv: newrho.bind(cx).sexp(),
                sysparent,
                callfun: f.fun.bind(cx).sexp(),
                promargs: Ok(nil),
            };
            // SAFETY: every object in `spec` is rooted in `s` or live on the context stack.
            unsafe {
                cx.function_context_raw(rec_slot, &spec, res_out, &mut on_exit, |cx, _id, out| {
                    let slot = NonNull::new_unchecked(out.root().as_ptr() as *mut Slot);
                    if is_innermost {
                        let init_regs: Vec<(Reg, Slot)> =
                            f.regs.iter().map(|&(r, raw, obj)| (r, refresh_slot(cx, raw, obj))).collect();
                        vm::exec_from_pc(
                            cx,
                            f.code.bind(cx).sexp(),
                            newrho.bind(cx).sexp(),
                            slot,
                            true,
                            unboxed_out,
                            f.resume_pc,
                            &init_regs,
                            f.visible,
                        )
                    } else {
                        // Outer inlined frame: first resume inner frame(s) under THIS
                        // live `RCNTXT` and `newrho` (so `sys.frames()`, `sys.calls()`,
                        // `parent.frame()`, `on.exit()`, and unwinds see this frame!).
                        // Keep the inner return value rooted in a scope spanning
                        // `vm::exec_from_pc` so moving GC can never invalidate it.
                        cx.scope(|cx, inner_s| {
                            let inner_out = inner_s.out(cx);
                            let inner_ptr = NonNull::new_unchecked(inner_out.root().as_ptr() as *mut Slot);
                            let _inner_unboxed = resume_chain(cx, frames, idx + 1, newrho, inner_ptr, true)?;
                            let inner_res_slot = inner_ptr.read();
                            // Reconstruct outer frame's live registers after inner call returns
                            // (inner call may have triggered moving GC, so re-read rooted objs!).
                            let mut init_regs: Vec<(Reg, Slot)> =
                                f.regs.iter().map(|&(r, raw, obj)| (r, refresh_slot(cx, raw, obj))).collect();
                            let dst = f.dst_reg.expect("outer inlined frame must specify dst_reg");
                            if let Some(existing) = init_regs.iter_mut().find(|(r, _)| *r == dst) {
                                existing.1 = inner_res_slot;
                            } else {
                                init_regs.push((dst, inner_res_slot));
                            }
                            vm::exec_from_pc(
                                cx,
                                f.code.bind(cx).sexp(),
                                newrho.bind(cx).sexp(),
                                slot,
                                true,
                                unboxed_out,
                                f.resume_pc,
                                &init_regs,
                                f.visible,
                            )
                        })
                    }
                })
            }
        });

        let unboxed = match ctx_res {
            Ok(u) => u,
            Err(e) => {
                cx.end_call(newrho, false);
                return Err(e);
            }
        };

        // 6. Standard closure exit cleanup (`ADJUST_ENVIR_REFCNTS` + frame recycling).
        cx.cleanup_envir(newrho, if unboxed { None } else { Some(res_root) });
        cx.end_call(newrho, true);

        // 7. Transfer result to caller's `out_slot`.
        // SAFETY: `res_root` holds the finalized result (unboxed or rooted object);
        // `out_slot` is caller's empty live value-stack slot.
        unsafe {
            let final_slot = res_root.as_ptr().read();
            out_slot.write(final_slot);
        }
        Ok(unboxed)
    })
}
