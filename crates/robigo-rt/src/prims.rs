//! The primitives the VM knows (`names.c`'s table for them), and the
//! per-isolate state of `robigo-rt` that holds their objects.
//!
//! # The table
//!
//! `PRIMOFFSET` (a primitive object's car) indexes one table per isolate:
//! B1's registry first (`robigo_rtbuiltins::BUILTINS`, whose row index is
//! its `PRIMOFFSET`), then the primitives the evaluator owns: the language
//! specials, which are VM operations (docs/g3.md §10 "Designed away"),
//! their objects carrying a [`Special`] and compiled, never called; and
//! builtins defined here (`(`, an embedder's). A builtin whose kernel the
//! VM runs inline (`+`, `<`, `!`, ...) also carries the [`Inline`] form
//! the compiler emits; every other caller (`do.call`, `sapply(x, "+", 1)`,
//! an operand the kernel does not take) runs B1's builtin.

#![allow(unsafe_code)]

use crate::ir::Profile;
use robigo_heap::types::*;
use robigo_rtbuiltins::kernel::arith::{DIVOP, IDIVOP, MINUSOP, MODOP, PLUSOP, POWOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NEOP};
use robigo_rtcore::{Args, Cx, Global, Out, RResult, Ref, Root, Sexp};

/// A builtin's function: GNU R's `PRIMFUN(op)(call, op, args, rho)` with
/// the arguments evaluated into a window (docs/g3.md §2.4), B1's type.
pub use robigo_rtbuiltins::BuiltinFn;

/// The language specials: VM operations (docs/g3.md §10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    If,
    For,
    While,
    Repeat,
    Break,
    Next,
    Return,
    Function,
    /// `<-`
    Assign,
    /// `=`
    AssignEq,
    /// `<<-`
    Assign2,
    Brace,
    Quote,
    AndAnd,
    OrOr,
    Missing,
    Internal,
}

/// How the compiler runs a builtin inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inline {
    None,
    /// arith.c's operation code (PLUSOP, ...).
    Arith(u8),
    /// relop.c's operation code (EQOP, ...).
    Relop(u8),
    /// `!`
    Not,
    /// `&` (1), `|` (2).
    Logic(u8),
    /// `(`
    Paren,
    /// bcEval's scalar math under `Bc` ([`crate::ir::Op::Math1`]'s kind):
    /// cmp.R's `cmpMath1` (a `math1funs` index) and `sqrt`'s and `exp`'s
    /// `cmpPrim1`.
    Math1(u16),
}

/// A special that is a function over its call: GNU R's `do_*` of a
/// SPECIALSXP, `PRIMFUN(op)(call, op, CDR(call), rho)`; the arguments are
/// the call's, unevaluated. `op` is the primitive object.
/// A special that is a function over its call: GNU R's `PRIMFUN(op)(call,
/// op, args, rho)`, `args` None for `CDR(call)` (every call but one) or
/// `applyMethod`'s promise list, `call` then the method's `newcall`.
pub type SpecialFn =
    for<'a, 'b, 'c, 'd, 'e> fn(&mut Cx, Root<'a>, Root<'b>, Option<Root<'e>>, Root<'c>, Out<'d>) -> RResult<()>;

#[derive(Clone, Copy)]
pub enum Kind {
    /// A language special, compiled into VM code.
    Special(Special),
    Builtin(BuiltinFn, Inline),
    /// A special that is a function over its call (`[`, `$<-`, `switch`):
    /// the compiled call runs it directly behind a guard.
    Fn(SpecialFn),
}

/// One primitive: names.c's row.
#[derive(Clone, Copy)]
pub struct PrimDef {
    pub name: &'static str,
    pub kind: Kind,
    /// names.c's `eval` column, `XYZ`.
    pub eval: i32,
    /// names.c's `arity` (-1: any).
    pub arity: i32,
}

impl PrimDef {
    /// `PRIMPRINT`: 0 visible, 1 invisible, 2 the function decides.
    pub fn print(&self) -> i32 {
        (self.eval / 100) % 10
    }
    /// `PRIMINTERNAL`: an `.Internal`, not bound in base.
    pub fn internal(&self) -> bool {
        (self.eval / 10) % 10 == 1
    }
}

const fn special(name: &'static str, s: Special, eval: i32, arity: i32) -> PrimDef {
    PrimDef { name, kind: Kind::Special(s), eval, arity }
}

const fn builtin(name: &'static str, f: BuiltinFn, inline: Inline, eval: i32, arity: i32) -> PrimDef {
    PrimDef { name, kind: Kind::Builtin(f, inline), eval, arity }
}

const fn special_fn(name: &'static str, f: SpecialFn, eval: i32, arity: i32) -> PrimDef {
    PrimDef { name, kind: Kind::Fn(f), eval, arity }
}

