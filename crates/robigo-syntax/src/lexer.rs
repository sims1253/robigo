//! Tokenizer following the rules of GNU R's `gram.y` lexer.

use crate::ast::{ConditionValue, Const, ErrorStyle, ParseError, Span};
use crate::{INVALID_BYTE, Source, utf8clen};

/// A symbol name as raw bytes: a source slice, or owned bytes when escapes
/// made it differ from the source (backtick names only).
#[derive(Clone, Debug, PartialEq)]
pub enum SymStr<'a> {
    Src(&'a [u8]),
    Own(Vec<u8>),
}

impl<'a> SymStr<'a> {
    /// The source slice, when the name is verbatim from the source.
    pub fn src(&self) -> Option<&'a [u8]> {
        match self {
            SymStr::Src(s) => Some(s),
            SymStr::Own(_) => None,
        }
    }
}

impl<'a> std::ops::Deref for SymStr<'a> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            SymStr::Src(s) => s,
            SymStr::Own(s) => s,
        }
    }
}

/// String-literal bytes: the source between the quotes when no escape
/// changed them, the unescaped bytes otherwise. `byte_escape` records
/// whether an octal or hex escape produced bytes: GNU R's gram.y keeps
/// that `oct_or_hex` flag and mkString2 suppresses the UTF-8 mark for such
/// literals, so `Encoding("\303\251")` stays native while `"é"` is UTF-8.
#[derive(Clone, Debug, PartialEq)]
pub struct StrTok<'a> {
    bytes: StrBytes<'a>,
    byte_escape: bool,
    /// gram.y's `use_wcs`: a `\u`/`\U` escape made it a mkStringUTF8.
    unicode_escape: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum StrBytes<'a> {
    Src(&'a [u8]),
    Own(Vec<u8>),
}

impl<'a> StrTok<'a> {
    fn src(bytes: &'a [u8], byte_escape: bool) -> Self {
        Self { bytes: StrBytes::Src(bytes), byte_escape, unicode_escape: false }
    }

    pub(crate) fn own(bytes: Vec<u8>, byte_escape: bool) -> Self {
        Self { bytes: StrBytes::Own(bytes), byte_escape, unicode_escape: false }
    }

    /// A `\u`/`\U` literal: never `byte_escape`, since `string_body` rejects
    /// one that mixes those with octal/hex escapes (gram.y's mixedEscapes).
    fn own_utf8(bytes: Vec<u8>) -> Self {
        Self { bytes: StrBytes::Own(bytes), byte_escape: false, unicode_escape: true }
    }

    /// Whether a `\u`/`\U` escape made the literal UTF-8 (gram.y's
    /// `use_wcs`, which builds it with mkStringUTF8).
    pub fn unicode_escape(&self) -> bool {
        self.unicode_escape
    }

    /// The source bytes, when the literal is verbatim from the source.
    pub fn src_bytes(&self) -> Option<&'a [u8]> {
        match self.bytes {
            StrBytes::Src(s) => Some(s),
            StrBytes::Own(_) => None,
        }
    }

    /// Whether an octal or hex escape contributed bytes (gram.y's
    /// `oct_or_hex`, passed to mkString2 as `escaped`).
    pub fn byte_escape(&self) -> bool {
        self.byte_escape
    }
}

