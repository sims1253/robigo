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
