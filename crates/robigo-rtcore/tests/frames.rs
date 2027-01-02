// Tests build closures and promises in the raw layer (their constructors
// are C1's) and read frame words to check what the API keeps private.
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
#![allow(clippy::undocumented_unsafe_blocks)]

use robigo_rtcore::types::*;
use robigo_rtcore::{
    BindingValue, Char, Cx, EnvRef, Lgl, Lookup, NeedGc, Options, Out, OwnedIsolate, RResult, Ref, Root, Scalar, Scope,
    Sexp, SlotInit, View,
};
use std::collections::HashMap;

fn oracle(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(" : ").map(|(k, v)| (k.trim().to_owned(), v.trim_end().to_owned())))
        .collect()
}

fn iso() -> OwnedIsolate {
    OwnedIsolate::with_options(Options { value_stack_slots: 1 << 16, ..Options::default() })
}

fn env_of<'g>(r: Ref<'g>) -> EnvRef<'g> {
    match r.view() {
        View::Env(e) => e,
        v => panic!("not an environment: {v:?}"),
    }
}

fn sym<'s>(cx: &mut Cx, s: Scope<'s>, name: &str) -> Root<'s> {
    s.root(cx, cx.install(name.as_bytes()).unwrap())
}

fn num<'s>(cx: &mut Cx, s: Scope<'s>, x: f64) -> Root<'s> {
    s.root(cx, cx.alloc_copy(&[x]).unwrap().finish())
}

fn shape<'s>(cx: &mut Cx, s: Scope<'s>, names: &[&str]) -> Root<'s> {
    let syms: Vec<_> = names.iter().map(|n| cx.install(n.as_bytes()).unwrap()).collect();
    s.root(cx, cx.new_shape(&syms).unwrap())
}

fn call_frame<'s>(cx: &mut Cx, s: Scope<'s>, shape: Root<'_>, args: &[SlotInit<'_>]) -> Root<'s> {
    let g = s.root(cx, cx.global_env());
    let out = s.out(cx);
    let r = out.root();
    cx.new_closure_frame(shape, g, g, args, out).unwrap();
    r
}

fn assign(cx: &mut Cx, name: &str, value: f64, env: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let k = sym(cx, s, name);
        let v = num(cx, s, value);
        cx.define_var(k, v, env)
    })
}

fn assign_obj(cx: &mut Cx, name: &str, value: Root<'_>, env: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let k = sym(cx, s, name);
        cx.define_var(k, value, env)
    })
}

fn rm(cx: &mut Cx, name: &str, env: Root<'_>) -> bool {
    cx.scope(|cx, s| {
        let k = sym(cx, s, name);
        cx.remove_variable(k, env).unwrap()
    })
}

fn strings(r: Ref<'_>) -> Vec<String> {
    r.as_vector::<Char<'_>>()
        .unwrap()
        .as_slice()
        .unwrap()
        .iter()
        .map(|c| String::from_utf8(c.bytes().to_vec()).unwrap())
        .collect()
}

fn ls(cx: &mut Cx, env: Root<'_>, all: bool) -> String {
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let r = out.root();
        cx.ls_internal(env, all, out).unwrap();
        strings(r.bind(cx)).join(" ")
    })
}

fn get_in<'s>(cx: &mut Cx, s: Scope<'s>, name: &str, env: Root<'_>) -> Root<'s> {
    let k = sym(cx, s, name);
    let out = s.out(cx);
    let r = out.root();
    cx.find_var_in_frame3(env, k, true, out).unwrap();
    r
}

fn real(r: Ref<'_>) -> f64 {
    r.as_vector::<f64>().unwrap().get(0)
}

fn msg<T: std::fmt::Debug>(cx: &mut Cx, r: RResult<T>) -> String {
    let e = r.expect_err("expected an error");
    cx.scope(|cx, s| {
        let out = s.out(cx);
        let root = out.root();
        cx.resolve_exit(e, Some(out));
        strings(root.bind(cx)).join("")
    })
}

fn binding<'g>(cx: &'g Cx, env: Root<'_>, name: &str) -> Option<robigo_rtcore::Binding<'g>> {
    let s = cx.install(name.as_bytes()).unwrap();
    match cx.frame_binding(env_of(env.bind(cx)), s) {
        Lookup::Bound(b) => Some(b),
        _ => None,
    }
}

#[cfg(not(miri))]
fn collect(cx: &mut Cx) {
    cx.need_gc(NeedGc::new(INTSXP, 1)).unwrap();
}

fn closure<'g>(cx: &'g Cx, body: Ref<'g>) -> Ref<'g> {
    let f = cx.lcons(cx.nil(), body).unwrap();
    unsafe { f.sexp().set_typ(CLOSXP) };
    f
}

fn test_eval(cx: &mut Cx, expr: Root<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    match expr.bind(cx).view() {
        View::Closure(_) => {
            out.set(cx, expr.bind(cx));
            Ok(())
        }
        View::Lang(c) => {
            let View::Closure(f) = c.car().view() else { panic!("not a closure call") };
            out.set(cx, f.body());
            Ok(())
        }
        View::Promise(p) => {
            let code = p.code();
            unsafe { p.as_ref().sexp().set_car(code.sexp()) };
            out.set(cx, code);
            Ok(())
        }
        v => panic!("test_eval: {v:?}"),
    }
}

// ---- listing order ----------------------------------------------------------

/// GNU R lists a closure frame newest first and its arguments last in
/// formal order; `rm` then reinsertion moves a binding to the front,
/// reassignment does not; a missing argument is bound; a local the shape
/// reserves but the call never defined is invisible (`exists` is FALSE).
/// envir-frames.R, `f(1)`.
#[test]
fn closure_frames_list_as_gnu_r() {
    let want = oracle(include_str!("oracle/envir-frames.out"));
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        // function(a, b) { z <- 1; y <- 2; ... } with a local `w` it never sets
        let sh = shape(cx, s, &["a", "b", "z", "y", "w"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Missing]);
        assign(cx, "z", 1.0, f).unwrap();
        assign(cx, "y", 2.0, f).unwrap();
        assert_eq!(ls(cx, f, false), want["F.ls"]);
        assert!(rm(cx, "z", f));
        assign(cx, "z", 3.0, f).unwrap();
        assert_eq!(ls(cx, f, false), want["F.re"]);
        assign(cx, "y", 4.0, f).unwrap();
        assert_eq!(ls(cx, f, false), want["F.upd"]);
        let w = sym(cx, s, "w");
        assert!(!cx.exists_var_in_frame(f, w).unwrap(), "F.exists.w");
        assert_eq!(binding(cx, f, "b").unwrap().missing(cx), 1, "F.missing.b");
        assert_eq!(ls(cx, f, true), want["F.aslist"]);
        // an unbound slot is skipped by lookups: `w` from the enclosure
        let g = s.root(cx, cx.global_env());
        assign(cx, "w", 8.0, g).unwrap();
        let out = s.out(cx);
        let r = out.root();
        cx.find_var(w, f, out).unwrap();
        assert_eq!(real(r.bind(cx)), 8.0);
    });
}

#[test]
fn overflow_bindings_interleave_by_definition() {
    let want = oracle(include_str!("oracle/envir-frames.out"));
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "x"]);
        let seven = num(cx, s, 7.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(seven)]);
        assign(cx, "q", 1.0, f).unwrap();
        assign(cx, "x", 1.0, f).unwrap();
        assign(cx, "r", 2.0, f).unwrap();
        assert_eq!(ls(cx, f, false), want["G.ls"]);
        assign(cx, "n", 0.0, f).unwrap();
        for n in ["o1", "o2", "o3", "o4", "o5", "o6"] {
            assign(cx, n, 1.0, f).unwrap();
        }
        assert_eq!(ls(cx, f, false), want["G.many"]);
        rm(cx, "q", f);
        rm(cx, "o3", f);
        assign(cx, "q", 9.0, f).unwrap();
        assign(cx, "x", 5.0, f).unwrap();
        assert_eq!(ls(cx, f, false), want["G.re"]);
        let got: Vec<String> =
            ["x", "q", "a"].iter().map(|n| format!("{n} {}", real(get_in(cx, s, n, f).bind(cx)))).collect();
        assert_eq!(got.join(" "), want["G.mget"]);

        // k(): delayedAssign and makeActiveBinding outside the shape
        let sh = shape(cx, s, &["v"]);
        let k = call_frame(cx, s, sh, &[]);
        let nil = cx.nil();
        let p = cx.lcons(cx.unbound(), nil).unwrap();
        unsafe { p.sexp().set_typ(PROMSXP) };
        let p = s.root(cx, p);
        assign_obj(cx, "lazy", p, k).unwrap();
        let fun = s.root(cx, closure(cx, cx.nil()));
        let act = sym(cx, s, "act");
        cx.make_active_binding(act, fun, k).unwrap();
        assign(cx, "v", 1.0, k).unwrap();
        assert_eq!(ls(cx, k, false), want["K.ls"]);
        // new.env(hash = FALSE): no shape, every binding in the block
        let g = s.root(cx, cx.global_env());
        let e = s.root(cx, cx.new_env(g.bind(cx), false, 0).unwrap());
        for n in ["p1", "p2", "p3", "p4", "p5"] {
            assign(cx, n, 1.0, e).unwrap();
        }
        rm(cx, "p2", e);
        assign(cx, "p2", 2.0, e).unwrap();
        assert_eq!(ls(cx, e, false), want["E.ls"]);
        assert_eq!(ls(cx, e, true), want["E.aslist"]);
    });
}

