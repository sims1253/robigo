//! Differential conformance against GNU R, for both runtimes.
//!
//! A case is an R script. It runs under a runtime's binary and passes when
//! its stdout, stderr and exit status equal, byte for byte, what GNU R
//! recorded for it (`scripts/regen-expected.sh`). Which recording is used
//! depends on the GNU R version (docs/verification.md, "Oracles"):
//! 4.5.0's sit beside each script, every other version's mirror the suite
//! under `<suite>/R-<version>/`.
//!
//! A [`Column`] is one runtime's view of the cases: the GNU R version it is
//! gated on, the suites it runs and its ratchet (docs/g3.md L1, §14.3). The
//! old runtime ([`OLD`]) is gated on 4.5.0 and ratchets `tests/r` into
//! `tests/r/passing/`; G3's runtime ([`RT`]) is gated on 4.6.2 and ratchets
//! into `passing-rt/` beside each suite's `passing/`. The two columns never
//! touch the same marker.
//!
//! The ratchet is one empty marker file per case,
//! `<suite>/<ratchet>/<script relative to the suite>.pass`, so two branches
//! that ratchet different cases add different files. A marked case that
//! fails fails the run. Markers are only ever added, by `ROBIGO_CONF_UPDATE`
//! in a gated run, and never removed by the runner.
//!
//! Environment ([`Options::from_env`]):
//!   ROBIGO_CONF_FILTER=substr   only run cases whose path contains it
//!   ROBIGO_CONF_SKIP=a,b        do not run these cases (ids, as
//!                               ROBIGO_CONF_TIMEOUTS names them): a step
//!                               that runs the slice in a mode some cases do
//!                               not finish in names them (scripts/rt-ci.py)
//!   ROBIGO_CONF_REQUIRE=file    a file of case ids (repository-relative
//!                               paths, one per line; blank lines and `#`
//!                               comments skipped) that must pass in this
//!                               run, as marked ones do: a step that runs
//!                               the slice in a mode some unmarked cases
//!                               pass only in names them (scripts/rt-ci.py,
//!                               the JIT's compiles by cmp.R). Each must be
//!                               a case that runs (not filtered out, not
//!                               skipped; in a suite run only for its
//!                               marked cases, marked, or the run a
//!                               ROBIGO_CONF_SWEEP one); the file must name
//!                               at least one; only a gated run takes it
//!   ROBIGO_CONF_DIFF=1          print diffs for failures
//!   ROBIGO_CONF_UPDATE=1        add markers for passing cases (gated runs)
//!   ROBIGO_CONF_SWEEP=1         also run the suites a column runs only for
//!                               its marked cases (`RT`'s `tests/r`), to see
//!                               which pass
//!   ROBIGO_CONF_JOBS=n          cases run at once (default 2, for a cargo
//!                               test that shares the machine with other
//!                               test binaries; scripts/rt-ci.py's
//!                               conformance steps run alone and use
//!                               every CPU)
//!   ROBIGO_CONF_SLOTS_DIR=dir   a machine-wide pool of case slots shared by
//!                               every run that names the same directory
//!                               (scripts/rt-ci.py sets it for local runs:
//!                               several checkouts' gates at once): a case
//!                               takes a slot, a lock on one of
//!                               `dir/slot-<i>`, before its process starts
//!                               and holds it until the process ends, and its
//!                               time limit counts from its start, not from
//!                               the wait. Off when unset (CI: one run per
//!                               runner)
//!   ROBIGO_CONF_SLOTS=n         the pool's size (default: the machine's
//!                               parallelism)
//!   ROBIGO_CONF_TIMEOUT=secs    how long one case may run (default 20: a
//!                               collector mode, gctorture or the moving
//!                               collector, needs longer)
//!   ROBIGO_CONF_TIMEOUTS=CASE=SECS,...
//!                               a longer timeout for the named cases
//!                               (repository-relative paths), each of which
//!                               must exist: scripts/rt-ci.py's table of
//!                               cases a collector mode makes too slow
//!   ROBIGO_CONF_TIMES_REPORT=file
//!                               write each case's wall time there, one
//!                               line per case run (`secs limit status
//!                               case`, slowest first, tab-separated), even
//!                               when the run fails: scripts/rt-ci.py's
//!                               conformance steps list the cases over half
//!                               their limit from it. Off when unset or
//!                               empty; its directory is made if missing
//!   ROBIGO_R_VERSION=4.6.2      compare with that GNU R version's
//!                               recordings (default: the column's gated
//!                               version); a run against another version
//!                               only reports: it checks no marker and
//!                               refuses ROBIGO_CONF_UPDATE
//!   ROBIGO_NO_INPLACE=1,        robigo-rt's observation modes (docs/g3.md
//!   ROBIGO_MATERIALIZE=1        §15.3 E5, §16), passed on to the binary:
//!                               the cases whose recording depends on what
//!                               the mode changes (their `.requires` names
//!                               `inplace-identity` or `promise-identity`),
//!                               and under ROBIGO_NO_INPLACE=1 those whose
//!                               loops it makes too slow (`inplace-speed`),
//!                               are not run, and ROBIGO_CONF_UPDATE is
//!                               refused
//!   ROBIGO_GCTORTURE=1          a collection at every allocation (with or
//!                               without ROBIGO_GC_MOVE), passed on to the
//!                               binary: the cases whose `.requires` names
//!                               `volume` or `collection-schedule` are not
//!                               run
//!   ROBIGO_CONF_WITHHOLD=tag,...
//!                               features of KNOWN_FEATURES the lane's
//!                               binary lacks though the harness or the
//!                               caller would assume them (`glibc-locpath`
//!                               for a wasm32 binary run by the linux-gnu
//!                               harness): the cases whose `.requires` names
//!                               one are not run; an unknown name is an error
//! The binary and the results file are the caller's (each test names its
//! own variables), so one `cargo test --workspace` can run both columns.

#![deny(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// Rebuild when another checkout built this crate last (.cargo/config.toml).
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

/// `scripts/oracle-versions`: the pinned GNU R versions, the one list the
/// scripts read too.
const PINS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/oracle-versions"));

/// Why [`pin_in`] found no pin.
#[derive(Debug, PartialEq, Eq)]
enum PinError {
    /// A line that is not empty, a comment or `NAME=X.Y.Z`.
    Format,
    /// Two lines with the same `NAME`.
    Twice,
    /// No line pins the name.
    Missing,
}

/// The version `name=` pins in `text`, which has scripts/oracle-versions'
/// format (its header): LF lines, each empty, a comment (`#` first) or
/// `NAME=X.Y.Z` (`NAME` lowercase ASCII letters, `X`, `Y` and `Z` digits,
/// no spaces), each `NAME` once. The whole text is checked.
const fn pin_in<'a>(text: &'a str, name: &str) -> Result<&'a str, PinError> {
    let (t, n) = (text.as_bytes(), name.as_bytes());
    let mut found = None;
    let mut i = 0;
    while i < t.len() {
        let mut end = i;
        while end < t.len() && t[end] != b'\n' {
            end += 1;
        }
        if end > i && t[i] != b'#' {
            let eq = name_end(t, i, end);
            if eq == i || eq == end || t[eq] != b'=' || !is_version(t, eq + 1, end) {
                return Err(PinError::Format);
            }
            // a later line with this NAME
            let mut k = end + 1;
            while k < t.len() {
                let mut e = k;
                while e < t.len() && t[e] != b'\n' {
                    e += 1;
                }
                if name_end(t, k, e) - k == eq - i && e > k + eq - i && t[k + eq - i] == b'=' && same(t, i, k, eq - i) {
                    return Err(PinError::Twice);
                }
                k = e + 1;
            }
            if eq - i == n.len() && same_at(t, i, n) {
                let v = t.split_at(end).0.split_at(eq + 1).1;
                // a const fn has no unwrap; the Err arm cannot happen:
                // is_version found only ASCII digits and dots in v
                found = match std::str::from_utf8(v) {
                    Ok(v) => Some(v),
                    Err(_) => return Err(PinError::Format),
                };
            }
        }
        i = end + 1;
    }
    match found {
        Some(v) => Ok(v),
        None => Err(PinError::Missing),
    }
}

/// The end of the lowercase letters from `i` (at most `end`).
const fn name_end(t: &[u8], mut i: usize, end: usize) -> usize {
    while i < end && t[i].is_ascii_lowercase() {
        i += 1;
    }
    i
}

/// `t[a..a+len] == t[b..b+len]`.
const fn same(t: &[u8], a: usize, b: usize, len: usize) -> bool {
    let mut j = 0;
    while j < len {
        if t[a + j] != t[b + j] {
            return false;
        }
        j += 1;
    }
    true
}

/// `t[i..]` starts with `n`.
const fn same_at(t: &[u8], i: usize, n: &[u8]) -> bool {
    let mut j = 0;
    while j < n.len() {
        if i + j >= t.len() || t[i + j] != n[j] {
            return false;
        }
        j += 1;
    }
    true
}

/// `t[start..end]` is `X.Y.Z`, three runs of digits.
const fn is_version(t: &[u8], start: usize, end: usize) -> bool {
    let (mut i, mut parts) = (start, 0);
    while parts < 3 {
        let from = i;
        while i < end && t[i].is_ascii_digit() {
            i += 1;
        }
        if i == from {
            return false;
        }
        parts += 1;
        if parts < 3 {
            if i == end || t[i] != b'.' {
                return false;
            }
            i += 1;
        }
    }
    i == end
}

