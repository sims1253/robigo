//! Reproducible opt-in phase and lazy-load fetch instrumentation (`#1210`, `#1223`).
//!
//! Used by `scripts/lazyload-census.py --phases` (under Callgrind) and
//! `scripts/lazyload-census.py --wall` (native wall-clock timing):
//!
//! - `G6_MARK=a,b,...`: routes the outermost call of each named R closure
//!   (by call head, `::` and `:::` included) through its own `#[inline(never)]`
//!   function `robigo_rt::g6probe::mark_00`..`mark_31`. Each marker carries a
//!   distinct `std::hint::black_box(N)` so linker ICF cannot fold them; its
//!   inclusive Callgrind cost is the phase's exact instruction count.
//! - `G6_MARK_REPORT=1` (or a file path): prints per-phase inclusive wall time
//!   (ms), outermost call count, and `lazyLoadDBfetch` count on session exit.
//! - `G6_FETCH_LOG=FILE`: writes one TSV line per `lazyLoadDBfetch` (file,
//!   offset, stored bytes, inflated bytes, wall ns, active phases).
//!
//! When neither `G6_MARK` nor `G6_FETCH_LOG` is set, [`G6ProbeState`] is never
//! installed (zero startup allocation, zero Start Image interference, and one
//! predicted-not-taken `Cell<bool>` check in `args::apply_in`).

use robigo_heap::types::{LANGSXP, SYMSXP};
use robigo_rtcore::{Cx, RResult, Ref, Root};
use std::cell::RefCell;
use std::io::Write as _;
use std::path::PathBuf;

/// Maximum number of distinct `G6_MARK` phase slots (`mark_00`..`mark_31`).
pub const MAX_MARKS: usize = 32;

struct MarkSlot {
    name: String,
    depth: u32,
    outer_calls: u64,
    total_calls: u64,
    inclusive_ns: u64,
    fetches: u64,
}

enum ReportDest {
    None,
    Stderr,
    File(PathBuf),
}

struct Inner {
    marks: Vec<MarkSlot>,
    report: ReportDest,
    fetch_log: Option<PathBuf>,
    fetch_lines: Vec<String>,
    flushed: bool,
}

/// Per-isolate phase/fetch probe state, installed ONLY when `G6_MARK` or
/// `G6_FETCH_LOG` is set in the environment. Explicitly blocks Start Image
/// snapshotting while active (`impl_blocking_ext!`).
pub struct G6ProbeState {
    inner: RefCell<Inner>,
}

robigo_rtcore::impl_blocking_ext!(G6ProbeState);

impl Drop for G6ProbeState {
    fn drop(&mut self) {
        self.inner.borrow_mut().flush_once();
    }
}

impl Inner {
    #[cold]
    #[inline(never)]
    fn flush_once(&mut self) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        if let Some(ref path) = self.fetch_log
            && !self.fetch_lines.is_empty()
        {
            #[allow(clippy::disallowed_methods)] // inputs: opt-in G6_FETCH_LOG output sink
            match std::fs::File::create(path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "file\toffset\tstored_bytes\tinflated_bytes\twall_ns\tphases");
                    for line in &self.fetch_lines {
                        let _ = writeln!(f, "{line}");
                    }
                }
                Err(e) => eprintln!(
                    "robigo: G6_FETCH_LOG: cannot write {}: {e} ({} fetch rows lost)",
                    path.display(),
                    self.fetch_lines.len()
                ),
            }
        }
        if self.marks.is_empty() {
            return;
        }
        match &self.report {
            ReportDest::None => {}
            ReportDest::Stderr => {
                for m in &self.marks {
                    eprintln!(
                        "robigo: G6_MARK_REPORT: phase={} ms={:.3} outer_calls={} total_calls={} fetches={}",
                        m.name,
                        m.inclusive_ns as f64 / 1e6,
                        m.outer_calls,
                        m.total_calls,
                        m.fetches
                    );
                }
            }
            ReportDest::File(path) => {
                #[allow(clippy::disallowed_methods)] // inputs: opt-in G6_MARK_REPORT output sink
                match std::fs::File::create(path) {
                    Ok(mut f) => {
                        let _ = writeln!(f, "phase\tms\touter_calls\ttotal_calls\tfetches");
                        for m in &self.marks {
                            let _ = writeln!(
                                f,
                                "{}\t{:.3}\t{}\t{}\t{}",
                                m.name,
                                m.inclusive_ns as f64 / 1e6,
                                m.outer_calls,
                                m.total_calls,
                                m.fetches
                            );
                        }
                    }
                    Err(e) => eprintln!("robigo: G6_MARK_REPORT: cannot write {}: {e}", path.display()),
                }
            }
        }
    }
}

#[inline]
fn now() -> std::time::Instant {
    #[allow(clippy::disallowed_methods)] // inputs: opt-in phase timing clock (G6_MARK_REPORT / G6_FETCH_LOG)
    std::time::Instant::now()
}

