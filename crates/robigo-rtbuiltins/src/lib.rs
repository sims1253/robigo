//! robigo-rtbuiltins: G3's `.Primitive` and `.Internal` layer, ported from
//! GNU R 4.6.2's C sources one module per file (`docs/g3.md` §10), over the
//! safe facade of `robigo-rtcore` (§2.4).
//!
//! - [`registry`]: the builtins, one row each with names.c's columns
//!   (`code`, the `eval` digits, arity, deparse info) and an [`Effect`]
//!   class for differential mode. A builtin is a [`BuiltinFn`]:
//!   `fn(cx, call, args, env, out)`.
//! - [`kernel`]: GNU R's arithmetic, comparison and logic on plain data,
//!   shared with the VM's ops (one implementation, §10).
//! - The builtins, by GNU R file: [`arith`] (arithmetic.c), [`relop`]
//!   (relop.c), [`logic`] (logic.c), [`paste`] (paste.c), [`character`]
//!   (character.c), [`grep`] (grep.c), [`envir`] (envir.c).
//! - Their support: [`attrib`] (attrib.c's reads and the order a result's
//!   attributes are built in), [`coerce`] (to character), [`text`]
//!   (`Seql`, `Scollate`, translation), [`util`].
//!
//! A builtin reaches the evaluator, the dispatcher and the condition system
//! through the isolate's hook table (`cx.eval`, `cx.apply`,
//! `cx.try_dispatch`, `cx.force`, `cx.warning_call`), which `rt` installs.
//!
//! No `unsafe` here, ever: what a builtin cannot say safely belongs in the
//! facade.
#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![forbid(unsafe_code)]

// The checkout this crate is built from (.cargo/config.toml): cargo then
// rebuilds the crate when another worktree built it last in a shared
// target directory.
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

/// Restore `robigo-rtbuiltins`'s persisted per-isolate extensions after
/// loading a start image (`TextDomains`, `MathThreads`, `BaseCalls`).
pub fn restore_after_load(
    cx: &mut robigo_rtcore::Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    errors::restore_after_load(cx, restored)?;
    maththreads::restore_after_load(cx, restored)?;
    apply::restore_after_load(cx, restored)?;
    Ok(())
}
