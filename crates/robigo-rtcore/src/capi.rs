//! The C API's per-isolate state (docs/g3.md §11, L6; §3 "What a collection
//! marks", item 1): the globals GNU R keeps for C code (`R_NilValue`,
//! `R_GlobalEnv`, the symbol shortcuts, the protect stack `R_PPStack` with
//! `R_PPStackTop`, `R_alloc`'s stack `R_VStack`) in one block per isolate,
//! [`CGlobals`], the layout robigo's `include/robigo_capi.h` declares.
//!
//! C reaches the block through the C API's one thread-local, `robigo_cg`
//! (`capi.c`, initial-exec): every native entry makes it the block of the
//! isolate whose code it calls and restores the previous one when the code
//! returns or is left ([`Cx::call_out`]), so several isolates may run on
//! one thread, one at a time, and on several threads at once. Between
//! native calls it names the isolate made on the thread ([`adopt_home`]),
//! so C that interrupts R code there (a signal handler) finds the globals,
//! as it finds GNU R's.
//!
//! The protect stack and `R_VStack` are precise roots; a context saves
//! their tops when it is pushed and an exit restores them at its stop, as
//! GNU R's `begincontext` and `R_restore_globals` do (`context.rs`). The
//! objects the block names directly are this isolate's constants, fixed
//! environments and symbols, marked as seen by C when the isolate is made:
//! `ROBIGO_GC_MOVE=1` never moves them, so C's copies stay right.

#![allow(unsafe_code)]

use crate::isolate::{Cx, Isolate};
use crate::sym::RSym;
use robigo_heap::{Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError, Sexp, Trace, Visitor, types};
use std::cell::Cell;
use std::ffi::c_int;
#[cfg(not(any(miri, robigo_no_c)))]
use std::ffi::{CStr, c_char};

/// The symbol shortcuts' count (`ROBIGO_CAPI_SYMBOLS` in `robigo_capi.h`).
pub const SYMBOLS: usize = 41;

/// GNU R's default protect stack size (`R_PPSSIZE`, Defn.h), its upper
/// bound (`--max-ppsize`, CommandLineArgs.c), and its red zone
/// (`PP_REDZONE_SIZE`, memory.c): room the stack keeps past its size for
/// the error report of an overflow.
pub const PPSTACK_SIZE: usize = 50_000;
pub const MAX_PPSTACK_SIZE: usize = 500_000;
pub const PP_REDZONE: usize = 1000;

/// The per-isolate C globals, as `robigo_capi.h` declares them. C reads and
/// writes the cells while the isolate's capability is suspended; Rust code
/// reads them through `Cx`.
#[repr(C)]
pub struct CGlobals {
    pub(crate) nil: Sexp,
    pub(crate) global_env: Sexp,
    pub(crate) empty_env: Sexp,
    pub(crate) base_env: Sexp,
    pub(crate) base_namespace: Sexp,
    pub(crate) unbound: Sexp,
    pub(crate) missing_arg: Sexp,
    pub(crate) na_string: Sexp,
    pub(crate) blank_string: Sexp,
    pub(crate) blank_scalar_string: Sexp,
    pub(crate) symbols: [Sexp; SYMBOLS],
    pub(crate) ppstack: *mut Cell<Sexp>,
    pub(crate) pptop: Cell<c_int>,
    /// `R_PPStackSize`: [`PPSTACK_SIZE`], the red zone added while an
    /// overflow's handlers run ([`Cx::open_pp_red_zone`])
    pub(crate) ppsize: Cell<c_int>,
    pub(crate) vstack: Cell<Sexp>,
    pub(crate) gc_move: Cell<c_int>,
    /// GNU R's parser globals (Defn.h's `R_ParseError`,
    /// `R_ParseContextLast`, `R_ParseContextLine`, `R_ParseErrorMsg`,
    /// `R_ParseContext`, of GNU R's types and sizes): a native's parser
    /// writes them, `parseError` reads them.
    pub parse_error: Cell<c_int>,
    pub parse_context_last: Cell<c_int>,
    pub parse_context_line: Cell<c_int>,
    pub parse_error_msg: std::cell::UnsafeCell<[u8; PARSE_ERROR_SIZE]>,
    pub parse_context: std::cell::UnsafeCell<[u8; PARSE_CONTEXT_SIZE]>,
    /// Defn.h's `mbcslocale` and `R_MB_CUR_MAX`: the isolate's `LC_CTYPE`'s
    /// ([`CGlobals::set_locale`]).
    pub(crate) mbcslocale: Cell<c_int>,
    pub(crate) mb_cur_max: Cell<c_int>,
    /// the isolate (`*mut Isolate`, opaque to C)
    pub(crate) isolate: *mut std::ffi::c_void,
    /// `R_NamespaceRegistry` (Rinternals.h's legacy non-API variable): last,
    /// so a library built against an older robigo_capi.h reads every other
    /// field where it was
    pub(crate) namespace_registry: Sexp,
}

/// A copy of GNU R's parser globals (`Cx::c_parse_state`).
#[derive(Clone, Copy, Debug)]
pub struct CParseState {
    pub error: c_int,
    pub msg: [u8; PARSE_ERROR_SIZE],
    pub context: [u8; PARSE_CONTEXT_SIZE],
    pub context_last: c_int,
    pub context_line: c_int,
}

/// Defn.h's `PARSE_ERROR_SIZE`.
pub const PARSE_ERROR_SIZE: usize = 256;
/// Defn.h's `PARSE_CONTEXT_SIZE`.
pub const PARSE_CONTEXT_SIZE: usize = 256;

// GNU R's sizes (Defn.h), as capi.c asserts them too
const _: () = {
    assert!(std::mem::size_of::<[u8; PARSE_ERROR_SIZE]>() == 256);
    assert!(std::mem::size_of::<[u8; PARSE_CONTEXT_SIZE]>() == 256);
};

/// GNU R's `mbcslocale` and `R_MB_CUR_MAX` as process data, for a native
/// that declares them itself rather than through `Defn.h` (tools' `text.c`:
/// `LibExtern Rboolean mbcslocale;`), which cannot reach the isolate's
/// block. [`CGlobals::set_locale`] sets them with the block's, so they are
/// the locale of the isolate that set one last: per isolate only through
/// `Defn.h`'s macros (L6's exception for unedited C declaring a global).
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static mbcslocale: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(INITIAL_MBCSLOCALE);
/// See [`mbcslocale`].
#[unsafe(no_mangle)]
pub static R_MB_CUR_MAX: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(INITIAL_MB_CUR_MAX);
/// See [`mbcslocale`]: `utils`'s `utils.c` declares `extern Rboolean utf8locale;`.
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static utf8locale: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// `mbcslocale` and `R_MB_CUR_MAX` before `R_check_locale`, both
/// `INI_as(FALSE)` in Defn.h: the first values of the statics and of each
/// block, until [`CGlobals::set_locale`].
const INITIAL_MBCSLOCALE: c_int = 0;
const INITIAL_MB_CUR_MAX: c_int = 0;

