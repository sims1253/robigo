#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#[test]
fn the_environment_alone_holds_nothing() {
    // SAFETY: this test binary runs this one test, on one thread, and sets
    // the environment before any other code reads it.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("ROBIGO_TORTURE_AFTER_START", "1");
        std::env::set_var("ROBIGO_GCTORTURE", "1");
        std::env::remove_var("R_GCTORTURE");
    }
    let c = robigo_heap::Core::new();
    assert!(!c.torture_held(), "the core held its torture on the environment's word");
    assert!(c.torture(), "gctorture is on from the start");
}