/// The version `NAME=` pins in [`PINS`], read when this crate compiles: a
/// malformed file, a missing pin or a name given twice does not build.
macro_rules! pin {
    ($name:literal) => {
        match pin_in(PINS, $name) {
            Ok(v) => v,
            Err(PinError::Format) => panic!(concat!(
                "scripts/oracle-versions (reading ",
                $name,
                "=): a line that is not NAME=X.Y.Z, a # comment or empty"
            )),
            Err(PinError::Twice) => {
                panic!(concat!("scripts/oracle-versions (reading ", $name, "=): a NAME on two lines"))
            }
            Err(PinError::Missing) => panic!(concat!("scripts/oracle-versions: no ", $name, "= line")),
        }
    };
}

/// The GNU R version the old runtime is gated on (`gated` in
/// scripts/oracle-versions). Its recordings sit beside each script; every
/// other version's under `<suite>/R-<version>/`.
pub const GATED_R_VERSION: &str = pin!("gated");

/// The GNU R version `robigo-rt` is gated on (docs/g3.md L3; `rt` in
/// scripts/oracle-versions), the only version that records `tests/rt`.
pub const RT_R_VERSION: &str = pin!("rt");

#[cfg(test)]
mod pin_tests {
    use super::{PinError, pin_in};

    #[test]
    fn reads_the_format_of_the_file_header() {
        let t = "# rt=9.9.9 in a comment\n\ngated=4.5.0\nrt=4.6.2\n";
        assert_eq!(pin_in(t, "gated"), Ok("4.5.0"));
        assert_eq!(pin_in(t, "rt"), Ok("4.6.2"));
        assert_eq!(pin_in("rt=4.6.2", "rt"), Ok("4.6.2"));
        assert_eq!(pin_in(t, "r"), Err(PinError::Missing));
        assert_eq!(pin_in(t, "other"), Err(PinError::Missing));
    }

    #[test]
    fn refuses_what_the_format_does_not_allow() {
        for bad in [
            "rt=4.6.2\r\n",
            "rt = 4.6.2\n",
            " rt=4.6.2\n",
            "rt=4.6\n",
            "rt=4.6.2.1\n",
            "rt=4.6.o\n",
            "rt=v4.6.2\n",
            "rt=\n",
            "RT=4.6.2\n",
            "rt\n",
        ] {
            assert_eq!(pin_in(bad, "rt"), Err(PinError::Format), "{bad:?}");
        }
        assert_eq!(pin_in("rt=4.6.2\ngated=4.5.0\nrt=4.6.3\n", "gated"), Err(PinError::Twice));
        assert_eq!(pin_in("gated=4.5.0\ngated=4.5.0\n", "rt"), Err(PinError::Twice));
        assert_eq!(pin_in("rt=4.6.2\nrtx=4.6.3\n", "rt"), Ok("4.6.2"));
        // the whole text is read: a last line without its newline, a bad
        // line after the pin
        assert_eq!(pin_in("gated=4.5.0\ngated=4.5.0", "rt"), Err(PinError::Twice));
        assert_eq!(pin_in("rt=4.6.2\nrt = 4.6.3\n", "rt"), Err(PinError::Format));
    }
}

/// Which of a suite's cases a column runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cases {
    /// Every case: failures are reported, passes can be ratcheted.
    All,
    /// Only the cases the column's ratchet marks, so the ratchet holds
    /// without running a suite the runtime mostly fails; `ROBIGO_CONF_SWEEP`
    /// runs the rest.
    Marked,
}

/// A directory of cases, relative to the repository.
#[derive(Debug)]
pub struct Suite {
    pub dir: &'static str,
    pub cases: Cases,
}

/// One runtime's ratchet column.
#[derive(Debug)]
pub struct Column {
    /// The binary's name, for messages.
    pub runtime: &'static str,
    /// The GNU R version whose recordings the ratchet holds.
    pub gated: &'static str,
    /// The ratchet's directory name inside each suite.
    pub ratchet: &'static str,
    pub suites: &'static [Suite],
    /// The `corpus` of the results file (`Options::results`).
    pub corpus: &'static str,
    /// A single-list ratchet still read beside the markers (repository
    /// relative), while branches migrate (`scripts/ratchet.py migrate`).
    pub legacy_list: Option<&'static str>,
    /// An environment variable under which the binary prints, on stderr
    /// at startup, what of base it does not run: that record goes with
    /// each failing case, which may fail for it (robigo-rt: how many of
    /// names.c's entries it binds as not implemented yet).
    pub boot_record: Option<&'static str>,
    /// Environment variables each case's child runs without: robigo-rt
    /// ignores an inherited `R_HOME` (GNU R's) with GNU R's warning on
    /// stdout, which every compared output would carry. They seed
    /// [`Options::env`] ([`Column::case_env`]), the one place a case's
    /// environment changes.
    pub env_remove: &'static [&'static str],
}

impl Column {
    /// [`Options::env`]'s start: the column's [`Column::env_remove`].
    pub fn case_env(&self) -> Vec<(OsString, Option<OsString>)> {
        self.env_remove.iter().map(|v| (OsString::from(v), None)).collect()
    }
}

/// The old runtime, `robigo`: `tests/r` against GNU R 4.5.0.
pub const OLD: Column = Column {
    runtime: "robigo",
    gated: GATED_R_VERSION,
    ratchet: "passing",
    suites: &[Suite { dir: "tests/r", cases: Cases::All }],
    corpus: "conformance",
    legacy_list: Some("tests/r/passing.txt"),
    boot_record: None,
    env_remove: &[],
};

/// G3's runtime, `robigo-rt`: its own cases in `tests/rt`, and the cases
/// of `tests/r` it has ratcheted, against GNU R 4.6.2.
pub const RT: Column = Column {
    runtime: "robigo-rt",
    gated: RT_R_VERSION,
    ratchet: "passing-rt",
    suites: &[Suite { dir: "tests/rt", cases: Cases::All }, Suite { dir: "tests/r", cases: Cases::Marked }],
    corpus: "conformance-rt",
    legacy_list: None,
    boot_record: Some("ROBIGO_BOOT_VERBOSE"),
    env_remove: &["R_HOME"],
};

/// The feature requirements a `.requires` sidecar may name:
/// `bytecode-fidelity`, and the production identities the observation
/// modes give up. `inplace-identity`: the recording depends on objects
/// being written in place (REFCNT and `inspect` fields, `tracemem`, a
/// deliberate alias mutation), so the case does not run under
/// `ROBIGO_NO_INPLACE=1`. `promise-identity`: it depends on arguments not
/// being PROMSXPs from the start (their REFCNT, `inspect` fields), so it
/// does not run under `ROBIGO_MATERIALIZE=1`. `volume`: it makes so many
/// allocations that a collection at each (`ROBIGO_GCTORTURE=1`, whose
/// cost is allocations times the heap) or at each build (retry torture,
/// `ROBIGO_RETRY_TORTURE=1`) does not finish it in the case timeout, so it
/// does not run under either; a smaller case covers its paths there.
/// `inplace-speed`: a loop of replacements on a large object, each written
/// in place: under `ROBIGO_NO_INPLACE=1` every write copies its target, so
/// the loop is quadratic and does not finish in the case timeout, though
/// its values do not change; the case does not run there.
/// `r-home-tools`: it loads tools' native code from the
/// binary's `R_HOME` tree (`library/tools/libs/tools.so`, which
/// `scripts/rt-home.sh` builds), so it runs where the caller found that
/// tree, its stamp and the file (robigo-rtapi's conformance test).
/// `collection-schedule`: the recording depends on where collections
/// happen (a `gcinfo(TRUE)` report on stderr), so the case does not run
/// under gctorture, which collects at every allocation, or under retry
/// torture (`ROBIGO_RETRY_TORTURE=1`), which collects at every build.
/// `default-vsize`: the recording depends on GNU R's default vector heap
/// sizes (how far from its limit a heap starts), so the case does not run
/// where `R_VSIZE` or `R_MAX_VSIZE` sets them (rt-ci's small vector limit).
/// `address-identity`: the recording compares raw object addresses printed
/// by `.Internal(inspect())` across allocations, so the case does not run
/// under a moving collector (`ROBIGO_GC_MOVE`).
/// `arch-x86_64`, `arch-aarch64`: the case's subject is the platform's
/// identity (`R.version`'s platform and arch), which GNU R reports
/// honestly, so it runs only on the architecture it was recorded on. The
/// one platform condition a case may carry: every other output is the same
/// on every target (#1192).
/// `pcre2-pre-10-49`: the recording checks PCRE2 compile `erroffset` slices
/// recorded on PCRE2 10.42 (Ubuntu 24.04); PCRE2 10.49 (`pcre2#549`)
/// shifted `ERR9`/`ERR22` offsets from `FAILED_BACK` to `FAILED`.
/// `glibc-locpath`: the case runs under a locale the machine need not have
/// (its `.locale`, e.g. en_US.UTF-8), which `scripts/locale-path.sh` makes
/// from glibc's C.UTF-8 for `LOCPATH` ([`command`]); it runs where the
/// binary under test is a linux-gnu one, which the harness takes its own
/// target to mean unless the lane withholds the tag
/// (`ROBIGO_CONF_WITHHOLD`).
pub const KNOWN_FEATURES: &[&str] = &[
    "address-identity",
    "arch-aarch64",
    "arch-x86_64",
    "bytecode-fidelity",
    "collection-schedule",
    "default-vsize",
    "glibc-locpath",
    "inplace-identity",
    "inplace-speed",
    "pcre2-pre-10-49",
    "promise-identity",
    "r-home-tools",
    "volume",
];

