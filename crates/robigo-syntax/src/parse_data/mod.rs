//! Optional syntax reduction records for GNU R's `parseData` matrix.
//!
//! The AST parser deliberately drops grammar-only reductions. This recorder
//! follows GNU R's LR tables instead, retaining even unrecorded reductions in
//! the parent graph. It is separate from ordinary parsing, which pays no cost.
//! Callers must first validate the program with the AST parser (pipe rewrites
//! and semantic errors are not performed here).

mod tables;
use tables::*;

use crate::ast::{Const, Span};
use crate::lexer::{Lexer, Tok, Token};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub line1: usize,
    pub col1: usize,
    pub line2: usize,
    pub col2: usize,
    pub token: i16,
    pub id: usize,
    pub parent: i32,
    pub text: Vec<u8>,
}

/// Number of token codes, including the nonterminal codes used by reductions.
pub const TOKEN_COUNT: usize = YYTRANSLATE.len();

impl Record {
    pub fn token_name(&self) -> &'static str {
        NAMES[translate(self.token) as usize]
    }
    pub fn terminal(&self) -> bool {
        translate(self.token) < YYNTOKENS
    }
}

fn translate(token: i16) -> i16 {
    let translated = YYTRANSLATE.get(token as usize).copied().unwrap_or(2);
    if translated == 2 { token } else { translated }
}

#[derive(Clone, Copy, Default, Debug)]
struct Position {
    line: usize,
    col: usize,
}

#[derive(Clone, Copy, Default, Debug)]
struct Loc {
    first: Position,
    last: Position,
    id: usize,
}

struct Input {
    token: i16,
    span: Span,
    first: Position,
    last: Position,
}

// R: gram.y:xxgetc. Physical lines, unaffected by #line directives.
// The cursor is just after the last byte read, with inclusive columns.
struct Cursor<'a> {
    raw: &'a [u8],
    known_utf8: bool,
    offset: usize,
    pos: Position,
}

impl Cursor<'_> {
    fn advance(&mut self, end: usize) {
        for &b in &self.raw[self.offset..end] {
            match b {
                b'\n' => {
                    self.pos.line += 1;
                    self.pos.col = 0;
                }
                b'\t' => self.pos.col = (self.pos.col + 8) & !7,
                0x80..=0xbf if self.known_utf8 => {}
                _ => self.pos.col += 1,
            }
        }
        self.offset = end;
    }

    fn input(&mut self, token: i16, span: Span) -> Input {
        self.advance(span.start as usize);
        let first = Position { col: self.pos.col + 1, ..self.pos };
        self.advance(span.end as usize);
        Input { token, span, first, last: self.pos }
    }
}

struct Recorder<'a> {
    raw: &'a [u8],
    input: Vec<Input>,
    pos: usize,
    parents: Vec<usize>,
    // One-based row numbers. Zero means the symbol has no recorded row.
    id_to_rec: Vec<u32>,
    last_rec_child: Vec<u32>,
    records: Vec<Record>,
    context: Vec<i16>,
    eat_lines: bool,
}

/// Record a validated complete program. Errors identify unsupported metadata
/// input rather than returning a partial or invented reduction history.
pub fn record_parse_data(src: &str) -> Result<Vec<Record>, String> {
    record_parse_data_bytes(src.as_bytes(), true, true)
}

/// Like [`record_parse_data`], operating on raw source bytes with explicit
/// `known_utf8` and `utf8_locale` flags so non-UTF-8 locales (e.g. `LC_ALL=C`)
/// preserve raw bytes verbatim and compute byte columns without UTF-8 slicing
/// panics.
pub fn record_parse_data_bytes(raw: &[u8], known_utf8: bool, utf8_locale: bool) -> Result<Vec<Record>, String> {
    record_parse_data_impl(raw, known_utf8, utf8_locale, false)
}

/// Like [`record_parse_data_bytes`], but on a syntax error returns the partial
/// records accumulated before the error (R: `gram.y:R_Parse` calls
/// `finalizeData()` even on `PARSE_ERROR`).
pub fn record_parse_data_partial_bytes(raw: &[u8], known_utf8: bool, utf8_locale: bool) -> Result<Vec<Record>, String> {
    record_parse_data_impl(raw, known_utf8, utf8_locale, true)
}

fn record_parse_data_impl(
    raw: &[u8],
    known_utf8: bool,
    utf8_locale: bool,
    allow_partial: bool,
) -> Result<Vec<Record>, String> {
    // R: gram.c:con_getc supplies a final newline on unterminated input.
    let terminated_buf;
    let raw = if !raw.is_empty() && !raw.ends_with(b"\n") {
        terminated_buf = [raw, b"\n"].concat();
        terminated_buf.as_slice()
    } else {
        raw
    };
    let lexable = crate::lexable(raw);
    let src: &str = &lexable;
    let source = crate::Source::new(src, raw).known_to_be_utf8(known_utf8).utf8_locale(utf8_locale);
    let (tokens, _) = Lexer::new(source).tokenize().map_err(|e| e.message)?;
    ParseDataInput::new(source, &tokens)?.record(allow_partial)
}

