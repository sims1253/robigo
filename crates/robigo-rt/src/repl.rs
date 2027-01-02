//! R's top level over robigo-rt when it is not interactive: `R --file=FILE`
//! reads the file as console input, one line at a time, and runs it one
//! statement at a time (`R_ReplConsole`, `Rf_ReplIteration`): each is
//! evaluated in the global environment, a visible value printed, then the
//! deferred warnings; an error is reported and ends the session
//! ("Execution halted", exit status 1: `check_session_exit` with neither
//! `options(error)` nor `options(catch.script.errors)`). Rscript is `R --no-echo --file=FILE`, and `Rscript
//! -e EXPR` the same loop over the expressions, one per line; `R -f FILE`
//! (R CMD check's transcripts) also writes each line it reads after its
//! prompt, as a terminal would show it.
//!
//! An error is reported where it is raised, by the condition system
//! ([`crate::conditions`]: handlers, then `verrorcall_dflt`'s report),
//! before any `on.exit` code runs; what reaches the top level is the jump
//! there, after which `check_session_exit` halts Rscript or lets it read
//! on. So does any other jump to the top level (`invokeRestart("abort")`).
//!
//! Output goes to the isolate's console ([`Cx::rprintf`], [`Cx::reprintf`]);
//! values are printed by `PrintValueEnv` ([`crate::print`]).
use robigo_heap::types::*;
use robigo_rtcore::{Cx, RError, RResult, Ref, Root};

const LONGWARN: usize = 75;
const WARN_LENGTH: usize = 1000;
/// `CONSOLE_BUFFER_SIZE`: the console reader's buffer, of which `fgets`
/// fills at most all but one byte.
const CONSOLE_BUFFER_SIZE: usize = 4096;

/// Where the console reads: a FILE's or `-e`'s text, held whole, or the
/// process's stdin, read a line at a time as `fgets` reads it, so that the
/// session runs (and its prompts show) before the input ends.
pub enum Input<'a> {
    Bytes(&'a [u8]),
    File(Option<std::fs::File>),
    Stdin(StdinBuf),
}

/// The console's own buffer over fd 0 (or an opened `-f` script file), so that
/// the interactive wait knows whether input is already buffered before it waits.
#[derive(Default)]
pub struct StdinBuf {
    file: Option<std::fs::File>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

#[derive(Default)]
pub struct ConsoleStdin(std::cell::RefCell<StdinBuf>);
robigo_rtcore::impl_rebuilt_ext!(ConsoleStdin);

impl StdinBuf {
    pub fn new() -> StdinBuf {
        StdinBuf::default()
    }

    /// A pre-populated buffer (e.g. `-e` expression) that returns EOF once
    /// drained without reading fd 0.
    fn from_bytes(bytes: &[u8]) -> StdinBuf {
        StdinBuf { file: None, buf: bytes.to_vec(), pos: 0, eof: true }
    }

    pub fn from_file(file: std::fs::File) -> StdinBuf {
        StdinBuf { file: Some(file), buf: Vec::new(), pos: 0, eof: false }
    }

    fn buffered(&self) -> bool {
        self.pos < self.buf.len()
    }

    fn raw_fd(&self) -> i32 {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.file.as_ref().map_or(0, AsRawFd::as_raw_fd)
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    /// Clear EOF on a terminal fd 0 (matching `clearerr(stdin)` after Ctrl-D
    /// on a TTY; leaves pipes and files at EOF so they never spin).
    fn clear_tty_eof(&mut self) {
        if self.file.is_none() && robigo_inputs::is_terminal(0) {
            self.eof = false;
        }
    }

    fn getc(&mut self) -> Option<u8> {
        if !self.buffered() && !self.refill() {
            return None;
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Some(b)
    }

    fn fgets(&mut self, len: usize) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        loop {
            if !self.buffered() && !self.refill() {
                break;
            }
            let avail = &self.buf[self.pos..];
            let room = len - 1 - line.len();
            let take = match avail.iter().take(room).position(|&c| c == b'\n') {
                Some(i) => i + 1,
                None => avail.len().min(room),
            };
            line.extend_from_slice(&avail[..take]);
            self.pos += take;
            if line.ends_with(b"\n") || line.len() == len - 1 {
                break;
            }
        }
        (!line.is_empty()).then_some(line)
    }

    /// More bytes from the opened file or fd 0 (a signal's interruption
    /// retried); false at the end or on an error (stdio's EOF and error flags).
    fn refill(&mut self) -> bool {
        if self.eof {
            return false;
        }
        let mut b = [0u8; 4096];
        loop {
            let res = match self.file.as_mut() {
                Some(f) => std::io::Read::read(f, &mut b),
                None => robigo_rtcore::clib::read_fd(0, &mut b),
            };
            match res {
                Ok(0) => {
                    self.eof = true;
                    return false;
                }
                Ok(n) => {
                    self.buf.drain(..self.pos);
                    self.pos = 0;
                    self.buf.extend_from_slice(&b[..n]);
                    return true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            }
        }
    }
}

impl<'a> Input<'a> {
    fn fgets(&mut self, cx: &Cx, len: usize) -> Option<std::borrow::Cow<'a, [u8]>> {
        match self {
            Input::Bytes(b) => {
                if b.is_empty() {
                    return None;
                }
                let n = match b.iter().take(len - 1).position(|&c| c == b'\n') {
                    Some(i) => i + 1,
                    None => b.len().min(len - 1),
                };
                let (read, rest) = b.split_at(n);
                *b = rest;
                Some(std::borrow::Cow::Borrowed(read))
            }
            Input::Stdin(r) => {
                if let Some(shared) = cx.ext::<ConsoleStdin>() {
                    shared.0.borrow_mut().fgets(len).map(std::borrow::Cow::Owned)
                } else {
                    r.fgets(len).map(std::borrow::Cow::Owned)
                }
            }
            Input::File(_) => unreachable!("run_console wraps Input::File in Input::Stdin"),
        }
    }
}

/// What a console read gives: a line, the end of the input, or a user
/// interrupt while it waited, after which the console starts a new
/// statement at a new prompt (its jump landed at the top level).
pub(crate) enum Read {
    Line(Vec<u8>),
    End,
    Reset,
}

/// Run `src` as R runs console input: true when it ran to the end, false when
/// an error ended it (the error written already; the caller writes "Execution
/// halted" and exits with status 1). Unless `R_NoEcho` ([`Cx::no_echo`],
/// checked at each read: `options(echo = )` changes it), each line read is
/// written after its prompt (`R -f FILE`). The end of the input is the
/// caller's (`end_Rmainloop`).
// R: main.c:R_ReplConsole, Rf_ReplIteration; unix/sys-std.c:Rstd_ReadConsole
pub fn run_console(cx: &mut Cx, input: &mut Input<'_>) -> bool {
    run_console_opts(cx, input, true)
}

/// Like [`run_console`], with explicit control over whether `.Last.value` is
/// reset to `NULL` (`setup_Rmainloop` resets it once at startup; recovery
/// re-entries into `R_ReplConsole` preserve `.Last.value`).
pub fn run_console_opts(cx: &mut Cx, input: &mut Input<'_>, reset_last_value: bool) -> bool {
    if let Input::Bytes(src) = input {
        let prev = cx.ext::<ConsoleStdin>().map(|shared| shared.0.replace(StdinBuf::from_bytes(src)));
        let mut stdin_input =
            if prev.is_some() { Input::Stdin(StdinBuf::new()) } else { Input::Stdin(StdinBuf::from_bytes(src)) };
        let ok = run_console_inner(cx, &mut stdin_input, reset_last_value);
        if let (Some(shared), Some(prev)) = (cx.ext::<ConsoleStdin>(), prev) {
            shared.0.replace(prev);
        }
        return ok;
    }
    if let Input::File(file) = input {
        let f = file.take().expect("robigo: Input::File already consumed");
        let buf = StdinBuf::from_file(f);
        let (prev, mut stdin_input) = match cx.ext::<ConsoleStdin>() {
            Some(shared) => (Some(shared.0.replace(buf)), Input::Stdin(StdinBuf::new())),
            None => (None, Input::Stdin(buf)),
        };
        let ok = run_console_inner(cx, &mut stdin_input, reset_last_value);
        if let (Some(shared), Some(prev)) = (cx.ext::<ConsoleStdin>(), prev) {
            shared.0.replace(prev);
        }
        return ok;
    }
    run_console_inner(cx, input, reset_last_value)
}

fn run_console_inner(cx: &mut Cx, input: &mut Input<'_>, reset_last_value: bool) -> bool {
    if !cx.is_healthy() {
        return false;
    }
    // setup_Rmainloop: `.Last.value` is NULL before the first statement
    if reset_last_value {
        let ok = cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            match cx.set_last_value(nil) {
                Ok(()) => true,
                Err(err) => {
                    // (reported where it was raised)
                    cx.resolve_exit(err, None);
                    false
                }
            }
        });
        if !ok {
            return false;
        }
    }
    let savestack = cx.pp_top();
    let arena = robigo_syntax::Arena::new();
    let mut iob: Vec<u8> = Vec::new();
    // R_ReplState: whether the last parse was PARSE_INCOMPLETE, and the
    // prompt the next read shows (1: a new statement, 2: inside one)
    let mut incomplete = false;
    let mut prompt_type = 1;
    // Rf_ReplIteration: the next line is read once the last is used up
    loop {
        let line = match read_console_at_top(cx, input, prompt_type) {
            Some(Read::Line(line)) => line,
            Some(Read::End) => break,
            Some(Read::Reset) => {
                iob.clear();
                incomplete = false;
                prompt_type = 1;
                continue;
            }
            None => {
                // An R error or top-level jump occurred inside R_Busy(0),
                // R_PromptString, or the application's ptr_R_ReadConsole:
                // check_session_exit decides whether the session halts or
                // resets and continues (R: main.c:run_Rmainloop).
                iob.clear();
                if !check_session_exit(cx) {
                    return false;
                }
                incomplete = false;
                prompt_type = 1;
                continue;
            }
        };
        let mut bufp = 0;
        // each read is parsed at least once: an empty one (a NUL first) is
        // PARSE_EOF, or the statement it continues
        let mut fresh = true;
        while fresh || bufp < line.len() {
            fresh = false;
            // the console buffer takes the line up to the first ';' or
            // newline (not looking inside strings or comments)
            while bufp < line.len() {
                let c = line[bufp];
                bufp += 1;
                iob.push(c);
                if c == b';' || c == b'\n' {
                    break;
                }
            }
            let text = robigo_syntax::lexable(&iob);
            // known_to_be_utf8: the session's (mkString2's UTF-8 mark)
            let source = robigo_syntax::Source::new(&text, &iob).known_to_be_utf8(cx.locale().utf8);
            let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
            let status = robigo_syntax::parse_console_checked(&arena, source, &stack_ok);
            incomplete = false;
            // PARSE_NULL, PARSE_OK and PARSE_ERROR start a new statement
            prompt_type = 1;
            let ok = match status {
                robigo_syntax::ConsoleStatus::Null => {
                    // (white space GNU R's C-locale lexer does not skip)
                    if crate::reader::non_ascii_refused(cx, &iob) {
                        error_at_top(cx, crate::reader::NON_ASCII_REFUSED);
                        false
                    } else {
                        true
                    }
                }
                // the parser may not have seen all of the input (PR#15941):
                // read on, as for an incomplete statement
                robigo_syntax::ConsoleStatus::Eof => {
                    prompt_type = 2;
                    continue;
                }
                robigo_syntax::ConsoleStatus::Incomplete(warnings) => {
                    // the trial parse's warnings, raised at the top level
                    // and printed before the next line is read
                    if !warnings.is_empty() {
                        if !parse_warnings(cx, &warnings) {
                            drop(text);
                            iob.clear();
                            if !check_session_exit(cx) {
                                return false;
                            }
                            incomplete = false;
                            prompt_type = 1;
                            break;
                        }
                        print_warnings(cx);
                    }
                    incomplete = true;
                    prompt_type = 2;
                    continue;
                }
                robigo_syntax::ConsoleStatus::Error(e, warnings) => {
                    // R: source.c:parseError, `error("%s", msg)` with no
                    // call at the top level, after the warnings of the
                    // tokens lexed up to the error ("In addition:")
                    let msg = parse_error_message(source, &e);
                    parse_error_at_top_after(cx, &warnings, source, &e, &msg);
                    false
                }
                robigo_syntax::ConsoleStatus::Ok(exprs, warnings) => {
                    // (a non-ASCII statement GNU R's C-locale lexer refuses: a
                    // parse error, after the warnings of what it lexed)
                    if crate::reader::non_ascii_refused(cx, &iob) {
                        error_at_top_after(cx, &warnings, crate::reader::NON_ASCII_REFUSED);
                        false
                    } else {
                        match cx.run_transactional(|cx| {
                            eval_statement_with_input(cx, input, &exprs[0], &iob, &warnings, savestack)
                        }) {
                            Ok(ok) => ok,
                            Err(robigo_rtcore::TransactionalPanic::Recovered(msg)) => {
                                error_at_top(cx, &format!("robigo internal panic (recovered): {msg}"));
                                false
                            }
                            Err(robigo_rtcore::TransactionalPanic::Poisoned { reason, message }) => {
                                use std::io::Write;
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "Fatal error: robigo isolate poisoned ({reason}): {message}"
                                );
                                return false;
                            }
                        }
                    }
                }
            };
            drop(text);
            iob.clear();
            if !ok {
                if !check_session_exit(cx) {
                    return false;
                }
                // run_Rmainloop's longjmp target: R_ReplConsole again, its
                // state reset, so the rest of this line is dropped and the
                // next read shows a new statement's prompt
                incomplete = false;
                prompt_type = 1;
                break;
            }
        }
    }
    if incomplete {
        error_at_top(cx, "unexpected end of input");
        return check_session_exit(cx) && console_at_end(cx);
    }
    true
}

