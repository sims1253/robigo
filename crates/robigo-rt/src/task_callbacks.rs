//! Top-level task callbacks (`R_addTaskCallback`, `R_getTaskCallbackNames`,
//! `R_removeTaskCallback`, and `Rf_callToplevelHandlers`).
//!
//! Ported from `R-4.6.2/src/main/main.c` (`Rf_addTaskCallback`,
//! `Rf_removeTaskCallbackByName`, `Rf_removeTaskCallbackByIndex`,
//! `R_removeTaskCallback`, `R_getTaskCallbackNames`,
//! `Rf_callToplevelHandlers`, `R_taskCallbackRoutine`, `R_addTaskCallback`).

use robigo_heap::types::{LGLSXP, STRSXP};
use robigo_rtbuiltins::attrib::{Attr, Attrs};
use robigo_rtbuiltins::util::as_logical;
use robigo_rtcore::{Char, Cx, Encoding, Global, Out, RResult, RSym, Root};
use std::cell::RefCell;

#[derive(robigo_rtcore::Persist)]
struct CallbackEntry {
    id: u64,
    name: Vec<u8>,
    func: Global,
    data: Global,
    use_data: bool,
}

#[derive(Default, robigo_rtcore::Persist)]
struct State {
    next_id: u64,
    handlers: Vec<CallbackEntry>,
    #[persist(rebuild = "false")]
    running: bool,
}

#[derive(Default, robigo_rtcore::Persist)]
pub(crate) struct TaskCallbacks(RefCell<State>);
robigo_rtcore::impl_persist_ext!(TaskCallbacks, "rt::TaskCallbacks");

/// Whether `call_toplevel_handlers` is currently on the stack for this isolate.
pub(crate) fn is_running(cx: &Cx) -> bool {
    cx.ext::<TaskCallbacks>().is_some_and(|st| st.0.borrow().running)
}

fn state(cx: &mut Cx) -> &TaskCallbacks {
    if cx.ext::<TaskCallbacks>().is_none() {
        cx.set_ext(TaskCallbacks::default());
    }
    cx.ext::<TaskCallbacks>().expect("just installed")
}

/// `R_addTaskCallback(f, data, useData, name)` (called via `.Call`).
// R: main.c:R_addTaskCallback, Rf_addTaskCallback
pub fn add_task_callback(
    cx: &mut Cx,
    f: Root<'_>,
    data: Root<'_>,
    use_data: Root<'_>,
    name: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let use_d = as_logical(cx, use_data.bind(cx)) != 0;
    let given_name = {
        let nv = name.bind(cx);
        nv.as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0).bytes().to_vec())
    };
    let func_g = cx.global(f.bind(cx));
    let data_g = cx.global(data.bind(cx));

    let (pos, el_name) = {
        let st = state(cx);
        let mut s = st.0.borrow_mut();
        let pos = s.handlers.len() as i32;
        let el_name = match &given_name {
            Some(b) => b.clone(),
            None => format!("{}", pos + 1).into_bytes(),
        };
        let id = s.next_id;
        s.next_id += 1;
        s.handlers.push(CallbackEntry { id, name: el_name.clone(), func: func_g, data: data_g, use_data: use_d });
        (pos, el_name)
    };

    cx.build(out, |cx| {
        let mut idx = cx.alloc_copy(&[pos])?;
        let nm_val = if given_name.is_some() {
            name.bind(cx)
        } else {
            let mut nm = cx.alloc_vector::<Char<'_>>(1)?;
            nm.set(0, cx.mk_char(&el_name, Encoding::Native)?);
            nm.finish().into()
        };
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm_val });
        a.apply(cx, &mut idx)?;
        Ok(idx.finish().into())
    })
}