/// `(mbcslocale, R_MB_CUR_MAX)` for a locale, given the C library's
/// `MB_CUR_MAX` in it (`max`). Without one (a C library without the locale,
/// or Miri) glibc's, the oracle image's: 6 in a UTF-8 `LC_CTYPE`, 1 in `C`.
// R: platform.c:R_check_locale (mbcslocale = MB_CUR_MAX > 1,
// R_MB_CUR_MAX = MB_CUR_MAX: the Solaris correction is not Linux's)
fn locale_pair(utf8: bool, max: Option<usize>) -> (c_int, c_int) {
    let max = max.map_or(if utf8 { 6 } else { 1 }, |n| n as c_int);
    ((max > 1) as c_int, max)
}

impl CGlobals {
    /// Set `mbcslocale` and `R_MB_CUR_MAX` from the locale: the C library's
    /// `MB_CUR_MAX` in it ([`crate::clib::mb_cur_max`]), as [`locale_pair`]
    /// makes them.
    pub(crate) fn set_locale(&self, l: crate::Locale) {
        let (mbcs, max) = locale_pair(l.utf8, crate::clib::mb_cur_max(l.utf8));
        self.mbcslocale.set(mbcs);
        self.mb_cur_max.set(max);
        mbcslocale.store(mbcs, std::sync::atomic::Ordering::Relaxed);
        R_MB_CUR_MAX.store(max, std::sync::atomic::Ordering::Relaxed);
        utf8locale.store(l.utf8 as c_int, std::sync::atomic::Ordering::Relaxed);
        update_fallback_locale(self as *const CGlobals, mbcs, max);
    }
}

#[cfg(not(any(miri, robigo_no_c)))]
unsafe extern "C" {
    static robigo_cglobals_layout: [usize; LAYOUT_LEN];
    static robigo_cglobals_layout_len: usize;
    static robigo_cglobals_symbols: [*const c_char; SYMBOLS];
    static robigo_cglobals_nsymbols: usize;
    #[cfg(test)]
    fn robigo_rtcore_cg() -> *mut CGlobals;
    fn robigo_rtcore_attached_cg() -> *mut CGlobals;
    fn robigo_rtcore_set_cg(g: *mut CGlobals);
    #[cfg(test)]
    fn robigo_rtcore_fallback_cg() -> *mut CGlobals;
    fn robigo_rtcore_fallback_set_shared(src: *const CGlobals);
    fn robigo_rtcore_fallback_set_owner(src: *const CGlobals);
    fn robigo_rtcore_fallback_clear_owner();
    fn robigo_rtcore_fallback_set_locale(mbcs: c_int, max: c_int);
    fn robigo_rtcore_home() -> *mut CGlobals;
    fn robigo_rtcore_set_home(g: *mut CGlobals);
}

/// The symbol shortcuts, in `ROBIGO_CAPI_SYMBOLS`' order (their names
/// checked against C's list by [`check_layout`]): pre-installed symbols, so
/// the isolate interns each name once (`R_baseSymbol` and `R_BaseSymbol`
/// are both `base`).
const CAPI_SYMBOLS: [RSym; SYMBOLS] = [
    RSym::AsCharacter,
    RSym::Atsign,
    RSym::Base,
    RSym::Base,
    RSym::Brace,
    RSym::Bracket2,
    RSym::Bracket,
    RSym::Class,
    RSym::Device,
    RSym::DimNames,
    RSym::Dim,
    RSym::Dollar,
    RSym::Dots,
    RSym::DoubleColon,
    RSym::Drop,
    RSym::Eval,
    RSym::Function,
    RSym::LastValue,
    RSym::Levels,
    RSym::Mode,
    RSym::NaRm,
    RSym::Name,
    RSym::Names,
    RSym::NamespaceEnv,
    RSym::Package,
    RSym::Previous,
    RSym::Quote,
    RSym::RowNames,
    RSym::Seeds,
    RSym::SortList,
    RSym::Source,
    RSym::Spec,
    RSym::TripleColon,
    RSym::Tsp,
    RSym::DotDefined,
    RSym::DotMethod,
    RSym::DotPackageName,
    RSym::DotTarget,
    RSym::DotGeneric,
    RSym::Srcfile,
    RSym::Srcref,
];

/// The layout table's length: size, alignment, the ten constants' offsets,
/// the symbols', and the fourteen fields after them (`capi.c` exports its own
/// length, checked against this before the table is read).
#[cfg_attr(any(miri, robigo_no_c), allow(dead_code))]
const LAYOUT_LEN: usize = 2 + 10 + SYMBOLS + 14;

/// The layout `capi.c` exports: size, alignment, each field's offset.
/// Miri and a target without C (`robigo_no_c`) run none: there the Rust
/// table stands in.
pub fn c_layout() -> Vec<usize> {
    #[cfg(not(any(miri, robigo_no_c)))]
    // SAFETY: `capi.c` defines the table and its length as constants; the
    // length is checked to be the declared one before the table is read.
    unsafe {
        assert_eq!(robigo_cglobals_layout_len, LAYOUT_LEN, "robigo: robigo_capi.h lists another number of fields");
        robigo_cglobals_layout.to_vec()
    }
    #[cfg(any(miri, robigo_no_c))]
    rust_layout()
}

/// Rust's view of the same table.
fn rust_layout() -> Vec<usize> {
    use std::mem::offset_of;
    let mut v = vec![size_of::<CGlobals>(), align_of::<CGlobals>()];
    v.extend([
        offset_of!(CGlobals, nil),
        offset_of!(CGlobals, global_env),
        offset_of!(CGlobals, empty_env),
        offset_of!(CGlobals, base_env),
        offset_of!(CGlobals, base_namespace),
        offset_of!(CGlobals, unbound),
        offset_of!(CGlobals, missing_arg),
        offset_of!(CGlobals, na_string),
        offset_of!(CGlobals, blank_string),
        offset_of!(CGlobals, blank_scalar_string),
    ]);
    v.extend((0..SYMBOLS).map(|i| offset_of!(CGlobals, symbols) + i * size_of::<Sexp>()));
    v.extend([
        offset_of!(CGlobals, ppstack),
        offset_of!(CGlobals, pptop),
        offset_of!(CGlobals, ppsize),
        offset_of!(CGlobals, vstack),
        offset_of!(CGlobals, gc_move),
        offset_of!(CGlobals, parse_error),
        offset_of!(CGlobals, parse_context_last),
        offset_of!(CGlobals, parse_context_line),
        offset_of!(CGlobals, parse_error_msg),
        offset_of!(CGlobals, parse_context),
        offset_of!(CGlobals, mbcslocale),
        offset_of!(CGlobals, mb_cur_max),
        offset_of!(CGlobals, isolate),
        offset_of!(CGlobals, namespace_registry),
    ]);
    v
}

