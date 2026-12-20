//! Pure-Rust port of GNU R 4.6.2's `graphics` base-package native library (`graphics.so`).
//!
//! Ported from `R-4.6.2/src/library/graphics/src/{init.c, base.c, graphics.c,
//! par.c, par-common.c, plot.c, plot3d.c, stem.c}`.

pub mod base;
pub mod engine;
pub mod gpar;
mod helpers;
pub mod par;
pub mod plot;
pub mod plot3d;
pub mod stem;
