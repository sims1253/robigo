//! The process's fork handlers (robigo-heap's `fork.rs`), one test per lock:
//! another thread holds the lock while this one forks, and the child must
//! still start an isolate, write the environment (`Sys.setenv`'s writer)
//! and intern a new symbol. Without the handlers the child inherits the
//! lock held by a thread it does not have, and blocks forever.
//!
//! **Each test runs in a process of its own** ([`isolated`]): the test
//! binary run again for that test alone. A fork copies every lock of the
//! process, std's own included, and libtest's other threads start and end
//! all the time (each test is a thread): a fork while one of them holds
//! std's thread-start lock (`thread_info::set_current_info`) leaves the
//! child a lock no thread of it releases, and the child's first thread
//! start hangs there. No fork handler of ours can cover std's locks, so a
//! test whose child starts threads forks while its process has no other
//! thread starting or ending (libtest's runs the one test, started before
//! it); a test's own holder threads may end during its fork only when its
//! child starts none. The timeout is
//! the outer process's: it kills the test's process group (the test, and
//! any child it forked) and reports it, so the forking process starts no
//! watchdog thread either.

#![allow(unsafe_code)]

use crate::OwnedIsolate;
use std::os::unix::ffi::OsStrExt;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What the child does after the fork: everything that takes the three
/// locks. Exit status 0 if it all worked. Each step it reaches is written
/// to `steps` (a pipe's write end; `write(2)` takes no lock), so a parent
/// whose child hangs can say where.
fn child_work(steps: i32) -> i32 {
    let step = |b: u8| {
        // SAFETY: one byte from a live local to the pipe's write end.
        unsafe { libc::write(steps, (&b as *const u8).cast(), 1) };
    };
    let r = std::panic::catch_unwind(|| {
        // the two locks of this crate, taken directly: free in the child on
        // any glibc (the writer below refuses before it takes `ENV` when an
        // older glibc counts several isolates)
        step(b'L');
        drop(crate::isolate::live_isolates());
        step(b'E');
        drop(crate::clib::env_write_lock());
        step(b'I');
        let mut iso = OwnedIsolate::new();
        step(b'G');
        // SAFETY: the child has one thread, this one: no other reads the
        // environment while it writes.
        iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
        let cx = iso.cx();
        // other tests' isolates still count in the child: on a glibc older
        // than MIN_GLIBC that is the writer's documented refusal
        step(b'W');
        match crate::clib::env_writer(cx) {
            Ok(w) => {
                step(b'S');
                assert!(w.set(b"ROBIGO_FORK_TEST", b"1"), "the child's setenv")
            }
            Err(crate::clib::EnvWriteRefused::SeveralIsolates)
                if crate::clib::glibc_version() < crate::clib::MIN_GLIBC => {}
            Err(e) => panic!("the child's environment writer: {e:?}"),
        }
        step(b'N');
        let _ = cx.install(format!("robigo_fork_test_{}", std::process::id()).as_bytes()).unwrap();
        // a session's temporary directory registered and forgotten (the
        // registry's lock; no `rm` process: a child may not be allowed one)
        step(b'T');
        let d = crate::clib::mkdtemp(b"/tmp/robigo-fork-test-XXXXXX", robigo_inputs::Why::blocks("a test"))
            .expect("the child's mkdtemp");
        cx.set_temp_dir(Some(d.clone()));
        cx.set_temp_dir(None);
        std::fs::remove_dir(std::ffi::OsStr::from_bytes(&d)).expect("the child's temporary directory removed");
        step(b'D');
        drop(iso);
        step(b'X');
    });
    if r.is_ok() { 0 } else { 1 }
}

/// What a hung child is doing: the steps its pipe received, and the kernel's
/// view of it (`/proc/<pid>/syscall`: a futex wait names the lock's address;
/// `wchan`), for a timeout's message.
fn hung_child_report(pid: i32, steps_rd: i32) -> String {
    let mut buf = [0u8; 64];
    // SAFETY: a nonblocking read end, into a local buffer.
    let n = unsafe { libc::read(steps_rd, buf.as_mut_ptr().cast(), buf.len()) };
    let steps = if n > 0 { String::from_utf8_lossy(&buf[..n as usize]).into_owned() } else { String::new() };
    let proc = |f: &str| robigo_inputs::read_to_string(format!("/proc/{pid}/{f}")).unwrap_or_else(|e| format!("({e})"));
    format!(
        "steps {steps:?} (L live, E env, I isolate, G grant, W writer, S setenv, N install, T temp dir, D done, X dropped); \
         syscall {:?}; wchan {:?}; locks: LIVE_ISOLATES {:p}, ENV {:p}",
        proc("syscall").trim(),
        proc("wchan"),
        crate::isolate::live_isolates_addr(),
        crate::clib::env_lock_addr(),
    )
}

/// The environment variable that names the one fork test a process runs
/// ([`isolated`]).
const ISOLATED: &str = "ROBIGO_FORK_TEST_ALONE";

