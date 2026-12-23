//! Sampling profiler (`Rprof()`) and allocation memory profiler (`Rprofmem()`)
//! (`#138`).
//!
//! Matches GNU R 4.6.2's `src/main/eval.c:do_Rprof` / `doprof` and
//! `src/main/memory.c:do_Rprofmem` / `R_ReportAllocation`, emitting
//! `summaryRprof()`-compatible `Rprof.out` and `Rprofmem.out` files while
//! surfacing active Tier 1 native JIT leaf frames via [`crate::framestate`].
//!
//! Design invariants:
//! - **Zero background threads & `fork()`-safe**: `event = "cpu"` / `"default"`
//!   on Unix uses POSIX `ITIMER_PROF` delivering `SIGPROF` to an async-signal-safe
//!   handler that sets `robigo_heap::PROF_DUE` in the isolate's poll word (no
//!   threads spawned, automatically reset across `fork()`). `event = "elapsed"`
//!   (and Windows / WASI) uses monotonic `Instant` interval checks at safepoints
//!   and 1024-tick polls — also with zero threads.
//! - **Zero disabled-mode hot-path overhead**: `ProfilerState` is installed
//!   lazily on the first `Rprof()` / `Rprofmem()` call, `Isolate::poll` stays
//!   `0` when off, and `Core::profmem_threshold` stays `usize::MAX` when off.
//! - **Start Image persistence policy**: `ProfilerState` declares
//!   [`robigo_rtcore::impl_blocking_ext!`] so starting profiling before a Start
//!   Image boundary explicitly refuses snapshotting (`BlockingExtension`) while
//!   normal startups (which never install `ProfilerState`) are unaffected.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use robigo_rtcore::{Char, Cx, Lgl, RResult, Ref, Root, ctxt};

/// Sampling event clock selection (`Rprof(..., event = ...)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfEvent {
    Cpu,
    Elapsed,
}

struct RprofSession {
    writer: BufWriter<File>,
    interval: Duration,
    event: ProfEvent,
    memory_profiling: bool,
    gc_profiling: bool,
    line_profiling: bool,
    filter_callframes: bool,
    numfiles: usize,
    bufsize: usize,
    /// Monotonic deadline for next sample (used for `event = "elapsed"`,
    /// Windows/WASI, and as a fallback if `SIGPROF` is masked).
    next_sample: Instant,
    /// Last observed `gc_stats().collections` for `gc.profiling = TRUE`.
    last_gc_count: u64,
    /// File path -> 1-based `#File` number for `line.profiling = TRUE`.
    files: HashMap<String, usize>,
    file_bytes: usize,
    /// Error code matching GNU R's `R_Profiling_Error` (1 = numfiles, 2 = bufsize).
    overflow_error: u8,
    /// Whether this session armed Unix `ITIMER_PROF`.
    armed_itimer: bool,
}

struct RprofmemSession {
    writer: BufWriter<File>,
}

/// Per-isolate profiler state.
///
/// Installed lazily on the first `Rprof()` / `Rprofmem()` call; declares
/// snapshot-blocking policy via [`robigo_rtcore::impl_blocking_ext!`].
pub struct ProfilerState {
    rprof: RefCell<Option<RprofSession>>,
    rprofmem: RefCell<Option<RprofmemSession>>,
    /// Re-entrancy guard while writing a sample or allocation record.
    in_callback: Cell<bool>,
}

impl Default for ProfilerState {
    fn default() -> Self {
        Self { rprof: RefCell::new(None), rprofmem: RefCell::new(None), in_callback: Cell::new(false) }
    }
}

robigo_rtcore::impl_blocking_ext!(ProfilerState);

impl Drop for ProfilerState {
    fn drop(&mut self) {
        if let Some(mut sess) = self.rprof.borrow_mut().take() {
            if sess.armed_itimer {
                timer::disarm_cpu_timer();
            }
            let _ = sess.writer.flush();
        }
        if let Some(mut mem) = self.rprofmem.borrow_mut().take() {
            let _ = mem.writer.flush();
        }
    }
}

fn now_monotonic() -> Instant {
    #[allow(clippy::disallowed_methods)] // inputs: profiler clock (blocks start-image snapshots)
    Instant::now()
}