/// Panics unless `robigo_capi.h`'s layout is [`CGlobals`]'s, and its
/// symbol list this file's.
pub fn check_layout() {
    #[cfg(not(any(miri, robigo_no_c)))]
    {
        // SAFETY: constants of `capi.c`: a count and string literals.
        let c: Vec<&[u8]> = unsafe {
            assert_eq!(robigo_cglobals_nsymbols, SYMBOLS, "robigo: robigo_capi.h lists another number of symbols");
            robigo_cglobals_symbols.iter().map(|&p| CStr::from_ptr(p).to_bytes()).collect()
        };
        assert_eq!(c, symbol_names(), "robigo: robigo_capi.h and capi.rs name other symbols");
    }
    assert_eq!(c_layout(), rust_layout(), "robigo: robigo_capi.h and capi.rs disagree on the C globals' layout");
}

/// The names of the symbol shortcuts, in [`CGlobals`]'s order.
#[cfg_attr(any(miri, robigo_no_c), allow(dead_code))]
pub fn symbol_names() -> Vec<&'static [u8]> {
    CAPI_SYMBOLS.iter().map(|s| s.name()).collect()
}

// Under Miri and where the target runs no C (`robigo_no_c`), the C API's
// thread-local is this one.
#[cfg(any(miri, robigo_no_c))]
std::thread_local! {
    // L6: the isolate thread-local (capi.c's robigo_cg, without C)
    static CG: Cell<*mut CGlobals> = const { Cell::new(std::ptr::null_mut()) };
    // (capi.c's robigo_home)
    static HOME: Cell<*mut CGlobals> = const { Cell::new(std::ptr::null_mut()) };
}

#[cfg(not(any(miri, robigo_no_c)))]
#[inline(always)]
fn tls_get() -> *mut CGlobals {
    // SAFETY: reads the thread-local word in a single C call, mapping the
    // fallback sentinel to null so Rust isolate-entry callers only observe an
    // attached isolate block.
    unsafe { robigo_rtcore_attached_cg() }
}

#[cfg(not(any(miri, robigo_no_c)))]
#[inline(always)]
fn tls_set(g: *mut CGlobals) {
    // SAFETY: writes a thread-local word (`null_mut()` resets to
    // `&robigo_cg_fallback` in `capi.c`).
    unsafe { robigo_rtcore_set_cg(g) }
}

/// Publication state of the 46 process-wide immortal constants in
/// `robigo_cg_fallback` (`0` = uninitialized, `1` = writing, `2` = ready).
#[cfg(not(any(miri, robigo_no_c)))]
static FALLBACK_SHARED_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Sentinel stored in [`FALLBACK_OWNER`] while updating or clearing the 6
/// per-isolate fields of `robigo_cg_fallback`. Never equals any valid aligned
/// `*const CGlobals` address.
#[cfg(not(any(miri, robigo_no_c)))]
const FALLBACK_BUSY: usize = 1;