// R: names.c (R 4.6.2), the rows of these primitives.
static RT_PRIMS: &[PrimDef] = &[
    special("if", Special::If, 200, -1),
    special("while", Special::While, 100, 2),
    special("for", Special::For, 100, 3),
    special("repeat", Special::Repeat, 100, 1),
    special("break", Special::Break, 0, 0),
    special("next", Special::Next, 0, 0),
    special("return", Special::Return, 0, -1),
    special("function", Special::Function, 0, -1),
    special("<-", Special::Assign, 100, -1),
    special("=", Special::AssignEq, 100, -1),
    special("<<-", Special::Assign2, 100, -1),
    special("{", Special::Brace, 200, -1),
    builtin("(", do_paren, Inline::Paren, 1, 1),
    special(".Internal", Special::Internal, 200, 1),
    special("quote", Special::Quote, 0, 1),
    special("missing", Special::Missing, 0, 1),
    special("&&", Special::AndAnd, 0, 2),
    special("||", Special::OrOr, 0, 2),
    // subset.c, subassign.c: dispatch, then the default method
    special_fn("[", crate::specials::do_subset, 0, -1),
    special_fn("[[", crate::specials::do_subset2, 0, -1),
    special_fn("$", crate::specials::do_subset3, 0, 2),
    special_fn("[<-", crate::specials::do_subassign, 0, 3),
    special_fn("[[<-", crate::specials::do_subassign2, 0, 3),
    special_fn("$<-", crate::specials::do_subassign3, 0, 3),
    // builtin.c, coerce.c, objects.c
    special_fn("switch", crate::specials::do_switch, 200, -1),
    special_fn("on.exit", crate::specials::do_onexit, 100, -1),
    special_fn("substitute", crate::specials::do_substitute, 0, -1),
    // names.c, attrib.c
    special_fn("~", crate::specials::do_tilde, 0, -1),
    special_fn("@", crate::specials::do_at, 0, 2),
    special_fn("@<-", crate::specials::do_slot_gets, 0, 3),
    // eval.c
    special_fn("Recall", crate::eval::do_recall, 210, -1),
    special_fn("withVisible", crate::eval::do_with_visible, 10, 1),
    special_fn("forceAndCall", crate::apply::do_force_and_call, 0, -1),
    special_fn("declare", crate::declare::do_declare, 100, -1),
    special_fn("Exec", crate::tailcall::do_tailcall::<false>, 200, -1),
    special_fn("Tailcall", crate::tailcall::do_tailcall::<true>, 200, -1),
    // coerce.c
    special_fn("call", crate::call_fn::do_call, 0, -1),
    // bind.c: special .Internals (names.c eval 10)
    special_fn("cbind", crate::bind::do_bind::<true>, 10, -1),
    special_fn("rbind", crate::bind::do_bind::<false>, 10, -1),
    // arithmetic.c
    special_fn("log", crate::specials::do_log, 0, -1),
    special_fn("round", crate::specials::do_math2::<false>, 0, -1),
    special_fn("signif", crate::specials::do_math2::<true>, 0, -1),
    // objects.c (S1)
    special_fn("UseMethod", crate::dispatch::do_usemethod, 200, -1),
    special_fn("NextMethod", crate::dispatch::do_nextmethod, 210, -1),
    // envir.c (S1: `.handleSimpleError(h, msg, base::quote(call))`)
    special_fn("::", crate::ns::do_colon2, 200, 2),
    special_fn(":::", crate::ns::do_colon3, 200, 2),
    // errors.c (S1)
    builtin("stop", crate::conditions::do_stop, Inline::None, 11, 2),
    builtin("warning", crate::conditions::do_warning, Inline::None, 111, 4),
    builtin(".addCondHands", crate::conditions::do_add_cond_hands, Inline::None, 111, 5),
    // names.c: {".addGlobHands", do_addGlobHands, 0, 111, 5, ...}
    builtin(".addGlobHands", crate::conditions::do_add_glob_hands, Inline::None, 111, 5),
    builtin(".resetCondHands", crate::conditions::do_reset_cond_hands, Inline::None, 111, 1),
    builtin(".signalCondition", crate::conditions::do_signal_condition, Inline::None, 11, 3),
    builtin(".dfltStop", crate::conditions::do_dflt_stop, Inline::None, 11, 2),
    builtin(".dfltWarn", crate::conditions::do_dflt_warn, Inline::None, 11, 2),
    builtin(".addRestart", crate::conditions::do_add_restart, Inline::None, 11, 1),
    // names.c: {"traceback", do_traceback, 0, 11, 1, ...}
    builtin("traceback", crate::conditions::do_traceback, Inline::None, 11, 1),
    // names.c: {".addTryHandlers", do_addTryHandlers, 0, 111, 0, ...}
    builtin(".addTryHandlers", crate::conditions::do_add_try_handlers, Inline::None, 111, 0),
    builtin(".getRestart", crate::conditions::do_get_restart, Inline::None, 11, 1),
    builtin(".invokeRestart", crate::conditions::do_invoke_restart, Inline::None, 11, 2),
    builtin("geterrmessage", crate::conditions::do_geterrmessage, Inline::None, 11, 0),
    builtin("seterrmessage", crate::conditions::do_seterrmessage, Inline::None, 111, 1),
    builtin("printDeferredWarnings", crate::conditions::do_print_deferred_warnings, Inline::None, 111, 0),
    builtin("interruptsSuspended", crate::conditions::do_interrupts_suspended, Inline::None, 11, -1),
    // print.c, deparse.c, builtin.c, connections.c (B3)
    builtin("invisible", crate::builtin::do_invisible, Inline::None, 101, 1),
    builtin("print.default", crate::print::do_printdefault, Inline::None, 111, 3),
    builtin("prmatrix", crate::print::do_prmatrix, Inline::None, 111, 6),
    builtin("deparse", crate::builtin::do_deparse, Inline::None, 11, 5),
    builtin("dput", crate::builtin::do_dput, Inline::None, 111, 3),
    builtin("dump", crate::builtin::do_dump, Inline::None, 111, 5),
    builtin("inspect", crate::inspect::do_inspect, Inline::None, 111, -1),
    builtin("address", crate::inspect::do_address, Inline::None, 11, 1),
    builtin("named", crate::inspect::do_named, Inline::None, 11, 1),
    builtin("refcnt", crate::inspect::do_refcnt, Inline::None, 11, 1),
    // main.c: {"quit", do_quit, 0, 111, 3, ...}, {"browser", do_browser, 0, 101, -1, ...}
    builtin("quit", crate::repl::do_quit, Inline::None, 111, 3),
    builtin("browser", crate::debug::do_browser, Inline::None, 101, -1),
    builtin("enableJIT", crate::jit::do_enablejit, Inline::None, 11, 1),
    builtin("compilePKGS", crate::jit::do_compilepkgs, Inline::None, 11, 1),
    builtin("args", crate::builtin::do_args, Inline::None, 11, 1),
    builtin("cat", crate::builtin::do_cat, Inline::None, 111, 6),
    builtin("list", crate::builtin::do_makelist, Inline::None, 1, -1),
    builtin("stdout", crate::builtin::do_stdout, Inline::None, 11, 0),
    // builtin.c (V2: a compiled closure's body returns to its source)
    builtin("environment<-", crate::jit::do_envirgets, Inline::None, 1, 2),
    builtin("stderr", crate::builtin::do_stderr, Inline::None, 11, 0),
    // names.c, memory.c (B2b)
    builtin(".Primitive", do_primitive, Inline::None, 1, 1),
    builtin("gc", crate::memory::do_gc, Inline::None, 11, 3),
    // names.c: {"gctorture", do_gctorture, 0, 111, 1, ...}
    builtin("gctorture", crate::memory::do_gctorture, Inline::None, 111, 1),
    // names.c: {"mem.maxVSize", do_maxVSize, 0, 11, 1, ...}
    builtin("mem.maxVSize", crate::memory::do_max_vsize, Inline::None, 11, 1),
    // names.c: gc.time (a primitive), gcinfo, gctorture2, memory.profile,
    // mem.maxNSize
    builtin("gc.time", crate::memory::do_gctime, Inline::None, 1, -1),
    builtin("gcinfo", crate::memory::do_gcinfo, Inline::None, 11, 1),
    builtin("gctorture2", crate::memory::do_gctorture2, Inline::None, 11, 3),
    builtin("memory.profile", crate::memory::do_memoryprofile, Inline::None, 11, 0),
    builtin("mem.maxNSize", crate::memory::do_max_nsize, Inline::None, 11, 1),
    builtin("eval", crate::eval::do_eval, Inline::None, 211, 3),
    // names.c: {"returnValue", do_returnValue, 0, 11, 1, ...}
    builtin("returnValue", crate::eval::do_return_value, Inline::None, 11, 1),
    builtin("reg.finalizer", crate::memory::do_reg_finalizer, Inline::None, 11, 3),
    // serialize.c (L1)
    builtin("serialize", crate::serialize::do_serialize::<0>, Inline::None, 11, 5),
    builtin("serializeb", crate::serialize::do_serialize::<1>, Inline::None, 11, 5),
    builtin("unserialize", crate::serialize::do_serialize::<2>, Inline::None, 11, 2),
    builtin("serializeToConn", crate::serialize::do_serialize_to_conn, Inline::None, 111, 5),
    builtin("unserializeFromConn", crate::serialize::do_unserialize_from_conn::<0>, Inline::None, 11, 2),
    builtin("serializeInfoFromConn", crate::serialize::do_unserialize_from_conn::<1>, Inline::None, 11, 1),
    builtin("lazyLoadDBfetch", crate::serialize::do_lazyload_dbfetch, Inline::None, 1, 4),
    builtin("lazyLoadDBflush", crate::serialize::do_lazyload_dbflush, Inline::None, 11, 1),
    builtin("lazyLoadDBinsertValue", crate::serialize::do_lazyload_dbinsert_value, Inline::None, 11, 5),
    builtin("getVarsFromFrame", crate::serialize::do_get_vars_from_frame, Inline::None, 11, 3),
    builtin("makeLazy", crate::serialize::saveload::do_makelazy, Inline::None, 111, 5),
    builtin("loadFromConn2", crate::serialize::saveload::do_load_from_conn2, Inline::None, 111, 3),
    builtin("saveToConn", crate::serialize::saveload::do_save_to_conn, Inline::None, 111, 6),
    builtin("loadInfoFromConn2", crate::serialize::saveload::do_load_info_from_conn2, Inline::None, 11, 1),
    builtin("save.to.file", crate::serialize::saveload::do_savefile, Inline::None, 11, 4),
    builtin("load.from.file", crate::serialize::saveload::do_loadfile, Inline::None, 11, 1),
    // connections.c (L1)
    builtin("close", crate::connections::do_close, Inline::None, 111, 2),
    builtin("open", crate::connections::do_open, Inline::None, 111, 3),
    builtin("isSeekable", crate::connections::do_isseekable, Inline::None, 11, 1),
    builtin("seek", crate::connections::do_seek, Inline::None, 11, 4),
    builtin("truncate", crate::connections::do_truncate, Inline::None, 11, 1),
    builtin("isatty", crate::connections::do_isatty, Inline::None, 11, 1),
    builtin("flush", crate::connections::do_flush, Inline::None, 111, 1),
    builtin("getAllConnections", crate::connections::do_getallconnections, Inline::None, 11, 0),
    builtin("getConnection", crate::connections::do_getconnection, Inline::None, 11, 1),
    builtin("sink", crate::connections::do_sink, Inline::None, 111, 4),
    builtin("sink.number", crate::connections::do_sinknumber, Inline::None, 11, 1),
    builtin("file", crate::connections::do_file, Inline::None, 11, 6),
    builtin("url", crate::connections::internet::do_url, Inline::None, 11, 6),
    builtin("fifo", crate::connections::do_fifo, Inline::None, 11, 4),
    builtin("pipe", crate::connections::do_pipe, Inline::None, 11, 3),
    builtin("gzfile", crate::connections::do_gzfile::<0>, Inline::None, 11, 4),
    builtin("bzfile", crate::connections::do_gzfile::<1>, Inline::None, 11, 4),
    builtin("xzfile", crate::connections::do_gzfile::<2>, Inline::None, 11, 4),
    builtin("zstdfile", crate::connections::do_gzfile::<3>, Inline::None, 11, 4),
    builtin("gzcon", crate::connections::do_gzcon, Inline::None, 11, 4),
    builtin("summary.connection", crate::connections::do_sumconnection, Inline::None, 11, 1),
    // platform.c, sysutils.c (L1's tests' files)
    builtin("file.remove", crate::platform::do_fileremove, Inline::None, 11, 1),
    builtin("file.rename", crate::platform::do_filerename, Inline::None, 11, 2),
    builtin("Sys.getpid", crate::platform::do_sysgetpid, Inline::None, 11, 0),
    builtin("capabilities", crate::platform::do_capabilities, Inline::None, 11, 0),
    builtin("capabilitiesX11", crate::platform::do_capabilities_x11, Inline::None, 11, 0),
    // envir.c's namespaces, version.c (L2)
    builtin("getNamespaceValue", crate::ns::do_get_ns_value, Inline::None, 211, 3),
    builtin("isNamespaceEnv", crate::ns::do_is_ns_env, Inline::None, 11, 1),
    builtin("registerNamespace", crate::ns::do_reg_ns, Inline::None, 11, 2),
    builtin("unregisterNamespace", crate::ns::do_unreg_ns, Inline::None, 11, 1),
    builtin("getRegisteredNamespace", crate::ns::do_get_reg_ns::<0>, Inline::None, 11, 1),
    builtin("isRegisteredNamespace", crate::ns::do_get_reg_ns::<1>, Inline::None, 11, 1),
    builtin("getNamespaceRegistry", crate::ns::do_get_ns_registry, Inline::None, 11, 0),
    builtin("importIntoEnv", crate::ns::do_import_into_env, Inline::None, 11, 4),
    builtin("topenv", crate::ns::do_topenv, Inline::None, 11, 2),
    builtin("internalsID", crate::ns::do_internals_id, Inline::None, 11, 0),
    builtin("environmentName", crate::ns::do_envir_name, Inline::None, 11, 1),
    // source.c, connections.c (L2)
    builtin("parse", crate::source::do_parse, Inline::None, 11, 6),
    builtin("str2lang", crate::source::do_str2lang, Inline::None, 11, 1),
    builtin("str2expression", crate::source::do_str2expression, Inline::None, 11, 1),
    builtin("stdin", crate::builtin::do_stdin, Inline::None, 11, 0),
    builtin("writeLines", crate::connections::do_writelines, Inline::None, 111, 4),
    builtin("readLines", crate::connections::readers::do_readlines, Inline::None, 11, 6),
    builtin("readChar", crate::connections::readers::do_readchar, Inline::None, 11, 3),
    builtin("writeChar", crate::connections::binary::do_writechar, Inline::None, 211, 5),
    builtin("readline", crate::connections::readers::do_readln, Inline::None, 11, 1),
    builtin("memCompress", crate::connections::compress::do_memcompress, Inline::None, 11, 2),
    builtin("memDecompress", crate::connections::compress::do_memdecompress, Inline::None, 11, 2),
    builtin("socketConnection", crate::connections::sock::do_sockconn, Inline::None, 11, 8),
    builtin("socketAccept", crate::connections::sock::do_sockaccept, Inline::None, 11, 6),
    builtin("sockSelect", crate::connections::sock::do_sockselect, Inline::None, 11, 3),
    builtin("serverSocket", crate::connections::sock::do_serversocket, Inline::None, 11, 1),
    builtin("socketTimeout", crate::connections::sock::do_socktimeout, Inline::None, 11, 2),
    builtin("curlVersion", crate::connections::internet::do_curl_version, Inline::None, 11, 0),
    builtin("curlDownload", crate::connections::internet::do_curldownload, Inline::None, 11, 6),
    builtin("readBin", crate::connections::binary::do_readbin, Inline::None, 11, 6),
    builtin("writeBin", crate::connections::binary::do_writebin, Inline::None, 211, 5),
    builtin("readDCF", crate::connections::readers::do_readdcf, Inline::None, 11, 3),
    builtin("scan", crate::connections::scan::do_scan, Inline::None, 11, 19),
    builtin("textConnection", crate::connections::readers::do_textconnection, Inline::None, 11, 5),
    builtin("textConnectionValue", crate::connections::do_textconvalue, Inline::None, 11, 1),
    builtin("rawConnection", crate::connections::do_rawconnection, Inline::None, 11, 3),
    builtin("rawConnectionValue", crate::connections::do_rawconvalue, Inline::None, 11, 1),
    builtin("isOpen", crate::connections::readers::do_isopen, Inline::None, 11, 2),
    builtin("isIncomplete", crate::connections::readers::do_isincomplete, Inline::None, 11, 1),
    builtin("pushBack", crate::connections::readers::do_pushback, Inline::None, 111, 4),
    builtin("pushBackLength", crate::connections::readers::do_pushbacklength, Inline::None, 11, 1),
    builtin("clearPushBack", crate::connections::readers::do_clearpushback, Inline::None, 111, 1),
    // envir.c's search path (L2)
    builtin("attach", crate::search::do_attach, Inline::None, 111, 3),
    builtin("detach", crate::search::do_detach, Inline::None, 111, 1),
    builtin("search", crate::search::do_search, Inline::None, 11, 0),
    builtin("mkUnbound", crate::search::do_mkunbound, Inline::None, 111, 1),
    // builtin.c, objects.c (L2: parse()'s and attach()'s; M4: S4 runtime)
    special_fn("expression", crate::specials::do_expression, 0, -1),
    builtin(".isMethodsDispatchOn", crate::s4::do_s4on, Inline::None, 1, -1),
    builtin(".cache_class", crate::s4::do_cache_class, Inline::None, 1, 2),
    builtin(".class2", crate::s4::do_class2, Inline::None, 1, 1),
    builtin("setS4Object", crate::s4::do_set_s4_object, Inline::None, 11, 3),
    builtin("inherits", crate::s4::do_inherits, Inline::None, 11, 3),
    builtin("standardGeneric", crate::s4::do_standard_generic, Inline::None, 201, -1),
    builtin("R.home", crate::platform::do_rhome, Inline::None, 11, 0),
    builtin("dir.exists", crate::platform::do_direxists, Inline::None, 11, 1),
    builtin("dir.create", crate::platform::do_dircreate, Inline::None, 111, 4),
    builtin("getwd", crate::util::do_getwd, Inline::None, 11, 0),
    builtin("setwd", crate::util::do_setwd, Inline::None, 111, 1),
    builtin("basename", crate::util::do_basename, Inline::None, 11, 1),
    builtin("dirname", crate::util::do_dirname, Inline::None, 11, 1),
    builtin("normalizePath", crate::util::do_normalizepath, Inline::None, 11, 3),
    builtin("file.exists", crate::platform::do_fileexists, Inline::None, 11, 1),
    builtin("list.files", crate::platform::do_listfiles, Inline::None, 11, 9),
    builtin("file.create", crate::platform::do_filecreate, Inline::None, 11, 2),
    builtin("file.append", crate::platform::do_fileappend, Inline::None, 11, 2),
    builtin("file.info", crate::platform::do_fileinfo, Inline::None, 11, 2),
    builtin("Sys.chmod", crate::platform::do_syschmod, Inline::None, 111, 3),
    builtin("path.expand", crate::platform::do_pathexpand, Inline::None, 11, 1),
    builtin("parent.env<-", crate::builtin::do_parentenvgets, Inline::None, 11, 2),
    builtin("pos.to.env", crate::builtin::do_pos2env, Inline::None, 1, 1),
    // paste.c, util.c: format, format.info, formatC
    builtin("format", crate::format::do_format, Inline::None, 11, 9),
    builtin("format.info", crate::format::do_formatinfo, Inline::None, 11, 3),
    builtin("formatC", crate::format::do_formatc, Inline::None, 11, 7),
];