/// Whether the caller, fork test `name`, runs here: in the process
/// [`isolated`] started for it (true), or, in any other, after that process
/// ran it (false; the outer test then has nothing left to do): the test
/// binary again with `--exact fork_tests::<name> --test-threads=1`, in a
/// process group of its own, killed with its children after `secs`. Its
/// output is reported when it fails, hangs or does not run the test.
pub(crate) fn isolated(name: &str, secs: u64) -> bool {
    if robigo_inputs::var_os(ISOLATED).is_some_and(|v| v == name) {
        return true;
    }
    use std::os::unix::process::CommandExt;
    let full = format!("fork_tests::{name}");
    let log = robigo_inputs::temp_dir().join(format!("robigo-fork-test-{}-{name}.log", std::process::id()));
    let out = std::fs::File::create(&log).expect("the fork test's log");
    let err = out.try_clone().expect("the fork test's log");
    let mut child = std::process::Command::new(robigo_inputs::current_exe().expect("the test binary"))
        .args(["--exact", &full, "--test-threads=1", "--nocapture"])
        .env(ISOLATED, name)
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .expect("the fork test's process");
    let pid = child.id() as i32;
    // the leader's end observed without reaping it (waitid's WNOWAIT): its
    // zombie keeps the group's id, so nothing below can reach a group that
    // reused it
    let until = Instant::now() + Duration::from_secs(secs);
    let ended = loop {
        // SAFETY: a zeroed siginfo is plain data, valid as an out-argument.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: P_PID of our own child, not reaped (WNOWAIT); `info` a
        // live out-argument.
        let r = unsafe {
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT | libc::WNOHANG)
        };
        // SAFETY: waitid filled `info` when it returned 0.
        if r == 0 && unsafe { info.si_pid() } == pid {
            break true;
        }
        if r != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            panic!("{full}: waitid: {}", std::io::Error::last_os_error());
        }
        if Instant::now() >= until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // the group's other members (the test's children it left behind),
    // killed, as is the leader if it did not end; only then the leader
    // reaped and the outcome reported
    let others = group_members(pid);
    if !ended || !others.is_empty() {
        // SAFETY: our own process group, its id held by the unreaped leader.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let status = child.wait().expect("the fork test's status");
    let text = robigo_inputs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    if !ended {
        panic!("{full}: no end in {secs} s (a fork or a child's thread start hung); its output:\n{text}");
    }
    if !status.success() {
        panic!("{full} failed in its own process ({status}); its output:\n{text}");
    }
    // (libtest's summary for the one test run: an exact name that matched
    // nothing says "0 passed")
    if !text.contains("test result: ok. 1 passed") {
        panic!("{full}: its own process ran no such test:\n{text}");
    }
    if !others.is_empty() {
        panic!("{full}: processes {others:?} of its group outlived it");
    }
    false
}

/// The processes of process group `pgid` other than `pgid` itself, from
/// `/proc/<pid>/stat` (its 5th field).
fn group_members(pgid: i32) -> Vec<i32> {
    let mut out = Vec::new();
    for e in robigo_inputs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if pid == pgid {
            continue;
        }
        let Ok(stat) = robigo_inputs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // after the command's closing parenthesis: state, ppid, pgrp
        let fields: Vec<&str> = stat.rsplit_once(')').map_or("", |(_, r)| r).split_whitespace().collect();
        if fields.get(2).and_then(|g| g.parse::<i32>().ok()) == Some(pgid) {
            out.push(pid);
        }
    }
    out
}

