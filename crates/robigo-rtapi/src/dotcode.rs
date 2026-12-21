//! dotcode.c's `.Call`, `.External` and `.External2` (docs/g3.md §14.2 M1):
//! the routine `resolveNativeRoutine` finds (a native symbol reference, or a
//! name in the table of loaded objects: rdynload.rs's `R_FindSymbol`,
//! registered routines first, then `dlsym`), called through the heap's
//! 65-argument native entry (robigo-rtcore's `call_native65`) from a
//! `CTXT_BUILTIN` record, as GNU R's `eval` gives `PP_FOREIGN` builtins one.

use crate::errors::not_yet;
use crate::rdynload::{Found, SymType};
use robigo_rt::prims::{Inline, Kind, PrimDef};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, RSym, Rcomplex, Ref, Root, Sexp, View};
use std::ffi::{CStr, c_char, c_void};

/// `R_ext/Rdynload.h`'s `SINGLESXP`.
const SINGLESXP: u32 = 302;

/// `dotcode.c`'s guard-byte fill pattern and guard width (`options(CBoundsCheck = TRUE)`).
const FILL: u8 = 0xee;
const NG: usize = 64;

// dotcode.c's `MAX_ARGS`: robigo-rtcore's, the native entry's own bound
use robigo_rtcore::NATIVE_MAX_ARGS as MAX_ARGS;

/// dotcode.c's `MaxSymbolBytes`: an entry point's name, with its nul.
const MAX_SYMBOL_BYTES: usize = 1024;

/// `.C`, `.Fortran`, `.Call`, `.Call.graphics`, `.External`, `.External2`,
/// `.External.graphics`, `is.loaded`, and `recordGraphics` bound in `cx`'s isolate.
#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    robigo_rt::define_builtins(
        cx,
        &[
            // names.c: {".C", do_dotCode, 0, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".C", kind: Kind::Builtin(do_dot_c, Inline::None), eval: 1, arity: -1 },
            // names.c: {".Fortran", do_dotCode, 1, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".Fortran", kind: Kind::Builtin(do_dot_fortran, Inline::None), eval: 1, arity: -1 },
            // names.c: {".Call", do_dotcall, 0, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".Call", kind: Kind::Builtin(do_dotcall, Inline::None), eval: 1, arity: -1 },
            // names.c: {".Call.graphics", do_dotcallgr, 0, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".Call.graphics", kind: Kind::Builtin(do_dotcall_gr, Inline::None), eval: 1, arity: -1 },
            // names.c: {".External", do_External, 0, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".External", kind: Kind::Builtin(do_external, Inline::None), eval: 1, arity: -1 },
            // names.c: {".External2", do_External, 1, 201, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: ".External2", kind: Kind::Builtin(do_external2, Inline::None), eval: 201, arity: -1 },
            // names.c: {".External.graphics", do_Externalgr, 0, 1, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef {
                name: ".External.graphics",
                kind: Kind::Builtin(do_external_gr, Inline::None),
                eval: 1,
                arity: -1,
            },
            // names.c: {"is.loaded", do_isloaded, 0, 11, -1, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef { name: "is.loaded", kind: Kind::Builtin(do_isloaded, Inline::None), eval: 11, arity: -1 },
            // names.c: {"recordGraphics", do_recordGraphics, 0, 211, 3, {PP_FOREIGN, PREC_FN, 0}}
            PrimDef {
                name: "recordGraphics",
                kind: Kind::Builtin(do_record_graphics, Inline::None),
                eval: 211,
                arity: 3,
            },
        ],
    );
}

/// dotcode.c's `pkgtrim`: the `PACKAGE` argument's DLL name (or none),
/// and the indices of the arguments the routine gets (`None`: all after the
/// name, the usual case).
// R: dotcode.c:pkgtrim, setDLLname
fn pkgtrim(cx: &mut Cx, args: Args<'_>) -> RResult<(Option<String>, Option<Vec<usize>>)> {
    let named = (1..args.len()).any(|i| args.name(cx, i).is_some_and(|n| n.name_bytes() == b"PACKAGE"));
    if !named {
        return Ok((None, None));
    }
    let mut dll = None;
    let mut used = 0;
    let mut keep = Vec::new();
    for i in 1..args.len() {
        let is_pkg = args.name(cx, i).is_some_and(|n| n.name_bytes() == b"PACKAGE");
        if !is_pkg {
            keep.push(i);
            continue;
        }
        if used == 1 {
            cx.warning("'PACKAGE' used more than once")?;
        }
        used += 1;
        let Some(name) =
            args.get(cx, i).as_vector::<Char<'_>>().filter(|v| v.len() == 1).map(|v| v.get(0).bytes().to_vec())
        else {
            return Err(cx.error("PACKAGE argument must be a single character string"));
        };
        let name = String::from_utf8_lossy(&name).into_owned();
        let name = name.strip_prefix("package:").map(str::to_owned).unwrap_or(name);
        if name.len() > 4095 {
            return Err(cx.error("PACKAGE argument is too long"));
        }
        dll = Some(name);
    }
    Ok((dll, Some(keep)))
}

/// What `resolveNativeRoutine` resolved: the routine, what its lookup found
/// (its registration, for the argument count), its name as `buf` holds it,
/// and the arguments after `.NAME` the routine gets (`None`: all of them,
/// the usual case).
struct Resolved {
    fun: *const c_void,
    symbol: Found,
    name: Vec<u8>,
    keep: Option<Vec<usize>>,
}

impl Resolved {
    /// Name of the resolved routine for error messages: uses `self.name` when
    /// resolved by string, otherwise reads the registered routine's name on demand
    /// (avoiding a `Vec<u8>` clone on the `.Call(C_foo, ...)` happy path).
    fn display_name(&self) -> &[u8] {
        if !self.name.is_empty() {
            &self.name
        } else if !self.symbol.routine.is_null() {
            // SAFETY: `symbol.routine` points into a loaded `DllInfo`'s routine table.
            unsafe { &(*self.symbol.routine).name }
        } else {
            &[]
        }
    }
}

/// What `.NAME` is (`checkValidSymbolId`).
enum SymId {
    /// A name: its first string in the native encoding (`translateChar`),
    /// or the translation's error, which `resolveNativeRoutine` raises
    /// where GNU R translates it (after `PACKAGE` and the namespace).
    Name(Result<Vec<u8>, String>),
    /// A native symbol reference: its routine address (name stays in `symbol.routine`).
    Ref(*const c_void),
}

