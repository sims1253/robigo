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
use robigo_rtcore::{Args, Char, Cx, Encoding, Global, Lgl, Out, RResult, Ref, Root, Scope, Sexp, ctxt};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;

/// Rust callback signature for `R_standardGeneric` / `R_dispatchGeneric`.
pub type StdGenRustFn = fn(&mut Cx, Root<'_>, Root<'_>, Root<'_>, Out<'_>) -> RResult<()>;

/// Rust callback signature for `R_quick_dispatch` / `R_quick_method_check`.
/// Writes the matched method (or `R_NilValue`) to `out` and returns `Ok(true)`
/// if a non-null method was returned, `Ok(false)` otherwise.
pub type QuickMethodRustFn = fn(&mut Cx, Root<'_>, Root<'_>, Root<'_>, Out<'_>) -> RResult<bool>;

/// What `R_standardGeneric_ptr` currently points to.
#[derive(Clone, Copy, Debug)]
pub enum StdGenPtr {
    /// Initial state before `methods` loads or `standardGeneric` is called.
    Unset,
    /// `dispatchNonGeneric`: set when `standardGeneric` is called without
    /// `methods` dispatch enabled.
    NonGeneric,
    /// Native C dispatch function registered by `methods` via
    /// `R_set_standardGeneric_ptr(val, envir)`: `SEXP (*)(SEXP, SEXP, SEXP)`.
    Native(*const c_void),
    /// Pure-Rust dispatch function registered by built-in `methods`.
    Rust(StdGenRustFn),
}

/// Persisted logical identity of `S4State::std_gen_ptr` (ASLR-safe, no raw
/// function pointers in start images).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, robigo_rtcore::Persist)]
pub enum BuiltinStdGen {
    #[default]
    Unset,
    NonGeneric,
    /// Built-in `methods` table dispatch (`r_dispatch_generic`).
    MethodsTable,
    /// Built-in `methods` list dispatch (`r_standard_generic`).
    MethodsList,
    /// Foreign/C-package pointer (refused by `can_snapshot`).
    Foreign,
}

/// What `quick_method_check` currently points to.
#[derive(Clone, Copy, Debug)]
pub enum QuickMethodCheck {
    Unset,
    Native(*const c_void),
    Rust(QuickMethodRustFn),
}

/// Persisted logical identity of `S4State::quick_method_check`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, robigo_rtcore::Persist)]
pub enum BuiltinQuickCheck {
    #[default]
    Unset,
    /// Built-in `methods` table dispatch (`r_quick_dispatch`).
    MethodsTable,
    /// Built-in `methods` list dispatch (`r_quick_method_check`).
    MethodsList,
    /// Foreign/C-package pointer (refused by `can_snapshot`).
    Foreign,
}

/// `objects.c`'s `prim_methods_t`.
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

/// Immortal symbols used by S4 slot / class / dispatch helpers.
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
}
robigo_rtcore::impl_persist_ext!(S4State, "rt::S4State");

/// Whether `S4State` holds any foreign/C-package S4 dispatch pointers that
/// cannot be restored by built-in `methods` on start-image load.
pub fn has_foreign_dispatch_ptrs(cx: &Cx) -> bool {
    let Some(st) = cx.ext::<S4State>() else { return false };
    st.std_gen_kind.get() == BuiltinStdGen::Foreign
        || st.quick_check_kind.get() == BuiltinQuickCheck::Foreign
        || matches!(st.std_gen_ptr.get(), StdGenPtr::Native(_))
        || matches!(st.quick_method_check.get(), QuickMethodCheck::Native(_))
}

/// Persisted `std_gen_kind` for built-in `methods` restore on warm load.
pub fn std_gen_kind(cx: &Cx) -> BuiltinStdGen {
    s4(cx).std_gen_kind.get()
}

/// Persisted `quick_check_kind` for built-in `methods` restore on warm load.
pub fn quick_check_kind(cx: &Cx) -> BuiltinQuickCheck {
    s4(cx).quick_check_kind.get()
}