/// Abort the whole test process if `done` is not set within `secs`: a fork
/// that never returns (a `prepare` handler stuck on a lock) hangs before any
/// deadline of the caller's could run.
/// The watchdog is disarmed when its guard drops, so a test that fails
/// (rather than hangs) ends with its own panic, not an abort later on.
pub(crate) fn watchdog(what: &'static str, secs: u64) -> Watchdog {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if robigo_inputs::var_os(ISOLATED).is_some() {
        // (a fork test's own process: the outer one times it, and a thread
        // started here could hold std's thread-start lock at the fork)
        return Watchdog(done);
    }
    let d = std::sync::Arc::clone(&done);
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(secs);
        // (the flag read after the last sleep too: a guard dropped during
        // it disarms)
        while !d.load(std::sync::atomic::Ordering::SeqCst) {
            if Instant::now() >= until {
                abort_saying(&format!("{what}: no progress in {secs} s (a fork or its handlers hung)\n"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    Watchdog(done)
}

/// Abort the process, saying why on fd 2 if that does not block: the raw
/// `write(2)` (not `eprintln!`: std's stderr lock may be the stuck one)
/// runs on a thread of its own, and the abort follows a short wait whether
/// or not it finished (a full stderr pipe can block it).
pub(crate) fn abort_saying(msg: &str) -> ! {
    let msg = msg.to_owned();
    // the message from a thread of its own, the abort after a short wait
    // whether or not the write finished (a full stderr pipe can block it
    // even after `poll` said there was room; Sol S4)
    // (a thread the system refuses only loses the message)
    let _ = std::thread::Builder::new().spawn(move || {
        // SAFETY: a live buffer to fd 2.
        unsafe { libc::write(2, msg.as_ptr().cast(), msg.len()) };
    });
    std::thread::sleep(Duration::from_millis(200));
    std::process::abort();
}

/// [`watchdog`]'s guard: dropping it disarms the watchdog.
pub(crate) struct Watchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Wait for a killed child to end (`waitpid`, again after a signal).
pub(crate) fn reap(pid: i32) {
    let mut status = 0;
    // SAFETY: our own child; `status` is writable.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
    {}
}

/// The fork tests, one at a time: each forks while its own lock is held,
/// and another test's fork would enter `prepare` and release this one's
/// holder before this test's fork does.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Wait up to 20 s for the child `pid` (which reports its steps to the
/// pipe `fds`), close the pipe, and give its status. A child that never
/// finishes is killed and reaped, and the test fails, saying where it hung.
fn wait_for_child(what: &str, pid: i32, fds: [i32; 2]) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut status = 0;
    loop {
        // SAFETY: `pid` is this process's child; `status` is writable.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            break;
        }
        assert!(r == 0, "{what}: waitpid failed: {}", std::io::Error::last_os_error());
        if Instant::now() > deadline {
            let report = hung_child_report(pid, fds[0]);
            // SAFETY: our own child, killed and reaped; the pipe's ends, ours.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                reap(pid);
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            panic!("{what}: the child never finished: {report}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: the pipe's two ends, ours.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
    status
}

/// A pipe for a child's step reports (`child_work`).
fn step_pipe(what: &str) -> [i32; 2] {
    let mut fds = [0i32; 2];
    #[cfg(not(target_vendor = "apple"))]
    // SAFETY: a two-int array for the pipe's ends.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) }, 0, "{what}: pipe");
    #[cfg(target_vendor = "apple")]
    // SAFETY: a two-int array for the pipe's ends, then setting CLOEXEC and
    // NONBLOCK on both freshly-created descriptors.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0, "{what}: pipe");
        for fd in fds {
            assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0, "{what}: cloexec");
            let flags = libc::fcntl(fd, libc::F_GETFL);
            assert!(flags >= 0, "{what}: getfl");
            assert_eq!(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK), 0, "{what}: nonblock");
        }
    }
    fds
}

/// Fork while another thread holds a lock (`hold` returns its guard), and
/// check that the child finishes `child_work`.
///
/// The overlap is observed, not timed: the holder releases only once a fork
/// has entered the `prepare` handler (`robigo_heap::fork_prepares`). The
/// counter is bumped before `prepare` takes its locks. `prepare` takes
/// every one of them, so it must wait until the holder releases this one,
/// and the fork happens only once `prepare` holds it. The child therefore
/// starts with the lock owned by its own (forking) thread, which `child`
/// releases. Without the handlers no `prepare` runs: the holder gives up
/// after 2 s, by which time the fork has happened with the lock held, and
/// the child blocks for ever (the negative control: with registration
/// disabled, every one of these tests times out).
fn fork_while_held<G: 'static>(what: &'static str, hold: fn() -> G) {
    let _one = one_at_a_time();
    // load-bearing: starting an isolate publishes this crate's fork locks
    // (`with_options` repeats the constructor's `set_fork_locks`), so the
    // test means the same if a linker dropped the constructor
    drop(OwnedIsolate::new());
    let _dog = watchdog(what, 60);
    let (held_tx, held_rx) = mpsc::channel();
    let before = robigo_heap::fork_prepares();
    let holder = std::thread::spawn(move || {
        let g = hold();
        held_tx.send(()).unwrap();
        let give_up = Instant::now() + Duration::from_secs(2);
        while robigo_heap::fork_prepares() == before && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(g);
    });
    held_rx.recv().unwrap();
    let fds = step_pipe(what);
    // SAFETY: the child runs `child_work` and exits without returning into
    // the test harness (`_exit`).
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "{what}: fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let s = child_work(fds[1]);
        // SAFETY: ends the child at once, running no handler of the parent's.
        unsafe { libc::_exit(s) };
    }
    holder.join().unwrap();
    let status = wait_for_child(what, pid, fds);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "{what}: the child failed (status {status})");
}

#[test]
fn a_child_forked_while_the_live_isolate_lock_is_held_starts_an_isolate() {
    if !isolated("a_child_forked_while_the_live_isolate_lock_is_held_starts_an_isolate", 120) {
        return;
    }
    fork_while_held("LIVE_ISOLATES", crate::isolate::live_isolates);
}

#[test]
fn a_child_forked_while_the_environment_lock_is_held_writes_it() {
    if !isolated("a_child_forked_while_the_environment_lock_is_held_writes_it", 120) {
        return;
    }
    fork_while_held("ENV", crate::clib::env_write_lock);
}

