//! Scalar primitive calls shared by bytecode loops, pure closures and apply's
//! expression compiler. All arguments have already passed the plain-scalar
//! guards. A warning or dispatch must happen in the VM.

use super::abi::{JType, OFF_CTX_OP_LOST};
use super::loops::{emit_int_to_real, emit_to_lgl};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{Block, FuncRef, InstBuilder, MemFlagsData, Value, types};
use cranelift_frontend::FunctionBuilder;
use robigo_rtbuiltins::kernel::arith::NA_INTEGER;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScalarBuiltin {
    Abs,
    Trunc,
    Min,
    Max,
    Length,
    AsInteger,
    AsDouble,
    AsLogical,
    IsNa,
    IsNan,
    IsFinite,
    IsInfinite,
    Log10,
    Log2,
}

impl ScalarBuiltin {
    pub(super) fn parse(name: &str, nargs: u16) -> Option<Self> {
        Some(match (name, nargs) {
            ("abs", 1) => Self::Abs,
            ("trunc", 1) => Self::Trunc,
            ("min", 2) => Self::Min,
            ("max", 2) => Self::Max,
            ("length", 1) => Self::Length,
            ("as.integer", 1) => Self::AsInteger,
            ("as.double" | "as.numeric", 1) => Self::AsDouble,
            ("as.logical", 1) => Self::AsLogical,
            ("is.na", 1) => Self::IsNa,
            ("is.nan", 1) => Self::IsNan,
            ("is.finite", 1) => Self::IsFinite,
            ("is.infinite", 1) => Self::IsInfinite,
            ("log10", 1) => Self::Log10,
            ("log2", 1) => Self::Log2,
            _ => return None,
        })
    }

    pub(super) fn result(self, a: JType, b: Option<JType>) -> JType {
        match self {
            Self::IsNa | Self::IsNan | Self::IsFinite | Self::IsInfinite | Self::AsLogical => JType::Lgl,
            Self::Length | Self::AsInteger => JType::Int,
            Self::AsDouble | Self::Trunc | Self::Log10 | Self::Log2 => JType::Real,
            Self::Abs | Self::Min | Self::Max if a == JType::Real || b == Some(JType::Real) => JType::Real,
            Self::Abs | Self::Min | Self::Max => JType::Int,
        }
    }

    // Coercion can forward its argument. lapply must preserve its identity.
    pub(super) fn fresh(self) -> bool {
        !matches!(self, Self::AsInteger | Self::AsDouble | Self::AsLogical)
    }