fn ensure_state(cx: &mut Cx) -> &ProfilerState {
    if cx.ext::<ProfilerState>().is_none() {
        cx.set_ext(ProfilerState::default());
    }
    cx.ext::<ProfilerState>().expect("just installed ProfilerState")
}

/// Expand leading `~` matching GNU R's `R_ExpandFileName`.
fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Some(home) = robigo_inputs::var_os("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = robigo_inputs::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

fn as_logical_flag(cx: &Cx, r: Ref<'_>) -> bool {
    if let Some(v) = r.as_vector::<Lgl>() {
        v.get(0).0 == 1
    } else if let Some(v) = r.as_vector::<i32>() {
        v.get(0) != 0 && v.get(0) != i32::MIN
    } else if let Some(v) = r.as_vector::<f64>() {
        let x = v.get(0);
        !x.is_nan() && x != 0.0
    } else {
        let _ = cx;
        false
    }
}

fn as_integer_val(r: Ref<'_>) -> i32 {
    if let Some(v) = r.as_vector::<i32>() {
        if v.is_empty() { i32::MIN } else { v.get(0) }
    } else if let Some(v) = r.as_vector::<f64>() {
        if v.is_empty() || !v.get(0).is_finite() { i32::MIN } else { v.get(0) as i32 }
    } else if let Some(v) = r.as_vector::<Lgl>() {
        if v.is_empty() { i32::MIN } else { v.get(0).0 }
    } else {
        i32::MIN
    }
}

fn as_real_val(r: Ref<'_>) -> f64 {
    if let Some(v) = r.as_vector::<f64>() {
        if v.is_empty() { f64::NAN } else { v.get(0) }
    } else if let Some(v) = r.as_vector::<i32>() {
        if v.is_empty() || v.get(0) == i32::MIN { f64::NAN } else { f64::from(v.get(0)) }
    } else if let Some(v) = r.as_vector::<Lgl>() {
        if v.is_empty() || v.get(0).0 == i32::MIN { f64::NAN } else { f64::from(v.get(0).0) }
    } else {
        f64::NAN
    }
}

/// Shared implementation of `do_Rprof` (called from both `pkgs/utils.rs` and
/// `internet.rs::do_Rprof`).
///
/// Argument order (GNU R `eval.c:do_Rprof`):
/// `(filename, append, interval, mem_profiling, gc_profiling, line_profiling,
///   filter_callframes, numfiles, bufsize, event)`.
// R: main/eval.c:do_Rprof, R_InitProfiling, R_EndProfiling
pub fn do_rprof(cx: &mut Cx, args: &[Root<'_>]) -> RResult<()> {
    let get = |i: usize| args.get(i).map(|r| r.bind(cx));
    let Some(filename_ref) = get(0) else {
        return Err(cx.error("invalid 'filename' argument"));
    };
    let Some(filename_vec) = filename_ref.as_vector::<Char<'_>>() else {
        return Err(cx.error("invalid 'filename' argument"));
    };
    if filename_vec.len() != 1 {
        return Err(cx.error("invalid 'filename' argument"));
    }
    let filename_na = Ref::from(filename_vec.get(0)).sexp() == Ref::from(cx.na_string()).sexp();
    let filename_str =
        if filename_na { String::new() } else { String::from_utf8_lossy(filename_vec.get(0).bytes()).into_owned() };

    let append = get(1).is_some_and(|r| as_logical_flag(cx, r));
    let mut dinterval = get(2).map_or(0.02, as_real_val);
    let memory_profiling = get(3).is_some_and(|r| as_logical_flag(cx, r));
    let gc_profiling = get(4).is_some_and(|r| as_logical_flag(cx, r));
    let line_profiling = get(5).is_some_and(|r| as_logical_flag(cx, r));
    let filter_callframes = get(6).is_some_and(|r| as_logical_flag(cx, r));
    let numfiles = get(7).map_or(100, as_integer_val);
    if numfiles < 0 {
        return Err(cx.error("invalid 'numfiles' argument"));
    }
    let bufsize = get(8).map_or(10000, as_integer_val);
    if bufsize < 0 {
        return Err(cx.error("invalid 'bufsize' argument"));
    }
    let event = match get(9).and_then(|r| r.as_vector::<Char<'_>>()) {
        Some(ev) if ev.len() == 1 && Ref::from(ev.get(0)).sexp() != Ref::from(cx.na_string()).sexp() => {
            let s = String::from_utf8_lossy(ev.get(0).bytes());
            if cfg!(windows) {
                match s.as_ref() {
                    "elapsed" | "default" => ProfEvent::Elapsed,
                    "cpu" => return Err(cx.error("event type 'cpu' not supported on this platform")),
                    _ => return Err(cx.error("invalid 'event' argument")),
                }
            } else {
                match s.as_ref() {
                    "cpu" | "default" => ProfEvent::Cpu,
                    "elapsed" => ProfEvent::Elapsed,
                    _ => return Err(cx.error("invalid 'event' argument")),
                }
            }
        }
        _ => return Err(cx.error("invalid 'event' argument")),
    };

    // R: eval.c:892-903 — platform minimum interval floor & warning
    if cfg!(target_os = "linux") {
        if dinterval.is_nan() || dinterval < 0.01 {
            dinterval = 0.01;
            cx.warning(&format!("interval too short for this platform, using '{dinterval:.6}'"))?;
        }
    } else if dinterval.is_nan() || dinterval < 0.001 {
        dinterval = 0.001;
        cx.warning(&format!("interval too short, using '{dinterval:.6}'"))?;
    }

    if filename_str.is_empty() {
        end_rprof(cx)?;
        return Ok(());
    }

    // Stop any previous profiling session cleanly before opening the new one.
    end_rprof(cx)?;

    let path = expand_tilde(&filename_str);
    #[allow(clippy::disallowed_methods)] // inputs: profiler output file opened after the start boundary
    let file = OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&path);
    let file = match file {
        Ok(f) => f,
        Err(_) => return Err(cx.error(&format!("Rprof: cannot open profile file '{}'", path.display()))),
    };

    let interval_us = (1e6 * dinterval + 0.5) as u64;
    let mut writer = BufWriter::new(file);
    let mut header = String::new();
    if memory_profiling {
        header.push_str("memory profiling: ");
    }
    if gc_profiling {
        header.push_str("GC profiling: ");
    }
    if line_profiling {
        header.push_str("line profiling: ");
    }
    header.push_str(&format!("sample.interval={interval_us}\n"));
    let _ = writer.write_all(header.as_bytes());
    let _ = writer.flush();

    let interval = Duration::from_micros(interval_us.max(1));
    let armed_itimer = event == ProfEvent::Cpu && timer::arm_cpu_timer(cx, interval_us);
    let last_gc_count = cx.gc_stats().collections;

    let session = RprofSession {
        writer,
        interval,
        event,
        memory_profiling,
        gc_profiling,
        line_profiling,
        filter_callframes,
        numfiles: numfiles as usize,
        bufsize: bufsize as usize,
        next_sample: now_monotonic() + interval,
        last_gc_count,
        files: HashMap::new(),
        file_bytes: 0,
        overflow_error: 0,
        armed_itimer,
    };

    ensure_state(cx).rprof.borrow_mut().replace(session);
    crate::prims::state(cx).prof_active.set(true);
    cx.set_prof_tick(Some(safepoint_sample_hook));
    Ok(())
}