/// R's session: the console's statements (`run_Rmainloop`), then
/// `end_Rmainloop`: its newline unless `R_NoEcho`, then `R_CleanUp(SA_DEFAULT,
/// 0, 1)`'s save prompt (when interactive and `SA_SAVEASK`), `.Last()`,
/// `.Last.sys()`, and optional workspace save (`R_SaveGlobalEnv`). True when
/// it ended normally (the caller then runs [`clean_up`] with
/// [`SaveAction::NoSave`] for exit finalizers, tempdir, warnings, and exit);
/// false when an error halted it (the caller writes "Execution halted", runs
/// no `.Last`, and exits with status 1).
///
/// An error in `.Last` or saving jumps to `R_Toplevel`'s `SETJMP` in
/// `run_Rmainloop`, so `check_session_exit` decides there too: when the
/// session goes on (interactive REPL, `options(error)`, or
/// `options(catch.script.errors)`), control returns to `R_ReplConsole` (on a
/// TTY after Ctrl-D, EOF is cleared so the user can continue typing; on a
/// finished script/pipe, `R_ReplConsole` reads EOF and `end_Rmainloop` runs
/// again). As in GNU R, a `.Last` that always fails on an exhausted pipe then
/// never ends.
// R: main.c:run_Rmainloop, end_Rmainloop, R_CleanUp (unix/sys-std.c)
pub fn run_session(cx: &mut Cx, input: &mut Input<'_>) -> bool {
    let mut first = true;
    loop {
        if !run_console_opts(cx, input, first) {
            return false;
        }
        first = false;
        // end_Rmainloop: `if (!R_NoEcho) Rprintf("\n")`, before R_CleanUp
        if !cx.no_echo() {
            cx.rprintf(b"\n");
        }
        let mut sa = session_save(cx);
        if sa == SaveAction::Ask {
            if robigo_rtbuiltins::sysutils::interactive(cx) {
                match at_top_val(cx, ask_save_action) {
                    Some(resolved) => sa = resolved,
                    None => {
                        if !check_session_exit(cx) {
                            return false;
                        }
                        if matches!(input, Input::Stdin(_)) {
                            clear_console_tty_eof(cx);
                            continue;
                        }
                        return repeat_end_mainloop(cx, false);
                    }
                }
            } else {
                sa = SaveAction::NoSave;
            }
        }
        let yes = sa == SaveAction::Save;
        if dot_last_and_save(cx, yes) {
            return true;
        }
        if !check_session_exit(cx) {
            return false;
        }
        if robigo_rtbuiltins::sysutils::interactive(cx) && matches!(input, Input::Stdin(_)) {
            clear_console_tty_eof(cx);
            continue;
        }
        return repeat_end_mainloop(cx, yes);
    }
}

fn dot_last_and_save(cx: &mut Cx, yes: bool) -> bool {
    let ok = dot_last(cx) && (!yes || !cx.dirty_image() || at_top(cx, save_global_env));
    if ok && yes {
        crate::history::save_session_history(cx);
    }
    ok
}

/// Spent-input recovery loop (`options(error)` / `catch.script.errors` on a
/// finished script/pipe, or a non-`Stdin` input): `console_at_end` shows the
/// prompt and hits EOF, then `end_Rmainloop`'s newline + `.Last`/save runs
/// again until it succeeds or `check_session_exit` halts.
fn repeat_end_mainloop(cx: &mut Cx, yes: bool) -> bool {
    if !console_at_end(cx) {
        return false;
    }
    loop {
        if !cx.no_echo() {
            cx.rprintf(b"\n");
        }
        if dot_last_and_save(cx, yes) {
            return true;
        }
        if !check_session_exit(cx) || !console_at_end(cx) {
            return false;
        }
    }
}

pub fn clear_console_tty_eof(cx: &Cx) {
    if let Some(shared) = cx.ext::<ConsoleStdin>() {
        shared.0.borrow_mut().clear_tty_eof();
    }
}

/// `R_ReplConsole` once its input is used up, as after `check_session_exit`
/// let the session go on at the end: its read writes the prompt (unless
/// `R_NoEcho`) and finds the end. False if writing the prompt failed (the
/// error reported).
// R: main.c:R_ReplConsole, unix/sys-std.c:Rstd_ReadConsole
fn console_at_end(cx: &mut Cx) -> bool {
    match read_console(cx, &mut Input::Bytes(b""), 1, 0) {
        Ok(_) => true,
        Err(err) => {
            // (reported where it was raised)
            cx.resolve_exit(err, None);
            false
        }
    }
}

/// An error raised at the top level, as the console's parse error and its
/// "unexpected end of input" are (`error()` with `R_Toplevel` the context):
/// reported where it is raised, by the handlers then the default handling.
/// Its jump lands on a REPL top-level record, so `R_HandlerStack` and
/// `R_RestartStack`, which the error's signal left as it found them or
/// emptied, are restored from the top level's saved stacks, the global
/// calling handlers among them.
// R: errors.c:jump_to_top_ex, context.c:R_restore_globals
pub(crate) fn error_at_top(cx: &mut Cx, msg: &str) {
    error_at_top_after(cx, &[], msg)
}

/// [`error_at_top`] after the lexer's `warnings`, raised at the top level
/// first ([`parse_warnings`]), so that the error report prints them.
pub(crate) fn error_at_top_after(cx: &mut Cx, warnings: &[String], msg: &str) {
    raise_at_top_after(cx, warnings, |cx| cx.error_call(None, msg))
}

// R: gram.y:raiseParseError, raiseLexError; source.c:parseError
pub(crate) fn parse_error_at_top_after(
    cx: &mut Cx,
    warnings: &[String],
    src: robigo_syntax::Source<'_>,
    e: &robigo_syntax::ParseError,
    msg: &str,
) {
    if e.style == robigo_syntax::ErrorStyle::Condition {
        raise_at_top_after(cx, warnings, |cx| crate::parse_cond::signal(cx, src, e, crate::parse_cond::NO_SRCFILE))
    } else {
        error_at_top_after(cx, warnings, msg)
    }
}

fn raise_at_top_after(cx: &mut Cx, warnings: &[String], raise: impl FnOnce(&mut Cx) -> RError) {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let landed = cx
            .repl_toplevel(g, base, |cx| {
                warnings.iter().try_for_each(|w| cx.warning(w))?;
                Err(raise(cx))
            })
            .expect("robigo: an exit that passed the top level");
        debug_assert!(!landed, "robigo: an error that returned");
    })
}

/// `check_session_exit()`, run after a jump to the top level: a script
/// goes on (true) when `options(error)` is set or
/// `options(catch.script.errors)` is TRUE; otherwise it halts (false: the
/// caller writes "Execution halted" and quits with status 1, running no
/// `.Last`). An interactive session always goes on.
// R: main.c:check_session_exit
pub fn check_session_exit(cx: &mut Cx) -> bool {
    // (R_Interactive: the session goes on at the prompt)
    if robigo_rtbuiltins::sysutils::interactive(cx) {
        return true;
    }
    cx.scope(|cx, s| {
        let go_on = (|| {
            let error = robigo_rtbuiltins::options::get_option(cx, s, b"error")?;
            if error.bind(cx).sexptype() != NILSXP {
                return Ok(true);
            }
            // R_isTRUE
            let c = robigo_rtbuiltins::options::get_option(cx, s, b"catch.script.errors")?;
            let c = c.bind(cx);
            Ok::<bool, RError>(c.sexptype() == LGLSXP && c.as_ints() == Some(&[1][..]))
        })();
        match go_on {
            Ok(b) => b,
            Err(err) => {
                cx.resolve_exit(err, None);
                false
            }
        }
    })
}

