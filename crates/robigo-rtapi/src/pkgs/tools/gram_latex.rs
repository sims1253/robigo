//! Pure-Rust port of GNU R's `tools/src/gramLatex.y`: `parseLatex`.
//!
//! All parser state is stack-allocated per call (no `static mut` or
//! `thread_local!`), making it completely reentrant and isolate-safe.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, NeedGc, RResult, RSym, Ref, Root, Scope, Sexp};

const R_EOF: i32 = -1;
const END_OF_ARGS_CHAR: i32 = 0xFFFE;
const PUSHBACK_BUFSIZE: usize = 30;

#[derive(Clone, Copy, Debug, Default)]
struct Loc {
    first_line: i32,
    first_column: i32,
    first_byte: i32,
    last_line: i32,
    last_column: i32,
    last_byte: i32,
}

impl Loc {
    fn span(a: Loc, b: Loc) -> Loc {
        Loc {
            first_line: a.first_line,
            first_column: a.first_column,
            first_byte: a.first_byte,
            last_line: b.last_line,
            last_column: b.last_column,
            last_byte: b.last_byte,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokKind {
    EndOfInput,
    Error,
    Macro,
    Text,
    Comment,
    Begin,
    End,
    Verb,
    Verb2,
    NewEnv,
    NewCmd,
    EndOfArgs,
    TwoDollars,
    LetOrDef,
    Char(u8), // '{', '}', '[', ']', '$'
}

impl TokKind {
    fn tag_name(&self) -> &'static str {
        match self {
            TokKind::EndOfInput => "END_OF_INPUT",
            TokKind::Error => "ERROR",
            TokKind::Macro => "MACRO",
            TokKind::Text => "TEXT",
            TokKind::Comment => "COMMENT",
            TokKind::Begin => "BEGIN",
            TokKind::End => "END",
            TokKind::Verb => "VERB",
            TokKind::Verb2 => "VERB2",
            TokKind::NewEnv => "NEWENV",
            TokKind::NewCmd => "NEWCMD",
            TokKind::EndOfArgs => "END_OF_ARGS",
            TokKind::TwoDollars => "TWO_DOLLARS",
            TokKind::LetOrDef => "LET_OR_DEF",
            TokKind::Char(b'{') => "'{'",
            TokKind::Char(b'}') => "'}'",
            TokKind::Char(b'[') => "'['",
            TokKind::Char(b']') => "']'",
            TokKind::Char(b'$') => "'$'",
            TokKind::Char(_) => "input",
        }
    }

    fn is_named(&self) -> bool {
        !matches!(self, TokKind::Char(_) | TokKind::EndOfInput)
    }
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokKind,
    text: Vec<u8>,
    loc: Loc,
}

#[derive(Clone, Copy)]
struct SavedMode {
    get_args: i32,
    ignore_keywords: i32,
    brace_depth: i32,
    bracket_depth: i32,
    math_mode: i32,
    optional_equals: i32,
}

enum LatexNode {
    Atom { text: Vec<u8>, tag: &'static str, loc: Option<Loc> },
    List { elts: Vec<LatexNode>, tag: &'static str, loc: Loc },
    Env { name: Vec<u8>, body: Option<Vec<LatexNode>>, loc: Loc },
}

const MAX_NEST_DEPTH: usize = 1000;

struct LatexParser {
    input: Vec<u8>,
    pos: usize,
    lineno: i32,
    byteno: i32,
    colno: i32,
    debug_tokens: bool,
    in_verb_env: Option<Vec<u8>>,
    verbatim_list: Vec<Vec<u8>>,
    kwd_list: Vec<Vec<u8>>,
    kwd_type: Vec<i32>,
    get_args: i32,
    ignore_keywords: i32,
    brace_depth: i32,
    bracket_depth: i32,
    math_mode: i32,
    optional_equals: i32,
    pushback: Vec<i32>,
    prevpos: usize,
    prevlines: [i32; PUSHBACK_BUFSIZE],
    prevcols: [i32; PUSHBACK_BUFSIZE],
    prevbytes: [i32; PUSHBACK_BUFSIZE],
    peeked: Option<Token>,
    cur_loc: Loc,
    error_msg: Option<String>,
    depth: usize,
}

impl LatexParser {
    #[cold]
    fn new(
        input: Vec<u8>,
        debug_tokens: bool,
        verbatim_list: Vec<Vec<u8>>,
        kwd_list: Vec<Vec<u8>>,
        kwd_type: Vec<i32>,
    ) -> Self {
        Self {
            input,
            pos: 0,
            lineno: 1,
            byteno: 1,
            colno: 1,
            debug_tokens,
            in_verb_env: None,
            verbatim_list,
            kwd_list,
            kwd_type,
            get_args: 0,
            ignore_keywords: 0,
            brace_depth: 0,
            bracket_depth: 0,
            math_mode: 0,
            optional_equals: 0,
            pushback: Vec::new(),
            prevpos: 0,
            prevlines: [0; PUSHBACK_BUFSIZE],
            prevcols: [0; PUSHBACK_BUFSIZE],
            prevbytes: [0; PUSHBACK_BUFSIZE],
            peeked: None,
            cur_loc: Loc::default(),
            error_msg: None,
            depth: 0,
        }
    }

    #[cold]
    fn raw_getc(&mut self) -> i32 {
        if self.pos < self.input.len() {
            let b = self.input[self.pos];
            self.pos += 1;
            b as i32
        } else {
            R_EOF
        }
    }

    #[cold]
    fn xxgetc(&mut self) -> i32 {
        let c = if let Some(ch) = self.pushback.pop() { ch } else { self.raw_getc() };

        let oldpos = self.prevpos;
        self.prevpos = (self.prevpos + 1) % PUSHBACK_BUFSIZE;
        self.prevbytes[self.prevpos] = self.byteno;
        self.prevlines[self.prevpos] = self.lineno;
        let ub = (c & 0xFF) as u8;
        if c >= 0 && (0x80..=0xBF).contains(&ub) {
            self.colno -= 1;
            self.prevcols[self.prevpos] = self.prevcols[oldpos];
        } else {
            self.prevcols[self.prevpos] = self.colno;
        }

        if c == R_EOF {
            return R_EOF;
        }
        if c == b'\n' as i32 {
            self.lineno += 1;
            self.colno = 1;
            self.byteno = 1;
        } else {
            self.colno += 1;
            self.byteno += 1;
        }
        if c == b'\t' as i32 {
            self.colno = ((self.colno + 6) & !7) + 1;
        }
        c
    }

    #[cold]
    fn xxungetc(&mut self, c: i32) {
        self.lineno = self.prevlines[self.prevpos];
        self.byteno = self.prevbytes[self.prevpos];
        self.colno = self.prevcols[self.prevpos];
        self.prevpos = (self.prevpos + PUSHBACK_BUFSIZE - 1) % PUSHBACK_BUFSIZE;
        // `pushback` is a growable `Vec<i32>`, so long `\end{<verbatim-env>}`
        // pushbacks never silently drop bytes.
        self.pushback.push(c);
    }

    #[cold]
    fn set_first_loc(&mut self) {
        self.cur_loc.first_line = self.lineno;
        self.cur_loc.first_column = self.colno;
        self.cur_loc.first_byte = self.byteno;
    }

    #[cold]
    fn set_last_loc(&mut self) {
        self.cur_loc.last_line = self.prevlines[self.prevpos];
        self.cur_loc.last_column = self.prevcols[self.prevpos];
        self.cur_loc.last_byte = self.prevbytes[self.prevpos];
    }

    #[cold]
    fn set_error(&mut self, loc: Loc, msg: String) {
        if self.error_msg.is_none() {
            self.error_msg = Some(format!("Parse error at {}:{}: {msg}", loc.first_line, loc.first_column));
        }
    }

    #[cold]
    fn unexpected_token(&mut self, tok: &Token, expecting: Option<&str>) {
        let mut detail = if tok.kind.is_named() {
            let s = String::from_utf8_lossy(&tok.text);
            format!("unexpected {} '{s}'", tok.kind.tag_name())
        } else {
            format!("unexpected {}", tok.kind.tag_name())
        };
        if let Some(exp) = expecting {
            detail.push_str(", expecting ");
            detail.push_str(exp);
        }
        self.set_error(tok.loc, detail);
    }

    #[cold]
    fn keyword_lookup(&self, s: &[u8]) -> TokKind {
        if self.ignore_keywords != 0 {
            return TokKind::Macro;
        }
        match s {
            b"\\begin" => return TokKind::Begin,
            b"\\end" => return TokKind::End,
            b"\\verb" => return TokKind::Verb,
            b"\\let" | b"\\def" => return TokKind::LetOrDef,
            _ => {}
        }
        for (i, kwd) in self.kwd_list.iter().enumerate() {
            if kwd.as_slice() == s {
                if let Some(&ty) = self.kwd_type.get(i) {
                    match ty {
                        1 => return TokKind::Verb2,
                        2 => return TokKind::NewCmd,
                        3 => return TokKind::NewEnv,
                        _ => {}
                    }
                }
            }
        }
        TokKind::Macro
    }

    #[cold]
    fn lex_text(&mut self, mut c: i32) -> (TokKind, Vec<u8>) {
        let mut buf = Vec::new();
        loop {
            if c == R_EOF
                || matches!(c as u8, b'\\' | b'%' | b'{' | b'}' | b'[' | b']' | b'$') && (0..=255).contains(&c)
            {
                break;
            }
            buf.push(c as u8);
            c = self.xxgetc();
        }
        self.xxungetc(c);
        (TokKind::Text, buf)
    }

    #[cold]
    fn lex_comment(&mut self, mut c: i32) -> (TokKind, Vec<u8>) {
        let mut buf = Vec::new();
        loop {
            buf.push(c as u8);
            c = self.xxgetc();
            if c == b'\n' as i32 || c == R_EOF {
                break;
            }
        }
        if c == R_EOF {
            self.xxungetc(c);
        } else {
            buf.push(c as u8);
        }
        (TokKind::Comment, buf)
    }

    #[cold]
    fn lex_dollar(&mut self, c: i32) -> (TokKind, Vec<u8>) {
        if self.get_args > 0 {
            return (TokKind::Text, vec![c as u8]);
        }
        if self.math_mode != 1 {
            let next = self.xxgetc();
            if next == b'$' as i32 {
                return (TokKind::TwoDollars, Vec::new());
            }
            self.xxungetc(next);
        }
        (TokKind::Char(b'$'), Vec::new())
    }

    #[cold]
    fn lex_verb(&mut self, c: i32) -> (TokKind, Vec<u8>) {
        let mut buf = b"\\verb".to_vec();
        let delim = c;
        if c != R_EOF {
            buf.push(c as u8);
        }
        loop {
            let next = self.xxgetc();
            if next == delim || next == R_EOF {
                if next != R_EOF {
                    buf.push(next as u8);
                }
                break;
            }
            buf.push(next as u8);
        }
        (TokKind::Verb, buf)
    }

    #[cold]
    fn lex_verb2(&mut self, macro_name: &[u8], mut c: i32) -> (TokKind, Vec<u8>) {
        let mut buf = macro_name.to_vec();
        while c == b' ' as i32 || c == b'\t' as i32 || c == b'\n' as i32 {
            buf.push(c as u8);
            c = self.xxgetc();
        }
        let mut depth = 1i32;
        loop {
            if c != R_EOF {
                buf.push(c as u8);
            }
            c = self.xxgetc();
            if c == b'{' as i32 {
                depth += 1;
            } else if c == b'}' as i32 {
                depth -= 1;
            }
            if depth <= 0 || c == R_EOF {
                break;
            }
        }
        if c == R_EOF {
            let m = String::from_utf8_lossy(macro_name);
            let loc = self.cur_loc;
            self.set_error(loc, format!("unexpected END_OF_INPUT\n'{m}' is still open"));
            return (TokKind::Error, Vec::new());
        }
        buf.push(c as u8);
        (TokKind::Verb, buf)
    }

    #[cold]
    fn lex_verb_env(&mut self) -> (TokKind, Vec<u8>) {
        let target = self.in_verb_env.clone().unwrap();
        let mut buf = Vec::new();
        let mut matched = 0usize;
        let mut c = R_EOF;
        while matched < target.len() {
            c = self.xxgetc();
            if c == R_EOF {
                break;
            }
            buf.push(c as u8);
            if (c as u8) == target[matched] {
                matched += 1;
            } else if (c as u8) == target[0] {
                matched = 1;
            } else {
                matched = 0;
            }
        }
        if matched != target.len() {
            let m = String::from_utf8_lossy(&target);
            let loc = self.cur_loc;
            self.set_error(loc, format!("unexpected END_OF_INPUT\n'{m}' is still open"));
            self.in_verb_env = None;
            return (TokKind::Error, buf);
        }
        if c != R_EOF {
            // Mirror `gramLatex.c:mkVerbEnv`'s loop guard, which reads one byte
            // past the matched target and pushes it back before un-reading the
            // matched `\end{name}` bytes so the lexer re-emits them as tokens.
            let extra = self.xxgetc();
            self.xxungetc(extra);
        }
        for _ in 0..matched {
            if let Some(b) = buf.pop() {
                self.xxungetc(b as i32);
            }
        }
        self.in_verb_env = None;
        (TokKind::Verb, buf)
    }

    #[cold]
    fn lex_markup(&mut self, c: i32) -> (TokKind, Vec<u8>) {
        let mut buf = vec![c as u8];
        let mut next = self.xxgetc();
        while next >= 0 && (next as u8).is_ascii_alphabetic() {
            buf.push(next as u8);
            next = self.xxgetc();
        }
        if buf.len() == 1 {
            if next != R_EOF {
                buf.push(next as u8);
            }
            return (TokKind::Macro, buf);
        }
        let kind = self.keyword_lookup(&buf);
        match kind {
            TokKind::Verb => self.lex_verb(next),
            TokKind::Verb2 => self.lex_verb2(&buf, next),
            other => {
                if next != b' ' as i32 {
                    self.xxungetc(next);
                }
                (other, buf)
            }
        }
    }

    #[cold]
    fn next_token(&mut self, cx: &Cx) -> Token {
        if let Some(t) = self.peeked.take() {
            return t;
        }
        self.set_first_loc();
        let (kind, text) = if self.in_verb_env.is_some() {
            self.lex_verb_env()
        } else {
            let c = self.xxgetc();
            if c == END_OF_ARGS_CHAR {
                (TokKind::EndOfArgs, Vec::new())
            } else if c == R_EOF {
                (TokKind::EndOfInput, Vec::new())
            } else {
                match c as u8 {
                    b'%' => self.lex_comment(c),
                    b'\\' => self.lex_markup(c),
                    b'{' => {
                        self.brace_depth += 1;
                        (TokKind::Char(b'{'), Vec::new())
                    }
                    b'}' => {
                        self.brace_depth -= 1;
                        (TokKind::Char(b'}'), Vec::new())
                    }
                    b'[' => {
                        self.bracket_depth += 1;
                        (TokKind::Char(b'['), Vec::new())
                    }
                    b']' => {
                        self.bracket_depth -= 1;
                        (TokKind::Char(b']'), Vec::new())
                    }
                    b'$' => self.lex_dollar(c),
                    _ => self.lex_text(c),
                }
            }
        };
        self.set_last_loc();
        let loc = self.cur_loc;
        if self.debug_tokens {
            let mut line = format!("{}:{}: {}", loc.first_line, loc.first_column, kind.tag_name());
            if kind.is_named() {
                line.push_str(": ");
                line.push_str(&String::from_utf8_lossy(&text));
            }
            line.push('\n');
            cx.rprintf(line.as_bytes());
        }
        Token { kind, text, loc }
    }

    #[cold]
    fn peek(&mut self, cx: &Cx) -> &Token {
        if self.peeked.is_none() {
            let t = self.next_token(cx);
            self.peeked = Some(t);
        }
        self.peeked.as_ref().unwrap()
    }

    #[cold]
    fn enter_math_mode(&mut self) -> SavedMode {
        let saved = SavedMode {
            get_args: self.get_args,
            ignore_keywords: self.ignore_keywords,
            brace_depth: self.brace_depth,
            bracket_depth: self.bracket_depth,
            math_mode: self.math_mode,
            optional_equals: self.optional_equals,
        };
        self.brace_depth = 0;
        self.bracket_depth = 0;
        self.math_mode = 1;
        saved
    }

    #[cold]
    fn push_mode(&mut self, get_args: i32, ignore_keywords: i32, math_mode: i32, optional_equals: i32) -> SavedMode {
        let saved = SavedMode {
            get_args: self.get_args,
            ignore_keywords: self.ignore_keywords,
            brace_depth: self.brace_depth,
            bracket_depth: self.bracket_depth,
            math_mode: self.math_mode,
            optional_equals: self.optional_equals,
        };
        self.get_args = get_args;
        self.ignore_keywords = ignore_keywords;
        self.brace_depth = 0;
        self.bracket_depth = 0;
        self.math_mode = math_mode;
        self.optional_equals = optional_equals;
        saved
    }

    #[cold]
    fn pop_mode(&mut self, saved: SavedMode) {
        self.get_args = saved.get_args;
        self.ignore_keywords = saved.ignore_keywords;
        self.brace_depth = saved.brace_depth;
        self.bracket_depth = saved.bracket_depth;
        self.math_mode = saved.math_mode;
        self.optional_equals = saved.optional_equals;
    }

    #[cold]
    fn xx_arg(&mut self, arg: Option<&[u8]>) {
        if self.get_args == 0 || self.brace_depth > 0 || self.bracket_depth > 0 {
            return;
        }
        if let Some(bytes) = arg {
            for &b in bytes {
                if b == b' ' || b == b'\t' || b == b'\n' {
                    continue;
                } else if self.optional_equals != 0 && self.get_args == 1 && b == b'=' {
                    self.optional_equals = 0;
                } else {
                    self.get_args -= 1;
                    break;
                }
            }
        } else {
            self.get_args -= 1;
        }
        if self.get_args == 0 {
            self.xxungetc(END_OF_ARGS_CHAR);
        }
    }

    #[cold]
    fn can_start_item(kind: &TokKind) -> bool {
        matches!(
            kind,
            TokKind::Text
                | TokKind::Char(b'[')
                | TokKind::Char(b']')
                | TokKind::Comment
                | TokKind::Macro
                | TokKind::Verb
                | TokKind::Verb2
                | TokKind::Begin
                | TokKind::Char(b'{')
                | TokKind::NewCmd
                | TokKind::NewEnv
                | TokKind::LetOrDef
                | TokKind::Error
        )
    }

    #[cold]
    fn can_start_items(kind: &TokKind) -> bool {
        Self::can_start_item(kind) || matches!(kind, TokKind::Char(b'$') | TokKind::TwoDollars)
    }

    #[cold]
    fn parse_items(&mut self, cx: &Cx) -> Result<(Vec<LatexNode>, Loc), ()> {
        self.depth += 1;
        if self.depth > MAX_NEST_DEPTH {
            self.set_error(self.cur_loc, format!("LaTeX nesting exceeds {MAX_NEST_DEPTH} levels"));
            self.depth -= 1;
            return Err(());
        }
        let res = (|| {
            let mut items = Vec::new();
            let (first, first_loc) = self.parse_one_items_elt(cx)?;
            let mut last_loc = first_loc;
            items.push(first);
            while Self::can_start_items(&self.peek(cx).kind) {
                let (node, loc) = self.parse_one_items_elt(cx)?;
                last_loc = loc;
                items.push(node);
            }
            Ok((items, Loc::span(first_loc, last_loc)))
        })();
        self.depth -= 1;
        res
    }

    #[cold]
    fn parse_non_math(&mut self, cx: &Cx) -> Result<(Vec<LatexNode>, Loc), ()> {
        self.depth += 1;
        if self.depth > MAX_NEST_DEPTH {
            self.set_error(self.cur_loc, format!("LaTeX nesting exceeds {MAX_NEST_DEPTH} levels"));
            self.depth -= 1;
            return Err(());
        }
        let res = (|| {
            let mut items = Vec::new();
            let (first, first_loc) = self.parse_item(cx)?;
            let mut last_loc = first_loc;
            items.push(first);
            while Self::can_start_item(&self.peek(cx).kind) {
                let (node, loc) = self.parse_item(cx)?;
                last_loc = loc;
                items.push(node);
            }
            Ok((items, Loc::span(first_loc, last_loc)))
        })();
        self.depth -= 1;
        res
    }

    #[cold]
    fn parse_one_items_elt(&mut self, cx: &Cx) -> Result<(LatexNode, Loc), ()> {
        match self.peek(cx).kind {
            TokKind::Char(b'$') => {
                let open = self.next_token(cx);
                let saved = self.enter_math_mode();
                let (body, _) = self.parse_non_math(cx)?;
                let close = self.next_token(cx);
                if close.kind != TokKind::Char(b'$') {
                    self.unexpected_token(&close, Some("'$'"));
                    return Err(());
                }
                self.pop_mode(saved);
                let loc = Loc::span(open.loc, close.loc);
                Ok((LatexNode::List { elts: body, tag: "MATH", loc }, loc))
            }
            TokKind::TwoDollars => {
                let open = self.next_token(cx);
                let (body, _) = self.parse_non_math(cx)?;
                let close = self.next_token(cx);
                if close.kind != TokKind::TwoDollars {
                    self.unexpected_token(&close, Some("TWO_DOLLARS"));
                    return Err(());
                }
                let loc = Loc::span(open.loc, close.loc);
                Ok((LatexNode::List { elts: body, tag: "DISPLAYMATH", loc }, loc))
            }
            _ => self.parse_item(cx),
        }
    }

    #[cold]
    fn parse_item(&mut self, cx: &Cx) -> Result<(LatexNode, Loc), ()> {
        let tok = self.next_token(cx);
        match tok.kind {
            TokKind::Text => {
                self.xx_arg(Some(&tok.text));
                Ok((LatexNode::Atom { text: tok.text, tag: "TEXT", loc: Some(tok.loc) }, tok.loc))
            }
            TokKind::Char(b'[') => {
                Ok((LatexNode::Atom { text: b"[".to_vec(), tag: "TEXT", loc: Some(tok.loc) }, tok.loc))
            }
            TokKind::Char(b']') => {
                Ok((LatexNode::Atom { text: b"]".to_vec(), tag: "TEXT", loc: Some(tok.loc) }, tok.loc))
            }
            TokKind::Comment => Ok((LatexNode::Atom { text: tok.text, tag: "COMMENT", loc: Some(tok.loc) }, tok.loc)),
            TokKind::Macro => {
                self.xx_arg(None);
                Ok((LatexNode::Atom { text: tok.text, tag: "MACRO", loc: Some(tok.loc) }, tok.loc))
            }
            TokKind::Verb | TokKind::Verb2 => {
                Ok((LatexNode::Atom { text: tok.text, tag: "VERB", loc: Some(tok.loc) }, tok.loc))
            }
            TokKind::Begin => {
                let lbrace = self.next_token(cx);
                if lbrace.kind != TokKind::Char(b'{') {
                    self.unexpected_token(&lbrace, Some("'{'"));
                    return Err(());
                }
                let name = self.next_token(cx);
                if name.kind != TokKind::Text {
                    self.unexpected_token(&name, Some("TEXT"));
                    return Err(());
                }
                let rbrace = self.next_token(cx);
                if rbrace.kind != TokKind::Char(b'}') {
                    self.unexpected_token(&rbrace, Some("'}'"));
                    return Err(());
                }
                if self.verbatim_list.iter().any(|v| v == &name.text) {
                    let mut end_seq = b"\\end{".to_vec();
                    end_seq.extend_from_slice(&name.text);
                    end_seq.push(b'}');
                    self.in_verb_env = Some(end_seq);
                } else {
                    self.in_verb_env = None;
                }
                let body =
                    if Self::can_start_items(&self.peek(cx).kind) { Some(self.parse_items(cx)?.0) } else { None };
                let end_tok = self.next_token(cx);
                if end_tok.kind != TokKind::End {
                    self.unexpected_token(&end_tok, Some("END"));
                    return Err(());
                }
                let el = self.next_token(cx);
                if el.kind != TokKind::Char(b'{') {
                    self.unexpected_token(&el, Some("'{'"));
                    return Err(());
                }
                let ename = self.next_token(cx);
                if ename.kind != TokKind::Text {
                    self.unexpected_token(&ename, Some("TEXT"));
                    return Err(());
                }
                let er = self.next_token(cx);
                if er.kind != TokKind::Char(b'}') {
                    self.unexpected_token(&er, Some("'}'"));
                    return Err(());
                }
                let loc = Loc::span(tok.loc, er.loc);
                if name.text != ename.text {
                    let b = String::from_utf8_lossy(&name.text);
                    let e = String::from_utf8_lossy(&ename.text);
                    self.set_error(
                        er.loc,
                        format!("\\begin{{{b}}} at {}:{} ended by \\end{{{e}}}", loc.first_line, loc.first_column),
                    );
                    return Err(());
                }
                if ename.text == b"document" {
                    self.xxungetc(R_EOF);
                }
                Ok((LatexNode::Env { name: name.text, body, loc }, loc))
            }
            TokKind::Char(b'{') => {
                let body = if self.peek(cx).kind == TokKind::Char(b'}') { Vec::new() } else { self.parse_items(cx)?.0 };
                let close = self.next_token(cx);
                if close.kind != TokKind::Char(b'}') {
                    self.unexpected_token(&close, Some("'}'"));
                    return Err(());
                }
                self.xx_arg(None);
                let loc = Loc::span(tok.loc, close.loc);
                Ok((LatexNode::List { elts: body, tag: "BLOCK", loc }, loc))
            }
            TokKind::NewCmd | TokKind::NewEnv | TokKind::LetOrDef => {
                let saved = match tok.kind {
                    TokKind::NewCmd => self.push_mode(2, 1, 0, 0),
                    TokKind::NewEnv => self.push_mode(3, 1, 0, 0),
                    TokKind::LetOrDef => self.push_mode(2, 1, 0, 1),
                    _ => unreachable!(),
                };
                let (mut items, _) = self.parse_items(cx)?;
                let eoa = self.next_token(cx);
                if eoa.kind != TokKind::EndOfArgs {
                    self.unexpected_token(&eoa, Some("END_OF_ARGS"));
                    return Err(());
                }
                self.pop_mode(saved);
                let loc = Loc::span(tok.loc, eoa.loc);
                let mut elts = Vec::with_capacity(items.len() + 1);
                elts.push(LatexNode::Atom { text: tok.text, tag: "MACRO", loc: Some(tok.loc) });
                elts.append(&mut items);
                Ok((LatexNode::List { elts, tag: "DEFINITION", loc }, loc))
            }
            TokKind::Error => Err(()),
            _ => {
                self.unexpected_token(&tok, None);
                Err(())
            }
        }
    }

    #[cold]
    fn parse_init(&mut self, cx: &Cx) -> Result<(Option<Vec<LatexNode>>, Loc), ()> {
        if self.peek(cx).kind == TokKind::EndOfInput {
            let eof = self.next_token(cx);
            return Ok((None, eof.loc));
        }
        let (items, items_loc) = self.parse_items(cx)?;
        let eof = self.next_token(cx);
        if eof.kind != TokKind::EndOfInput {
            self.unexpected_token(&eof, Some("END_OF_INPUT"));
            return Err(());
        }
        Ok((Some(items), Loc::span(items_loc, eof.loc)))
    }
}

#[cold]
fn make_srcref<'g>(cx: &'g Cx, loc: Loc, srcfile: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    let mut v = cx.alloc_copy(&[
        loc.first_line,
        loc.first_byte,
        loc.last_line,
        loc.last_byte,
        loc.first_column,
        loc.last_column,
    ])?;
    let cls = mk_str_ascii(cx, "srcref")?;
    let a = cx.cons_tagged(cls, cx.nil(), cx.sym(RSym::Class))?;
    let a = cx.cons_tagged(srcfile, a, cx.sym(RSym::Srcfile))?;
    v.set_attrib(a);
    v.set_object(true);
    Ok(v.finish().into())
}

#[cold]
fn alloc_list<'g>(cx: &'g Cx, elts: &[Ref<'g>]) -> Result<robigo_rtcore::FreshVec<'g, Ref<'g>>, NeedGc> {
    let mut v = cx.alloc_vector::<Ref<'g>>(elts.len())?;
    for (i, &e) in elts.iter().enumerate() {
        v.set(i, e);
    }
    Ok(v)
}

#[cold]
fn mk_str_utf8<'g>(cx: &'g Cx, bytes: &[u8]) -> Result<Ref<'g>, NeedGc> {
    let ch = cx.mk_char(bytes, Encoding::Utf8)?;
    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
    v.set(0, ch);
    Ok(v.finish().into())
}

#[cold]
fn mk_str_ascii<'g>(cx: &'g Cx, s: &str) -> Result<Ref<'g>, NeedGc> {
    let ch = cx.mk_char(s.as_bytes(), Encoding::Native)?;
    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
    v.set(0, ch);
    Ok(v.finish().into())
}

