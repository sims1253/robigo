//! What the shape of a call decides in cmp.R's inline handler for its
//! function: where the handler stops with an R error, and where it
//! declines the call.
//!
//! cmp.R's handlers index the call they are given (`e[[2]]`, `e[[3]]`),
//! bind its arguments to locals and read them, and subset what they find
//! (`.Internal`'s `ee[[1]]`, `$`'s member, an assignment's place). A call
//! of another shape than the parser makes, which code can build
//! (`as.call`, `bquote`, a call edited by `[[<-`), makes them stop with an
//! R error ("subscript out of bounds", "argument "test" is missing, with
//! no default", "invalid symbol"): the compile fails, and GNU R leaves the
//! code uncompiled. Or they decline it, and cmpCall compiles it as a call,
//! with `checkCall` first.
//!
//! [`verdict`] says which, before robigo-rt's compiler picks its own code
//! for the call: [`Need::Fail`] where cmp.R stops (in a routed compile a
//! hand-off as `stop`, [`crate::purity::Reason::Stop`]; elsewhere the code
//! left uncompiled, as GNU R leaves it), [`Shape::Decline`] where it
//! declines. [`Handler`] lists cmp.R's handlers, and [`verdict`] has one
//! arm for each, the port of what that handler reads of the call: a
//! handler added to the list states its shape there. What a handler reads
//! after it compiled a part of the call (an `if`'s branches, by the
//! test's fold; `switch`'s `EXPR`, after its alternatives' names) is read
//! where robigo-rt's compiler compiles that part: cmp.R's `cmp()` of an
//! empty argument stops ([`super::Comp::expr`]). The getter and setter
//! handlers of a complex assignment are [`super::Comp::subset_handler`]'s,
//! and the simple internals' definitions [`crate::cenv::simple_internal`]'s.
//!
//! [`Handler::tags`] says what each handler does with the tags of the
//! call's arguments: its own code drops them, reads them to decide, passes
//! them on with the arguments, or matches them to a definition's formals.
//! The compiler's code for the call has its arguments tagged as the
//! handler's has ([`Shape::Go`] with [`Tags::Dropped`]: none).
//!
//! scripts/rt-jit-sweep.py checks these against cmp.R: every handler of
//! cmp.R's tables, called with each shape of its arguments, compiled by
//! both.

use crate::cenv::{self, Cenv, Need};
use crate::prims::RtState;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::Cx;

/// cmp.R's inline handlers of base's functions, by what a call's shape
/// does in them (one variant for handlers that read the call alike).
// R: cmp.R's setInlineHandler calls
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Handler {
    /// `function` (cmp.R:1413).
    Function,
    /// `{` (cmp.R:1427).
    Brace,
    /// `if` (cmp.R:1451).
    If,
    /// `&&`, `||` (cmp.R:1504, 1519).
    AndOr,
    /// `<-`, `=`, `<<-`: cmpAssign (cmp.R:1612).
    Assign,
    /// `break`, `next` (cmp.R:1904, 1916).
    Jump,
    /// `repeat` (cmp.R:1965).
    Repeat,
    /// `while` (cmp.R:1996).
    While,
    /// `for` (cmp.R:2031).
    For,
    /// cmpPrim1 and cmpPrim2: `+`, `-`, `*`, `/`, `^`, `exp`, `sqrt`, the
    /// comparisons, `&`, `|`, `!`, `:`, `seq_along`, `seq_len`, and
    /// cmpMath1's functions (cmp.R:2072-2244, 2783-2790).
    Prim,
    /// `log` (cmp.R:2159).
    Log,
    /// `(` (cmp.R:2251).
    Paren,
    /// `.Internal`: cmpDotInternalCall (cmp.R:2349).
    DotInternal,
    /// `$` (cmp.R:2404).
    Dollar,
    /// `local` (cmp.R:2429).
    Local,
    /// `return` (cmp.R:2439).
    Return,
    /// cmpIs: `is.character`, ..., `is.symbol` (cmp.R:2464-2491).
    Is,
    /// cmpSimpleInternal: `safeBaseInternals` (cmp.R:2583-2603).
    SimpleInternal,
    /// `switch` (cmp.R:2629).
    Switch,
    /// `.Call` (cmp.R:2756).
    DotCall,
    /// `::`, `:::`: cmpMultiColon (cmp.R:2797-2816).
    MultiColon,
    /// `with`, `require`: cmpCallSymFun of the call (cmp.R:2829-2839).
    CallSymFun,
    /// `[`, `[[` (cmp.R:3327, 3342).
    Subset,
    /// cmpBuiltin, set for base's builtins (cmp.R:2505-2507), of a
    /// function robigo-rt's compiler compiles inline (`%%`, `%/%`: the
    /// VM's arithmetic): its decline is stated here, where the compiler's
    /// own code would take the call (the test `inlined_builtins_have_a_shape`).
    Builtin,
    /// cmpSpecial or cmpBuiltin, set for every other special or builtin of
    /// base (cmp.R:2496-2509), of a function robigo-rt's compiler does not
    /// compile inline: the caller's to decide which, and a cmpBuiltin's
    /// decline ([`super::Comp::handler`]'s last arm).
    Default,
}

