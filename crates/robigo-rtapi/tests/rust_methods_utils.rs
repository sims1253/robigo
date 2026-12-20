//! Integration tests for M8 L4 Phase 1: pure-Rust `methods` and `utils`
//! base-package native libraries (`crates/robigo-rtapi/src/pkgs/`).
//!
//! Verifies:
//! 1. `library(methods)` and `library(utils)` load and pass all core routines
//!    even when `methods.so` and `utils.so` are completely absent from
//!    `R_HOME/library/*/libs/`.
//! 2. Exact `getLoadedDLLs()`, `getRegisteredRoutines()`, `getNativeSymbolInfo()`,
//!    `dyn.unload()` semantics.
//! 3. Exact `utils` (`object.size`, `crc64`, `octsize`, `charClass`,
//!    `tzcode_type`, `type.convert`, `write.table`, `count.fields`, `hashtab`)
//!    and `methods` (`setClass`, `setGeneric`, `setMethod`, `callNextMethod`,
//!    `substituteDirect`, `getGeneric`, `slot`, `R_set_method_dispatch`)
//!    semantics.
//! 4. Multi-isolate safety (concurrent isolates on separate threads using
//!    `methods` and `utils` simultaneously without interference).

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

#[path = "common/db_tree.rs"]
mod db_tree;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Create a temporary checkout whose `.robigo/rt-home-db` mirrors `src_home`
/// via symlinks, except `library/methods/libs` and `library/utils/libs` are
/// empty real directories containing NO `.so` files.
fn make_so_free_checkout(src_checkout: &Path) -> PathBuf {
    let uniq = format!(
        "robigo-no-so-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    );
    let dst_checkout = std::env::temp_dir().join(uniq);
    let src_home = src_checkout.join(".robigo/rt-home-db");
    let dst_home = dst_checkout.join(".robigo/rt-home-db");
    std::fs::create_dir_all(dst_home.join("library")).unwrap();

    for entry in std::fs::read_dir(&src_home).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "library" {
            continue;
        }
        symlink(entry.path(), dst_home.join(&name)).unwrap();
    }

    for entry in std::fs::read_dir(src_home.join("library")).unwrap() {
        let entry = entry.unwrap();
        let pkg_name = entry.file_name();
        if pkg_name == "methods" || pkg_name == "utils" {
            let dst_pkg = dst_home.join("library").join(&pkg_name);
            std::fs::create_dir_all(dst_pkg.join("libs")).unwrap();
            for sub in std::fs::read_dir(entry.path()).unwrap() {
                let sub = sub.unwrap();
                if sub.file_name() == "libs" {
                    continue;
                }
                symlink(sub.path(), dst_pkg.join(sub.file_name())).unwrap();
            }
        } else {
            symlink(entry.path(), dst_home.join("library").join(&pkg_name)).unwrap();
        }
    }

    // Confirm the C .so files truly do not exist in the test R_HOME.
    assert!(!dst_home.join("library/methods/libs/methods.so").exists());
    assert!(!dst_home.join("library/utils/libs/utils.so").exists());
    dst_checkout
}

fn run_in_checkout(bin: &Path, checkout: &Path, script: &str) -> String {
    let mut cmd = Command::new(bin);
    for v in db_tree::USER_VARS {
        cmd.env_remove(v);
    }
    // Loading `utils` + `methods` twice (with `unloadNamespace`) allocates
    // heavily; skip inherited gctorture/moving-GC mode vars just like
    // `tools_pkg.rs` and `grdevices_graphics.rs` so CI's `modes` shard does
    // not time out (in-process `multi_isolate_methods_and_utils_safety` still
    // exercises every GC mode).
    db_tree::without_modes(&mut cmd);
    cmd.env("ROBIGO_RT_CHECKOUT", checkout).env("R_DEFAULT_PACKAGES", "NULL").arg("--vanilla").arg("-e").arg(script);
    let out = cmd.output().expect("spawning robigo-rt");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "robigo-rt failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}", out.status);
    stdout
}