/// `function(a, b = 2, ...)` called as `h(1)`: `b` a default (delayed in the
/// frame, MISSING 2), `...` missing; all list in formal order.
/// envir-frames.R, `h(1)`.
#[test]
fn arguments_of_every_kind_list_in_formal_order() {
    let want = oracle(include_str!("oracle/envir-frames.out"));
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "b", "..."]);
        let one = num(cx, s, 1.0);
        let two = num(cx, s, 2.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Default(two), SlotInit::Missing]);
        assert_eq!(ls(cx, f, true), want["H.ls"]);
        assert_eq!(binding(cx, f, "b").unwrap().missing(cx), 2);
        assert_eq!(binding(cx, f, "...").unwrap().missing(cx), 1);
        // reading `b` as an object materializes the promise, once
        let b1 = get_in(cx, s, "b", f);
        assert_eq!(b1.bind(cx).sexptype(), PROMSXP);
        let View::Promise(p) = b1.bind(cx).view() else { panic!() };
        assert_eq!(p.value(), cx.unbound(), "unforced");
        assert_eq!(p.env(), f.bind(cx), "a default evaluates in the frame");
        let b2 = get_in(cx, s, "b", f);
        assert_eq!(b1.bind(cx), b2.bind(cx), "one promise object for every reader");
        assert_eq!(binding(cx, f, "b").unwrap().missing(cx), 2, "MISSING stays with the binding");
        assert_eq!(ls(cx, f, true), want["H.after"]);
        // assigning clears MISSING
        assign(cx, "b", 3.0, f).unwrap();
        assert_eq!(binding(cx, f, "b").unwrap().missing(cx), 0);
    });
}

// ---- argument states ----------------------------------------------------------

#[test]
fn delayed_and_forced_arguments_are_gnu_rs_promises() {
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let caller = s.root(cx, cx.new_env(g.bind(cx), false, 0).unwrap());
        let sh = shape(cx, s, &["d", "pre", "fo", "fn"]);
        let expr_d = sym(cx, s, "some_expr");
        let early = num(cx, s, 42.0);
        let val = num(cx, s, 5.0);
        let nil = cx.nil();
        let fun = s.root(cx, closure(cx, nil));
        let out = s.out(cx);
        let f = out.root();
        cx.new_closure_frame(
            sh,
            g,
            caller,
            &[
                SlotInit::Delayed { expr: expr_d, value: None, bytecode: false },
                SlotInit::Delayed { expr: expr_d, value: Some(early), bytecode: false },
                SlotInit::Forced { expr: expr_d, value: val },
                SlotInit::Forced { expr: expr_d, value: fun },
            ],
            out,
        )
        .unwrap();
        let caller_word = |cx: &Cx| unsafe { f.bind(cx).sexp().sexp_at(robigo_heap::slots::OFF_CALLER) };
        assert_eq!(caller_word(cx), caller.bind(cx).sexp());
        use robigo_rtcore::ArgSlot;
        let arg = |cx: &Cx, i| unsafe { cx.arg_slot_raw(f.bind(cx).sexp(), i) };
        assert_eq!(arg(cx, 2), Some(ArgSlot::Forced { value: val.bind(cx).sexp(), expr: expr_d.bind(cx).sexp() }));
        assert_eq!(arg(cx, 0), Some(ArgSlot::Delayed { expr: expr_d.bind(cx).sexp() }));
        assert_eq!(arg(cx, 4), None);
        assert_eq!(unsafe { cx.arg_slot_raw(g.bind(cx).sexp(), 0) }, None, "not a slot frame");
        assert!(matches!(binding(cx, f, "d").unwrap().get(cx), BindingValue::Deferred));
        // a forced argument's value is a function lookup's answer at once
        let fsym = sym(cx, s, "fn");
        let out = s.out(cx);
        let r = out.root();
        cx.find_fun3(fsym, f, None, out).unwrap();
        assert_eq!(r.bind(cx), fun.bind(cx));
        assert!(matches!(binding(cx, f, "fn").unwrap().get(cx), BindingValue::Deferred), "not materialized");
        // the promises
        let d = get_in(cx, s, "d", f);
        let View::Promise(p) = d.bind(cx).view() else { panic!() };
        assert_eq!((p.value(), p.code(), p.env()), (cx.unbound(), expr_d.bind(cx), caller.bind(cx)));
        let pre = get_in(cx, s, "pre", f);
        let View::Promise(p) = pre.bind(cx).view() else { panic!() };
        assert_eq!(p.value(), cx.unbound(), "unforced until the callee's first read");
        assert_eq!(unsafe { p.as_ref().sexp().aux() }, cx.nil().sexp(), "the early value stays behind");
        assert_eq!(caller_word(cx), cx.nil().sexp(), "no delayed argument needs the caller any more");
        let fo = get_in(cx, s, "fo", f);
        let View::Promise(p) = fo.bind(cx).view() else { panic!() };
        assert_eq!((p.value(), p.code(), p.env()), (val.bind(cx), expr_d.bind(cx), cx.nil()));
    });
}

#[test]
fn find_fun_forces_a_delayed_argument() {
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let nil = cx.nil();
        let fun = s.root(cx, closure(cx, nil));
        let sh = shape(cx, s, &["h"]);
        // the "expression" is the closure itself (test_eval forces to it)
        let f = call_frame(cx, s, sh, &[SlotInit::Delayed { expr: fun, value: None, bytecode: false }]);
        let h = sym(cx, s, "h");
        let out = s.out(cx);
        let r = out.root();
        cx.find_fun3(h, f, None, out).unwrap();
        assert_eq!(r.bind(cx), fun.bind(cx));
        assert_eq!(cx.binding_type(h, f).unwrap(), robigo_rtcore::BindingType::Forced);
        assert!(matches!(binding(cx, f, "h").unwrap().get(cx), BindingValue::Deferred));
        let _ = g;
    });
}

// ---- unboxed values --------------------------------------------------------

