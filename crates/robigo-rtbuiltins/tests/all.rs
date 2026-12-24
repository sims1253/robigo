#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![allow(clippy::duplicate_mod)]

#[path = "envir.rs"]
mod envir;
#[path = "hooks.rs"]
mod hooks;
#[path = "isolates.rs"]
mod isolates;
#[path = "match_args.rs"]
mod match_args;
#[path = "oracle.rs"]
mod oracle;