/// Programmatically enable the phase probe on `cx` (for tests and tooling).
#[cold]
#[inline(never)]
pub fn enable(cx: &mut Cx, names: &[&str], report_path: Option<PathBuf>) {
    let mut marks: Vec<MarkSlot> = Vec::new();
    for &name in names {
        if marks.len() >= MAX_MARKS || marks.iter().any(|m| m.name == name) {
            continue;
        }
        marks.push(MarkSlot {
            name: name.to_string(),
            depth: 0,
            outer_calls: 0,
            total_calls: 0,
            inclusive_ns: 0,
            fetches: 0,
        });
    }
    if marks.is_empty() {
        return;
    }
    let report = match report_path {
        Some(p) => ReportDest::File(p),
        None => ReportDest::None,
    };
    cx.set_ext(G6ProbeState {
        inner: RefCell::new(Inner { marks, report, fetch_log: None, fetch_lines: Vec::new(), flushed: false }),
    });
    cx.set_g6_probe_active(true);
}

/// Snapshot current `(name, outer_calls, total_calls, fetches)` per configured
/// phase (empty if the probe is inactive).
#[cold]
#[inline(never)]
pub fn snapshot(cx: &Cx) -> Vec<(String, u64, u64, u64)> {
    let Some(st) = cx.ext::<G6ProbeState>() else {
        return Vec::new();
    };
    st.inner.borrow().marks.iter().map(|m| (m.name.clone(), m.outer_calls, m.total_calls, m.fetches)).collect()
}

/// Enable the phase/fetch probe from environment variables (`G6_MARK`,
/// `G6_MARK_REPORT`, `G6_FETCH_LOG`), read through `robigo-inputs`.
///
/// The fast check returns `false` without entering the cold setup path so
/// unprofiled sessions do not fault `g6probe`'s cold code pages into RSS.
pub fn enable_from_env(cx: &mut Cx) -> bool {
    let mark_env = robigo_inputs::var_os("G6_MARK");
    let fetch_env = robigo_inputs::var_os("G6_FETCH_LOG");
    let has_mark = mark_env.as_ref().is_some_and(|v| !v.is_empty());
    let has_fetch = fetch_env.as_ref().is_some_and(|v| !v.is_empty());
    if !has_mark && !has_fetch {
        return false;
    }
    enable_from_env_slow(cx, mark_env, fetch_env)
}

#[cold]
#[inline(never)]
fn enable_from_env_slow(
    cx: &mut Cx,
    mark_env: Option<std::ffi::OsString>,
    fetch_env: Option<std::ffi::OsString>,
) -> bool {
    let mut marks: Vec<MarkSlot> = Vec::new();
    if let Some(val) = mark_env {
        let s = val.to_string_lossy();
        for tok in s.split(',') {
            let name = tok.trim();
            if name.is_empty() || marks.len() >= MAX_MARKS || marks.iter().any(|m| m.name == name) {
                continue;
            }
            marks.push(MarkSlot {
                name: name.to_string(),
                depth: 0,
                outer_calls: 0,
                total_calls: 0,
                inclusive_ns: 0,
                fetches: 0,
            });
        }
    }

    let report = match robigo_inputs::var_os("G6_MARK_REPORT") {
        Some(v) if !v.is_empty() => {
            let s = v.to_string_lossy();
            if s == "1" || s == "stderr" { ReportDest::Stderr } else { ReportDest::File(PathBuf::from(v)) }
        }
        _ => ReportDest::None,
    };

    let fetch_log = fetch_env.filter(|v| !v.is_empty()).map(PathBuf::from);
    if marks.is_empty() && fetch_log.is_none() {
        return false;
    }

    cx.set_ext(G6ProbeState {
        inner: RefCell::new(Inner { marks, report, fetch_log, fetch_lines: Vec::new(), flushed: false }),
    });
    cx.set_g6_probe_active(true);
    true
}

/// Flush any pending `G6_MARK_REPORT` / `G6_FETCH_LOG` output before process exit.
#[inline]
pub fn flush(cx: &Cx) {
    if cx.g6_probe_active() {
        flush_slow(cx);
    }
}

#[cold]
#[inline(never)]
fn flush_slow(cx: &Cx) {
    if let Some(st) = cx.ext::<G6ProbeState>() {
        st.inner.borrow_mut().flush_once();
    }
}

/// Extract the closure name bytes from a call head (`foo(...)`, `pkg::foo(...)`,
/// `pkg:::foo(...)`).
#[cold]
#[inline(never)]
fn call_head_name<'g>(cx: &'g Cx, call: Ref<'g>) -> Option<&'g [u8]> {
    if call.sexptype() != LANGSXP {
        return None;
    }
    let head = call.as_cons()?.car();
    if head.sexptype() == SYMSXP {
        return head.as_sym().map(|s| s.name(cx).bytes());
    }
    if head.sexptype() == LANGSXP {
        let hcons = head.as_cons()?;
        let op = hcons.car().as_sym()?.name(cx).bytes();
        if op == b"::" || op == b":::" {
            // `pkg::fn`: CADR is `pkg`, CADDR is `fn`.
            let rest = hcons.cdr().as_cons()?;
            let fn_node = rest.cdr().as_cons()?;
            let fn_sym = fn_node.car();
            if fn_sym.sexptype() == SYMSXP {
                return fn_sym.as_sym().map(|s| s.name(cx).bytes());
            }
        }
    }
    None
}