/// `R_ReadConsole(R_PromptString(0, prompt_type), buf, CONSOLE_BUFFER_SIZE,
/// 1)` when R is not interactive: the prompt written unless `R_NoEcho`, then
/// the next line of `input` as `fgets` reads it (through its newline, at
/// most `CONSOLE_BUFFER_SIZE - 1` bytes, `strlen`'s up to a NUL), its CRLF
/// as LF, a newline added to the input's last line, the line written unless
/// `R_NoEcho`. None at the end of the input, after the prompt all the same.
///
/// GNU R writes both with `fputs` to the process's `stdout`, past any
/// `sink()`; here that is the console's output, which robigo-rt has no
/// `sink()` for yet.
///
/// When R is interactive, it is `Rstd_ReadConsole`'s path without readline
/// (`--no-readline`; robigo-rt has no readline): the prompt written and
/// flushed (unless `R_NoEcho`), then the line `fgets` reads, as it is.
// R: unix/sys-std.c:Rstd_ReadConsole
#[allow(unsafe_code)]
fn read_console(cx: &mut Cx, input: &mut Input<'_>, prompt_type: i32, browselevel: i32) -> RResult<Read> {
    // SAFETY: `input` is live for the duration of this call; `read_console_raw`
    // only borrows it transiently for buffer inspection and `fgets` (neither of
    // which re-enters R).
    unsafe { read_console_raw(cx, std::ptr::from_mut(input).cast(), prompt_type, browselevel, false) }
}

/// `read_console` inside a REPL top-level record: returns `Some(read)` when
/// it returned normally, `None` when an R error or top-level jump landed on
/// `R_Toplevel` (e.g., from `ptr_R_Busy(0)`, `R_PromptString`, or
/// `ptr_R_ReadConsole`).
fn read_console_at_top(cx: &mut Cx, input: &mut Input<'_>, prompt_type: i32) -> Option<Read> {
    let mut got = None;
    let ok = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| {
            got = Some(read_console(cx, input, prompt_type, 0)?);
            Ok(())
        })
        .expect("robigo: an exit that passed the top level")
    });
    if ok { got } else { None }
}

/// Try reading a line through an embedding application's `ptr_R_ReadConsole`
/// (`cx.front_end_read_console`): returns `Ok(Some(Some(bytes)))` on a line,
/// `Ok(Some(None))` on EOF (`ptr_R_ReadConsole` returned 0), or `Ok(None)`
/// when there is no front end or `ptr_R_ReadConsole` is the default reader.
#[allow(unsafe_code)]
fn try_front_end_read_console(cx: &mut Cx, prompt: &[u8], len: usize, hist: i32) -> RResult<Option<Option<Vec<u8>>>> {
    if robigo_rtcore::front_end().is_none() {
        return Ok(None);
    }
    let mut prompt_c = prompt.to_vec();
    if let Some(nul) = prompt_c.iter().position(|&b| b == 0) {
        prompt_c.truncate(nul);
    }
    prompt_c.push(0);
    let cap = len.clamp(1, CONSOLE_BUFFER_SIZE);
    let mut cbuf = vec![0u8; cap + 1];
    // SAFETY: `prompt_c` is NUL-terminated and `cbuf` has `cap` writable bytes
    // plus a trailing NUL guard.
    let Some(n) =
        (unsafe { cx.front_end_read_console(prompt_c.as_ptr().cast(), cbuf.as_mut_ptr().cast(), cap as i32, hist) })?
    else {
        return Ok(None);
    };
    if n == 0 {
        return Ok(Some(None));
    }
    let ll = cbuf.iter().take(cap).position(|&b| b == 0).unwrap_or(cap);
    cbuf.truncate(ll);
    Ok(Some(Some(cbuf)))
}

enum NoEchoRead {
    Line { bytes: Vec<u8>, hit_eof: bool },
    Eof,
    Interrupt,
}

#[cfg(unix)]
struct NoEchoGuard {
    fd: i32,
    orig: libc::termios,
}

#[cfg(unix)]
impl NoEchoGuard {
    #[allow(unsafe_code)]
    fn enter(fd: i32) -> Option<Self> {
        // SAFETY: `termios` is plain C data initialized immediately by `tcgetattr`.
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `orig` is a valid mutable `libc::termios`.
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return None;
        }
        let echo_bits = libc::ECHO | libc::ECHONL;
        if (orig.c_lflag & echo_bits) == 0 {
            return None;
        }
        let mut noecho = orig;
        noecho.c_lflag &= !echo_bits;
        // SAFETY: `noecho` is derived from `orig` and valid; `TCSADRAIN`
        // waits for output without discarding unread input.
        if unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &noecho) } != 0 {
            return None;
        }
        Some(Self { fd, orig })
    }
}