#[test]
fn unboxed_scalars_expand_once() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["i", "n", "l"]);
        let f = call_frame(cx, s, sh, &[]);
        let (i, n, l) = (sym(cx, s, "i"), sym(cx, s, "n"), sym(cx, s, "l"));
        cx.define_scalar(i, Scalar::Int(3), f).unwrap();
        cx.define_scalar(n, Scalar::Real(2.5), f).unwrap();
        cx.define_scalar(l, Scalar::Lgl(Lgl::TRUE), f).unwrap();
        assert_eq!(ls(cx, f, false), "l n i");
        assert!(matches!(binding(cx, f, "n").unwrap().get(cx), BindingValue::Deferred));
        let a = get_in(cx, s, "n", f);
        let b = get_in(cx, s, "n", f);
        assert_eq!(a.bind(cx), b.bind(cx), "boxed once");
        assert_eq!(real(a.bind(cx)), 2.5);
        assert_eq!(get_in(cx, s, "i", f).bind(cx).as_vector::<i32>().unwrap().get(0), 3);
        assert_eq!(get_in(cx, s, "l", f).bind(cx).as_vector::<Lgl>().unwrap().get(0), Lgl::TRUE);
        assert_eq!(get_in(cx, s, "l", f).bind(cx), cx.logical_value(1));
        assert_eq!(get_in(cx, s, "l", f).bind(cx).refcnt(), u16::MAX);
        // unboxed LGL FALSE / NA in slot frame box to shared singletons via ensure_object
        cx.define_scalar(l, Scalar::Lgl(Lgl::FALSE), f).unwrap();
        assert!(matches!(binding(cx, f, "l").unwrap().get(cx), BindingValue::Deferred));
        let fl = get_in(cx, s, "l", f);
        assert_eq!(fl.bind(cx), cx.logical_value(0));
        assert_eq!(fl.bind(cx).refcnt(), u16::MAX);
        cx.define_scalar(l, Scalar::Lgl(Lgl::NA), f).unwrap();
        assert!(matches!(binding(cx, f, "l").unwrap().get(cx), BindingValue::Deferred));
        let na = get_in(cx, s, "l", f);
        assert_eq!(na.bind(cx), cx.logical_value(robigo_heap::NA_LOGICAL));
        assert_eq!(na.bind(cx).refcnt(), u16::MAX);
        // the slot is reused unboxed by the next store
        cx.define_scalar(n, Scalar::Real(7.0), f).unwrap();
        assert!(matches!(binding(cx, f, "n").unwrap().get(cx), BindingValue::Deferred));
        assert_eq!(real(get_in(cx, s, "n", f).bind(cx)), 7.0);
        // locked: the store is GNU R's error; a read's box is not mutable
        cx.define_scalar(i, Scalar::Int(4), f).unwrap();
        cx.lock_binding(i, f).unwrap();
        let r = cx.define_scalar(i, Scalar::Int(5), f);
        assert_eq!(msg(cx, r), "cannot change value of locked binding for 'i'");
        assert!(get_in(cx, s, "i", f).bind(cx).maybe_shared());
        // a hashed frame takes it boxed; logical scalars use shared singletons
        let g = s.root(cx, cx.global_env());
        cx.define_scalar(n, Scalar::Real(1.5), g).unwrap();
        assert_eq!(real(get_in(cx, s, "n", g).bind(cx)), 1.5);
        for (val, expected) in [(Lgl::TRUE, 1), (Lgl::FALSE, 0), (Lgl::NA, robigo_heap::NA_LOGICAL)] {
            cx.define_scalar(l, Scalar::Lgl(val), g).unwrap();
            let got = get_in(cx, s, "l", g);
            assert_eq!(got.bind(cx), cx.logical_value(expected));
            assert_eq!(got.bind(cx).refcnt(), u16::MAX);
            let before = cx.gc_stats().collections;
            cx.gc_torture(1, 0);
            let _ = cx.alloc_vector::<f64>(1);
            cx.safepoint(robigo_rtcore::Safepoint::Return).unwrap();
            cx.gc_torture(0, 0);
            assert!(cx.gc_stats().collections > before);
            assert_eq!(got.bind(cx), cx.logical_value(expected));
        }
    });
}

// ---- cells -----------------------------------------------------------------

#[test]
fn a_varloc_makes_a_binding_cell_backed() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "v"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one)]);
        assign(cx, "v", 2.0, f).unwrap();
        let a = sym(cx, s, "a");
        cx.define_scalar(a, Scalar::Real(1.0), f).unwrap();
        let v = sym(cx, s, "v");
        let out = s.out(cx);
        let cell = out.root();
        assert!(cx.find_var_loc_in_frame(f, v, out).unwrap());
        assert_eq!(cell.bind(cx).sexptype(), LISTSXP);
        let read_v =
            |cx: &Cx| unsafe { cx.slot_lookup_raw(v.bind(cx).sexp(), f.bind(cx).sexp(), sh.bind(cx).sexp(), 1) };
        assert_eq!(unsafe { cx.frame_slot_raw(f.bind(cx).sexp(), sh.bind(cx).sexp(), 1) }, None);
        assert_eq!(read_v(cx), robigo_rtcore::RawBinding::Value(cell.bind(cx).as_cons().unwrap().car().sexp()));
        let c = cell.bind(cx).as_cons().unwrap();
        assert_eq!(real(c.car()), 2.0);
        assert_eq!(c.tag(), v.bind(cx));
        assign(cx, "v", 3.0, f).unwrap();
        assert_eq!(real(cell.bind(cx).as_cons().unwrap().car()), 3.0, "a write through the frame reaches the cell");
        let four = num(cx, s, 4.0);
        cx.set_var_loc_value(cell, four).unwrap();
        assert_eq!(real(get_in(cx, s, "v", f).bind(cx)), 4.0, "a write through the cell reaches the frame");
        let out = s.out(cx);
        let again = out.root();
        cx.find_var_loc_in_frame(f, v, out).unwrap();
        assert_eq!(again.bind(cx), cell.bind(cx), "the same cell");
        let out = s.out(cx);
        let rv = out.root();
        cx.var_loc_value(cell, out).unwrap();
        assert_eq!(real(rv.bind(cx)), 4.0);
        assert_eq!(ls(cx, f, false), "v a");
        // an unboxed binding is boxed into its cell
        let out = s.out(cx);
        let ca = out.root();
        cx.find_var_loc_in_frame(f, a, out).unwrap();
        assert_eq!(real(ca.bind(cx).as_cons().unwrap().car()), 1.0);
        // a lock reaches the cell
        cx.lock_binding(v, f).unwrap();
        assert!(cx.binding_is_locked(v, f).unwrap());
        assert_eq!(read_v(cx), robigo_rtcore::RawBinding::Value(four.bind(cx).sexp()));
        let r = cx.set_var_loc_value(cell, four);
        assert_eq!(msg(cx, r), "cannot change value of locked binding for 'v'");
        cx.unlock_binding(v, f).unwrap();
        // rm detaches the cell
        assert!(rm(cx, "v", f));
        let c = cell.bind(cx).as_cons().unwrap();
        assert_eq!(c.car(), cx.unbound());
        assert!(!cx.exists_var_in_frame(f, v).unwrap());
        assert_eq!(read_v(cx), robigo_rtcore::RawBinding::Unbound);
        assign(cx, "v", 5.0, f).unwrap();
        assert_eq!(cell.bind(cx).as_cons().unwrap().car(), cx.unbound(), "a new binding, not the old cell");
        assert_eq!(ls(cx, f, false), "v a");
    });
}

// ---- FRAME -----------------------------------------------------------------

#[test]
fn frame_is_a_snapshot_and_set_frame_an_error() {
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "b", "z"]);
        let one = num(cx, s, 1.0);
        let two = num(cx, s, 2.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Default(two)]);
        let z = sym(cx, s, "z");
        cx.define_scalar(z, Scalar::Int(9), f).unwrap();
        let b = sym(cx, s, "b");
        cx.lock_binding(b, f).unwrap();
        let out = s.out(cx);
        let fr = out.root();
        cx.frame_snapshot(f, out).unwrap();
        let mut names = Vec::new();
        let mut x = fr.bind(cx);
        while let Some(c) = x.as_cons() {
            names.push(String::from_utf8(c.tag().as_sym().unwrap().name_bytes().to_vec()).unwrap());
            if names.last().unwrap() == "b" {
                assert_eq!(c.car().sexptype(), PROMSXP, "the default's promise");
                let gp = unsafe { c.as_ref().sexp().gp() };
                assert_eq!(gp & 15, 2, "MISSING");
                assert_ne!(gp & (1 << 14), 0, "the lock");
            }
            x = c.cdr();
        }
        assert_eq!(names, ["z", "a", "b"]);
        // the snapshot does not write back
        let c = fr.bind(cx).as_cons().unwrap();
        unsafe { c.as_ref().sexp().set_car(one.bind(cx).sexp()) };
        assert_eq!(get_in(cx, s, "z", f).bind(cx).as_vector::<i32>().unwrap().get(0), 9);
        let r = cx.set_frame(f, fr);
        assert!(msg(cx, r).contains("SET_FRAME"));
        let g = s.root(cx, cx.global_env());
        let out = s.out(cx);
        let gf = out.root();
        cx.frame_snapshot(g, out).unwrap();
        assert_eq!(gf.bind(cx), cx.nil());
    });
}

// ---- `<<-` -------------------------------------------------------------------