/// `checkValidSymbolId(op, call, &fun, &symbol, buf)`: for a string, the
/// name; for a native symbol reference (an external pointer, or a
/// "NativeSymbolInfo" holding one) its routine and the registration it carries.
// R: dotcode.c:checkValidSymbolId
fn check_valid_symbol_id(cx: &mut Cx, call: Root<'_>, op: Root<'_>, symbol: &mut Found) -> RResult<SymId> {
    enum PtrTag {
        Native,
        Registered,
        Other,
    }
    enum Kind {
        Str(Result<Vec<u8>, String>),
        Ptr(PtrTag, *mut c_void),
        Info,
        Other,
    }
    let kind = {
        let x = op.bind(cx);
        if let Some(c) = x.as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0)) {
            // isValidString: the name, translated now and raised later
            Kind::Str(
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                    .map(|b| b.into_owned())
                    .map_err(|e| e.to_string()),
            )
        } else if let View::ExtPtr(e) = x.view() {
            let tag = match e.tag().as_sym().map(|t| t.name_bytes()) {
                Some(b"native symbol") => PtrTag::Native,
                Some(b"registered native symbol") => PtrTag::Registered,
                _ => PtrTag::Other,
            };
            Kind::Ptr(tag, e.addr())
        } else if x.as_vector::<Ref<'_>>().is_some_and(|v| v.len() >= 2 && v.get(1).sexptype() == EXTPTRSXP) {
            // isNativeSymbolInfo: a list of at least two whose second is a
            // pointer
            Kind::Info
        } else {
            Kind::Other
        }
    };
    match kind {
        Kind::Str(name) => Ok(SymId::Name(name)),
        Kind::Ptr(tag, addr) => {
            let mut fun = std::ptr::null::<c_void>();
            match tag {
                PtrTag::Native => fun = addr.cast_const(),
                PtrTag::Registered => {
                    let tmp = addr.cast_const().cast::<Found>();
                    if !tmp.is_null() {
                        // SAFETY: a "registered native symbol" reference's
                        // address is the copy rdynload.rs made of a lookup
                        // (cleared before its object is unloaded).
                        let tmp = unsafe { *tmp };
                        if symbol.ty != SymType::Any && symbol.ty != tmp.ty {
                            return Err(cx.error_call(Some(call), "NULL value passed as symbol address"));
                        }
                        if !tmp.routine.is_null() {
                            // SAFETY: as above: a routine of a loaded record.
                            let r = unsafe { &*tmp.routine };
                            fun = r.fun;
                            if r.name.len() >= MAX_SYMBOL_BYTES {
                                return Err(
                                    cx.error(&format!("symbol '{}' is too long", String::from_utf8_lossy(&r.name)))
                                );
                            }
                        }
                        *symbol = tmp;
                    }
                }
                PtrTag::Other => {}
            }
            if fun.is_null() {
                return Err(cx.error_call(Some(call), "NULL value passed as symbol address"));
            }
            Ok(SymId::Ref(fun))
        }
        Kind::Info => cx.scope(|cx, s| {
            let a = op.bind(cx).as_vector::<Ref<'_>>().unwrap().get(1);
            let a = s.root(cx, a);
            check_valid_symbol_id(cx, call, a, symbol)
        }),
        Kind::Other => {
            Err(cx.error_call(Some(call), "first argument must be a string (of length 1) or native symbol reference"))
        }
    }
}

/// `R_FindNativeSymbolFromDLL(name, &dll, symbol, env2)` for a call from the
/// namespace `env2`: its first DLL (base's `getCallingDLLe(env2)`), and the
/// routine `name` in it.
// R: dotcode.c:R_FindNativeSymbolFromDLL
fn find_native_symbol_from_dll(
    cx: &mut Cx,
    name: &[u8],
    ty: SymType,
    env2: Root<'_>,
) -> RResult<Option<(*const c_void, Found)>> {
    let obj = cx.scope(|cx, s| -> RResult<Option<*mut c_void>> {
        // eval(lang2(install("getCallingDLLe"), env), R_BaseEnv)
        let e = s.out(cx);
        let er = e.root();
        cx.build(e, |cx| {
            let f = cx.install(b"getCallingDLLe")?;
            cx.lang2(f.as_ref(), env2.bind(cx))
        })?;
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let obj = o.root();
        robigo_rt::eval(cx, er, base, o)?;
        let obj = obj.bind(cx);
        if !robigo_rt::vm::inherits(cx, obj, b"DLLInfo") {
            return Ok(None);
        }
        // VECTOR_ELT(obj, 4): the DLLInfoReference
        let r = obj.as_vector::<Ref<'_>>().filter(|v| v.len() > 4).map(|v| v.get(4));
        Ok(Some(match r.map(|r| r.view()) {
            Some(View::ExtPtr(p)) => p.addr(),
            _ => std::ptr::null_mut(),
        }))
    })?;
    match obj {
        None => Ok(None),
        Some(addr) => crate::rdynload::find_symbol_in_dll(cx, addr, name, ty),
    }
}

/// `resolveNativeRoutine(args, &fun, &symbol, buf, ...)` for `.Call` and
/// `.External` (`symbol.type` is `ty`): the routine `.NAME` names, as a
/// reference or by name (in `PACKAGE`, else the calling namespace's DLL,
/// else any loaded object), and the arguments without `PACKAGE`.
// R: dotcode.c:resolveNativeRoutine
fn resolve_native_routine(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    ty: SymType,
) -> RResult<Resolved> {
    let mut symbol = Found::of(ty);
    let id = check_valid_symbol_id(cx, call, args.root(0), &mut symbol)?;
    let (dll, keep) = pkgtrim(cx, args)?;
    let translated = match id {
        SymId::Ref(fun) => return Ok(Resolved { fun, symbol, name: Vec::new(), keep }),
        SymId::Name(t) => t,
    };
    if dll.as_deref() == Some("") {
        return Err(cx.error_call(Some(call), "PACKAGE = \"\" is invalid"));
    }
    // called from a namespace? (ENCLOS(env))
    let (ns, env2) = cx.scope(|cx, s| -> RResult<(Option<Vec<u8>>, Option<Sexp>)> {
        let e = env.bind(cx);
        if e.sexptype() != ENVSXP {
            return Ok((None, None));
        }
        // SAFETY: a builtin's environment: a live ENVSXP, whose ENCLOS is a
        // fixed field.
        let enclos = unsafe { robigo_heap::env::enclos(e.sexp()) };
        // SAFETY: the enclosure of a live environment.
        let env2 = s.root(cx, unsafe { Ref::from_sexp(enclos, cx) });
        if env2.bind(cx).sexptype() != ENVSXP {
            return Ok((None, None));
        }
        let ns = robigo_rt::print::namespace_spec(cx, env2)?;
        Ok((ns.clone(), ns.map(|_| env2.bind(cx).sexp())))
    })?;
    // the name, translated (MaxSymbolBytes)
    let name = {
        let b = match translated {
            Ok(b) => b,
            Err(m) => return Err(cx.error(&m)),
        };
        if b.len() >= MAX_SYMBOL_BYTES {
            return Err(cx.error(&format!("symbol '{}' is too long", String::from_utf8_lossy(&b))));
        }
        if ty == SymType::Fortran { b.to_ascii_lowercase() } else { b }
    };
    let shown = String::from_utf8_lossy(&name).into_owned();
    if dll.is_none()
        && let Some(ns) = ns
    {
        // no PACKAGE: the DLL of the namespace the call comes from
        let env2 = env2.unwrap();
        let found = cx.scope(|cx, s| {
            // SAFETY: the enclosure found above, live (the call's frame
            // holds it) and nothing has collected since.
            let env2 = s.root(cx, unsafe { Ref::from_sexp(env2, cx) });
            find_native_symbol_from_dll(cx, &name, ty, env2)
        })?;
        return match found {
            Some((fun, symbol)) => Ok(Resolved { fun, symbol, name, keep }),
            None => Err(cx.error_call(
                Some(call),
                &format!("\"{shown}\" not resolved from current namespace ({})", String::from_utf8_lossy(&ns)),
            )),
        };
    }
    if let Some((fun, symbol)) = crate::rdynload::find_symbol(cx, &name, dll.as_deref(), ty) {
        return Ok(Resolved { fun, symbol, name, keep });
    }
    Err(match &dll {
        Some(p) => {
            let iface = match ty {
                SymType::C => ".C",
                SymType::Fortran => ".Fortran",
                SymType::Call => ".Call",
                SymType::External => ".External",
                SymType::Any => {
                    return Err(cx.error_call(
                        Some(call),
                        &format!("C/Fortran symbol name \"{shown}\" not in DLL for package \"{p}\""),
                    ));
                }
            };
            cx.error_call(Some(call), &format!("\"{shown}\" not available for {iface}() for package \"{p}\""))
        }
        None => cx.error_call(
            Some(call),
            &format!(
                "{} symbol name \"{shown}\" not in load table",
                if ty == SymType::Fortran { "Fortran" } else { "C" }
            ),
        ),
    })
}

/// The routine's declared argument count against the `n` it gets.
// R: dotcode.c:do_dotcall, do_External ("Incorrect number of arguments")
fn check_num_args(cx: &mut Cx, call: Root<'_>, r: &Resolved, n: usize) -> RResult<()> {
    if r.symbol.routine.is_null() {
        return Ok(());
    }
    // SAFETY: a routine of a loaded record (what the lookup found).
    let want = unsafe { &*r.symbol.routine }.num_args;
    if want > -1 && want as usize != n {
        return Err(cx.error_call(
            Some(call),
            &format!(
                "Incorrect number of arguments ({n}), expecting {want} for '{}'",
                String::from_utf8_lossy(r.display_name())
            ),
        ));
    }
    Ok(())
}

