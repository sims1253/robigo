//! Owned, lazy, fork-safe, zero-allocation scoped thread pool for pure
//! slice/BLAS kernels (`docs/spare-cores-council.md`, Track 2 / #378).
//!
//! - Default (`threads == 1`): spawns ZERO worker threads and never touches
//!   any mutex or condvar on the dispatch path.
//! - Fork safety:
//!   - Coordinates with `robigo-heap/src/fork.rs` / `robigo-rtcore/src/isolate.rs`
//!     through [`fork_prepare`] and [`fork_release`], quiescing any active
//!     parallel job before `fork` and locking `DISPATCH_GATE -> POOL_STATE` in
//!     strict global lock order.
//!   - Tracks the owning process ID via `libc::getpid()` so a forked child
//!     (even without `pthread_atfork`) immediately marks itself forked and
//!     executes sequentially (`1` thread) without ever spawning threads or
//!     touching inherited condvars.
//! - Scoped dispatch: zero heap allocation per call; job state lives on the
//!   calling thread's stack and the calling thread participates as worker 0.

use crate::Config;
use crate::fp::FpEnv;
use std::any::Any;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

thread_local! {
    /// Tracks whether the current thread is already inside a `parallel_scope`
    /// job (either as worker 0 or as a pool worker). Const-initialized with no
    /// TLS destructor so it never acquires glibc's `__cxa_thread_atexit_impl`.
    static IN_PARALLEL_SCOPE: Cell<bool> = const { Cell::new(false) };
}

struct ScopeGuard;

impl ScopeGuard {
    #[inline]
    fn enter() -> Self {
        IN_PARALLEL_SCOPE.with(|f| f.set(true));
        Self
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        IN_PARALLEL_SCOPE.with(|f| f.set(false));
    }
}

const MAX_THREADS: usize = 1024;

static CONFIG_THREADS: AtomicUsize = AtomicUsize::new(1);
static CONFIG_PAR_MIN: AtomicUsize = AtomicUsize::new(0);
static FORKED_CHILD: AtomicBool = AtomicBool::new(false);
static OWNER_PID: AtomicU32 = AtomicU32::new(0);
static SPAWNED_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Serializes parallel dispatches and `fork_prepare` so at most one scoped job
/// is active and `fork` never catches workers mid-job or mid-spawn.
static DISPATCH_GATE: Mutex<()> = Mutex::new(());
/// Protects [`PoolState`] transitions between main thread and workers.
static POOL_STATE: Mutex<PoolState> = Mutex::new(PoolState::new());
static JOB_CV: Condvar = Condvar::new();
static DONE_CV: Condvar = Condvar::new();

#[derive(Clone, Copy)]
struct RawJob {
    run: unsafe fn(*const (), usize, usize),
    env: *const (),
    num_workers: usize,
    fp_env: FpEnv,
    panic_slot: *const Mutex<Option<Box<dyn Any + Send>>>,
}

// SAFETY: `RawJob` points to `Sync` closure state and a `Mutex` panic slot on
// the dispatching thread's stack; the dispatching thread blocks on `DONE_CV`
// until `workers_running == 0` before returning or unwinding.
unsafe impl Send for RawJob {}

struct PoolState {
    generation: u64,
    workers_started: usize,
    workers_running: usize,
    job: Option<RawJob>,
}

impl PoolState {
    const fn new() -> Self {
        Self { generation: 0, workers_started: 0, workers_running: 0, job: None }
    }
}

/// Guard held across a Unix `fork()` (`prepare` -> `parent`/`child`), releasing
/// `POOL_STATE` before `DISPATCH_GATE` in reverse acquisition order.
pub struct ForkGuard {
    _state: MutexGuard<'static, PoolState>,
    _dispatch: MutexGuard<'static, ()>,
    parent_pid: u32,
}

#[inline]
pub(crate) fn current_pid() -> u32 {
    #[cfg(unix)]
    {
        #[allow(clippy::disallowed_methods)] // inputs: fork pid check only, never exposed
        // SAFETY: `getpid` is always safe and has no side effects.
        unsafe {
            libc::getpid() as u32
        }
    }
    #[cfg(not(unix))]
    {
        1
    }
}

