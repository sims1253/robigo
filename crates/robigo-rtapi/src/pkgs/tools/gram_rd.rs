//! Pure-Rust port of GNU R's `tools/src/gramRd.y`: `parseRd` and `deparseRd`.
//!
//! All parser state is stack-allocated per call (no `static mut` or
//! `thread_local!`), making it completely reentrant and isolate-safe.

use robigo_heap::NA_LOGICAL;
use robigo_rt::rconn::RconnC;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, NeedGc, RResult, RSym, Ref, Root, Scope, Sexp};

// Exact Bison token IDs from gramRd.c so the `macros` environment matches GNU R 4.6.2.
const END_OF_INPUT: i32 = 258;
const ERROR_TOK: i32 = 259;
const SECTIONHEADER: i32 = 260;
const RSECTIONHEADER: i32 = 261;
const VSECTIONHEADER: i32 = 262;
const SECTIONHEADER2: i32 = 263;
const RCODEMACRO: i32 = 264;
const SEXPR: i32 = 265;
const RDOPTS: i32 = 266;
const LATEXMACRO: i32 = 267;
const VERBMACRO: i32 = 268;
const OPTMACRO: i32 = 269;
const ESCAPE: i32 = 270;
const LISTSECTION: i32 = 271;
const ITEMIZE: i32 = 272;
const DESCRIPTION: i32 = 273;
const NOITEM: i32 = 274;
const LATEXMACRO2: i32 = 275;
const VERBMACRO2: i32 = 276;
const VERBLATEX: i32 = 277;
const LATEXMACRO3: i32 = 278;
const NEWCOMMAND: i32 = 279;
const USERMACRO: i32 = 280;
const USERMACRO9: i32 = 289;
const IFDEF: i32 = 290;
const ENDIF: i32 = 291;
const TEXT: i32 = 292;
const RCODE: i32 = 293;
const VERB: i32 = 294;
const COMMENT: i32 = 295;
const UNKNOWN: i32 = 296;

const RLIKE: i32 = 1;
const LATEXLIKE: i32 = 2;
const VERBATIM: i32 = 3;
const INOPTION: i32 = 4;
const COMMENTMODE: i32 = 5;
const UNKNOWNMODE: i32 = 6;

const STATIC: i32 = 0;
const HAS_IFDEF: i32 = 1;
const HAS_SEXPR: i32 = 2;

const R_EOF: i32 = -1;
const START_MACRO: i32 = -2;
const END_MACRO: i32 = -3;
const DIRECTIVE_LEN: usize = 7;
const PUSHBACK_BUFSIZE: usize = 32;

const KEYWORDS: &[(&[u8], i32)] = &[
    // Sections with LaTeX-like text
    (b"\\author", SECTIONHEADER),
    (b"\\concept", SECTIONHEADER),
    (b"\\description", SECTIONHEADER),
    (b"\\details", SECTIONHEADER),
    (b"\\docType", SECTIONHEADER),
    (b"\\encoding", SECTIONHEADER),
    (b"\\format", SECTIONHEADER),
    (b"\\keyword", SECTIONHEADER),
    (b"\\note", SECTIONHEADER),
    (b"\\references", SECTIONHEADER),
    (b"\\section", SECTIONHEADER2),
    (b"\\seealso", SECTIONHEADER),
    (b"\\source", SECTIONHEADER),
    (b"\\title", SECTIONHEADER),
    // Sections with R-like text
    (b"\\examples", RSECTIONHEADER),
    (b"\\usage", RSECTIONHEADER),
    // Sections with verbatim text
    (b"\\alias", VSECTIONHEADER),
    (b"\\name", VSECTIONHEADER),
    (b"\\synopsis", VSECTIONHEADER),
    (b"\\Rdversion", VSECTIONHEADER),
    // Escapes
    (b"\\cr", ESCAPE),
    (b"\\dots", ESCAPE),
    (b"\\ldots", ESCAPE),
    (b"\\R", ESCAPE),
    (b"\\tab", ESCAPE),
    // One LaTeX-like arg
    (b"\\abbr", LATEXMACRO),
    (b"\\acronym", LATEXMACRO),
    (b"\\bold", LATEXMACRO),
    (b"\\cite", LATEXMACRO),
    (b"\\command", LATEXMACRO),
    (b"\\dfn", LATEXMACRO),
    (b"\\dQuote", LATEXMACRO),
    (b"\\email", LATEXMACRO),
    (b"\\emph", LATEXMACRO),
    (b"\\file", LATEXMACRO),
    (b"\\pkg", LATEXMACRO),
    (b"\\sQuote", LATEXMACRO),
    (b"\\strong", LATEXMACRO),
    (b"\\var", LATEXMACRO),
    // List sections / item environments
    (b"\\arguments", LISTSECTION),
    (b"\\value", LISTSECTION),
    (b"\\describe", DESCRIPTION),
    (b"\\enumerate", ITEMIZE),
    (b"\\itemize", ITEMIZE),
    (b"\\item", NOITEM),
    // Two LaTeX-like args
    (b"\\enc", LATEXMACRO2),
    (b"\\if", LATEXMACRO2),
    (b"\\method", LATEXMACRO2),
    (b"\\S3method", LATEXMACRO2),
    (b"\\S4method", LATEXMACRO2),
    (b"\\tabular", LATEXMACRO2),
    (b"\\subsection", LATEXMACRO2),
    // One verbatim + one LaTeX-like arg
    (b"\\href", VERBLATEX),
    // Three LaTeX-like args
    (b"\\ifelse", LATEXMACRO3),
    // Optional bracketed option + one LaTeX-like arg
    (b"\\link", OPTMACRO),
    (b"\\linkS4class", OPTMACRO),
    (b"\\linkS4methods", OPTMACRO),
    // R-like text arg
    (b"\\code", RCODEMACRO),
    (b"\\dontshow", RCODEMACRO),
    (b"\\donttest", RCODEMACRO),
    (b"\\dontdiff", RCODEMACRO),
    (b"\\testonly", RCODEMACRO),
    // Sexpr & RdOpts
    (b"\\Sexpr", SEXPR),
    (b"\\RdOpts", RDOPTS),
    // Verbatim macros
    (b"\\dontrun", VERBMACRO),
    (b"\\env", VERBMACRO),
    (b"\\kbd", VERBMACRO),
    (b"\\option", VERBMACRO),
    (b"\\out", VERBMACRO),
    (b"\\preformatted", VERBMACRO),
    (b"\\samp", VERBMACRO),
    (b"\\special", RCODEMACRO),
    (b"\\url", VERBMACRO),
    (b"\\verb", VERBMACRO),
    // One or two verbatim args
    (b"\\eqn", VERBMACRO2),
    (b"\\deqn", VERBMACRO2),
    (b"\\figure", VERBMACRO2),
    // Conditionals
    (b"#ifdef", IFDEF),
    (b"#ifndef", IFDEF),
    (b"#endif", ENDIF),
    // User-defined macros
    (b"\\newcommand", NEWCOMMAND),
    (b"\\renewcommand", NEWCOMMAND),
];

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

#[derive(Clone, Debug)]
struct Token {
    kind: i32,
    text: Vec<u8>,
    loc: Loc,
}

#[derive(Clone, Copy)]
struct SavedMode {
    mode: i32,
    item_type: i32,
    brace_depth: i32,
    in_r_string: i32,
    quote_line: i32,
    quote_col: i32,
    in_eqn: bool,
}

enum RdNode {
    Atom { text: Vec<u8>, tag: &'static str, loc: Loc, flag: i32 },
    Markup { tag: Vec<u8>, elts: Vec<RdNode>, option: Option<Box<RdNode>>, loc: Loc, flag: i32 },
    MarkupMulti { tag: Vec<u8>, args: Vec<(Vec<RdNode>, i32)>, loc: Loc, flag: i32 },
    NewCommand { val: i32, cmd: Vec<u8>, defn: Vec<u8>, loc: Loc },
    UserMacro { elts: Vec<Vec<u8>>, macro_name: Vec<u8>, loc: Loc },
}

impl RdNode {
    fn flag(&self) -> i32 {
        match self {
            RdNode::Atom { flag, .. } | RdNode::Markup { flag, .. } | RdNode::MarkupMulti { flag, .. } => *flag,
            RdNode::NewCommand { .. } | RdNode::UserMacro { .. } => 0,
        }
    }