/// A conversion whose closure panics still puts `TZ` back (the reset is a
/// guard's drop), so the process's time zone is not left at the
/// conversion's. In a child: the test writes the environment.
#[test]
fn a_panic_in_a_time_zone_conversion_puts_tz_back() {
    if !isolated("a_panic_in_a_time_zone_conversion_puts_tz_back", 120) {
        return;
    }
    let _one = one_at_a_time();
    let _dog = watchdog("a panic in with_tz", 60);
    // SAFETY: the child (one thread) runs the code below and ends with
    // `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = (|| {
            let mut iso = OwnedIsolate::new();
            // SAFETY: the child has one thread, this one.
            iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
            let cx = iso.cx();
            match crate::clib::env_writer(cx) {
                Ok(w) => {
                    w.set(b"TZ", b"UTC");
                }
                // (another test's isolates count on an old glibc: nothing
                // to test there)
                Err(_) => return 0,
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::clib::with_tz(cx, b"Europe/Berlin", |_, s| {
                    // in the zone: 1970-01-01 01:00 CET
                    assert_eq!(s.localtime(0).map(|t| t.hour), Some(1));
                    panic!("a conversion's panic");
                })
            }));
            if r.is_ok() {
                return 2;
            }
            if robigo_inputs::var_os("TZ").as_deref() != Some(std::ffi::OsStr::new("UTC")) {
                return 3;
            }
            // and the C library's zone with it (tzset ran again)
            if crate::clib::localtime(0).map(|t| t.hour) != Some(0) {
                return 4;
            }
            0
        })();
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status), "the child did not exit (status {status})");
    let code = libc::WEXITSTATUS(status);
    assert_eq!(code, 0, "2: no panic; 3: TZ not put back; 4: localtime not back in UTC");
}

