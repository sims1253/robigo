//! Unix process forking and IPC for the `parallel` base package.
//!
//! Ported directly from GNU R 4.6.2 `src/library/parallel/src/fork.c`, with
//! per-isolate child tables so concurrent isolates never share child records
//! and signal handlers never traverse heap-allocated lists.

use crate::pkgs::copy_vec;
use robigo_heap::{NA_INTEGER, NA_LOGICAL};
use robigo_rtcore::types::{INTSXP, LGLSXP, NILSXP, RAWSXP, REALSXP};
use robigo_rtcore::{Cx, RResult, Scope, Sexp};
use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::io::Write;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

/// Maximum bytes transferred in one `read`/`write` call over a pipe (1 GiB).
// R: parallel/src/fork.c:MC_MAX_CHUNK
const MC_MAX_CHUNK: usize = 0x4000_0000;

/// Maximum blocking slice in `select()` loops so user interrupts (`SIGINT`)
/// are delivered promptly.
const SELECT_SLICE_SECS: f64 = 0.05;

/// Fixed-size lock-free slot table of detached child PIDs so `parent_sig_handler`
/// can reap detached children asynchronously without touching any heap-allocated
/// isolate state.
///
/// Each slot packs `(epoch << 8) | state` into one `AtomicU64` so every CAS
/// atomically checks both the generation and the state (eliminating ABA when a
/// `SLOT_REAPED` slot is reclaimed across isolates):
/// - `SLOT_FREE (0)` or `SLOT_REAPED (4)` -> `SLOT_ATTACHED (5)` (with `epoch + 1`)
///   on `mc_fork` (reserved before `fork()`, so detaching can never overflow and
///   reaped slots from idle isolates are immediately reclaimable).
/// - `SLOT_ATTACHED (5)` -> `SLOT_ACTIVE (1)` when a child is detached (or immediately
///   for an estranged child).
/// - Both `parent_sig_handler` and isolate threads must CAS `SLOT_ACTIVE -> SLOT_BUSY (2)`
///   before calling `waitpid` or `kill`, preventing concurrent reaping and PID reuse.
/// - If `parent_sig_handler` sees `SLOT_BUSY`, it transitions to `SLOT_BUSY_RETRY (3)`
///   (retrying if CAS fails) so whoever holds `SLOT_BUSY` re-polls `waitpid(WNOHANG)`
///   upon release (no lost `SIGCHLD`).
/// - When `parent_sig_handler` reaps a child, it sets `SLOT_REAPED (4)`.
const MAX_DETACHED_SLOTS: usize = 1024;
const SLOT_FREE: u64 = 0;
const SLOT_ACTIVE: u64 = 1;
const SLOT_BUSY: u64 = 2;
const SLOT_BUSY_RETRY: u64 = 3;
const SLOT_REAPED: u64 = 4;
const SLOT_ATTACHED: u64 = 5;

#[inline]
const fn pack_slot(epoch: u64, state: u64) -> u64 {
    (epoch << 8) | (state & 0xff)
}

#[inline]
const fn slot_gen(v: u64) -> u64 {
    v >> 8
}

#[inline]
const fn slot_state(v: u64) -> u64 {
    v & 0xff
}

struct DetachedSlot {
    pid: AtomicI32,
    state_gen: AtomicU64,
}

impl DetachedSlot {
    const fn new() -> Self {
        Self { pid: AtomicI32::new(0), state_gen: AtomicU64::new(SLOT_FREE) }
    }
}

static DETACHED_SLOTS: [DetachedSlot; MAX_DETACHED_SLOTS] = [const { DetachedSlot::new() }; MAX_DETACHED_SLOTS];

/// Process-wide fork/SIGCHLD coordination:
/// - Reference-counted `SIGCHLD` disposition so shutting down one isolate does
///   not uninstall the handler while another isolate still uses it.
/// - Process-wide list of open master-side pipe fds across all isolates, held
///   across `pipe()` + `fork()` so a forked child closes every unrelated
///   isolate's inherited pipe endpoints.
struct ProcessForkState {
    sigchld_refcount: usize,
    old_sigchld: Option<libc::sigaction>,
    open_pipe_fds: Vec<c_int>,
}

impl ProcessForkState {
    const fn new() -> Self {
        Self { sigchld_refcount: 0, old_sigchld: None, open_pipe_fds: Vec::new() }
    }
}

// SAFETY: `libc::sigaction` is plain C data synchronized behind a `Mutex`.
unsafe impl Send for ProcessForkState {}

static PROCESS_FORK_STATE: Mutex<ProcessForkState> = Mutex::new(ProcessForkState::new());

/// One child entry (or cleanup mark with `pid == -1`) owned by one isolate.
// R: parallel/src/fork.c:child_info_t
struct ChildInfo {
    pid: libc::pid_t,
    pfd: c_int,
    sifd: c_int,
    detached: bool,
    waitedfor: bool,
    ppid: libc::pid_t,
    detached_slot: Option<(usize, u64)>,
}

/// Child-side `SIGUSR1` exit gate (accessed by `child_sig_handler`).
static CHILD_CAN_EXIT: AtomicBool = AtomicBool::new(false);

/// Per-isolate state for `parallel` (never touched from signal handlers).
struct ParallelState {
    /// Stored in creation order; iterated in reverse to match `fork.c`'s
    /// LIFO linked list for `mc_prepare_cleanup` / `mc_cleanup`.
    children: RefCell<Vec<ChildInfo>>,
    master_fd: Cell<c_int>,
    is_master: Cell<bool>,
    sigchld_registered: Cell<bool>,
}
robigo_rtcore::impl_rebuilt_ext!(ParallelState);

#[inline(always)]
pub(super) fn install(cx: &mut Cx) {
    cx.set_ext(ParallelState {
        children: RefCell::new(Vec::new()),
        master_fd: Cell::new(-1),
        is_master: Cell::new(true),
        sigchld_registered: Cell::new(false),
    });
}

/// The parent's id, which parallel's tables compare with their children's
/// (process state, never kept in the heap).
const PARENT_PID: robigo_inputs::Why =
    robigo_inputs::Why::process("parallel's children table", "the parent's id, compared with the children's");

/// A wait's clock: a timeout measured, never kept.
const WAIT: robigo_inputs::Why = robigo_inputs::Why::process("parallel's waits", "a timeout measured, never kept");

fn state(cx: &Cx) -> &ParallelState {
    cx.ext::<ParallelState>().expect("robigo-rtapi: parallel::install() was not called")
}

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn strerror_string(err: c_int) -> String {
    robigo_rtcore::clib::strerror_code(err)
}

/// Non-blocking reap of a detached, unwaited child.
// R: parallel/src/fork.c:wait_for_child_ci
fn wait_for_child_ci(ci: &mut ChildInfo) {
    let mut wstat: c_int = 0;
    // SAFETY: non-blocking `waitpid` on a detached child owned by this process.
    let r = unsafe { libc::waitpid(ci.pid, &mut wstat, libc::WNOHANG) };
    if r == ci.pid && (libc::WIFEXITED(wstat) || libc::WIFSIGNALED(wstat)) {
        ci.waitedfor = true;
    }
}

