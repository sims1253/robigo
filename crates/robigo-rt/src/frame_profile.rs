//! Opt-in per-closure promise and frame-event profiler (`#5`, `ROBIGO_FRAME_PROFILE=out.json`).
//!
//! Records, without ever forcing any promise or altering observable R output:
//! - Per closure (keyed by `function` literal source span + `code_stamp`,
//!   sharing frame identity with `#1330` [`crate::framestate`]):
//!   - For each formal: whether it was forced, its forcing order, whether it
//!     was forced before the first side effect, whether its expression was
//!     inspected (`substitute`, `match.call`, `sys.call`), and whether it was
//!     missing or defaulted.
//!   - Frame events: `environment()`, `sys.function`, `sys.frame`,
//!     `parent.frame` from callees, `eval*`/`assign`/`get`/`exists`/`rm`
//!     targeting the frame, active bindings, and whether the frame escaped
//!     (captured closure or returned environment).
//!   - Callee-to-caller attribution: effects a callee causes on a caller's
//!     frame (via `parent.frame()`, `sys.frame()`, `eval()`, `assign()`,
//!     `substitute()`, callbacks, etc.) are attributed to the affected frame
//!     via GC-safe [`ContextId`] lookup.
//!
//! # Post-G6 contracts
//! - **Start Image persistence**: [`FrameProfileState`] declares
//!   [`robigo_rtcore::impl_blocking_ext!`] (refuses snapshotting while active;
//!   never installed during normal startup). The `ROBIGO_FRAME_PROFILE`
//!   environment variable is read through `robigo-inputs`.
//! - **Zero disabled-mode overhead**: when disabled, `RtState::frame_profile_active`
//!   is `false` and `Cx::has_frame_event_hook()` is `false` (single `Cell` read).
//! - **Single-session no-thread invariant**: spawns zero background threads.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use robigo_heap::types::*;
use robigo_rtcore::{
    ContextId, Cx, ExprInspectOp, FormalEntryState, FrameEvent, FrameReflectOp, Ref, Root, View, ctxt,
};

use crate::framestate::SourceSpan;

/// Version of the `ROBIGO_FRAME_PROFILE` JSON output schema.
pub const SCHEMA_VERSION: u32 = 1;

/// Stable closure identity shared with `#1330` (`framestate`):
/// keyed by the `function` literal's source span when `srcref` is available,
/// falling back to `(code_stamp, name)` for closures without source files
/// (e.g. lazy-loaded base functions).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ClosureKey {
    file: String,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
    code_stamp: u64,
    name: String,
}

impl ClosureKey {
    fn from_closure(cx: &Cx, op: Ref<'_>, call: Ref<'_>, code_stamp: u64) -> Self {
        let name = extract_callee_name(cx, call);
        let srcref = robigo_rtbuiltins::attrib::get_value(op, b"srcref").unwrap_or_else(|| cx.nil());
        if let Some((file, span)) = crate::framestate::extract_srcref_raw(cx, srcref)
            && span.is_known()
        {
            // When the closure has a known `function(...)` literal source span,
            // key primarily by `(file, span)` (canonicalizing `code_stamp` to 0
            // for grouping while preserving the first observed stamp in metadata).
            return Self {
                file,
                line: span.line,
                col: span.col,
                end_line: span.end_line,
                end_col: span.end_col,
                code_stamp: 0,
                name,
            };
        }
        Self { file: String::new(), line: 0, col: 0, end_line: 0, end_col: 0, code_stamp, name }
    }
}

fn extract_callee_name(cx: &Cx, call: Ref<'_>) -> String {
    let Some(cons) = call.as_cons() else {
        return "<anonymous>".into();
    };
    let head = cons.car();
    if let Some(sym) = head.as_sym() {
        return String::from_utf8_lossy(sym.name(cx).bytes()).into_owned();
    }
    if head.sexptype() == LANGSXP {
        let s = crate::repl::deparse_call_line(cx, head);
        if !s.is_empty() && s.len() <= 64 {
            return s;
        }
    }
    "<anonymous>".into()
}