/// In a child (the tests write the environment): `TZ=UTC`, two isolates
/// built on two threads, then `first` in a Berlin session while `second`
/// (on the other thread) runs its contested call. Berlin converts only once
/// `second` is waiting for the session lock (`clib::TZ_SESSION_WAITS`, and
/// Berlin still the owner under the lock's mutex: `tz_session_still_mine`); if
/// `second`'s call ends, or it enters a session of its own (`inside`, the
/// second argument), before that, the two overlapped: a failure. No wait
/// has a timeout (the watchdog bounds a hang). `second`'s third argument
/// tells whether Berlin converted. On a glibc older than `clib::MIN_GLIBC`,
/// two live isolates cannot write the environment (`EnvWriteRefused::SeveralIsolates`),
/// so both threads assert that refusal and `TZ` stays `"UTC"`. The child's exit
/// status: 0 all well, 2 a check failed (said on stderr), 3 `TZ` after both not
/// expected.
fn two_isolates_in_a_child(
    what: &'static str,
    second: fn(&mut crate::Cx, &dyn Fn(), &dyn Fn() -> bool) -> Result<(), String>,
    tz_after: &'static str,
) {
    let _one = one_at_a_time();
    let _dog = watchdog(what, 120);
    // SAFETY: the child runs the threads below and ends with `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};
            const PENDING: u8 = 0;
            const ENTERED: u8 = 1;
            const ABORTED: u8 = 2;
            const PANICKED: u8 = 3;
            struct ThreadAGuard {
                state: Arc<AtomicU8>,
                done: Arc<AtomicBool>,
            }
            impl Drop for ThreadAGuard {
                fn drop(&mut self) {
                    let _ = self.state.compare_exchange(PENDING, PANICKED, SeqCst, SeqCst);
                    self.done.store(true, SeqCst);
                }
            }
            struct FlagGuard(Arc<AtomicBool>);
            impl Drop for FlagGuard {
                fn drop(&mut self) {
                    self.0.store(true, SeqCst);
                }
            }
            // SAFETY: the child's environment, before its threads start.
            unsafe { libc::setenv(c"TZ".as_ptr(), c"UTC".as_ptr(), 1) };
            let old_glibc = crate::clib::glibc_version() < crate::clib::MIN_GLIBC;
            let waits0 = crate::clib::TZ_SESSION_WAITS.load(SeqCst);
            let ready = Arc::new(std::sync::Barrier::new(2));
            let state = Arc::new(AtomicU8::new(PENDING));
            let [inside, finished, done] = std::array::from_fn(|_| Arc::new(AtomicBool::new(false)));
            let isolate = || {
                let mut iso = OwnedIsolate::new();
                // SAFETY: the test's isolates read the environment only
                // through clib's wrappers.
                iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
                iso
            };
            let a = {
                let (ready, state, inside, finished, done) =
                    (ready.clone(), state.clone(), inside.clone(), finished.clone(), done.clone());
                std::thread::spawn(move || -> Result<(), String> {
                    let mut iso = isolate();
                    let _wake = ThreadAGuard { state: state.clone(), done: done.clone() };
                    ready.wait();
                    let r = crate::clib::with_tz(iso.cx(), b"Europe/Berlin", |_, s| {
                        state.store(ENTERED, SeqCst);
                        let contended = loop {
                            if crate::clib::TZ_SESSION_WAITS.load(SeqCst) > waits0 {
                                // (and it is waiting, not past its wait)
                                break crate::clib::tz_session_still_mine();
                            }
                            if finished.load(SeqCst) || inside.load(SeqCst) {
                                break false;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        };
                        let r = (s.localtime(0).map(|t| t.hour), s.tzname().map(|n| n.to_vec()), contended);
                        done.store(true, SeqCst);
                        r
                    });
                    if state.compare_exchange(PENDING, ABORTED, SeqCst, SeqCst).is_ok() {
                        // Keep `iso` alive while thread `b` observes the second live isolate.
                        while !finished.load(SeqCst) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    if old_glibc {
                        return match r {
                            Err(crate::clib::TzError::Refused(crate::clib::EnvWriteRefused::SeveralIsolates)) => Ok(()),
                            other => {
                                Err(format!("Berlin (glibc < MIN_GLIBC): expected SeveralIsolates, got {other:?}"))
                            }
                        };
                    }
                    match r {
                        Ok((Some(1), names, true)) if names[0] == b"CET" => Ok(()),
                        Ok((h, names, contended)) => Err(format!(
                            "Berlin: hour {h:?}, tzname {:?}, the other's call waited for the session: {contended}",
                            names.map(|n| String::from_utf8_lossy(&n).into_owned())
                        )),
                        Err(e) => Err(format!("Berlin: {e:?}")),
                    }
                })
            };
            let b = {
                let (ready, state, inside, finished, done) =
                    (ready.clone(), state.clone(), inside.clone(), finished.clone(), done.clone());
                std::thread::spawn(move || -> Result<(), String> {
                    let _fin = FlagGuard(finished.clone());
                    let mut iso = isolate();
                    ready.wait();
                    let phase = loop {
                        let s = state.load(SeqCst);
                        if s != PENDING {
                            break s;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    };
                    if phase != ENTERED {
                        if old_glibc && phase == ABORTED {
                            return match crate::clib::env_writer(iso.cx()).err() {
                                Some(crate::clib::EnvWriteRefused::SeveralIsolates) => Ok(()),
                                other => {
                                    Err(format!("second (glibc < MIN_GLIBC): expected SeveralIsolates, got {other:?}"))
                                }
                            };
                        }
                        return Ok(());
                    }
                    second(iso.cx(), &|| inside.store(true, SeqCst), &|| done.load(SeqCst))
                })
            };
            let joined = |t: std::thread::JoinHandle<Result<(), String>>| t.join().unwrap_or(Err("panicked".into()));
            let (ra, rb) = (joined(a), joined(b));
            let mut code = 0;
            for r in [&ra, &rb] {
                if let Err(e) = r {
                    eprintln!("{e}");
                    code = 2;
                }
            }
            let expected_tz = if old_glibc { "UTC" } else { tz_after };
            let tz = robigo_inputs::var_os("TZ");
            if tz.as_deref() != Some(std::ffi::OsStr::new(expected_tz)) {
                eprintln!("TZ after both: {tz:?} (expected {expected_tz:?})");
                code = 3;
            }
            code
        };
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status), "the child did not exit (status {status})");
    assert_eq!(
        libc::WEXITSTATUS(status),
        0,
        "2: a thread's check failed or it panicked (above); 3: TZ after both not expected"
    );
}

/// Two isolates' sessions at once, in two zones: the second waits for the
/// first's reset, and each converts in its own zone and sees its names.
#[test]
fn two_isolates_converting_in_two_zones_at_once_each_keep_theirs() {
    if !isolated("two_isolates_converting_in_two_zones_at_once_each_keep_theirs", 120) {
        return;
    }
    two_isolates_in_a_child(
        "two time zone sessions",
        |cx, inside, berlin_done| {
            let r = crate::clib::with_tz(cx, b"Asia/Tokyo", |_, s| {
                inside();
                // (if the sessions overlapped, stay in across Berlin's
                // conversion, which then converts in Tokyo)
                while !berlin_done() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                (s.localtime(0).map(|t| t.hour), s.tzname()[0].to_vec())
            });
            match r {
                Ok((Some(9), n)) if n == b"JST" => Ok(()),
                r => Err(format!("Tokyo: {r:?}")),
            }
        },
        "UTC",
    );
}

/// A conversion in the process's zone during another isolate's session:
/// it waits for the reset, and converts in UTC.
#[test]
fn a_conversion_during_another_isolates_session_is_in_the_process_zone() {
    if !isolated("a_conversion_during_another_isolates_session_is_in_the_process_zone", 120) {
        return;
    }
    two_isolates_in_a_child(
        "a conversion during a time zone session",
        |_, _, _| match crate::clib::localtime(0).map(|t| t.hour) {
            Some(0) => Ok(()),
            h => Err(format!("the process's zone: hour {h:?}")),
        },
        "UTC",
    );
}

