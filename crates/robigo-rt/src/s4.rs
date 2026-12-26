//! S4 runtime support and `objects.c` / `attrib.c` slot & class helpers
//! (`.cache_class`, `.class2`, `setS4Object`, `standardGeneric`,
//! `.isMethodsDispatchOn`, `R_do_slot`, `R_do_slot_assign`, `R_has_slot`,
//! `R_extends`, `R_getClassDef`, `R_set_standardGeneric_ptr`, etc.).
//!
//! All mutable S4 state lives strictly inside [`S4State`], which is a field
//! of `prims::RtState` (an extension of the isolate): no statics or
//! thread-locals.
#![allow(unsafe_code)]

use crate::prims;
use robigo_heap::types::*;
use robigo_rtcore::{
    ArgSlot, ArgValue, Args, BindingValue, Char, ContextId, Cx, Encoding, Global, Lgl, Lookup, Out, RResult, RawArg,
    RawBinding, Ref, Root, Scalar, Scope, Sexp, SlotInit, Sym, View, ctxt,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;

pub type StdGenRustFn = fn(&mut Cx, Root<'_>, Root<'_>, Root<'_>, Out<'_>) -> RResult<()>;

/// Rust callback signature for `R_quick_dispatch` / `R_quick_method_check`.
/// Writes the matched method (or `R_NilValue`) to `out` and returns `Ok(true)`
/// if a non-null method was returned, `Ok(false)` otherwise.
pub type QuickMethodRustFn = fn(&mut Cx, Root<'_>, Root<'_>, Root<'_>, Out<'_>) -> RResult<bool>;

#[derive(Clone, Copy, Debug)]
pub enum StdGenPtr {
    Unset,
    NonGeneric,
    /// Native C dispatch function registered by `methods` via
    /// `R_set_standardGeneric_ptr(val, envir)`: `SEXP (*)(SEXP, SEXP, SEXP)`.
    Native(*const c_void),
    Rust(StdGenRustFn),
}

/// Persisted logical identity of `S4State::std_gen_ptr` (ASLR-safe, no raw
/// function pointers in start images).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, robigo_rtcore::Persist)]
pub enum BuiltinStdGen {
    #[default]
    Unset,
    NonGeneric,
    MethodsTable,
    MethodsList,
    Foreign,
}

#[derive(Clone, Copy, Debug)]
pub enum QuickMethodCheck {
    Unset,
    Native(*const c_void),
    Rust(QuickMethodRustFn),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, robigo_rtcore::Persist)]
pub enum BuiltinQuickCheck {
    #[default]
    Unset,
    MethodsTable,
    MethodsList,
    Foreign,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, robigo_rtcore::Persist)]
pub enum PrimMethodState {
    #[default]
    NoMethods,
    NeedsReset,
    HasMethods,
    Suppressed,
}

#[derive(Default, robigo_rtcore::Persist)]
struct PrimMethodEntry {
    state: PrimMethodState,
    generic: Option<Global>,
    mlist: Option<Global>,
}

struct S4MethodShape {
    code: Global,
    nformals: usize,
    shape: Global,
    slots: [u32; 5],
}

#[derive(Default)]
struct S4MethodShapes(Vec<S4MethodShape>);

#[derive(Clone, Copy, Debug)]
pub struct S4Syms {
    pub dot_data: Sexp,
    pub dot_s3class: Sexp,
    pub dot_xdata: Sexp,
    pub pseudo_null: Sexp,
    pub get_data_part: Sexp,
    pub set_data_part: Sexp,
    pub generic: Sexp,
    pub dot_generic: Sexp,
    pub dot_defined: Sexp,
    pub dot_method: Sexp,
    pub dot_target: Sexp,
    pub dot_methods: Sexp,
    pub class_attr: Sexp,
    pub package_attr: Sexp,
    pub names_attr: Sexp,
    pub virtual_slot: Sexp,
    pub prototype_slot: Sexp,
    pub class_name_slot: Sexp,
    pub contains_slot: Sexp,
    pub select_super_classes: Sexp,
    pub class_env: Sexp,
    pub get_class: Sexp,
    pub get_class_def: Sexp,
    pub is_virtual_class: Sexp,
    pub extends: Sexp,
    pub extends_for_s3: Sexp,
    pub init_method_dispatch: Sexp,
    pub check_at_assignment: Sexp,
    pub deferred_default: Sexp,
    pub internal_slot: Sexp,
}

impl S4Syms {
    pub(crate) fn new(cx: &Cx) -> S4Syms {
        let sym = |n: &[u8]| cx.install(n).expect("robigo: no room for S4 symbols").as_ref().sexp();
        S4Syms {
            dot_data: sym(b".Data"),
            dot_s3class: sym(b".S3Class"),
            dot_xdata: sym(b".xData"),
            pseudo_null: sym(b"\x01NULL\x01"),
            get_data_part: sym(b"getDataPart"),
            set_data_part: sym(b"setDataPart"),
            generic: sym(b"generic"),
            dot_generic: sym(b".Generic"),
            dot_defined: sym(b".defined"),
            dot_method: sym(b".Method"),
            dot_target: sym(b".target"),
            dot_methods: sym(b".Methods"),
            class_attr: sym(b"class"),
            package_attr: sym(b"package"),
            names_attr: sym(b"names"),
            virtual_slot: sym(b"virtual"),
            prototype_slot: sym(b"prototype"),
            class_name_slot: sym(b"className"),
            contains_slot: sym(b"contains"),
            select_super_classes: sym(b".selectSuperClasses"),
            class_env: sym(b".classEnv"),
            get_class: sym(b"getClass"),
            get_class_def: sym(b"getClassDef"),
            is_virtual_class: sym(b"isVirtualClass"),
            extends: sym(b"extends"),
            extends_for_s3: sym(b".extendsForS3"),
            init_method_dispatch: sym(b"initMethodDispatch"),
            check_at_assignment: sym(b"checkAtAssignment"),
            deferred_default: sym(b"__Deferred_Default_Marker__"),
            internal_slot: sym(b"internal"),
        }
    }
}

/// Per-isolate S4 dispatch and class-cache state (`objects.c`, `attrib.c`).
/// Initialized lazily so non-S4 startup pays zero symbol-interning cost.
#[derive(robigo_rtcore::Persist)]
pub struct S4State {
    #[persist(rebuild = "OnceCell::new()")]
    syms: OnceCell<S4Syms>,
    #[persist(rebuild = "Cell::new(StdGenPtr::Unset)")]
    std_gen_ptr: Cell<StdGenPtr>,
    std_gen_kind: Cell<BuiltinStdGen>,
    methods_ns: RefCell<Option<Global>>,
    extends_table: RefCell<Option<Global>>,
    #[persist(rebuild = "Cell::new(QuickMethodCheck::Unset)")]
    quick_method_check: Cell<QuickMethodCheck>,
    quick_check_kind: Cell<BuiltinQuickCheck>,
    allow_prim_methods: Cell<bool>,
    prim_methods: RefCell<Vec<PrimMethodEntry>>,
    #[persist(rebuild = "Default::default()")]
    method_shapes: RefCell<S4MethodShapes>,
}
robigo_rtcore::impl_persist_ext!(S4State, "rt::S4State");

pub fn has_foreign_dispatch_ptrs(cx: &Cx) -> bool {
    let Some(st) = cx.ext::<S4State>() else { return false };
    st.std_gen_kind.get() == BuiltinStdGen::Foreign
        || st.quick_check_kind.get() == BuiltinQuickCheck::Foreign
        || matches!(st.std_gen_ptr.get(), StdGenPtr::Native(_))
        || matches!(st.quick_method_check.get(), QuickMethodCheck::Native(_))
}

pub fn std_gen_kind(cx: &Cx) -> BuiltinStdGen {
    s4(cx).std_gen_kind.get()
}

pub fn quick_check_kind(cx: &Cx) -> BuiltinQuickCheck {
    s4(cx).quick_check_kind.get()
}

pub(crate) fn restore_builtin_non_generic(st: &S4State) {
    if st.std_gen_kind.get() == BuiltinStdGen::NonGeneric {
        st.std_gen_ptr.set(StdGenPtr::NonGeneric);
    }
}

/// Re-install built-in pure-Rust S4 dispatch callbacks on a loaded start image
/// without replacing the already-persisted `methods_ns` root.
pub fn restore_rust_handlers(cx: &Cx, std_gen: Option<StdGenRustFn>, quick: Option<QuickMethodRustFn>) {
    let st = s4(cx);
    if let Some(f) = std_gen {
        st.std_gen_ptr.set(StdGenPtr::Rust(f));
    }
    if let Some(f) = quick {
        st.quick_method_check.set(QuickMethodCheck::Rust(f));
    }
}

impl Default for S4State {
    fn default() -> Self {
        S4State {
            syms: OnceCell::new(),
            std_gen_ptr: Cell::new(StdGenPtr::Unset),
            std_gen_kind: Cell::new(BuiltinStdGen::Unset),
            methods_ns: RefCell::new(None),
            extends_table: RefCell::new(None),
            quick_method_check: Cell::new(QuickMethodCheck::Unset),
            quick_check_kind: Cell::new(BuiltinQuickCheck::Unset),
            allow_prim_methods: Cell::new(true),
            prim_methods: RefCell::new(Vec::new()),
            method_shapes: RefCell::new(S4MethodShapes::default()),
        }
    }
}

fn s4(cx: &Cx) -> &S4State {
    cx.ext::<S4State>().expect("robigo-rt: install() was not called")
}

fn s4_syms(cx: &Cx) -> S4Syms {
    *s4(cx).syms.get_or_init(|| S4Syms::new(cx))
}

fn symref(cx: &Cx, s: Sexp) -> Ref<'_> {
    // SAFETY: symbols are immortal.
    unsafe { Ref::from_sexp(s, cx) }
}

// R: objects.c:isMethodsDispatchOn
pub fn is_methods_dispatch_on(cx: &Cx) -> bool {
    matches!(s4(cx).std_gen_ptr.get(), StdGenPtr::Native(_) | StdGenPtr::Rust(_))
}

// R: objects.c:R_MethodsNamespace
pub fn methods_namespace<'s>(cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
    let ns = s4(cx).methods_ns.borrow().as_ref().map(|g| g.bind(cx).sexp());
    match ns {
        // SAFETY: preserved by `Global` in `S4State`.
        Some(p) => s.root(cx, unsafe { Ref::from_sexp(p, cx) }),
        None => s.root(cx, cx.global_env()),
    }
}

