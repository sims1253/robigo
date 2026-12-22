//! The builtin registry: GNU R's `R_FunTab` (names.c) for the builtins this
//! crate implements, one row per builtin with names.c's columns, plus the
//! effect class differential mode needs (docs/g3.md §10).
//!
//! A row's index in [`BUILTINS`] is its `PRIMOFFSET`: the builtin objects
//! `rt` makes (`.Primitive("+")`, the `.Internal` table) hold it.

use crate::{
    apply, arith, array, attrib, bind, builtin, bytecode, character, coerce, complex, context, cum, datetime, debug,
    dist, envir, errors, glob, grep, identical, is, lapack, logic, math, maththreads, options, paste, platform, random,
    raw, relop, rng, seq, sort, split, sprintf, subset, summary, sysinfo, sysutils, times, unique, util, version,
};
use robigo_rtcore::{Args, Cx, Out, RResult, Ref, Root, View};

/// A builtin (`.Primitive` or `.Internal`): GNU R's `do_*` signature on the
/// isolate (docs/g3.md §2.4). `call` is the call as written (for
/// `errorcall`/`warningcall`), `args` the arguments (values for a
/// builtin, the call's argument expressions for a special), `env` the
/// caller's environment; the result goes to `out`. A builtin that serves
/// several names (`do_arith`) is one Rust function per name, generic over
/// its names.c `code`.
pub type BuiltinFn = for<'a, 'b, 'c, 'd> fn(&mut Cx, Root<'a>, Args<'b>, Root<'c>, Out<'d>) -> RResult<()>;

/// What `R_Visible` is after the call: names.c's eval column, digit X.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Visibility {
    /// X = 0: the result is visible.
    On,
    /// X = 1: invisible (`assign`).
    Off,
    /// X = 2: the builtin decides: it sets `R_Visible` itself with
    /// [`Cx::set_visible`] before it returns (GNU R's `do_invisible` sets it
    /// off), and [`Builtin::invoke`] leaves what it set. (A special or an
    /// `.Internal` starts with it on, as GNU R's `eval` and `do_internal`
    /// set it before the call; a primitive builtin finds what evaluating its
    /// arguments left.)
    Custom,
}

/// names.c's `PPkind` (Defn.h): how deparse shows a call to the builtin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PpKind {
    Invalid = 0,
    Assign = 1,
    Assign2 = 2,
    Binary = 3,
    Binary2 = 4,
    Break = 5,
    Curly = 6,
    For = 7,
    Funcall = 8,
    Function = 9,
    If = 10,
    Next = 11,
    Paren = 12,
    Return = 13,
    Subass = 14,
    Subset = 15,
    While = 16,
    Unary = 17,
    Dollar = 18,
    Foreign = 19,
    Repeat = 20,
}

/// names.c's `PPprec` (Defn.h): operator precedence.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
pub enum Prec {
    Fn = 0,
    Eq = 1,
    Left = 2,
    Right = 3,
    Tilde = 4,
    Or = 5,
    And = 6,
    Not = 7,
    Compare = 8,
    Sum = 9,
    Prod = 10,
    Percent = 11,
    Colon = 12,
    Sign = 13,
    Power = 14,
    Subset = 15,
    Dollar = 16,
    Ns = 17,
}

/// names.c's `PPinfo`: the deparse columns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PpInfo {
    pub kind: PpKind,
    pub prec: Prec,
    pub right_assoc: bool,
}

/// What a builtin can do besides compute its result: decides how
/// differential mode (`ROBIGO_BUILTIN_DIFF`, docs/g3.md §10, §16) compares
/// it with GNU R's. That comparison is out of process for every class
/// (scripts/builtin-diff.py: generated cases run in GNU R 4.6.2 and in
/// robigo-rt, their records compared byte for byte); which classes it runs
/// yet, and what it records for each, is in docs/verification.md, "Builtin
/// differential". D0 kept one implementation, so the same-process mode
/// [`Builtin::same_process_ok`] gates has no second one to run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    /// The result, warnings and errors depend only on the argument values
    /// and the isolate's locale. It may dispatch (an internal generic) or
    /// coerce through R code when an input is an object or package ALTREP:
    /// those inputs are what makes a call callback-capable.
    Pure,
    /// Reads or changes bindings: active bindings and promises run R code,
    /// and the effect is on shared state.
    Env,
    /// Runs R code by design (`eval`, `lapply`, `do.call`).
    Calls,
    /// Reads or advances the RNG (`.Random.seed`).
    Rng,
    /// Writes output or touches the world outside the isolate.
    External,
}

/// One row of the registry.
#[derive(Clone, Copy, Debug)]
pub struct Builtin {
    /// `PRIMNAME`.
    pub name: &'static str,
    /// `PRIMFUN`.
    pub fun: BuiltinFn,
    /// `PRIMVAL`: names.c's `code` (the operator, or the variant of a
    /// shared `do_*`). The function is already specialized to it.
    pub code: i32,
    /// names.c's eval column, `XYZ` as written there.
    pub eval: u16,
    /// `PRIMARITY`: the number of arguments, -1 for any.
    pub arity: i32,
    /// `PPINFO`.
    pub pp: PpInfo,
    pub effect: Effect,
}

impl Builtin {
    /// `PRIMPRINT`: what `R_Visible` is after the call.
    pub const fn visibility(&self) -> Visibility {
        match (self.eval / 100) % 10 {
            0 => Visibility::On,
            1 => Visibility::Off,
            _ => Visibility::Custom,
        }
    }

    /// `PRIMINTERNAL`: reached through `.Internal(...)`, not `.Primitive`.
    pub const fn is_internal(&self) -> bool {
        (self.eval / 10) % 10 == 1
    }

    /// A BUILTINSXP (arguments evaluated), not a SPECIALSXP.
    pub const fn evaluates_args(&self) -> bool {
        self.eval % 10 == 1
    }

    /// Call the builtin as GNU R's `eval` does (the dispatch boundary): set
    /// `R_Visible` from names.c's eval column before the call (a special or
    /// an `.Internal` always, a primitive builtin unless the column says it
    /// decides) and after it (unless it decides), and check that a call that
    /// returned `Ok` wrote `out`: panics otherwise, since an unwritten result
    /// is the builtin's bug, not a NULL one.
    // R: eval.c:eval (SPECIALSXP, BUILTINSXP), names.c:do_internal
    pub fn invoke(&self, cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
        // a builtin may change what an argument expression evaluates to
        // (a binding, an object in place) or look at an argument: the
        // values callers computed early are dropped (docs/g3.md §6.2)
        cx.note_effect();
        let flag = (self.eval / 100) % 10;
        if flag < 2 || !self.evaluates_args() || self.is_internal() {
            cx.set_visible(flag != 1);
        }
        let res = out.root();
        (self.fun)(cx, call, args, env, out)?;
        if flag < 2 {
            cx.set_visible(flag != 1);
        }
        if !res.is_written(cx) {
            unwritten(self.name);
        }
        Ok(())
    }

    /// `checkArity(op, args)` / `Rf_checkArityCall`: GNU R's message when
    /// the number of arguments is not [`Builtin::arity`] (an `.Internal`'s
    /// with the context's call, a primitive's with its own).
    // R: errors.c:Rf_checkArityCall
    #[inline(always)]
    pub fn check_arity(&self, cx: &mut Cx, call: Root<'_>, args: Args<'_>) -> RResult<()> {
        let n = args.len();
        if self.arity < 0 || self.arity as usize == n {
            return Ok(());
        }
        self.arity_error(cx, call, n)
    }

    #[cold]
    #[inline(never)]
    fn arity_error(&self, cx: &mut Cx, call: Root<'_>, n: usize) -> RResult<()> {
        let n_s = n.to_string();
        let a_s = self.arity.to_string();
        if self.is_internal() {
            let msg = cx.tr_r_nfmt(
                "%d argument passed to .Internal(%s) which requires %d",
                "%d arguments passed to .Internal(%s) which requires %d",
                n as u64,
                &[n_s.as_bytes(), self.name.as_bytes(), a_s.as_bytes()],
            );
            Err(cx.error_bytes(&msg))
        } else {
            let msg = cx.tr_r_nfmt(
                "%d argument passed to '%s' which requires %d",
                "%d arguments passed to '%s' which requires %d",
                n as u64,
                &[n_s.as_bytes(), self.name.as_bytes(), a_s.as_bytes()],
            );
            Err(cx.error_call_bytes(Some(call), &msg))
        }
    }