    fn is_comment(&self) -> bool {
        matches!(self, RdNode::Atom { tag: "COMMENT", .. })
    }
}

struct RdParser<'s> {
    con: *mut RconnC,
    last_getc: i32,
    in_r_string: i32,
    quote_line: i32,
    quote_col: i32,
    in_eqn: bool,
    newline_in_string: i32,
    lineno: i32,
    byteno: i32,
    colno: i32,
    mode: i32,
    item_type: i32,
    brace_depth: i32,
    debug_tokens: bool,
    basename: String,
    src_filename: String,
    w_calls: bool,
    warn_dups: bool,
    macro_env: Root<'s>,
    srcfile: Root<'s>,
    pushback: Vec<i32>,
    macrolevel: i32,
    prevpos: usize,
    prevlines: [i32; PUSHBACK_BUFSIZE],
    prevcols: [i32; PUSHBACK_BUFSIZE],
    prevbytes: [i32; PUSHBACK_BUFSIZE],
    peeked: Option<Token>,
    cur_loc: Loc,
    had_error: bool,
}

#[cold]
fn tok_name(tok: i32) -> &'static str {
    match tok {
        END_OF_INPUT => "END_OF_INPUT",
        ERROR_TOK => "ERROR",
        SECTIONHEADER => "SECTIONHEADER",
        RSECTIONHEADER => "RSECTIONHEADER",
        VSECTIONHEADER => "VSECTIONHEADER",
        SECTIONHEADER2 => "SECTIONHEADER2",
        RCODEMACRO => "RCODEMACRO",
        SEXPR => "SEXPR",
        RDOPTS => "RDOPTS",
        LATEXMACRO => "LATEXMACRO",
        VERBMACRO => "VERBMACRO",
        OPTMACRO => "OPTMACRO",
        ESCAPE => "ESCAPE",
        LISTSECTION => "LISTSECTION",
        ITEMIZE => "ITEMIZE",
        DESCRIPTION => "DESCRIPTION",
        NOITEM => "NOITEM",
        LATEXMACRO2 => "LATEXMACRO2",
        VERBMACRO2 => "VERBMACRO2",
        VERBLATEX => "VERBLATEX",
        LATEXMACRO3 => "LATEXMACRO3",
        NEWCOMMAND => "NEWCOMMAND",
        USERMACRO => "USERMACRO",
        281 => "USERMACRO1",
        282 => "USERMACRO2",
        283 => "USERMACRO3",
        284 => "USERMACRO4",
        285 => "USERMACRO5",
        286 => "USERMACRO6",
        287 => "USERMACRO7",
        288 => "USERMACRO8",
        USERMACRO9 => "USERMACRO9",
        IFDEF => "IFDEF",
        ENDIF => "ENDIF",
        TEXT => "TEXT",
        RCODE => "RCODE",
        VERB => "VERB",
        COMMENT => "COMMENT",
        UNKNOWN => "UNKNOWN",
        123 => "'{'",
        125 => "'}'",
        91 => "'['",
        93 => "']'",
        _ => "input",
    }
}

#[cold]
fn tok_user_name(tok: i32) -> &'static str {
    match tok {
        SECTIONHEADER | RSECTIONHEADER | VSECTIONHEADER | LISTSECTION | SECTIONHEADER2 => "section header",
        LATEXMACRO | LATEXMACRO2 | LATEXMACRO3 | RCODEMACRO | VERBMACRO | VERBMACRO2 | ESCAPE | ITEMIZE | OPTMACRO
        | DESCRIPTION => "macro",
        IFDEF => "conditional",
        VERB => "VERBATIM TEXT",
        other => tok_name(other),
    }
}

#[cold]
fn closing_raw_string_delim(c: i32) -> i32 {
    match c {
        0x28 => 0x29, // '(' -> ')'
        0x7B => 0x7D, // '{' -> '}'
        0x5B => 0x5D, // '[' -> ']'
        0x7C => 0x7C, // '|' -> '|'
        _ => 0,
    }
}

impl<'s> RdParser<'s> {
    #[cold]
    fn con_getc(&mut self, cx: &mut Cx) -> RResult<i32> {
        let mut c = robigo_rt::connections::rconn_fgetc(cx, self.con)?;
        if c == -1 && self.last_getc != b'\n' as i32 {
            c = b'\n' as i32;
        }
        self.last_getc = c;
        Ok(c)
    }

    #[cold]
    fn xxgetc(&mut self, cx: &mut Cx) -> RResult<i32> {
        let c = loop {
            let ch = if let Some(p) = self.pushback.pop() {
                if p == START_MACRO {
                    self.macrolevel += 1;
                    if self.macrolevel > 1000 {
                        return Err(cx.error("macros nested too deeply: infinite recursion?"));
                    }
                    continue;
                } else if p == END_MACRO {
                    self.macrolevel -= 1;
                    continue;
                }
                p
            } else {
                self.con_getc(cx)?
            };
            break ch;
        };

        if self.macrolevel == 0 {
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
                return Ok(R_EOF);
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
        }
        Ok(c)
    }