/// Address of the single healthy isolate whose per-isolate fields
/// (`R_GlobalEnv`, `R_EmptyEnv`, `R_BaseEnv`, `R_BaseNamespace`,
/// `R_BlankScalarString`, `R_NamespaceRegistry`, `mbcslocale`,
/// `R_MB_CUR_MAX`) currently populate `robigo_cg_fallback`, or `0` if
/// unclaimed (matching `limits::CStackWords`).
#[cfg(not(any(miri, robigo_no_c)))]
static FALLBACK_OWNER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Populate the process-wide fallback C globals block (`robigo_cg_fallback`,
/// `#1306`) for foreign threads (such as OpenMP workers):
///
/// - **Process-wide immortal constants** (`R_NilValue`, `R_UnboundValue`,
///   `R_MissingArg`, `R_NaString`, `R_BlankString`, and all 41
///   `ROBIGO_CAPI_SYMBOLS`): identical across every isolate
///   (`robigo-heap/src/shared.rs` & `arena.rs`), populated once on first
///   isolate creation and never cleared. Safe for concurrent multi-isolate
///   execution (`#149`).
/// - **Per-isolate fields** (`R_GlobalEnv`, `R_EmptyEnv`, `R_BaseEnv`,
///   `R_BaseNamespace`, `R_BlankScalarString`, `R_NamespaceRegistry`,
///   `mbcslocale`, `R_MB_CUR_MAX`): owned by the first live isolate that
///   claims the slot (never by a poisoned isolate), updated on
///   [`CGlobals::set_locale`], and cleared back to NULL/0 on
///   [`unregister_fallback`] in `OwnedIsolate::drop` so dangling heap
///   pointers never outlive the isolate.
/// - **Isolate-private fields** (`isolate`, `R_PPStack*`, `R_VStack`,
///   `gc_move`, `R_ParseError*`): permanently NULL/0 on the fallback block so
///   foreign threads can never enter an isolate, touch a protect stack, or
///   race on GC flags.
pub(crate) fn register_fallback(g: *const CGlobals) {
    #[cfg(not(any(miri, robigo_no_c)))]
    {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        if FALLBACK_SHARED_STATE.load(Acquire) != 2 {
            if FALLBACK_SHARED_STATE.compare_exchange(0, 1, AcqRel, Acquire).is_ok() {
                // SAFETY: `g` is a freshly initialized live `CGlobals` block;
                // the 46 shared fields hold process-wide immortal SEXPs.
                unsafe { robigo_rtcore_fallback_set_shared(g) };
                FALLBACK_SHARED_STATE.store(2, Release);
            } else {
                // `robigo_rtcore_fallback_set_shared` is a non-unwinding C
                // function writing 46 static fields, so state 1 is transient.
                while FALLBACK_SHARED_STATE.load(Acquire) != 2 {
                    std::hint::spin_loop();
                }
            }
        }
        let addr = g as usize;
        loop {
            match FALLBACK_OWNER.compare_exchange(0, FALLBACK_BUSY, AcqRel, Acquire) {
                Ok(_) => {
                    // SAFETY: `g` is a live `CGlobals` block on this thread, and
                    // we exclusively hold `FALLBACK_BUSY`.
                    unsafe { robigo_rtcore_fallback_set_owner(g) };
                    FALLBACK_OWNER.store(addr, Release);
                    break;
                }
                // Previous owner's teardown is momentarily clearing its fields:
                // wait for the slot to transition back to 0 and claim it.
                Err(FALLBACK_BUSY) => std::hint::spin_loop(),
                // Another live isolate already owns the fallback slot.
                Err(_) => break,
            }
        }
    }
    #[cfg(any(miri, robigo_no_c))]
    let _ = g;
}

/// Clear per-isolate fields from `robigo_cg_fallback` if `g` owns them (called
/// from `OwnedIsolate::drop`, including when `IsolateHealth::Poisoned`). The
/// 46 process-wide immortal constants remain valid.
pub(crate) fn unregister_fallback(g: *const CGlobals) {
    #[cfg(not(any(miri, robigo_no_c)))]
    {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        let addr = g as usize;
        if FALLBACK_OWNER.compare_exchange(addr, FALLBACK_BUSY, AcqRel, Acquire).is_ok() {
            // SAFETY: we exclusively hold `FALLBACK_BUSY`.
            unsafe { robigo_rtcore_fallback_clear_owner() };
            FALLBACK_OWNER.store(0, Release);
        }
    }
    #[cfg(any(miri, robigo_no_c))]
    let _ = g;
}

fn update_fallback_locale(g: *const CGlobals, mbcs: c_int, max: c_int) {
    #[cfg(not(any(miri, robigo_no_c)))]
    {
        use std::sync::atomic::Ordering::Acquire;
        if FALLBACK_OWNER.load(Acquire) == g as usize {
            // SAFETY: `g` is currently borrowed on this thread so it cannot
            // drop concurrently, and `robigo_rtcore_fallback_set_locale` uses
            // atomic release stores.
            unsafe { robigo_rtcore_fallback_set_locale(mbcs, max) };
        }
    }
    #[cfg(any(miri, robigo_no_c))]
    let _ = (g, mbcs, max);
}

#[cfg(not(any(miri, robigo_no_c)))]
#[inline(always)]
fn home_get() -> *mut CGlobals {
    // SAFETY: reads a thread-local word.
    unsafe { robigo_rtcore_home() }
}

#[cfg(not(any(miri, robigo_no_c)))]
#[inline(always)]
fn home_set(g: *mut CGlobals) {
    // SAFETY: writes a thread-local word.
    unsafe { robigo_rtcore_set_home(g) }
}

#[cfg(any(miri, robigo_no_c))]
fn home_get() -> *mut CGlobals {
    HOME.get()
}

#[cfg(any(miri, robigo_no_c))]
fn home_set(g: *mut CGlobals) {
    HOME.set(g)
}

#[cfg(any(miri, robigo_no_c))]
fn tls_get() -> *mut CGlobals {
    CG.get()
}

#[cfg(any(miri, robigo_no_c))]
fn tls_set(g: *mut CGlobals) {
    CG.set(g)
}

/// The block of the isolate whose native code runs on this thread, else of
/// the isolate made on it (null: none), the C API's thread-local.
#[inline]
pub fn current() -> *mut CGlobals {
    tls_get()
}

/// Make `g` the thread's block; returns the previous one.
#[inline]
pub(crate) fn set_current(g: *mut CGlobals) -> *mut CGlobals {
    let old = tls_get();
    if old != g {
        tls_set(g);
    }
    old
}

/// Restore the thread's block (a native entry's end). When `old` was the
/// home block or none, the home as it is now: null if that isolate ended
/// inside the native call, the new one if one was made there.
#[inline]
pub(crate) fn restore_current(old: *mut CGlobals, was_home: bool, now: *mut CGlobals) {
    let old = if was_home || old.is_null() { home_get() } else { old };
    if old != now {
        tls_set(old);
    }
}

/// Whether `g` is the thread's home block.
#[inline]
pub(crate) fn is_home(g: *mut CGlobals) -> bool {
    !g.is_null() && home_get() == g
}

/// Make `g` the thread's home block, if it has none: the isolate made on
/// this thread (an `OwnedIsolate` is `!Send`, so it stays here), which the
/// thread-local names between native calls too. GNU R's globals are valid
/// whenever C runs on its thread, also in a signal handler that interrupts
/// R code (processx's SIGCHLD handler reads `R_WeakRefKey`); robigo's are
/// while the thread-local names the isolate.
/// Whether it did.
pub(crate) fn adopt_home(g: *mut CGlobals) -> bool {
    if !home_get().is_null() {
        return false;
    }
    home_set(g);
    if tls_get().is_null() {
        tls_set(g);
    }
    true
}

/// Undo [`adopt_home`] when the isolate ends. Inside another isolate's
/// native call the thread-local names that one: its end restores the home
/// as it is then ([`restore_current`]), not this freed block.
pub(crate) fn release_home(g: *mut CGlobals) {
    if home_get() == g {
        home_set(std::ptr::null_mut());
    }
    if tls_get() == g {
        tls_set(std::ptr::null_mut());
    }
}

/// The isolate's C API state: the block and the protect stack's storage.
pub(crate) struct CApi {
    pub(crate) g: CGlobals,
    /// `R_PPStack`: `ppsize` slots and the red zone
    stack: Box<[Cell<Sexp>]>,
    /// `R_FalseValue`, `R_TrueValue`, `R_LogicalNAValue`
    pub(crate) logicals: [Sexp; 3],
}

impl CApi {
    /// The block of a new isolate. `isolate` is filled in once the isolate
    /// has its address ([`CApi::set_isolate`]). `ppsize` is `R_PPStackSize`
    /// (`0` selects [`PPSTACK_SIZE`]; non-zero values are clamped to
    /// `1..=MAX_PPSTACK_SIZE` so `ppsize + PP_REDZONE` cannot overflow and
    /// fits in `c_int`, matching `R_PPStackSize`).
    pub(crate) fn new(consts: [Sexp; 11], symbols: [Sexp; SYMBOLS], logicals: [Sexp; 3], ppsize: usize) -> CApi {
        let [
            nil,
            global_env,
            empty_env,
            base_env,
            base_namespace,
            unbound,
            missing_arg,
            na_string,
            blank_string,
            bss,
            namespace_registry,
        ] = consts;
        let ppsize = if ppsize == 0 { PPSTACK_SIZE } else { ppsize.clamp(1, MAX_PPSTACK_SIZE) };
        let ppsize_c = c_int::try_from(ppsize).expect("robigo: protect stack size exceeds c_int");
        // one zeroed allocation (the null SEXP is zero bits): no loop over
        // the slots, which only C below the top ever reads
        let len = ppsize.checked_add(PP_REDZONE).expect("robigo: protect stack size overflows storage length");
        let _ = c_int::try_from(len).expect("robigo: protect stack storage length exceeds c_int");
        let stack = Box::<[Cell<Sexp>]>::new_zeroed_slice(len);
        // SAFETY: a `Cell<Sexp>` is a pointer-sized word whose all-zero value
        // is a valid `Sexp` (`Sexp::NULL`).
        let stack = unsafe { stack.assume_init() };
        let mut c = CApi {
            g: CGlobals {
                nil,
                global_env,
                empty_env,
                base_env,
                base_namespace,
                unbound,
                missing_arg,
                na_string,
                blank_string,
                blank_scalar_string: bss,
                symbols,
                ppstack: std::ptr::null_mut(),
                pptop: Cell::new(0),
                ppsize: Cell::new(ppsize_c),
                vstack: Cell::new(nil),
                gc_move: Cell::new(0),
                parse_error: Cell::new(0),
                parse_context_last: Cell::new(0),
                parse_context_line: Cell::new(0),
                parse_error_msg: std::cell::UnsafeCell::new([0; PARSE_ERROR_SIZE]),
                parse_context: std::cell::UnsafeCell::new([0; PARSE_CONTEXT_SIZE]),
                mbcslocale: Cell::new(INITIAL_MBCSLOCALE),
                mb_cur_max: Cell::new(INITIAL_MB_CUR_MAX),
                isolate: std::ptr::null_mut(),
                namespace_registry,
            },
            stack,
            logicals,
        };
        // the boxed slots do not move with the struct
        c.g.ppstack = c.stack.as_ptr().cast_mut();
        for x in consts.iter().chain(symbols.iter()).chain(logicals.iter()) {
            // SAFETY: live objects of a fresh heap; the bit is sticky header
            // state that only the debug mover reads.
            unsafe { x.mark_seen_by_c() };
        }
        c
    }

    pub(crate) fn set_isolate(&mut self, iso: *mut Isolate) {
        self.g.isolate = iso.cast();
    }

    /// Length of the protect stack's storage (`R_RealPPStackSize`: `ppsize`
    /// plus [`PP_REDZONE`]).
    #[inline(always)]
    pub(crate) fn stack_len(&self) -> usize {
        self.stack.len()
    }
}

impl CApi {
    /// The C API's constants, symbols and logicals: the first part of its
    /// `Trace`. The block's fields are named exhaustively: a field added to
    /// `CGlobals` does not compile until it is traced here or said not to
    /// be an object. Not the protect stack or `R_VStack`: `Trace` adds
    /// those. Not freeze roots (`Roots::trace_freeze_roots`): C may write
    /// the slots without a note.
    pub(crate) fn trace_constants<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        // (the session's protect stack: `Trace for CApi`)
        let CApi { g, stack: _, logicals } = self;
        let CGlobals {
            nil,
            global_env,
            empty_env,
            base_env,
            base_namespace,
            unbound,
            missing_arg,
            na_string,
            blank_string,
            blank_scalar_string,
            symbols,
            // the session's (`Trace for CApi`): the protect stack, R_VStack
            ppstack: _,
            pptop: _,
            ppsize: _,
            vstack: _,
            // not objects
            gc_move: _,
            parse_error: _,
            parse_context_last: _,
            parse_context_line: _,
            parse_error_msg: _,
            parse_context: _,
            mbcslocale: _,
            mb_cur_max: _,
            isolate: _,
            namespace_registry,
        } = g;
        for x in [
            nil,
            global_env,
            empty_env,
            base_env,
            base_namespace,
            unbound,
            missing_arg,
            na_string,
            blank_string,
            blank_scalar_string,
            namespace_registry,
        ] {
            v.edge(x);
        }
        for s in symbols.iter_mut() {
            v.edge(s);
        }
        for l in logicals.iter_mut() {
            v.edge(l);
        }
    }
}