impl<'a> std::ops::Deref for StrTok<'a> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match &self.bytes {
            StrBytes::Src(s) => s,
            StrBytes::Own(s) => s,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok<'a> {
    Const(Const<'a>),
    Str(StrTok<'a>),
    /// Identifiers borrow the source: they are contiguous slices, and a
    /// borrowed token makes the parser's peeks copies instead of heap
    /// allocations (GNU R interns symbols; this is the cheap analogue).
    /// Backtick names with escapes are the exception (their bytes differ
    /// from the source), so they stay owned.
    Sym(SymStr<'a>),
    Function,
    Lambda,
    If,
    Else,
    For,
    In,
    While,
    Repeat,
    Break,
    Next,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    /// `[[`
    LBB,
    RBracket,
    Comma,
    Semi,
    Newline,
    /// `<-`, `<<-` or `:=`
    LeftAssign(&'static str),
    EqAssign,
    /// `->` or `->>`
    RightAssign(&'static str),
    Tilde,
    Question,
    Or,
    Or2,
    And,
    And2,
    Not,
    Cmp(&'static str),
    Plus,
    Minus,
    Star,
    Slash,
    /// `%op%`, including `%%`, `%/%` and `%in%` (a raw source slice)
    Special(&'a [u8]),
    Pipe,
    PipeBind,
    Colon,
    /// `^` or `**`
    Caret,
    Dollar,
    At,
    /// `::` or `:::`
    NsGet(&'static str),
    /// The pipe placeholder `_`.
    Placeholder,
    /// A lexical error (`raiseLexError`/`ERROR` token in gram.y): the
    /// parser reports it when it reaches this token, as GNU R's parser
    /// does by asking the lexer for one token at a time.
    Invalid(Box<ParseError>),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token<'a> {
    pub tok: Tok<'a>,
    pub span: Span,
}

/// A warning raised while lexing one token.
#[derive(Clone, Debug, PartialEq)]
pub struct LexWarning {
    pub message: String,
    /// Start offset of the token that raised it. GNU R lexes on demand,
    /// so a warning fires only if the parser asked for its token before
    /// it stopped.
    pub at: u32,
    /// End offset of the token that raised it (where `Rconn_fgetc` stood when
    /// GNU R fired the warning).
    pub end: u32,
    /// The warning is guarded by `GenerateCode` in gram.y (the integer-
    /// literal ones), so the REPL's trial parse (`gencode = 0`) does not
    /// raise it; the others (`wcstoutf8`'s unpaired surrogate) fire on
    /// every parse.
    pub gated: bool,
}

pub struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    /// The raw bytes behind `src` (see [`Source`]).
    source: Source<'a>,
    /// `src` has [`INVALID_BYTE`]s standing in for invalid UTF-8.
    has_invalid: bool,
    /// Where an identifier stopped because the bytes of an invalid
    /// character ran out (`SymbolValue`'s `mbcs_get_next` returned -1).
    after_ident: usize,
    /// Just past the last character an escape's digit loop looked at and
    /// rejected: GNU R's `xxgetc` read it before `xxungetc` pushed it back
    /// into the lexer's buffer, so a connection has consumed it, and a
    /// `raiseLexError` right after it has read that far (see `lex_err`).
    rejected: usize,
    pos: usize,
    /// Warnings produced while lexing, e.g. for `1.5L`.
    pub warnings: Vec<LexWarning>,
    /// The input ends inside an unterminated comment (`SkipComment`
    /// reached end of file: `EndOfFile = 2` in gram.y), which promotes
    /// every console status to incomplete.
    pub eof_in_comment: bool,
    /// gram.y's position of an `END_OF_INPUT` that an invalid character
    /// produced before the real end of the input (`mbcs_get_next` ran
    /// out of bytes): the parser reports it there.
    pub eof_line_col: Option<(usize, usize)>,
    /// The `#line` directives read, in order.
    pub line_directives: Vec<LineDirective>,
}

/// A `#line N "file"` directive the lexer read: from byte `at` on (past
/// its line) the lines are numbered from `line`, and the parse's file is
/// `file` (a directive without one keeps the file it had).
// R: gram.y:processLineDirective
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineDirective {
    pub at: usize,
    pub line: i32,
    pub file: Option<Vec<u8>>,
}

/// The tokens of a source and what the parser needs to know about how
/// the lexing ended.
pub struct Lexed<'a> {
    pub toks: Vec<Token<'a>>,
    pub warnings: Vec<LexWarning>,
    /// The input ends inside an unterminated comment (`EndOfFile = 2`).
    pub eof_in_comment: bool,
    /// See [`Lexer::eof_line_col`].
    pub eof_line_col: Option<(usize, usize)>,
    /// See [`Lexer::line_directives`].
    pub line_directives: Vec<LineDirective>,
}

/// GNU R 4.6.2's `BIDI_CHECK(wc)` (`R: gram.y:2870-2875`): rejects literal
/// bidirectional formatting controls in strings (`U+202A..=U+202E`,
/// `U+2066..=U+2069`).
#[inline]
pub(crate) fn is_bidi_control(cp: u32) -> bool {
    (0x202A..=0x202E).contains(&cp) || (0x2066..=0x2069).contains(&cp)
}

/// First bidi control `(byte_offset, codepoint)` in a UTF-8 slice, if any.
fn find_bidi_in_slice(bytes: &[u8]) -> Option<(usize, u32)> {
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == 0xE2 {
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            if (b1 == 0x80 && (0xAA..=0xAE).contains(&b2)) || (b1 == 0x81 && (0xA6..=0xA9).contains(&b2)) {
                let cp = (((0xE2 & 0x0F) as u32) << 12) | (((b1 & 0x3F) as u32) << 6) | ((b2 & 0x3F) as u32);
                return Some((i, cp));
            }
        }
        i += 1;
    }
    None
}

/// Whether the UTF-8 bytes `a b c` are one of glibc's `iswblank`
/// characters beyond ASCII (U+1680, U+2000 to U+2006, U+2008 to U+200A,
/// U+205F, U+3000; not U+00A0 or U+2007, the no-break spaces), which GNU R
/// 4.6.2's SkipSpace skips in a UTF-8 session.
// R: gram.y:SkipSpace
pub(crate) fn is_unicode_blank(a: u8, b: u8, c: u8) -> bool {
    matches!(
        (a, b, c),
        (0xe1, 0x9a, 0x80)
            | (0xe2, 0x80, 0x80..=0x86)
            | (0xe2, 0x80, 0x88..=0x8a)
            | (0xe2, 0x81, 0x9f)
            | (0xe3, 0x80, 0x80)
    )
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '.'
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '.' || c == '_'
}

/// GNU R's `isValidName` in a UTF-8 locale: whether `name` reads back as
/// this symbol without backquotes (an identifier that is not a reserved
/// word; `...` is valid). The character classes are the lexer's.
// R: gram.y:isValidName
pub fn is_valid_name(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "NULL",
        "NA",
        "TRUE",
        "FALSE",
        "Inf",
        "NaN",
        "NA_integer_",
        "NA_real_",
        "NA_character_",
        "NA_complex_",
        "function",
        "while",
        "repeat",
        "for",
        "if",
        "in",
        "else",
        "next",
        "break",
    ];
    let mut cs = name.chars();
    let Some(c) = cs.next() else { return false };
    if !is_ident_start(c) {
        return false;
    }
    // (only an ASCII digit after a leading '.' disqualifies)
    if c == '.' && name.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
        return false;
    }
    if !cs.all(is_ident_char) {
        return false;
    }
    name == "..." || !KEYWORDS.contains(&name)
}

/// Result of glibc's UTF-8 `mbrtowc` on the bytes starting at `at`, after
/// `mbcs_get_next` reads `utf8clen(b0)` bytes (R: gram.y:mbcs_get_next).
/// Glibc implements RFC 2279 (1..=6-byte UTF-8 up to `0x7FFFFFFF`, rejecting
/// overlong forms, UTF-16 surrogates, and `0xFE`/`0xFF`), so 4..=6-byte
/// sequences above `U+10FFFF` (e.g. `f4 90 80 80`) are valid here even though
/// Rust's `std::str::from_utf8` rejects them.
pub(crate) enum MbcsDecode {
    Valid(u32, usize),
    Eof,
    Invalid(usize),
}

pub(crate) fn decode_glibc_utf8(bytes: &[u8]) -> MbcsDecode {
    let Some(&b0) = bytes.first() else { return MbcsDecode::Eof };
    let clen = utf8clen(b0);
    if bytes.len() < clen {
        return MbcsDecode::Eof;
    }
    if bytes[1..clen].iter().any(|&b| (b & 0xC0) != 0x80) {
        return MbcsDecode::Invalid(clen);
    }
    let (cp, min) = match clen {
        1 if b0 < 0x80 => return MbcsDecode::Valid(b0 as u32, 1),
        1 => return MbcsDecode::Invalid(1),
        2 => ((((b0 & 0x1F) as u32) << 6) | (bytes[1] & 0x3F) as u32, 0x80),
        3 => {
            let cp = (((b0 & 0x0F) as u32) << 12) | (((bytes[1] & 0x3F) as u32) << 6) | (bytes[2] & 0x3F) as u32;
            if (0xD800..=0xDFFF).contains(&cp) {
                return MbcsDecode::Invalid(3);
            }
            (cp, 0x800)
        }
        4 => (
            (((b0 & 0x07) as u32) << 18)
                | (((bytes[1] & 0x3F) as u32) << 12)
                | (((bytes[2] & 0x3F) as u32) << 6)
                | (bytes[3] & 0x3F) as u32,
            0x10000,
        ),
        5 => (
            (((b0 & 0x03) as u32) << 24)
                | (((bytes[1] & 0x3F) as u32) << 18)
                | (((bytes[2] & 0x3F) as u32) << 12)
                | (((bytes[3] & 0x3F) as u32) << 6)
                | (bytes[4] & 0x3F) as u32,
            0x200000,
        ),
        6 if b0 < 0xFE => (
            (((b0 & 0x01) as u32) << 30)
                | (((bytes[1] & 0x3F) as u32) << 24)
                | (((bytes[2] & 0x3F) as u32) << 18)
                | (((bytes[3] & 0x3F) as u32) << 12)
                | (((bytes[4] & 0x3F) as u32) << 6)
                | (bytes[5] & 0x3F) as u32,
            0x4000000,
        ),
        _ => return MbcsDecode::Invalid(clen),
    };
    if cp < min { MbcsDecode::Invalid(clen) } else { MbcsDecode::Valid(cp, clen) }
}

impl<'a> Lexer<'a> {
    pub fn new(source: impl Into<Source<'a>>) -> Self {
        let source = source.into();
        let src = source.text;
        let has_invalid = source.has_invalid();
        Lexer {
            src,
            bytes: src.as_bytes(),
            source,
            has_invalid,
            after_ident: usize::MAX,
            rejected: 0,
            pos: 0,
            warnings: Vec::new(),
            eof_in_comment: false,
            eof_line_col: None,
            line_directives: Vec::new(),
        }
    }

    /// The raw byte at `i` when it is part of invalid UTF-8.
    #[inline]
    fn invalid_at(&self, i: usize) -> Option<u8> {
        if self.has_invalid { self.source.invalid_byte(i) } else { None }
    }

    /// `mbcs_get_next` (R: gram.y, its `utf8locale` branch) on the
    /// non-RFC-3629 byte at `at`: it reads the rest of the character that
    /// the byte announces (`utf8clen`). If the input ends first, the bytes
    /// are pushed back and the caller sees end of input (`Ok(None)`). If
    /// glibc's UTF-8 `mbrtowc` accepts the sequence (4..=6-byte UTF-8 above
    /// `U+10FFFF`), returns `Ok(Some((wc, clen)))`. Otherwise `mbrtowc`
    /// rejects them, and the error is reported where reading stopped.
    #[cold]
    #[inline(never)]
    fn mbcs_get_next(&self, at: usize) -> Result<Option<(u32, usize)>, ParseError> {
        let raw = self.source.raw();
        match decode_glibc_utf8(&raw[at..]) {
            MbcsDecode::Valid(wc, clen) => Ok(Some((wc, clen))),
            MbcsDecode::Eof => Ok(None),
            MbcsDecode::Invalid(clen) => {
                let end = at + clen;
                let mut e =
                    ParseError::condition("invalidMBCS", "invalid multibyte character in parser", end - 1, end, None);
                e.fixed_line_col = Some(self.source.r_line_col(end));
                Err(e)
            }
        }
    }

    /// A non-RFC-3629 byte where a token starts: `SkipSpace` reads it with
    /// `mbcs_get_next`. If glibc's `mbrtowc` accepts it (`wc > U+10FFFF`),
    /// it is neither blank nor alphabetic so `token()` returns `ERROR`
    /// ("unexpected input"). If `mbcs_get_next` runs out of input, `token()`
    /// returns `END_OF_INPUT` at the column after the byte (one further when
    /// `SymbolValue` had already read the byte and pushed it back).
    #[cold]
    #[inline(never)]
    fn invalid_token_start(&mut self, start: usize) -> Result<Token<'a>, ParseError> {
        if !self.source.utf8_locale {
            self.pos = start + 1;
            return Err(self.lex_err("invalidMBCS", "invalid multibyte character in parser"));
        }
        if let Some((_wc, clen)) = self.mbcs_get_next(start)? {
            self.pos = start + clen;
            return Err(self.error_token(start));
        }
        let (line, col) = self.source.r_line_col(start + 1);
        let col = if self.after_ident == start { col + 1 } else { col };
        self.eof_line_col = Some((line, col));
        Ok(Token { tok: Tok::Eof, span: Span::new(start, start) })
    }

    #[inline]
    fn peek_char(&self) -> Option<char> {
        let b = *self.bytes.get(self.pos)?;
        if b < 0x80 { Some(b as char) } else { self.src[self.pos..].chars().next() }
    }

    fn peek_char_at(&self, offset: usize) -> Option<char> {
        // ASCII up to `offset`: index bytes directly.
        for k in 0..=offset {
            let b = *self.bytes.get(self.pos + k)?;
            if b >= 0x80 {
                return self.src[self.pos..].chars().nth(offset);
            }
            if k == offset {
                return Some(b as char);
            }
        }
        None
    }

    fn byte_at(&self, i: usize) -> u8 {
        *self.bytes.get(i).unwrap_or(&0)
    }

    /// Record a warning against the token being lexed (`at` is filled in
    /// by `tokenize_with_flags` once the token's span is known).
    fn warn(&mut self, message: String, gated: bool) {
        self.warnings.push(LexWarning { message, at: 0, end: 0, gated });
    }

    fn err(&self, message: impl Into<String>, offset: usize, incomplete: bool) -> ParseError {
        ParseError {
            message: message.into(),
            offset,
            end: self.pos.max(offset + 1),
            incomplete,
            at_eof: false,
            style: ErrorStyle::Grammar,
            call: None,
            subclass: "",
            value: ConditionValue::Null,
            raw_message: None,
            fixed_line_col: None,
        }
    }

    /// An error raised from the lexer (`raiseLexError` in gram.y): the
    /// position is the last character still consumed, and the message is
    /// reported with a `(<input>:<line>:<col>)` suffix.
    fn lex_err(&mut self, subclass: &'static str, message: impl Into<String>) -> ParseError {
        let at = self.pos.saturating_sub(1);
        // (where reading stopped: a character an escape's loop rejected
        // just now included; an earlier one lies behind `pos`)
        let mut e = ParseError::condition(subclass, message, at, self.pos.max(at + 1).max(self.rejected), None);
        // raiseLexError's position is xxlineno/xxcolno after the last byte
        // read (and not pushed back): a tab advances to the next multiple
        // of 8, a newline starts the next line at column 0
        // R: gram.y:raiseLexError, xxgetc, xxungetc
        e.fixed_line_col = Some(self.source.r_line_col(self.pos));
        e
    }

    /// The character at `pos`, which an escape's digit loop rejects (its
    /// first byte is read and pushed back: [`Lexer::rejected`]; `xxgetc`
    /// reads a byte).
    fn reject_next(&mut self) {
        if self.peek_char().is_some() {
            self.rejected = self.pos + 1;
        }
    }

    /// Tokenize the whole source. GNU R interleaves lexing with parsing:
    /// a lexical error fires only when the parser asks for that token, so
    /// a syntax error earlier in the input wins. The token stream here is
    /// eager, so the first lexical error becomes an `Invalid` token — the
    /// parser reports it when it reaches it, giving the same error
    /// (message and position) as GNU R.
    pub fn tokenize(self) -> Result<(Vec<Token<'a>>, Vec<LexWarning>), ParseError> {
        self.lex().map(|l| (l.toks, l.warnings))
    }

    /// [`Lexer::tokenize`] plus how the input ended: the `EndOfFile = 2`
    /// flag (the input ends inside an unterminated comment), which the
    /// console grammar consults (`SkipComment` in gram.y), and the
    /// position of an early end of input.
    pub fn lex(mut self) -> Result<Lexed<'a>, ParseError> {
        // R sources average ~5 bytes per token; pre-sizing avoids the
        // reallocation churn of growing one Vec per source.
        let mut out = Vec::with_capacity(self.src.len() / 4 + 16);
        loop {
            let warned = self.warnings.len();
            let t = self.next_token();
            if self.warnings.len() > warned {
                let (at, end) = match &t {
                    Ok(t) => (t.span.start, t.span.end),
                    Err(e) => (e.offset as u32, e.end as u32),
                };
                for w in &mut self.warnings[warned..] {
                    w.at = at;
                    w.end = end;
                }
            }
            let t = match t {
                Ok(t) => t,
                Err(e) => {
                    let span = Span { start: e.offset as u32, end: e.end.max(e.offset + 1) as u32 };
                    out.push(Token { tok: Tok::Invalid(Box::new(e)), span });
                    out.push(Token { tok: Tok::Eof, span });
                    break;
                }
            };
            let eof = t.tok == Tok::Eof;
            out.push(t);
            if eof {
                break;
            }
        }
        Ok(Lexed {
            toks: out,
            warnings: self.warnings,
            eof_in_comment: self.eof_in_comment,
            eof_line_col: self.eof_line_col,
            line_directives: self.line_directives,
        })
    }

    fn next_token(&mut self) -> Result<Token<'a>, ParseError> {
        // Skip horizontal whitespace and comments. The loop runs on a
        // local index so the byte loads are not bounds-checked; a newline
        // byte never occurs inside a multi-byte character, so comments can
        // end at a raw byte match.
        {
            let bytes = self.bytes;
            let len = bytes.len();
            let mut i = self.pos;
            loop {
                while i < len && bytes[i] == b' ' {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                // SkipSpace: space, tab, form feed and (a UTF-8 session's
                // iswblank, glibc's) the Unicode blanks; not CR, not U+00A0
                // R: gram.y:SkipSpace
                match bytes[i] {
                    b'\t' | 0x0c => i += 1,
                    b'#' => {
                        // SkipComment: `#line` at the start of a line
                        // (`xxcolno == 1`) is a directive, read to its
                        // line's end
                        if (i == 0 || bytes[i - 1] == b'\n') && bytes[i..].starts_with(b"#line") {
                            match self.line_directive(i)? {
                                Ok(at) => i = at,
                                // the input ends at an invalid character
                                // there, as where a token starts
                                Err(at) => {
                                    i = at;
                                    break;
                                }
                            }
                        }
                        // `position` over the raw bytes lowers to memchr.
                        // No newline until the end of input: the comment
                        // is unterminated (`EndOfFile = 2` in gram.y).
                        match bytes[i..].iter().position(|&b| b == b'\n') {
                            Some(n) => i += n,
                            None => {
                                i = len;
                                self.eof_in_comment = true;
                            }
                        }
                    }
                    0xe1..=0xe3
                        if self.source.utf8_locale
                            && i + 2 < len
                            && is_unicode_blank(bytes[i], bytes[i + 1], bytes[i + 2]) =>
                    {
                        i += 3;
                    }
                    _ => break,
                }
            }
            self.pos = i;
        }
        let start = self.pos;
        let Some(c) = self.peek_char() else {
            return Ok(Token { tok: Tok::Eof, span: Span::new(start, start) });
        };
        let tok = match c {
            '\n' => {
                self.pos += 1;
                Tok::Newline
            }
            '0'..='9' => self.number()?,
            '.' if matches!(self.peek_char_at(1), Some('0'..='9')) => self.number()?,
            '"' | '\'' => {
                self.pos += 1;
                Tok::Str(self.string_body(c, start, false)?)
            }
            '`' => {
                self.pos += 1;
                let body = self.string_body('`', start, true)?;
                // Without escapes the name is the raw source bytes between
                // the backticks, verbatim; with them it is the unescaped
                // bytes (e.g. `\`` is a name that is one backtick).
                let raw = &self.source.raw()[start + 1..self.pos - 1];
                let name = if raw.contains(&b'\\') {
                    let mut v = body.to_vec();
                    if let Some(z) = v.iter().position(|&b| b == 0) {
                        v.truncate(z);
                    }
                    SymStr::Own(v)
                } else {
                    let raw = match raw.iter().position(|&b| b == 0) {
                        Some(z) => &raw[..z],
                        None => raw,
                    };
                    SymStr::Src(raw)
                };
                if name.is_empty() {
                    // `SymbolValue` installs the name right in the lexer
                    // (`// R: gram.y:SymbolValue`, `names.c:install`), and
                    // `install("")` errors without a position; the token's
                    // span says how far the lexer read (both backticks).
                    return Err(ParseError {
                        offset: start,
                        end: self.pos,
                        ..ParseError::r_error("attempt to use zero-length variable name")
                    });
                }
                Tok::Sym(name)
            }
            // a raw string at any `r"` or `r'`: a delimiter that is not one
            // of `([{|` is raw_string's invalidRawLiteral
            // R: gram.y:token (`if (c == 'r' || c == 'R')`), RawStringValue
            'r' | 'R' if matches!(self.peek_char_at(1), Some('"') | Some('\'')) => Tok::Str(self.raw_string(start)?),
            c if is_ident_start(c) => self.ident()?,
            // The pipe placeholder: always, even before identifier
            // characters (gram.y: `if (c == '_') return Placeholder(c);`).
            '_' => {
                self.pos += 1;
                Tok::Placeholder
            }
            '\u{1a}' if self.invalid_at(start).is_some() => return self.invalid_token_start(start),
            _ => self.operator(start)?,
        };
        Ok(Token { tok, span: Span::new(start, self.pos) })
    }

    /// processLineDirective after the `#line` of the comment at `hash`:
    /// SkipSpace, a number by NumericValue's rules (its `atoi`: the
    /// leading digits; read as far as NumericValue reads, an `ERROR`
    /// included), SkipSpace, and a `"` file by StringValue's (whose
    /// `raiseLexError` is raised). Not a directive unless a digit follows.
    /// Where the comment's scan goes on (past what the directive read), or,
    /// when SkipSpace's first read meets an invalid character the input
    /// cuts short, that character: processLineDirective returns R_EOF
    /// there, and the input ends as at a token's start.
    // R: gram.y:processLineDirective, SkipSpace
    #[cold]
    #[inline(never)]
    fn line_directive(&mut self, hash: usize) -> Result<Result<usize, usize>, ParseError> {
        let save = self.pos;
        self.pos = hash + 5;
        if self.skip_space()? {
            let at = self.pos;
            self.pos = save;
            return Ok(Err(at));
        }
        let num = self.pos;
        if !self.bytes.get(num).is_some_and(u8::is_ascii_digit) {
            self.pos = save;
            return Ok(Ok(hash));
        }
        if let Err(e) = self.number()
            && e.style == ErrorStyle::Condition
        {
            return Err(e);
        }
        let digits = self.bytes[num..].iter().take_while(|b| b.is_ascii_digit()).count();
        // atoi, glibc's `(int) strtol(s, NULL, 10)`: strtol saturates at
        // LONG_MAX, the cast keeps the low 32 bits
        let line = self.src[num..num + digits].parse::<i64>().unwrap_or(i64::MAX) as i32;
        self.pos = self.pos.min(self.bytes.len());
        if self.skip_space()? {
            // (the end of input is where the character starts)
            self.eof_line_col = Some(self.source.r_line_col(self.pos));
            self.pos = self.bytes.len();
        }
        let file = if self.bytes.get(self.pos) == Some(&b'"') {
            let start = self.pos;
            self.pos += 1;
            match self.string_body('"', start, false) {
                Ok(s) => Some(s.to_vec()),
                Err(e) if matches!(e.style, ErrorStyle::Condition | ErrorStyle::RError) => return Err(e),
                // INCOMPLETE_STRING, StringValue's return at the end of
                // input: no file, and the directive's line still applies
                Err(_) => {
                    self.pos = self.bytes.len();
                    None
                }
            }
        } else {
            None
        };
        let read = self.pos.min(self.bytes.len());
        let at = self.bytes[read..].iter().position(|&b| b == b'\n').map_or(self.bytes.len(), |k| read + k + 1);
        self.line_directives.push(LineDirective { at, line, file });
        self.pos = save;
        Ok(Ok(read))
    }

    /// SkipSpace: spaces, tabs, form feeds and (a UTF-8 session's
    /// `iswblank`, glibc's) the Unicode blanks. True when it stopped at
    /// invalid UTF-8 the input cuts short (`mbcs_get_next` ran out: R_EOF),
    /// left at its first byte.
    // R: gram.y:SkipSpace
    fn skip_space(&mut self) -> Result<bool, ParseError> {
        // (a malformed number can stop inside a character: its first byte
        // read, the next is no character's start)
        if self.pos < self.bytes.len() && !self.src.is_char_boundary(self.pos) {
            self.pos += 1;
            return Err(self.lex_err("invalidMBCS", "invalid multibyte character in parser"));
        }
        while let Some(c) = self.peek_char() {
            let b = |k: usize| self.byte_at(self.pos + k);
            if matches!(c, ' ' | '\t' | '\x0c') || (self.source.utf8_locale && is_unicode_blank(b(0), b(1), b(2))) {
                self.pos += c.len_utf8();
            } else if self.source.utf8_locale && c == '\u{1a}' && self.invalid_at(self.pos).is_some() {
                // non-RFC-3629 UTF-8: mbcs_get_next raises, runs out of input
                // (EOF), or accepts a code point > U+10FFFF (not a blank).
                if self.mbcs_get_next(self.pos)?.is_none() {
                    return Ok(true);
                }
                break;
            } else {
                break;
            }
        }
        Ok(false)
    }

    fn raw_string(&mut self, start: usize) -> Result<StrTok<'a>, ParseError> {
        let quote = self.bytes[self.pos + 1];
        self.pos += 2;
        let mut dashes = 0;
        while self.byte_at(self.pos) == b'-' {
            dashes += 1;
            self.pos += 1;
        }
        let close = match self.byte_at(self.pos) {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'|' => b'|',
            _ => {
                let delim = self.pos;
                self.pos += 1; // the offending delimiter is consumed
                let mut e = self.lex_err("invalidRawLiteral", "malformed raw string literal");
                // raiseLexError's position is xxlineno/xxcolno after the
                // delimiter was read: a newline starts the next line at
                // column 0, a tab advances to the next multiple of 8; past
                // the end, the lexer's virtual newline
                // R: gram.y:RawStringValue, raiseLexError, xxgetc
                e.fixed_line_col = Some(if delim < self.bytes.len() {
                    self.source.r_line_col(delim + 1)
                } else {
                    (self.source.r_line_col(self.bytes.len()).0 + 1, 0)
                });
                return Err(e);
            }
        };
        self.pos += 1;
        let body_start = self.pos;
        loop {
            if self.pos >= self.bytes.len() {
                self.pos = start;
                return Err(self.err("unexpected INCOMPLETE_STRING", start, true));
            }
            if self.bytes[self.pos] == INVALID_BYTE && self.invalid_at(self.pos).is_some() {
                if !self.source.utf8_locale {
                    self.pos += 1;
                    continue;
                }
                // `RawStringValue` reads every character with
                // `mbcs_get_next`.
                if let Some((_wc, clen)) = self.mbcs_get_next(self.pos)? {
                    self.pos += clen;
                    continue;
                }
                return Err(self.err("unexpected INCOMPLETE_STRING", start, true));
            }
            if self.source.utf8_locale
                && self.bytes[self.pos] == 0xE2
                && let Some((0, cp)) = find_bidi_in_slice(&self.bytes[self.pos..(self.pos + 3).min(self.bytes.len())])
            {
                self.pos += 3;
                let mut e = self.lex_err(
                    "bidiNotAllowed",
                    format!("bidi formatting not allowed, use escapes instead (\\u{cp:04x})"),
                );
                // R: gram.y:BIDI_CHECK fires after xxgetc read the lead byte,
                // before the two continuation bytes advance xxcolno.
                e.fixed_line_col = Some(self.source.r_line_col(self.pos - 2));
                e.value = ConditionValue::Str(char::from_u32(cp).unwrap().to_string().into_bytes());
                return Err(e);
            }
            if self.bytes[self.pos] == close {
                let mut j = self.pos + 1;
                let mut n = 0;
                while n < dashes && self.byte_at(j) == b'-' {
                    n += 1;
                    j += 1;
                }
                if n == dashes && self.byte_at(j) == quote {
                    let body = &self.source.raw()[body_start..self.pos];
                    self.pos = j + 1;
                    if body.contains(&0) {
                        return Err(self.embedded_nul_err(body, start, false));
                    }
                    return Ok(StrTok::src(body, false));
                }
            }
            self.pos += 1;
        }
    }

