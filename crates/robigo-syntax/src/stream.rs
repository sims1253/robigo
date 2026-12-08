//! Incremental, token-by-token streaming driver for [`crate::parser::Parser`].
//!
//! Pulls bytes one at a time through a caller-supplied callback (matching GNU
//! R's `gram.y:R_ParseConn` / `con_getc`), delivering lexer warnings
//! immediately at the token that raised them and stopping at the exact byte
//! where `n` statements finish, EOF is reached, or the first lexical/syntax
//! error occurs — never reading past that point and never buffering unread
//! bytes back onto the connection.

use crate::arena::Arena;
use crate::ast::{ErrorStyle, ParseError, Span};
use crate::lexer::{Lexer, MbcsDecode, Tok, Token, decode_glibc_utf8, is_bidi_control, is_unicode_blank};
use crate::parser::{Parser, TokenFeeder};
use crate::{Source, lexable};

/// GNU R's `yytext[MAXELTSIZE]` payload limit (`sizeof(yytext) - 1 = 8191`,
/// leaving room for the trailing NUL; `R: gram.y:580, 2453`).
const MAX_YYTEXT: usize = 8191;

/// Events emitted by [`stream_program_n`] to its caller.
pub enum StreamEvent<'a> {
    /// Request the next byte from the connection (`None` at EOF).
    Getc,
    /// Deliver a lexer warning immediately at the token that raised it.
    Warn(&'a str),
}

/// Pull bytes via `event(StreamEvent::Getc)` one token at a time while driving
/// [`Parser::program_n`] for up to `n` statements, delivering lexer warnings
/// immediately via `event(StreamEvent::Warn(msg))`, and stopping at the exact
/// byte where `n` statements finish, EOF is reached, or the first
/// lexical/syntax error occurs.
///
/// Returns `(bytes_read, hit_eof)`, or `Err(e)` if `event` itself fails.
// R: gram.y:R_ParseConn, con_getc
pub fn stream_program_n<E>(
    arena: &Arena,
    n: usize,
    known_utf8: bool,
    utf8_locale: bool,
    stack_ok: &dyn Fn() -> bool,
    event: &mut dyn FnMut(StreamEvent<'_>) -> Result<Option<u8>, E>,
) -> Result<(Vec<u8>, bool), E> {
    if n == 0 {
        return Ok((Vec::new(), false));
    }
    let mut feeder =
        ByteFeeder { event, err: None, buf: Vec::new(), unget: Vec::new(), eof: false, known_utf8, utf8_locale };
    {
        let mut p = Parser::new_streaming(arena, known_utf8, stack_ok, &mut feeder);
        let _ = p.program_n(n);
    }
    if let Some(e) = feeder.err {
        return Err(e);
    }
    Ok((feeder.buf, feeder.eof))
}

struct ByteFeeder<'g, E> {
    event: &'g mut dyn FnMut(StreamEvent<'_>) -> Result<Option<u8>, E>,
    err: Option<E>,
    buf: Vec<u8>,
    unget: Vec<u8>,
    eof: bool,
    known_utf8: bool,
    utf8_locale: bool,
}

