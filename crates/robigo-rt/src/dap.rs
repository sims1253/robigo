//! Single-target debugger and Debug Adapter Protocol (DAP) server (`#148`).
//!
//! Architecture & post-G6 contracts:
//! - **Immutable `Code` blobs (`#1274`)**: breakpoints never patch or mutate
//!   published `Code` instruction blobs. Instead, [`DebugSession`] maintains an
//!   out-of-band breakpoint table indexed by normalized source path/basename and
//!   per-`code_stamp` non-mutating instrumented PC views checked only on cold
//!   `Op::SetSrcref` boundaries when `Cx::dap_active` is true.
//! - **Unified `FrameState` stack visibility (`#1330`)**: `stackTrace` consumes
//!   [`crate::framestate::walk_logical_stack`] so interpreted, bytecode VM, and
//!   Tier 1 native JIT closures appear seamlessly with exact [`SourceSpan`]s.
//! - **Forward-compatible multi-target event headers (`#147`)**: every DAP
//!   event carries reserved `robigoTarget: { taskId, isolateId, processId }`
//!   identifiers so post-G8 multi-isolate/task debugging extends without
//!   breaking the wire schema.
//! - **Start Image & single-thread invariants**: [`DebugSession`] declares
//!   [`robigo_rtcore::impl_blocking_ext!`] (refuses snapshotting while attached;
//!   never installed on normal startup) and spawns **zero** background threads.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::rc::Rc;

use robigo_heap::types::*;
use robigo_rtcore::{Cx, RResult, Ref, ctxt};

use crate::framestate::{LogicalFrame, LogicalFrameKind, SourceSpan};

/// Reserved multi-target identity header emitted on every DAP event so
/// post-G8 `#147` multi-isolate/task debugging extends without breaking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetIds {
    pub task_id: u64,
    pub isolate_id: u64,
    pub process_id: u32,
}

impl TargetIds {
    #[allow(clippy::disallowed_methods)] // inputs: DAP session blocks start-image snapshots
    pub fn single_target(isolate_id: u64) -> Self {
        Self { task_id: 1, isolate_id, process_id: std::process::id() }
    }

    fn to_json(self) -> Json {
        let mut m = BTreeMap::new();
        m.insert("taskId".into(), Json::Int(self.task_id as i64));
        m.insert("isolateId".into(), Json::Int(self.isolate_id as i64));
        m.insert("processId".into(), Json::Int(i64::from(self.process_id)));
        Json::Object(m)
    }
}

/// One user-configured source breakpoint (non-mutating side-table entry).
#[derive(Clone, Debug)]
pub struct SourceBreakpoint {
    pub id: u32,
    pub line: u32,
    pub condition: Option<String>,
}

/// Non-mutating instrumented view entry for a `(code_stamp, vm_pc)` site.
#[derive(Clone, Copy, Debug)]
struct CodeBreakpointHit {
    bp_id: u32,
    line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepMode {
    Continue,
    StepIn,
    StepOver { target_depth: usize },
    StepOut { target_depth: usize },
}

/// Per-isolate single-target debugger & DAP session.
///
/// Installed lazily only when a debugger attaches (`--dap` or programmatic
/// attach); declares snapshot-blocking policy via
/// [`robigo_rtcore::impl_blocking_ext!`].
pub struct DebugSession {
    inner: RefCell<SessionInner>,
    in_dap: Rc<Cell<bool>>,
}

struct InDapGuard(Rc<Cell<bool>>);
impl Drop for InDapGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn enter_dap(cx: &Cx) -> Option<InDapGuard> {
    let sess = cx.ext::<DebugSession>()?;
    if sess.in_dap.replace(true) {
        return None;
    }
    Some(InDapGuard(Rc::clone(&sess.in_dap)))
}

robigo_rtcore::impl_blocking_ext!(DebugSession);

struct SessionInner {
    reader: Box<dyn BufRead>,
    writer: Box<dyn Write>,
    seq: i64,
    target_ids: TargetIds,
    next_bp_id: u32,
    /// Normalized full path -> breakpoints.
    breakpoints_by_path: HashMap<String, Vec<SourceBreakpoint>>,
    /// Basename -> breakpoints (fallback when R `srcfile$filename` is relative).
    breakpoints_by_basename: HashMap<String, Vec<SourceBreakpoint>>,
    /// Cached non-mutating instrumented view: `code_stamp` -> `vm_pc` -> matching breakpoint.
    code_views: HashMap<u64, HashMap<usize, CodeBreakpointHit>>,
    step_mode: StepMode,
    stop_on_entry: bool,
    stopped_entry_once: bool,
    pause_requested: bool,
    terminated: bool,
    launch_program: Option<String>,
    /// Snapshot of frames captured at the current stop, for `scopes`/`variables`/`evaluate`.
    stopped_frames: Vec<StoppedFrame>,
    /// Last stop `(file, line, depth)` so stepping advances to a new statement.
    last_stop_loc: Option<(String, u32, usize)>,
    /// Original `(ref_eval, native_jit::Config)` saved while breakpoints/stepping
    /// route evaluation through the cold reference AST evaluator.
    saved_eval_mode: Option<(bool, crate::native_jit::Config)>,
}

#[derive(Clone)]
struct StoppedFrame {
    frame_id: i64,
    logical: LogicalFrame,
}

impl SessionInner {
    fn new(reader: Box<dyn BufRead>, writer: Box<dyn Write>, target_ids: TargetIds) -> Self {
        Self {
            reader,
            writer,
            seq: 1,
            target_ids,
            next_bp_id: 1,
            breakpoints_by_path: HashMap::new(),
            breakpoints_by_basename: HashMap::new(),
            code_views: HashMap::new(),
            step_mode: StepMode::Continue,
            stop_on_entry: false,
            stopped_entry_once: false,
            pause_requested: false,
            terminated: false,
            launch_program: None,
            stopped_frames: Vec::new(),
            last_stop_loc: None,
            saved_eval_mode: None,
        }
    }