/// How the VM runs B1's builtin `name` inline, if it does.
fn inline_of(name: &str) -> Inline {
    if let Some(i) = robigo_rtbuiltins::math::BC_MATH1.iter().position(|e| e.0 == name) {
        return Inline::Math1(i as u16);
    }
    match name {
        "sqrt" => Inline::Math1(crate::ir::MATH_SQRT),
        "exp" => Inline::Math1(crate::ir::MATH_EXP),
        "+" => Inline::Arith(PLUSOP),
        "-" => Inline::Arith(MINUSOP),
        "*" => Inline::Arith(TIMESOP),
        "/" => Inline::Arith(DIVOP),
        "^" => Inline::Arith(POWOP),
        "%%" => Inline::Arith(MODOP),
        "%/%" => Inline::Arith(IDIVOP),
        "==" => Inline::Relop(EQOP),
        "!=" => Inline::Relop(NEOP),
        "<" => Inline::Relop(LTOP),
        "<=" => Inline::Relop(LEOP),
        ">=" => Inline::Relop(GEOP),
        ">" => Inline::Relop(GTOP),
        "&" => Inline::Logic(1),
        "|" => Inline::Logic(2),
        "!" => Inline::Not,
        _ => Inline::None,
    }
}

/// The isolate's primitive table: B1's registry, then the evaluator's own.
pub fn base_defs() -> Vec<PrimDef> {
    let mut v: Vec<PrimDef> = robigo_rtbuiltins::BUILTINS
        .iter()
        .map(|b| PrimDef {
            name: b.name,
            kind: Kind::Builtin(b.fun, inline_of(b.name)),
            eval: b.eval as i32,
            arity: b.arity,
        })
        .collect();
    v.extend_from_slice(RT_PRIMS);
    v
}

