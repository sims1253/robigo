//! `ROBIGO_GC_FREEZE_CHECK` does not run under `ROBIGO_GC_MOVE`: a heap
//! made with both stops the process, and turning the freeze on (with the
//! environment's check) under a mover is refused with the freeze left
//! off. (A test of its own, in a binary of its own: it sets the process's
//! environment.)

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn the_freeze_check_from_the_environment_is_refused_under_a_mover() {
    // SAFETY: this test binary runs this one test, on one thread, and sets
    // the environment before any other code reads it.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ROBIGO_GC_FREEZE_CHECK", "1");
        std::env::set_var("ROBIGO_GC_FREEZE", "0");
        std::env::remove_var("ROBIGO_GC_MOVE");
    }
    let mut c = robigo_heap::Core::new();
    // SAFETY: nothing has been handed to C.
    #[allow(unsafe_code)]
    unsafe {
        c.set_gc_move_young(4)
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.set_freeze_enabled(true)));
    assert!(r.is_err(), "the freeze's check under a mover");
    assert!(!c.freeze_enabled() && c.gc_move(), "the freeze stays off, the mover on");
    // SAFETY: as above.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ROBIGO_GC_FREEZE", "1");
        std::env::set_var("ROBIGO_GC_MOVE", "young:16");
    }
    let r = std::panic::catch_unwind(robigo_heap::Core::new);
    assert!(r.is_err(), "a heap made with both");
}
