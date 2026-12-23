//! `ROBIGO_TORTURE_BUDGET=N,G` refuses `ROBIGO_RETRY_TORTURE`'s first `N`
//! builds, then every `G`-th. Its own test binary, so that the variable
//! reaches no other test (as tests/retry_torture_knob.rs does).

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(feature = "retry-torture", not(miri)))]

#[test]
fn the_retries_are_thinned_after_the_budget() {
    // SAFETY: this binary's one test sets it before any isolate is made,
    // and nothing else reads the environment meanwhile.
    unsafe { std::env::set_var("ROBIGO_TORTURE_BUDGET", "10,4") };
    let mut iso = robigo_rtcore::OwnedIsolate::new();
    let cx = iso.cx();
    // Hold-and-arm (ROBIGO_TORTURE_AFTER_START=1): capture the budget at
    // install, then arm after a profile/user changes the environment; arming
    // must keep the captured budget rather than re-reading (or panicking on)
    // the mutated variable.
    cx.set_retry_torture(true);
    cx.set_retry_torture(false);
    // SAFETY: single-test binary, no other threads read the environment.
    unsafe { std::env::set_var("ROBIGO_TORTURE_BUDGET", "not-a-budget") };
    cx.arm_retry_torture();
    let retried: Vec<u32> = (1..=20)
        .filter(|_| {
            let mut tries = 0;
            cx.retry_alloc(|cx| {
                tries += 1;
                cx.alloc_copy(&[1.5]).map(|_| ())
            })
            .unwrap();
            tries == 2
        })
        .collect();
    assert_eq!(retried, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 14, 18]);
}