/// `R_set_standardGeneric_ptr(val, envir)`: sets the C dispatch pointer (null
/// clears it to `Unset`) and optionally updates `R_MethodsNamespace`.
/// Returns the previous pointer (null for `Unset` or `NonGeneric`).
// R: objects.c:R_set_standardGeneric_ptr
pub fn set_standard_generic_ptr(cx: &mut Cx, val: *const c_void, envir: Option<Root<'_>>) -> *const c_void {
    let old = match s4(cx).std_gen_ptr.get() {
        StdGenPtr::Native(p) => p,
        StdGenPtr::Unset | StdGenPtr::NonGeneric | StdGenPtr::Rust(_) => std::ptr::null(),
    };
    if val.is_null() {
        s4(cx).std_gen_ptr.set(StdGenPtr::Unset);
        s4(cx).std_gen_kind.set(BuiltinStdGen::Unset);
    } else {
        s4(cx).std_gen_ptr.set(StdGenPtr::Native(val));
        s4(cx).std_gen_kind.set(BuiltinStdGen::Foreign);
    }
    if let Some(env) = envir
        && env.bind(cx).sexptype() != NILSXP
    {
        let g = cx.global(env.bind(cx));
        let prev = s4(cx).methods_ns.borrow_mut().replace(g);
        if let Some(old_g) = prev {
            cx.release_global(old_g);
        }
    }
    old
}

pub fn set_standard_generic_rust(cx: &mut Cx, f: StdGenRustFn, kind: BuiltinStdGen, envir: Option<Root<'_>>) {
    s4(cx).std_gen_ptr.set(StdGenPtr::Rust(f));
    s4(cx).std_gen_kind.set(kind);
    if let Some(env) = envir
        && env.bind(cx).sexptype() != NILSXP
    {
        let g = cx.global(env.bind(cx));
        let prev = s4(cx).methods_ns.borrow_mut().replace(g);
        if let Some(old_g) = prev {
            cx.release_global(old_g);
        }
    }
}

// R: objects.c:R_set_quick_method_check
pub fn set_quick_method_check(cx: &Cx, val: *const c_void) {
    if val.is_null() {
        s4(cx).quick_method_check.set(QuickMethodCheck::Unset);
        s4(cx).quick_check_kind.set(BuiltinQuickCheck::Unset);
    } else {
        s4(cx).quick_method_check.set(QuickMethodCheck::Native(val));
        s4(cx).quick_check_kind.set(BuiltinQuickCheck::Foreign);
    }
}

pub fn set_quick_method_check_rust(cx: &Cx, f: QuickMethodRustFn, kind: BuiltinQuickCheck) {
    s4(cx).quick_method_check.set(QuickMethodCheck::Rust(f));
    s4(cx).quick_check_kind.set(kind);
}

// R: objects.c:R_deferred_default_method
pub fn deferred_default_method(cx: &Cx) -> Sexp {
    s4_syms(cx).deferred_default
}

fn ensure_extends_table<'s>(cx: &mut Cx, s: Scope<'s>) -> RResult<Root<'s>> {
    if let Some(p) = s4(cx).extends_table.borrow().as_ref().map(|g| g.bind(cx).sexp()) {
        // SAFETY: preserved by `Global` in `S4State`.
        return Ok(s.root(cx, unsafe { Ref::from_sexp(p, cx) }));
    }
    let tbl = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.nil(), true, 0)))?;
    let g = cx.global(tbl.bind(cx));
    *s4(cx).extends_table.borrow_mut() = Some(g);
    Ok(tbl)
}

// R: attrib.c:cache_class
pub fn cache_class(cx: &mut Cx, class_name: &[u8], klass: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let tbl = ensure_extends_table(cx, s)?;
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(class_name)?.into())))?;
        if klass.bind(cx).sexptype() == NILSXP {
            cx.remove_var_from_frame(sym, tbl)?;
        } else {
            cx.define_var(sym, klass, tbl)?;
        }
        Ok(())
    })
}

// R: attrib.c:S4_extends
pub fn s4_extends(cx: &mut Cx, klass: Root<'_>, use_tab: bool, out: Out<'_>) -> RResult<()> {
    if !is_methods_dispatch_on(cx) {
        out.set(cx, klass.bind(cx));
        return Ok(());
    }
    cx.scope(|cx, s| {
        let tbl = ensure_extends_table(cx, s)?;
        let class_name: Vec<u8> = {
            let kv = klass.bind(cx);
            let Some(sv) = kv.as_vector::<Char<'_>>().filter(|v| !v.is_empty()) else {
                out.set(cx, kv);
                return Ok(());
            };
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|e| e.to_string())
        }
        .map_err(|e| cx.error(&e))?;
        if use_tab {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&class_name)?.into())))?;
            let found = s.capture(cx, |cx, o| cx.find_var_in_frame3(tbl, sym, true, o))?;
            if found.bind(cx).sexp() != cx.unbound().sexp() {
                out.set(cx, found.bind(cx));
                return Ok(());
            }
        }
        // val <- eval(lang2(.extendsForS3, klass), R_MethodsNamespace)
        let f_sym = s4_syms(cx).extends_for_s3;
        let call_expr = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f_sym), klass.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        let val = s.capture(cx, |cx, o| crate::apply::eval_call(cx, call_expr, ns, o))?;
        cache_class(cx, &class_name, val)?;
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

// R: attrib.c:R_do_data_class (op = 1)
pub fn do_cache_class(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), ".cache_class", 2, false)?;
    robigo_rtbuiltins::util::check1arg(cx, args, call, "class")?;
    let class_name: Vec<u8> = {
        let klass = args.get(cx, 0);
        let Some(sv) = klass.as_vector::<Char<'_>>().filter(|v| !v.is_empty()) else {
            return Err(cx.error("invalid class argument to internal .class_cache"));
        };
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    }
    .map_err(|e| cx.error(&e))?;
    let val = args.root(1);
    cache_class(cx, &class_name, val)?;
    out.set(cx, val.bind(cx));
    Ok(())
}

// R: attrib.c:R_do_data_class (op = 2)
pub fn do_class2(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), ".class2", 1, false)?;
    robigo_rtbuiltins::util::check1arg(cx, args, call, "x")?;
    crate::dispatch::data_class2(cx, args.root(0), out)
}

// R: objects.c:do_S4on, R_isMethodsDispatchOn
pub fn do_s4on(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let old = is_methods_dispatch_on(cx);
    if !args.is_empty() && args.get(cx, 0).len().unwrap_or(0) > 0 {
        let on_off = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 0));
        if on_off == robigo_heap::NA_LOGICAL {
            return Err(cx.error("'onOff' must be TRUE or FALSE"));
        } else if on_off == 0 {
            let _ = set_standard_generic_ptr(cx, std::ptr::null(), None);
            let prev = s4(cx).methods_ns.borrow_mut().take();
            if let Some(g) = prev {
                cx.release_global(g);
            }
        } else if !old {
            cx.warning("R_isMethodsDispatchOn(TRUE) called -- may not work correctly")?;
            cx.scope(|cx, s| {
                let f = s4_syms(cx).init_method_dispatch;
                let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(symref(cx, f))))?;
                let ns = methods_namespace(cx, s);
                let _ = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, ns, o))?;
                Ok(())
            })?;
        }
    }
    cx.build_scalar(out, Lgl(old as i32))
}

// R: attrib.c:R_getS4DataSlot
pub fn get_s4_data_slot(cx: &mut Cx, obj: Root<'_>, ty: u8, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let obj_t = obj.bind(cx).sexptype();
        let value = if obj_t != OBJSXP || ty == OBJSXP {
            let s3class = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b".S3Class").map(|r| s.root(cx, r));
            if s3class.is_none() && ty == OBJSXP {
                out.set(cx, cx.nil());
                return Ok(());
            }
            let target = if obj.bind(cx).maybe_referenced() {
                s.capture(cx, |cx, o| cx.shallow_duplicate(obj, o))?
            } else {
                obj
            };
            let nil = s.root(cx, cx.nil());
            if let Some(s3c) = s3class {
                robigo_rtbuiltins::attrib::set::set_attrib(cx, target, b"class", s3c)?;
                robigo_rtbuiltins::attrib::set::set_attrib(cx, target, b".S3Class", nil)?;
            } else {
                robigo_rtbuiltins::attrib::set::set_attrib(cx, target, b"class", nil)?;
            }
            cx.set_s4_bit(target, false);
            if ty == OBJSXP {
                out.set(cx, target.bind(cx));
                return Ok(());
            }
            target
        } else {
            match robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b".Data") {
                Some(v) => s.root(cx, v),
                None => s.root(cx, cx.nil()),
            }
        };
        let value = if value.bind(cx).sexptype() == NILSXP {
            match robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b".xData") {
                Some(v) => s.root(cx, v),
                None => value,
            }
        } else {
            value
        };
        let vv = value.bind(cx);
        if vv.sexptype() != NILSXP && (ty == ANYSXP || vv.sexptype() == ty) {
            out.set(cx, vv);
        } else {
            out.set(cx, cx.nil());
        }
        Ok(())
    })
}

// R: objects.c:asS4
pub fn as_s4(cx: &mut Cx, obj: Root<'_>, flag: bool, complete: i32, out: Out<'_>) -> RResult<()> {
    if flag == obj.bind(cx).is_s4() {
        out.set(cx, obj.bind(cx));
        return Ok(());
    }
    cx.scope(|cx, s| {
        let target =
            if obj.bind(cx).maybe_shared() { s.capture(cx, |cx, o| cx.shallow_duplicate(obj, o))? } else { obj };
        // Process-shared immutable singletons (NILSXP, SYMSXP, CHARSXP; H5/L6)
        // cannot have their header S4 bit mutated. `methods` calls
        // `asS4(as.name("<UNDEFINED>"), TRUE, 0L)` during `.InitBasicClasses`;
        // leave only that bootstrap prototype untouched and keep the explicit
        // error for other immutable singletons.
        if matches!(target.bind(cx).sexptype(), NILSXP | SYMSXP | CHARSXP) {
            if flag && complete == 0 && target.bind(cx).as_sym().is_some_and(|sym| sym.name_bytes() == b"<UNDEFINED>") {
                out.set(cx, target.bind(cx));
                return Ok(());
            }
            return Err(cx.error("robigo: setting S4 bit on a shared singleton (e.g. NULL) is not supported"));
        }
        if flag {
            cx.set_s4_bit(target, true);
            out.set(cx, target.bind(cx));
            return Ok(());
        }
        if complete != 0 {
            let val = s.capture(cx, |cx, o| get_s4_data_slot(cx, target, ANYSXP, o))?;
            if val.bind(cx).sexptype() != NILSXP && !val.bind(cx).is_s4() {
                out.set(cx, val.bind(cx));
                return Ok(());
            }
            if complete == 1 {
                let cls = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| robigo_rtbuiltins::attrib::data_class(cx, target.bind(cx)))
                })?;
                let cname = cls
                    .bind(cx)
                    .as_vector::<Char<'_>>()
                    .filter(|v| !v.is_empty())
                    .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                    .unwrap_or_default();
                return Err(cx.error(&format!("object of class \"{cname}\" does not correspond to a valid S3 object")));
            }
            out.set(cx, target.bind(cx));
            return Ok(());
        }
        cx.set_s4_bit(target, false);
        out.set(cx, target.bind(cx));
        Ok(())
    })
}

