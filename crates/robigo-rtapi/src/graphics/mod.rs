//! Pure-Rust GNU R 4.6.2 Graphics Engine (`GE*`, `R_GE_*`, devices, colors,
//! patterns, clip paths, masks, axis/pretty, contourLines, plotmath, snapshots,
//! and graphics events).
//!
//! All mutable state is stored lazily per-isolate in [`state::GraphicsState`]
//! via `Cx::ext` (L6), adding zero startup overhead on `--vanilla -e 1`.

pub(crate) mod abi;
pub(crate) mod axis_contour;
pub(crate) mod colors_patterns;
pub(crate) mod devices;
pub(crate) mod engine;
pub(crate) mod plotmath;
pub(crate) mod state;

#[cfg(not(robigo_no_c))]
pub use axis_contour::*;
#[cfg(not(robigo_no_c))]
pub use colors_patterns::*;
#[cfg(not(robigo_no_c))]
pub use devices::*;
#[cfg(not(robigo_no_c))]
pub use engine::*;
#[cfg(not(robigo_no_c))]
pub use plotmath::*;