/// The block's objects (the constants list), the live
/// protect-stack slots and `R_VStack`.
impl Trace for CApi {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.trace_constants(v);
        let g = &mut self.g;
        let top = (g.pptop.get().max(0) as usize).min(self.stack.len());
        for c in &self.stack[..top] {
            let mut x = c.get();
            v.edge(&mut x);
            c.set(x);
        }
        let mut x = g.vstack.get();
        v.edge(&mut x);
        g.vstack.set(x);
    }
}

impl Persist for CApi {
    fn persist_encode(&self, enc: &mut PersistEncoder) {
        let g = &self.g;
        g.nil.persist_encode(enc);
        g.global_env.persist_encode(enc);
        g.empty_env.persist_encode(enc);
        g.base_env.persist_encode(enc);
        g.base_namespace.persist_encode(enc);
        g.unbound.persist_encode(enc);
        g.missing_arg.persist_encode(enc);
        g.na_string.persist_encode(enc);
        g.blank_string.persist_encode(enc);
        g.blank_scalar_string.persist_encode(enc);
        g.namespace_registry.persist_encode(enc);
        g.symbols.persist_encode(enc);
        self.logicals.persist_encode(enc);
        g.vstack.persist_encode(enc);
        g.ppsize.persist_encode(enc);
    }

    fn persist_decode(dec: &mut PersistDecoder<'_>) -> Result<Self, PersistError> {
        let consts = [
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
            Sexp::persist_decode(dec)?,
        ];
        let symbols = <[Sexp; SYMBOLS]>::persist_decode(dec)?;
        let logicals = <[Sexp; 3]>::persist_decode(dec)?;
        let vstack = Cell::<Sexp>::persist_decode(dec)?;
        let ppsize = Cell::<c_int>::persist_decode(dec)?.get().max(0) as usize;
        let capi = CApi::new(consts, symbols, logicals, ppsize);
        capi.g.vstack.set(vstack.get());
        Ok(capi)
    }

    fn persist_diff(&self, other: &Self, cmp: &mut PersistDiff) {
        let (ga, gb) = (&self.g, &other.g);
        let pair = |name: &str, a: Sexp, b: Sexp, cmp: &mut PersistDiff| {
            cmp.push_field(name);
            a.persist_diff(&b, cmp);
            cmp.pop();
        };
        pair("nil", ga.nil, gb.nil, cmp);
        pair("global_env", ga.global_env, gb.global_env, cmp);
        pair("empty_env", ga.empty_env, gb.empty_env, cmp);
        pair("base_env", ga.base_env, gb.base_env, cmp);
        pair("base_namespace", ga.base_namespace, gb.base_namespace, cmp);
        pair("unbound", ga.unbound, gb.unbound, cmp);
        pair("missing_arg", ga.missing_arg, gb.missing_arg, cmp);
        pair("na_string", ga.na_string, gb.na_string, cmp);
        pair("blank_string", ga.blank_string, gb.blank_string, cmp);
        pair("blank_scalar_string", ga.blank_scalar_string, gb.blank_scalar_string, cmp);
        pair("namespace_registry", ga.namespace_registry, gb.namespace_registry, cmp);
        cmp.push_field("symbols");
        ga.symbols.persist_diff(&gb.symbols, cmp);
        cmp.pop();
        cmp.push_field("logicals");
        self.logicals.persist_diff(&other.logicals, cmp);
        cmp.pop();
        pair("vstack", ga.vstack.get(), gb.vstack.get(), cmp);
        cmp.push_field("ppsize");
        ga.ppsize.persist_diff(&gb.ppsize, cmp);
        cmp.pop();
    }
}

