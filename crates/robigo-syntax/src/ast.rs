//! Syntax trees shaped like R's own language objects.
//!
//! GNU R represents parsed code as calls, symbols and constants; `if`, `{`,
//! `<-` and friends are just calls to functions with those names. We keep the
//! same shape so the runtime can turn an [`Expr`] into a language object
//! without any lowering decisions of its own. The only node that is not a
//! plain call is [`Expr::Function`], because R stores formals as a pairlist,
//! which the runtime builds itself.
//!
//! Nodes live in an [`crate::Arena`] (`'a`), and plain identifiers and
//! strings reference the source text directly; dropping the arena frees the
//! whole tree at once, so no node owns heap memory.

/// Half-open byte range into the parsed source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start: start as u32, end: end as u32 }
    }

    pub fn to(self, other: Span) -> Span {
        Span { start: self.start.min(other.start), end: self.end.max(other.end) }
    }
}

/// Literal constants. `NA` variants use `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Const<'a> {
    Null,
    Lgl(Option<bool>),
    Int(Option<i32>),
    Dbl(f64),
    /// `NA_real_` is distinct from `NaN`; R encodes it as a NaN payload.
    DblNa,
    Cplx(f64, f64),
    CplxNa,
    /// String content as raw bytes: source text keeps its UTF-8 bytes, and
    /// `\xNN`/`\NNN` escapes produce their single byte (a "bytes"-encoded
    /// CHARSXP in GNU R, whatever the locale).
    Str(Option<&'a [u8]>),
    /// The same bytes from a literal containing an octal or hex escape.
    /// gram.y passes `oct_or_hex` to mkString2, which then suppresses the
    /// UTF-8 mark: such a literal is CE_NATIVE even when its bytes form
    /// valid UTF-8 (`Encoding("\303\251")` is "unknown", `"é"` is UTF-8).
    StrNative(&'a [u8]),
    /// The bytes of a literal with a `\u`/`\U` escape: gram.y's
    /// mkStringUTF8 marks it UTF-8 whatever the locale.
    StrUtf8(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arg<'a> {
    pub name: Option<&'a [u8]>,
    /// `None` is the empty argument, as in `x[, 1]`.
    pub value: Option<Expr<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Formal<'a> {
    pub name: &'a [u8],
    pub default: Option<Expr<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Expr<'a> {
    Const(Const<'a>, Span),
    Sym(&'a [u8], Span),
    /// The pipe placeholder `_`, the string constant `"_"` in GNU R's
    /// trees (`R_PlaceholderToken`). Kept distinct so that only real
    /// placeholders trigger GNU R's post-statement check, and so pipes can
    /// substitute them.
    Placeholder(Span),
    Call {
        fun: &'a Expr<'a>,
        args: &'a [Arg<'a>],
        span: Span,
        /// Made by the native pipe `lhs |> f(args)`: gram.y's xxpipe builds
        /// it as `lcons(fun, lcons(lhs, args))`, so the cell that holds the
        /// first argument is a LANGSXP, not a LISTSXP (it shows in
        /// `serialize` and `.Internal(inspect())`).
        pipe: bool,
    },
    Function {
        formals: &'a [Formal<'a>],
        body: &'a Expr<'a>,
        span: Span,
    },
}

impl<'a> Expr<'a> {
    pub fn span(&self) -> Span {
        match self {
            Expr::Const(_, s) | Expr::Sym(_, s) | Expr::Placeholder(s) => *s,
            Expr::Call { span, .. } | Expr::Function { span, .. } => *span,
        }
    }

    /// The function name, if this is a call to a symbol.
    pub fn call_name(&self) -> Option<&[u8]> {
        match self {
            Expr::Call { fun: Expr::Sym(s, _), .. } => Some(s),
            _ => None,
        }
    }
}

impl<'a> Arg<'a> {
    pub fn positional(value: Expr<'a>) -> Arg<'a> {
        Arg { name: None, value: Some(value) }
    }
}

/// How GNU R reports a failure. The three paths differ in the message
/// shape and in the call the runtime error carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ErrorStyle {
    /// `yyerror` from the grammar: GNU R's `parseError()` prints the
    /// message with the source context (or, when the caller knows a line
    /// number, the `file:line:col:` form).
    #[default]
    Grammar,
    /// `raiseParseError`/`raiseLexError` from gram.y: an error *condition*
    /// whose message already ends with `(<file>:<line>:<col>)`, and whose
    /// call is the one `raiseParseError` was given (`None`: R_NilValue).
    Condition,
    /// R's `error()` from a parser action, e.g. `install("")` on an empty
    /// symbol: the bare message, reported against the context call.
    RError,
}

/// The `value` field of a `parseError` condition (R: gram.y:raiseParseError's
/// `valuetype`): `NULL`, a scalar integer or a string. A string is the
/// bytes gram.y passes (`STRING_VALUE`'s `const char *`, made a native
/// string by `mkString`), which need not be UTF-8: an unrecognized
/// escape's value is the one byte read after the backslash.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ConditionValue {
    #[default]
    Null,
    Int(i32),
    Str(Vec<u8>),
}

/// A parse error with a byte offset into the source.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub offset: usize,
    /// Byte offset just past the offending token.
    pub end: usize,
    /// True when the input ended before the expression was complete; a REPL
    /// should read another line instead of reporting the error.
    pub incomplete: bool,
    /// True when the position is the end-of-input token: GNU R's lexer
    /// appends a virtual newline when the source does not end with one, so
    /// the error sits on the following line at column 0.
    pub at_eof: bool,
    /// Which of GNU R's three reporting paths raised this error.
    pub style: ErrorStyle,
    /// For [`ErrorStyle::Condition`]: the call the condition reports
    /// (`raiseParseError`'s call argument); `None` is R_NilValue.
    pub call: Option<Box<ErrorExpr>>,
    /// For [`ErrorStyle::Condition`]: the condition's subclass, as in
    /// `c(subclass, "parseError", "error", "condition")`.
    pub subclass: &'static str,
    /// For [`ErrorStyle::Condition`]: the condition's `value` field.
    pub value: ConditionValue,
    /// A position not derived from `offset`, as when GNU R reports the
    /// statement terminator for pipe-placeholder misuse.
    pub fixed_line_col: Option<(usize, usize)>,
    /// The message's bytes when they are not UTF-8 (gram.y formats a
    /// source byte into it: an unrecognized escape's lone byte); `message`
    /// then shows them lossily. See [`ParseError::message_bytes`].
    pub raw_message: Option<Box<[u8]>>,
}