/// `Sys.setenv(TZ = ...)` from another isolate during a session: the write
/// waits for the session's reset (the session converts in its own zone),
/// and is not undone by it.
#[test]
fn a_tz_write_during_another_isolates_session_waits_for_its_reset() {
    if !isolated("a_tz_write_during_another_isolates_session_waits_for_its_reset", 120) {
        return;
    }
    two_isolates_in_a_child(
        "a TZ write during a time zone session",
        |cx, _, _| match crate::clib::env_writer(cx) {
            Ok(w) if w.set(b"TZ", b"Asia/Tokyo") => Ok(()),
            Ok(_) => Err("setenv failed".into()),
            Err(e) => Err(format!("the writer: {e:?}")),
        },
        "Asia/Tokyo",
    );
}

/// A session inside a session on one thread (a handler's `as.POSIXlt`): the
/// lock nests, and each reset puts back the zone of the one outside.
#[test]
fn a_session_in_a_session_puts_back_the_outer_zone() {
    if !isolated("a_session_in_a_session_puts_back_the_outer_zone", 120) {
        return;
    }
    let _one = one_at_a_time();
    let _dog = watchdog("nested time zone sessions", 60);
    // SAFETY: the child ends with `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = (|| {
            // SAFETY: the child has one thread, this one.
            unsafe { libc::setenv(c"TZ".as_ptr(), c"UTC".as_ptr(), 1) };
            let mut iso = OwnedIsolate::new();
            // SAFETY: the child has one thread, this one.
            iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
            let cx = iso.cx();
            let r = crate::clib::with_tz(cx, b"Europe/Berlin", |cx, s| {
                let inner = crate::clib::with_tz(cx, b"Asia/Tokyo", |_, s| s.localtime(0).map(|t| t.hour));
                (
                    inner,
                    s.localtime(0).map(|t| t.hour),
                    crate::clib::localtime(0).map(|t| t.hour),
                    robigo_inputs::var_os("TZ"),
                )
            });
            match r {
                Ok((Ok(Some(9)), Some(1), Some(1), Some(tz))) if tz == "Europe/Berlin" => {}
                Ok(r) => {
                    eprintln!("{r:?}");
                    return 2;
                }
                Err(_) => return 0,
            }
            if robigo_inputs::var_os("TZ").as_deref() != Some(std::ffi::OsStr::new("UTC")) {
                return 3;
            }
            if crate::clib::localtime(0).map(|t| t.hour) != Some(0) {
                return 4;
            }
            0
        })();
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status), "the child did not exit (status {status})");
    assert_eq!(libc::WEXITSTATUS(status), 0, "2: a zone wrong inside; 3: TZ not put back; 4: not back in UTC");
}

/// A fork while another thread is in a time zone session: the child (which
/// has not that thread) starts a session of its own instead of waiting
/// forever, and converts in the process's zone.
#[test]
fn a_child_forked_during_another_threads_session_converts() {
    if !isolated("a_child_forked_during_another_threads_session_converts", 120) {
        return;
    }
    let _one = one_at_a_time();
    let _dog = watchdog("a fork during a time zone session", 120);
    // SAFETY: the child runs the thread below and ends with `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = (|| {
            // SAFETY: the child's environment, before its thread starts.
            unsafe { libc::setenv(c"TZ".as_ptr(), c"UTC".as_ptr(), 1) };
            let (in_tx, in_rx) = mpsc::channel::<()>();
            let (end_tx, end_rx) = mpsc::channel::<()>();
            let t = std::thread::spawn(move || {
                let mut iso = OwnedIsolate::new();
                // SAFETY: the test's isolates read the environment only
                // through clib's wrappers.
                iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
                let _ = crate::clib::with_tz(iso.cx(), b"Europe/Berlin", |_, _| {
                    let _ = in_tx.send(());
                    let _ = end_rx.recv();
                });
            });
            if in_rx.recv().is_err() {
                return 5;
            }
            // SAFETY: the grandchild converts and ends with `_exit`.
            let gpid = unsafe { libc::fork() };
            if gpid == 0 {
                let code = (|| {
                    // the other thread's session was dropped: in Berlin's
                    // TZ (the child's environment), without waiting
                    if crate::clib::localtime(0).map(|t| t.hour) != Some(1) {
                        return 2;
                    }
                    let mut iso = OwnedIsolate::new();
                    // SAFETY: the grandchild has one thread, this one.
                    iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
                    match crate::clib::with_tz(iso.cx(), b"Asia/Tokyo", |_, s| s.localtime(0).map(|t| t.hour)) {
                        Ok(Some(9)) | Err(crate::clib::TzError::Refused(_)) => 0,
                        _ => 3,
                    }
                })();
                // SAFETY: ends the grandchild at once.
                unsafe { libc::_exit(code) };
            }
            let until = Instant::now() + Duration::from_secs(30);
            let mut status = 0;
            let done = loop {
                // SAFETY: polls the grandchild just forked.
                let r = unsafe { libc::waitpid(gpid, &mut status, libc::WNOHANG) };
                if r == gpid {
                    break true;
                }
                if Instant::now() > until {
                    // SAFETY: the grandchild this child forked.
                    unsafe { libc::kill(gpid, libc::SIGKILL) };
                    break false;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            let _ = end_tx.send(());
            let _ = t.join();
            if !done {
                return 4;
            }
            if !libc::WIFEXITED(status) { 6 } else { libc::WEXITSTATUS(status) }
        })();
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status), "the child did not exit (status {status})");
    assert_eq!(
        libc::WEXITSTATUS(status),
        0,
        "2: the grandchild's process zone not the session's TZ; 3: its session failed; 4: it hung"
    );
}