impl Cx {
    /// The isolate's C globals block (what `robigo_cg` names while its
    /// native code runs).
    #[inline(always)]
    pub(crate) fn cglobals(&self) -> &CGlobals {
        self.iso().capi_globals()
    }

    /// GNU R's parser globals as C left them (Defn.h's `R_ParseError`,
    /// `R_ParseErrorMsg`, `R_ParseContext`, `R_ParseContextLast`,
    /// `R_ParseContextLine`), for `parseError`.
    pub fn c_parse_state(&self) -> CParseState {
        let g = self.cglobals();
        // SAFETY: C writes the buffers only while its code runs, and no C
        // code runs while Rust holds the capability; one copy each.
        let (msg, context) = unsafe { (*g.parse_error_msg.get(), *g.parse_context.get()) };
        CParseState {
            error: g.parse_error.get(),
            msg,
            context,
            context_last: g.parse_context_last.get(),
            context_line: g.parse_context_line.get(),
        }
    }

    /// Set `R_ParseContextLine` (GNU R's `getParseContext` drops an empty
    /// last line).
    pub fn set_c_parse_context_line(&self, line: c_int) {
        self.cglobals().parse_context_line.set(line);
    }

    /// The block's address, for the C side.
    #[inline(always)]
    pub fn cglobals_ptr(&self) -> *mut CGlobals {
        (self.cglobals() as *const CGlobals).cast_mut()
    }

    /// `R_PPStackTop`.
    #[inline(always)]
    pub fn pp_top(&self) -> i32 {
        self.cglobals().pptop.get()
    }

    /// `R_PPStackSize`.
    #[inline(always)]
    pub fn pp_size(&self) -> i32 {
        self.cglobals().ppsize.get()
    }

    /// `R_RealPPStackSize`: `R_PPStackSize` with the red zone, the
    /// stack's storage.
    #[inline(always)]
    pub fn pp_real_size(&self) -> i32 {
        c_int::try_from(self.iso().capi_stack_len()).expect("robigo: protect stack storage length exceeds c_int")
    }

    /// Open the protect stack's red zone: `R_PPStackSize` set to
    /// [`Cx::pp_real_size`], for a protect stack overflow's handlers
    /// (`R_signal_protect_error`; the context it runs in restores the
    /// size, `reset_pp_stack`).
    #[inline(always)]
    pub fn open_pp_red_zone(&mut self) {
        let real = self.pp_real_size();
        self.cglobals().ppsize.set(real);
    }

    /// Set `R_PPStackTop` (a native call's balance restored, an exit's
    /// stop). `top` is at most the current top or a top saved earlier.
    #[inline(always)]
    pub fn set_pp_top(&mut self, top: i32) {
        self.cglobals().pptop.set(top);
    }

    /// The protect stack's slot `i` (below the top), for tests and checks.
    pub fn pp_slot(&self, i: usize) -> Option<crate::Ref<'_>> {
        let g = self.cglobals();
        // (the top is C's to write: below it and within the storage, as
        // the protect stack's trace reads it)
        if i >= g.pptop.get().max(0) as usize || i >= self.iso().capi_stack_len() {
            return None;
        }
        // SAFETY: a slot below the top holds a live object C protected
        // (a precise root), within the stack's storage.
        unsafe { Some(crate::Ref::from_sexp((*g.ppstack.add(i)).get(), self)) }
    }

    /// `R_VStack` (`vmaxget()`): R_alloc's newest block, or R_NilValue.
    #[inline(always)]
    pub fn vmax(&self) -> Sexp {
        self.cglobals().vstack.get()
    }

    /// `vmaxset(v)`: drop the `R_alloc` blocks made since `vmaxget()`
    /// returned `v`.
    ///
    /// # Safety
    /// `v` is R_NilValue or a block on the stack now (`vmaxget()` of a
    /// frame still live).
    #[inline(always)]
    pub unsafe fn set_vmax(&mut self, v: Sexp) {
        self.cglobals().vstack.set(v);
    }

    /// Push the block `x` onto `R_alloc`'s stack (linked through its
    /// attribute slot, as memory.c's `R_alloc` does).
    ///
    /// # Safety
    /// `x` is a fresh, unpublished vector of this heap with no attributes.
    pub unsafe fn push_vmax(&mut self, x: Sexp) {
        let g = self.cglobals();
        // SAFETY: the caller's contract: a fresh vector; the old top is a
        // live block or R_NilValue.
        unsafe { x.set_attrib(g.vstack.get()) };
        g.vstack.set(x);
    }

    /// The symbol shortcut `i` (in `robigo_capi.h`'s order).
    pub fn capi_symbol(&self, i: usize) -> crate::Ref<'_> {
        // SAFETY: an immortal symbol of this heap.
        unsafe { crate::Ref::from_sexp(self.cglobals().symbols[i], self) }
    }

    /// `R_BlankScalarString`.
    pub fn blank_scalar_string(&self) -> crate::Ref<'_> {
        // SAFETY: rooted by the block.
        unsafe { crate::Ref::from_sexp(self.cglobals().blank_scalar_string, self) }
    }

    /// Whether objects handed to C are marked as seen by C
    /// (`ROBIGO_GC_MOVE=1`).
    #[inline(always)]
    pub fn marks_seen_by_c(&self) -> bool {
        self.cglobals().gc_move.get() != 0
    }

    /// Mark `x` as handed to C if the moving debug collector is on: it then
    /// never moves (C may keep its address where no collection looks).
    ///
    /// # Safety
    /// `x` is null or a live object of this isolate: under the moving
    /// collector its header is written.
    #[inline(always)]
    pub unsafe fn hand_to_c(&self, x: Sexp) {
        if self.marks_seen_by_c() && !x.is_null() {
            // SAFETY: the caller's contract; the bit is sticky header state.
            unsafe { x.mark_seen_by_c() }
        }
    }
}

