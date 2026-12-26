//! Pure-Rust implementation of GNU R 4.6.2's `methods` package native routines
//! (all 26 `CallEntries` from `src/library/methods/src/`).
//!
//! All mutable per-isolate dispatch state lives in [`MethodsState`], stored on
//! `cx.ext` (zero `static mut`, zero `thread_local!`, 100% multi-isolate safe).
//! All entry points are `#[cold]` so `--vanilla -e 1` faults zero extra pages.
use super::{BuiltinEntry, BuiltinPackage};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Global, Out, RResult, RSym, Ref, Root, Scope, Sexp, View};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;

// R: src/library/methods/src/init.c:CallEntries
static CALL_ENTRIES: &[BuiltinEntry] = &[
    BuiltinEntry { name: b"R_M_setPrimitiveMethods", fun: r_m_set_primitive_methods, num_args: 5 },
    BuiltinEntry { name: b"R_clear_method_selection", fun: r_clear_method_selection, num_args: 0 },
    BuiltinEntry { name: b"R_dummy_extern_place", fun: r_dummy_extern_place, num_args: 0 },
    BuiltinEntry { name: b"R_el_named", fun: r_el_named, num_args: 2 },
    BuiltinEntry { name: b"R_externalptr_prototype_object", fun: r_externalptr_prototype_object, num_args: 0 },
    BuiltinEntry { name: b"R_getClassFromCache", fun: r_get_class_from_cache, num_args: 2 },
    BuiltinEntry { name: b"R_getGeneric", fun: r_get_generic, num_args: 4 },
    BuiltinEntry { name: b"R_get_slot", fun: r_get_slot, num_args: 2 },
    BuiltinEntry { name: b"R_hasSlot", fun: r_has_slot, num_args: 2 },
    BuiltinEntry { name: b"R_identC", fun: r_ident_c, num_args: 2 },
    BuiltinEntry { name: b"R_initMethodDispatch", fun: r_init_method_dispatch, num_args: 1 },
    BuiltinEntry { name: b"R_methodsPackageMetaName", fun: r_methods_package_meta_name, num_args: 3 },
    BuiltinEntry { name: b"R_methods_test_MAKE_CLASS", fun: r_methods_test_make_class, num_args: 1 },
    BuiltinEntry { name: b"R_methods_test_NEW", fun: r_methods_test_new, num_args: 1 },
    BuiltinEntry { name: b"R_missingArg", fun: r_missing_arg, num_args: 2 },
    BuiltinEntry { name: b"R_nextMethodCall", fun: r_next_method_call, num_args: 2 },
    BuiltinEntry { name: b"R_quick_method_check", fun: r_quick_method_check_call, num_args: 3 },
    BuiltinEntry { name: b"R_selectMethod", fun: r_select_method, num_args: 4 },
    BuiltinEntry { name: b"R_set_el_named", fun: r_set_el_named, num_args: 3 },
    BuiltinEntry { name: b"R_set_slot", fun: r_set_slot, num_args: 3 },
    BuiltinEntry { name: b"R_standardGeneric", fun: r_standard_generic_call, num_args: 3 },
    BuiltinEntry { name: b"do_substitute_direct", fun: do_substitute_direct, num_args: 2 },
    BuiltinEntry { name: b"Rf_allocS4Object", fun: rf_alloc_s4_object, num_args: 0 },
    BuiltinEntry { name: b"R_set_method_dispatch", fun: r_set_method_dispatch, num_args: 1 },
    BuiltinEntry { name: b"R_get_primname", fun: r_get_primname, num_args: 1 },
    BuiltinEntry { name: b"new_object", fun: new_object, num_args: 1 },
];

pub static PACKAGE: BuiltinPackage =
    BuiltinPackage { name: "methods", call_entries: CALL_ENTRIES, ext_entries: &[], on_unload: Some(on_unload) };

#[cold]
fn on_unload(cx: &mut Cx) {
    let Some(st) = cx.ext::<MethodsState>() else {
        return;
    };
    st.initialized.set(false);
    st.table_dispatch_on.set(true);
    let globals = [
        st.methods_ns.borrow_mut().take(),
        st.s_missing.borrow_mut().take(),
        st.f_inherit_for_dispatch.borrow_mut().take(),
        st.dots_class_call.borrow_mut().take(),
        st.f_get_methods_table.borrow_mut().take(),
    ];
    for g in globals.into_iter().flatten() {
        cx.release_global(g);
    }
}

// ---- per-isolate state ---------------------------------------------------

#[derive(Clone, Copy)]
struct MethodsSyms {
    dot_methods: Sexp,
    methods_list_select: Sexp,
    generic: Sexp,
    argument: Sexp,
    all_methods: Sexp,
    target: Sexp,
    defined: Sexp,
    next_method: Sexp,
    dot_next_method: Sexp,
    dot_target: Sexp,
    dot_defined: Sexp,
    dot_method: Sexp,
    dot_generic: Sexp,
    load_method_name: Sexp,
    methods_name: Sexp,
    triple_colon: Sexp,
    all_mtable: Sexp,
    sig_args: Sexp,
    sig_length: Sexp,
    dots: Sexp,
    srcref: Sexp,
    short_skeletons: Sexp,
    empty_skeletons: Sexp,
    inherit_for_dispatch: Sexp,
    dots_class: Sexp,
    get_methods_table: Sexp,
    condition_message: Sexp,
}

impl MethodsSyms {
    #[cold]
    fn new(cx: &Cx) -> Self {
        let sym = |n: &[u8]| cx.install(n).expect("robigo: no room for methods symbols").as_ref().sexp();
        Self {
            dot_methods: sym(b".Methods"),
            methods_list_select: sym(b"MethodsListSelect"),
            generic: sym(b"generic"),
            argument: sym(b"argument"),
            all_methods: sym(b"allMethods"),
            target: sym(b"target"),
            defined: sym(b"defined"),
            next_method: sym(b"nextMethod"),
            dot_next_method: sym(b".nextMethod"),
            dot_target: sym(b".target"),
            dot_defined: sym(b".defined"),
            dot_method: sym(b".Method"),
            dot_generic: sym(b".Generic"),
            load_method_name: sym(b"loadMethod"),
            methods_name: sym(b"methods"),
            triple_colon: sym(b":::"),
            all_mtable: sym(b".AllMTable"),
            sig_args: sym(b".SigArgs"),
            sig_length: sym(b".SigLength"),
            dots: sym(b"..."),
            srcref: sym(b"srcref"),
            short_skeletons: sym(b".ShortPrimitiveSkeletons"),
            empty_skeletons: sym(b".EmptyPrimitiveSkeletons"),
            inherit_for_dispatch: sym(b".InheritForDispatch"),
            dots_class: sym(b".dotsClass"),
            get_methods_table: sym(b".getMethodsTable"),
            condition_message: sym(b"conditionMessage"),
        }
    }
}

#[derive(robigo_rtcore::Persist)]
struct MethodsState {
    initialized: Cell<bool>,
    table_dispatch_on: Cell<bool>,
    #[persist(rebuild = "OnceCell::new()")]
    syms: OnceCell<MethodsSyms>,
    methods_ns: RefCell<Option<Global>>,
    s_missing: RefCell<Option<Global>>,
    f_inherit_for_dispatch: RefCell<Option<Global>>,
    dots_class_call: RefCell<Option<Global>>,
    f_get_methods_table: RefCell<Option<Global>>,
}
robigo_rtcore::impl_persist_ext!(MethodsState, "rtapi::MethodsState");

fn std_gen_pair(table_on: bool) -> (robigo_rt::s4::StdGenRustFn, robigo_rt::s4::BuiltinStdGen) {
    if table_on {
        (r_dispatch_generic, robigo_rt::s4::BuiltinStdGen::MethodsTable)
    } else {
        (r_standard_generic, robigo_rt::s4::BuiltinStdGen::MethodsList)
    }
}

fn quick_pair(table_on: bool) -> (robigo_rt::s4::QuickMethodRustFn, robigo_rt::s4::BuiltinQuickCheck) {
    if table_on {
        (r_quick_dispatch, robigo_rt::s4::BuiltinQuickCheck::MethodsTable)
    } else {
        (r_quick_method_check, robigo_rt::s4::BuiltinQuickCheck::MethodsList)
    }
}

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(ms) = restored.take_tagged::<MethodsState>()? {
        cx.set_ext(ms);
    }
    let std_fn = match robigo_rt::s4::std_gen_kind(cx) {
        robigo_rt::s4::BuiltinStdGen::Unset | robigo_rt::s4::BuiltinStdGen::NonGeneric => None,
        robigo_rt::s4::BuiltinStdGen::MethodsTable => Some(std_gen_pair(true).0),
        robigo_rt::s4::BuiltinStdGen::MethodsList => Some(std_gen_pair(false).0),
        robigo_rt::s4::BuiltinStdGen::Foreign => {
            return Err(robigo_rtcore::PersistError::Invalid("foreign S4 standardGeneric pointer in start image"));
        }
    };
    let quick_fn = match robigo_rt::s4::quick_check_kind(cx) {
        robigo_rt::s4::BuiltinQuickCheck::Unset => None,
        robigo_rt::s4::BuiltinQuickCheck::MethodsTable => Some(quick_pair(true).0),
        robigo_rt::s4::BuiltinQuickCheck::MethodsList => Some(quick_pair(false).0),
        robigo_rt::s4::BuiltinQuickCheck::Foreign => {
            return Err(robigo_rtcore::PersistError::Invalid("foreign S4 quick_method_check pointer in start image"));
        }
    };
    robigo_rt::s4::restore_rust_handlers(cx, std_fn, quick_fn);
    Ok(())
}

impl Default for MethodsState {
    fn default() -> Self {
        Self {
            initialized: Cell::new(false),
            table_dispatch_on: Cell::new(true),
            syms: OnceCell::new(),
            methods_ns: RefCell::new(None),
            s_missing: RefCell::new(None),
            f_inherit_for_dispatch: RefCell::new(None),
            dots_class_call: RefCell::new(None),
            f_get_methods_table: RefCell::new(None),
        }
    }
}

#[cold]
fn ensure_state(cx: &mut Cx) {
    if cx.ext::<MethodsState>().is_none() {
        cx.set_ext(MethodsState::default());
    }
}

fn state(cx: &Cx) -> &MethodsState {
    cx.ext::<MethodsState>().expect("robigo: MethodsState not initialized")
}

fn syms(cx: &mut Cx) -> MethodsSyms {
    ensure_state(cx);
    *state(cx).syms.get_or_init(|| MethodsSyms::new(cx))
}