    // Keep a single copy of this lowering for loops, closures and apply.
    // The loop builder creates a deopt block only if the operation needs it.
    #[inline(never)]
    pub(super) fn emit(
        self,
        fb: &mut FunctionBuilder,
        ctx_ptr: Value,
        logbase_ref: FuncRef,
        (a, ta): (Value, JType),
        b: Option<(Value, JType)>,
        bail: &mut dyn FnMut(&mut FunctionBuilder) -> Block,
    ) -> Value {
        let real = |fb: &mut FunctionBuilder, x, t| if t == JType::Real { x } else { emit_int_to_real(fb, x) };
        match self {
            Self::Length => fb.ins().iconst(types::I32, 1),
            Self::AsDouble => real(fb, a, ta),
            Self::AsLogical => emit_to_lgl(fb, a, ta),
            Self::AsInteger if ta == JType::Real => {
                let block = bail(fb);
                emit_integer_from_real(fb, a, block)
            }
            Self::AsInteger => a,
            // R: arithmetic.c:do_abs. Wrapping integer abs leaves INT_MIN (NA) intact.
            Self::Abs if ta == JType::Real => fb.ins().fabs(a),
            Self::Abs => fb.ins().iabs(a),
            Self::Trunc => {
                let x = real(fb, a, ta);
                let nan = fb.ins().fcmp(FloatCC::Unordered, x, x);
                let tr = fb.ins().trunc(x);
                fb.ins().select(nan, x, tr)
            }
            Self::Log10 | Self::Log2 => {
                // R: arithmetic.c:do_log1arg -> logbase(x, 10.0 | 2.0).
                let x = real(fb, a, ta);
                let base = fb.ins().f64const(if self == Self::Log10 { 10.0 } else { 2.0 });
                let call = fb.ins().call(logbase_ref, &[ctx_ptr, x, base]);
                let v = fb.inst_results(call)[0];
                let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
                let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
                let ok = fb.create_block();
                let block = bail(fb);
                fb.ins().brif(lost_nz, block, &[], ok, &[]);
                fb.switch_to_block(ok);
                v
            }
            Self::Min | Self::Max => {
                // R: summary.c:do_summary. Keep the first signed zero on ties.
                // Leave NA vs NaN precedence and payloads to the VM.
                let (b, tb) = b.unwrap();
                let max = self == Self::Max;
                if ta == JType::Real || tb == JType::Real {
                    let x = real(fb, a, ta);
                    let y = real(fb, b, tb);
                    let nan = fb.ins().fcmp(FloatCC::Unordered, x, y);
                    let ok = fb.create_block();
                    let block = bail(fb);
                    fb.ins().brif(nan, block, &[], ok, &[]);
                    fb.switch_to_block(ok);
                    let cc = if max { FloatCC::GreaterThan } else { FloatCC::LessThan };
                    let take_y = fb.ins().fcmp(cc, y, x);
                    fb.ins().select(take_y, y, x)
                } else {
                    let min = fb.ins().smin(a, b);
                    if !max {
                        return min;
                    }
                    let na = fb.ins().icmp_imm_s(IntCC::Equal, min, NA_INTEGER as i64);
                    let m = fb.ins().smax(a, b);
                    fb.ins().select(na, min, m)
                }
            }
            Self::IsNa | Self::IsNan | Self::IsFinite | Self::IsInfinite => {
                let test = match (self, ta) {
                    (Self::IsFinite, JType::Real) => {
                        let inf = fb.ins().f64const(f64::INFINITY);
                        let abs = fb.ins().fabs(a);
                        fb.ins().fcmp(FloatCC::LessThan, abs, inf)
                    }
                    (Self::IsInfinite, JType::Real) => {
                        let inf = fb.ins().f64const(f64::INFINITY);
                        let abs = fb.ins().fabs(a);
                        fb.ins().fcmp(FloatCC::Equal, abs, inf)
                    }
                    (Self::IsNan, JType::Real) => {
                        // R: arithmetic.c:R_IsNaN excludes NA's low word, even after quieting.
                        let bits = fb.ins().bitcast(types::I64, MemFlagsData::new(), a);
                        let lo = fb.ins().ireduce(types::I32, bits);
                        let other = fb.ins().icmp_imm_s(IntCC::NotEqual, lo, 1954);
                        let nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
                        fb.ins().band(nan, other)
                    }
                    (_, JType::Real) => fb.ins().fcmp(FloatCC::Unordered, a, a),
                    (Self::IsNan | Self::IsInfinite, _) => return fb.ins().iconst(types::I32, 0),
                    (Self::IsFinite, _) => fb.ins().icmp_imm_s(IntCC::NotEqual, a, NA_INTEGER as i64),
                    _ => fb.ins().icmp_imm_s(IntCC::Equal, a, NA_INTEGER as i64),
                };
                fb.ins().uextend(types::I32, test)
            }
        }
    }
}

/// Coerce a `Real` scalar to `i32` (R: coerce.c:IntegerFromReal):
/// `NaN -> NA_INTEGER` without warning; out-of-range (`>= 2147483648.0 || <= -2147483648.0`)
/// deopts so the VM emits `"NAs introduced by coercion to integer range"` (`#486`).
pub(super) fn emit_integer_from_real(fb: &mut FunctionBuilder, v: Value, deopt: Block) -> Value {
    let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
    let is_nan = fb.ins().fcmp(FloatCC::Unordered, v, v);
    let check_blk = fb.create_block();
    let join_blk = fb.create_block();
    fb.append_block_param(join_blk, types::I32);
    fb.ins().brif(is_nan, join_blk, &[na.into()], check_blk, &[]);
    fb.switch_to_block(check_blk);
    let max_f = fb.ins().f64const(i32::MAX as f64 + 1.0);
    let min_f = fb.ins().f64const(i32::MIN as f64);
    let gt = fb.ins().fcmp(FloatCC::GreaterThanOrEqual, v, max_f);
    let le = fb.ins().fcmp(FloatCC::LessThanOrEqual, v, min_f);
    let oob = fb.ins().bor(gt, le);
    let ok_blk = fb.create_block();
    fb.ins().brif(oob, deopt, &[], ok_blk, &[]);
    fb.switch_to_block(ok_blk);
    let iv = fb.ins().fcvt_to_sint(types::I32, v);
    fb.ins().jump(join_blk, &[iv.into()]);
    fb.switch_to_block(join_blk);
    fb.block_params(join_blk)[0]
}
