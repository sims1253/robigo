//! The native tier of a build without robigo-rt's `jit` feature: none. Every
//! entry declines, so the VM runs everything, as under `ROBIGO_JIT=0` with
//! the feature on (`super::Config::for_build` turns the tiers off, so the
//! back-edge mask never asks [`Off::on_backjmp`] for anything but its poll).

use super::{Stats, Tier};
use crate::vm::Act;
use robigo_heap::Sexp;
use robigo_rtcore::{Cx, Out, RResult, Root, Slot};
use std::ptr::NonNull;

/// No native tier: [`super::Active`] without the `jit` feature.
pub struct Off;

impl Tier for Off {
    type Hot = ();

    #[inline(always)]
    fn on_backjmp(_cx: &mut Cx, _act: &mut Act, target: usize, _backjmp_pc: usize) -> RResult<usize> {
        Ok(target)
    }

    #[inline(always)]
    unsafe fn may_be_native(_fun: Sexp) -> bool {
        false
    }

    #[inline(always)]
    unsafe fn try_call(_cx: &mut Cx, _act: &Act, _out_slot: NonNull<Slot>, _fun: Sexp, _call: Sexp) -> RResult<bool> {
        Ok(false)
    }

    #[inline(always)]
    fn try_apply<'o>(
        _cx: &mut Cx,
        _call: Root<'_>,
        _fun: Root<'_>,
        _rho: Root<'_>,
        _x: Root<'_>,
        _ind: Root<'_>,
        out: Out<'o>,
    ) -> RResult<Option<Out<'o>>> {
        Ok(Some(out))
    }

    #[inline(always)]
    fn apply_batch() -> Option<robigo_rtbuiltins::apply::ApplyBatch> {
        None
    }

    #[inline(always)]
    fn try_fuse_vec(_cx: &mut Cx, _act: &mut Act, _v: &crate::code::View, _pc: usize) -> RResult<Option<usize>> {
        Ok(None)
    }

    #[inline(always)]
    fn stats(_cx: &Cx) -> Stats {
        Stats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_jit::{self, Config};
    use robigo_rtcore::OwnedIsolate;

    #[test]
    fn off_tier_clamps_config_and_declines() {
        let cfg = Config::parse(Some("1"), Some("+loops,+closures,eager,report")).unwrap().for_build();
        assert!(!cfg.on && !cfg.loops && !cfg.closures && cfg.report);
        assert!(Off::apply_batch().is_none());
        let mut iso = OwnedIsolate::new();
        let st = native_jit::stats(iso.cx());
        assert_eq!(st.loops_compiled, 0);
        assert_eq!(st.closures_compiled, 0);
        assert_eq!(st.loop_entries, 0);
        assert_eq!(st.closure_entries, 0);
    }
}
