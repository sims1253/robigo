//! Lexer and parser for R.
//!
//! The parser follows GNU R's `gram.y`: precedence, associativity, newline
//! handling and parse-time rewrites such as `->` and `|>` are reproduced so
//! that the resulting trees match what `parse()` returns in GNU R.

#![cfg_attr(test, allow(clippy::disallowed_methods))] // inputs: unit tests read the machine directly, no start
#![forbid(unsafe_code)]

// The checkout this crate is built from (.cargo/config.toml): cargo then
// rebuilds the crate when another worktree built it last in a shared
// target directory.
const _: Option<&str> = option_env!("ROBIGO_WORKTREE");

pub mod arena;
pub mod ast;
pub mod cfmt;
pub mod dump;
pub mod lexer;
pub mod parse_data;
pub mod parser;
pub mod stream;

pub use lexer::{LineDirective, is_valid_name};

pub use arena::Arena;
pub use ast::{Arg, ConditionValue, Const, ErrorExpr, ErrorStyle, Expr, Formal, ParseError, Span, StrMark};
pub use parser::{
    ConnStatus, ConsoleStatus, parse_conn_statement, parse_console, parse_console_checked, parse_program,
    parse_program_checked, parse_program_with_warnings,
};
pub use stream::{StreamEvent, stream_program_n};

/// The reader of the environment variables the parser consults (GNU R's
/// `getenv`, for `_R_USE_PIPEBIND_`), when the runtime installed one
/// ([`set_env_reader`]).
static ENV_READER: std::sync::OnceLock<fn(&str) -> Option<String>> = std::sync::OnceLock::new();

/// Install the reader of the environment variables the parser consults:
/// robigo's runtime installs one that reads through robigo-inputs, which
/// records what a start read (this crate is published, and depends on no
/// part of the runtime). Call it before the first parse; the first reader
/// installed stays (false: one was already installed). Without one the
/// parser reads the process's environment itself.
pub fn set_env_reader(read: fn(&str) -> Option<String>) -> bool {
    ENV_READER.set(read).is_ok()
}

/// The environment variable `name` (unset, or not UTF-8: `None`), through
/// the installed reader.
pub(crate) fn env_var(name: &str) -> Option<String> {
    match ENV_READER.get() {
        Some(read) => read(name),
        // (no reader installed: the crate used without robigo's runtime)
        #[allow(clippy::disallowed_methods)] // inputs: no runtime, so no start records
        None => std::env::var(name).ok(),
    }
}

#[cfg(test)]
mod env_reader_tests {
    /// The runtime's reader, as a test can see it: it answers one name of
    /// its own and the process's environment for the rest.
    fn reader(name: &str) -> Option<String> {
        if name == "ROBIGO_SYNTAX_TEST_READER" { Some("from the reader".to_string()) } else { std::env::var(name).ok() }
    }

    fn other(_: &str) -> Option<String> {
        Some("from a second reader".to_string())
    }

    /// The first reader installed answers the parser's reads of the
    /// environment (`_R_USE_PIPEBIND_` is read through `env_var`), and a
    /// second install changes nothing. (No other test of the crate installs
    /// one.)
    #[test]
    fn the_first_installed_reader_answers_the_parsers_reads() {
        assert!(super::set_env_reader(reader));
        assert!(!super::set_env_reader(other));
        assert_eq!(super::env_var("ROBIGO_SYNTAX_TEST_READER").as_deref(), Some("from the reader"));
        assert_eq!(super::env_var("ROBIGO_SYNTAX_TEST_UNSET_VARIABLE"), None);
    }
}

/// The byte that stands in, in [`Source::text`], for each byte of the raw
/// source that is not part of valid UTF-8 (ASCII SUB, "substitute").
pub const INVALID_BYTE: u8 = 0x1a;

/// Source text as GNU R's lexer reads it: bytes, which need not be valid
/// UTF-8 (a script with a stray latin1 byte, `parse(text = "\xff")`).
///
/// The lexer and everything downstream of it slice the source as `str`,
/// so `text` is the raw bytes with every byte of an invalid sequence
/// replaced by [`INVALID_BYTE`] ([`lexable`]): same length, same offsets.
/// The lexer looks at `raw` only where it meets a replaced byte, to apply
/// gram.y's `mbcs_get_next` (the "invalid multibyte character in parser"
/// error, or end of input when the character's bytes run out).
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub text: &'a str,
    raw: &'a [u8],
    known_to_be_utf8: bool,
    pub(crate) utf8_locale: bool,
}

