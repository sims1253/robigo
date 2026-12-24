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
