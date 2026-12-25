//! Fast-mode numeric tolerance suite (G5 track N, N3; #1192).
//!
//! `robigo-rt --numeric=fast` (or `ROBIGO_NUMERIC=fast`) replaces GNU R's
//! 80-bit `LDOUBLE` accumulators with `f64` (4-lane reassociating sums for
//! `sum`, `mean`, `colSums`, `rowSums`, internal `%*%`, and `cov`/`cor`, and
//! sequential `f64` scans for `cumsum`/`cumprod`). Exact mode stays
//! bit-identical to GNU R; fast mode is verified here by two layers:
//!
//! 1. **Per-kernel ULP / relative-error bounds** (`fast_reduction_kernels_obey_ulp_bounds`):
//!    runs every policy-routed reduction family over diverse sizes, signs,
//!    types, and NA/NaN/Inf edge cases under `--numeric=exact` and
//!    `--numeric=fast`, asserting each finite value lies within its documented
//!    ULP ceiling (and confirming that the catastrophic-cancellation control
//!    probe actually diverges under fast mode).
//! 2. **Computing conformance sweep** (`fast_mode_conformance_cases_within_tolerance`):
//!    runs ratcheted numeric conformance scripts under both `--numeric=exact`
//!    and `--numeric=fast`, asserting identical exit status, stderr, and
//!    non-numeric output, with numeric tokens matching within documented
//!    tolerance (`rel <= 1e-12` or `abs <= 1e-12`). Scripts whose explicit
//!    purpose is probing 80-bit cancellation or NaN-payload tie-breaking are
//!    listed with their reason and checked for clean exit.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "common/db_tree.rs"]
mod db_tree;

fn rt_bin() -> PathBuf {
    std::env::var_os("ROBIGO_RT_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_robigo-rt")))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("repo root")
}

fn rt_cmd(bin: &Path, policy: &str) -> Command {
    let mut cmd = db_tree::command_for(bin);
    for v in [
        "R_HOME",
        "R_SHARE_DIR",
        "R_INCLUDE_DIR",
        "R_DOC_DIR",
        "ROBIGO_FAIL_ALLOC_AT",
        "ROBIGO_GC_STATS",
        "ROBIGO_BOOT_VERBOSE",
        "ROBIGO_RT_BIN",
        "ROBIGO_NUMERIC",
        "ROBIGO_NUMERIC_OPTION",
        "R_ENVIRON",
        "R_ENVIRON_USER",
        "TZDIR",
        "LOCPATH",
        "R_LIBS",
        "R_LIBS_USER",
        "R_LIBS_SITE",
    ] {
        cmd.env_remove(v);
    }
    if std::env::var_os("ROBIGO_GC_PIN_REPORT").is_some_and(|v| v == "1") {
        cmd.env_remove("ROBIGO_GC_PIN_REPORT");
    }
    cmd.env("LC_ALL", "C.UTF-8")
        .env("LANGUAGE", "en")
        .env("R_DEFAULT_PACKAGES", "NULL")
        .env("TZ", "UTC")
        .arg(format!("--numeric={policy}"))
        .arg("--vanilla");
    cmd
}

fn ulp_distance(a: f64, b: f64) -> u64 {
    debug_assert!(a.is_finite() && b.is_finite());
    if a == b {
        return 0;
    }
    let to_ordered = |x: f64| -> u64 {
        let bits = x.to_bits();
        if (bits >> 63) != 0 { !bits } else { bits ^ (1u64 << 63) }
    };
    to_ordered(a).abs_diff(to_ordered(b))
}