impl<'a> Source<'a> {
    /// `text` must be [`lexable`]`(raw)`.
    pub fn new(text: &'a str, raw: &'a [u8]) -> Self {
        assert_eq!(text.len(), raw.len(), "Source::new: text is not lexable(raw)");
        debug_assert_eq!(&*lexable(raw), text, "Source::new: text is not lexable(raw)");
        Source { text, raw, known_to_be_utf8: true, utf8_locale: true }
    }

    /// GNU R's `utf8locale` for this parse (true by default). When false
    /// (e.g. `LC_ALL=C`), non-ASCII bytes inside string literals are copied
    /// verbatim instead of decoded as UTF-8.
    pub fn utf8_locale(self, utf8: bool) -> Self {
        Source { utf8_locale: utf8, ..self }
    }

    /// GNU R's `known_to_be_utf8` for this parse, true by default (a UTF-8
    /// session). `parse()`, `str2lang()` and `str2expression()` clear it
    /// for text with a non-ASCII string of unknown encoding, and for a
    /// file read without `encoding = "UTF-8"` (R: source.c:do_parse,
    /// coerce.c:do_str2lang). Error positions then count UTF-8
    /// continuation bytes as columns too.
    pub fn known_to_be_utf8(self, known: bool) -> Self {
        Source { known_to_be_utf8: known, ..self }
    }

    /// Whether this parse is known to be UTF-8 ([`Source::known_to_be_utf8`]).
    pub fn is_known_utf8(&self) -> bool {
        self.known_to_be_utf8
    }

    /// The source byte at `i`, when `text` has [`INVALID_BYTE`] there in
    /// its place (a genuine SUB byte is itself).
    #[inline]
    pub(crate) fn invalid_byte(&self, i: usize) -> Option<u8> {
        let b = *self.raw.get(i)?;
        (b != self.text.as_bytes()[i]).then_some(b)
    }

    /// The source bytes.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    /// Whether any byte was replaced (the lexer's slow paths are off
    /// otherwise).
    pub(crate) fn has_invalid(&self) -> bool {
        !std::ptr::eq(self.text.as_bytes(), self.raw) && self.text.as_bytes() != self.raw
    }
}

impl<'a> From<&'a str> for Source<'a> {
    fn from(text: &'a str) -> Self {
        Source { text, raw: text.as_bytes(), known_to_be_utf8: true, utf8_locale: true }
    }
}

impl<'a> From<&'a String> for Source<'a> {
    fn from(text: &'a String) -> Self {
        Source::from(text.as_str())
    }
}

/// The text the lexer reads for `raw` (see [`Source`]): `raw` itself when
/// it is valid UTF-8, otherwise a copy with each byte of every invalid
/// sequence replaced by [`INVALID_BYTE`].
pub fn lexable(raw: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(raw) {
        Ok(s) => std::borrow::Cow::Borrowed(s),
        Err(_) => {
            let mut out = Vec::with_capacity(raw.len());
            for chunk in raw.utf8_chunks() {
                out.extend_from_slice(chunk.valid().as_bytes());
                out.extend(std::iter::repeat_n(INVALID_BYTE, chunk.invalid().len()));
            }
            std::borrow::Cow::Owned(String::from_utf8(out).expect("lexable: replaced bytes are ASCII"))
        }
    }
}

impl Source<'_> {
    /// gram.y's `(xxlineno, xxcolno)` after `xxgetc` has read
    /// `raw[..end]` from the start of the parse: a newline starts a new
    /// line at column 0, a tab advances to the next multiple of 8, and
    /// UTF-8 continuation bytes do not advance the column when the input
    /// is known to be UTF-8 (R: gram.y:xxgetc).
    pub(crate) fn r_line_col(&self, end: usize) -> (usize, usize) {
        let (mut line, mut col) = (1usize, 0usize);
        for &b in &self.raw[..end.min(self.raw.len())] {
            if b == b'\n' {
                line += 1;
                col = 0;
                continue;
            }
            if !self.known_to_be_utf8 || !(0x80..0xc0).contains(&b) {
                col += 1;
            }
            if b == b'\t' {
                col = (col + 7) & !7;
            }
        }
        (line, col)
    }
}

