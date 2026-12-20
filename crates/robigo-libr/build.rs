// robigo-libr's C half (src/embed.c: the embedding globals and callbacks
// of GNU R's Rinterface.h), compiled against robigo-rtcore's robigo_capi.h
// as robigo-rtapi's api.c is: no unwind tables, as no C frame of the API
// may be unwound through.
fn main() {
    println!("cargo:rerun-if-changed=src/embed.c");
    println!("cargo:rerun-if-changed=libr-exports.ver");
    println!("cargo:rerun-if-changed=libr-exports.exp");
    println!("cargo:rerun-if-changed=libr-exports.def");
    // robigo_capi.h, robigo-rtcore's include/ (its `links`)
    let rtcore = std::env::var("DEP_ROBIGO_RTCORE_INCLUDE").unwrap_or_else(|e| {
        panic!("robigo-libr: DEP_ROBIGO_RTCORE_INCLUDE: {e} (robigo-rtcore's `links` key and its `cargo:include` line set it)")
    });
    println!("cargo:rerun-if-changed={rtcore}/robigo_capi.h");
    // Rebuild when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    let mut build = cc::Build::new();
    build.file("src/embed.c").include(&rtcore).flag_if_supported("-std=gnu11");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        build.flag_if_supported("-fno-unwind-tables").flag_if_supported("-fno-asynchronous-unwind-tables");
    }
    build.compile("robigo_libr_c");
}
