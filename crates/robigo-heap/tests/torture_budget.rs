//! `ROBIGO_TORTURE_BUDGET=N,G` thins the environment's gctorture after `N`
//! forced collections, and never one the program sets. (A binary of its own:
//! it sets the process's environment.)

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_heap::{Core, TortureBudget};

/// How many of `n` allocations make a collection due.
fn due(c: &mut Core, n: usize) -> usize {
    (0..n)
        .filter(|_| {
            c.alloc_vector(robigo_heap::types::INTSXP, 1).unwrap();
            let due = c.gc_due();
            if due {
                // SAFETY: nothing this test allocated is used again.
                #[allow(unsafe_code)]
                unsafe {
                    c.collect(&mut Vec::<robigo_heap::Sexp>::new())
                };
            }
            due
        })
        .count()
}

#[test]
fn the_environment_s_torture_is_thinned_and_the_program_s_is_not() {
    let mut b = TortureBudget::new(3, 5);
    let fired: Vec<_> = (1..=15).filter(|_| b.fires()).collect();
    assert_eq!(fired, [1, 2, 3, 8, 13]);
    // SAFETY: this test binary runs this one test, on one thread, and sets
    // the environment before any other code reads it.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ROBIGO_GCTORTURE", "1");
        std::env::set_var("ROBIGO_TORTURE_BUDGET", "100,10");
        std::env::remove_var("R_GCTORTURE");
    }
    let mut c = Core::new();
    assert_eq!(due(&mut c, 300), 100 + 20);
    assert!(c.torture(), "thinned, not off");
    // (a large slot frame is refused only where the next collection is not
    // thinned: the 302nd event is, the 310th is not)
    let nil = c.nil();
    let mut frame_after = |allocs| {
        due(&mut c, allocs);
        // SAFETY: `nil` is the core's own.
        #[allow(unsafe_code)]
        unsafe {
            c.alloc_slot_frame(32_768, nil).is_ok()
        }
    };
    assert!(frame_after(1), "refused at a thinned event");
    assert!(!frame_after(7), "made at an event that collects");
    c.set_torture(true);
    assert_eq!(due(&mut c, 300), 300);
}