/// Apply pool configuration parsed by the runtime via `robigo-inputs`.
pub fn configure(cfg: Config) {
    let par_min = cfg.par_min.unwrap_or(0);
    CONFIG_PAR_MIN.store(par_min, Ordering::Release);

    if FORKED_CHILD.load(Ordering::Acquire) {
        CONFIG_THREADS.store(1, Ordering::Release);
        return;
    }
    let mut threads = cfg.threads.clamp(1, MAX_THREADS);
    if threads > 1 {
        let pid = current_pid();
        let owner = OWNER_PID.load(Ordering::Acquire);
        if owner == 0 {
            if let Err(existing) = OWNER_PID.compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire)
                && existing != pid
            {
                FORKED_CHILD.store(true, Ordering::Release);
                threads = 1;
            }
        } else if owner != pid {
            FORKED_CHILD.store(true, Ordering::Release);
            threads = 1;
        }
    }
    CONFIG_THREADS.store(threads, Ordering::Release);
}

/// Effective thread count for the current process (`1` when disabled or inside
/// a forked child). Fast path is a single relaxed atomic load when `threads == 1`.
#[inline(always)]
pub fn effective_threads() -> usize {
    let t = CONFIG_THREADS.load(Ordering::Relaxed);
    if t <= 1 {
        return 1;
    }
    effective_threads_slow(t)
}

#[inline]
fn effective_threads_slow(t: usize) -> usize {
    if FORKED_CHILD.load(Ordering::Acquire) {
        return 1;
    }
    let owner = OWNER_PID.load(Ordering::Acquire);
    if owner != 0 && current_pid() != owner {
        FORKED_CHILD.store(true, Ordering::Release);
        CONFIG_THREADS.store(1, Ordering::Release);
        return 1;
    }
    t
}

/// Configured `ROBIGO_PAR_MIN` override (`0` when unset).
#[inline(always)]
pub fn par_min_override() -> usize {
    CONFIG_PAR_MIN.load(Ordering::Relaxed)
}

/// Effective element/work threshold for a kernel class whose default is `default_min`.
#[inline(always)]
pub fn threshold(default_min: usize) -> usize {
    let over = CONFIG_PAR_MIN.load(Ordering::Relaxed);
    if over != 0 { over } else { default_min }
}

/// Number of background worker threads spawned in this process (`0` at default `threads == 1`).
pub fn spawned_worker_count() -> usize {
    SPAWNED_WORKERS.load(Ordering::Acquire)
}

/// Whether this process has been detected as a forked child (permanently sequential).
pub fn is_forked_child() -> bool {
    if FORKED_CHILD.load(Ordering::Acquire) {
        return true;
    }
    let owner = OWNER_PID.load(Ordering::Acquire);
    if owner != 0 && current_pid() != owner {
        FORKED_CHILD.store(true, Ordering::Release);
        CONFIG_THREADS.store(1, Ordering::Release);
        return true;
    }
    false
}

/// Quiesce the worker pool before `fork()`. Called by `robigo-rtcore`'s
/// `pthread_atfork` `prepare` handler in strict global lock order.
pub fn fork_prepare() -> ForkGuard {
    let dispatch = DISPATCH_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    debug_assert_eq!(state.workers_running, 0);
    ForkGuard { _state: state, _dispatch: dispatch, parent_pid: current_pid() }
}

/// Release the pool locks after `fork()`. In the child, permanently marks
/// `FORKED_CHILD` so the child never spawns threads or touches inherited condvars.
pub fn fork_release(guard: ForkGuard) {
    if current_pid() != guard.parent_pid {
        FORKED_CHILD.store(true, Ordering::Release);
        CONFIG_THREADS.store(1, Ordering::Release);
    }
    drop(guard);
}