#[derive(Clone, Debug)]
struct ActiveFormal {
    name: String,
    missing: bool,
    defaulted: bool,
    forced_order: Option<u32>,
    forced_before_side_effect: bool,
    inspected_substitute: bool,
    inspected_match_call: bool,
    inspected_sys_call: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameEventFlags {
    environment: bool,
    sys_function: bool,
    sys_frame: bool,
    parent_frame: bool,
    eval: bool,
    assign: bool,
    get: bool,
    exists: bool,
    remove: bool,
    active_binding: bool,
    escaped_closure: bool,
    escaped_return: bool,
}

impl FrameEventFlags {
    fn mark(&mut self, op: FrameReflectOp) {
        match op {
            FrameReflectOp::Environment => self.environment = true,
            FrameReflectOp::SysFunction => self.sys_function = true,
            FrameReflectOp::SysFrame => self.sys_frame = true,
            FrameReflectOp::ParentFrame => self.parent_frame = true,
            FrameReflectOp::Eval => self.eval = true,
            FrameReflectOp::Assign => self.assign = true,
            FrameReflectOp::Get => self.get = true,
            FrameReflectOp::Exists => self.exists = true,
            FrameReflectOp::Remove => self.remove = true,
            FrameReflectOp::ActiveBinding => self.active_binding = true,
            FrameReflectOp::EscapedClosure => self.escaped_closure = true,
            FrameReflectOp::EscapedReturn => self.escaped_return = true,
        }
    }

    fn escaped(self) -> bool {
        self.escaped_closure || self.escaped_return
    }
}

struct ActiveFrame {
    context_id: ContextId,
    key: ClosureKey,
    code_stamp: u64,
    formals: Vec<ActiveFormal>,
    next_force_order: u32,
    saw_side_effect: bool,
    events: FrameEventFlags,
}

impl ActiveFrame {
    fn record_force(&mut self, sym_name: &str) {
        if let Some(f) = self.formals.iter_mut().find(|f| f.name == sym_name)
            && f.forced_order.is_none()
        {
            let order = self.next_force_order;
            self.next_force_order = self.next_force_order.saturating_add(1);
            f.forced_order = Some(order);
            f.forced_before_side_effect = !self.saw_side_effect;
        }
    }