fn parse_r_float(tok: &str) -> Option<f64> {
    match tok {
        "NaN" | "NA" => return Some(f64::NAN),
        "Inf" | "+Inf" => return Some(f64::INFINITY),
        "-Inf" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    if let Ok(v) = tok.parse::<f64>() {
        return Some(v);
    }
    // Parse C99/R `%a` hexadecimal float: [+-]?0x<hex>[.<hex>]p[+-]?<dec>
    let (neg, rest) = if let Some(r) = tok.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = tok.strip_prefix('+') {
        (false, r)
    } else {
        (false, tok)
    };
    let rest = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X"))?;
    let (mant_str, exp_str) = rest.split_once(['p', 'P'])?;
    let exp: i32 = exp_str.parse().ok()?;
    let (int_part, frac_part) = mant_str.split_once('.').unwrap_or((mant_str, ""));
    let mut val = 0.0f64;
    for ch in int_part.chars() {
        let d = ch.to_digit(16)? as f64;
        val = val * 16.0 + d;
    }
    let mut scale = 1.0 / 16.0;
    for ch in frac_part.chars() {
        let d = ch.to_digit(16)? as f64;
        val += d * scale;
        scale /= 16.0;
    }
    let res = val * 2.0f64.powi(exp);
    Some(if neg { -res } else { res })
}

#[test]
fn cov_workers_preserve_column_reduction_order() {
    let bin = rt_bin();
    let script = r#"
        x <- matrix(sin(1:2313), 257L)
        y <- x[, 1:4]
        x[7L, 3L] <- NA_real_
        y[2L, 4L] <- NaN
        cat(sprintf("%a", c(stats::cov(x), stats::cor(x),
            stats::cov(x, y), stats::cor(x, y, use = "complete.obs"))))
    "#;
    for policy in ["exact", "fast"] {
        let run = |threads: &str| {
            let out = rt_cmd(&bin, policy)
                .env("ROBIGO_THREADS", threads)
                .env("ROBIGO_PAR_MIN", "1")
                .args(["-e", script])
                .output()
                .expect("running robigo-rt");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(!out.stdout.is_empty());
            out.stdout
        };
        assert_eq!(run("1"), run("4"), "cov/cor changed with thread count in {policy} mode");
    }
}

#[test]
fn fast_reduction_kernels_obey_ulp_bounds() {
    let bin = rt_bin();
    let script = r#"
emit <- function(name, max_ulps, vals) {
  if (is.complex(vals)) {
    emit(paste0(name, ".re"), max_ulps, Re(vals))
    emit(paste0(name, ".im"), max_ulps, Im(vals))
    return(invisible(NULL))
  }
  vals <- as.double(vals)
  for (k in seq_along(vals)) {
    v <- vals[[k]]
    s <- if (is.na(v)) {
      if (is.nan(v)) "NaN" else "NA"
    } else if (!is.finite(v)) {
      if (v > 0) "Inf" else "-Inf"
    } else {
      sprintf("%a", v)
    }
    cat(sprintf("%s[%d] %d %s\n", name, k, as.integer(max_ulps), s))
  }
}

# Control probe: catastrophic cancellation separates exact (1) from fast (0).
emit("CONTROL_CANCEL", -1L, sum(c(1e16, 1, -1e16)))

# Deterministic well-conditioned test vectors (positive and mixed-sign).
pos_n <- function(n) 1 + ((seq_len(n) * 37L) %% 97L) / 101 + 1 / (seq_len(n) + 3)
mix_n <- function(n) {
  x <- pos_n(n)
  x * ifelse((seq_len(n) %% 3L) == 0L, -0.5, 1.0)
}

for (n in c(0L, 1L, 3L, 4L, 7L, 16L, 65L, 257L, 1024L)) {
  p <- pos_n(n)
  m <- mix_n(n)
  bound <- max(4L, n)
  emit(paste0("sum.pos.", n), bound, sum(p))
  emit(paste0("sum.mix.", n), bound * 4L, sum(m))
  emit(paste0("sum.narm.", n), bound, sum(c(p, NA_real_), na.rm = TRUE))
  if (n > 0L) {
    emit(paste0("mean.pos.", n), bound, mean(p))
    emit(paste0("mean.mix.", n), bound * 4L, mean(m))
    emit(paste0("cumsum.pos.", n), bound, cumsum(p)[c(1L, n)])
  }
}

# Integer and logical sums/means: exact up to 2^53.
emit("sum.int", 0L, sum(1:1000))
emit("mean.int", 0L, mean(1:1000))
emit("sum.lgl", 0L, sum(rep(c(TRUE, FALSE, TRUE), 100L)))
emit("mean.lgl", 4L, mean(rep(c(TRUE, FALSE, TRUE), 100L)))

# prod and cumprod (staying well within normal double range).
gp <- 1 + ((seq_len(32L) %% 7L) - 3) * 0.02
emit("prod.32", 64L, prod(gp))
emit("prod.narm", 64L, prod(c(gp, NA_real_), na.rm = TRUE))
emit("cumprod.32", 64L, cumprod(gp)[c(1L, 16L, 32L)])
emit("prod.int", 0L, prod(1:12))

# Complex sum, mean, prod.
zc <- complex(real = pos_n(64L), imaginary = mix_n(64L))
emit("sum.cplx", 256L, sum(zc))
emit("mean.cplx", 256L, mean(zc))
zsmall <- complex(real = 1 + (seq_len(12L) %% 5L) * 0.01, imaginary = ((seq_len(12L) %% 3L) - 1) * 0.02)
# Im(prod(zsmall)) is ~1e-3 while |zsmall| ~ 1, amplifying componentwise ULP error by ~1e3.
emit("prod.cplx", 512L, prod(zsmall))

# colSums / rowSums / colMeans / rowMeans (real, integer, NA handling).
M <- matrix(pos_n(17L * 23L), nrow = 17L, ncol = 23L)
emit("colSums.real", 64L, colSums(M))
emit("rowSums.real", 64L, rowSums(M))
emit("colMeans.real", 64L, colMeans(M))
emit("rowMeans.real", 64L, rowMeans(M))
Mna <- M
Mna[3L, 5L] <- NA_real_
Mna[11L, 19L] <- NA_real_
emit("colSums.narm", 64L, colSums(Mna, na.rm = TRUE))
emit("rowSums.narm", 64L, rowSums(Mna, na.rm = TRUE))
emit("colMeans.narm", 64L, colMeans(Mna, na.rm = TRUE))
emit("rowMeans.narm", 64L, rowMeans(Mna, na.rm = TRUE))
Mi <- matrix(seq_len(15L * 11L), nrow = 15L, ncol = 11L)
emit("colSums.int", 0L, colSums(Mi))
emit("rowSums.int", 0L, rowSums(Mi))

# Internal matrix products (real & complex).
options(matprod = "internal")
A <- matrix(pos_n(9L * 19L), nrow = 9L, ncol = 19L)
B <- matrix(pos_n(19L * 7L), nrow = 19L, ncol = 7L)
emit("matprod.int", 128L, A %*% B)
emit("crossprod.int", 128L, crossprod(A))
emit("tcrossprod.int", 128L, tcrossprod(A))
Ac <- matrix(complex(real = pos_n(5L * 11L), imaginary = pos_n(5L * 11L) * 0.25), nrow = 5L, ncol = 11L)
Bc <- matrix(complex(real = pos_n(11L * 4L), imaginary = pos_n(11L * 4L) * 0.125), nrow = 11L, ncol = 4L)
emit("cmatprod.int", 256L, Ac %*% Bc)

# stats: cov, cor, var, sd (complete, na.or.complete, pairwise.complete.obs).
X <- matrix(pos_n(40L * 4L) + sin(seq_len(40L * 4L)), nrow = 40L, ncol = 4L)
emit("cov.complete", 512L, stats::cov(X))
emit("cor.complete", 512L, stats::cor(X))
emit("var.vec", 512L, stats::var(X[, 1L]))
emit("sd.vec", 512L, stats::sd(X[, 2L]))
Xna <- X
Xna[5L, 2L] <- NA_real_
Xna[18L, 4L] <- NA_real_
emit("cov.na_or_complete", 512L, stats::cov(Xna, use = "na.or.complete"))
emit("cov.pairwise", 512L, stats::cov(Xna, use = "pairwise.complete.obs"))
emit("cor.pairwise", 512L, stats::cor(Xna, use = "pairwise.complete.obs"))
Yna <- X[, 1:2]
Yna[12L, 1L] <- NaN
emit("cov.xy", 512L, stats::cov(Xna, Yna))
emit("cor.xy.complete", 512L, stats::cor(Xna, Yna, use = "complete.obs"))
emit("cor.xy.pairwise", 512L, stats::cor(Xna, Yna, use = "pairwise.complete.obs"))

# Special values preserve NaN/Inf class.
emit("special.inf", 0L, c(sum(c(1, Inf)), sum(c(1, -Inf)), sum(c(Inf, -Inf))))
emit("special.na", 0L, c(sum(c(1, NA_real_)), mean(c(1, NA_real_)), prod(c(1, NA_real_))))
"#;

    let run = |policy: &str| -> Vec<(String, i64, String)> {
        let out = rt_cmd(&bin, policy).args(["-e", script]).output().expect("running robigo-rt");
        assert!(
            out.status.success(),
            "robigo-rt --numeric={policy} failed ({}):\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| {
                let mut parts = l.split_whitespace();
                let name = parts.next().unwrap().to_owned();
                let bound: i64 = parts.next().unwrap().parse().unwrap();
                let val = parts.next().unwrap().to_owned();
                (name, bound, val)
            })
            .collect()
    };

    let exact = run("exact");
    let fast = run("fast");
    assert_eq!(exact.len(), fast.len(), "row count mismatch between exact and fast");
    assert!(exact.len() > 200, "expected >200 checked values, got {}", exact.len());

    let mut saw_control = false;
    let mut failures = Vec::new();
    for ((ne, be, ve), (nf, bf, vf)) in exact.iter().zip(fast.iter()) {
        assert_eq!(ne, nf);
        assert_eq!(be, bf);
        let xe = parse_r_float(ve).unwrap_or_else(|| panic!("bad exact float {ve:?} for {ne}"));
        let xf = parse_r_float(vf).unwrap_or_else(|| panic!("bad fast float {vf:?} for {nf}"));
        if *be < 0 {
            // Control probe: exact must be 1.0, fast must be 0.0.
            saw_control = true;
            assert_eq!(xe, 1.0, "{ne}: exact expected 1.0, got {xe} ({ve})");
            assert_eq!(xf, 0.0, "{ne}: fast expected 0.0 (proving f64 accumulation), got {xf} ({vf})");
            continue;
        }
        if xe.is_nan() || xf.is_nan() {
            if ve != vf {
                failures.push(format!("{ne}: exact={ve} vs fast={vf} (NA/NaN mismatch)"));
            }
            continue;
        }
        if !xe.is_finite() || !xf.is_finite() {
            if xe != xf {
                failures.push(format!("{ne}: exact={ve} vs fast={vf} (Inf mismatch)"));
            }
            continue;
        }
        let ulps = ulp_distance(xe, xf);
        if ulps > *be as u64 {
            failures.push(format!("{ne}: exact={ve} ({xe:.17e}) fast={vf} ({xf:.17e}) diff={ulps} ulps > bound {be}"));
        }
    }
    assert!(saw_control, "control cancellation probe missing");
    assert!(failures.is_empty(), "fast-mode tolerance failures ({}):\n{}", failures.len(), failures.join("\n"));
}