impl ParseError {
    /// A grammar error (`yyerror`).
    pub fn new(message: impl Into<String>, offset: usize, end: usize) -> Self {
        ParseError {
            message: message.into(),
            offset,
            end,
            incomplete: false,
            at_eof: false,
            style: ErrorStyle::Grammar,
            call: None,
            subclass: "",
            value: ConditionValue::Null,
            raw_message: None,
            fixed_line_col: None,
        }
    }

    /// An error condition raised from a parser action (`raiseParseError`)
    /// or the lexer (`raiseLexError`), of class `subclass`: the message
    /// carries the `(<file>:<line>:<col>)` suffix, and `call` is the
    /// offending expression (R_NilValue when `None`).
    pub fn condition(
        subclass: &'static str,
        message: impl Into<String>,
        offset: usize,
        end: usize,
        call: Option<ErrorExpr>,
    ) -> Self {
        ParseError {
            message: message.into(),
            offset,
            end,
            incomplete: false,
            at_eof: false,
            style: ErrorStyle::Condition,
            call: call.map(Box::new),
            subclass,
            value: ConditionValue::Null,
            raw_message: None,
            fixed_line_col: None,
        }
    }

    /// The condition's `value` field.
    pub fn with_value(mut self, value: ConditionValue) -> Self {
        self.value = value;
        self
    }

    /// R's `error()` from a parser action: no position, no context.
    pub fn r_error(message: impl Into<String>) -> Self {
        ParseError {
            message: message.into(),
            offset: 0,
            end: 1,
            incomplete: false,
            at_eof: false,
            style: ErrorStyle::RError,
            call: None,
            subclass: "",
            value: ConditionValue::Null,
            raw_message: None,
            fixed_line_col: Some((0, 0)),
        }
    }
}

impl ParseError {
    /// The message as GNU R's bytes: [`ParseError::raw_message`] when set,
    /// otherwise `message`.
    pub fn message_bytes(&self) -> &[u8] {
        self.raw_message.as_deref().unwrap_or(self.message.as_bytes())
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

use std::fmt;

/// How the parser marked a string constant of an [`ErrorExpr`]: as
/// [`Const::Str`] (no declared encoding: the lowering decides from the
/// parse's `known_to_be_utf8`), [`Const::StrNative`] or [`Const::StrUtf8`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrMark {
    Unmarked,
    Native,
    Utf8,
}

/// Owned expression retained only when a parser condition outlives its arena.
#[derive(Clone, Debug, PartialEq)]
pub enum ErrorExpr {
    Atom(Const<'static>),
    /// A string constant (None: NA) and its mark.
    String(Option<Vec<u8>>, StrMark),
    Symbol(Vec<u8>),
    /// A call; `pipe`: the native pipe's, whose first argument cell is a
    /// LANGSXP (gram.y's xxpipe), as [`Expr::Call`]'s `pipe`.
    Call(Box<ErrorExpr>, Vec<(Option<Vec<u8>>, Option<ErrorExpr>)>, bool),
    Function(Vec<(Vec<u8>, Option<ErrorExpr>)>, Box<ErrorExpr>),
}
impl ErrorExpr {
    /// The [`Const`] a [`ErrorExpr::String`] stands for, its mark kept.
    pub fn string_const(bytes: &Option<Vec<u8>>, mark: StrMark) -> Const<'_> {
        match (bytes.as_deref(), mark) {
            (None, _) => Const::Str(None),
            (Some(b), StrMark::Unmarked) => Const::Str(Some(b)),
            (Some(b), StrMark::Native) => Const::StrNative(b),
            (Some(b), StrMark::Utf8) => Const::StrUtf8(b),
        }
    }