/// Restore `StdGenPtr::NonGeneric` after decoding `S4State` when needed.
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
        }
    }
}

fn s4(cx: &Cx) -> &S4State {
    cx.ext::<S4State>().expect("robigo-rt: install() was not called")
}

fn s4_syms(cx: &Cx) -> S4Syms {
    *s4(cx).syms.get_or_init(|| S4Syms::new(cx))
}

/// Immortal symbol as a `Ref`.
fn symref(cx: &Cx, s: Sexp) -> Ref<'_> {
    // SAFETY: symbols are immortal.
    unsafe { Ref::from_sexp(s, cx) }
}

/// `isMethodsDispatchOn()`: true when `R_standardGeneric_ptr` is set to a
/// real `methods` dispatch function (neither unset nor `dispatchNonGeneric`).
// R: objects.c:isMethodsDispatchOn
pub fn is_methods_dispatch_on(cx: &Cx) -> bool {
    matches!(s4(cx).std_gen_ptr.get(), StdGenPtr::Native(_) | StdGenPtr::Rust(_))
}

/// `R_MethodsNamespace`: the `methods` namespace if registered, otherwise
/// `R_GlobalEnv`.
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

/// Register a pure-Rust `standardGeneric` dispatch callback and optionally
/// update `R_MethodsNamespace`.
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

/// `R_set_quick_method_check(value)`.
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

/// Register a pure-Rust `quick_method_check` callback.
pub fn set_quick_method_check_rust(cx: &Cx, f: QuickMethodRustFn, kind: BuiltinQuickCheck) {
    s4(cx).quick_method_check.set(QuickMethodCheck::Rust(f));
    s4(cx).quick_check_kind.set(kind);
}

/// `R_deferred_default_method()`.
// R: objects.c:R_deferred_default_method
pub fn deferred_default_method(cx: &Cx) -> Sexp {
    s4_syms(cx).deferred_default
}

/// Ensure `R_S4_extends_table` exists and return a rooted handle to it.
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

/// `cache_class(class, klass)`: stores or removes `class -> klass` in
/// `R_S4_extends_table`.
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

/// `S4_extends(klass, use_tab)`: resolves S4 class inheritance for S3 dispatch
/// (`.class2` / `R_data_class2` / `R_S4_extends`).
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
        let val = s.capture(cx, |cx, o| crate::eval(cx, call_expr, ns, o))?;
        cache_class(cx, &class_name, val)?;
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// `.cache_class(class, extends)` (`R_do_data_class`, op=1).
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

/// `.class2(x)` (`R_do_data_class`, op=2).
// R: attrib.c:R_do_data_class (op = 2)
pub fn do_class2(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    prims::check_arity(cx, call, args.len(), ".class2", 1, false)?;
    robigo_rtbuiltins::util::check1arg(cx, args, call, "x")?;
    crate::dispatch::data_class2(cx, args.root(0), out)
}

/// `.isMethodsDispatchOn(onOff)` (`do_S4on`).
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
                let _ = s.capture(cx, |cx, o| crate::eval(cx, lang, ns, o))?;
                Ok(())
            })?;
        }
    }
    cx.build_scalar(out, Lgl(old as i32))
}

/// `R_getS4DataSlot(obj, type)`.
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

/// `asS4(s, flag, complete)`.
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

/// `.Internal(setS4Object(object, flag, complete))`.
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

/// Convert a slot name (SYMSXP, scalar STRSXP, or CHARSXP) into an interned symbol.
fn slot_name_sym<'s>(cx: &mut Cx, s: Scope<'s>, name: Root<'_>, allow_charsxp: bool) -> RResult<Root<'s>> {
    let nv = name.bind(cx);
    match nv.sexptype() {
        SYMSXP => Ok(s.root(cx, nv)),
        STRSXP => {
            let Some(sv) = nv.as_vector::<Char<'_>>().filter(|v| v.len() == 1) else {
                return Err(cx.error("invalid type or length for slot name"));
            };
            let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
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

/// `R_has_slot(obj, name)`.
// R: attrib.c:R_has_slot
pub fn has_slot(cx: &mut Cx, obj: Root<'_>, name: Root<'_>) -> RResult<bool> {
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

/// `attrib.c:data_part(obj)`.
fn data_part(cx: &mut Cx, obj: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s4_syms(cx).get_data_part;
        let lang =
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), obj.bind(cx), cx.logical_value(1))))?;
        let ns = methods_namespace(cx, s);
        let val = s.capture(cx, |cx, o| crate::eval(cx, lang, ns, o))?;
        cx.set_s4_bit(val, false);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// `attrib.c:set_data_part(obj, rhs)`.