/// A fork inside the forking thread's own session (`system()` in a
/// handler): the child is still in that session (its lock held by the
/// thread it has), converts in its zone, nests a session of its own, and
/// writes the environment without waiting for itself.
#[test]
fn a_child_forked_inside_its_threads_session_keeps_it() {
    if !isolated("a_child_forked_inside_its_threads_session_keeps_it", 120) {
        return;
    }
    let _one = one_at_a_time();
    let _dog = watchdog("a fork inside a time zone session", 120);
    // SAFETY: the child ends with `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = {
            // SAFETY: the child has one thread, this one.
            unsafe { libc::setenv(c"TZ".as_ptr(), c"UTC".as_ptr(), 1) };
            let mut iso = OwnedIsolate::new();
            // SAFETY: the child has one thread, this one.
            iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
            let r = crate::clib::with_tz(iso.cx(), b"Europe/Berlin", |cx, _| {
                // SAFETY: the grandchild converts and ends with `_exit`.
                let gpid = unsafe { libc::fork() };
                if gpid == 0 {
                    let code = (|| {
                        if crate::clib::localtime(0).map(|t| t.hour) != Some(1) {
                            return 2;
                        }
                        match crate::clib::with_tz(cx, b"Asia/Tokyo", |_, s| s.localtime(0).map(|t| t.hour)) {
                            Ok(Some(9)) => {}
                            _ => return 3,
                        }
                        match crate::clib::env_writer(cx) {
                            Ok(w) if w.set(b"ROBIGO_FORK_TEST", b"1") => {}
                            _ => return 4,
                        }
                        if robigo_inputs::var_os("TZ").as_deref() != Some(std::ffi::OsStr::new("Europe/Berlin")) {
                            return 5;
                        }
                        0
                    })();
                    // SAFETY: ends the grandchild at once.
                    unsafe { libc::_exit(code) };
                }
                let mut status = 0;
                // SAFETY: waits for the grandchild just forked.
                unsafe { libc::waitpid(gpid, &mut status, 0) };
                if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 6 }
            });
            r.unwrap_or(7)
        };
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status), "the child did not exit (status {status})");
    assert_eq!(
        libc::WEXITSTATUS(status),
        0,
        "2: not in the session's zone; 3: a nested session failed; 4: the write failed; 5: TZ not the session's"
    );
}

/// A forked child shares its parent's session directory (sysutils.c's note
/// on R_tmpnam2): its isolate's end must not remove it (the directory is
/// removed only by the process that made it).
#[test]
fn a_forked_childs_end_leaves_the_parents_temp_dir() {
    if !isolated("a_forked_childs_end_leaves_the_parents_temp_dir", 120) {
        return;
    }
    let _one = one_at_a_time();
    let _dog = watchdog("a forked child's temp dir", 60);
    let mut iso = OwnedIsolate::new();
    let d =
        crate::clib::mkdtemp(b"/tmp/robigo-fork-parent-XXXXXX", robigo_inputs::Why::blocks("a test")).expect("mkdtemp");
    iso.cx().set_temp_dir(Some(d.clone()));
    // SAFETY: the child drops its copy of the isolate and leaves through
    // `exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        drop(iso);
        // SAFETY: ends the child.
        unsafe { libc::exit(0) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "the child failed (status {status})");
    assert!(
        robigo_inputs::metadata(std::ffi::OsStr::from_bytes(&d)).is_ok(),
        "the parent's temporary directory is still there"
    );
    iso.cx().clean_temp_dir();
    assert!(robigo_inputs::metadata(std::ffi::OsStr::from_bytes(&d)).is_err(), "removed by its own process");
}

#[test]
fn a_child_forked_while_the_environment_lock_is_read_writes_it() {
    if !isolated("a_child_forked_while_the_environment_lock_is_read_writes_it", 120) {
        return;
    }
    fork_while_held("ENV shared", crate::clib::env_read_for_test);
}

#[test]
fn a_child_forked_while_the_symbol_arena_is_locked_interns() {
    if !isolated("a_child_forked_while_the_symbol_arena_is_locked_interns", 120) {
        return;
    }
    // SAFETY: the holder thread interns nothing while it holds the lock and
    // drops the guard on its own thread.
    fork_while_held("the arena", || unsafe { robigo_heap::hold_arena_lock_for_test() });
}