    #[cold]
    fn xxungetc(&mut self, c: i32) {
        if c == END_MACRO {
            self.macrolevel += 1;
        }
        if self.macrolevel == 0 {
            self.lineno = self.prevlines[self.prevpos];
            self.byteno = self.prevbytes[self.prevpos];
            self.colno = self.prevcols[self.prevpos];
            self.prevpos = (self.prevpos + PUSHBACK_BUFSIZE - 1) % PUSHBACK_BUFSIZE;
        }
        if c == START_MACRO {
            self.macrolevel -= 1;
        }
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
    fn warn_msg(&self, cx: &mut Cx, msg: &str) -> RResult<()> {
        if self.w_calls { cx.warning(msg) } else { cx.warning_call(None, msg) }
    }

    #[cold]
    fn warn_newline(&self, cx: &mut Cx) -> RResult<()> {
        if self.newline_in_string != 0 {
            self.warn_msg(
                cx,
                &format!("newline within quoted string at {}:{}", self.basename, self.newline_in_string),
            )?;
        }
        Ok(())
    }

    #[cold]
    fn yyerror(&mut self, cx: &mut Cx, loc: Loc, msg: &str) -> RResult<()> {
        self.warn_newline(cx)?;
        let full = if loc.first_line != loc.last_line {
            format!("{}:{}-{}: {msg}", self.src_filename, loc.first_line, loc.last_line)
        } else {
            format!("{}:{}: {msg}", self.src_filename, loc.first_line)
        };
        self.warn_msg(cx, &full)
    }

    #[cold]
    fn unexpected(&mut self, cx: &mut Cx, tok: &Token, expecting: Option<&str>) -> RResult<()> {
        let mut msg = if tok.kind < 256 {
            format!("unexpected {}", tok_user_name(tok.kind))
        } else {
            let s = String::from_utf8_lossy(&tok.text);
            format!("unexpected {} '{s}'", tok_user_name(tok.kind))
        };
        if let Some(exp) = expecting {
            msg.push_str(", expecting ");
            msg.push_str(exp);
        }
        self.yyerror(cx, tok.loc, &msg)
    }

    #[cold]
    fn keyword_lookup(&self, cx: &mut Cx, name: &[u8]) -> RResult<i32> {
        cx.scope(|cx, s| {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
            let val = s.capture(cx, |cx, o| cx.find_var(sym, self.macro_env, o))?;
            let r = val.bind(cx);
            if r.sexptype() == SYMSXP && r == cx.unbound() {
                return Ok(UNKNOWN);
            }
            if let Some(iv) = r.as_vector::<i32>()
                && !iv.is_empty()
            {
                return Ok(iv.get(0));
            }
            Ok(UNKNOWN)
        })
    }

    #[cold]
    fn user_macro_lookup(&self, cx: &mut Cx, name: &[u8]) -> RResult<Option<Vec<u8>>> {
        cx.scope(|cx, s| {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
            let val = s.capture(cx, |cx, o| cx.find_var(sym, self.macro_env, o))?;
            let r = val.bind(cx);
            if r.sexptype() == SYMSXP && r == cx.unbound() {
                let sname = String::from_utf8_lossy(name);
                return Err(cx.error(&format!("Unable to find macro {sname}")));
            }
            let mut cur = val.bind(cx).attrib();
            while let Some(cell) = cur.and_then(|r| r.as_cons()) {
                if cell.tag().as_sym().is_some_and(|t| t.name_bytes() == b"definition") {
                    if let Some(sv) = cell.car().as_vector::<Char<'_>>()
                        && !sv.is_empty()
                    {
                        return Ok(Some(sv.get(0).bytes().to_vec()));
                    }
                    break;
                }
                cur = Some(cell.cdr());
            }
            Ok(None)
        })
    }

    #[cold]
    fn push_mode(&mut self, newmode: i32, newitem: i32, neweqn: bool) -> SavedMode {
        let saved = SavedMode {
            mode: self.mode,
            item_type: self.item_type,
            brace_depth: self.brace_depth,
            in_r_string: self.in_r_string,
            quote_line: self.quote_line,
            quote_col: self.quote_col,
            in_eqn: self.in_eqn,
        };
        self.mode = newmode;
        self.item_type = newitem;
        self.brace_depth = 0;
        self.in_r_string = 0;
        self.in_eqn = neweqn;
        saved
    }

    #[cold]
    fn pop_mode(&mut self, saved: SavedMode) {
        self.mode = saved.mode;
        self.item_type = saved.item_type;
        self.brace_depth = saved.brace_depth;
        self.in_r_string = saved.in_r_string;
        self.quote_line = saved.quote_line;
        self.quote_col = saved.quote_col;
        self.in_eqn = saved.in_eqn;
    }

    #[cold]
    fn lex_text(&mut self, cx: &mut Cx, mut c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = Vec::new();
        loop {
            match c {
                0x5C => {
                    // '\\'
                    let la = self.xxgetc(cx)?;
                    if matches!(la, 0x7B | 0x7D | 0x25 | 0x5C) {
                        c = la;
                    } else {
                        self.xxungetc(la);
                        if la >= 0 && (la as u8).is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
                0x5D => {
                    // ']'
                    if self.mode == INOPTION {
                        break;
                    }
                }
                0x25 | 0x7B | 0x7D | R_EOF => break,
                _ => {}
            }
            buf.push(c as u8);
            if c == b'\n' as i32 {
                break;
            }
            c = self.xxgetc(cx)?;
        }
        if c != b'\n' as i32 {
            self.xxungetc(c);
        }
        Ok((TEXT, buf))
    }

    #[cold]
    fn lex_comment(&mut self, cx: &mut Cx, mut c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = Vec::new();
        loop {
            buf.push(c as u8);
            c = self.xxgetc(cx)?;
            if c == b'\n' as i32 || c == R_EOF {
                break;
            }
        }
        self.xxungetc(c);
        Ok((COMMENT, buf))
    }

    #[cold]
    fn lex_code(&mut self, cx: &mut Cx, mut c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = Vec::new();
        if c == b'{' as i32 && self.in_r_string == 0 {
            self.brace_depth -= 1;
        }
        if c == b'}' as i32 && self.in_r_string == 0 {
            self.brace_depth += 1;
        }
        loop {
            // Raw string r"..." / R"..."
            if self.in_r_string == 0 && (c == b'r' as i32 || c == b'R' as i32) {
                let la = self.xxgetc(cx)?;
                if la == b'"' as i32 || la == b'\'' as i32 {
                    buf.push(c as u8);
                    let quote = la;
                    self.in_r_string = quote;
                    self.quote_line = self.lineno;
                    self.quote_col = self.colno;
                    buf.push(quote as u8);
                    let mut ndash = 0usize;
                    loop {
                        c = self.xxgetc(cx)?;
                        if c == b'-' as i32 {
                            ndash += 1;
                            buf.push(c as u8);
                        } else {
                            break;
                        }
                    }
                    let delim = closing_raw_string_delim(c);
                    if delim != 0 {
                        loop {
                            while c != delim && c != R_EOF {
                                buf.push(c as u8);
                                c = self.xxgetc(cx)?;
                            }
                            if c == delim {
                                buf.push(c as u8);
                                let mut nndash = 0usize;
                                loop {
                                    c = self.xxgetc(cx)?;
                                    if c == b'-' as i32 {
                                        nndash += 1;
                                        buf.push(c as u8);
                                    } else {
                                        break;
                                    }
                                }
                                if nndash == ndash && c == quote {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    self.xxungetc(la);
                }
            }

            let mut escaped = false;
            if c == b'\\' as i32 {
                let la = self.xxgetc(cx)?;
                if la == b'\\' as i32 || la == b'%' as i32 {
                    c = la;
                    escaped = true;
                } else {
                    self.xxungetc(la);
                }
            }
            if (!escaped && c == b'%' as i32) || c == R_EOF {
                break;
            }
            if self.in_r_string != 0 {
                if c == b'\\' as i32 {
                    let la = self.xxgetc(cx)?;
                    if la == b'\\' as i32 {
                        let la2 = self.xxgetc(cx)?;
                        if la2 == self.in_r_string || la2 == b'\\' as i32 {
                            buf.push(c as u8);
                            c = la2;
                            escaped = true;
                        } else {
                            self.xxungetc(la2);
                            self.xxungetc(b'\\' as i32);
                        }
                    } else if la == self.in_r_string {
                        buf.push(c as u8);
                        c = la;
                        escaped = true;
                    } else if !escaped && (la == b'l' as i32 || la == b'v' as i32) {
                        self.xxungetc(la);
                        break;
                    } else {
                        self.xxungetc(la);
                    }
                }
                if !escaped && c == self.in_r_string {
                    self.in_r_string = 0;
                }
            } else {
                if c == b'#' as i32 {
                    let mut esc_c;
                    loop {
                        esc_c = false;
                        buf.push(c as u8);
                        c = self.xxgetc(cx)?;
                        if c == b'\\' as i32 {
                            let la = self.xxgetc(cx)?;
                            if matches!(la, 0x5C | 0x25 | 0x7B | 0x7D) {
                                c = la;
                                esc_c = true;
                            } else {
                                self.xxungetc(la);
                            }
                        }
                        if c == b'{' as i32 && !esc_c {
                            self.brace_depth += 1;
                        } else if c == b'}' as i32 && !esc_c {
                            self.brace_depth -= 1;
                        }
                        if c == b'\n' as i32 || c == R_EOF || self.brace_depth <= 0 {
                            break;
                        }
                    }
                    if c == b'}' as i32 && !esc_c {
                        self.brace_depth += 1;
                    }
                }
                if c == b'\'' as i32 || c == b'"' as i32 || c == b'`' as i32 {
                    self.in_r_string = c;
                    self.quote_line = self.lineno;
                    self.quote_col = self.colno;
                } else if c == b'\\' as i32 && !escaped {
                    let la = self.xxgetc(cx)?;
                    if la == b'{' as i32 || la == b'}' as i32 {
                        c = la;
                    } else if la >= 0 && (la as u8).is_ascii_alphabetic() {
                        self.xxungetc(la);
                        c = b'\\' as i32;
                        break;
                    } else {
                        buf.push(b'\\');
                        c = la;
                    }
                } else if c == b'{' as i32 {
                    self.brace_depth += 1;
                } else if c == b'}' as i32 {
                    if self.brace_depth == 1 {
                        break;
                    } else {
                        self.brace_depth -= 1;
                    }
                } else if c == R_EOF {
                    break;
                }
            }
            buf.push(c as u8);
            if c == b'\n' as i32 {
                if self.in_r_string != 0 && self.newline_in_string == 0 {
                    self.newline_in_string = self.lineno - 1;
                }
                break;
            }
            c = self.xxgetc(cx)?;
        }
        if c != b'\n' as i32 {
            self.xxungetc(c);
        }
        Ok((RCODE, buf))
    }

    #[cold]
    fn lex_markup(&mut self, cx: &mut Cx, c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = vec![c as u8];
        let mut next = self.xxgetc(cx)?;
        while next >= 0 && (next as u8).is_ascii_alphanumeric() {
            buf.push(next as u8);
            next = self.xxgetc(cx)?;
        }
        let mut retval = 0i32;
        for attempt in 1..=2 {
            if buf.len() == 1 {
                if next != R_EOF {
                    buf.push(next as u8);
                }
                retval = TEXT;
                next = self.xxgetc(cx)?;
                break;
            }
            retval = self.keyword_lookup(cx, &buf)?;
            if retval == UNKNOWN && attempt == 1 {
                while buf.len() > 1 && buf.last().is_some_and(u8::is_ascii_digit) {
                    self.xxungetc(next);
                    next = buf.pop().unwrap() as i32;
                }
            } else {
                if retval == NOITEM {
                    retval = self.item_type;
                }
                break;
            }
        }
        self.xxungetc(next);
        Ok((retval, buf))
    }

    #[cold]
    fn lex_ifdef(&mut self, cx: &mut Cx, c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = vec![c as u8];
        let mut next = self.xxgetc(cx)?;
        while next >= 0 && (next as u8).is_ascii_alphabetic() && buf.len() <= DIRECTIVE_LEN {
            buf.push(next as u8);
            next = self.xxgetc(cx)?;
        }
        self.xxungetc(next);
        let retval = self.keyword_lookup(cx, &buf)?;
        match retval {
            ENDIF => {
                loop {
                    let ch = self.xxgetc(cx)?;
                    if ch == b'\n' as i32 || ch == R_EOF {
                        break;
                    }
                }
                Ok((ENDIF, buf))
            }
            UNKNOWN => {
                for &b in buf[1..].iter().rev() {
                    self.xxungetc(b as i32);
                }
                let first = buf[0] as i32;
                match self.mode {
                    RLIKE => self.lex_code(cx, first),
                    INOPTION | LATEXLIKE => self.lex_text(cx, first),
                    VERBATIM => self.lex_verb(cx, first),
                    _ => Ok((ERROR_TOK, Vec::new())),
                }
            }
            other => Ok((other, buf)),
        }
    }

    #[cold]
    fn lex_verb(&mut self, cx: &mut Cx, mut c: i32) -> RResult<(i32, Vec<u8>)> {
        let mut buf = Vec::new();
        if c == b'{' as i32 {
            self.brace_depth -= 1;
        }
        if c == b'}' as i32 {
            self.brace_depth += 1;
        }
        loop {
            let mut escaped = false;
            if c == b'\\' as i32 {
                let la = self.xxgetc(cx)?;
                if matches!(la, 0x5C | 0x25 | 0x7B | 0x7D) {
                    escaped = true;
                    if self.in_eqn {
                        buf.push(c as u8);
                    }
                    c = la;
                } else {
                    self.xxungetc(la);
                }
            }
            if c == R_EOF {
                break;
            }
            if !escaped {
                if c == b'%' as i32 && !self.in_eqn {
                    break;
                } else if c == b'{' as i32 {
                    self.brace_depth += 1;
                } else if c == b'}' as i32 {
                    if self.brace_depth == 1 {
                        break;
                    } else {
                        self.brace_depth -= 1;
                    }
                }
            }
            buf.push(c as u8);
            if c == b'\n' as i32 {
                break;
            }
            c = self.xxgetc(cx)?;
        }
        if c != b'\n' as i32 {
            self.xxungetc(c);
        }
        Ok((VERB, buf))
    }

    #[cold]
    fn next_token(&mut self, cx: &mut Cx) -> RResult<Token> {
        if let Some(t) = self.peeked.take() {
            return Ok(t);
        }
        let outside_literal = self.mode == LATEXLIKE || self.mode == INOPTION || self.brace_depth == 0;
        self.set_first_loc();
        let c = self.xxgetc(cx)?;

        let (kind, text) = match c {
            0x25 if !self.in_eqn => self.lex_comment(cx, c)?,
            0x5C if !self.in_eqn => {
                let la = self.xxgetc(cx)?;
                self.xxungetc(la);
                if la >= 0
                    && (la as u8).is_ascii_alphabetic()
                    && self.mode != VERBATIM
                    && (la == b'l' as i32 || la == b'v' as i32 || self.in_r_string == 0)
                {
                    self.lex_markup(cx, c)?
                } else {
                    self.lex_by_mode(cx, c)?
                }
            }
            R_EOF => {
                if self.in_r_string != 0 {
                    self.warn_newline(cx)?;
                    let q = self.in_r_string as u8 as char;
                    return Err(cx.error(&format!(
                        "Unexpected end of input (in {q} quoted string opened at {}:{}:{})",
                        self.basename, self.quote_line, self.quote_col
                    )));
                }
                (END_OF_INPUT, Vec::new())
            }
            0x23 if !self.in_eqn && self.cur_loc.first_column == 1 => self.lex_ifdef(cx, c)?,
            0x7B if self.in_r_string == 0 => {
                self.brace_depth += 1;
                if outside_literal { (0x7B, Vec::new()) } else { self.lex_by_mode(cx, c)? }
            }
            0x7D if self.in_r_string == 0 => {
                self.brace_depth -= 1;
                if outside_literal || self.brace_depth == 0 { (0x7D, Vec::new()) } else { self.lex_by_mode(cx, c)? }
            }
            0x5B | 0x5D if self.mode == INOPTION => (c, Vec::new()),
            _ => self.lex_by_mode(cx, c)?,
        };
        self.set_last_loc();
        let loc = self.cur_loc;
        if self.debug_tokens {
            let mut line = format!("{}:{}: {}", loc.first_line, loc.first_column, tok_name(kind));
            if self.in_r_string != 0 {
                let q = self.in_r_string as u8 as char;
                line.push_str(&format!("(in {q}{q})"));
            }
            if kind > 255 && kind != END_OF_INPUT {
                line.push_str(": ");
                line.push_str(&String::from_utf8_lossy(&text));
            }
            line.push('\n');
            cx.rprintf(line.as_bytes());
        }
        Ok(Token { kind, text, loc })
    }

    #[cold]
    fn lex_by_mode(&mut self, cx: &mut Cx, c: i32) -> RResult<(i32, Vec<u8>)> {
        match self.mode {
            RLIKE => self.lex_code(cx, c),
            INOPTION | LATEXLIKE => self.lex_text(cx, c),
            VERBATIM => self.lex_verb(cx, c),
            _ => Ok((ERROR_TOK, Vec::new())),
        }
    }

    #[cold]
    fn peek(&mut self, cx: &mut Cx) -> RResult<&Token> {
        if self.peeked.is_none() {
            let t = self.next_token(cx)?;
            self.peeked = Some(t);
        }
        Ok(self.peeked.as_ref().unwrap())
    }

    #[cold]
    fn parse_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let open = self.next_token(cx)?;
        if open.kind != b'{' as i32 {
            self.unexpected(cx, &open, Some("'{'"))?;
            self.had_error = true;
            return Ok((Vec::new(), 0, open.loc));
        }
        if self.peek(cx)?.kind == b'}' as i32 {
            let close = self.next_token(cx)?;
            return Ok((Vec::new(), 0, Loc::span(open.loc, close.loc)));
        }
        let (items, flag, _) = self.parse_arg_items(cx)?;
        let close = self.next_token(cx)?;
        if close.kind != b'}' as i32 {
            self.unexpected(cx, &close, Some("'}'"))?;
            if close.kind == END_OF_INPUT {
                return Ok((items, flag, Loc::span(open.loc, close.loc)));
            }
            // Error recovery: skip until '}' or EOF
            let mut last_loc;
            loop {
                let t = self.next_token(cx)?;
                last_loc = t.loc;
                if t.kind == b'}' as i32 || t.kind == END_OF_INPUT {
                    break;
                }
            }
            return Ok((items, flag, Loc::span(open.loc, last_loc)));
        }
        Ok((items, flag, Loc::span(open.loc, close.loc)))
    }

    #[cold]
    fn parse_latex_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(LATEXLIKE, UNKNOWN, false);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_latex_arg2(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(LATEXLIKE, UNKNOWN, false);
        let res = if self.peek(cx)?.kind == TEXT {
            let t = self.next_token(cx)?;
            self.warn_msg(
                cx,
                &format!("bad markup (extra space?) at {}:{}:{}", self.basename, t.loc.first_line, t.loc.first_column),
            )?;
            let loc = t.loc;
            (vec![RdNode::Atom { text: t.text, tag: "TEXT", loc, flag: 0 }], 0, loc)
        } else {
            self.parse_arg(cx)?
        };
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_item0_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(LATEXLIKE, ESCAPE, false);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_item2_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(LATEXLIKE, LATEXMACRO2, false);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_rlike_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(RLIKE, UNKNOWN, false);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_rlike_arg2(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let open = self.next_token(cx)?;
        if open.kind != b'{' as i32 {
            self.unexpected(cx, &open, Some("'{'"))?;
            self.had_error = true;
            return Ok((Vec::new(), 0, open.loc));
        }
        self.brace_depth -= 1;
        let saved = self.push_mode(RLIKE, UNKNOWN, false);
        self.brace_depth += 1;
        let (items, flag) = if self.peek(cx)?.kind == b'}' as i32 {
            (Vec::new(), 0)
        } else {
            let (it, fl, _) = self.parse_arg_items(cx)?;
            (it, fl)
        };
        let close = self.next_token(cx)?;
        self.pop_mode(saved);
        if close.kind != b'}' as i32 {
            self.unexpected(cx, &close, Some("'}'"))?;
        }
        Ok((items, flag, Loc::span(open.loc, close.loc)))
    }

    #[cold]
    fn parse_verbatim_arg(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(VERBATIM, UNKNOWN, false);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_verbatim_arg1(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(VERBATIM, UNKNOWN, true);
        let res = self.parse_arg(cx)?;
        self.pop_mode(saved);
        Ok(res)
    }

    #[cold]
    fn parse_verbatim_arg2(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let open = self.next_token(cx)?;
        self.brace_depth -= 1;
        let saved = self.push_mode(VERBATIM, UNKNOWN, false);
        self.brace_depth += 1;
        let (items, flag) = if self.peek(cx)?.kind == b'}' as i32 {
            (Vec::new(), 0)
        } else {
            let (it, fl, _) = self.parse_arg_items(cx)?;
            (it, fl)
        };
        let close = self.next_token(cx)?;
        self.pop_mode(saved);
        if close.kind != b'}' as i32 {
            self.unexpected(cx, &close, Some("'}'"))?;
        }
        Ok((items, flag, Loc::span(open.loc, close.loc)))
    }

    #[cold]
    fn parse_ifdef_target(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let saved = self.push_mode(LATEXLIKE, UNKNOWN, false);
        let t = self.next_token(cx)?;
        self.pop_mode(saved);
        if t.kind != TEXT {
            self.unexpected(cx, &t, Some("TEXT"))?;
            self.had_error = true;
            return Ok((Vec::new(), 0, t.loc));
        }
        let loc = t.loc;
        Ok((vec![RdNode::Atom { text: t.text, tag: "TEXT", loc, flag: 0 }], 0, loc))
    }

    #[cold]
    fn parse_option(&mut self, cx: &mut Cx) -> RResult<RdNode> {
        let _open = self.next_token(cx)?; // '['
        let item = self.parse_item(cx)?;
        let close = self.next_token(cx)?;
        if close.kind != b']' as i32 {
            self.unexpected(cx, &close, Some("']'"))?;
        }
        Ok(item)
    }

    #[cold]
    fn handle_newcommand(
        &mut self,
        cx: &mut Cx,
        cmd: Token,
        name_items: &[RdNode],
        defn_items: &[RdNode],
        loc: Loc,
    ) -> RResult<RdNode> {
        let name_bytes: Vec<u8> = match name_items.first() {
            Some(RdNode::Atom { text, .. }) => text.clone(),
            _ => Vec::new(),
        };
        let mut defn_buf = Vec::new();
        for n in defn_items {
            if let RdNode::Atom { text, .. } = n {
                defn_buf.extend_from_slice(text);
            }
        }
        if self.warn_dups {
            let prev = self.keyword_lookup(cx, &name_bytes)?;
            if prev != UNKNOWN && cmd.text.as_slice() != b"\\renewcommand" {
                let sname = String::from_utf8_lossy(&name_bytes);
                self.yyerror(cx, loc, &format!("Macro '{sname}' previously defined."))?;
            }
        }
        let mut maxarg = 0i32;
        for w in defn_buf.windows(2) {
            if w[0] == b'#' && w[1].is_ascii_digit() {
                maxarg = maxarg.max((w[1] - b'0') as i32);
            }
        }
        if maxarg > 4 {
            self.yyerror(cx, loc, "At most 4 arguments are allowed for user defined macros.")?;
        }
        let val = USERMACRO + maxarg;
        // Define in macro_env immediately so subsequent uses in the same file resolve it!
        cx.scope(|cx, s| {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&name_bytes)?.into())))?;
            let entry = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_copy(&[val])?;
                    let cmd_s = mk_str_utf8(cx, &cmd.text)?;
                    let def_s = mk_str_utf8(cx, &defn_buf)?;
                    let sr = make_srcref(cx, loc, self.srcfile.bind(cx))?;
                    let a = cx.cons_tagged(sr, cx.nil(), cx.sym(RSym::Srcref))?;
                    let def_sym = cx.install(b"definition")?;
                    let a = cx.cons_tagged(def_s, a, def_sym)?;
                    let tag_sym = cx.install(b"Rd_tag")?;
                    let a = cx.cons_tagged(cmd_s, a, tag_sym)?;
                    v.set_attrib(a);
                    Ok(v.finish().into())
                })
            })?;
            cx.define_var(sym, entry, self.macro_env)
        })?;
        Ok(RdNode::NewCommand { val, cmd: cmd.text, defn: defn_buf, loc })
    }