/// Record one `lazyLoadDBfetch` completion against all currently active phases
/// and (when `G6_FETCH_LOG` is set) append a TSV row.
#[cold]
#[inline(never)]
pub(crate) fn record_fetch(
    cx: &Cx,
    file: &str,
    offset: Option<u64>,
    stored_bytes: usize,
    inflated_bytes: usize,
    start: std::time::Instant,
) {
    let Some(st) = cx.ext::<G6ProbeState>() else {
        return;
    };
    let mut inner = st.inner.borrow_mut();
    let log_enabled = inner.fetch_log.is_some();
    let mut active_names = String::new();
    for m in &mut inner.marks {
        if m.depth > 0 {
            m.fetches += 1;
            if log_enabled {
                if !active_names.is_empty() {
                    active_names.push(',');
                }
                active_names.push_str(&m.name);
            }
        }
    }
    if log_enabled {
        let ns = start.elapsed().as_nanos() as u64;
        let off = offset.map_or_else(|| "-1".to_string(), |o| o.to_string());
        inner.fetch_lines.push(format!("{file}\t{off}\t{stored_bytes}\t{inflated_bytes}\t{ns}\t{active_names}"));
    }
}

/// Start a fetch timer only when `g6_probe_active` is enabled.
#[inline(always)]
pub(crate) fn fetch_start(cx: &Cx) -> Option<std::time::Instant> {
    if cx.g6_probe_active() { Some(now()) } else { None }
}

/// Wrap closure application `f` through `mark_NN` when `call` matches an
/// outermost `G6_MARK` phase. Non-generic (`&mut dyn FnMut`) so `mark_00`..`mark_31`
/// never monomorphize `args::apply_reserved` into 32×4 copies.
#[cold]
#[inline(never)]
pub(crate) fn wrap_apply(cx: &mut Cx, call: Root<'_>, f: &mut dyn FnMut(&mut Cx) -> RResult<()>) -> RResult<()> {
    let slot_idx: Option<(usize, bool)> = cx.ext::<G6ProbeState>().and_then(|st| {
        let head = call_head_name(cx, call.bind(cx))?;
        let mut inner = st.inner.borrow_mut();
        for (i, m) in inner.marks.iter_mut().enumerate() {
            if m.name.as_bytes() == head {
                let outer = m.depth == 0;
                m.depth += 1;
                m.total_calls += 1;
                if outer {
                    m.outer_calls += 1;
                }
                return Some((i, outer));
            }
        }
        None
    });

    let Some((idx, is_outer)) = slot_idx else {
        return f(cx);
    };

    let t0 = if is_outer { Some(now()) } else { None };
    let finish = |cx: &Cx| {
        if let Some(st) = cx.ext::<G6ProbeState>() {
            let mut inner = st.inner.borrow_mut();
            if let Some(m) = inner.marks.get_mut(idx) {
                m.depth = m.depth.saturating_sub(1);
                if let Some(t) = t0 {
                    m.inclusive_ns = m.inclusive_ns.saturating_add(t.elapsed().as_nanos() as u64);
                }
            }
        }
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if is_outer { dispatch_mark(idx, cx, f) } else { f(cx) }
    })) {
        Ok(r) => {
            finish(cx);
            r
        }
        Err(payload) => {
            finish(cx);
            std::panic::resume_unwind(payload);
        }
    }
}

macro_rules! define_marks {
    ($($idx:literal => $fn_name:ident),* $(,)?) => {
        $(
            #[cold]
            #[inline(never)]
            pub fn $fn_name(cx: &mut Cx, f: &mut dyn FnMut(&mut Cx) -> RResult<()>) -> RResult<()> {
                let tag = std::hint::black_box($idx as usize);
                let r = f(cx);
                std::hint::black_box(tag);
                r
            }
        )*

        #[cold]
        #[inline(never)]
        fn dispatch_mark(idx: usize, cx: &mut Cx, f: &mut dyn FnMut(&mut Cx) -> RResult<()>) -> RResult<()> {
            match idx {
                $($idx => $fn_name(cx, f),)*
                _ => f(cx),
            }
        }
    };
}

define_marks! {
    0 => mark_00,
    1 => mark_01,
    2 => mark_02,
    3 => mark_03,
    4 => mark_04,
    5 => mark_05,
    6 => mark_06,
    7 => mark_07,
    8 => mark_08,
    9 => mark_09,
    10 => mark_10,
    11 => mark_11,
    12 => mark_12,
    13 => mark_13,
    14 => mark_14,
    15 => mark_15,
    16 => mark_16,
    17 => mark_17,
    18 => mark_18,
    19 => mark_19,
    20 => mark_20,
    21 => mark_21,
    22 => mark_22,
    23 => mark_23,
    24 => mark_24,
    25 => mark_25,
    26 => mark_26,
    27 => mark_27,
    28 => mark_28,
    29 => mark_29,
    30 => mark_30,
    31 => mark_31,
}