#[cfg(unix)]
impl Drop for NoEchoGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.orig` was obtained from `tcgetattr(self.fd, ...)`.
        let _ = unsafe { libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.orig) };
    }
}

/// Read one line byte-at-a-time from a terminal fd under `R_NoEcho`
/// (`--slave` / `--no-echo` / `options(echo = FALSE)`), with `ECHO` and
/// `ECHONL` temporarily disabled and restored on drop. Reading one byte per
/// syscall leaves any write-ahead bytes sent after `\n` (such as keypresses
/// for `cli::keypress()`) unread in the kernel pty buffer.
// R: unix/sys-std.c:Rstd_ReadConsole
fn read_line_no_echo_tty(
    fd: i32,
    len: usize,
    check_interrupt: bool,
    mut pending_interrupt: impl FnMut() -> bool,
) -> NoEchoRead {
    if len <= 1 {
        return NoEchoRead::Eof;
    }
    #[cfg(unix)]
    let _guard = NoEchoGuard::enter(fd);
    let max_bytes = len - 1;
    let mut line = Vec::new();
    let mut hit_eof = false;
    let mut byte = [0u8; 1];
    loop {
        if check_interrupt && pending_interrupt() {
            return NoEchoRead::Interrupt;
        }
        if check_interrupt {
            match robigo_rtcore::clib::wait_readable_or(fd, &mut pending_interrupt) {
                Ok(robigo_rtcore::clib::Ready::Interrupt) => return NoEchoRead::Interrupt,
                Ok(robigo_rtcore::clib::Ready::Input) => {}
                Err(_) => {
                    hit_eof = true;
                    break;
                }
            }
        }
        match robigo_rtcore::clib::read_fd(fd, &mut byte) {
            Ok(0) => {
                hit_eof = true;
                break;
            }
            Ok(_) => {
                let b = byte[0];
                line.push(b);
                if b == b'\n' || line.len() >= max_bytes {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !check_interrupt && robigo_rtcore::clib::wait_readable_or(fd, || false).is_err() {
                    hit_eof = true;
                    break;
                }
                continue;
            }
            Err(_) => {
                hit_eof = true;
                break;
            }
        }
    }
    if line.is_empty() { NoEchoRead::Eof } else { NoEchoRead::Line { bytes: line, hit_eof } }
}

/// # Safety
/// `input_ptr` must point to a valid, live [`Input`] for the duration of this
/// call.
#[allow(unsafe_code)]
unsafe fn mark_stdin_eof(cx: &mut Cx, input_ptr: *mut Input<'static>) {
    if let Some(shared) = cx.ext::<ConsoleStdin>() {
        shared.0.borrow_mut().eof = true;
    } else if let Input::Stdin(r) =
        // SAFETY: caller guarantees `input_ptr` is valid and unaliased.
        unsafe { &mut *input_ptr }
    {
        r.eof = true;
    }
}

/// # Safety
/// `input_ptr` must point to a valid, live [`Input`] for the duration of this
/// call. Any borrow of `*input_ptr` is released before running R code
/// (`prompt_string`, interrupt handlers) so re-entrant `browser()` calls never
/// alias `&mut Input`.
// R: unix/sys-std.c:Rstd_ReadConsole
#[allow(unsafe_code)]
unsafe fn read_console_raw(
    cx: &mut Cx,
    input_ptr: *mut Input<'static>,
    prompt_type: i32,
    browselevel: i32,
    in_browser: bool,
) -> RResult<Read> {
    // Rf_ReplIteration's R_Busy(0) before it reads
    cx.r_busy(0)?;
    let prompt = if cx.no_echo() { Vec::new() } else { prompt_string(cx, browselevel, prompt_type)? };
    // R: unix/system.c:R_ReadConsole — when an embedding host replaced
    // ptr_R_ReadConsole, drive it directly (with R_PromptString as prompt and
    // addtohistory = 1).
    if let Some(res) = try_front_end_read_console(cx, &prompt, CONSOLE_BUFFER_SIZE, i32::from(!in_browser))? {
        return Ok(match res {
            Some(line) => {
                if robigo_rtbuiltins::sysutils::interactive(cx) && !in_browser {
                    crate::history::record_line(cx, &line);
                }
                Read::Line(line)
            }
            None => Read::End,
        });
    }
    cx.check_console_reader()?;
    let interactive = robigo_rtbuiltins::sysutils::interactive(cx);
    if interactive && !cx.no_echo() && crate::history::using_readline(cx) {
        // SAFETY: `input_ptr` is live; borrow is dropped before calling the editor.
        let use_line_edit = match unsafe { &*input_ptr } {
            Input::Stdin(r) => {
                let (buffered, eof, fd) = match cx.ext::<ConsoleStdin>() {
                    Some(shared) => {
                        let b = shared.0.borrow();
                        (b.buffered(), b.eof, b.raw_fd())
                    }
                    None => (r.buffered(), r.eof, r.raw_fd()),
                };
                !buffered && !eof && fd == 0 && robigo_inputs::is_terminal(0)
            }
            _ => false,
        };
        if use_line_edit {
            let hist = crate::history::entries_snapshot(cx);
            match crate::line_edit::read_line_interactive(cx, &prompt, &hist) {
                crate::line_edit::LineEditResult::Line(mut buf) => {
                    let ll = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    buf.truncate(ll);
                    if !in_browser {
                        crate::history::record_line(cx, &buf);
                    }
                    return Ok(Read::Line(buf));
                }
                crate::line_edit::LineEditResult::Eof => return Ok(Read::End),
                crate::line_edit::LineEditResult::Interrupt => {
                    if in_browser {
                        return Err(crate::conditions::onintr_no_resume(cx));
                    }
                    interrupt_at_top(cx);
                    return Ok(Read::Reset);
                }
                crate::line_edit::LineEditResult::Fallback => {}
            }
        }
    }
    // the prompt unless R_NoEcho (R_PromptString's ""); interactive,
    // without readline, the line is not written back (the terminal shows
    // what is typed)
    let echo = !interactive && !cx.no_echo();
    if !cx.no_echo() {
        // R: unix/sys-std.c:Rstd_ReadConsole writes prompts to the console, bypassing sink()
        cx.write_console_out(&prompt);
        // fflush(stdout): the prompt shows before the read waits
        cx.flush_console();
    }
    let len = CONSOLE_BUFFER_SIZE;
    let stdin_state = if interactive || cx.no_echo() {
        // SAFETY: `input_ptr` is live; borrow is dropped before any R code runs.
        match unsafe { &*input_ptr } {
            Input::Stdin(r) => Some(match cx.ext::<ConsoleStdin>() {
                Some(shared) => {
                    let b = shared.0.borrow();
                    (b.buffered(), b.eof, b.raw_fd())
                }
                None => (r.buffered(), r.eof, r.raw_fd()),
            }),
            _ => None,
        }
    } else {
        None
    };
    let (read, hit_eof) = if let Some((buffered, eof, fd)) = stdin_state
        && !buffered
        && !eof
        && fd == 0
        && cx.no_echo()
        && robigo_inputs::is_terminal(0)
    {
        match read_line_no_echo_tty(fd, len, interactive, || cx.take_user_interrupt()) {
            NoEchoRead::Line { bytes, hit_eof } => (std::borrow::Cow::Owned(bytes), hit_eof),
            NoEchoRead::Eof => {
                // SAFETY: `input_ptr` is live and unaliased.
                unsafe { mark_stdin_eof(cx, input_ptr) };
                return Ok(Read::End);
            }
            NoEchoRead::Interrupt => {
                if in_browser {
                    return Err(crate::conditions::onintr_no_resume(cx));
                }
                interrupt_at_top(cx);
                return Ok(Read::Reset);
            }
        }
    } else {
        // interactive: the wait for input takes a user interrupt (sys-std.c's
        // R_checkActivityEx with handleInterrupt), one already pending first
        // (the input buffered or at its end, there is no wait)
        if interactive && let Some((buffered, eof, fd)) = stdin_state {
            let interrupted = if !buffered && !eof {
                matches!(
                    robigo_rtcore::clib::wait_readable_or(fd, || cx.take_user_interrupt()),
                    Ok(robigo_rtcore::clib::Ready::Interrupt)
                )
            } else {
                cx.take_user_interrupt()
            };
            if interrupted {
                if in_browser {
                    // R: unix/sys-std.c:handleInterrupt -> onintrNoResume() inside
                    // the active browser context (never a fresh repl_toplevel).
                    return Err(crate::conditions::onintr_no_resume(cx));
                }
                interrupt_at_top(cx);
                return Ok(Read::Reset);
            }
        }
        // SAFETY: `input_ptr` is live; `fgets` performs only raw I/O / slice
        // operations and never re-enters R, so this `&mut` borrow cannot alias.
        let Some(read) = (unsafe { &mut *input_ptr }).fgets(cx, len) else {
            return Ok(Read::End);
        };
        (read, false)
    };
    if hit_eof {
        // SAFETY: `input_ptr` is live and unaliased.
        unsafe { mark_stdin_eof(cx, input_ptr) };
    }
    // feof: fgets stopped at the end of the input, not at a newline or the
    // end of the buffer
    let eof = hit_eof || (!read.ends_with(b"\n") && read.len() < len - 1);
    // Rf_ReplIteration (and strlen) take the buffer up to its first NUL
    let ll = read.iter().position(|&b| b == 0).unwrap_or(read.len());
    let mut buf = read.into_owned();
    buf.truncate(ll);
    if interactive {
        if !in_browser {
            crate::history::record_line(cx, &buf);
        }
        return Ok(Read::Line(buf));
    }
    // remove CR in CRLF ending
    if buf.ends_with(b"\r\n") {
        buf.truncate(buf.len() - 2);
        buf.push(b'\n');
    }
    // according to system.txt, should be terminated in \n
    if eof && !buf.ends_with(b"\n") && buf.len() < len {
        buf.push(b'\n');
    }
    if echo {
        // R: unix/sys-std.c:Rstd_ReadConsole echoes non-interactive input to the console, bypassing sink()
        cx.write_console_out(&buf);
    }
    Ok(Read::Line(buf))
}

// R: unix/system.c:R_ReadConsole, unix/sys-std.c:Rstd_ReadConsole
pub(crate) fn read_console_hook(cx: &mut Cx, prompt: &[u8], len: usize, addtohistory: i32) -> RResult<Option<Vec<u8>>> {
    if let Some(line) = try_front_end_read_console(cx, prompt, len, addtohistory)? {
        return Ok(line);
    }
    let interactive = robigo_rtbuiltins::sysutils::interactive(cx);
    // R: unix/sys-std.c:Rstd_ReadConsole — only the non-interactive branch
    // suppresses an explicit prompt under R_NoEcho; interactive callers
    // (e.g. file.choose) emit their prompt unconditionally.
    let suppress = !interactive && cx.no_echo();
    let shown = if suppress { b"" } else { prompt };
    let Some(mut line) = read_console_bytes(cx, shown, len)? else {
        return Ok(None);
    };
    if !interactive {
        // R: unix/sys-std.c:Rstd_ReadConsole strips CR in CRLF and echoes unless R_NoEcho
        let n = line.len();
        if n >= 2 && line[n - 1] == b'\n' && line[n - 2] == b'\r' {
            line[n - 2] = b'\n';
            line.pop();
        }
        if !cx.no_echo() {
            cx.write_console_out(&line);
            cx.flush_console();
        }
    }
    Ok(Some(line))
}

// R: unix/sys-std.c:Rstd_ReadConsole
pub fn read_console_bytes(cx: &mut Cx, prompt: &[u8], len: usize) -> RResult<Option<Vec<u8>>> {
    cx.check_console_reader()?;
    if !prompt.is_empty() {
        cx.write_console_out(prompt);
    }
    cx.flush_console();
    if len <= 1 {
        return Ok(None);
    }
    let (buffered, eof, fd) = match cx.ext::<ConsoleStdin>() {
        Some(shared) => {
            let b = shared.0.borrow();
            (b.buffered(), b.eof, b.raw_fd())
        }
        None => (false, true, 0),
    };
    if !buffered && !eof && fd == 0 && cx.no_echo() && robigo_inputs::is_terminal(0) {
        return match read_line_no_echo_tty(fd, len, true, || cx.take_user_interrupt()) {
            NoEchoRead::Line { bytes, hit_eof } => {
                if hit_eof && let Some(shared) = cx.ext::<ConsoleStdin>() {
                    shared.0.borrow_mut().eof = true;
                }
                Ok(Some(bytes))
            }
            NoEchoRead::Eof => {
                if let Some(shared) = cx.ext::<ConsoleStdin>() {
                    shared.0.borrow_mut().eof = true;
                }
                Ok(None)
            }
            NoEchoRead::Interrupt => Err(crate::conditions::onintr_no_resume(cx)),
        };
    }
    if !buffered && !eof {
        match robigo_rtcore::clib::wait_readable_or(fd, || cx.take_user_interrupt()) {
            Ok(robigo_rtcore::clib::Ready::Interrupt) => {
                return Err(crate::conditions::onintr_no_resume(cx));
            }
            Ok(robigo_rtcore::clib::Ready::Input) | Err(_) => {}
        }
    } else if cx.take_user_interrupt() {
        return Err(crate::conditions::onintr_no_resume(cx));
    }
    let Some(shared) = cx.ext::<ConsoleStdin>() else {
        return Ok(None);
    };
    let line = shared.0.borrow_mut().fgets(len);
    Ok(line)
}

// R: connections.c:stdin_fgetc
pub(crate) fn stdin_fgetc(cx: &mut Cx) -> RResult<i32> {
    cx.check_console_reader()?;
    let interactive = robigo_rtbuiltins::sysutils::interactive(cx);
    if interactive {
        let (buffered, eof, fd) = match cx.ext::<ConsoleStdin>() {
            Some(shared) => {
                let b = shared.0.borrow();
                (b.buffered(), b.eof, b.raw_fd())
            }
            None => (false, true, 0),
        };
        if !buffered && !eof {
            match robigo_rtcore::clib::wait_readable_or(fd, || cx.take_user_interrupt()) {
                Ok(robigo_rtcore::clib::Ready::Interrupt) => {
                    return Err(crate::conditions::onintr_no_resume(cx));
                }
                Ok(robigo_rtcore::clib::Ready::Input) | Err(_) => {}
            }
        } else if cx.take_user_interrupt() {
            return Err(crate::conditions::onintr_no_resume(cx));
        }
    }
    let Some(shared) = cx.ext::<ConsoleStdin>() else {
        return Ok(-1);
    };
    let byte = shared.0.borrow_mut().getc();
    Ok(byte.map_or(-1, i32::from))
}

/// `readline()`), draining the full line through `\n` or EOF while retaining
/// at most `MAXELTSIZE - 2` (8190) bytes after skipping leading spaces/tabs,
/// and checking for user interrupts while waiting.
// R: scan.c:do_readln, unix/sys-std.c:Rstd_ReadConsole
pub(crate) fn read_console_line(cx: &mut Cx, prompt: &[u8]) -> RResult<Option<Vec<u8>>> {
    const MAX_KEEP: usize = 8190;
    if let Some(first) = try_front_end_read_console(cx, prompt, CONSOLE_BUFFER_SIZE, 0)? {
        let Some(mut chunk) = first else {
            return Ok(None);
        };
        let mut out = Vec::new();
        let mut skipping_leading = true;
        loop {
            let ended = chunk.ends_with(b"\n");
            let body = if ended { &chunk[..chunk.len() - 1] } else { &chunk[..] };
            for &b in body {
                if skipping_leading {
                    if b == b' ' || b == b'\t' {
                        continue;
                    }
                    skipping_leading = false;
                }
                if out.len() < MAX_KEEP {
                    out.push(b);
                }
            }
            // R: scan.c:do_readln / ConsoleGetchar drains until '\n' or EOF
            // (R_ReadConsole returning 0), matching the default fgets loop;
            // also stop on an empty chunk so a callback returning 1 with ""
            // cannot spin.
            if ended || chunk.is_empty() {
                break;
            }
            match try_front_end_read_console(cx, b"", CONSOLE_BUFFER_SIZE, 0)? {
                Some(Some(next)) => chunk = next,
                _ => break,
            }
        }
        while matches!(out.last(), Some(b'\r' | b' ' | b'\t')) {
            out.pop();
        }
        return Ok(Some(out));
    }
    cx.check_console_reader()?;
    if !prompt.is_empty() {
        // R: unix/sys-std.c:Rstd_ReadConsole writes the prompt directly to stdout, past any sink()
        cx.write_console_out(prompt);
        cx.flush_console();
    }
    let (buffered, eof, fd) = match cx.ext::<ConsoleStdin>() {
        Some(shared) => {
            let b = shared.0.borrow();
            (b.buffered(), b.eof, b.raw_fd())
        }
        None => (false, true, 0),
    };
    let push_chunk = |chunk: &[u8], out: &mut Vec<u8>, skipping_leading: &mut bool| -> bool {
        let ended = chunk.ends_with(b"\n");
        let body = if ended { &chunk[..chunk.len() - 1] } else { chunk };
        for &b in body {
            if *skipping_leading {
                if b == b' ' || b == b'\t' {
                    continue;
                }
                *skipping_leading = false;
            }
            if out.len() < MAX_KEEP {
                out.push(b);
            }
        }
        ended
    };
    if !buffered && !eof && fd == 0 && cx.no_echo() && robigo_inputs::is_terminal(0) {
        let mut out = Vec::new();
        let mut skipping_leading = true;
        let mut saw_any = false;
        loop {
            match read_line_no_echo_tty(fd, CONSOLE_BUFFER_SIZE, true, || cx.take_user_interrupt()) {
                NoEchoRead::Line { bytes, hit_eof } => {
                    saw_any = true;
                    if hit_eof && let Some(shared) = cx.ext::<ConsoleStdin>() {
                        shared.0.borrow_mut().eof = true;
                    }
                    let ended = push_chunk(&bytes, &mut out, &mut skipping_leading);
                    if ended || hit_eof {
                        break;
                    }
                }
                NoEchoRead::Eof => {
                    if let Some(shared) = cx.ext::<ConsoleStdin>() {
                        shared.0.borrow_mut().eof = true;
                    }
                    break;
                }
                NoEchoRead::Interrupt => return Err(crate::conditions::onintr_no_resume(cx)),
            }
        }
        if !saw_any {
            return Ok(None);
        }
        while matches!(out.last(), Some(b'\r' | b' ' | b'\t')) {
            out.pop();
        }
        return Ok(Some(out));
    }
    if !buffered && !eof {
        match robigo_rtcore::clib::wait_readable_or(fd, || cx.take_user_interrupt()) {
            Ok(robigo_rtcore::clib::Ready::Interrupt) => {
                return Err(crate::conditions::onintr_no_resume(cx));
            }
            Ok(robigo_rtcore::clib::Ready::Input) | Err(_) => {}
        }
    } else if cx.take_user_interrupt() {
        return Err(crate::conditions::onintr_no_resume(cx));
    }
    let Some(shared) = cx.ext::<ConsoleStdin>() else {
        return Ok(None);
    };
    let mut r = shared.0.borrow_mut();
    let mut out = Vec::new();
    let mut skipping_leading = true;
    let mut saw_any = false;
    while let Some(chunk) = r.fgets(CONSOLE_BUFFER_SIZE) {
        saw_any = true;
        if push_chunk(&chunk, &mut out, &mut skipping_leading) {
            break;
        }
    }
    if !saw_any {
        return Ok(None);
    }
    while matches!(out.last(), Some(b'\r' | b' ' | b'\t')) {
        out.pop();
    }
    Ok(Some(out))
}

fn interrupt_at_top(cx: &mut Cx) {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let landed = cx
            .repl_toplevel(g, base, |cx| Err(crate::conditions::onintr_no_resume(cx)))
            .expect("robigo: an exit that passed the top level");
        debug_assert!(!landed, "robigo: an interrupt that returned");
    })
}

#[allow(unsafe_code)]
pub(crate) fn read_browser_console(
    cx: &mut Cx,
    fallback: &mut Input<'_>,
    prompt_type: i32,
    browselevel: i32,
) -> RResult<Read> {
    let interactive = robigo_rtbuiltins::sysutils::interactive(cx);
    let ptr = crate::prims::state(cx).console_input.get();
    let input_ptr: *mut Input<'static> = if !ptr.is_null() {
        ptr
    } else if interactive {
        std::ptr::from_mut(fallback).cast()
    } else {
        return Ok(Read::End);
    };
    // SAFETY: `input_ptr` points to a live `Input` on `run_console`'s or
    // `browser_repl`'s stack frame.
    unsafe { read_console_raw(cx, input_ptr, prompt_type, browselevel, true) }
}

// R: main.c:R_PromptString
fn prompt_string(cx: &mut Cx, browselevel: i32, prompt_type: i32) -> RResult<Vec<u8>> {
    if prompt_type == 1 && browselevel > 0 {
        return Ok(format!("Browse[{browselevel}]> ").into_bytes());
    }
    let name: &[u8] = if prompt_type == 1 { b"prompt" } else { b"continue" };
    cx.scope(|cx, s| {
        let v = robigo_rtbuiltins::options::get_option(cx, s, name)?;
        // CHAR(STRING_ELT(v, 0)): options() keeps both a string
        let first = v
            .bind(cx)
            .as_vector::<robigo_rtcore::Char<'_>>()
            .filter(|v| !v.is_empty())
            .map(|v| v.get(0).bytes().to_vec());
        match first {
            Some(b) => Ok(b),
            None => Err(cx.error(&format!("robigo: getOption(\"{}\") is not a string", String::from_utf8_lossy(name)))),
        }
    })
}

/// The lexer's warnings, raised as the parser raises them, `warning()` at
/// the top level (R_Toplevel: no call); collected for `PrintWarnings`,
/// or printed or made an error as `options(warn)` says. False when one
/// became an error (reported at the top).
// R: gram.y:NumericValue, mkString2 (warning), errors.c:warning
fn parse_warnings(cx: &mut Cx, warnings: &[String]) -> bool {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| warnings.iter().try_for_each(|w| cx.warning(w)))
            .expect("robigo: an exit that passed the top level")
    })
}

// R: source.c:parseError, getParseContext
pub(crate) fn parse_error_message(src: robigo_syntax::Source<'_>, e: &robigo_syntax::ParseError) -> String {
    use robigo_syntax::ErrorStyle;
    match e.style {
        // (shown lossily: the console signals a condition through
        // parse_cond::signal, with the message's bytes)
        ErrorStyle::Condition => {
            String::from_utf8_lossy(&robigo_syntax::condition_message(src, robigo_syntax::CONSOLE_SRCNAME, e))
                .into_owned()
        }
        ErrorStyle::RError => e.message.clone(),
        ErrorStyle::Grammar => {
            let lines = robigo_syntax::parse_context(src.raw(), e.end);
            match lines.len() {
                0 => e.message.clone(),
                1 => format!("{} in \"{}\"", e.message, lines[0]),
                _ => format!("{} in:\n\"{}\n{}\"", e.message, lines[lines.len() - 2], lines[lines.len() - 1]),
            }
        }
    }
}

/// Restores the isolate's `console_input` on every exit path, including
/// unwinding, so a stale pointer into `run_console`'s frame cannot survive a
/// panic.
struct ConsoleInputScope<'a> {
    cx: &'a mut Cx,
    prev: *mut Input<'static>,
}

impl Drop for ConsoleInputScope<'_> {
    fn drop(&mut self) {
        crate::prims::state(self.cx).console_input.set(self.prev);
    }
}

fn eval_statement_with_input(
    cx: &mut Cx,
    input: &mut Input<'_>,
    expr: &robigo_syntax::Expr<'_>,
    src: &[u8],
    warnings: &[String],
    savestack: i32,
) -> bool {
    let prev = crate::prims::state(cx).console_input.replace(std::ptr::from_mut(input).cast());
    let guard = ConsoleInputScope { cx, prev };
    eval_statement(guard.cx, expr, src, warnings, savestack)
}

/// `Rf_ReplIteration`'s PARSE_OK branch: evaluate in the global
/// environment at the top level, set `.Last.value`, print a visible value,
/// then the deferred warnings. False when an error ended the statement.
// R: main.c:Rf_ReplIteration
fn eval_statement(
    cx: &mut Cx,
    expr: &robigo_syntax::Expr<'_>,
    src: &[u8],
    warnings: &[String],
    savestack: i32,
) -> bool {
    // R: main.c:Rf_ReplIteration (resetTimeLimits before evaluating each top-level statement)
    cx.reset_time_limits();
    // under PROTECT(thisExpr), then PROTECT(value) for the print; R_Busy(1)
    // runs inside repl_eval_toplevel's top-level context so a callback error
    // jumps to R_Toplevel cleanly.
    crate::base::repl_eval_toplevel(cx, expr, Some(src), warnings, |cx| cx.global_env(), savestack, (1, 2))
}

/// `R_dot_Last()`, which `R_CleanUp` runs when a session ends normally
/// (Rscript's `--file` implies no save, so `runLast` holds): `.Last()` if
/// `.Last`, looked up from the global environment, is a closure; then
/// `.Last.sys()` from the base namespace the same way (only `R CMD
/// BATCH`'s profile defines one), each at the top level. False when an
/// error ended one: reported where it was raised, and
/// [`run_session`] asks `check_session_exit` whether the session halts.
///
/// As GNU R 4.6.2 does (`tests/rt/toplevel/dot-last-*.R`): neither call has
/// a context of its own, so an error in `.Last` jumps to the top level and
/// `check_session_exit`'s `R_CleanUp(SA_NOSAVE, 1, 0)` runs no
/// `.Last.sys`; the values go to `R_CurrentExpr`, not `.Last.value`.
// R: main.c:R_dot_Last
pub fn dot_last(cx: &mut Cx) -> bool {
    cx.scope(|cx, s| {
        let global = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let ns = s.root(cx, cx.base_namespace());
        call_if_closure(cx, b".Last", global, global) && call_if_closure(cx, b".Last.sys", ns, base)
    })
}