    fn next_seq(&mut self) -> i64 {
        let s = self.seq;
        self.seq += 1;
        s
    }

    fn has_breakpoints_or_stepping(&self) -> bool {
        !self.breakpoints_by_path.is_empty()
            || self.step_mode != StepMode::Continue
            || (self.stop_on_entry && !self.stopped_entry_once)
            || self.pause_requested
    }

    fn send_json(&mut self, msg: &Json) -> std::io::Result<()> {
        let body = msg.encode();
        write!(self.writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
        self.writer.flush()
    }

    fn send_event(&mut self, event: &str, mut body: BTreeMap<String, Json>) -> std::io::Result<()> {
        body.insert("robigoTarget".into(), self.target_ids.to_json());
        let mut msg = BTreeMap::new();
        msg.insert("seq".into(), Json::Int(self.next_seq()));
        msg.insert("type".into(), Json::Str("event".into()));
        msg.insert("event".into(), Json::Str(event.into()));
        msg.insert("body".into(), Json::Object(body));
        self.send_json(&Json::Object(msg))
    }

    fn send_response(&mut self, req_seq: i64, command: &str, body: Option<Json>) -> std::io::Result<()> {
        let mut msg = BTreeMap::new();
        msg.insert("seq".into(), Json::Int(self.next_seq()));
        msg.insert("type".into(), Json::Str("response".into()));
        msg.insert("request_seq".into(), Json::Int(req_seq));
        msg.insert("success".into(), Json::Bool(true));
        msg.insert("command".into(), Json::Str(command.into()));
        if let Some(b) = body {
            msg.insert("body".into(), b);
        }
        self.send_json(&Json::Object(msg))
    }

    fn send_error_response(&mut self, req_seq: i64, command: &str, err_msg: &str) -> std::io::Result<()> {
        let mut msg = BTreeMap::new();
        msg.insert("seq".into(), Json::Int(self.next_seq()));
        msg.insert("type".into(), Json::Str("response".into()));
        msg.insert("request_seq".into(), Json::Int(req_seq));
        msg.insert("success".into(), Json::Bool(false));
        msg.insert("command".into(), Json::Str(command.into()));
        msg.insert("message".into(), Json::Str(err_msg.into()));
        self.send_json(&Json::Object(msg))
    }

    fn read_message(&mut self) -> std::io::Result<Option<Json>> {
        let mut content_len: Option<usize> = None;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.reader.read_line(&mut line)?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                if content_len.is_some() {
                    break;
                }
                continue;
            }
            if let Some(rest) =
                trimmed.strip_prefix("Content-Length:").or_else(|| trimmed.strip_prefix("content-length:"))
            {
                content_len = rest.trim().parse::<usize>().ok();
            }
        }
        let len = content_len.unwrap_or(0);
        const MAX_DAP_BODY: usize = 16 * 1024 * 1024;
        if len > MAX_DAP_BODY {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("DAP Content-Length {len} exceeds {MAX_DAP_BODY} byte limit"),
            ));
        }
        let mut buf = vec![0u8; len];
        self.reader.read_exact(&mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        match parse_json(&text) {
            Ok(v) => Ok(Some(v)),
            Err(e) => Err(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        }
    }

    fn match_breakpoint(&self, filename: &str, line: u32) -> Option<SourceBreakpoint> {
        if line == 0 || filename.is_empty() {
            return None;
        }
        let norm = normalize_path(filename);
        if let Some(list) = self.breakpoints_by_path.get(&norm)
            && let Some(bp) = list.iter().find(|b| b.line == line)
        {
            return Some(bp.clone());
        }
        let base = path_basename(&norm);
        if let Some(list) = self.breakpoints_by_basename.get(&base)
            && let Some(bp) = list.iter().find(|b| b.line == line)
        {
            return Some(bp.clone());
        }
        None
    }

    fn set_source_breakpoints(&mut self, path: &str, specs: Vec<(u32, Option<String>)>) -> Vec<SourceBreakpoint> {
        let norm = normalize_path(path);
        let base = path_basename(&norm);
        let mut created = Vec::with_capacity(specs.len());
        for (line, condition) in specs {
            let id = self.next_bp_id;
            self.next_bp_id += 1;
            created.push(SourceBreakpoint { id, line, condition });
        }
        if created.is_empty() {
            self.breakpoints_by_path.remove(&norm);
            self.breakpoints_by_basename.remove(&base);
        } else {
            self.breakpoints_by_path.insert(norm, created.clone());
            self.breakpoints_by_basename.insert(base, created.clone());
        }
        // Invalidate cached non-mutating code views (never mutates `Code` blobs!).
        self.code_views.clear();
        created
    }
}

fn normalize_path(p: &str) -> String {
    p.replace('\\', "/")
}

fn path_basename(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string())
}