#[test]
fn super_assignment_walks_slot_frames() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let outer_shape = shape(cx, s, &["bal"]);
        let mid_shape = shape(cx, s, &["y"]);
        let inner_shape = shape(cx, s, &["x"]);
        let mk = |cx: &mut Cx, sh: Root<'_>, enclos: Root<'_>| {
            let out = s.out(cx);
            let r = out.root();
            cx.new_closure_frame(sh, enclos, g, &[], out).unwrap();
            r
        };
        let outer = mk(cx, outer_shape, g);
        assign(cx, "bal", 0.0, outer).unwrap();
        let mid = mk(cx, mid_shape, outer);
        let inner = mk(cx, inner_shape, mid);
        let bal = sym(cx, s, "bal");
        for i in 1..=3 {
            let v = num(cx, s, i as f64);
            // `bal <<- i` in a frame enclosed by `inner`: setVar from `inner`
            cx.set_var(bal, v, inner).unwrap();
            assert_eq!(real(get_in(cx, s, "bal", outer).bind(cx)), i as f64);
        }
        // another chain of the same shapes binds its own
        let outer2 = mk(cx, outer_shape, g);
        assign(cx, "bal", 0.0, outer2).unwrap();
        let mid2 = mk(cx, mid_shape, outer2);
        let inner2 = mk(cx, inner_shape, mid2);
        let v = num(cx, s, 10.0);
        cx.set_var(bal, v, inner2).unwrap();
        assert_eq!(real(get_in(cx, s, "bal", outer2).bind(cx)), 10.0);
        assert_eq!(real(get_in(cx, s, "bal", outer).bind(cx)), 3.0, "the other chain is untouched");
        // an overflow binding on the way takes it
        assign(cx, "bal", -1.0, mid2).unwrap();
        let v = num(cx, s, 11.0);
        cx.set_var(bal, v, inner2).unwrap();
        assert_eq!(real(get_in(cx, s, "bal", mid2).bind(cx)), 11.0);
        assert_eq!(real(get_in(cx, s, "bal", outer2).bind(cx)), 10.0);
        // no binding anywhere: defined in the global environment
        let nobody = sym(cx, s, "nobody_q");
        let v = num(cx, s, 1.0);
        cx.set_var(nobody, v, inner2).unwrap();
        assert_eq!(real(get_in(cx, s, "nobody_q", g).bind(cx)), 1.0);
    });
}

// ---- the rest of envir.c on slot frames -------------------------------------

#[test]
fn locks_active_bindings_and_versions_on_slot_frames() {
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "fun"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one)]);
        let a = sym(cx, s, "a");
        cx.lock_binding(a, f).unwrap();
        let r = assign(cx, "a", 2.0, f);
        assert_eq!(msg(cx, r), "cannot change value of locked binding for 'a'");
        cx.lock_environment(f, false).unwrap();
        let r = assign(cx, "brand_new", 2.0, f);
        assert_eq!(msg(cx, r), "cannot add bindings to a locked environment");
        // active, in a shape slot and in the overflow block
        let sh = shape(cx, s, &["act"]);
        let f = call_frame(cx, s, sh, &[]);
        let five = num(cx, s, 5.0);
        let fun = s.root(cx, closure(cx, five.bind(cx)));
        for name in ["act", "act2"] {
            let k = sym(cx, s, name);
            cx.make_active_binding(k, fun, f).unwrap();
            assert!(cx.binding_is_active(k, f).unwrap());
            assert_eq!(real(get_in(cx, s, name, f).bind(cx)), 5.0);
        }
        let act = sym(cx, s, "act");
        assert!(cx.find_var_loc_in_frame(f, act, s.out(cx)).unwrap());
        assert_eq!(unsafe { cx.frame_slot_raw(f.bind(cx).sexp(), sh.bind(cx).sexp(), 0) }, None);
        assert_eq!(
            unsafe { cx.slot_lookup_raw(act.bind(cx).sexp(), f.bind(cx).sexp(), sh.bind(cx).sexp(), 0) },
            robigo_rtcore::RawBinding::Active(fun.bind(cx).sexp())
        );
        assert_eq!(real(get_in(cx, s, "act", f).bind(cx)), 5.0);
        // versions: a function binding moves the box
        let out = s.out(cx);
        let bx = out.root();
        cx.env_version_box(f, out).unwrap();
        let v0 = cx.box_version(bx.bind(cx));
        assign(cx, "plain", 1.0, f).unwrap();
        assert_eq!(cx.box_version(bx.bind(cx)), v0);
        assign_obj(cx, "fun", fun, f).unwrap();
        assert_eq!(cx.box_version(bx.bind(cx)), v0 + 1);
        assert!(cx.env_has_no_special_symbols(f.bind(cx)));
        cx.set_no_special_symbols(f);
        let plus = sym(cx, s, "+");
        let nil = cx.nil();
        let pf = s.root(cx, closure(cx, nil));
        cx.define_var(plus, pf, f).unwrap();
        assert!(!cx.env_has_no_special_symbols(f.bind(cx)));
        let out = s.out(cx);
        let r = out.root();
        cx.find_fun3(plus, f, None, out).unwrap();
        assert_eq!(r.bind(cx), pf.bind(cx), "the frame is searched again");
    });
}

#[test]
fn stamps_renumber_when_the_counter_wraps() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["a", "b", "h"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Value(one)]);
        assign(cx, "c", 1.0, f).unwrap();
        // the frame's next stamp, near the end of its range
        unsafe {
            let m = f.bind(cx).sexp().as_ptr().add(robigo_heap::slots::OFF_META) as *mut u64;
            *m = (*m & 0xFFFF_FFFF) | ((u32::MAX as u64 - 1) << 32);
        }
        for n in ["d", "e", "g"] {
            assign(cx, n, 1.0, f).unwrap();
        }
        assert_eq!(ls(cx, f, false), "g e d c a b");
        // an unboxed definition takes its stamp the same way (Sol N1b S1)
        unsafe {
            let m = f.bind(cx).sexp().as_ptr().add(robigo_heap::slots::OFF_META) as *mut u64;
            *m = (*m & 0xFFFF_FFFF) | ((u32::MAX as u64) << 32);
        }
        let h = sym(cx, s, "h");
        cx.define_scalar(h, Scalar::Int(1), f).unwrap();
        assign(cx, "i", 1.0, f).unwrap();
        assert_eq!(ls(cx, f, false), "i h g e d c a b");
    });
}

// ---- collections ----------------------------------------------------------

#[cfg(not(miri))]
#[test]
fn slot_frames_keep_their_objects_alive() {
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let names: Vec<String> = (0..20).map(|i| format!("s{i}")).collect();
        let out = s.out(cx);
        let f = out.root();
        // everything but the frame is rooted only in this inner scope
        cx.scope(|cx, t| {
            let caller = t.root(cx, cx.new_env(g.bind(cx), false, 0).unwrap());
            assign(cx, "in_caller", 77.0, caller).unwrap();
            let mut all: Vec<&str> = vec!["d", "fo", "act", "cel"];
            all.extend(names.iter().map(|n| n.as_str()));
            let sh = shape(cx, t, &all);
            let (e1, e2, e3) = (num(cx, t, 11.0), num(cx, t, 12.0), num(cx, t, 13.0));
            cx.new_closure_frame(
                sh,
                g,
                caller,
                &[
                    SlotInit::Delayed { expr: e1, value: None, bytecode: false },
                    SlotInit::Forced { expr: e3, value: e2 },
                ],
                out,
            )
            .unwrap();
            let body = num(cx, t, 33.0);
            let fun = t.root(cx, closure(cx, body.bind(cx)));
            let act = sym(cx, t, "act");
            cx.make_active_binding(act, fun, f).unwrap();
            assign(cx, "cel", 44.0, f).unwrap();
            let cel = sym(cx, t, "cel");
            let out = t.out(cx);
            cx.find_var_loc_in_frame(f, cel, out).unwrap();
        });
        for i in 0..40 {
            // half in shape slots, half in the overflow block
            let name = if i < 20 { names[i].clone() } else { format!("o{i}") };
            assign(cx, &name, i as f64, f).unwrap();
            if i % 7 == 0 {
                collect(cx);
                for _ in 0..300 {
                    let _ = cx.alloc_copy(&[-1.0; 8]);
                }
            }
        }
        collect(cx);
        for _ in 0..3000 {
            let _ = cx.alloc_copy(&[-1.0; 8]);
        }
        for i in 0..40 {
            let name = if i < 20 { names[i].clone() } else { format!("o{i}") };
            assert_eq!(real(get_in(cx, s, &name, f).bind(cx)), i as f64, "{name}");
        }
        assert_eq!(real(get_in(cx, s, "act", f).bind(cx)), 33.0);
        let cel = sym(cx, s, "cel");
        let out = s.out(cx);
        let cell = out.root();
        cx.find_var_loc_in_frame(f, cel, out).unwrap();
        assert_eq!(real(cell.bind(cx).as_cons().unwrap().car()), 44.0);
        let d = get_in(cx, s, "d", f);
        let View::Promise(p) = d.bind(cx).view() else { panic!() };
        assert_eq!(real(p.code()), 11.0);
        let ce = s.root(cx, p.env());
        assert_eq!(real(get_in(cx, s, "in_caller", ce).bind(cx)), 77.0);
        let fo = get_in(cx, s, "fo", f);
        let View::Promise(p) = fo.bind(cx).view() else { panic!() };
        assert_eq!(real(p.value()), 12.0);
        assert_eq!(real(p.code()), 13.0);
    });
}