/// `R_dot_Last`'s step: `name()` evaluated in `rho` at the top level when
/// `findVar(name, from)` is a closure. The call's head is the symbol
/// (`lang1(cmd)`), so the call finds the function from `rho` again: a
/// `.Last.sys` in base (whose frame the base namespace shares) is found
/// from `R_BaseEnv`, one only in the global environment is found by
/// `findVar` through the namespace's parent but not by the call ("could
/// not find function"), as in GNU R.
///
/// The lookup and the call both run in R_Toplevel (`R_dot_Last` sets it
/// the global context), so an error in either lands on a REPL top-level
/// record.
pub(crate) fn call_if_closure(cx: &mut Cx, name: &[u8], from: Root<'_>, rho: Root<'_>) -> bool {
    cx.scope(|cx, s| {
        let sym = s.out(cx);
        let symr = sym.root();
        let f = s.out(cx);
        let fr = f.root();
        let call = s.out(cx);
        let callr = call.root();
        let o = s.out(cx);
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| {
            cx.build(sym, |cx| Ok(cx.install(name)?.as_ref()))?;
            cx.find_var(symr, from, f)?;
            if fr.bind(cx).sexptype() != CLOSXP {
                return Ok(());
            }
            // lang1(cmd)
            cx.build(call, |cx| {
                let nil = cx.nil();
                cx.lcons(symr.bind(cx), nil)
            })?;
            crate::eval(cx, callr, rho, o)
        })
        .expect("robigo: an exit that passed the top level")
    })
}

/// The text `verrorcall_dflt` writes for the pending error `e` (its message
/// and call), without the traceback: for errors outside a session (the
/// loader's), which no handler sees.
// R: errors.c:verrorcall_dflt
pub fn error_text(cx: &Cx, e: &RError) -> String {
    let (v, _, call) = cx.exit_objects(e);
    let msg = match v.as_scalar::<robigo_rtcore::Char<'_>>() {
        Some(c) => String::from_utf8_lossy(c.bytes()).into_owned(),
        None => format!("robigo: an exit of kind {:?} reached the top level", cx.exit_info(e)),
    };
    let mut buf = if call.sexptype() != NILSXP {
        let head = cx.tr_r("Error in ");
        // Rvsnprintf_mbcs(tmp, msg_len - strlen(head)): at most this many
        // bytes, cut at a character boundary
        let msg = truncate_mbcs(&msg, (WARN_LENGTH + 1).saturating_sub(head.len()).saturating_sub(1));
        let dcall = deparse_call_line(cx, call);
        let mut b = String::from_utf8_lossy(&cx.tr_r_fmt("Error in %s : ", &[dcall.as_bytes()])).into_owned();
        let line1 = msg.split('\n').next().unwrap_or("");
        if 14 + wd(&dcall) + wd(line1) > LONGWARN {
            b.push_str("\n  ");
        }
        b.push_str(msg);
        b
    } else {
        let mut b = cx.tr_r("Error: ").into_owned();
        b.push_str(truncate_mbcs(&msg, WARN_LENGTH.saturating_sub(b.len())));
        b
    };
    if !buf.ends_with('\n') {
        buf.push('\n');
    }
    buf
}

