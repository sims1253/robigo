// The C side of the contexts: RCNTXT's layout as robigo's Defn.h declares
// it (src/context.c), which the runtime checks its own declaration against.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
fn main() {
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    println!("cargo:rerun-if-changed=src/context.c");
    println!("cargo:rerun-if-changed=include/Defn.h");
    println!("cargo:rerun-if-changed=src/test_routines.c");
    println!("cargo:rerun-if-changed=src/capi.c");
    println!("cargo:rerun-if-changed=include/robigo_capi.h");
    // robigo_layout.h, which robigo-heap's build writes (its `links`):
    // Defn.h reads it
    let layout = std::env::var("DEP_ROBIGO_HEAP_INCLUDE").unwrap_or_else(|e| {
        panic!("robigo-rtcore: DEP_ROBIGO_HEAP_INCLUDE: {e} (robigo-heap's `links` key and its `cargo:include` line set it)")
    });
    println!("cargo:rerun-if-changed={layout}/robigo_layout.h");
    // include/, for the build scripts of the crates that depend on this one
    // (`links`): DEP_ROBIGO_RTCORE_INCLUDE, so that robigo-rtapi's C finds
    // Defn.h and robigo_capi.h through cargo rather than a sibling's path
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtcore: cargo sets CARGO_MANIFEST_DIR");
    println!("cargo:include={}", std::path::Path::new(&manifest).join("include").display());
    // Whether the target runs C is robigo-heap's build.rs's decision (one
    // predicate for every crate), read here through `links`; the Rust side
    // reads the same answer as the `robigo_no_c` cfg set below. Without C
    // the context records' C view and the C API's helpers have nothing to
    // be for: the Rust stand-ins Miri uses take their place.
    println!("cargo::rustc-check-cfg=cfg(robigo_no_c)");
    let no_c = match std::env::var("DEP_ROBIGO_HEAP_NO_C").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        other => panic!("robigo-rtcore: DEP_ROBIGO_HEAP_NO_C is {other:?}: robigo-heap's build.rs sets it to 0 or 1"),
    };
    if no_c {
        println!("cargo::rustc-cfg=robigo_no_c");
        return;
    }
    cc::Build::new()
        .file("src/context.c")
        .file("src/capi.c")
        .include("include")
        .include(&layout)
        .flag_if_supported("-std=gnu11")
        .compile("robigo_rtcore_context");
    // C stand-ins for the tests (package routines, cends, cleanups): compiled
    // only when the `test-support` feature is active (enabled in
    // [dev-dependencies]), so release binaries and `libR` never include them.
    if std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some() {
        cc::Build::new()
            .file("src/test_routines.c")
            .include("include")
            .include(&layout)
            .flag_if_supported("-std=gnu11")
            .compile("robigo_rtcore_test_routines");
    }
}