impl<E> ByteFeeder<'_, E> {
    #[inline]
    fn getc_byte(&mut self) -> Result<Option<u8>, ParseError> {
        if let Some(b) = self.unget.pop() {
            return Ok(Some(b));
        }
        if self.eof {
            return Ok(None);
        }
        match (self.event)(StreamEvent::Getc) {
            Ok(Some(b)) => {
                self.buf.push(b);
                Ok(Some(b))
            }
            Ok(None) => {
                self.eof = true;
                Ok(None)
            }
            Err(e) => {
                self.err = Some(e);
                Err(ParseError::new("", 0, 0))
            }
        }
    }

    #[inline]
    fn unget_byte(&mut self, b: u8) {
        self.unget.push(b);
    }

    #[inline]
    fn cur_offset(&self) -> usize {
        self.buf.len().saturating_sub(self.unget.len())
    }

    fn lex_single<'a>(&mut self, arena: &'a Arena, tok_bytes: &[u8], start: usize) -> Result<Token<'a>, ParseError> {
        let end = start.saturating_add(tok_bytes.len());
        let span = Span::new(start, end);
        let raw = arena.bytes(tok_bytes);
        let text_cow = lexable(raw);
        let text = arena.str(&text_cow);
        let src = Source::new(text, raw).known_to_be_utf8(self.known_utf8).utf8_locale(self.utf8_locale);
        match Lexer::new(src).lex() {
            Ok(lexed) => {
                for w in &lexed.warnings {
                    if let Err(e) = (self.event)(StreamEvent::Warn(&w.message)) {
                        self.err = Some(e);
                        return Err(ParseError::new("", 0, 0));
                    }
                }
                Ok(match lexed.toks.into_iter().next() {
                    Some(mut t) => {
                        t.span = Span::new(
                            start.saturating_add(t.span.start as usize),
                            start.saturating_add(t.span.end as usize),
                        );
                        t
                    }
                    None => Token { tok: Tok::Eof, span },
                })
            }
            Err(e) => Ok(Token { tok: Tok::Invalid(Box::new(e)), span }),
        }
    }

    fn invalid_tok<'a>(&self, start: usize, cond: bool) -> Token<'a> {
        let end = self.cur_offset();
        let mut e = ParseError::new("", start, end);
        if cond {
            e.style = ErrorStyle::Condition;
        }
        Token { tok: Tok::Invalid(Box::new(e)), span: Span::new(start, end) }
    }

    fn read_raw_string<'a>(
        &mut self,
        arena: &'a Arena,
        start: usize,
        r_byte: u8,
        quote: u8,
    ) -> Result<Token<'a>, ParseError> {
        let mut tok = vec![r_byte, quote];
        let mut dashes = 0usize;
        let delim = loop {
            match self.getc_byte()? {
                Some(b'-') => {
                    tok.push(b'-');
                    dashes += 1;
                }
                other => break other,
            }
        };
        let Some(d) = delim else {
            return Ok(self.invalid_tok(start, true));
        };
        tok.push(d);
        let close = match d {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'|' => b'|',
            _ => return Ok(self.invalid_tok(start, true)),
        };
        // Match `close`, `dashes` x `'-'`, `quote` with zero lookahead past `quote`.
        let mut stage = 0usize;
        let mut has_nul = false;
        loop {
            let Some(b) = self.getc_byte()? else {
                return Ok(self.invalid_tok(start, false));
            };
            if b == 0 {
                has_nul = true;
            }
            if b >= 0x80 && self.utf8_locale {
                let (bytes, _) = self.read_utf8_char(b)?;
                tok.extend_from_slice(&bytes);
                match decode_glibc_utf8(&bytes) {
                    MbcsDecode::Invalid(_) => return Ok(self.invalid_tok(start, true)),
                    MbcsDecode::Valid(cp, _) if is_bidi_control(cp) => return Ok(self.invalid_tok(start, true)),
                    _ => {}
                }
                stage = 0;
                continue;
            }
            tok.push(b);
            if stage == 0 {
                if b == close {
                    stage = 1;
                }
            } else if stage <= dashes {
                if b == b'-' {
                    stage += 1;
                } else if b == close {
                    stage = 1;
                } else {
                    stage = 0;
                }
            } else if b == quote {
                break;
            } else if b == close {
                stage = 1;
            } else {
                stage = 0;
            }
        }
        if has_nul {
            return Ok(self.invalid_tok(start, true));
        }
        self.lex_single(arena, &tok, start)
    }

    // R: gram.y:StringValue
    fn read_quoted<'a>(&mut self, arena: &'a Arena, start: usize, quote: u8) -> Result<Token<'a>, ParseError> {
        let mut tok = vec![quote];
        let mut has_nul = false;
        let mut has_unicode_esc = false;
        let mut has_escape = false;
        let mut closed = false;
        loop {
            let Some(b) = self.getc_byte()? else {
                break;
            };
            if b == 0 {
                has_nul = true;
            }
            if b >= 0x80 && self.utf8_locale {
                let (bytes, _) = self.read_utf8_char(b)?;
                tok.extend_from_slice(&bytes);
                match decode_glibc_utf8(&bytes) {
                    MbcsDecode::Invalid(_) => return Ok(self.invalid_tok(start, true)),
                    MbcsDecode::Valid(cp, _) if is_bidi_control(cp) => return Ok(self.invalid_tok(start, true)),
                    _ => {}
                }
                continue;
            }
            tok.push(b);
            if b == quote {
                if (has_nul && quote != b'`' && !has_unicode_esc)
                    || (quote == b'`' && (tok.len() == 2 || tok.get(1) == Some(&0)))
                {
                    return Ok(self.invalid_tok(start, true));
                }
                closed = true;
                break;
            }
            if b == b'\\' {
                has_escape = true;
                let Some(esc) = self.getc_byte()? else {
                    break;
                };
                tok.push(esc);
                match esc {
                    b'n' | b'r' | b't' | b'b' | b'a' | b'f' | b'v' | b'\\' | b'\'' | b'"' | b'`' | b' ' | b'\n' => {}
                    b'0'..=b'7' => {
                        let mut val = (esc - b'0') as u32;
                        for _ in 0..2 {
                            match self.getc_byte()? {
                                Some(d @ b'0'..=b'7') => {
                                    tok.push(d);
                                    val = val * 8 + (d - b'0') as u32;
                                }
                                Some(other) => {
                                    self.unget_byte(other);
                                    break;
                                }
                                None => break,
                            }
                        }
                        if val == 0 || val > 0o377 {
                            return Ok(self.invalid_tok(start, true));
                        }
                    }
                    b'x' => {
                        let mut n = 0;
                        let mut val = 0u32;
                        for _ in 0..2 {
                            match self.getc_byte()? {
                                Some(d) if d.is_ascii_hexdigit() => {
                                    tok.push(d);
                                    val = val * 16 + (d as char).to_digit(16).unwrap_or(0);
                                    n += 1;
                                }
                                Some(other) => {
                                    self.unget_byte(other);
                                    break;
                                }
                                None => break,
                            }
                        }
                        if n == 0 || val == 0 {
                            return Ok(self.invalid_tok(start, true));
                        }
                    }
                    b'u' | b'U' => {
                        // Backtick symbols forbid `\u` / `\U` escapes (R: gram.y:StringValue).
                        if quote == b'`' {
                            return Ok(self.invalid_tok(start, true));
                        }
                        has_unicode_esc = true;
                        let max_digits = if esc == b'u' { 4 } else { 8 };
                        let Some(first_u) = self.getc_byte()? else {
                            return Ok(self.invalid_tok(start, true));
                        };
                        tok.push(first_u);
                        if first_u == b'{' {
                            let mut n = 0;
                            let mut val = 0u32;
                            loop {
                                let Some(d) = self.getc_byte()? else {
                                    return Ok(self.invalid_tok(start, true));
                                };
                                tok.push(d);
                                if d == b'}' {
                                    break;
                                }
                                if !d.is_ascii_hexdigit() || n >= max_digits {
                                    return Ok(self.invalid_tok(start, true));
                                }
                                val = val * 16 + (d as char).to_digit(16).unwrap_or(0);
                                n += 1;
                            }
                            if n == 0 || val == 0 || val > 0x10_FFFF {
                                return Ok(self.invalid_tok(start, true));
                            }
                        } else if first_u.is_ascii_hexdigit() {
                            let mut val = (first_u as char).to_digit(16).unwrap_or(0);
                            for _ in 1..max_digits {
                                match self.getc_byte()? {
                                    Some(d) if d.is_ascii_hexdigit() => {
                                        tok.push(d);
                                        val = val * 16 + (d as char).to_digit(16).unwrap_or(0);
                                    }
                                    Some(other) => {
                                        self.unget_byte(other);
                                        break;
                                    }
                                    None => break,
                                }
                            }
                            if val == 0 || val > 0x10_FFFF {
                                return Ok(self.invalid_tok(start, true));
                            }
                        } else {
                            return Ok(self.invalid_tok(start, true));
                        }
                    }
                    _ => return Ok(self.invalid_tok(start, true)),
                }
            }
        }
        if closed && !has_escape && !has_nul {
            let span = Span::new(start, self.cur_offset());
            let inner = tok[1..tok.len() - 1].to_vec();
            let t = if quote == b'`' {
                Tok::Sym(crate::lexer::SymStr::Own(inner))
            } else {
                Tok::Str(crate::lexer::StrTok::own(inner, false))
            };
            return Ok(Token { tok: t, span });
        }
        self.lex_single(arena, &tok, start)
    }

    fn read_special<'a>(&mut self, arena: &'a Arena, start: usize) -> Result<Token<'a>, ParseError> {
        let mut tok = vec![b'%'];
        loop {
            match self.getc_byte()? {
                Some(b'\n') => {
                    return Ok(self.invalid_tok(start, false));
                }
                Some(b'%') => {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(b'%');
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    break;
                }
                Some(b) => {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(b);
                }
                None => {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    return Ok(self.invalid_tok(start, false));
                }
            }
        }
        self.lex_single(arena, &tok, start)
    }

    // R: gram.y:NumericValue
    fn read_number<'a>(
        &mut self,
        arena: &'a Arena,
        start: usize,
        first: u8,
        second: Option<u8>,
        in_line_directive: bool,
    ) -> Result<Token<'a>, ParseError> {
        let mut tok = vec![first];
        let mut seendot = u8::from(first == b'.');
        let mut seenexp = false;
        let mut last = first;
        if let Some(s) = second {
            tok.push(s);
            last = s;
        }
        loop {
            if tok.len() > MAX_YYTEXT {
                return Ok(self.invalid_tok(start, true));
            }
            let Some(c) = self.getc_byte()? else {
                if tok.len() >= MAX_YYTEXT {
                    return Ok(self.invalid_tok(start, true));
                }
                return self.lex_single(arena, &tok, start);
            };
            if !(c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'x' | b'X' | b'L')) {
                if c == b'i' {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(b'i');
                } else {
                    self.unget_byte(c);
                }
                if tok.len() >= MAX_YYTEXT {
                    return Ok(self.invalid_tok(start, true));
                }
                return self.lex_single(arena, &tok, start);
            }
            if c == b'L' {
                if tok.len() >= MAX_YYTEXT {
                    return Ok(self.invalid_tok(start, true));
                }
                tok.push(b'L');
                break;
            }
            if (c == b'x' || c == b'X') && tok.len() == 1 && last == b'0' {
                tok.push(c);
                let mut hex_dot = false;
                let mut hex_nd = 0usize;
                loop {
                    if tok.len() > MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    let Some(h) = self.getc_byte()? else {
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        return self.lex_single(arena, &tok, start);
                    };
                    if h.is_ascii_hexdigit() {
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        hex_nd += 1;
                        tok.push(h);
                    } else if h == b'.' {
                        if hex_dot {
                            return Ok(self.invalid_tok(start, false));
                        }
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        hex_dot = true;
                        hex_nd += 1;
                        tok.push(h);
                    } else if h == b'p' || h == b'P' {
                        if hex_nd == 0 {
                            tok.push(h);
                            return Ok(self.invalid_tok(start, false));
                        }
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        tok.push(h);
                        let Some(d) = self.getc_byte()? else {
                            return Ok(self.invalid_tok(start, false));
                        };
                        if !d.is_ascii_digit() && d != b'+' && d != b'-' {
                            if !in_line_directive && d >= 0x80 && self.utf8_locale {
                                let (bytes, _) = self.read_utf8_char(d)?;
                                tok.extend_from_slice(&bytes);
                            }
                            return Ok(self.invalid_tok(start, false));
                        }
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        tok.push(d);
                        if d == b'+' || d == b'-' {
                            let Some(d2) = self.getc_byte()? else {
                                return Ok(self.invalid_tok(start, false));
                            };
                            if !d2.is_ascii_digit() {
                                if !in_line_directive && d2 >= 0x80 && self.utf8_locale {
                                    let (bytes, _) = self.read_utf8_char(d2)?;
                                    tok.extend_from_slice(&bytes);
                                }
                                return Ok(self.invalid_tok(start, false));
                            }
                            if tok.len() >= MAX_YYTEXT {
                                return Ok(self.invalid_tok(start, true));
                            }
                            tok.push(d2);
                        }
                        loop {
                            if tok.len() > MAX_YYTEXT {
                                return Ok(self.invalid_tok(start, true));
                            }
                            let Some(d3) = self.getc_byte()? else {
                                if tok.len() >= MAX_YYTEXT {
                                    return Ok(self.invalid_tok(start, true));
                                }
                                return self.lex_single(arena, &tok, start);
                            };
                            if d3.is_ascii_digit() {
                                if tok.len() >= MAX_YYTEXT {
                                    return Ok(self.invalid_tok(start, true));
                                }
                                tok.push(d3);
                            } else if d3 == b'L' || d3 == b'i' {
                                if tok.len() >= MAX_YYTEXT {
                                    return Ok(self.invalid_tok(start, true));
                                }
                                tok.push(d3);
                                return self.lex_single(arena, &tok, start);
                            } else {
                                self.unget_byte(d3);
                                if tok.len() >= MAX_YYTEXT {
                                    return Ok(self.invalid_tok(start, true));
                                }
                                return self.lex_single(arena, &tok, start);
                            }
                        }
                    } else if hex_nd == 0 {
                        if !in_line_directive && h >= 0x80 {
                            let (bytes, _) = self.read_utf8_char(h)?;
                            tok.extend_from_slice(&bytes);
                        }
                        return Ok(self.invalid_tok(start, false));
                    } else if h == b'L' || h == b'i' {
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        tok.push(h);
                        return self.lex_single(arena, &tok, start);
                    } else {
                        self.unget_byte(h);
                        if tok.len() >= MAX_YYTEXT {
                            return Ok(self.invalid_tok(start, true));
                        }
                        return self.lex_single(arena, &tok, start);
                    }
                }
            }
            if c == b'x' || c == b'X' {
                self.unget_byte(c);
                if tok.len() >= MAX_YYTEXT {
                    return Ok(self.invalid_tok(start, true));
                }
                return self.lex_single(arena, &tok, start);
            }
            if c == b'e' || c == b'E' {
                if seenexp {
                    self.unget_byte(c);
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    return self.lex_single(arena, &tok, start);
                }
                if tok.len() >= MAX_YYTEXT {
                    return Ok(self.invalid_tok(start, true));
                }
                seenexp = true;
                seendot = if seendot == 1 { 1 } else { 2 };
                tok.push(c);
                let Some(d) = self.getc_byte()? else {
                    return Ok(self.invalid_tok(start, false));
                };
                if d >= 0x80 {
                    if !in_line_directive {
                        let (bytes, _) = self.read_utf8_char(d)?;
                        tok.extend_from_slice(&bytes);
                    }
                    return Ok(self.invalid_tok(start, false));
                }
                if d == b'+' || d == b'-' {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(d);
                    let Some(d2) = self.getc_byte()? else {
                        return Ok(self.invalid_tok(start, false));
                    };
                    if d2 >= 0x80 {
                        if !in_line_directive {
                            let (bytes, _) = self.read_utf8_char(d2)?;
                            tok.extend_from_slice(&bytes);
                        }
                        return Ok(self.invalid_tok(start, false));
                    }
                    if !d2.is_ascii_digit() {
                        return Ok(self.invalid_tok(start, false));
                    }
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(d2);
                    last = d2;
                } else if d.is_ascii_digit() {
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    tok.push(d);
                    last = d;
                } else {
                    return Ok(self.invalid_tok(start, false));
                }
                continue;
            }
            if c == b'.' {
                if seendot > 0 {
                    self.unget_byte(c);
                    if tok.len() >= MAX_YYTEXT {
                        return Ok(self.invalid_tok(start, true));
                    }
                    return self.lex_single(arena, &tok, start);
                }
                seendot = 1;
            }
            if tok.len() >= MAX_YYTEXT {
                return Ok(self.invalid_tok(start, true));
            }
            tok.push(c);
            last = c;
        }
        self.lex_single(arena, &tok, start)
    }

    fn read_utf8_char(&mut self, first: u8) -> Result<(Vec<u8>, Option<char>), ParseError> {
        if !self.utf8_locale {
            return Ok((vec![first], None));
        }
        let len = if first < 0xC0 {
            1
        } else if first < 0xE0 {
            2
        } else if first < 0xF0 {
            3
        } else if first < 0xF8 {
            4
        } else if first < 0xFC {
            5
        } else {
            6
        };
        let mut bytes = Vec::with_capacity(len);
        bytes.push(first);
        for _ in 1..len {
            match self.getc_byte()? {
                Some(b) => bytes.push(b),
                None => break,
            }
        }
        let ch = std::str::from_utf8(&bytes).ok().and_then(|s| s.chars().next());
        Ok((bytes, ch))
    }

    fn read_ident<'a>(&mut self, arena: &'a Arena, start: usize, mut tok: Vec<u8>) -> Result<Token<'a>, ParseError> {
        loop {
            if tok.len() > MAX_YYTEXT {
                return Ok(self.invalid_tok(start, true));
            }
            let Some(b) = self.getc_byte()? else {
                break;
            };
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' {
                tok.push(b);
            } else if b >= 0x80 {
                let (bytes, ch) = self.read_utf8_char(b)?;
                if ch.is_some_and(|c| c.is_alphanumeric()) {
                    tok.extend_from_slice(&bytes);
                } else {
                    for &ub in bytes.iter().rev() {
                        self.unget_byte(ub);
                    }
                    break;
                }
            } else {
                self.unget_byte(b);
                break;
            }
        }
        if tok.len() >= MAX_YYTEXT {
            return Ok(self.invalid_tok(start, true));
        }
        if tok.is_ascii() {
            let span = Span::new(start, self.cur_offset());
            let t = match tok.as_slice() {
                b"if" => Tok::If,
                b"else" => Tok::Else,
                b"repeat" => Tok::Repeat,
                b"while" => Tok::While,
                b"function" => Tok::Function,
                b"for" => Tok::For,
                b"in" => Tok::In,
                b"next" => Tok::Next,
                b"break" => Tok::Break,
                b"TRUE" => Tok::Const(crate::ast::Const::Lgl(Some(true))),
                b"FALSE" => Tok::Const(crate::ast::Const::Lgl(Some(false))),
                b"NULL" => Tok::Const(crate::ast::Const::Null),
                b"Inf" => Tok::Const(crate::ast::Const::Dbl(f64::INFINITY)),
                b"NaN" => Tok::Const(crate::ast::Const::Dbl(f64::NAN)),
                b"NA" => Tok::Const(crate::ast::Const::Lgl(None)),
                b"NA_integer_" => Tok::Const(crate::ast::Const::Int(None)),
                b"NA_real_" => Tok::Const(crate::ast::Const::DblNa),
                b"NA_complex_" => Tok::Const(crate::ast::Const::CplxNa),
                b"NA_character_" => Tok::Const(crate::ast::Const::Str(None)),
                _ => Tok::Sym(crate::lexer::SymStr::Own(tok)),
            };
            return Ok(Token { tok: t, span });
        }
        self.lex_single(arena, &tok, start)
    }

    /// Skip a `#` comment, handling column-1 `#line <n> "<file>"` directives
    /// whose quoted filename may span newlines or contain invalid escapes
    /// (`R: gram.y:processLineDirective`).
    fn skip_comment_or_line_directive<'a>(&mut self, arena: &'a Arena, at_col1: bool) -> Result<Token<'a>, ParseError> {
        if at_col1 {
            let mut saw_line = true;
            for &want in b"line" {
                match self.getc_byte()? {
                    Some(b'\n') => {
                        let end = self.cur_offset();
                        return Ok(Token { tok: Tok::Newline, span: Span::new(end - 1, end) });
                    }
                    Some(b) if b == want => {}
                    Some(_) => {
                        saw_line = false;
                        break;
                    }
                    None => {
                        let end = self.cur_offset();
                        return Ok(Token { tok: Tok::Eof, span: Span::new(end, end) });
                    }
                }
            }
            if saw_line {
                // Skip optional horizontal space (GNU R accepts `#line10 "..."` too).
                let after_ws = loop {
                    match self.getc_byte()? {
                        Some(b' ' | b'\t' | b'\x0c') => continue,
                        Some(b) if b >= 0x80 && self.utf8_locale => {
                            let ws_start = self.cur_offset().saturating_sub(1);
                            let (bytes, _) = self.read_utf8_char(b)?;
                            if matches!(decode_glibc_utf8(&bytes), MbcsDecode::Invalid(_)) {
                                return Ok(self.invalid_tok(ws_start, true));
                            }
                            if bytes.len() == 3 && is_unicode_blank(bytes[0], bytes[1], bytes[2]) {
                                continue;
                            }
                            break Some(b);
                        }
                        other => break other,
                    }
                };
                if let Some(b'\n') = after_ws {
                    let end = self.cur_offset();
                    return Ok(Token { tok: Tok::Newline, span: Span::new(end - 1, end) });
                }
                if after_ws.is_none() {
                    let end = self.cur_offset();
                    return Ok(Token { tok: Tok::Eof, span: Span::new(end, end) });
                }
                if let Some(d0) = after_ws
                    && d0.is_ascii_digit()
                {
                    let num_start = self.cur_offset().saturating_sub(1);
                    let ntok = self.read_number(arena, num_start, d0, None, true)?;
                    if let Tok::Invalid(ref e) = ntok.tok
                        && e.style == ErrorStyle::Condition
                    {
                        return Ok(ntok);
                    }
                    let after_ws2 = loop {
                        match self.getc_byte()? {
                            Some(b' ' | b'\t' | b'\x0c') => continue,
                            Some(b) if b >= 0x80 && self.utf8_locale => {
                                let ws_start = self.cur_offset().saturating_sub(1);
                                let (bytes, _) = self.read_utf8_char(b)?;
                                if matches!(decode_glibc_utf8(&bytes), MbcsDecode::Invalid(_)) {
                                    return Ok(self.invalid_tok(ws_start, true));
                                }
                                if bytes.len() == 3 && is_unicode_blank(bytes[0], bytes[1], bytes[2]) {
                                    continue;
                                }
                                break Some(b);
                            }
                            other => break other,
                        }
                    };
                    match after_ws2 {
                        Some(b'\n') => {
                            let end = self.cur_offset();
                            return Ok(Token { tok: Tok::Newline, span: Span::new(end - 1, end) });
                        }
                        None => {
                            let end = self.cur_offset();
                            return Ok(Token { tok: Tok::Eof, span: Span::new(end, end) });
                        }
                        Some(b'"') => {
                            let qstart = self.cur_offset().saturating_sub(1);
                            let qtok = self.read_quoted(arena, qstart, b'"')?;
                            if matches!(qtok.tok, Tok::Invalid(_)) {
                                return Ok(qtok);
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        loop {
            match self.getc_byte()? {
                Some(b'\n') => {
                    let end = self.cur_offset();
                    return Ok(Token { tok: Tok::Newline, span: Span::new(end - 1, end) });
                }
                Some(_) => continue,
                None => {
                    let end = self.cur_offset();
                    return Ok(Token { tok: Tok::Eof, span: Span::new(end, end) });
                }
            }
        }
    }
}

impl<'a, E> TokenFeeder<'a> for ByteFeeder<'_, E> {
    fn pull(&mut self, arena: &'a Arena) -> Result<Token<'a>, ParseError> {
        let mut non_ascii: Option<(Vec<u8>, Option<char>)> = None;
        let first = loop {
            match self.getc_byte()? {
                Some(b' ' | b'\t' | b'\x0c') => continue,
                Some(b'#') => {
                    let hash_off = self.cur_offset().saturating_sub(1);
                    let at_col1 = hash_off == 0 || self.buf.get(hash_off - 1) == Some(&b'\n');
                    return self.skip_comment_or_line_directive(arena, at_col1);
                }
                Some(b) if b >= 0x80 && self.utf8_locale => {
                    let (bytes, ch) = self.read_utf8_char(b)?;
                    if bytes.len() == 3 && is_unicode_blank(bytes[0], bytes[1], bytes[2]) {
                        continue;
                    }
                    non_ascii = Some((bytes, ch));
                    break b;
                }
                Some(b) => break b,
                None => {
                    let end = self.cur_offset();
                    return Ok(Token { tok: Tok::Eof, span: Span::new(end, end) });
                }
            }
        };
        let start = self.cur_offset().saturating_sub(1);
        let one = |tok: Tok<'a>| Token { tok, span: Span::new(start, start + 1) };
        match first {
            b'\n' => Ok(one(Tok::Newline)),
            b';' => Ok(one(Tok::Semi)),
            b',' => Ok(one(Tok::Comma)),
            b'(' => Ok(one(Tok::LParen)),
            b')' => Ok(one(Tok::RParen)),
            b'{' => Ok(one(Tok::LBrace)),
            b'}' => Ok(one(Tok::RBrace)),
            b']' => Ok(one(Tok::RBracket)),
            b'~' => Ok(one(Tok::Tilde)),
            b'?' => Ok(one(Tok::Question)),
            b'+' => Ok(one(Tok::Plus)),
            b'/' => Ok(one(Tok::Slash)),
            b'^' => Ok(one(Tok::Caret)),
            b'$' => Ok(one(Tok::Dollar)),
            b'@' => Ok(one(Tok::At)),
            b'\\' => Ok(one(Tok::Lambda)),
            b'[' => match self.getc_byte()? {
                Some(b'[') => Ok(Token { tok: Tok::LBB, span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::LBracket))
                }
                None => Ok(one(Tok::LBracket)),
            },
            b'*' => match self.getc_byte()? {
                Some(b'*') => Ok(Token { tok: Tok::Caret, span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Star))
                }
                None => Ok(one(Tok::Star)),
            },
            b'=' => match self.getc_byte()? {
                Some(b'=') => Ok(Token { tok: Tok::Cmp("=="), span: Span::new(start, start + 2) }),
                Some(b'>') => Ok(Token { tok: Tok::PipeBind, span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::EqAssign))
                }
                None => Ok(one(Tok::EqAssign)),
            },
            b'!' => match self.getc_byte()? {
                Some(b'=') => Ok(Token { tok: Tok::Cmp("!="), span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Not))
                }
                None => Ok(one(Tok::Not)),
            },
            b'&' => match self.getc_byte()? {
                Some(b'&') => Ok(Token { tok: Tok::And2, span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::And))
                }
                None => Ok(one(Tok::And)),
            },
            b'|' => match self.getc_byte()? {
                Some(b'|') => Ok(Token { tok: Tok::Or2, span: Span::new(start, start + 2) }),
                Some(b'>') => Ok(Token { tok: Tok::Pipe, span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Or))
                }
                None => Ok(one(Tok::Or)),
            },
            b'>' => match self.getc_byte()? {
                Some(b'=') => Ok(Token { tok: Tok::Cmp(">="), span: Span::new(start, start + 2) }),
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Cmp(">")))
                }
                None => Ok(one(Tok::Cmp(">"))),
            },
            b':' => match self.getc_byte()? {
                Some(b'=') => Ok(Token { tok: Tok::LeftAssign(":="), span: Span::new(start, start + 2) }),
                Some(b':') => match self.getc_byte()? {
                    Some(b':') => Ok(Token { tok: Tok::NsGet(":::"), span: Span::new(start, start + 3) }),
                    Some(b) => {
                        self.unget_byte(b);
                        Ok(Token { tok: Tok::NsGet("::"), span: Span::new(start, start + 2) })
                    }
                    None => Ok(Token { tok: Tok::NsGet("::"), span: Span::new(start, start + 2) }),
                },
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Colon))
                }
                None => Ok(one(Tok::Colon)),
            },
            b'<' => match self.getc_byte()? {
                Some(b'=') => Ok(Token { tok: Tok::Cmp("<="), span: Span::new(start, start + 2) }),
                Some(b'-') => Ok(Token { tok: Tok::LeftAssign("<-"), span: Span::new(start, start + 2) }),
                Some(b'<') => match self.getc_byte()? {
                    Some(b'-') => Ok(Token { tok: Tok::LeftAssign("<<-"), span: Span::new(start, start + 3) }),
                    _ => Ok(self.invalid_tok(start, false)),
                },
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Cmp("<")))
                }
                None => Ok(one(Tok::Cmp("<"))),
            },
            b'-' => match self.getc_byte()? {
                Some(b'>') => match self.getc_byte()? {
                    Some(b'>') => Ok(Token { tok: Tok::RightAssign("->>"), span: Span::new(start, start + 3) }),
                    Some(b) => {
                        self.unget_byte(b);
                        Ok(Token { tok: Tok::RightAssign("->"), span: Span::new(start, start + 2) })
                    }
                    None => Ok(Token { tok: Tok::RightAssign("->"), span: Span::new(start, start + 2) }),
                },
                Some(b) => {
                    self.unget_byte(b);
                    Ok(one(Tok::Minus))
                }
                None => Ok(one(Tok::Minus)),
            },
            b'%' => self.read_special(arena, start),
            b'"' | b'\'' | b'`' => self.read_quoted(arena, start, first),
            b'0'..=b'9' => self.read_number(arena, start, first, None, false),
            b'.' => match self.getc_byte()? {
                Some(d @ b'0'..=b'9') => self.read_number(arena, start, b'.', Some(d), false),
                Some(b) => {
                    self.unget_byte(b);
                    self.read_ident(arena, start, vec![b'.'])
                }
                None => self.lex_single(arena, b".", start),
            },
            b'r' | b'R' => match self.getc_byte()? {
                Some(q @ (b'"' | b'\'')) => self.read_raw_string(arena, start, first, q),
                Some(b) => {
                    self.unget_byte(b);
                    self.read_ident(arena, start, vec![first])
                }
                None => self.lex_single(arena, &[first], start),
            },
            b'a'..=b'z' | b'A'..=b'Z' => self.read_ident(arena, start, vec![first]),
            b'_' => Ok(one(Tok::Placeholder)),
            b if b >= 0x80 => {
                let (bytes, ch) = match non_ascii {
                    Some(pair) => pair,
                    None => self.read_utf8_char(b)?,
                };
                let real_start = self.cur_offset().saturating_sub(bytes.len());
                if ch.is_some_and(|c| c.is_alphabetic()) {
                    self.read_ident(arena, real_start, bytes)
                } else {
                    self.lex_single(arena, &bytes, real_start)
                }
            }
            other => self.lex_single(arena, &[other], start),
        }
    }
}