fn symref(cx: &Cx, s: Sexp) -> Ref<'_> {
    // SAFETY: symbols are immortal.
    unsafe { Ref::from_sexp(s, cx) }
}

fn sym_root<'s>(cx: &mut Cx, s: Scope<'s>, sym: Sexp) -> Root<'s> {
    s.root(cx, symref(cx, sym))
}

fn methods_ns_root<'s>(cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
    ensure_state(cx);
    let p = state(cx).methods_ns.borrow().as_ref().map(|g| g.bind(cx).sexp());
    match p {
        // SAFETY: preserved by `Global` in `MethodsState`.
        Some(e) => s.root(cx, unsafe { Ref::from_sexp(e, cx) }),
        None => s.root(cx, cx.global_env()),
    }
}

fn find_var_in_frame(cx: &mut Cx, rho: Root<'_>, sym: Root<'_>, out: Out<'_>) -> RResult<bool> {
    let r = out.root();
    cx.find_var_in_frame3(rho, sym, true, out)?;
    Ok(r.bind(cx).sexp() != cx.unbound().sexp())
}

/// Fast non-allocating lookup in a plain environment frame, mirroring
/// `find_var_in_frame3(rho, sym, true)` for plain `Value` bindings and `Unbound`.
/// Returns `None` when the slow path (`Deferred` / `Active` / `Special`) is needed.
#[inline]
fn frame_var_fast<'g>(cx: &'g Cx, env: Ref<'g>, sym_sexp: Sexp) -> Option<Option<Ref<'g>>> {
    let View::Env(e) = env.view() else { return None };
    let sym = symref(cx, sym_sexp).as_sym()?;
    match cx.frame_binding(e, sym) {
        robigo_rtcore::Lookup::Unbound => Some(None),
        robigo_rtcore::Lookup::Bound(b) => match b.get(cx) {
            robigo_rtcore::BindingValue::Value(v) => Some(Some(v)),
            _ => None,
        },
        robigo_rtcore::Lookup::Special => None,
    }
}

/// Zero-allocation extraction of the single class name bytes (matching
/// `R_data_class`'s first element) and optional existing length-1 class
/// `STRSXP` object (carrying any `"package"` attribute).
#[inline]
fn class_bytes_fast<'g>(cx: &'g Cx, obj: Ref<'g>) -> Option<(&'g [u8], Option<Ref<'g>>)> {
    let class_sym = cx.sym(RSym::Class).as_ref().sexp();
    let dim_sym = cx.sym(RSym::Dim).as_ref().sexp();
    let mut has_dim = false;
    if let Some(mut cur) = obj.attrib() {
        while let Some(c) = cur.as_cons() {
            let tag = c.tag().sexp();
            if tag == class_sym {
                let k = c.car();
                if let Some(sv) = k.as_vector::<Char<'_>>()
                    && !sv.is_empty()
                {
                    let bytes = sv.get(0).bytes();
                    return Some((bytes, (sv.len() == 1).then_some(k)));
                }
            } else if tag == dim_sym && c.car().len().unwrap_or(0) > 0 {
                has_dim = true;
            }
            cur = c.cdr();
        }
    }
    if has_dim {
        return None;
    }
    let bytes: &[u8] = match obj.sexptype() {
        REALSXP => b"numeric",
        INTSXP => b"integer",
        LGLSXP => b"logical",
        STRSXP => b"character",
        CPLXSXP => b"complex",
        RAWSXP => b"raw",
        VECSXP => b"list",
        NILSXP => b"NULL",
        CLOSXP | SPECIALSXP | BUILTINSXP => b"function",
        ENVSXP => b"environment",
        SYMSXP => b"name",
        OBJSXP => {
            if obj.is_s4() {
                b"S4"
            } else {
                b"object"
            }
        }
        _ => return None,
    };
    Some((bytes, None))
}

struct LabelBuf {
    inline: [u8; 128],
    len: usize,
    heap: Vec<u8>,
}

impl LabelBuf {
    #[inline]
    fn new() -> Self {
        Self { inline: [0; 128], len: 0, heap: Vec::new() }
    }

    #[inline]
    fn push_byte(&mut self, b: u8) {
        if self.heap.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = b;
            self.len += 1;
        } else {
            self.push_slice_heap(&[b]);
        }
    }

    #[inline]
    fn push_slice(&mut self, s: &[u8]) {
        if self.heap.is_empty() && self.len + s.len() <= self.inline.len() {
            self.inline[self.len..self.len + s.len()].copy_from_slice(s);
            self.len += s.len();
        } else {
            self.push_slice_heap(s);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_slice_heap(&mut self, s: &[u8]) {
        if self.heap.is_empty() {
            self.heap.reserve(self.len + s.len());
            self.heap.extend_from_slice(&self.inline[..self.len]);
        }
        self.heap.extend_from_slice(s);
        self.len = self.heap.len();
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        if self.heap.is_empty() { &self.inline[..self.len] } else { &self.heap }
    }
}

fn find_var(cx: &mut Cx, rho: Root<'_>, sym: Root<'_>, out: Out<'_>) -> RResult<bool> {
    let r = out.root();
    cx.find_var(sym, rho, out)?;
    Ok(r.bind(cx).sexp() != cx.unbound().sexp())
}

fn mk_lang<'g>(cx: &'g Cx, head: Ref<'g>, tail: Ref<'g>) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    let nil = cx.nil().sexp();
    // SAFETY: live objects of this isolate; allocates a fresh LANGSXP cell.
    unsafe {
        let x = cx.alloc_node_raw(LANGSXP, head.sexp(), tail.sexp(), nil)?;
        Ok(Ref::from_sexp(x, cx))
    }
}

fn is_function_type(ty: u8) -> bool {
    matches!(ty, CLOSXP | SPECIALSXP | BUILTINSXP)
}

fn is_primitive_type(ty: u8) -> bool {
    matches!(ty, SPECIALSXP | BUILTINSXP)
}

fn set_global(cx: &mut Cx, slot: impl FnOnce(&MethodsState) -> &RefCell<Option<Global>>, val: Root<'_>) {
    let g = cx.global(val.bind(cx));
    let old = slot(state(cx)).borrow_mut().replace(g);
    if let Some(old_g) = old {
        cx.release_global(old_g);
    }
}

// ---- shared helpers (methods_list_dispatch.c) ----------------------------

// R: attrib.c:R_data_class
fn data_class_single<'s>(cx: &mut Cx, s: Scope<'s>, obj: Root<'_>) -> RResult<Root<'s>> {
    if let Some(k) = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class") {
        let n = k.len().unwrap_or(0);
        if n == 1 {
            return Ok(s.root(cx, k));
        }
        if n > 1 {
            return s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let k = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class").unwrap();
                    let first = k.as_vector::<Char<'_>>().map(|v| v.get(0)).unwrap_or_else(|| cx.na_string());
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, first);
                    Ok(v.finish().into())
                })
            });
        }
    }
    s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let dc = robigo_rtbuiltins::attrib::data_class(cx, obj.bind(cx))?;
            if dc.as_vector::<Char<'_>>().is_some_and(|v| v.len() > 1) {
                let first = dc.as_vector::<Char<'_>>().unwrap().get(0);
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, first);
                return Ok(v.finish().into());
            }
            Ok(dc)
        })
    })
}

// R: methods_list_dispatch.c:class_string
fn class_string(cx: &mut Cx, obj: Root<'_>) -> RResult<String> {
    cx.scope(|cx, s| {
        let c = data_class_single(cx, s, obj)?;
        let bytes = c
            .bind(cx)
            .as_vector::<Char<'_>>()
            .filter(|v| !v.is_empty())
            .map(|v| v.get(0).bytes().to_vec())
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
}

fn as_char_bytes(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<u8>> {
    cx.scope(|cx, s| {
        let ch = crate::attrib::as_char(cx, s, x)?;
        // SAFETY: live CHARSXP returned by `as_char`.
        let r = unsafe { Ref::from_sexp(ch, cx) };
        Ok(r.as_char().map(|c| c.bytes().to_vec()).unwrap_or_default())
    })
}

// R: methods_list_dispatch.c:check_single_string
fn check_single_string(cx: &mut Cx, obj: Root<'_>, non_empty: bool, what: &str) -> RResult<Vec<u8>> {
    let r = obj.bind(cx);
    if let Some(sv) = r.as_vector::<Char<'_>>() {
        let len = sv.len();
        if len != 1 {
            return Err(cx.error(&format!("'{what}' must be a single string (got a character vector of length {len})")));
        }
        let bytes = sv.get(0).bytes().to_vec();
        if non_empty && bytes.is_empty() {
            return Err(cx.error(&format!("'{what}' must be a non-empty string; got an empty string")));
        }
        Ok(bytes)
    } else {
        let cls = class_string(cx, obj)?;
        Err(cx.error(&format!("'{what}' must be a single string (got an object of class \"{cls}\")")))
    }
}

// R: methods_list_dispatch.c:check_symbol_or_string
fn check_symbol_or_string(cx: &mut Cx, obj: Root<'_>, non_empty: bool, what: &str) -> RResult<Vec<u8>> {
    if let Some(sym) = obj.bind(cx).as_sym() {
        return Ok(sym.name_bytes().to_vec());
    }
    check_single_string(cx, obj, non_empty, what)
}

// R: methods_list_dispatch.c:R_conditionMessage
#[cold]
#[inline(never)]
fn condition_message(cx: &mut Cx, cond: Root<'_>) -> RResult<String> {
    let sym_cm = syms(cx).condition_message;
    cx.scope(|cx, s| {
        let call = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(symref(cx, sym_cm), cond.bind(cx))))?;
        let base = s.root(cx, cx.base_env());
        let out = s.out(cx);
        let res = out.root();
        cx.eval_call(call, base, out)?;
        let r = res.bind(cx);
        if r.sexptype() != STRSXP {
            let t = robigo_rtbuiltins::util::sexptype2char(r.sexptype());
            return Err(cx.error(&format!("unexpected type '{t}' for condition message")));
        }
        let sv = r.as_vector::<Char<'_>>().unwrap();
        if sv.len() != 1 {
            return Err(cx.error("condition message must be length 1"));
        }
        Ok(String::from_utf8_lossy(sv.get(0).bytes()).into_owned())
    })
}

// R: methods_list_dispatch.c:R_element_named
fn element_named(cx: &mut Cx, obj: Root<'_>, what: &[u8], out: Out<'_>) -> RResult<()> {
    let r = obj.bind(cx);
    if let Some(names) = robigo_rtbuiltins::attrib::get_value(r, b"names")
        && let Some(nv) = names.as_vector::<Char<'_>>()
    {
        for i in 0..nv.len() {
            if nv.get(i).bytes() == what {
                if let Some(lv) = r.as_vector::<Ref<'_>>()
                    && i < lv.len()
                {
                    out.set(cx, lv.get(i));
                    return Ok(());
                }
                break;
            }
        }
    }
    out.set(cx, cx.nil());
    Ok(())
}