/// The cost of the slot-frame paths, for the ledger: `ROBIGO_FRAME_OP=<op>
/// ROBIGO_FRAME_N=<n>` under callgrind, N against 2N (`cargo test --release
/// --test frames -- --ignored frame_op_cost`). Ops: `local` (a pure lookup
/// and read of a shape slot in a four-slot closure frame), `define` (a
/// value replaced there), `scalar` (an unboxed store there), `new` (a
/// closure frame of three slots, two arguments), `fun` (`findFun3` through
/// three closure frames to a base function), `super` (`<<-` two frames up:
/// `setVar` from the enclosure).
#[test]
#[ignore]
fn frame_op_cost() {
    let op = std::env::var("ROBIGO_FRAME_OP").unwrap_or_default();
    let n: usize = std::env::var("ROBIGO_FRAME_N").ok().and_then(|n| n.parse().ok()).unwrap_or(1000);
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let base = s.root(cx, cx.base_env());
        let nil = cx.nil();
        let f0 = s.root(cx, closure(cx, nil));
        assign_obj(cx, "basefun", f0, base).unwrap();
        let sh = shape(cx, s, &["a", "b", "x", "y"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Value(one)]);
        assign(cx, "x", 1.0, f).unwrap();
        let x = sym(cx, s, "x");
        let sh3 = shape(cx, s, &["a", "b", "c"]);
        let sh2 = shape(cx, s, &["a", "b"]);
        let mk = |cx: &mut Cx, sh: Root<'_>, enclos: Root<'_>| {
            let out = s.out(cx);
            let r = out.root();
            cx.new_closure_frame(sh, enclos, g, &[SlotInit::Value(one)], out).unwrap();
            r
        };
        // `c` lives in the outermost; the two inside it do not reserve it
        let (c1, c2, c3) = {
            let c1 = mk(cx, sh3, g);
            let c2 = mk(cx, sh2, c1);
            (c1, c2, mk(cx, sh2, c2))
        };
        assign(cx, "c", 0.0, c1).unwrap();
        let bf = sym(cx, s, "basefun");
        let c = sym(cx, s, "c");
        let mut acc = 0usize;
        cx.scope(|cx, t| {
            let r = t.out(cx).root();
            for _ in 0..n {
                match op.as_str() {
                    "local" => {
                        let fr = env_of(f.bind(cx));
                        if let Lookup::Bound(b) = cx.frame_binding(fr, x.bind(cx).as_sym().unwrap())
                            && let BindingValue::Value(v) = b.get(cx)
                        {
                            acc += v.sexp().addr() & 1;
                        }
                    }
                    "define" => cx.define_var(x, one, f).unwrap(),
                    "scalar" => cx.define_scalar(x, Scalar::Real(2.0), f).unwrap(),
                    "new" => {
                        let o = r.reset(cx);
                        cx.new_closure_frame(sh3, g, g, &[SlotInit::Value(one), SlotInit::Missing], o).unwrap();
                    }
                    "fun" => {
                        let o = r.reset(cx);
                        cx.find_fun3(bf, c3, None, o).unwrap();
                    }
                    "super" => cx.set_var(c, one, c2).unwrap(),
                    _ => {}
                }
            }
        });
        std::hint::black_box((acc, c1, c2));
    });
}

// ---- promises with unboxed values (GNU R's PROMISE_TAG) -------------------

#[test]
fn tagged_promises_box_once_and_are_no_function() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let p = s
            .capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let nil = cx.nil().sexp();
                    // SAFETY: a fresh promise; PRVALUE is set to raw bits with
                    // its tag before anything reads it.
                    unsafe {
                        let p = cx.alloc_node_raw(PROMSXP, nil, nil, nil)?;
                        p.set_promise_unboxed(REALSXP, 2.5f64.to_bits());
                        Ok(Ref::from_sexp(p, cx))
                    }
                })
            })
            .unwrap();
        let View::Promise(pr) = p.bind(cx).view() else { panic!() };
        assert!(pr.is_unboxed());
        let x = sym(cx, s, "x");
        cx.define_var(x, p, g).unwrap();
        assert_eq!(cx.binding_type(x, g).unwrap(), robigo_rtcore::BindingType::Forced);
        let a = s.capture(cx, |cx, o| cx.force_promise(p, o)).unwrap();
        let b = s.capture(cx, |cx, o| cx.promise_value(p, o).map(|_| ())).unwrap();
        assert_eq!(real(a.bind(cx)), 2.5);
        assert_eq!(a.bind(cx), b.bind(cx), "boxed once, stored back");
        let View::Promise(pr) = p.bind(cx).view() else { panic!() };
        assert!(!pr.is_unboxed());
        assert_eq!(pr.value(), a.bind(cx));
        // a promise of a function further out: the scalar is skipped
        let p2 = s
            .capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let nil = cx.nil().sexp();
                    // SAFETY: as above.
                    unsafe {
                        let p = cx.alloc_node_raw(PROMSXP, nil, nil, nil)?;
                        p.set_promise_unboxed(INTSXP, 7);
                        Ok(Ref::from_sexp(p, cx))
                    }
                })
            })
            .unwrap();
        let sh = shape(cx, s, &["h"]);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(p2)]);
        let h = sym(cx, s, "h");
        let fun = s.root(cx, closure(cx, cx.nil()));
        cx.define_var(h, fun, g).unwrap();
        let o = s.out(cx);
        let r = o.root();
        cx.find_fun3(h, f, None, o).unwrap();
        assert_eq!(r.bind(cx), fun.bind(cx));
    });
}

/// An environment's overflow block holds at most 2^16 bindings (what a
/// location encodes): an unhashed environment, all of whose bindings are
/// beyond its frame's shape, takes 2^16 and refuses one more with robigo's
/// "not implemented yet" error. The last growth (to 2 MiB) is a large
/// request, retried after a collection under gctorture.
#[test]
#[cfg_attr(miri, ignore = "65,537 symbols")]
fn an_overflow_block_past_the_slot_limit_is_refused() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let e = s.root(cx, cx.new_env(g.bind(cx), false, 0).unwrap());
        for i in 0..65_536 {
            assign(cx, &format!("v{i}"), i as f64, e).unwrap();
        }
        let err = assign(cx, "v65536", 0.0, e).unwrap_err();
        let msg = cx.scope(|cx, s| {
            let out = s.out(cx);
            let m = out.root();
            cx.resolve_exit(err, Some(out));
            String::from_utf8(m.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap()
        });
        assert_eq!(
            msg,
            "robigo: an environment of more than 65536 variables beyond its frame's shape is not implemented yet"
        );
        for i in [0, 32_767, 32_768, 65_535] {
            let v = get_in(cx, s, &format!("v{i}"), e);
            assert_eq!(v.bind(cx).as_vector::<f64>().unwrap().get(0), i as f64, "v{i}");
        }
    });
}

/// A closure frame of more slots than a binding location encodes (2^16) is
/// refused with robigo's "not implemented yet" error; one of exactly 2^16
/// is made.
#[test]
#[cfg_attr(miri, ignore = "65,537 symbols")]
fn a_frame_past_the_slot_limit_is_refused() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let names: Vec<String> = (0..65_537).map(|i| format!("v{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let big = shape(cx, s, &refs);
        let out = s.out(cx);
        let e = cx.new_closure_frame(big, g, g, &[], out).unwrap_err();
        assert_eq!(cx.exit_info(&e).kind, robigo_rtcore::ExitKind::Error);
        let msg = cx.scope(|cx, s| {
            let out = s.out(cx);
            let m = out.root();
            cx.resolve_exit(e, Some(out));
            String::from_utf8(m.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap()
        });
        assert_eq!(msg, "robigo: a function frame of more than 65536 variables is not implemented yet");
        let fits = shape(cx, s, &refs[..65_536]);
        let out = s.out(cx);
        assert!(cx.new_closure_frame(fits, g, g, &[], out).is_ok());
    });
}

