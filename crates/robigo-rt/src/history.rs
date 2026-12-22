//! Interactive command history (`R_HISTFILE`, `R_HISTSIZE`, `addhistory`,
//! `loadhistory`, `savehistory`, and session startup/exit persistence).
//!
//! Matches GNU R 4.6.2's `unix/system.c:R_setupHistory` and
//! `unix/sys-std.c:Rstd_{read,load,save,add}history`.
//!
//! State lives in the per-isolate [`ReplHistory`] extension, which uses
//! [`robigo_rtcore::impl_rebuilt_ext!`] (rebuilt empty on Start Image load;
//! holds no `Sexp`s and never blocks snapshots). Startup reads of `R_HISTFILE`
//! and `R_HISTSIZE` go through `robigo-inputs` and run after the Start Image
//! boundary.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use robigo_rtcore::{Char, Cx, RResult, Root};

/// Default history limit (`R_HistorySize = 512`).
// R: unix/system.c:R_setupHistory
const DEFAULT_HISTORY_SIZE: usize = 512;
/// Default history filename (`R_HistoryFile = ".Rhistory"`).
// R: unix/system.c:R_setupHistory
const DEFAULT_HISTORY_FILE: &str = ".Rhistory";
/// `R_PATH_MAX` check matching GNU R's `Rstd_loadhistory`/`Rstd_savehistory`.
const R_PATH_MAX: usize = 4096;

/// Per-isolate interactive line-editing & command history state.
pub struct ReplHistory {
    /// Whether command-line editing / history is enabled (`UsingReadline` in
    /// GNU R; `true` by default on Unix/Windows unless `--no-readline` is set,
    /// `false` on WASI).
    using_readline: Cell<bool>,
    /// Chronological history entries (oldest first, no trailing `\n`).
    entries: RefCell<Vec<String>>,
}

impl Default for ReplHistory {
    fn default() -> Self {
        Self { using_readline: Cell::new(!cfg!(target_os = "wasi")), entries: RefCell::new(Vec::new()) }
    }
}

robigo_rtcore::impl_rebuilt_ext!(ReplHistory);

fn ensure(cx: &mut Cx) -> &ReplHistory {
    if cx.ext::<ReplHistory>().is_none() {
        cx.set_ext(ReplHistory::default());
    }
    cx.ext::<ReplHistory>().expect("just installed ReplHistory")
}

/// Configure `UsingReadline` for this isolate (cleared by `--no-readline`).
pub fn set_using_readline(cx: &mut Cx, enabled: bool) {
    ensure(cx).using_readline.set(enabled && !cfg!(target_os = "wasi"));
}

/// Whether `UsingReadline` is enabled for this isolate.
pub fn using_readline(cx: &Cx) -> bool {
    cx.ext::<ReplHistory>().map_or(!cfg!(target_os = "wasi"), |h| h.using_readline.get())
}

/// Whether interactive command-line editing and history are active
/// (`R_Interactive && UsingReadline`, matching GNU R's `capabilities("cledit")`
/// and `Rstd_{load,save,add}history`).
// R: platform.c:do_capabilities, unix/sys-std.c
pub fn is_active(cx: &Cx) -> bool {
    robigo_rtbuiltins::sysutils::interactive(cx) && using_readline(cx)
}

/// Read `R_HISTFILE` and `R_HISTSIZE` matching `unix/system.c:R_setupHistory`.
// R: unix/system.c:R_setupHistory
fn setup_history(cx: &Cx) -> (PathBuf, usize) {
    let file = match robigo_inputs::var_os("R_HISTFILE") {
        Some(v) => PathBuf::from(v),
        None => PathBuf::from(DEFAULT_HISTORY_FILE),
    };
    let mut size = DEFAULT_HISTORY_SIZE;
    if let Some(raw) = robigo_inputs::var_os("R_HISTSIZE") {
        let parsed = raw.to_str().and_then(decode_histsize);
        match parsed {
            Some(v) => size = v,
            None => cx.rprintf(b"WARNING: invalid R_HISTSIZE ignored;\n"),
        }
    }
    (file, size)
}

/// Parse `R_HISTSIZE` matching GNU R's `R_Decode2Long` (`<n>`, `<n>K`, `<n>M`,
/// `<n>G` / `k`/`m`/`g`, non-negative integer).
fn decode_histsize(s: &str) -> Option<usize> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (digits, mult): (&str, usize) = match s.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1024),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let n: i64 = digits.parse().ok()?;
    if n < 0 {
        return None;
    }
    usize::try_from(n).ok()?.checked_mul(mult)
}

/// Expand leading `~` in a history filename (matching `R_ExpandFileName`).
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

/// Load the startup history file (`R_HISTFILE`, default `.Rhistory`) when
/// interactive history is active. Missing or unreadable files are silently
/// ignored, matching GNU R's `Rstd_read_history`.
// R: unix/system.c:Rf_initialize_R, unix/sys-std.c:Rstd_read_history
pub fn restore_startup_history(cx: &mut Cx) {
    if !is_active(cx) {
        return;
    }
    let (file, _size) = setup_history(cx);
    if let Ok(bytes) = robigo_inputs::read(&file) {
        let text = String::from_utf8_lossy(&bytes);
        let h = ensure(cx);
        let mut entries = h.entries.borrow_mut();
        for line in text.lines() {
            entries.push(line.trim_end_matches('\r').to_string());
        }
    }
}