/// Lexer output needed by the LR recorder after the AST parser consumes
/// the tokens. Retains spans and positions, without cloning token values.
pub struct ParseDataInput<'a> {
    raw: &'a [u8],
    input: Vec<Input>,
}

impl<'a> ParseDataInput<'a> {
    /// Use the tokens lexed from this complete, newline-terminated source.
    pub fn new(source: crate::Source<'a>, tokens: &[Token<'_>]) -> Result<Self, String> {
        let raw = source.raw;
        let known_utf8 = source.known_to_be_utf8;
        let mut cursor = Cursor { raw, known_utf8, offset: 0, pos: Position { line: 1, col: 0 } };
        let mut input = Vec::with_capacity(tokens.len());
        let mut end = 0;
        for t in tokens {
            // Comments live in gaps between lexer tokens, never inside strings.
            let gap = &raw[end..t.span.start as usize];
            let mut offset = end;
            for line in gap.split_inclusive(|&b| b == b'\n') {
                if let Some(hash) = line.iter().position(|&b| b == b'#') {
                    let start = offset + hash;
                    let stop = offset + line.strip_suffix(b"\n").unwrap_or(line).len();
                    let token = if start == 0 || raw[start - 1] == b'\n' {
                        if raw[start..stop].strip_prefix(b"#line").is_some_and(|tail| {
                            let rest = tail
                                .iter()
                                .position(|&b| !matches!(b, b' ' | b'\t' | b'\x0c'))
                                .map_or(&[][..], |i| &tail[i..]);
                            rest.first().is_some_and(u8::is_ascii_digit)
                        }) {
                            291
                        } else {
                            290
                        }
                    } else {
                        290
                    };
                    input.push(cursor.input(token, Span { start: start as u32, end: stop as u32 }));
                }
                offset += line.len();
            }
            end = t.span.end as usize;
            input.push(cursor.input(token_number(&t.tok)?, t.span));
        }
        Ok(Self { raw, input })
    }

    /// Record the validated program, or the prefix before a syntax error.
    pub fn record(self, allow_partial: bool) -> Result<Vec<Record>, String> {
        let Self { raw, input } = self;
        let mut r = Recorder {
            raw,
            input,
            pos: 0,
            parents: vec![0],
            id_to_rec: vec![0],
            last_rec_child: vec![0],
            records: Vec::new(),
            context: vec![0],
            eat_lines: false,
        };
        while r.pos < r.input.len() {
            match r.statement() {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) if allow_partial => break,
                Err(e) => return Err(e),
            }
        }
        r.finalize();
        Ok(r.records)
    }
}