    #[cold]
    fn handle_usermacro(
        &mut self,
        cx: &mut Cx,
        macro_tok: Token,
        args_vec: Vec<Vec<RdNode>>,
        loc: Loc,
    ) -> RResult<RdNode> {
        let Some(defn) = self.user_macro_lookup(cx, &macro_tok.text)? else {
            let sname = String::from_utf8_lossy(&macro_tok.text);
            return Err(cx.error(&format!("No macro definition for '{sname}'.")));
        };
        let mut elts = Vec::with_capacity(args_vec.len() + 1);
        elts.push(defn.clone());
        for arg in &args_vec {
            if arg.is_empty() {
                elts.push(Vec::new());
            } else if arg.len() == 1 {
                if let RdNode::Atom { text, .. } = &arg[0] {
                    elts.push(text.clone());
                } else {
                    return Err(cx.error("internal error: invalid argument to xxusermacro"));
                }
            } else {
                let mut combined = Vec::new();
                for node in arg {
                    if let RdNode::Atom { text, .. } = node {
                        if !node.is_comment() {
                            combined.extend_from_slice(text);
                        }
                    } else {
                        return Err(cx.error("internal error: invalid argument to xxusermacro"));
                    }
                }
                elts.push(combined);
            }
        }

        // Push expanded macro onto input stream in reverse order
        self.xxungetc(END_MACRO);
        let mut idx = defn.len();
        while idx > 0 {
            if idx >= 2 && defn[idx - 2] == b'#' && defn[idx - 1].is_ascii_digit() {
                let which = (defn[idx - 1] - b'0') as usize;
                if which >= elts.len() {
                    let sname = String::from_utf8_lossy(&macro_tok.text);
                    return Err(cx.error(&format!("Not enough arguments passed to user macro '{sname}'")));
                }
                for &b in elts[which].iter().rev() {
                    self.xxungetc(b as i32);
                }
                idx -= 2;
            } else {
                self.xxungetc(defn[idx - 1] as i32);
                idx -= 1;
            }
        }
        self.xxungetc(START_MACRO);

        Ok(RdNode::UserMacro { elts, macro_name: macro_tok.text, loc })
    }

