// robigo-libr's C half (src/embed.c: the embedding globals and callbacks
// of GNU R's Rinterface.h), compiled against robigo-rtcore's robigo_capi.h
// as robigo-rtapi's api.c is: no unwind tables, as no C frame of the API
// may be unwound through.
fn main() {
    println!("cargo:rerun-if-changed=src/embed.c");
    println!("cargo:rerun-if-changed=../robigo-rtcore/include/robigo_capi.h");
    // Rebuild when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    cc::Build::new()
        .file("src/embed.c")
        .include("../robigo-rtcore/include")
        .flag_if_supported("-std=gnu11")
        .flag_if_supported("-fno-unwind-tables")
        .flag_if_supported("-fno-asynchronous-unwind-tables")
        .compile("robigo_libr_c");
}
