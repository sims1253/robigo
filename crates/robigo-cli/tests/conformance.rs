//! Differential conformance tests against GNU R 4.6.2 for `robigo` (G3).
//!
//! Every `tests/rt/**/*.R` and ratcheted `tests/r/**/*.R` script is run with
//! the `robigo` binary and its stdout, stderr and exit status compared
//! byte-for-byte with GNU R 4.6.2's (`<suite>/R-4.6.2/`, ratchet column
//! `<suite>/passing-rt/`).
//!
//! Environment: as `robigo_conformance` documents (ROBIGO_CONF_FILTER,
//! ROBIGO_CONF_DIFF, ROBIGO_CONF_UPDATE, ROBIGO_R_VERSION), plus
//!   ROBIGO_CONF_BIN=path        test this binary instead of cargo's
//!   ROBIGO_CONF_RESULTS=path    write the results of an unfiltered run in
//!                               scripts/corpus.py's result format (corpus
//!                               `conformance`), for the progress page

mod common;

use robigo_conformance as conf;
use std::path::{Path, PathBuf};

fn has_pcre2_pre_10_49(bin: &Path) -> bool {
    let mut cmd = common::command(bin);
    cmd.env("LC_ALL", "C.UTF-8").args([
        "--vanilla",
        "-e",
        "v <- strsplit(sub(' .*', '', extSoftVersion()[['PCRE']]), '.', fixed = TRUE)[[1]]; \
             cat(as.integer(v[1]) < 10L || (as.integer(v[1]) == 10L && as.integer(v[2]) < 49L))",
    ]);
    let out = conf::output_retrying(&mut cmd).expect("pcre2 probe");
    match (out.status.success(), out.stdout.as_slice()) {
        (true, b"TRUE") => true,
        (true, b"FALSE") => false,
        _ => panic!(
            "pcre2 probe failed (status={:?}, stdout={:?}, stderr={:?})",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        ),
    }
}

#[test]
fn conformance() {
    let root = common::root();
    let mut h = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&root, &mut h);
    let libs =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-rt-capi-{:016x}", std::hash::Hasher::finish(&h)));
    let st = std::process::Command::new(root.join("scripts/rt-capi-build.sh"))
        .arg(&libs)
        .status()
        .unwrap_or_else(|e| panic!("running scripts/rt-capi-build.sh: {e}"));
    assert!(st.success(), "scripts/rt-capi-build.sh {}: {st}", libs.display());

    let mut o = conf::Options::from_env(&conf::RT, common::robigo_bin()).unwrap_or_else(|e| panic!("{e}"));
    let checkout = common::ensure_db_tree(&o.bin);
    o.env.push(("ROBIGO_RT_CHECKOUT".into(), Some(checkout.clone().into())));
    o.env.push(("RT_CAPI_LIBS".into(), Some(libs.into())));
    // G3 retains BCODESXP bytecode natively (no feature gate).
    o.features.push("bytecode-fidelity");
    if has_pcre2_pre_10_49(&o.bin) {
        o.features.push("pcre2-pre-10-49");
    }
    o.results = std::env::var_os("ROBIGO_CONF_RESULTS").map(PathBuf::from);
    conf::run(&root, &conf::RT, &o).unwrap_or_else(|e| panic!("{e}"));
}

/// Native JIT (`ROBIGO_JIT=1`, default) and bytecode VM (`ROBIGO_JIT=0`) must
/// produce identical output on control-flow, arithmetic, and benchmark scripts.
#[test]
fn compiled_matches_interpreted() {
    let root = common::root();
    let bin = common::robigo_bin();
    let checkout = common::ensure_db_tree(&bin);
    let mut scripts: Vec<PathBuf> = ["tests/r/jit", "tests/r/basics"]
        .into_iter()
        .flat_map(|dir| conf::scripts(&root.join(dir), &["bytecode-fidelity"]))
        .collect();
    scripts.push(root.join("benchmarks/suite/nbody.R"));
    assert!(
        scripts.len() > 1,
        "expected scripts under tests/r/jit and tests/r/basics beyond benchmarks/suite/nbody.R, got {} script(s)",
        scripts.len()
    );
    let run = |script: &Path, jit: &str| {
        let mut cmd = conf::command(&bin, script);
        common::isolate(&mut cmd);
        let out = cmd.env("ROBIGO_RT_CHECKOUT", &checkout).env("ROBIGO_JIT", jit).output().expect("spawn robigo");
        (out.stdout, out.stderr, out.status.code())
    };
    let mut bad = Vec::new();
    for s in &scripts {
        let vm = run(s, "0");
        let jit = run(s, "1");
        if jit != vm {
            bad.push(s.strip_prefix(&root).unwrap().display().to_string());
        }
    }
    assert!(bad.is_empty(), "JIT=1 and JIT=0 differ for: {:?}", bad);
}