/// `Op::ErrorCall` `i.g` encoding: bit 0 is `with_call`; bits `1..` encode the
/// message kind so compile-time errors translate in the runtime language at
/// execution time without double-translation.
pub(crate) const ERROR_CALL_BIT: u16 = 1;
pub(crate) const ERROR_KIND_PLAIN: u16 = 0;
pub(crate) const ERROR_KIND_RAW: u16 = 1;
pub(crate) const ERROR_KIND_NO_INTERNAL: u16 = 2;
pub(crate) const ERROR_KIND_ARITY_SPECIAL: u16 = 3;
pub(crate) const ERROR_KIND_ARITY_INTERNAL: u16 = 4;
pub(crate) const ERROR_KIND_ASSIGN_ARITY: u16 = 5;
pub(crate) const ERROR_KIND_LOGIC2_ARITY: u16 = 6;
pub(crate) const ERROR_KIND_CHECK1ARG: u16 = 7;

/// Encode `(n, arity, name)` into a language-independent `Op::ErrorCall`
/// payload for `ERROR_KIND_ARITY_SPECIAL` / `ERROR_KIND_ARITY_INTERNAL`.
pub(crate) fn encode_arity_payload(n: usize, name: &str, arity: usize) -> String {
    format!("{n}\x1f{arity}\x1f{name}")
}

/// Resolve an `Op::ErrorCall` payload `(kind, raw)` into final translated bytes
/// at execution time (never translating twice).
pub(crate) fn resolve_error_call_msg(cx: &Cx, kind: u16, raw: &[u8]) -> Vec<u8> {
    match kind {
        ERROR_KIND_PLAIN => cx.tr_r_bytes(raw).into_owned(),
        ERROR_KIND_RAW => raw.to_vec(),
        ERROR_KIND_NO_INTERNAL => cx.tr_r_fmt("there is no .Internal function '%s'", &[raw]),
        ERROR_KIND_ARITY_SPECIAL | ERROR_KIND_ARITY_INTERNAL => {
            let mut parts = raw.splitn(3, |&b| b == 0x1f);
            let n_b = parts.next().unwrap_or(b"0");
            let a_b = parts.next().unwrap_or(b"0");
            let name_b = parts.next().unwrap_or(b"");
            let n: u64 = std::str::from_utf8(n_b).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
            if kind == ERROR_KIND_ARITY_INTERNAL {
                cx.tr_r_nfmt(
                    "%d argument passed to .Internal(%s) which requires %d",
                    "%d arguments passed to .Internal(%s) which requires %d",
                    n,
                    &[n_b, name_b, a_b],
                )
            } else {
                cx.tr_r_nfmt(
                    "%d argument passed to '%s' which requires %d",
                    "%d arguments passed to '%s' which requires %d",
                    n,
                    &[n_b, name_b, a_b],
                )
            }
        }
        ERROR_KIND_ASSIGN_ARITY => cx.tr_r_fmt("incorrect number of arguments to \"%s\"", &[raw]),
        ERROR_KIND_LOGIC2_ARITY => cx.tr_r_fmt("'%s' operator requires 2 arguments", &[raw]),
        ERROR_KIND_CHECK1ARG => {
            // `formal` is a fixed ASCII identifier (never contains 0x1f), while
            // `supplied` is an arbitrary R symbol name: split from the right.
            let (supplied, formal) = match raw.iter().rposition(|&b| b == 0x1f) {
                Some(pos) => (&raw[..pos], &raw[pos + 1..]),
                None => (raw, b"".as_slice()),
            };
            cx.tr_r_fmt("supplied argument name '%s' does not match '%s'", &[supplied, formal])
        }
        _ => raw.to_vec(),
    }
}

