#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![forbid(unsafe_code)]

const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

pub mod apply;
pub mod arith;
pub mod array;
pub mod attrib;
pub mod bind;
pub mod builtin;
pub mod bytecode;
pub mod character;
pub mod coerce;
pub mod complex;
pub mod context;
pub mod cum;
pub mod datetime;
pub mod debug;
pub mod dist;
pub mod envir;
pub mod errors;
pub mod glob;
pub mod grep;
pub mod identical;
pub mod is;
pub mod kernel;
pub mod lapack;
pub mod logic;
pub mod math;
pub mod maththreads;
pub mod names;
pub mod options;
pub mod paste;
pub mod platform;
pub mod random;
pub mod raw;
pub mod registry;
pub mod relop;
pub mod renviron;
pub mod rng;
pub mod seq;
pub mod sort;
pub mod split;
pub mod sprintf;
pub mod subassign;
pub mod subscript;
pub mod subset;
pub mod summary;
pub mod sysinfo;
pub mod sysutils;
pub mod text;
pub mod times;
pub mod unique;
pub mod util;
pub mod version;

pub use registry::{BUILTINS, Builtin, BuiltinFn, Effect, PpInfo, PpKind, Prec, Visibility};

pub fn restore_after_load(
    cx: &mut robigo_rtcore::Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    errors::restore_after_load(cx, restored)?;
    maththreads::restore_after_load(cx, restored)?;
    apply::restore_after_load(cx, restored)?;
    Ok(())
}
