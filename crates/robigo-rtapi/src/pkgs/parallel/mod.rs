//! Pure-Rust implementation of the `parallel` base package's native routines
//! (`rngstream.c` + Unix `fork.c`).
//!
//! Ported directly from GNU R 4.6.2 `src/library/parallel/src/`.

#[cfg(unix)]
mod fork;
mod rngstream;

#[cfg(not(unix))]
mod fork {
    use crate::entry_spilled;
    use robigo_rtcore::{Cx, Sexp};

    pub(crate) fn install(_cx: &mut Cx) {}

    #[cfg(windows)]
    const MSG: &str = "fork clusters are not supported on Windows";
    #[cfg(not(windows))]
    const MSG: &str = "fork clusters are not supported on this platform";

    entry_spilled! {
        fn robigo_rtapi_parallel_mc_children() -> Sexp => |cx, s| {
            crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy::<i32>(&[])?.finish().into()))
        }
        fn robigo_rtapi_parallel_mc_close_fds(_fds: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_close_stderr(_to_null: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_close_stdout(_to_null: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_exit(_code: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_fds(_x: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_fork(_estranged: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_is_child() -> Sexp => |cx, _s| {
            crate::memory::build(cx, _s, |cx| Ok(cx.alloc_copy(&[robigo_rtcore::Lgl(0)])?.finish().into()))
        }
        fn robigo_rtapi_parallel_mc_kill(_pid: Sexp, _sig: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_master_fd() -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_read_child(_pid: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_read_children(_timeout: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_rm_child(_pid: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_send_master(_what: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_select_children(_timeout: Sexp, _which: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_send_child_stdin(_pid: Sexp, _what: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_affinity(_x: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_interactive(_x: Sexp) -> Sexp => |cx, _s| { Err(cx.error(MSG)) }
        fn robigo_rtapi_parallel_mc_cleanup(_a: Sexp, _b: Sexp, _c: Sexp) -> Sexp => |cx, _s| { Ok(cx.nil().sexp()) }
        fn robigo_rtapi_parallel_mc_prepare_cleanup() -> Sexp => |cx, _s| { Ok(cx.nil().sexp()) }
    }

    #[cfg(windows)]
    entry_spilled! {
        fn robigo_rtapi_parallel_ncpus(_logical: Sexp) -> Sexp => |cx, s| {
            let n = std::thread::available_parallelism().map_or(1, |v| v.get()) as i32;
            crate::memory::build(cx, s, |cx| Ok(cx.alloc_copy(&[n])?.finish().into()))
        }
    }
}

use crate::pkgs::call_def;
use crate::rdynload::DllInfo;
use robigo_rtcore::{Cx, RResult};
use std::ffi::c_void;

/// Install per-isolate state for `parallel`.
#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    fork::install(cx);
}

/// Populate the in-process `DllInfo` for `parallel` (Unix) matching `parallel/src/init.c`.
// R: parallel/src/init.c:R_init_parallel
#[cold]
#[inline(never)]
pub(crate) fn init(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    dll.set_builtin_tables(
        Box::default(),
        Box::new([
            call_def(b"nextStream", rngstream::robigo_rtapi_parallel_nextStream as *const c_void, 1),
            call_def(b"nextSubStream", rngstream::robigo_rtapi_parallel_nextSubStream as *const c_void, 1),
            call_def(b"mc_children", fork::robigo_rtapi_parallel_mc_children as *const c_void, 0),
            call_def(b"mc_close_fds", fork::robigo_rtapi_parallel_mc_close_fds as *const c_void, 1),
            call_def(b"mc_close_stderr", fork::robigo_rtapi_parallel_mc_close_stderr as *const c_void, 1),
            call_def(b"mc_close_stdout", fork::robigo_rtapi_parallel_mc_close_stdout as *const c_void, 1),
            call_def(b"mc_exit", fork::robigo_rtapi_parallel_mc_exit as *const c_void, 1),
            call_def(b"mc_fds", fork::robigo_rtapi_parallel_mc_fds as *const c_void, 1),
            call_def(b"mc_fork", fork::robigo_rtapi_parallel_mc_fork as *const c_void, 1),
            call_def(b"mc_is_child", fork::robigo_rtapi_parallel_mc_is_child as *const c_void, 0),
            call_def(b"mc_kill", fork::robigo_rtapi_parallel_mc_kill as *const c_void, 2),
            call_def(b"mc_master_fd", fork::robigo_rtapi_parallel_mc_master_fd as *const c_void, 0),
            call_def(b"mc_read_child", fork::robigo_rtapi_parallel_mc_read_child as *const c_void, 1),
            call_def(b"mc_read_children", fork::robigo_rtapi_parallel_mc_read_children as *const c_void, 1),
            call_def(b"mc_rm_child", fork::robigo_rtapi_parallel_mc_rm_child as *const c_void, 1),
            call_def(b"mc_send_master", fork::robigo_rtapi_parallel_mc_send_master as *const c_void, 1),
            call_def(b"mc_select_children", fork::robigo_rtapi_parallel_mc_select_children as *const c_void, 2),
            call_def(b"mc_send_child_stdin", fork::robigo_rtapi_parallel_mc_send_child_stdin as *const c_void, 2),
            call_def(b"mc_affinity", fork::robigo_rtapi_parallel_mc_affinity as *const c_void, 1),
            call_def(b"mc_interactive", fork::robigo_rtapi_parallel_mc_interactive as *const c_void, 1),
            call_def(b"mc_cleanup", fork::robigo_rtapi_parallel_mc_cleanup as *const c_void, 3),
            call_def(b"mc_prepare_cleanup", fork::robigo_rtapi_parallel_mc_prepare_cleanup as *const c_void, 0),
            #[cfg(windows)]
            call_def(b"ncpus", fork::robigo_rtapi_parallel_ncpus as *const c_void, 1),
        ]),
        Box::default(),
        Box::default(),
    );
    Ok(())
}