impl Handler {
    /// The handler cmp.R sets for base's function `name` (one of
    /// [`crate::cenv::BASE_HANDLERS`]).
    pub(super) fn of(name: &[u8]) -> Handler {
        use Handler::*;
        match name {
            b"function" => Function,
            b"{" => Brace,
            b"if" => If,
            b"&&" | b"||" => AndOr,
            b"<-" | b"=" | b"<<-" => Assign,
            b"break" | b"next" => Jump,
            b"repeat" => Repeat,
            b"while" => While,
            b"for" => For,
            b"+" | b"-" | b"*" | b"/" | b"^" | b"exp" | b"sqrt" | b"==" | b"!=" | b"<" | b"<=" | b">=" | b">"
            | b"&" | b"|" | b"!" | b":" | b"seq_along" | b"seq_len" => Prim,
            f if MATH1.contains(&f) => Prim,
            b"log" => Log,
            b"(" => Paren,
            b".Internal" => DotInternal,
            b"$" => Dollar,
            b"local" => Local,
            b"return" => Return,
            b"is.character" | b"is.complex" | b"is.double" | b"is.integer" | b"is.logical" | b"is.name"
            | b"is.null" | b"is.object" | b"is.symbol" => Is,
            // R: cmp.R:safeBaseInternals
            b"atan2" | b"besselY" | b"beta" | b"choose" | b"drop" | b"inherits" | b"is.vector" | b"lbeta"
            | b"lchoose" | b"nchar" | b"polyroot" | b"typeof" | b"vector" | b"which.max" | b"which.min"
            | b"is.loaded" | b"identical" | b"match" | b"rep.int" | b"rep_len" => SimpleInternal,
            b"switch" => Switch,
            b".Call" => DotCall,
            b"::" | b":::" => MultiColon,
            b"with" | b"require" => CallSymFun,
            b"[" | b"[[" => Subset,
            b"%%" | b"%/%" => Builtin,
            _ => Default,
        }
    }
}

/// cmpMath1's functions.
// R: cmp.R:math1funs
const MATH1: &[&[u8]] = &[
    b"floor",
    b"ceiling",
    b"sign",
    b"expm1",
    b"log1p",
    b"cos",
    b"sin",
    b"tan",
    b"acos",
    b"asin",
    b"atan",
    b"cosh",
    b"sinh",
    b"tanh",
    b"acosh",
    b"asinh",
    b"atanh",
    b"lgamma",
    b"gamma",
    b"digamma",
    b"trigamma",
    b"cospi",
    b"sinpi",
    b"tanpi",
];