fn set_data_part(cx: &mut Cx, obj: Root<'_>, rhs: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s4_syms(cx).set_data_part;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), obj.bind(cx), rhs.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        let val = s.capture(cx, |cx, o| crate::eval(cx, lang, ns, o))?;
        cx.set_s4_bit(val, true);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// `R_do_slot(obj, name)`.
// R: attrib.c:R_do_slot
pub fn do_slot(cx: &mut Cx, obj: Root<'_>, name: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let sym = slot_name_sym(cx, s, name, false)?;
        let syms = s4_syms(cx);
        let sym_sexp = sym.bind(cx).sexp();
        if sym_sexp == syms.dot_data {
            return data_part(cx, obj, out);
        }
        let val =
            robigo_rtbuiltins::attrib::attrs(obj.bind(cx)).find(|a| a.tag.as_ref().sexp() == sym_sexp).map(|a| a.value);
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

/// `R_do_slot_assign(obj, name, value)`.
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

/// `attrib.c:check_slot_assign(obj, input, value, env)`.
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
            let _ = s.capture(cx, |cx, o| crate::eval(cx, lang, ns, o))?;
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
        let _ = s.capture(cx, |cx, o| crate::eval(cx, call_expr, env, o))?;
        Ok(())
    })
}

/// `objects.c:get_this_generic(args)`.
// R: objects.c:get_this_generic
fn get_this_generic<'s>(cx: &mut Cx, s: Scope<'s>, args: Args<'_>) -> Root<'s> {
    if args.len() >= 2 {
        return s.root(cx, args.get(cx, 1));
    }
    let fname = args.get(cx, 0).as_vector::<Char<'_>>().unwrap().get(0);
    let fname_bytes = fname.bytes().to_vec();
    let gen_sym = s4_syms(cx).generic;
    let mut cptr = Some(cx.global_context());
    while let Some(c) = cptr {
        if (c.callflag() & ctxt::FUNCTION) != 0 {
            let cf = c.callfun();
            if cf.is_object()
                && let Some(g) = robigo_rtbuiltins::attrib::attrs(cf).find(|a| a.tag.as_ref().sexp() == gen_sym)
                && let Some(sv) = g.value.as_vector::<Char<'_>>().filter(|v| !v.is_empty())
                && sv.get(0).bytes() == fname_bytes.as_slice()
            {
                return s.root(cx, cf);
            }
        }
        cptr = c.next();
    }
    s.root(cx, cx.nil())
}

/// `objects.c:dispatchNonGeneric(name, env, fdef)`.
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
        crate::eval(cx, e, sysparent, out)
    })
}

/// `standardGeneric(f, fdef)` (`do_standardGeneric`, eval=201, arity=-1).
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

/// `R_getClassDef_R(what)`.
// R: objects.c:R_getClassDef_R
pub fn get_class_def_r(cx: &mut Cx, what: Root<'_>, out: Out<'_>) -> RResult<()> {
    if !is_methods_dispatch_on(cx) {
        return Err(cx.error("'methods' package not yet loaded"));
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).get_class_def;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f), what.bind(cx))))?;
        let ns = methods_namespace(cx, s);
        crate::eval(cx, lang, ns, out)
    })
}

/// `R_getClassDef(what)`.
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

/// `R_do_MAKE_CLASS(what)`.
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
        crate::eval(cx, lang, ns, out)
    })
}