/// Scripts whose explicit purpose is testing 80-bit `LDOUBLE` catastrophic
/// cancellation (`1e16 + 1 - 1e16`, condition number ~1e16) or exact `NA`/`NaN`
/// payload tie-breaking across reductions. Fast mode is expected to diverge on
/// these by design; they are still run under fast mode to verify clean exit.
const LDOUBLE_EXACT_ONLY_PROBES: &[&str] = &[
    "tests/r/linalg/crossprod-sym.R",
    "tests/r/math/complex-nan-payloads.R",
    "tests/r/packages/stats-cov-ldouble.R",
    "tests/r/packages/stats-cov.R",
    "tests/r/vec/colsums-ldouble.R",
    "tests/r/vec/matprod-bits.R",
    "tests/r/vec/mean-cum.R",
    "tests/r/vec/sum-ldouble.R",
    "tests/r/vec/sum-prod.R",
    "tests/rt/seq/seq-rep-cum.R",
    "tests/rt/summary/ldouble-sites.R",
];

fn tokens_match_within_tolerance(exact_out: &str, fast_out: &str, rel_tol: f64, abs_tol: f64) -> Result<(), String> {
    let elines: Vec<&str> = exact_out.lines().collect();
    let flines: Vec<&str> = fast_out.lines().collect();
    if elines.len() != flines.len() {
        return Err(format!("line count differs: exact={}, fast={}", elines.len(), flines.len()));
    }
    for (lineno, (el, fl)) in elines.iter().zip(flines.iter()).enumerate() {
        if el == fl {
            continue;
        }
        let etoks: Vec<&str> = el.split_whitespace().collect();
        let ftoks: Vec<&str> = fl.split_whitespace().collect();
        if etoks.len() != ftoks.len() {
            return Err(format!("line {}: token count differs:\n  exact: {el}\n  fast:  {fl}", lineno + 1));
        }
        for (et, ft) in etoks.iter().zip(ftoks.iter()) {
            if et == ft {
                continue;
            }
            // Also compare quoted numeric literals (e.g. `sprintf("%.17g", z)` in
            // `matprod-row-vector.R`) within the same fast-mode tolerance.
            let (ep, fp) = match (
                et.strip_prefix('"').and_then(|s| s.strip_suffix('"')),
                ft.strip_prefix('"').and_then(|s| s.strip_suffix('"')),
            ) {
                (Some(a), Some(b)) => (a, b),
                _ => (*et, *ft),
            };
            match (parse_r_float(ep), parse_r_float(fp)) {
                (Some(a), Some(b)) if a.is_finite() && b.is_finite() => {
                    let diff = (a - b).abs();
                    let scale = a.abs().max(b.abs());
                    if diff > abs_tol && diff > rel_tol * scale {
                        return Err(format!(
                            "line {}: numeric token {et} vs {ft} exceeds tol (diff={diff:.3e}, scale={scale:.3e})\n  exact: {el}\n  fast:  {fl}",
                            lineno + 1
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "line {}: non-numeric mismatch {et:?} vs {ft:?}\n  exact: {el}\n  fast:  {fl}",
                        lineno + 1
                    ));
                }
            }
        }
    }
    Ok(())
}

fn collect_ratcheted(root: &Path, suite: &str, subdir: &str) -> Vec<String> {
    let pass_dir = root.join(suite).join("passing-rt").join(subdir);
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&pass_dir) else { return out };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if let Some(stem) = s.strip_suffix(".pass") {
            let rel = format!("{suite}/{subdir}/{stem}");
            if root.join(&rel).exists() {
                out.push(rel);
            }
        }
    }
    out.sort();
    out
}