/// Stop active `Rprof()` sampling, flush/close the output file, and emit any
/// deferred overflow warning matching `eval.c:R_EndProfiling`.
pub fn end_rprof(cx: &mut Cx) -> RResult<()> {
    let overflow = {
        let Some(st) = cx.ext::<ProfilerState>() else {
            return Ok(());
        };
        let Some(mut sess) = st.rprof.borrow_mut().take() else {
            return Ok(());
        };
        if sess.armed_itimer {
            timer::disarm_cpu_timer();
        }
        let _ = sess.writer.flush();
        sess.overflow_error
    };
    crate::prims::state(cx).prof_active.set(false);
    cx.set_prof_tick(None);
    if overflow == 1 {
        cx.warning("source files skipped by Rprof; please increase 'numfiles'")?;
    } else if overflow == 2 {
        cx.warning("source files skipped by Rprof; please increase 'bufsize'")?;
    }
    Ok(())
}

/// Shared implementation of `do_Rprofmem` (called from both `pkgs/utils.rs`
/// and `internet.rs::do_Rprofmem`).
///
/// Argument order (GNU R `memory.c:do_Rprofmem`): `(filename, append, threshold)`.
// R: main/memory.c:do_Rprofmem, R_InitMemReporting, R_EndMemReporting
pub fn do_rprofmem(cx: &mut Cx, args: &[Root<'_>]) -> RResult<()> {
    let get = |i: usize| args.get(i).map(|r| r.bind(cx));
    let Some(filename_ref) = get(0) else {
        return Err(cx.error("invalid 'filename' argument"));
    };
    let Some(filename_vec) = filename_ref.as_vector::<Char<'_>>() else {
        return Err(cx.error("invalid 'filename' argument"));
    };
    if filename_vec.len() != 1 {
        return Err(cx.error("invalid 'filename' argument"));
    }
    let filename_str = if Ref::from(filename_vec.get(0)).sexp() == Ref::from(cx.na_string()).sexp() {
        String::new()
    } else {
        String::from_utf8_lossy(filename_vec.get(0).bytes()).into_owned()
    };
    let append = get(1).is_some_and(|r| as_logical_flag(cx, r));
    let tdbl = get(2).map_or(0.0, as_real_val);
    let threshold = if tdbl > 0.0 { if tdbl >= usize::MAX as f64 { usize::MAX } else { tdbl as usize } } else { 0 };

    if filename_str.is_empty() {
        end_rprofmem(cx);
        return Ok(());
    }

    end_rprofmem(cx);

    let path = expand_tilde(&filename_str);
    #[allow(clippy::disallowed_methods)] // inputs: profiler output file opened after the start boundary
    let file = OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&path);
    let file = match file {
        Ok(f) => f,
        Err(_) => return Err(cx.error(&format!("Rprofmem: cannot open output file '{}'", path.display()))),
    };

    ensure_state(cx).rprofmem.borrow_mut().replace(RprofmemSession { writer: BufWriter::new(file) });
    cx.set_profmem_hook(Some(threshold), Some(report_allocation_hook));
    Ok(())
}

