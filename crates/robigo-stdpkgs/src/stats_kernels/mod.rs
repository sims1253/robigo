//! Pure-Rust numerical kernels ported from GNU R 4.6.2's `stats` Fortran sources
//! (`src/library/stats/src/*.f`).
//!
//! All 15 Fortran source files are covered:
//! - [`eureka`][]: `eureka.f` (Levinson-Durbin Toeplitz solver for `ar.yw`)
//! - [`hclust`][]: `hclust.f` (hierarchical clustering, all 8 methods + `hcass2`)
//! - [`kmns`][]: `kmns.f` (Hartigan-Wong k-means: `kmns`, `optra`, `qtran`)
//! - [`lminfl`][]: `lminfl.f` (linear model leave-one-out influence diagnostics)
//! - [`loess`][]: `loessf.f` (LOESS local polynomial regression)
//! - [`port`][]: `portsrc.f` (PORT optimizer for `nlminb` and `nls(..., algorithm="port")`)
//! - [`ppr`][]: `ppr.f` (projection pursuit regression and Friedman's SuperSmoother)
//! - [`splines`][]: `bsplvd.f`, `bvalue.f`, `bvalus.f`, `qsbart.f`, `sgram.f`, `sinerp.f`,
//!   `sslvrg.f`, `stxwx.f` (smoothing splines for `smooth.spline`)
//!
//! This module is `#![forbid(unsafe_code)]`, and has zero global mutable state.
//! `rtapi-cold-text.ld` keeps its code apart from the pages a start touches. Kernels are not
//! marked `#[cold]`: LLVM compiles a cold function for size, and its loops with it. Only
//! helpers that build error or warning text are.
pub mod eureka;
pub mod hclust;
pub mod kmns;
pub mod lminfl;
pub mod loess;
pub mod port;
pub mod ppr;
pub mod splines;