#[test]
fn loads_methods_and_utils_without_so_files() {
    let bin = Path::new(env!("CARGO_BIN_EXE_robigo-rt"));
    let src_checkout = db_tree::ensure_db_tree(bin);
    let tmp_checkout = make_so_free_checkout(&src_checkout);

    let script = r#"
library(utils)
library(methods)

# 1. DLL metadata & registration checks
dlls <- getLoadedDLLs()
stopifnot("utils" %in% names(dlls), "methods" %in% names(dlls))
stopifnot(identical(dlls[["utils"]][["name"]], "utils"))
stopifnot(identical(dlls[["methods"]][["name"]], "methods"))
stopifnot(identical(dlls[["utils"]][["dynamicLookup"]], FALSE))
stopifnot(identical(dlls[["methods"]][["dynamicLookup"]], FALSE))
stopifnot(identical(dlls[["utils"]][["forceSymbols"]], TRUE))
stopifnot(identical(dlls[["methods"]][["forceSymbols"]], TRUE))

u_rt <- getDLLRegisteredRoutines("utils")
m_rt <- getDLLRegisteredRoutines("methods")
stopifnot(length(u_rt[[".Call"]]) == 15L, length(u_rt[[".External"]]) == 25L)
stopifnot(length(m_rt[[".Call"]]) == 26L, length(m_rt[[".External"]]) == 0L)

sym_reg <- getNativeSymbolInfo("objectSize", dlls[["utils"]], withRegistrationInfo = TRUE)
sym_raw <- getNativeSymbolInfo("objectSize", dlls[["utils"]], withRegistrationInfo = FALSE)
stopifnot(inherits(sym_reg$address, "RegisteredNativeSymbol"))
stopifnot(inherits(sym_raw$address, "NativeSymbol"))
stopifnot(identical(.Call(sym_reg$address, 1L), 56))
stopifnot(identical(.Call(sym_raw$address, 1L), 56))
# Raw NativeSymbol must check arity cleanly rather than panicking
err_raw <- tryCatch(.Call(sym_raw$address), error = function(e) conditionMessage(e))
stopifnot(grepl("Incorrect number of arguments", err_raw, fixed = TRUE))

# 2. utils: object.size (GNU R 4.6.2 LP64 sizes), crc64, octsize, charClass, tzcode_type, flush.console
stopifnot(identical(as.numeric(object.size(NULL)), 0))
stopifnot(identical(as.numeric(object.size(integer(0))), 48))
stopifnot(identical(as.numeric(object.size(1L)), 56))
stopifnot(identical(as.numeric(object.size(pairlist(1L))), 112))
stopifnot(identical(.Call(utils:::C_crc64, "hello"), "9b1edae5dbb937b1"))
stopifnot(identical(length(.Call(utils:::C_octsize, 512)), 11L))
stopifnot(identical(charClass("A\u00e9", "alpha"), c(TRUE, TRUE)))
stopifnot(nzchar(.Call(utils:::C_tzcode_type)))
flush.console()

# 3. utils: type.convert
stopifnot(identical(type.convert(c("TRUE", "FALSE", NA), as.is = TRUE), c(TRUE, FALSE, NA)))
stopifnot(identical(type.convert(c("1", "2", "NA"), as.is = TRUE), c(1L, 2L, NA_integer_)))
stopifnot(identical(type.convert(c("1,5", "2,25"), as.is = TRUE, dec = ","), c(1.5, 2.25)))
stopifnot(identical(type.convert(c("1+2i", "3-4i"), as.is = TRUE), c(1+2i, 3-4i)))
# Character vector with NA strings under as.is = TRUE (STRSXP dup + NA replacement)
s_in <- c("a", "NA", "missing", "b")
stopifnot(identical(type.convert(s_in, as.is = TRUE), c("a", NA_character_, "missing", "b")))
stopifnot(identical(type.convert(s_in, na.strings = c("NA", "missing"), as.is = TRUE), c("a", NA_character_, NA_character_, "b")))
stopifnot(identical(s_in, c("a", "NA", "missing", "b")))
fac <- type.convert(c("b", "a", "b", "NA"), as.is = FALSE)
stopifnot(is.factor(fac), identical(levels(fac), c("a", "b")), is.na(fac[4]))

# 4. utils: write.table / read.table / count.fields
tf <- tempfile(fileext = ".csv")
df <- data.frame(x = c(1L, 2L, NA_integer_), y = c("a\"b", "c,d", "e"), f = factor(c("lo", "hi", "lo")))
write.table(df, file = tf, sep = ",", row.names = FALSE, qmethod = "double")
cf <- count.fields(tf, sep = ",")
stopifnot(identical(cf, c(3L, 3L, 3L, 3L)))
df2 <- read.table(tf, sep = ",", header = TRUE)
stopifnot(identical(df2$x, df$x), identical(df2$y, df$y))
unlink(tf)

# 5. utils: hashtab
h <- hashtab("identical")
stopifnot(is.hashtab(h), identical(typhash(h), "identical"), identical(numhash(h), 0L))
sethash(h, "k1", 42L)
sethash(h, list(1, 2), "val2")
stopifnot(identical(numhash(h), 2L))
stopifnot(identical(gethash(h, "k1"), 42L))
stopifnot(identical(gethash(h, list(1, 2)), "val2"))
stopifnot(identical(gethash(h, "missing", nomatch = -1L), -1L))
acc <- 0L
maphash(h, function(k, v) acc <<- acc + 1L)
stopifnot(identical(acc, 2L))
stopifnot(isTRUE(remhash(h, "k1")), identical(numhash(h), 1L))
clrhash(h)
stopifnot(identical(numhash(h), 0L))

# 6. methods: S4 classes, slots, generics, inheritance, callNextMethod, substituteDirect
setClass("BasePt", slots = c(x = "numeric", y = "numeric"))
setClass("ColorPt", contains = "BasePt", slots = c(col = "character"))
p <- new("ColorPt", x = 3, y = 4, col = "red")
stopifnot(isS4(p), .hasSlot(p, "x"), identical(slot(p, "col"), "red"))
slot(p, "x") <- 6
stopifnot(identical(p@x, 6))

setGeneric("describe", function(obj) standardGeneric("describe"))
setMethod("describe", "BasePt", function(obj) paste0("(", obj@x, ",", obj@y, ")"))
setMethod("describe", "ColorPt", function(obj) paste0(obj@col, ":", callNextMethod()))
stopifnot(identical(describe(p), "red:(6,4)"))
stopifnot(is(getGeneric("describe"), "genericFunction"))

expr <- substituteDirect(quote(a + b), list(a = 10L))
stopifnot(identical(deparse(expr), "10L + b"))

# Toggle method dispatch mode (table vs list) and restore
prev <- .Call(methods:::C_R_set_method_dispatch, FALSE)
stopifnot(isTRUE(prev))
stopifnot(identical(.Call(methods:::C_R_set_method_dispatch, TRUE), FALSE))

# Unload and reload methods: S4 dispatch must re-enable cleanly
unloadNamespace("methods")
library(methods)
setGeneric("after_reload", function(x) standardGeneric("after_reload"))
setMethod("after_reload", "numeric", function(x) x * 2)
stopifnot(identical(after_reload(21), 42))

cat("ALL_OK\n")
"#;

    let stdout = run_in_checkout(bin, &tmp_checkout, script);
    let _ = std::fs::remove_dir_all(&tmp_checkout);
    assert!(stdout.contains("ALL_OK"), "unexpected stdout:\n{stdout}");
}

