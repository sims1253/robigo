// libdeflate's zlib decompressor (vendor/libdeflate in this crate, MIT, so
// that the package carries it: docs/distribution.md): what GNU R's
// R_decompress1 calls for the lazy-load databases' records
// (serialize::inflate). Built with upstream's release flags (CMakeLists.txt:
// `-O2 -DNDEBUG`), fixed here rather than taken from cargo's profile, so the
// decoder's instructions are the same in every profile the perf rows build.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
fn main() {
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    // (the package's directory now, from cargo's environment, not
    // `env!` when this script was compiled: cargo reuses a compiled build
    // script across the checkouts that share a target directory, so a
    // compile-time path would build another checkout's sources)
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rt: cargo sets CARGO_MANIFEST_DIR");
    let dir = std::path::Path::new(&manifest).join("vendor/libdeflate");
    println!("cargo:rerun-if-changed={}", dir.display());
    // Expose LIBDEFLATE_VERSION_STRING for extSoftVersion()[["libdeflate"]].
    let header = std::fs::read_to_string(dir.join("libdeflate.h")).expect("robigo-rt: read libdeflate.h");
    let libdeflate_ver = header
        .lines()
        .find_map(|l| {
            let rest = l.strip_prefix("#define LIBDEFLATE_VERSION_STRING")?.trim();
            rest.strip_prefix('"')?.strip_suffix('"')
        })
        .expect("robigo-rt: LIBDEFLATE_VERSION_STRING in libdeflate.h");
    println!("cargo:rustc-env=ROBIGO_LIBDEFLATE_VERSION={libdeflate_ver}");
    let lib = dir.join("lib");
    cc::Build::new()
        .file(lib.join("deflate_decompress.c"))
        .file(lib.join("zlib_decompress.c"))
        .file(lib.join("adler32.c"))
        .file(lib.join("utils.c"))
        // (each compiles to nothing on the other architectures)
        .file(lib.join("x86/cpu_features.c"))
        .file(lib.join("arm/cpu_features.c"))
        .include(&dir)
        .opt_level(2)
        .define("NDEBUG", None)
        .flag_if_supported("-std=gnu99")
        // (upstream's sources, unmodified: their warnings are upstream's)
        .warnings(false)
        .compile("robigo_libdeflate");
}
