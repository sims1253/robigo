// robigo-rtapi's C half (src/api.c: accessors, variadic functions,
// R_UnwindProtect), and the link flags that export the API from the
// binaries: packages loaded with dlopen resolve GNU R's symbols against the
// executable (docs/g3.md §14.1).
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
fn main() {
    println!("cargo:rustc-check-cfg=cfg(robigo_no_c)");
    let no_c = std::env::var("DEP_ROBIGO_HEAP_NO_C").as_deref() == Ok("1")
        || std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32");
    if no_c {
        println!("cargo:rustc-cfg=robigo_no_c");
    }
    let sha = commit();
    build_id(sha.as_deref());
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    println!("cargo:rerun-if-env-changed=ROBIGO_RELEASE");
    println!("cargo:rerun-if-changed=src/api.c");
    println!("cargo:rerun-if-changed=rtapi-exports.ver");
    println!("cargo:rerun-if-changed=rtapi-exports.exp");
    println!("cargo:rerun-if-changed=rtapi-exports.def");
    println!("cargo:rerun-if-changed=rtapi-cold-text.ld");
    println!("cargo:rerun-if-changed=src/barrier.c");
    // Defn.h and robigo_capi.h, robigo-rtcore's include/ (its `links`)
    let rtcore = std::env::var("DEP_ROBIGO_RTCORE_INCLUDE").unwrap_or_else(|e| {
        panic!(
            "robigo-rtapi: DEP_ROBIGO_RTCORE_INCLUDE: {e} (robigo-rtcore's `links` key and its `cargo:include` line set it)"
        )
    });
    println!("cargo:rerun-if-changed={rtcore}/robigo_capi.h");
    println!("cargo:rerun-if-changed={rtcore}/Defn.h");
    // robigo_layout.h, which robigo-heap's build writes (its `links`)
    let layout = std::env::var("DEP_ROBIGO_HEAP_INCLUDE").unwrap_or_else(|e| {
        panic!(
            "robigo-rtapi: DEP_ROBIGO_HEAP_INCLUDE: {e} (robigo-heap's `links` key and its `cargo:include` line set it)"
        )
    });
    let layout_header = std::path::Path::new(&layout).join("robigo_layout.h");
    println!("cargo:rerun-if-changed={}", layout_header.display());
    // Stage robigo_layout.h in our own OUT_DIR/include for integration tests
    // that compile C against robigo's headers, rather than exporting
    // DEP_ROBIGO_HEAP_INCLUDE via cargo:rustc-env (which bakes an absolute
    // target-dir path into rustc's environment and breaks cross-target caches).
    let test_include =
        std::path::Path::new(&std::env::var("OUT_DIR").expect("robigo-rtapi: cargo sets OUT_DIR")).join("include");
    std::fs::create_dir_all(&test_include).expect("robigo-rtapi: creating OUT_DIR/include");
    let staged_header = test_include.join("robigo_layout.h");
    let header_text = std::fs::read_to_string(&layout_header)
        .unwrap_or_else(|e| panic!("robigo-rtapi: reading {}: {e}", layout_header.display()));
    if std::fs::read_to_string(&staged_header).ok().as_deref() != Some(header_text.as_str()) {
        std::fs::write(&staged_header, header_text).expect("robigo-rtapi: staging robigo_layout.h");
    }
    if !no_c {
        let stubs = libr_stubs();
        cc::Build::new()
            .file("src/api.c")
            .file(&stubs)
            .include(&rtcore)
            .include(&layout)
            .flag_if_supported("-std=gnu11")
            // Unwind tables (only .eh_frame: the code is the same), so that
            // ROBIGO_NATIVE_TRACE's unwinder walks out of an export's caller
            // here into the package code above it (src/native_trace). No C++
            // exception can cross these frames: api.c calls package code only
            // through barrier.c, and everything else it calls is libc or an
            // export's naked stub, which has no tables.
            .flag_if_supported("-fasynchronous-unwind-tables")
            .compile("robigo_rtapi_c");
        // No unwind tables on Unix, as the heap's shim: a C++ exception thrown by
        // the package code barrier.c calls stops at its frame (std::terminate).
        // On Windows x64, SEH `.pdata`/`.xdata` tables are mandatory on every
        // non-leaf frame so `longjmp` (`RtlUnwindEx`) never hits STATUS_BAD_STACK;
        // C++ exceptions are contained by `robigo_seh_cpp_boundary_handler`.
        let mut barrier = cc::Build::new();
        barrier.file("src/barrier.c").flag_if_supported("-std=gnu11");
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            barrier.flag_if_supported("-fno-unwind-tables").flag_if_supported("-fno-asynchronous-unwind-tables");
        }
        barrier.compile("robigo_rtapi_barrier");
    }
    // The API's symbols in the executables' dynamic symbol table, which a
    // package dlopen'ed later resolves them against. On Linux, pair `-rdynamic`
    // with the exact generated allowlist (`rtapi-exports.ver`, `local: *;`) so
    // only GNU R's C API, C data/TLS, and weak stubs are exported (zero Rust
    // internals or un-allowlisted `robigo_*` leaks), and order non-startup
    // subsystems into `.text.cold` (`rtapi-cold-text.ld`).
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtapi: cargo sets CARGO_MANIFEST_DIR");
    let ver = std::path::Path::new(&manifest).join("rtapi-exports.ver");
    let exp = std::path::Path::new(&manifest).join("rtapi-exports.exp");
    let def = std::path::Path::new(&manifest).join("rtapi-exports.def");
    let cold_ld = std::path::Path::new(&manifest).join("rtapi-cold-text.ld");
    let has_undef_ver =
        std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") && linux_linker_supports_undefined_version();
    // Export paths and linker capability for dependent crates' build scripts
    // (`links`, e.g. robigo-cli): DEP_ROBIGO_RTAPI_EXPORTS_{VER,EXP,DEF},
    // DEP_ROBIGO_RTAPI_COLD_TEXT_LD, DEP_ROBIGO_RTAPI_LINKER_UNDEFINED_VERSION
    println!("cargo:exports_ver={}", ver.display());
    println!("cargo:exports_exp={}", exp.display());
    println!("cargo:exports_def={}", def.display());
    println!("cargo:cold_text_ld={}", cold_ld.display());
    println!("cargo:linker_undefined_version={}", if has_undef_ver { "1" } else { "0" });
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            println!("cargo:rustc-link-arg-bins=-rdynamic");
            println!("cargo:rustc-link-arg-bins=-Wl,--version-script={}", ver.display());
            if has_undef_ver {
                println!("cargo:rustc-link-arg-bins=-Wl,--no-undefined-version");
            }
            println!("cargo:rustc-link-arg-bins=-Wl,-T,{}", cold_ld.display());
            println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
            // DT_SONAME libR.so: a package linked with `-lR` (GNU R's
            // LIBR, where R is built as a shared library, as robigo's
            // libR.so is: scripts/libr.sh) finds its DT_NEEDED satisfied by
            // this executable, which glibc matches by soname, so it loads
            // the executable's C API instead of a second runtime
            // (docs/distribution.md, Native packages)
            println!("cargo:rustc-link-arg-bins=-Wl,-soname,libR.so");
            println!("cargo:rustc-link-arg-tests=-rdynamic");
            println!("cargo:rustc-link-arg-tests=-Wl,--version-script={}", ver.display());
            // Focused test binaries (unit tests, boot_db, lazyload) may not
            // reference `EXPORTS`/`libr_stubs`, so allow dead-stripped names
            // in their version script while keeping `local: *;` hygiene.
            // Only emit `--undefined-version` when the active linker supports
            // it (binutils >= 2.39 or lld >= 17); older GNU ld is permissive
            // by default and rejects the flag itself.
            if has_undef_ver {
                println!("cargo:rustc-link-arg-tests=-Wl,--undefined-version");
            }
            println!("cargo:rustc-link-arg-tests=-Wl,-z,pack-relative-relocs");
        }
        Ok("macos") => {
            // `-exported_symbols_list`, unlike `-export_dynamic`, only restricts
            // exports and does not mark listed symbols live under ld64's dead
            // stripping: liveness rests on `install()`'s `black_box` of `EXPORTS`
            // and `libr_stubs()`, `keep_data_exports()`, and `api.c`'s references
            // to `robigo_cg`.
            println!("cargo:rustc-link-arg-bins=-Wl,-exported_symbols_list,{}", exp.display());
            // Apple ld64 has no `--undefined-version` equivalent for dead-stripped
            // symbols in unit/focused test binaries, so test binaries keep
            // `-export_dynamic` while executables (`robigo`, `robigo-rt`) are
            // strictly allowlist-gated via `-exported_symbols_list` (checked in
            // `tests/capi.rs::robigo_rt_dynamic_symbols_match_export_allowlist`).
            println!("cargo:rustc-link-arg-tests=-Wl,-export_dynamic");
        }
        Ok("windows") => {
            // On Windows PE/COFF, native packages link against `R.dll`
            // (built by `robigo-libr` using `libr-exports.def`) and its import
            // library `libR.dll.a`, rather than exporting from `.exe` binaries.
        }
        Ok("wasi") => {
            // WASI has no dlopen / dynamic C package loading; all 9 base
            // packages are linked in-process as pure Rust. Give the LLVM
            // linear shadow stack 8 MiB (matching Linux's default RLIMIT_STACK)
            // so deep R evaluation has full headroom.
            println!("cargo:rustc-link-arg-bins=-zstack-size=8388608");
        }
        _ => println!(
            "cargo:warning=robigo-rtapi: no flag to export the C API from executables on this target; packages will not load"
        ),
    }
}