/// What cmp.R's handler does with the tags of a call's arguments, when it
/// compiles the call with its own code ([`Shape::Go`]); `cmpBuiltin` and
/// `cmpSpecial` ([`Shape::Call`]) pass them on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tags {
    /// Not read: the handler takes its arguments by position (`e[[2]]`)
    /// and its code has no names (`ISNULL`, `SEQLEN`: the builtin gets the
    /// values untagged).
    Dropped,
    /// Read to decide: the call with names goes to another handler
    /// (`cmpSpecial`, `cmpBuiltin`, `cmpDispatch`), which passes them on,
    /// or names a part of the code (`switch`'s alternatives).
    Decide,
    /// Passed on with the arguments to the function the code calls.
    Kept,
    /// Matched to the formals of the function's definition (`match.call`).
    Matched,
}

impl Handler {
    /// What the handler's own code does with the tags of the call's
    /// arguments (a handler added to [`Handler`] states it here).
    // R: cmp.R, each handler's reading of `e`
    pub(super) fn tags(self) -> Tags {
        use Handler::*;
        match self {
            // `e[[2]]`, `e[[3]]`, `e[[4]]` by position
            Function | If | AndOr | Repeat | While | For => Tags::Dropped,
            // each of `e[-1]` compiled, by position
            Brace => Tags::Dropped,
            // checkAssign's `e[[2]]`, `e[[3]]`; the getters' and setters'
            // calls keep their own tags (cmpGetterCall, cmpSetterCall)
            Assign => Tags::Dropped,
            // `break`, `next`: no argument read
            Jump => Tags::Dropped,
            // cmpPrim1, cmpPrim2, cmpMath1: `e[[2]]`, `e[[3]]`, the op
            // with the call's index only
            Prim => Tags::Dropped,
            // `!is.null(names(e))`: cmpSpecial; else `e[[2]]`, `e[[3]]`
            Log => Tags::Decide,
            // `e[[2]]`
            Paren | Return | Local | Is => Tags::Dropped,
            // `e[[2]]` the inner call, which keeps its own (cmpBuiltinArgs,
            // cmpSpecial); `.Internal`'s own tag and more arguments dropped
            DotInternal => Tags::Dropped,
            // `e[[2]]`, `e[[3]]`
            Dollar => Tags::Dropped,
            // inlineSimpleInternalCall: match.call(def, e)
            SimpleInternal => Tags::Matched,
            // `EXPR` by position; the alternatives' names are its labels
            Switch => Tags::Decide,
            // `!is.null(names(e))`: cmpBuiltin; else DOTCALL of the values
            DotCall => Tags::Decide,
            // cmpCallSymFun of the two names as unnamed strings
            MultiColon => Tags::Dropped,
            // cmpCallSymFun of `e[-1]`, tags and all
            CallSymFun => Tags::Kept,
            // `!is.null(names(e))`: cmpDispatch (the object's tag dropped,
            // the indices' kept); else the indices by position
            Subset => Tags::Decide,
            // cmpBuiltin, cmpSpecial: cmpBuiltinArgs, the call
            Builtin | Default => Tags::Kept,
        }
    }
}

/// Where cmp.R's handler compiles a call's arguments, for a loop's
/// `gotoOK` (a `break` or `next` there is the loop's GOTO, or else
/// cmpSpecial's call of `do_break`, [`super::Comp::arg_context`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Goto {
    /// Each in the call's own context (make.nonTailCallContext,
    /// make.noValueContext, make.loopContext): kept.
    All,
    /// The first kept, the others in an argument context (make.argContext).
    First,
    /// Each in an argument context, or in a promise (make.promiseContext),
    /// or not compiled (cmpSpecial): cleared.
    None,
    /// The value kept, the place's getter and setter calls in an argument
    /// context (cmpComplexAssign).
    Value,
    /// A function of its own (make.functionContext): no loop.
    Own,
}

impl Goto {
    /// Whether the argument at `pos` (0 the first) keeps `gotoOK`.
    pub(super) fn kept(self, pos: usize) -> bool {
        match self {
            Goto::All => true,
            Goto::First => pos == 0,
            Goto::None | Goto::Own => false,
            Goto::Value => pos == 1,
        }
    }
}