    #[cold]
    fn parse_usermacro(&mut self, cx: &mut Cx, tok: Token) -> RResult<RdNode> {
        if tok.kind == NEWCOMMAND {
            let (name, _, _) = self.parse_verbatim_arg1(cx)?;
            let (defn, _, end_loc) = self.parse_verbatim_arg(cx)?;
            let loc = Loc::span(tok.loc, end_loc);
            return self.handle_newcommand(cx, tok, &name, &defn, loc);
        }
        let nargs = (tok.kind - USERMACRO) as usize;
        let mut args = Vec::with_capacity(nargs);
        let mut last_loc = tok.loc;
        for _ in 0..nargs {
            let (a, _, l) = self.parse_verbatim_arg(cx)?;
            last_loc = l;
            args.push(a);
        }
        let loc = Loc::span(tok.loc, last_loc);
        self.handle_usermacro(cx, tok, args, loc)
    }

    #[cold]
    fn can_start_item(kind: i32) -> bool {
        matches!(
            kind,
            TEXT | RCODE
                | VERB
                | COMMENT
                | UNKNOWN
                | 0x7B // '{'
                | LATEXMACRO
                | LATEXMACRO2
                | LATEXMACRO3
                | ITEMIZE
                | DESCRIPTION
                | OPTMACRO
                | RCODEMACRO
                | SEXPR
                | VERBMACRO
                | VERBMACRO2
                | ESCAPE
                | IFDEF
                | VERBLATEX
                | NEWCOMMAND
                | USERMACRO..=USERMACRO9
        )
    }

    #[cold]
    fn can_start_section(kind: i32) -> bool {
        matches!(
            kind,
            VSECTIONHEADER
                | RDOPTS
                | RSECTIONHEADER
                | SECTIONHEADER
                | LISTSECTION
                | SECTIONHEADER2
                | IFDEF
                | SEXPR
                | COMMENT
                | TEXT
                | NEWCOMMAND
                | USERMACRO..=USERMACRO9
        )
    }

