//! robigo-stdpkgs: safe, pure-Rust implementations of GNU R 4.6.2's standard
//! base packages and numerical/statistical kernels.
//!
//! This crate forbids `unsafe` (`#![forbid(unsafe_code)]`) and depends only on
//! `robigo-rtcore` and leaf crates (never `robigo-rt` or `robigo-rtapi`), so
//! it compiles in parallel with `robigo-rt`. Any runtime or C-ABI boundary
//! callbacks are inverted through [`host::StdPkgsHost`] (connections,
//! filesystem path expansion, console I/O, vector sort) and
//! [`ge::GraphicsHost`] (graphics engine device calls), both installed by
//! `robigo-rtapi`.

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start

pub mod ge;
pub mod graphics;
pub mod grdevices;
pub mod grid;
pub mod host;
pub mod linpack;
pub mod parallel;
pub mod splines;
pub mod stats;
pub mod stats_kernels;
pub mod stats_part2;
pub mod tools;
mod util;
pub mod utils_io;

pub use util::copy_most_attrib;