/// Probe whether the Linux linker `rustc` will invoke accepts
/// `--undefined-version` / `--no-undefined-version` (binutils >= 2.39 or
/// lld >= 17). Older GNU ld (e.g. Ubuntu 22.04's 2.38, RHEL 9's 2.35) is
/// permissive by default and rejects `--undefined-version` outright.
fn linux_linker_supports_undefined_version() -> bool {
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("robigo-rtapi: cargo sets OUT_DIR"));
    let src = out_dir.join("probe_undef_ver.c");
    let bin = out_dir.join("probe_undef_ver");
    if std::fs::write(&src, "int main(void) { return 0; }\n").is_err() {
        return false;
    }
    let compiler = cc::Build::new().get_compiler();
    let probe = |extra: &[String]| -> bool {
        let ok = compiler
            .to_command()
            .args(extra)
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .arg("-Wl,--undefined-version")
            .output()
            .is_ok_and(|o| o.status.success());
        let _ = std::fs::remove_file(&bin);
        ok
    };
    if probe(&[]) {
        let _ = std::fs::remove_file(&src);
        return true;
    }
    // On x86_64 Linux, rustc links by default with its self-contained
    // `rust-lld` even when the host's system `ld` is binutils < 2.39.
    let target = std::env::var("TARGET").unwrap_or_default();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let lld_ok = target == "x86_64-unknown-linux-gnu"
        && std::process::Command::new(&rustc)
            .args(["--print", "sysroot"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|sysroot| {
                let gccld = std::path::Path::new(sysroot.trim()).join("lib/rustlib").join(&target).join("bin/gcc-ld");
                gccld.join("ld.lld").is_file() && probe(&[format!("-B{}", gccld.display()), "-fuse-ld=lld".to_string()])
            });
    let _ = std::fs::remove_file(&src);
    lld_ok
}