/// Append an executed interactive console line to the history buffer (ignoring
/// blank lines, matching GNU R's `add_history` call in `Rstd_ReadConsole`).
// R: unix/sys-std.c:Rstd_ReadConsole
pub fn record_line(cx: &mut Cx, line: &[u8]) {
    if !is_active(cx) {
        return;
    }
    let trimmed = trim_line_end(line);
    if trimmed.is_empty() {
        return;
    }
    let s = String::from_utf8_lossy(trimmed).into_owned();
    ensure(cx).entries.borrow_mut().push(s);
}

fn trim_line_end(mut bytes: &[u8]) -> &[u8] {
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

/// Snapshot of current history entries for line-editor navigation.
pub fn entries_snapshot(cx: &Cx) -> Vec<String> {
    cx.ext::<ReplHistory>().map_or_else(Vec::new, |h| h.entries.borrow().clone())
}

/// Save session history on `SaveAction::Save` (`Rstd_CleanUp`), stifling to
/// `R_HISTSIZE` and writing to `R_HISTFILE`.
// R: unix/sys-std.c:Rstd_CleanUp
pub fn save_session_history(cx: &mut Cx) {
    if !is_active(cx) {
        return;
    }
    let (file, size) = setup_history(cx);
    let entries = entries_snapshot(cx);
    let start = entries.len().saturating_sub(size);
    let slice = &entries[start..];
    // Stifle in-memory history as well (matching GNU R's `stifle_history`).
    if start > 0 {
        ensure(cx).entries.borrow_mut().drain(..start);
    }
    if write_history_file(&file, slice).is_err() {
        let msg = format!("Warning: problem in saving the history file '{}'\n", file.display());
        cx.reprintf(msg.as_bytes());
    }
}

fn write_history_file(path: &std::path::Path, entries: &[String]) -> std::io::Result<()> {
    let mut out = String::new();
    for line in entries {
        out.push_str(line);
        out.push('\n');
    }
    #[allow(clippy::disallowed_methods)] // inputs: history output file written after the start boundary
    std::fs::write(path, out.as_bytes())
}

/// Extract and validate the `file` argument for `loadhistory`/`savehistory`.
// R: unix/sys-std.c:Rstd_loadhistory, Rstd_savehistory
fn extract_history_file_arg(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>]) -> RResult<PathBuf> {
    let Some(arg0) = args.first() else {
        return Err(cx.error_call(Some(call), "invalid 'file' argument"));
    };
    let sfile = arg0.bind(cx);
    let Some(sv) = sfile.as_vector::<Char<'_>>() else {
        return Err(cx.error_call(Some(call), "invalid 'file' argument"));
    };
    if sv.is_empty() {
        return Err(cx.error_call(Some(call), "invalid 'file' argument"));
    }
    let raw = String::from_utf8_lossy(sv.get(0).bytes()).into_owned();
    let expanded = expand_tilde(&raw);
    if expanded.as_os_str().as_encoded_bytes().len() >= R_PATH_MAX {
        return Err(cx.error_call(Some(call), "'file' argument is too long"));
    }
    Ok(expanded)
}

/// `utils:::C_addhistory` / `Rstd_addhistory`.
// R: unix/sys-std.c:Rstd_addhistory
pub fn do_addhistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>]) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "addhistory", 1, true)?;
    let stamp = args[0].bind(cx);
    let Some(sv) = stamp.as_vector::<Char<'_>>() else {
        return Err(cx.error_call(Some(call), "invalid timestamp"));
    };
    if !is_active(cx) {
        return Ok(());
    }
    let mut to_add = Vec::with_capacity(sv.len());
    for i in 0..sv.len() {
        to_add.push(String::from_utf8_lossy(sv.get(i).bytes()).into_owned());
    }
    ensure(cx).entries.borrow_mut().extend(to_add);
    Ok(())
}

/// `utils:::C_loadhistory` / `Rstd_loadhistory`.
// R: unix/sys-std.c:Rstd_loadhistory
pub fn do_loadhistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>]) -> RResult<()> {
    let path = extract_history_file_arg(cx, call, args)?;
    if !is_active(cx) {
        return Err(cx.error_call(Some(call), "no history mechanism available"));
    }
    let h = ensure(cx);
    h.entries.borrow_mut().clear();
    if let Ok(bytes) = robigo_inputs::read(&path) {
        let text = String::from_utf8_lossy(&bytes);
        let mut entries = h.entries.borrow_mut();
        for line in text.lines() {
            entries.push(line.trim_end_matches('\r').to_string());
        }
    }
    Ok(())
}

/// `utils:::C_savehistory` / `Rstd_savehistory`.
// R: unix/sys-std.c:Rstd_savehistory
pub fn do_savehistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>]) -> RResult<()> {
    let path = extract_history_file_arg(cx, call, args)?;
    if !is_active(cx) {
        return Err(cx.error_call(Some(call), "no history available to save"));
    }
    let (_default_file, size) = setup_history(cx);
    let entries = entries_snapshot(cx);
    // GNU R writes history then truncates the file to R_HistorySize without
    // truncating the in-memory active history.
    let start = entries.len().saturating_sub(size);
    if write_history_file(&path, &entries[start..]).is_err() {
        return Err(cx.error(&format!("problem in saving the history file '{}'", path.display())));
    }
    Ok(())
}