impl Recorder<'_> {
    fn next_id(&mut self) -> usize {
        let id = self.parents.len();
        self.parents.push(0);
        self.id_to_rec.push(0);
        self.last_rec_child.push(0);
        id
    }

    // R: gram.y:record_, token_. Newlines and EOF consume IDs but have no row.
    fn record(&mut self, token: i16, loc: Loc, text: Vec<u8>) {
        self.records.push(Record {
            line1: loc.first.line,
            col1: loc.first.col,
            line2: loc.last.line,
            col2: loc.last.col,
            token,
            id: loc.id,
            parent: 0,
            text,
        });
        self.id_to_rec[loc.id] = self.records.len() as u32;
    }

    fn pop_if(&mut self) {
        if self.context.last() == Some(&105) {
            self.context.pop();
        }
    }

    // R: gram.y:token_, SkipComment, SavedToken.
    fn raw(&mut self) -> Result<(i16, Loc), String> {
        loop {
            let Some(&Input { token, span, first, last }) = self.input.get(self.pos) else {
                return Err("robigo: parse-data input lacks a statement terminator".into());
            };
            self.pos += 1;
            let loc = Loc { first, last, id: self.next_id() };
            if token != 10 && token != 258 {
                let text = if token == 291
                    || (token == 290
                        && (span.start == 0 || self.raw[span.start as usize - 1] == b'\n')
                        && self.raw[span.start as usize..].starts_with(b"#line"))
                {
                    Vec::new()
                } else {
                    self.raw[span.start as usize..span.end as usize].to_vec()
                };
                self.record(token, loc, text);
            }
            if token != 290 && token != 291 {
                return Ok((token, loc));
            }
        }
    }

    // R: gram.y:yylex, including IDs for discarded newlines and comments.
    fn lex(&mut self) -> Result<(i16, Loc), String> {
        loop {
            let (token, loc) = self.raw()?;
            if token == 10 {
                if self.eat_lines || matches!(self.context.last(), Some(40 | 91)) {
                    continue;
                }
                if self.context.last() == Some(&105) {
                    let (mut token, mut loc) = self.raw()?;
                    while token == 10 {
                        (token, loc) = self.raw()?;
                    }
                    match token {
                        125 | 41 | 93 => {
                            while self.context.last() == Some(&105) {
                                self.context.pop();
                            }
                            self.context.pop();
                        }
                        44 => self.pop_if(),
                        273 => {
                            self.pop_if();
                            self.eat_lines = true;
                        }
                        _ => {
                            self.pop_if();
                            // SavedToken replays this input with a fresh ID.
                            self.pos -= 1;
                            if token != 258 {
                                self.records.pop();
                                self.id_to_rec[loc.id] = 0;
                            }
                            return Ok((10, loc));
                        }
                    }
                    return Ok((token, loc));
                }
                return Ok((token, loc));
            }
            match token {
                43
                | 45
                | 42
                | 47
                | 94
                | 278..=287
                | 299
                | 301
                | 306
                | 264
                | 274
                | 277
                | 270
                | 271
                | 63
                | 33
                | 61
                | 58
                | 126
                | 36
                | 64
                | 266..=268 => self.eat_lines = true,
                272 => {
                    if self.context.len() > 1 {
                        self.context.push(105);
                    }
                    self.eat_lines = true;
                }
                273 => {
                    self.pop_if();
                    self.eat_lines = true;
                }
                59 | 44 => self.pop_if(),
                263 | 300 | 260..=262 | 275 | 276 => self.eat_lines = false,
                269 => self.context.extend([91, 91]),
                91 | 40 => self.context.push(token),
                123 => {
                    self.context.push(token);
                    self.eat_lines = true;
                }
                93 | 125 | 41 => {
                    while self.context.last() == Some(&105) {
                        self.context.pop();
                    }
                    self.context.pop();
                    if token != 125 {
                        self.eat_lines = false;
                    }
                }
                _ => {}
            }
            return Ok((token, loc));
        }
    }

    // R: gram.c:yyparse; gram.y:YYLLOC_DEFAULT, setId, recordParents.
    fn statement(&mut self) -> Result<bool, String> {
        let mut states = vec![0usize];
        let mut locs = vec![Loc::default()];
        let mut lookahead = None;
        self.eat_lines = false;
        self.context.truncate(1);
        loop {
            let state = *states.last().unwrap();
            let pact = YYPACT[state];
            let mut rule = YYDEFACT[state] as usize;
            if pact != YYPACT_NINF {
                if lookahead.is_none() {
                    lookahead = Some(self.lex()?);
                }
                let (token, loc) = lookahead.unwrap();
                let translated = YYTRANSLATE[token as usize];
                let index = pact + translated;
                if (0..=YYLAST).contains(&index) && YYCHECK[index as usize] == translated {
                    let action = YYTABLE[index as usize];
                    if action > 0 {
                        states.push(action as usize);
                        locs.push(loc);
                        lookahead = None;
                        continue;
                    }
                    rule = (-action) as usize;
                }
            }
            if rule == 0 {
                return Err(format!(
                    "robigo: unsupported parse-data reduction at state {state}, lookahead {lookahead:?}"
                ));
            }
            let count = YYR2[rule] as usize;
            let start = locs.len() - count;
            // R: gram.y:YYLLOC_DEFAULT starts an empty production at the
            // preceding symbol's last column and gives it no identifier.
            let last = locs.last().unwrap().last;
            let loc = if count == 0 {
                Loc { first: last, last: Position { col: last.col.saturating_sub(1), ..last }, id: 0 }
            } else {
                let id = self.next_id();
                for child in &locs[start..] {
                    if child.id != 0 {
                        self.parents[child.id] = id;
                        // The reverse search in modif_token picks the latest
                        // recorded direct child, even with lexer lookahead.
                        self.last_rec_child[id] = self.last_rec_child[id].max(self.id_to_rec[child.id]);
                    }
                }
                Loc { first: locs[start].first, last, id }
            };
            // prog's actions use YYACCEPT, so the next statement starts fresh.
            if (2..=5).contains(&rule) {
                return Ok(rule != 2);
            }
            if RECORDED_RULES.contains(&rule) && loc.id != 0 {
                self.record(YYR1[rule], loc, Vec::new());
            }
            // R: gram.y:modif_token. Function-call names point through expr.
            for &(r, offset, token) in MODIFICATIONS {
                if r != rule {
                    continue;
                }
                let id = locs[(locs.len() as isize - 1 + offset) as usize].id;
                let index = if token == 296 { self.last_rec_child[id] } else { self.id_to_rec[id] };
                if index != 0 {
                    let row = &mut self.records[index as usize - 1];
                    if token != 296 || row.token == 263 {
                        row.token = token;
                    }
                }
            }
            // R: gram.y:xxexprlist.
            if rule == 17 {
                self.eat_lines = false;
            }
            // R: gram.y:xxcond, xxifcond, xxforcond, cr.
            if matches!(rule, 70..=72 | 94) {
                self.eat_lines = true;
            }
            states.truncate(states.len() - count);
            locs.truncate(start);
            let lhs = (YYR1[rule] - YYNTOKENS) as usize;
            let state = *states.last().unwrap() as i16;
            let index = YYPGOTO[lhs] + state;
            let next = if (0..=YYLAST).contains(&index) && YYCHECK[index as usize] == state {
                YYTABLE[index as usize]
            } else {
                YYDEFGOTO[lhs]
            };
            states.push(next as usize);
            locs.push(loc);
        }
    }

    // R: gram.y:finalizeData. Skip reductions that have no parse-data row.
    fn finalize(&mut self) {
        // A reduction always has a larger ID than its children. Resolve
        // chains of unrecorded reductions (e.g. sublist) once, top down.
        for id in (1..self.parents.len()).rev() {
            let parent = self.parents[id];
            if self.id_to_rec[parent] == 0 {
                self.parents[id] = self.parents[parent];
            }
        }
        for row in &mut self.records {
            row.parent = self.parents[row.id] as i32;
        }

        // R: gram.y:finalizeData. Nonterminals are in end-position order,
        // children before parents on ties. Lookahead can record a comment
        // before a reduction that ends *before* it. Advance a separate
        // cursor over reductions so those stay available for earlier comments.
        let mut enclosing = Vec::new();
        let mut end = self.records.len();
        for i in (0..self.records.len()).rev() {
            let comment = &self.records[i];
            if comment.token != 290 {
                continue;
            }
            while end > i + 1 {
                let row = &self.records[end - 1];
                if !row.terminal() {
                    if row.line2 <= comment.line1 {
                        break;
                    }
                    if row.line1 < row.line2 {
                        enclosing.push(((row.line1, row.col1), row.id));
                    }
                }
                end -= 1;
            }
            // Comments move strictly backwards, so a later start can
            // never enclose this or any remaining comment.
            while enclosing.last().is_some_and(|&(start, _)| start > (comment.line1, comment.col1)) {
                enclosing.pop();
            }
            self.records[i].parent = enclosing.last().map_or(0, |&(_, id)| id as i32);
        }

        let mut next_root = 0;
        for row in self.records.iter_mut().rev() {
            if row.parent == 0 {
                if row.token == 290 {
                    row.parent = -next_root;
                } else {
                    next_root = row.id as i32;
                }
            }
        }
    }
}

