//! Pure-Rust port of GNU R 4.6.2's `grid/src/clippath.c`.

use super::state::{GSS_RESOLVINGPATH, set_grid_state_element};
use super::util::{call_grid_fn, inherits, scalar_logical};
use crate::graphics::abi::GEDevDesc;
use robigo_rtcore::{Cx, RResult, Root, Scope};

// R: grid/src/clippath.c:isClipPath
pub(crate) fn is_clip_path(cx: &Cx, clip: Root<'_>) -> bool {
    inherits(cx, clip, b"GridClipPath")
}

// R: grid/src/clippath.c:resolveClipPath
pub(crate) fn resolve_clip_path<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    path: Root<'_>,
    dd: *mut GEDevDesc,
) -> RResult<Root<'s>> {
    let t = scalar_logical(cx, s, true)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, t);
    let result = call_grid_fn(cx, s, b"resolveClipPath", &[path]);
    let f = scalar_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);
    result
}