/// `checkArity(op, args)` for the primitive `name` of arity `arity` given
/// `n` arguments: an `.Internal`'s error is `error()`'s, reported against
/// the context's call; a primitive's is `errorcall`'s, against its own
/// `call`.
// R: util.c:Rf_checkArityCall
#[inline(always)]
pub fn check_arity(cx: &mut Cx, call: Root<'_>, n: usize, name: &str, arity: usize, internal: bool) -> RResult<()> {
    if n == arity {
        return Ok(());
    }
    check_arity_error(cx, call, n, name, arity, internal)
}

#[cold]
#[inline(never)]
fn check_arity_error(cx: &mut Cx, call: Root<'_>, n: usize, name: &str, arity: usize, internal: bool) -> RResult<()> {
    let n_s = n.to_string();
    let a_s = arity.to_string();
    let msg = if internal {
        cx.tr_r_nfmt(
            "%d argument passed to .Internal(%s) which requires %d",
            "%d arguments passed to .Internal(%s) which requires %d",
            n as u64,
            &[n_s.as_bytes(), name.as_bytes(), a_s.as_bytes()],
        )
    } else {
        cx.tr_r_nfmt(
            "%d argument passed to '%s' which requires %d",
            "%d arguments passed to '%s' which requires %d",
            n as u64,
            &[n_s.as_bytes(), name.as_bytes(), a_s.as_bytes()],
        )
    };
    Err(if internal { cx.error_bytes(&msg) } else { cx.error_call_bytes(Some(call), &msg) })
}

/// `do_paren`: `(x)` is `x`.
// R: eval.c:do_paren
fn do_paren(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args.len(), "(", 1, false)?;
    let x = args.get(cx, 0);
    out.set(cx, x);
    Ok(())
}

/// The primitive (not `.Internal`) named `name`, as `R_Primitive` finds it:
/// the builtin object a foreign call hands its routine as `op`.
// R: names.c:R_Primitive
pub fn primitive<'g>(cx: &'g Cx, name: &str) -> Option<Ref<'g>> {
    let st = state(cx);
    let i = st.defs.iter().position(|d| !d.internal() && d.name == name)?;
    Some(st.objs[i].bind(cx))
}

/// The `.Internal` builtin object named `name` (used by `recordGraphics` display-list recording).
pub fn internal<'g>(cx: &'g Cx, name: &str) -> Option<Ref<'g>> {
    let st = state(cx);
    let i = st.defs.iter().position(|d| d.internal() && d.name == name)?;
    Some(st.objs[i].bind(cx))
}

/// `.Primitive(name)`: the primitive (not `.Internal`) named `name`.
// R: names.c:do_primitive, R_Primitive
fn do_primitive(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args.len(), ".Primitive", 1, false)?;
    let Some(name) = args.get(cx, 0).as_scalar::<robigo_rtcore::Char<'_>>().map(|c| c.bytes().to_vec()) else {
        return Err(cx.error_call(Some(call), "string argument required"));
    };
    let st = state(cx);
    let found = st.defs.iter().position(|d| !d.internal() && d.name.as_bytes() == &name[..]);
    match found {
        Some(i) => {
            let g = st.objs[i].bind(cx);
            out.set(cx, g);
            Ok(())
        }
        None => Err(cx.error_call(Some(call), "no such primitive function")),
    }
}

/// The symbols the evaluator names (immortal in their heap; M2's shared
/// arena makes them process-wide constants).
#[derive(Clone, Copy, Debug, robigo_rtcore::Persist)]
pub struct Syms {
    /// `...` (`R_DotsSymbol`)
    pub dots: Sexp,
    /// `*tmp*` (`R_TmpvalSymbol`)
    pub tmpval: Sexp,
    /// `value` (`R_valueSym`)
    pub value: Sexp,
    /// `[`, `[[`, `$` and their assignment functions (`R_SubsetSym`, ...)
    pub subset: Sexp,
    pub subset2: Sexp,
    pub dollar: Sexp,
    pub subassign: Sexp,
    pub subassign2: Sexp,
    pub dollar_gets: Sexp,
    /// `<-` (`R_AssignSym`)
    pub assign: Sexp,
    /// `::` and `:::`
    pub double_colon: Sexp,
    pub triple_colon: Sexp,
    /// The names GNU R's JIT and byte-code compiler test (eval.c's
    /// `R_IfSymbol`, ...; cmp.R's `findLocals1`, `mayCallBrowser`,
    /// `noInlineSymbols`).
    pub if_: Sexp,
    pub for_: Sexp,
    pub while_: Sexp,
    pub repeat: Sexp,
    /// `break`
    pub break_: Sexp,
    /// `=`
    pub assign_eq: Sexp,
    /// `assign`
    pub assign_fn: Sexp,
    pub delayed_assign: Sexp,
    pub function: Sexp,
    /// `~`
    pub tilde: Sexp,
    pub local: Sexp,
    pub expression: Sexp,
    pub quote: Sexp,
    pub browser: Sexp,
    /// `{`
    pub brace: Sexp,
    pub dot_internal: Sexp,
    pub standard_generic: Sexp,
    pub srcref: Sexp,
    /// cmp.R's `maybeNSESymbols`
    pub bquote: Sexp,
    /// `*vtmp*`, the value of an inner setter in compiled code's calls
    pub vtmp: Sexp,
    /// `switch` (cmp.R's inline handler)
    pub switch: Sexp,
    /// `lazyLoadDBfetch` (a lazy-load promise's code, `crate::purity`)
    pub lazy_load_db_fetch: Sexp,
}

impl Syms {
    pub(crate) fn new(cx: &Cx) -> Syms {
        let sym = |n: &[u8]| cx.install(n).expect("robigo: no room for the evaluator's symbols").as_ref().sexp();
        Syms {
            dots: sym(b"..."),
            tmpval: sym(b"*tmp*"),
            value: sym(b"value"),
            subset: sym(b"["),
            subset2: sym(b"[["),
            dollar: sym(b"$"),
            subassign: sym(b"[<-"),
            subassign2: sym(b"[[<-"),
            dollar_gets: sym(b"$<-"),
            assign: sym(b"<-"),
            double_colon: sym(b"::"),
            triple_colon: sym(b":::"),
            if_: sym(b"if"),
            for_: sym(b"for"),
            while_: sym(b"while"),
            repeat: sym(b"repeat"),
            break_: sym(b"break"),
            assign_eq: sym(b"="),
            assign_fn: sym(b"assign"),
            delayed_assign: sym(b"delayedAssign"),
            function: sym(b"function"),
            tilde: sym(b"~"),
            local: sym(b"local"),
            expression: sym(b"expression"),
            quote: sym(b"quote"),
            browser: sym(b"browser"),
            brace: sym(b"{"),
            dot_internal: sym(b".Internal"),
            standard_generic: sym(b"standardGeneric"),
            srcref: sym(b"srcref"),
            bquote: sym(b"bquote"),
            vtmp: sym(b"*vtmp*"),
            switch: sym(b"switch"),
            lazy_load_db_fetch: sym(b"lazyLoadDBfetch"),
        }
    }
}

