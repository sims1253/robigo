#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![allow(clippy::duplicate_mod)]

#[path = "alloc.rs"]
mod alloc;
#[path = "capi.rs"]
mod capi;
#[path = "capi_stats_methods.rs"]
mod capi_stats_methods;
#[path = "cli.rs"]
mod cli;
#[path = "dispatch_log.rs"]
mod dispatch_log;
#[path = "dynload.rs"]
mod dynload;
#[path = "fast_tolerance.rs"]
mod fast_tolerance;
#[path = "fetch_scan.rs"]
mod fetch_scan;
#[path = "file_process.rs"]
mod file_process;
#[path = "front_end.rs"]
mod front_end;
#[path = "grdevices_graphics.rs"]
mod grdevices_graphics;
#[path = "grid_pkg.rs"]
mod grid_pkg;
#[path = "huge_stretch.rs"]
mod huge_stretch;
#[path = "image_audit.rs"]
mod image_audit;
#[path = "jit_strategy.rs"]
mod jit_strategy;
#[path = "late_freeze.rs"]
mod late_freeze;
#[path = "late_freeze_switch.rs"]
mod late_freeze_switch;
#[path = "native_trace.rs"]
mod native_trace;
#[path = "pkgs_splines_parallel.rs"]
mod pkgs_splines_parallel;
#[path = "rdb_crosscheck.rs"]
mod rdb_crosscheck;
#[path = "ref_eval.rs"]
mod ref_eval;
#[path = "rust_methods_utils.rs"]
mod rust_methods_utils;
#[path = "sigint.rs"]
mod sigint;
#[path = "start_image.rs"]
mod start_image;
#[path = "start_inputs.rs"]
mod start_inputs;
#[path = "stats_kernels.rs"]
mod stats_kernels;
#[path = "stats_part1.rs"]
mod stats_part1;
#[path = "stats_part2.rs"]
mod stats_part2;
#[path = "tools_pkg.rs"]
mod tools_pkg;
#[path = "toplevel.rs"]
mod toplevel;
#[path = "zero_so_stats.rs"]
mod zero_so_stats;