/// The production identities the environment's observation modes keep
/// ([`KNOWN_FEATURES`]), `volume` unless gctorture or retry torture is on,
/// `collection-schedule` unless gctorture or retry torture is, and
/// `default-vsize` unless the environment sets the vector heap's sizes,
/// `glibc-locpath` when the harness is a linux-gnu one (a lane whose binary
/// under test has no glibc locales withholds it: [`run`] honours
/// `ROBIGO_CONF_WITHHOLD`); and whether an observation mode is on.
pub fn identity_features() -> (Vec<&'static str>, bool) {
    identity_features_in(|name| std::env::var_os(name))
}

/// [`identity_features`] with `get` for the environment's variables.
fn identity_features_in(get: impl Fn(&str) -> Option<OsString>) -> (Vec<&'static str>, bool) {
    let on = |name: &str| get(name).is_some_and(|v| v == "1");
    let (inplace, materialize) = (on("ROBIGO_NO_INPLACE"), on("ROBIGO_MATERIALIZE"));
    let mut f = Vec::new();
    if !inplace {
        f.push("inplace-identity");
        f.push("inplace-speed");
    }
    if !materialize {
        f.push("promise-identity");
    }
    // (each collects so often that a case of many allocations outlasts the
    // case timeout: gctorture at every allocation, retry torture at every
    // build's refused first attempt)
    if !on("ROBIGO_GCTORTURE") && !on("ROBIGO_RETRY_TORTURE") {
        f.push("volume");
    }
    // both make collections GNU R's run does not have: gctorture at every
    // allocation, retry torture at every build's refused first attempt
    if !on("ROBIGO_GCTORTURE") && !on("ROBIGO_RETRY_TORTURE") {
        f.push("collection-schedule");
    }
    if get("R_VSIZE").is_none() && get("R_MAX_VSIZE").is_none() {
        f.push("default-vsize");
    }
    // (std::env::var's read: a non-UTF-8 value counts as unset, as the
    // runtime's mover reads it, robigo-heap gc/mover.rs policy_from_env)
    if get("ROBIGO_GC_MOVE").and_then(|v| v.into_string().ok()).is_none_or(|v| v.is_empty() || v == "0") {
        f.push("address-identity");
    }
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        f.push("glibc-locpath");
    }
    (f, inplace || materialize)
}

/// `features` less the ones `withhold` (`ROBIGO_CONF_WITHHOLD`'s value:
/// names separated by commas or spaces) names: a lane whose binary under
/// test lacks a feature the harness would assume. A name that is no
/// feature of [`KNOWN_FEATURES`] is an error.
fn withhold(features: &[&'static str], withhold: &str) -> Result<Vec<&'static str>, String> {
    let mut f = features.to_vec();
    for w in withhold.split([',', ' ']).filter(|w| !w.is_empty()) {
        if !KNOWN_FEATURES.contains(&w) {
            return Err(format!("ROBIGO_CONF_WITHHOLD names {w}, which is no conformance feature"));
        }
        f.retain(|x| *x != w);
    }
    Ok(f)
}

/// The architecture feature of the build under test ([`KNOWN_FEATURES`]):
/// the conformance runner and the binary it tests are built for the same
/// target.
const ARCH_FEATURE: Option<&str> = if cfg!(target_arch = "x86_64") {
    Some("arch-x86_64")
} else if cfg!(target_arch = "aarch64") {
    Some("arch-aarch64")
} else {
    None
};

/// How long one case may run unless `ROBIGO_CONF_TIMEOUT` says otherwise.
const TIMEOUT: Duration = Duration::from_secs(20);

/// One run's settings.
#[derive(Debug, Clone)]
pub struct Options {
    /// The binary under test.
    pub bin: PathBuf,
    /// The GNU R version whose recordings to compare with.
    pub version: String,
    pub filter: Option<String>,
    pub diff: bool,
    pub update: bool,
    pub sweep: bool,
    /// The features of `KNOWN_FEATURES` the build under test has.
    pub features: Vec<&'static str>,
    /// Where an unfiltered run writes its results, in scripts/corpus.py's
    /// result format.
    pub results: Option<PathBuf>,
    pub jobs: usize,
    /// How long one case may run.
    pub timeout: Duration,
    /// Cases that may run longer than `timeout` (`ROBIGO_CONF_TIMEOUTS`):
    /// repository-relative path -> timeout.
    pub case_timeouts: BTreeMap<String, Duration>,
    /// Cases not run (`ROBIGO_CONF_SKIP`): repository-relative paths.
    pub skip: BTreeSet<String>,
    /// The ids of the cases that must pass in this run, marked or not
    /// (`ROBIGO_CONF_REQUIRE`'s file).
    pub require: BTreeSet<String>,
    /// Where to write each case's wall time (`ROBIGO_CONF_TIMES_REPORT`).
    pub times: Option<PathBuf>,
    /// The machine-wide pool of case slots (`ROBIGO_CONF_SLOTS_DIR`, sized
    /// `ROBIGO_CONF_SLOTS`): its directory and size, or none.
    pub slots: Option<(PathBuf, usize)>,
    /// Changes to each case's environment, after [`command`]'s: a variable
    /// set (`Some`) or removed (`None`). The runner's own environment is
    /// left alone, so a test sets these instead of `std::env::set_var`.
    pub env: Vec<(OsString, Option<OsString>)>,
}

/// `ROBIGO_CONF_TIMEOUTS`'s value: `CASE=SECS` pairs, comma-separated.
pub fn parse_case_timeouts(v: &str) -> Result<BTreeMap<String, Duration>, String> {
    let mut out = BTreeMap::new();
    for item in v.split(',').filter(|i| !i.trim().is_empty()) {
        let (case, secs) =
            item.rsplit_once('=').ok_or_else(|| format!("ROBIGO_CONF_TIMEOUTS: {item:?} is not CASE=SECS"))?;
        let secs: u64 =
            secs.trim().parse().map_err(|_| format!("ROBIGO_CONF_TIMEOUTS: {secs:?} is not a number of seconds"))?;
        if out.insert(case.trim().to_string(), Duration::from_secs(secs)).is_some() {
            return Err(format!("ROBIGO_CONF_TIMEOUTS names {case:?} twice"));
        }
    }
    Ok(out)
}

impl Options {
    /// The settings from the environment (the module documentation lists
    /// the variables), for `column` and `bin`.
    pub fn from_env(column: &Column, bin: PathBuf) -> Result<Options, String> {
        let flag = |name: &str| std::env::var_os(name).is_some();
        let filter = match std::env::var_os("ROBIGO_CONF_FILTER") {
            None => None,
            Some(f) => Some(f.into_string().map_err(|f| format!("ROBIGO_CONF_FILTER={f:?} is not UTF-8"))?),
        };
        let (mut features, mode) = identity_features();
        features.extend(ARCH_FEATURE);
        if mode && flag("ROBIGO_CONF_UPDATE") {
            return Err("ROBIGO_CONF_UPDATE in an observation mode (ROBIGO_NO_INPLACE, ROBIGO_MATERIALIZE): \
                        markers come from production runs"
                .into());
        }
        let timeout = match std::env::var("ROBIGO_CONF_TIMEOUT") {
            Err(_) => TIMEOUT,
            Ok(s) => Duration::from_secs(
                s.parse().map_err(|_| format!("ROBIGO_CONF_TIMEOUT={s:?} is not a number of seconds"))?,
            ),
        };
        let case_timeouts = match std::env::var("ROBIGO_CONF_TIMEOUTS") {
            Err(_) => BTreeMap::new(),
            Ok(s) => parse_case_timeouts(&s)?,
        };
        let skip = match std::env::var("ROBIGO_CONF_SKIP") {
            Err(_) => BTreeSet::new(),
            Ok(s) => s.split(',').map(str::trim).filter(|c| !c.is_empty()).map(String::from).collect(),
        };
        let require = match std::env::var_os("ROBIGO_CONF_REQUIRE").filter(|p| !p.is_empty()) {
            None => BTreeSet::new(),
            Some(p) => read_required(Path::new(&p))?,
        };
        let jobs = match std::env::var("ROBIGO_CONF_JOBS") {
            Err(_) => 2,
            Ok(s) => match s.parse::<usize>() {
                Ok(n) if n > 0 => n,
                _ => return Err(format!("ROBIGO_CONF_JOBS={s:?} is not a positive number")),
            },
        };
        Ok(Options {
            bin,
            version: r_version(std::env::var_os("ROBIGO_R_VERSION").as_deref(), column)?,
            filter,
            diff: flag("ROBIGO_CONF_DIFF"),
            update: flag("ROBIGO_CONF_UPDATE"),
            sweep: flag("ROBIGO_CONF_SWEEP"),
            features,
            results: None,
            jobs,
            timeout,
            case_timeouts,
            skip,
            require,
            times: std::env::var_os("ROBIGO_CONF_TIMES_REPORT").filter(|p| !p.is_empty()).map(PathBuf::from),
            slots: slots_from_env()?,
            env: column.case_env(),
        })
    }
}

/// `ROBIGO_CONF_TIMES_REPORT`'s file: one line per case run, slowest first,
/// `secs limit status case` tab-separated (secs to the tenth; the limit
/// the case ran under, in whole seconds; `pass` or `fail`), after a `#`
/// header line.
pub fn write_times(path: &Path, times: &[(Duration, String, bool)], o: &Options) {
    let mut rows: Vec<&(Duration, String, bool)> = times.iter().collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut text = String::from("# secs\tlimit\tstatus\tcase\n");
    for (d, id, passed) in rows {
        let limit = o.case_timeouts.get(id).copied().unwrap_or(o.timeout).as_secs();
        text.push_str(&format!("{:.1}\t{limit}\t{}\t{id}\n", d.as_secs_f64(), if *passed { "pass" } else { "fail" }));
    }
    // (made if missing, as write_results does: a lost report would read as
    // "no case over half its limit")
    // (its directory's error said, not only the write's "No such file")
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("ROBIGO_CONF_TIMES_REPORT: making {}: {e}", dir.display());
        return;
    }
    if let Err(e) = std::fs::write(path, text) {
        eprintln!("ROBIGO_CONF_TIMES_REPORT: writing {}: {e}", path.display());
    }
}

/// The GNU R version from `ROBIGO_R_VERSION`'s value, or the column's gated
/// version when unset. A value that is set but not a version is an error,
/// never the gated version: a run that silently checked the ratchet would
/// claim a comparison that was not asked for.
pub fn r_version(value: Option<&OsStr>, column: &Column) -> Result<String, String> {
    let Some(v) = value else { return Ok(column.gated.to_string()) };
    let v = v.to_str().ok_or_else(|| format!("ROBIGO_R_VERSION={v:?} is not UTF-8"))?;
    if v.is_empty() || !v.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return Err(format!("ROBIGO_R_VERSION={v:?} is not a version like 4.6.2"));
    }
    Ok(v.to_string())
}