// R: parallel/src/fork.c:close_fds_child_ci
fn close_fds_child_ci(ci: &mut ChildInfo) {
    let pfd = ci.pfd;
    let sifd = ci.sifd;
    if pfd < 0 && sifd < 0 {
        return;
    }
    let mut pstate = PROCESS_FORK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if pfd >= 0 {
        pstate.open_pipe_fds.retain(|&fd| fd != pfd);
        // SAFETY: valid open fd owned by `ci`.
        unsafe { libc::close(pfd) };
        ci.pfd = -1;
    }
    if sifd >= 0 {
        pstate.open_pipe_fds.retain(|&fd| fd != sifd);
        // SAFETY: valid open fd owned by `ci`.
        unsafe { libc::close(sifd) };
        ci.sifd = -1;
    }
}

// R: parallel/src/fork.c:fd_used_by_children
fn fd_used_by_children(st: &ParallelState, fd: c_int) -> bool {
    if fd == -1 {
        return false;
    }
    st.children.borrow().iter().any(|ci| ci.pfd == fd || ci.sifd == fd)
}

// R: parallel/src/fork.c:close_non_child_fd
fn close_non_child_fd(cx: &mut Cx, fd: c_int) -> RResult<()> {
    if fd_used_by_children(state(cx), fd) {
        return Err(cx.error("cannot close internal file descriptor"));
    }
    let pstate = PROCESS_FORK_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if fd >= 0 && pstate.open_pipe_fds.contains(&fd) {
        drop(pstate);
        return Err(cx.error("cannot close internal file descriptor"));
    }
    // SAFETY: closing caller-supplied fd while holding `PROCESS_FORK_STATE` so
    // it cannot race with a concurrent `mc_fork` registering or closing pipes.
    unsafe { libc::close(fd) };
    drop(pstate);
    Ok(())
}

/// Reserve a `SLOT_ATTACHED` slot in `DETACHED_SLOTS` before `fork()` so
/// neither estranged forks nor later detaches can ever overflow the table.
/// Reclaims both `SLOT_FREE` and `SLOT_REAPED` slots (bumping the generation
/// so stale child records in idle isolates cannot act on the reused slot).
fn reserve_child_slot() -> Option<(usize, u64)> {
    for (idx, slot) in DETACHED_SLOTS.iter().enumerate() {
        loop {
            let cur = slot.state_gen.load(Ordering::Acquire);
            let st = slot_state(cur);
            if st != SLOT_FREE && st != SLOT_REAPED {
                break;
            }
            let next_gen = slot_gen(cur).wrapping_add(1);
            let next = pack_slot(next_gen, SLOT_ATTACHED);
            if slot.state_gen.compare_exchange(cur, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                slot.pid.store(0, Ordering::Release);
                return Some((idx, next_gen));
            }
        }
    }
    None
}