/// Attach a DAP session over arbitrary buffered `Read`/`Write` streams (used
/// by stdio `--dap`, TCP `--dap=HOST:PORT`, and in-process tests).
pub fn attach_io(cx: &mut Cx, reader: Box<dyn BufRead>, writer: Box<dyn Write>) {
    let isolate_id = cx.scope_serial().max(1);
    let target_ids = TargetIds::single_target(isolate_id);
    cx.set_ext(DebugSession {
        inner: RefCell::new(SessionInner::new(reader, writer, target_ids)),
        in_dap: Rc::new(Cell::new(false)),
    });
}

/// Attach a DAP session over process stdin/stdout (`--dap`).
///
/// Redirects R console stdout to stderr so `Rprintf`/`cat`/`print` output never
/// interleaves with stdout `Content-Length:` DAP wire framing.
pub fn attach_stdio(cx: &mut Cx) {
    cx.replace_console(robigo_rtcore::Console::new(Box::new(std::io::stderr()), Box::new(std::io::stderr())));
    let reader: Box<dyn BufRead> = Box::new(BufReader::new(std::io::stdin()));
    let writer: Box<dyn Write> = Box::new(std::io::stdout());
    attach_io(cx, reader, writer);
}

/// Attach a DAP session over a single accepted TCP connection (`--dap=HOST:PORT`).
/// Prints `ROBIGO_DAP_ADDR=<local_addr>` to stderr before waiting for the client
/// so editors and test harnesses can connect when port `0` is requested.
pub fn attach_tcp(cx: &mut Cx, addr: &str) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    if !local.ip().is_loopback() {
        let _ = writeln!(
            std::io::stderr(),
            "warning: DAP server on {local} accepts unauthenticated connections that can execute arbitrary R code"
        );
    }
    let _ = writeln!(std::io::stderr(), "ROBIGO_DAP_ADDR={local}");
    let (stream, _) = listener.accept()?;
    let read_stream = stream.try_clone()?;
    let reader: Box<dyn BufRead> = Box::new(BufReader::new(read_stream));
    let writer: Box<dyn Write> = Box::new(stream);
    attach_io(cx, reader, writer);
    Ok(())
}

/// Whether the active DAP session has been terminated or disconnected.
pub fn is_terminated(cx: &Cx) -> bool {
    cx.ext::<DebugSession>().is_some_and(|s| s.inner.borrow().terminated)
}

/// Synchronize the isolate's evaluation mode with the debugger's armed state:
/// route execution through the cold reference AST evaluator (`ref_eval`) and
/// disable Tier 1 native JIT while breakpoints or stepping are active, then
/// restore the original configuration when disarmed/detached. Doing this out of
/// band keeps `vm::run`, `args::apply`, and native JIT hot paths completely
/// free of debugger checks.
fn sync_jit_bypass(cx: &mut Cx) {
    let action = {
        let Some(sess) = cx.ext::<DebugSession>() else {
            return;
        };
        let mut inner = sess.inner.borrow_mut();
        let want_bypass = !inner.terminated && inner.has_breakpoints_or_stepping();
        if want_bypass {
            if inner.saved_eval_mode.is_none() {
                let st = crate::prims::state(cx);
                let cur_ref = st.ref_eval.get();
                let cur_jit = st.native_jit_cfg.get();
                inner.saved_eval_mode = Some((cur_ref, cur_jit));
                Some((true, crate::native_jit::Config { loops: false, closures: false, ..cur_jit }))
            } else {
                None
            }
        } else {
            inner.saved_eval_mode.take()
        }
    };
    if let Some((ref_eval, cfg)) = action {
        crate::prims::state(cx).ref_eval.set(ref_eval);
        crate::install_runtime_hooks(cx, ref_eval);
        crate::native_jit::set_config(cx, cfg);
    }
}

/// Detach any active debugger session on `cx`.
pub fn detach(cx: &mut Cx) {
    if let Some(sess) = cx.ext::<DebugSession>() {
        let mut inner = sess.inner.borrow_mut();
        inner.terminated = true;
    }
    sync_jit_bypass(cx);
}

/// Whether Tier 1 native JIT should stay in the bytecode VM so breakpoints and
/// stepping hit every statement without patching immutable `Code` blobs.
#[inline]
pub fn should_bypass_jit(cx: &Cx) -> bool {
    let Some(sess) = cx.ext::<DebugSession>() else {
        return false;
    };
    if sess.in_dap.get() {
        return false;
    }
    sess.inner.borrow().has_breakpoints_or_stepping()
}

/// Run the initial DAP handshake (`initialize` -> `launch`/`attach` ->
/// `setBreakpoints` -> `configurationDone`), returning the optional `program`
/// path requested by `launch`.
pub fn handshake(cx: &mut Cx) -> RResult<Option<String>> {
    let Some(_reset) = enter_dap(cx) else {
        return Ok(None);
    };

    loop {
        let msg = {
            let Some(sess) = cx.ext::<DebugSession>() else {
                return Ok(None);
            };
            let mut inner = sess.inner.borrow_mut();
            match inner.read_message() {
                Ok(Some(m)) => m,
                Ok(None) | Err(_) => {
                    inner.terminated = true;
                    drop(inner);
                    sync_jit_bypass(cx);
                    return Ok(None);
                }
            }
        };
        let done = handle_dap_request(cx, &msg, false)?;
        if done {
            sync_jit_bypass(cx);
            let prog = cx.ext::<DebugSession>().and_then(|s| s.inner.borrow().launch_program.clone());
            return Ok(prog);
        }
    }
}