/// `.Internal(quit(save, status, runLast))`: `R_CleanUp(save, status,
/// runLast)`, then the process ends, from inside the call (GNU R's `exit`:
/// no `on.exit` or `finally` runs, the console is flushed; robigo-rt's file
/// connections write through, so nothing else is left in a buffer).
///
/// The save action: `"default"` and non-interactive `"ask"` are the command
/// line's `SaveAction` (`--save` sets `SA_SAVE`, `--no-save`/`--vanilla`/
/// `--no-echo` set `SA_NOSAVE`); `"yes"` saves the image as `R_SaveGlobalEnv`
/// does, after `.Last`: `sys.save.image(".RData")` (the image is dirty by then
/// in GNU R: the start removed `.Library.site` from the global environment).
/// With `runLast`, the context is cut back to the session's base record
/// first (`R_dot_Last`'s `R_GlobalContext = &R_Toplevel`): `.Last`,
/// `.Last.sys` and the save then see no frame of quit()'s callers
/// (`sys.calls()`), and an exiting handler around quit() finds "no function
/// to return from"; an error lands on the top level, where
/// `check_session_exit` halts R, or GNU R goes back to the main loop (and,
/// `.Last` failing again at the end, never ends), which robigo-rt refuses
/// (and halts). Without it the save runs in quit()'s context, its error
/// quit()'s. If a `browser()` context is active, `quit()` warns
/// `"cannot quit from browser"` and returns `NULL` invisibly; there is no
/// session temporary directory to remove and no device to close.
// R: main.c:do_quit, R_dot_Last; unix/sys-std.c:Rstd_CleanUp;
// saveload.c:R_SaveGlobalEnvToFile
pub fn do_quit(
    cx: &mut Cx,
    call: Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "quit", 3, true)?;
    // R: main.c:1590
    if cx.count_contexts(robigo_rtcore::ctxt::BROWSER, true) > 0 {
        cx.warning("cannot quit from browser")?;
        out.set(cx, cx.nil());
        return Ok(());
    }
    let save = args.get(cx, 0);
    if save.sexptype() != STRSXP {
        return Err(cx.error("one of \"yes\", \"no\", \"ask\" or \"default\" expected."));
    }
    let Some(tmp) =
        save.as_vector::<robigo_rtcore::Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0).bytes().to_vec())
    else {
        // STRING_ELT's bounds check
        return Err(cx.error("attempt access index 0/0 in STRING_ELT"));
    };
    let save = match &tmp[..] {
        b"ask" => {
            if !robigo_rtbuiltins::sysutils::interactive(cx) {
                cx.warning("save=\"ask\" in non-interactive use: command-line default will be used")?;
            }
            SaveAction::Ask
        }
        b"no" => SaveAction::NoSave,
        b"yes" => SaveAction::Save,
        b"default" => SaveAction::Default,
        _ => return Err(cx.error("unrecognized value of 'save'")),
    };
    let mut status = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))?;
    if status == i32::MIN {
        cx.warning("invalid 'status', 0 assumed")?;
        status = 0;
    }
    let mut run_last = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    if run_last == i32::MIN {
        cx.warning("invalid 'runLast', FALSE assumed")?;
        run_last = 0;
    }
    match r_clean_up(cx, save, status, run_last != 0)? {}
}

impl SaveAction {
    pub fn sa_type(self) -> i32 {
        match self {
            SaveAction::Default => 2,
            SaveAction::NoSave => 3,
            SaveAction::Save => 4,
            SaveAction::Ask => 5,
            SaveAction::Suicide => 6,
        }
    }
}

// R: unix/system.c:R_CleanUp
pub fn r_clean_up(cx: &mut Cx, save: SaveAction, status: i32, run_last: bool) -> RResult<std::convert::Infallible> {
    cx.front_end_clean_up(save.sa_type(), status, run_last)?;
    clean_up(cx, save, status, run_last)
}

/// `R_CleanUp(save, status, 0)` while R starts ([`r_clean_up`]): an
/// embedding application's `ptr_R_CleanUp` too, as GNU R's. An R error
/// from that callback has no top level to reach yet, so robigo's clean-up
/// ends the process after it. `save` is one that saves nothing
/// (`SA_SUICIDE`, `SA_NOSAVE`).
// R: unix/system.c:R_CleanUp, unix/sys-std.c:Rstd_Suicide, main.c:check_session_exit
pub fn start_clean_up(cx: &mut Cx, save: SaveAction, status: i32) -> ! {
    debug_assert!(matches!(save, SaveAction::Suicide | SaveAction::NoSave));
    let Err(_) = r_clean_up(cx, save, status, false);
    match clean_up(cx, save, status, false) {
        Ok(never) => match never {},
        Err(_) => unreachable!("robigo: {save:?} saves nothing"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveAction {
    Default,
    NoSave,
    Save,
    Ask,
    Suicide,
}

/// The command line's `SaveAction`, which `SA_DEFAULT` means at the end:
/// set by the front end (`--save`, `--no-save`, `--vanilla`, a FILE),
/// SA_NOSAVE until it does. A layer state of its own, not an `RtState`
/// field (a new field there moves the VM's reads).
struct SessionSave(std::cell::Cell<SaveAction>);
robigo_rtcore::impl_rebuilt_ext!(SessionSave);

pub fn set_save_action(cx: &mut Cx, save: SaveAction) {
    match cx.ext::<SessionSave>() {
        Some(s) => s.0.set(save),
        None => cx.set_ext(SessionSave(std::cell::Cell::new(save))),
    }
}

fn session_save(cx: &Cx) -> SaveAction {
    cx.ext::<SessionSave>().map_or(SaveAction::NoSave, |s| s.0.get())
}

// R: unix/sys-std.c:Rstd_CleanUp
fn ask_save_action(cx: &mut Cx) -> RResult<SaveAction> {
    const PROMPT: &[u8] = b"Save workspace image? [y/n/c]: ";
    loop {
        clear_console_tty_eof(cx);
        cx.r_clearerr_console()?;
        cx.r_flush_console()?;
        let line = match try_front_end_read_console(cx, PROMPT, 128, 0)? {
            Some(line) => line,
            None => read_console_bytes(cx, PROMPT, 128)?,
        };
        match line {
            Some(bytes) => match bytes.first().copied() {
                Some(b'y' | b'Y') => return Ok(SaveAction::Save),
                Some(b'n' | b'N') => return Ok(SaveAction::NoSave),
                // GNU R resets R_GlobalContext = &R_Toplevel before onintr(),
                // so cancelling skips caller on.exit() handlers.
                Some(b'c' | b'C') => return Err(cx.abort_to_toplevel()),
                _ => continue,
            },
            None => return Ok(SaveAction::NoSave),
        }
    }
}

enum QuitOutcome {
    ReturnToMainLoop,
}

/// `R_CleanUp(save, status, runLast)` (Rstd_CleanUp): every way R ends goes
/// through it (quit(), the session's end, check_session_exit's halt,
/// R_Suicide). The save action is resolved (`SA_DEFAULT`: the command line's;
/// `SA_SAVEASK`: prompts `[y/n/c]` when interactive, else the command line's);
/// then, with `run_last`, `R_dot_Last`'s cut of the context back to the top
/// level, `.Last` and `.Last.sys`, and the image saved there (`SA_SAVE`, when
/// `R_DirtyImage`); without `run_last`, the image is saved in the caller's
/// context so an error in the save is catchable by `quit()`'s caller. Then the
/// exit finalizers, `R_CleanTempDir`, the warnings unless `SA_SUICIDE`, the
/// console flushed, and the process ended with `status` (GNU R's `exit`).
///
/// When `.Last`, `.Last.sys`, or the post-`.Last` save errors and
/// `check_session_exit` returns `true` (interactive REPL, `options(error)`, or
/// `options(catch.script.errors)`), the suspended context chain is re-attached
/// and a direct-to-toplevel abort exit (`Cx::abort_to_toplevel`) is returned
/// so Rust frames unwind cleanly back to the main loop without running caller
/// `on.exit()` handlers (`#1331`).
// R: unix/sys-std.c:Rstd_CleanUp, main.c:R_dot_Last, saveload.c:R_SaveGlobalEnv
#[allow(unsafe_code)] // R_dot_Last's context reset (Cx::reset_to_session / restore_from_session_reset)
pub fn clean_up(cx: &mut Cx, save: SaveAction, status: i32, run_last: bool) -> RResult<std::convert::Infallible> {
    let mut sa = if save == SaveAction::Default { session_save(cx) } else { save };
    if sa == SaveAction::Ask {
        if robigo_rtbuiltins::sysutils::interactive(cx) {
            sa = ask_save_action(cx)?;
        } else {
            sa = match session_save(cx) {
                SaveAction::Ask | SaveAction::Default => SaveAction::NoSave,
                s => s,
            };
        }
    }
    let yes = sa == SaveAction::Save;
    if !run_last || sa == SaveAction::Suicide {
        if yes && cx.dirty_image() {
            save_global_env(cx)?;
        }
        exit(cx, status, sa == SaveAction::Suicide)
    }
    // R_dot_Last: cut the context back to the session's base record while
    // `.Last`, `.Last.sys`, and workspace saving run. A Rust panic inside
    // `after_reset` still aborts before it could unwind across the detached
    // chain (`ROBIGO_PANIC_AFTER_RESET=1`); a recoverable R error restores the
    // detached chain and returns `abort_to_toplevel()` to unwind Rust frames
    // cleanly to the enclosing `R_ToplevelContext` without running caller
    // `on.exit()` handlers.
    // SAFETY: `restore_from_session_reset` restores `saved` before returning
    // (after all records pushed by `after_reset` have popped), and panics
    // abort inside the guard without unwinding into abandoned frames.
    let saved = unsafe { cx.reset_to_session() };
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let outcome = after_reset(cx, yes, status);
        match outcome {
            QuitOutcome::ReturnToMainLoop => {
                // SAFETY: `after_reset` popped every context it pushed above base;
                // `saved` is the matching token from `reset_to_session` above.
                // Performing the restore inside `catch_unwind` ensures any
                // protocol assertion failure lands in the `abort` arm rather
                // than unwinding across a detached context chain.
                unsafe { cx.restore_from_session_reset(saved) };
            }
        }
        outcome
    }));
    match guarded {
        Ok(QuitOutcome::ReturnToMainLoop) => Err(cx.abort_to_toplevel()),
        Err(_) => {
            // (the panic's message was printed by the hook; this line's
            // write cannot panic, as eprintln! would on a stderr it cannot
            // write: nothing between here and abort may unwind)
            use std::io::Write;
            let _ = std::io::stderr().write_all(b"robigo: a panic after quit()'s context reset: aborting\n");
            std::process::abort()
        }
    }
}