impl Handler {
    /// Where the handler compiles the arguments of a call of `name` with
    /// `n` arguments (`plain`: none is `...` or empty; `named`: one has a
    /// tag), its punts included (a handler added to [`Handler`] states it
    /// here).
    // R: cmp.R, each handler's contexts
    pub(super) fn goto(self, name: &[u8], n: usize, plain: bool, named: bool) -> Goto {
        use Handler::*;
        match self {
            // make.functionContext (`local`: `(function() e[[2]])()`)
            Function | Local => Goto::Own,
            // the statements, the condition and the branches, the body, the
            // sequence, `return`'s value, `switch`'s EXPR and alternatives
            Brace | If | Repeat | While | For | Return | Switch => Goto::All,
            Assign => Goto::Value,
            // no argument compiled
            Jump => Goto::None,
            // both operands in make.argContext
            AndOr => Goto::None,
            // cmpPrim1, cmpMath1: `e[[2]]` kept; cmpPrim2: `e[[2]]` kept,
            // `e[[3]]` in make.argContext; `+` and `-` either; a punt to
            // cmpBuiltin (`...` or empty, another count): cmpBuiltinArgs
            Prim => {
                let ok = match name {
                    b"+" | b"-" => n == 1 || n == 2,
                    b"exp" | b"sqrt" | b"!" | b"seq_along" | b"seq_len" => n == 1,
                    f if MATH1.contains(&f) => n == 1,
                    _ => n == 2,
                };
                if plain && ok { Goto::First } else { Goto::None }
            }
            // `e[[2]]` kept, the base in make.argContext; else cmpSpecial
            Log => {
                if plain && !named && (1..=2).contains(&n) {
                    Goto::First
                } else {
                    Goto::None
                }
            }
            // `e[[2]]` in the call's context; else cmpBuiltin
            Paren => {
                if plain && n == 1 {
                    Goto::All
                } else {
                    Goto::None
                }
            }
            // `.Call`'s function kept, its arguments in make.argContext;
            // else cmpBuiltin (DOTCALL_MAX: 16 arguments)
            DotCall => {
                if plain && !named && (1..=17).contains(&n) {
                    Goto::First
                } else {
                    Goto::None
                }
            }
            // `$`'s object, cmpIs's operand, the subset's object and
            // indices: make.argContext; cmpBuiltinArgs (simple internals,
            // `.Internal`'s inner call, cmpBuiltin); cmpCallSymFun's and
            // cmpMultiColon's promises and constants; cmpSpecial
            Dollar | Is | Subset | SimpleInternal | DotInternal | CallSymFun | MultiColon | Builtin | Default => {
                Goto::None
            }
        }
    }
}

/// What cmp.R's handler does with a call of its shape, short of stopping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Shape {
    /// The handler compiles the call with its own code (its arguments'
    /// tags: [`Handler::tags`]): robigo-rt's compiler picks the same.
    Go,
    /// The handler hands the call to `cmpBuiltin` or `cmpSpecial`, which
    /// compile it with its tags.
    Call,
    /// The handler returns FALSE: cmpCall compiles the call as a call,
    /// `checkCall` first.
    Decline,
}