/// Emit DAP `exited` and `terminated` events (with reserved `robigoTarget`
/// headers) when the debugged program finishes.
pub fn finish_session(cx: &mut Cx, exit_code: i32) {
    if let Some(sess) = cx.ext::<DebugSession>() {
        let mut inner = sess.inner.borrow_mut();
        if !inner.terminated {
            let mut exit_body = BTreeMap::new();
            exit_body.insert("exitCode".into(), Json::Int(i64::from(exit_code)));
            let _ = inner.send_event("exited", exit_body);
            let _ = inner.send_event("terminated", BTreeMap::new());
            inner.terminated = true;
        }
    }
    sync_jit_bypass(cx);
}

/// Cold statement-boundary hook called by `vm.rs` on `Op::SetSrcref` (`g == 1`)
/// only when `Cx::dap_active` is true.
///
/// Checks non-mutating source/PC breakpoints and stepping state; if triggered,
/// emits a DAP `stopped` event and services DAP inspection/control requests
/// until `continue`/`next`/`stepIn`/`stepOut`/`disconnect`/`terminate`.
#[cold]
#[inline(never)]
pub(crate) fn on_vm_statement(cx: &mut Cx, code_stamp: u64, vm_pc: usize) -> RResult<()> {
    let Some(sess) = cx.ext::<DebugSession>() else {
        return Ok(());
    };
    if sess.in_dap.get() {
        return Ok(());
    }
    // Cheap guard before extracting srcref/filename String or walking contexts.
    {
        let inner = sess.inner.borrow();
        if inner.terminated
            || (!inner.has_breakpoints_or_stepping()
                && !inner.pause_requested
                && !(inner.stop_on_entry && !inner.stopped_entry_once))
        {
            return Ok(());
        }
    }

    let (filename, span) =
        crate::framestate::extract_srcref_raw(cx, cx.srcref()).unwrap_or_else(|| (String::new(), SourceSpan::UNKNOWN));
    if !span.is_known() {
        return Ok(());
    }
    let depth = logical_call_depth(cx);

    // Check breakpoint / entry / step / pause conditions.
    let stop_reason: Option<(&'static str, Vec<u32>, Option<String>)> = {
        let mut inner = sess.inner.borrow_mut();
        if inner.terminated {
            return Ok(());
        }
        // Avoid re-stopping twice on the exact same statement location.
        let same_loc =
            inner.last_stop_loc.as_ref().is_some_and(|(f, l, d)| *l == span.line && *d == depth && *f == filename);

        if inner.pause_requested {
            inner.pause_requested = false;
            Some(("pause", Vec::new(), None))
        } else if inner.stop_on_entry && !inner.stopped_entry_once {
            inner.stopped_entry_once = true;
            Some(("entry", Vec::new(), None))
        } else if code_stamp != 0
            && let Some(hit) = inner.code_views.get(&code_stamp).and_then(|m| m.get(&vm_pc)).copied()
        {
            if same_loc {
                None
            } else {
                let cond = inner.match_breakpoint(&filename, hit.line).and_then(|b| b.condition);
                Some(("breakpoint", vec![hit.bp_id], cond))
            }
        } else if let Some(bp) = inner.match_breakpoint(&filename, span.line) {
            if same_loc {
                None
            } else {
                if code_stamp != 0 {
                    // Cache non-mutating instrumented view `(code_stamp, vm_pc) -> bp`.
                    inner
                        .code_views
                        .entry(code_stamp)
                        .or_default()
                        .insert(vm_pc, CodeBreakpointHit { bp_id: bp.id, line: bp.line });
                }
                Some(("breakpoint", vec![bp.id], bp.condition))
            }
        } else if !same_loc {
            match inner.step_mode {
                StepMode::Continue => None,
                StepMode::StepIn => Some(("step", Vec::new(), None)),
                StepMode::StepOver { target_depth } if depth <= target_depth => Some(("step", Vec::new(), None)),
                StepMode::StepOut { target_depth } if depth <= target_depth => Some(("step", Vec::new(), None)),
                _ => None,
            }
        } else {
            None
        }
    };

    let Some((reason, hit_ids, cond_expr)) = stop_reason else {
        return Ok(());
    };

    // Guard re-entrancy while evaluating breakpoint condition or running DAP loop.
    let Some(_reset) = enter_dap(cx) else {
        return Ok(());
    };

    // Evaluate optional conditional breakpoint expression in current frame.
    if let Some(cond) = cond_expr
        && !cond.trim().is_empty()
        && !eval_condition_truthy(cx, &cond)
    {
        return Ok(());
    }

    // Snapshot logical stack (`#1330`: active native JIT leaf frames + RCNTXT frames).
    let mut frames = crate::framestate::walk_logical_stack(cx);
    // Attach the exact current statement span to the innermost frame if unknown or updated.
    if let Some(top) = frames.first_mut() {
        top.span = span;
        if !filename.is_empty() {
            top.filename = Some(filename.clone());
        }
        top.code_stamp = Some(code_stamp);
        top.vm_pc = Some(vm_pc as u32);
    } else {
        frames.push(LogicalFrame {
            name: "<top-level>".into(),
            code_stamp: Some(code_stamp),
            vm_pc: Some(vm_pc as u32),
            native_pc: None,
            span,
            filename: (!filename.is_empty()).then_some(filename.clone()),
            kind: LogicalFrameKind::BytecodeVm,
            is_inlined: false,
            context_id: None,
        });
    }

    {
        let Some(sess) = cx.ext::<DebugSession>() else {
            return Ok(());
        };
        let mut inner = sess.inner.borrow_mut();
        inner.last_stop_loc = Some((filename, span.line, depth));
        inner.stopped_frames = frames
            .into_iter()
            .enumerate()
            .map(|(idx, logical)| StoppedFrame { frame_id: (idx + 1) as i64, logical })
            .collect();

        let mut body = BTreeMap::new();
        body.insert("reason".into(), Json::Str(reason.into()));
        body.insert("threadId".into(), Json::Int(1));
        body.insert("allThreadsStopped".into(), Json::Bool(true));
        if !hit_ids.is_empty() {
            body.insert(
                "hitBreakpointIds".into(),
                Json::Array(hit_ids.into_iter().map(|id| Json::Int(i64::from(id))).collect()),
            );
        }
        let _ = inner.send_event("stopped", body);
    }

    // Service DAP requests until the client resumes (`continue`/`next`/`stepIn`/`stepOut`) or disconnects.
    loop {
        let msg = {
            let Some(sess) = cx.ext::<DebugSession>() else {
                return Ok(());
            };
            let mut inner = sess.inner.borrow_mut();
            match inner.read_message() {
                Ok(Some(m)) => m,
                Ok(None) | Err(_) => {
                    inner.terminated = true;
                    drop(inner);
                    sync_jit_bypass(cx);
                    return Ok(());
                }
            }
        };
        match handle_dap_request(cx, &msg, true) {
            Ok(true) => {
                sync_jit_bypass(cx);
                return Ok(());
            }
            Ok(false) => {}
            Err(e) => {
                sync_jit_bypass(cx);
                return Err(e);
            }
        }
    }
}

