// robigo-rtapi's C half (src/api.c: accessors, variadic functions,
// R_UnwindProtect), and the link flag that exports the API from the
// binaries: packages loaded with dlopen resolve GNU R's symbols against the
// executable (docs/g3.md §14.1).
fn main() {
    commit();
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    println!("cargo:rerun-if-changed=src/api.c");
    println!("cargo:rerun-if-changed=../robigo-rtcore/include/robigo_capi.h");
    println!("cargo:rerun-if-changed=../robigo-rtcore/include/Defn.h");
    // No unwind tables, as the heap's shim: nothing may unwind through C
    // frames of the API.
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
        .flag_if_supported("-fno-unwind-tables")
        .flag_if_supported("-fno-asynchronous-unwind-tables")
        .compile("robigo_rtapi_c");
    // The API's symbols in the executables' dynamic symbol table, which a
    // package dlopen'ed later resolves them against. On Linux, pair `-rdynamic`
    // with an anonymous version script hiding Rust-mangled internal symbols
    // (`_ZN*`, `_R*`, ...) so large Rust dependencies like Cranelift do not
    // bloat `.dynsym`/`.dynstr`/startup RSS while every unmangled C API export
    // stays visible to dlopen'd packages.
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            let out_dir = std::env::var("OUT_DIR").expect("robigo-rtapi: cargo sets OUT_DIR");
            let ver = std::path::Path::new(&out_dir).join("rtapi-exports.ver");
            std::fs::write(
                &ver,
                "{\n  local:\n    _ZN*;\n    _R*;\n    __rustc*;\n    __rdl_*;\n    __rg_*;\n    rust_*;\n  global:\n    *;\n};\n",
            )
            .expect("robigo-rtapi: write rtapi-exports.ver");
            let cold_ld = std::path::Path::new(&out_dir).join("rtapi-cold-text.ld");
            std::fs::write(&cold_ld, COLD_TEXT_LD).expect("robigo-rtapi: write rtapi-cold-text.ld");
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

/// Linker section-ordering fragment placing non-startup / cold subsystems into
/// a contiguous `.text.cold` output section after `.text` (inside the same RX
/// `PT_LOAD` segment) so Linux `fault_around` and readahead on hot startup
/// functions do not pull megabytes of unexecuted code into `VmRSS`.
///
/// Matches only `.text._R*` and `.text.unlikely._R*` (never `.text.hot.*`, so
/// PGO `-Cprofile-use` hot functions are excluded from `.text.cold`) using
/// Rust v0 symbol mangling length-prefixed globs.
const COLD_TEXT_LD: &str = r#"SECTIONS
{
  .text.cold :
  {
    /* Cranelift JIT backend and native loop/closure codegen */
    *(.text._R*cranelift_* .text.unlikely._R*cranelift_*)
    *(.text._R*9regalloc2* .text.unlikely._R*9regalloc2*)
    *(.text._R*8smallvec* .text.unlikely._R*8smallvec*)
    *(.text._R*10native_jit5loops* .text.unlikely._R*10native_jit5loops*)
    *(.text._R*10native_jit8closures* .text.unlikely._R*10native_jit8closures*)
    /* Built-in pure-Rust base packages and C API exports (unused under R_DEFAULT_PACKAGES=NULL) */
    *(.text._R*12robigo_rtapi4pkgs* .text.unlikely._R*12robigo_rtapi4pkgs*)
    *(.text._R*12robigo_rtapi13stats_kernels* .text.unlikely._R*12robigo_rtapi13stats_kernels*)
    *(.text._R*12robigo_rtapi8graphics* .text.unlikely._R*12robigo_rtapi8graphics*)
    *(.text._R*12robigo_rtapi5nmath* .text.unlikely._R*12robigo_rtapi5nmath*)
    *(.text._R*12robigo_rtapi7dotcode* .text.unlikely._R*12robigo_rtapi7dotcode*)
    *(.text._R*12robigo_rtapi6attrib* .text.unlikely._R*12robigo_rtapi6attrib*)
    *(.text._R*12robigo_rtapi5envir* .text.unlikely._R*12robigo_rtapi5envir*)
    *(.text._R*12robigo_rtapi8sysutils* .text.unlikely._R*12robigo_rtapi8sysutils*)
    *(.text._R*12robigo_rtapi4eval* .text.unlikely._R*12robigo_rtapi4eval*)
    *(.text._R*12robigo_rtapi8internet* .text.unlikely._R*12robigo_rtapi8internet*)
    *(.text._R*12robigo_rtapi6memory* .text.unlikely._R*12robigo_rtapi6memory*)
    *(.text._R*12robigo_rtapi6altrep* .text.unlikely._R*12robigo_rtapi6altrep*)
    *(.text._R*12robigo_rtapi7linpack* .text.unlikely._R*12robigo_rtapi7linpack*)
    *(.text._R*12robigo_rtapi4appl* .text.unlikely._R*12robigo_rtapi4appl*)
    *(.text._R*12robigo_rtapi4sort* .text.unlikely._R*12robigo_rtapi4sort*)
    *(.text._R*12robigo_rtapi4gram* .text.unlikely._R*12robigo_rtapi4gram*)
    *(.text._R*12robigo_rtapi2s4* .text.unlikely._R*12robigo_rtapi2s4*)
    *(.text._R*12robigo_rtapi7hashtab* .text.unlikely._R*12robigo_rtapi7hashtab*)
    *(.text._R*12robigo_rtapi7support* .text.unlikely._R*12robigo_rtapi7support*)
    *(.text._R*12robigo_rtapi8trycatch* .text.unlikely._R*12robigo_rtapi8trycatch*)
    *(.text._R*12robigo_rtapi6unwind* .text.unlikely._R*12robigo_rtapi6unwind*)
    *(.text._R*12robigo_rtapi11connections* .text.unlikely._R*12robigo_rtapi11connections*)
    /* Numeric, compression, collation, and DWARF/backtrace dependencies */
    *(.text._R*15robigo_numerics* .text.unlikely._R*15robigo_numerics*)
    *(.text._R*13libbz2_rs_sys* .text.unlikely._R*13libbz2_rs_sys*)
    *(.text._R*12icu_collator* .text.unlikely._R*12icu_collator*)
    *(.text._R*14icu_normalizer* .text.unlikely._R*14icu_normalizer*)
    *(.text._R*14icu_properties* .text.unlikely._R*14icu_properties*)
    *(.text._R*5gimli* .text.unlikely._R*5gimli*)
    *(.text._R*9addr2line* .text.unlikely._R*9addr2line*)
    *(.text._R*7zlib_rs7deflate* .text.unlikely._R*7zlib_rs7deflate*)
    /* Non-startup robigo-rt subsystems */
    *(.text._R*10crosscheck* .text.unlikely._R*10crosscheck*)
    *(.text._R*8ref_eval* .text.unlikely._R*8ref_eval*)
    *(.text._R*7deparse* .text.unlikely._R*7deparse*)
    *(.text._R*7inspect* .text.unlikely._R*7inspect*)
    *(.text._R*9robigo_rt5debug* .text.unlikely._R*9robigo_rt5debug*)
    *(.text._R*9robigo_rt6format* .text.unlikely._R*9robigo_rt6format*)
    *(.text._R*11connections4scan* .text.unlikely._R*11connections4scan*)
    *(.text._R*9serialize5write* .text.unlikely._R*9serialize5write*)
    /* Non-startup / rarely-touched robigo-rtbuiltins modules */
    *(.text._R*17robigo_rtbuiltins4math* .text.unlikely._R*17robigo_rtbuiltins4math*)
    *(.text._R*17robigo_rtbuiltins8datetime* .text.unlikely._R*17robigo_rtbuiltins8datetime*)
    *(.text._R*17robigo_rtbuiltins4sort* .text.unlikely._R*17robigo_rtbuiltins4sort*)
    *(.text._R*17robigo_rtbuiltins6lapack* .text.unlikely._R*17robigo_rtbuiltins6lapack*)
    *(.text._R*17robigo_rtbuiltins6random* .text.unlikely._R*17robigo_rtbuiltins6random*)
    *(.text._R*17robigo_rtbuiltins6kernel* .text.unlikely._R*17robigo_rtbuiltins6kernel*)
    *(.text._R*17robigo_rtbuiltins4dist* .text.unlikely._R*17robigo_rtbuiltins4dist*)
    *(.text._R*17robigo_rtbuiltins3rng* .text.unlikely._R*17robigo_rtbuiltins3rng*)
    *(.text._R*17robigo_rtbuiltins3raw* .text.unlikely._R*17robigo_rtbuiltins3raw*)
    *(.text._R*17robigo_rtbuiltins7complex* .text.unlikely._R*17robigo_rtbuiltins7complex*)
    *(.text._R*17robigo_rtbuiltins5apply* .text.unlikely._R*17robigo_rtbuiltins5apply*)
    *(.text._R*17robigo_rtbuiltins5array* .text.unlikely._R*17robigo_rtbuiltins5array*)
    *(.text._R*17robigo_rtbuiltins4grep7regexpr* .text.unlikely._R*17robigo_rtbuiltins4grep7regexpr*)
    *(.text._R*17robigo_rtbuiltins9character* .text.unlikely._R*17robigo_rtbuiltins9character*)
    *(.text._R*17robigo_rtbuiltins8platform* .text.unlikely._R*17robigo_rtbuiltins8platform*)
    *(.text._R*17robigo_rtbuiltins6format* .text.unlikely._R*17robigo_rtbuiltins6format*)
  }
}
INSERT AFTER .text;
"#;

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
fn commit() {
    use std::path::{Path, PathBuf};
    let watch = |path: &Path| println!("cargo:rerun-if-changed={}", path.display());
    let read = |p: &Path| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let is_sha = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    // the checkout's root: this package's crates/robigo-rtapi, two up
    // (the package's directory now, from cargo's environment: a compiled
    // build script is reused across checkouts sharing a target directory,
    // and a compile-time path would read another checkout's HEAD)
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-rtapi: cargo sets CARGO_MANIFEST_DIR");
    let root = Path::new(&manifest).join("../..");
    // the git directory: $GIT_DIR when set (relative to the root, where
    // cargo is run from), else .git, which in a worktree is a file naming
    // it ("gitdir: X")
    println!("cargo:rerun-if-env-changed=GIT_DIR");
    let dot = root.join(".git");
    let gitdir: Option<PathBuf> = match std::env::var_os("GIT_DIR") {
        Some(g) => Some(root.join(g)),
        None if dot.is_dir() => Some(dot.clone()),
        None => {
            // (the pointer watched: retargeted, it names another git dir)
            if dot.is_file() {
                watch(&dot);
            }
            read(&dot).and_then(|s| s.strip_prefix("gitdir:").map(|g| root.join(g.trim())))
        }
    };
    let sha = gitdir.and_then(|gd| {
        // the shared directory of the refs (a worktree's commondir)
        // (watched where it exists, a worktree's; where it does not, the git
        // dir is its own and nothing makes one appear: a watched path that
        // is absent makes cargo rerun this script on every build)
        let cd = gd.join("commondir");
        if cd.is_file() {
            watch(&cd);
        }
        let common = read(&cd).map(|c| gd.join(c)).unwrap_or_else(|| gd.clone());
        // a ref's value: a loose file (the worktree's own, then the shared
        // one) or packed-refs' "<sha> <name>" line; watched either way
        let lookup = |name: &str| -> Option<String> {
            for d in [&gd, &common] {
                let loose = d.join(name);
                if let Some(s) = read(&loose) {
                    watch(&loose);
                    return Some(s);
                }
            }
            // packed: packed-refs, and the directory the ref's next commit
            // writes the loose file into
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
        // a symbolic ref may name another (git follows five levels)
        for _ in 0..5 {
            match v.strip_prefix("ref:").map(str::trim) {
                Some(name) => v = lookup(name)?,
                None => return Some(v).filter(|h| is_sha(h)),
            }
        }
        None
    });
    println!("cargo:rustc-env=ROBIGO_RT_COMMIT={}", sha.unwrap_or_else(|| "unknown".to_string()));
}