// R: methods_list_dispatch.c:is_missing_arg
fn is_missing_arg(cx: &mut Cx, symbol: Root<'_>, ev: Root<'_>) -> RResult<bool> {
    let Some(sym) = symbol.bind(cx).as_sym() else {
        return Err(cx.error("'symbol' must be a SYMSXP"));
    };
    if let View::Env(ev_env) = ev.bind(cx).view() {
        match cx.frame_binding(ev_env, sym) {
            robigo_rtcore::Lookup::Bound(b) => return Ok(b.missing(cx) != 0),
            robigo_rtcore::Lookup::Unbound => {
                let name = String::from_utf8_lossy(sym.name_bytes()).into_owned();
                return Err(cx.error(&format!("could not find symbol '{name}' in frame of call")));
            }
            robigo_rtcore::Lookup::Special => {}
        }
    }
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let loc = o.root();
        let found = cx.find_var_loc_in_frame(ev, symbol, o)?;
        if !found {
            let name = String::from_utf8_lossy(symbol.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
            return Err(cx.error(&format!("could not find symbol '{name}' in frame of call")));
        }
        // SAFETY: `loc` is a live binding cell returned by `find_var_loc_in_frame`.
        let missing = unsafe { (loc.bind(cx).sexp().gp() & robigo_heap::gp::cell::MISSING) != 0 };
        Ok(missing)
    })
}

fn eval_arg_with_cleanup(
    cx: &mut Cx,
    expr: Root<'_>,
    env: Root<'_>,
    fname: Root<'_>,
    arg_sym: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // Fast path: if `expr` is a plain symbol already bound to an evaluated
    // non-promise value or an already-forced promise/slot, return its value
    // immediately with zero allocations and zero error-handler setup.
    if let Some(sym) = expr.bind(cx).as_sym()
        && !sym.name_bytes().starts_with(b"..")
        && let View::Env(ev_env) = env.bind(cx).view()
        && !env.bind(cx).is_object()
        && let robigo_rtcore::Lookup::Bound(b) = cx.var_binding(sym, ev_env)
    {
        match b.get(cx) {
            robigo_rtcore::BindingValue::Value(v) => {
                let s = v.sexp();
                if s != cx.unbound().sexp() && s != cx.missing_arg().sexp() {
                    if v.sexptype() != PROMSXP {
                        out.set(cx, v);
                        return Ok(());
                    }
                    if let View::Promise(p) = v.view()
                        && !p.is_unboxed()
                        && p.value().sexp() != cx.unbound().sexp()
                    {
                        out.set(cx, p.value());
                        return Ok(());
                    }
                }
            }
            robigo_rtcore::BindingValue::Deferred => {
                if cx.inspect_formal_entry_state(ev_env.as_ref(), sym) == robigo_rtcore::FormalEntryState::AlreadyForced
                {
                    return robigo_rt::eval(cx, expr, env, out);
                }
            }
            robigo_rtcore::BindingValue::Active(_) => {}
        }
    }
    eval_arg_with_cleanup_slow(cx, expr, env, fname, arg_sym, out)
}

fn eval_arg_with_cleanup_slow(
    cx: &mut Cx,
    expr: Root<'_>,
    env: Root<'_>,
    fname: Root<'_>,
    arg_sym: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::trycatch::with_calling_error_handler(
        cx,
        |cx, o| robigo_rt::eval(cx, expr, env, o),
        |cx, cond| {
            let msg = condition_message(cx, cond)?;
            let arg_name = arg_sym
                .bind(cx)
                .as_sym()
                .map(|s| String::from_utf8_lossy(s.name_bytes()).into_owned())
                .unwrap_or_default();
            let fn_bytes = as_char_bytes(cx, fname)?;
            let fn_name = String::from_utf8_lossy(&fn_bytes);
            Err(cx.error(&format!(
                "error in evaluating the argument '{arg_name}' in selecting a method for function '{fn_name}': {msg}"
            )))
        },
        out,
    )
}

// R: methods_list_dispatch.c:R_find_method
fn find_method(cx: &mut Cx, mlist: Root<'_>, class: &[u8], fname: Root<'_>, out: Out<'_>) -> RResult<()> {
    let s_all = syms(cx).all_methods;
    cx.scope(|cx, s| {
        let slot_sym = sym_root(cx, s, s_all);
        let methods = s.capture(cx, |cx, o| robigo_rt::s4::do_slot(cx, mlist, slot_sym, o))?;
        if methods.bind(cx).sexptype() == NILSXP {
            let cls = class_string(cx, mlist)?;
            let fn_bytes = as_char_bytes(cx, fname)?;
            let fn_name = String::from_utf8_lossy(&fn_bytes);
            return Err(cx.error(&format!(
                "no \"allMethods\" slot found in object of class \"{cls}\" used as methods list for function '{fn_name}'"
            )));
        }
        element_named(cx, methods, class, out)
    })
}

// R: methods_list_dispatch.c:R_S_MethodsListSelect
#[cold]
#[inline(never)]
fn s_methods_list_select(
    cx: &mut Cx,
    fname: Root<'_>,
    ev: Root<'_>,
    mlist: Root<'_>,
    f_env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let s_mls = syms(cx).methods_list_select;
    cx.scope(|cx, s| {
        let mns = methods_ns_root(cx, s);
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut tail = cx.nil();
                if f_env.bind(cx).sexptype() != NILSXP {
                    tail = cx.cons(f_env.bind(cx), tail)?;
                }
                tail = cx.cons(mlist.bind(cx), tail)?;
                tail = cx.cons(ev.bind(cx), tail)?;
                tail = cx.cons(fname.bind(cx), tail)?;
                mk_lang(cx, symref(cx, s_mls), tail)
            })
        })?;
        crate::trycatch::with_calling_error_handler(
            cx,
            |cx, o| cx.eval_call(call, mns, o),
            |cx, _cond| {
                let name = check_symbol_or_string(cx, fname, true, "Function name for method selection called internally")?;
                let name_s = String::from_utf8_lossy(&name);
                Err(cx.error(&format!(
                    "S language method selection did not return normally when called from internal dispatch for function '{name_s}'"
                )))
            },
            out,
        )
    })
}

// R: methods_list_dispatch.c:R_loadMethod
fn load_method(cx: &mut Cx, def: Root<'_>, fname: Root<'_>, ev: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sy = syms(cx);
    cx.scope(|cx, s| {
        // Collect attributes into a small stack array so `define_var` doesn't
        // invalidate `Ref`s and the hot path performs zero heap Vec allocations.
        let mut pairs: [Option<(Sexp, Root<'_>)>; 3] = [None; 3];
        let mut npairs = 0usize;
        let mut found = 1usize; // class attribute
        let mut total = 0usize;
        {
            if let Some(mut cur) = def.bind(cx).attrib() {
                while let Some(c) = cur.as_cons() {
                    total += 1;
                    let t = c.tag().sexp();
                    if t == sy.target && npairs < 3 {
                        pairs[npairs] = Some((sy.dot_target, s.root(cx, c.car())));
                        npairs += 1;
                        found += 1;
                    } else if t == sy.defined && npairs < 3 {
                        pairs[npairs] = Some((sy.dot_defined, s.root(cx, c.car())));
                        npairs += 1;
                        found += 1;
                    } else if t == sy.next_method && npairs < 3 {
                        pairs[npairs] = Some((sy.dot_next_method, s.root(cx, c.car())));
                        npairs += 1;
                        found += 1;
                    } else if t == sy.srcref || t == sy.generic {
                        found += 1;
                    }
                    cur = c.cdr();
                }
            }
        }
        for &(sym_sexp, val) in pairs[..npairs].iter().flatten() {
            let sym_r = sym_root(cx, s, sym_sexp);
            cx.define_var(sym_r, val, ev)?;
        }
        let dot_m = sym_root(cx, s, sy.dot_method);
        cx.define_var(dot_m, def, ev)?;

        if found < total {
            load_method_extra(cx, def, fname, ev, sy, out)
        } else {
            out.set(cx, def.bind(cx));
            Ok(())
        }
    })
}

#[cold]
#[inline(never)]
fn load_method_extra(
    cx: &mut Cx,
    def: Root<'_>,
    fname: Root<'_>,
    ev: Root<'_>,
    sy: MethodsSyms,
    out: Out<'_>,
) -> RResult<()> {
    let fn_bytes = as_char_bytes(cx, fname)?;
    if fn_bytes == b"loadMethod" {
        out.set(cx, def.bind(cx));
        return Ok(());
    }
    cx.scope(|cx, s| {
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let head = cx.lang3(
                    symref(cx, sy.triple_colon),
                    symref(cx, sy.methods_name),
                    symref(cx, sy.load_method_name),
                )?;
                let a3 = cx.cons(ev.bind(cx), cx.nil())?;
                let a2 = cx.cons(fname.bind(cx), a3)?;
                let a1 = cx.cons(def.bind(cx), a2)?;
                mk_lang(cx, head, a1)
            })
        })?;
        cx.eval_call(call, ev, out)
    })
}