/// `check_retval(call, val)`: a NULL result is R NULL, with a warning.
// R: dotcode.c:check_retval
fn set_result(cx: &mut Cx, call: Root<'_>, out: Out<'_>, w: Sexp) -> RResult<()> {
    if w.is_null() {
        out.set(cx, cx.nil());
        cx.warning_call(Some(call), "converting NULL pointer to R NULL")?;
    } else {
        // SAFETY: the routine's result: a live object of this isolate (C's
        // contract), held by nothing else now; nothing collected since it
        // returned.
        out.set(cx, unsafe { Ref::from_sexp(w, cx) });
    }
    Ok(())
}

/// Call `f(a[..n])` as `.Call` and `.External` call a routine: from a
/// `CTXT_BUILTIN` record for `call`, `R_alloc`'s stack restored after.
// R: eval.c (the PP_FOREIGN builtin's context, `vmax`), dotcode.c's
// vmaxset
fn call_routine(
    cx: &mut Cx,
    call: Root<'_>,
    f: *const c_void,
    a: &mut [*mut c_void; MAX_ARGS],
    n: usize,
) -> RResult<Sexp> {
    let vmax = cx.vmax();
    let r = cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        // SAFETY: `f` is a routine of a loaded object (or a reference's
        // address), called as its interface calls one (SEXP f(SEXP, ...));
        // every argument is rooted by the caller. The result word is
        // rooted right away.
        let w = unsafe { cx.call_native65(call, base, f.cast(), a, n, robigo_rtcore::Ret65::Object) }?;
        // SAFETY: the routine's result, a SEXP (C's contract).
        Ok(unsafe { Sexp::from_ptr(w.cast()) })
    });
    // SAFETY: `vmax` was the R_alloc stack's top when the call began, a
    // frame that is still live.
    unsafe { cx.set_vmax(vmax) };
    r
}

/// `.Call(.NAME, ...)`.
// R: dotcode.c:do_dotcall, R_doDotCall; eval.c's PP_FOREIGN builtin call
// (its check_stack_balance is the evaluator's, where GNU R's `eval` makes
// it)
fn do_dotcall(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.is_empty() {
        return Err(cx.error_call(Some(call), "'.NAME' is missing"));
    }
    if args.name(cx, 0).is_some() {
        return Err(cx.error_call(Some(call), "the first argument should not be named"));
    }
    let r = resolve_native_routine(cx, call, args, env, SymType::Call)?;
    let nargs = r.keep.as_ref().map_or(args.len() - 1, |k| k.len());
    if nargs > MAX_ARGS {
        return Err(cx.error_call(Some(call), "too many arguments in foreign function call"));
    }
    check_num_args(cx, call, &r, nargs)?;
    match crate::rdynload::resolve_rust_fn(cx, &r.symbol, r.fun, SymType::Call, Some(nargs)) {
        crate::rdynload::RustDispatch::Call(rust_fn) => {
            let mut roots = [args.root(0); MAX_ARGS];
            for (k, slot) in roots.iter_mut().enumerate().take(nargs) {
                let i = r.keep.as_ref().map_or(k + 1, |v| v[k]);
                *slot = args.root(i);
            }
            return rust_fn(cx, call, &roots[..nargs], env, out);
        }
        crate::rdynload::RustDispatch::WrongArity(want, rname) => {
            return Err(cx.error_call(
                Some(call),
                &format!(
                    "Incorrect number of arguments ({nargs}), expecting {want} for '{}'",
                    String::from_utf8_lossy(&rname)
                ),
            ));
        }
        crate::rdynload::RustDispatch::WrongInterface => {
            return Err(cx.error_call(Some(call), "NULL value passed as symbol address"));
        }
        crate::rdynload::RustDispatch::Foreign => {}
    }
    let nil = cx.nil().sexp();
    let mut a = [nil.as_ptr().cast::<c_void>(); MAX_ARGS];
    for k in 0..nargs {
        let i = r.keep.as_ref().map_or(k + 1, |v| v[k]);
        a[k] = args.get(cx, i).sexp().as_ptr().cast();
    }
    #[cfg(target_arch = "wasm32")]
    let call_nargs = if r.symbol.routine.is_null()
        && let Some((want, name)) = crate::rdynload::builtin_num_args(cx, r.fun, SymType::Call)
        && want > -1
    {
        let want_u = want as usize;
        if nargs < want_u {
            return Err(cx.error_call(
                Some(call),
                &format!(
                    "Incorrect number of arguments ({nargs}), expecting {want} for '{}'",
                    String::from_utf8_lossy(&name)
                ),
            ));
        }
        want_u
    } else {
        nargs
    };
    #[cfg(not(target_arch = "wasm32"))]
    let call_nargs = nargs;
    let w = call_routine(cx, call, r.fun, &mut a, call_nargs)?;
    set_result(cx, call, out, w)
}

/// `.External(.NAME, ...)`: the routine gets the arguments as a pairlist,
/// `.NAME` first.
// R: dotcode.c:do_External (PRIMVAL 0)
fn do_external(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    external(cx, call, args, env, out, false)
}

/// `.External2(.NAME, ...)`: the routine gets `(call, op, args, env)`.
// R: dotcode.c:do_External (PRIMVAL 1)
fn do_external2(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    external(cx, call, args, env, out, true)
}

// R: dotcode.c:do_External
fn external(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>, two: bool) -> RResult<()> {
    if args.is_empty() {
        return Err(cx.error_call(Some(call), "'.NAME' is missing"));
    }
    if args.name(cx, 0).is_some() {
        return Err(cx.error_call(Some(call), "the first argument should not be named"));
    }
    let r = resolve_native_routine(cx, call, args, env, SymType::External)?;
    let keep: Vec<usize> = match &r.keep {
        Some(k) => std::iter::once(0).chain(k.iter().copied()).collect(),
        None => (0..args.len()).collect(),
    };
    let nargs = keep.len() - 1;
    check_num_args(cx, call, &r, nargs)?;
    match crate::rdynload::resolve_rust_fn(cx, &r.symbol, r.fun, SymType::External, Some(nargs)) {
        crate::rdynload::RustDispatch::Call(rust_fn) => {
            if two {
                cx.set_visible(true);
            }
            if nargs <= MAX_ARGS {
                let mut roots = [args.root(0); MAX_ARGS];
                for (slot, &i) in roots.iter_mut().zip(keep.iter().skip(1)) {
                    *slot = args.root(i);
                }
                return rust_fn(cx, call, &roots[..nargs], env, out);
            }
            let roots: Vec<Root<'_>> = keep.iter().skip(1).map(|&i| args.root(i)).collect();
            return rust_fn(cx, call, &roots, env, out);
        }
        crate::rdynload::RustDispatch::WrongArity(want, rname) => {
            return Err(cx.error_call(
                Some(call),
                &format!(
                    "Incorrect number of arguments ({nargs}), expecting {want} for '{}'",
                    String::from_utf8_lossy(&rname)
                ),
            ));
        }
        crate::rdynload::RustDispatch::WrongInterface => {
            return Err(cx.error_call(Some(call), "NULL value passed as symbol address"));
        }
        crate::rdynload::RustDispatch::Foreign => {}
    }
    cx.scope(|cx, s| {
        // the evaluated arguments as GNU R's builtin gets them: a pairlist,
        // tagged by the names given, `.NAME` first (PACKAGE dropped)
        let o = s.out(cx);
        let list = o.root();
        cx.build(o, |cx| {
            let mut l = cx.nil();
            for &i in keep.iter().rev() {
                let v = args.get(cx, i);
                l = match args.name(cx, i) {
                    Some(t) => cx.cons_tagged(v, l, t)?,
                    None => cx.cons(v, l)?,
                };
            }
            Ok(l)
        })?;
        let nil = cx.nil().sexp();
        let mut a = [nil.as_ptr().cast::<c_void>(); MAX_ARGS];
        let n = if two {
            let op = match robigo_rt::prims::primitive(cx, ".External2") {
                Some(op) => s.root(cx, op),
                None => return Err(not_yet(cx, "'.External2' without its builtin object")),
            };
            a[0] = call.bind(cx).sexp().as_ptr().cast();
            a[1] = op.bind(cx).sexp().as_ptr().cast();
            a[2] = list.bind(cx).sexp().as_ptr().cast();
            a[3] = env.bind(cx).sexp().as_ptr().cast();
            4
        } else {
            a[0] = list.bind(cx).sexp().as_ptr().cast();
            1
        };
        if two {
            crate::support::sync_visible_to_c(cx);
        }
        let w = call_routine(cx, call, r.fun, &mut a, n)?;
        if two {
            crate::support::sync_visible_from_c(cx);
        }
        set_result(cx, call, out, w)
    })
}