/// `R_isVirtualClass(class_def, env)`.
// R: objects.c:R_isVirtualClass
pub fn is_virtual_class(cx: &mut Cx, class_def: Root<'_>, env: Root<'_>) -> RResult<bool> {
    if !is_methods_dispatch_on(cx) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).is_virtual_class;
        let lang = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, f), class_def.bind(cx))))?;
        let e = s.capture(cx, |cx, o| crate::eval(cx, lang, env, o))?;
        Ok(robigo_rtbuiltins::util::as_logical(cx, e.bind(cx)) == 1)
    })
}

/// `R_extends(class1, class2, env)`.
// R: objects.c:R_extends
pub fn extends(cx: &mut Cx, class1: Root<'_>, class2: Root<'_>, env: Root<'_>) -> RResult<bool> {
    if !is_methods_dispatch_on(cx) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let f = s4_syms(cx).extends;
        let lang =
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(symref(cx, f), class1.bind(cx), class2.bind(cx))))?;
        let e = s.capture(cx, |cx, o| crate::eval(cx, lang, env, o))?;
        Ok(robigo_rtbuiltins::util::as_logical(cx, e.bind(cx)) == 1)
    })
}

/// `R_do_new_object(class_def)`.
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

/// `R_execMethod(op, rho)`: execute an S4 method closure `op` with bindings
/// copied from the generic's frame `rho` (`eval.c:R_execMethod`).
// R: eval.c:R_execMethod
pub fn exec_method(cx: &mut Cx, op: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        if op.bind(cx).sexptype() != CLOSXP {
            return Err(cx.error("attempt to apply non-function"));
        }
        let (cloenv, formals, body) = {
            let p = op.bind(cx).sexp();
            // SAFETY: live CLOSXP of this isolate (car=formals, cdr=body, tag=cloenv).
            unsafe {
                (
                    s.root(cx, Ref::from_sexp(p.tag(), cx)),
                    s.root(cx, Ref::from_sexp(p.car(), cx)),
                    s.root(cx, Ref::from_sexp(p.cdr(), cx)),
                )
            }
        };
        let newrho = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cloenv.bind(cx), false, 0)))?;

        // Copy formal bindings from `rho` to `newrho`, preserving missingness
        // and re-binding default promises to `newrho`.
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
            let found = cx.find_var_loc_in_frame(rho, sym_r, loc)?;
            if !found {
                let name = sym_r
                    .bind(cx)
                    .as_sym()
                    .map(|sym| String::from_utf8_lossy(sym.name_bytes()).into_owned())
                    .unwrap_or_default();
                return Err(
                    cx.error(&format!("could not find symbol \"{name}\" in environment of the generic function"))
                );
            }
            let loc_cell = loc_r.bind(cx).sexp();
            // SAFETY: `loc_cell` is a live binding cell in `rho`.
            let missing = unsafe { loc_cell.gp() & robigo_heap::gp::cell::MISSING };
            let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym_r, false, o))?;
            if missing != 0 && val.bind(cx).sexptype() == PROMSXP {
                let p = val.bind(cx).sexp();
                // SAFETY: `p` is a live PROMSXP of this isolate (tag=PRENV, cdr=PRCODE).
                let prenv = unsafe { p.tag() };
                if prenv == rho.bind(cx).sexp() {
                    let nr_sexp = newrho.bind(cx).sexp();
                    let df_sexp = deflt_r.bind(cx).sexp();
                    // SAFETY: live PROMSXP, updating PRENV and PRCODE with barrier as in R_execMethod.
                    unsafe {
                        p.set_tag(nr_sexp);
                        p.set_cdr(df_sexp);
                    }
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

        // Copy special dispatch variables (.defined, .Method, .target from frame; .Generic, .Methods via findVar).
        for sym_name in [b".defined".as_slice(), b".Method", b".target"] {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(sym_name)?.into())))?;
            let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(rho, sym, false, o))?;
            cx.define_var(sym, val, newrho)?;
        }
        for sym_name in [b".Generic".as_slice(), b".Methods"] {
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(sym_name)?.into())))?;
            let val = s.capture(cx, |cx, o| cx.find_var(sym, rho, o))?;
            cx.define_var(sym, val, newrho)?;
        }

        // Evaluate the method body in a function context with `newrho`.
        // Walk past any non-function frames (e.g. `.Call` / `CTXT_BUILTIN` /
        // `CTXT_GENERIC` wrappers) to the enclosing generic function context,
        // and materialize lazy promargs so `sys.calls()` / `match.call()` see
        // the real argument list.
        let cptr_id = {
            let mut cptr = cx.global_context();
            while cptr.callflag() & robigo_rtcore::ctxt::FUNCTION == 0
                && let Some(next) = cptr.next()
            {
                cptr = next;
            }
            cptr.id()
        };
        cx.materialize_promargs(cptr_id)?;
        let (call_r, sysparent_r, promargs_r) = {
            let cptr = cx.context(cptr_id).expect("robigo: R_execMethod context");
            let call_s = cptr.call();
            let sys_s = cptr.sysparent();
            let pa_s = cptr.promargs().unwrap_or_else(|| cx.nil());
            (s.root(cx, call_s), s.root(cx, sys_s), s.root(cx, pa_s))
        };
        let spec = robigo_rtcore::FunctionContext {
            callflag: robigo_rtcore::ctxt::RETURN,
            call: call_r,
            cloenv: newrho,
            sysparent: sysparent_r,
            callfun: op,
            promargs: robigo_rtcore::Promargs::Filled(promargs_r),
        };
        let mut on_exit = |cx: &mut Cx, expr: Root<'_>, env: Root<'_>| -> RResult<()> {
            cx.scope(|cx, s| {
                let o = s.out(cx);
                crate::eval::eval(cx, expr, env, o)
            })
        };
        let res_r = out.root();
        let r = cx.function_context(&spec, out, &mut on_exit, |cx, _id, out| crate::eval::eval(cx, body, newrho, out));
        if let Err(e) = r {
            if cx.exit_info(&e).kind == robigo_rtcore::ExitKind::Exec {
                cx.resolve_exit(e, None);
                cx.cleanup_envir(newrho, None);
                // R: eval.c:R_execMethod
                return Err(cx.error("'Exec' and 'Tailcall' are not supported in methods yet"));
            }
            cx.cleanup_envir(newrho, None);
            return Err(e);
        }
        cx.cleanup_envir(newrho, Some(res_r));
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