// R: methods_list_dispatch.c:do_dispatch
fn do_dispatch(
    cx: &mut Cx,
    fname: Root<'_>,
    ev: Root<'_>,
    mlist: Root<'_>,
    first_try: bool,
    eval_args: bool,
    out: Out<'_>,
) -> RResult<()> {
    if is_function_type(mlist.bind(cx).sexptype()) {
        out.set(cx, mlist.bind(cx));
        return Ok(());
    }
    let sy = syms(cx);
    cx.scope(|cx, s| {
        let arg_slot_sym = sym_root(cx, s, sy.argument);
        let arg_slot = s.capture(cx, |cx, o| robigo_rt::s4::do_slot(cx, mlist, arg_slot_sym, o))?;
        if arg_slot.bind(cx).sexptype() == NILSXP {
            let cls = class_string(cx, mlist)?;
            let fn_bytes = as_char_bytes(cx, fname)?;
            let fn_name = String::from_utf8_lossy(&fn_bytes);
            return Err(cx.error(&format!(
                "object of class \"{cls}\" used as methods list for function '{fn_name}' ( no 'argument' slot)"
            )));
        }
        let arg_sym = if arg_slot.bind(cx).sexptype() == SYMSXP {
            arg_slot
        } else {
            let bytes = as_char_bytes(cx, arg_slot)?;
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))?
        };
        let is_dots = arg_sym.bind(cx).sexp() == sy.dots
            || arg_sym.bind(cx).as_sym().is_some_and(|sym| {
                let b = sym.name_bytes();
                b.len() >= 3 && b.starts_with(b"..") && b[2..].iter().all(u8::is_ascii_digit)
            });
        if is_dots {
            let fn_bytes = as_char_bytes(cx, fname)?;
            let fn_name = String::from_utf8_lossy(&fn_bytes);
            return Err(cx.error(&format!(
                "(in selecting a method for function '{fn_name}') '...' and related variables cannot be used for methods dispatch"
            )));
        }
        if ev.bind(cx).sexptype() != ENVSXP {
            let fn_bytes = as_char_bytes(cx, fname)?;
            let fn_name = String::from_utf8_lossy(&fn_bytes);
            let cls = class_string(cx, ev)?;
            return Err(cx.error(&format!(
                "(in selecting a method for function '{fn_name}') the 'environment' argument for dispatch must be an R environment; got an object of class \"{cls}\""
            )));
        }
        let class_bytes: Vec<u8> = if eval_args {
            if is_missing_arg(cx, arg_sym, ev)? {
                b"missing".to_vec()
            } else {
                let arg = s.capture(cx, |cx, o| eval_arg_with_cleanup(cx, arg_sym, ev, fname, arg_sym, o))?;
                let cls_obj = data_class_single(cx, s, arg)?;
                cls_obj
                    .bind(cx)
                    .as_vector::<Char<'_>>()
                    .filter(|v| !v.is_empty())
                    .map(|v| v.get(0).bytes().to_vec())
                    .unwrap_or_default()
            }
        } else {
            let arg = s.capture(cx, |cx, o| eval_arg_with_cleanup(cx, arg_sym, ev, fname, arg_sym, o))?;
            as_char_bytes(cx, arg)?
        };

        let method = s.capture(cx, |cx, o| find_method(cx, mlist, &class_bytes, fname, o))?;
        if method.bind(cx).sexptype() == NILSXP {
            if !first_try {
                let fn_bytes = as_char_bytes(cx, fname)?;
                let fn_name = String::from_utf8_lossy(&fn_bytes);
                let arg_name = arg_sym
                    .bind(cx)
                    .as_sym()
                    .map(|sym| String::from_utf8_lossy(sym.name_bytes()).into_owned())
                    .unwrap_or_default();
                let cls_s = String::from_utf8_lossy(&class_bytes);
                return Err(cx.error(&format!(
                    "no matching method for function '{fn_name}' (argument '{arg_name}', with class \"{cls_s}\")"
                )));
            }
            out.set(cx, cx.nil());
            return Ok(());
        }
        if !is_function_type(method.bind(cx).sexptype()) {
            let nil = s.root(cx, cx.nil());
            return do_dispatch(cx, nil, ev, method, first_try, eval_args, out);
        }
        out.set(cx, method.bind(cx));
        Ok(())
    })
}

// R: methods_list_dispatch.c:R_selectByPackage
#[cold]
#[inline(never)]
fn select_by_package(cx: &mut Cx, table: Root<'_>, classes: Root<'_>, nargs: usize, out: Out<'_>) -> RResult<bool> {
    let mut label = Vec::new();
    for i in 0..nargs {
        if i > 0 {
            label.push(b'#');
        }
        let pkg_bytes = cx.scope(|cx, s| -> RResult<Vec<u8>> {
            let elt = classes.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i);
            match robigo_rtbuiltins::attrib::get_value(elt, b"package") {
                Some(pkg) => {
                    let pkg_r = s.root(cx, pkg);
                    as_char_bytes(cx, pkg_r)
                }
                None => Ok(b"base".to_vec()),
            }
        })?;
        label.extend_from_slice(&pkg_bytes);
    }
    cx.scope(|cx, s| {
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&label)?.into())))?;
        find_var_in_frame(cx, table, sym, out)
    })
}

// R: methods_list_dispatch.c:do_inherited_table
#[cold]
#[inline(never)]
fn do_inherited_table(
    cx: &mut Cx,
    class_objs: Root<'_>,
    fdef: Root<'_>,
    mtable: Root<'_>,
    ev: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let sy = syms(cx);
    cx.scope(|cx, s| {
        ensure_state(cx);
        let cached = state(cx).f_inherit_for_dispatch.borrow().as_ref().map(|g| g.bind(cx).sexp());
        let f = match cached {
            // SAFETY: preserved by `Global`.
            Some(p) => s.root(cx, unsafe { Ref::from_sexp(p, cx) }),
            None => {
                let mns = robigo_rt::s4::methods_namespace(cx, s);
                let dot_find = sym_root(cx, s, sy.inherit_for_dispatch);
                let found = s.capture(cx, |cx, o| cx.find_fun3(dot_find, mns, None, o))?;
                let g = cx.global(found.bind(cx));
                let prev = state(cx).f_inherit_for_dispatch.borrow_mut().replace(g);
                if let Some(old) = prev {
                    cx.release_global(old);
                }
                found
            }
        };
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let a3 = cx.cons(mtable.bind(cx), cx.nil())?;
                let a2 = cx.cons(fdef.bind(cx), a3)?;
                let a1 = cx.cons(class_objs.bind(cx), a2)?;
                mk_lang(cx, f.bind(cx), a1)
            })
        })?;
        cx.eval_call(call, ev, out)
    })
}

// R: methods_list_dispatch.c:dots_class
#[cold]
#[inline(never)]
fn dots_class(cx: &mut Cx, ev: Root<'_>, fname: Root<'_>, arg_sym: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sy = syms(cx);
    cx.scope(|cx, s| {
        ensure_state(cx);
        let cached = state(cx).dots_class_call.borrow().as_ref().map(|g| g.bind(cx).sexp());
        let call = match cached {
            // SAFETY: preserved by `Global`.
            Some(p) => s.root(cx, unsafe { Ref::from_sexp(p, cx) }),
            None => {
                let mns = robigo_rt::s4::methods_namespace(cx, s);
                let dot_find = sym_root(cx, s, sy.dots_class);
                let f = s.capture(cx, |cx, o| cx.find_fun3(dot_find, mns, None, o))?;
                let c = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(f.bind(cx), symref(cx, sy.dots))))?;
                let g = cx.global(c.bind(cx));
                let prev = state(cx).dots_class_call.borrow_mut().replace(g);
                if let Some(old) = prev {
                    cx.release_global(old);
                }
                c
            }
        };
        eval_arg_with_cleanup(cx, call, ev, fname, arg_sym, out)
    })
}

// R: methods_list_dispatch.c:do_mtable
#[cold]
#[inline(never)]
fn do_mtable(cx: &mut Cx, fdef: Root<'_>, ev: Root<'_>) -> RResult<()> {
    let sy = syms(cx);
    cx.scope(|cx, s| {
        ensure_state(cx);
        let cached = state(cx).f_get_methods_table.borrow().as_ref().map(|g| g.bind(cx).sexp());
        let f = match cached {
            // SAFETY: preserved by `Global`.
            Some(p) => s.root(cx, unsafe { Ref::from_sexp(p, cx) }),
            None => {
                let mns = robigo_rt::s4::methods_namespace(cx, s);
                let dot_find = sym_root(cx, s, sy.get_methods_table);
                let found = s.capture(cx, |cx, o| cx.find_fun3(dot_find, mns, None, o))?;
                let g = cx.global(found.bind(cx));
                let prev = state(cx).f_get_methods_table.borrow_mut().replace(g);
                if let Some(old) = prev {
                    cx.release_global(old);
                }
                found
            }
        };
        let call = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(f.bind(cx), fdef.bind(cx))))?;
        let out = s.out(cx);
        cx.eval_call(call, ev, out)
    })
}

fn exec_dispatched_method(cx: &mut Cx, f: Root<'_>, fname: Root<'_>, ev: Root<'_>, out: Out<'_>) -> RResult<()> {
    match f.bind(cx).sexptype() {
        CLOSXP => {
            if robigo_rtbuiltins::attrib::inherits(f.bind(cx), b"internalDispatchMethod") {
                let def = robigo_rt::s4::deferred_default_method(cx);
                out.set(cx, symref(cx, def));
                Ok(())
            } else {
                cx.scope(|cx, s| {
                    let f = if f.bind(cx).is_object() {
                        s.capture(cx, |cx, o| load_method(cx, f, fname, ev, o))?
                    } else {
                        f
                    };
                    robigo_rt::s4::exec_method(cx, f, ev, out)
                })
            }
        }
        SPECIALSXP | BUILTINSXP => {
            let def = robigo_rt::s4::deferred_default_method(cx);
            out.set(cx, symref(cx, def));
            Ok(())
        }
        _ => Err(cx.error("invalid object (non-function) used as method")),
    }
}

// ---- Rust callbacks registered with `robigo_rt::s4` ----------------------

enum DispatchClassArg<'s> {
    Missing,
    ClassObj(Root<'s>),
    Val(Root<'s>),
}

#[cold]
#[inline(never)]
fn materialize_dispatch_classes<'s>(cx: &mut Cx, s: Scope<'s>, items: &[DispatchClassArg<'_>]) -> RResult<Root<'s>> {
    let mut resolved: Vec<Root<'s>> = Vec::with_capacity(items.len());
    for item in items {
        let cls = match *item {
            DispatchClassArg::Missing => {
                ensure_state(cx);
                let p = state(cx).s_missing.borrow().as_ref().map(|g| g.bind(cx).sexp());
                match p {
                    // SAFETY: preserved by `Global`.
                    Some(m) => s.root(cx, unsafe { Ref::from_sexp(m, cx) }),
                    None => s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"missing", Encoding::Native)))?,
                }
            }
            DispatchClassArg::ClassObj(r) => s.root(cx, r.bind(cx)),
            DispatchClassArg::Val(arg) => data_class_single(cx, s, arg)?,
        };
        resolved.push(cls);
    }
    s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<Ref<'_>>(resolved.len())?;
            for (i, r) in resolved.iter().enumerate() {
                v.set(i, r.bind(cx));
            }
            Ok(v.finish().into())
        })
    })
}

#[cold]
#[inline(never)]
fn dispatch_generic_miss(
    cx: &mut Cx,
    items: &[DispatchClassArg<'_>],
    pkg_table: Option<Root<'_>>,
    fdef: Root<'_>,
    mtable: Root<'_>,
    ev: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let classes = materialize_dispatch_classes(cx, s, items)?;
        if let Some(tbl) = pkg_table {
            let m2_out = s.out(cx);
            let m2 = m2_out.root();
            if select_by_package(cx, tbl, classes, items.len(), m2_out)? {
                out.set(cx, m2.bind(cx));
                return Ok(());
            }
        }
        do_inherited_table(cx, classes, fdef, mtable, ev, out)
    })
}

