//! The process's C stack words (`R_CStackStart`, `R_CStackLimit`) belong to
//! a thread's home isolate: the first isolate made on a thread becomes its
//! home (the C API's thread-local names it between native calls), and a
//! home takes the words over if no isolate holds them. The holder keeps
//! them until it ends; then they have GNU R's initial values
//! (`(uintptr_t) -1`) until the next home is made, and no living isolate is
//! promoted. Its own test binary, and one test, so that no other isolate
//! holds the words.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

use robigo_rtcore::{Cx, OwnedIsolate};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};

#[allow(unsafe_code, non_upper_case_globals)]
// SAFETY: robigo-rtcore defines both as uintptr_t-sized, aligned words that
// live for the process and are only ever accessed atomically.
unsafe extern "C" {
    safe static R_CStackStart: AtomicUsize;
    safe static R_CStackLimit: AtomicUsize;
}

/// GNU R's initial value of both words (Defn.h:1616-1621).
const NONE: usize = usize::MAX;

/// Whether the isolate reads the process's words: C writing
/// `R_CStackLimit` inside a native call of it changes its limit. The word
/// is put back after.
fn reads_words(cx: &mut Cx) -> bool {
    let before = cx.c_stack_info().limit;
    let word = R_CStackLimit.load(Relaxed);
    let probe = before.unwrap_or(1 << 30) - 4096;
    cx.call_out(|_| R_CStackLimit.store(probe, Relaxed));
    let seen = cx.c_stack_info().limit == Some(probe);
    cx.call_out(|_| R_CStackLimit.store(word, Relaxed));
    seen
}

/// The isolate's stack start, as its check measures from: the address of a
/// local plus the usage measured at it (`R_CStackDir` is 1).
fn start_of(cx: &mut Cx) -> usize {
    let here = 0u8;
    let usage = cx.c_stack_info().usage;
    (std::hint::black_box(&here) as *const u8 as usize).wrapping_add(usage as usize)
}

type Job = Box<dyn FnOnce(&mut Vec<OwnedIsolate>) + Send>;

/// A thread with a stack of its own size, running jobs on the isolates it
/// made, in the order sent.
struct Worker {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn new(stack: usize) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                let mut isos = Vec::new();
                for job in rx {
                    job(&mut isos);
                }
                // the thread's isolates end in the order they were made
                while !isos.is_empty() {
                    drop(isos.remove(0));
                }
            })
            .unwrap();
        Worker { jobs: Some(tx), thread: Some(thread) }
    }

    fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Vec<OwnedIsolate>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::channel();
        self.jobs.as_ref().unwrap().send(Box::new(move |isos| tx.send(f(isos)).unwrap())).unwrap();
        rx.recv().unwrap()
    }

    /// Make an isolate; its limit.
    fn make(&self) -> Option<usize> {
        self.run(|isos| {
            let mut iso = OwnedIsolate::new();
            let limit = iso.cx().c_stack_info().limit;
            isos.push(iso);
            limit
        })
    }

    /// Whether isolate `k` of this thread reads the process's words.
    fn reads(&self, k: usize) -> bool {
        self.run(move |isos| reads_words(isos[k].cx()))
    }

    /// End isolate `k` of this thread.
    fn end(&self, k: usize) {
        self.run(move |isos| drop(isos.remove(k)))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.jobs.take());
        self.thread.take().unwrap().join().unwrap();
    }
}

const MIB: usize = 1 << 20;

fn words() -> (usize, usize) {
    (R_CStackStart.load(Relaxed), R_CStackLimit.load(Relaxed))
}