// R: objects.c:do_setS4Object
pub fn do_set_s4_object(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), "setS4Object", 3, true)?;
    let flag = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(1))?;
    if args.get(cx, 1).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'flag' argument"));
    }
    let complete = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))?;
    if complete == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'complete' argument"));
    }
    let obj = args.root(0);
    if flag == obj.bind(cx).is_s4() {
        out.set(cx, obj.bind(cx));
        return Ok(());
    }
    as_s4(cx, obj, flag, complete, out)
}

fn slot_name_sym<'s>(cx: &mut Cx, s: Scope<'s>, name: Root<'_>, allow_charsxp: bool) -> RResult<Root<'s>> {
    let nv = name.bind(cx);
    match nv.sexptype() {
        SYMSXP => Ok(s.root(cx, nv)),
        STRSXP => {
            let Some(sv) = nv.as_vector::<Char<'_>>().filter(|v| v.len() == 1) else {
                return Err(cx.error("invalid type or length for slot name"));
            };
            let c = sv.get(0);
            if c.as_ref().sexp() != cx.na_string().as_ref().sexp()
                && !c.bytes().is_empty()
                && c.is_ascii()
                && c.enc() != Encoding::Bytes
            {
                if let Some(sym) = cx.find_symbol(c.bytes()) {
                    return Ok(s.root(cx, sym.as_ref()));
                }
            }
            let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|e| e.to_string());
            let b = b.map_err(|e| cx.error(&e))?;
            if b.is_empty() {
                return Err(cx.error("attempt to use zero-length variable name"));
            }
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&b)?.into())))
        }
        CHARSXP if allow_charsxp => {
            let c = nv.as_char().unwrap();
            if c.as_ref().sexp() != cx.na_string().as_ref().sexp()
                && !c.bytes().is_empty()
                && c.is_ascii()
                && c.enc() != Encoding::Bytes
            {
                if let Some(sym) = cx.find_symbol(c.bytes()) {
                    return Ok(s.root(cx, sym.as_ref()));
                }
            }
            let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|e| e.to_string());
            let b = b.map_err(|e| cx.error(&e))?;
            if b.is_empty() {
                return Err(cx.error("attempt to use zero-length variable name"));
            }
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&b)?.into())))
        }
        _ => Err(cx.error("invalid type or length for slot name")),
    }
}

#[inline(always)]
fn slot_name_sym_fast(cx: &Cx, name: Ref<'_>) -> Option<Sexp> {
    match name.sexptype() {
        SYMSXP => Some(name.sexp()),
        STRSXP => name
            .as_vector::<Char<'_>>()
            .filter(|v| v.len() == 1)
            .map(|v| v.get(0))
            .filter(|c| {
                c.as_ref().sexp() != cx.na_string().as_ref().sexp()
                    && !c.bytes().is_empty()
                    && c.is_ascii()
                    && c.enc() != Encoding::Bytes
            })
            .and_then(|c| cx.find_symbol(c.bytes()).map(|sym| sym.as_ref().sexp())),
        _ => None,
    }
}

// R: attrib.c:R_has_slot
pub fn has_slot(cx: &mut Cx, obj: Root<'_>, name: Root<'_>) -> RResult<bool> {
    #[cold]
    #[inline(never)]
    fn slow(cx: &mut Cx, obj: Root<'_>, name: Root<'_>) -> RResult<bool> {
        cx.scope(|cx, s| {
            let sym = slot_name_sym(cx, s, name, false)?;
            let sym_sexp = sym.bind(cx).sexp();
            if sym_sexp == s4_syms(cx).dot_data && obj.bind(cx).sexptype() != OBJSXP {
                return Ok(true);
            }
            let found = robigo_rtbuiltins::attrib::attrs(obj.bind(cx)).any(|a| a.tag.as_ref().sexp() == sym_sexp);
            Ok(found)
        })
    }

    if let Some(sym_sexp) = slot_name_sym_fast(cx, name.bind(cx)) {
        if sym_sexp == s4_syms(cx).dot_data && obj.bind(cx).sexptype() != OBJSXP {
            return Ok(true);
        }
        return Ok(robigo_rtbuiltins::attrib::attrs(obj.bind(cx)).any(|a| a.tag.as_ref().sexp() == sym_sexp));
    }
    slow(cx, obj, name)
}

fn data_part(cx: &mut Cx, obj: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s4_syms(cx).get_data_part;
        let lang =
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), obj.bind(cx), cx.logical_value(1))))?;
        let ns = methods_namespace(cx, s);
        let val = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, ns, o))?;
        cx.set_s4_bit(val, false);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

fn set_data_part(cx: &mut Cx, obj: Root<'_>, rhs: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s4_syms(cx).set_data_part;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), obj.bind(cx), rhs.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        let val = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, ns, o))?;
        cx.set_s4_bit(val, true);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

// R: attrib.c:R_do_slot
pub fn do_slot(cx: &mut Cx, obj: Root<'_>, name: Root<'_>, out: Out<'_>) -> RResult<()> {
    #[cold]
    #[inline(never)]
    fn slow(cx: &mut Cx, obj: Root<'_>, name: Root<'_>, out: Out<'_>) -> RResult<()> {
        cx.scope(|cx, s| {
            let sym = slot_name_sym(cx, s, name, false)?;
            let syms = s4_syms(cx);
            let sym_sexp = sym.bind(cx).sexp();
            if sym_sexp == syms.dot_data {
                return data_part(cx, obj, out);
            }
            let val = robigo_rtbuiltins::attrib::attrs(obj.bind(cx))
                .find(|a| a.tag.as_ref().sexp() == sym_sexp)
                .map(|a| a.value);
            match val {
                None => {
                    if sym_sexp == syms.dot_s3class {
                        return cx.build(out, |cx| robigo_rtbuiltins::attrib::data_class(cx, obj.bind(cx)));
                    }
                    if sym_sexp == syms.names_attr && obj.bind(cx).sexptype() == VECSXP {
                        out.set(cx, cx.nil());
                        return Ok(());
                    }
                    let sname = String::from_utf8_lossy(sym.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
                    let cls = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class");
                    let Some(cls) = cls else {
                        let tname = robigo_rtbuiltins::util::type2char(obj.bind(cx).sexptype());
                        return Err(
                            cx.error(&format!("cannot get a slot (\"{sname}\") from an object of type \"{tname}\""))
                        );
                    };
                    let cname = cls
                        .as_vector::<Char<'_>>()
                        .filter(|v| !v.is_empty())
                        .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                        .unwrap_or_default();
                    Err(cx.error(&format!("no slot of name \"{sname}\" for this object of class \"{cname}\"")))
                }
                Some(v) => {
                    if v.sexp() == syms.pseudo_null {
                        out.set(cx, cx.nil());
                    } else {
                        out.set(cx, v);
                    }
                    Ok(())
                }
            }
        })
    }

    let syms = s4_syms(cx);
    if let Some(sym_sexp) = slot_name_sym_fast(cx, name.bind(cx))
        && sym_sexp != syms.dot_data
    {
        if let Some(a) = robigo_rtbuiltins::attrib::attrs(obj.bind(cx)).find(|a| a.tag.as_ref().sexp() == sym_sexp) {
            let v = a.value;
            if v.sexp() == syms.pseudo_null {
                out.set(cx, cx.nil());
            } else {
                out.set(cx, v);
            }
            return Ok(());
        }
        if sym_sexp == syms.names_attr && obj.bind(cx).sexptype() == VECSXP {
            out.set(cx, cx.nil());
            return Ok(());
        }
    }
    slow(cx, obj, name, out)
}

// R: attrib.c:R_do_slot_assign
pub fn do_slot_assign(cx: &mut Cx, obj: Root<'_>, name: Root<'_>, value: Root<'_>, out: Out<'_>) -> RResult<()> {
    if obj.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("attempt to set slot on NULL object"));
    }
    cx.scope(|cx, s| {
        let sym = slot_name_sym(cx, s, name, true)?;
        let syms = s4_syms(cx);
        if sym.bind(cx).sexp() == syms.dot_data {
            return set_data_part(cx, obj, value, out);
        }
        let store_val =
            if value.bind(cx).sexptype() == NILSXP { s.root(cx, symref(cx, syms.pseudo_null)) } else { value };
        cx.install_attrib(obj, sym, store_val)?;
        out.set(cx, obj.bind(cx));
        Ok(())
    })
}

// R: attrib.c:check_slot_assign
pub fn check_slot_assign(cx: &mut Cx, obj: Root<'_>, input: Root<'_>, value: Root<'_>, env: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let value_class =
            s.capture(cx, |cx, o| cx.build(o, |cx| robigo_rtbuiltins::attrib::data_class(cx, value.bind(cx))))?;
        let obj_class =
            s.capture(cx, |cx, o| cx.build(o, |cx| robigo_rtbuiltins::attrib::data_class(cx, obj.bind(cx))))?;
        let syms = s4_syms(cx);
        let ns = methods_namespace(cx, s);
        if !is_methods_dispatch_on(cx) {
            let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(symref(cx, syms.init_method_dispatch))))?;
            let _ = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, ns, o))?;
        }
        let f_sym = s.root(cx, symref(cx, syms.check_at_assignment));
        let check_at = s.capture(cx, |cx, o| cx.find_fun3(f_sym, ns, None, o))?;
        let call_expr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let c3 = cx.cons(value_class.bind(cx), cx.nil())?;
                let c2 = cx.cons(input.bind(cx), c3)?;
                let c1 = cx.cons(obj_class.bind(cx), c2)?;
                cx.lcons(check_at.bind(cx), c1)
            })
        })?;
        let _ = s.capture(cx, |cx, o| crate::apply::eval_call(cx, call_expr, env, o))?;
        Ok(())
    })
}