/// Handle one DAP request message. Returns `true` when the handshake or pause
/// loop should resume execution.
fn handle_dap_request(cx: &mut Cx, msg: &Json, paused: bool) -> RResult<bool> {
    let req_seq = msg.get_i64("seq").unwrap_or(0);
    let command = msg.get_str("command").unwrap_or("");
    let args = msg.get("arguments");

    let Some(sess) = cx.ext::<DebugSession>() else {
        return Ok(true);
    };

    match command {
        "initialize" => {
            let mut inner = sess.inner.borrow_mut();
            let mut caps = BTreeMap::new();
            caps.insert("supportsConfigurationDoneRequest".into(), Json::Bool(true));
            caps.insert("supportsEvaluateForHovers".into(), Json::Bool(true));
            caps.insert("supportsConditionalBreakpoints".into(), Json::Bool(true));
            caps.insert("supportsTerminateRequest".into(), Json::Bool(true));
            caps.insert("supportsStepBack".into(), Json::Bool(false));
            caps.insert("xRobigoTarget".into(), inner.target_ids.to_json());
            let _ = inner.send_response(req_seq, command, Some(Json::Object(caps)));
            let _ = inner.send_event("initialized", BTreeMap::new());
            Ok(false)
        }
        "launch" | "attach" => {
            let mut inner = sess.inner.borrow_mut();
            if let Some(a) = args {
                if let Some(p) = a.get_str("program") {
                    inner.launch_program = Some(p.to_string());
                }
                if let Some(stop) = a.get_bool("stopOnEntry") {
                    inner.stop_on_entry = stop;
                }
            }
            let _ = inner.send_response(req_seq, command, None);
            Ok(false)
        }
        "setBreakpoints" => {
            let mut inner = sess.inner.borrow_mut();
            let path = args.and_then(|a| a.get("source")).and_then(|s| s.get_str("path")).unwrap_or("").to_string();
            let mut specs = Vec::new();
            if let Some(arr) = args.and_then(|a| a.get("breakpoints")).and_then(Json::as_array) {
                for item in arr {
                    if let Some(ln) = item.get_i64("line")
                        && ln > 0
                        && let Ok(line_u32) = u32::try_from(ln)
                    {
                        let cond = item.get_str("condition").map(str::to_string);
                        specs.push((line_u32, cond));
                    }
                }
            }
            let created = inner.set_source_breakpoints(&path, specs);
            let bps_json: Vec<Json> = created
                .into_iter()
                .map(|bp| {
                    let mut m = BTreeMap::new();
                    m.insert("id".into(), Json::Int(i64::from(bp.id)));
                    m.insert("verified".into(), Json::Bool(true));
                    m.insert("line".into(), Json::Int(i64::from(bp.line)));
                    Json::Object(m)
                })
                .collect();
            let mut body = BTreeMap::new();
            body.insert("breakpoints".into(), Json::Array(bps_json));
            let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            Ok(false)
        }
        "setExceptionBreakpoints" => {
            let mut inner = sess.inner.borrow_mut();
            let _ = inner.send_response(req_seq, command, None);
            Ok(false)
        }
        "configurationDone" => {
            let mut inner = sess.inner.borrow_mut();
            let _ = inner.send_response(req_seq, command, None);
            Ok(!paused)
        }
        "threads" => {
            let mut inner = sess.inner.borrow_mut();
            let mut t = BTreeMap::new();
            t.insert("id".into(), Json::Int(1));
            t.insert("name".into(), Json::Str(format!("main (isolate {})", inner.target_ids.isolate_id)));
            let mut body = BTreeMap::new();
            body.insert("threads".into(), Json::Array(vec![Json::Object(t)]));
            let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            Ok(false)
        }
        "stackTrace" => {
            let mut inner = sess.inner.borrow_mut();
            let start = args.and_then(|a| a.get_i64("startFrame")).unwrap_or(0).max(0) as usize;
            let levels = args.and_then(|a| a.get_i64("levels")).unwrap_or(0);
            let total = inner.stopped_frames.len();
            let clamped_start = start.min(total);
            let slice_end = if levels > 0 {
                clamped_start.saturating_add(usize::try_from(levels).unwrap_or(usize::MAX)).min(total)
            } else {
                total
            };
            let frames_json: Vec<Json> = inner.stopped_frames[clamped_start..slice_end]
                .iter()
                .map(|sf| {
                    let mut m = BTreeMap::new();
                    m.insert("id".into(), Json::Int(sf.frame_id));
                    m.insert("name".into(), Json::Str(sf.logical.name.clone()));
                    m.insert("line".into(), Json::Int(i64::from(sf.logical.span.line)));
                    m.insert("column".into(), Json::Int(i64::from(sf.logical.span.col.max(1))));
                    if sf.logical.span.end_line != 0 {
                        m.insert("endLine".into(), Json::Int(i64::from(sf.logical.span.end_line)));
                        m.insert("endColumn".into(), Json::Int(i64::from(sf.logical.span.end_col.max(1))));
                    }
                    if let Some(ref fname) = sf.logical.filename {
                        let mut src = BTreeMap::new();
                        src.insert("name".into(), Json::Str(path_basename(fname)));
                        src.insert("path".into(), Json::Str(fname.clone()));
                        m.insert("source".into(), Json::Object(src));
                    }
                    let hint = match sf.logical.kind {
                        LogicalFrameKind::NativeJitClosure | LogicalFrameKind::NativeJitLoop => "subtle",
                        LogicalFrameKind::Builtin => "label",
                        LogicalFrameKind::BytecodeVm | LogicalFrameKind::Interpreted => "normal",
                    };
                    m.insert("presentationHint".into(), Json::Str(hint.into()));
                    Json::Object(m)
                })
                .collect();
            let mut body = BTreeMap::new();
            body.insert("stackFrames".into(), Json::Array(frames_json));
            body.insert("totalFrames".into(), Json::Int(total as i64));
            let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            Ok(false)
        }
        "scopes" => {
            let mut inner = sess.inner.borrow_mut();
            let frame_id = args.and_then(|a| a.get_i64("frameId")).unwrap_or(1).max(1);
            // Encode variablesReference: `frame_id * 2` = Locals, `1` = Global.
            let mut locals = BTreeMap::new();
            locals.insert("name".into(), Json::Str("Locals".into()));
            locals.insert("variablesReference".into(), Json::Int(frame_id * 2));
            locals.insert("expensive".into(), Json::Bool(false));

            let mut globals = BTreeMap::new();
            globals.insert("name".into(), Json::Str("Global".into()));
            globals.insert("variablesReference".into(), Json::Int(1));
            globals.insert("expensive".into(), Json::Bool(false));

            let mut body = BTreeMap::new();
            body.insert("scopes".into(), Json::Array(vec![Json::Object(locals), Json::Object(globals)]));
            let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            Ok(false)
        }
        "variables" => {
            let var_ref = args.and_then(|a| a.get_i64("variablesReference")).unwrap_or(1);
            let context_id = {
                let inner = sess.inner.borrow();
                if var_ref <= 1 {
                    None
                } else {
                    let frame_id = var_ref / 2;
                    inner.stopped_frames.iter().find(|f| f.frame_id == frame_id).and_then(|f| f.logical.context_id)
                }
            };
            let vars = collect_env_variables(cx, context_id);
            let mut body = BTreeMap::new();
            body.insert("variables".into(), Json::Array(vars));
            if let Some(sess) = cx.ext::<DebugSession>() {
                let mut inner = sess.inner.borrow_mut();
                let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            }
            Ok(false)
        }
        "evaluate" => {
            let expr = args.and_then(|a| a.get_str("expression")).unwrap_or("").to_string();
            let frame_id = args.and_then(|a| a.get_i64("frameId"));
            let context_id = {
                let inner = sess.inner.borrow();
                frame_id
                    .and_then(|fid| inner.stopped_frames.iter().find(|f| f.frame_id == fid))
                    .and_then(|f| f.logical.context_id)
            };
            let res = eval_in_frame(cx, &expr, context_id);
            if let Some(sess) = cx.ext::<DebugSession>() {
                let mut inner = sess.inner.borrow_mut();
                match res {
                    Ok((result_str, type_str)) => {
                        let mut body = BTreeMap::new();
                        body.insert("result".into(), Json::Str(result_str));
                        body.insert("type".into(), Json::Str(type_str));
                        body.insert("variablesReference".into(), Json::Int(0));
                        let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
                    }
                    Err(err_msg) => {
                        let _ = inner.send_error_response(req_seq, command, &err_msg);
                    }
                }
            }
            Ok(false)
        }
        "continue" => {
            let mut inner = sess.inner.borrow_mut();
            inner.step_mode = StepMode::Continue;
            // Clear `last_stop_loc` so hitting the same breakpoint on a
            // subsequent loop iteration always stops.
            inner.last_stop_loc = None;
            let mut body = BTreeMap::new();
            body.insert("allThreadsContinued".into(), Json::Bool(true));
            let _ = inner.send_response(req_seq, command, Some(Json::Object(body)));
            Ok(true)
        }
        "next" => {
            let depth = logical_call_depth(cx);
            let mut inner = sess.inner.borrow_mut();
            inner.step_mode = StepMode::StepOver { target_depth: depth };
            let _ = inner.send_response(req_seq, command, None);
            Ok(true)
        }
        "stepIn" => {
            let mut inner = sess.inner.borrow_mut();
            inner.step_mode = StepMode::StepIn;
            let _ = inner.send_response(req_seq, command, None);
            Ok(true)
        }
        "stepOut" => {
            let depth = logical_call_depth(cx);
            let mut inner = sess.inner.borrow_mut();
            inner.step_mode = StepMode::StepOut { target_depth: depth.saturating_sub(1) };
            let _ = inner.send_response(req_seq, command, None);
            Ok(true)
        }
        "pause" => {
            let mut inner = sess.inner.borrow_mut();
            inner.pause_requested = true;
            let _ = inner.send_response(req_seq, command, None);
            Ok(false)
        }
        "disconnect" => {
            let mut inner = sess.inner.borrow_mut();
            let _ = inner.send_response(req_seq, command, None);
            let _ = inner.send_event("terminated", BTreeMap::new());
            inner.terminated = true;
            drop(inner);
            Ok(true)
        }
        "terminate" => {
            let mut inner = sess.inner.borrow_mut();
            let _ = inner.send_response(req_seq, command, None);
            let _ = inner.send_event("terminated", BTreeMap::new());
            inner.terminated = true;
            drop(inner);
            if paused { Err(cx.exit(robigo_rtcore::Exit::new(robigo_rtcore::ExitKind::Interrupt))) } else { Ok(true) }
        }
        other => {
            let mut inner = sess.inner.borrow_mut();
            let _ = inner.send_error_response(req_seq, other, &format!("unsupported DAP command: {other}"));
            Ok(false)
        }
    }
}

