//! Pure-Rust port of GNU R 4.6.2's `grid/src/mask.c`.

use super::util::{call_grid_fn, inherits};
use crate::graphics::abi::GEDevDesc;
use robigo_rtcore::{Cx, RResult, Root, Scope};

// R: grid/src/mask.c:isMask
pub(crate) fn is_mask(cx: &Cx, mask: Root<'_>) -> bool {
    inherits(cx, mask, b"GridMask")
}

// R: grid/src/mask.c:resolveMask
pub(crate) fn resolve_mask<'s>(cx: &mut Cx, s: Scope<'s>, mask: Root<'_>, _dd: *mut GEDevDesc) -> RResult<Root<'s>> {
    call_grid_fn(cx, s, b"resolveMask", &[mask])
}