/// `libr_stubs.c` in OUT_DIR: a "not implemented yet" stub for every
/// function GNU R 4.6.2's libR offers packages (`libr-4.6.tsv`:
/// a row of kind function that an installed header declares and no other
/// track owns), so that a package using one that robigo has not ported loads
/// and fails at the call, with robigo's message, not at `dyn.load` with an
/// undefined symbol. Each name is a weak alias of its stub
/// (`robigo_libr_stub_NAME`): a real export of that name, Rust or `api.c`,
/// is a strong definition and replaces it at link time. `robigo_libr_stubs`
/// lists them all ({name, stub}), which keeps them linked
/// (`robigo_rtapi::libr_stubs`) and lets the tests tell a stub from a port.
/// Where there are no aliases (Mach-O), the stub is a weak definition of the
/// name itself, and the table names it: the name resolves to the table's
/// entry there whichever definition wins.
/// No header is included: a stub's type is never the declared one, and no
/// caller in robigo sees it.
fn libr_stubs() -> std::path::PathBuf {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtapi: cargo sets CARGO_MANIFEST_DIR");
    let table = std::path::Path::new(&manifest).join("libr-4.6.tsv");
    println!("cargo:rerun-if-changed={}", table.display());
    let text = std::fs::read_to_string(&table)
        .unwrap_or_else(|e| panic!("robigo-rtapi: {}: {e} (scripts/capi-census.py libr writes it)", table.display()));
    let mut lines = text.lines().filter(|l| !l.starts_with('#'));
    let head: Vec<&str> = lines.next().expect("robigo-rtapi: libr-4.6.tsv has no column header").split('\t').collect();
    let col = |name: &str| {
        head.iter()
            .position(|h| *h == name)
            .unwrap_or_else(|| panic!("robigo-rtapi: libr-4.6.tsv has no column {name}"))
    };
    let (sym, kind, header, owner) = (col("symbol"), col("kind"), col("header"), col("owner"));
    let mut names = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split('\t').collect();
        assert!(f.len() == head.len(), "robigo-rtapi: libr-4.6.tsv: {line:?} has {} columns", f.len());
        if f[kind] == "function" && !f[header].is_empty() && f[owner].is_empty() {
            let n = f[sym];
            assert!(
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "robigo-rtapi: libr-4.6.tsv: {n:?} is not a C name"
            );
            names.push(n);
        }
    }
    let mut c = String::from(
        "/* Written by robigo-rtapi's build.rs from libr-4.6.tsv: do not edit. */\n\
         #include <stddef.h>\n\
         __attribute__((noreturn)) void robigo_libr_stub_called(const char *name);\n\
         struct robigo_libr_stub { const char *name; void (*stub)(void); };\n",
    );
    for n in &names {
        c.push_str(&format!(
            "#ifdef __ELF__\n\
             void robigo_libr_stub_{n}(void) {{ robigo_libr_stub_called(\"{n}\"); }}\n\
             void {n}(void) __attribute__((weak, alias(\"robigo_libr_stub_{n}\")));\n\
             #define ROBIGO_STUB_{n} robigo_libr_stub_{n}\n\
             #else\n\
             __attribute__((weak)) void {n}(void) {{ robigo_libr_stub_called(\"{n}\"); }}\n\
             #define ROBIGO_STUB_{n} {n}\n\
             #endif\n"
        ));
    }
    c.push_str("const struct robigo_libr_stub robigo_libr_stubs[] = {\n");
    for n in &names {
        c.push_str(&format!("    {{\"{n}\", ROBIGO_STUB_{n}}},\n"));
    }
    c.push_str(&format!("}};\nconst size_t robigo_libr_stubs_len = {};\n", names.len()));
    let out =
        std::path::Path::new(&std::env::var("OUT_DIR").expect("robigo-rtapi: cargo sets OUT_DIR")).join("libr_stubs.c");
    std::fs::write(&out, c).unwrap_or_else(|e| panic!("robigo-rtapi: {}: {e}", out.display()));
    out
}