fn after_reset(cx: &mut Cx, yes: bool, status: i32) -> QuitOutcome {
    if robigo_inputs::var_os("ROBIGO_PANIC_AFTER_RESET").is_some_and(|v| v == "1") {
        panic!("robigo: ROBIGO_PANIC_AFTER_RESET");
    }
    // (R_DirtyImage read after .Last, which may assign)
    let ok = dot_last_and_save(cx, yes);
    if !ok {
        // the error landed on the top level: check_session_exit
        if check_session_exit(cx) {
            return QuitOutcome::ReturnToMainLoop;
        }
        // check_session_exit's R_CleanUp(SA_NOSAVE, 1, 0)
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        exit(cx, 1, false);
    }
    exit(cx, status, false)
}

/// `f` at a REPL top-level record: `Some(v)` on normal return, `None` when an
/// exit landed on the top level (reported where it was raised).
fn at_top_val<T>(cx: &mut Cx, f: fn(&mut Cx) -> RResult<T>) -> Option<T> {
    let mut val = None;
    let ok = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| {
            val = Some(f(cx)?);
            Ok(())
        })
        .expect("robigo: an exit that passed the top level")
    });
    if ok { val } else { None }
}

/// `f` at a REPL top-level record: false when an error ended it (reported
/// where it was raised).
fn at_top(cx: &mut Cx, f: fn(&mut Cx) -> RResult<()>) -> bool {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, f).expect("robigo: an exit that passed the top level")
    })
}

// R: saveload.c:R_SaveGlobalEnvToFile
pub fn save_global_env_to_file(cx: &mut Cx, name: &[u8]) -> RResult<()> {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let f = s.out(cx);
        let fr = f.root();
        let call = s.out(cx);
        let callr = call.root();
        let o = s.out(cx);
        let sym = cx.install_rooted(s, b"sys.save.image")?;
        cx.find_var(sym, g, f)?;
        if fr.bind(cx).sexp() == cx.unbound().sexp() {
            return Err(cx.error(
                "robigo: saving the workspace without base's sys.save.image (R_SaveToFileV) is not implemented yet",
            ));
        }
        cx.build(call, |cx| {
            let name = cx.mk_string(name, robigo_rtcore::Encoding::Native)?;
            let nil = cx.nil();
            let args = cx.lcons(name, nil)?;
            cx.lcons(sym.bind(cx), args)
        })?;
        crate::eval(cx, callr, g, o)
    })
}

// R: startup.c:R_SaveGlobalEnv
fn save_global_env(cx: &mut Cx) -> RResult<()> {
    save_global_env_to_file(cx, b".RData")
}

// R: unix/sys-std.c:Rstd_CleanUp
fn exit(cx: &mut Cx, status: i32, suicide: bool) -> ! {
    // the caches of the installed packages' databases this session wrote
    // (`R CMD INSTALL`'s lazy-load step), after their `.rdx` files: only
    // when it ends well
    if status == 0 && !suicide {
        crate::tcache::write_installed(cx);
    }
    clean_up_tail(cx, suicide);
    // exit's flush of the C library's streams: the file connections left
    // open write what their buffers hold
    crate::connections::flush_at_exit(cx);
    if let Some(r) = crate::jit::stats_report(cx) {
        eprint!("{r}");
    }
    crate::native_jit::report_at_exit(cx);
    crate::witness::at_exit(cx);
    crate::frame_profile::flush(cx);
    crate::g6probe::flush(cx);
    // (the isolate is not dropped: robigo's ROBIGO_GC_STATS report, which
    // the heap prints when it is, printed here, last, as it would be)
    if let Some(r) = cx.gc_stats_report() {
        eprint!("{r}");
    }
    std::process::exit(status)
}

/// Optional per-isolate cleanup callback invoked before tempdir removal
/// (used by `robigo-rtapi` to close open graphics devices on session exit).
pub struct ExitCleanupHook(pub fn(&mut Cx));
robigo_rtcore::impl_rebuilt_ext!(ExitCleanupHook);

/// What `Rstd_CleanUp` does after its save action ([`clean_up`]): the exit
/// finalizers, then graphics device shutdown (the [`ExitCleanupHook`], skipped
/// for R_Suicide), then `R_CleanTempDir` (the session's temporary directory),
/// then the deferred warnings unless it is R_Suicide's (SA_SUICIDE), then the
/// console flushed. The caller ends the process with its status. It is
/// also all of `Rf_endEmbeddedR(fatal)` (`suicide` its `fatal`), which
/// leaves the process to the embedding application.
// R: unix/sys-std.c:Rstd_CleanUp, unix/Rembedded.c:Rf_endEmbeddedR
pub fn clean_up_tail(cx: &mut Cx, suicide: bool) {
    crate::prof::shutdown_at_exit(cx);
    crate::fin::run_exit_finalizers(cx);
    if !suicide && let Some(hook) = cx.ext::<ExitCleanupHook>().map(|h| h.0) {
        hook(cx);
    }
    // R_CleanTempDir: the session's temporary directory removed
    robigo_rtbuiltins::sysutils::clean_temp_dir(cx);
    if !suicide {
        print_warnings(cx);
    }
    cx.flush_console();
}

pub fn print_warnings(cx: &mut Cx) {
    crate::conditions::print_warnings(cx);
}

fn wd(s: &str) -> usize {
    s.chars().map(|c| robigo_text::ri18n_wcwidth(c as u32).max(0) as usize).sum()
}

fn truncate_mbcs(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut k = n;
    while !s.is_char_boundary(k) {
        k -= 1;
    }
    &s[..k]
}

// R: deparse.c:deparse1s
pub fn deparse_call_line(cx: &Cx, call: Ref<'_>) -> String {
    match crate::deparse::deparse1s(cx, call) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(m) => format!("<{m}>"),
    }
}

// R: main.c:DLLbuf, DLLbufp, R_ConsoleIob, prompt_type
struct ReplDllState {
    buf: Vec<u8>,
    bufp: usize,
    iob: Vec<u8>,
    prompt_type: i32,
}

impl Default for ReplDllState {
    fn default() -> Self {
        Self { buf: Vec::new(), bufp: 0, iob: Vec::new(), prompt_type: 1 }
    }
}

struct ReplDllCell(std::cell::RefCell<ReplDllState>);
robigo_rtcore::impl_rebuilt_ext!(ReplDllCell);

fn repl_dll_state(cx: &mut Cx) -> &ReplDllCell {
    if cx.ext::<ReplDllCell>().is_none() {
        cx.set_ext(ReplDllCell(std::cell::RefCell::new(ReplDllState::default())));
    }
    cx.ext::<ReplDllCell>().expect("just installed")
}

fn repl_dll_reset(cx: &mut Cx) {
    let mut st = repl_dll_state(cx).0.borrow_mut();
    st.buf.clear();
    st.bufp = 0;
    st.iob.clear();
    st.prompt_type = 1;
}

// R: main.c:R_ReplDLLinit
pub fn repl_dll_init(cx: &mut Cx) {
    repl_dll_reset(cx);
}

/// `R_ReplDLLdo1()`: run one iteration of the application's REPL.
///
/// Returns `1` after a complete statement (`PARSE_OK`, `PARSE_NULL`, or
/// recovered error), `2` when more input is needed (`PARSE_INCOMPLETE`, next
/// prompt is `continue`), or `-1` on EOF (`ptr_R_ReadConsole` returned 0 or
/// `PARSE_EOF`).
///
/// When called inside an active native landing (`R_ToplevelExec`,
/// `R_tryCatch`, `R_UnwindProtect`), an uncaught R error propagates to that
/// landing (resetting the DLL buffer first), matching GNU R 4.6.2. When
/// called directly from an embedding host with no outer landing (the
/// *Writing R Extensions* `R_ReplDLLinit(); while (R_ReplDLLdo1() > 0)` loop),
/// an uncaught R error lands on this call's `R_Toplevel` context, runs
/// `check_session_exit()`, resets the DLL buffer, and returns `1` so the
/// application continues cleanly instead of terminating the process.
// R: main.c:R_ReplDLLdo1
pub fn repl_dll_do1(cx: &mut Cx) -> RResult<i32> {
    if !cx.is_healthy() {
        return Ok(-1);
    }
    if cx.has_landing() {
        match cx.run_transactional(repl_dll_do1_inner) {
            Ok(res) => {
                if res.is_err() {
                    repl_dll_reset(cx);
                }
                return res;
            }
            Err(robigo_rtcore::TransactionalPanic::Recovered(msg)) => {
                repl_dll_reset(cx);
                return Err(cx.error_call(None, &format!("robigo internal panic (recovered): {msg}")));
            }
            Err(robigo_rtcore::TransactionalPanic::Poisoned { reason, message }) => {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "Fatal error: robigo isolate poisoned ({reason}): {message}");
                return Ok(-1);
            }
        }
    }
    let mut ret = 1;
    let mut poisoned = false;
    let mut recovered_panic: Option<String> = None;
    let landed = cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        cx.repl_toplevel(g, base, |cx| match cx.run_transactional(repl_dll_do1_inner) {
            Ok(Ok(r)) => {
                ret = r;
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(robigo_rtcore::TransactionalPanic::Recovered(msg)) => {
                recovered_panic = Some(msg);
                Ok(())
            }
            Err(robigo_rtcore::TransactionalPanic::Poisoned { reason, message }) => {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "Fatal error: robigo isolate poisoned ({reason}): {message}");
                poisoned = true;
                Ok(())
            }
        })
        .expect("robigo: an exit that passed the top level")
    });
    if poisoned {
        return Ok(-1);
    }
    if let Some(msg) = recovered_panic {
        repl_dll_reset(cx);
        error_at_top(cx, &format!("robigo internal panic (recovered): {msg}"));
        if !check_session_exit(cx) {
            let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
            cx.reprintf(&halted);
            match r_clean_up(cx, SaveAction::NoSave, 1, false)? {}
        }
        return Ok(1);
    }
    if landed {
        return Ok(ret);
    }
    // An R error or top-level jump landed on R_Toplevel: reset DLL state and
    // run check_session_exit() (R: main.c:R_ReplDLLinit).
    repl_dll_reset(cx);
    if !check_session_exit(cx) {
        let halted = cx.tr_r_bytes(b"Execution halted\n").into_owned();
        cx.reprintf(&halted);
        match r_clean_up(cx, SaveAction::NoSave, 1, false)? {}
    }
    Ok(1)
}