/// cmp.R's inline handler `h`'s verdict on the call `e` of base's `f`:
/// [`Need::Fail`] where it stops (an argument it indexes is not there, one
/// it reads is empty, one it subsets is of a kind `[[` or the code after
/// it refuses), [`Shape::Decline`] where it returns FALSE, else
/// [`Shape::Go`]. An argument is empty when it is `R_MissingArg` (`f(x, )`).
///
/// # Safety
/// `e` is a live call of the source; `cenv`'s frames are live.
pub(super) unsafe fn verdict(cx: &Cx, st: &RtState, cenv: &Cenv<'_>, h: Handler, e: Sexp) -> Result<Shape, Need> {
    use Shape::*;
    let missing = cx.missing_arg().sexp();
    let dots = st.syms.dots;
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    let args = unsafe { cenv::elements(cx, e, true) };
    let n = args.len();
    let empty = |i: usize| args[i].0 == missing;
    // anyDots(e), dots.or.missing(e[-1]) (FALSE for no argument: `e[-1]`
    // is NULL, whose `[[1]]` is NULL)
    let any_dots = args.iter().any(|&(a, _)| a == dots);
    let dots_or_missing = args.iter().any(|&(a, _)| a == dots || a == missing);
    let stop = Err(Need::Fail);
    // cmpBuiltin(e): it declines `...` and an empty argument
    let builtin = if dots_or_missing { Decline } else { Call };
    // SAFETY: live parts of the call.
    let typ = |x: Sexp| unsafe { x.typ() };
    match h {
        Handler::Function => {
            // `forms <- e[[2]]`, `body <- e[[3]]`, both read by
            // make.functionContext; `sref <- e[[4]]` (with four elements)
            // read after the body is compiled, unless mayCallBrowser(body)
            // declines first (a hand-off: [`super::Comp::nested_function`])
            if n < 2 || empty(0) || empty(1) {
                return stop;
            }
            // SAFETY: the caller's contract.
            if n >= 3 && empty(2) && !unsafe { cenv::may_call_browser(cx, st, cenv, args[1].0)? } {
                return stop;
            }
            // formals that are not a pairlist of names: cmp.R compiles the
            // body (funEnv's names and locals of them) and MAKECLOSUREs them
            // SAFETY: a live part of the call.
            if !unsafe { super::check_formals(args[0].0, nil) } {
                return Err(Need::Handoff(crate::purity::Reason::Unported));
            }
            Ok(Go)
        }
        Handler::Brace => {
            // `subexp <- e[[i]]`, read by `cb$setcurloc(subexp, ...)`
            if args.iter().any(|&(a, _)| a == missing) {
                return stop;
            }
            Ok(Go)
        }
        Handler::If => {
            // `test <- e[[2]]`, `then.expr <- e[[3]]`, then
            // constantFold(test); the branches, by the test's fold: the
            // compiler's `cmp` of each ([`super::Comp::expr`])
            if n < 2 || empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::AndOr => {
            // `cmp(e[[2]])`, then `cmp(e[[3]])`
            if n < 2 || empty(0) || empty(1) {
                return stop;
            }
            Ok(Go)
        }
        Handler::Assign => {
            // checkAssign (cmp.R:1661): not three elements, cmpSpecial
            if n != 2 {
                return Ok(Go);
            }
            // SAFETY: the caller's contract.
            match unsafe { crate::bcassign::check_assign(cx, args[0].0) } {
                // cmpSpecial
                Ok(false) => Ok(Go),
                // cmpSymbolAssign's or cmpComplexAssign's `cmp(value)`
                Ok(true) if empty(1) => stop,
                Ok(true) => Ok(Go),
                Err(()) => stop,
            }
        }
        Handler::Jump | Handler::Return | Handler::Log | Handler::CallSymFun | Handler::Subset => {
            // nothing read but tested first (`dots.or.missing`, `length`,
            // `missing(oe)`): cmpSpecial, or the handler's own code
            Ok(Go)
        }
        // cmpSpecial or cmpBuiltin (the caller's to tell a decline)
        Handler::Default => Ok(Call),
        Handler::Repeat => {
            // `body <- e[[2]]`, read by checkSkipLoopCntxt
            if n < 1 || empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::While => {
            // `cond <- e[[2]]`, `body <- e[[3]]`, each read by
            // checkSkipLoopCntxt or compiled
            if n < 2 || empty(0) || empty(1) {
                return stop;
            }
            Ok(Go)
        }
        Handler::For => {
            // `sym <- e[[2]]`, `seq <- e[[3]]`, `body <- e[[4]]`;
            // `is.name(sym)`, FALSE for any other kind; then `cmp(seq)` and
            // checkSkipLoopCntxt(body)
            if n < 3 || empty(0) {
                return stop;
            }
            if typ(args[0].0) != SYMSXP {
                return Ok(Decline);
            }
            if empty(1) || empty(2) {
                return stop;
            }
            Ok(Go)
        }
        Handler::Prim => {
            // cmpPrim1, cmpPrim2, cmpMath1: `dots.or.missing(e[-1])`, then
            // cmpBuiltin; another count of arguments (one for cmpPrim1 and
            // cmpMath1, two for cmpPrim2; `+` and `-` either), cmpBuiltin
            // too
            // SAFETY: a live call.
            let one = match unsafe { cenv::name(cx, e.car()) } {
                b"+" | b"-" => n == 1 || n == 2,
                b"exp" | b"sqrt" | b"!" | b"seq_along" | b"seq_len" => n == 1,
                f if MATH1.contains(&f) => n == 1,
                _ => n == 2,
            };
            Ok(if dots_or_missing {
                Decline
            } else if one {
                Go
            } else {
                Call
            })
        }
        Handler::Paren => {
            // anyDots(e) or not one argument: cmpBuiltin; else `cmp(e[[2]])`
            if any_dots || n != 1 {
                return Ok(builtin);
            }
            if empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::DotInternal => {
            // `ee <- e[[2]]`, `sym <- ee[[1]]`, then
            // `.Internal(is.builtin.internal(sym))` ("invalid symbol" for
            // any but a symbol); a builtin internal's call is cmpBuiltin's
            if n < 1 {
                return stop;
            }
            let ee = args[0].0;
            if ee == missing {
                return stop;
            }
            // SAFETY: a live part of the call.
            unsafe {
                match typ(ee) {
                    LANGSXP => {
                        let sym = ee.car();
                        if typ(sym) != SYMSXP {
                            return stop;
                        }
                        let internal = cx.internal_raw(sym);
                        let builtin_internal =
                            typ(internal) == BUILTINSXP && st.defs[crate::prims::offset(internal)].eval % 10 == 1;
                        if builtin_internal
                            && cenv::elements(cx, ee, true).iter().any(|&(a, _)| a == dots || a == missing)
                        {
                            return Ok(Decline);
                        }
                        Ok(Go)
                    }
                    // a list whose first element is a symbol: cmpBuiltin of
                    // the list as its call, which robigo-rt's compiler does
                    // not make
                    VECSXP | EXPRSXP if ee.std_len() >= 1 && typ(*(ee.std_data() as *const Sexp)) == SYMSXP => {
                        Err(Need::Handoff(crate::purity::Reason::Unported))
                    }
                    LISTSXP if typ(ee.car()) == SYMSXP => Err(Need::Handoff(crate::purity::Reason::Unported)),
                    // NULL's `[[1]]` is NULL; another vector's first
                    // element, or its "subscript out of bounds"; anything
                    // else is not subsettable: none of these is a symbol
                    _ => stop,
                }
            }
        }
        Handler::Dollar => {
            // anyDots(e) or not two arguments: cmpSpecial. The member
            // `e[[3]]`: a string of one element that is not "" becomes a
            // name (`e[[3]] != ""` of NA: "missing value where TRUE/FALSE
            // needed"); else `sym <- e[[3]]` and `is.name(sym)`, which
            // reads it; a name: `cmp(e[[2]])`
            if any_dots || n != 2 {
                return Ok(Call);
            }
            let m = args[1].0;
            if m == missing {
                return stop;
            }
            // SAFETY: a live part of the call.
            let name = unsafe {
                match typ(m) {
                    STRSXP if m.std_len() == 1 => {
                        let c = *(m.std_data() as *const Sexp);
                        if c == cx.na_string().as_ref().sexp() {
                            return stop;
                        }
                        !c.char_bytes().is_empty()
                    }
                    SYMSXP => true,
                    _ => false,
                }
            };
            if name && empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::Local => {
            // `(function() e[[2]])()` for one argument, compiled: the
            // `function` handler's make.functionContext reads the body;
            // else FALSE
            if n != 1 {
                return Ok(Decline);
            }
            if empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::Is => {
            // anyDots(e) or not one argument: cmpBuiltin; else `cmp(e[[2]])`
            if any_dots || n != 1 {
                return Ok(builtin);
            }
            if empty(0) {
                return stop;
            }
            Ok(Go)
        }
        Handler::SimpleInternal => {
            // anyDots(e): FALSE; the definition's checks are
            // [`crate::cenv::simple_internal`]'s
            Ok(if any_dots { Decline } else { Go })
        }
        Handler::Builtin => Ok(builtin),
        Handler::Switch => {
            // `length(e) < 2 || anyDots(e)`: cmpSpecial; `cmp(expr)` after
            // the alternatives' names ([`super::Comp::bc_switch`])
            Ok(Go)
        }
        Handler::DotCall => {
            // `dots.or.missing(e[-1]) || ! is.null(names(e)) || length(e) <
            // 2 || length(e) > 18`: cmpBuiltin; else `cmp` of each argument,
            // none of them empty
            let named = args.iter().any(|&(_, t)| t != nil);
            if dots_or_missing || named || !(1..=17).contains(&n) {
                return Ok(builtin);
            }
            Ok(Go)
        }
        Handler::MultiColon => {
            // two arguments, neither `...` nor empty, each a symbol or a
            // string of one element: cmpCallSymFun with them as strings;
            // else FALSE
            let good = |a: Sexp| {
                // SAFETY: a live part of the call.
                typ(a) == SYMSXP && a != missing && a != dots || typ(a) == STRSXP && unsafe { a.std_len() } == 1
            };
            Ok(if !dots_or_missing && n == 2 && good(args[0].0) && good(args[1].0) { Go } else { Decline })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Handler;
    use crate::prims::{Inline, Kind};

    /// The specials robigo-rt's compiler compiles (its `Kind::Special`
    /// code, a `Kind::Fn` called behind a guard) whose handler in cmp.R is
    /// the default one, `cmpSpecial` or `cmpBuiltin` by the type of base's
    /// binding, which reads nothing of the call: [`Handler::Default`]. Any
    /// other states its shape with a handler of its own.
    const DEFAULT_SPECIALS: &[&str] = &[
        "quote",
        "missing",
        "[<-",
        "[[<-",
        "$<-",
        "on.exit",
        "substitute",
        "~",
        "@",
        "@<-",
        "forceAndCall",
        "declare",
        "Exec",
        "Tailcall",
        "call",
        "round",
        "signif",
        "UseMethod",
        "expression",
    ];

    /// Every special robigo-rt's compiler compiles has a handler of its own
    /// here, or is one of [`DEFAULT_SPECIALS`]: a new one falls to neither
    /// unseen.
    #[test]
    fn specials_have_a_shape() {
        for d in crate::prims::base_defs() {
            if matches!(d.kind, Kind::Special(_) | Kind::Fn(_)) && !d.internal() {
                let h = Handler::of(d.name.as_bytes());
                assert!(
                    h != Handler::Default || DEFAULT_SPECIALS.contains(&d.name),
                    "{}: a special with no shape (a Handler, or DEFAULT_SPECIALS)",
                    d.name
                );
            }
        }
        for n in DEFAULT_SPECIALS {
            assert_eq!(Handler::of(n.as_bytes()), Handler::Default, "{n}: has a handler of its own");
        }
    }

    /// Every primitive robigo-rt's compiler compiles inline has a handler
    /// of its own here: none falls to [`Handler::Default`], whose decline
    /// is the generic call path's (`Comp::handler`'s last arm), never
    /// reached by an inlined primitive.
    #[test]
    fn inlined_builtins_have_a_shape() {
        for d in crate::prims::base_defs() {
            if let Kind::Builtin(_, inl) = d.kind
                && inl != Inline::None
                && !d.internal()
            {
                assert_ne!(Handler::of(d.name.as_bytes()), Handler::Default, "{}", d.name);
            }
        }
    }
}