    /// Whether differential mode may run this builtin twice in one process
    /// on these arguments (docs/g3.md §10): it is [`Effect::Pure`] and no
    /// argument, nor any element of a list argument, is an object
    /// (dispatch, `as.character` methods) or a package ALTREP object.
    pub fn same_process_ok(&self, cx: &Cx, args: Args<'_>) -> bool {
        fn inert(x: Ref<'_>, depth: u32) -> bool {
            if x.is_object() || x.needs_rooted_altrep() {
                return false;
            }
            match x.view() {
                View::List(v) | View::Expr(v) => {
                    depth < 64 && v.as_slice().unwrap().iter().all(|&e| inert(e, depth + 1))
                }
                View::Env(_) | View::Closure(_) | View::Promise(_) | View::ExtPtr(_) | View::WeakRef(_) => false,
                _ => true,
            }
        }
        self.effect == Effect::Pure && !args.any_package_altrep() && (0..args.len()).all(|i| inert(args.get(cx, i), 0))
    }
}

#[cold]
#[inline(never)]
fn unwritten(name: &str) -> ! {
    panic!("robigo: builtin '{name}' returned Ok without writing its result")
}

const fn pp(kind: PpKind, prec: Prec, right_assoc: bool) -> PpInfo {
    PpInfo { kind, prec, right_assoc }
}

const FUNCALL: PpInfo = pp(PpKind::Funcall, Prec::Fn, false);
const FUNCTION: PpInfo = pp(PpKind::Function, Prec::Fn, false);

/// A row as names.c writes it, for a function that serves this one name.
/// A function shared by several names (`do_arith`) is declared with
/// [`op!`] instead, which specializes it to the row's code. The eval
/// column is checked here, at compile time: `XYZ` with X in 0..=2 and Y, Z
/// in 0..=1.
const fn row(
    name: &'static str,
    fun: BuiltinFn,
    code: i32,
    eval: u16,
    arity: i32,
    pp: PpInfo,
    effect: Effect,
) -> Builtin {
    assert!(
        eval < 1000 && eval / 100 <= 2 && (eval / 10) % 10 <= 1 && eval % 10 <= 1,
        "robigo: names.c's eval column is XYZ: X in 0..=2, Y and Z in 0..=1"
    );
    Builtin { name, fun, code, eval, arity, pp, effect }
}

/// A row whose function is shared by several names and specialized to the
/// row's names.c `code` (`do_arith::<PLUSOP>` for `"+"`): the code is
/// written once, and the function's specialization and the row's `code`
/// column come from it, so they cannot disagree.
macro_rules! op {
    ($name:literal, $code:expr, $($f:ident)::+, $eval:literal, $arity:expr, $pp:expr, $effect:expr) => {
        row($name, $($f)::+::<{ $code }>, $code as i32, $eval, $arity, $pp, $effect)
    };
}

use crate::kernel::arith::{DIVOP, IDIVOP, MINUSOP, MODOP, PLUSOP, POWOP, TIMESOP};
use crate::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NEOP};
use Effect::{Calls, Env, External, Pure, Rng};
use PpKind::{Binary, Binary2, Unary};