#[test]
fn multi_isolate_methods_and_utils_safety() {
    let bin = Path::new(env!("CARGO_BIN_EXE_robigo-rt"));
    let src_checkout = db_tree::ensure_db_tree(bin);
    let home = src_checkout.join(".robigo/rt-home-db");

    // Set R_HOME once before spawning worker threads.
    // SAFETY: called before any worker threads in this test are spawned.
    unsafe { robigo_rtapi::boot::export_r_home(&home) };

    let utils_so = home.join("library/utils/libs/utils.so");
    let methods_so = home.join("library/methods/libs/methods.so");

    let mut handles = Vec::new();
    for tid in 0..4usize {
        let u_path = utils_so.to_string_lossy().into_owned();
        let m_path = methods_so.to_string_lossy().into_owned();
        handles.push(std::thread::spawn(move || {
            let mut iso = robigo_rtcore::OwnedIsolate::new();
            let cx = iso.cx();
            robigo_rt::install(cx);
            robigo_rtapi::install(cx);

            let flip_dispatch = if tid % 2 == 0 { "FALSE" } else { "TRUE" };
            let code = format!(
                r#"
u <- .Internal(dyn.load("{u_path}", TRUE, TRUE, ""))
m <- .Internal(dyn.load("{m_path}", TRUE, TRUE, ""))
u_os <- .Internal(getSymbolInfo("objectSize", u[[5L]], TRUE))
u_crc <- .Internal(getSymbolInfo("crc64", u[[5L]], TRUE))
u_ht <- .Internal(getSymbolInfo("hashtab_Ext", u[[5L]], TRUE))
u_set <- .Internal(getSymbolInfo("sethash_Ext", u[[5L]], TRUE))
u_get <- .Internal(getSymbolInfo("gethash_Ext", u[[5L]], TRUE))
m_disp <- .Internal(getSymbolInfo("R_set_method_dispatch", m[[5L]], TRUE))
m_meta <- .Internal(getSymbolInfo("R_methodsPackageMetaName", m[[5L]], TRUE))
m_s4 <- .Internal(getSymbolInfo("Rf_allocS4Object", m[[5L]], TRUE))

# Per-isolate dispatch flag must start TRUE in every isolate, then mutate independently.
d0 <- .Call(m_disp, NA)
d1 <- .Call(m_disp, {flip_dispatch})
d2 <- .Call(m_disp, NA)

h <- .External(u_ht, "identical", 8L)
.External(u_set, h, "tid", {tid}L)
got_tid <- .External(u_get, h, "tid", -1L)

os <- .Call(u_os, 1L)
crc <- .Call(u_crc, "hello")
meta <- .Call(m_meta, "C", "Foo", "bar")
s4obj <- .Call(m_s4)

d0 && d1 && (d2 == {flip_dispatch}) &&
  (got_tid == {tid}L) &&
  (os == 56) &&
  (crc == "9b1edae5dbb937b1") &&
  (meta == ".__C__Foo:bar") &&
  isS4(s4obj)
"#,
            );
            let ok = cx
                .scope(|cx, s| -> robigo_rtcore::RResult<bool> {
                    let po = s.out(cx);
                    let exprs = po.root();
                    robigo_rt::lower::parse(cx, &code, po)?;
                    let glob = s.root(cx, cx.global_env());
                    let n = exprs.bind(cx).len().unwrap_or(0);
                    let mut last = false;
                    for i in 0..n {
                        let e = s.root(cx, exprs.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(i));
                        let o = s.out(cx);
                        let r = o.root();
                        robigo_rt::eval(cx, e, glob, o)?;
                        if let Some(lv) = r.bind(cx).as_vector::<robigo_rtcore::Lgl>()
                            && !lv.is_empty()
                        {
                            last = lv.get(0).0 == 1;
                        }
                    }
                    Ok(last)
                })
                .expect("eval in isolate");
            assert!(ok, "isolate {tid} did not return TRUE");
        }));
    }
    for h in handles {
        h.join().expect("worker thread panicked");
    }
}