/// `robigo-rt`'s per-isolate state ([`Cx::ext`]).
#[derive(robigo_rtcore::Persist)]
pub struct RtState {
    /// The profile `ROBIGO_RT_PROFILE` forces on every code object (None:
    /// GNU R's decisions, [`crate::jit`]).
    pub forced: Option<Profile>,
    /// `ROBIGO_REF_EVAL=1` (docs/g3.md §9.1, §16): run expressions through
    /// the naive AST reference interpreter ([`crate::ref_eval`]) over
    /// `LANGSXP` instead of compiling to VM IR.
    pub ref_eval: std::cell::Cell<bool>,
    /// GNU R's JIT settings ([`crate::jit::Config`]); `enableJIT` sets the
    /// level.
    pub jit: std::cell::Cell<crate::jit::Config>,
    /// `R_compile_pkgs` (`compilePKGS`, `_R_COMPILE_PKGS_`): a logical,
    /// NA included.
    pub compile_pkgs: std::cell::Cell<i32>,
    /// `(R_InitReadItemDepth, R_ReadItemDepth)` (`saveload.c:do_loadFromConn2`):
    /// `(0, 0)` normally, or `(-verbose, depth)` while `load(verbose = ...)` runs
    /// (persists if `load` errors, matching GNU R's globals, #1094).
    pub read_item_depth: std::cell::Cell<(i32, i32)>,
    /// GNU R's JIT cache ([`crate::jitcache`]).
    #[persist(rebuild = "Default::default()")]
    pub jit_cache: std::cell::RefCell<crate::jitcache::Cache>,
    pub syms: Syms,
    /// The primitive table, by `PRIMOFFSET`.
    #[persist(rebuild = "Vec::new()")]
    pub defs: Vec<PrimDef>,
    /// Each primitive's object, by `PRIMOFFSET`.
    pub objs: Vec<Global>,
    /// The symbol of each primitive (`install(name)`), by `PRIMOFFSET`.
    pub names: Vec<Sexp>,
    /// `PRIMOFFSET` by its symbol (the compiler's lookup).
    #[persist(rebuild = "BySym::default()")]
    pub by_sym: BySym,
    /// `RunFinalizers`' guard ("Prevent this function from running again
    /// when already in progress").
    #[persist(rebuild = "std::cell::Cell::new(false)")]
    pub running_finalizers: std::cell::Cell<bool>,
    /// `ROBIGO_RETRY_TORTURE=1` held through the start by
    /// `ROBIGO_TORTURE_AFTER_START=1`, both read at install (a profile's
    /// `Sys.setenv` changes neither): [`crate::arm_torture_after_start`]
    /// turns it on. Re-derived from the environment in
    /// [`crate::restore_after_load`] alongside `compiler`/`witness`.
    #[persist(rebuild = "std::cell::Cell::new(false)")]
    pub retry_held: std::cell::Cell<bool>,
    /// `ROBIGO_MATERIALIZE=1` (docs/g3.md §16): every argument slot is
    /// made the PROMSXP GNU R binds, at call entry.
    pub materialize: std::cell::Cell<bool>,
    /// Pure-closure inlining (`crate::inline`) is on: off with
    /// `ROBIGO_NO_INLINE=1` (a differential check against the real calls).
    pub inline: std::cell::Cell<bool>,
    /// The calls run inline so far (for tests).
    #[persist(rebuild = "std::cell::Cell::new(0)")]
    pub inline_runs: std::cell::Cell<u64>,
    /// A translated call's promise code (a BCODESXP) is computed early
    /// (`crate::early::value`): off only in tests, which compare the counts
    /// a force makes with and without its early value.
    pub early_bytecode: std::cell::Cell<bool>,
    /// The `<<-` writes of the inline run under way (`crate::inline`).
    #[persist(rebuild = "Default::default()")]
    pub(crate) inline_writes: crate::inline::WriteLog,
    /// print.c's `tagbuf`: the `$a[[1]]` prefix of what is being printed.
    #[persist(rebuild = "Default::default()")]
    pub tagbuf: std::cell::RefCell<Vec<u8>>,
    /// The condition system's and S3 dispatch's state (S1).
    pub cond: std::rc::Rc<crate::conditions::CondState>,
    /// The value stack's link-count marks (`R_BCProtTop`,
    /// `R_BCProtCommitted`): slot indices ([`crate::links`]).
    #[persist(rebuild = "Default::default()")]
    pub links: crate::links::Marks,
    /// `R_ReplaceFunsTable`: each function symbol's assignment function
    /// symbol (`names` to `names<-`), keyed by the symbol's id; the values
    /// are symbols (immortal).
    /// (Fixed-seed hashing: a lookup costs the same every run. The values
    /// are symbols, immortal, so the table roots nothing.)
    #[persist(rebuild = "Default::default()")]
    pub assign_fns: std::cell::RefCell<std::collections::HashMap<robigo_rtcore::SymId, Sexp, robigo_heap::BuildFx>>,
    /// cmp.R's constant folds of the compile under way ([`crate::fold`]).
    #[persist(rebuild = "Default::default()")]
    pub folds: crate::fold::Folds,
    /// The compiles' spare buffers ([`crate::compile`]'s `Scratch`): empty,
    /// holding no `Sexp`.
    #[persist(rebuild = "Default::default()")]
    pub(crate) scratch: crate::compile::Scratch,
    /// The verifier's reusable CFG scratch buffers (`crate::code::CfgScratch`):
    /// holds no `Sexp`.
    #[persist(rebuild = "Default::default()")]
    pub(crate) cfg_scratch: crate::code::CfgScratch,
    /// The warnings cmp.R's R code gives in the compile under way (its
    /// `assign` and `as.name` of a name that does not translate), raised
    /// once the compile is over ([`crate::cenv::CompileWarnings`]).
    #[persist(rebuild = "Default::default()")]
    pub compile_warnings: crate::cenv::CompileWarnings,
    /// The translation cache's per-isolate state: its writer's capture and
    /// a verification under way (`crate::tcache`).
    #[persist(rebuild = "Default::default()")]
    pub tcache: crate::tcache::State,
    /// Which compiler a JIT compile uses (`ROBIGO_RT_COMPILER`,
    /// [`crate::jit::Compiler`]; [`crate::set_compiler`]).
    #[persist(rebuild = "std::cell::Cell::new(crate::jit::Compiler::default())")]
    pub compiler: std::cell::Cell<crate::jit::Compiler>,
    /// `ROBIGO_JIT_STATS`'s counts ([`crate::jit::Stats`]), when it is set.
    #[persist(rebuild = "None")]
    pub jit_stats: Option<crate::jit::Stats>,
    /// The counts the JIT's routing watches when it began watching
    /// ([`crate::purity::watch`], at [`crate::jit::init_jit_enabled`]): a
    /// count past them routes every compile to cmp.R
    /// ([`crate::purity::entry`]). None before then (base's start-up still
    /// to come).
    pub routing_baseline: std::cell::Cell<Option<crate::purity::Baseline>>,
    /// The counts as base was locked ([`crate::purity::watch_base`]),
    /// which [`crate::purity::watch`] makes the baseline.
    pub early_baseline: std::cell::Cell<Option<crate::purity::Baseline>>,
    /// The records (offsets in the compiler's lazy-load database) of the
    /// handler tables [`crate::purity::watch`] found not fetched yet, with
    /// the name each is bound to: a value fetched from one has its writes
    /// counted from then on ([`crate::purity::watch_fetched`]), before any
    /// code can hold it, and leaves the list (empty once all are armed). A
    /// fetch looks for its package only when its offset is listed.
    #[persist(with = "crate::purity::watched_fetches_persist")]
    pub watched_fetches: std::cell::RefCell<Vec<(u64, &'static [u8])>>,
    /// `ROBIGO_JIT_WITNESS`'s state ([`crate::witness`]), when it is set.
    #[persist(rebuild = "None")]
    pub witness: Option<crate::witness::Witness>,
    /// Active console input stream while [`crate::repl::run_console`] is
    /// running, so nested `browser()` calls read from the same stream (script
    /// or stdin) as GNU R's `R_ReplConsole`. Null outside `run_console`.
    #[persist(rebuild = "std::cell::Cell::new(std::ptr::null_mut())")]
    pub(crate) console_input: std::cell::Cell<*mut crate::repl::Input<'static>>,
    /// `ROBIGO_BC_CROSSCHECK`'s closures whose compile from source, before
    /// [`crate::jit::init_jit_enabled`], met a lazy-load fetch whose read
    /// runs R code (base's `.ArgsEnv`, which that init forces): compared
    /// when it has ([`crate::compile::crosscheck_deferred`]), not skipped;
    /// each with whether its crosscheck was routed when it was deferred.
    #[persist(rebuild = "Default::default()")]
    pub crosscheck_deferred: std::cell::RefCell<Vec<(robigo_rtcore::Global, bool)>>,
    /// The record the innermost running [`crate::ir::Op::BcAssignTop`]
    /// runs its plan in, which a RETURN in the plan's argument codes ends
    /// (`crate::vm`'s `part_return`). Shared, so that the guard that
    /// restores the outer one holds it without the isolate's borrow.
    #[persist(rebuild = "Default::default()")]
    pub(crate) part_host: std::rc::Rc<std::cell::Cell<Option<robigo_rtcore::ContextId>>>,
    /// Tier 1 Cranelift native JIT configuration (`ROBIGO_JIT`, `ROBIGO_JIT_OPT`).
    #[persist(rebuild = "std::cell::Cell::new(crate::native_jit::Config::from_env())")]
    pub native_jit_cfg: std::cell::Cell<crate::native_jit::Config>,
    /// Inline hotness counter table for Tier 1 loops & closures (zero startup alloc).
    #[persist(rebuild = "Default::default()")]
    pub native_hot: crate::native_jit::Hot,
    /// Per-isolate loop feedback state (`FeedbackVector`), keeping `Code`
    /// instruction blobs strictly immutable after `code::build` (#1274).
    #[persist(rebuild = "crate::feedback::FeedbackVector::new()")]
    pub feedback: crate::feedback::FeedbackVector,
    /// Whether `define_builtins` is replaying `PrimDef`s into a restored
    /// `RtState` (skipping object allocation and `base` binding).
    #[persist(rebuild = "std::cell::Cell::new(false)")]
    pub(crate) restoring_defs: std::cell::Cell<bool>,
    /// Cached base-namespace intrinsic closure handles (populated lazily on first
    /// base-closure call, invalidated when `search_epoch` moves).
    #[persist(rebuild = "crate::intrinsic::Cache::new()")]
    pub(crate) intrinsics: crate::intrinsic::Cache,
    /// Saved transactional checkpoint frames for `robigo-rt` state rollback
    /// (`Connections` sinks/error_con and `RtState` transient flags, `#1276`).
    #[persist(rebuild = "Default::default()")]
    pub(crate) checkpoints: std::cell::RefCell<Vec<RtCheckpointFrame>>,
    /// Intrusive stack head of active Tier 1 native JIT leaf frames (`#1330`),
    /// pushed once at VM->native entry (zero hot-path RCNTXT/Act overhead).
    #[persist(rebuild = "std::cell::Cell::new(std::ptr::null())")]
    pub(crate) active_native: std::cell::Cell<*const crate::framestate::ActiveNativeFrame>,
    /// Whether opt-in per-closure promise/frame profiling (`#5`,
    /// `ROBIGO_FRAME_PROFILE`) is active on this isolate.
    #[persist(rebuild = "std::cell::Cell::new(false)")]
    pub(crate) frame_profile_active: std::cell::Cell<bool>,
    /// True while `Rprof()` sampling is active (`#138`); checked on cold 1024-tick polls.
    #[persist(rebuild = "std::cell::Cell::new(false)")]
    pub(crate) prof_active: std::cell::Cell<bool>,
}
robigo_rtcore::impl_persist_ext!(RtState, "rt::RtState");

/// Snapshot of `robigo-rt` transient state captured by [`crate::rt_checkpoint_hooks`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct RtCheckpointFrame {
    pub(crate) sinks_depth: usize,
    pub(crate) error_con: i32,
    pub(crate) running_finalizers: bool,
    pub(crate) tagbuf_len: usize,
    pub(crate) links: (usize, usize),
    pub(crate) read_item_depth: (i32, i32),
    pub(crate) inline_writes_len: usize,
    pub(crate) compile_warnings_len: usize,
    pub(crate) tcache_verifying: bool,
}