/// `devices.c:GEcurrentDevice()`: returns the active graphics device,
/// opening the default device from `getOption("device")` if none is open.
// R: devices.c:GEcurrentDevice
fn check_current_device(cx: &mut Cx) -> RResult<*mut crate::graphics::abi::GEDevDesc> {
    crate::graphics::devices::current_device_impl(cx)
}

/// Build a pairlist of the evaluated `args` (with names) for display-list recording.
fn args_to_pairlist<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, args: Args<'_>) -> RResult<Root<'s>> {
    let mut list = s.root(cx, cx.nil());
    for i in (0..args.len()).rev() {
        let val = args.root(i);
        let tag = args.name(cx, i).map(|n| s.root(cx, n));
        list = s.capture(cx, |cx, o| {
            cx.build(o, |cx| match tag {
                Some(t) => cx.cons_tagged(val.bind(cx), list.bind(cx), t.bind(cx).as_sym().unwrap()),
                None => cx.cons(val.bind(cx), list.bind(cx)),
            })
        })?;
    }
    Ok(list)
}

/// Whether `dd` is still registered in the isolate's live device table
/// (a callback like `dev.off()` can force-unlock and free a device).
fn is_device_alive(cx: &Cx, dd: *mut crate::graphics::abi::GEDevDesc) -> bool {
    !dd.is_null() && crate::graphics::state::find_device_index(crate::graphics::state::graphics_state(cx), dd) != 0
}