/// Issue #1274 (item 1): `Op::Not` dispatches S4 `!` methods with observable
/// side effects; neither bytecode compilation (`enableJIT(3)`) nor the Tier 1
/// native JIT may drop or reorder those side effects.
#[test]
fn op_not_s4_dispatch_side_effects_preserved_under_bytecode_and_jit() {
    let bin = Path::new(env!("CARGO_BIN_EXE_robigo-rt"));
    let checkout = db_tree::ensure_db_tree(bin);
    let script = r#"
library(methods)
compiler::enableJIT(3)

setClass("NotProbe", slots = c(v = "integer"))
hits <- 0L
order_hash <- 0L
setMethod("!", "NotProbe", function(x) {
    hits <<- hits + 1L
    order_hash <<- order_hash + hits * x@v
    !as.logical(x@v)
})

run <- function(n) {
    acc <- 0L
    for (i in seq_len(n)) {
        if (!FALSE) acc <- acc + 1L
        p <- new("NotProbe", v = i)
        if (i %% 2L == 1L) {
            !p
        } else {
            if (!p) acc <- acc + 10L
        }
    }
    acc
}

a1 <- run(20L)
a2 <- run(5L)
stopifnot(identical(c(a1, a2, hits, order_hash), c(20L, 5L, 25L, 3225L)))
cat("OK\n")
"#;
    for (jit, jit_opt) in [("0", ""), ("1", "eager")] {
        let mut cmd = Command::new(bin);
        for v in db_tree::USER_VARS {
            cmd.env_remove(v);
        }
        db_tree::without_modes(&mut cmd);
        cmd.env("ROBIGO_RT_CHECKOUT", &checkout)
            .env("R_DEFAULT_PACKAGES", "NULL")
            .env("ROBIGO_JIT", jit)
            .env("ROBIGO_JIT_OPT", jit_opt)
            .arg("--vanilla")
            .arg("-e")
            .arg(script);
        let out = cmd.output().expect("spawning robigo-rt");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("OK"),
            "S4 `!` side-effect test failed under ROBIGO_JIT={jit} ROBIGO_JIT_OPT={jit_opt} ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
    }
}