/// `R_set_prim_method`.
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

/// `R_primitive_methods(op)`.
///
/// # Safety
/// `op` must be a live primitive (`BUILTINSXP` or `SPECIALSXP`) of `cx`'s isolate.
// R: objects.c:R_primitive_methods
pub unsafe fn primitive_methods(cx: &Cx, op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP.
    let offset = unsafe { prims::offset(op) };
    let table = s4(cx).prim_methods.borrow();
    table.get(offset).and_then(|e| e.mlist.as_ref()).map_or_else(|| cx.nil().sexp(), |g| g.bind(cx).sexp())
}

/// `R_primitive_generic(op)`.
///
/// # Safety
/// `op` must be a live primitive (`BUILTINSXP` or `SPECIALSXP`) of `cx`'s isolate.
// R: objects.c:R_primitive_generic
pub unsafe fn primitive_generic(cx: &Cx, op: Sexp) -> Sexp {
    // SAFETY: caller's contract: `op` is a live primitive SEXP.
    let offset = unsafe { prims::offset(op) };
    let table = s4(cx).prim_methods.borrow();
    table.get(offset).and_then(|e| e.generic.as_ref()).map_or_else(|| cx.nil().sexp(), |g| g.bind(cx).sexp())
}

/// `R_has_methods(op)`: true when methods dispatch is active and primitive
/// `op` has S4 methods enabled (`HasMethods` or `NeedsReset`).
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
            let val = s.capture(cx, |cx, o| crate::eval(cx, expr, rho, o))?;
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

/// `.Internal(inherits(x, what, which))` with S4 `R_data_class2` / `S4_extends`
/// and `base::nameOfClass` support.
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
            let name = s.capture(cx, |cx, o| crate::eval(cx, call_expr, callenv, o))?;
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
