//! GNU R's C stack words (`R_CStackStart`, `R_CStackLimit`, `R_CStackDir`)
//! are process data that packages read and write (rJava lowers the limit
//! after the JVM's guard pages). They belong to a thread's home isolate
//! that found them free (tests/cstack_home.rs); its check sees what native
//! code writes to them, as of the native code's return or its next call
//! into the isolate. Any other isolate checks against bounds of its own,
//! which no C code sees: a write to the words there changes only the
//! holder's limit.
//! Its own test binary, so that no other test's isolate holds the words.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

use robigo_rtcore::{Char, Cx, OwnedIsolate, RResult};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;

// The symbols C code declares (Rinterface.h): this also checks that each
// name is its word of the one block the isolate's check reads.
#[allow(unsafe_code, non_upper_case_globals)]
// SAFETY: robigo-rtcore defines both as uintptr_t-sized, aligned words that
// live for the process and are only ever accessed atomically.
unsafe extern "C" {
    safe static R_CStackStart: AtomicUsize;
    safe static R_CStackLimit: AtomicUsize;
}

/// Recurse with a 2 KiB frame per level, checking the C stack at each.
fn deep(cx: &mut Cx, depth: usize) -> RResult<usize> {
    let pad = [0u8; 2048];
    std::hint::black_box(&pad);
    cx.check_c_stack()?;
    deep(cx, depth + 1).map(|d| d.max(depth) + std::hint::black_box(pad[0]) as usize)
}

/// The error's message.
fn message(cx: &mut Cx, e: &robigo_rtcore::RError) -> String {
    let m = cx.exit_objects(e).0;
    let v = m.as_vector::<Char<'_>>().expect("a message");
    String::from_utf8(v.get(0).bytes().to_vec()).unwrap()
}

#[test]
#[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
fn only_the_holder_of_the_process_c_stack_words_reads_them() {
    let mut a = OwnedIsolate::new();
    let Some(a_limit) = a.cx().c_stack_info().limit else {
        eprintln!("skipped: no C stack limit on the test thread");
        return;
    };
    // the first isolate, this thread's home, holds the process words:
    // they are its bounds
    assert_eq!(R_CStackLimit.load(Relaxed), a_limit);
    let a_start = R_CStackStart.load(Relaxed);

    // a second isolate, on a thread with a 16 MiB stack, while the first
    // lives: its check uses its own bounds
    const STACK: usize = 16 << 20;
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let mut b = OwnedIsolate::new();
            let cx = b.cx();
            let b_limit = cx.c_stack_info().limit.expect("a bounded thread stack");
            assert!(
                b_limit > STACK * 9 / 10 && b_limit < STACK,
                "the second isolate's limit {b_limit} is not 95% of its thread's {STACK}-byte stack"
            );
            assert_eq!(R_CStackLimit.load(Relaxed), a_limit, "the second isolate wrote the process words");
            assert_eq!(R_CStackStart.load(Relaxed), a_start);

            // recursing to its limit gives GNU R's error from its own bounds
            let e = deep(cx, 0).unwrap_err();
            let msg = message(cx, &e);
            let usage: usize = msg
                .strip_prefix("C stack usage  ")
                .and_then(|m| m.strip_suffix(" is too close to the limit"))
                .unwrap_or_else(|| panic!("not GNU R's C stack error: {msg}"))
                .parse()
                .unwrap();
            assert!(usage > b_limit && usage < STACK, "usage {usage} is not past its own limit {b_limit}");
            cx.resolve_exit(e, None);

            // C writing R_CStackLimit in this isolate writes the process
            // words, which only the holder reads: this isolate's limit stays
            let before = cx.c_stack_info().limit;
            cx.call_out(|_| R_CStackLimit.store(a_limit / 2, Relaxed));
            let after = cx.c_stack_info().limit;
            cx.call_out(|_| R_CStackLimit.store(a_limit, Relaxed));
            assert_eq!(after, before, "the second isolate read the process words");
        })
        .unwrap()
        .join()
        .unwrap();

    // ... and the holder's check reads them: after the native code returns
    let cx = a.cx();
    cx.call_out(|_| R_CStackLimit.store(a_limit / 2, Relaxed));
    assert_eq!(cx.c_stack_info().limit, Some(a_limit / 2), "a native call's return did not read the words");
    cx.call_out(|_| R_CStackLimit.store(a_limit, Relaxed));
    assert_eq!(cx.c_stack_info().limit, Some(a_limit));
    // ... and when it calls back into the isolate
    let inside = cx.call_out(|re| {
        R_CStackLimit.store(a_limit / 3, Relaxed);
        let inside = re.enter(|cx| cx.c_stack_info().limit);
        R_CStackLimit.store(a_limit, Relaxed);
        inside
    });
    assert_eq!(inside, Some(a_limit / 3), "a call back into the isolate did not read the words");
    assert_eq!(cx.c_stack_info().limit, Some(a_limit));

    // the overflow error's raise of the limit (R_SignalCStackOverflow) is
    // in the word too, for native code that reads it, and its end restores
    // both
    let e = deep(cx, 0).unwrap_err();
    let raised = cx.c_stack_info().limit.unwrap();
    assert!(raised > a_limit, "no raise while the error is signalled");
    assert_eq!(cx.call_out(|_| R_CStackLimit.load(Relaxed)), raised, "the raise is not in the word");
    cx.resolve_exit(e, None);

    // the holder's end releases them, with GNU R's initial values
    // (Defn.h:1616-1621), and the next home made holds them
    drop(a);
    assert_eq!(R_CStackLimit.load(Relaxed), usize::MAX, "the words outlived their holder");
    assert_eq!(R_CStackStart.load(Relaxed), usize::MAX);
    let mut c = OwnedIsolate::new();
    let c_limit = c.cx().c_stack_info().limit;
    assert_eq!(Some(R_CStackLimit.load(Relaxed)), c_limit, "the next isolate does not hold the process words");
}