// R: objects.c:get_this_generic
fn get_this_generic<'s>(cx: &mut Cx, s: Scope<'s>, args: Args<'_>) -> Root<'s> {
    if args.len() >= 2 {
        return s.root(cx, args.get(cx, 1));
    }
    let fname = args.get(cx, 0).as_vector::<Char<'_>>().unwrap().get(0);
    let fname_sexp = fname.as_ref().sexp();
    let fname_bytes = fname.bytes();
    let gen_sym = s4_syms(cx).generic;
    let mut cptr = Some(cx.global_context());
    while let Some(c) = cptr {
        if (c.callflag() & ctxt::FUNCTION) != 0 {
            let cf = c.callfun();
            if cf.is_object()
                && let Some(g) = robigo_rtbuiltins::attrib::attrs(cf).find(|a| a.tag.as_ref().sexp() == gen_sym)
                && let Some(sv) = g.value.as_vector::<Char<'_>>().filter(|v| !v.is_empty())
            {
                let g0 = sv.get(0);
                if g0.as_ref().sexp() == fname_sexp || g0.bytes() == fname_bytes {
                    return s.root(cx, cf);
                }
            }
        }
        cptr = c.next();
    }
    s.root(cx, cx.nil())
}

// R: objects.c:dispatchNonGeneric
fn dispatch_non_generic(cx: &mut Cx, name: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let cname = name
            .bind(cx)
            .as_vector::<Char<'_>>()
            .and_then(|v| (!v.is_empty()).then(|| v.get(0)))
            .map(|c| {
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                    .map(|b| b.into_owned())
                    .map_err(|e| e.to_string())
            })
            .unwrap_or_else(|| Ok(Vec::new()))
            .map_err(|e| cx.error(&e))?;
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&cname)?.into())))?;
        let base = s.root(cx, cx.base_env());
        let fun = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, true, o))?;
        if fun.bind(cx).sexp() == cx.unbound().sexp() {
            return Err(cx.error(&format!(
                "unable to find a non-generic version of function \"{}\"",
                String::from_utf8_lossy(&cname)
            )));
        }
        // Find matching CTXT_FUNCTION whose cloenv == env.
        let env_sexp = env.bind(cx).sexp();
        let mut cptr = Some(cx.global_context());
        let mut found_call_and_parent: Option<(Sexp, Sexp)> = None;
        while let Some(c) = cptr {
            if c.callflag() == ctxt::TOPLEVEL {
                break;
            }
            if (c.callflag() & ctxt::FUNCTION) != 0 && c.cloenv().sexp() == env_sexp {
                found_call_and_parent = Some((c.call().sexp(), c.sysparent().sexp()));
                break;
            }
            cptr = c.next();
        }
        let (orig_call, sysparent) = match found_call_and_parent {
            Some(pair) => pair,
            None => (cx.nil().sexp(), cx.global_env().sexp()),
        };
        // SAFETY: call and sysparent of a live context record.
        let orig_call = s.root(cx, unsafe { Ref::from_sexp(orig_call, cx) });
        // SAFETY: as above.
        let sysparent = s.root(cx, unsafe { Ref::from_sexp(sysparent, cx) });
        let e = s.capture(cx, |cx, o| cx.shallow_duplicate(orig_call, o))?;
        if !matches!(e.bind(cx).sexptype(), LANGSXP | LISTSXP) {
            return Err(cx.error("bad value"));
        }
        cx.set_car(e, fun);
        crate::apply::eval_call(cx, e, sysparent, out)
    })
}

// R: objects.c:do_standardGeneric
pub fn do_standard_generic(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rtbuiltins::util::check1arg(cx, args, call, "f")?;
    if matches!(s4(cx).std_gen_ptr.get(), StdGenPtr::Unset) {
        cx.warning_call(Some(call), "'standardGeneric' called without 'methods' dispatch enabled (will be ignored)")?;
        s4(cx).std_gen_ptr.set(StdGenPtr::NonGeneric);
        s4(cx).std_gen_kind.set(BuiltinStdGen::NonGeneric);
    }
    let ptr = s4(cx).std_gen_ptr.get();
    if args.is_empty() {
        return Err(cx.error_call(Some(call), "argument to 'standardGeneric' must be a non-empty character string"));
    }
    let arg_ok = args.get(cx, 0).as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty() && !v.get(0).bytes().is_empty());
    if !arg_ok {
        return Err(cx.error_call(Some(call), "argument to 'standardGeneric' must be a non-empty character string"));
    }
    cx.scope(|cx, s| {
        let arg = args.root(0);
        let fdef = get_this_generic(cx, s, args);
        if fdef.bind(cx).sexptype() == NILSXP {
            let fname = {
                let c = arg.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            };
            return Err(cx.error(&format!(
                "call to standardGeneric(\"{fname}\") apparently not from the body of that generic function"
            )));
        }
        match ptr {
            StdGenPtr::Unset | StdGenPtr::NonGeneric => dispatch_non_generic(cx, arg, env, out),
            StdGenPtr::Rust(f) => f(cx, arg, env, fdef, out),
            StdGenPtr::Native(f) => {
                let a = [
                    arg.bind(cx).sexp().as_ptr() as usize,
                    env.bind(cx).sexp().as_ptr() as usize,
                    fdef.bind(cx).sexp().as_ptr() as usize,
                ];
                // SAFETY: `f` is `R_stdGen_ptr_t` (`SEXP (*)(SEXP, SEXP, SEXP)`)
                // registered by `methods` via `R_set_standardGeneric_ptr`.
                let res = unsafe { cx.call_native6(f, a, 0b111, robigo_rtcore::Ret6::Word) }?;
                let w = match res {
                    robigo_rtcore::Native6::Word(w) => w,
                    _ => unreachable!(),
                };
                // SAFETY: returned SEXP from `R_standardGeneric`.
                let sexp = unsafe { Sexp::from_ptr(w as *mut u8) };
                if sexp.is_null() {
                    out.set(cx, cx.nil());
                } else {
                    // SAFETY: live SEXP of this isolate.
                    out.set(cx, unsafe { Ref::from_sexp(sexp, cx) });
                }
                Ok(())
            }
        }
    })
}

// R: objects.c:R_getClassDef_R
pub fn get_class_def_r(cx: &mut Cx, what: Root<'_>, out: Out<'_>) -> RResult<()> {
    if !is_methods_dispatch_on(cx) {
        return Err(cx.error("'methods' package not yet loaded"));
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).get_class_def;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f), what.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        crate::apply::eval_call(cx, lang, ns, out)
    })
}

// R: objects.c:R_getClassDef
pub fn get_class_def(cx: &mut Cx, what: &[u8], out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let s_what = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, cx.mk_char(what, Encoding::Native)?);
                Ok(v.finish().into())
            })
        })?;
        get_class_def_r(cx, s_what, out)
    })
}

// R: objects.c:R_do_MAKE_CLASS
pub fn do_make_class(cx: &mut Cx, what: &[u8], out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s4_syms(cx).get_class;
        let s_what = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, cx.mk_char(what, Encoding::Native)?);
                Ok(v.finish().into())
            })
        })?;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f), s_what.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        crate::apply::eval_call(cx, lang, ns, out)
    })
}

// R: objects.c:R_isVirtualClass
pub fn is_virtual_class(cx: &mut Cx, class_def: Root<'_>, env: Root<'_>) -> RResult<bool> {
    if !is_methods_dispatch_on(cx) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).is_virtual_class;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f), class_def.bind(cx))))?;
        let e = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, env, o))?;
        Ok(robigo_rtbuiltins::util::as_logical(cx, e.bind(cx)) == 1)
    })
}

// R: objects.c:R_extends
pub fn extends(cx: &mut Cx, class1: Root<'_>, class2: Root<'_>, env: Root<'_>) -> RResult<bool> {
    if !is_methods_dispatch_on(cx) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).extends;
        let lang =
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), class1.bind(cx), class2.bind(cx))))?;
        let e = s.capture(cx, |cx, o| crate::apply::eval_call(cx, lang, env, o))?;
        Ok(robigo_rtbuiltins::util::as_logical(cx, e.bind(cx)) == 1)
    })
}

// R: objects.c:R_do_new_object
pub fn do_new_object(cx: &mut Cx, class_def: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let syms = s4_syms(cx);
        let s_virtual = s.root(cx, symref(cx, syms.virtual_slot));
        let s_class_name = s.root(cx, symref(cx, syms.class_name_slot));
        let s_prototype = s.root(cx, symref(cx, syms.prototype_slot));
        let v = s.capture(cx, |cx, o| do_slot(cx, class_def, s_virtual, o))?;
        if robigo_rtbuiltins::util::as_logical(cx, v.bind(cx)) != 0 {
            let cn = s.capture(cx, |cx, o| do_slot(cx, class_def, s_class_name, o))?;
            let cname = cn
                .bind(cx)
                .as_vector::<Char<'_>>()
                .filter(|v| !v.is_empty())
                .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                .unwrap_or_default();
            return Err(cx.error(&format!("trying to generate an object from a virtual class (\"{cname}\")")));
        }
        let e = s.capture(cx, |cx, o| do_slot(cx, class_def, s_class_name, o))?;
        let proto = s.capture(cx, |cx, o| do_slot(cx, class_def, s_prototype, o))?;
        let value = s.capture(cx, |cx, o| cx.duplicate(proto, o))?;
        let vt = value.bind(cx).sexptype();
        let xdata_type = matches!(vt, ENVSXP | SYMSXP | EXTPTRSXP);
        let has_pkg = robigo_rtbuiltins::attrib::get_value(e.bind(cx), b"package").is_some();
        if (vt == OBJSXP || has_pkg) && !xdata_type {
            robigo_rtbuiltins::attrib::set::set_attrib(cx, value, b"class", e)?;
            cx.set_s4_bit(value, true);
        }
        out.set(cx, value.bind(cx));
        Ok(())
    })
}