#[test]
fn a_slot_frames_shape_and_overflow() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["x", "y"]);
        let f = call_frame(cx, s, sh, &[]);
        let (got, overflow) = cx.slot_frame_shape(f.bind(cx)).unwrap();
        assert_eq!(got.sexp(), sh.bind(cx).sexp());
        assert!(!overflow);
        // a name of the shape: still no overflow
        assign(cx, "x", 1.0, f).unwrap();
        assert!(!cx.slot_frame_shape(f.bind(cx)).unwrap().1);
        // any other name goes to the overflow block
        assign(cx, "z", 2.0, f).unwrap();
        let (got, overflow) = cx.slot_frame_shape(f.bind(cx)).unwrap();
        assert_eq!(got.sexp(), sh.bind(cx).sexp());
        assert!(overflow);
        // not slot frames
        assert!(cx.slot_frame_shape(cx.global_env()).is_none());
        assert!(cx.slot_frame_shape(cx.base_env()).is_none());
        let h = s.root(cx, cx.new_env(cx.global_env(), true, 0).unwrap());
        assert!(cx.slot_frame_shape(h.bind(cx)).is_none());
        assert!(cx.slot_frame_shape(cx.nil()).is_none());
    });
}

#[test]
fn slot_access_by_index_in_a_frame_of_another_shape() {
    use robigo_rtcore::RawBinding;
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let code = shape(cx, s, &["x", "y"]);
        let ext = shape(cx, s, &["x", "y", ".Generic", ".Class"]);
        let other = shape(cx, s, &["a", "b", "y"]);
        let short = shape(cx, s, &["x"]);
        let one = num(cx, s, 1.0);
        let same = call_frame(cx, s, code, &[SlotInit::Value(one)]);
        let m = call_frame(cx, s, ext, &[SlotInit::Value(one)]);
        let generic = s.root(cx, cx.mk_string(b"area", robigo_rtcore::Encoding::Native).unwrap());
        let class = s.root(cx, cx.mk_string(b"sq", robigo_rtcore::Encoding::Native).unwrap());
        assign_obj(cx, ".Generic", generic, m).unwrap();
        assign_obj(cx, ".Class", class, m).unwrap();
        let o = call_frame(cx, s, other, &[SlotInit::Value(one), SlotInit::Value(one)]);
        let sh = call_frame(cx, s, short, &[SlotInit::Value(one)]);
        let (c, x, y) = (
            code.bind(cx).sexp(),
            cx.install(b"x").unwrap().as_ref().sexp(),
            cx.install(b"y").unwrap().as_ref().sexp(),
        );
        let raw = |cx: &Cx, f: Root<'_>, i: usize| unsafe { cx.frame_slot_raw(f.bind(cx).sexp(), c, i) };
        let store = |cx: &Cx, f: Root<'_>, i: usize, sym: Sexp, v: f64| unsafe {
            cx.frame_store_scalar_raw(f.bind(cx).sexp(), c, i, sym, Scalar::Real(v))
        };
        // the extended method frame hits, as the code's own frame does
        let v = one.bind(cx).sexp();
        assert_eq!(raw(cx, same, 0), Some(RawBinding::Value(v)));
        assert_eq!(raw(cx, m, 0), Some(RawBinding::Value(v)));
        assert_eq!(raw(cx, o, 0), None);
        assert_eq!(raw(cx, o, 1), None);
        assert_eq!(raw(cx, sh, 1), None);
        assert!(!store(cx, o, 1, y, 5.0));
        assert!(!store(cx, sh, 1, y, 5.0));
        assert!(real(get_in(cx, s, "b", o).bind(cx)) == 1.0);
        assert_eq!(raw(cx, same, 1), None);
        assert_eq!(raw(cx, m, 1), None);
        assert!(store(cx, same, 1, y, 2.0));
        assert!(store(cx, m, 1, y, 2.0));
        assert_eq!(raw(cx, same, 1), Some(RawBinding::Scalar(Scalar::Real(2.0))));
        assert_eq!(raw(cx, m, 1), Some(RawBinding::Scalar(Scalar::Real(2.0))));
        assert_eq!(strings(get_in(cx, s, ".Generic", m).bind(cx)), ["area"]);
        assert_eq!(strings(get_in(cx, s, ".Class", m).bind(cx)), ["sq"]);
        assert_eq!(ls(cx, m, true), "y .Class .Generic x");
        assert_eq!(ls(cx, same, true), "y x");
        assert!(rm(cx, "x", same));
        assert!(rm(cx, "x", m));
        assert_eq!(raw(cx, same, 0), None);
        assert_eq!(raw(cx, m, 0), None);
        assert!(store(cx, same, 0, x, 3.0));
        assert!(store(cx, m, 0, x, 3.0));
        assert_eq!(raw(cx, same, 0), Some(RawBinding::Scalar(Scalar::Real(3.0))));
        assert_eq!(raw(cx, m, 0), Some(RawBinding::Scalar(Scalar::Real(3.0))));
        assert_eq!(ls(cx, m, true), "x y .Class .Generic");
        assert_eq!(strings(get_in(cx, s, ".Generic", m).bind(cx)), ["area"]);
    });
}

#[test]
fn dispatch_slots_list_before_the_formals() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["x", "z", "y", ".Generic", ".Class", ".Method"]);
        let one = num(cx, s, 1.0);
        let f = call_frame(cx, s, sh, &[SlotInit::Value(one), SlotInit::Missing]);
        let g = s.root(cx, cx.mk_string(b"area", robigo_rtcore::Encoding::Native).unwrap());
        let c = s.root(cx, cx.mk_string(b"sq", robigo_rtcore::Encoding::Native).unwrap());
        let m = s.root(cx, cx.mk_string(b"area.sq", robigo_rtcore::Encoding::Native).unwrap());
        cx.bind_frame_slots(f, &[(3, g), (4, c), (5, m)]).unwrap();
        assert_eq!(ls(cx, f, true), ".Generic .Class .Method x z");
        assert_eq!(ls(cx, f, false), "x z");
        assert_eq!(strings(get_in(cx, s, ".Method", f).bind(cx)), ["area.sq"]);
        assign(cx, "y", 2.0, f).unwrap();
        assert_eq!(ls(cx, f, true), "y .Generic .Class .Method x z");
        // all in the frame's slots: no overflow block
        assert!(!cx.slot_frame_shape(f.bind(cx)).unwrap().1);
        let sh2 = shape(cx, s, &[".Class", "w", ".Generic"]);
        let f2 = call_frame(cx, s, sh2, &[SlotInit::Value(one)]);
        cx.bind_frame_slots(f2, &[(2, g), (1, m)]).unwrap();
        assert_eq!(ls(cx, f2, true), ".Generic w .Class");
        assert!(real(get_in(cx, s, ".Class", f2).bind(cx)) == 1.0);
        assert_eq!(strings(get_in(cx, s, "w", f2).bind(cx)), ["area.sq"]);
    });
}

// ---- S3 dispatch's argument aliases (env::alias) -------------------------------

fn in_call(cx: &mut Cx, f: Root<'_>, body: impl FnOnce(&mut Cx) -> RResult<()>) {
    use robigo_rtcore::{FunctionContext, Promargs, ctxt};
    cx.begin_call(f);
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let nil = s.root(cx, cx.nil());
        let spec = FunctionContext {
            callflag: ctxt::RETURN,
            call: nil,
            cloenv: f,
            sysparent: g,
            callfun: nil,
            promargs: Promargs::Filled(nil),
        };
        let mut no_on_exit = |_: &mut Cx, _: Root<'_>, _: Root<'_>| Ok(());
        let out = s.out(cx);
        cx.function_context(&spec, out, &mut no_on_exit, |cx, _, out| {
            body(cx)?;
            out.set(cx, cx.nil());
            Ok(())
        })
        .unwrap();
    });
    cx.end_call(f, true);
}

fn forced_real(r: Ref<'_>) -> f64 {
    match r.view() {
        View::Promise(p) => real(p.value()),
        v => panic!("not a promise: {v:?}"),
    }
}