/// The constants a block names: `R_NilValue`, the four fixed
/// environments, `R_UnboundValue`, `R_MissingArg`, `NA_STRING`, `""` and
/// `R_BlankScalarString` (a fresh `STRSXP` of `""`) and
/// `R_NamespaceRegistry`.
pub(crate) fn constants(core: &mut robigo_heap::Core, envs: &crate::env::EnvState) -> [Sexp; 11] {
    let nil = core.nil();
    let blank = core.blank_string();
    let bss = core.alloc_vector(types::STRSXP, 1).expect("robigo: no room for R_BlankScalarString");
    // SAFETY: fresh; its one element is a CHARSXP of this heap.
    unsafe { bss.set_elt(0, blank) };
    let (global, empty, base, base_ns, registry) = envs.fixed();
    [nil, global, empty, base, base_ns, core.unbound(), core.missing_arg(), core.na_string(), blank, bss, registry]
}

/// The symbol shortcuts of a new heap.
pub(crate) fn symbols(rsyms: &[Sexp; RSym::ALL.len()]) -> [Sexp; SYMBOLS] {
    CAPI_SYMBOLS.map(|s| rsyms[s as usize])
}

/// `R_FalseValue`, `R_TrueValue` and `R_LogicalNAValue` of a new heap
/// (memory.c's `InitMemory` makes them; `MARK_NOT_MUTABLE`: a saturated
/// count).
pub(crate) fn logicals(core: &mut robigo_heap::Core) -> [Sexp; 3] {
    const NAMES: [&str; 3] = ["R_FalseValue", "R_TrueValue", "R_LogicalNAValue"];
    std::array::from_fn(|i| {
        let x = core.alloc_vector(types::LGLSXP, 1).unwrap_or_else(|_| panic!("robigo: no room for {}", NAMES[i]));
        let v = [0, 1, robigo_heap::NA_LOGICAL][i];
        // SAFETY: fresh, a logical vector of one element.
        unsafe {
            *(x.std_data() as *mut i32) = v;
            x.mark_not_mutable();
        }
        x
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    /// The pair from the C library's `MB_CUR_MAX`, and glibc's where the C
    /// library has none (the 6/1 that only Miri and a C library without the
    /// locale objects reach otherwise).
    #[test]
    fn locale_pair_follows_mb_cur_max_and_falls_back_to_glibc() {
        use super::locale_pair;
        assert_eq!(locale_pair(true, None), (1, 6));
        assert_eq!(locale_pair(false, None), (0, 1));
        assert_eq!(locale_pair(true, Some(4)), (1, 4));
        assert_eq!(locale_pair(false, Some(1)), (0, 1));
        // the C library decides, not the flag (a non-UTF-8 multibyte locale)
        assert_eq!(locale_pair(false, Some(2)), (1, 2));
        assert_eq!(locale_pair(true, Some(1)), (0, 1));
    }

    /// The isolate made on a thread names the thread-local between native
    /// calls, and nothing names its block once it is dropped, also when it
    /// is dropped inside another isolate's native call.
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn home_block_follows_the_isolate_made_on_the_thread() {
        std::thread::spawn(|| {
            let mut a = crate::OwnedIsolate::new();
            let ga = a.cx().cglobals_ptr();
            assert_eq!(super::current(), ga);
            let mut b = crate::OwnedIsolate::new();
            let gb = b.cx().cglobals_ptr();
            assert_eq!(super::current(), ga, "a second isolate leaves the home alone");
            b.cx().call_out(|_| {
                assert_eq!(super::current(), gb);
                drop(a);
            });
            assert!(super::current().is_null(), "the dropped home is not restored");
            let mut c = b.cx().call_out(|_| crate::OwnedIsolate::new());
            assert_eq!(super::current(), c.cx().cglobals_ptr(), "a home made inside a native call is restored");
            drop(c);
            assert!(super::current().is_null());
            drop(b);
            assert!(super::current().is_null());
            let mut c = crate::OwnedIsolate::new();
            assert_eq!(super::current(), c.cx().cglobals_ptr());
            drop(c);
            assert!(super::current().is_null());
        })
        .join()
        .unwrap();
    }

    /// `set_locale` gives the isolate's block and the process statics one
    /// pair: `MB_CUR_MAX` in the locale, and `mbcslocale` as `MB_CUR_MAX > 1`
    /// (R_check_locale).
    #[test]
    #[cfg_attr(miri, ignore)]
    fn set_locale_writes_the_block_and_the_statics_alike() {
        let mut iso = crate::OwnedIsolate::new();
        let cx = iso.cx();
        for utf8 in [false, true] {
            cx.set_locale(crate::Locale { utf8, ..cx.locale() });
            let g = cx.cglobals();
            let (mbcs, max) = (g.mbcslocale.get(), g.mb_cur_max.get());
            assert_eq!(mbcs, (max > 1) as std::ffi::c_int);
            if cfg!(all(target_os = "linux", target_env = "gnu")) {
                assert_eq!((mbcs, max), if utf8 { (1, 6) } else { (0, 1) });
            } else if cfg!(windows) {
                assert_eq!((mbcs, max), if utf8 { (1, 4) } else { (0, 1) });
            }
            // (only the UTF-8 pair: another test's new isolate also sets
            // the statics, always from the default UTF-8 locale)
            if utf8 {
                assert_eq!((super::mbcslocale.load(Relaxed), super::R_MB_CUR_MAX.load(Relaxed)), (mbcs, max));
            }
        }
    }

    /// `Options::ppsize` maps `0` to `PPSTACK_SIZE`, clamps huge values to
    /// `MAX_PPSTACK_SIZE` without overflow, and keeps `pp_real_size()` equal
    /// to `pp_size() + PP_REDZONE`.
    #[test]
    fn ppsize_is_validated_clamped_and_matches_storage_len() {
        let mut zero = crate::OwnedIsolate::with_options(crate::Options { ppsize: Some(0), ..Default::default() });
        assert_eq!(zero.cx().pp_size(), super::PPSTACK_SIZE as i32);
        assert_eq!(zero.cx().pp_real_size(), (super::PPSTACK_SIZE + super::PP_REDZONE) as i32);

        let mut huge =
            crate::OwnedIsolate::with_options(crate::Options { ppsize: Some(usize::MAX), ..Default::default() });
        assert_eq!(huge.cx().pp_size(), super::MAX_PPSTACK_SIZE as i32);
        assert_eq!(huge.cx().pp_real_size(), (super::MAX_PPSTACK_SIZE + super::PP_REDZONE) as i32);

        let mut custom =
            crate::OwnedIsolate::with_options(crate::Options { ppsize: Some(12_000), ..Default::default() });
        assert_eq!(custom.cx().pp_size(), 12_000);
        assert_eq!(custom.cx().pp_real_size(), 12_000 + super::PP_REDZONE as i32);
    }

    /// Foreign threads (such as OpenMP worker threads) observe a non-null
    /// fallback `robigo_cg` whose `isolate` / `ppstack` / `gc_move` stay
    /// null/0, whose 46 process-wide immortal constants match the isolate's
    /// and outlive isolate drop, and whose per-isolate fields are cleared on
    /// `OwnedIsolate::drop` (including when `IsolateHealth::Poisoned`).
    #[test]
    #[cfg(not(any(miri, robigo_no_c)))]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn foreign_thread_reads_fallback_constants_and_clears_owner_fields_on_drop() {
        let mut iso = crate::OwnedIsolate::new();
        let g_ptr = iso.cx().cglobals_ptr();
        let (
            nil,
            unbound,
            missing,
            na,
            blank,
            syms,
            global_env,
            empty_env,
            base_env,
            base_ns,
            bss,
            ns_reg,
            g_mbcs,
            g_max,
        ) = {
            let g = iso.cx().cglobals();
            (
                g.nil.addr(),
                g.unbound.addr(),
                g.missing_arg.addr(),
                g.na_string.addr(),
                g.blank_string.addr(),
                g.symbols.map(robigo_heap::Sexp::addr),
                g.global_env.addr(),
                g.empty_env.addr(),
                g.base_env.addr(),
                g.base_namespace.addr(),
                g.blank_scalar_string.addr(),
                g.namespace_registry.addr(),
                g.mbcslocale.get(),
                g.mb_cur_max.get(),
            )
        };
        let is_owner = super::FALLBACK_OWNER.load(std::sync::atomic::Ordering::Acquire) == g_ptr as usize;

        // A freshly spawned thread has no attached isolate (`current()` is
        // null), yet `robigo_rtcore_cg()` returns `&robigo_cg_fallback` with
        // all 46 process-wide immortal constants populated and isolate == NULL.
        std::thread::spawn(move || {
            assert!(super::current().is_null(), "foreign thread must not see an attached isolate");
            // SAFETY: reads the process-wide fallback block returned by C.
            let fb = unsafe { super::robigo_rtcore_cg() };
            // SAFETY: returns the static fallback block address.
            assert_eq!(fb, unsafe { super::robigo_rtcore_fallback_cg() });
            assert!(!fb.is_null());
            // SAFETY: `fb` is the static fallback block.
            unsafe {
                assert!((*fb).isolate.is_null(), "fallback block must never expose an isolate");
                assert!((*fb).ppstack.is_null(), "fallback block must not expose a protect stack");
                assert_eq!((*fb).pptop.get(), 0);
                assert_eq!((*fb).ppsize.get(), 0);
                assert_eq!((*fb).gc_move.get(), 0);
                assert_eq!((*fb).nil.addr(), nil);
                assert_eq!((*fb).unbound.addr(), unbound);
                assert_eq!((*fb).missing_arg.addr(), missing);
                assert_eq!((*fb).na_string.addr(), na);
                assert_eq!((*fb).blank_string.addr(), blank);
                assert_eq!((*fb).symbols.map(robigo_heap::Sexp::addr), syms);
                if is_owner {
                    assert_eq!((*fb).global_env.addr(), global_env);
                    assert_eq!((*fb).empty_env.addr(), empty_env);
                    assert_eq!((*fb).base_env.addr(), base_env);
                    assert_eq!((*fb).base_namespace.addr(), base_ns);
                    assert_eq!((*fb).blank_scalar_string.addr(), bss);
                    assert_eq!((*fb).namespace_registry.addr(), ns_reg);
                    assert_eq!((*fb).mbcslocale.get(), g_mbcs);
                    assert_eq!((*fb).mb_cur_max.get(), g_max);
                }
            }
        })
        .join()
        .unwrap();

        // Changing the locale on the owner isolate propagates to the fallback.
        if is_owner {
            let loc = iso.cx().locale();
            iso.cx().set_locale(crate::Locale { utf8: !loc.utf8, ..loc });
            let (new_mbcs, new_max) = {
                let g = iso.cx().cglobals();
                (g.mbcslocale.get(), g.mb_cur_max.get())
            };
            std::thread::spawn(move || {
                // SAFETY: reads the static fallback block.
                let fb = unsafe { super::robigo_rtcore_cg() };
                // SAFETY: `iso` is still alive and owns `FALLBACK_OWNER`.
                unsafe {
                    assert_eq!((*fb).mbcslocale.get(), new_mbcs);
                    assert_eq!((*fb).mb_cur_max.get(), new_max);
                }
            })
            .join()
            .unwrap();
        }

        // Poison the isolate and drop it: teardown must still release fallback
        // ownership cleanly without panicking, clearing per-isolate fields while
        // keeping the 46 immortal constants valid.
        iso.cx().poison("test poison before drop");
        assert!(iso.is_poisoned());
        drop(iso);

        std::thread::spawn(move || {
            assert!(super::current().is_null());
            // SAFETY: reads the static fallback block.
            let fb = unsafe { super::robigo_rtcore_cg() };
            assert!(!fb.is_null());
            // SAFETY: `fb` is the static fallback block.
            unsafe {
                assert!((*fb).isolate.is_null());
                // Immortal process-wide constants remain valid after drop.
                assert_eq!((*fb).nil.addr(), nil);
                assert_eq!((*fb).na_string.addr(), na);
                assert_eq!((*fb).blank_string.addr(), blank);
                assert_eq!((*fb).unbound.addr(), unbound);
                assert_eq!((*fb).missing_arg.addr(), missing);
                assert_eq!((*fb).symbols.map(robigo_heap::Sexp::addr), syms);
                // Re-check owner before and after reading so a concurrent test
                // isolate claiming the freed slot cannot cause a false failure.
                if is_owner && super::FALLBACK_OWNER.load(std::sync::atomic::Ordering::Acquire) == 0 {
                    let vals = [
                        (*fb).global_env.is_null(),
                        (*fb).empty_env.is_null(),
                        (*fb).base_env.is_null(),
                        (*fb).base_namespace.is_null(),
                        (*fb).blank_scalar_string.is_null(),
                        (*fb).namespace_registry.is_null(),
                    ];
                    let loc_zero = (*fb).mbcslocale.get() == 0 && (*fb).mb_cur_max.get() == 0;
                    if super::FALLBACK_OWNER.load(std::sync::atomic::Ordering::Acquire) == 0 {
                        assert!(vals.iter().all(|&z| z), "owner drop must clear per-isolate fallback SEXPs");
                        assert!(loc_zero, "owner drop must clear fallback locale words");
                    }
                }
            }
        })
        .join()
        .unwrap();
    }
}
