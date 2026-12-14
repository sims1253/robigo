//! Native entries and non-local exits with GNU R's semantics: `longjmp` to
//! a context's jump record (`docs/core.md` §5, `docs/g3.md` §6.5). The
//! trampolines are in `shim.c`.
//!
//! The heap keeps no list of contexts: a jump record ([`JmpBuf`]) is a field
//! of the runtime's context record (robigo-rtcore's `RCNTXT`, its
//! `cjmpbuf`), so the runtime's one context chain is also the list of jump
//! targets, and the jumper names the record it jumps to.
//!
//! A native entry is a `try_*` trampoline, which sets the record
//! and calls the code that may jump with no Rust frame in between; it also
//! opens a C segment of the conservative scan for the code it calls. [`jump`]
//! is called only from the thin `extern "C"` wrappers of the C API exports,
//! after their Rust work is done: a `longjmp` crosses no Rust frame but such
//! a wrapper's own, which contains nothing to drop. Rust code propagates
//! exits as `Result`s instead.
//!
//! The trampolines exist where C runs (`c`: every target whose build
//! compiles `shim.c`). Where it runs none (build.rs's `robigo_no_c`:
//! WebAssembly under WASI or no OS) no native code is ever entered, so
//! `none` has a jump record of no size and entries that cannot be reached
//! (G5's platform layer: the capability, not a `cfg` at its callers). The
//! paragraphs above describe `c`.

#[cfg(not(robigo_no_c))]
mod c;
#[cfg(not(robigo_no_c))]
pub use c::*;
#[cfg(robigo_no_c)]
mod none;
#[cfg(robigo_no_c)]
pub use none::*;

/// How the callee of [`try_call6`] returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Ret6 {
    /// A word (pointer or integer): `out` is a `usize`, or null.
    Word = 0,
    /// A `double`: `out` is an `f64`.
    Double = 1,
    /// GNU R's `Rcomplex`, a struct of two doubles: `out` is `[f64; 2]`.
    Complex = 2,
    /// Nothing (`void`): `out` may be null; when non-null, the C trampoline
    /// writes a meaningless word as for [`Ret6::Word`] (its `switch` default).
    Void = 3,
}

/// How the callee of [`try_call65`] returns: a `.Call`/`.External`
/// routine's `SEXP`, or a `.C`/`.Fortran` routine's nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ret65 {
    /// An object word.
    Object,
    /// Nothing: on a target with C the trampoline still stores the callee's
    /// meaningless return word into `out`, which callers must ignore.
    Void,
}