/// Stop active `Rprofmem()` reporting and flush/close the output file.
pub fn end_rprofmem(cx: &mut Cx) {
    cx.set_profmem_hook(None, None);
    if let Some(st) = cx.ext::<ProfilerState>()
        && let Some(mut mem) = st.rprofmem.borrow_mut().take()
    {
        let _ = mem.writer.flush();
    }
}

/// Stop and flush both `Rprof()` and `Rprofmem()` on session exit (`clean_up_tail`).
pub fn shutdown_at_exit(cx: &mut Cx) {
    let _ = end_rprof(cx);
    end_rprofmem(cx);
}

/// Cold hook called from `eval::poll` (and `Sys.sleep`) whenever
/// `RtState::prof_active` is true: checks monotonic elapsed time and records
/// samples when due.
#[cold]
#[inline(never)]
pub fn poll_sample(cx: &mut Cx) {
    let now = now_monotonic();
    let due_count = {
        let Some(st) = cx.ext::<ProfilerState>() else {
            return;
        };
        if st.in_callback.get() {
            return;
        }
        let mut guard = st.rprof.borrow_mut();
        let Some(sess) = guard.as_mut() else {
            return;
        };
        if now < sess.next_sample {
            return;
        }
        // Advance deadline; cap burst count so a long sleep doesn't spam.
        let mut n = 0usize;
        while sess.next_sample <= now && n < 64 {
            sess.next_sample += sess.interval;
            n += 1;
        }
        if sess.next_sample <= now {
            sess.next_sample = now + sess.interval;
        }
        if sess.event == ProfEvent::Elapsed { n.max(1) } else { 1 }
    };
    for _ in 0..due_count {
        record_sample(cx, false);
    }
}