/// Where `script`'s recording for GNU R `version` lives, without extension.
pub fn expected_base(root: &Path, suite: &str, script: &Path, version: &str) -> PathBuf {
    if version == GATED_R_VERSION {
        return script.with_extension("");
    }
    let dir = root.join(suite);
    let rel = script.strip_prefix(&dir).expect("a script inside its suite");
    dir.join(format!("R-{version}")).join(rel).with_extension("")
}

/// Whether the build has every feature `script`'s `.requires` sidecar
/// names. Requirements select the build that owns a fixture without
/// changing its oracle or removing its ratchet marker.
pub fn enabled(script: &Path, features: &[&str]) -> bool {
    requires(script).iter().all(|f| {
        assert!(KNOWN_FEATURES.contains(&f.as_str()), "unknown conformance feature requirement: {f}");
        features.contains(&f.as_str())
    })
}

/// Every enabled `*.R` under `dir`, sorted.
pub fn scripts(dir: &Path, features: &[&str]) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "R") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.retain(|p| enabled(p, features));
    out.sort();
    out
}

/// Ambient R start-up variables cleared before every conformance run and every
/// host-oracle recording (`scripts/regen-expected.sh` keeps the same list,
/// verified by `scripts/test-rt-ci.py`). A step or test that wants one of
/// these variables (e.g. `R_ENABLE_JIT=0`) sets it explicitly after calling
/// [`command`].
pub const STARTUP_VARS: &[&str] = &[
    "R_HOME",
    "R_ENVIRON",
    "R_ENVIRON_USER",
    "R_PROFILE",
    "R_PROFILE_USER",
    "R_LIBS",
    "R_LIBS_USER",
    "R_LIBS_SITE",
    "R_DEFAULT_PACKAGES",
    "R_SCRIPT_DEFAULT_PACKAGES",
    "R_HISTFILE",
    "R_HISTSIZE",
    "R_KEEP_PKG_SOURCE",
    "R_DEFAULT_SAVE_VERSION",
    "R_DEFAULT_SERIALIZE_VERSION",
    "R_TRANSLATIONS",
    "R_BATCH",
    "R_TESTS",
    "R_JIT_STRATEGY",
    "R_ENABLE_JIT",
    "R_MIN_JIT_SCORE",
    "R_DISABLE_BYTECODE",
    "R_COMPILE_PKGS",
    "_R_COMPILE_PKGS_",
    "R_COMPILER_OPTIMIZE",
    "R_COMPILER_SUPPRESS_ALL",
    "R_COMPILER_SUPPRESS_UNDEFINED",
    "R_COMPILER_SUPPRESS_NO_SUPER_ASSIGN_VAR",
    // `R CMD`'s forwarded `--numeric=` (cli.rs's NUMERIC_OPTION_VAR), an
    // option, not a mode: a step sets `ROBIGO_NUMERIC` instead
    "ROBIGO_NUMERIC_OPTION",
];

/// The command that runs `script` with `bin` as GNU R was recorded: base
/// packages only, `LANGUAGE=en`, `C.UTF-8`, UTC, in the script's directory.
/// A `.tzdir` sidecar names a directory relative to the script, which also
/// scripts/regen-expected.sh resolves before setting `TZDIR`; without one,
/// an inherited `TZDIR` is cleared. A `.locale` sidecar names the `LC_ALL`
/// the script runs under instead of `C.UTF-8` (regen-expected.sh records it
/// so too). A case whose `.requires` names `glibc-locpath` runs with
/// `LOCPATH` set to `scripts/locale-path.sh`'s directory (its en_US.UTF-8 is
/// glibc's C.UTF-8); every other case has an inherited `LOCPATH` cleared.
pub fn command(bin: &Path, script: &Path) -> Command {
    let mut command = Command::new(bin);
    command.arg("--vanilla").arg(script);
    for v in STARTUP_VARS {
        command.env_remove(v);
    }
    command.env("R_DEFAULT_PACKAGES", "NULL");
    command.env("LANGUAGE", "en").env("LC_ALL", "C.UTF-8").env("TZ", "UTC");
    command.env_remove("TZDIR");
    if requires(script).iter().any(|f| f == "glibc-locpath") {
        command.env("LOCPATH", locale_path());
    } else {
        command.env_remove("LOCPATH");
    }
    command.current_dir(script.parent().unwrap());
    let sidecar = script.with_extension("tzdir");
    match std::fs::read_to_string(&sidecar) {
        Ok(dir) => {
            let path = script.parent().unwrap().join(dir.trim()).canonicalize().expect("resolve .tzdir");
            assert!(path.is_dir(), ".tzdir must name a directory");
            command.env("TZDIR", path);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => panic!("read {}: {}", sidecar.display(), err),
    }
    let sidecar = script.with_extension("locale");
    match std::fs::read_to_string(&sidecar) {
        Ok(loc) => {
            command.env("LC_ALL", loc.trim());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => panic!("read {}: {}", sidecar.display(), err),
    }
    command
}

/// The tags of `script`'s `.requires` sidecar (none without one).
fn requires(script: &Path) -> Vec<String> {
    match std::fs::read_to_string(script.with_extension("requires")) {
        Ok(text) => text.split_whitespace().map(str::to_owned).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("read feature requirements: {e}"),
    }
}

/// `scripts/locale-path.sh`'s directory, made once a process (the script
/// fails, and so does this, where glibc has no C.UTF-8 locale directory).
fn locale_path() -> &'static Path {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/locale-path.sh");
        let out = Command::new(&script)
            .stderr(Stdio::inherit())
            .output()
            .unwrap_or_else(|e| panic!("run {}: {e}", script.display()));
        assert!(out.status.success(), "{}: {}", script.display(), out.status);
        let dir = PathBuf::from(String::from_utf8(out.stdout).expect("a UTF-8 path").trim_end());
        assert!(dir.join("en_US.UTF-8").is_dir(), "{}: no en_US.UTF-8 in {}", script.display(), dir.display());
        dir
    })
}

/// The ratchet of one suite: the repository-relative ids of the scripts
/// its markers name. A marker for a script that does not exist is an error
/// (a list entry naming no script used to require nothing, silently), and
/// so is any other file in the ratchet.
pub fn load_ratchet(root: &Path, column: &Column, suite: &str) -> Result<BTreeSet<String>, String> {
    fn markers(dir: &Path, rel: &Path, suite: &str, out: &mut BTreeSet<String>) -> Result<(), String> {
        let entries = std::fs::read_dir(dir).map_err(|e| format!("read {}: {}", dir.display(), e))?;
        for entry in entries {
            let path = entry.map_err(|e| format!("read {}: {}", dir.display(), e))?.path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let rel = rel.join(&name);
            if path.is_dir() {
                markers(&path, &rel, suite, out)?;
            } else {
                let Some(script) = name.strip_suffix(MARKER_SUFFIX) else {
                    return Err(format!(
                        "{}: not a ratchet marker (markers are named <script>{MARKER_SUFFIX})",
                        path.display()
                    ));
                };
                out.insert(format!("{}/{}", suite, rel.with_file_name(script).display()));
            }
        }
        Ok(())
    }
    let mut ids = BTreeSet::new();
    let dir = root.join(suite).join(column.ratchet);
    if dir.is_dir() {
        markers(&dir, Path::new(""), suite, &mut ids)?;
    }
    if let Some(legacy) = column.legacy_list.filter(|l| l.starts_with(&format!("{suite}/"))) {
        let legacy = root.join(legacy);
        match std::fs::read_to_string(&legacy) {
            Ok(text) => {
                ids.extend(text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with('#')))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("read {}: {}", legacy.display(), e)),
        }
    }
    for id in &ids {
        let script = root.join(id);
        if !script.is_file() {
            return Err(format!(
                "ratchet entry {:?} names a script that does not exist ({}); remove the marker",
                id,
                script.display()
            ));
        }
    }
    Ok(ids)
}

const MARKER_SUFFIX: &str = ".pass";