fn logical_call_depth(cx: &Cx) -> usize {
    let mut depth = 0usize;
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        if (c.callflag() & (ctxt::FUNCTION | ctxt::BUILTIN)) != 0 {
            depth += 1;
        }
        cur = c.next();
    }
    depth
}

/// Inspect bindings of `env` (frame `cloenv` or `.GlobalEnv`) WITHOUT
/// forcing any promises (`<promise>` shown for unevaluated `PROMSXP`).
fn collect_env_variables(cx: &mut Cx, context_id: Option<robigo_rtcore::ContextId>) -> Vec<Json> {
    let mut vars = Vec::new();
    cx.scope(|cx, s| {
        let env = match context_id.and_then(|id| cx.context(id)) {
            Some(c) if c.cloenv().sexptype() == ENVSXP => s.root(cx, c.cloenv()),
            _ => s.root(cx, cx.global_env()),
        };
        let syms_out = s.out(cx);
        let syms_r = syms_out.root();
        if cx.env_symbols(env, syms_out).is_err() {
            return;
        }
        let n = syms_r.bind(cx).as_vector::<Ref<'_>>().map_or(0, |v| v.len());
        let mut entries: Vec<(String, String, &'static str)> = Vec::with_capacity(n);
        for i in 0..n {
            let (sym_root, name_str) = {
                let Some(sv) = syms_r.bind(cx).as_vector::<Ref<'_>>() else {
                    break;
                };
                let elem = sv.get(i);
                let Some(sym) = elem.as_sym() else {
                    continue;
                };
                let name = String::from_utf8_lossy(sym.name(cx).bytes()).into_owned();
                (s.root(cx, elem), name)
            };
            let val_out = s.out(cx);
            let val_r = val_out.root();
            if cx.find_var_in_frame3(env, sym_root, false, val_out).is_err() {
                continue;
            }
            let val = val_r.bind(cx);
            if val.sexp() == cx.unbound().sexp() {
                continue;
            }
            let (rendered, ty) = format_var_no_force(cx, val);
            entries.push((name_str, rendered, ty));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, rendered, ty) in entries {
            let mut m = BTreeMap::new();
            m.insert("name".into(), Json::Str(name));
            m.insert("value".into(), Json::Str(rendered));
            m.insert("type".into(), Json::Str(ty.into()));
            m.insert("variablesReference".into(), Json::Int(0));
            vars.push(Json::Object(m));
        }
    });
    vars
}