/// `utf8clen` (R: util.c): the length of the UTF-8 sequence a byte leads,
/// 1 for ASCII and for a stray continuation byte, up to 6 for the old
/// 5- and 6-byte forms.
pub(crate) fn utf8clen(b: u8) -> usize {
    match b {
        0x00..=0xbf => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        0xf8..=0xfb => 5,
        _ => 6,
    }
}

/// `finish_mbcs_in_parse_context` (R: gram.y), which `yyerror` runs
/// unless the lexer has hit the end of input: when the parse context, the
/// `end` bytes read so far, stops inside a character, the character's
/// remaining bytes are added to it from the input. Returns the context's
/// new end, or `None` when the input runs out first, which raises "invalid
/// multibyte character in parser" (`add_mbcs_byte_to_parse_context`).
/// Only a context still entirely in R's ring buffer is completed.
pub(crate) fn finish_mbcs(raw: &[u8], end: usize) -> Option<usize> {
    if end >= PARSE_CONTEXT_SIZE {
        return Some(end);
    }
    let mut i = 0;
    while i < end {
        let c = raw[i];
        if c >= 0x80 {
            i += utf8clen(c) - 1;
            if i >= end {
                return (i < raw.len()).then_some(i + 1);
            }
        }
        i += 1;
    }
    Some(end)
}

/// Convert a byte offset into a 1-based (line, column) pair, counting the
/// way GNU R's lexer does (gram.c:xxgetc): columns count characters, not
/// bytes, and a tab advances to the next multiple of 8. The result is the
/// column of the character at `offset` (so it is one past the last counted
/// character).
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    // An error can point at the byte after a lead byte, as gram.c counts
    // bytes: the character it falls in is the one being reported.
    let before = &src[..floor_char_boundary(src, offset)];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let mut col = 0usize;
    for c in before[line_start..].chars() {
        col = if c == '\t' { (col + 1 + 7) & !7 } else { col + 1 };
    }
    (line, col + 1)
}

/// The position of a parse error as GNU R reports it: the column of the
/// offending token's first character (`lloc.first_column`, which is
/// `xxcolno` after that character was read, so a column per byte unless
/// the input is known to be UTF-8), or, at end of input, the position
/// after the virtual trailing newline that the lexer appends.
/// The line is gram.y's `int` (a `#line` can make it zero or negative).
pub fn error_line_col<'a>(src: impl Into<Source<'a>>, e: &ParseError) -> (i32, usize) {
    let src = src.into();
    let (line, col) = physical_line_col(src, e);
    (LineMap::new(src, e.end).line(line, error_at(src, e)), col)
}

/// [`error_line_col`] before `#line` directives renumber the lines.
fn physical_line_col(src: Source<'_>, e: &ParseError) -> (usize, usize) {
    if let Some(fixed) = e.fixed_line_col {
        return fixed;
    }
    if e.at_eof {
        let text = src.text;
        let mut line = text.matches('\n').count() + 1;
        if !text.is_empty() && !text.ends_with('\n') {
            line += 1;
        }
        return (line, 0);
    }
    let (line, col) = src.r_line_col(e.offset);
    (line, col + 1)
}

/// A file's bytes as `R_fgetc` reads them for R_ReplFile, R_ParseFile and
/// `edit()`: the CR of a CR LF dropped; a lone CR stays (the lexer rejects
/// it). Bytes without a CR LF are borrowed.
// R: main/gram-ex.c:R_fgetc
pub fn r_fgetc_lines(raw: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !raw.windows(2).any(|w| w == b"\r\n") {
        return std::borrow::Cow::Borrowed(raw);
    }
    let mut t = Vec::with_capacity(raw.len());
    for (i, &b) in raw.iter().enumerate() {
        if !(b == b'\r' && raw.get(i + 1) == Some(&b'\n')) {
            t.push(b);
        }
    }
    std::borrow::Cow::Owned(t)
}

