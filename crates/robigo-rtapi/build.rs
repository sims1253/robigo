// robigo-rtapi's C half (src/api.c: accessors, variadic functions,
// R_UnwindProtect), and the link flags that export the API from the
// binaries: packages loaded with dlopen resolve GNU R's symbols against the
// executable (docs/g3.md §14.1).
fn main() {
    let sha = commit();
    build_id(sha.as_deref());
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    println!("cargo:rerun-if-env-changed=ROBIGO_RELEASE");
    println!("cargo:rerun-if-changed=src/api.c");
    println!("cargo:rerun-if-changed=rtapi-exports.ver");
    println!("cargo:rerun-if-changed=rtapi-cold-text.ld");
    println!("cargo:rerun-if-changed=../robigo-rtcore/include/robigo_capi.h");
    println!("cargo:rerun-if-changed=../robigo-rtcore/include/Defn.h");
    println!("cargo:rerun-if-changed=src/barrier.c");
    // robigo_layout.h, which robigo-heap's build writes (its `links`)
    let layout = std::env::var("DEP_ROBIGO_HEAP_INCLUDE").unwrap_or_else(|e| {
        panic!(
            "robigo-rtapi: DEP_ROBIGO_HEAP_INCLUDE: {e} (robigo-heap's `links` key and its `cargo:include` line set it)"
        )
    });
    println!("cargo:rerun-if-changed={layout}/robigo_layout.h");
    // for the tests that compile C against robigo's headers
    println!("cargo:rustc-env=ROBIGO_LAYOUT_INCLUDE={layout}");
    cc::Build::new()
        .file("src/api.c")
        .include("../robigo-rtcore/include")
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
    // No unwind tables, as the heap's shim: a C++ exception thrown by the
    // package code barrier.c calls stops at its frame (std::terminate).
    cc::Build::new()
        .file("src/barrier.c")
        .flag_if_supported("-std=gnu11")
        .flag_if_supported("-fno-unwind-tables")
        .flag_if_supported("-fno-asynchronous-unwind-tables")
        .compile("robigo_rtapi_barrier");
    // The API's symbols in the executables' dynamic symbol table, which a
    // package dlopen'ed later resolves them against. On Linux, pair `-rdynamic`
    // with an anonymous version script hiding Rust-mangled internal symbols
    // (`_ZN*`, `_R*`, ...) so large Rust dependencies like Cranelift do not
    // bloat `.dynsym`/`.dynstr`/startup RSS while every unmangled C API export
    // stays visible to dlopen'd packages, and order non-startup subsystems into
    // `.text.cold` (`rtapi-cold-text.ld`).
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtapi: cargo sets CARGO_MANIFEST_DIR");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            let ver = std::path::Path::new(&manifest).join("rtapi-exports.ver");
            let cold_ld = std::path::Path::new(&manifest).join("rtapi-cold-text.ld");
            println!("cargo:rustc-link-arg-bins=-rdynamic");
            println!("cargo:rustc-link-arg-bins=-Wl,--version-script={}", ver.display());
            println!("cargo:rustc-link-arg-bins=-Wl,-T,{}", cold_ld.display());
            println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
            println!("cargo:rustc-link-arg-tests=-rdynamic");
            println!("cargo:rustc-link-arg-tests=-Wl,--version-script={}", ver.display());
            println!("cargo:rustc-link-arg-tests=-Wl,-z,pack-relative-relocs");
        }
        Ok("macos") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-export_dynamic");
            println!("cargo:rustc-link-arg-tests=-Wl,-export_dynamic");
        }
        _ => println!(
            "cargo:warning=robigo-rtapi: no flag to export the C API from executables on this target; packages will not load"
        ),
    }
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