fn worker_loop(worker_id: usize) {
    let mut guard = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    guard.workers_started += 1;
    DONE_CV.notify_all();
    let mut last_gen = guard.generation;
    loop {
        while guard.generation == last_gen {
            guard = JOB_CV.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        last_gen = guard.generation;
        let Some(job) = guard.job else {
            continue;
        };
        if worker_id >= job.num_workers {
            continue;
        }
        drop(guard);

        let res = catch_unwind(AssertUnwindSafe(|| {
            let _in_scope = ScopeGuard::enter();
            job.fp_env.apply_and_verify();
            // SAFETY: dispatching thread holds `DISPATCH_GATE` and blocks on
            // `workers_running == 0` before returning, keeping `job.env` alive.
            unsafe { (job.run)(job.env, worker_id, job.num_workers) };
        }));
        if let Err(payload) = res {
            // SAFETY: `job.panic_slot` lives on the dispatching thread's stack
            // until after all workers decrement `workers_running` to 0.
            let slot = unsafe { &*job.panic_slot };
            let mut p = slot.lock().unwrap_or_else(|e| e.into_inner());
            if p.is_none() {
                *p = Some(payload);
            }
        }

        guard = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.workers_running -= 1;
        if guard.workers_running == 0 {
            DONE_CV.notify_one();
        }
    }
}

/// Lazily spawn enough workers so at least `needed` background workers are
/// running and parked on `JOB_CV`. Must be called with `DISPATCH_GATE` held.
fn ensure_workers(needed: usize) -> usize {
    let cur = SPAWNED_WORKERS.load(Ordering::Acquire);
    if cur >= needed {
        return cur;
    }
    let pid = current_pid();
    let _ = OWNER_PID.compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire);
    let mut total = cur;
    for id in (cur + 1)..=needed {
        match std::thread::Builder::new().name(format!("robigo-w{id}")).spawn(move || worker_loop(id)) {
            Ok(_) => total += 1,
            Err(_) => break,
        }
    }
    if total > cur {
        let mut guard = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        while guard.workers_started < total {
            guard = DONE_CV.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        SPAWNED_WORKERS.store(total, Ordering::Release);
    }
    total
}

/// Run `f(worker_id, num_workers)` across up to `max_workers` threads (with
/// `worker_id == 0` executing on the calling thread and `1..num_workers` on
/// lazy background pool workers).
///
/// Re-entrant calls from inside a running job (on either the dispatching thread
/// or a worker thread) fall back to sequential `f(0, 1)` rather than
/// deadlocking on the non-reentrant `DISPATCH_GATE` mutex.
pub fn parallel_scope<F>(max_workers: usize, f: F)
where
    F: Fn(usize, usize) + Sync,
{
    let target = effective_threads().min(max_workers);
    if target <= 1 || IN_PARALLEL_SCOPE.with(Cell::get) {
        f(0, 1);
        return;
    }
    let fp_env = FpEnv::capture();
    let gate = DISPATCH_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let target = effective_threads().min(max_workers);
    if target <= 1 {
        drop(gate);
        f(0, 1);
        return;
    }
    let available_bg = ensure_workers(target - 1);
    let num_workers = (available_bg + 1).min(target);
    if num_workers <= 1 {
        drop(gate);
        f(0, 1);
        return;
    }

    /// # Safety
    /// `env` must be a valid shared reference to `F` for the entire call.
    unsafe fn trampoline<F: Fn(usize, usize) + Sync>(env: *const (), wid: usize, nw: usize) {
        // SAFETY: caller ensures `env` points to a live `F` on the main stack.
        let func = unsafe { &*(env as *const F) };
        func(wid, nw);
    }

    let panic_slot: Mutex<Option<Box<dyn Any + Send>>> = Mutex::new(None);
    let raw_job = RawJob {
        run: trampoline::<F>,
        env: (&raw const f).cast::<()>(),
        num_workers,
        fp_env,
        panic_slot: &raw const panic_slot,
    };

    {
        let mut guard = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.job = Some(raw_job);
        guard.workers_running = num_workers - 1;
        guard.generation += 1;
        JOB_CV.notify_all();
    }

    let main_res = catch_unwind(AssertUnwindSafe(|| {
        let _in_scope = ScopeGuard::enter();
        f(0, num_workers);
    }));

    {
        let mut guard = POOL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        while guard.workers_running > 0 {
            guard = DONE_CV.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.job = None;
    }
    drop(gate);

    // Both a worker and worker 0 can panic in the same scope; `resume_unwind`
    // does not return, so surface the worker payload deterministically first
    // instead of silently dropping it.
    if let Some(payload) = panic_slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
        resume_unwind(payload);
    }
    if let Err(payload) = main_res {
        resume_unwind(payload);
    }
}

/// Partition `0..total` into balanced contiguous chunks across active workers.
#[inline]
pub fn partition_range(total: usize, worker_id: usize, num_workers: usize) -> (usize, usize) {
    let base = total / num_workers;
    let rem = total % num_workers;
    let start = worker_id * base + worker_id.min(rem);
    let end = start + base + usize::from(worker_id < rem);
    (start, end)
}