/// A file's bytes as a connection gives them to `parse(file)`
/// (`Rconn_fgetc`): CR and CR LF are each one LF, and a CR right after a CR
/// is held as an LF (so CR CR LF is three). Bytes without a CR are
/// borrowed.
// R: main/connections.c:Rconn_fgetc
pub fn text_connection_lines(raw: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !raw.contains(&b'\r') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let mut t = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\r' {
            t.push(b'\n');
            match raw.get(i + 1) {
                Some(b'\n') => i += 1,
                // `con->save = (c != '\r') ? c : '\n'`: the held CR, an LF
                Some(b'\r') => {
                    t.push(b'\n');
                    i += 1;
                }
                _ => {}
            }
        } else {
            t.push(raw[i]);
        }
        i += 1;
    }
    std::borrow::Cow::Owned(t)
}

/// `PARSE_CONTEXT_SIZE` (R: gram.c): the parse error context keeps the
/// last this many bytes read.
pub const PARSE_CONTEXT_SIZE: usize = 256;

/// The source name a parse condition reports when there is no file (R:
/// gram.y's `R_ParseErrorSrcfile` default, `"<input>"`).
pub const CONSOLE_SRCNAME: &str = "<input>";

/// `tabExpand`'s per-line cap (R: main/source.c).
const TAB_EXPAND_MAX: usize = 192;

fn floor_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The last [`PARSE_CONTEXT_SIZE`] bytes before `end`, tab-expanded like
/// `tabExpand` and split into lines like `getParseContext` (R:
/// main/source.c), which also drops an empty line after a newline. R's
/// ring buffer works in bytes and prints them as they are; a byte that is
/// not valid UTF-8 shows as U+FFFD here.
pub fn parse_context(src: &[u8], end: usize) -> Vec<String> {
    let end = end.min(src.len());
    let mut start = end.saturating_sub(PARSE_CONTEXT_SIZE);
    // Start at a character, as a `str` slice would.
    while start > 0 && (0x80..0xc0).contains(&src[start]) {
        start -= 1;
    }
    // getParseContext reads the ring back to a NUL: one read ends it
    if let Some(k) = src[start..end].iter().rposition(|&b| b == 0) {
        start += k + 1;
    }
    // R: source.c:getParseContext / tabExpand. Expand each line in its
    // own 200-byte buffer, stopping input once 192 bytes are written.
    let mut lines: Vec<String> = src[start..end]
        .split(|b| *b == b'\n')
        .map(|line| {
            let mut expanded = Vec::new();
            for &b in line {
                if expanded.len() >= TAB_EXPAND_MAX {
                    break;
                }
                if b == b'\t' {
                    loop {
                        expanded.push(b' ');
                        if expanded.len().is_multiple_of(8) {
                            break;
                        }
                    }
                } else {
                    expanded.push(b);
                }
            }
            String::from_utf8_lossy(&expanded).into_owned()
        })
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// `R_ParseContextLine` (R: gram.y:xxgetc, source.c:getParseContext): the
/// line of the last character read. A newline belongs to the line it ends,
/// which is exactly the decrement `getParseContext` applies when it drops
/// the empty line after a trailing newline.
pub fn parse_context_line(src: &str, end: usize) -> usize {
    if end == 0 {
        return 0;
    }
    line_col(src, floor_char_boundary(src, end.min(src.len()) - 1)).0
}

/// Where `e` stands, for the `#line` directive in effect there: the end of
/// input after it, else its token.
fn error_at(src: Source<'_>, e: &ParseError) -> usize {
    if e.at_eof { src.raw.len() } else { e.offset }
}

/// The `#line` directives the lexer has read by byte `upto`, and what they
/// make of a parse error: its line numbers (`xxlineno`, which
/// processLineDirective sets), its file (`setParseFilename`) and where its
/// context starts (the directive blanks the context buffer: "Context
/// report shouldn't show the directive"). Built for an error only (the
/// source lexed again), and only for a source that holds "#line".
// R: gram.y:SkipComment, processLineDirective, setParseFilename
struct LineMap {
    /// Each directive, with the physical line its `at` starts.
    dirs: Vec<(LineDirective, usize)>,
}

impl LineMap {
    fn new(src: Source<'_>, upto: usize) -> LineMap {
        let raw = src.raw;
        let upto = upto.min(raw.len());
        if !raw[..upto].windows(5).any(|w| w == b"#line") {
            return LineMap { dirs: Vec::new() };
        }
        let Ok(lexed) = lexer::Lexer::new(src).lex() else { return LineMap { dirs: Vec::new() } };
        // each directive with the physical line its `at` starts, the
        // newlines counted once, from the previous directive's `at` on
        let (mut seen, mut lines) = (0, 1);
        let dirs = lexed
            .line_directives
            .into_iter()
            .take_while(|d| d.at <= upto)
            .map(|d| {
                lines += raw[seen..d.at].iter().filter(|&&b| b == b'\n').count();
                seen = d.at;
                (d, lines)
            })
            .collect();
        LineMap { dirs }
    }

    /// The directive in effect at byte `pos`.
    fn at(&self, pos: usize) -> Option<&(LineDirective, usize)> {
        self.dirs.iter().rev().find(|(d, _)| d.at <= pos)
    }

    /// Physical line `phys`, of a byte at `pos`, as the directives number it
    /// (`xxlineno`, an `int` that each newline increments).
    fn line(&self, phys: usize, pos: usize) -> i32 {
        match self.at(pos) {
            Some((d, start)) => d.line.wrapping_add(phys.saturating_sub(*start) as i32),
            None => phys as i32,
        }
    }

    /// The file the last directive with one names, by byte `pos`.
    fn file(&self, pos: usize) -> Option<&[u8]> {
        self.dirs.iter().rev().filter(|(d, _)| d.at <= pos).find_map(|(d, _)| d.file.as_deref())
    }

    /// Where the context buffer starts for an error at `pos`.
    fn context_start(&self, pos: usize) -> usize {
        self.at(pos).map_or(0, |(d, _)| d.at)
    }
}

/// `raiseParseError`'s message (R: gram.y): the message text with the
/// `(<file>:<line>:<col>)` suffix that the format strings append.
pub fn condition_message<'a>(src: impl Into<Source<'a>>, srcname: &str, e: &ParseError) -> Vec<u8> {
    let (line, col) = error_line_col(src, e);
    let mut msg = e.message_bytes().to_vec();
    msg.extend_from_slice(format!(" ({}:{}:{})", srcname, line, col).as_bytes());
    msg
}

