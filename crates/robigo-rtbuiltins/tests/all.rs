//! robigo-rtbuiltins's integration tests, one test binary: each `tests/*.rs` is a
//! module of this file. Under the release profile (thin LTO, one codegen
//! unit) every test binary is a whole-program link of the runtime, about
//! two to five minutes of one CPU each, so one binary instead of one per
//! file is most of `rt-release-crate-tests`' build
//! (docs/ledger/g4/2026-12-08-release-crate-tests.md).
//!
//! A new test file gets a line here; one that needs a process of its own
//! (it sets the process's environment, counts its isolates, reruns this
//! binary by test name, or a script runs it alone) gets a `[[test]]` of its
//! own in Cargo.toml with the reason instead. scripts/test-rt-ci.py fails
//! on a file that is in neither, which would never run.
//!
//! `#[path]` keeps each file's own `mod common;` (and `#[path]`s) resolving
//! in `tests/`, as in a binary of its own: each module has its own copy of
//! the helpers, statics included, as before.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![allow(clippy::duplicate_mod)]

#[path = "envir.rs"]
mod envir;
#[path = "hook_cost.rs"]
mod hook_cost;
#[path = "hooks.rs"]
mod hooks;
#[path = "isolates.rs"]
mod isolates;
#[path = "match_args.rs"]
mod match_args;
#[path = "oracle.rs"]
mod oracle;