/// `R_getTaskCallbackNames()` (called via `.Call`).
// R: main.c:R_getTaskCallbackNames
pub fn get_task_callback_names(cx: &mut Cx, out: Out<'_>) -> RResult<()> {
    let names: Vec<Vec<u8>> = match cx.ext::<TaskCallbacks>() {
        Some(st) => st.0.borrow().handlers.iter().map(|h| h.name.clone()).collect(),
        None => Vec::new(),
    };
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(names.len())?;
        for (i, nm) in names.iter().enumerate() {
            ans.set(i, cx.mk_char(nm, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

/// `R_removeTaskCallback(which)` (called via `.Call`).
// R: main.c:R_removeTaskCallback, Rf_removeTaskCallbackByName, Rf_removeTaskCallbackByIndex
pub fn remove_task_callback(cx: &mut Cx, which: Root<'_>, out: Out<'_>) -> RResult<()> {
    let removed = if which.bind(cx).sexptype() == STRSXP {
        let target =
            which.bind(cx).as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0).bytes().to_vec());
        match target {
            None => false,
            Some(nm) => remove_by(cx, |h| h.name == nm),
        }
    } else {
        let id = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, which)?;
        if id == i32::MIN {
            false
        } else {
            let idx = id - 1;
            if idx < 0 {
                return Err(cx.error("negative index passed to R_removeTaskCallbackByIndex"));
            }
            remove_by_index(cx, idx as usize)
        }
    };
    cx.build_scalar(out, robigo_rtcore::Lgl(removed as i32))
}

fn remove_at(cx: &mut Cx, pos_fn: impl FnOnce(&[CallbackEntry]) -> Option<usize>) -> bool {
    let Some(st) = cx.ext::<TaskCallbacks>() else { return false };
    let popped = {
        let mut s = st.0.borrow_mut();
        pos_fn(&s.handlers).map(|pos| s.handlers.remove(pos))
    };
    if let Some(entry) = popped {
        cx.release_global(entry.func);
        cx.release_global(entry.data);
        true
    } else {
        false
    }
}

fn remove_by(cx: &mut Cx, pred: impl Fn(&CallbackEntry) -> bool) -> bool {
    remove_at(cx, |handlers| handlers.iter().position(pred))
}

fn remove_by_index(cx: &mut Cx, idx: usize) -> bool {
    remove_at(cx, |handlers| (idx < handlers.len()).then_some(idx))
}

/// `Rf_callToplevelHandlers(expr, value, succeeded, visible)`: invoke every
/// registered top-level task callback after a top-level expression finishes.
// R: main.c:Rf_callToplevelHandlers, R_taskCallbackRoutine
pub fn call_toplevel_handlers(cx: &mut Cx, expr: Root<'_>, value: Root<'_>, succeeded: bool, visible: bool) {
    let Some(st) = cx.ext::<TaskCallbacks>() else { return };
    {
        let mut s = st.0.borrow_mut();
        if s.running || s.handlers.is_empty() {
            return;
        }
        s.running = true;
    }

    // Walk handlers in order; re-lookup by id each step so removals/additions
    // during a callback cannot corrupt iteration.
    let mut visited: Vec<u64> = Vec::new();
    loop {
        let again = cx.scope(|cx, s| {
            let next = {
                let st = cx.ext::<TaskCallbacks>().unwrap();
                let st_ref = st.0.borrow();
                let found = st_ref.handlers.iter().find(|h| !visited.contains(&h.id)).map(|h| {
                    (h.id, h.name.clone(), h.use_data, s.root(cx, h.func.bind(cx)), s.root(cx, h.data.bind(cx)))
                });
                if let Some((id, ..)) = &found {
                    visited.push(*id);
                }
                found
            };
            let (id, name, use_data, func_r, data_r) = next?;

            let again = run_one_callback(cx, func_r, data_r, use_data, expr, value, succeeded, visible);

            if !cx.collected_warnings().is_empty() {
                let msg =
                    format!("warning messages from top-level task callback '{}'\n", String::from_utf8_lossy(&name));
                cx.reprintf(msg.as_bytes());
                crate::repl::print_warnings(cx);
            }

            if !again {
                remove_by(cx, |h| h.id == id);
            }
            Some(())
        });
        if again.is_none() {
            break;
        }
    }

    if let Some(st) = cx.ext::<TaskCallbacks>() {
        st.0.borrow_mut().running = false;
    }
}

/// Run one R task callback function inside a fresh environment inheriting from
/// `R_GlobalEnv`, catching any error (`R_tryEval`).
// R: main.c:R_taskCallbackRoutine
#[allow(clippy::too_many_arguments)]
fn run_one_callback(
    cx: &mut Cx,
    func_r: Root<'_>,
    data_r: Root<'_>,
    use_data: bool,
    expr: Root<'_>,
    value: Root<'_>,
    succeeded: bool,
    visible: bool,
) -> bool {
    cx.scope(|cx, s| {
        let g = s.root(cx, cx.global_env());

        let Ok(rho) = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(g.bind(cx), false, 0))) else {
            return false;
        };
        let Ok(cb_sym) = cx.install_rooted(s, b"cb") else { return false };
        let Ok(expr_sym) = cx.install_rooted(s, b"expr") else { return false };
        let Ok(val_sym) = cx.install_rooted(s, b"value") else { return false };
        let Ok(succ_sym) = cx.install_rooted(s, b"succeeded") else { return false };
        let Ok(vis_sym) = cx.install_rooted(s, b"visible") else { return false };
        let Ok(data_sym) = cx.install_rooted(s, b"data") else { return false };

        let Ok(succ_r) = s.capture(cx, |cx, o| cx.build_scalar(o, robigo_rtcore::Lgl(succeeded as i32))) else {
            return false;
        };
        let Ok(vis_r) = s.capture(cx, |cx, o| cx.build_scalar(o, robigo_rtcore::Lgl(visible as i32))) else {
            return false;
        };

        let _ = cx.define_var(cb_sym, func_r, rho);
        let _ = cx.define_var(expr_sym, expr, rho);
        let _ = cx.define_var(val_sym, value, rho);
        let _ = cx.define_var(succ_sym, succ_r, rho);
        let _ = cx.define_var(vis_sym, vis_r, rho);
        if use_data {
            let _ = cx.define_var(data_sym, data_r, rho);
        }

        let Ok(call_r) = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut tail = cx.nil();
                if use_data {
                    tail = cx.cons(data_sym.bind(cx), tail)?;
                }
                tail = cx.cons(vis_sym.bind(cx), tail)?;
                tail = cx.cons(succ_sym.bind(cx), tail)?;
                tail = cx.cons(val_sym.bind(cx), tail)?;
                tail = cx.cons(expr_sym.bind(cx), tail)?;
                cx.lcons(cb_sym.bind(cx), tail)
            })
        }) else {
            return false;
        };

        let out = s.out(cx);
        let out_r = out.root();
        // R: main.c:1956 — R_tryEval(e, rho, &errorOccurred)
        let done = crate::conditions::try_eval(cx, call_r, rho, false, out).unwrap_or(false);

        if done {
            let val = out_r.bind(cx);
            if val.sexptype() != LGLSXP {
                let _ = cx.warning("top-level task callback did not return a logical value");
            }
            as_logical(cx, out_r.bind(cx)) != 0
        } else {
            false
        }
    })
}