/// `.Call.graphics(.NAME, ...)`: checks `GEcurrentDevice()`, locks the device
/// during the call, runs `.Call`, and records on the display list if active.
// R: dotcode.c:do_dotcallgr
fn do_dotcall_gr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let dd = check_current_device(cx)?;
    // SAFETY: live GEDevDesc; lock signals active graphics call.
    let saved_lock = unsafe { (*dd).lock };
    // SAFETY: live GEDevDesc.
    unsafe { (*dd).lock = 1 };
    let res = do_dotcall(cx, call, args, env, out);
    if is_device_alive(cx, dd) {
        // SAFETY: verified still in live device table.
        unsafe { (*dd).lock = saved_lock };
    }
    res?;
    if !is_device_alive(cx, dd) {
        return Ok(());
    }
    // SAFETY: verified still in live device table.
    let should_rec = unsafe { (*dd).display_list_on != 0 && (*dd).record_graphics != 0 };
    if should_rec {
        cx.scope(|cx, s| {
            if let Some(op) = robigo_rt::prims::primitive(cx, ".Call.graphics") {
                let op_r = s.root(cx, op);
                let plist = args_to_pairlist(cx, s, args)?;
                crate::graphics::engine::record_graphic_op_impl(cx, op_r, plist, dd)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// `.External.graphics(.NAME, ...)`: checks `GEcurrentDevice()`, locks the
/// device during the call, runs `.External`, and records on the display list.
// R: dotcode.c:do_Externalgr
fn do_external_gr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let dd = check_current_device(cx)?;
    // SAFETY: live GEDevDesc; lock signals active graphics call.
    let saved_lock = unsafe { (*dd).lock };
    // SAFETY: live GEDevDesc.
    unsafe { (*dd).lock = 1 };
    let res = do_external(cx, call, args, env, out);
    if is_device_alive(cx, dd) {
        // SAFETY: verified still in live device table.
        unsafe { (*dd).lock = saved_lock };
    }
    res?;
    if !is_device_alive(cx, dd) {
        return Ok(());
    }
    // SAFETY: verified still in live device table.
    let should_rec = unsafe { (*dd).display_list_on != 0 && (*dd).record_graphics != 0 };
    if should_rec {
        cx.scope(|cx, s| {
            if let Some(op) = robigo_rt::prims::primitive(cx, ".External.graphics") {
                let op_r = s.root(cx, op);
                let plist = args_to_pairlist(cx, s, args)?;
                crate::graphics::engine::record_graphic_op_impl(cx, op_r, plist, dd)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// `.Internal(recordGraphics(expr, list, env))`: checks `GEcurrentDevice()`,
/// locks the device and disables nested display-list recording while evaluating
/// `expr` in a fresh environment populated from `list` with parent `env`, then
/// records the `recordGraphics` call itself on the display list.
// R: engine.c:do_recordGraphics
fn do_record_graphics(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let dd = check_current_device(cx)?;
    robigo_rt::prims::check_arity(cx, call, args.len(), "recordGraphics", 3, true)?;
    let code_t = args.get(cx, 0).sexptype();
    if code_t != LANGSXP && code_t != NILSXP {
        return Err(cx.error("'expr' argument must be an expression"));
    }
    if args.get(cx, 1).sexptype() != VECSXP {
        return Err(cx.error("'list' argument must be a list"));
    }
    let parent_t = args.get(cx, 2).sexptype();
    if parent_t == NILSXP {
        return Err(cx.error("use of NULL environment is defunct"));
    }
    if parent_t != ENVSXP {
        return Err(cx.error("'env' argument must be an environment"));
    }
    // SAFETY: live GEDevDesc; lock signals active graphics call, and disabling
    // `record_graphics` prevents inner drawing calls from being recorded separately.
    let (saved_lock, saved_rec) = unsafe { ((*dd).lock, (*dd).record_graphics) };
    // SAFETY: live GEDevDesc.
    unsafe {
        (*dd).lock = 1;
        (*dd).record_graphics = 0;
    }
    let eval_res = cx.scope(|cx, s| {
        let code = args.root(0);
        let list = args.root(1);
        let parent = args.root(2);
        let evalenv = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(parent.bind(cx), false, 0)))?;
        let pairs: Vec<(Option<Vec<u8>>, Root<'_>)> = {
            let v = list.bind(cx);
            let names = robigo_rtbuiltins::attrib::names(v);
            let lv = v.as_vector::<Ref<'_>>().unwrap();
            let mut out_pairs = Vec::with_capacity(lv.len());
            for i in 0..lv.len() {
                let nm = names
                    .and_then(|n| n.as_vector::<Char<'_>>())
                    .filter(|nv| i < nv.len())
                    .map(|nv| nv.get(i))
                    .filter(|c| !c.bytes().is_empty() && *c != cx.na_string())
                    .map(|c| c.bytes().to_vec());
                out_pairs.push((nm, s.root(cx, lv.get(i))));
            }
            out_pairs
        };
        let mut seen = std::collections::HashSet::new();
        for (nm, val) in pairs {
            if let Some(n) = nm
                && seen.insert(n.clone())
            {
                let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&n)?.into())))?;
                cx.define_var(sym, val, evalenv)?;
            }
        }
        robigo_rt::eval(cx, code, evalenv, out)
    });
    if is_device_alive(cx, dd) {
        // SAFETY: verified still in live device table.
        unsafe {
            (*dd).lock = saved_lock;
            (*dd).record_graphics = saved_rec;
        }
    }
    eval_res?;
    if !is_device_alive(cx, dd) {
        return Ok(());
    }
    // SAFETY: verified still in live device table.
    let should_rec = unsafe { (*dd).display_list_on != 0 && (*dd).record_graphics != 0 };
    if should_rec {
        cx.scope(|cx, s| {
            if let Some(op) = robigo_rt::prims::internal(cx, "recordGraphics") {
                let op_r = s.root(cx, op);
                let plist = args_to_pairlist(cx, s, args)?;
                crate::graphics::engine::record_graphic_op_impl(cx, op_r, plist, dd)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// `.Internal(is.loaded(symbol, PACKAGE, type))`.
// R: dotcode.c:do_isloaded
fn do_isloaded(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if nargs < 1 {
        return Err(cx.error("no arguments supplied"));
    }
    if nargs > 3 {
        return Err(cx.error("too many arguments"));
    }
    let sym = match args.get(cx, 0).as_vector::<Char<'_>>().filter(|v| !v.is_empty()) {
        Some(v) => robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(v.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| cx.error(&e.to_string()))?,
        None => return Err(cx.error("invalid 'symbol' argument")),
    };
    let pkg = if nargs >= 2 {
        let translated = match args.get(cx, 1).as_vector::<Char<'_>>().filter(|v| !v.is_empty()) {
            Some(v) => robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(v.get(0)), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|e| e.to_string()),
            None => return Err(cx.error("invalid 'PACKAGE' argument")),
        };
        let b = translated.map_err(|e| cx.error(&e))?;
        Some(String::from_utf8_lossy(&b).into_owned())
    } else {
        None
    };
    let ty = if nargs >= 3 {
        match args.get(cx, 2).as_vector::<Char<'_>>().filter(|v| !v.is_empty()) {
            Some(v) => match v.get(0).bytes() {
                b"C" => SymType::C,
                b"Fortran" => SymType::Fortran,
                b"Call" => SymType::Call,
                b"External" => SymType::External,
                _ => SymType::Any,
            },
            None => return Err(cx.error("invalid 'type' argument")),
        }
    } else {
        SymType::Any
    };
    let found = crate::rdynload::find_symbol(cx, &sym, pkg.as_deref(), ty).is_some();
    cx.build_scalar(out, Lgl(found as i32))
}

/// `dotcode.c`'s `enctrim` + `naokfind` for `.C` and `.Fortran`: drops
/// `ENCODING` (warning on each), reads `NAOK`, `DUP`, `PACKAGE`, and returns
/// `(dll, naok, kept_indices)`.
// R: dotcode.c:enctrim, naokfind
fn dotcode_trim(cx: &mut Cx, call: Root<'_>, args: Args<'_>) -> RResult<(Option<String>, bool, Vec<usize>)> {
    let mut after_enc = Vec::with_capacity(args.len().saturating_sub(1));
    for i in 1..args.len() {
        if args.name(cx, i).is_some_and(|n| n.name_bytes() == b"ENCODING") {
            cx.warning("ENCODING is defunct and will be ignored")?;
        } else {
            after_enc.push(i);
        }
    }
    let mut naok: i32 = 0;
    let mut naok_used = 0usize;
    let mut dup_used = 0usize;
    let mut pkg_used = 0usize;
    let mut dll: Option<String> = None;
    let mut keep = Vec::with_capacity(after_enc.len());
    for i in after_enc {
        match args.name(cx, i).map(|n| n.name_bytes()) {
            Some(b"NAOK") => {
                naok = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, i));
                if naok_used == 1 {
                    cx.warning("'NAOK' used more than once")?;
                }
                naok_used += 1;
            }
            Some(b"DUP") => {
                if dup_used == 1 {
                    cx.warning("'DUP' used more than once")?;
                }
                dup_used += 1;
            }
            Some(b"PACKAGE") => {
                let res = {
                    let v = args.get(cx, i);
                    if let Some(sv) = v.as_vector::<Char<'_>>().filter(|s| !s.is_empty()) {
                        Ok(robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                            .map(|b| b.into_owned())
                            .map_err(|e| e.to_string()))
                    } else {
                        Err(robigo_rtbuiltins::util::type_to_char(v))
                    }
                };
                match res {
                    Ok(Ok(b)) => {
                        let name = String::from_utf8_lossy(&b).into_owned();
                        if name.len() > 4095 {
                            return Err(cx.error("DLL name is too long"));
                        }
                        dll = Some(name);
                        if pkg_used > 1 {
                            cx.warning("'PACKAGE' used more than once")?;
                        }
                        pkg_used += 1;
                    }
                    Ok(Err(e)) => return Err(cx.error(&e)),
                    Err(t) => return Err(cx.error(&format!("incorrect type ({t}) of PACKAGE argument\n"))),
                }
            }
            _ => keep.push(i),
        }
    }
    if naok == robigo_heap::NA_LOGICAL {
        return Err(cx.error_call(Some(call), "invalid 'naok' value"));
    }
    if keep.len() > MAX_ARGS {
        return Err(cx.error_call(Some(call), "too many arguments in foreign function call"));
    }
    Ok((dll, naok != 0, keep))
}

/// Resolve `.NAME` for `.C` / `.Fortran` after `dotcode_trim`.
// R: dotcode.c:resolveNativeRoutine (R_C_SYM / R_FORTRAN_SYM branch)
fn resolve_dotcode_routine(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    ty: SymType,
) -> RResult<(Resolved, bool)> {
    let mut symbol = Found::of(ty);
    let id = check_valid_symbol_id(cx, call, args.root(0), &mut symbol)?;
    let (dll, naok, keep) = dotcode_trim(cx, call, args)?;
    let translated = match id {
        SymId::Ref(fun) => {
            return Ok((Resolved { fun, symbol, name: Vec::new(), keep: Some(keep) }, naok));
        }
        SymId::Name(t) => t,
    };
    if dll.as_deref() == Some("") {
        return Err(cx.error_call(Some(call), "PACKAGE = \"\" is invalid"));
    }
    let (ns, env2) = cx.scope(|cx, s| -> RResult<(Option<Vec<u8>>, Option<Sexp>)> {
        let e = env.bind(cx);
        if e.sexptype() != ENVSXP {
            return Ok((None, None));
        }
        // SAFETY: live ENVSXP.
        let enclos = unsafe { robigo_heap::env::enclos(e.sexp()) };
        // SAFETY: enclosure of a live environment.
        let env2 = s.root(cx, unsafe { Ref::from_sexp(enclos, cx) });
        if env2.bind(cx).sexptype() != ENVSXP {
            return Ok((None, None));
        }
        let ns = robigo_rt::print::namespace_spec(cx, env2)?;
        Ok((ns.clone(), ns.map(|_| env2.bind(cx).sexp())))
    })?;
    let name = {
        let b = match translated {
            Ok(b) => b,
            Err(m) => return Err(cx.error(&m)),
        };
        if b.len() >= MAX_SYMBOL_BYTES {
            return Err(cx.error(&format!("symbol '{}' is too long", String::from_utf8_lossy(&b))));
        }
        if ty == SymType::Fortran { b.to_ascii_lowercase() } else { b }
    };
    let shown = String::from_utf8_lossy(&name).into_owned();
    if dll.is_none()
        && let Some(ns) = ns
    {
        let env2 = env2.unwrap();
        let found = cx.scope(|cx, s| {
            // SAFETY: enclosure rooted by caller's frame.
            let env2 = s.root(cx, unsafe { Ref::from_sexp(env2, cx) });
            find_native_symbol_from_dll(cx, &name, ty, env2)
        })?;
        return match found {
            Some((fun, symbol)) => Ok((Resolved { fun, symbol, name, keep: Some(keep) }, naok)),
            None => Err(cx.error_call(
                Some(call),
                &format!("\"{shown}\" not resolved from current namespace ({})", String::from_utf8_lossy(&ns)),
            )),
        };
    }
    if let Some((fun, symbol)) = crate::rdynload::find_symbol(cx, &name, dll.as_deref(), ty) {
        return Ok((Resolved { fun, symbol, name, keep: Some(keep) }, naok));
    }
    let iface = if ty == SymType::Fortran { ".Fortran" } else { ".C" };
    Err(match &dll {
        Some(p) => cx.error_call(Some(call), &format!("\"{shown}\" not available for {iface}() for package \"{p}\"")),
        None => cx.error_call(
            Some(call),
            &format!(
                "{} symbol name \"{shown}\" not in load table",
                if ty == SymType::Fortran { "Fortran" } else { "C" }
            ),
        ),
    })
}

fn is_csingle(cx: &Cx, x: Ref<'_>) -> bool {
    robigo_rtbuiltins::attrib::get_value(x, b"Csingle").is_some_and(|v| robigo_rtbuiltins::util::as_logical(cx, v) == 1)
}

// R: dotcode.c:checkNativeType
fn check_native_type(target: u32, actual: u8) -> bool {
    if target > 0 {
        if target == INTSXP as u32 || target == LGLSXP as u32 {
            return actual == INTSXP || actual == LGLSXP;
        }
        return target == actual as u32;
    }
    true
}

// R: dotcode.c:comparePrimitiveTypes
fn compare_primitive_types(cx: &Cx, target: u32, s: Ref<'_>) -> bool {
    if target == ANYSXP as u32 || s.sexptype() as u32 == target {
        return true;
    }
    if target == SINGLESXP {
        return is_csingle(cx, s);
    }
    false
}

/// A marshaled `.C` / `.Fortran` argument buffer held across the native call.
enum MarshaledArg {
    Raw { buf: Vec<u8>, len: usize },
    Int { buf: Vec<u8>, len: usize },
    Lgl { buf: Vec<u8>, len: usize },
    Single { buf: Vec<f32>, len: usize },
    Real { buf: Vec<u8>, len: usize },
    Cplx { buf: Vec<u8>, len: usize },
    FortranStr { buf: Vec<u8> },
    CStr { ptrs: Vec<*mut c_char>, orig_ptrs: Vec<*mut c_char>, _bufs: Vec<Vec<u8>>, orig_strs: Vec<Vec<u8>> },
    List { _elts: Vec<Sexp> },
    Passthrough(usize),
}

fn alloc_guarded(bytes: &[u8], copy: bool) -> (Vec<u8>, *mut c_void) {
    if copy {
        let mut buf = vec![FILL; bytes.len() + 2 * NG];
        buf[NG..NG + bytes.len()].copy_from_slice(bytes);
        // SAFETY: `buf` has length `bytes.len() + 2 * NG >= NG`.
        let ptr = unsafe { buf.as_mut_ptr().add(NG) }.cast::<c_void>();
        (buf, ptr)
    } else {
        let mut buf = bytes.to_vec();
        let ptr = buf.as_mut_ptr().cast::<c_void>();
        (buf, ptr)
    }
}

fn check_guards(
    cx: &mut Cx,
    buf: &[u8],
    payload_bytes: usize,
    fort: bool,
    sym_name: &str,
    ty_name: &str,
    arg_idx: usize,
) -> RResult<()> {
    let iface = if fort { ".Fortran" } else { ".C" };
    if buf[NG + payload_bytes..NG + payload_bytes + NG].iter().any(|&b| b != FILL) {
        return Err(cx.error(&format!("array over-run in {iface}(\"{sym_name}\") in {ty_name} argument {arg_idx}\n")));
    }
    if buf[..NG].iter().any(|&b| b != FILL) {
        return Err(cx.error(&format!("array under-run in {iface}(\"{sym_name}\") in {ty_name} argument {arg_idx}\n")));
    }
    Ok(())
}

/// `.C(.NAME, ...)`.
// R: dotcode.c:do_dotCode (op = 0)
fn do_dot_c(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dot_code(cx, call, args, env, out, false)
}

/// `.Fortran(.NAME, ...)`.
// R: dotcode.c:do_dotCode (op = 1)
fn do_dot_fortran(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dot_code(cx, call, args, env, out, true)
}

// R: dotcode.c:do_dotCode
fn dot_code(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>, fort: bool) -> RResult<()> {
    if args.is_empty() {
        return Err(cx.error_call(Some(call), "'.NAME' is missing"));
    }
    if args.name(cx, 0).is_some() {
        return Err(cx.error_call(Some(call), "the first argument should not be named"));
    }
    let ty = if fort { SymType::Fortran } else { SymType::C };
    let (r, naok) = resolve_dotcode_routine(cx, call, args, env, ty)?;
    let keep = r.keep.clone().unwrap_or_default();
    let nargs = keep.len();
    check_num_args(cx, call, &r, nargs)?;
    if !matches!(
        crate::rdynload::resolve_rust_fn(cx, &r.symbol, r.fun, ty, None),
        crate::rdynload::RustDispatch::Foreign
    ) {
        return Err(cx.error_call(Some(call), "NULL value passed as symbol address"));
    }
    let check_types: Option<Vec<u32>> = if !r.symbol.routine.is_null() {
        // SAFETY: routine of a loaded record.
        unsafe { &*r.symbol.routine }.types.as_ref().map(|t| t.to_vec())
    } else {
        None
    };
    let sym_name = String::from_utf8_lossy(r.display_name()).into_owned();
    let copy = cx.scope(|cx, s| -> RResult<bool> {
        let opt = robigo_rtbuiltins::options::get_option(cx, s, b"CBoundsCheck")?;
        Ok(robigo_rtbuiltins::util::as_logical(cx, opt.bind(cx)) == 1)
    })?;

    cx.scope(|cx, s| {
        let mut orig_roots: Vec<Root<'_>> = Vec::with_capacity(nargs);
        let mut coerced_roots: Vec<Root<'_>> = Vec::with_capacity(nargs);
        let mut marshaled: Vec<MarshaledArg> = Vec::with_capacity(nargs);
        let mut target_types: Vec<u32> = Vec::with_capacity(nargs);
        let mut cargs = [std::ptr::null_mut::<c_void>(); MAX_ARGS];

        for (na, &arg_i) in keep.iter().enumerate() {
            let orig = args.root(arg_i);
            orig_roots.push(orig);
            let target_type = check_types.as_ref().and_then(|t| t.get(na).copied()).unwrap_or(0);
            if let Some(ref ct) = check_types
                && let Some(&want) = ct.get(na)
                && !compare_primitive_types(cx, want, orig.bind(cx))
            {
                return Err(cx.error_call(
                    Some(call),
                    &format!("wrong type for argument {} in call to {sym_name}", na + 1),
                ));
            }
            let s_root = if !check_native_type(target_type, orig.bind(cx).sexptype()) && target_type != SINGLESXP {
                s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, orig, target_type as u8, o))?
            } else {
                orig
            };
            coerced_roots.push(s_root);
            let sv = s_root.bind(cx);
            if sv.needs_rooted_altrep() {
                return Err(not_yet(cx, "passing a package ALTREP vector to .C/.Fortran"));
            }
            if robigo_rtbuiltins::attrib::is_vector(sv) && sv.len().unwrap_or(0) > i32::MAX as usize {
                return Err(cx.error(&format!(
                    "long vectors (argument {}) are not supported in {}",
                    na + 1,
                    if fort { ".Fortran" } else { ".C" }
                )));
            }
            let t = sv.sexptype();
            let eff_type = if target_type != 0 { target_type } else { t as u32 };
            target_types.push(eff_type);

            let (m, ptr): (MarshaledArg, *mut c_void) = match t {
                RAWSXP => {
                    let v = sv.as_vector::<u8>().unwrap();
                    let bytes: Vec<u8> = (0..v.len()).map(|i| v.get(i)).collect();
                    let len = bytes.len();
                    let (buf, ptr) = alloc_guarded(&bytes, copy);
                    (MarshaledArg::Raw { buf, len }, ptr)
                }
                LGLSXP => {
                    let v = sv.as_vector::<Lgl>().unwrap();
                    let len = v.len();
                    let mut raw = Vec::with_capacity(len * 4);
                    for i in 0..len {
                        let x = v.get(i).0;
                        if !naok && x == robigo_heap::NA_INTEGER {
                            return Err(cx.error(&format!("NAs in foreign function call (arg {})", na + 1)));
                        }
                        raw.extend_from_slice(&x.to_ne_bytes());
                    }
                    let (buf, ptr) = alloc_guarded(&raw, copy);
                    (MarshaledArg::Lgl { buf, len }, ptr)
                }
                INTSXP => {
                    let v = sv.as_vector::<i32>().unwrap();
                    let len = v.len();
                    let mut raw = Vec::with_capacity(len * 4);
                    for i in 0..len {
                        let x = v.get(i);
                        if !naok && x == robigo_heap::NA_INTEGER {
                            return Err(cx.error(&format!("NAs in foreign function call (arg {})", na + 1)));
                        }
                        raw.extend_from_slice(&x.to_ne_bytes());
                    }
                    let (buf, ptr) = alloc_guarded(&raw, copy);
                    (MarshaledArg::Int { buf, len }, ptr)
                }
                REALSXP => {
                    let v = sv.as_vector::<f64>().unwrap();
                    let len = v.len();
                    let csingle = target_type == SINGLESXP || is_csingle(cx, sv);
                    if csingle {
                        let mut buf = Vec::with_capacity(len);
                        for i in 0..len {
                            let x = v.get(i);
                            if !naok && !x.is_finite() {
                                return Err(cx.error(&format!("NA/NaN/Inf in foreign function call (arg {})", na + 1)));
                            }
                            buf.push(x as f32);
                        }
                        let ptr = buf.as_mut_ptr().cast::<c_void>();
                        (MarshaledArg::Single { buf, len }, ptr)
                    } else {
                        let mut raw = Vec::with_capacity(len * 8);
                        for i in 0..len {
                            let x = v.get(i);
                            if !naok && !x.is_finite() {
                                return Err(cx.error(&format!("NA/NaN/Inf in foreign function call (arg {})", na + 1)));
                            }
                            raw.extend_from_slice(&x.to_ne_bytes());
                        }
                        let (buf, ptr) = alloc_guarded(&raw, copy);
                        (MarshaledArg::Real { buf, len }, ptr)
                    }
                }
                CPLXSXP => {
                    let v = sv.as_vector::<Rcomplex>().unwrap();
                    let len = v.len();
                    let mut raw = Vec::with_capacity(len * 16);
                    for i in 0..len {
                        let z = v.get(i);
                        if !naok && (!z.r.is_finite() || !z.i.is_finite()) {
                            return Err(
                                cx.error(&format!("complex NA/NaN/Inf in foreign function call (arg {})", na + 1))
                            );
                        }
                        raw.extend_from_slice(&z.r.to_ne_bytes());
                        raw.extend_from_slice(&z.i.to_ne_bytes());
                    }
                    let (buf, ptr) = alloc_guarded(&raw, copy);
                    (MarshaledArg::Cplx { buf, len }, ptr)
                }
                STRSXP => {
                    if fort {
                        let (len, first) = {
                            let sv = s_root.bind(cx);
                            let v = sv.as_vector::<Char<'_>>().unwrap();
                            let len = v.len();
                            let first = if len == 0 {
                                None
                            } else {
                                Some(
                                    robigo_rtbuiltins::text::to_native(
                                        robigo_rtbuiltins::coerce::text(v.get(0)),
                                        cx.locale(),
                                    )
                                    .map(|b| b.into_owned())
                                    .map_err(|e| e.to_string()),
                                )
                            };
                            (len, first)
                        };
                        let Some(first_res) = first else {
                            return Err(cx.error("character vector of length 0 passed to .Fortran"));
                        };
                        let first = first_res.map_err(|e| cx.error(&e))?;
                        if len > 1 {
                            cx.warning("only the first string in a char vector used in .Fortran")?;
                        } else {
                            cx.warning("passing a char vector to .Fortran is not portable")?;
                        }
                        let cap = first.len().max(255) + 1;
                        let mut buf = vec![0u8; cap];
                        buf[..first.len()].copy_from_slice(&first);
                        let ptr = buf.as_mut_ptr().cast::<c_void>();
                        (MarshaledArg::FortranStr { buf }, ptr)
                    } else {
                        let (len, translated) = {
                            let sv = s_root.bind(cx);
                            let v = sv.as_vector::<Char<'_>>().unwrap();
                            let len = v.len();
                            let mut translated: Result<Vec<Vec<u8>>, String> = Ok(Vec::with_capacity(len));
                            for i in 0..len {
                                match robigo_rtbuiltins::text::to_native(
                                    robigo_rtbuiltins::coerce::text(v.get(i)),
                                    cx.locale(),
                                ) {
                                    Ok(b) => translated.as_mut().unwrap().push(b.into_owned()),
                                    Err(e) => {
                                        translated = Err(e.to_string());
                                        break;
                                    }
                                }
                            }
                            (len, translated)
                        };
                        let translated = translated.map_err(|e| cx.error(&e))?;
                        let mut bufs: Vec<Vec<u8>> = Vec::with_capacity(len);
                        let mut ptrs: Vec<*mut c_char> = Vec::with_capacity(len);
                        for b in &translated {
                            if copy {
                                let nn = b.len() + 1 + 2 * NG;
                                let mut buf = vec![FILL; nn];
                                buf[NG..NG + b.len()].copy_from_slice(b);
                                buf[NG + b.len()] = 0;
                                // SAFETY: `buf` has length `b.len() + 1 + 2 * NG >= NG`.
                                let p = unsafe { buf.as_mut_ptr().add(NG) }.cast::<c_char>();
                                ptrs.push(p);
                                bufs.push(buf);
                            } else if !b.is_empty() {
                                let mut buf = Vec::with_capacity(b.len() + 1);
                                buf.extend_from_slice(b);
                                buf.push(0);
                                ptrs.push(buf.as_mut_ptr().cast::<c_char>());
                                bufs.push(buf);
                            } else {
                                let mut buf = vec![0u8; 128];
                                ptrs.push(buf.as_mut_ptr().cast::<c_char>());
                                bufs.push(buf);
                            }
                        }
                        let orig_ptrs = ptrs.clone();
                        let ptr = ptrs.as_mut_ptr().cast::<c_void>();
                        (MarshaledArg::CStr { ptrs, orig_ptrs, _bufs: bufs, orig_strs: translated }, ptr)
                    }
                }
                VECSXP => {
                    if fort {
                        let tname = robigo_rtbuiltins::util::type_to_char(sv);
                        return Err(cx.error(&format!("invalid mode ({tname}) to pass to Fortran (arg {})", na + 1)));
                    }
                    let v = sv.as_vector::<Ref<'_>>().unwrap();
                    let mut elts: Vec<Sexp> = Vec::with_capacity(v.len());
                    for i in 0..v.len() {
                        let e = v.get(i).sexp();
                        // SAFETY: `e` is a live element of the rooted `VECSXP` `sv`;
                        // marking it handed to C pins it under ROBIGO_GC_MOVE=1.
                        unsafe { cx.hand_to_c(e) };
                        elts.push(e);
                    }
                    let ptr = elts.as_mut_ptr().cast::<c_void>();
                    (MarshaledArg::List { _elts: elts }, ptr)
                }
                CLOSXP | BUILTINSXP | SPECIALSXP | ENVSXP => {
                    if fort {
                        let tname = robigo_rtbuiltins::util::type_to_char(sv);
                        return Err(cx.error(&format!("invalid mode ({tname}) to pass to Fortran (arg {})", na + 1)));
                    }
                    (MarshaledArg::Passthrough(na), std::ptr::null_mut())
                }
                NILSXP => {
                    return Err(cx.error(&format!("invalid mode (NULL) to pass to C or Fortran (arg {})", na + 1)));
                }
                _ => {
                    let tname = robigo_rtbuiltins::util::type_to_char(sv);
                    if fort {
                        return Err(cx.error(&format!("invalid mode ({tname}) to pass to Fortran (arg {})", na + 1)));
                    }
                    cx.warning(&format!("passing an object of type '{tname}' to .C (arg {}) is deprecated", na + 1))?;
                    if t == LISTSXP {
                        cx.warning("pairlists are passed as SEXP as from R 2.15.0")?;
                    }
                    (MarshaledArg::Passthrough(na), std::ptr::null_mut())
                }
            };
            cargs[na] = ptr;
            marshaled.push(m);
        }

        // Bind passthrough SEXP addresses immediately before the native call so
        // no warning handler during marshaling can move them before pinning.
        for (na, m) in marshaled.iter().enumerate() {
            if let MarshaledArg::Passthrough(idx) = *m {
                cargs[na] = coerced_roots[idx].bind(cx).sexp().as_ptr().cast();
            }
        }

        // Invoke the native routine, keeping `vmax` alive across writeback so
        // any replacement strings allocated with `R_alloc` stay valid until
        // copied into R `CHARSXP`s (R: dotcode.c:do_dotCode vmaxset at end).
        #[cfg(target_arch = "wasm32")]
        let call_nargs = if r.symbol.routine.is_null()
            && let Some((want, name)) = crate::rdynload::builtin_num_args(cx, r.fun, ty)
            && want > -1
        {
            let want_u = want as usize;
            if nargs < want_u {
                return Err(cx.error_call(
                    Some(call),
                    &format!(
                        "Incorrect number of arguments ({nargs}), expecting {want} for '{}'",
                        String::from_utf8_lossy(&name)
                    ),
                ));
            }
            want_u
        } else {
            nargs
        };
        #[cfg(not(target_arch = "wasm32"))]
        let call_nargs = nargs;
        let vmax = cx.vmax();
        let res = (|| -> RResult<()> {
            let base = s.root(cx, cx.base_env());
            // SAFETY: `r.fun` is a resolved native routine; `cargs[..call_nargs]`
            // holds the marshaled pointers, and every R object passed directly
            // is rooted by `orig_roots` / `s`.
            unsafe { cx.call_native65(call, base, r.fun.cast(), &mut cargs, call_nargs, robigo_rtcore::Ret65::Void) }?;

            // Write back marshaled buffers into result elements, preserving attributes.
            let mut res_elts: Vec<Root<'_>> = Vec::with_capacity(nargs);
            for (na, m) in marshaled.into_iter().enumerate() {
                let orig = orig_roots[na];
                let eff_ty = target_types[na];
                let ty_name = if eff_ty == SINGLESXP {
                    "single"
                } else {
                    robigo_rtbuiltins::util::type2char(eff_ty as u8)
                };
                let elt = match m {
                    MarshaledArg::Raw { buf, len } => {
                        if copy {
                            check_guards(cx, &buf, len, fort, &sym_name, ty_name, na + 1)?;
                        }
                        let slice = if copy { &buf[NG..NG + len] } else { &buf[..len] };
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(slice)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::Int { buf, len } => {
                        if copy {
                            check_guards(cx, &buf, len * 4, fort, &sym_name, ty_name, na + 1)?;
                        }
                        let slice = if copy { &buf[NG..NG + len * 4] } else { &buf[..len * 4] };
                        let vals: Vec<i32> = slice.chunks_exact(4).map(|c| i32::from_ne_bytes(c.try_into().unwrap())).collect();
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(&vals)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::Lgl { buf, len } => {
                        if copy {
                            check_guards(cx, &buf, len * 4, fort, &sym_name, ty_name, na + 1)?;
                        }
                        let slice = if copy { &buf[NG..NG + len * 4] } else { &buf[..len * 4] };
                        let vals: Vec<Lgl> = slice
                            .chunks_exact(4)
                            .map(|c| {
                                let x = i32::from_ne_bytes(c.try_into().unwrap());
                                Lgl(if x == robigo_heap::NA_INTEGER || x == 0 { x } else { 1 })
                            })
                            .collect();
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(&vals)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::Single { buf, len } => {
                        let vals: Vec<f64> = buf[..len].iter().map(|&f| f as f64).collect();
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(&vals)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::Real { buf, len } => {
                        if copy {
                            check_guards(cx, &buf, len * 8, fort, &sym_name, ty_name, na + 1)?;
                        }
                        let slice = if copy { &buf[NG..NG + len * 8] } else { &buf[..len * 8] };
                        let vals: Vec<f64> = slice.chunks_exact(8).map(|c| f64::from_ne_bytes(c.try_into().unwrap())).collect();
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(&vals)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::Cplx { buf, len } => {
                        if copy {
                            check_guards(cx, &buf, len * 16, fort, &sym_name, ty_name, na + 1)?;
                        }
                        let slice = if copy { &buf[NG..NG + len * 16] } else { &buf[..len * 16] };
                        let vals: Vec<Rcomplex> = slice
                            .chunks_exact(16)
                            .map(|c| Rcomplex {
                                r: f64::from_ne_bytes(c[0..8].try_into().unwrap()),
                                i: f64::from_ne_bytes(c[8..16].try_into().unwrap()),
                            })
                            .collect();
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_copy(&vals)?;
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::FortranStr { buf } => {
                        let end = buf.iter().take(255).position(|&b| b == 0).unwrap_or(buf.len().min(255));
                        let bytes = &buf[..end];
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                                v.set(0, cx.mk_char(bytes, Encoding::Native)?);
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::CStr { ptrs, orig_ptrs, _bufs, orig_strs } => {
                        let mut out_strs: Vec<Vec<u8>> = Vec::with_capacity(ptrs.len());
                        for (i, &p) in ptrs.iter().enumerate() {
                            let bytes = if copy && p == orig_ptrs[i] {
                                let base = &_bufs[i];
                                // Validate under-run and over-run guards before decoding so
                                // an overwritten NUL terminator never reads past the buffer.
                                if base[..NG].iter().any(|&b| b != FILL) {
                                    return Err(cx.error(&format!(
                                        "array under-run in .C(\"{sym_name}\") in character argument {}, element {}",
                                        na + 1,
                                        i + 1
                                    )));
                                }
                                let end = NG + orig_strs[i].len() + 1;
                                if base[end..end + NG].iter().any(|&b| b != FILL) {
                                    let shown_end = base[NG..]
                                        .iter()
                                        .position(|&b| b == 0 || b == FILL)
                                        .unwrap_or(base.len() - NG);
                                    let shown = &base[NG..NG + shown_end];
                                    return Err(cx.error(&format!(
                                        "array over-run in .C(\"{sym_name}\") in character argument {}, element {}\n'{}'->'{}'\n",
                                        na + 1,
                                        i + 1,
                                        String::from_utf8_lossy(&orig_strs[i]),
                                        String::from_utf8_lossy(shown)
                                    )));
                                }
                                let nul = base[NG..end].iter().position(|&b| b == 0).unwrap_or(orig_strs[i].len());
                                base[NG..NG + nul].to_vec()
                            } else {
                                // SAFETY: C's contract: `p` is a NUL-terminated C string.
                                unsafe { CStr::from_ptr(p) }.to_bytes().to_vec()
                            };
                            out_strs.push(bytes);
                        }
                        s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let mut v = cx.alloc_vector::<Char<'_>>(out_strs.len())?;
                                for (i, b) in out_strs.iter().enumerate() {
                                    v.set(i, cx.mk_char(b, Encoding::Native)?);
                                }
                                let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
                                attrs.copy_all(orig.bind(cx));
                                attrs.apply(cx, &mut v)?;
                                Ok(v.finish().into())
                            })
                        })?
                    }
                    MarshaledArg::List { .. } | MarshaledArg::Passthrough(_) => orig,
                };
                res_elts.push(elt);
            }

            let have_names = keep.iter().any(|&i| args.name(cx, i).is_some());
            let name_bytes: Vec<Vec<u8>> = if have_names {
                keep.iter()
                    .map(|&i| args.name(cx, i).map(|n| n.name_bytes().to_vec()).unwrap_or_default())
                    .collect()
            } else {
                Vec::new()
            };
            cx.build(out, |cx| {
                let mut l = cx.alloc_vector::<Ref<'_>>(nargs)?;
                for (i, r) in res_elts.iter().enumerate() {
                    l.set(i, r.bind(cx));
                }
                if have_names {
                    let mut nv = cx.alloc_vector::<Char<'_>>(nargs)?;
                    for (i, b) in name_bytes.iter().enumerate() {
                        nv.set(i, cx.mk_char(b, Encoding::Native)?);
                    }
                    let attrs = cx.cons_tagged(nv.finish().into(), cx.nil(), cx.sym(RSym::Names))?;
                    l.set_attrib(attrs);
                }
                Ok(l.finish().into())
            })
        })();
        // SAFETY: `vmax` was the R_alloc stack's top when the call began, a
        // frame that is still live.
        unsafe { cx.set_vmax(vmax) };
        res
    })
}