    #[cold]
    fn parse_arg_items(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let mut items = Vec::new();
        let mut flag = 0i32;
        let mut first_loc = None;
        let mut last_loc = Loc::default();
        loop {
            let k = self.peek(cx)?.kind;
            if k == b'}' as i32 || k == END_OF_INPUT || k == ENDIF || k == b']' as i32 {
                break;
            }
            if !Self::can_start_item(k) {
                let bad = self.next_token(cx)?;
                self.unexpected(cx, &bad, None)?;
                continue;
            }
            let item = self.parse_item(cx)?;
            let l = match &item {
                RdNode::Atom { loc, .. }
                | RdNode::Markup { loc, .. }
                | RdNode::MarkupMulti { loc, .. }
                | RdNode::NewCommand { loc, .. }
                | RdNode::UserMacro { loc, .. } => *loc,
            };
            if first_loc.is_none() {
                first_loc = Some(l);
            }
            last_loc = l;
            flag |= item.flag();
            items.push(item);
        }
        Ok((items, flag, Loc::span(first_loc.unwrap_or_default(), last_loc)))
    }

    #[cold]
    fn parse_item(&mut self, cx: &mut Cx) -> RResult<RdNode> {
        let k = self.peek(cx)?.kind;
        if k == b'{' as i32 {
            let (elts, flag, loc) = self.parse_arg(cx)?;
            return Ok(RdNode::Markup { tag: b"LIST".to_vec(), elts, option: None, loc, flag });
        }
        let tok = self.next_token(cx)?;
        match tok.kind {
            TEXT => Ok(RdNode::Atom { text: tok.text, tag: "TEXT", loc: tok.loc, flag: 0 }),
            RCODE => Ok(RdNode::Atom { text: tok.text, tag: "RCODE", loc: tok.loc, flag: 0 }),
            VERB => Ok(RdNode::Atom { text: tok.text, tag: "VERB", loc: tok.loc, flag: 0 }),
            COMMENT => Ok(RdNode::Atom { text: tok.text, tag: "COMMENT", loc: tok.loc, flag: 0 }),
            UNKNOWN => {
                let s = String::from_utf8_lossy(&tok.text);
                self.yyerror(cx, tok.loc, &format!("unknown macro '{s}'"))?;
                Ok(RdNode::Atom { text: tok.text, tag: "UNKNOWN", loc: tok.loc, flag: 0 })
            }
            LATEXMACRO => {
                let (elts, flag, l) = self.parse_latex_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            LATEXMACRO2 => {
                let (e1, f1, _) = self.parse_latex_arg(cx)?;
                let (e2, f2, l2) = self.parse_latex_arg2(cx)?;
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(e1, f1), (e2, f2)],
                    loc: Loc::span(tok.loc, l2),
                    flag: f1 | f2,
                })
            }
            LATEXMACRO3 => {
                let (e1, f1, _) = self.parse_latex_arg(cx)?;
                let (e2, f2, _) = self.parse_latex_arg2(cx)?;
                let (e3, f3, l3) = self.parse_latex_arg2(cx)?;
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(e1, f1), (e2, f2), (e3, f3)],
                    loc: Loc::span(tok.loc, l3),
                    flag: f1 | f2 | f3,
                })
            }
            ITEMIZE => {
                let (elts, flag, l) = self.parse_item0_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            DESCRIPTION => {
                let (elts, flag, l) = self.parse_item2_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            OPTMACRO => {
                let saved = self.push_mode(INOPTION, UNKNOWN, false);
                let opt =
                    if self.peek(cx)?.kind == b'[' as i32 { Some(Box::new(self.parse_option(cx)?)) } else { None };
                let (elts, mut flag, l) = self.parse_latex_arg(cx)?;
                self.pop_mode(saved);
                if let Some(ref o) = opt {
                    flag |= o.flag();
                }
                Ok(RdNode::Markup { tag: tok.text, elts, option: opt, loc: Loc::span(tok.loc, l), flag })
            }
            RCODEMACRO => {
                let (elts, flag, l) = self.parse_rlike_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            SEXPR => {
                let saved = self.push_mode(INOPTION, UNKNOWN, false);
                let opt =
                    if self.peek(cx)?.kind == b'[' as i32 { Some(Box::new(self.parse_option(cx)?)) } else { None };
                let (elts, mut flag, l) = self.parse_rlike_arg2(cx)?;
                self.pop_mode(saved);
                flag |= HAS_SEXPR;
                if let Some(ref o) = opt {
                    flag |= o.flag();
                }
                Ok(RdNode::Markup { tag: tok.text, elts, option: opt, loc: Loc::span(tok.loc, l), flag })
            }
            VERBMACRO => {
                let (elts, flag, l) = self.parse_verbatim_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            VERBMACRO2 => {
                let (e1, f1, l1) = self.parse_verbatim_arg1(cx)?;
                if self.peek(cx)?.kind == b'{' as i32 {
                    let (e2, f2, l2) = self.parse_verbatim_arg2(cx)?;
                    Ok(RdNode::MarkupMulti {
                        tag: tok.text,
                        args: vec![(e1, f1), (e2, f2)],
                        loc: Loc::span(tok.loc, l2),
                        flag: f1 | f2,
                    })
                } else {
                    Ok(RdNode::MarkupMulti {
                        tag: tok.text,
                        args: vec![(e1, f1)],
                        loc: Loc::span(tok.loc, l1),
                        flag: f1,
                    })
                }
            }
            ESCAPE => Ok(RdNode::Markup { tag: tok.text, elts: Vec::new(), option: None, loc: tok.loc, flag: STATIC }),
            IFDEF => {
                let (target, f1, _) = self.parse_ifdef_target(cx)?;
                let (body, f2, body_loc) = self.parse_arg_items(cx)?;
                let end_loc = if self.peek(cx)?.kind == ENDIF {
                    self.next_token(cx)?.loc
                } else {
                    let bad = self.next_token(cx)?;
                    self.unexpected(cx, &bad, Some("ENDIF"))?;
                    body_loc
                };
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(target, f1), (body, f2)],
                    loc: Loc::span(tok.loc, end_loc),
                    flag: HAS_IFDEF | f1 | f2,
                })
            }
            VERBLATEX => {
                let (e1, f1, _) = self.parse_verbatim_arg(cx)?;
                let (e2, f2, l2) = self.parse_latex_arg2(cx)?;
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(e1, f1), (e2, f2)],
                    loc: Loc::span(tok.loc, l2),
                    flag: f1 | f2,
                })
            }
            NEWCOMMAND | USERMACRO..=USERMACRO9 => self.parse_usermacro(cx, tok),
            _ => {
                self.unexpected(cx, &tok, None)?;
                Ok(RdNode::Atom { text: tok.text, tag: "UNKNOWN", loc: tok.loc, flag: 0 })
            }
        }
    }

    #[cold]
    fn parse_section_list(&mut self, cx: &mut Cx) -> RResult<(Vec<RdNode>, i32, Loc)> {
        let mut sections = Vec::new();
        let mut flag = 0i32;
        let mut first_loc = None;
        let mut last_loc = Loc::default();
        loop {
            let k = self.peek(cx)?.kind;
            if k == END_OF_INPUT || k == ENDIF {
                break;
            }
            if !Self::can_start_section(k) {
                let bad = self.next_token(cx)?;
                self.unexpected(cx, &bad, None)?;
                continue;
            }
            let sec = self.parse_section(cx)?;
            let l = match &sec {
                RdNode::Atom { loc, .. }
                | RdNode::Markup { loc, .. }
                | RdNode::MarkupMulti { loc, .. }
                | RdNode::NewCommand { loc, .. }
                | RdNode::UserMacro { loc, .. } => *loc,
            };
            if first_loc.is_none() {
                first_loc = Some(l);
            }
            last_loc = l;
            flag |= sec.flag();
            sections.push(sec);
        }
        Ok((sections, flag, Loc::span(first_loc.unwrap_or_default(), last_loc)))
    }

    #[cold]
    fn parse_section(&mut self, cx: &mut Cx) -> RResult<RdNode> {
        let tok = self.next_token(cx)?;
        match tok.kind {
            VSECTIONHEADER => {
                let (elts, flag, l) = self.parse_verbatim_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            RDOPTS => {
                let (elts, flag, l) = self.parse_verbatim_arg(cx)?;
                Ok(RdNode::Markup {
                    tag: tok.text,
                    elts,
                    option: None,
                    loc: Loc::span(tok.loc, l),
                    flag: flag | HAS_SEXPR,
                })
            }
            RSECTIONHEADER => {
                let (elts, flag, l) = self.parse_rlike_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            SECTIONHEADER => {
                let (elts, flag, l) = self.parse_latex_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            LISTSECTION => {
                let (elts, flag, l) = self.parse_item2_arg(cx)?;
                Ok(RdNode::Markup { tag: tok.text, elts, option: None, loc: Loc::span(tok.loc, l), flag })
            }
            SECTIONHEADER2 => {
                let (e1, f1, _) = self.parse_latex_arg(cx)?;
                let (e2, f2, l2) = self.parse_latex_arg2(cx)?;
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(e1, f1), (e2, f2)],
                    loc: Loc::span(tok.loc, l2),
                    flag: f1 | f2,
                })
            }
            IFDEF => {
                let (target, f1, _) = self.parse_ifdef_target(cx)?;
                let (body, f2, body_loc) = self.parse_section_list(cx)?;
                let end_loc = if self.peek(cx)?.kind == ENDIF {
                    self.next_token(cx)?.loc
                } else {
                    let bad = self.next_token(cx)?;
                    self.unexpected(cx, &bad, Some("ENDIF"))?;
                    body_loc
                };
                Ok(RdNode::MarkupMulti {
                    tag: tok.text,
                    args: vec![(target, f1), (body, f2)],
                    loc: Loc::span(tok.loc, end_loc),
                    flag: HAS_IFDEF | f1 | f2,
                })
            }
            SEXPR => {
                let saved = self.push_mode(INOPTION, UNKNOWN, false);
                let opt =
                    if self.peek(cx)?.kind == b'[' as i32 { Some(Box::new(self.parse_option(cx)?)) } else { None };
                let (elts, mut flag, l) = self.parse_rlike_arg2(cx)?;
                self.pop_mode(saved);
                flag |= HAS_SEXPR;
                if let Some(ref o) = opt {
                    flag |= o.flag();
                }
                Ok(RdNode::Markup { tag: tok.text, elts, option: opt, loc: Loc::span(tok.loc, l), flag })
            }
            COMMENT => Ok(RdNode::Atom { text: tok.text, tag: "COMMENT", loc: tok.loc, flag: 0 }),
            TEXT => Ok(RdNode::Atom { text: tok.text, tag: "TEXT", loc: tok.loc, flag: 0 }),
            NEWCOMMAND | USERMACRO..=USERMACRO9 => self.parse_usermacro(cx, tok),
            _ => {
                self.unexpected(cx, &tok, None)?;
                Ok(RdNode::Atom { text: tok.text, tag: "UNKNOWN", loc: tok.loc, flag: 0 })
            }
        }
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
fn set_dyn_flag<'g>(cx: &'g Cx, a: Ref<'g>, flag: i32) -> Result<Ref<'g>, NeedGc> {
    if flag != 0 {
        let sym = cx.install(b"dynamicFlag")?;
        let fv = cx.alloc_copy(&[flag])?.finish().into();
        cx.cons_tagged(fv, a, sym)
    } else {
        Ok(a)
    }
}

#[cold]
fn build_rd_node<'g>(cx: &'g Cx, node: &RdNode, srcfile: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    let tag_sym = cx.install(b"Rd_tag")?;
    match node {
        RdNode::Atom { text, tag, loc, .. } => {
            let ch = cx.mk_char(text, Encoding::Utf8)?;
            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
            v.set(0, ch);
            let sr = make_srcref(cx, *loc, srcfile)?;
            let tv = mk_str_ascii(cx, tag)?;
            let a = cx.cons_tagged(sr, cx.nil(), cx.sym(RSym::Srcref))?;
            let a = cx.cons_tagged(tv, a, tag_sym)?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        RdNode::Markup { tag, elts, option, loc, flag } => {
            let mut built = Vec::with_capacity(elts.len());
            for e in elts {
                built.push(build_rd_node(cx, e, srcfile)?);
            }
            let mut v = alloc_list(cx, &built)?;
            let mut a = set_dyn_flag(cx, cx.nil(), *flag)?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            if let Some(opt) = option {
                let opt_val = build_rd_node(cx, opt, srcfile)?;
                let opt_sym = cx.install(b"Rd_option")?;
                a = cx.cons_tagged(opt_val, a, opt_sym)?;
            }
            let tv = mk_str_utf8(cx, tag)?;
            a = cx.cons_tagged(tv, a, tag_sym)?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        RdNode::MarkupMulti { tag, args, loc, flag } => {
            let mut built_args = Vec::with_capacity(args.len());
            for (sub, sub_flag) in args {
                let mut sub_built = Vec::with_capacity(sub.len());
                for e in sub {
                    sub_built.push(build_rd_node(cx, e, srcfile)?);
                }
                let mut sv = alloc_list(cx, &sub_built)?;
                if *sub_flag != 0 {
                    let sa = set_dyn_flag(cx, cx.nil(), *sub_flag)?;
                    sv.set_attrib(sa);
                }
                built_args.push(sv.finish().into());
            }
            let mut v = alloc_list(cx, &built_args)?;
            let mut a = set_dyn_flag(cx, cx.nil(), *flag)?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            let tv = mk_str_utf8(cx, tag)?;
            a = cx.cons_tagged(tv, a, tag_sym)?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        RdNode::NewCommand { val, cmd, defn, loc } => {
            let mut v = cx.alloc_copy(&[*val])?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            let def_s = mk_str_utf8(cx, defn)?;
            let cmd_s = mk_str_utf8(cx, cmd)?;
            let def_sym = cx.install(b"definition")?;
            let a = cx.cons_tagged(sr, cx.nil(), cx.sym(RSym::Srcref))?;
            let a = cx.cons_tagged(def_s, a, def_sym)?;
            let a = cx.cons_tagged(cmd_s, a, tag_sym)?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
        RdNode::UserMacro { elts, macro_name, loc } => {
            let mut v = cx.alloc_vector::<Char<'_>>(elts.len())?;
            for (i, e) in elts.iter().enumerate() {
                let ch = cx.mk_char(e, Encoding::Utf8)?;
                v.set(i, ch);
            }
            let macro_sym = cx.install(b"macro")?;
            let mval = mk_str_utf8(cx, macro_name)?;
            let sr = make_srcref(cx, *loc, srcfile)?;
            let tv = mk_str_ascii(cx, "USERMACRO")?;
            let a = cx.cons_tagged(mval, cx.nil(), macro_sym)?;
            let a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            let a = cx.cons_tagged(tv, a, tag_sym)?;
            v.set_attrib(a);
            Ok(v.finish().into())
        }
    }
}

#[cold]
fn install_keywords<'s>(cx: &mut Cx, s: Scope<'s>) -> RResult<Root<'s>> {
    let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), true, KEYWORDS.len() as i32)))?;
    for &(name, tok) in KEYWORDS {
        cx.scope(|cx, inner| {
            let sym = inner.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
            let val = inner.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[tok])?.finish().into())))?;
            cx.define_var(sym, val, env)
        })?;
    }
    Ok(env)
}