    pub fn from_expr(root: &Expr<'_>) -> Self {
        enum Frame<'a> {
            Visit(&'a Expr<'a>),
            BuildCall { names: Vec<Option<Vec<u8>>>, present: Vec<bool>, pipe: bool },
            BuildFunction { names: Vec<Vec<u8>>, present: Vec<bool> },
        }
        let mut work = vec![Frame::Visit(root)];
        let mut vals: Vec<ErrorExpr> = Vec::new();
        while let Some(frame) = work.pop() {
            match frame {
                Frame::Visit(e) => match e {
                    Expr::Const(Const::Str(s), _) => vals.push(Self::String(s.map(|s| s.to_vec()), StrMark::Unmarked)),
                    Expr::Const(Const::StrNative(s), _) => vals.push(Self::String(Some(s.to_vec()), StrMark::Native)),
                    Expr::Const(Const::StrUtf8(s), _) => vals.push(Self::String(Some(s.to_vec()), StrMark::Utf8)),
                    Expr::Const(c, _) => vals.push(Self::Atom(match *c {
                        Const::Null => Const::Null,
                        Const::Lgl(x) => Const::Lgl(x),
                        Const::Int(x) => Const::Int(x),
                        Const::Dbl(x) => Const::Dbl(x),
                        Const::DblNa => Const::DblNa,
                        Const::Cplx(x, y) => Const::Cplx(x, y),
                        Const::CplxNa => Const::CplxNa,
                        Const::Str(_) | Const::StrNative(_) | Const::StrUtf8(_) => unreachable!(),
                    })),
                    Expr::Sym(s, _) => vals.push(Self::Symbol(s.to_vec())),
                    Expr::Placeholder(_) => vals.push(Self::String(Some(b"_".to_vec()), StrMark::Unmarked)),
                    Expr::Call { fun, args, pipe, .. } => {
                        let names = args.iter().map(|a| a.name.map(<[u8]>::to_vec)).collect();
                        let present = args.iter().map(|a| a.value.is_some()).collect();
                        work.push(Frame::BuildCall { names, present, pipe: *pipe });
                        for a in args.iter().rev() {
                            if let Some(v) = &a.value {
                                work.push(Frame::Visit(v));
                            }
                        }
                        work.push(Frame::Visit(fun));
                    }
                    Expr::Function { formals, body, .. } => {
                        let names = formals.iter().map(|f| f.name.to_vec()).collect();
                        let present = formals.iter().map(|f| f.default.is_some()).collect();
                        work.push(Frame::BuildFunction { names, present });
                        work.push(Frame::Visit(body));
                        for f in formals.iter().rev() {
                            if let Some(d) = &f.default {
                                work.push(Frame::Visit(d));
                            }
                        }
                    }
                },
                Frame::BuildCall { names, present, pipe } => {
                    let count = present.iter().filter(|&&p| p).count();
                    let arg_vals: Vec<ErrorExpr> = vals.drain(vals.len() - count..).collect();
                    let fun = vals.pop().expect("fun evaluated before args");
                    let mut it = arg_vals.into_iter();
                    let args =
                        names.into_iter().zip(present).map(|(n, p)| (n, if p { it.next() } else { None })).collect();
                    vals.push(Self::Call(Box::new(fun), args, pipe));
                }
                Frame::BuildFunction { names, present } => {
                    let body = vals.pop().expect("body evaluated after defaults");
                    let count = present.iter().filter(|&&p| p).count();
                    let def_vals: Vec<ErrorExpr> = vals.drain(vals.len() - count..).collect();
                    let mut it = def_vals.into_iter();
                    let formals =
                        names.into_iter().zip(present).map(|(n, p)| (n, if p { it.next() } else { None })).collect();
                    vals.push(Self::Function(formals, Box::new(body)));
                }
            }
        }
        vals.pop().expect("root produced one ErrorExpr")
    }
}

impl Drop for ErrorExpr {
    fn drop(&mut self) {
        let mut stack: Vec<ErrorExpr> = Vec::new();
        let take_children = |node: &mut ErrorExpr, stack: &mut Vec<ErrorExpr>| match node {
            ErrorExpr::Call(fun, args, _) => {
                stack.push(std::mem::replace(fun.as_mut(), ErrorExpr::Atom(Const::Null)));
                for (_, val) in args.drain(..) {
                    if let Some(v) = val {
                        stack.push(v);
                    }
                }
            }
            ErrorExpr::Function(formals, body) => {
                stack.push(std::mem::replace(body.as_mut(), ErrorExpr::Atom(Const::Null)));
                for (_, def) in formals.drain(..) {
                    if let Some(d) = def {
                        stack.push(d);
                    }
                }
            }
            ErrorExpr::Atom(_) | ErrorExpr::String(..) | ErrorExpr::Symbol(_) => {}
        };
        take_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            take_children(&mut node, &mut stack);
        }
    }
}