#[cold]
#[inline(never)]
fn dispatch_generic_bad_fdef(cx: &mut Cx, fdef: Root<'_>) -> RResult<()> {
    let cls = class_string(cx, fdef)?;
    Err(cx.error(&format!("expected a generic function or a primitive for dispatch, got an object of class \"{cls}\"")))
}

// R: methods_list_dispatch.c:R_dispatchGeneric
fn r_dispatch_generic(cx: &mut Cx, fname: Root<'_>, ev: Root<'_>, fdef: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sy = syms(cx);
    cx.scope(|cx, s| {
        let (fdef, f_env) = match fdef.bind(cx).view() {
            View::Closure(c) => {
                let env_r = s.root(cx, c.env());
                (fdef, env_r)
            }
            View::Special(_) | View::Builtin(_) => {
                // SAFETY: `fdef` is a live primitive SEXP of this isolate.
                let pg = unsafe { robigo_rt::s4::primitive_generic(cx, fdef.bind(cx).sexp()) };
                // SAFETY: live object from `S4State`.
                let pg_r = s.root(cx, unsafe { Ref::from_sexp(pg, cx) });
                let View::Closure(c) = pg_r.bind(cx).view() else {
                    let fn_bytes = as_char_bytes(cx, fname)?;
                    let fn_name = String::from_utf8_lossy(&fn_bytes);
                    return Err(cx.error(&format!("failed to get the generic for the primitive \"{fn_name}\"")));
                };
                let env_r = s.root(cx, c.env());
                (pg_r, env_r)
            }
            _ => return dispatch_generic_bad_fdef(cx, fdef),
        };

        let lookup_in_fenv = |cx: &mut Cx, sym_sexp: Sexp| -> RResult<Option<Root<'_>>> {
            if let Some(opt) = frame_var_fast(cx, f_env.bind(cx), sym_sexp) {
                return Ok(opt.map(|r| s.root(cx, r)));
            }
            let sym_r = sym_root(cx, s, sym_sexp);
            let vo = s.out(cx);
            let vr = vo.root();
            if find_var_in_frame(cx, f_env, sym_r, vo)? { Ok(Some(vr)) } else { Ok(None) }
        };

        let mut mtable_opt = lookup_in_fenv(cx, sy.all_mtable)?;
        if mtable_opt.is_none() {
            do_mtable(cx, fdef, ev)?;
            mtable_opt = lookup_in_fenv(cx, sy.all_mtable)?;
        }
        let sigargs_opt = lookup_in_fenv(cx, sy.sig_args)?;
        let siglen_opt = lookup_in_fenv(cx, sy.sig_length)?;

        let (Some(mtable), Some(sigargs), Some(siglength)) = (mtable_opt, sigargs_opt, siglen_opt) else {
            return Err(cx.error(
                "generic seems not to have been initialized for table dispatch---need to have '.SigArgs' and '.AllMtable' assigned in its environment",
            ));
        };

        let nargs_i = match siglength.bind(cx).view() {
            View::Int(v) if v.len() == 1 && v.get(0) != robigo_heap::NA_INTEGER => v.get(0),
            View::Real(v) if v.len() == 1 && v.get(0).is_finite() => v.get(0) as i32,
            _ => robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, siglength)?,
        };
        let nargs = if nargs_i < 0 { 0usize } else { nargs_i as usize };
        let sigargs_len = sigargs.bind(cx).len().unwrap_or(0);
        if nargs > sigargs_len {
            return Err(cx.error("'.SigArgs' is shorter than '.SigLength' says it should be"));
        }

        let mut inline_items: [DispatchClassArg<'_>; 4] = [
            DispatchClassArg::Missing,
            DispatchClassArg::Missing,
            DispatchClassArg::Missing,
            DispatchClassArg::Missing,
        ];
        let mut heap_items: Vec<DispatchClassArg<'_>> = if nargs > 4 { Vec::with_capacity(nargs) } else { Vec::new() };
        let mut label = LabelBuf::new();

        for i in 0..nargs {
            if i > 0 {
                label.push_byte(b'#');
            }
            let arg_sym = {
                let v = sigargs.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i);
                s.root(cx, v)
            };
            let item = if is_missing_arg(cx, arg_sym, ev)? {
                label.push_slice(b"missing");
                DispatchClassArg::Missing
            } else if arg_sym.bind(cx).sexp() == sy.dots {
                let this_class = s.capture(cx, |cx, o| dots_class(cx, ev, fname, arg_sym, o))?;
                if let Some(sv) = this_class.bind(cx).as_vector::<Char<'_>>()
                    && !sv.is_empty()
                {
                    label.push_slice(sv.get(0).bytes());
                } else {
                    let cbytes = as_char_bytes(cx, this_class)?;
                    label.push_slice(&cbytes);
                }
                DispatchClassArg::ClassObj(this_class)
            } else {
                let arg = s.capture(cx, |cx, o| eval_arg_with_cleanup(cx, arg_sym, ev, fname, arg_sym, o))?;
                if let Some((cbytes, cls_opt)) = class_bytes_fast(cx, arg.bind(cx)) {
                    label.push_slice(cbytes);
                    match cls_opt {
                        Some(cls_ref) => DispatchClassArg::ClassObj(s.root(cx, cls_ref)),
                        None => DispatchClassArg::Val(arg),
                    }
                } else {
                    let this_class = data_class_single(cx, s, arg)?;
                    if let Some(sv) = this_class.bind(cx).as_vector::<Char<'_>>()
                        && !sv.is_empty()
                    {
                        label.push_slice(sv.get(0).bytes());
                    } else {
                        let cbytes = as_char_bytes(cx, this_class)?;
                        label.push_slice(&cbytes);
                    }
                    DispatchClassArg::ClassObj(this_class)
                }
            };
            if nargs <= 4 {
                inline_items[i] = item;
            } else {
                heap_items.push(item);
            }
        }

        let items_slice = if nargs <= 4 { &inline_items[..nargs] } else { &heap_items[..] };
        let label_bytes = label.as_slice();
        let method_opt: Option<Root<'_>> = if let Some(sym) = cx.find_symbol(label_bytes) {
            let sym_sexp = sym.as_ref().sexp();
            if let Some(opt) = frame_var_fast(cx, mtable.bind(cx), sym_sexp) {
                opt.map(|r| s.root(cx, r))
            } else {
                let label_sym = sym_root(cx, s, sym_sexp);
                let m_out = s.out(cx);
                let m_r = m_out.root();
                if find_var_in_frame(cx, mtable, label_sym, m_out)? { Some(m_r) } else { None }
            }
        } else {
            None
        };

        let method = match method_opt {
            Some(m) if m.bind(cx).sexptype() != ENVSXP => m,
            pkg_or_none => {
                s.capture(cx, |cx, o| dispatch_generic_miss(cx, items_slice, pkg_or_none, fdef, mtable, ev, o))?
            }
        };
        exec_dispatched_method(cx, method, fname, ev, out)
    })
}

// R: methods_list_dispatch.c:R_standardGeneric
fn r_standard_generic(cx: &mut Cx, fname: Root<'_>, ev: Root<'_>, fdef: Root<'_>, out: Out<'_>) -> RResult<()> {
    ensure_state(cx);
    if !state(cx).initialized.get() {
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            let o = s.out(cx);
            r_init_method_dispatch_impl(cx, nil, o)
        })?;
    }
    let sy = syms(cx);
    cx.scope(|cx, s| {
        let fsym = if fname.bind(cx).sexptype() == SYMSXP {
            fname
        } else {
            let bytes = check_single_string(cx, fname, true, "The function name in the call to standardGeneric")?;
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))?
        };
        let (f_env, mlist) = match fdef.bind(cx).view() {
            View::Closure(c) => {
                let f_env = s.root(cx, c.env());
                let dot_m = sym_root(cx, s, sy.dot_methods);
                let o = s.out(cx);
                let ml = o.root();
                if !find_var(cx, f_env, dot_m, o)? {
                    let nil = s.root(cx, cx.nil());
                    (f_env, nil)
                } else {
                    (f_env, ml)
                }
            }
            View::Special(_) | View::Builtin(_) => {
                let f_env = s.root(cx, cx.base_env());
                // SAFETY: `fdef` is a live primitive SEXP of this isolate.
                let ml_sexp = unsafe { robigo_rt::s4::primitive_methods(cx, fdef.bind(cx).sexp()) };
                // SAFETY: live object from `S4State`.
                let ml = s.root(cx, unsafe { Ref::from_sexp(ml_sexp, cx) });
                (f_env, ml)
            }
            _ => {
                let fn_bytes = as_char_bytes(cx, fsym)?;
                let fn_name = String::from_utf8_lossy(&fn_bytes);
                let cls = class_string(cx, fdef)?;
                return Err(cx.error(&format!(
                    "invalid generic function object for method selection for function '{fn_name}': expected a function or a primitive, got an object of class \"{cls}\""
                )));
            }
        };

        let mut f = match mlist.bind(cx).sexptype() {
            NILSXP | CLOSXP | SPECIALSXP | BUILTINSXP => mlist,
            _ => s.capture(cx, |cx, o| do_dispatch(cx, fname, ev, mlist, true, true, o))?,
        };
        if f.bind(cx).sexptype() == NILSXP {
            let value = s.capture(cx, |cx, o| s_methods_list_select(cx, fname, ev, mlist, f_env, o))?;
            if value.bind(cx).sexptype() == NILSXP {
                let fn_bytes = as_char_bytes(cx, fname)?;
                let fn_name = String::from_utf8_lossy(&fn_bytes);
                return Err(cx.error(&format!(
                    "no direct or inherited method for function '{fn_name}' for this call"
                )));
            }
            f = s.capture(cx, |cx, o| do_dispatch(cx, fname, ev, value, false, true, o))?;
        }
        if f.bind(cx).is_object() {
            f = s.capture(cx, |cx, o| load_method(cx, f, fname, ev, o))?;
        }
        match f.bind(cx).sexptype() {
            CLOSXP => {
                if robigo_rtbuiltins::attrib::inherits(f.bind(cx), b"internalDispatchMethod") {
                    let def = robigo_rt::s4::deferred_default_method(cx);
                    out.set(cx, symref(cx, def));
                    Ok(())
                } else {
                    robigo_rt::s4::exec_method(cx, f, ev, out)
                }
            }
            SPECIALSXP | BUILTINSXP => {
                let def = robigo_rt::s4::deferred_default_method(cx);
                out.set(cx, symref(cx, def));
                Ok(())
            }
            _ => Err(cx.error("invalid object (non-function) used as method")),
        }
    })
}

