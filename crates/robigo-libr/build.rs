// robigo-libr's C half (src/embed.c: the embedding globals and callbacks
// of GNU R's Rinterface.h), compiled against robigo-rtcore's robigo_capi.h
// as robigo-rtapi's api.c is: no unwind tables, as no C frame of the API
// may be unwound through; plus Cargo `cdylib` linker flags so `cargo build
// -p robigo-libr` links `libR.so` / `libR.dylib` directly with the exact
// generated export allowlists and section ordering.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/embed.c");
    println!("cargo:rerun-if-changed=libr-exports.ver");
    println!("cargo:rerun-if-changed=libr-exports.exp");
    println!("cargo:rerun-if-changed=libr-exports.def");
    // robigo_capi.h, robigo-rtcore's include/ (its `links`)
    let rtcore = std::env::var("DEP_ROBIGO_RTCORE_INCLUDE").unwrap_or_else(|e| {
        panic!("robigo-libr: DEP_ROBIGO_RTCORE_INCLUDE: {e} (robigo-rtcore's `links` key and its `cargo:include` line set it)")
    });
    println!("cargo:rerun-if-changed={rtcore}/robigo_capi.h");
    // robigo-rtapi's cold-text linker script and linker capability (`links`)
    let cold_ld = std::env::var("DEP_ROBIGO_RTAPI_COLD_TEXT_LD").unwrap_or_else(|e| {
        panic!("robigo-libr: DEP_ROBIGO_RTAPI_COLD_TEXT_LD: {e} (robigo-rtapi's `links` key sets it)")
    });
    println!("cargo:rerun-if-changed={cold_ld}");
    let has_undef_ver = std::env::var("DEP_ROBIGO_RTAPI_LINKER_UNDEFINED_VERSION").as_deref() == Ok("1");
    // Rebuild when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");

    let mut build = cc::Build::new();
    build.file("src/embed.c").include(&rtcore).flag_if_supported("-std=gnu11");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        build.flag_if_supported("-fno-unwind-tables").flag_if_supported("-fno-asynchronous-unwind-tables");
    }
    build.compile("robigo_libr_c");

    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-libr: cargo sets CARGO_MANIFEST_DIR");
    let ver = std::path::Path::new(&manifest).join("libr-exports.ver");
    let exp = std::path::Path::new(&manifest).join("libr-exports.exp");

    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            // `rustc` passes its own anonymous `--version-script` for a `cdylib`;
            // `lld` merges multiple anonymous version scripts cleanly while GNU
            // `ld.bfd` rejects them. On x86_64 Linux `rustc` already links with
            // its self-contained `rust-lld`; on other Linux arches (e.g. aarch64),
            // opt into `rust-lld` when present in the sysroot.
            if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64") {
                println!("cargo:rerun-if-env-changed=PATH");
                let target = std::env::var("TARGET").unwrap_or_default();
                let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
                let gccld = std::process::Command::new(&rustc)
                    .args(["--print", "sysroot"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .map(|sysroot| {
                        std::path::Path::new(sysroot.trim()).join("lib/rustlib").join(&target).join("bin/gcc-ld")
                    });
                if let Some(ref dir) = gccld
                    && dir.join("ld.lld").is_file()
                {
                    println!("cargo:rustc-cdylib-link-arg=-B{}", dir.display());
                    println!("cargo:rustc-cdylib-link-arg=-fuse-ld=lld");
                } else if std::process::Command::new("ld.lld")
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    println!("cargo:rustc-cdylib-link-arg=-fuse-ld=lld");
                } else {
                    println!(
                        "cargo:warning=robigo-libr: no rust-lld at {} and no ld.lld on PATH: \
                         the cdylib link will fall back to the default linker, which rejects rustc's version scripts",
                        gccld
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "an unavailable sysroot".into())
                    );
                }
            }
            println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libR.so");
            println!("cargo:rustc-cdylib-link-arg=-Wl,--version-script={}", ver.display());
            if has_undef_ver {
                println!("cargo:rustc-cdylib-link-arg=-Wl,--no-undefined-version");
            }
            println!("cargo:rustc-cdylib-link-arg=-Wl,-T,{cold_ld}");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,pack-relative-relocs");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,relro");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,now");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,noexecstack");
            println!("cargo:rustc-cdylib-link-arg=-Wl,--gc-sections");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-O1");
            println!("cargo:rustc-cdylib-link-arg=-Wl,--build-id");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-Bsymbolic-functions");
            println!("cargo:rustc-cdylib-link-arg=-Wl,--no-undefined");
        }
        Ok("macos") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libR.dylib");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-headerpad_max_install_names");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-exported_symbols_list,{}", exp.display());
        }
        Ok("windows") => {
            // Windows R.dll uses `scripts/windows-dist.sh` (`--crate-type staticlib`)
            // to synthesize PE/COFF strong definitions for unimplemented weak stubs
            // before linking with `libr-exports.def`.
        }
        _ => {}
    }
}