/// A fork that fails still runs the `parent` handler, which releases every
/// lock `prepare` took (glibc: `fork` returning EAGAIN runs prepare, then
/// parent). A process limited to no processes (RLIMIT_NPROC 0; a root
/// process drops to `nobody` first, root being exempt) fails a fork and
/// then must still start an isolate, write the environment and intern.
#[test]
fn a_failed_fork_releases_the_locks() {
    if !isolated("a_failed_fork_releases_the_locks", 120) {
        return;
    }
    let _one = one_at_a_time();
    drop(OwnedIsolate::new());
    let _dog = watchdog("a failed fork", 60);
    let fds = step_pipe("a failed fork");
    // SAFETY: the child (one thread) runs the code below and exits without
    // returning into the test harness.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "a failed fork: the outer fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY: plain system calls in a one-thread child; `_exit` ends it.
        unsafe {
            if libc::geteuid() == 0 && (libc::setgid(65534) != 0 || libc::setuid(65534) != 0) {
                libc::_exit(3);
            }
            let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // the handlers must have run around the failed fork: `prepare`
            // took every lock and `parent` released it
            let before = robigo_heap::fork_prepares();
            if libc::setrlimit(libc::RLIMIT_NPROC, &none) != 0 {
                libc::_exit(4);
            }
            match libc::fork() {
                // (the fork was to fail: a grandchild ends at once)
                0 => libc::_exit(5),
                p if p > 0 => libc::_exit(6),
                _ => {}
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                libc::_exit(7);
            }
            if robigo_heap::fork_prepares() != before + 1 {
                libc::_exit(8);
            }
        }
        let s = child_work(fds[1]);
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(s) };
    }
    let status = wait_for_child("a failed fork", pid, fds);
    // 3, 4: the child could not drop its rights or set the limit; 5, 6: the
    // fork it meant to fail succeeded; 7: it failed for another reason; 8:
    // no `prepare` ran around it
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "a failed fork: the child failed (status {status}, exit {})",
        libc::WEXITSTATUS(status)
    );
}

/// std's stdout lock, held by a thread that writes (another isolate's
/// console, libtest's result lines): the child's isolate teardown flushes
/// its console, which takes it (#894's `rt` failure on CI).
#[test]
fn a_child_forked_while_stdout_is_locked_tears_its_isolate_down() {
    if !isolated("a_child_forked_while_stdout_is_locked_tears_its_isolate_down", 120) {
        return;
    }
    // the holder takes no robigo lock while it holds it
    #[allow(clippy::disallowed_methods)]
    fork_while_held("stdout", || std::io::stdout().lock());
}

/// std's stderr lock, held by a thread that writes a warning or a panic's
/// message.
#[test]
fn a_child_forked_while_stderr_is_locked_tears_its_isolate_down() {
    if !isolated("a_child_forked_while_stderr_is_locked_tears_its_isolate_down", 120) {
        return;
    }
    // the holder takes no robigo lock while it holds it
    #[allow(clippy::disallowed_methods)]
    fork_while_held("stderr", || std::io::stderr().lock());
}

/// A process-global lazy initializer caught mid-way by a fork (Sol r4 S9):
/// one thread is inside `once_excluding_fork`'s initializer, paused, when
/// this one forks. The fork waits until the initializer is published (it
/// holds `FORK`), so the child finds the cell initialized instead of
/// "running" with no thread to finish it. A plain `get_or_init` here (the
/// negative control) leaves the child waiting for ever.
#[test]
fn a_fork_during_a_lazy_initializer_waits_for_it() {
    if !isolated("a_fork_during_a_lazy_initializer_waits_for_it", 120) {
        return;
    }
    static CELL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let _one = one_at_a_time();
    let _dog = watchdog("a lazy initializer", 60);
    let (inside_tx, inside_rx) = mpsc::channel();
    let initer = std::thread::spawn(move || {
        robigo_heap::once_excluding_fork(&CELL, || {
            inside_tx.send(()).unwrap();
            // long enough for the fork below to be attempted meanwhile
            std::thread::sleep(Duration::from_millis(300));
            7
        });
    });
    inside_rx.recv().unwrap();
    // SAFETY: the child reads the cell and exits without returning into the
    // test harness.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let v = *robigo_heap::once_excluding_fork(&CELL, || 0);
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(if v == 7 { 0 } else { 1 }) };
    }
    initer.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut status = 0;
    loop {
        // SAFETY: our own child; `status` is writable.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            break;
        }
        assert!(r == 0, "waitpid failed: {}", std::io::Error::last_os_error());
        if Instant::now() > deadline {
            // SAFETY: our own child, killed and reaped.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                reap(pid);
            }
            panic!("the child forked during a lazy initializer never finished");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "the child failed (status {status})");
}