    fn ident(&mut self) -> Result<Tok<'a>, ParseError> {
        let bytes = self.bytes;
        let start = self.pos;
        let mut i = start;
        while i < bytes.len() {
            let b = bytes[i];
            let step = if matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'_') {
                1
            } else if b >= 0x80 {
                match self.src[i..].chars().next() {
                    Some(c) if is_ident_char(c) => c.len_utf8(),
                    _ => break,
                }
            } else {
                break;
            };
            // R: gram.y:YYTEXT_PUSH (`MAXELTSIZE = 8192`): pushing a byte that
            // would reach or pass index 8191 overflows `yytext`.
            if (i - start) + step > 8191 {
                let end = (start + 8192).min(bytes.len());
                self.pos = end;
                let mut e = ParseError::condition("bufferOverflow", "input buffer overflow", end - 1, end, None);
                e.fixed_line_col = Some(self.source.r_line_col(end));
                return Err(e);
            }
            i += step;
        }
        self.pos = i;
        if bytes.get(i) == Some(&INVALID_BYTE) && self.invalid_at(i).is_some() {
            // `SymbolValue` reads the character with `mbcs_get_next`:
            // an error, a valid >U+10FFFF character (not alphanumeric, ends
            // the name cleanly), or EOF (ends the name and records after_ident).
            if self.mbcs_get_next(i)?.is_none() {
                self.after_ident = i;
            }
        }
        // R: gram.y:SymbolValue — pushing the terminating NUL into `yytext`
        // (size MAXELTSIZE = 8192) overflows when `i - start == 8191`, AFTER
        // the lookahead character has been validated by `mbcs_get_next`.
        if i - start == 8191 {
            let mut e = ParseError::condition("bufferOverflow", "input buffer overflow", i - 1, i, None);
            e.fixed_line_col = Some(self.source.r_line_col(i));
            return Err(e);
        }
        let s = &self.source.raw()[start..i];
        Ok(self.ident_tok(s))
    }

    fn ident_tok(&self, s: &'a [u8]) -> Tok<'a> {
        // Slice patterns compile to length and byte tests (no string
        // comparisons per keyword).
        match s {
            [b'N', b'U', b'L', b'L'] => Tok::Const(Const::Null),
            [b'N', b'A'] => Tok::Const(Const::Lgl(None)),
            [b'T', b'R', b'U', b'E'] => Tok::Const(Const::Lgl(Some(true))),
            [b'F', b'A', b'L', b'S', b'E'] => Tok::Const(Const::Lgl(Some(false))),
            [b'I', b'n', b'f'] => Tok::Const(Const::Dbl(f64::INFINITY)),
            [b'N', b'a', b'N'] => Tok::Const(Const::Dbl(f64::NAN)),
            [b'N', b'A', b'_', rest @ ..] => match rest {
                [b'i', b'n', b't', b'e', b'g', b'e', b'r', b'_'] => Tok::Const(Const::Int(None)),
                [b'r', b'e', b'a', b'l', b'_'] => Tok::Const(Const::DblNa),
                [b'c', b'h', b'a', b'r', b'a', b'c', b't', b'e', b'r', b'_'] => Tok::Const(Const::Str(None)),
                [b'c', b'o', b'm', b'p', b'l', b'e', b'x', b'_'] => Tok::Const(Const::CplxNa),
                _ => Tok::Sym(SymStr::Src(s)),
            },
            [b'f', b'u', b'n', b'c', b't', b'i', b'o', b'n'] => Tok::Function,
            [b'i', b'f'] => Tok::If,
            [b'e', b'l', b's', b'e'] => Tok::Else,
            [b'f', b'o', b'r'] => Tok::For,
            [b'i', b'n'] => Tok::In,
            [b'w', b'h', b'i', b'l', b'e'] => Tok::While,
            [b'r', b'e', b'p', b'e', b'a', b't'] => Tok::Repeat,
            [b'b', b'r', b'e', b'a', b'k'] => Tok::Break,
            [b'n', b'e', b'x', b't'] => Tok::Next,
            _ => Tok::Sym(SymStr::Src(s)),
        }
    }

    /// Numeric literals, a port of `NumericValue` in gram.y (`// R:
    /// gram.y:NumericValue`). Malformed numbers become the `ERROR` token,
    /// reported as "unexpected input". The scan runs on a local index over
    /// the source bytes (`byte` is 0 past the end, as `xxgetc` returns
    /// EOF); `self.pos` is synced at the exit points.
    fn number(&mut self) -> Result<Tok<'a>, ParseError> {
        let bytes = self.bytes;
        let byte = |i: usize| *bytes.get(i).unwrap_or(&0);
        let start = self.pos;
        let mut pos = self.pos;
        let mut c = byte(pos);
        pos += 1;
        // `seendot`: 0 none, 1 before any exponent, 2 only after one.
        let mut seendot = if c == b'.' { 1 } else { 0 };
        let mut seenexp = false;
        let mut last = c;
        let mut count = 1usize;
        let mut ended_with_l = false;
        // Number of bytes pushed into `yytext` (R: gram.y:NumericValue / YYTEXT_PUSH).
        let mut len = 1usize;
        macro_rules! yytext_push {
            ($p:expr) => {
                if len >= 8191 {
                    self.pos = ($p).min(bytes.len());
                    return Err(self.lex_err("bufferOverflow", "input buffer overflow"));
                }
                len += 1;
            };
        }
        loop {
            c = byte(pos);
            pos += 1; // the `while` condition consumes in C
            if !(c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'x' | b'X' | b'L')) {
                break;
            }
            count += 1;
            if c == b'L' {
                // "must be at the end. Won't allow 1Le3."
                yytext_push!(pos);
                ended_with_l = true;
                break;
            }
            if c == b'x' || c == b'X' {
                if count > 2 || last != b'0' {
                    break;
                }
                yytext_push!(pos);
                let mut nd = 0;
                loop {
                    c = byte(pos);
                    pos += 1;
                    if !(c.is_ascii_hexdigit() || c == b'.') {
                        break;
                    }
                    if c == b'.' {
                        if seendot == 1 {
                            self.pos = pos;
                            return Err(self.error_token(start));
                        }
                        seendot = 1;
                    }
                    yytext_push!(pos);
                    nd += 1;
                }
                if nd == 0 {
                    self.pos = pos;
                    return Err(self.error_token(start));
                }
                if c == b'p' || c == b'P' {
                    seenexp = true;
                    yytext_push!(pos);
                    c = byte(pos);
                    pos += 1;
                    if !c.is_ascii_digit() && c != b'+' && c != b'-' {
                        self.pos = pos;
                        return Err(self.error_token(start));
                    }
                    if c == b'+' || c == b'-' {
                        yytext_push!(pos);
                        c = byte(pos);
                        pos += 1;
                    }
                    let mut nd = 0;
                    while c.is_ascii_digit() {
                        yytext_push!(pos);
                        nd += 1;
                        c = byte(pos);
                        pos += 1;
                    }
                    if nd == 0 {
                        self.pos = pos;
                        return Err(self.error_token(start));
                    }
                }
                if c == b'L' {
                    yytext_push!(pos);
                    ended_with_l = true;
                }
                break;
            }
            if c == b'e' || c == b'E' {
                if seenexp {
                    break;
                }
                seenexp = true;
                seendot = if seendot == 1 { seendot } else { 2 };
                yytext_push!(pos);
                c = byte(pos);
                pos += 1;
                if !c.is_ascii_digit() && c != b'+' && c != b'-' {
                    self.pos = pos;
                    return Err(self.error_token(start));
                }
                if c == b'+' || c == b'-' {
                    yytext_push!(pos);
                    c = byte(pos);
                    pos += 1;
                    if !c.is_ascii_digit() {
                        self.pos = pos;
                        return Err(self.error_token(start));
                    }
                }
            }
            if c == b'.' {
                if seendot > 0 {
                    break;
                }
                seendot = 1;
            }
            yytext_push!(pos);
            last = c;
        }
        let mut is_complex = false;
        if c == b'i' && !ended_with_l {
            yytext_push!(pos);
            is_complex = true;
        }
        if len >= 8191 {
            self.pos = pos.min(bytes.len());
            return Err(self.lex_err("bufferOverflow", "input buffer overflow"));
        }
        if !ended_with_l && !is_complex {
            pos -= 1; // xxungetc(c) in C
        }
        self.pos = pos.min(bytes.len());
        // `yytext` includes a trailing `L` but not `i`.
        let text_end = pos - if is_complex || ended_with_l { 1 } else { 0 };
        let text = &self.src[start..text_end];
        if is_complex {
            return Ok(Tok::Const(Const::Cplx(0.0, self.parse_number(text))));
        }
        if ended_with_l {
            let text_l = &self.src[start..self.pos];
            let value = self.parse_number(text);
            let as_int = value as i32;
            if value != as_int as f64 {
                if seendot == 1 && !seenexp {
                    self.warn(format!("integer literal {} contains decimal; using numeric value", text_l), true);
                } else {
                    self.warn(format!("non-integer value {} qualified with L; using numeric value", text_l), true);
                }
                return Ok(Tok::Const(Const::Dbl(value)));
            }
            if seendot == 1 && !seenexp {
                self.warn(format!("integer literal {} contains unnecessary decimal point", text_l), true);
            }
            return Ok(Tok::Const(Const::Int(Some(as_int))));
        }
        Ok(Tok::Const(Const::Dbl(self.parse_number(text))))
    }

    /// The `ERROR` token of gram.y's lexer, as `yyerror` reports it:
    /// "unexpected input" at the token's start (used for malformed
    /// numbers and for `<<` without the `-`).
    /// The `ERROR` token. A scan that read past the end of the buffer
    /// (`xxgetc` returned EOF, so gram.y's `EndOfFile` is set; the number
    /// scanner leaves `self.pos` one past the end) makes `R_Parse1` report
    /// the syntax error as PARSE_INCOMPLETE: the REPL reads more and parses
    /// again, which matters when a console read of `CONSOLE_BUFFER_SIZE`
    /// cuts a literal such as `1e-16` after the `e-`.
    fn error_token(&self, start: usize) -> ParseError {
        ParseError {
            message: "unexpected input".into(),
            offset: start,
            end: self.pos.max(start + 1),
            incomplete: self.pos > self.bytes.len(),
            at_eof: false,
            style: ErrorStyle::Grammar,
            call: None,
            subclass: "",
            value: ConditionValue::Null,
            raw_message: None,
            fixed_line_col: None,
        }
    }

    /// `R_atof` = `R_strtod5(str, NULL, '.', FALSE, FALSE)`: the decimal
    /// case is the x87-exact port below, the hexadecimal case is
    /// `hex_to_f64`.
    fn parse_number(&self, text: &str) -> f64 {
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            return hex_to_f64(hex);
        }
        decimal_to_f64(text)
    }

    /// `mkCharLenCE` rejects any string literal containing an embedded NUL
    /// byte inside `StringValue` / `RawStringValue` (`// R: envir.c:mkCharLenCE`).
    fn embedded_nul_err(&self, bytes: &[u8], start: usize, byte_escape: bool) -> ParseError {
        let mut s = String::from("embedded nul in string: '");
        for chunk in bytes.utf8_chunks() {
            for ch in chunk.valid().chars() {
                match ch {
                    '\0' => s.push_str("\\0"),
                    '\\' => s.push_str("\\\\"),
                    '\n' => s.push_str("\\n"),
                    '\r' => s.push_str("\\r"),
                    '\t' => s.push_str("\\t"),
                    '\x07' => s.push_str("\\a"),
                    '\x08' => s.push_str("\\b"),
                    '\x0c' => s.push_str("\\f"),
                    '\x0b' => s.push_str("\\v"),
                    c if c.is_ascii_control() => {
                        use std::fmt::Write;
                        let _ = write!(s, "\\{:03o}", c as u32);
                    }
                    c => s.push(c),
                }
            }
            for &b in chunk.invalid() {
                use std::fmt::Write;
                let _ = write!(s, "\\{b:03o}");
            }
        }
        s.push('\'');
        ParseError {
            offset: start,
            end: self.pos,
            subclass: if byte_escape { "embeddedNulBytes" } else { "embeddedNul" },
            value: ConditionValue::Str(bytes.to_vec()),
            ..ParseError::r_error(s)
        }
    }

    /// String constants and backtick symbols, a port of `StringValue` in
    /// gram.y (`// R: gram.y:StringValue`). Produces raw bytes: the
    /// source slice when no escape changed them, owned bytes otherwise.
    fn string_body(&mut self, quote: char, start: usize, for_symbol: bool) -> Result<StrTok<'a>, ParseError> {
        let mut out: Vec<u8> = Vec::new();
        let mut byte_escape = false;
        let mut unicode_escape = false;
        // gram.c's use_wcs: a `\u`/`\U` escape switches the whole literal
        // to the wide path, so adjacent escapes can pair (wcs_to_utf8).
        let mut wide: Vec<u32> = Vec::new();
        let mut use_wcs = false;
        let mut escaped = false;
        loop {
            // Copy a run of plain bytes at once (multi-byte characters are
            // copied whole: their bytes are all >= 0x80).
            // A source with invalid UTF-8 also stops at its stand-in byte;
            // the test is per run, so valid sources pay nothing per byte.
            let rest = &self.bytes[self.pos..];
            let run = if self.has_invalid {
                rest.iter().position(|&b| b == b'\\' || b == quote as u8 || b == b'\n' || b == INVALID_BYTE)
            } else {
                rest.iter().position(|&b| b == b'\\' || b == quote as u8 || b == b'\n')
            }
            .unwrap_or(rest.len());
            let end = self.pos + run;
            if self.source.utf8_locale
                && let Some((off, cp)) = find_bidi_in_slice(&self.bytes[self.pos..end])
            {
                self.pos = self.pos + off + 3;
                let mut e = self.lex_err(
                    "bidiNotAllowed",
                    format!("bidi formatting not allowed, use escapes instead (\\u{cp:04x})"),
                );
                // R: gram.y:BIDI_CHECK fires after xxgetc read the lead byte,
                // before the two continuation bytes advance xxcolno.
                e.fixed_line_col = Some(self.source.r_line_col(self.pos - 2));
                e.value = ConditionValue::Str(char::from_u32(cp).unwrap().to_string().into_bytes());
                return Err(e);
            }
            // Nothing consumed yet, and the run ends at the closing quote
            // with no escape seen: the literal is the source, verbatim
            // (a raw newline inside is kept as-is, so it may lie within).
            if !escaped && out.is_empty() && end < self.bytes.len() && self.bytes[end] == quote as u8 {
                let body = &self.source.raw()[start + 1..end];
                self.pos = end + 1;
                if !for_symbol && body.contains(&0) {
                    return Err(self.embedded_nul_err(body, start, false));
                }
                return Ok(StrTok::src(body, false));
            }
            if run > 0 {
                if use_wcs {
                    if !self.source.utf8_locale {
                        wide.extend(
                            self.source.raw()[self.pos..end].iter().map(|&b| if b < 0x80 { b as u32 } else { 0xFFFD }),
                        );
                    } else {
                        wide.extend(String::from_utf8_lossy(&self.bytes[self.pos..end]).chars().map(|c| c as u32));
                    }
                } else {
                    out.extend_from_slice(&self.source.raw()[self.pos..end]);
                }
                self.pos += run;
            }
            let Some(c) = self.peek_char() else {
                return Err(self.err("unexpected INCOMPLETE_STRING", start, true));
            };
            if c == INVALID_BYTE as char && self.invalid_at(self.pos).is_some() {
                if !self.source.utf8_locale {
                    let raw_b = self.source.raw()[self.pos];
                    if use_wcs {
                        // R: gram.y:StringValue in C locale passes raw non-ASCII
                        // bytes through mbrtowc/wcstoutf8 -> U+FFFD replacement.
                        wide.push(0xFFFD);
                    } else {
                        out.push(raw_b);
                    }
                    self.pos += 1;
                    continue;
                }
                // `StringValue` reads it with `mbcs_get_next`: an error,
                // a valid extended UTF-8 sequence (>U+10FFFF), or EOF.
                if let Some((wc, clen)) = self.mbcs_get_next(self.pos)? {
                    if use_wcs {
                        wide.push(wc);
                    } else {
                        out.extend_from_slice(&self.source.raw()[self.pos..self.pos + clen]);
                    }
                    self.pos += clen;
                    continue;
                }
                return Err(self.err("unexpected INCOMPLETE_STRING", start, true));
            }
            self.pos += c.len_utf8();
            if c == quote {
                if byte_escape && unicode_escape {
                    // Position: the closing quote, the last character read.
                    return Err(
                        self.lex_err("mixedEscapes", "mixing Unicode and octal/hex escapes in a string is not allowed")
                    );
                }
                if use_wcs {
                    // R: gram.y:StringValue — WTEXT_PUSH(0) includes the NUL
                    // terminator, and `wcnt < 10000` rejects >= 9999 chars.
                    if wide.len() >= 9999 {
                        return Err(self.lex_err(
                            "UnicodeTooLong",
                            "string containing Unicode escapes not in this locale\nis too long (max 10000 chars)",
                        ));
                    }
                    // wcstoutf8's warning is not GenerateCode-guarded: it
                    // fires on every parse of the token (the REPL's trial
                    // parse included).
                    let (bytes, warns) = self.wcs_to_utf8(&wide);
                    for w in warns {
                        self.warn(w, false);
                    }
                    return Ok(StrTok::own_utf8(bytes));
                }
                if !for_symbol && out.contains(&0) {
                    return Err(self.embedded_nul_err(&out, start, byte_escape));
                }
                return Ok(StrTok::own(out, byte_escape));
            }
            // A raw newline acts as an escaped newline: both are kept
            // (the Bravington fix in gram.y's StringValue).
            if c != '\\' && c != '\n' {
                if use_wcs {
                    wide.push(c as u32);
                } else {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                continue;
            }
            if c == '\n' {
                if use_wcs {
                    wide.push(b'\n' as u32);
                } else {
                    out.push(b'\n');
                }
                continue;
            }
            escaped = true;
            if let Some(ch) = self.read_escape(
                quote,
                start,
                for_symbol,
                &mut out,
                &mut byte_escape,
                &mut unicode_escape,
                &mut wide,
                &mut use_wcs,
            )? {
                if use_wcs {
                    wide.push(ch as u32);
                } else {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
    }

    /// gram.c:mkStringUTF8 <- util.c:wcstoutf8: a high surrogate followed
    /// by a low one combines into one code point; an unpaired one warns
    /// and is written as its own UTF-8 form (Rwcrtomb32 has no validity
    /// check, so the bytes are the CESU form, e.g. d800 -> ed a0 80).
    /// Returns the bytes and the warnings, one per unpaired escape.
    fn wcs_to_utf8(&self, wide: &[u32]) -> (Vec<u8>, Vec<String>) {
        let mut out = Vec::new();
        let mut warns = Vec::new();
        let mut i = 0;
        while i < wide.len() {
            let p = wide[i];
            let q = wide.get(i + 1).copied().unwrap_or(0);
            let v = if (0xD800..0xDC00).contains(&p) && (0xDC00..0xE000).contains(&q) {
                i += 1;
                ((p & 0x3FF) << 10) + (q & 0x3FF) + 0x010000
            } else {
                if (0xD800..0xE000).contains(&p) {
                    warns.push(format!("unpaired surrogate Unicode point {:x}", p));
                }
                p
            };
            if v == 0 {
                break;
            }
            // R: util.c:Rwcrtomb32 — plain UTF-8 encoding of the value,
            // whatever it is (only the terminator ends the string).
            let mut buf = [0u8; 6];
            let len = match v {
                0..=0x7F => {
                    buf[0] = v as u8;
                    1
                }
                0x80..=0x7FF => {
                    buf[0] = (0xC0 | (v >> 6)) as u8;
                    buf[1] = (0x80 | (v & 0x3F)) as u8;
                    2
                }
                0x800..=0xFFFF => {
                    buf[0] = (0xE0 | (v >> 12)) as u8;
                    buf[1] = (0x80 | ((v >> 6) & 0x3F)) as u8;
                    buf[2] = (0x80 | (v & 0x3F)) as u8;
                    3
                }
                0x10000..=0x1FFFFF => {
                    buf[0] = (0xF0 | (v >> 18)) as u8;
                    buf[1] = (0x80 | ((v >> 12) & 0x3F)) as u8;
                    buf[2] = (0x80 | ((v >> 6) & 0x3F)) as u8;
                    buf[3] = (0x80 | (v & 0x3F)) as u8;
                    4
                }
                0x200000..=0x3FFFFFF => {
                    buf[0] = (0xF8 | (v >> 24)) as u8;
                    buf[1] = (0x80 | ((v >> 18) & 0x3F)) as u8;
                    buf[2] = (0x80 | ((v >> 12) & 0x3F)) as u8;
                    buf[3] = (0x80 | ((v >> 6) & 0x3F)) as u8;
                    buf[4] = (0x80 | (v & 0x3F)) as u8;
                    5
                }
                _ => {
                    buf[0] = (0xFC | ((v >> 30) & 0x01)) as u8;
                    buf[1] = (0x80 | ((v >> 24) & 0x3F)) as u8;
                    buf[2] = (0x80 | ((v >> 18) & 0x3F)) as u8;
                    buf[3] = (0x80 | ((v >> 12) & 0x3F)) as u8;
                    buf[4] = (0x80 | ((v >> 6) & 0x3F)) as u8;
                    buf[5] = (0x80 | (v & 0x3F)) as u8;
                    6
                }
            };
            out.extend_from_slice(&buf[..len]);
            i += 1;
        }
        (out, warns)
    }

    /// One escape sequence after the backslash. `Ok(None)` means the escape
    /// pushed its own bytes (octal/hex/unicode); an error is a
    /// `raiseLexError` with the position of the last character consumed.
    #[allow(clippy::too_many_arguments)]
    fn read_escape(
        &mut self,
        quote: char,
        start: usize,
        for_symbol: bool,
        out: &mut Vec<u8>,
        byte_escape: &mut bool,
        unicode_escape: &mut bool,
        wide: &mut Vec<u32>,
        use_wcs: &mut bool,
    ) -> Result<Option<char>, ParseError> {
        let _ = quote;
        let Some(&b) = self.source.raw().get(self.pos) else {
            return Err(self.err("unexpected INCOMPLETE_STRING", start, true));
        };
        // StringValue reads one byte after the backslash (xxgetc): a byte
        // that is not ASCII, the lead byte of a multibyte character or
        // invalid UTF-8, is an unrecognized escape by itself, and the rest
        // of its character stays unread.
        // R: gram.y:StringValue
        if !b.is_ascii() {
            self.pos += 1;
            return Err(self.unrecognized_escape(b));
        }
        let e = b as char;
        self.pos += 1;
        Ok(match e {
            'n' => Some('\n'),
            't' => Some('\t'),
            'r' => Some('\r'),
            'a' => Some('\u{7}'),
            'b' => Some('\u{8}'),
            'f' => Some('\u{c}'),
            'v' => Some('\u{b}'),
            '\\' => Some('\\'),
            '"' => Some('"'),
            '\'' => Some('\''),
            '`' => Some('`'),
            ' ' => Some(' '),
            '\n' => Some('\n'),
            '0'..='7' => {
                let mut v = e.to_digit(8).unwrap();
                for _ in 0..2 {
                    match self.peek_char() {
                        Some(d @ '0'..='7') => {
                            v = v * 8 + d.to_digit(8).unwrap();
                            self.pos += 1;
                        }
                        _ => {
                            self.reject_next();
                            break;
                        }
                    }
                }
                if v == 0 {
                    return Err(self.lex_err("nulNotAllowed", "nul character not allowed"));
                }
                if v > 0xff {
                    return Err(self
                        .lex_err("invalidOctal", format!("\\{:o} exceeds maximum allowed octal value \\377", v))
                        .with_value(ConditionValue::Int(v as i32)));
                }
                *byte_escape = true;
                out.push(v as u8);
                None
            }
            'x' => {
                let mut v = 0u32;
                let mut n = 0;
                while n < 2 {
                    match self.peek_char().and_then(|d| d.to_digit(16)) {
                        Some(d) => {
                            v = v * 16 + d;
                            self.pos += 1;
                            n += 1;
                        }
                        None => {
                            self.reject_next();
                            break;
                        }
                    }
                }
                if n == 0 {
                    return Err(self.lex_err("badHex", "'\\x' used without hex digits in character string"));
                }
                if v == 0 {
                    return Err(self.lex_err("nulNotAllowed", "nul character not allowed"));
                }
                *byte_escape = true;
                out.push(v as u8);
                None
            }
            'u' | 'U' => {
                if for_symbol {
                    let name = if e == 'u' { "u" } else { "U" };
                    // Position: the `u`/`U` itself.
                    return Err(ParseError::condition(
                        "unicodeInBackticks",
                        format!("\\{} sequences not supported inside backticks", placeholder_seq(name)),
                        self.pos - 1,
                        self.pos,
                        None,
                    ));
                }
                let max = if e == 'u' { 4 } else { 8 };
                let braced = self.peek_char() == Some('{');
                if braced {
                    self.pos += 1;
                }
                let mut v = 0u32;
                let mut n = 0;
                while n < max {
                    match self.peek_char().and_then(|d| d.to_digit(16)) {
                        Some(d) => {
                            v = v * 16 + d;
                            self.pos += 1;
                            n += 1;
                        }
                        None => {
                            self.reject_next();
                            break;
                        }
                    }
                }
                if n == 0 {
                    // The character that failed to be a digit is pushed
                    // back first; the position is the escape letter.
                    return Err(
                        self.lex_err("badUnicodeHex", format!("'\\{}' used without hex digits in character string", e))
                    );
                }
                if braced {
                    if self.peek_char() != Some('}') {
                        // GNU R reads the byte that is not `}` (xxgetc, not
                        // pushed back): it is consumed, and the error's
                        // position is after it
                        // R: gram.y:StringValue (`if (c != '}')`)
                        let at = self.pos;
                        if let Some(c) = self.peek_char() {
                            self.pos += c.len_utf8();
                        }
                        let msg = if e == 'u' {
                            // GNU R formats this with an uninitialized
                            // `(line %d)` argument; the value is not
                            // reproducible. Report the deterministic part.
                            "invalid \\u{xxxx} sequence"
                        } else {
                            "invalid \\U{xxxxxxxx} sequence"
                        };
                        let mut err = self.lex_err("invalidUnicode", msg);
                        // (one byte of the character is read: the position
                        // is the character's, the read stops after its byte)
                        if at < self.pos {
                            err.offset = at;
                            err.end = at + 1;
                        }
                        // the position after the rejected byte was read, as
                        // xxgetc leaves it: a tab advances to the next
                        // multiple of 8, a newline starts the next line at
                        // column 0; past the end, the virtual newline
                        // R: gram.y:xxgetc
                        err.fixed_line_col = Some(if at < self.bytes.len() {
                            self.source.r_line_col(at + 1)
                        } else {
                            (self.source.r_line_col(self.bytes.len()).0 + 1, 0)
                        });
                        return Err(err);
                    }
                    self.pos += 1;
                }
                if v == 0 {
                    return Err(self.lex_err("nulNotAllowed", "nul character not allowed"));
                }
                if v > 0x10FFFF {
                    let form = if braced { "\\U{xxxxxxxx}" } else { "\\Uxxxxxxxx" };
                    return Err(self
                        .lex_err("invalidUnicode", format!("invalid {} value {:6x}", form, v))
                        .with_value(ConditionValue::Int(v as i32)));
                }
                *unicode_escape = true;
                if !*use_wcs {
                    // gram.c pushes every character of the literal to wcs
                    // once a Unicode escape sets use_wcs; seed the buffer
                    // with the prefix read so far (plain text only: a
                    // byte escape would fail the mixing check at the
                    // closing quote; decode with glibc's UTF-8 rules so
                    // sequences above U+10FFFF keep their code points).
                    if !self.source.utf8_locale {
                        wide.extend(out.iter().map(|&b| if b < 0x80 { b as u32 } else { 0xFFFD }));
                    } else {
                        let mut k = 0;
                        while k < out.len() {
                            match decode_glibc_utf8(&out[k..]) {
                                MbcsDecode::Valid(wc, clen) => {
                                    wide.push(wc);
                                    k += clen;
                                }
                                _ => {
                                    wide.push(0xFFFD);
                                    k += 1;
                                }
                            }
                        }
                    }
                    out.clear();
                    *use_wcs = true;
                }
                // gram.c pushes the value as a wchar_t; surrogate pairs
                // combine (and unpaired ones warn) in wcs_to_utf8.
                wide.push(v);
                None
            }
            // (ASCII: a byte that is not was rejected above)
            other => return Err(self.unrecognized_escape(other as u8)),
        })
    }

    /// `raiseLexError("unrecognizedEscape", STRING_VALUE, ch, ...)` for the
    /// byte `b` read after a backslash: the message and the value carry
    /// that byte, which need not be UTF-8 by itself.
    // R: gram.y:StringValue
    fn unrecognized_escape(&mut self, b: u8) -> ParseError {
        let mut raw = b"'\\".to_vec();
        raw.push(b);
        raw.extend_from_slice(b"' is an unrecognized escape in character string");
        let mut e = self
            .lex_err("unrecognizedEscape", String::from_utf8_lossy(&raw).into_owned())
            .with_value(ConditionValue::Str(vec![b]));
        if !b.is_ascii() {
            e.raw_message = Some(raw.into());
        }
        e
    }

    fn operator(&mut self, start: usize) -> Result<Tok<'a>, ParseError> {
        let (b0, b1, b2) = (self.byte_at(self.pos), self.byte_at(self.pos + 1), self.byte_at(self.pos + 2));
        // Longest match first, as R's lexer does.
        let (tok, len) = match b0 {
            b'<' => match (b1, b2) {
                (b'<', b'-') => (Tok::LeftAssign("<<-"), 3),
                // `<<` without the `-` is the lexer's ERROR token
                // (`// R: gram.y:yylex`, case '<'): both `<` are consumed
                // (the second `nextchar` fails) and bison reports
                // "unexpected input" at the token's start.
                (b'<', _) => {
                    // The failed `nextchar('-')` read EOF if the buffer ends here.
                    let eof = start + 2 >= self.bytes.len();
                    self.pos = (start + 2).min(self.bytes.len());
                    return Err(ParseError { incomplete: eof, ..self.error_token(start) });
                }
                (b'-', _) => (Tok::LeftAssign("<-"), 2),
                (b'=', _) => (Tok::Cmp("<="), 2),
                _ => (Tok::Cmp("<"), 1),
            },
            b'-' => match (b1, b2) {
                (b'>', b'>') => (Tok::RightAssign("->>"), 3),
                (b'>', _) => (Tok::RightAssign("->"), 2),
                _ => (Tok::Minus, 1),
            },
            b':' => match (b1, b2) {
                (b':', b':') => (Tok::NsGet(":::"), 3),
                (b':', _) => (Tok::NsGet("::"), 2),
                (b'=', _) => (Tok::LeftAssign(":="), 2),
                _ => (Tok::Colon, 1),
            },
            b'>' if b1 == b'=' => (Tok::Cmp(">="), 2),
            b'>' => (Tok::Cmp(">"), 1),
            b'=' if b1 == b'=' => (Tok::Cmp("=="), 2),
            b'=' if b1 == b'>' => (Tok::PipeBind, 2),
            b'=' => (Tok::EqAssign, 1),
            b'!' if b1 == b'=' => (Tok::Cmp("!="), 2),
            b'!' => (Tok::Not, 1),
            b'&' if b1 == b'&' => (Tok::And2, 2),
            b'&' => (Tok::And, 1),
            b'|' if b1 == b'>' => (Tok::Pipe, 2),
            b'|' if b1 == b'|' => (Tok::Or2, 2),
            b'|' => (Tok::Or, 1),
            b'*' if b1 == b'*' => (Tok::Caret, 2),
            b'*' => (Tok::Star, 1),
            b'[' if b1 == b'[' => (Tok::LBB, 2),
            b'[' => (Tok::LBracket, 1),
            b'~' => (Tok::Tilde, 1),
            b'?' => (Tok::Question, 1),
            b'+' => (Tok::Plus, 1),
            b'/' => (Tok::Slash, 1),
            b'^' => (Tok::Caret, 1),
            b'$' => (Tok::Dollar, 1),
            b'@' => (Tok::At, 1),
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'{' => (Tok::LBrace, 1),
            b'}' => (Tok::RBrace, 1),
            b']' => (Tok::RBracket, 1),
            b',' => (Tok::Comma, 1),
            b';' => (Tok::Semi, 1),
            b'\\' => (Tok::Lambda, 1),
            b'%' => {
                // `// R: gram.y:SpecialValue`: read to the closing `%`. A
                // newline first is ungotten and returns the ERROR token
                // (with everything read so far in the parse context); end
                // of input still installs what was read as a SPECIAL token,
                // which the grammar then rejects.
                let mut i = self.pos + 1;
                loop {
                    match self.bytes.get(i) {
                        None => break,
                        Some(b'\n') => {
                            self.pos = i;
                            return Err(self.error_token(start));
                        }
                        Some(b'%') => {
                            if i - start >= 8191 {
                                self.pos = i + 1;
                                return Err(self.lex_err("bufferOverflow", "input buffer overflow"));
                            }
                            i += 1;
                            break;
                        }
                        Some(_) => {
                            if i - start >= 8191 {
                                self.pos = i + 1;
                                return Err(self.lex_err("bufferOverflow", "input buffer overflow"));
                            }
                            i += 1;
                        }
                    }
                }
                if i - start >= 8191 {
                    self.pos = i;
                    return Err(self.lex_err("bufferOverflow", "input buffer overflow"));
                }
                self.pos = i;
                return Ok(Tok::Special(&self.source.raw()[start..i]));
            }
            // a NUL is the C string's end: token() returns 0, bison's end of
            // file
            0 => return Err(self.err("unexpected end of file", start, false)),
            // a byte token() returns as itself, no token of the grammar
            // (a control character, CR): bison's undefined token
            b if b < 0x80 => return Err(self.err("unexpected invalid token", start, false)),
            _ => return Err(self.err("unexpected input", start, false)),
        };
        self.pos += len;
        Ok(tok)
    }
}

/// `"\uxxxx"`/`"\Uxxxxxxxx"` in the backtick error message.
fn placeholder_seq(name: &str) -> &str {
    if name == "u" { "uxxxx" } else { "Uxxxxxxxx" }
}

/// The hexadecimal case of `R_strtod5` (`// R: util.c:R_strtod5`). `hex` is
/// the literal after `0x`/`0X`, digits with at most one `.`, then an
/// optional `p`/`P` exponent (already validated by the scanner: at least
/// one hex digit, and the exponent, if present, has at least one digit
/// after an optional sign). The C code accumulates the mantissa in an
/// x87 `LDOUBLE` and scales by powers of two; the port keeps a 64-bit
/// significand that rounds to nearest even exactly where the 80-bit
/// accumulator would, does the scaling as exponent arithmetic (a power of
/// two never rounds in either format over the grammar's exponent range),
/// and rounds to `f64` once, as the C conversion does.
fn hex_to_f64(hex: &str) -> f64 {
    let (mantissa_text, exp_text) = match hex.find(['p', 'P']) {
        Some(i) => (&hex[..i], Some(&hex[i + 1..])),
        None => (hex, None),
    };
    // The binary exponent: optional sign, digits, the accumulated value
    // capped once it passes MAX_EXPONENT_PREFIX.
    let mut expn: i32 = 0;
    if let Some(t) = exp_text {
        let (sign, digits) = match t.strip_prefix('-') {
            Some(d) => (-1, d),
            None => (1, t.strip_prefix('+').unwrap_or(t)),
        };
        let mut n: i64 = 0;
        for d in digits.bytes() {
            n = if n < 9999 { n * 10 + (d - b'0') as i64 } else { n };
        }
        expn = sign * n.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    }
    // Mantissa: value = m * 2^scale, m a 64-bit significand. `ans = 16*ans
    // + d` adds d at the units place of an x87 80-bit accumulator: it is
    // exact while the integer fits 64 bits; the first append past that
    // rounds to nearest even (the digit still has nibble weight then);
    // after that the accumulator's exponent is nonzero and every further
    // digit is below half an ulp, so it is dropped without a trace.
    let mut m: u64 = 0;
    let mut scale: i32 = 0;
    let mut exph: i32 = -1; // -1: no `.` yet; else 4 per fractional digit
    for c in mantissa_text.bytes() {
        if c == b'.' {
            exph = 0;
            continue;
        }
        let d = (c as char).to_digit(16).unwrap() as u128;
        let bl = 64 - m.leading_zeros() as i32;
        if scale == 0 && bl <= 60 {
            m = (m << 4) | d as u64;
        } else if scale == 0 {
            // bl(m) in 61..=64: (bl + 4) - 64 bits must go.
            let shift = (bl - 60) as u32;
            let v = ((m as u128) << 4) | d;
            let rem = v & ((1u128 << shift) - 1);
            let half = 1u128 << (shift - 1);
            let mut hi = v >> shift;
            if rem > half || (rem == half && (hi & 1) == 1) {
                hi += 1;
            }
            if hi >> 64 != 0 {
                hi >>= 1;
                scale += 1;
            }
            m = hi as u64;
            scale += shift as i32;
        } else {
            scale += 4;
        }
        if exph >= 0 {
            exph += 4;
        }
    }
    // Scaling (`if (ans != 0.0)`): `fac` is a long double built from a
    // `double p2 = 2.0` that is squared by repeated multiplication, so
    // powers beyond 2^1024 have already overflowed `p2` to infinity — a
    // division by such a `fac` underflows to 0 and a multiplication
    // overflows to Inf, whatever the true value (that is R's behavior,
    // and the spec).
    if m != 0 {
        if exph > 0 {
            if expn - exph < -122 {
                // PR#17199: divide by 2^exph now, keep expn.
                if exph >= 1024 {
                    return 0.0;
                }
                scale -= exph;
            } else {
                expn -= exph;
            }
        }
        if expn >= 1024 {
            return f64::INFINITY;
        }
        if expn <= -1024 {
            return 0.0;
        }
        scale += expn;
    }
    ld_to_f64(m, scale)
}

/// Round `m * 2^e` (m's bits the significand, as an x87 80-bit value) to
/// `f64` in one round-to-nearest-even step: 53 significant bits in the
/// normal range, the `2^-1074` grid below it, infinity past `2^1024`.
fn ld_to_f64(m: u64, e: i32) -> f64 {
    if m == 0 {
        return 0.0;
    }
    let bl = 64 - m.leading_zeros() as i32;
    let e2 = e + bl - 1; // floor(log2(value))
    if e2 >= -1022 {
        if e2 > 1024 {
            // Whole binade beyond the largest double.
            return f64::INFINITY;
        }
        let drop = bl - 53;
        let q: u64 = if drop <= 0 {
            m
        } else {
            let rem = m & ((1u64 << drop) - 1);
            let half = 1u64 << (drop - 1);
            let q = m >> drop;
            if rem > half || (rem == half && (q & 1) == 1) { q + 1 } else { q }
        };
        // value = q * 2^(e + drop) (with drop = 0 when nothing was
        // dropped); q rounds up to 2^53 at most, which overflows to
        // infinity exactly when the value would.
        (q as f64) * pow2_exact(e + drop.max(0))
    } else {
        if e2 < -1075 {
            return 0.0;
        }
        // Subnormal: round value/2^-1074 = m * 2^(e+1074) to an integer,
        // ties to even.
        // Subnormal: round value/2^-1074 = m * 2^(e+1074) to an integer,
        // ties to even. The shift can go either way (the PR#17199 path
        // can leave e far below -1074), so compute in u128.
        let s = e + 1074;
        let v = m as u128;
        let k: u64 = (if s >= 0 {
            v << s.min(64)
        } else {
            let d = (-s) as u32;
            let rem = v & ((1u128 << d) - 1);
            let half = 1u128 << (d - 1);
            let k = v >> d;
            if rem > half || (rem == half && (k & 1) == 1) { k + 1 } else { k }
        }) as u64;
        (k as f64) * f64::from_bits(1) // 2^-1074
    }
}

/// 2^k for k in [-1074, 1023], exact.
fn pow2_exact(k: i32) -> f64 {
    if k >= -1022 {
        f64::from_bits(((k + 1023) as u64) << 52)
    } else {
        f64::from_bits(1) * f64::from_bits(((k + 1074 + 1023) as u64) << 52)
    }
}

/// An x87 80-bit floating-point number, positive or zero, for
/// `R_strtod5`'s `LDOUBLE` arithmetic (`// R: util.c:R_strtod5`, the
/// decimal case). Every operation rounds to a 64-bit significand with
/// round-to-nearest-even, gradual underflow and saturating overflow, as
/// the 80-bit format does; only the final conversion to `f64` rounds to
/// 53 bits. The double rounding is observable — 17-digit literals can
/// come out 1 ulp away from a correctly-rounded parse — so exactness
/// here is what makes robigo's trees match GNU R's.
#[derive(Clone, Copy)]
struct LD {
    m: u128, // value = m * 2^e; m == 0 is zero
    e: i32,
}

impl LD {
    fn zero() -> LD {
        LD { m: 0, e: 0 }
    }
    fn small(x: u64) -> LD {
        LD { m: x as u128, e: 0 }
    }
    fn is_inf(&self) -> bool {
        self.e >= LD_INF_E
    }
}

const LD_INF_E: i32 = 1 << 24;

/// Round `m * 2^e` to the 80-bit format.
fn ld_norm(m: u128, mut e: i32) -> LD {
    if m == 0 {
        return LD::zero();
    }
    let bl = 128 - m.leading_zeros() as i32;
    let e2 = e + bl - 1;
    if e2 > 16383 {
        return LD { m: 1, e: LD_INF_E };
    }
    if e2 < -16445 {
        return LD::zero();
    }
    // 64 significand bits above the subnormal boundary, fewer below it.
    let keep = if e2 >= -16382 { 64 } else { e2 + 16446 };
    let drop = bl - keep;
    if drop <= 0 {
        return LD { m, e };
    }
    let rem = m & ((1u128 << drop) - 1);
    let half = 1u128 << (drop - 1);
    let mut q = m >> drop;
    if rem > half || (rem == half && (q & 1) == 1) {
        q += 1;
    }
    e += drop;
    if 128 - q.leading_zeros() as i32 > keep {
        q >>= 1;
        e += 1;
    }
    LD { m: q, e }
}

fn ld_mul(a: LD, b: LD) -> LD {
    if a.is_inf() || b.is_inf() {
        // 0 * inf cannot arise in R_strtod5 (the ans != 0 guard).
        return LD { m: 1, e: LD_INF_E };
    }
    if a.m == 0 || b.m == 0 {
        return LD::zero();
    }
    ld_norm(a.m * b.m, a.e + b.e)
}

/// `a / b`, correctly rounded to 64 significand bits.
fn ld_div(a: LD, b: LD) -> LD {
    if a.is_inf() {
        return a;
    }
    if b.is_inf() || a.m == 0 {
        return LD::zero();
    }
    debug_assert!(b.m != 0);
    // Normalize both mantissas into [2^63, 2^64).
    let sa = 64 - (128 - a.m.leading_zeros() as i32);
    let ma = a.m << sa;
    let ea = a.e - sa;
    let sb = 64 - (128 - b.m.leading_zeros() as i32);
    let mb = b.m << sb;
    let eb = b.e - sb;
    // quotient = (ma / mb) * 2^(ea - eb); compute 65 bits plus remainder.
    let num = ma << 64;
    let q1 = num / mb;
    let rem = num % mb;
    let (mut q, mut e) = if q1 >> 64 != 0 {
        // quotient in [1, 2): round quotient * 2^63 to an integer.
        let mut q = q1 >> 1;
        if q1 & 1 == 1 && (rem != 0 || q & 1 == 1) {
            q += 1;
        }
        (q, ea - eb - 63)
    } else {
        // quotient in [1/2, 1): round quotient * 2^64 to an integer.
        let mut q = q1;
        if 2 * rem > mb || (2 * rem == mb && q & 1 == 1) {
            q += 1;
        }
        (q, ea - eb - 64)
    };
    if 128 - q.leading_zeros() as i32 > 64 {
        q >>= 1;
        e += 1;
    }
    // q is already rounded to 64 bits; ld_norm only adds the format's
    // overflow/underflow saturation.
    ld_norm(q, e)
}

/// `a + d` for a digit `d`: the accumulator `ans = 10*ans + digit` adds
/// the digit at the units place, so it is lost to rounding once the
/// ulp exceeds twice the digit (no tie is possible then).
fn ld_add_digit(a: LD, d: u32) -> LD {
    if a.m == 0 {
        return LD::small(d as u64);
    }
    let bl = 128 - a.m.leading_zeros() as i32;
    if a.e + bl - 64 >= 5 {
        // half-ulp = 2^(e+bl-65) >= 16 > 9 >= d.
        return a;
    }
    // The sum is an integer of at most 69 bits; round it as the 80-bit
    // add would.
    debug_assert!(a.e >= 0 && a.e <= 4);
    ld_norm((a.m << a.e) + d as u128, 0)
}

/// The decimal case of `R_strtod5`: `text` is digits with at most one
/// `.`, then an optional `e`/`E` exponent (both already validated by the
/// scanner; no sign, no `0x` prefix — R's parser handles those).
///
/// The common shape goes through an integer fast path (`// R:
/// util.c:R_strtod5`, the decimal tail): with at most 19 digits the
/// `LDOUBLE` accumulator is exact (integers below 2^64), and for a
/// resulting decimal exponent in -22..=0 the single division by the
/// exact power of ten, or in 0..=22 the single multiplication (when the
/// product fits 128 bits), plus the one rounding to `f64`, are all
/// reproduced exactly with integer arithmetic — `10^k`'s odd part is
/// `5^k < 2^52`, so those powers are exact in the 64-bit significand,
/// and the C code performs exactly one rounding at each step. Anything
/// else (more digits, extreme exponents, the underflow prescale) takes
/// the long-double emulation below, which follows the C code op by op.
fn decimal_to_f64(text: &str) -> f64 {
    /// 10^0 .. 10^22, the powers that are exact in a 64-bit significand.
    #[rustfmt::skip]
    const POW10: [u128; 23] = [
        1, 10, 100, 1_000, 10_000, 100_000, 1_000_000, 10_000_000, 100_000_000,
        1_000_000_000, 10_000_000_000, 100_000_000_000, 1_000_000_000_000,
        10_000_000_000_000, 100_000_000_000_000, 1_000_000_000_000_000,
        10_000_000_000_000_000, 100_000_000_000_000_000, 1_000_000_000_000_000_000,
        10_000_000_000_000_000_000, 100_000_000_000_000_000_000,
        1_000_000_000_000_000_000_000, 10_000_000_000_000_000_000_000,
    ];
    const M_LIMIT: u128 = 9_999_999_999_999_999_999; // largest 19-digit value, below 2^64

    let bytes = text.as_bytes();
    let mut i = 0;
    let mut m: u128 = 0;
    let mut expn: i32 = 0;
    let mut fast = true;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        m = m * 10 + (bytes[i] - b'0') as u128;
        i += 1;
        if m > M_LIMIT {
            fast = false; // the 80-bit accumulation would round here
            break;
        }
    }
    if fast && i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            m = m * 10 + (bytes[i] - b'0') as u128;
            expn -= 1;
            i += 1;
            if m > M_LIMIT {
                fast = false;
                break;
            }
        }
    }
    if fast && i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let sign = match bytes.get(i) {
            Some(b'-') => {
                i += 1;
                -1
            }
            Some(b'+') => {
                i += 1;
                1
            }
            _ => 1,
        };
        let mut v: i64 = 0;
        let mut ndig = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            v = v * 10 + (bytes[i] - b'0') as i64;
            ndig += 1;
            i += 1;
            if ndig > 4 {
                // The slow path caps the accumulated exponent like the C
                // code (`MAX_EXPONENT_PREFIX`); stay out of that regime.
                fast = false;
                break;
            }
        }
        if fast && (ndig == 0 || v > 9999) {
            fast = false;
        } else if fast {
            expn += sign * v as i32;
        }
    }
    if i != bytes.len() {
        fast = false; // trailing garbage: not a plain decimal after all
    }
    if fast && (-22..=22).contains(&expn) {
        if m == 0 {
            return 0.0;
        }
        if expn >= 0 {
            let p = POW10[expn as usize];
            if 128 - m.leading_zeros() + (128 - p.leading_zeros()) <= 128 {
                // exact product, then the two roundings of the C code:
                // one to the 64-bit significand, one to `double`.
                let ld = ld_norm(m * p, 0);
                return ld_to_f64(ld.m as u64, ld.e);
            }
        } else {
            // `ans /= fac` with fac = 10^|expn| exact: one correctly
            // rounded 64-bit division. `ld_norm` restates the power with
            // a sub-2^64 significand (exact; the odd part is 5^k < 2^52).
            let fac = ld_norm(POW10[(-expn) as usize], 0);
            let q = ld_div(ld_norm(m, 0), fac);
            return ld_to_f64(q.m as u64, q.e);
        }
    }
    decimal_to_f64_slow(text)
}