/// How [`BySym::set`] enters a definition whose symbol already has one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    /// The later definition replaces the earlier (the base table's own
    /// duplicates, as a map built in order keeps the last).
    Replace,
    /// As `Replace`, but an `.Internal` never hides a primitive of the same
    /// name (a later table's internals, `define_builtins`).
    InternalKeeps,
}

/// `PRIMOFFSET` by symbol: a table indexed by the symbol's id (dense per
/// heap; the primitives' names are among the first symbols made), so a
/// lookup is a bounds check and a load, with no hashing and no dependence
/// on where the symbol lives.
#[derive(Clone, Default)]
pub struct BySym(Vec<u32>);

/// [`BySym`]'s empty entry.
const NO_PRIM: u32 = u32::MAX;

impl BySym {
    /// The primitive named by `x`, if `x` is a symbol that names one.
    ///
    /// # Safety
    /// `x` is a live object.
    #[inline]
    pub unsafe fn get(&self, x: Sexp) -> Option<usize> {
        // SAFETY: the caller's contract; a symbol's id is read only from a
        // symbol.
        unsafe {
            if x.typ() != SYMSXP {
                return None;
            }
            let o = *self.0.get(x.sym_id() as usize)?;
            (o != NO_PRIM).then_some(o as usize)
        }
    }

    /// Enter `off` for the symbol whose id is `id`, as `policy` says for
    /// a definition that is an `.Internal` (`internal`) or not.
    pub fn set(&mut self, id: u32, off: usize, policy: Policy, internal: bool) {
        let i = id as usize;
        if self.0.len() <= i {
            self.0.resize(i + 1, NO_PRIM);
        }
        let keep = policy == Policy::InternalKeeps && internal && self.0[i] != NO_PRIM;
        if !keep {
            self.0[i] = u32::try_from(off).expect("robigo: a primitive offset past u32");
        }
    }
}

/// The isolate's `robigo-rt` state. Panics if [`crate::install`] has not
/// run on this isolate.
#[inline(always)]
pub fn state(cx: &Cx) -> &RtState {
    match cx.ext::<RtState>() {
        Some(s) => s,
        None => not_installed(),
    }
}