/// `.External2(C_parseRd, file, srcfile, encoding, verbose, basename, fragment, warningCalls, macros, warndups)`
// R: tools/src/gramRd.y:parseRd
#[cold]
pub(crate) fn parse_rd(
    cx: &mut Cx,
    s: Scope<'_>,
    call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    _env: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let mut items = Vec::with_capacity(9);
    {
        let mut cur = args.bind(cx).as_cons().map(|c| c.cdr()).unwrap_or_else(|| cx.nil());
        for _ in 0..9 {
            let Some(cell) = cur.as_cons() else {
                return Err(cx.error("invalid arguments to 'parseRd'"));
            };
            items.push(s.root(cx, cell.car()));
            cur = cell.cdr();
        }
    }
    let ifile = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, items[0])?;
    let source = items[1];
    // items[2] is encoding (unused)
    let verbose_arg = items[3];
    let basename_arg = items[4];
    let fragment_arg = items[5];
    let wcall_arg = items[6];
    let macros_arg = items[7];
    let warndups_arg = items[8];

    if verbose_arg.bind(cx).sexptype() != LGLSXP || verbose_arg.bind(cx).len() != Some(1) {
        return Err(cx.error("invalid 'verbose' value"));
    }
    let debug_tokens = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, verbose_arg)? != 0;
    let basename = basename_arg
        .bind(cx)
        .as_vector::<Char<'_>>()
        .filter(|v| !v.is_empty())
        .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
        .unwrap_or_default();
    let fragment = robigo_rtbuiltins::util::as_logical(cx, fragment_arg.bind(cx)) != 0;
    let wcall = robigo_rtbuiltins::util::as_logical(cx, wcall_arg.bind(cx));
    if wcall == NA_LOGICAL {
        return Err(cx.error("invalid 'warningCalls' value"));
    }
    let w_calls = wcall != 0;
    let warn_dups = robigo_rtbuiltins::util::as_logical(cx, warndups_arg.bind(cx)) != 0;

    if ifile < 3 {
        return Err(cx.error("invalid Rd file"));
    }
    let con = robigo_rt::connections::get_connection(cx, ifile)?;
    // SAFETY: `con` is a valid `RconnC` returned by `get_connection`.
    let wasopen = unsafe { (*con).isopen != 0 };
    if !wasopen && !robigo_rt::connections::c_open(cx, con)? {
        return Err(cx.error("cannot open the connection"));
    }
    // SAFETY: `con` is valid and open.
    let canread = unsafe { (*con).canread != 0 };
    if !canread {
        if !wasopen {
            let _ = robigo_rt::connections::c_close(cx, con);
        }
        return Err(cx.error("cannot read from this connection"));
    }

    let result = (|| -> RResult<Option<Sexp>> {
        let keepmacros = macros_arg.bind(cx).sexptype() != LGLSXP
            || robigo_rtbuiltins::util::as_logical(cx, macros_arg.bind(cx)) != 0;

        let parent_macros =
            if macros_arg.bind(cx).sexptype() == ENVSXP { macros_arg } else { install_keywords(cx, s)? };
        let macro_env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(parent_macros.bind(cx), true, 0)))?;

        // Read `filename` from srcfile env for warning messages
        let src_filename = if source.bind(cx).sexptype() == ENVSXP {
            cx.scope(|cx, inner| -> RResult<String> {
                let sym = inner.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"filename")?.into())))?;
                let val = inner.capture(cx, |cx, o| cx.find_var(sym, source, o))?;
                Ok(val
                    .bind(cx)
                    .as_vector::<Char<'_>>()
                    .filter(|v| !v.is_empty())
                    .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                    .unwrap_or_default())
            })?
        } else {
            String::new()
        };

        let mut parser = RdParser {
            con,
            last_getc: -1000,
            in_r_string: 0,
            quote_line: 0,
            quote_col: 0,
            in_eqn: false,
            newline_in_string: 0,
            lineno: 1,
            byteno: 1,
            colno: 1,
            mode: LATEXLIKE,
            item_type: UNKNOWN,
            brace_depth: 0,
            debug_tokens,
            basename,
            src_filename,
            w_calls,
            warn_dups,
            macro_env,
            srcfile: source,
            pushback: Vec::new(),
            macrolevel: 0,
            prevpos: 0,
            prevlines: [0; PUSHBACK_BUFSIZE],
            prevcols: [0; PUSHBACK_BUFSIZE],
            prevbytes: [0; PUSHBACK_BUFSIZE],
            peeked: None,
            cur_loc: Loc::default(),
            had_error: false,
        };

        let (nodes, flag, _inner_loc) = if fragment {
            let saved = parser.push_mode(LATEXLIKE, UNKNOWN, false);
            let r = parser.parse_arg_items(cx)?;
            parser.pop_mode(saved);
            r
        } else {
            parser.parse_section_list(cx)?
        };
        let eof = parser.next_token(cx)?;
        // Init rule spans STARTFILE/STARTFRAGMENT (0,0,0) through END_OF_INPUT
        let full_loc = Loc {
            first_line: 0,
            first_column: 0,
            first_byte: 0,
            last_line: eof.loc.last_line,
            last_column: eof.loc.last_column,
            last_byte: eof.loc.last_byte,
        };

        let parse_failed = parser.had_error && nodes.is_empty();
        if parse_failed {
            return Ok(None);
        }

        let val = crate::memory::build(cx, s, |cx| {
            let src = source.bind(cx);
            let mut built = Vec::with_capacity(nodes.len());
            for n in &nodes {
                built.push(build_rd_node(cx, n, src)?);
            }
            let mut res = alloc_list(cx, &built)?;
            let mut a = cx.nil();
            if keepmacros {
                let msym = cx.install(b"macros")?;
                a = cx.cons_tagged(macro_env.bind(cx), a, msym)?;
            }
            a = set_dyn_flag(cx, a, flag)?;
            let sr = make_srcref(cx, full_loc, src)?;
            a = cx.cons_tagged(sr, a, cx.sym(RSym::Srcref))?;
            let cls = mk_str_ascii(cx, "Rd")?;
            a = cx.cons_tagged(cls, a, cx.sym(RSym::Class))?;
            res.set_attrib(a);
            res.set_object(true);
            Ok(res.finish().into())
        })?;
        Ok(Some(val))
    })();

    // R: tools/src/gramRd.c:4556-4568 — `con_cleanup` is registered as a
    // `CTXT_CCODE` `cend` handler, so it closes the connection ONLY when an
    // error unwinds out of `R_ParseRd` (not on normal return or `parseError`
    // after `endcontext`).
    match result {
        Err(e) => {
            if !wasopen {
                let _ = robigo_rt::connections::c_close(cx, con);
            }
            Err(e)
        }
        Ok(None) => Err(cx.error_call(Some(call), "parse error")),
        Ok(Some(val)) => Ok(val),
    }
}