fn format_var_no_force(cx: &Cx, val: Ref<'_>) -> (String, &'static str) {
    match val.sexptype() {
        PROMSXP => ("<promise>".into(), "promise"),
        NILSXP => ("NULL".into(), "NULL"),
        LGLSXP => {
            let s = val.as_ints().map_or_else(
                || "logical()".into(),
                |sl| {
                    let preview: Vec<&str> = sl
                        .iter()
                        .take(8)
                        .map(|&v| match v {
                            0 => "FALSE",
                            1 => "TRUE",
                            _ => "NA",
                        })
                        .collect();
                    preview.join(" ")
                },
            );
            (s, "logical")
        }
        INTSXP => {
            let s = val.as_ints().map_or_else(
                || "integer()".into(),
                |sl| {
                    let preview: Vec<String> =
                        sl.iter().take(8).map(|&v| if v == i32::MIN { "NA".into() } else { v.to_string() }).collect();
                    preview.join(" ")
                },
            );
            (s, "integer")
        }
        REALSXP => {
            let s = val.as_vector::<f64>().map_or_else(
                || "double()".into(),
                |v| {
                    let preview: Vec<String> = (0..v.len().min(8)).map(|i| format!("{}", v.get(i))).collect();
                    preview.join(" ")
                },
            );
            (s, "double")
        }
        STRSXP => {
            let s = val.as_vector::<robigo_rtcore::Char<'_>>().map_or_else(
                || "character()".into(),
                |sv| {
                    let mut parts = Vec::new();
                    for i in 0..sv.len().min(4) {
                        parts.push(format!("\"{}\"", String::from_utf8_lossy(sv.get(i).bytes())));
                    }
                    parts.join(" ")
                },
            );
            (s, "character")
        }
        CLOSXP => ("function(...)".into(), "closure"),
        ENVSXP => ("<environment>".into(), "environment"),
        VECSXP => (format!("list(length={})", val.len().unwrap_or(0)), "list"),
        _ => (crate::repl::deparse_call_line(cx, val), "object"),
    }
}