#[cold]
#[inline(never)]
fn not_installed() -> ! {
    panic!("robigo: the evaluator is not installed on this isolate (robigo_rt::install)")
}

/// `PRIMOFFSET(op)` of a live BUILTINSXP or SPECIALSXP.
///
/// # Safety
/// `op` is a live primitive object.
#[inline(always)]
pub unsafe fn offset(op: Sexp) -> usize {
    // SAFETY: the caller's contract: a primitive's car is its table index.
    unsafe { op.car().as_ptr() as usize }
}

/// The definition of the primitive object `op`.
///
/// # Safety
/// `op` is a live primitive object of `cx`'s isolate.
#[inline]
pub unsafe fn def(cx: &Cx, op: Sexp) -> &PrimDef {
    // SAFETY: the caller's contract.
    &state(cx).defs[unsafe { offset(op) }]
}

/// Whether `op` is the base language special `want` (`SPECIALSXP` with
/// `Kind::Special(want)`).
pub(crate) fn is_special(cx: &Cx, op: Ref<'_>, want: Special) -> bool {
    if op.sexptype() != SPECIALSXP {
        return false;
    }
    // SAFETY: a live SPECIALSXP of this isolate.
    matches!(unsafe { def(cx, op.sexp()).kind }, Kind::Special(s) if s == want)
}

/// `PRIMNAME(op)` of a primitive object (BUILTINSXP or SPECIALSXP) of
/// `cx`'s isolate; None for any other object.
pub fn prim_name(cx: &Cx, op: Ref<'_>) -> Option<&'static str> {
    use robigo_heap::types::{BUILTINSXP, SPECIALSXP};
    if !matches!(op.sexptype(), BUILTINSXP | SPECIALSXP) {
        return None;
    }
    // SAFETY: a live primitive object (a `Ref` is live); its table index
    // is checked by the slice index in `def`.
    Some(unsafe { def(cx, op.sexp()) }.name)
}

/// Make the primitive objects of `defs` and bind them: a primitive in the
/// base environment, an `.Internal` as its symbol's INTERNAL (names.c's
/// `R_initFunTab`/`mkPRIMSXP`).
pub(crate) fn make_prims(
    cx: &mut Cx,
    defs: &[PrimDef],
    first: usize,
    by_sym: &mut BySym,
    policy: Policy,
) -> (Vec<Global>, Vec<Sexp>) {
    let mut objs = Vec::with_capacity(defs.len());
    let mut names = Vec::with_capacity(defs.len());
    for (i, d) in defs.iter().enumerate() {
        let t = match d.kind {
            Kind::Special(_) | Kind::Fn(_) => SPECIALSXP,
            Kind::Builtin(..) => {
                if d.eval % 10 == 1 {
                    BUILTINSXP
                } else {
                    SPECIALSXP
                }
            }
        };
        let nil = cx.nil().sexp();
        let x = loop {
            // SAFETY: a primitive's car holds its table index, a word nothing
            // traces or reads as an object (`from_word`'s use; the heap does
            // not count a primitive's car); R_NilValue is immortal.
            match unsafe { cx.alloc_node_raw(t, Sexp::from_word((first + i) as *mut u8), nil, nil) } {
                Ok(x) => break x,
                Err(e) => cx.need_gc(e).expect("robigo: no room for the primitives"),
            }
        };
        // R: dstruct.c:62 (mkPRIMSXP): GNU R stores every primitive in
        // `PrimCache` via `SET_VECTOR_ELT`, adding one counted reference.
        // (`Global` roots do not count, so add the cache's count here;
        // base-bound primitives are later saturated by `LOCK_BINDING`,
        // Defn.h:1318.)
        // SAFETY: fresh, of this heap.
        unsafe { x.incref() };
        // SAFETY: fresh, of this heap.
        let g = cx.global(unsafe { Ref::from_sexp(x, cx) });
        let sym = cx.install(d.name.as_bytes()).expect("robigo: no room for the primitives' symbols");
        let sym = sym.as_ref().sexp();
        if d.internal() {
            // SET_INTERNAL: the isolate's table (not the symbol, H5)
            // SAFETY: an immortal symbol of this heap.
            let s = unsafe { Ref::from_sexp(sym, cx) }.as_sym().expect("robigo: a symbol");
            cx.set_internal(s, g.bind(cx));
        } else {
            cx.scope(|cx, s| {
                // SAFETY: an immortal symbol of this heap.
                let sr = s.root(cx, unsafe { Ref::from_sexp(sym, cx) });
                let v = s.root(cx, g.bind(cx));
                // SET_SYMVALUE(install(name), prim), as names.c binds them
                // (no lock check: a definition after the boot locked base)
                cx.set_symvalue(sr, v);
            });
        }
        // the compiler's lookup by symbol
        // SAFETY: an immortal symbol of this heap.
        unsafe { by_sym.set(sym.sym_id(), first + i, policy, d.internal()) };
        objs.push(g);
        names.push(sym);
    }
    (objs, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtbuiltins::names::{internal_eval, primitive_eval};

    /// Every row of the primitive table (B1's registry and the evaluator's
    /// own) has names.c's eval column, and its kind is the column's: a
    /// BUILTINSXP for `Z = 1`, a SPECIALSXP (a language special or a function
    /// over its call) for `Z = 0`. cmp.R picks a call's handler by that kind
    /// (`typeof()` of a primitive; `is.builtin.internal` of an `.Internal`,
    /// which `typeof()` cannot reach), and visibility follows the column's X.
    // R: names.c:R_FunTab
    #[test]
    fn every_row_has_names_cs_eval_column_and_kind() {
        let mut bad = Vec::new();
        for d in base_defs() {
            let want = if d.internal() { internal_eval(d.name.as_bytes()) } else { primitive_eval(d.name.as_bytes()) };
            let Some(want) = want else {
                bad.push(format!("{} (internal {}): not a row of names.c", d.name, d.internal()));
                continue;
            };
            if d.eval != i32::from(want) {
                bad.push(format!("{}: eval {} where names.c has {}", d.name, d.eval, want));
            }
            // the object's type, as make_prims makes it
            let builtin = matches!(d.kind, Kind::Builtin(..)) && d.eval % 10 == 1;
            if builtin != (want % 10 == 1) {
                let kind = |b: bool| if b { "builtin" } else { "special" };
                bad.push(format!("{}: a {} where names.c has a {}", d.name, kind(builtin), kind(want % 10 == 1)));
            }
        }
        assert!(bad.is_empty(), "rows that are not names.c's:\n{}", bad.join("\n"));
    }

    /// Issue #1119: GNU R's `PrimCache` holds a counted reference to every
    /// primitive (`SET_VECTOR_ELT`, dstruct.c:62). Every primitive keeps that
    /// one count; base-bound primitives get a second count from their base
    /// `SYMVALUE` binding.
    #[test]
    fn primitive_table_holds_counted_reference() {
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        let mut by_sym = BySym::default();
        let defs = base_defs();
        let (objs, _) = make_prims(cx, &defs, 0, &mut by_sym, Policy::Replace);
        for (d, g) in defs.iter().zip(&objs) {
            let r = g.bind(cx);
            assert!(r.refcnt() >= 1, "{} refcnt should include PrimCache, got {}", d.name, r.refcnt());
            if d.name == "sum" {
                assert!(r.refcnt() >= 2, "base-bound primitive sum should have refcnt >= 2, got {}", r.refcnt());
            }
        }
    }
}