#[cold]
fn build_node<'g>(cx: &'g Cx, node: &LatexNode, srcfile: Ref<'g>, tag_sym: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    let tag_sym = tag_sym.as_sym().unwrap();
    match node {
        LatexNode::Atom { text, tag, loc } => {
            let ch = cx.mk_char(text, Encoding::Utf8)?;
            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
            v.set(0, ch);
            let tag_val = mk_str_ascii(cx, tag)?;
            let mut a = cx.cons_tagged(tag_val, cx.nil(), tag_sym)?;
            if let Some(l) = loc {
                let sr = make_srcref(cx, *l, srcfile)?;
                a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            }
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        LatexNode::List { elts, tag, loc } => {
            let mut built = Vec::with_capacity(elts.len());
            for e in elts {
                built.push(build_node(cx, e, srcfile, tag_sym.into())?);
            }
            let mut v = alloc_list(cx, &built)?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            let tag_val = mk_str_ascii(cx, tag)?;
            let a = cx.cons_tagged(tag_val, cx.nil(), tag_sym)?;
            let a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        LatexNode::Env { name, body, loc } => {
            let name_s = mk_str_utf8(cx, name)?;
            let body_s = match body {
                Some(elts) => {
                    let mut built = Vec::with_capacity(elts.len());
                    for e in elts {
                        built.push(build_node(cx, e, srcfile, tag_sym.into())?);
                    }
                    alloc_list(cx, &built)?.finish().into()
                }
                None => cx.nil(),
            };
            let mut v = alloc_list(cx, &[name_s, body_s])?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            let tag_val = mk_str_ascii(cx, "ENVIRONMENT")?;
            let a = cx.cons_tagged(tag_val, cx.nil(), tag_sym)?;
            let a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
    }
}

/// `.External2(C_parseLatex, text, srcfile, verbose, verbatim, kwd_list, kwd_type)`
// R: tools/src/gramLatex.y:parseLatex
#[cold]
pub(crate) fn parse_latex(
    cx: &mut Cx,
    s: Scope<'_>,
    _call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    _env: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    // Unpack pairlist: CDR(args) gives (text, srcfile, verbose, verbatim, kwd_list, kwd_type)
    let mut items = Vec::with_capacity(6);
    {
        let mut cur = args.bind(cx).as_cons().map(|c| c.cdr()).unwrap_or_else(|| cx.nil());
        for _ in 0..6 {
            let Some(cell) = cur.as_cons() else {
                return Err(cx.error("invalid arguments to 'parseLatex'"));
            };
            items.push(s.root(cx, cell.car()));
            cur = cell.cdr();
        }
    }
    let text_arg = items[0];
    let srcfile = items[1];
    let verbose_arg = items[2];
    let verbatim_arg = items[3];
    let kwd_list_arg = items[4];
    let kwd_type_arg = items[5];

    if verbose_arg.bind(cx).sexptype() != LGLSXP || verbose_arg.bind(cx).len() != Some(1) {
        return Err(cx.error("invalid 'verbose' value"));
    }
    let debug_tokens = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, verbose_arg)? != 0;

    let input_res = {
        match text_arg.bind(cx).as_vector::<Char<'_>>() {
            Some(v) if !v.is_empty() => {
                robigo_rtbuiltins::text::to_utf8(robigo_rtbuiltins::coerce::text(v.get(0)), cx.locale())
                    .map(|b| b.into_owned())
                    .map_err(|m| m.to_string())
            }
            _ => Err("invalid 'text' value".to_owned()),
        }
    };
    let input = match input_res {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };

    let verbatim_list: Vec<Vec<u8>> = verbatim_arg
        .bind(cx)
        .as_vector::<Char<'_>>()
        .map(|v| (0..v.len()).map(|i| v.get(i).bytes().to_vec()).collect())
        .unwrap_or_default();

    let kwd_list: Vec<Vec<u8>> = kwd_list_arg
        .bind(cx)
        .as_vector::<Char<'_>>()
        .map(|v| (0..v.len()).map(|i| v.get(i).bytes().to_vec()).collect())
        .unwrap_or_default();

    let kwd_type: Vec<i32> =
        kwd_type_arg.bind(cx).as_vector::<i32>().map(|v| (0..v.len()).map(|i| v.get(i)).collect()).unwrap_or_default();

    let mut parser = LatexParser::new(input, debug_tokens, verbatim_list, kwd_list, kwd_type);
    let parsed = parser.parse_init(cx);
    let (nodes, full_loc) = match parsed {
        Ok(res) => res,
        Err(()) => {
            let msg = parser.error_msg.unwrap_or_else(|| "Parse error".to_owned());
            return Err(cx.error(&msg));
        }
    };

    crate::memory::build(cx, s, |cx| {
        let tag_sym: Ref<'_> = cx.install(b"latex_tag")?.into();
        let src = srcfile.bind(cx);
        let built: Vec<Ref<'_>> = match &nodes {
            Some(list) => {
                let mut out = Vec::with_capacity(list.len());
                for n in list {
                    out.push(build_node(cx, n, src, tag_sym)?);
                }
                out
            }
            None => {
                let empty = LatexNode::Atom { text: Vec::new(), tag: "TEXT", loc: None };
                vec![build_node(cx, &empty, src, tag_sym)?]
            }
        };
        let mut res = alloc_list(cx, &built)?;
        let cls = mk_str_ascii(cx, "LaTeX")?;
        let sr = make_srcref(cx, full_loc, src)?;
        let a = cx.cons_tagged(sr, cx.nil(), cx.sym(RSym::Srcref))?;
        let a = cx.cons_tagged(cls, a, cx.sym(RSym::Class))?;
        res.set_attrib(a);
        res.set_object(true);
        Ok(res.finish().into())
    })
}