/// `parseError(call, linenum)` with a non-zero line number (R:
/// main/source.c): `parse()` and `str2lang()` report a grammar error from
/// inside the builtin, before `R_ParseError` is reset, so the message
/// starts with `<file>:<line>:<col>:` and is followed by the context lines
/// and a caret.
pub fn format_parse_error<'a>(src: impl Into<Source<'a>>, srcname: &str, e: &ParseError) -> String {
    format_parse_error_since(src, srcname, e, 0)
}

/// [`format_parse_error`] with the context lines only from the bytes read
/// since `start`: `R_Parse1File` (R_ReplFile's, a profile's) resets the
/// context at each statement (`ParseContextInit`), so its error shows the
/// failing statement's text alone. The line numbers are the file's.
// R: gram.y:R_Parse1File, source.c:parseError
pub fn format_parse_error_since<'a>(src: impl Into<Source<'a>>, srcname: &str, e: &ParseError, start: usize) -> String {
    let src = src.into();
    let map = LineMap::new(src, e.end);
    let (line, col) = physical_line_col(src, e);
    let line = map.line(line, error_at(src, e));
    // R_ParseErrorFile: the parse's file, as a directive renamed it
    let file = map.file(e.end).map(String::from_utf8_lossy);
    let srcname = file.as_deref().unwrap_or(srcname);
    let start = start.max(map.context_start(e.end)).min(e.end).min(src.raw.len());
    let context = parse_context(&src.raw[start..], e.end - start);
    if line == 0 {
        // parseError's `linenum` 0 (a `#line 0`): no position
        return match context.len() {
            0 => e.message.clone(),
            1 => format!("{} in \"{}\"", e.message, context[0]),
            len => format!("{} in:\n\"{}\n{}\"", e.message, context[len - 2], context[len - 1]),
        };
    }
    let prefix = if srcname.is_empty() { String::new() } else { format!("{srcname}:") };
    let mut msg = format!("{}{}:{}: {}", prefix, line, col, e.message);
    let ctx_line = map.line(parse_context_line(src.text, e.end), e.end.saturating_sub(1));
    match context.len() {
        0 => {}
        1 => {
            // `width = snprintf(buffer, 10, "%d: ", R_ParseContextLine)`
            let width = ctx_line.to_string().len() + 2;
            msg.push_str(&format!("\n{}: {}\n{}^", ctx_line, context[0], " ".repeat(width + col)));
        }
        len => {
            // `width = snprintf(buffer, 10, "%d:", R_ParseContextLine)`
            let width = ctx_line.to_string().len() + 1;
            msg.push_str(&format!(
                "\n{}: {}\n{}: {}\n{}^",
                ctx_line.wrapping_sub(1),
                context[len - 2],
                ctx_line,
                context[len - 1],
                " ".repeat(width + col)
            ));
        }
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(raw: &[u8], f: impl FnOnce(Source<'_>)) {
        let text = lexable(raw);
        f(Source::new(&text, raw));
    }

    /// The two ways a file's line ends reach the lexer: R_fgetc's (R_ReplFile)
    /// drops a CR before an LF only; a connection's (Rconn_fgetc) makes CR
    /// and CR LF one LF each and holds a CR after a CR as an LF.
    #[test]
    fn line_ends_as_r_fgetc_and_rconn_fgetc_give_them() {
        assert_eq!(&*r_fgetc_lines(b"a\r\nb\rc\r\r\n"), b"a\nb\rc\r\n");
        assert!(matches!(r_fgetc_lines(b"a\rb\n"), std::borrow::Cow::Borrowed(_)));
        assert_eq!(&*text_connection_lines(b"a\r\nb\rc"), b"a\nb\nc");
        assert_eq!(&*text_connection_lines(b"x\r\r\n)\n"), b"x\n\n\n)\n");
        assert_eq!(&*text_connection_lines(b"x\r\r\r\n"), b"x\n\n\n");
        assert_eq!(&*text_connection_lines(b"x\r"), b"x\n");
    }

    /// A `#line` directive renumbers an error's lines, names its file and
    /// starts its context (recorded: GNU R 4.6.2's
    /// `parse(text = "x <- 1\n#line 7 \"other.R\"\ny <- 2\nz <- 1e")`, and
    /// two directives, the second without a file).
    #[test]
    fn a_line_directive_renumbers_an_error() {
        let parse_err = |src: &str| crate::parser::Parser::new(&Arena::new(), src).unwrap().program().unwrap_err();
        let src = "x <- 1\n#line 7 \"other.R\"\ny <- 2\nz <- 1e\n";
        let e = parse_err(src);
        assert_eq!(error_line_col(src, &e), (8, 6));
        assert_eq!(
            format_parse_error(src, "<text>", &e),
            "other.R:8:6: unexpected input\n7: y <- 2\n8: z <- 1e\n        ^"
        );
        let src = "#line 7 \"a.R\"\nx <- 1\n#line 20\ny <- 1e\n";
        let e = parse_err(src);
        assert_eq!(format_parse_error(src, "<text>", &e), "a.R:20:6: unexpected input\n20: y <- 1e\n          ^");
    }

    #[test]
    fn lexable_replaces_each_invalid_byte() {
        assert!(matches!(lexable("x <- é".as_bytes()), std::borrow::Cow::Borrowed(_)));
        assert_eq!(lexable(b"a\xffb\xe2\x82"), "a\x1ab\x1a\x1a");
        source(b"a\xff\x1a", |s| {
            assert_eq!(s.invalid_byte(1), Some(0xff));
            // A genuine SUB in the source is not an invalid byte.
            assert_eq!(s.invalid_byte(2), None);
            assert!(s.has_invalid());
        });
        source(b"a\x1a", |s| assert!(!s.has_invalid()));
    }

    /// gram.y:xxgetc: continuation bytes are columns only when the input
    /// is not known to be UTF-8; tabs go to the next multiple of 8.
    #[test]
    fn r_line_col_counts_like_xxgetc() {
        let raw = "é\tx\nab".as_bytes();
        source(raw, |s| {
            assert_eq!(s.r_line_col(2), (1, 1));
            assert_eq!(s.r_line_col(3), (1, 8));
            assert_eq!(s.r_line_col(5), (2, 0));
            assert_eq!(s.r_line_col(7), (2, 2));
            let s = s.known_to_be_utf8(false);
            assert_eq!(s.r_line_col(2), (1, 2));
            assert_eq!(s.r_line_col(3), (1, 8));
        });
    }

    #[test]
    fn finish_mbcs_completes_the_last_character() {
        // Ends after a whole character, or in ASCII: unchanged.
        assert_eq!(finish_mbcs("x€".as_bytes(), 4), Some(4));
        assert_eq!(finish_mbcs(b"x+", 1), Some(1));
        // Ends after the lead byte of `€`: its two other bytes join.
        assert_eq!(finish_mbcs("x€ +".as_bytes(), 2), Some(4));
        // The input runs out inside the character: invalidMBCS.
        assert_eq!(finish_mbcs(b"1e\xff", 3), None);
        assert_eq!(finish_mbcs(b"1e\xff\n", 3), None);
        assert_eq!(finish_mbcs(b"1e\xc3\n", 3), Some(4));
        // Past R's ring buffer: left alone.
        let long = [b"x".repeat(PARSE_CONTEXT_SIZE), b"\xe2".to_vec()].concat();
        assert_eq!(finish_mbcs(&long, long.len()), Some(long.len()));
    }

    /// Positions and messages checked against GNU R 4.5.0's
    /// `parse(text = s, encoding = "UTF-8")` (each element ends in "\n").
    #[test]
    fn invalid_bytes_parse_like_gram_y() {
        let parse = |raw: &[u8]| {
            let text = lexable(raw);
            parse_program(&Arena::new(), Source::new(&text, raw)).map(|e| e.len())
        };
        let mbcs = |raw: &[u8], at: (usize, usize)| {
            let e = parse(raw).unwrap_err();
            assert_eq!((e.subclass, e.message.as_str()), ("invalidMBCS", "invalid multibyte character in parser"));
            assert_eq!(e.fixed_line_col, Some(at), "{raw:?}");
        };
        mbcs(b"x <- 1\ny\xff + 1\n", (3, 0));
        mbcs(b"1e\xff\n", (1, 3));
        mbcs(b"x + \xe2\x82\n", (2, 0));
        // The character's bytes run out: end of input, after an
        // expression an error, at the start a clean end.
        assert_eq!(parse(b"zz \xff\n").unwrap_err().message, "unexpected end of input");
        assert_eq!(parse(b"\xc3\xa9\xff\n").unwrap_err().message, "unexpected end of input");
        assert_eq!(parse(b"\t\xff\n").ok(), Some(0));
    }

    /// GNU R's `mbcs_get_next` calls glibc's UTF-8 `mbrtowc` (RFC 2279),
    /// which accepts 4..=6-byte UTF-8 sequences above U+10FFFF (up to
    /// 0x7FFFFFFF) while rejecting overlong forms, surrogates, and 0xFE/0xFF.
    #[test]
    fn utf8_above_u10ffff_parses_like_glibc_mbrtowc() {
        let parse_str = |raw: &[u8]| -> Result<Vec<u8>, ParseError> {
            let text = lexable(raw);
            let arena = Arena::new();
            let exprs = parse_program(&arena, Source::new(&text, raw))?;
            match &exprs[0] {
                Expr::Const(Const::Str(Some(b)) | Const::StrUtf8(b), _) => Ok(b.to_vec()),
                other => panic!("expected Str, got {other:?}"),
            }
        };
        // 4-byte > U+10FFFF (U+110000 and U+1FFFFF)
        assert_eq!(parse_str(b"\"\xf4\x90\x80\x80\"").unwrap(), b"\xf4\x90\x80\x80");
        assert_eq!(parse_str(b"\"\xf7\xbf\xbf\xbf\"").unwrap(), b"\xf7\xbf\xbf\xbf");
        // 5-byte and 6-byte RFC 2279
        assert_eq!(parse_str(b"\"\xf8\x88\x80\x80\x80\"").unwrap(), b"\xf8\x88\x80\x80\x80");
        assert_eq!(parse_str(b"\"\xfc\x84\x80\x80\x80\x80\"").unwrap(), b"\xfc\x84\x80\x80\x80\x80");
        // Raw string preserves the raw bytes
        assert_eq!(parse_str(b"r\"(\xf4\x90\x80\x80)\"").unwrap(), b"\xf4\x90\x80\x80");
        // Mixed with \u escape (switches to wide buffer and re-encodes via Rwcrtomb32)
        assert_eq!(parse_str(b"\"\xf4\x90\x80\x80\\u00e9\"").unwrap(), b"\xf4\x90\x80\x80\xc3\xa9");
        // Outside a string: not a blank or letter, so "unexpected input" (not invalidMBCS)
        let bare = b"\xf4\x90\x80\x80\n";
        let text = lexable(bare);
        let err = parse_program(&Arena::new(), Source::new(&text, bare)).unwrap_err();
        assert_eq!(err.message, "unexpected input");
        assert_eq!(err.subclass, "");
        // S2: %op% preserves raw bytes (SpecialValue installs byte-for-byte)
        let spec = b"a %\xf4\x90\x80\x80% b\n";
        let text = lexable(spec);
        let arena = Arena::new();
        let exprs = parse_program(&arena, Source::new(&text, spec)).unwrap();
        assert_eq!(exprs[0].call_name(), Some(&b"%\xf4\x90\x80\x80%"[..]));
        // S3: backtick names (plain and escaped) and quoted tags preserve raw bytes
        for raw in
            [&b"`\xf4\x90\x80\x80`\n"[..], &b"`\xf4\x90\x80\x80\\n`\n"[..], &b"f(\"\xf4\x90\x80\x80\" = 1)\n"[..]]
        {
            let text = lexable(raw);
            let arena = Arena::new();
            let exprs = parse_program(&arena, Source::new(&text, raw)).unwrap();
            let dumped = dump::dump(&exprs[0]);
            assert!(
                dumped.windows(4).any(|w| w == b"\\xf4") || dumped.windows(4).any(|w| w == b"\xf4\x90\x80\x80"),
                "lost raw bytes in dump for {raw:?}: {:?}",
                String::from_utf8_lossy(&dumped)
            );
            assert!(
                !dumped.windows(4).any(|w| w == b"\\032"),
                "leaked INVALID_BYTE in dump for {raw:?}: {:?}",
                String::from_utf8_lossy(&dumped)
            );
        }
        // S4: grammar error column after extended UTF-8 counts 1 char, not 4 bytes
        let col_case = b"\"\xf4\x90\x80\x80\" + )\n";
        let text = lexable(col_case);
        let src = Source::new(&text, col_case);
        let err = parse_program(&Arena::new(), src).unwrap_err();
        assert_eq!(error_line_col(src, &err), (1, 7));
        // S5: wide string with 9998 chars + \u00e9 (+ NUL = 10000) raises UnicodeTooLong
        let mut long_u = Vec::with_capacity(1 + 9998 * 6 + 6 + 2);
        long_u.push(b'"');
        for _ in 0..9998 {
            long_u.extend_from_slice(b"\xfc\x84\x80\x80\x80\x80");
        }
        long_u.extend_from_slice(b"\\u00e9\"\n");
        let e = parse_str(&long_u).unwrap_err();
        assert_eq!(e.subclass, "UnicodeTooLong");
        // Repeated formal with non-UTF-8 bytes: EncodeChar-formatted message, raw bytes in value.
        let rep = b"function(`\\xff`, `\\xff`) 1\n";
        let text = lexable(rep);
        let err = parse_program(&Arena::new(), Source::new(&text, rep)).unwrap_err();
        assert_eq!(err.subclass, "repeatedFormal");
        assert_eq!(err.message, "repeated formal argument '\\xff'");
        assert!(err.raw_message.is_none());
        assert_eq!(err.value, ConditionValue::Str(vec![0xff]));
        // Overlong, surrogate, and 0xFE/0xFF still raise invalidMBCS
        for bad in [
            &b"\"\xc0\xaf\"\n"[..],
            &b"\"\xe0\x80\xaf\"\n"[..],
            &b"\"\xf0\x80\x80\xaf\"\n"[..],
            &b"\"\xf8\x87\xbf\xbf\xbf\"\n"[..],
            &b"\"\xfc\x83\xbf\xbf\xbf\xbf\"\n"[..],
            &b"\"\xed\xa0\x80\"\n"[..],
            &b"\"\xfe12345\"\n"[..],
            &b"\"\xff12345\"\n"[..],
        ] {
            let e = parse_str(bad).unwrap_err();
            assert_eq!(e.subclass, "invalidMBCS", "expected invalidMBCS for {bad:?}");
        }
    }
}
