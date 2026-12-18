//! V3's crosscheck on base's installed code (`ROBIGO_BC_CROSSCHECK`, CI's
//! rdb step; docs/ledger/g3/2026-11-17-v3-bcodesxp-ir.md): every closure of
//! GNU R 4.6.2's own base.rdb (the oracle image's, `ROBIGO_ORACLE_LIBRARY`,
//! which `scripts/rt-rdb-roundtrip.sh` and CI's rdb-data job make; robigo-rt's
//! tests/rdb_roundtrip.rs reads the same data) compared with what the
//! from-source compiler makes of its source
//! ([`robigo_rt::compile::crosscheck_installed`]), reported. No closure may
//! differ unexpectedly, and at least [`CROSSCHECK_COMPARED`] are compared (a
//! setup that skipped them would pass empty).
//!
//! The session has base started GNU R's way (`common::booted`: base's
//! database tree of cargo's robigo-rt), every binding forced: GNU R compiled
//! base's installed code with all of base defined (makebasedb.R), so the
//! compile decides on base's definitions as cmp.R did (a simple `.Internal`
//! wrapper's, a binding's kind). A definition robigo-rt cannot evaluate yet
//! stays a promise, and the compile that needs it is skipped. (rdb_roundtrip's
//! translation test keeps its session without base: there a missing
//! primitive is a gap it counts, not a stub that hides it.)

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![cfg(all(target_os = "linux", not(miri)))]

mod common;
#[path = "../../robigo-rt/tests/common/rdb.rs"]
mod rdb;

use common::*;
use rdb::{exit_message, get_namespace, in_hook, inflate_record, rdx_records};
use robigo_rt::serialize::unserialize_bytes;
use robigo_rtcore::{Locale, Ref, View};

/// At least this many closures are read from base.rdb.
const CROSSCHECK_CLOSURES: usize = 1000;

/// At least this many of base.rdb's closures are compared (Same or
/// Expected).
const CROSSCHECK_COMPARED: usize = 1100;

/// At most this many of base.rdb's closures are skipped (their compile would
/// force a binding the forcing pass left a promise) or untranslated. The
/// forcing pass swallows each binding's error, so a regression there turns
/// would-be differences into skips: these bounds make it fail loudly. Lower
/// them as the counts fall.
const CROSSCHECK_SKIPPED: usize = 6;
const CROSSCHECK_UNTRANSLATED: usize = 0;

#[test]
fn oracle_base_closures_crosscheck() {
    let Some(lib) = std::env::var_os("ROBIGO_ORACLE_LIBRARY") else {
        eprintln!("ROBIGO_ORACLE_LIBRARY is not set: skipped (scripts/rt-rdb-roundtrip.sh sets it)");
        return;
    };
    if std::env::var_os("ROBIGO_BC_CROSSCHECK").is_none_or(|v| v.is_empty() || v == "0") {
        eprintln!("ROBIGO_BC_CROSSCHECK is off (unset, empty or 0): skipped");
        return;
    }
    booted(|| crosscheck(&std::path::PathBuf::from(lib).join("base").join("R")));
}

fn crosscheck(dir: &std::path::Path) {
    let read = |ext: &str| {
        let f = dir.join(format!("base.{ext}"));
        std::fs::read(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()))
    };
    let (rdb, rdx) = (read("rdb"), read("rdx"));
    let mut session = Session::jit();
    session.val(
        ".Internal(options(show.error.messages = FALSE))
         for (n in .Internal(ls(baseenv(), TRUE, FALSE)))
             tryCatch(.Internal(get(n, baseenv(), \"any\", FALSE)), error = function(e) NULL)",
    );
    let cx = session.cx();
    // the databases were written in the build's C locale (their headers
    // say "ANSI_X3.4-1968")
    cx.set_locale(Locale { utf8: false, collation: robigo_rtcore::Collation::C });
    robigo_rt::define_builtin(cx, "rdb_in_hook", in_hook, 1, 1);
    robigo_rt::define_builtin(cx, "..getNamespace", get_namespace, 1, 2);
    let mut closures = 0usize;
    let mut failures = Vec::new();
    let mut verdicts: std::collections::BTreeMap<String, usize> = Default::default();
    cx.scope(|cx, s| {
        let records = rdx_records(cx, "base", &rdx, rdb.len());
        let o = s.out(cx);
        let hin = o.root();
        let ex = s.out(cx);
        let exr = ex.root();
        robigo_rt::lower::parse(cx, "rdb_in_hook", ex).expect("parsing the hook's name");
        let e = s.root(cx, exr.bind(cx).as_vector::<Ref<'_>>().expect("parse() gives an expression").get(0));
        let g = s.root(cx, cx.global_env());
        robigo_rt::eval(cx, e, g, o).expect("the hook");
        for (name, off, len) in &records {
            let data = inflate_record(&format!("base.rdb: {name}"), &rdb[*off..off + len]);
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let v = o.root();
                if let Err(e) = unserialize_bytes(cx, data, Some(hin), o) {
                    failures.push(format!("{name}: unserialize: {}", exit_message(cx, e)));
                    return;
                }
                if !matches!(v.bind(cx).view(), View::Closure(_)) {
                    return;
                }
                closures += 1;
                match robigo_rt::compile::crosscheck_installed(cx, v) {
                    Ok(Some(c)) => {
                        let verdict = match c {
                            robigo_rt::compile::Verdict::Same => "Same",
                            robigo_rt::compile::Verdict::Expected => "Expected",
                            robigo_rt::compile::Verdict::Unexpected => "Unexpected",
                            robigo_rt::compile::Verdict::Skipped => "Skipped",
                            robigo_rt::compile::Verdict::Untranslated => "Untranslated",
                            robigo_rt::compile::Verdict::Malformed => "Malformed",
                        };
                        *verdicts.entry(verdict.to_owned()).or_default() += 1;
                    }
                    Ok(None) => *verdicts.entry("no byte code".to_owned()).or_default() += 1,
                    Err(e) => failures.push(format!("{name}: {}", exit_message(cx, e))),
                }
            });
        }
    });
    let n = |v: &str| verdicts.get(v).copied().unwrap_or(0);
    // (the verdicts' counts, printed whether the test passes or not)
    println!("base.rdb crosscheck: {closures} closures, {} failure(s); {verdicts:?}", failures.len());
    assert!(closures >= CROSSCHECK_CLOSURES, "{closures} closures, fewer than {CROSSCHECK_CLOSURES}");
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(n("Unexpected"), 0, "unexpected differences (the report has them): {verdicts:?}");
    // GNU R's compiler's code is never malformed: a refusal is a
    // translator bug (#976's checks are stricter than the code they check)
    assert_eq!(n("Malformed"), 0, "byte code refused as malformed: {verdicts:?}");
    let compared = n("Same") + n("Expected");
    assert!(compared >= CROSSCHECK_COMPARED, "{compared} compared, fewer than {CROSSCHECK_COMPARED}: {verdicts:?}");
    for (v, most) in [("Skipped", CROSSCHECK_SKIPPED), ("Untranslated", CROSSCHECK_UNTRANSLATED)] {
        assert!(n(v) <= most, "more than {most} {v}: {verdicts:?}");
    }
}