fn repl_dll_do1_inner(cx: &mut Cx) -> RResult<i32> {
    // (ensure ReplDllCell exists before borrowing)
    let (need_read, prompt_type) = {
        let st = repl_dll_state(cx).0.borrow();
        (st.bufp >= st.buf.len(), st.prompt_type)
    };
    if need_read {
        cx.r_busy(0)?;
        let prompt = if cx.no_echo() { Vec::new() } else { prompt_string(cx, 0, prompt_type)? };
        let line = match try_front_end_read_console(cx, &prompt, CONSOLE_BUFFER_SIZE, 1)? {
            Some(Some(line)) => line,
            Some(None) => return Ok(-1),
            None => match read_console_bytes(cx, &prompt, CONSOLE_BUFFER_SIZE)? {
                Some(line) => line,
                None => return Ok(-1),
            },
        };
        let mut st = repl_dll_state(cx).0.borrow_mut();
        st.buf = line;
        st.bufp = 0;
    }
    let iob = {
        let mut st = repl_dll_state(cx).0.borrow_mut();
        let mut i = st.bufp;
        while i < st.buf.len() {
            let c = st.buf[i];
            i += 1;
            st.iob.push(c);
            if c == b';' || c == b'\n' {
                break;
            }
        }
        st.bufp = i;
        st.iob.clone()
    };
    cx.set_pp_top(0);
    let arena = robigo_syntax::Arena::new();
    let text = robigo_syntax::lexable(&iob);
    let source = robigo_syntax::Source::new(&text, &iob).known_to_be_utf8(cx.locale().utf8);
    let stack_ok = || cx.c_stack_headroom(crate::lower::PARSE_STACK_HEADROOM);
    let status = robigo_syntax::parse_console_checked(&arena, source, &stack_ok);
    match status {
        robigo_syntax::ConsoleStatus::Null => {
            drop(text);
            let mut st = repl_dll_state(cx).0.borrow_mut();
            st.iob.clear();
            st.prompt_type = 1;
            drop(st);
            if crate::reader::non_ascii_refused(cx, &iob) {
                return Err(cx.error_call(None, crate::reader::NON_ASCII_REFUSED));
            }
            Ok(1)
        }
        robigo_syntax::ConsoleStatus::Eof => {
            drop(text);
            Ok(-1)
        }
        robigo_syntax::ConsoleStatus::Incomplete(warnings) => {
            drop(text);
            if !warnings.is_empty() {
                warnings.iter().try_for_each(|w| cx.warning(w))?;
                print_warnings(cx);
            }
            repl_dll_state(cx).0.borrow_mut().prompt_type = 2;
            Ok(2)
        }
        robigo_syntax::ConsoleStatus::Error(e, warnings) => {
            let msg = parse_error_message(source, &e);
            {
                let mut st = repl_dll_state(cx).0.borrow_mut();
                st.iob.clear();
                st.prompt_type = 1;
            }
            warnings.iter().try_for_each(|w| cx.warning(w))?;
            if e.style == robigo_syntax::ErrorStyle::Condition {
                Err(crate::parse_cond::signal(cx, source, &e, crate::parse_cond::NO_SRCFILE))
            } else {
                Err(cx.error_call(None, &msg))
            }
        }
        robigo_syntax::ConsoleStatus::Ok(exprs, warnings) => {
            if crate::reader::non_ascii_refused(cx, &iob) {
                drop(text);
                {
                    let mut st = repl_dll_state(cx).0.borrow_mut();
                    st.iob.clear();
                    st.prompt_type = 1;
                }
                warnings.iter().try_for_each(|w| cx.warning(w))?;
                return Err(cx.error_call(None, crate::reader::NON_ASCII_REFUSED));
            }
            warnings.iter().try_for_each(|w| cx.warning(w))?;
            let expr = &exprs[0];
            cx.scope(|cx, s| {
                let e = s.out(cx);
                let er = e.root();
                let rho = s.root(cx, cx.global_env());
                let o = s.out(cx);
                let or = o.root();
                crate::reader::lower_console(cx, &iob, expr, e)?;
                cx.set_visible(false);
                cx.reset_time_limits();
                cx.r_busy(1)?;
                // R: main.c:398-411 — PROTECT(R_CurrentExpr); eval; .Last.value; PrintValueEnv; PrintWarnings; callToplevelHandlers; UNPROTECT(1)
                cx.with_pp_excess(1, |cx| crate::eval(cx, er, rho, o))?;
                cx.set_last_value(or)?;
                let was_displayed = cx.visible();
                if was_displayed {
                    cx.with_pp_excess(1, |cx| crate::print::print_value_env(cx, or, rho))?;
                }
                print_warnings(cx);
                crate::task_callbacks::call_toplevel_handlers(cx, er, or, true, was_displayed);
                Ok(())
            })?;
            drop(text);
            {
                let mut st = repl_dll_state(cx).0.borrow_mut();
                st.iob.clear();
                st.prompt_type = 1;
            }
            // R: main.c:413 — R_ReplDLLdo1 calls R_Busy(0) after PARSE_OK
            cx.r_busy(0)?;
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    mod unix {
        use super::super::*;

        struct PtyPair {
            master: i32,
            slave: i32,
        }

        impl PtyPair {
            fn open() -> Self {
                let (mut master, mut slave) = (-1, -1);
                // SAFETY: valid out-pointers; null name/termios/winsize are allowed by POSIX openpty.
                let rc = unsafe {
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
                Self { master, slave }
            }

            fn termios(&self, fd: i32) -> libc::termios {
                // SAFETY: plain C struct initialized by tcgetattr.
                let mut t: libc::termios = unsafe { std::mem::zeroed() };
                // SAFETY: valid mutable pointer.
                assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
                t
            }

            fn set_termios(&self, fd: i32, t: &libc::termios) {
                // SAFETY: `t` came from tcgetattr on `fd`.
                assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, t) }, 0);
            }

            fn write_master(&self, bytes: &[u8]) {
                // SAFETY: valid buffer of length `bytes.len()`.
                let n = unsafe { libc::write(self.master, bytes.as_ptr().cast(), bytes.len()) };
                assert_eq!(n as usize, bytes.len());
            }

            fn close_master(&mut self) {
                if self.master >= 0 {
                    // SAFETY: `self.master` is owned by this struct and closed once.
                    unsafe { libc::close(self.master) };
                    self.master = -1;
                }
            }
        }

        impl Drop for PtyPair {
            fn drop(&mut self) {
                self.close_master();
                // SAFETY: `self.slave` was opened by openpty and is owned by this struct.
                unsafe { libc::close(self.slave) };
            }
        }

        #[test]
        fn no_echo_tty_preserves_write_ahead_bytes() {
            let pty = PtyPair::open();
            let mut t = pty.termios(pty.slave);
            // Turn off canonical buffering and echo translation to test exact byte-by-byte stop at '\n'.
            t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ECHONL);
            t.c_iflag &= !libc::ICRNL;
            pty.set_termios(pty.slave, &t);

            pty.write_master(b"cat('ok')\r\nXYZ");
            match read_line_no_echo_tty(pty.slave, CONSOLE_BUFFER_SIZE, true, || false) {
                NoEchoRead::Line { bytes, hit_eof } => {
                    // Raw bytes are preserved so non-interactive callers strip at most one CR before LF.
                    assert_eq!(bytes, b"cat('ok')\r\n");
                    assert!(!hit_eof);
                }
                NoEchoRead::Eof => panic!("unexpected EOF"),
                NoEchoRead::Interrupt => panic!("unexpected interrupt"),
            }

            let mut rest = [0u8; 8];
            let n = robigo_rtcore::clib::read_fd(pty.slave, &mut rest).unwrap();
            assert_eq!(&rest[..n], b"XYZ");

            // Double CR before LF: callers strip at most one CR (R: sys-std.c:1004-1008).
            pty.write_master(b"a\r\r\n");
            match read_line_no_echo_tty(pty.slave, CONSOLE_BUFFER_SIZE, true, || false) {
                NoEchoRead::Line { mut bytes, hit_eof } => {
                    assert_eq!(bytes, b"a\r\r\n");
                    assert!(!hit_eof);
                    if bytes.ends_with(b"\r\n") {
                        bytes.truncate(bytes.len() - 2);
                        bytes.push(b'\n');
                    }
                    assert_eq!(bytes, b"a\r\n");
                }
                NoEchoRead::Eof => panic!("unexpected EOF"),
                NoEchoRead::Interrupt => panic!("unexpected interrupt"),
            }
        }

        #[test]
        fn no_echo_guard_disables_and_restores_echo_flags() {
            let pty = PtyPair::open();
            let mut t = pty.termios(pty.slave);
            t.c_lflag |= libc::ECHO | libc::ECHONL;
            pty.set_termios(pty.slave, &t);

            let before = pty.termios(pty.slave);
            assert_ne!(before.c_lflag & (libc::ECHO | libc::ECHONL), 0);
            {
                let guard = NoEchoGuard::enter(pty.slave).expect("guard entered");
                let during = pty.termios(pty.slave);
                assert_eq!(during.c_lflag & (libc::ECHO | libc::ECHONL), 0);
                drop(guard);
            }
            let after = pty.termios(pty.slave);
            assert_eq!(after.c_lflag & (libc::ECHO | libc::ECHONL), before.c_lflag & (libc::ECHO | libc::ECHONL));
        }

        #[test]
        fn no_echo_tty_handles_nonblocking_fd_and_eio_eof() {
            let pty = PtyPair::open();
            let mut t = pty.termios(pty.slave);
            t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ECHONL);
            pty.set_termios(pty.slave, &t);
            // SAFETY: standard F_GETFL/F_SETFL fcntl on our open slave fd.
            unsafe {
                let flags = libc::fcntl(pty.slave, libc::F_GETFL);
                assert!(flags >= 0);
                assert_eq!(libc::fcntl(pty.slave, libc::F_SETFL, flags | libc::O_NONBLOCK), 0);
            }

            let slave = pty.slave;
            let master = pty.master;
            let writer = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let msg = b"1+1\nQ";
                // SAFETY: valid buffer; `master` stays open until after join.
                assert_eq!(unsafe { libc::write(master, msg.as_ptr().cast(), msg.len()) } as usize, msg.len());
            });

            match read_line_no_echo_tty(slave, CONSOLE_BUFFER_SIZE, false, || false) {
                NoEchoRead::Line { bytes, hit_eof } => {
                    assert_eq!(bytes, b"1+1\n");
                    assert!(!hit_eof);
                }
                NoEchoRead::Eof => panic!("unexpected EOF"),
                NoEchoRead::Interrupt => panic!("unexpected interrupt"),
            }
            writer.join().unwrap();

            let mut b = [0u8; 4];
            assert_eq!(robigo_rtcore::clib::read_fd(slave, &mut b).unwrap(), 1);
            assert_eq!(b[0], b'Q');
            assert!(matches!(read_line_no_echo_tty(slave, CONSOLE_BUFFER_SIZE, true, || true), NoEchoRead::Interrupt));

            // Closing the master yields EIO on Linux pty slaves, reported as EOF.
            let mut pty2 = PtyPair::open();
            pty2.close_master();
            let res = read_line_no_echo_tty(pty2.slave, CONSOLE_BUFFER_SIZE, true, || false);
            assert!(matches!(res, NoEchoRead::Eof));
        }
    }
}