fn marker_path(root: &Path, column: &Column, suite: &str, id: &str) -> PathBuf {
    let rel = id.strip_prefix(&format!("{suite}/")).expect("an id inside its suite");
    root.join(suite).join(column.ratchet).join(format!("{rel}{MARKER_SUFFIX}"))
}

/// GNU R's recorded stdout, stderr and status for a case.
struct Recording {
    out: Vec<u8>,
    err: Vec<u8>,
    status: i32,
}

/// The recording at `base`, or why there is none. 4.5.0's (beside the
/// script) needs only `.Rout`: they predate the rule, and some have no
/// `.Rerr` or `.Rstatus`, which mean empty and 0. Another version's needs
/// all of `.Rout`, `.Rerr`, `.Rstatus` and `.Rsha`, the last naming the
/// script it was recorded from: a partial set is an interrupted recording
/// and a different hash a stale one, so neither is compared.
fn read_recording(base: &Path, script: &Path, version: &str) -> Result<Recording, String> {
    let read = |ext: &str| std::fs::read(format!("{}.{}", base.display(), ext)).ok();
    let status = |s: Vec<u8>| -> Result<i32, String> {
        String::from_utf8_lossy(&s).trim().parse().map_err(|_| format!("{}.Rstatus is not a status", base.display()))
    };
    if version == GATED_R_VERSION {
        let out = read("Rout").ok_or("not recorded")?;
        let status = read("Rstatus").map(status).transpose()?.unwrap_or(0);
        return Ok(Recording { out, err: read("Rerr").unwrap_or_default(), status });
    }
    let parts = ["Rout", "Rerr", "Rstatus", "Rsha"].map(read);
    let missing: Vec<&str> =
        ["Rout", "Rerr", "Rstatus", "Rsha"].iter().zip(&parts).filter(|(_, p)| p.is_none()).map(|(e, _)| *e).collect();
    if missing.len() == 4 {
        return Err("not recorded".into());
    }
    if !missing.is_empty() {
        return Err(format!("partly recorded (no .{})", missing.join(", .")));
    }
    let [Some(out), Some(err), Some(st), Some(sha)] = parts else { unreachable!() };
    let script_bytes = std::fs::read(script).map_err(|e| format!("read {}: {e}", script.display()))?;
    if String::from_utf8_lossy(&sha).trim() != sha256_hex(&script_bytes) {
        return Err("recorded from an older version of the script".into());
    }
    Ok(Recording { out, err, status: status(st)? })
}

/// One case's result.
#[derive(Debug)]
pub struct Outcome {
    /// The repository-relative path of the script.
    pub id: String,
    /// Why the selected version has no usable recording, if it has none.
    pub unrecorded: Option<String>,
    pub stdout_ok: bool,
    pub stderr_ok: bool,
    pub status_ok: bool,
    pub diff: String,
    /// The case's stderr line that says the byte-code crosscheck lost a
    /// record ([`UNWRITTEN_REPORT`], with its paths and errors): the run
    /// fails, ratcheted or not.
    pub report_unwritten: Option<String>,
}

/// What robigo-rt's crosscheck prints when it can write neither its report
/// nor `<report>.lost` (crates/robigo-rt/src/compile/crosscheck.rs,
/// `RECORD_LOST`, the same string: robigo-rtapi's tests/conformance.rs runs
/// the two together; with `.lost` made, rt-ci's report check fails on that file
/// instead). For a ratcheted case the stderr diff already fails the run;
/// for an unratcheted one the record would otherwise be lost silently.
pub const UNWRITTEN_REPORT: &[u8] = b"robigo: bc crosscheck: record lost:";

impl Outcome {
    pub fn passed(&self) -> bool {
        self.stdout_ok && self.stderr_ok && self.status_ok
    }
}

/// [`command`] with `o.env`'s changes.
fn case_command(o: &Options, script: &Path) -> Command {
    let mut cmd = command(&o.bin, script);
    for (k, v) in &o.env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    default_sigint(&mut cmd);
    cmd
}