/// Release a reserved `SLOT_ATTACHED` slot back to `SLOT_FREE` (e.g. on `fork()` failure
/// or when an already-reaped child does not need async reaping).
fn free_attached_slot(idx: usize, epoch: u64) {
    let slot = &DETACHED_SLOTS[idx];
    slot.pid.store(0, Ordering::Release);
    let _ = slot.state_gen.compare_exchange(
        pack_slot(epoch, SLOT_ATTACHED),
        pack_slot(epoch, SLOT_FREE),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

/// Activate a child's pre-reserved `SLOT_ATTACHED` slot for asynchronous reaping.
fn activate_detached_slot(idx: usize, epoch: u64, pid: libc::pid_t) {
    let slot = &DETACHED_SLOTS[idx];
    slot.pid.store(pid, Ordering::Release);
    slot.state_gen.store(pack_slot(epoch, SLOT_ACTIVE), Ordering::Release);
}

enum SlotClaim {
    Owned,
    Reaped,
}

/// Claim exclusive ownership of a detached slot from the isolate thread.
/// Atomically verifies `epoch`, distinguishing a transiently busy slot from a
/// slot already reaped (or reclaimed by another isolate).
fn claim_detached_slot(idx: usize, epoch: u64) -> SlotClaim {
    let slot = &DETACHED_SLOTS[idx];
    loop {
        let cur = slot.state_gen.load(Ordering::Acquire);
        if slot_gen(cur) != epoch {
            return SlotClaim::Reaped;
        }
        match slot_state(cur) {
            SLOT_ACTIVE => {
                if slot
                    .state_gen
                    .compare_exchange(cur, pack_slot(epoch, SLOT_BUSY), Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return SlotClaim::Owned;
                }
            }
            SLOT_REAPED => {
                let _ = slot.state_gen.compare_exchange(
                    cur,
                    pack_slot(epoch, SLOT_FREE),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                return SlotClaim::Reaped;
            }
            SLOT_BUSY | SLOT_BUSY_RETRY => std::hint::spin_loop(),
            _ => return SlotClaim::Reaped,
        }
    }
}

/// Release a slot owned by the isolate thread, re-checking `waitpid(WNOHANG)`
/// if `SIGCHLD` arrived while the slot was claimed (`SLOT_BUSY_RETRY`).
fn release_detached_slot(idx: usize, epoch: u64, ci: &mut ChildInfo) {
    let slot = &DETACHED_SLOTS[idx];
    loop {
        if ci.waitedfor {
            slot.pid.store(0, Ordering::Release);
            slot.state_gen.store(pack_slot(epoch, SLOT_FREE), Ordering::Release);
            ci.detached_slot = None;
            return;
        }
        if slot
            .state_gen
            .compare_exchange(
                pack_slot(epoch, SLOT_BUSY),
                pack_slot(epoch, SLOT_ACTIVE),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return;
        }
        // `parent_sig_handler` marked `SLOT_BUSY_RETRY` while we held the claim:
        // reset to `SLOT_BUSY` and re-poll `waitpid(WNOHANG)` so no exit is missed.
        slot.state_gen.store(pack_slot(epoch, SLOT_BUSY), Ordering::Release);
        wait_for_child_ci(ci);
    }
}

/// Synchronize `ci.waitedfor` with `DETACHED_SLOTS` and perform a non-blocking
/// reap if still alive.
fn sync_detached_state(ci: &mut ChildInfo) {
    if !ci.detached || ci.waitedfor || ci.pid <= 0 {
        return;
    }
    if let Some((idx, epoch)) = ci.detached_slot {
        match claim_detached_slot(idx, epoch) {
            SlotClaim::Reaped => {
                ci.waitedfor = true;
                ci.detached_slot = None;
            }
            SlotClaim::Owned => {
                wait_for_child_ci(ci);
                release_detached_slot(idx, epoch, ci);
            }
        }
    } else {
        wait_for_child_ci(ci);
    }
}

/// Detach an attached child, send `sig`, and try a non-blocking reap.
/// Returns `Some(errno)` if `kill` failed (caller emits any R warning outside borrows).
// R: parallel/src/fork.c:kill_and_detach_child_ci
fn kill_and_detach_child_ci(ci: &mut ChildInfo, sig: c_int) -> Option<c_int> {
    close_fds_child_ci(ci);
    // SAFETY: `ci.pid` is an attached child pid that has not been reaped.
    let kill_err = if unsafe { libc::kill(ci.pid, sig) } == -1 { Some(last_errno()) } else { None };
    ci.detached = true;
    wait_for_child_ci(ci);
    if ci.waitedfor {
        if let Some((idx, epoch)) = ci.detached_slot.take() {
            free_attached_slot(idx, epoch);
        }
    } else if let Some((idx, epoch)) = ci.detached_slot {
        activate_detached_slot(idx, epoch, ci.pid);
        sync_detached_state(ci);
    }
    kill_err
}

/// Kill an unwaited detached child. Returns `Some(errno)` if `kill` failed.
// R: parallel/src/fork.c:kill_detached_child_ci
fn kill_detached_child_ci(ci: &mut ChildInfo, sig: c_int) -> Option<c_int> {
    if ci.waitedfor || ci.pid <= 0 {
        return None;
    }
    if let Some((idx, epoch)) = ci.detached_slot {
        match claim_detached_slot(idx, epoch) {
            SlotClaim::Reaped => {
                ci.waitedfor = true;
                ci.detached_slot = None;
                return None;
            }
            SlotClaim::Owned => {
                wait_for_child_ci(ci);
                let err = if !ci.waitedfor {
                    // SAFETY: slot is `SLOT_BUSY`, so `parent_sig_handler` cannot reap `ci.pid`.
                    if unsafe { libc::kill(ci.pid, sig) } == -1 { Some(last_errno()) } else { None }
                } else {
                    None
                };
                release_detached_slot(idx, epoch, ci);
                return err;
            }
        }
    }
    wait_for_child_ci(ci);
    if !ci.waitedfor {
        // SAFETY: `ci` has not been reaped yet.
        if unsafe { libc::kill(ci.pid, sig) } == -1 {
            return Some(last_errno());
        }
    }
    None
}

// R: parallel/src/fork.c:rm_child
fn rm_child(cx: &mut Cx, pid: c_int) -> RResult<bool> {
    let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
    let (found, kill_err) = {
        let mut children = state(cx).children.borrow_mut();
        let mut found = false;
        let mut kill_err = None;
        for ci in children.iter_mut().rev() {
            if !ci.detached && ci.pid == pid && ci.ppid == ppid {
                kill_err = kill_and_detach_child_ci(ci, libc::SIGUSR1);
                found = true;
                break;
            }
        }
        (found, kill_err)
    };
    if let Some(err) = kill_err {
        cx.warning(&format!("unable to terminate child process: {}", strerror_string(err)))?;
    }
    Ok(found)
}

/// Reap detached children and delete entries for waited-for children and
/// children not belonging to this process.
// R: parallel/src/fork.c:compact_children
fn compact_children(st: &ParallelState) {
    let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
    let mut children = st.children.borrow_mut();
    children.retain_mut(|ci| {
        if ci.ppid != ppid {
            close_fds_child_ci(ci);
            if let Some((idx, epoch)) = ci.detached_slot.take() {
                if !ci.detached {
                    free_attached_slot(idx, epoch);
                } else if let SlotClaim::Owned = claim_detached_slot(idx, epoch) {
                    DETACHED_SLOTS[idx].pid.store(0, Ordering::Release);
                    DETACHED_SLOTS[idx].state_gen.store(pack_slot(epoch, SLOT_FREE), Ordering::Release);
                }
            }
            return false;
        }
        if ci.detached && !ci.waitedfor && ci.pid >= 0 {
            sync_detached_state(ci);
        }
        !(ci.waitedfor && ci.pid >= 0)
    });
}

// R: parallel/src/fork.c:child_sig_handler
extern "C" fn child_sig_handler(sig: c_int) {
    if sig == libc::SIGUSR1 {
        CHILD_CAN_EXIT.store(true, Ordering::Release);
    }
}

/// Reap detached children asynchronously from the fixed-size `DETACHED_SLOTS`
/// table without touching any heap-allocated isolate state.
// R: parallel/src/fork.c:parent_sig_handler
extern "C" fn parent_sig_handler(_sig: c_int) {
    // SAFETY: only async-signal-safe `waitpid(WNOHANG)` and atomic slot CAS; preserves `errno`.
    unsafe {
        #[cfg(target_vendor = "apple")]
        let errno_ptr = libc::__error();
        #[cfg(not(target_vendor = "apple"))]
        let errno_ptr = libc::__errno_location();
        let old_errno = *errno_ptr;
        let mut wstat: c_int = 0;
        for slot in &DETACHED_SLOTS {
            loop {
                let cur = slot.state_gen.load(Ordering::Acquire);
                let epoch = slot_gen(cur);
                match slot_state(cur) {
                    SLOT_ACTIVE => {
                        if slot
                            .state_gen
                            .compare_exchange(cur, pack_slot(epoch, SLOT_BUSY), Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            let pid = slot.pid.load(Ordering::Acquire);
                            loop {
                                let reaped = pid > 0 && {
                                    let r = libc::waitpid(pid, &mut wstat, libc::WNOHANG);
                                    r == pid && (libc::WIFEXITED(wstat) || libc::WIFSIGNALED(wstat))
                                };
                                if reaped {
                                    slot.state_gen.store(pack_slot(epoch, SLOT_REAPED), Ordering::Release);
                                    break;
                                }
                                if slot
                                    .state_gen
                                    .compare_exchange(
                                        pack_slot(epoch, SLOT_BUSY),
                                        pack_slot(epoch, SLOT_ACTIVE),
                                        Ordering::AcqRel,
                                        Ordering::Acquire,
                                    )
                                    .is_ok()
                                {
                                    break;
                                }
                                // Another `SIGCHLD` marked `SLOT_BUSY_RETRY`: reset and re-poll.
                                slot.state_gen.store(pack_slot(epoch, SLOT_BUSY), Ordering::Release);
                            }
                            break;
                        }
                    }
                    SLOT_BUSY => {
                        // Preserve the `SIGCHLD` notification; if CAS fails (owner released), retry slot.
                        if slot
                            .state_gen
                            .compare_exchange(
                                cur,
                                pack_slot(epoch, SLOT_BUSY_RETRY),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        *errno_ptr = old_errno;
    }
}

// R: parallel/src/fork.c:setup_sig_handler
fn setup_sig_handler_locked(st: &ParallelState, pstate: &mut ProcessForkState) {
    if !st.sigchld_registered.get() {
        if pstate.sigchld_refcount == 0 {
            // SAFETY: installing `parent_sig_handler` for `SIGCHLD` with `SA_RESTART`.
            let old = unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigemptyset(&mut sa.sa_mask);
                sa.sa_sigaction = parent_sig_handler as *const () as usize;
                sa.sa_flags = libc::SA_RESTART;
                libc::sigaction(libc::SIGCHLD, &sa, &mut old);
                old
            };
            pstate.old_sigchld = Some(old);
        }
        pstate.sigchld_refcount += 1;
        st.sigchld_registered.set(true);
    }
}

// R: parallel/src/fork.c:restore_sig_handler
fn restore_sig_handler(st: &ParallelState) {
    if st.sigchld_registered.replace(false) {
        let mut pstate = PROCESS_FORK_STATE.lock().unwrap_or_else(|e| e.into_inner());
        pstate.sigchld_refcount = pstate.sigchld_refcount.saturating_sub(1);
        if pstate.sigchld_refcount == 0
            && let Some(old) = pstate.old_sigchld.take()
        {
            // SAFETY: `old` was saved when the first isolate installed `parent_sig_handler`.
            unsafe {
                libc::sigaction(libc::SIGCHLD, &old, ptr::null_mut());
            }
        }
    }
}

// R: parallel/src/fork.c:readrep
fn readrep(fd: c_int, buf: &mut [u8]) -> isize {
    let mut rbyte = 0usize;
    let nbyte = buf.len();
    while rbyte < nbyte {
        // SAFETY: `buf[rbyte..]` is a valid writable slice of `nbyte - rbyte` bytes.
        let r = unsafe { libc::read(fd, buf.as_mut_ptr().add(rbyte).cast::<c_void>(), nbyte - rbyte) };
        if r == -1 {
            if last_errno() == libc::EINTR {
                continue;
            }
            return -1;
        }
        if r == 0 {
            return rbyte as isize;
        }
        rbyte += r as usize;
    }
    rbyte as isize
}

// R: parallel/src/fork.c:writerep
fn writerep(fd: c_int, buf: &[u8]) -> isize {
    let mut wbyte = 0usize;
    let nbyte = buf.len();
    while wbyte < nbyte {
        // SAFETY: `buf[wbyte..]` is a valid readable slice of `nbyte - wbyte` bytes.
        let w = unsafe { libc::write(fd, buf.as_ptr().add(wbyte).cast::<c_void>(), nbyte - wbyte) };
        if w == -1 {
            if last_errno() == libc::EINTR {
                continue;
            }
            return -1;
        }
        if w == 0 {
            return wbyte as isize;
        }
        wbyte += w as usize;
    }
    wbyte as isize
}

/// Convert a non-negative duration in seconds into a `libc::timeval`.
fn secs_to_timeval(secs: f64) -> libc::timeval {
    let s = secs.max(0.0);
    let sec = s as libc::time_t;
    let usec = ((s - (sec as f64)) * 1_000_000.0) as libc::suseconds_t;
    libc::timeval { tv_sec: sec, tv_usec: usec.clamp(0, 999_999) }
}

/// Detach child at `idx` with `SIGUSR1`, emit any warning, and return `ScalarInteger(pid)`.
fn detach_and_return_pid<'s>(cx: &mut Cx, s: Scope<'s>, idx: usize, pid: libc::pid_t) -> RResult<Sexp> {
    let kill_err = {
        let mut children = state(cx).children.borrow_mut();
        kill_and_detach_child_ci(&mut children[idx], libc::SIGUSR1)
    };
    if let Some(err) = kill_err {
        cx.warning(&format!("unable to terminate child process: {}", strerror_string(err)))?;
    }
    let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[pid])?.finish().into())))?;
    Ok(res.bind(cx).sexp())
}

// R: parallel/src/fork.c:read_child_ci
fn read_child_idx<'s>(cx: &mut Cx, s: Scope<'s>, idx: usize) -> RResult<Sexp> {
    let (detached, fd, pid) = {
        let children = state(cx).children.borrow();
        let ci = &children[idx];
        (ci.detached, ci.pfd, ci.pid)
    };
    if detached {
        return Ok(cx.nil().sexp());
    }
    let mut len_bytes = [0u8; std::mem::size_of::<isize>()];
    let n = readrep(fd, &mut len_bytes);
    let len = isize::from_ne_bytes(len_bytes);
    if n != std::mem::size_of::<isize>() as isize || len <= 0 {
        return detach_and_return_pid(cx, s, idx, pid);
    }
    let ulen = len as usize;
    let mut buf = vec![0u8; ulen];
    let mut i = 0usize;
    while i < ulen {
        let to_read = (ulen - i).min(MC_MAX_CHUNK);
        let r = readrep(fd, &mut buf[i..i + to_read]);
        if r < 1 {
            return detach_and_return_pid(cx, s, idx, pid);
        }
        i += r as usize;
    }
    let rv = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&buf)?.finish().into())))?;
    let pa = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[pid])?.finish().into())))?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, rv, b"pid", pa)?;
    Ok(rv.bind(cx).sexp())
}