#[test]
fn a_methods_aliases_share_its_generics_arguments() {
    use robigo_rtcore::{ArgSlot, RawBinding};
    let mut iso = iso();
    let cx = iso.cx();
    {
        let mut h = cx.hooks();
        h.eval = test_eval;
        cx.install_hooks(h);
    }
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["x", "y", "z", "w"]);
        let expr = sym(cx, s, "some_expr");
        let five = num(cx, s, 5.0);
        let six = num(cx, s, 6.0);
        let generic = call_frame(
            cx,
            s,
            sh,
            &[
                SlotInit::Delayed { expr, value: None, bytecode: false },
                SlotInit::Forced { expr, value: five },
                SlotInit::Forced { expr, value: six },
                SlotInit::Forced { expr, value: five },
            ],
        );
        in_call(cx, generic, |cx| {
            cx.scope(|cx, s| {
                let aliases: Vec<SlotInit<'_>> =
                    (0..4).map(|index| SlotInit::Alias { frame: generic, index }).collect();
                cx.reserve_alias_promises(aliases.len())?;
                let m = call_frame(cx, s, sh, &aliases);
                in_call(cx, m, |cx| {
                    cx.scope(|cx, s| {
                        let raw = |cx: &Cx, f: Root<'_>, i| unsafe { cx.arg_slot_raw(f.bind(cx).sexp(), i) };
                        let (e, v5) = (expr.bind(cx).sexp(), five.bind(cx).sexp());
                        assert_eq!(raw(cx, m, 0), Some(ArgSlot::Delayed { expr: e }));
                        assert_eq!(raw(cx, m, 1), Some(ArgSlot::Forced { value: v5, expr: e }));
                        let (mf, gf, shp) = (m.bind(cx).sexp(), generic.bind(cx).sexp(), sh.bind(cx).sexp());
                        // (the VM's direct read leaves an alias to its
                        // fallback, which reads through it; the walk finds
                        // a thunk of the alias, which `force_arg` forces
                        // through)
                        assert_eq!(unsafe { cx.frame_slot_raw(mf, shp, 1) }, None);
                        let ysym = cx.install(b"y").unwrap().as_ref().sexp();
                        let xsym = cx.install(b"x").unwrap().as_ref().sexp();
                        assert_eq!(unsafe { cx.slot_lookup_raw(ysym, mf, shp, 1) }, RawBinding::Forced(v5));
                        let walked = unsafe { cx.var_lookup_raw(ysym, mf) };
                        assert!(matches!(walked, RawBinding::Thunk(l) if l.frame() == mf && l.index() == 1));
                        let out = s.out(cx);
                        let forced = out.root();
                        cx.force_arg(m, 1, out)?;
                        assert_eq!(forced.bind(cx).sexp(), v5);
                        let thunk = unsafe { cx.slot_lookup_raw(xsym, mf, shp, 0) };
                        assert!(matches!(thunk, RawBinding::Thunk(l) if l.frame() == gf && l.index() == 0));
                        assert!(matches!(binding(cx, m, "y").unwrap().get(cx), BindingValue::Deferred));
                        // as an object: the generic's promise, in both frames
                        let p = get_in(cx, s, "y", m);
                        assert_eq!(p.bind(cx).sexptype(), PROMSXP);
                        assert_eq!(get_in(cx, s, "y", generic).bind(cx).sexp(), p.bind(cx).sexp());
                        assert_eq!(forced_real(p.bind(cx)), 5.0);
                        assign(cx, "z", 1.0, generic)?;
                        assert_eq!(real(get_in(cx, s, "z", generic).bind(cx)), 1.0);
                        assert_eq!(forced_real(get_in(cx, s, "z", m).bind(cx)), 6.0);
                        assert!(rm(cx, "w", generic));
                        assert_eq!(forced_real(get_in(cx, s, "w", m).bind(cx)), 5.0);
                        assign(cx, "x", 2.0, m)?;
                        assert_eq!(real(get_in(cx, s, "x", m).bind(cx)), 2.0);
                        assert_eq!(raw(cx, generic, 0), Some(ArgSlot::Delayed { expr: e }));
                        #[cfg(not(miri))]
                        collect(cx);
                        Ok(())
                    })
                });
                Ok(())
            })
        });
    });
}

#[test]
fn a_methods_aliases_become_the_promise_when_its_call_ends() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["x", "y"]);
        let expr = sym(cx, s, "some_expr");
        let five = num(cx, s, 5.0);
        let generic = call_frame(
            cx,
            s,
            sh,
            &[SlotInit::Delayed { expr, value: None, bytecode: false }, SlotInit::Forced { expr, value: five }],
        );
        in_call(cx, generic, |cx| {
            cx.scope(|cx, s| {
                let aliases =
                    [SlotInit::Alias { frame: generic, index: 0 }, SlotInit::Alias { frame: generic, index: 1 }];
                cx.reserve_alias_promises(aliases.len())?;
                let m = call_frame(cx, s, sh, &aliases);
                cx.begin_call(m);
                cx.end_call(m, false);
                for name in ["x", "y"] {
                    let BindingValue::Value(p) = binding(cx, m, name).unwrap().get(cx) else {
                        panic!("{name}: no promise in the method's frame")
                    };
                    assert_eq!(p.sexptype(), PROMSXP, "{name}");
                    let BindingValue::Value(q) = binding(cx, generic, name).unwrap().get(cx) else {
                        panic!("{name}: no promise in the generic's frame")
                    };
                    assert_eq!(p.sexp(), q.sexp(), "{name}: one promise");
                }
                let BindingValue::Value(px) = binding(cx, m, "x").unwrap().get(cx) else { unreachable!() };
                let View::Promise(px) = px.view() else { unreachable!() };
                assert_eq!(px.value().sexp(), cx.unbound().sexp(), "x is still unforced");
                Ok(())
            })
        });
    });
}

#[test]
fn locking_an_alias_marks_the_shared_promise() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let sh = shape(cx, s, &["x", "y"]);
        let expr = sym(cx, s, "some_expr");
        let five = num(cx, s, 5.0);
        let generic = call_frame(
            cx,
            s,
            sh,
            &[SlotInit::Forced { expr, value: five }, SlotInit::Delayed { expr, value: None, bytecode: false }],
        );
        in_call(cx, generic, |cx| {
            cx.scope(|cx, s| {
                let aliases = [SlotInit::Alias { frame: generic, index: 0 }];
                cx.reserve_alias_promises(aliases.len())?;
                let m = call_frame(cx, s, sh, &aliases);
                in_call(cx, m, |cx| {
                    cx.scope(|cx, s| {
                        let x = sym(cx, s, "x");
                        cx.lock_binding(x, m)?;
                        cx.unlock_binding(x, m)?;
                        let p = get_in(cx, s, "x", m);
                        assert_eq!(p.bind(cx).sexptype(), PROMSXP);
                        assert_eq!(get_in(cx, s, "x", generic).bind(cx).sexp(), p.bind(cx).sexp());
                        assert_eq!(unsafe { p.bind(cx).sexp().refcnt() }, u16::MAX, "the promise is not marked");
                        // the generic's delayed argument, locked with its frame
                        cx.lock_environment(generic, true)?;
                        let q = get_in(cx, s, "y", generic);
                        assert_eq!(q.bind(cx).sexptype(), PROMSXP);
                        assert_eq!(unsafe { q.bind(cx).sexp().refcnt() }, u16::MAX, "the promise is not marked");
                        Ok(())
                    })
                });
                Ok(())
            })
        });
    });
}