/// The case starts with SIGINT at its default, as GNU R's recordings were
/// made: a runner started from a background shell (`cmd &`, which ignores
/// SIGINT for what it runs) would pass SIG_IGN on, and robigo-rt keeps an
/// ignored SIGINT ignored as GNU R does (main.c:setup_Rmainloop), so a
/// case that raises one (tests/rt/capi/interrupt.R) failed in every such
/// run and passed in the foreground.
#[cfg(unix)]
#[allow(unsafe_code)]
fn default_sigint(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only signal(), which is async-signal-safe; it touches no other state.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn default_sigint(_cmd: &mut Command) {}

/// A slot of the machine-wide pool (`ROBIGO_CONF_SLOTS_DIR`): held while a
/// case's process runs, released when dropped (or by the kernel when this
/// process ends: the lock is the open file's).
struct Slot(#[allow(dead_code)] Option<std::fs::File>);

/// `ROBIGO_CONF_SLOTS_DIR` and `ROBIGO_CONF_SLOTS`: the pool's directory
/// and size (default: the machine's parallelism), or none.
fn slots_from_env() -> Result<Option<(PathBuf, usize)>, String> {
    let Some(dir) = std::env::var_os("ROBIGO_CONF_SLOTS_DIR").filter(|d| !d.is_empty()) else { return Ok(None) };
    let n = match std::env::var("ROBIGO_CONF_SLOTS") {
        Err(_) => std::thread::available_parallelism().map_or(2, |n| n.get()),
        Ok(s) => match s.trim().parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => return Err(format!("ROBIGO_CONF_SLOTS={s:?} is not a positive number")),
        },
    };
    let dir = PathBuf::from(dir);
    private_dir(&dir).map_err(|e| format!("ROBIGO_CONF_SLOTS_DIR {}: {e}", dir.display()))?;
    Ok(Some((dir, n)))
}

/// `dir` made private (0700) if missing: another user able to write in a
/// pool's directory could replace a slot file (scripts/rt-ci.py refuses a
/// pool that is not private).
#[cfg(unix)]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // an existing one must be private too: this user's, a directory, no
    // group or other bits (as scripts/rt-ci.py checks the one it names)
    let m = std::fs::symlink_metadata(dir)?;
    // SAFETY: getuid() has no preconditions and cannot fail.
    #[allow(unsafe_code)]
    let me = unsafe { libc::getuid() };
    if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
        return Err(std::io::Error::other(format!(
            "not a private directory of this user's (mode {:o}): another user could replace a slot file",
            m.mode() & 0o7777
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// A free slot of the pool, waiting for one; none without a pool. The
/// first slot tried differs by process and thread, so that runs starting
/// together do not all queue on slot 0.
fn take_slot(pool: &Option<(PathBuf, usize)>) -> Slot {
    let Some((dir, n)) = pool else { return Slot(None) };
    private_dir(dir).unwrap_or_else(|e| panic!("ROBIGO_CONF_SLOTS_DIR {}: {e}", dir.display()));
    let start = (std::process::id() as usize).wrapping_mul(31).wrapping_add(thread_index()) % n;
    let since = Instant::now();
    let mut said = Duration::ZERO;
    loop {
        for j in 0..*n {
            let path = dir.join(format!("slot-{}", (start + j) % n));
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
            match f.try_lock() {
                Ok(()) => return Slot(Some(f)),
                // another case holds it: try the next
                Err(std::fs::TryLockError::WouldBlock) => {}
                // a filesystem that does not lock would make every worker
                // wait forever, before any case's timeout starts
                Err(std::fs::TryLockError::Error(e)) => panic!("lock {}: {e}", path.display()),
            }
        }
        // (a stuck pool told apart from a hung case: a line after 10 s of
        // waiting, then every minute; no cap)
        let waited = since.elapsed();
        if waited >= said + if said.is_zero() { Duration::from_secs(10) } else { Duration::from_secs(60) } {
            said = waited;
            eprintln!(
                "robigo-conformance: waiting {} s for a conformance slot ({n} in {})",
                waited.as_secs(),
                dir.display()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A small number that differs between this process's threads.
fn thread_index() -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut h);
    h.finish() as usize
}

/// `f`, again while it fails with ETXTBSY: a binary a test has just written
/// can be held open for writing by a child another thread of this process
/// forked before the file was closed (its copy of the descriptor lives
/// until that child execs), so its exec briefly fails with "Text file
/// busy". The retry outlasts that window, as Go's os/exec does.
fn retry_etxtbsy<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        match f() {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 100 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            r => return r,
        }
    }
}

/// `cmd.spawn()`, retried past ETXTBSY ([`retry_etxtbsy`]): the child, and
/// the moment of the attempt that started it (the retries' waits are not
/// its time).
pub fn spawn_retrying(cmd: &mut Command) -> std::io::Result<(std::process::Child, Instant)> {
    retry_etxtbsy(|| {
        let start = Instant::now();
        cmd.spawn().map(|c| (c, start))
    })
}

/// `cmd.output()` (stdin empty, as `output` makes it), retried past
/// ETXTBSY ([`retry_etxtbsy`]).
pub fn output_retrying(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    retry_etxtbsy(|| cmd.output())
}

/// Run `cmd` (of the binary `bin`), killed after `timeout`: (stdout,
/// stderr, exit status, timed out, how long it ran). With a slot pool
/// (`ROBIGO_CONF_SLOTS_DIR`) it first waits for a slot, and its time and
/// its limit count from its start: the wait is not the case's.
fn run_command(mut cmd: Command, o: &Options, timeout: Duration) -> (Vec<u8>, Vec<u8>, i32, bool, Duration) {
    let bin = &o.bin;
    let slot = take_slot(&o.slots);
    // the case's clock from the moment it may run: the slot taken, before
    // the spawn that started it (a loaded machine may run the child before
    // this thread gets back from spawning it and its readers)
    let (mut child, start) = spawn_retrying(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()))
        .unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        s
    });
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st.code().unwrap_or(-1);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            // reaped, so the process is gone before its slot is
            let _ = child.wait();
            timed_out = true;
            break -1;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let ran = start.elapsed();
    // the slot goes with the case's process, not with its pipes: a
    // descendant that keeps one open must not hold a slot (the readers
    // below wait for it)
    drop(slot);
    (t_out.join().unwrap(), t_err.join().unwrap(), status, timed_out, ran)
}

fn first_diff(expected: &str, got: &str, runtime: &str) -> String {
    let e: Vec<&str> = expected.lines().collect();
    let g: Vec<&str> = got.lines().collect();
    let n = e.len().max(g.len());
    for i in 0..n {
        if e.get(i) != g.get(i) {
            let lo = i.saturating_sub(2);
            let mut s = format!("    first difference at line {}:\n", i + 1);
            for j in lo..(i + 3).min(n) {
                let mark = if j == i { ">" } else { " " };
                s.push_str(&format!("   {} R : {}\n", mark, e.get(j).copied().unwrap_or("<eof>")));
                s.push_str(&format!("   {} {}: {}\n", mark, runtime, g.get(j).copied().unwrap_or("<eof>")));
            }
            return s;
        }
    }
    if expected != got {
        return "    differs in trailing newline/whitespace\n".into();
    }
    String::new()
}

/// The binary's record of what of base it does not run
/// ([`Column::boot_record`]), as lines of a failing case's report: empty
/// when the column has none or the binary prints none. The probe runs
/// with a case's timeout, killed as a case is.
fn boot_record(column: &Column, o: &Options) -> String {
    let Some(var) = column.boot_record else { return String::new() };
    let dir = scratch_dir("boot");
    let script = dir.join("empty.R");
    std::fs::write(&script, "invisible(NULL)\n").unwrap_or_else(|e| panic!("write {}: {e}", script.display()));
    let mut cmd = case_command(o, &script);
    cmd.env(var, "1");
    // (no byte-code crosscheck: the probe is no case, and its records would
    // land in the report the cases' are counted from, unchecked; nor the
    // freeze check's report, where its full-check tally would count for the
    // cases, Sol's R1 on the check-cost PR)
    cmd.env_remove("ROBIGO_BC_CROSSCHECK")
        .env_remove("ROBIGO_BC_CROSSCHECK_REPORT")
        .env_remove("ROBIGO_GC_FREEZE_CHECK_REPORT");
    let (_, err, _, timed_out, _) = run_command(cmd, o, o.timeout);
    let _ = std::fs::remove_dir_all(&dir);
    if timed_out {
        return format!(
            "    ({}'s record of what it does not run of base: its probe timed out after {} s)\n",
            column.runtime,
            o.timeout.as_secs()
        );
    }
    let lines: Vec<String> = String::from_utf8_lossy(&err).lines().map(|l| format!("    {l}\n")).collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("    (what {} does not run of base, which this case may need:)\n{}", column.runtime, lines.concat())
}

/// A new directory of its own under the temporary directory, for one probe:
/// named by the process and a count, so two probes never share one (two
/// columns' records in one run, or the runs of two processes).
fn scratch_dir(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("robigo-conf-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
    dir
}

/// A case's id: its path from the repository root, with `/` between
/// components (`tests/r/a/b.R`). Markers, results, the filter's report and
/// `ROBIGO_CONF_TIMEOUTS` name cases by it.
fn case_id(root: &Path, script: &Path) -> String {
    script.strip_prefix(root).unwrap().display().to_string()
}

fn check(
    root: &Path,
    column: &Column,
    suite: &str,
    script: &Path,
    o: &Options,
    record: &std::sync::OnceLock<String>,
) -> (Outcome, Option<Duration>) {
    let id = case_id(root, script);
    let base = expected_base(root, suite, script, &o.version);
    let exp = match read_recording(&base, script, &o.version) {
        Ok(r) => r,
        Err(why) => {
            let diff = format!("    {why} for GNU R {}\n", o.version);
            return (
                Outcome {
                    id,
                    unrecorded: Some(why),
                    stdout_ok: false,
                    stderr_ok: false,
                    status_ok: false,
                    diff,
                    report_unwritten: None,
                },
                None,
            );
        }
    };
    let timeout = o.case_timeouts.get(&id).copied().unwrap_or(o.timeout);
    // the case's own run, timed alone: neither the wait for a slot nor the
    // boot probe below (the first failure's, which other failing cases wait
    // for) is its time
    let (out, err, status, timed_out, ran) = run_command(case_command(o, script), o, timeout);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let mut diff = String::new();
    if timed_out {
        diff.push_str("    timed out\n");
    }
    // Bytes, not decoded text: invalid UTF-8 must not compare equal.
    let stdout_ok = out == exp.out && !timed_out;
    if !stdout_ok {
        diff.push_str(&first_diff(&text(&exp.out), &text(&out), column.runtime));
    }
    let stderr_ok = err == exp.err;
    let status_ok = status == exp.status;
    if stdout_ok && !stderr_ok {
        diff.push_str("    stderr differs:\n");
        diff.push_str(&first_diff(&text(&exp.err), &text(&err), column.runtime));
    }
    if !stdout_ok && !err.is_empty() && exp.err != err {
        let err = text(&err);
        let tail: Vec<&str> = err.lines().take(3).collect();
        diff.push_str(&format!("    {} stderr: {}\n", column.runtime, tail.join(" | ")));
    }
    if !status_ok {
        diff.push_str(&format!("    exit status {} (GNU R {})\n", status, exp.status));
    }
    if !(stdout_ok && stderr_ok && status_ok) {
        // probed once, by the first case that fails
        diff.push_str(record.get_or_init(|| boot_record(column, o)));
    }
    let report_unwritten =
        String::from_utf8_lossy(&err).lines().find(|l| l.as_bytes().starts_with(UNWRITTEN_REPORT)).map(str::to_owned);
    (Outcome { id, unrecorded: None, stdout_ok, stderr_ok, status_ok, diff, report_unwritten }, Some(ran))
}

/// What a run found.
#[derive(Debug, Default)]
pub struct Report {
    /// Every case that ran, by id.
    pub outcomes: Vec<Outcome>,
    /// The ids that passed.
    pub pass: BTreeSet<String>,
    /// Passing ids without a marker (gated runs).
    pub new_passes: Vec<String>,
    /// The markers this run added (`update`).
    pub added: Vec<PathBuf>,
}

/// Run `column`'s cases under `o`. `Err` is a failed run: a ratcheted case
/// that fails, a gated case without a usable recording, a filter that
/// names no case, a run against another version that compared nothing, or
/// a broken ratchet. Everything else is reported on stderr.
pub fn run(root: &Path, column: &Column, o: &Options) -> Result<Report, String> {
    let gated = o.version == column.gated;
    if !gated && o.update {
        return Err(format!(
            "ROBIGO_CONF_UPDATE: {}'s ratchet records runs against GNU R {}, not {}",
            column.runtime, column.gated, o.version
        ));
    }
    if !gated && !o.require.is_empty() {
        return Err(format!(
            "ROBIGO_CONF_REQUIRE: a run against GNU R {} checks no case; {}'s cases are gated on {}",
            o.version, column.runtime, column.gated
        ));
    }
    let filtered = |p: &Path| o.filter.as_ref().is_none_or(|f| p.display().to_string().contains(f.as_str()));
    let withheld = match std::env::var_os("ROBIGO_CONF_WITHHOLD") {
        None => String::new(),
        Some(v) => v.into_string().map_err(|v| format!("ROBIGO_CONF_WITHHOLD={v:?} is not UTF-8"))?,
    };
    let features = withhold(&o.features, &withheld)?;

    // (suite, script) to run. The ratchet selects a `Marked` suite's cases
    // in every run, but only a gated run checks or extends it.
    let mut jobs = Vec::new();
    let mut listed: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut any_match = false;
    // every case's id, selected or not: what ROBIGO_CONF_TIMEOUTS may name
    let mut ids = BTreeSet::new();
    for suite in column.suites {
        let marks = load_ratchet(root, column, suite.dir)?;
        let run_all = suite.cases == Cases::All || o.sweep;
        let before = jobs.len();
        for p in scripts(&root.join(suite.dir), &features) {
            let id = case_id(root, &p);
            if filtered(&p) {
                any_match = true;
                if (run_all || marks.contains(&id)) && !o.skip.contains(&id) {
                    jobs.push((suite.dir, p));
                }
            }
            ids.insert(id);
        }
        // A version without recordings: the reason says more than "not
        // recorded" for every case would.
        let dir = root.join(suite.dir).join(format!("R-{}", o.version));
        if jobs.len() > before && o.version != GATED_R_VERSION && !dir.is_dir() {
            return Err(format!(
                "ROBIGO_R_VERSION={}: no recordings in {}/R-{} (docs/verification.md, \"Oracles\")",
                o.version, suite.dir, o.version
            ));
        }
        if gated {
            listed.insert(suite.dir, marks);
        }
    }
    // `check` looks a case's timeout up by its id, so any other name, even
    // a path to the same file, would never apply, and would stay
    if let Some(name) = o.case_timeouts.keys().find(|c| !ids.contains(c.as_str())) {
        return Err(format!(
            "ROBIGO_CONF_TIMEOUTS names {name}, which is no case's id (a path from the repository root, \
             as tests/r/a/b.R, of an enabled case in {})",
            suite_dirs(column)
        ));
    }
    // (the same for the skips: a misspelt one would run its case)
    if let Some(name) = o.skip.iter().find(|c| !ids.contains(c.as_str())) {
        return Err(format!(
            "ROBIGO_CONF_SKIP names {name}, which is no case's id (a path from the repository root, \
             as tests/r/a/b.R, of an enabled case in {})",
            suite_dirs(column)
        ));
    }
    // Positive control: each id ROBIGO_CONF_REQUIRE names is a case this
    // run runs (a misspelt, filtered or skipped one would require nothing,
    // silently); known before any case runs, so a bad id costs no run
    let running: BTreeSet<String> = jobs.iter().map(|(_, p)| case_id(root, p)).collect();
    if let Some(p) = o.require.iter().find(|p| !running.contains(p.as_str())) {
        return Err(format!(
            "positive control: ROBIGO_CONF_REQUIRE names {p}, which is no case this run runs (a path from the \
             repository root, as tests/r/a/b.R, of an enabled case in {} that the filter selects and the skips \
             do not name; in a suite the column runs only for its marked cases, a case with a marker or a run \
             with ROBIGO_CONF_SWEEP)",
            suite_dirs(column)
        ));
    }
    if !o.skip.is_empty() {
        eprintln!("not run (ROBIGO_CONF_SKIP): {} case(s)", o.skip.len());
    }
    if !any_match {
        return Err(format!("no enabled conformance scripts in {} match {:?}", suite_dirs(column), o.filter));
    }

    // the workers take cases from the end: the ones given a longer timeout
    // (ROBIGO_CONF_TIMEOUTS) are the slow ones, so they go last and start
    // first, and the run does not wait on one that began late
    jobs.sort_by_key(|(_, p)| o.case_timeouts.contains_key(&case_id(root, p)));
    // no more workers than cases
    let workers = o.jobs.min(jobs.len()).max(1);
    let record = std::sync::OnceLock::new();
    let queue = std::sync::Mutex::new(jobs);
    let results = std::sync::Mutex::new(Vec::new());
    let times = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().pop();
                    let Some((suite, p)) = next else { break };
                    let (r, ran) = check(root, column, suite, &p, o, &record);
                    // (a case with no recording did not run: it has no time)
                    if let Some(ran) = ran {
                        times.lock().unwrap().push((ran, r.id.clone(), r.passed()));
                    }
                    results.lock().unwrap().push(r);
                }
            });
        }
    });
    let mut outcomes: Vec<Outcome> = results.into_inner().unwrap();
    outcomes.sort_by(|a, b| a.id.cmp(&b.id));
    // (before any check below can end the run: a run that fails on a
    // timeout is the one whose times matter)
    if let Some(path) = &o.times {
        write_times(path, &times.into_inner().unwrap(), o);
    }

    let ran: BTreeSet<&str> = outcomes.iter().map(|r| r.id.as_str()).collect();
    let all_listed: BTreeSet<&String> = listed.values().flatten().collect();
    // Positive control: every marker of an enabled script the filter
    // selects, and the skips do not name, names a script that ran. A marker
    // the results never match (ids spelled differently) would require
    // nothing, silently.
    let expected: Vec<&&String> = all_listed
        .iter()
        .filter(|id| {
            let p = root.join(id.as_str());
            filtered(&p) && enabled(&p, &features) && !o.skip.contains(id.as_str())
        })
        .collect();
    let unmatched: Vec<&&&String> = expected.iter().filter(|id| !ran.contains(id.as_str())).collect();
    if !unmatched.is_empty() {
        return Err(format!(
            "positive control: {} of {} ratchet marker(s) match no script that ran (e.g. {:?})",
            unmatched.len(),
            expected.len(),
            unmatched[0]
        ));
    }
    // A ratchet that lists nothing requires nothing, which is a mistake
    // once a column has passed anything (every column has).
    if gated && o.filter.is_none() && expected.is_empty() {
        return Err("positive control: the ratchet lists no scripts, so it requires nothing".into());
    }
    // A gated case must be judged: without a recording it would pass
    // nothing and fail nothing.
    if gated {
        let bad: Vec<String> =
            outcomes.iter().filter_map(|r| r.unrecorded.as_ref().map(|why| format!("  {} ({why})", r.id))).collect();
        if !bad.is_empty() {
            return Err(format!(
                "{} case(s) have no usable recording for GNU R {}; record them with scripts/regen-expected.sh \
                 (docs/verification.md, \"Oracles\"):\n{}",
                bad.len(),
                o.version,
                bad.join("\n")
            ));
        }
    }

    let mut report = Report::default();
    let mut regressions = Vec::new();
    for r in &outcomes {
        let passed = r.passed();
        if passed {
            report.pass.insert(r.id.clone());
            if gated && !all_listed.contains(&r.id) {
                report.new_passes.push(r.id.clone());
            }
        } else if all_listed.contains(&r.id) || required(o, &r.id) {
            regressions.push(r);
        }
        let mark = if passed {
            "ok  "
        } else if r.unrecorded.is_some() {
            "none"
        } else if r.stdout_ok {
            "ok* "
        } else {
            "FAIL"
        };
        eprintln!("{} {}", mark, r.id);
        if o.diff && !r.diff.is_empty() {
            eprint!("{}", r.diff);
        }
    }
    let compared = outcomes.iter().filter(|r| r.unrecorded.is_none()).count();
    let unrecorded = outcomes.len() - compared;
    eprintln!(
        "\n{} conformance{}: {}/{} pass; {} stdout, {} stderr, {} exit status match{}",
        column.runtime,
        if gated {
            format!(" against GNU R {}", o.version)
        } else {
            format!(" against GNU R {} (not ratcheted)", o.version)
        },
        report.pass.len(),
        compared,
        outcomes.iter().filter(|r| r.stdout_ok).count(),
        outcomes.iter().filter(|r| r.stderr_ok).count(),
        outcomes.iter().filter(|r| r.status_ok).count(),
        if unrecorded > 0 { format!("; {unrecorded} script(s) not recorded for {}", o.version) } else { String::new() }
    );
    if outcomes.is_empty() {
        eprintln!("(no {} case selected: the filter matches only cases it has not ratcheted)", column.runtime);
    }
    let unwritten: Vec<String> =
        outcomes.iter().filter_map(|r| r.report_unwritten.as_ref().map(|l| format!("  {}: {l}", r.id))).collect();
    if !unwritten.is_empty() {
        return Err(format!(
            "{} case(s) lost a record of the byte-code crosscheck, ratcheted or not:\n{}",
            unwritten.len(),
            unwritten.join("\n")
        ));
    }
    if !gated && !outcomes.is_empty() && compared == 0 {
        return Err(format!(
            "none of the {} selected case(s) has a usable recording for GNU R {}: this run compared nothing",
            outcomes.len(),
            o.version
        ));
    }
    if let (Some(path), None) = (&o.results, &o.filter) {
        write_results(path, column, &outcomes, &report.pass, &o.version);
    }
    if !report.new_passes.is_empty() {
        eprintln!("newly passing (not yet ratcheted):");
        for p in &report.new_passes {
            eprintln!("  {}", p);
        }
    }
    if o.update {
        // Only add markers: no existing file is rewritten, so a filtered
        // run can ratchet the cases it ran, and two branches never touch
        // the same marker.
        for id in &report.pass {
            let suite = column.suites.iter().find(|s| id.starts_with(&format!("{}/", s.dir))).unwrap();
            let marker = marker_path(root, column, suite.dir, id);
            if marker.exists() {
                continue;
            }
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            std::fs::write(&marker, "").unwrap();
            report.added.push(marker);
        }
        if !report.added.is_empty() {
            eprintln!(
                "\nratcheted {} new script(s) under {}/{}",
                report.added.len(),
                suite_dirs(column),
                column.ratchet
            );
        }
    }
    if !regressions.is_empty() {
        // (the cases ROBIGO_CONF_REQUIRE holds besides the ratchet named so)
        let what = if regressions.iter().all(|r| all_listed.contains(&r.id)) {
            "ratcheted"
        } else {
            "ratcheted or required (ROBIGO_CONF_REQUIRE)"
        };
        let mut msg = format!("{} {what} script(s) regressed:\n", regressions.len());
        for r in regressions {
            msg.push_str(&format!("  {}\n{}", r.id, r.diff));
        }
        return Err(msg);
    }
    report.outcomes = outcomes;
    Ok(report)
}