fn eval_condition_truthy(cx: &mut Cx, expr: &str) -> bool {
    let ctx_id = {
        let mut cur = Some(cx.global_context());
        let mut found = None;
        while let Some(c) = cur {
            if (c.callflag() & ctxt::FUNCTION) != 0 && c.cloenv().sexptype() == ENVSXP {
                found = Some(c.id());
                break;
            }
            cur = c.next();
        }
        found
    };
    matches!(eval_in_frame(cx, expr, ctx_id), Ok((val, ty)) if ty == "logical" && val == "TRUE")
}

fn eval_in_frame(
    cx: &mut Cx,
    expr: &str,
    context_id: Option<robigo_rtcore::ContextId>,
) -> Result<(String, String), String> {
    let res = cx.run_transactional(|cx| {
        cx.scope(|cx, s| {
            let env = match context_id.and_then(|id| cx.context(id)) {
                Some(c) if c.cloenv().sexptype() == ENVSXP => s.root(cx, c.cloenv()),
                _ => s.root(cx, cx.global_env()),
            };
            let parsed = match s.capture(cx, |cx, out| crate::lower::parse(cx, expr, out)) {
                Ok(v) => v,
                Err(e) => {
                    let msg = crate::repl::error_text(cx, &e);
                    cx.resolve_exit(e, None);
                    return Err(msg);
                }
            };
            let Some(vec) = parsed.bind(cx).as_vector::<Ref<'_>>() else {
                return Ok(("NULL".into(), "NULL".into()));
            };
            if vec.is_empty() {
                return Ok(("NULL".into(), "NULL".into()));
            }
            let e = s.root(cx, vec.get(0));
            match s.capture(cx, |cx, out| crate::eval::eval(cx, e, env, out)) {
                Ok(val) => {
                    let (rendered, ty) = format_var_no_force(cx, val.bind(cx));
                    Ok((rendered, ty.to_string()))
                }
                Err(err) => {
                    let msg = crate::repl::error_text(cx, &err);
                    cx.resolve_exit(err, None);
                    Err(msg)
                }
            }
        })
    });
    match res {
        Ok(inner) => inner,
        Err(p) => Err(format!("{p}")),
    }
}

// ---- Minimal zero-dependency JSON parser & serializer ----------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.get(key),
            _ => None,
        }
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Json::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn get_i64(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Json::Int(n)) => Some(*n),
            Some(Json::Float(f)) => Some(*f as i64),
            _ => None,
        }
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Json::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(v) => Some(v),
            _ => None,
        }
    }

    fn encode(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Float(f) => {
                if f.is_finite() {
                    out.push_str(&f.to_string());
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_json_str(out, s),
            Json::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Json::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_str(out, k);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn parse_json(src: &str) -> Result<Json, String> {
    let mut p = JsonParser { bytes: src.as_bytes(), pos: 0 };
    let val = p.parse_value()?;
    p.skip_ws();
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(Json::Str),
            Some(b't') => self.expect(b"true").map(|()| Json::Bool(true)),
            Some(b'f') => self.expect(b"false").map(|()| Json::Bool(false)),
            Some(b'n') => self.expect(b"null").map(|()| Json::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            other => Err(format!("unexpected JSON token {other:?} at {}", self.pos)),
        }
    }

    fn expect(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected {:?} at {}", std::str::from_utf8(lit), self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(map));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.pos += 1; // '['
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(out));
        }
        loop {
            out.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(out));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err("unterminated escape".into());
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'u' => {
                            if self.pos + 4 > self.bytes.len() {
                                return Err("short \\u escape".into());
                            }
                            let hex =
                                std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|e| e.to_string())?;
                            let code = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        _ => return Err(format!("invalid escape \\{}", esc as char)),
                    }
                }
                c if c < 0x80 => out.push(c as char),
                _ => {
                    // Decode UTF-8 multi-byte character directly from slice.
                    let start = self.pos - 1;
                    let s = std::str::from_utf8(&self.bytes[start..]).map_err(|e| e.to_string())?;
                    let ch = s.chars().next().ok_or_else(|| "invalid utf8".to_string())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated string".into())
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        if is_float {
            s.parse::<f64>().map(Json::Float).map_err(|e| e.to_string())
        } else {
            s.parse::<i64>().map(Json::Int).map_err(|e| e.to_string())
        }
    }
}