// R: methods_list_dispatch.c:R_quick_dispatch
fn r_quick_dispatch(
    cx: &mut Cx,
    args_list: Root<'_>,
    generic_env: Root<'_>,
    _fdef: Root<'_>,
    out: Out<'_>,
) -> RResult<bool> {
    if generic_env.bind(cx).sexptype() != ENVSXP {
        out.set(cx, cx.nil());
        return Ok(false);
    }
    let sy = syms(cx);
    cx.scope(|cx, s| {
        let mtable = match frame_var_fast(cx, generic_env.bind(cx), sy.all_mtable) {
            Some(Some(r)) => s.root(cx, r),
            Some(None) => {
                out.set(cx, cx.nil());
                return Ok(false);
            }
            None => {
                let all_mt_sym = sym_root(cx, s, sy.all_mtable);
                let mt_out = s.out(cx);
                let mt = mt_out.root();
                if !find_var_in_frame(cx, generic_env, all_mt_sym, mt_out)? {
                    out.set(cx, cx.nil());
                    return Ok(false);
                }
                mt
            }
        };
        if mtable.bind(cx).sexptype() != ENVSXP {
            out.set(cx, cx.nil());
            return Ok(false);
        }
        let sl_obj = match frame_var_fast(cx, generic_env.bind(cx), sy.sig_length) {
            Some(Some(r)) => s.root(cx, r),
            Some(None) => {
                out.set(cx, cx.nil());
                return Ok(false);
            }
            None => {
                let sl_sym = sym_root(cx, s, sy.sig_length);
                let sl_out = s.out(cx);
                let sl = sl_out.root();
                if !find_var_in_frame(cx, generic_env, sl_sym, sl_out)? {
                    out.set(cx, cx.nil());
                    return Ok(false);
                }
                sl
            }
        };
        let nsig: i32 = match sl_obj.bind(cx).view() {
            View::Real(v) if !v.is_empty() => v.get(0) as i32,
            View::Int(v) if !v.is_empty() => v.get(0),
            _ => {
                out.set(cx, cx.nil());
                return Ok(false);
            }
        };
        const NBUF: usize = 200;
        let mut buf = [0u8; NBUF];
        let mut blen: usize = 0;
        let mut nargs: i32 = 0;
        let mut cur = args_list;
        let mns = methods_ns_root(cx, s);
        let missing_sexp = cx.missing_arg().sexp();
        while cur.bind(cx).sexptype() != NILSXP && nargs < nsig {
            let (car_r, cdr_r) = match cur.bind(cx).as_cons() {
                Some(c) => (s.root(cx, c.car()), s.root(cx, c.cdr())),
                None => break,
            };
            cur = cdr_r;
            let obj = if car_r.bind(cx).sexptype() == PROMSXP {
                if let View::Promise(p) = car_r.bind(cx).view()
                    && !p.is_unboxed()
                    && p.value().sexp() != cx.unbound().sexp()
                {
                    s.root(cx, p.value())
                } else {
                    s.capture(cx, |cx, o| robigo_rt::eval(cx, car_r, mns, o))?
                }
            } else {
                car_r
            };
            let mut append_bytes = |cls: &[u8]| -> bool {
                let sep = usize::from(blen > 0);
                if blen + sep + cls.len() + 2 > NBUF {
                    return false;
                }
                if sep != 0 {
                    buf[blen] = b'#';
                    blen += 1;
                }
                buf[blen..blen + cls.len()].copy_from_slice(cls);
                blen += cls.len();
                true
            };
            let ok = if obj.bind(cx).sexp() == missing_sexp {
                append_bytes(b"missing")
            } else if let Some((cbytes, _)) = class_bytes_fast(cx, obj.bind(cx)) {
                append_bytes(cbytes)
            } else {
                let dc = data_class_single(cx, s, obj)?;
                let dc_ref = dc.bind(cx);
                let cbytes =
                    dc_ref.as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0).bytes()).unwrap_or(b"");
                append_bytes(cbytes)
            };
            if !ok {
                out.set(cx, cx.nil());
                return Ok(false);
            }
            nargs += 1;
        }
        while nargs < nsig {
            if blen + 1 + b"missing".len() + 2 > NBUF {
                out.set(cx, cx.nil());
                return Ok(false);
            }
            buf[blen] = b'#';
            blen += 1;
            buf[blen..blen + b"missing".len()].copy_from_slice(b"missing");
            blen += b"missing".len();
            nargs += 1;
        }
        let Some(sym) = cx.find_symbol(&buf[..blen]) else {
            out.set(cx, cx.nil());
            return Ok(false);
        };
        let sym_sexp = sym.as_ref().sexp();
        if let Some(opt) = frame_var_fast(cx, mtable.bind(cx), sym_sexp) {
            return match opt {
                Some(v) => {
                    out.set(cx, v);
                    Ok(true)
                }
                None => {
                    out.set(cx, cx.nil());
                    Ok(false)
                }
            };
        }
        let sym_r = sym_root(cx, s, sym_sexp);
        let vo = s.out(cx);
        let vr = vo.root();
        let found = find_var_in_frame(cx, mtable, sym_r, vo)?;
        if !found {
            out.set(cx, cx.nil());
            return Ok(false);
        }
        out.set(cx, vr.bind(cx));
        Ok(true)
    })
}

// R: methods_list_dispatch.c:R_quick_method_check
fn r_quick_method_check(
    cx: &mut Cx,
    args_list: Root<'_>,
    mlist: Root<'_>,
    _fdef: Root<'_>,
    out: Out<'_>,
) -> RResult<bool> {
    if mlist.bind(cx).sexptype() == NILSXP {
        out.set(cx, cx.nil());
        return Ok(false);
    }
    let s_all = syms(cx).all_methods;
    cx.scope(|cx, s| {
        let slot_sym = sym_root(cx, s, s_all);
        let mut methods = s.capture(cx, |cx, o| robigo_rt::s4::do_slot(cx, mlist, slot_sym, o))?;
        if methods.bind(cx).sexptype() == NILSXP {
            out.set(cx, cx.nil());
            return Ok(false);
        }
        let mns = methods_ns_root(cx, s);
        let mut cur = args_list;
        while cur.bind(cx).sexptype() != NILSXP && methods.bind(cx).sexptype() != NILSXP {
            let (car_r, cdr_r) = match cur.bind(cx).as_cons() {
                Some(c) => (s.root(cx, c.car()), s.root(cx, c.cdr())),
                None => break,
            };
            cur = cdr_r;
            let obj = if car_r.bind(cx).sexptype() == PROMSXP {
                s.capture(cx, |cx, o| robigo_rt::eval(cx, car_r, mns, o))?
            } else {
                car_r
            };
            let dc = data_class_single(cx, s, obj)?;
            let cls_bytes = dc
                .bind(cx)
                .as_vector::<Char<'_>>()
                .filter(|v| !v.is_empty())
                .map(|v| v.get(0).bytes().to_vec())
                .unwrap_or_default();
            let val = s.capture(cx, |cx, o| element_named(cx, methods, &cls_bytes, o))?;
            let vt = val.bind(cx).sexptype();
            if vt == NILSXP || is_function_type(vt) {
                out.set(cx, val.bind(cx));
                return Ok(vt != NILSXP);
            }
            methods = s.capture(cx, |cx, o| robigo_rt::s4::do_slot(cx, val, slot_sym, o))?;
        }
        out.set(cx, cx.nil());
        Ok(false)
    })
}

// ---- 26 CallEntries ------------------------------------------------------

// R: methods_list_dispatch.c:R_M_setPrimitiveMethods
#[cold]
fn r_m_set_primitive_methods(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    robigo_rt::s4::set_prim_method(cx, args[0], args[1], args[2], args[3], args[4], out)
}

// R: methods_list_dispatch.c:R_clear_method_selection
#[cold]
fn r_clear_method_selection(
    cx: &mut Cx,
    _call: Root<'_>,
    _args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    out.set(cx, cx.nil());
    Ok(())
}

// R: class_support.c:R_dummy_extern_place
#[cold]
fn r_dummy_extern_place(
    cx: &mut Cx,
    _call: Root<'_>,
    _args: &[Root<'_>],
    _env: Root<'_>,
    _out: Out<'_>,
) -> RResult<()> {
    Err(cx.error("calling the C routine used as an initializer for 'externalptr' objects"))
}

// R: methods_list_dispatch.c:R_el_named
#[cold]
fn r_el_named(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let what = as_char_bytes(cx, args[1])?;
    element_named(cx, args[0], &what, out)
}

// R: class_support.c:R_externalptr_prototype_object
#[cold]
fn r_externalptr_prototype_object(
    cx: &mut Cx,
    _call: Root<'_>,
    _args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let addr = r_dummy_extern_place as *const c_void as usize;
    cx.build(out, |cx| cx.extptr(addr, cx.nil(), cx.nil()))
}

// R: methods_list_dispatch.c:R_getClassFromCache
fn r_get_class_from_cache(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let class = args[0];
    let table = args[1];
    let ty = class.bind(cx).sexptype();
    if ty == STRSXP {
        let Some(sv) = class.bind(cx).as_vector::<Char<'_>>() else {
            return Err(cx.error("unsupported ALTREP character vector"));
        };
        if sv.is_empty() {
            out.set(cx, cx.nil());
            return Ok(());
        }
        let first = sv.get(0);
        // Fast zero-scope path for non-empty ASCII class names in plain environment
        // cache tables (#1223): avoids `cx.scope`, `install_tr_char`, and
        // `find_var_in_frame` rooting on 7,000+ calls/load. Empty strings fall
        // through to `install_tr_char` for R's zero-length variable name error.
        if first.as_ref().sexp() != cx.na_string().as_ref().sexp()
            && !first.bytes().is_empty()
            && first.is_ascii()
            && first.enc() != robigo_rtcore::Encoding::Bytes
            && let View::Env(tbl_env) = table.bind(cx).view()
            && !table.bind(cx).is_object()
        {
            let Some(sym) = cx.find_symbol(first.bytes()) else {
                out.set(cx, cx.nil());
                return Ok(());
            };
            match cx.frame_binding(tbl_env, sym) {
                robigo_rtcore::Lookup::Unbound => {
                    out.set(cx, cx.nil());
                    return Ok(());
                }
                robigo_rtcore::Lookup::Bound(b) => {
                    if let robigo_rtcore::BindingValue::Value(v) = b.get(cx)
                        && v.sexptype() != PROMSXP
                    {
                        // Mirrors the package check in the `cx.scope` slow path below;
                        // keep the two in sync. Nothing in this window allocates, so
                        // `v` remains live until `out.set` roots it.
                        let mismatch =
                            robigo_rtbuiltins::attrib::get_value(class.bind(cx), b"package").is_some_and(|pkg| {
                                pkg.sexptype() == STRSXP
                                    && robigo_rtbuiltins::attrib::get_value(v, b"package").is_some_and(|def_pkg| {
                                        def_pkg.as_vector::<Char<'_>>().is_some_and(|dpv| {
                                            dpv.len() == 1
                                                && pkg.as_vector::<Char<'_>>().is_some_and(|pv| {
                                                    !pv.is_empty()
                                                        && dpv.get(0).as_ref().sexp() != pv.get(0).as_ref().sexp()
                                                })
                                        })
                                    })
                            });
                        if mismatch {
                            out.set(cx, cx.nil());
                        } else {
                            out.set(cx, v);
                        }
                        return Ok(());
                    }
                }
                robigo_rtcore::Lookup::Special => {}
            }
        }
        let first_sexp = first.as_ref().sexp();
        cx.scope(|cx, s| {
            let pkg_root = robigo_rtbuiltins::attrib::get_value(class.bind(cx), b"package").map(|p| s.root(cx, p));
            // SAFETY: `first_sexp` is a live CHARSXP element of rooted `class`.
            let first_root = s.root(cx, unsafe { Ref::from_sexp(first_sexp, cx) });
            let sym_sexp = crate::sysutils::install_tr_char(cx, s, first_root)?;
            // SAFETY: `sym_sexp` is a live SYMSXP returned by `install_tr_char`.
            let sym = s.root(cx, unsafe { Ref::from_sexp(sym_sexp, cx) });
            let val_out = s.out(cx);
            let value = val_out.root();
            if !find_var_in_frame(cx, table, sym, val_out)? {
                out.set(cx, cx.nil());
                return Ok(());
            }
            if let Some(pkg) = pkg_root
                && pkg.bind(cx).sexptype() == STRSXP
                && let Some(def_pkg) = robigo_rtbuiltins::attrib::get_value(value.bind(cx), b"package")
                && let Some(dpv) = def_pkg.as_vector::<Char<'_>>()
                && dpv.len() == 1
                && let Some(pv) = pkg.bind(cx).as_vector::<Char<'_>>()
                && !pv.is_empty()
                && dpv.get(0).as_ref().sexp() != pv.get(0).as_ref().sexp()
            {
                out.set(cx, cx.nil());
                return Ok(());
            }
            out.set(cx, value.bind(cx));
            Ok(())
        })
    } else if ty != OBJSXP {
        Err(cx.error("class should be either a character-string name or a class definition"))
    } else {
        out.set(cx, class.bind(cx));
        Ok(())
    }
}