/// Cold hook called on native JIT exit while `ActiveNativeGuard` is still live
/// when `PROF_DUE` fired during native execution, so Tier 1 native leaf
/// closures and loops are captured in `Rprof.out` before the guard drops.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
pub(crate) fn serve_native_prof_due(cx: &Cx) {
    if cx.take_prof_due() {
        record_sample(cx, false);
    }
}

/// Callback invoked by `Cx::serve_poll` when `PROF_DUE` fired (Unix `SIGPROF`)
/// or after a GC while `Rprof` is active.
fn safepoint_sample_hook(cx: &mut Cx) {
    let (should_sample, gc_happened) = {
        let Some(st) = cx.ext::<ProfilerState>() else {
            return;
        };
        if st.in_callback.get() {
            return;
        }
        let mut guard = st.rprof.borrow_mut();
        let Some(sess) = guard.as_mut() else {
            return;
        };
        let gc_now = cx.gc_stats().collections;
        let gc_happened = gc_now > sess.last_gc_count;
        sess.last_gc_count = gc_now;
        let now = now_monotonic();
        if now >= sess.next_sample {
            sess.next_sample = now + sess.interval;
        }
        (true, gc_happened)
    };
    if should_sample {
        record_sample(cx, gc_happened);
    }
}

/// Record one `Rprof.out` sample line using `#1330`'s `FrameState` logical stack
/// (active native JIT leaf frames + `RCNTXT` function/builtin frames).
fn record_sample(cx: &Cx, gc_happened: bool) {
    let Some(st) = cx.ext::<ProfilerState>() else {
        return;
    };
    if st.in_callback.replace(true) {
        return;
    }
    struct Reset<'a>(&'a Cell<bool>);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let _reset = Reset(&st.in_callback);

    let mut guard = st.rprof.borrow_mut();
    let Some(sess) = guard.as_mut() else {
        return;
    };

    let mut line = String::with_capacity(256);
    if sess.memory_profiling {
        let rep = cx.heap_report();
        // R: memory.c:get_current_mem -> `:<smallv>:<bigv>:<nodes>:<dups>:`
        // `summaryRprof` multiplies smallv and bigv by 8 (VECREC bytes) and
        // treats nodes as bytes (`nodes_in_use * sizeof(SEXPREC)`).
        let smallv = 0u64;
        let bigv = rep.vecrecs_in_use as u64;
        let nodes = (rep.nodes_in_use as u64) * 56;
        let dups = 0u64;
        line.push_str(&format!(":{smallv}:{bigv}:{nodes}:{dups}:"));
    }

    let body_start = line.len();
    if sess.gc_profiling && gc_happened {
        line.push_str("\"<GC>\" ");
    }

    let mut new_files: Vec<(usize, String)> = Vec::new();
    let mut emit_loc = |sess: &mut RprofSession, file: &str, ln: u32, line: &mut String| {
        if !sess.line_profiling || file.is_empty() || ln == 0 {
            return;
        }
        let fnum = if let Some(&id) = sess.files.get(file) {
            id
        } else if sess.files.len() >= sess.numfiles {
            sess.overflow_error = 1;
            return;
        } else if sess.file_bytes + file.len() + 1 > sess.bufsize {
            sess.overflow_error = 2;
            return;
        } else {
            let id = sess.files.len() + 1;
            sess.files.insert(file.to_string(), id);
            sess.file_bytes += file.len() + 1;
            new_files.push((id, file.to_string()));
            id
        };
        line.push_str(&format!("{fnum}#{ln} "));
    };

    // 1. Active Tier 1 native JIT leaf frames (`#1330`), innermost first.
    let native_frames = crate::framestate::active_native_frames(cx);
    for nf in &native_frames {
        if sess.line_profiling
            && nf.span.is_known()
            && let Some(ref f) = nf.filename
        {
            emit_loc(sess, f, nf.span.line, &mut line);
        }
        line.push('"');
        push_escaped_name(&mut line, &nf.name);
        line.push_str("\" ");
    }

    // 2. Current bytecode/evaluator `R_Srcref` (`eval.c:467: lineprof(&pb, R_getCurrentSrcref())`).
    if sess.line_profiling
        && let Some((fname, span)) = crate::framestate::extract_srcref_raw(cx, cx.srcref())
        && span.is_known()
    {
        emit_loc(sess, &fname, span.line, &mut line);
    }

    // 3. Active `RCNTXT` function/builtin frames (matching GNU R `eval.c:470-530`).
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        let cf = c.callflag();
        if (cf & (ctxt::FUNCTION | ctxt::BUILTIN)) != 0 {
            let call = c.call();
            if let Some(cons) = call.as_cons() {
                let name = format_call_head(cx, cons.car());
                if !sess.filter_callframes || !is_filtered_callframe(&name) {
                    line.push('"');
                    push_escaped_name(&mut line, &name);
                    line.push_str("\" ");
                    if sess.line_profiling
                        && let Some((fname, span)) = crate::framestate::extract_srcref_raw(cx, c.srcref())
                        && span.is_known()
                    {
                        emit_loc(sess, &fname, span.line, &mut line);
                    }
                }
            }
        }
        cur = c.next();
    }

    for (id, path) in new_files {
        let _ = writeln!(sess.writer, "#File {id}: {path}");
    }
    if line.len() > body_start {
        line.push('\n');
        let _ = sess.writer.write_all(line.as_bytes());
    }
}