/// The digit-at-a-time long-double emulation of `R_strtod5`'s decimal
/// tail, for the literals the fast path above declines.
fn decimal_to_f64_slow(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut ans = LD::zero();
    let mut ndigits = 0usize;
    let mut expn: i32 = 0;
    let ten = LD::small(10);
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        ans = ld_add_digit(ld_mul(ans, ten), (bytes[i] - b'0') as u32);
        ndigits += 1;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            ans = ld_add_digit(ld_mul(ans, ten), (bytes[i] - b'0') as u32);
            ndigits += 1;
            expn -= 1;
            i += 1;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let sign = match bytes.get(i) {
            Some(b'-') => {
                i += 1;
                -1
            }
            Some(b'+') => {
                i += 1;
                1
            }
            _ => 1,
        };
        let mut v: i64 = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            v = if v < 9999 { v * 10 + (bytes[i] - b'0') as i64 } else { v };
            i += 1;
        }
        expn += sign * v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    }
    // "avoid unnecessary underflow for large negative exponents"
    if expn + (ndigits as i32) < -300 {
        for _ in 0..ndigits {
            ans = ld_div(ans, ten);
        }
        expn += ndigits as i32;
    }
    let mut p10 = ten;
    let mut fac = LD::small(1);
    if expn < -307 {
        // use underflow, not overflow
        let mut n = -expn;
        while n != 0 {
            if n & 1 == 1 {
                fac = ld_div(fac, p10);
            }
            n >>= 1;
            p10 = ld_mul(p10, p10);
        }
        ans = ld_mul(ans, fac);
    } else if expn < 0 {
        // positive powers are exact (in the 64-bit significand)
        let mut n = -expn;
        while n != 0 {
            if n & 1 == 1 {
                fac = ld_mul(fac, p10);
            }
            n >>= 1;
            p10 = ld_mul(p10, p10);
        }
        ans = ld_div(ans, fac);
    } else if ans.m != 0 {
        let mut n = expn;
        while n != 0 {
            if n & 1 == 1 {
                fac = ld_mul(fac, p10);
            }
            n >>= 1;
            p10 = ld_mul(p10, p10);
        }
        ans = ld_mul(ans, fac);
    }
    // (double) ans; the explicit `ans > DBL_MAX` check of the C code
    // gives the same infinity, values at the rounding boundary included.
    ld_to_f64(ans.m as u64, ans.e)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The integer fast path of `decimal_to_f64` must be bit-identical to
    /// the long-double emulation on everything it accepts: random digits,
    /// points and exponents in and around the accepted ranges, plus
    /// boundary shapes (19 digits, the 2^64 edge, e+/-22, trailing and
    /// leading zeros).
    #[test]
    fn decimal_fast_path_matches_slow() {
        let mut seed = 0x243f_6a88_85a3_08d3u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut cases: Vec<String> = Vec::new();
        for _ in 0..200_000 {
            let ndigits = 1 + (next() % 19) as usize;
            let mut s = String::new();
            if next() & 1 == 0 {
                for _ in 0..(next() % 3) {
                    s.push('0');
                }
            }
            for k in 0..ndigits {
                if k == 0 && next() % 20 == 0 {
                    s.push('0'); // long zero runs
                } else {
                    s.push((b'0' + (next() % 10) as u8) as char);
                }
            }
            if next() & 1 == 0 {
                let point = 1 + (next() % s.len() as u64) as usize;
                s.insert(point.min(s.len()), '.');
            }
            if next() & 1 == 0 {
                let e = (next() % 40) as i32 - 20;
                s.push('e');
                if e < 0 {
                    s.push('-');
                } else if e > 0 && next() & 1 == 0 {
                    s.push('+');
                }
                s.push_str(&e.unsigned_abs().to_string());
            }
            cases.push(s);
        }
        // Exact boundaries the random loop is unlikely to hit.
        for s in [
            "9999999999999999999",
            "10000000000000000000",
            "99999999999999999999",
            "0.0000000000000000001",
            "1e22",
            "1e-22",
            "1234567890123456789e22",
            "999999999999999999e3",
            "0e0",
            "0.000e-22",
            "1234.e5",
            ".5e-1",
        ] {
            cases.push(s.to_string());
        }
        for s in &cases {
            let fast = decimal_to_f64(s);
            let slow = decimal_to_f64_slow(s);
            assert_eq!(
                fast.to_bits(),
                slow.to_bits(),
                "literal {:?}: fast {:e} ({:#x}) vs slow {:e} ({:#x})",
                s,
                fast,
                fast.to_bits(),
                slow,
                slow.to_bits()
            );
        }
    }

    #[test]
    fn decimal_fast_path_boundaries() {
        // These must equal the slow path AND the values GNU R produces
        // (pinned in tests/parse/literals.R; a few double-rounding
        // classics are checked here directly).
        assert_eq!(
            decimal_to_f64("0.76077021908142894").to_bits(),
            decimal_to_f64_slow("0.76077021908142894").to_bits()
        );
        assert_eq!(
            decimal_to_f64("2.2250738585072011e-308").to_bits(),
            decimal_to_f64_slow("2.2250738585072011e-308").to_bits()
        );
    }
}

#[cfg(test)]
mod valid_name_tests {
    use super::is_valid_name;

    #[test]
    fn valid_names() {
        for n in ["a", "a.b", ".a", "a_1", "..x", "TRUE_", "...", "..1", "été", "日本"] {
            assert!(is_valid_name(n), "{n}");
        }
        for n in ["", "_a", ".1", "1a", "if", "TRUE", "NA_complex_", "a b", "+", "a`b", "a\nb"] {
            assert!(!is_valid_name(n), "{n}");
        }
    }
}