fn run_script(bin: &Path, root: &Path, rel: &str, policy: &str) -> Output {
    let script = root.join(rel);
    rt_cmd(bin, policy)
        .current_dir(script.parent().expect("script parent dir"))
        .arg("--slave")
        .arg("-f")
        .arg(&script)
        .output()
        .unwrap_or_else(|e| panic!("running {rel} under {policy}: {e}"))
}

fn oracle_paths(root: &Path, rel: &str) -> (PathBuf, PathBuf, PathBuf) {
    let (suite, rest) = rel
        .strip_prefix("tests/r/")
        .map(|r| ("tests/r/R-4.6.2", r))
        .or_else(|| rel.strip_prefix("tests/rt/").map(|r| ("tests/rt/R-4.6.2", r)))
        .unwrap_or_else(|| panic!("unexpected suite path {rel}"));
    let base = root.join(suite).join(rest);
    (
        PathBuf::from(format!("{}out", base.display())),
        PathBuf::from(format!("{}err", base.display())),
        PathBuf::from(format!("{}status", base.display())),
    )
}

#[test]
fn fast_mode_conformance_cases_within_tolerance() {
    // Under GC torture / observation wrapper passes (`scripts/rt-ci.py`), skip
    // this ~100-subprocess conformance sweep so those shards stay within their
    // time budgets; `fast_reduction_kernels_obey_ulp_bounds` still exercises
    // every fast-mode kernel in every wrapper mode.
    if ["ROBIGO_GCTORTURE", "ROBIGO_GC_MOVE", "ROBIGO_NO_INPLACE", "ROBIGO_MATERIALIZE", "ROBIGO_RETRY_TORTURE"]
        .into_iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0"))
    {
        return;
    }

    let bin = rt_bin();
    let root = repo_root();
    // Ensure the db tree exists once before spawning parallel runs.
    let _ = db_tree::ensure_db_tree(&bin);

    let mut cases = Vec::new();
    for (suite, sub) in
        [("tests/r", "vec"), ("tests/r", "linalg"), ("tests/r", "math"), ("tests/rt", "summary"), ("tests/rt", "arith")]
    {
        cases.extend(collect_ratcheted(&root, suite, sub));
    }
    for extra in [
        "tests/r/packages/stats-cov.R",
        "tests/r/packages/stats-cov-ldouble.R",
        "tests/rt/seq/seq-rep-cum.R",
        "tests/rt/jit/cache.R",
    ] {
        if root.join(extra).exists() && !cases.iter().any(|c| c == extra) {
            cases.push(extra.to_owned());
        }
    }
    assert!(cases.len() >= 80, "expected >= 80 numeric conformance cases, found {}", cases.len());

    let active: Vec<&String> = cases
        .iter()
        .filter(|rel| {
            !root.join(format!("{rel}.requires")).exists()
                && !root.join(format!("{rel}.locale")).exists()
                && !root.join(format!("{rel}.env")).exists()
                && !root.join(format!("{rel}.tzdir")).exists()
        })
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::<String>::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 6);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if idx >= active.len() {
                        break;
                    }
                    let rel = active[idx];
                    let (out_path, err_path, status_path) = oracle_paths(&root, rel);
                    let expected_out = std::fs::read_to_string(&out_path)
                        .unwrap_or_else(|e| panic!("reading {}: {e}", out_path.display()));
                    let expected_err = std::fs::read_to_string(&err_path)
                        .unwrap_or_else(|e| panic!("reading {}: {e}", err_path.display()));
                    let expected_status: i32 = std::fs::read_to_string(&status_path)
                        .unwrap_or_else(|e| panic!("reading {}: {e}", status_path.display()))
                        .trim()
                        .parse()
                        .unwrap_or_else(|e| panic!("parsing {}: {e}", status_path.display()));

                    let fast = run_script(&bin, &root, rel, "fast");
                    let actual_status = fast.status.code().unwrap_or(-1);
                    if actual_status != expected_status {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{rel}: exit status expected={expected_status} vs fast={actual_status}"));
                        continue;
                    }
                    let actual_err = String::from_utf8_lossy(&fast.stderr);
                    if actual_err.as_ref() != expected_err.as_str() {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{rel}: stderr differs:\n  oracle: {expected_err}\n  fast:   {actual_err}"));
                        continue;
                    }
                    if LDOUBLE_EXACT_ONLY_PROBES.contains(&rel.as_str()) {
                        continue;
                    }
                    let actual_out = String::from_utf8_lossy(&fast.stdout);
                    if let Err(msg) = tokens_match_within_tolerance(&expected_out, &actual_out, 1e-12, 1e-12) {
                        failures.lock().unwrap().push(format!("{rel}: {msg}"));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(
        failures.is_empty(),
        "fast-mode conformance tolerance failures ({} of {}):\n{}",
        failures.len(),
        active.len(),
        failures.join("\n\n")
    );
}