/// Cold `Rprofmem()` allocation callback invoked from `Core::alloc_vector*`.
fn report_allocation_hook(cx: &Cx, bytes: usize) {
    let Some(st) = cx.ext::<ProfilerState>() else {
        return;
    };
    if st.in_callback.replace(true) {
        return;
    }
    struct Reset<'a>(&'a Cell<bool>);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let _reset = Reset(&st.in_callback);

    let mut guard = st.rprofmem.borrow_mut();
    let Some(mem) = guard.as_mut() else {
        return;
    };

    // R: memory.c:R_ReportAllocation -> `<bytes> :"fn1" "fn2" \n`
    let mut line = format!("{bytes} :");
    for nf in crate::framestate::active_native_frames(cx) {
        line.push('"');
        push_escaped_name(&mut line, &nf.name);
        line.push_str("\" ");
    }
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        let cf = c.callflag();
        if (cf & (ctxt::FUNCTION | ctxt::BUILTIN)) != 0
            && let Some(cons) = c.call().as_cons()
        {
            let name = format_call_head(cx, cons.car());
            line.push('"');
            push_escaped_name(&mut line, &name);
            line.push_str("\" ");
        }
        cur = c.next();
    }
    line.push('\n');
    let _ = mem.writer.write_all(line.as_bytes());
}