// R: methods_list_dispatch.c:get_generic, R_getGeneric
fn r_get_generic(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let name = args[0];
    let must_find = args[1];
    let env = args[2];
    let package = args[3];
    if name.bind(cx).sexptype() != SYMSXP {
        check_single_string(cx, name, true, "The argument \"f\" to getGeneric")?;
    }
    check_single_string(cx, package, false, "The argument \"package\" to getGeneric")?;
    cx.scope(|cx, s| {
        let sym = if name.bind(cx).sexptype() == SYMSXP {
            name
        } else {
            let ch_sexp = crate::attrib::as_char(cx, s, name)?;
            // SAFETY: live CHARSXP returned by `as_char`.
            let ch_r = unsafe { Ref::from_sexp(ch_sexp, cx) };
            let c = ch_r.as_char().unwrap();
            let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map(|b| b.into_owned())
                .unwrap_or_else(|_| c.bytes().to_vec());
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&b)?.into())))?
        };
        let pkg_bytes = package
            .bind(cx)
            .as_vector::<Char<'_>>()
            .filter(|v| !v.is_empty())
            .map(|v| v.get(0).bytes().to_vec())
            .unwrap_or_default();

        let mut rho = env;
        let mut generic: Option<Root<'_>> = None;
        while rho.bind(cx).sexptype() != NILSXP {
            let vo = s.out(cx);
            let mut vl = vo.root();
            if find_var_in_frame(cx, rho, sym, vo)? {
                if vl.bind(cx).sexptype() == PROMSXP {
                    vl = s.capture(cx, |cx, o| robigo_rt::eval(cx, vl, rho, o))?;
                }
                let is_gen = vl.bind(cx).sexptype() == CLOSXP
                    && robigo_rtbuiltins::attrib::get_value(vl.bind(cx), b"generic").is_some();
                let mut ok = false;
                if is_gen {
                    if !pkg_bytes.is_empty() {
                        let gpkg = match robigo_rtbuiltins::attrib::get_value(vl.bind(cx), b"package") {
                            Some(p) => s.root(cx, p),
                            None => s.root(cx, cx.nil()),
                        };
                        let gpkg_bytes =
                            check_single_string(cx, gpkg, false, "The \"package\" slot in generic function object")?;
                        ok = gpkg_bytes == pkg_bytes;
                    } else {
                        ok = true;
                    }
                }
                if ok {
                    generic = Some(vl);
                    break;
                }
            }
            if rho.bind(cx).sexptype() != ENVSXP {
                break;
            }
            // SAFETY: live ENVSXP.
            let parent = unsafe { robigo_heap::env::enclos(rho.bind(cx).sexp()) };
            // SAFETY: live parent environment or nil.
            rho = s.root(cx, unsafe { Ref::from_sexp(parent, cx) });
        }

        if generic.is_none() {
            // look in base
            let base = s.root(cx, cx.base_env());
            let vo = s.out(cx);
            let vl = vo.root();
            if find_var_in_frame(cx, base, sym, vo)? {
                let is_gen = vl.bind(cx).sexptype() == CLOSXP
                    && robigo_rtbuiltins::attrib::get_value(vl.bind(cx), b"generic").is_some();
                if is_gen {
                    if !pkg_bytes.is_empty() {
                        let gpkg = match robigo_rtbuiltins::attrib::get_value(vl.bind(cx), b"package") {
                            Some(p) => s.root(cx, p),
                            None => s.root(cx, cx.nil()),
                        };
                        let gpkg_bytes =
                            check_single_string(cx, gpkg, false, "The \"package\" slot in generic function object")?;
                        if gpkg_bytes == pkg_bytes {
                            generic = Some(vl);
                        }
                    } else {
                        generic = Some(vl);
                    }
                }
            }
        }

        match generic {
            Some(g) => {
                out.set(cx, g.bind(cx));
                Ok(())
            }
            None => {
                if robigo_rtbuiltins::util::as_logical(cx, must_find.bind(cx)) != 0 {
                    let nb = as_char_bytes(cx, name)?;
                    let ns = String::from_utf8_lossy(&nb);
                    if env.bind(cx).sexp() == cx.global_env().sexp() {
                        return Err(cx.error(&format!("no generic function definition found for '{ns}'")));
                    }
                    return Err(cx.error(&format!(
                        "no generic function definition found for '{ns}' in the supplied environment"
                    )));
                }
                out.set(cx, cx.nil());
                Ok(())
            }
        }
    })
}

// R: slot.c:R_get_slot
#[cold]
fn r_get_slot(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::s4::do_slot(cx, args[0], args[1], out)
}

// R: slot.c:R_hasSlot
#[cold]
fn r_has_slot(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let has = robigo_rt::s4::has_slot(cx, args[0], args[1])?;
    out.set(cx, cx.logical_value(has as i32));
    Ok(())
}

// R: methods_list_dispatch.c:R_identC
#[cold]
fn r_ident_c(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let e1 = args[0].bind(cx);
    let e2 = args[1].bind(cx);
    let eq = match (e1.as_vector::<Char<'_>>(), e2.as_vector::<Char<'_>>()) {
        (Some(v1), Some(v2)) if v1.len() == 1 && v2.len() == 1 => {
            v1.get(0).as_ref().sexp() == v2.get(0).as_ref().sexp()
        }
        _ => false,
    };
    out.set(cx, cx.logical_value(eq as i32));
    Ok(())
}

// R: methods_list_dispatch.c:R_initMethodDispatch
#[cold]
fn r_init_method_dispatch(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    r_init_method_dispatch_impl(cx, args[0], out)
}

#[cold]
fn r_init_method_dispatch_impl(cx: &mut Cx, envir: Root<'_>, out: Out<'_>) -> RResult<()> {
    ensure_state(cx);
    if envir.bind(cx).sexptype() != NILSXP {
        let g = cx.global(envir.bind(cx));
        let prev = state(cx).methods_ns.borrow_mut().replace(g);
        if let Some(old) = prev {
            cx.release_global(old);
        }
    }
    if state(cx).methods_ns.borrow().is_none() {
        let g = cx.global(cx.global_env());
        *state(cx).methods_ns.borrow_mut() = Some(g);
    }
    if state(cx).initialized.get() {
        out.set(cx, envir.bind(cx));
        return Ok(());
    }

    let sy = syms(cx);
    cx.scope(|cx, s| {
        let s_missing = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, cx.mk_char(b"missing", Encoding::Native)?);
                let pkg = cx.mk_string(b"methods", Encoding::Native)?;
                let attrs = cx.cons_tagged(pkg, cx.nil(), cx.sym(RSym::Package))?;
                v.set_attrib(attrs);
                Ok(v.finish().into())
            })
        })?;
        set_global(cx, |st| &st.s_missing, s_missing);

        let mns = methods_ns_root(cx, s);
        let table_on = state(cx).table_dispatch_on.get();
        let (std_fn, std_kind) = std_gen_pair(table_on);
        let (quick_fn, quick_kind) = quick_pair(table_on);
        robigo_rt::s4::set_standard_generic_rust(cx, std_fn, std_kind, Some(mns));
        robigo_rt::s4::set_quick_method_check_rust(cx, quick_fn, quick_kind);

        let short_sym = sym_root(cx, s, sy.short_skeletons);
        let so = s.out(cx);
        let short_sk = so.root();
        let has_short = find_var(cx, mns, short_sym, so)?;
        if has_short && short_sk.bind(cx).sexptype() == PROMSXP {
            let fo = s.out(cx);
            robigo_rt::eval(cx, short_sk, mns, fo)?;
        }

        let empty_sym = sym_root(cx, s, sy.empty_skeletons);
        let eo = s.out(cx);
        let empty_sk = eo.root();
        let has_empty = find_var(cx, mns, empty_sym, eo)?;
        if has_empty && empty_sk.bind(cx).sexptype() == PROMSXP {
            let fo = s.out(cx);
            robigo_rt::eval(cx, empty_sk, mns, fo)?;
        }

        if !has_short || !has_empty {
            return Err(cx.error(
                "could not find the skeleton calls for 'methods' (package detached?): expect very bad things to happen",
            ));
        }

        state(cx).initialized.set(true);
        out.set(cx, envir.bind(cx));
        Ok(())
    })
}

