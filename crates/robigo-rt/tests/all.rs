//! robigo-rt's integration tests, one test binary: each `tests/*.rs` is a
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

#[path = "args.rs"]
mod args;
#[path = "attrib.rs"]
mod attrib;
#[path = "author.rs"]
mod author;
#[path = "code_source.rs"]
mod code_source;
#[path = "cost.rs"]
mod cost;
#[path = "dap.rs"]
mod dap;
#[path = "deparse_force.rs"]
mod deparse_force;
#[path = "early_bytecode.rs"]
mod early_bytecode;
#[path = "finalizers.rs"]
mod finalizers;
#[path = "frame_profile.rs"]
mod frame_profile;
#[path = "framestate.rs"]
mod framestate;
#[path = "g6probe_and_ns_intrinsics.rs"]
mod g6probe_and_ns_intrinsics;
#[path = "hook_cost.rs"]
mod hook_cost;
#[path = "inline.rs"]
mod inline;
#[path = "isolate_state.rs"]
mod isolate_state;
#[path = "jit.rs"]
mod jit;
#[path = "links.rs"]
mod links;
#[path = "memory.rs"]
mod memory;
#[path = "native_jit.rs"]
mod native_jit;
#[path = "opt_deopt.rs"]
mod opt_deopt;
#[path = "panic_recovery.rs"]
mod panic_recovery;
#[path = "prof.rs"]
mod prof;
#[path = "rdb_roundtrip.rs"]
mod rdb_roundtrip;
#[path = "reader.rs"]
mod reader;
#[path = "s3.rs"]
mod s3;
#[path = "simple_internal.rs"]
mod simple_internal;
#[path = "subset.rs"]
mod subset;
#[path = "vm.rs"]
mod vm;