fn push_escaped_name(out: &mut String, s: &str) {
    for ch in s.chars() {
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
}

/// Format the head of a call matching GNU R's `eval.c:470-520` (`sym`,
/// `pkg::fn`, `pkg:::fn`, `x$fn`, `x[[k]]`, or `<Anonymous>`).
// R: main/eval.c:doprof
fn format_call_head(cx: &Cx, fun: Ref<'_>) -> String {
    let _ = cx;
    if let Some(sym) = fun.as_sym() {
        return String::from_utf8_lossy(sym.name_bytes()).into_owned();
    }
    if let Some(cons) = fun.as_cons()
        && let Some(op_sym) = cons.car().as_sym()
    {
        let op = op_sym.name_bytes();
        if matches!(op, b"::" | b":::" | b"$")
            && let Some(c1) = cons.cdr().as_cons()
            && let Some(c2) = c1.cdr().as_cons()
            && let (Some(a1), Some(a2)) = (c1.car().as_sym(), c2.car().as_sym())
        {
            return format!(
                "{}{}{}",
                String::from_utf8_lossy(a1.name_bytes()),
                String::from_utf8_lossy(op),
                String::from_utf8_lossy(a2.name_bytes())
            );
        }
        if op == b"[["
            && let Some(c1) = cons.cdr().as_cons()
            && let Some(c2) = c1.cdr().as_cons()
            && let Some(a1) = c1.car().as_sym()
        {
            let arg2 = c2.car();
            let rhs = if let Some(s) = arg2.as_sym() {
                Some(String::from_utf8_lossy(s.name_bytes()).into_owned())
            } else if let Some(sv) = arg2.as_vector::<Char<'_>>()
                && !sv.is_empty()
            {
                Some(format!("\"{}\"", String::from_utf8_lossy(sv.get(0).bytes())))
            } else if let Some(iv) = arg2.as_vector::<i32>()
                && !iv.is_empty()
            {
                Some(iv.get(0).to_string())
            } else if let Some(rv) = arg2.as_vector::<f64>()
                && !rv.is_empty()
            {
                Some(format!("{:.0}", rv.get(0)))
            } else {
                None
            };
            if let Some(r) = rhs {
                return format!("{}[[{r}]]", String::from_utf8_lossy(a1.name_bytes()));
            }
        }
    }
    "<Anonymous>".to_string()
}

fn is_filtered_callframe(name: &str) -> bool {
    matches!(name, "eval" | "tryCatch" | "tryCatchList" | "tryCatchOne" | "doTryCatch" | "withCallingHandlers")
}

/// Platform timer support: POSIX `ITIMER_PROF` + `SIGPROF` on Unix (zero
/// threads, `fork()`-safe), no-op on non-Unix (which uses monotonic `Instant`
/// polling).
#[cfg(unix)]
mod timer {
    use robigo_rtcore::Cx;
    use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

    static ACTIVE_POLL: AtomicPtr<AtomicU32> = AtomicPtr::new(std::ptr::null_mut());

    #[allow(unsafe_code)]
    extern "C" fn sigprof_handler(_sig: libc::c_int) {
        let p = ACTIVE_POLL.load(Ordering::Acquire);
        if !p.is_null() {
            // SAFETY: `p` is the active isolate's pinned `AtomicU32` poll word,
            // cleared by `disarm_cpu_timer` before the isolate drops; `fetch_or`
            // on an atomic word is async-signal-safe.
            unsafe {
                (*p).fetch_or(robigo_heap::PROF_DUE, Ordering::Relaxed);
            }
        }
    }

    #[allow(unsafe_code)]
    pub(super) fn arm_cpu_timer(cx: &Cx, interval_us: u64) -> bool {
        ACTIVE_POLL.store(cx.poll_atomic_ptr().cast_mut(), Ordering::Release);
        // SAFETY: `sigprof_handler` is async-signal-safe (`SA_RESTART` avoids
        // interrupting blocking syscalls).
        let installed = unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = sigprof_handler as *const () as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut()) == 0
        };
        if !installed {
            ACTIVE_POLL.store(std::ptr::null_mut(), Ordering::Release);
            return false;
        }
        let secs = (interval_us / 1_000_000) as libc::time_t;
        let usecs = (interval_us % 1_000_000) as libc::suseconds_t;
        let itv = libc::itimerval {
            it_interval: libc::timeval { tv_sec: secs, tv_usec: usecs },
            it_value: libc::timeval { tv_sec: secs, tv_usec: usecs },
        };
        // SAFETY: `itv` is a valid initialized `libc::itimerval`.
        if unsafe { libc::setitimer(libc::ITIMER_PROF, &itv, std::ptr::null_mut()) } != 0 {
            ACTIVE_POLL.store(std::ptr::null_mut(), Ordering::Release);
            return false;
        }
        true
    }

    #[allow(unsafe_code)]
    pub(super) fn disarm_cpu_timer() {
        let zero = libc::itimerval {
            it_interval: libc::timeval { tv_sec: 0, tv_usec: 0 },
            it_value: libc::timeval { tv_sec: 0, tv_usec: 0 },
        };
        // SAFETY: clearing `ITIMER_PROF` and resetting `SIGPROF` to `SIG_IGN`.
        unsafe {
            let _ = libc::setitimer(libc::ITIMER_PROF, &zero, std::ptr::null_mut());
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut sa.sa_mask);
            let _ = libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut());
        }
        ACTIVE_POLL.store(std::ptr::null_mut(), Ordering::Release);
    }
}

#[cfg(not(unix))]
mod timer {
    use robigo_rtcore::Cx;

    pub(super) fn arm_cpu_timer(_cx: &Cx, _interval_us: u64) -> bool {
        false
    }

    pub(super) fn disarm_cpu_timer() {}
}