// R: eval.c:R_execMethod
pub fn exec_method(cx: &mut Cx, op: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    const S4_METHOD_SHAPES: usize = 16;
    const FILL_GENERIC: u32 = 2;

    fn s4_generic_promargs(cx: &mut Cx, _id: ContextId, data: usize, out: Out<'_>) -> RResult<()> {
        let g = ContextId::from_ptr(data as *mut robigo_rtcore::Context)
            .expect("robigo: an S4 method's generic context record");
        cx.materialize_promargs(g)?;
        let l = cx.context(g).and_then(|r| r.promargs()).expect("robigo: an S4 method whose generic record is gone");
        out.set(cx, l);
        Ok(())
    }

    fn s4_method_shape<'s>(
        cx: &mut Cx,
        s: Scope<'s>,
        code_shape: Root<'_>,
        nformals: usize,
    ) -> RResult<(Root<'s>, [u32; 5])> {
        {
            let memo = s4(cx).method_shapes.borrow();
            let c = code_shape.bind(cx).sexp();
            if let Some(e) = memo.0.iter().find(|e| e.code.bind(cx).sexp() == c && e.nformals == nformals) {
                return Ok((s.root(cx, e.shape.bind(cx)), e.slots));
            }
        }
        let sy = s4_syms(cx);
        let dot_syms = [sy.dot_defined, sy.dot_method, sy.dot_target, sy.dot_generic, sy.dot_methods];
        let mut names: Vec<Sexp> = match code_shape.bind(cx).as_vector::<Ref<'_>>() {
            Some(v) => (0..v.len()).map(|i| v.get(i).sexp()).collect(),
            None => Vec::new(),
        };
        let mut slots = [0u32; 5];
        for (k, &v) in dot_syms.iter().enumerate() {
            match names.iter().position(|&x| x == v) {
                Some(i) => slots[k] = i as u32,
                None => {
                    slots[k] = names.len() as u32;
                    names.push(v);
                }
            }
        }
        let shape_r = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let syms: Vec<Sym<'_>> = names.iter().map(|&x| symref(cx, x).as_sym().unwrap()).collect();
                cx.new_shape(&syms)
            })
        })?;
        let entry =
            S4MethodShape { code: cx.global(code_shape.bind(cx)), nformals, shape: cx.global(shape_r.bind(cx)), slots };
        let evicted = {
            let mut memo = s4(cx).method_shapes.borrow_mut();
            memo.0.insert(0, entry);
            (memo.0.len() > S4_METHOD_SHAPES).then(|| memo.0.pop()).flatten()
        };
        if let Some(old) = evicted {
            cx.release_global(old.code);
            cx.release_global(old.shape);
        }
        Ok((shape_r, slots))
    }

    #[cold]
    #[inline(never)]
    fn set_closure_srcref(cx: &mut Cx, op: Root<'_>) {
        let op_ref = op.bind(cx);
        let op_sr = if robigo_rtbuiltins::attrib::has_attrib(op_ref) {
            robigo_rtbuiltins::attrib::get_value(op_ref, b"srcref").unwrap_or_else(|| cx.nil())
        } else {
            cx.nil()
        };
        cx.set_srcref(op_sr);
    }

    #[cold]
    #[inline(never)]
    fn debug_should_enter(cx: &Cx, op: Root<'_>, rho: Root<'_>) -> bool {
        let f = op.bind(cx);
        (f.rdebug() && cx.debugging_state())
            || f.rstep()
            || (rho.bind(cx).rdebug() && cx.browser_last_command() == b's')
    }

    #[cold]
    #[inline(never)]
    fn exec_method_ref(cx: &mut Cx, op: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
        cx.scope(|cx, s| {
            let View::Closure(c) = op.bind(cx).view() else {
                return Err(cx.error("attempt to apply non-function"));
            };
            let cloenv = s.root(cx, c.env());
            let formals = s.root(cx, c.formals());
            let body = s.root(cx, c.body());
            let newrho = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cloenv.bind(cx), false, 0)))?;
            let mut cur = (formals.bind(cx).sexptype() != NILSXP).then_some(formals);
            while let Some(cell_r) = cur {
                let (sym_r, deflt_r, next_r) = {
                    let Some(c) = cell_r.bind(cx).as_cons() else {
                        return Err(cx.error("malformed formals in a method closure"));
                    };
                    let t = c.tag();
                    let d = c.car();
                    let n = c.cdr();
                    (s.root(cx, t), s.root(cx, d), (n.sexptype() != NILSXP).then(|| s.root(cx, n)))
                };
                let loc = s.out(cx);
                let loc_r = loc.root();
                if !cx.find_var_loc_in_frame(rho, sym_r, loc)? {
                    let name = sym_r
                        .bind(cx)
                        .as_sym()
                        .map(|sym| String::from_utf8_lossy(sym.name_bytes()).into_owned())
                        .unwrap_or_default();
                    return Err(
                        cx.error(&format!("could not find symbol \"{name}\" in environment of the generic function"))
                    );
                }
                let missing = match rho.bind(cx).view() {
                    View::Env(e) => match sym_r.bind(cx).as_sym().map(|sy| cx.frame_binding(e, sy)) {
                        Some(Lookup::Bound(b)) => b.missing(cx),
                        _ => 0,
                    },
                    _ => 0,
                };
                let _ = loc_r;
                let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym_r, false, o))?;
                if missing != 0
                    && let View::Promise(pr) = val.bind(cx).view()
                    && pr.env().sexp() == rho.bind(cx).sexp()
                {
                    let p = val.bind(cx).sexp();
                    let nr_sexp = newrho.bind(cx).sexp();
                    let df_sexp = deflt_r.bind(cx).sexp();
                    // SAFETY: live PROMSXP, updating PRENV and PRCODE with barrier as in R_execMethod.
                    unsafe {
                        p.set_tag(nr_sexp);
                        p.set_cdr(df_sexp);
                    }
                }
                cx.define_var(sym_r, val, newrho)?;
                if missing != 0 {
                    let nloc = s.out(cx);
                    let nloc_r = nloc.root();
                    if cx.find_var_loc_in_frame(newrho, sym_r, nloc)? {
                        let nc = nloc_r.bind(cx).sexp();
                        // SAFETY: live binding cell in `newrho`.
                        unsafe { nc.set_gp((nc.gp() & !robigo_heap::gp::cell::MISSING) | missing) };
                    }
                }
                cur = next_r;
            }
            let sy = s4_syms(cx);
            for sym_sexp in [sy.dot_defined, sy.dot_method, sy.dot_target] {
                let sym = s.root(cx, symref(cx, sym_sexp));
                let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym, false, o))?;
                if val.bind(cx).sexp() != cx.unbound().sexp() {
                    cx.define_var(sym, val, newrho)?;
                }
            }
            for sym_sexp in [sy.dot_generic, sy.dot_methods] {
                let sym = s.root(cx, symref(cx, sym_sexp));
                let val = s.capture(cx, |cx, o| cx.find_var(sym, rho, o))?;
                if val.bind(cx).sexp() != cx.unbound().sexp() {
                    cx.define_var(sym, val, newrho)?;
                }
            }
            let cptr_id = {
                let mut cptr = cx.global_context();
                while cptr.callflag() & ctxt::FUNCTION == 0
                    && let Some(next) = cptr.next()
                {
                    cptr = next;
                }
                cptr.id()
            };
            cx.materialize_promargs(cptr_id)?;
            let (call_r, sysparent_r, promargs_r) = {
                let cptr = cx.context(cptr_id).expect("robigo: R_execMethod context");
                (
                    s.root(cx, cptr.call()),
                    s.root(cx, cptr.sysparent()),
                    s.root(cx, cptr.promargs().unwrap_or_else(|| cx.nil())),
                )
            };
            let spec = robigo_rtcore::FunctionContext {
                callflag: ctxt::RETURN,
                call: call_r,
                cloenv: newrho,
                sysparent: sysparent_r,
                callfun: op,
                promargs: robigo_rtcore::Promargs::Filled(promargs_r),
            };
            let mut on_exit = |cx: &mut Cx, expr: Root<'_>, env: Root<'_>| -> RResult<()> {
                cx.scope(|cx, s| crate::eval::eval(cx, expr, env, s.out(cx)))
            };
            let res_r = out.root();
            let r =
                cx.function_context(&spec, out, &mut on_exit, |cx, _id, out| crate::eval::eval(cx, body, newrho, out));
            if let Err(e) = r {
                if cx.exit_info(&e).kind == robigo_rtcore::ExitKind::Exec {
                    cx.resolve_exit(e, None);
                    cx.cleanup_envir(newrho, None);
                    return Err(cx.error("'Exec' and 'Tailcall' are not supported in methods yet"));
                }
                cx.cleanup_envir(newrho, None);
                return Err(e);
            }
            cx.cleanup_envir(newrho, Some(res_r));
            Ok(())
        })
    }

    if op.bind(cx).sexptype() != CLOSXP {
        return Err(cx.error("attempt to apply non-function"));
    }
    if prims::state(cx).ref_eval.get() {
        return exec_method_ref(cx, op, rho, out);
    }

    cx.note_effect();
    cx.safepoint(robigo_heap::Safepoint::Entry)?;

    cx.scope(|cx, s| {
        let (cloenv, formals) = match op.bind(cx).view() {
            View::Closure(c) => (s.root(cx, c.env()), s.root(cx, c.formals())),
            _ => return Err(cx.error("attempt to apply non-function")),
        };

        // Locate the enclosing generic function context and check whether `rho`
        // is an active slot frame (whose slots may be safely aliased).
        let (cptr_id, rho_is_live_slot) = {
            let rho_sexp = rho.bind(cx).sexp();
            let mut cptr = cx.global_context();
            while cptr.callflag() & ctxt::FUNCTION == 0
                && let Some(next) = cptr.next()
            {
                cptr = next;
            }
            let cptr_id = cptr.id();
            let mut live_slot = false;
            if cx.slot_frame_shape(rho.bind(cx)).is_some() {
                let mut walk = Some(cptr);
                while let Some(c) = walk {
                    if (c.callflag() & ctxt::FUNCTION) != 0 && c.cloenv().sexp() == rho_sexp {
                        live_slot = true;
                        break;
                    }
                    walk = c.next();
                }
            }
            (cptr_id, live_slot)
        };

        // Copy formal bindings from `rho` into slot initializers for `newrho`,
        // keeping forced/delayed slot representations intact without demoting
        // `rho`'s slots to cell-backed bindings.
        let mut seen_formals: crate::args::Buf<Sexp> = crate::args::Buf::new();
        let mut inits: crate::args::Buf<SlotInit<'_>> = crate::args::Buf::new();
        let mut prom_fixups: Vec<(Root<'_>, Root<'_>)> = Vec::new();
        let mut aliases = 0usize;

        let mut cur = (formals.bind(cx).sexptype() != NILSXP).then_some(formals);
        while let Some(cell_r) = cur {
            let (sym_r, sym_sexp, deflt_r, next_r) = {
                let Some(c) = cell_r.bind(cx).as_cons() else {
                    return Err(cx.error("malformed formals in a method closure"));
                };
                let t = c.tag();
                if t.sexptype() != SYMSXP {
                    return Err(cx.error("malformed formals in a method closure"));
                }
                let d = c.car();
                let n = c.cdr();
                (s.root(cx, t), t.sexp(), s.root(cx, d), (n.sexptype() != NILSXP).then(|| s.root(cx, n)))
            };
            if seen_formals.as_slice().contains(&sym_sexp) {
                cur = next_r;
                continue;
            }
            seen_formals.push(sym_sexp);

            let rho_sexp = rho.bind(cx).sexp();
            // SAFETY: `rho` is rooted and `sym_sexp` is an immortal symbol; any
            // returned `Sexp` is rooted in `s` before the next allocation.
            let init_opt: Option<SlotInit<'_>> = unsafe {
                match cx.frame_arg_raw(rho_sexp, sym_sexp) {
                    RawArg::Unbound => {
                        let name = String::from_utf8_lossy(sym_r.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
                        return Err(cx.error(&format!(
                            "could not find symbol \"{name}\" in environment of the generic function"
                        )));
                    }
                    RawArg::Bound { missing, active: false, value } => match value {
                        ArgValue::Obj(val) => {
                            let val_r = s.root(cx, Ref::from_sexp(val, cx));
                            if missing != 0 && val.typ() == PROMSXP && val.tag() == rho_sexp {
                                prom_fixups.push((val_r, deflt_r));
                            }
                            Some(SlotInit::Bound { value: val_r, missing })
                        }
                        ArgValue::Scalar => match cx.var_lookup_raw(sym_sexp, rho_sexp) {
                            RawBinding::Scalar(sc) => {
                                let boxed = match sc {
                                    Scalar::Real(v) => s.capture(cx, |cx, o| cx.build_scalar(o, v))?,
                                    Scalar::Int(v) => s.capture(cx, |cx, o| cx.build_scalar(o, v))?,
                                    Scalar::Lgl(v) => s.capture(cx, |cx, o| cx.build_scalar(o, v))?,
                                };
                                Some(SlotInit::Bound { value: boxed, missing })
                            }
                            _ => None,
                        },
                        ArgValue::Forced { expr } if missing == 0 => {
                            let val_sexp = match cx.var_lookup_raw(sym_sexp, rho_sexp) {
                                RawBinding::Forced(v) => Some(v),
                                RawBinding::Thunk(loc) => match cx.arg_slot_raw(loc.frame(), loc.index()) {
                                    Some(ArgSlot::Forced { value, .. }) => Some(value),
                                    _ => None,
                                },
                                _ => None,
                            };
                            val_sexp.map(|v| SlotInit::Forced {
                                expr: s.root(cx, Ref::from_sexp(expr, cx)),
                                value: s.root(cx, Ref::from_sexp(v, cx)),
                            })
                        }
                        ArgValue::Delayed { env, .. } if missing != 0 && env == rho_sexp => {
                            Some(SlotInit::Default(deflt_r))
                        }
                        ArgValue::Delayed { .. } if missing == 0 && rho_is_live_slot => {
                            match cx.var_lookup_raw(sym_sexp, rho_sexp) {
                                RawBinding::Thunk(loc) => {
                                    aliases += 1;
                                    let target_frame = s.root(cx, Ref::from_sexp(loc.frame(), cx));
                                    Some(SlotInit::Alias { frame: target_frame, index: loc.index() })
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    },
                    RawArg::Bound { active: true, .. } | RawArg::Special | RawArg::Base => None,
                }
            };

            let init = match init_opt {
                Some(i) => i,
                None => {
                    let loc = s.out(cx);
                    let loc_r = loc.root();
                    if !cx.find_var_loc_in_frame(rho, sym_r, loc)? {
                        let name = String::from_utf8_lossy(sym_r.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
                        return Err(cx.error(&format!(
                            "could not find symbol \"{name}\" in environment of the generic function"
                        )));
                    }
                    let missing = match rho.bind(cx).view() {
                        View::Env(e) => match cx.frame_binding(e, sym_r.bind(cx).as_sym().unwrap()) {
                            Lookup::Bound(b) => b.missing(cx),
                            _ => 0,
                        },
                        _ => 0,
                    };
                    let _ = loc_r;
                    let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym_r, false, o))?;
                    if missing != 0
                        && let View::Promise(pr) = val.bind(cx).view()
                        && pr.env().sexp() == rho.bind(cx).sexp()
                    {
                        prom_fixups.push((val, deflt_r));
                    }
                    SlotInit::Bound { value: val, missing }
                }
            };
            inits.push(init);
            cur = next_r;
        }
        let nf = inits.len();

        if aliases > 0 {
            cx.reserve_alias_promises(aliases)?;
        }

        // Read the 5 special dispatch variables from `rho` before creating `newrho`:
        // .defined, .Method, .target from `rho`'s frame; .Generic, .Methods via `findVar`.
        let sy = s4_syms(cx);
        let dot_syms = [sy.dot_defined, sy.dot_method, sy.dot_target, sy.dot_generic, sy.dot_methods];
        let mut dot_vals: [Option<Root<'_>>; 5] = [None; 5];
        let unbound_sexp = cx.unbound().sexp();
        for (k, &sym_sexp) in dot_syms.iter().enumerate() {
            let fast = if let View::Env(rho_env) = rho.bind(cx).view() {
                let sym = symref(cx, sym_sexp).as_sym().unwrap();
                let lookup = if k < 3 { cx.frame_binding(rho_env, sym) } else { cx.var_binding(sym, rho_env) };
                match lookup {
                    Lookup::Unbound => Some(None),
                    Lookup::Bound(b) => match b.get(cx) {
                        BindingValue::Value(v) => Some((v.sexp() != unbound_sexp).then(|| s.root(cx, v))),
                        _ => None,
                    },
                    Lookup::Special => None,
                }
            } else {
                None
            };
            dot_vals[k] = match fast {
                Some(v) => v,
                None => {
                    let sym_r = s.root(cx, symref(cx, sym_sexp));
                    let v = if k < 3 {
                        s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym_r, false, o))?
                    } else {
                        s.capture(cx, |cx, o| cx.find_var(sym_r, rho, o))?
                    };
                    (v.bind(cx).sexp() != unbound_sexp).then_some(v)
                }
            };
        }

        // Resolve compiled code & frame shape for `op` (deferred under `Compiler::Auto`
        // so first-call JIT never builds discarded `Eval` code).
        let code_sexp = crate::call::closure_code_or_defer(cx, op)?;
        let (code_r, code_shape_r, has_loop) = if code_sexp != cx.nil().sexp() {
            // SAFETY: `code_sexp` is a live code object of this isolate and its
            // shape is a live part of it; both are rooted immediately.
            unsafe {
                let cr = s.root(cx, Ref::from_sexp(code_sexp, cx));
                let sh = s.root(cx, Ref::from_sexp(crate::code::shape(code_sexp), cx));
                let hl = crate::code::View::of(code_sexp).has_backjmp;
                (cr, sh, hl)
            }
        } else {
            match crate::call::resolve_deferred_closure_code(cx, op, true)? {
                Some(resolved) => {
                    // SAFETY: `resolved` is a live code object of this isolate.
                    unsafe {
                        let cr = s.root(cx, Ref::from_sexp(resolved, cx));
                        let sh = s.root(cx, Ref::from_sexp(crate::code::shape(resolved), cx));
                        let hl = crate::code::View::of(resolved).has_backjmp;
                        (cr, sh, hl)
                    }
                }
                None => {
                    let sh = cx.retry_alloc(|cx| {
                        // SAFETY: `op` is a rooted closure of this isolate.
                        unsafe { crate::compile::closure_frame_shape(cx, op.bind(cx).sexp()) }
                    })?;
                    // SAFETY: fresh shape of this isolate.
                    (s.root(cx, cx.nil()), s.root(cx, unsafe { Ref::from_sexp(sh, cx) }), true)
                }
            }
        };

        // For methods with loops (`has_loop`), keep `newrho`'s shape identical
        // to `code`'s shape (`OFF_SHAPE == v.shape`) so Tier 1 Cranelift native
        // loop compilation triggers at full speed, binding the 5 dispatch dot
        // variables via `define_var`. For non-looping methods, use the extended
        // `s4_method_shape` so `newrho` has zero overflow block and recycles
        // through the frame pool.
        let (frame_shape, dot_slots_opt) = if has_loop {
            (code_shape_r, None)
        } else {
            let (ms, ds) = s4_method_shape(cx, s, code_shape_r, nf)?;
            (ms, Some(ds))
        };
        let newrho_out = s.out(cx);
        let newrho = newrho_out.root();
        cx.new_closure_frame(frame_shape, cloenv, rho, inits.as_slice(), newrho_out)?;

        // Update any legacy `PROMSXP` defaults whose `PRENV` was `rho`.
        for (prom_r, deflt_r) in prom_fixups {
            let p = prom_r.bind(cx).sexp();
            let nr_sexp = newrho.bind(cx).sexp();
            let df_sexp = deflt_r.bind(cx).sexp();
            // SAFETY: live PROMSXP, updating PRENV and PRCODE with barrier as in R_execMethod.
            unsafe {
                p.set_tag(nr_sexp);
                p.set_cdr(df_sexp);
            }
        }

        // Bind the 5 special dispatch variables into their dedicated slots (or
        // via `define_var` when using `code_shape` directly or overriding a formal).
        if let Some(dot_slots) = dot_slots_opt {
            let dummy_root = s.root(cx, cx.nil());
            let mut binds: [(usize, Root<'_>); 5] = [(0, dummy_root); 5];
            let mut nbinds = 0usize;
            let mut formal_overrides: [Option<(Sexp, Root<'_>)>; 5] = [None; 5];
            let mut noverrides = 0usize;
            for k in 0..5 {
                if let Some(val_r) = dot_vals[k] {
                    let slot = dot_slots[k] as usize;
                    if slot < nf {
                        formal_overrides[noverrides] = Some((dot_syms[k], val_r));
                        noverrides += 1;
                    } else {
                        binds[nbinds] = (slot, val_r);
                        nbinds += 1;
                    }
                }
            }
            if nbinds > 0
                && let Err(e) = cx.bind_frame_slots(newrho, &binds[..nbinds])
            {
                cx.end_call(newrho, false);
                return Err(e);
            }
            for item in formal_overrides[..noverrides].iter().flatten() {
                let sym_r = s.root(cx, symref(cx, item.0));
                if let Err(e) = cx.define_var(sym_r, item.1, newrho) {
                    cx.end_call(newrho, false);
                    return Err(e);
                }
            }
        } else {
            for k in 0..5 {
                if let Some(val_r) = dot_vals[k] {
                    let sym_r = s.root(cx, symref(cx, dot_syms[k]));
                    if let Err(e) = cx.define_var(sym_r, val_r, newrho) {
                        cx.end_call(newrho, false);
                        return Err(e);
                    }
                }
            }
        }

        cx.begin_call(newrho);
        if prims::state(cx).materialize.get()
            && let Err(e) = (0..nf).try_for_each(|i| cx.materialize_arg(newrho, i))
        {
            cx.end_call(newrho, false);
            return Err(e);
        }

        let (call_r, sysparent_r, promargs) = {
            let cptr = cx.context(cptr_id).expect("robigo: R_execMethod context");
            let call_s = s.root(cx, cptr.call());
            let sys_s = s.root(cx, cptr.sysparent());
            let pa = match cptr.promargs() {
                Some(l) => robigo_rtcore::Promargs::Filled(s.root(cx, l)),
                None => robigo_rtcore::Promargs::Lazy {
                    nargs: cptr.nargs(),
                    fill: s4_generic_promargs,
                    data: cptr_id.addr(),
                    kind: FILL_GENERIC,
                },
            };
            (call_s, sys_s, pa)
        };

        let spec = robigo_rtcore::FunctionContext {
            callflag: ctxt::RETURN,
            call: call_r,
            cloenv: newrho,
            sysparent: sysparent_r,
            callfun: op,
            promargs,
        };
        let mut on_exit = |cx: &mut Cx, expr: Root<'_>, env: Root<'_>| -> RResult<()> {
            cx.scope(|cx, s| crate::eval::eval(cx, expr, env, s.out(cx)))
        };
        let debug_enter = cx.any_debug() && debug_should_enter(cx, op, rho);
        let profiled = cx.has_frame_event_hook();
        let res_r = out.root();
        let r = cx.function_context(&spec, out, &mut on_exit, |cx, id, out| {
            if debug_enter {
                return crate::debug::debug_enter_closure(cx, id, call_r, op, rho, newrho, out);
            }
            // SAFETY: `op`, `code_r`, and `newrho` are rooted live objects of this
            // isolate; `out` wraps a live empty value-stack slot.
            unsafe {
                let f = op.bind(cx).sexp();
                let x = f.extra();
                let c = if x & robigo_heap::extra::closure::JIT_CHECK != 0
                    && (x & robigo_heap::extra::closure::BYTECODE == 0 || f.aux() != code_r.bind(cx).sexp())
                {
                    match crate::jit::check_in_call(cx, op, code_r, newrho)? {
                        Some(c) => c,
                        None => code_r.bind(cx).sexp(),
                    }
                } else {
                    code_r.bind(cx).sexp()
                };
                let nil = cx.nil().sexp();
                let f = op.bind(cx).sexp();
                if f.attrib_raw() != nil || cx.srcref().sexp() != nil {
                    set_closure_srcref(cx, op);
                }
                let slot = NonNull::new_unchecked(out.root().as_ptr().cast_mut());
                if profiled {
                    let stamp = crate::code::stamp(c);
                    crate::frame_profile::enter_closure(cx, id, op, call_r, newrho, stamp);
                    let out_root = out.root();
                    let exec_res = crate::vm::exec(cx, c, newrho.bind(cx).sexp(), slot, true, false);
                    let ret_ref = match exec_res {
                        Ok(false) => Some(out_root.bind(cx)),
                        _ => None,
                    };
                    crate::frame_profile::exit_closure(cx, id, newrho, ret_ref);
                    exec_res.map(drop)
                } else {
                    crate::vm::exec(cx, c, newrho.bind(cx).sexp(), slot, true, false).map(drop)
                }
            }
        });
        if let Err(e) = r {
            if cx.exit_info(&e).kind == robigo_rtcore::ExitKind::Exec {
                cx.resolve_exit(e, None);
                cx.cleanup_envir(newrho, None);
                cx.end_call(newrho, false);
                // R: eval.c:R_execMethod
                return Err(cx.error("'Exec' and 'Tailcall' are not supported in methods yet"));
            }
            cx.end_call(newrho, false);
            return Err(e);
        }
        if debug_enter {
            crate::debug::debug_exit_closure(cx, call_r, rho)?;
        }
        cx.cleanup_envir(newrho, Some(res_r));
        cx.end_call(newrho, true);
        cx.recycle_frame(newrho, Some(res_r));
        Ok(())
    })
}

/// `do_set_prim_method(op, code_string, fundef, mlist)` (`objects.c:do_set_prim_method`).
/// Writes the previous generic (`prim_generics[offset]`) into `out` and returns `true`
/// if one was present (or `false` when GNU R returns C `NULL`), without allocating on
/// the R heap.
// R: objects.c:do_set_prim_method
pub fn do_set_prim_method(
    cx: &mut Cx,
    op: Root<'_>,
    code_bytes: &[u8],
    fundef: Option<Root<'_>>,
    mlist: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<bool> {
    let code = match code_bytes {
        [b'c', ..] => PrimMethodState::NoMethods,
        [b'r', ..] => PrimMethodState::NeedsReset,
        [b's', b'e', ..] => PrimMethodState::HasMethods,
        [b's', b'u', ..] => PrimMethodState::Suppressed,
        _ => {
            return Err(cx.error(&format!(
                "invalid primitive methods code (\"{}\"): should be \"clear\", \"reset\", \"set\", or \"suppress\"",
                String::from_utf8_lossy(code_bytes)
            )));
        }
    };
    let op_t = op.bind(cx).sexptype();
    let offset = match op_t {
        BUILTINSXP | SPECIALSXP => {
            // SAFETY: BUILTINSXP/SPECIALSXP car holds PRIMOFFSET.
            unsafe { prims::offset(op.bind(cx).sexp()) }
        }
        _ => return Err(cx.error("invalid object: must be a primitive function")),
    };
    let mut to_release: Vec<Global> = Vec::new();
    let fundef_present = fundef.filter(|f| f.bind(cx).sexptype() != NILSXP);
    let mlist_present = mlist.filter(|m| m.bind(cx).sexptype() != NILSXP);
    let (prev_generic, need_generic) = {
        let table = s4(cx).prim_methods.borrow();
        let prev = table.get(offset).and_then(|e| e.generic.as_ref()).map(|g| g.bind(cx).sexp());
        let need = code != PrimMethodState::NoMethods
            && code != PrimMethodState::Suppressed
            && fundef_present.is_some()
            && prev.is_none();
        (prev, need)
    };
    if let (true, Some(f)) = (need_generic, fundef_present) {
        if f.bind(cx).sexptype() != CLOSXP {
            let tname = robigo_rtbuiltins::util::type_to_char(f.bind(cx));
            return Err(cx.error(&format!(
                "the formal definition of a primitive generic must be a function object (got type '{tname}')"
            )));
        }
    }
    // Root `prev_generic` in `out` before releasing its global handle if cleared.
    let has_prev = match prev_generic {
        Some(sexp) => {
            // SAFETY: live global object of this isolate.
            out.set(cx, unsafe { Ref::from_sexp(sexp, cx) });
            true
        }
        None => {
            out.set(cx, cx.nil());
            false
        }
    };
    let new_generic = if need_generic { fundef_present.map(|f| cx.global(f.bind(cx))) } else { None };
    let new_mlist =
        if code == PrimMethodState::HasMethods { mlist_present.map(|m| cx.global(m.bind(cx))) } else { None };
    {
        let mut table = s4(cx).prim_methods.borrow_mut();
        if offset >= table.len() {
            table.resize_with(offset + 1, PrimMethodEntry::default);
        }
        let entry = &mut table[offset];
        entry.state = code;
        if code == PrimMethodState::NoMethods {
            if let Some(g) = entry.generic.take() {
                to_release.push(g);
            }
            if let Some(m) = entry.mlist.take() {
                to_release.push(m);
            }
        } else if let Some(g) = new_generic {
            entry.generic = Some(g);
        }
        if let Some(m) = new_mlist {
            if let Some(old) = entry.mlist.take() {
                to_release.push(old);
            }
            entry.mlist = Some(m);
        }
    }
    for g in to_release {
        cx.release_global(g);
    }
    Ok(has_prev)
}

// R: objects.c:R_set_prim_method
pub fn set_prim_method(
    cx: &mut Cx,
    fname: Root<'_>,
    op: Root<'_>,
    code_vec: Root<'_>,
    fundef: Root<'_>,
    mlist: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let code_bytes: Vec<u8> = {
        let cv = code_vec.bind(cx);
        let Some(sv) = cv.as_vector::<Char<'_>>().filter(|v| !v.is_empty()) else {
            return Err(cx.error("argument 'code' must be a character string"));
        };
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    }
    .map_err(|e| cx.error(&e))?;
    if op.bind(cx).sexptype() == NILSXP {
        let prev = s4(cx).allow_prim_methods.get();
        match code_bytes.first() {
            Some(b'c' | b'C') => s4(cx).allow_prim_methods.set(false),
            Some(b's' | b'S') => s4(cx).allow_prim_methods.set(true),
            _ => {}
        }
        return cx.build_scalar(out, Lgl(prev as i32));
    }
    cx.scope(|cx, s| {
        // R: objects.c:R_set_prim_method (lines 1386-1393): for non-primitive
        // (.Internal) generics, resolve `op@internal` in the internal table.
        let op = if !matches!(op.bind(cx).sexptype(), BUILTINSXP | SPECIALSXP) {
            let slot_sym = cx.install_rooted(s, b"internal")?;
            let internal = s.capture(cx, |cx, o| do_slot(cx, op, slot_sym, o))?;
            let name_bytes: Vec<u8> = {
                let iv = internal.bind(cx);
                let Some(sv) = iv.as_vector::<Char<'_>>().filter(|v| !v.is_empty()) else {
                    return Err(cx.error("invalid object: must be a primitive function"));
                };
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                    .map(|b| b.into_owned())
                    .unwrap_or_else(|_| sv.get(0).bytes().to_vec())
            };
            let name_str = String::from_utf8_lossy(&name_bytes);
            match prims::internal(cx, &name_str) {
                Some(iop) => s.root(cx, iop),
                None => {
                    return Err(cx.error(&format!("'internal' slot does not name an internal function: {name_str}")));
                }
            }
        } else {
            op
        };
        do_set_prim_method(cx, op, &code_bytes, Some(fundef), Some(mlist), s.out(cx))
    })?;
    out.set(cx, fname.bind(cx));
    Ok(())
}

/// # Safety
/// `op` must be a live primitive (`BUILTINSXP` or `SPECIALSXP`) of `cx`'s isolate.
// R: objects.c:R_primitive_methods
pub unsafe fn primitive_methods(cx: &Cx, op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP.
    let offset = unsafe { prims::offset(op) };
    let table = s4(cx).prim_methods.borrow();
    table.get(offset).and_then(|e| e.mlist.as_ref()).map_or_else(|| cx.nil().sexp(), |g| g.bind(cx).sexp())
}

/// # Safety
/// `op` must be a live primitive (`BUILTINSXP` or `SPECIALSXP`) of `cx`'s isolate.
// R: objects.c:R_primitive_generic
pub unsafe fn primitive_generic(cx: &Cx, op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP.
    let offset = unsafe { prims::offset(op) };
    let table = s4(cx).prim_methods.borrow();
    table.get(offset).and_then(|e| e.generic.as_ref()).map_or_else(|| cx.nil().sexp(), |g| g.bind(cx).sexp())
}

// R: objects.c:R_has_methods
pub fn has_methods(cx: &Cx, op: Ref<'_>) -> bool {
    if !is_methods_dispatch_on(cx) {
        return false;
    }
    if op.sexptype() == CLOSXP {
        return true;
    }
    if !s4(cx).allow_prim_methods.get() {
        return false;
    }
    if !matches!(op.sexptype(), BUILTINSXP | SPECIALSXP) {
        return false;
    }
    // SAFETY: `op` is a live primitive SEXP.
    let offset = unsafe { prims::offset(op.sexp()) };
    let table = s4(cx).prim_methods.borrow();
    matches!(table.get(offset).map(|e| e.state), Some(PrimMethodState::HasMethods | PrimMethodState::NeedsReset))
}

/// `R_possible_dispatch(call, op, args, rho, promisedArgs)`: attempts S4
/// primitive dispatch for `op`. Returns `Ok(true)` if dispatched (result
/// written to `out`), or `Ok(false)` to fall through to S3 / default.
// R: objects.c:R_possible_dispatch
pub fn possible_dispatch(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    pargs: Root<'_>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<bool> {
    if !has_methods(cx, op.bind(cx)) {
        return Ok(false);
    }
    // SAFETY: `has_methods` verified `op` is a live primitive.
    let offset = unsafe { prims::offset(op.bind(cx).sexp()) };
    let current = {
        let table = s4(cx).prim_methods.borrow();
        let Some(entry) = table.get(offset) else {
            return Ok(false);
        };
        entry.state
    };
    if matches!(current, PrimMethodState::NoMethods | PrimMethodState::Suppressed) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        if current == PrimMethodState::NeedsReset {
            // R: objects.c:get_primitive_methods (suppress -> getGeneric -> set)
            s4(cx).prim_methods.borrow_mut()[offset].state = PrimMethodState::Suppressed;
            let pname = prims::prim_name(cx, op.bind(cx)).unwrap_or("");
            let fname_s = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, cx.mk_char(pname.as_bytes(), Encoding::Native)?);
                    Ok(v.finish().into())
                })
            })?;
            let get_gen = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"getGeneric")?.into())))?;
            let expr = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(get_gen.bind(cx), fname_s.bind(cx))))?;
            let val = s.capture(cx, |cx, o| crate::apply::eval_call(cx, expr, rho, o))?;
            if val.bind(cx).sexptype() != CLOSXP || !val.bind(cx).is_s4() {
                return Err(
                    cx.error(&format!("object returned as generic function \"{pname}\" does not appear to be one"))
                );
            }
            let cloenv = match val.bind(cx).view() {
                robigo_rtcore::View::Closure(cl) => s.root(cx, cl.env()),
                _ => unreachable!(),
            };
            let new_ml = cx.global(cloenv.bind(cx));
            let old_ml = {
                let mut table = s4(cx).prim_methods.borrow_mut();
                table[offset].state = PrimMethodState::HasMethods;
                table[offset].mlist.replace(new_ml)
            };
            if let Some(old) = old_ml {
                cx.release_global(old);
            }
        }
        let mlist_root = {
            let table = s4(cx).prim_methods.borrow();
            table.get(offset).and_then(|e| e.mlist.as_ref()).map(|g| s.root(cx, g.bind(cx)))
        };
        let qmc = s4(cx).quick_method_check.get();
        if let Some(ml) = mlist_root
            && !matches!(qmc, QuickMethodCheck::Unset)
        {
            let val_opt: Option<Root<'_>> = match qmc {
                QuickMethodCheck::Unset => None,
                QuickMethodCheck::Rust(f) => {
                    let o = s.out(cx);
                    let r = o.root();
                    if f(cx, pargs, ml, op, o)? { Some(r) } else { None }
                }
                QuickMethodCheck::Native(qmc_ptr) => {
                    let a = [
                        pargs.bind(cx).sexp().as_ptr() as usize,
                        ml.bind(cx).sexp().as_ptr() as usize,
                        op.bind(cx).sexp().as_ptr() as usize,
                    ];
                    // SAFETY: `qmc_ptr` is `R_stdGen_ptr_t` registered via `R_set_quick_method_check`.
                    let res = unsafe { cx.call_native6(qmc_ptr, a, 0b111, robigo_rtcore::Ret6::Word) }?;
                    let w = match res {
                        robigo_rtcore::Native6::Word(w) => w,
                        _ => unreachable!(),
                    };
                    // SAFETY: returned SEXP from `quick_method_check`.
                    let sexp = unsafe { Sexp::from_ptr(w as *mut u8) };
                    if sexp.is_null() {
                        None
                    } else {
                        // SAFETY: live SEXP of this isolate.
                        Some(s.root(cx, unsafe { Ref::from_sexp(sexp, cx) }))
                    }
                }
            };
            if let Some(val) = val_opt {
                let vt = val.bind(cx).sexptype();
                if matches!(vt, BUILTINSXP | SPECIALSXP) {
                    return Ok(false);
                }
                if vt == CLOSXP {
                    if robigo_rtbuiltins::attrib::inherits(val.bind(cx), b"internalDispatchMethod") {
                        return Ok(false);
                    }
                    let pname = prims::prim_name(cx, op.bind(cx)).unwrap_or("");
                    let gen_str =
                        s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(pname.as_bytes(), Encoding::Native)))?;
                    let supplied = crate::dispatch::create_generic_var(gen_str);
                    let o = s.out(cx);
                    let r = o.root();
                    crate::call::apply_closure_keep(cx, call, val, pargs, rho, Some(&supplied), o)?;
                    out.set(cx, r.bind(cx));
                    return Ok(true);
                }
            }
        }
        // Re-read and root the generic after any native callback so moving GC
        // cannot invalidate the handle.
        let fundef = {
            let table = s4(cx).prim_methods.borrow();
            table.get(offset).and_then(|e| e.generic.as_ref()).map(|g| s.root(cx, g.bind(cx)))
        };
        let Some(fundef) = fundef.filter(|f| f.bind(cx).sexptype() == CLOSXP) else {
            let pname = prims::prim_name(cx, op.bind(cx)).unwrap_or("");
            return Err(cx.error(&format!(
                "primitive function \"{pname}\" has been set for methods but no generic function supplied"
            )));
        };
        let val = s.capture(cx, |cx, o| crate::call::apply_closure_keep(cx, call, fundef, pargs, rho, None, o))?;
        if val.bind(cx).sexp() == deferred_default_method(cx) {
            return Ok(false);
        }
        out.set(cx, val.bind(cx));
        Ok(true)
    })
}

