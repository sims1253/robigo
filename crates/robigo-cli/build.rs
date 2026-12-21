// The robigo executable exports GNU R's C API (robigo-rtapi) to the shared
// objects it dlopens, and orders non-startup subsystems into `.text.cold`
// (matching robigo-rtapi/build.rs: `cargo:rustc-link-arg-bins` only applies to
// binaries in the crate that emits it).
fn main() {
    let sha = commit();
    build_id(sha.as_deref());
    // robigo-rtapi's version script and section order (its `links`), as
    // its build.rs gives them to its own binaries
    let dep = |key: &str| {
        let var = format!("DEP_ROBIGO_RTAPI_{key}");
        std::env::var(&var).unwrap_or_else(|e| {
            panic!("robigo-cli: {var}: {e} (robigo-rtapi's `links` key and its build.rs's `cargo:` lines set it)")
        })
    };
    let (ver, exp, cold_ld, has_undef_ver) =
        (dep("EXPORTS_VER"), dep("EXPORTS_EXP"), dep("COLD_TEXT_LD"), dep("LINKER_UNDEFINED_VERSION") == "1");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ver}");
    println!("cargo:rerun-if-changed={exp}");
    println!("cargo:rerun-if-changed={cold_ld}");
    println!("cargo:rerun-if-env-changed=ROBIGO_RELEASE");
    // Rerun when another checkout built last (.cargo/config.toml).
    println!("cargo:rerun-if-env-changed=ROBIGO_WORKTREE");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            println!("cargo:rustc-link-arg-bins=-rdynamic");
            println!("cargo:rustc-link-arg-bins=-Wl,--version-script={ver}");
            if has_undef_ver {
                println!("cargo:rustc-link-arg-bins=-Wl,--no-undefined-version");
            }
            println!("cargo:rustc-link-arg-bins=-Wl,-T,{cold_ld}");
            println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
            // DT_SONAME libR.so: a package linked with `-lR` (GNU R's
            // LIBR, where R is built as a shared library, as robigo's
            // libR.so is: scripts/libr.sh) finds its DT_NEEDED satisfied by
            // this executable, which glibc matches by soname, so it loads
            // the executable's C API instead of a second runtime
            // (docs/distribution.md, Native packages)
            println!("cargo:rustc-link-arg-bins=-Wl,-soname,libR.so");
        }
        Ok("macos") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-exported_symbols_list,{exp}");
        }
        Ok("windows") => {
            // On Windows PE/COFF, native packages link against `R.dll`
            // (built by `robigo-libr` using `libr-exports.def`) rather than
            // exporting symbols from `.exe` binaries.
        }
        Ok("wasi") => {
            // WASI has no dlopen / dynamic C package loading; all 9 base
            // packages are linked in-process as pure Rust. Give the LLVM
            // linear shadow stack 8 MiB (matching Linux's default RLIMIT_STACK,
            // up from lld's 1 MiB default) so deep R evaluation at default
            // `options(expressions = 5000)` has full headroom and `R_CheckStack`
            // raises `CStackOverflowError` cleanly.
            println!("cargo:rustc-link-arg-bins=-zstack-size=8388608");
        }
        _ => println!(
            "cargo:warning=robigo-cli: no flag to export the C API from executables on this target; packages will not load"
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

/// `ROBIGO_RT_COMMIT`: the 40-char git SHA checked out when `robigo` was built,
/// read directly from git files (same logic as `robigo-rtapi/build.rs`, so CI
/// containers with dubious-ownership checkouts still embed the real commit).
fn commit() -> Option<String> {
    use std::path::{Path, PathBuf};
    let watch = |path: &Path| println!("cargo:rerun-if-changed={}", path.display());
    let read = |p: &Path| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let is_sha = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("robigo-cli: cargo sets CARGO_MANIFEST_DIR");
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