/// Whether case `id` must pass in this run whether marked or not
/// (`ROBIGO_CONF_REQUIRE`).
fn required(o: &Options, id: &str) -> bool {
    o.require.contains(id)
}

/// `ROBIGO_CONF_REQUIRE=path`'s ids ([`parse_required`]). A file that
/// holds none is an error: the list is a checked-in one (scripts/rt-ci.py),
/// so an empty one is a mistake that would require nothing, silently.
pub fn read_required(path: &Path) -> Result<BTreeSet<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("ROBIGO_CONF_REQUIRE={}: {e}", path.display()))?;
    let ids = parse_required(&text);
    if ids.is_empty() {
        return Err(format!(
            "ROBIGO_CONF_REQUIRE={} names no case (only blank lines and comments): a required list is never empty",
            path.display()
        ));
    }
    Ok(ids)
}

/// `ROBIGO_CONF_REQUIRE`'s file: its case ids, one per line, blank lines
/// and `#` comments skipped (a repeated id is one requirement).
pub fn parse_required(text: &str) -> BTreeSet<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect()
}

fn suite_dirs(column: &Column) -> String {
    let dirs: Vec<&str> = column.suites.iter().map(|s| s.dir).collect();
    if dirs.len() == 1 { dirs[0].to_string() } else { format!("{{{}}}", dirs.join(",")) }
}