fn build_id(sha: Option<&str>) {
    let release = std::env::var("ROBIGO_RELEASE").unwrap_or_else(|_| match sha {
        Some(s) if s.len() >= 7 => format!("dev-{}", &s[..7]),
        _ => "dev".to_string(),
    });
    println!("cargo:rustc-env=ROBIGO_BUILD_ID={release}");
}

/// `ROBIGO_RT_COMMIT`: the commit checked out when the binary was built,
/// which the binary carries as a marker string (src/main.rs) so that the
/// trees built by it can say what built them (scripts/rt-builder.sh); an
/// edit not committed shows only in the binary's sha256. Read from the
/// checkout's git files ($GIT_DIR, else .git or the worktree it names), not
/// by running git: git refuses a checkout another user owns ("dubious
/// ownership"), as CI's container jobs are, and the marker must not depend
/// on the caller's git configuration. Symbolic refs are followed, five
/// levels as git does. "unknown" outside a git checkout. Rerun when HEAD,
/// a ref it leads to, packed-refs or GIT_DIR changes.
fn commit() -> Option<String> {
    use std::path::{Path, PathBuf};
    let watch = |path: &Path| println!("cargo:rerun-if-changed={}", path.display());
    let read = |p: &Path| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let is_sha = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtapi: cargo sets CARGO_MANIFEST_DIR");
    let root = Path::new(&manifest).join("../..");
    println!("cargo:rerun-if-env-changed=GIT_DIR");
    let dot = root.join(".git");
    let gitdir: Option<PathBuf> = match std::env::var_os("GIT_DIR") {
        Some(g) => Some(root.join(g)),
        None if dot.is_dir() => Some(dot.clone()),
        None => {
            if dot.is_file() {
                watch(&dot);
            }
            read(&dot).and_then(|s| s.strip_prefix("gitdir:").map(|g| root.join(g.trim())))
        }
    };
    let sha = gitdir.and_then(|gd| {
        let cd = gd.join("commondir");
        if cd.is_file() {
            watch(&cd);
        }
        let common = read(&cd).map(|c| gd.join(c)).unwrap_or_else(|| gd.clone());
        let lookup = |name: &str| -> Option<String> {
            for d in [&gd, &common] {
                let loose = d.join(name);
                if let Some(s) = read(&loose) {
                    watch(&loose);
                    return Some(s);
                }
            }
            let packed = common.join("packed-refs");
            watch(&packed);
            if let Some(dir) = common.join(name).ancestors().skip(1).find(|d| d.is_dir()) {
                watch(dir);
            }
            read(&packed)?.lines().find_map(|l| {
                let (s, n) = l.split_once(' ')?;
                (n == name && is_sha(s)).then(|| s.to_string())
            })
        };
        watch(&gd.join("HEAD"));
        let mut v = read(&gd.join("HEAD"))?;
        for _ in 0..5 {
            match v.strip_prefix("ref:").map(str::trim) {
                Some(name) => v = lookup(name)?,
                None => return Some(v).filter(|h| is_sha(h)),
            }
        }
        None
    });
    println!("cargo:rustc-env=ROBIGO_RT_COMMIT={}", sha.as_deref().unwrap_or("unknown"));
    sha
}