#[test]
#[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
fn the_c_stack_words_belong_to_a_home_isolate() {
    // the bounds this test checks need a bounded stack (none under Miri)
    if Worker::new(16 * MIB).make().is_none() {
        eprintln!("skipped: no C stack limit on a test thread");
        return;
    }
    assert_eq!(words(), (NONE, NONE), "the words keep a dead isolate's bounds");

    // 1. N threads make their homes at once: exactly one holds the words,
    // and they carry that thread's bounds. The stacks' sizes differ, so
    // each thread's limit is its own.
    {
        const N: usize = 8;
        let ready = Arc::new(Barrier::new(N + 1));
        let done = Arc::new(Barrier::new(N + 1));
        let probe = Arc::new(Mutex::new(()));
        let (tx, rx) = mpsc::channel();
        let threads: Vec<_> = (0..N)
            .map(|t| {
                let (ready, done, probe, tx) = (ready.clone(), done.clone(), probe.clone(), tx.clone());
                std::thread::Builder::new()
                    .stack_size((16 + t) * MIB)
                    .spawn(move || {
                        ready.wait();
                        let mut iso = OwnedIsolate::new();
                        let cx = iso.cx();
                        let limit = cx.c_stack_info().limit.unwrap();
                        let start = start_of(cx);
                        let reads = {
                            let _one_at_a_time = probe.lock().unwrap();
                            reads_words(cx)
                        };
                        tx.send((limit, start, reads)).unwrap();
                        done.wait();
                    })
                    .unwrap()
            })
            .collect();
        ready.wait();
        let seen: Vec<(usize, usize, bool)> = (0..N).map(|_| rx.recv().unwrap()).collect();
        let (start, limit) = words();
        let holders: Vec<_> = seen.iter().filter(|s| s.2).collect();
        assert_eq!(holders.len(), 1, "not exactly one holder of {N} homes made at once: {seen:?}");
        let (h_limit, h_start, _) = *holders[0];
        assert_eq!(limit, h_limit, "R_CStackLimit is not the holder's");
        assert!(start.abs_diff(h_start) < 64 * 1024, "R_CStackStart {start:#x} is not the holder's stack {h_start:#x}");
        done.wait();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(words(), (NONE, NONE), "the holder's end did not reset the words");
    }

    // 2. No promotion: T1's home holds; T2's home is made and does not;
    // T1's home ends, and the words have their initial values, T2's home
    // still not holding them; a second isolate of T2 (not a home) does not
    // take them; a new home on T3 does.
    {
        let (t1, t2, t3) = (Worker::new(16 * MIB), Worker::new(20 * MIB), Worker::new(24 * MIB));
        let l1 = t1.make().unwrap();
        assert_eq!(words().1, l1, "T1's home does not hold the free words");
        assert!(t1.reads(0));
        let l2 = t2.make().unwrap();
        assert_ne!(l1, l2);
        assert_eq!(words().1, l1, "T2's home took the words from T1's");
        assert!(!t2.reads(0), "T2's home reads the words T1's holds");
        t1.end(0);
        assert_eq!(words(), (NONE, NONE), "the words outlived their holder");
        assert!(!t2.reads(0), "T2's home was promoted when T1's ended");
        assert_eq!(words(), (NONE, NONE));
        t2.make().unwrap();
        assert_eq!(words(), (NONE, NONE), "a second isolate of T2 took the words");
        assert!(!t2.reads(1));
        let l3 = t3.make().unwrap();
        assert_eq!(words().1, l3, "a new home on T3 does not hold the free words");
        assert!(t3.reads(0));
        drop((t1, t2, t3));
        assert_eq!(words(), (NONE, NONE));
    }

    // 3. A thread's home ends while a later isolate of the thread lives:
    // the thread has no home, the words are released, and the survivor is
    // promoted to neither; the next isolate made on the thread is its home
    // and holds them.
    {
        let t = Worker::new(16 * MIB);
        let l = t.make().unwrap();
        assert_eq!(words().1, l);
        t.make().unwrap();
        assert!(!t.reads(1), "a second isolate of a thread reads its home's words");
        t.end(0);
        assert_eq!(words(), (NONE, NONE), "the home's end did not release the words");
        assert!(!t.reads(0), "the surviving isolate was promoted to holder");
        assert_eq!(words(), (NONE, NONE));
        t.make().unwrap();
        assert_eq!(words().1, l, "the thread's next isolate is not its home holding the words");
        assert!(t.reads(1));
        drop(t);
        assert_eq!(words(), (NONE, NONE));
    }
}