fn token_number(t: &Tok<'_>) -> Result<i16, String> {
    Ok(match t {
        Tok::Const(Const::Null) => 262,
        Tok::Const(_) => 261,
        Tok::Str(_) => 260,
        Tok::Sym(_) => 263,
        Tok::Function => 264,
        Tok::Lambda => 92,
        Tok::LeftAssign(_) => 266,
        Tok::EqAssign => 267,
        Tok::RightAssign(_) => 268,
        Tok::LBB => 269,
        Tok::For => 270,
        Tok::In => 271,
        Tok::If => 272,
        Tok::Else => 273,
        Tok::While => 274,
        Tok::Next => 275,
        Tok::Break => 276,
        Tok::Repeat => 277,
        Tok::Cmp(op) => match *op {
            ">" => 278,
            ">=" => 279,
            "<" => 280,
            "<=" => 281,
            "==" => 282,
            "!=" => 283,
            _ => unreachable!(),
        },
        Tok::And => 284,
        Tok::Or => 285,
        Tok::And2 => 286,
        Tok::Or2 => 287,
        Tok::NsGet("::") => 288,
        Tok::NsGet(_) => 289,
        Tok::Pipe => 299,
        Tok::Placeholder => 300,
        Tok::PipeBind => 301,
        Tok::Not => 33,
        Tok::Special(_) => 306,
        Tok::LParen => 40,
        Tok::RParen => 41,
        Tok::LBrace => 123,
        Tok::RBrace => 125,
        Tok::LBracket => 91,
        Tok::RBracket => 93,
        Tok::Comma => 44,
        Tok::Semi => 59,
        Tok::Newline => 10,
        Tok::Eof => 258,
        Tok::Tilde => 126,
        Tok::Question => 63,
        Tok::Plus => 43,
        Tok::Minus => 45,
        Tok::Star => 42,
        Tok::Slash => 47,
        Tok::Colon => 58,
        Tok::Caret => 94,
        Tok::Dollar => 36,
        Tok::At => 64,
        Tok::Invalid(e) => return Err(e.message.clone()),
    })
}