/// The registry: names.c's rows for the builtins of this crate, in names.c's
/// order.
// R: names.c:R_FunTab
pub static BUILTINS: &[Builtin] = &[
    // subset.c
    row(".subset", subset::do_subset_dflt, 1, 1, -1, FUNCALL, Pure),
    row(".subset2", subset::do_subset2_dflt, 2, 1, -1, FUNCALL, Pure),
    // attrib.c
    row("names", attrib::do_names, 0, 1, 1, FUNCALL, Pure),
    row("names<-", attrib::do_namesgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    // arithmetic.c
    op!("+", PLUSOP, arith::do_arith, 1, -1, pp(Binary, Prec::Sum, false), Pure),
    op!("-", MINUSOP, arith::do_arith, 1, -1, pp(Binary, Prec::Sum, false), Pure),
    op!("*", TIMESOP, arith::do_arith, 1, 2, pp(Binary, Prec::Prod, false), Pure),
    op!("/", DIVOP, arith::do_arith, 1, 2, pp(Binary2, Prec::Prod, false), Pure),
    op!("^", POWOP, arith::do_arith, 1, 2, pp(Binary2, Prec::Power, true), Pure),
    op!("%%", MODOP, arith::do_arith, 1, 2, pp(Binary2, Prec::Percent, false), Pure),
    op!("%/%", IDIVOP, arith::do_arith, 1, 2, pp(Binary2, Prec::Percent, false), Pure),
    // array.c's matrix products (primitives, the matrixOps group)
    row("%*%", array::do_matprod::<0>, 0, 1, 2, pp(Binary, Prec::Percent, false), Pure),
    row("crossprod", array::do_matprod::<1>, 1, 1, 1, FUNCALL, Pure),
    row("tcrossprod", array::do_matprod::<2>, 2, 1, 1, FUNCALL, Pure),
    // relop.c
    op!("==", EQOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    op!("!=", NEOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    op!("<", LTOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    op!("<=", LEOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    op!(">=", GEOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    op!(">", GTOP, relop::do_relop, 1, 2, pp(Binary, Prec::Compare, false), Pure),
    // logic.c
    op!("&", 1, logic::do_logic, 1, 2, pp(Binary, Prec::And, false), Pure),
    op!("|", 2, logic::do_logic, 1, 2, pp(Binary, Prec::Or, false), Pure),
    op!("!", 3, logic::do_logic, 1, 1, pp(Unary, Prec::Not, false), Pure),
    // array.c
    row("matrix", array::do_matrix, 0, 11, 7, FUNCALL, Pure),
    row("lengths", array::do_lengths, 0, 11, 2, FUNCALL, Pure),
    row("drop", array::do_drop, 0, 11, 1, FUNCALL, Pure),
    row("array", array::do_array, 0, 11, 3, FUNCALL, Pure),
    row("t.default", array::do_transpose, 0, 11, 1, FUNCALL, Pure),
    row("aperm", array::do_aperm, 0, 11, 3, FUNCALL, Pure),
    op!("row", 1, array::do_rowscols, 11, 1, FUNCALL, Pure),
    op!("col", 2, array::do_rowscols, 11, 1, FUNCALL, Pure),
    row("asplit", array::do_asplit, 0, 11, 8, FUNCALL, Pure),
    row("diag", array::do_diag, 0, 11, 3, FUNCALL, Pure),
    row("backsolve", array::do_backsolve, 0, 11, 5, FUNCALL, Pure),
    row("max.col", array::do_maxcol, 0, 11, 2, FUNCALL, Rng),
    // bind.c
    row("c", bind::do_c, 0, 1, -1, FUNCALL, Pure),
    row("unlist", bind::do_unlist, 0, 11, 3, FUNCALL, Pure),
    // apply.c
    row("lapply", apply::do_lapply, 0, 10, 2, FUNCALL, Calls),
    row("vapply", apply::do_vapply, 0, 10, 4, FUNCALL, Calls),
    row("islistfactor", apply::do_islistfactor, 0, 11, 2, FUNCALL, Pure),
    // mapply.c
    row("mapply", apply::do_mapply, 0, 11, 3, FUNCALL, Calls),
    // attrib.c, objects.c
    row("attributes", attrib::do_attributes, 0, 1, 1, FUNCALL, Pure),
    row("attr", attrib::do_attr, 0, 1, -1, FUNCALL, Pure),
    row("class", attrib::do_data_class, 0, 1, 1, FUNCALL, Pure),
    row("oldClass", attrib::do_oldclass, 0, 1, 1, FUNCALL, Pure),
    row("dim", attrib::do_dim, 0, 1, 1, FUNCALL, Pure),
    row("dimnames", attrib::do_dimnames, 0, 1, 1, FUNCALL, Pure),
    // attrib.c, coerce.c, objects.c: the writers (B2a)
    row("oldClass<-", attrib::do_classgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("class<-", attrib::do_set_class, 0, 1, 2, FUNCALL, Pure),
    row("unclass", attrib::do_unclass, 0, 1, 1, FUNCALL, Pure),
    row("dimnames<-", attrib::do_dimnamesgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("dim<-", attrib::do_dimgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("attributes<-", attrib::do_attributesgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("attr<-", attrib::do_attrgets, 0, 1, 3, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("levels<-", attrib::do_levelsgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("comment", attrib::do_comment, 0, 11, 1, FUNCALL, Pure),
    row("comment<-", attrib::do_commentgets, 0, 11, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("shortRowNames", attrib::do_short_row_names, 0, 11, 2, FUNCALL, Pure),
    // (writes its second argument in place: shared state)
    row("copyDFattr", attrib::do_copy_df_attr, 0, 11, 2, FUNCALL, Env),
    // unique.c, identical.c
    row("match", unique::do_match, 0, 11, 4, FUNCALL, Pure),
    op!("duplicated", 0, unique::do_duplicated, 11, 4, FUNCALL, Pure),
    op!("unique", 1, unique::do_duplicated, 11, 4, FUNCALL, Pure),
    op!("anyDuplicated", 2, unique::do_duplicated, 11, 3, FUNCALL, Pure),
    row("make.unique", unique::do_make_unique, 0, 11, 2, FUNCALL, Pure),
    row("pmatch", unique::do_pmatch, 0, 11, 4, FUNCALL, Pure),
    row("match.call", unique::do_matchcall, 0, 11, 4, FUNCALL, Env),
    row("identical", identical::do_identical, 0, 11, 8, FUNCALL, Pure),
    // options.c, errors.c, sysutils.c, platform.c
    row("options", options::do_options, 0, 211, -1, FUNCALL, Env),
    row("getOption", options::do_get_option, 0, 11, 1, FUNCALL, Env),
    row("gettext", errors::do_gettext, 0, 11, 3, FUNCALL, Pure),
    row("ngettext", errors::do_ngettext, 0, 11, 4, FUNCALL, Pure),
    row("bindtextdomain", errors::do_bindtextdomain, 0, 11, 2, FUNCALL, External),
    row("interactive", sysutils::do_interactive, 0, 1, 0, FUNCALL, Pure),
    row("Sys.getenv", sysutils::do_getenv, 0, 11, 2, FUNCALL, External),
    row("tempfile", sysutils::do_tempfile, 0, 11, 3, FUNCALL, External),
    row("tempdir", sysutils::do_tempdir, 0, 11, 1, FUNCALL, External),
    row("iconv", sysutils::do_iconv, 0, 11, 6, FUNCALL, External),
    row("Sys.setenv", sysutils::do_setenv, 0, 111, 2, FUNCALL, External),
    row("Sys.unsetenv", sysutils::do_unsetenv, 0, 111, 1, FUNCALL, External),
    row("l10n_info", sysutils::do_l10n_info, 0, 11, 0, FUNCALL, Pure),
    row("Sys.getlocale", sysutils::do_getlocale, 0, 11, 1, FUNCALL, External),
    row("Sys.setlocale", sysutils::do_setlocale, 0, 11, 2, FUNCALL, External),
    row("commandArgs", sysutils::do_command_args, 0, 11, 0, FUNCALL, External),
    row("readRenviron", sysutils::do_read_renviron, 0, 111, 1, FUNCALL, External),
    #[cfg(windows)]
    row("system", sysutils::do_system, 0, 211, 7, FUNCALL, External),
    #[cfg(not(windows))]
    row("system", sysutils::do_system, 0, 211, 4, FUNCALL, External),
    #[cfg(not(unix))]
    row("Sys.which", sysutils::do_sys_which, 0, 11, 1, FUNCALL, External),
    #[cfg(windows)]
    row("shell.exec", sysutils::do_shell_exec, 0, 111, 1, FUNCALL, External),
    #[cfg(windows)]
    row("mkjunction", sysutils::do_mkjunction, 0, 11, 2, FUNCALL, External),
    // platform.c
    row("file.access", platform::do_fileaccess, 0, 11, 2, FUNCALL, External),
    row("file.copy", platform::do_filecopy, 0, 11, 6, FUNCALL, External),
    row("file.link", platform::do_filelink, 0, 11, 2, FUNCALL, External),
    row("file.show", platform::do_fileshow, 0, 111, 5, FUNCALL, External),
    row("file.symlink", platform::do_filesymlink, 0, 11, 2, FUNCALL, External),
    row("machine", platform::do_machine, 0, 11, 0, FUNCALL, Pure),
    row("altrep_class", platform::do_altrep_class, 0, 11, 1, FUNCALL, Pure),
    row("list.dirs", platform::do_listdirs, 0, 11, 3, FUNCALL, External),
    row("Sys.readlink", platform::do_readlink, 0, 11, 1, FUNCALL, External),
    row("Sys.umask", platform::do_sysumask, 0, 211, 1, FUNCALL, External),
    row("unlink", platform::do_unlink, 0, 111, 4, FUNCALL, External),
    row("setFileTime", platform::do_setfiletime, 0, 111, 2, FUNCALL, External),
    row("date", platform::do_date, 0, 11, 0, FUNCALL, External),
    row("Sys.sleep", platform::do_syssleep, 0, 111, 1, FUNCALL, External),
    row("Sys.localeconv", platform::do_localeconv, 0, 11, 0, FUNCALL, External),
    row("capabilities", platform::do_capabilities, 0, 11, 0, FUNCALL, External),
    row("capabilitiesX11", platform::do_capabilities_x11, 0, 11, 0, FUNCALL, External),
    row("eSoftVersion", platform::do_esoftversion, 0, 11, 0, FUNCALL, External),
    // summary.c, logic.c, arithmetic.c
    op!("sum", 0, summary::do_summary, 1, -1, FUNCALL, Pure),
    op!("mean", 1, summary::do_summary, 11, 1, FUNCALL, Pure),
    op!("prod", 4, summary::do_summary, 1, -1, FUNCALL, Pure),
    row("range", summary::do_range, 0, 1, -1, FUNCALL, Pure),
    row("which", summary::do_which, 0, 11, 1, FUNCALL, Pure),
    op!("which.min", 0, summary::do_first_min, 11, 1, FUNCALL, Pure),
    op!("which.max", 1, summary::do_first_min, 11, 1, FUNCALL, Pure),
    row("as.POSIXct", datetime::do_as_posixct, 0, 11, 2, FUNCALL, External),
    row("strptime", datetime::do_strptime, 0, 11, 3, FUNCALL, External),
    row("as.POSIXlt", datetime::do_as_posixlt, 0, 11, 2, FUNCALL, External),
    row("Date2POSIXlt", datetime::do_d2posixlt, 0, 11, 2, FUNCALL, Pure),
    row("POSIXlt2Date", datetime::do_posixlt2d, 0, 11, 1, FUNCALL, Pure),
    row("format.POSIXlt", datetime::do_format_posixlt, 0, 11, 4, FUNCALL, External),
    op!("balancePOSIXlt", 0, datetime::do_balance_posixlt, 11, 3, FUNCALL, External),
    op!("unCfillPOSIXlt", 1, datetime::do_balance_posixlt, 1, 1, FUNCALL, External),
    #[cfg(windows)]
    row("tzone_name", datetime::do_tzone_name, 0, 11, 0, FUNCALL, External),
    // times.c, sysutils.c (proc.time, time limits)
    row("Sys.time", times::do_systime, 0, 11, 0, FUNCALL, External),
    row("proc.time", times::do_proctime, 0, 1, 0, FUNCALL, External),
    row("setTimeLimit", times::do_settimelimit, 0, 111, 3, FUNCALL, External),
    row("setSessionTimeLimit", times::do_setsessiontimelimit, 0, 111, 2, FUNCALL, External),
    // sys-unix.c
    row("Sys.info", sysinfo::do_sysinfo, 0, 11, 0, FUNCALL, External),
    // sysutils.c
    row("Sys.glob", glob::do_glob, 0, 11, 2, FUNCALL, External),
    op!("min", 2, summary::do_summary, 1, -1, FUNCALL, Pure),
    op!("max", 3, summary::do_summary, 1, -1, FUNCALL, Pure),
    // cum.c
    op!("cumsum", 1, cum::do_cum, 1, 1, FUNCALL, Pure),
    op!("cumprod", 2, cum::do_cum, 1, 1, FUNCALL, Pure),
    op!("cummax", 3, cum::do_cum, 1, 1, FUNCALL, Pure),
    op!("cummin", 4, cum::do_cum, 1, 1, FUNCALL, Pure),
    op!("all", 1, summary::do_logic3, 1, -1, FUNCALL, Pure),
    op!("any", 2, summary::do_logic3, 1, -1, FUNCALL, Pure),
    op!("pmin", 0, summary::do_pmin, 11, -1, FUNCALL, Pure),
    op!("pmax", 1, summary::do_pmin, 11, -1, FUNCALL, Pure),
    // arithmetic.c's mathematical functions
    // (log is robigo-rt's special, on math::do_log_builtin)
    op!("log10", 10010, math::do_log1arg, 1, 1, FUNCALL, Pure),
    op!("log2", 10002, math::do_log1arg, 1, 1, FUNCALL, Pure),
    row("abs", math::do_abs, 6, 1, 1, FUNCALL, Pure),
    op!("floor", 1, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("ceiling", 2, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("sqrt", 3, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("sign", 4, math::do_math1, 1, 1, FUNCALL, Pure),
    row("trunc", math::do_trunc, 5, 1, -1, FUNCALL, Pure),
    op!("exp", 10, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("expm1", 11, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("log1p", 12, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("cos", 20, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("sin", 21, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("tan", 22, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("acos", 23, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("asin", 24, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("atan", 25, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("cosh", 30, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("sinh", 31, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("tanh", 32, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("acosh", 33, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("asinh", 34, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("atanh", 35, math::do_math1, 1, 1, FUNCALL, Pure),
    // arithmetic.c's do_math2 rows of two numeric arguments
    op!("atan2", 0, math::do_math2_internal, 11, 2, FUNCALL, Pure),
    op!("lbeta", 2, math::do_math2_internal, 11, 2, FUNCALL, Pure),
    op!("beta", 3, math::do_math2_internal, 11, 2, FUNCALL, Pure),
    op!("lchoose", 4, math::do_math2_internal, 11, 2, FUNCALL, Pure),
    op!("choose", 5, math::do_math2_internal, 11, 2, FUNCALL, Pure),
    op!("dchisq", 6, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("pchisq", 7, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qchisq", 8, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("dexp", 9, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("pexp", 10, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qexp", 11, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("dgeom", 12, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("pgeom", 13, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qgeom", 14, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("dpois", 15, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("ppois", 16, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qpois", 17, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("dt", 18, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("pt", 19, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qt", 20, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("dsignrank", 21, dist::do_math2, 11, 3, FUNCALL, Pure),
    op!("psignrank", 22, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("qsignrank", 23, dist::do_math2, 11, 4, FUNCALL, Pure),
    op!("besselJ", 24, dist::do_math2, 11, 2, FUNCALL, Pure),
    op!("besselY", 25, dist::do_math2, 11, 2, FUNCALL, Pure),
    op!("psigamma", 26, dist::do_math2, 11, 2, FUNCALL, Pure),
    // arithmetic.c's do_math3 rows
    op!("dbeta", 1, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pbeta", 2, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qbeta", 3, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dbinom", 4, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pbinom", 5, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qbinom", 6, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dcauchy", 7, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pcauchy", 8, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qcauchy", 9, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("df", 10, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pf", 11, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qf", 12, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dgamma", 13, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pgamma", 14, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qgamma", 15, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dlnorm", 16, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("plnorm", 17, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qlnorm", 18, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dlogis", 19, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("plogis", 20, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qlogis", 21, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dnbinom", 22, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pnbinom", 23, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qnbinom", 24, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dnorm", 25, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pnorm", 26, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qnorm", 27, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dunif", 28, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("punif", 29, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qunif", 30, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dweibull", 31, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pweibull", 32, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qweibull", 33, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dnchisq", 34, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pnchisq", 35, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qnchisq", 36, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dnt", 37, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pnt", 38, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qnt", 39, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("dwilcox", 40, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pwilcox", 41, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qwilcox", 42, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("besselI", 43, dist::do_math3, 11, 3, FUNCALL, Pure),
    op!("besselK", 44, dist::do_math3, 11, 3, FUNCALL, Pure),
    op!("dnbinom_mu", 45, dist::do_math3, 11, 4, FUNCALL, Pure),
    op!("pnbinom_mu", 46, dist::do_math3, 11, 5, FUNCALL, Pure),
    op!("qnbinom_mu", 47, dist::do_math3, 11, 5, FUNCALL, Pure),
    // arithmetic.c's do_math4 rows
    op!("dhyper", 1, dist::do_math4, 11, 5, FUNCALL, Pure),
    op!("phyper", 2, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("qhyper", 3, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("dnbeta", 4, dist::do_math4, 11, 5, FUNCALL, Pure),
    op!("pnbeta", 5, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("qnbeta", 6, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("dnf", 7, dist::do_math4, 11, 5, FUNCALL, Pure),
    op!("pnf", 8, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("qnf", 9, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("dtukey", 10, dist::do_math4, 11, 5, FUNCALL, Pure),
    op!("ptukey", 11, dist::do_math4, 11, 6, FUNCALL, Pure),
    op!("qtukey", 12, dist::do_math4, 11, 6, FUNCALL, Pure),
    // random.c and unique.c's sample2
    op!("rchisq", 0, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rexp", 1, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rgeom", 2, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rpois", 3, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rt", 4, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rsignrank", 5, random::do_random1, 11, 2, FUNCALL, Rng),
    op!("rbeta", 0, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rbinom", 1, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rcauchy", 2, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rf", 3, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rgamma", 4, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rlnorm", 5, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rlogis", 6, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rnbinom", 7, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rnbinom_mu", 13, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rnchisq", 12, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rnorm", 8, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("runif", 9, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rweibull", 10, random::do_random2, 11, 3, FUNCALL, Rng),
    op!("rwilcox", 11, random::do_random2, 11, 3, FUNCALL, Rng),
    row("rhyper", random::do_random3, 0, 11, 4, FUNCALL, Rng),
    row("sample", random::do_sample, 0, 11, 4, FUNCALL, Rng),
    row("sample2", random::do_sample2, 0, 11, 2, FUNCALL, Rng),
    op!("lgamma", 40, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("gamma", 41, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("digamma", 42, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("trigamma", 43, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("cospi", 47, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("sinpi", 48, math::do_math1, 1, 1, FUNCALL, Pure),
    op!("tanpi", 49, math::do_math1, 1, 1, FUNCALL, Pure),
    // RNG.c
    row("RNGkind", rng::do_rngkind, 0, 11, 3, FUNCALL, Rng),
    row("set.seed", rng::do_setseed, 0, 111, 4, FUNCALL, Rng),
    // context.c
    op!("sys.parent", 1, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.call", 2, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.frame", 3, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.function", 9, context::do_sys, 11, -1, FUNCALL, Env),
    // (S1) the rest of do_sys's family
    op!("sys.nframe", 4, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.calls", 5, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.frames", 6, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.on.exit", 7, context::do_sys, 11, -1, FUNCALL, Env),
    op!("sys.parents", 8, context::do_sys, 11, -1, FUNCALL, Env),
    // (S1) as.call
    row("as.call", is::do_ascall, 0, 1, 1, FUNCALL, Pure),
    row("parent.frame", context::do_parentframe, 0, 11, 1, FUNCALL, Env),
    // builtin.c, array.c, util.c
    row("vector", builtin::do_makevector, 0, 11, 2, FUNCALL, Pure),
    row("all.names", builtin::do_allnames, 0, 11, 4, FUNCALL, Pure),
    row("length", builtin::do_length, 0, 1, 1, FUNCALL, Pure),
    row("environment", builtin::do_envir, 0, 11, 1, FUNCALL, Env),
    row("formals", builtin::do_formals, 0, 11, 1, FUNCALL, Pure),
    row("body", builtin::do_body, 0, 11, 1, FUNCALL, Pure),
    row("bodyCode", builtin::do_bodycode, 0, 11, 1, FUNCALL, Pure),
    row("parent.env", builtin::do_parentenv, 0, 11, 1, FUNCALL, Pure),
    row("asCharacterFactor", coerce::vector::do_as_character_factor, 0, 11, 1, FUNCALL, Pure),
    op!("colSums", 0, array::do_colsum, 11, 4, FUNCALL, Pure),
    op!("colMeans", 1, array::do_colsum, 11, 4, FUNCALL, Pure),
    op!("rowSums", 2, array::do_colsum, 11, 4, FUNCALL, Pure),
    op!("rowMeans", 3, array::do_colsum, 11, 4, FUNCALL, Pure),
    row("length<-", builtin::do_lengthgets, 0, 1, 2, pp(PpKind::Funcall, Prec::Left, true), Pure),
    row("complex", complex::do_complex, 0, 11, 3, FUNCALL, Pure),
    row("nargs", builtin::do_nargs, 1, 1, 0, FUNCALL, Env),
    // seq.c
    row(":", seq::do_colon, 0, 1, 2, pp(Binary2, Prec::Colon, false), Pure),
    row("rep", seq::do_rep, 0, 0, -1, FUNCALL, Pure),
    row("rep_len", seq::do_rep_len, 0, 11, 2, FUNCALL, Pure),
    row("rep.int", seq::do_rep_int, 0, 11, 2, FUNCALL, Pure),
    row("seq.int", seq::do_seq, 0, 1, -1, FUNCALL, Pure),
    row("seq_along", seq::do_seq_along, 0, 1, 1, FUNCALL, Pure),
    row("seq_len", seq::do_seq_len, 0, 1, 1, FUNCALL, Pure),
    // coerce.c
    op!("is.null", 0, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.logical", 10, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.integer", 13, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.double", 14, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.complex", 15, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.character", 16, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.symbol", 1, is::do_is, 1, 1, FUNCALL, Pure),
    row("is.name", is::do_is_name, 1, 1, 1, FUNCALL, Pure),
    op!("is.environment", 4, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.list", 19, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.pairlist", 2, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.expression", 20, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.raw", 24, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.object", 50, is::do_is, 1, 1, FUNCALL, Pure),
    op!("isS4", 51, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.numeric", 100, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.matrix", 101, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.array", 102, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.atomic", 200, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.recursive", 201, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.call", 300, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.language", 301, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.function", 302, is::do_is, 1, 1, FUNCALL, Pure),
    op!("is.single", 999, is::do_is, 1, 1, FUNCALL, Pure),
    op!("as.character", 0, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.integer", 1, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.double", 2, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.numeric", 2, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.complex", 3, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.logical", 4, coerce::do_asatomic, 1, -1, FUNCALL, Pure),
    op!("as.raw", 5, coerce::do_asatomic, 1, 1, FUNCALL, Pure),
    row("as.vector", coerce::do_asvector, 0, 11, 2, FUNCALL, Pure),
    row("typeof", coerce::do_typeof, 1, 11, 1, FUNCALL, Pure),
    row("is.vector", coerce::do_isvector, 0, 11, 2, FUNCALL, Pure),
    row("is.na", coerce::do_isna, 0, 1, 1, FUNCALL, Pure),
    row("is.nan", coerce::do_isnan, 0, 1, 1, FUNCALL, Pure),
    row("is.finite", coerce::do_isfinite, 0, 1, 1, FUNCALL, Pure),
    row("is.infinite", coerce::do_isinfinite, 0, 1, 1, FUNCALL, Pure),
    row("anyNA", coerce::do_any_na, 0, 1, -1, FUNCALL, Pure),
    row("storage.mode<-", coerce::do_storage_mode, 0, 1, 2, FUNCALL, Pure),
    row("do.call", coerce::do_docall, 0, 211, 3, FUNCALL, Calls),
    row("as.function.default", coerce::do_asfunction, 0, 11, 2, FUNCTION, Pure),
    // eval.c: the byte-code compiler's internals
    row("mkCode", bytecode::do_mkcode, 0, 11, 2, FUNCALL, Pure),
    row("bcClose", bytecode::do_bcclose, 0, 11, 3, FUNCALL, Pure),
    row("is.builtin.internal", bytecode::do_is_builtin_internal, 0, 11, 1, FUNCALL, Pure),
    row("disassemble", bytecode::do_disassemble, 0, 11, 1, FUNCALL, Pure),
    row("bcVersion", bytecode::do_bcversion, 0, 11, 0, FUNCALL, Pure),
    row("growconst", bytecode::do_growconst, 0, 11, 1, FUNCALL, Pure),
    // (writes its buffer in place, whoever else holds it)
    row("putconst", bytecode::do_putconst, 0, 11, 3, FUNCALL, Env),
    row("getconst", bytecode::do_getconst, 0, 11, 2, FUNCALL, Pure),
    // envir.c
    op!("get", 1, envir::do_get, 11, 4, FUNCALL, Env),
    op!("get0", 2, envir::do_get, 11, 5, FUNCALL, Env),
    row("mget", envir::do_mget, 1, 11, 5, FUNCALL, Env),
    op!("exists", 0, envir::do_get, 11, 4, FUNCALL, Env),
    row("assign", envir::do_assign, 0, 111, 4, FUNCALL, Env),
    row("delayedAssign", envir::do_delayed, 0, 111, 4, FUNCALL, Env),
    row("emptyenv", envir::do_emptyenv, 0, 1, 0, FUNCALL, Pure),
    row("baseenv", envir::do_baseenv, 0, 1, 0, FUNCALL, Pure),
    row("globalenv", envir::do_globalenv, 0, 1, 0, FUNCALL, Pure),
    row("getBindingType", envir::do_binding_type, 0, 11, 2, FUNCALL, Env),
    row("new.env", envir::do_newenv, 0, 11, 3, FUNCALL, Env),
    row("remove", envir::do_remove, 0, 111, 3, FUNCALL, Env),
    row("as.environment", envir::do_as_environment, 0, 1, 1, FUNCALL, Env),
    row("ls", envir::do_ls, 1, 11, 3, FUNCALL, Env),
    row("env2list", envir::do_env2list, 0, 11, 3, FUNCALL, Calls),
    row("eapply", envir::do_eapply, 0, 10, 4, FUNCALL, Calls),
    row("builtins", envir::do_builtins, 0, 11, 1, FUNCALL, Env),
    row("list2env", envir::do_list2env, 0, 11, 2, FUNCALL, Env),
    row("lockEnvironment", envir::do_lock_env, 0, 111, 2, FUNCALL, Env),
    row("lockBinding", envir::do_lock_bnd, 0, 111, 2, FUNCALL, Env),
    row("unlockBinding", envir::do_unlock_bnd, 1, 111, 2, FUNCALL, Env),
    row("bindingIsLocked", envir::do_bnd_is_locked, 0, 11, 2, FUNCALL, Env),
    row("environmentIsLocked", envir::do_env_is_locked, 0, 11, 1, FUNCALL, Env),
    row("makeActiveBinding", envir::do_mk_active_bnd, 0, 111, 3, FUNCALL, Env),
    row("bindingIsActive", envir::do_bnd_is_active, 0, 11, 2, FUNCALL, Env),
    row("activeBindingFunction", envir::do_active_bnd_fun, 0, 11, 2, FUNCALL, Env),
    row("delayedBindingExpression", envir::do_delayed_binding_expr, 0, 11, 2, FUNCALL, Env),
    row("delayedBindingEnvironment", envir::do_delayed_binding_env, 0, 11, 2, FUNCALL, Env),
    row("forcedBindingExpression", envir::do_forced_binding_expr, 0, 11, 2, FUNCALL, Env),
    row("env.profile", envir::do_envprofile, 0, 211, 1, FUNCALL, Env),
    row("...elt", envir::do_dots_elt, 0, 201, 1, FUNCALL, Env),
    row("...length", envir::do_dots_length, 0, 1, 0, FUNCALL, Env),
    row("...names", envir::do_dots_names, 0, 1, 0, FUNCALL, Env),
    row("dotsExist", envir::do_dots_exist, 0, 11, 2, FUNCALL, Env),
    row("getDotType", envir::do_dot_type, 0, 11, 3, FUNCALL, Env),
    row("dotDelayedExpression", envir::do_dot_delayed_expr, 0, 11, 3, FUNCALL, Env),
    row("dotDelayedEnvironment", envir::do_dot_delayed_env, 0, 11, 3, FUNCALL, Env),
    row("dotForcedExpression", envir::do_dot_forced_expr, 0, 11, 3, FUNCALL, Env),
    row("dotsLength", envir::do_cdots_length, 0, 11, 2, FUNCALL, Env),
    row("dotsNames", envir::do_cdots_names, 0, 11, 2, FUNCALL, Env),
    row("dotsElt", envir::do_cdots_elt, 0, 11, 3, FUNCALL, Calls),
    // paste.c, character.c
    op!("paste", 0, paste::do_paste, 11, 4, FUNCALL, Pure),
    op!("paste0", 1, paste::do_paste, 11, 3, FUNCALL, Pure),
    row("nchar", character::do_nchar, 1, 11, 4, FUNCALL, Pure),
    row("strsplit", grep::do_strsplit, 1, 11, 5, FUNCALL, Pure),
    op!("grep", 0, grep::do_grep, 11, 8, FUNCALL, Pure),
    op!("grepl", 1, grep::do_grep, 11, 8, FUNCALL, Pure),
    op!("sub", 0, grep::do_gsub, 11, 7, FUNCALL, Pure),
    op!("gsub", 1, grep::do_gsub, 11, 7, FUNCALL, Pure),
    op!("regexpr", 0, grep::do_regexpr, 11, 6, FUNCALL, Pure),
    op!("gregexpr", 1, grep::do_regexpr, 11, 6, FUNCALL, Pure),
    row("regexec", grep::do_regexec, 1, 11, 5, FUNCALL, Pure),
    row("nzchar", character::do_nzchar, 1, 1, -1, FUNCALL, Pure),
    row("encodeString", character::do_encode_string, 1, 11, 5, FUNCALL, Pure),
    row("strtoi", character::do_strtoi, 0, 11, 2, FUNCALL, Pure),
    // raw.c, util.c's encodings
    row("charToRaw", raw::do_char_to_raw, 1, 11, 1, FUNCALL, Pure),
    row("rawToChar", raw::do_raw_to_char, 1, 11, 2, FUNCALL, Pure),
    row("utf8ToInt", raw::do_utf8_to_int, 1, 11, 1, FUNCALL, Pure),
    row("intToUtf8", raw::do_int_to_utf8, 1, 11, 3, FUNCALL, Pure),
    row("tabulate", util::do_tabulate, 0, 11, 2, FUNCALL, Pure),
    row("validUTF8", util::do_valid_utf8, 1, 11, 1, FUNCALL, Pure),
    row("validEnc", util::do_valid_enc, 1, 11, 1, FUNCALL, Pure),
    op!("enc2native", 0, util::do_enc2, 1, 1, FUNCALL, Pure),
    op!("enc2utf8", 1, util::do_enc2, 1, 1, FUNCALL, Pure),
    row("substr", character::do_substr, 1, 11, 3, FUNCALL, Pure),
    row("strrep", character::do_strrep, 0, 11, 2, FUNCALL, Pure),
    row("sprintf", sprintf::do_sprintf, 1, 11, -1, FUNCALL, Pure),
    op!("startsWith", 0, character::do_starts_with, 11, 2, FUNCALL, Pure),
    op!("endsWith", 1, character::do_starts_with, 11, 2, FUNCALL, Pure),
    row("make.names", character::do_make_names, 0, 11, 2, FUNCALL, Pure),
    op!("tolower", 0, character::do_tolower, 11, 1, FUNCALL, Pure),
    op!("toupper", 1, character::do_tolower, 11, 1, FUNCALL, Pure),
    row("chartr", character::do_chartr, 1, 11, 3, FUNCALL, Pure),
    // version.c, platform.c's compilerVersion, paste.c's file.path
    row("Version", version::do_version, 0, 11, 0, FUNCALL, Pure),
    row("compilerVersion", version::do_compiler_version, 0, 11, 0, FUNCALL, Pure),
    row("file.path", paste::do_filepath, 0, 11, 2, FUNCALL, Pure),
    // util.c
    row("compareNumericVersion", util::do_compare_numeric_version, 0, 11, 2, FUNCALL, Pure),
    row("Encoding", util::do_encoding, 0, 11, 1, FUNCALL, Pure),
    row("setEncoding", util::do_setencoding, 0, 11, 2, FUNCALL, Pure),
    // sort.c, radixsort.c, altclasses.c's wrap_meta
    row("sort", sort::do_sort, 1, 11, 2, FUNCALL, Pure),
    row("is.unsorted", sort::do_isunsorted, 0, 11, 3, FUNCALL, Pure),
    row("sorted_fpass", sort::do_sorted_fpass, 0, 11, 3, FUNCALL, Pure),
    row("psort", sort::do_psort, 0, 11, 2, FUNCALL, Pure),
    row("qsort", sort::do_qsort, 0, 11, 2, FUNCALL, Pure),
    row("radixsort", sort::radix::do_radixsort, 0, 11, -1, FUNCALL, Pure),
    row("order", sort::do_order, 0, 11, -1, FUNCALL, Pure),
    row("rank", sort::do_rank, 0, 11, 3, FUNCALL, Pure),
    row("xtfrm", sort::do_xtfrm, 0, 1, 1, FUNCALL, Calls),
    // split.c
    row("split", split::do_split, 0, 11, 2, FUNCALL, Pure),
    row("wrap_meta", sort::do_wrap_meta, 0, 11, 3, FUNCALL, Pure),
    // eval.c (the isolate's math thread counts)
    row("setNumMathThreads", maththreads::do_setnumthreads, 0, 11, 1, FUNCALL, Env),
    row("setMaxNumMathThreads", maththreads::do_setmaxnumthreads, 0, 11, 1, FUNCALL, Env),
    // modules/lapack/Lapack.c
    row("La_qr_cmplx", lapack::do_la_qr_cmplx, 0, 11, 1, FUNCALL, Pure),
    row("La_rs", lapack::do_la_rs, 5, 11, 2, FUNCALL, Pure),
    row("La_rs_cmplx", lapack::do_la_rs_cmplx, 51, 11, 2, FUNCALL, Pure),
    row("La_rg", lapack::do_la_rg, 3, 11, 2, FUNCALL, Pure),
    row("La_rg_cmplx", lapack::do_la_rg_cmplx, 41, 11, 2, FUNCALL, Pure),
    row("La_dlange", lapack::do_la_dlange, 6, 11, 2, FUNCALL, Pure),
    row("La_dgecon", lapack::do_la_dgecon, 7, 11, 2, FUNCALL, Pure),
    row("La_dtrcon", lapack::do_la_dtrcon, 8, 11, 2, FUNCALL, Pure),
    row("La_dtrcon3", lapack::do_la_dtrcon3, 81, 11, 3, FUNCALL, Pure),
    row("La_zlange", lapack::do_la_zlange, 61, 11, 2, FUNCALL, Pure),
    row("La_zgecon", lapack::do_la_zgecon, 9, 11, 2, FUNCALL, Pure),
    row("La_ztrcon", lapack::do_la_ztrcon, 10, 11, 2, FUNCALL, Pure),
    row("La_ztrcon3", lapack::do_la_ztrcon3, 13, 11, 3, FUNCALL, Pure),
    row("La_solve_cmplx", lapack::do_la_solve_cmplx, 11, 11, 3, FUNCALL, Pure),
    row("La_solve", lapack::do_la_solve, 100, 11, 3, FUNCALL, Pure),
    row("La_qr", lapack::do_la_qr, 101, 11, 1, FUNCALL, Pure),
    row("La_chol", lapack::do_la_chol, 200, 11, 3, FUNCALL, Pure),
    row("La_chol2inv", lapack::do_la_chol2inv, 201, 11, 2, FUNCALL, Pure),
    row("qr_coef_real", lapack::do_qr_coef_real, 300, 11, 2, FUNCALL, Pure),
    row("qr_qy_real", lapack::do_qr_qy_real, 301, 11, 3, FUNCALL, Pure),
    row("det_ge_real", lapack::do_det_ge_real, 302, 11, 2, FUNCALL, Pure),
    row("qr_coef_cmplx", lapack::do_qr_coef_cmplx, 303, 11, 2, FUNCALL, Pure),
    row("qr_qy_cmplx", lapack::do_qr_qy_cmplx, 304, 11, 3, FUNCALL, Env),
    row("La_svd", lapack::do_la_svd, 400, 11, 5, FUNCALL, Env),
    row("La_svd_cmplx", lapack::do_la_svd_cmplx, 401, 11, 5, FUNCALL, Env),
    row("La_version", lapack::do_la_version, 1000, 11, 0, FUNCALL, Pure),
    row("La_library", lapack::do_la_library, 1001, 11, 0, FUNCALL, Pure),
    // raw.c / relop.c (bitwise and bit-packing)
    row("bitwiseAnd", raw::do_bitwise::<1>, 1, 11, 2, FUNCALL, Pure),
    row("bitwiseNot", raw::do_bitwise::<2>, 2, 11, 1, FUNCALL, Pure),
    row("bitwiseOr", raw::do_bitwise::<3>, 3, 11, 2, FUNCALL, Pure),
    row("bitwiseXor", raw::do_bitwise::<4>, 4, 11, 2, FUNCALL, Pure),
    row("bitwiseShiftL", raw::do_bitwise::<5>, 5, 11, 2, FUNCALL, Pure),
    row("bitwiseShiftR", raw::do_bitwise::<6>, 6, 11, 2, FUNCALL, Pure),
    row("intToBits", raw::do_int_to_bits, 1, 11, 1, FUNCALL, Pure),
    row("numToBits", raw::do_num_to_bits, 1, 11, 1, FUNCALL, Pure),
    row("numToInts", raw::do_num_to_ints, 1, 11, 1, FUNCALL, Pure),
    row("packBits", raw::do_pack_bits, 1, 11, 2, FUNCALL, Pure),
    row("rawShift", raw::do_raw_shift, 1, 11, 2, FUNCALL, Pure),
    row("rawToBits", raw::do_raw_to_bits, 1, 11, 1, FUNCALL, Pure),
    // complex.c / platform.c
    row("Re", complex::do_cmathfuns::<1>, 1, 1, 1, FUNCALL, Pure),
    row("Im", complex::do_cmathfuns::<2>, 2, 1, 1, FUNCALL, Pure),
    row("Mod", complex::do_cmathfuns::<3>, 3, 1, 1, FUNCALL, Pure),
    row("Arg", complex::do_cmathfuns::<4>, 4, 1, 1, FUNCALL, Pure),
    row("Conj", complex::do_cmathfuns::<5>, 5, 1, 1, FUNCALL, Pure),
    row("polyroot", complex::do_polyroot, 0, 11, 1, FUNCALL, Pure),
    row("Cstack_info", sysinfo::do_cstack_info, 0, 11, 0, FUNCALL, External),
    // character.c
    row("abbreviate", character::do_abbrev, 1, 11, 3, FUNCALL, Pure),
    row("strtrim", character::do_strtrim, 0, 11, 2, FUNCALL, Pure),
    row("substr<-", character::do_substrgets, 1, 11, 4, FUNCALL, Pure),
    // unique.c / util.c
    row("bincode", unique::do_bincode, 0, 11, 4, FUNCALL, Pure),
    row("charmatch", unique::do_charmatch, 0, 11, 3, FUNCALL, Pure),
    row("findInterval", unique::do_findinterval, 0, 11, 6, FUNCALL, Pure),
    row("merge", unique::do_merge, 0, 11, 4, FUNCALL, Pure),
    row("rowsum_matrix", unique::do_rowsum::<false>, 0, 11, 5, FUNCALL, Pure),
    row("rowsum_df", unique::do_rowsum::<true>, 1, 11, 5, FUNCALL, Pure),
    // agrep.c / grep.c
    row("adist", grep::do_adist, 1, 11, 8, FUNCALL, Pure),
    row("agrep", grep::do_agrep::<false>, 0, 11, 8, FUNCALL, Pure),
    row("agrepl", grep::do_agrep::<true>, 1, 11, 8, FUNCALL, Pure),
    row("aregexec", grep::do_aregexec, 1, 11, 7, FUNCALL, Pure),
    row("grepRaw", grep::do_grepraw, 0, 11, 8, FUNCALL, Pure),
    row("pcre_config", grep::do_pcre_config, 1, 11, 0, FUNCALL, Pure),
    // util.c / apply.c / seq.c
    row("crc64", util::do_crc64, 0, 11, 1, FUNCALL, Pure),
    row("icuGetCollate", util::do_icuget, 0, 11, 1, FUNCALL, Env),
    row("icuSetCollate", util::do_icuset, 0, 111, -1, FUNCALL, Env),
    row("pretty", util::do_pretty, 0, 11, 8, FUNCALL, Pure),
    row("rapply", apply::do_rapply, 0, 11, 5, FUNCALL, Calls),
    row("sequence", seq::do_sequence, 0, 11, 4, FUNCALL, Pure),
    // debug.c & context.c (do_sysbrowser)
    op!("debug", 0, debug::do_debug, 111, 3, FUNCALL, External),
    op!("undebug", 1, debug::do_debug, 111, 1, FUNCALL, External),
    op!("isdebugged", 2, debug::do_debug, 11, 1, FUNCALL, External),
    op!("debugonce", 3, debug::do_debug, 111, 3, FUNCALL, External),
    op!(".primTrace", 0, debug::do_trace, 101, 1, FUNCALL, External),
    op!(".primUntrace", 1, debug::do_trace, 101, 1, FUNCALL, External),
    op!("traceOnOff", 0, debug::do_trace_on_off, 11, 1, FUNCALL, External),
    op!("debugOnOff", 1, debug::do_trace_on_off, 11, 1, FUNCALL, External),
    row("tracemem", debug::do_tracemem, 0, 1, 1, FUNCALL, External),
    row("untracemem", debug::do_untracemem, 0, 101, 1, FUNCALL, External),
    row("retracemem", debug::do_retracemem, 0, 201, -1, FUNCALL, External),
    op!("browserText", 1, context::do_sysbrowser, 11, 1, FUNCALL, External),
    op!("browserCondition", 2, context::do_sysbrowser, 11, 1, FUNCALL, External),
    op!("browserSetDebug", 3, context::do_sysbrowser, 111, 1, FUNCALL, External),
];

/// The row named `name`: among the `.Internal`s (`internal` `Some(true)`)
/// or the primitives (`Some(false)`), or either (None: the registry has no
/// name twice). A `const fn`, for [`row!`], which runs it when the
/// program is compiled; panics (a compile error there) if there is none.
pub const fn find(name: &str, internal: Option<bool>) -> &'static Builtin {
    let mut i = 0;
    while i < BUILTINS.len() {
        let b = &BUILTINS[i];
        let kind = match internal {
            Some(x) => b.is_internal() == x,
            None => true,
        };
        if kind && const_str_eq(b.name, name) {
            return b;
        }
        i += 1;
    }
    panic!("robigo: no registry row of that name")
}

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A builtin's own registry row, found when the program is compiled:
/// `row!("lapply", true)` (an `.Internal`), `row!("+", false)` (a
/// primitive), `row!("names")` (either). A name with no row does not
/// compile, and the call costs nothing at run time.
#[macro_export]
macro_rules! row {
    ($name:literal, $internal:literal) => {{
        const ROW: &'static $crate::registry::Builtin = $crate::registry::find($name, Some($internal));
        ROW
    }};
    ($name:literal) => {{
        const ROW: &'static $crate::registry::Builtin = $crate::registry::find($name, None);
        ROW
    }};
}

/// The row named `name` among the `.Internal`s (`internal`) or the
/// primitives.
pub fn lookup(name: &str, internal: bool) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name == name && b.is_internal() == internal)
}

/// The row of a builtin function by name, primitive or internal (the
/// registry has no name twice).
pub fn by_name(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name == name)
}

/// The `PPINFO` of names.c's primitive `name`, for deparse
/// (`PPINFO(SYMVALUE(op))`): the rows whose kind is not `PP_FUNCALL`, every
/// primitive of R 4.6.2's table; any other name is `PP_FUNCALL`, `PREC_FN`.
/// (Some `PP_FUNCALL` rows carry `PREC_LEFT`, the replacement functions;
/// deparse never reads a `PP_FUNCALL` row's precedence.) The `.Internal`
/// rows of other kinds (`as.function.default`, `is.loaded`,
/// `recordGraphics`) are not here: deparse reads the PPINFO of a symbol's
/// base binding, which for an `.Internal` is its closure.
// R: names.c:R_FunTab (the PPinfo column)
pub fn pp_info(name: &str) -> PpInfo {
    use PpKind::*;
    match name {
        "if" => pp(If, Prec::Fn, true),
        "while" => pp(While, Prec::Fn, false),
        "for" => pp(For, Prec::Fn, false),
        "repeat" => pp(Repeat, Prec::Fn, false),
        "break" => pp(Break, Prec::Fn, false),
        "next" => pp(Next, Prec::Fn, false),
        "return" => pp(Return, Prec::Fn, false),
        "function" => pp(Function, Prec::Fn, false),
        "<-" => pp(Assign, Prec::Left, true),
        "=" => pp(Assign, Prec::Eq, true),
        "<<-" => pp(Assign2, Prec::Left, true),
        "{" => pp(Curly, Prec::Fn, false),
        "(" => pp(Paren, Prec::Fn, false),
        "[" | "[[" => pp(Subset, Prec::Subset, false),
        "$" | "@" => pp(Dollar, Prec::Dollar, false),
        "[<-" | "[[<-" | "$<-" | "@<-" => pp(Subass, Prec::Left, true),
        // names.c's replacement functions printed as calls with PREC_LEFT
        "length<-" | "oldClass<-" | "names<-" | "dimnames<-" | "dim<-" | "attributes<-" | "attr<-" | "levels<-"
        | "comment<-" | "environment<-" | "parent.env<-" => pp(Funcall, Prec::Left, true),
        "+" | "-" => pp(Binary, Prec::Sum, false),
        "*" => pp(Binary, Prec::Prod, false),
        "/" => pp(Binary2, Prec::Prod, false),
        "^" => pp(Binary2, Prec::Power, true),
        "%%" | "%/%" => pp(Binary2, Prec::Percent, false),
        "%*%" => pp(Binary, Prec::Percent, false),
        "==" | "!=" | "<" | "<=" | ">=" | ">" => pp(Binary, Prec::Compare, false),
        "&" | "&&" => pp(Binary, Prec::And, false),
        "|" | "||" => pp(Binary, Prec::Or, false),
        "!" => pp(Unary, Prec::Not, false),
        ":" => pp(Binary2, Prec::Colon, false),
        "~" => pp(Binary, Prec::Tilde, false),
        "::" | ":::" => pp(Binary2, Prec::Ns, false),
        ".C" | ".Fortran" | ".External" | ".External2" | ".Call" | ".External.graphics" | ".Call.graphics" => {
            pp(Foreign, Prec::Fn, false)
        }
        _ => FUNCALL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{OwnedIsolate, Scope};

    fn writes_nil(cx: &mut Cx, _: Root<'_>, _: Args<'_>, _: Root<'_>, out: Out<'_>) -> RResult<()> {
        out.set(cx, cx.nil());
        Ok(())
    }

    fn writes_nothing(_: &mut Cx, _: Root<'_>, _: Args<'_>, _: Root<'_>, out: Out<'_>) -> RResult<()> {
        let _ = out;
        Ok(())
    }

    /// Writes `R_Visible` as it found it on entry, as a logical.
    fn reports_entry_visibility(cx: &mut Cx, _: Root<'_>, _: Args<'_>, _: Root<'_>, out: Out<'_>) -> RResult<()> {
        let v = cx.visible();
        cx.build_scalar(out, robigo_rtcore::Lgl(v as i32))
    }

    fn turns_visibility_off(cx: &mut Cx, _: Root<'_>, _: Args<'_>, _: Root<'_>, out: Out<'_>) -> RResult<()> {
        cx.set_visible(false);
        out.set(cx, cx.nil());
        Ok(())
    }

    /// Call `b` with no arguments in a fresh scope.
    fn call(cx: &mut Cx, s: Scope<'_>, b: &Builtin) {
        let nil = s.root(cx, cx.nil());
        let args = s.args(cx, &[], None);
        let out = s.out(cx);
        b.invoke(cx, nil, args, nil, out).unwrap();
    }

    #[test]
    fn invoke_sets_r_visible_from_the_eval_column() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            // X = 1: off after the call
            cx.set_visible(true);
            call(cx, s, &row("off", writes_nil, 0, 111, 0, FUNCALL, Pure));
            assert!(!cx.visible());
            // X = 0: on
            call(cx, s, &row("on", writes_nil, 0, 11, 0, FUNCALL, Pure));
            assert!(cx.visible());
            // X = 2: what the builtin set
            call(cx, s, &row("custom", turns_visibility_off, 0, 211, 0, FUNCALL, Pure));
            assert!(!cx.visible());
        });
    }

    /// On entry to an X = 2 `.Internal`, `R_Visible` is on (names.c's
    /// `do_internal` sets it before every internal); an X = 2 primitive
    /// builtin finds what came before (here off).
    #[test]
    fn invoke_sets_r_visible_on_entry_as_gnu_r_does() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            for (eval, on_entry) in [(211, true), (201, false)] {
                cx.set_visible(false);
                let b = row("entry", reports_entry_visibility, 0, eval, 0, FUNCALL, Pure);
                let nil = s.root(cx, cx.nil());
                let args = s.args(cx, &[], None);
                let r = s.capture(cx, |cx, out| b.invoke(cx, nil, args, nil, out)).unwrap();
                let seen = r.bind(cx).as_vector::<robigo_rtcore::Lgl>().unwrap().get(0).0 != 0;
                assert_eq!(seen, on_entry, "eval {eval}");
            }
        });
    }

    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[should_panic(expected = "returned Ok without writing its result")]
    fn invoke_refuses_an_unwritten_result() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| call(cx, s, &row("silent", writes_nothing, 0, 11, 0, FUNCALL, Pure)));
    }

    #[test]
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
    #[should_panic(expected = "names.c's eval column")]
    fn an_eval_column_out_of_range_is_refused() {
        // at compile time in `BUILTINS`; here at run time
        let _ = std::hint::black_box(row)("bad", writes_nil, 0, 311, 0, FUNCALL, Pure);
    }

    #[test]
    fn every_row_of_a_shared_function_has_its_own_code() {
        // the `op!` rows: the code each function is specialized to is the
        // row's code (`do_arith::<PLUSOP>` serves "+" only)
        for b in BUILTINS {
            assert!(by_name(b.name).is_some_and(|r| std::ptr::eq(r, b)), "{} is in the registry once", b.name);
        }
        assert_eq!(by_name("+").map(|b| b.code), Some(PLUSOP as i32));
        assert_eq!(by_name("exists").map(|b| b.code), Some(0));
    }

    #[test]
    fn the_rows_ppinfo_is_names_cs() {
        for b in BUILTINS.iter().filter(|b| !b.is_internal()) {
            assert_eq!(b.pp, pp_info(b.name), "{}", b.name);
        }
    }
}