// R: objects.c:do_inherits, inherits3, nameOfClass
pub(crate) fn do_inherits(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), "inherits", 3, true)?;
    cx.scope(|cx, s| {
        let x = args.root(0);
        let mut what = args.root(1);
        let which = args.root(2);
        if what.bind(cx).is_object() && what.bind(cx).sexptype() != STRSXP {
            // R: objects.c:nameOfClass: bind `what` to `X` in a child env so a
            // classed call/language object is not evaluated as an argument.
            let xsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"X")?.as_ref())))?;
            let callenv = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(env.bind(cx), false, 0)))?;
            cx.define_var(xsym, what, callenv)?;
            let call_expr = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let dc = cx.sym(robigo_rtcore::RSym::DoubleColon);
                    let base = cx.sym(robigo_rtcore::RSym::Base);
                    let noc = cx.install(b"nameOfClass")?;
                    let fun = cx.lang3(dc.as_ref(), base.as_ref(), noc.as_ref())?;
                    cx.lang2(fun, xsym.bind(cx))
                })
            })?;
            let name = s.capture(cx, |cx, o| crate::apply::eval_call(cx, call_expr, callenv, o))?;
            if name.bind(cx).sexptype() != NILSXP {
                what = name;
            }
        }
        let klass = s.capture(cx, |cx, o| {
            if x.bind(cx).is_s4() {
                crate::dispatch::data_class2(cx, x, o)
            } else {
                cx.build(o, |cx| robigo_rtbuiltins::attrib::data_class(cx, x.bind(cx)))
            }
        })?;
        if what.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("'what' must be a character vector or an object with a nameOfClass() method"));
        }
        if which.bind(cx).sexptype() != LGLSXP || which.bind(cx).len() != Some(1) {
            return Err(cx.error("'which' must be a length 1 logical vector"));
        }
        let isvec = {
            let v = which.bind(cx).as_vector::<robigo_rtcore::Lgl>().unwrap().get(0).0;
            if v == i32::MIN {
                return Err(cx.error_call(None, "NA in coercion to boolean"));
            }
            v != 0
        };
        cx.build(out, |cx| {
            let kv = klass.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
            let loc = cx.locale();
            let tr = |c: robigo_rtcore::Char<'_>| {
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), loc).map(|b| b.into_owned()).ok()
            };
            let kl: Vec<Option<Vec<u8>>> = (0..kv.len()).map(|i| tr(kv.get(i))).collect();
            let wv = what.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
            let pos = |j: usize| {
                let w = tr(wv.get(j));
                kl.iter().position(|k| k.is_some() && *k == w).map_or(0, |i| i + 1) as i32
            };
            if isvec {
                Ok(cx.alloc_with(wv.len(), pos)?.finish().into())
            } else {
                let any = (0..wv.len()).any(|j| pos(j) > 0);
                Ok(cx.alloc_copy(&[robigo_rtcore::Lgl(any as i32)])?.finish().into())
            }
        })
    })
}