crate::entry_internal! {
    /// `mc_prepare_cleanup()`: insert a cleanup mark into this isolate's child list.
    // R: parallel/src/fork.c:mc_prepare_cleanup
    [0] fn robigo_rtapi_parallel_mc_prepare_cleanup() -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let st = state(cx);
        compact_children(st);
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        st.children.borrow_mut().push(ChildInfo {
            pid: -1,
            pfd: -1,
            sifd: -1,
            detached: true,
            waitedfor: true,
            ppid,
            detached_slot: None,
        });
        Ok(cx.nil().sexp())
    }

    /// `mc_cleanup(sKill, sDetach, sShutdown)`.
    // R: parallel/src/fork.c:mc_cleanup
    [3] fn robigo_rtapi_parallel_mc_cleanup(s_kill: Sexp, s_detach: Sexp, s_shutdown: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let sig: c_int = if s_kill.bind(cx).sexptype() == LGLSXP {
            let lkill = robigo_rtbuiltins::util::as_logical(cx, s_kill.bind(cx));
            if lkill == 1 {
                libc::SIGTERM
            } else if lkill == 0 {
                0
            } else {
                -1
            }
        } else {
            let ikill = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_kill)?;
            if ikill >= 1 && ikill != NA_INTEGER { ikill } else { -1 }
        };
        if sig == -1 {
            return Err(cx.error("invalid 'mc.cleanup' argument"));
        }

        let detach = robigo_rtbuiltins::util::as_logical(cx, s_detach.bind(cx));
        if detach == NA_LOGICAL {
            return Err(cx.error("invalid 'detach' argument"));
        }
        let shutdown = robigo_rtbuiltins::util::as_logical(cx, s_shutdown.bind(cx));
        if shutdown == NA_LOGICAL {
            return Err(cx.error("invalid 'shutdown' argument"));
        }

        compact_children(state(cx));

        let mut warnings: Vec<(bool, c_int)> = Vec::new();
        let mut nattached = 0usize;
        {
            let mut children = state(cx).children.borrow_mut();
            for ci in children.iter_mut().rev() {
                if ci.detached && ci.waitedfor && ci.pid == -1 {
                    if sig != 0 || shutdown != 0 {
                        ci.pid = c_int::MAX;
                    }
                    if shutdown == 0 {
                        break;
                    }
                }
                if ci.detached && sig != 0
                    && let Some(err) = kill_detached_child_ci(ci, sig)
                {
                    warnings.push((false, err));
                }
                if !ci.detached && detach != 0 {
                    if let Some(err) = kill_and_detach_child_ci(ci, if sig != 0 { sig } else { libc::SIGUSR1 }) {
                        warnings.push((true, err));
                    }
                    nattached += 1;
                }
            }
        }
        for (was_attached, err) in warnings {
            if was_attached {
                cx.warning(&format!("unable to terminate child process: {}", strerror_string(err)))?;
            } else {
                cx.warning(&format!("unable to terminate child: {}", strerror_string(err)))?;
            }
        }

        if nattached > 0 {
            // SAFETY: `sleep(1)` is interruptible by `SIGCHLD`.
            unsafe { libc::sleep(1) };
        }
        compact_children(state(cx));

        if shutdown != 0 {
            let before = robigo_inputs::instant(WAIT);
            while !state(cx).children.borrow().is_empty() {
                // SAFETY: `sleep(1)` is interruptible by `SIGCHLD`.
                unsafe { libc::sleep(1) };
                compact_children(state(cx));
                if state(cx).children.borrow().is_empty() {
                    break;
                }
                if before.elapsed().as_secs_f64() > 10.0 {
                    let _ = writeln!(
                        std::io::stderr(),
                        "Error while shutting down parallel: unable to terminate some child processes"
                    );
                    restore_sig_handler(state(cx));
                    return Ok(cx.nil().sexp());
                }
            }
            restore_sig_handler(state(cx));
        }
        Ok(cx.nil().sexp())
    }

    /// `mc_fork(sEstranged)`.
    // R: parallel/src/fork.c:mc_fork
    [1] fn robigo_rtapi_parallel_mc_fork(s_estranged: Sexp) -> Sexp => |cx, s| {
        if cx.under_loader() {
            return Err(cx.error("robigo: 'mcfork() inside a shared library initializer or finalizer' is not supported"));
        }
        crate::memory::safepoint(cx)?;
        let estranged = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_estranged)? > 0;
        let mut pipefd = [-1 as c_int; 2];
        let mut sipfd = [-1 as c_int; 2];

        let st = state(cx);
        compact_children(st);
        let Some((slot_idx, slot_gen)) = reserve_child_slot() else {
            return Err(cx.error("unable to fork, too many child processes"));
        };

        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        // SAFETY: flushing C stdio streams before `fork()`.
        unsafe { libc::fflush(ptr::null_mut()) };

        // Synchronize pipe creation, SIGCHLD registration, and `fork()` under
        // `PROCESS_FORK_STATE` so the child owns the lock after `fork()`, closes
        // every unrelated isolate's inherited pipe endpoints, and restores SIGCHLD
        // without deadlocking on an inherited mutex.
        let mut pstate = PROCESS_FORK_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !estranged {
            // SAFETY: POSIX `pipe`.
            if unsafe { libc::pipe(pipefd.as_mut_ptr()) } != 0 {
                drop(pstate);
                free_attached_slot(slot_idx, slot_gen);
                return Err(cx.error("unable to create a pipe"));
            }
            // SAFETY: POSIX `pipe`.
            if unsafe { libc::pipe(sipfd.as_mut_ptr()) } != 0 {
                // SAFETY: closing pipes just created.
                unsafe {
                    libc::close(pipefd[0]);
                    libc::close(pipefd[1]);
                }
                drop(pstate);
                free_attached_slot(slot_idx, slot_gen);
                return Err(cx.error("unable to create a pipe"));
            }
        }
        setup_sig_handler_locked(st, &mut pstate);

        // SAFETY: `fork()` with `PROCESS_FORK_STATE` held so the child cannot inherit a foreign lock.
        let pid = unsafe { libc::fork() };
        if pid == -1 {
            let err = last_errno();
            if !estranged {
                // SAFETY: closing pipes just created while still holding `pstate` so no
                // concurrent `fork()` can inherit these unregistered pipe ends.
                unsafe {
                    libc::close(pipefd[0]);
                    libc::close(pipefd[1]);
                    libc::close(sipfd[0]);
                    libc::close(sipfd[1]);
                }
            }
            drop(pstate);
            free_attached_slot(slot_idx, slot_gen);
            return Err(cx.error(&format!("unable to fork, possible reason: {}", strerror_string(err))));
        }

        let res_vals: [i32; 3];
        if pid == 0 {
            // Child process: restore parent's pre-parallel SIGCHLD disposition and close
            // every inherited master-side pipe fd across all isolates while owning `pstate`.
            let old_sig = pstate.old_sigchld.take();
            pstate.sigchld_refcount = 0;
            let inherited_fds = std::mem::take(&mut pstate.open_pipe_fds);
            drop(pstate);
            st.sigchld_registered.set(false);
            if let Some(old) = old_sig {
                // SAFETY: `old` was saved by the parent before `fork()`.
                unsafe {
                    libc::sigaction(libc::SIGCHLD, &old, ptr::null_mut());
                }
            }
            for fd in inherited_fds {
                // SAFETY: inherited master-side pipe fd from parent/sibling isolates.
                unsafe { libc::close(fd) };
            }
            for slot in &DETACHED_SLOTS {
                slot.pid.store(0, Ordering::Release);
                slot.state_gen.store(SLOT_FREE, Ordering::Release);
            }
            // All parent fds were already closed via `inherited_fds`; just drop child entries.
            st.children.borrow_mut().clear();

            if estranged {
                res_vals = [0, NA_INTEGER, NA_INTEGER];
            } else {
                // SAFETY: closing unused ends and remapping stdin to `sipfd[0]`.
                unsafe {
                    libc::close(pipefd[0]);
                    libc::close(sipfd[1]);
                    libc::dup2(sipfd[0], libc::STDIN_FILENO);
                    libc::close(sipfd[0]);
                }
                st.master_fd.set(pipefd[1]);
                res_vals = [0, pipefd[1], NA_INTEGER];
            }
            st.is_master.set(false);
            if estranged {
                CHILD_CAN_EXIT.store(true, Ordering::Release);
            } else {
                CHILD_CAN_EXIT.store(false, Ordering::Release);
                // SAFETY: installing `child_sig_handler` for `SIGUSR1`.
                unsafe {
                    libc::signal(libc::SIGUSR1, child_sig_handler as *const () as libc::sighandler_t);
                }
            }
        } else {
            // Master process: close child's pipe ends and register master's pipe ends
            // before releasing `pstate`, so no concurrent fork can miss them.
            let (detached, pfd, sifd) = if estranged {
                res_vals = [pid, NA_INTEGER, NA_INTEGER];
                (true, -1, -1)
            } else {
                // SAFETY: closing child's ends of the pipes.
                unsafe {
                    libc::close(pipefd[1]);
                    libc::close(sipfd[0]);
                }
                pstate.open_pipe_fds.push(pipefd[0]);
                pstate.open_pipe_fds.push(sipfd[1]);
                res_vals = [pid, pipefd[0], sipfd[1]];
                (false, pipefd[0], sipfd[1])
            };
            drop(pstate);
            let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
            let mut ci = ChildInfo {
                pid,
                pfd,
                sifd,
                detached,
                waitedfor: false,
                ppid,
                detached_slot: Some((slot_idx, slot_gen)),
            };
            if detached {
                activate_detached_slot(slot_idx, slot_gen, pid);
                sync_detached_state(&mut ci);
            }
            st.children.borrow_mut().push(ci);
        }

        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&res_vals)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `mc_close_stdout(toNULL)`.
    // R: parallel/src/fork.c:mc_close_stdout
    [1] fn robigo_rtapi_parallel_mc_close_stdout(to_null: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        if robigo_rtbuiltins::util::as_logical(cx, to_null.bind(cx)) == 1 {
            #[allow(clippy::disallowed_methods)] // inputs: a write to /dev/null, no input
            // SAFETY: opening `/dev/null` and redirecting `STDOUT_FILENO`.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
            if fd != -1 {
                // SAFETY: `fd` is an open `/dev/null` descriptor; redirecting `STDOUT_FILENO`.
                unsafe {
                    libc::dup2(fd, libc::STDOUT_FILENO);
                    libc::close(fd);
                }
            } else {
                close_non_child_fd(cx, libc::STDOUT_FILENO)?;
            }
        } else {
            close_non_child_fd(cx, libc::STDOUT_FILENO)?;
        }
        Ok(cx.nil().sexp())
    }

    /// `mc_close_stderr(toNULL)`.
    // R: parallel/src/fork.c:mc_close_stderr
    [1] fn robigo_rtapi_parallel_mc_close_stderr(to_null: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        if robigo_rtbuiltins::util::as_logical(cx, to_null.bind(cx)) == 1 {
            #[allow(clippy::disallowed_methods)] // inputs: a write to /dev/null, no input
            // SAFETY: opening `/dev/null` and redirecting `STDERR_FILENO`.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
            if fd != -1 {
                // SAFETY: `fd` is an open `/dev/null` descriptor; redirecting `STDERR_FILENO`.
                unsafe {
                    libc::dup2(fd, libc::STDERR_FILENO);
                    libc::close(fd);
                }
            } else {
                close_non_child_fd(cx, libc::STDERR_FILENO)?;
            }
        } else {
            close_non_child_fd(cx, libc::STDERR_FILENO)?;
        }
        Ok(cx.nil().sexp())
    }

    /// `mc_close_fds(sFDS)`.
    // R: parallel/src/fork.c:mc_close_fds
    [1] fn robigo_rtapi_parallel_mc_close_fds(s_fds: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let fds = {
            let r = s_fds.bind(cx);
            if r.sexptype() != INTSXP {
                return Err(cx.error("descriptors must be integers"));
            }
            copy_vec(r.as_vector::<i32>().unwrap())
        };
        for fd in fds {
            close_non_child_fd(cx, fd)?;
        }
        Ok(cx.logical_value(1).sexp())
    }

    /// `mc_send_master(what)`.
    // R: parallel/src/fork.c:mc_send_master
    [1] fn robigo_rtapi_parallel_mc_send_master(what: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let st = state(cx);
        if st.is_master.get() {
            return Err(cx.error("only children can send data to the master process"));
        }
        let mfd = st.master_fd.get();
        if mfd == -1 {
            return Err(cx.error("there is no pipe to the master process"));
        }
        let raw = what.bind(cx);
        if raw.sexptype() != RAWSXP {
            return Err(cx.error("content to send must be RAW, use serialize() if needed"));
        }
        let bytes = copy_vec(raw.as_vector::<u8>().unwrap());
        let len = bytes.len() as isize;
        let len_bytes = len.to_ne_bytes();
        if writerep(mfd, &len_bytes) != len_bytes.len() as isize {
            // SAFETY: closing broken pipe fd.
            unsafe { libc::close(mfd) };
            st.master_fd.set(-1);
            return Err(cx.error("write error, closing pipe to the master"));
        }
        let mut i = 0usize;
        while i < bytes.len() {
            let to_send = (bytes.len() - i).min(MC_MAX_CHUNK);
            let n = writerep(mfd, &bytes[i..i + to_send]);
            if n < 1 {
                // SAFETY: closing broken pipe fd.
                unsafe { libc::close(mfd) };
                st.master_fd.set(-1);
                return Err(cx.error("write error, closing pipe to the master"));
            }
            i += n as usize;
        }
        Ok(cx.logical_value(1).sexp())
    }

    /// `mc_send_child_stdin(sPid, what)`.
    // R: parallel/src/fork.c:mc_send_child_stdin
    [2] fn robigo_rtapi_parallel_mc_send_child_stdin(s_pid: Sexp, what: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let pid = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_pid)?;
        if !state(cx).is_master.get() {
            return Err(cx.error("only the master process can send data to a child process"));
        }
        let raw = what.bind(cx);
        if raw.sexptype() != RAWSXP {
            return Err(cx.error("what must be a raw vector"));
        }
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let fd = state(cx)
            .children
            .borrow()
            .iter()
            .rev()
            .find(|ci| !ci.detached && ci.pid == pid && ci.ppid == ppid)
            .map_or(-1, |ci| ci.sifd);
        if fd < 0 {
            return Err(cx.error(&format!("child {pid} does not exist")));
        }
        let bytes = copy_vec(raw.as_vector::<u8>().unwrap());
        let mut i = 0usize;
        while i < bytes.len() {
            let n = writerep(fd, &bytes[i..]);
            if n < 1 {
                return Err(cx.error("write error"));
            }
            i += n as usize;
        }
        Ok(cx.logical_value(1).sexp())
    }

    /// `mc_select_children(sTimeout, sWhich)`.
    // R: parallel/src/fork.c:mc_select_children
    [2] fn robigo_rtapi_parallel_mc_select_children(s_timeout: Sexp, s_which: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        compact_children(state(cx));
        let timeout = {
            let r = s_timeout.bind(cx);
            if r.sexptype() == REALSXP && r.len() == Some(1) {
                r.as_vector::<f64>().unwrap().get(0)
            } else {
                0.0
            }
        };
        let which: Option<Vec<i32>> = {
            let r = s_which.bind(cx);
            if r.sexptype() == INTSXP && r.len().is_some_and(|n| n > 0) {
                Some(copy_vec(r.as_vector::<i32>().unwrap()))
            } else {
                None
            }
        };

        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let mut maxfd: c_int = -1;
        let mut wcount: usize = 0;
        // SAFETY: zero-initializing `fd_set` via `FD_ZERO`.
        let mut fs = unsafe {
            let mut fs = std::mem::MaybeUninit::<libc::fd_set>::uninit();
            libc::FD_ZERO(fs.as_mut_ptr());
            fs.assume_init()
        };

        let mut selected: Vec<(libc::pid_t, c_int)> = Vec::new();
        let mut missing_pids: Vec<i32> = Vec::new();
        {
            let children = state(cx).children.borrow();
            for ci in children.iter().rev() {
                if !ci.detached && ci.ppid == ppid {
                    let include = which.as_ref().is_none_or(|w| w.contains(&ci.pid));
                    if include {
                        if ci.pfd >= libc::FD_SETSIZE as c_int {
                            drop(children);
                            return Err(cx.error("file descriptor is too large for select()"));
                        }
                        if ci.pfd >= 0 {
                            // SAFETY: `0 <= ci.pfd < FD_SETSIZE`.
                            unsafe { libc::FD_SET(ci.pfd, &mut fs) };
                            if ci.pfd > maxfd {
                                maxfd = ci.pfd;
                            }
                            selected.push((ci.pid, ci.pfd));
                        }
                        if which.is_some() {
                            wcount += 1;
                        }
                    }
                }
            }
            if let Some(ref w) = which
                && wcount < w.len()
            {
                for &wpid in w {
                    let found = selected.iter().any(|&(pid, _)| pid == wpid);
                    if !found {
                        missing_pids.push(wpid);
                    }
                }
            }
        }
        for wpid in missing_pids {
            cx.warning(&format!("cannot wait for child {wpid} as it does not exist"))?;
        }

        if maxfd == -1 {
            return Ok(cx.nil().sexp());
        }

        let mut sr: c_int;
        let mut sel_err: c_int = 0;
        if timeout == 0.0 {
            let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
            // SAFETY: valid `fd_set` and `timeval`.
            sr = unsafe { libc::select(maxfd + 1, &mut fs, ptr::null_mut(), ptr::null_mut(), &mut tv) };
            if sr < 0 {
                sel_err = last_errno();
            }
        } else {
            let before = robigo_inputs::instant(WAIT);
            let mut remains = timeout;
            let savefs = fs;
            loop {
                cx.check_user_interrupt()?;
                let slice = if timeout > 0.0 { remains.min(SELECT_SLICE_SECS) } else { SELECT_SLICE_SECS };
                let mut tv = secs_to_timeval(slice);
                // SAFETY: valid `fd_set` and `timeval`.
                sr = unsafe { libc::select(maxfd + 1, &mut fs, ptr::null_mut(), ptr::null_mut(), &mut tv) };
                if sr < 0 {
                    sel_err = last_errno();
                }
                if sr > 0 || (sr < 0 && sel_err != libc::EINTR) {
                    break;
                }
                cx.check_user_interrupt()?;
                if timeout > 0.0 {
                    remains = timeout - before.elapsed().as_secs_f64();
                    if remains <= 0.0 {
                        break;
                    }
                }
                fs = savefs;
            }
        }

        if sr < 0 {
            if sel_err == libc::EINTR {
                cx.check_user_interrupt()?;
                return Ok(cx.logical_value(1).sexp());
            }
            cx.warning(&format!("error '{}' in select", strerror_string(sel_err)))?;
            return Ok(cx.logical_value(0).sexp());
        }
        if sr < 1 {
            return Ok(cx.logical_value(1).sexp());
        }

        let ready: Vec<i32> = selected
            .into_iter()
            .filter(|&(_, pfd)| {
                // SAFETY: every `pfd` in `selected` was validated `0 <= pfd < FD_SETSIZE` above.
                unsafe { libc::FD_ISSET(pfd, &fs) }
            })
            .map(|(pid, _)| pid)
            .collect();
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&ready)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `mc_read_child(sPid)`.
    // R: parallel/src/fork.c:mc_read_child
    [1] fn robigo_rtapi_parallel_mc_read_child(s_pid: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        compact_children(state(cx));
        let pid = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_pid)?;
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let idx = state(cx)
            .children
            .borrow()
            .iter()
            .enumerate()
            .rev()
            .find(|(_, ci)| !ci.detached && ci.pid == pid && ci.ppid == ppid)
            .map(|(i, _)| i);
        match idx {
            Some(i) => read_child_idx(cx, s, i),
            None => Ok(cx.nil().sexp()),
        }
    }

    /// `mc_read_children(sTimeout)`.
    // R: parallel/src/fork.c:mc_read_children
    [1] fn robigo_rtapi_parallel_mc_read_children(s_timeout: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        compact_children(state(cx));
        let timeout = {
            let r = s_timeout.bind(cx);
            if r.sexptype() == REALSXP && r.len() == Some(1) {
                r.as_vector::<f64>().unwrap().get(0)
            } else {
                0.0
            }
        };

        // SAFETY: zero-initializing `fd_set`.
        let mut fs = unsafe {
            let mut fs = std::mem::MaybeUninit::<libc::fd_set>::uninit();
            libc::FD_ZERO(fs.as_mut_ptr());
            fs.assume_init()
        };
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let mut maxfd: c_int = 0;
        {
            let children = state(cx).children.borrow();
            for ci in children.iter().rev() {
                if !ci.detached && ci.ppid == ppid {
                    if ci.pfd > maxfd {
                        maxfd = ci.pfd;
                    }
                    if ci.pfd >= 0 {
                        if ci.pfd >= libc::FD_SETSIZE as c_int {
                            drop(children);
                            return Err(cx.error("file descriptor is too large for select()"));
                        }
                        // SAFETY: `0 <= ci.pfd < FD_SETSIZE`.
                        unsafe { libc::FD_SET(ci.pfd, &mut fs) };
                    }
                }
            }
        }
        if maxfd == 0 {
            return Ok(cx.nil().sexp());
        }

        let mut sr: c_int;
        let mut sel_err: c_int = 0;
        if timeout == 0.0 {
            let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
            // SAFETY: valid `fd_set` and `timeval`.
            sr = unsafe { libc::select(maxfd + 1, &mut fs, ptr::null_mut(), ptr::null_mut(), &mut tv) };
            if sr < 0 {
                sel_err = last_errno();
            }
        } else {
            let before = robigo_inputs::instant(WAIT);
            let mut remains = timeout;
            let savefs = fs;
            loop {
                cx.check_user_interrupt()?;
                let slice = if timeout > 0.0 { remains.min(SELECT_SLICE_SECS) } else { SELECT_SLICE_SECS };
                let mut tv = secs_to_timeval(slice);
                // SAFETY: valid `fd_set` and `timeval`.
                sr = unsafe { libc::select(maxfd + 1, &mut fs, ptr::null_mut(), ptr::null_mut(), &mut tv) };
                if sr < 0 {
                    sel_err = last_errno();
                }
                if sr > 0 || (sr < 0 && sel_err != libc::EINTR) {
                    break;
                }
                cx.check_user_interrupt()?;
                if timeout > 0.0 {
                    remains = timeout - before.elapsed().as_secs_f64();
                    if remains <= 0.0 {
                        break;
                    }
                }
                fs = savefs;
            }
        }

        if sr < 0 {
            if sel_err == libc::EINTR {
                cx.check_user_interrupt()?;
                return Ok(cx.logical_value(1).sexp());
            }
            cx.warning(&format!("error '{}' in select", strerror_string(sel_err)))?;
            return Ok(cx.logical_value(0).sexp());
        }
        if sr < 1 {
            return Ok(cx.logical_value(1).sexp());
        }
        let ready_idx = state(cx)
            .children
            .borrow()
            .iter()
            .enumerate()
            .rev()
            .find(|(_, ci)| {
                !ci.detached
                    && ci.ppid == ppid
                    && ci.pfd >= 0
                    // SAFETY: `0 <= ci.pfd < FD_SETSIZE`.
                    && unsafe { libc::FD_ISSET(ci.pfd, &fs) }
            })
            .map(|(i, _)| i);
        match ready_idx {
            Some(i) => read_child_idx(cx, s, i),
            None => Ok(cx.logical_value(1).sexp()),
        }
    }

    /// `mc_rm_child(sPid)`.
    // R: parallel/src/fork.c:mc_rm_child
    [1] fn robigo_rtapi_parallel_mc_rm_child(s_pid: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        compact_children(state(cx));
        let pid = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_pid)?;
        let removed = rm_child(cx, pid)?;
        Ok(cx.logical_value(removed as i32).sexp())
    }

    /// `mc_children()`.
    // R: parallel/src/fork.c:mc_children
    [0] fn robigo_rtapi_parallel_mc_children() -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        compact_children(state(cx));
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let pids: Vec<i32> = state(cx)
            .children
            .borrow()
            .iter()
            .rev()
            .filter(|ci| !ci.detached && ci.ppid == ppid)
            .map(|ci| ci.pid)
            .collect();
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&pids)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `mc_fds(sFdi)`.
    // R: parallel/src/fork.c:mc_fds
    [1] fn robigo_rtapi_parallel_mc_fds(s_fdi: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let fdi = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_fdi)?;
        let ppid = robigo_inputs::pid(PARENT_PID) as libc::pid_t;
        let fds: Vec<i32> = state(cx)
            .children
            .borrow()
            .iter()
            .rev()
            .filter(|ci| !ci.detached && ci.ppid == ppid)
            .map(|ci| if fdi == 0 { ci.pfd } else { ci.sifd })
            .collect();
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&fds)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `mc_master_fd()`.
    // R: parallel/src/fork.c:mc_master_fd
    [0] fn robigo_rtapi_parallel_mc_master_fd() -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let fd = state(cx).master_fd.get();
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[fd])?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `mc_is_child()`.
    // R: parallel/src/fork.c:mc_is_child
    [0] fn robigo_rtapi_parallel_mc_is_child() -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        Ok(cx.logical_value(!state(cx).is_master.get() as i32).sexp())
    }

    /// `mc_kill(sPid, sSig)`.
    // R: parallel/src/fork.c:mc_kill
    [2] fn robigo_rtapi_parallel_mc_kill(s_pid: Sexp, s_sig: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let pid = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_pid)?;
        let sig = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_sig)?;
        // SAFETY: POSIX `kill`.
        if unsafe { libc::kill(pid as libc::pid_t, sig) } != 0 {
            return Err(cx.error("'mckill' failed"));
        }
        Ok(cx.logical_value(1).sexp())
    }

    /// `mc_exit(sRes)`.
    // R: parallel/src/fork.c:mc_exit
    [1] fn robigo_rtapi_parallel_mc_exit(s_res: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let res = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_res)?;
        let st = state(cx);
        if st.is_master.get() {
            return Err(cx.error("'mcexit' can only be used in a child process"));
        }
        let mfd = st.master_fd.get();
        if mfd != -1 {
            let zero = 0isize.to_ne_bytes();
            // Temporarily ignore SIGPIPE so a closed master pipe returns EPIPE instead of killing us.
            // SAFETY: POSIX `sigaction` to temporarily set `SIG_IGN` on `SIGPIPE`.
            let (n, err) = unsafe {
                let mut ign: libc::sigaction = std::mem::zeroed();
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigemptyset(&mut ign.sa_mask);
                ign.sa_sigaction = libc::SIG_IGN;
                libc::sigaction(libc::SIGPIPE, &ign, &mut old);
                let n = writerep(mfd, &zero);
                let err = if n < 0 { last_errno() } else { 0 };
                libc::close(mfd);
                libc::sigaction(libc::SIGPIPE, &old, ptr::null_mut());
                (n, err)
            };
            st.master_fd.set(-1);
            if n < 0 && err != libc::EPIPE {
                return Err(cx.error("write error, closing pipe to the master"));
            }
        }
        while !CHILD_CAN_EXIT.load(Ordering::Acquire) {
            // SAFETY: `sleep(1)` is interrupted by `SIGUSR1`.
            unsafe { libc::sleep(1) };
        }
        // SAFETY: exiting forked child process without running parent atexit handlers.
        unsafe { libc::_exit(res) };
    }

    /// `mc_interactive(sWhat)`.
    // R: parallel/src/fork.c:mc_interactive
    [1] fn robigo_rtapi_parallel_mc_interactive(s_what: Sexp) -> Sexp => |cx, _s| {
        crate::memory::safepoint(cx)?;
        let what = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_what)?;
        if what != NA_INTEGER {
            robigo_rtbuiltins::sysutils::set_interactive(cx, what != 0);
        }
        Ok(cx.logical_value(robigo_rtbuiltins::sysutils::interactive(cx) as i32).sexp())
    }

    /// `mc_affinity(req)`: get/set Linux CPU affinity (1-based indices).
    // R: parallel/src/fork.c:mc_affinity
    [1] fn robigo_rtapi_parallel_mc_affinity(req: Sexp) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (req, s);
            return Ok(cx.nil().sexp());
        }
        #[cfg(target_os = "linux")]
        {
            let req_ty = req.bind(cx).sexptype();
            if req_ty != NILSXP && req_ty != INTSXP && req_ty != REALSXP {
                return Err(cx.error("invalid CPU affinity specification"));
            }
            let req_int = if req_ty == REALSXP {
                Some(s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, req, INTSXP, o))?)
            } else if req_ty == INTSXP {
                Some(req)
            } else {
                None
            };

            if let Some(ri) = req_int {
                let v = copy_vec(ri.bind(cx).as_vector::<i32>().unwrap());
                let mut max_cpu: i32 = 0;
                for &c in &v {
                    if c > max_cpu {
                        max_cpu = c;
                    }
                    if c < 1 {
                        return Err(cx.error("invalid CPU affinity specification"));
                    }
                }
                if max_cpu <= libc::CPU_SETSIZE {
                    // SAFETY: `CPU_ZERO`, `CPU_SET` with `0 <= c - 1 < CPU_SETSIZE`, `sched_setaffinity`.
                    unsafe {
                        let mut cs: libc::cpu_set_t = std::mem::zeroed();
                        libc::CPU_ZERO(&mut cs);
                        for &c in &v {
                            libc::CPU_SET((c - 1) as usize, &mut cs);
                        }
                        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &cs);
                    }
                } else {
                    return Err(cx.error("requested CPU set is too large for this system"));
                }
            }

            // SAFETY: `CPU_ZERO` and `sched_getaffinity` on stack `cpu_set_t`.
            let cpus: Option<Vec<i32>> = unsafe {
                let mut cs: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_ZERO(&mut cs);
                if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut cs) != 0 {
                    None
                } else {
                    let mut out = Vec::new();
                    for i in 0..(libc::CPU_SETSIZE as usize) {
                        if libc::CPU_ISSET(i, &cs) {
                            out.push((i + 1) as i32);
                        }
                    }
                    Some(out)
                }
            };

            match cpus {
                None => {
                    if req_ty == NILSXP {
                        Err(cx.error("retrieving CPU affinity set failed"))
                    } else {
                        Ok(cx.nil().sexp())
                    }
                }
                Some(out) => {
                    let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&out)?.finish().into())))?;
                    Ok(res.bind(cx).sexp())
                }
            }
        }
    }
}