    fn record_expr_inspect(&mut self, sym_name: Option<&str>, op: ExprInspectOp) {
        match sym_name {
            Some(name) => {
                if let Some(f) = self.formals.iter_mut().find(|f| f.name == name) {
                    match op {
                        ExprInspectOp::Substitute => f.inspected_substitute = true,
                        ExprInspectOp::MatchCall => f.inspected_match_call = true,
                        ExprInspectOp::SysCall => f.inspected_sys_call = true,
                    }
                }
            }
            None => {
                // `match.call()` and `sys.call()` inspect the entire call's argument expressions.
                for f in &mut self.formals {
                    match op {
                        ExprInspectOp::Substitute => {}
                        ExprInspectOp::MatchCall => f.inspected_match_call = true,
                        ExprInspectOp::SysCall => f.inspected_sys_call = true,
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct FormalAgg {
    name: String,
    forced_calls: u64,
    forced_before_side_effect_calls: u64,
    first_force_order_min: Option<u32>,
    first_force_order_max: Option<u32>,
    missing_calls: u64,
    defaulted_calls: u64,
    inspected_substitute_calls: u64,
    inspected_match_call_calls: u64,
    inspected_sys_call_calls: u64,
}

#[derive(Default)]
struct FrameEventCounts {
    environment: u64,
    sys_function: u64,
    sys_frame: u64,
    parent_frame: u64,
    eval: u64,
    assign: u64,
    get: u64,
    exists: u64,
    remove: u64,
    active_binding: u64,
    escaped_closure: u64,
    escaped_return: u64,
}

impl FrameEventCounts {
    fn add(&mut self, f: FrameEventFlags) {
        if f.environment {
            self.environment += 1;
        }
        if f.sys_function {
            self.sys_function += 1;
        }
        if f.sys_frame {
            self.sys_frame += 1;
        }
        if f.parent_frame {
            self.parent_frame += 1;
        }
        if f.eval {
            self.eval += 1;
        }
        if f.assign {
            self.assign += 1;
        }
        if f.get {
            self.get += 1;
        }
        if f.exists {
            self.exists += 1;
        }
        if f.remove {
            self.remove += 1;
        }
        if f.active_binding {
            self.active_binding += 1;
        }
        if f.escaped_closure {
            self.escaped_closure += 1;
        }
        if f.escaped_return {
            self.escaped_return += 1;
        }
    }

    fn any_reflection(&self) -> bool {
        self.environment > 0
            || self.sys_function > 0
            || self.sys_frame > 0
            || self.parent_frame > 0
            || self.eval > 0
            || self.assign > 0
            || self.get > 0
            || self.exists > 0
            || self.remove > 0
            || self.active_binding > 0
            || self.escaped_closure > 0
            || self.escaped_return > 0
    }
}

struct ClosureAgg {
    code_stamp: u64,
    calls: u64,
    formals: Vec<FormalAgg>,
    events: FrameEventCounts,
    escaped_calls: u64,
}

struct Inner {
    out_path: Option<PathBuf>,
    flushed: bool,
    active: Vec<ActiveFrame>,
    closures: BTreeMap<ClosureKey, ClosureAgg>,
}

impl Inner {
    fn merge_frame(&mut self, frame: ActiveFrame) {
        let entry = self.closures.entry(frame.key).or_insert_with(|| ClosureAgg {
            code_stamp: frame.code_stamp,
            calls: 0,
            formals: frame.formals.iter().map(|f| FormalAgg { name: f.name.clone(), ..FormalAgg::default() }).collect(),
            events: FrameEventCounts::default(),
            escaped_calls: 0,
        });
        if entry.code_stamp == 0 && frame.code_stamp != 0 {
            entry.code_stamp = frame.code_stamp;
        }
        entry.calls += 1;
        entry.events.add(frame.events);
        if frame.events.escaped() {
            entry.escaped_calls += 1;
        }
        for af in frame.formals {
            let fa = match entry.formals.iter_mut().find(|x| x.name == af.name) {
                Some(x) => x,
                None => {
                    entry.formals.push(FormalAgg { name: af.name.clone(), ..FormalAgg::default() });
                    entry.formals.last_mut().expect("just pushed")
                }
            };
            if let Some(order) = af.forced_order {
                fa.forced_calls += 1;
                if af.forced_before_side_effect {
                    fa.forced_before_side_effect_calls += 1;
                }
                fa.first_force_order_min = Some(fa.first_force_order_min.map_or(order, |m| m.min(order)));
                fa.first_force_order_max = Some(fa.first_force_order_max.map_or(order, |m| m.max(order)));
            }
            if af.missing {
                fa.missing_calls += 1;
            }
            if af.defaulted {
                fa.defaulted_calls += 1;
            }
            if af.inspected_substitute {
                fa.inspected_substitute_calls += 1;
            }
            if af.inspected_match_call {
                fa.inspected_match_call_calls += 1;
            }
            if af.inspected_sys_call {
                fa.inspected_sys_call_calls += 1;
            }
        }
    }

    fn render_json(&self) -> String {
        let mut out = String::with_capacity(1024);
        out.push_str("{\n  \"schema_version\": ");
        out.push_str(&SCHEMA_VERSION.to_string());
        out.push_str(",\n  \"producer\": \"robigo-frame-profile\",\n  \"closures\": [");
        for (idx, (key, agg)) in self.closures.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("\n    {\n      \"id\": {\n        \"name\": ");
            push_json_str(&mut out, &key.name);
            out.push_str(",\n        \"code_stamp\": ");
            out.push_str(&agg.code_stamp.to_string());
            out.push_str(",\n        \"file\": ");
            if key.file.is_empty() {
                out.push_str("null");
            } else {
                push_json_str(&mut out, &key.file);
            }
            out.push_str(",\n        \"line\": ");
            out.push_str(&key.line.to_string());
            out.push_str(",\n        \"col\": ");
            out.push_str(&key.col.to_string());
            out.push_str(",\n        \"end_line\": ");
            out.push_str(&key.end_line.to_string());
            out.push_str(",\n        \"end_col\": ");
            out.push_str(&key.end_col.to_string());
            out.push_str("\n      },\n      \"calls\": ");
            out.push_str(&agg.calls.to_string());
            out.push_str(",\n      \"formals\": [");
            for (fi, f) in agg.formals.iter().enumerate() {
                if fi > 0 {
                    out.push(',');
                }
                let always_forced = agg.calls > 0 && f.forced_calls == agg.calls;
                let never_forced = f.forced_calls == 0;
                out.push_str("\n        {\n          \"name\": ");
                push_json_str(&mut out, &f.name);
                out.push_str(",\n          \"forced_calls\": ");
                out.push_str(&f.forced_calls.to_string());
                out.push_str(",\n          \"always_forced\": ");
                out.push_str(if always_forced { "true" } else { "false" });
                out.push_str(",\n          \"never_forced\": ");
                out.push_str(if never_forced { "true" } else { "false" });
                out.push_str(",\n          \"forced_before_side_effect_calls\": ");
                out.push_str(&f.forced_before_side_effect_calls.to_string());
                out.push_str(",\n          \"first_force_order_min\": ");
                match f.first_force_order_min {
                    Some(v) => out.push_str(&v.to_string()),
                    None => out.push_str("null"),
                }
                out.push_str(",\n          \"first_force_order_max\": ");
                match f.first_force_order_max {
                    Some(v) => out.push_str(&v.to_string()),
                    None => out.push_str("null"),
                }
                out.push_str(",\n          \"missing_calls\": ");
                out.push_str(&f.missing_calls.to_string());
                out.push_str(",\n          \"defaulted_calls\": ");
                out.push_str(&f.defaulted_calls.to_string());
                out.push_str(",\n          \"inspected_substitute_calls\": ");
                out.push_str(&f.inspected_substitute_calls.to_string());
                out.push_str(",\n          \"inspected_match_call_calls\": ");
                out.push_str(&f.inspected_match_call_calls.to_string());
                out.push_str(",\n          \"inspected_sys_call_calls\": ");
                out.push_str(&f.inspected_sys_call_calls.to_string());
                out.push_str("\n        }");
            }
            if !agg.formals.is_empty() {
                out.push_str("\n      ");
            }
            out.push_str("],\n      \"frame_events\": {\n        \"environment\": ");
            out.push_str(&agg.events.environment.to_string());
            out.push_str(",\n        \"sys_function\": ");
            out.push_str(&agg.events.sys_function.to_string());
            out.push_str(",\n        \"sys_frame\": ");
            out.push_str(&agg.events.sys_frame.to_string());
            out.push_str(",\n        \"parent_frame\": ");
            out.push_str(&agg.events.parent_frame.to_string());
            out.push_str(",\n        \"eval\": ");
            out.push_str(&agg.events.eval.to_string());
            out.push_str(",\n        \"assign\": ");
            out.push_str(&agg.events.assign.to_string());
            out.push_str(",\n        \"get\": ");
            out.push_str(&agg.events.get.to_string());
            out.push_str(",\n        \"exists\": ");
            out.push_str(&agg.events.exists.to_string());
            out.push_str(",\n        \"remove\": ");
            out.push_str(&agg.events.remove.to_string());
            out.push_str(",\n        \"active_binding\": ");
            out.push_str(&agg.events.active_binding.to_string());
            out.push_str(",\n        \"escaped_closure\": ");
            out.push_str(&agg.events.escaped_closure.to_string());
            out.push_str(",\n        \"escaped_return\": ");
            out.push_str(&agg.events.escaped_return.to_string());
            out.push_str("\n      },\n      \"escaped_calls\": ");
            out.push_str(&agg.escaped_calls.to_string());
            out.push_str(",\n      \"pure_frame\": ");
            out.push_str(if !agg.events.any_reflection() { "true" } else { "false" });
            out.push_str("\n    }");
        }
        if !self.closures.is_empty() {
            out.push_str("\n  ");
        }
        out.push_str("]\n}\n");
        out
    }

    #[allow(clippy::disallowed_methods)] // inputs: opt-in profile output file written on flush/drop
    fn flush_to_disk(&mut self) {
        if self.flushed {
            return;
        }
        let Some(path) = self.out_path.clone() else {
            return;
        };
        // Drain any still-open frames (e.g. session exited via quit() inside a call).
        while let Some(frame) = self.active.pop() {
            self.merge_frame(frame);
        }
        let json = self.render_json();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, json);
        self.flushed = true;
    }
}

/// Per-isolate opt-in promise & frame-event profiler (`#5`).
///
/// Installed only when `ROBIGO_FRAME_PROFILE` is set (or via [`enable`]);
/// declares [`robigo_rtcore::impl_blocking_ext!`] so Start Image snapshotting
/// is refused while profiling is active.
pub struct FrameProfileState {
    inner: RefCell<Inner>,
}

robigo_rtcore::impl_blocking_ext!(FrameProfileState);

impl Drop for FrameProfileState {
    fn drop(&mut self) {
        self.inner.borrow_mut().flush_to_disk();
    }
}

/// Enable opt-in frame/promise profiling on `cx`, writing the versioned JSON
/// report to `out_path` (if `Some`) on session exit / isolate drop.
pub fn enable(cx: &mut Cx, out_path: Option<PathBuf>) {
    cx.set_ext(FrameProfileState {
        inner: RefCell::new(Inner { out_path, flushed: false, active: Vec::new(), closures: BTreeMap::new() }),
    });
    crate::prims::state(cx).frame_profile_active.set(true);
    cx.set_frame_event_hook(Some(on_frame_event));
}

/// Enable profiling if `ROBIGO_FRAME_PROFILE` is set and non-empty (read via
/// `robigo-inputs` so Start Image provenance tracks it cleanly).
pub fn enable_from_env(cx: &mut Cx) -> bool {
    let Some(val) = robigo_inputs::var_os("ROBIGO_FRAME_PROFILE") else {
        return false;
    };
    if val.is_empty() {
        return false;
    }
    enable(cx, Some(PathBuf::from(val)));
    true
}

/// Flush the JSON frame-profile report to disk (called before `std::process::exit`
/// in `repl::exit`, since `exit` does not run `Drop`).
pub fn flush(cx: &Cx) {
    if let Some(st) = cx.ext::<FrameProfileState>() {
        st.inner.borrow_mut().flush_to_disk();
    }
}

/// Render the currently accumulated frame-profile report as JSON (for tests
/// and programmatic consumers).
pub fn render_json(cx: &Cx) -> Option<String> {
    let st = cx.ext::<FrameProfileState>()?;
    Some(st.inner.borrow().render_json())
}

/// Disable profiling on `cx` and flush any configured output file.
pub fn disable(cx: &Cx) {
    flush(cx);
    crate::prims::state(cx).frame_profile_active.set(false);
    cx.set_frame_event_hook(None);
}

/// Find the GC-safe [`ContextId`] of the active `RCNTXT` whose `cloenv` is `env`.
fn context_id_for_env(cx: &Cx, env: Ref<'_>) -> Option<ContextId> {
    if env.sexptype() != ENVSXP {
        return None;
    }
    let mut cur = Some(cx.global_context());
    while let Some(c) = cur {
        if (c.callflag() & ctxt::FUNCTION) != 0 && c.cloenv() == env {
            return Some(c.id());
        }
        cur = c.next();
    }
    None
}

/// Unified cold event callback registered on `Cx::set_frame_event_hook`.
fn on_frame_event(cx: &Cx, ev: FrameEvent<'_>) {
    let Some(st) = cx.ext::<FrameProfileState>() else {
        return;
    };
    let Ok(mut inner) = st.inner.try_borrow_mut() else {
        return;
    };
    if inner.active.is_empty() {
        return;
    }
    match ev {
        FrameEvent::ForceArg { env, sym } => {
            let Some(cid) = context_id_for_env(cx, env) else {
                return;
            };
            let Some(sym_ref) = sym.as_sym() else {
                return;
            };
            let sym_name = String::from_utf8_lossy(sym_ref.name(cx).bytes());
            if let Some(frame) = inner.active.iter_mut().rev().find(|f| f.context_id == cid) {
                frame.record_force(&sym_name);
            }
        }
        FrameEvent::ForcePromise { promise } => {
            // Walk active contexts from innermost to outermost to attribute a
            // materialized PROMSXP force to the owning closure frame (without
            // forcing any promise or invoking any active binding).
            let mut cur = Some(cx.global_context());
            while let Some(c) = cur {
                if (c.callflag() & ctxt::FUNCTION) != 0 {
                    let env = c.cloenv();
                    if let Some(sym) = cx.find_promise_binding_sym(env, promise) {
                        let cid = c.id();
                        let sym_name = String::from_utf8_lossy(sym.name(cx).bytes());
                        if let Some(frame) = inner.active.iter_mut().rev().find(|f| f.context_id == cid) {
                            frame.record_force(&sym_name);
                        }
                        break;
                    }
                }
                cur = c.next();
            }
        }
        FrameEvent::ExprInspect { env, sym, op } => {
            let Some(cid) = context_id_for_env(cx, env) else {
                return;
            };
            let sym_name =
                sym.and_then(|s| s.as_sym()).map(|s| String::from_utf8_lossy(s.name(cx).bytes()).into_owned());
            if let Some(frame) = inner.active.iter_mut().rev().find(|f| f.context_id == cid) {
                frame.record_expr_inspect(sym_name.as_deref(), op);
            }
        }
        FrameEvent::FrameReflect { env, op } => {
            if let Some(cid) = context_id_for_env(cx, env)
                && let Some(frame) = inner.active.iter_mut().rev().find(|f| f.context_id == cid)
            {
                frame.events.mark(op);
            }
        }
        FrameEvent::SideEffect => {
            for frame in &mut inner.active {
                frame.saw_side_effect = true;
            }
        }
    }
}

/// Record entry into a closure call (`#5`) after `newrho` has bound all formals.
/// Never forces any promise or invokes any active binding.
#[cold]
#[inline(never)]
pub(crate) fn enter_closure(
    cx: &Cx,
    context_id: ContextId,
    op: Root<'_>,
    call: Root<'_>,
    newrho: Root<'_>,
    code_stamp: u64,
) {
    let Some(st) = cx.ext::<FrameProfileState>() else {
        return;
    };
    let op_ref = op.bind(cx);
    let env_ref = newrho.bind(cx);
    let key = ClosureKey::from_closure(cx, op_ref, call.bind(cx), code_stamp);

    // Inspect each formal's entry state without forcing promises.
    let mut formals = Vec::new();
    if let View::Closure(clo) = op_ref.view() {
        let mut cur = clo.formals().as_cons();
        while let Some(cell) = cur {
            if let Some(sym) = cell.tag().as_sym() {
                let name = String::from_utf8_lossy(sym.name(cx).bytes()).into_owned();
                let state = cx.inspect_formal_entry_state(env_ref, sym);
                let (missing, defaulted, already_forced) = match state {
                    FormalEntryState::Missing => (true, false, false),
                    FormalEntryState::Defaulted => (false, true, false),
                    FormalEntryState::Delayed => (false, false, false),
                    FormalEntryState::AlreadyForced | FormalEntryState::Value => (false, false, true),
                };
                formals.push(ActiveFormal {
                    name,
                    missing,
                    defaulted,
                    forced_order: if already_forced { Some(0) } else { None },
                    forced_before_side_effect: already_forced,
                    inspected_substitute: false,
                    inspected_match_call: false,
                    inspected_sys_call: false,
                });
            }
            cur = cell.cdr().as_cons();
        }
    }

    let mut inner = st.inner.borrow_mut();
    inner.active.push(ActiveFrame {
        context_id,
        key,
        code_stamp,
        formals,
        next_force_order: 0,
        saw_side_effect: false,
        events: FrameEventFlags::default(),
    });
}

/// Record exit from a closure call (`#5`), checking whether `ret` escaped the
/// frame (`return(environment())` or returning a closure capturing `newrho`),
/// and merging the frame into the closure aggregate.
#[cold]
#[inline(never)]
pub(crate) fn exit_closure(cx: &Cx, context_id: ContextId, newrho: Root<'_>, ret: Option<Ref<'_>>) {
    let Some(st) = cx.ext::<FrameProfileState>() else {
        return;
    };
    let env_ref = newrho.bind(cx);
    let mut escaped_ret = false;
    let mut escaped_clo = false;
    if let Some(r) = ret {
        if r.sexptype() == ENVSXP && r == env_ref {
            escaped_ret = true;
        } else if let View::Closure(clo) = r.view()
            && clo.env() == env_ref
        {
            escaped_clo = true;
        }
    }
    let mut inner = st.inner.borrow_mut();
    if let Some(pos) = inner.active.iter().rposition(|f| f.context_id == context_id) {
        let mut frame = inner.active.remove(pos);
        if escaped_ret {
            frame.events.escaped_return = true;
        }
        if escaped_clo {
            frame.events.escaped_closure = true;
        }
        inner.merge_frame(frame);
    }
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Extract a known `SourceSpan` from an optional srcref for external consumers.
pub fn closure_span(cx: &Cx, op: Ref<'_>) -> Option<(String, SourceSpan)> {
    let srcref = robigo_rtbuiltins::attrib::get_value(op, b"srcref")?;
    crate::framestate::extract_srcref_raw(cx, srcref)
}