// R: methods_list_dispatch.c:R_methodsPackageMetaName
#[cold]
fn r_methods_package_meta_name(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let prefix = check_single_string(cx, args[0], true, "The internal prefix (e.g., \"C\") for a meta-data object")?;
    let name = check_single_string(
        cx,
        args[1],
        false,
        "The name of the object (e.g,. a class or generic function) to find in the meta-data",
    )?;
    let pkg = check_single_string(cx, args[2], false, "The name of the package for a meta-data object")?;
    let mut buf = Vec::with_capacity(prefix.len() + name.len() + pkg.len() + 7);
    buf.extend_from_slice(b".__");
    buf.extend_from_slice(&prefix);
    buf.extend_from_slice(b"__");
    buf.extend_from_slice(&name);
    if !pkg.is_empty() {
        buf.push(b':');
        buf.extend_from_slice(&pkg);
    }
    cx.build(out, |cx| cx.mk_string(&buf, Encoding::Native))
}

// R: tests.c:R_methods_test_MAKE_CLASS
#[cold]
fn r_methods_test_make_class(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let bytes = as_char_bytes(cx, args[0])?;
    robigo_rt::s4::do_make_class(cx, &bytes, out)
}

// R: tests.c:R_methods_test_NEW
#[cold]
fn r_methods_test_new(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let bytes = as_char_bytes(cx, args[0])?;
    cx.scope(|cx, s| {
        let cl_def = s.capture(cx, |cx, o| robigo_rt::s4::do_make_class(cx, &bytes, o))?;
        robigo_rt::s4::do_new_object(cx, cl_def, out)
    })
}

// R: methods_list_dispatch.c:R_missingArg
#[cold]
fn r_missing_arg(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let symbol = args[0];
    let ev = args[1];
    if symbol.bind(cx).sexptype() != SYMSXP {
        let cls = class_string(cx, symbol)?;
        return Err(cx.error(&format!(
            "invalid symbol in checking for missing argument in method dispatch: expected a name, got an object of class \"{cls}\""
        )));
    }
    if ev.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("use of NULL environment is defunct"));
    }
    if ev.bind(cx).sexptype() != ENVSXP {
        let name = String::from_utf8_lossy(symbol.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
        let cls = class_string(cx, ev)?;
        return Err(cx.error(&format!(
            "invalid environment in checking for missing argument, '{name}', in methods dispatch: got an object of class \"{cls}\""
        )));
    }
    let m = is_missing_arg(cx, symbol, ev)?;
    out.set(cx, cx.logical_value(m as i32));
    Ok(())
}

// R: methods_list_dispatch.c:R_nextMethodCall
#[cold]
fn r_next_method_call(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let matched_call = args[0];
    let ev = args[1];
    let sy = syms(cx);
    cx.scope(|cx, s| {
        let dot_nm = sym_root(cx, s, sy.dot_next_method);
        let op_out = s.out(cx);
        let mut op = op_out.root();
        if !find_var_in_frame(cx, ev, dot_nm, op_out)? {
            return Err(cx.error(
                "internal error in 'callNextMethod': '.nextMethod' was not assigned in the frame of the method call",
            ));
        }
        let e = s.capture(cx, |cx, o| cx.shallow_duplicate(matched_call, o))?;
        let mut prim_case = is_primitive_type(op.bind(cx).sexptype());
        if !prim_case && robigo_rtbuiltins::attrib::inherits(op.bind(cx), b"internalDispatchMethod") {
            let dot_gen = sym_root(cx, s, sy.dot_generic);
            let go = s.out(cx);
            let generic = go.root();
            if !find_var_in_frame(cx, ev, dot_gen, go)? {
                return Err(cx.error(
                    "internal error in 'callNextMethod': '.Generic' was not assigned in the frame of the method call",
                ));
            }
            let gb = as_char_bytes(cx, generic)?;
            let gsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&gb)?.into())))?;
            let internal_val = cx.internal(gsym.bind(cx).as_sym().unwrap());
            op = s.root(cx, internal_val);
            prim_case = true;
        }
        if prim_case {
            let o = s.out(cx);
            let nil = s.root(cx, cx.nil());
            robigo_rt::s4::do_set_prim_method(cx, op, b"suppress", Some(nil), Some(nil), o)?;
        } else {
            cx.set_car(e, dot_nm);
        }
        // Rewrite <TAG>=value into <TAG>=<TAG> unless value is R_MissingArg.
        let mut cur = match e.bind(cx).as_cons() {
            Some(c) => s.root(cx, c.cdr()),
            None => s.root(cx, cx.nil()),
        };
        while let Some(c) = cur.bind(cx).as_cons() {
            let tag = c.tag();
            let car = c.car();
            let next = s.root(cx, c.cdr());
            if tag.sexptype() != NILSXP && car.sexp() != cx.missing_arg().sexp() {
                let tag_r = s.root(cx, tag);
                cx.set_car(cur, tag_r);
            }
            cur = next;
        }
        if prim_case {
            let res = crate::trycatch::with_calling_error_handler(
                cx,
                |cx, o| cx.eval_call(e, ev, o),
                |cx, cond| {
                    let msg = condition_message(cx, cond)?;
                    Err(cx.error(&format!("error in evaluating a 'primitive' next method: {msg}")))
                },
                out,
            );
            // Always restore primitive dispatch (R_nextMethodCallFinally).
            let o = s.out(cx);
            let nil = s.root(cx, cx.nil());
            let _ = robigo_rt::s4::do_set_prim_method(cx, op, b"set", Some(nil), Some(nil), o);
            res
        } else {
            cx.eval_call(e, ev, out)
        }
    })
}

// R: methods_list_dispatch.c:R_quick_method_check (via .Call)
#[cold]
fn r_quick_method_check_call(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let _ = r_quick_method_check(cx, args[0], args[1], args[2], out)?;
    Ok(())
}

// R: methods_list_dispatch.c:R_selectMethod
#[cold]
fn r_select_method(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let eval_args = robigo_rtbuiltins::util::as_logical(cx, args[3].bind(cx)) != 0;
    do_dispatch(cx, args[0], args[1], args[2], true, eval_args, out)
}

// R: methods_list_dispatch.c:R_set_el_named
#[cold]
fn r_set_el_named(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let what = as_char_bytes(cx, args[1])?;
    cx.scope(|cx, s| {
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&what)?.into())))?;
        let nil = s.root(cx, cx.nil());
        robigo_rtbuiltins::subassign::subassign3_dflt(cx, nil, args[0], sym, args[2], out)
    })
}

// R: slot.c:R_set_slot
#[cold]
fn r_set_slot(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::s4::do_slot_assign(cx, args[0], args[1], args[2], out)
}

// R: methods_list_dispatch.c:R_standardGeneric (via .Call)
#[cold]
fn r_standard_generic_call(
    cx: &mut Cx,
    _call: Root<'_>,
    args: &[Root<'_>],
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    r_standard_generic(cx, args[0], args[1], args[2], out)
}

// R: do_substitute_direct.c:do_substitute_direct
#[cold]
fn do_substitute_direct(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let f = args[0];
    let env_in = args[1];
    cx.scope(|cx, s| {
        let env = match env_in.bind(cx).sexptype() {
            VECSXP => {
                let pl =
                    s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::vector_to_pair_list_fill(cx, env_in, o))?;
                let e = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.base_env(), false, 0)))?;
                populate_env_from_pairlist(cx, e, pl)?;
                e
            }
            LISTSXP => {
                let dup = s.capture(cx, |cx, o| cx.duplicate(env_in, o))?;
                let e = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.base_env(), false, 0)))?;
                populate_env_from_pairlist(cx, e, dup)?;
                e
            }
            ENVSXP => env_in,
            _ => return Err(cx.error("invalid list for substitution")),
        };
        robigo_rt::substitute_sexp(cx, f, env, out)
    })
}

/// Populate `env` from a tagged pairlist (first occurrence of a symbol wins,
/// matching `Rf_NewEnvironment`).
fn populate_env_from_pairlist(cx: &mut Cx, env: Root<'_>, pl: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let mut pairs: Vec<(Root<'_>, Root<'_>)> = Vec::new();
        let mut cur = pl.bind(cx);
        while let Some(c) = cur.as_cons() {
            if c.tag().sexptype() == SYMSXP {
                pairs.push((s.root(cx, c.tag()), s.root(cx, c.car())));
            }
            cur = c.cdr();
        }
        // Reverse so first occurrence wins (matches NewEnvironment's frame list).
        for (sym, val) in pairs.into_iter().rev() {
            cx.define_var(sym, val, env)?;
        }
        Ok(())
    })
}

// R: memory.c:Rf_allocS4Object
#[cold]
fn rf_alloc_s4_object(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        let nil = cx.nil().sexp();
        // SAFETY: allocates a fresh OBJSXP node and sets its S4 bit.
        unsafe {
            let x = cx.alloc_node_raw(OBJSXP, nil, nil, nil)?;
            x.set_gp(x.gp() | robigo_heap::gp::S4);
            Ok(Ref::from_sexp(x, cx))
        }
    })
}

// R: methods_list_dispatch.c:R_set_method_dispatch
#[cold]
fn r_set_method_dispatch(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let val = robigo_rtbuiltins::util::as_logical(cx, args[0].bind(cx));
    ensure_state(cx);
    if val == robigo_heap::NA_LOGICAL {
        let cur = state(cx).table_dispatch_on.get() as i32;
        out.set(cx, cx.logical_value(cur));
        return Ok(());
    }
    let prev = state(cx).table_dispatch_on.replace(val != 0);
    let now = val != 0;
    if now != prev {
        cx.scope(|cx, s| {
            let mns = methods_ns_root(cx, s);
            let (std_fn, std_kind) = std_gen_pair(now);
            let (quick_fn, quick_kind) = quick_pair(now);
            robigo_rt::s4::set_standard_generic_rust(cx, std_fn, std_kind, Some(mns));
            robigo_rt::s4::set_quick_method_check_rust(cx, quick_fn, quick_kind);
        });
    }
    out.set(cx, cx.logical_value(prev as i32));
    Ok(())
}

// R: utils.c:R_get_primname
#[cold]
fn r_get_primname(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let obj = args[0].bind(cx);
    let Some(name) = robigo_rt::prims::prim_name(cx, obj) else {
        return Err(cx.error("'R_get_primname' called on a non-primitive"));
    };
    cx.build(out, |cx| cx.mk_string(name.as_bytes(), Encoding::Native))
}

// R: utils.c:new_object
#[cold]
fn new_object(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::s4::do_new_object(cx, args[0], out)
}