/// `.Call(C_deparseRd, e, state)`
// R: tools/src/gramRd.y:deparseRd
#[cold]
pub(crate) fn deparse_rd(cx: &mut Cx, s: Scope<'_>, e: Root<'_>, state: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let input = match e.bind(cx).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
        _ => return Err(cx.error("'deparseRd' only supports deparsing character elements")),
    };
    let st_vals = match state.bind(cx).as_vector::<i32>() {
        Some(v) if v.len() == 5 => [v.get(0), v.get(1), v.get(2), v.get(3), v.get(4)],
        _ => return Err(cx.error("bad state")),
    };

    let mut brace_depth = st_vals[0];
    let mut in_r_string = st_vals[1];
    let mode = st_vals[2];
    let in_eqn = st_vals[3] != 0;
    let quote_braces = st_vals[4] != 0;

    if !matches!(mode, LATEXLIKE | RLIKE | VERBATIM | COMMENTMODE | INOPTION | UNKNOWNMODE) {
        return Err(cx.error(&format!("bad text mode {mode} in 'deparseRd'")));
    }

    let mut out = Vec::with_capacity(input.len() + 16);
    let mut in_r_comment = false;
    for (idx, &b) in input.iter().enumerate() {
        let mut escape = false;
        if mode != UNKNOWNMODE {
            match b {
                b'\\' => {
                    if mode == RLIKE && in_r_string != 0 {
                        let la = input.get(idx + 1).copied().unwrap_or(0);
                        if la == b'\\' || la as i32 == in_r_string || la == b'l' {
                            escape = true;
                        }
                    } else if mode != COMMENTMODE && !in_eqn {
                        escape = true;
                    }
                }
                b'%' => {
                    if mode != COMMENTMODE && !in_eqn {
                        escape = true;
                    }
                }
                b'{' | b'}' => {
                    if quote_braces || mode == LATEXLIKE {
                        escape = true;
                    } else if in_r_string == 0 && !in_eqn && (mode == RLIKE || mode == VERBATIM) {
                        if b == b'{' {
                            brace_depth += 1;
                        } else if brace_depth <= 0 {
                            escape = true;
                        } else {
                            brace_depth -= 1;
                        }
                    }
                }
                b'\'' | b'"' | b'`' => {
                    if mode == RLIKE {
                        if in_r_string != 0 {
                            if in_r_string == b as i32 {
                                in_r_string = 0;
                            }
                        } else if !in_r_comment {
                            in_r_string = b as i32;
                        }
                    }
                }
                b'#' => {
                    if mode == RLIKE && in_r_string == 0 {
                        in_r_comment = true;
                    }
                }
                b'\n' => {
                    in_r_comment = false;
                }
                _ => {}
            }
        }
        if escape {
            out.push(b'\\');
        }
        out.push(b);
    }

    let mut new_state = st_vals;
    new_state[0] = brace_depth;
    new_state[1] = in_r_string;

    crate::memory::build(cx, s, |cx| {
        let ch = cx.mk_char(&out, Encoding::Native)?;
        let mut s0_vec = cx.alloc_vector::<Char<'_>>(1)?;
        s0_vec.set(0, ch);
        let s0: Ref<'_> = s0_vec.finish().into();
        let s1: Ref<'_> = cx.alloc_copy(&new_state)?.finish().into();
        Ok(alloc_list(cx, &[s0, s1])?.finish().into())
    })
}