#[test]
fn growable_locked_binding_saturates_refcnt_on_every_read_path() {
    fn make_growable<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>) -> Root<'s> {
        let v = s
            .capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(16)?;
                    let na = cx.na_string();
                    for i in 0..16 {
                        v.set(i, na);
                    }
                    v.set_growable(1);
                    Ok(v.finish().into())
                })
            })
            .unwrap();
        assert!(!cx.shared(v.bind(cx)));
        v
    }

    fn bind_growable<'s>(
        cx: &mut Cx,
        s: robigo_rtcore::Scope<'s>,
        g: Root<'_>,
        sh: Root<'_>,
        is_hashed: bool,
    ) -> (Root<'s>, Root<'s>, Root<'s>) {
        let f =
            if is_hashed { s.root(cx, cx.new_env(g.bind(cx), true, 29).unwrap()) } else { call_frame(cx, s, sh, &[]) };
        let x = sym(cx, s, "x");
        let v = make_growable(cx, s);
        cx.define_var(x, v, f).unwrap();
        cx.lock_binding_growable(x, f).unwrap();
        assert!(cx.binding_is_locked(x, f).unwrap());
        assert!(cx.binding_equals_raw(x, f, v));
        assert!(!cx.shared(v.bind(cx)), "lock_binding_growable must keep refcnt == 1");
        assert!(cx.grow_in_place(v, 2), "must grow in place while unread");
        (f, x, v)
    }

    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let sh = shape(cx, s, &["x"]);

        // Test every read/exposure path on both a shaped slot frame (`At::FrameSlot`)
        // and a hashed frame (`At::Cell`).
        for is_hashed in [false, true] {
            // 1. find_var_in_frame3 (`binding_value`)
            {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let out = s.out(cx);
                cx.find_var_in_frame3(f, x, true, out).unwrap();
                assert!(cx.shared(v.bind(cx)), "find_var_in_frame3 must saturate refcnt");
                assert!(!cx.grow_in_place(v, 3));
            }
            // 2. frame_binding().get(cx) (`Binding::get`)
            {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let robigo_rtcore::View::Env(er) = f.bind(cx).view() else { panic!() };
                let Lookup::Bound(b) = cx.frame_binding(er, x.bind(cx).as_sym().unwrap()) else { panic!() };
                let BindingValue::Value(_) = b.get(cx) else { panic!() };
                assert!(cx.shared(v.bind(cx)), "Binding::get must saturate refcnt");
            }
            // 3. var_lookup_raw
            {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let b = unsafe { cx.var_lookup_raw(x.bind(cx).sexp(), f.bind(cx).sexp()) };
                assert!(matches!(b, robigo_rtcore::RawBinding::Value(_)));
                assert!(cx.shared(v.bind(cx)), "var_lookup_raw must saturate refcnt");
            }
            // 3b. frame_lookup_raw (hands the binding to the general read)
            {
                let (f, x, _v) = bind_growable(cx, s, g, sh, is_hashed);
                let b = unsafe { cx.frame_lookup_raw(x.bind(cx).sexp(), f.bind(cx).sexp()) };
                assert!(matches!(b, robigo_rtcore::RawBinding::Special));
            }
            // 4. frame_slot_raw (slot frames only: growably-locked slots are
            //    cell-backed, so `frame_slot_raw` returns `None` and the VM
            //    falls through to `slot_lookup_raw` / `var_lookup_raw` which
            //    saturates refcnt).
            if !is_hashed {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let fast = unsafe { cx.frame_slot_raw(f.bind(cx).sexp(), sh.bind(cx).sexp(), 0) };
                assert!(fast.is_none(), "growably-locked slot must bypass frame_slot_raw");
                let slow = unsafe { cx.slot_lookup_raw(x.bind(cx).sexp(), f.bind(cx).sexp(), sh.bind(cx).sexp(), 0) };
                assert!(matches!(slow, robigo_rtcore::RawBinding::Value(_)));
                assert!(cx.shared(v.bind(cx)), "slot_lookup_raw must saturate refcnt");
            }
            // 5. find_var_loc_in_frame + var_loc_value_non_active
            {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let co = s.out(cx);
                let cell = co.root();
                assert!(cx.find_var_loc_in_frame(f, x, co).unwrap());
                assert!(cx.shared(v.bind(cx)), "find_var_loc_in_frame must saturate refcnt");
                let vo = s.out(cx);
                cx.var_loc_value_non_active(cell, vo);
                assert!(cx.shared(v.bind(cx)));
            }
            // 6. frame_snapshot (slot frames only — prevents C walking FRAME from mutating live growable STRSXP)
            if !is_hashed {
                let (f, _x, v) = bind_growable(cx, s, g, sh, is_hashed);
                let snap = s.out(cx);
                cx.frame_snapshot(f, snap).unwrap();
                assert!(cx.shared(v.bind(cx)), "frame_snapshot must saturate refcnt");
            }
            // 7. unlock_binding
            {
                let (f, x, v) = bind_growable(cx, s, g, sh, is_hashed);
                cx.unlock_binding(x, f).unwrap();
                assert!(cx.shared(v.bind(cx)), "unlock_binding must saturate refcnt");
            }
        }

        // Base environment falls back to normal lock_binding (marks not-mutable immediately).
        let base = s.root(cx, cx.base_env());
        let bx = sym(cx, s, "__robigo_test_growable_base__");
        let bv = make_growable(cx, s);
        cx.define_var(bx, bv, base).unwrap();
        cx.lock_binding_growable(bx, base).unwrap();
        assert!(cx.shared(bv.bind(cx)), "base bindings must not remain growably locked");
        cx.unlock_binding(bx, base).unwrap();
    });
}

#[test]
fn large_slot_frame_shape_snapshot_and_lock_environment() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());
        let names: Vec<String> = (0..128).map(|i| format!("arg_{i}")).collect();
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let sh = shape(cx, s, &name_refs);

        let expr = s.root(cx, cx.alloc_copy(&[42i32]).unwrap().finish());
        let args: Vec<SlotInit<'_>> = (0..128)
            .map(|i| {
                if i % 3 == 0 {
                    SlotInit::Default(expr)
                } else if i % 3 == 1 {
                    SlotInit::Delayed { expr, value: None, bytecode: false }
                } else {
                    SlotInit::Value(expr)
                }
            })
            .collect();

        let fo = s.out(cx);
        let f = fo.root();
        cx.new_closure_frame(sh, g, g, &args, fo).unwrap();
        // Add overflow bindings too (including an unboxed scalar).
        for j in 0..16 {
            let ov = sym(cx, s, &format!("ov_{j}"));
            cx.define_scalar(ov, robigo_rtcore::Scalar::Int(j), f).unwrap();
        }
        // Snapshot materializes every delayed/scalar slot in inline + overflow.
        let snap_out = s.out(cx);
        let snap = snap_out.root();
        cx.frame_snapshot(f, snap_out).unwrap();
        let mut count = 0usize;
        let mut cur = snap.bind(cx);
        while let Some(p) = cur.as_cons() {
            count += 1;
            cur = p.cdr();
        }
        assert_eq!(count, 128 + 16, "frame_snapshot must include all inline + overflow bindings");

        // Also verify lock_environment on a fresh large delayed slot frame (inline + overflow).
        let fo2 = s.out(cx);
        let f2 = fo2.root();
        cx.new_closure_frame(sh, g, g, &args, fo2).unwrap();
        for j in 0..8 {
            let ov = sym(cx, s, &format!("ov2_{j}"));
            cx.define_scalar(ov, robigo_rtcore::Scalar::Int(j), f2).unwrap();
        }
        cx.lock_environment(f2, true).unwrap();
        for name in &names {
            let sy = sym(cx, s, name);
            assert!(cx.binding_is_locked(sy, f2).unwrap());
        }
        for j in 0..8 {
            let ov = sym(cx, s, &format!("ov2_{j}"));
            assert!(cx.binding_is_locked(ov, f2).unwrap());
        }
    });
}

#[test]
fn ls_baseenv_and_builtin_symbols_filter_before_sort() {
    let mut iso = iso();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let v = s.root(cx, cx.alloc_copy(&[1i32]).unwrap().finish());
        let kept_a = sym(cx, s, "robigo_base_a");
        let kept_dot = sym(cx, s, ".robigo_base_dot");
        cx.define_var(kept_a, v, base).unwrap();
        cx.define_var(kept_dot, v, base).unwrap();

        // Intern 2,000 unrelated symbols that are NOT bound in baseenv().
        for i in 0..2000 {
            let _ = cx.install(format!("robigo_extra_sym_{i}").as_bytes()).unwrap();
        }
        let ls_no_dots = s.out(cx);
        let r1 = ls_no_dots.root();
        cx.ls_internal(base, false, ls_no_dots).unwrap();
        let v1 = r1.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
        let names1: Vec<String> =
            (0..v1.len()).map(|i| String::from_utf8_lossy(v1.get(i).bytes()).into_owned()).collect();
        assert!(names1.contains(&String::from("robigo_base_a")));
        assert!(!names1.contains(&String::from(".robigo_base_dot")));
        assert!(!names1.iter().any(|n| n.starts_with("robigo_extra_sym_")));

        let ls_all = s.out(cx);
        let r2 = ls_all.root();
        cx.ls_internal(base, true, ls_all).unwrap();
        let v2 = r2.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
        let names2: Vec<String> =
            (0..v2.len()).map(|i| String::from_utf8_lossy(v2.get(i).bytes()).into_owned()).collect();
        assert!(names2.contains(&String::from("robigo_base_a")));
        assert!(names2.contains(&String::from(".robigo_base_dot")));
        assert!(!names2.iter().any(|n| n.starts_with("robigo_extra_sym_")));

        let bs_out = s.out(cx);
        let bs = bs_out.root();
        cx.builtin_symbols(false, bs_out).unwrap();
        let bv = bs.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap();
        let bnames: Vec<String> = (0..bv.len())
            .map(|i| String::from_utf8_lossy(bv.get(i).as_sym().unwrap().name_bytes()).into_owned())
            .collect();
        assert!(bnames.contains(&String::from("robigo_base_a")));
        assert!(bnames.contains(&String::from(".robigo_base_dot")));
        assert!(!bnames.iter().any(|n| n.starts_with("robigo_extra_sym_")));
    });
}