/// The run as `{"summary": {...}, "results": [{"id", "pass"}]}`, the shape
/// of scripts/corpus.py's result files, which scripts/history.py reads.
fn write_results(path: &Path, column: &Column, results: &[Outcome], pass: &BTreeSet<String>, version: &str) {
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let rows: Vec<String> =
        results.iter().map(|r| format!("{{\"id\": {}, \"pass\": {}}}", q(&r.id), pass.contains(&r.id))).collect();
    // Only another version's results name theirs, and scripts/history.py
    // skips summaries that do: the progress page reads the gated ones.
    let r_version = if version == column.gated { String::new() } else { format!(", \"r_version\": {}", q(version)) };
    let doc = format!(
        "{{\"summary\": {{\"corpus\": {}{}, \"cases\": {}, \"pass\": {}}},\n\"results\": [\n{}\n]}}\n",
        q(column.corpus),
        r_version,
        results.iter().filter(|r| r.unrecorded.is_none()).count(),
        pass.len(),
        rows.join(",\n")
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(path, doc).unwrap_or_else(|e| panic!("writing {}: {}", path.display(), e));
}

/// SHA-256 of `data` in lowercase hex, as `sha256sum` prints it
/// (scripts/regen-expected.sh writes `.Rsha` with it). FIPS 180-4.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod boot_record_tests {
    use super::{Options, RT, boot_record, case_command, parse_case_timeouts};
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    #[test]
    fn case_timeouts_parse_and_refuse_what_is_malformed() {
        let t = parse_case_timeouts("tests/r/a.R=1200, tests/rt/b.R=30").unwrap();
        assert_eq!(t.get("tests/r/a.R"), Some(&Duration::from_secs(1200)));
        assert_eq!(t.get("tests/rt/b.R"), Some(&Duration::from_secs(30)));
        assert!(parse_case_timeouts("").unwrap().is_empty());
        assert!(parse_case_timeouts("tests/r/a.R").unwrap_err().contains("is not CASE=SECS"));
        assert!(parse_case_timeouts("tests/r/a.R=soon").unwrap_err().contains("is not a number of seconds"));
        assert!(parse_case_timeouts("tests/r/a.R=1,tests/r/a.R=2").unwrap_err().contains("twice"));
    }

    /// `Options::env` reaches each case's command, set or removed, after
    /// `command`'s own settings; nothing changes the runner's environment.
    #[test]
    fn options_env_sets_and_removes_per_case() {
        let mut o = Options::from_env(&RT, PathBuf::from("/bin/true")).unwrap();
        o.env.push(("ROBIGO_CONF_TEST_SET".into(), Some("x".into())));
        o.env.push(("R_HOME".into(), None));
        o.env.push(("TZ".into(), Some("Europe/Berlin".into())));
        let cmd = case_command(&o, Path::new("/tmp/case.R"));
        let envs: BTreeMap<_, _> = cmd.get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
        assert_eq!(envs[OsStr::new("ROBIGO_CONF_TEST_SET")], Some("x".into()));
        assert_eq!(envs[OsStr::new("R_HOME")], None);
        assert_eq!(envs[OsStr::new("TZ")], Some("Europe/Berlin".into()));
        assert_eq!(envs[OsStr::new("R_DEFAULT_PACKAGES")], Some("NULL".into()));
        assert!(std::env::var_os("ROBIGO_CONF_TEST_SET").is_none());
    }

    /// A case tagged `glibc-locpath` runs with `LOCPATH` naming
    /// scripts/locale-path.sh's directory, whose en_US.UTF-8 is a locale;
    /// any other case has an inherited `LOCPATH` cleared, so it runs as
    /// before.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn locpath_is_set_for_tagged_cases_only() {
        let dir = super::scratch_dir("locpath");
        let (tagged, plain) = (dir.join("tagged.R"), dir.join("plain.R"));
        std::fs::write(&tagged, "").unwrap();
        std::fs::write(dir.join("tagged.requires"), "glibc-locpath\n").unwrap();
        std::fs::write(dir.join("tagged.locale"), "en_US.UTF-8\n").unwrap();
        std::fs::write(&plain, "").unwrap();
        let env = |script: &Path| -> BTreeMap<std::ffi::OsString, Option<std::ffi::OsString>> {
            let cmd = super::command(Path::new("/bin/true"), script);
            cmd.get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect()
        };
        let t = env(&tagged);
        let lp = PathBuf::from(t[OsStr::new("LOCPATH")].clone().expect("LOCPATH set"));
        assert!(lp.join("en_US.UTF-8").join("LC_CTYPE").is_file(), "{}", lp.display());
        assert_eq!(t[OsStr::new("LC_ALL")], Some("en_US.UTF-8".into()));
        let p = env(&plain);
        assert_eq!(p[OsStr::new("LOCPATH")], None, "an inherited LOCPATH is removed");
        assert_eq!(p[OsStr::new("LC_ALL")], Some("C.UTF-8".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ROBIGO_GC_MOVE` reads as the runtime's mover reads it
    /// (`std::env::var`): unset, empty, "0" and a non-UTF-8 value keep
    /// address identity, "1" does not.
    #[cfg(unix)]
    #[test]
    fn gc_move_reads_as_the_mover_does() {
        use std::os::unix::ffi::OsStrExt;
        let keeps = |v: Option<&OsStr>| {
            super::identity_features_in(|n| (n == "ROBIGO_GC_MOVE").then_some(v).flatten().map(OsStr::to_os_string))
                .0
                .contains(&"address-identity")
        };
        assert!(keeps(None));
        assert!(keeps(Some(OsStr::new(""))));
        assert!(keeps(Some(OsStr::new("0"))));
        assert!(keeps(Some(OsStr::from_bytes(b"\xff"))));
        assert!(!keeps(Some(OsStr::new("1"))));
    }

    /// `glibc-locpath` is the linux-gnu harness's; a lane withholds it, or
    /// any feature a caller adds, and a name the runner does not know is
    /// an error.
    #[test]
    fn a_lane_withholds_glibc_locpath() {
        let gnu = cfg!(all(target_os = "linux", target_env = "gnu"));
        assert_eq!(super::identity_features_in(|_| None).0.contains(&"glibc-locpath"), gnu);
        let all = ["volume", "glibc-locpath", "r-home-tools"];
        assert_eq!(super::withhold(&all, "").unwrap(), all);
        assert_eq!(super::withhold(&all, "glibc-locpath").unwrap(), ["volume", "r-home-tools"]);
        assert_eq!(super::withhold(&all, "r-home-tools, glibc-locpath").unwrap(), ["volume"]);
        assert!(super::withhold(&all, "glibc-locale").unwrap_err().contains("names glibc-locale"));
    }

    /// The boot probe is no case: it runs without the byte-code crosscheck,
    /// whose records would land in the report the cases' are counted from,
    /// and writes no freeze check report, where its full-check tally would
    /// count for the cases (Sol's R9 on the check-cost PR).
    #[cfg(unix)]
    #[test]
    fn the_boot_probe_runs_without_the_crosscheck() {
        use std::os::unix::fs::PermissionsExt;
        let dir = super::scratch_dir("probe-env");
        let bin = dir.join("says");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho \"crosscheck=${ROBIGO_BC_CROSSCHECK:-off} report=${ROBIGO_BC_CROSSCHECK_REPORT:-none} freeze=${ROBIGO_GC_FREEZE_CHECK_REPORT:-none}\" >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let o = Options {
            bin,
            version: RT.gated.to_string(),
            filter: None,
            diff: false,
            update: false,
            sweep: false,
            features: Vec::new(),
            results: None,
            jobs: 1,
            timeout: Duration::from_secs(10),
            case_timeouts: BTreeMap::new(),
            skip: Default::default(),
            require: BTreeSet::new(),
            times: None,
            slots: None,
            // (as a crosscheck step's environment gives every case)
            env: vec![
                ("ROBIGO_BC_CROSSCHECK".into(), Some("1".into())),
                ("ROBIGO_BC_CROSSCHECK_REPORT".into(), Some("/tmp/report".into())),
                ("ROBIGO_GC_FREEZE_CHECK_REPORT".into(), Some("/tmp/freeze".into())),
            ],
        };
        let r = boot_record(&RT, &o);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.contains("crosscheck=off report=none freeze=none"), "{r}");
    }

    /// A binary that hangs at startup: the probe is killed at the case
    /// timeout and says so, rather than wedging the run.
    #[cfg(unix)]
    #[test]
    fn a_probe_that_hangs_is_killed_at_the_case_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = super::scratch_dir("hang");
        let bin = dir.join("hangs");
        std::fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let o = Options {
            bin: bin.clone(),
            version: RT.gated.to_string(),
            filter: None,
            diff: false,
            update: false,
            sweep: false,
            features: Vec::new(),
            results: None,
            jobs: 1,
            timeout: Duration::from_secs(1),
            case_timeouts: BTreeMap::new(),
            skip: Default::default(),
            require: BTreeSet::new(),
            times: None,
            slots: None,
            env: Vec::new(),
        };
        let t = Instant::now();
        let r = boot_record(&RT, &o);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(t.elapsed() < Duration::from_secs(10), "the probe was not killed");
        assert!(r.contains("its probe timed out after 1 s"), "{r}");
    }
}
