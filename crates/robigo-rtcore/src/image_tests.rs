//! A heap image (robigo-heap's `image`, G6 stage 1) of an isolate after
//! the boot heap's freeze: its whole root set written, loaded into a new
//! heap (relocated, through the in-memory seam), and the same graph from
//! the same roots there, before and after collections of the loaded heap.
//! The isolate's state itself (stage 2) is not rebuilt from the image: the
//! check is that everything an isolate holds can be written and comes back.

#![allow(unsafe_code)]

use crate::{Encoding, OwnedIsolate};
use robigo_heap::image::{Miss, Spec, graph_digest, load_bytes};
use robigo_heap::{Sexp, Trace, Visitor};

struct Values<'a>(&'a mut Vec<Sexp>);

impl Visitor for Values<'_> {
    fn edge(&mut self, e: &mut Sexp) {
        self.0.push(*e);
    }
}

struct List(Vec<Sexp>);

impl Trace for List {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for r in &mut self.0 {
            v.edge(r);
        }
    }
}

#[test]
fn an_isolate_after_the_freeze_round_trips_through_an_image() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    // SAFETY: one read of the core.
    if unsafe { cx.iso().core() }.gc_move() {
        // (ROBIGO_GC_MOVE: a mover's heap is never written,
        // Refusal::Mover, and a load is Miss::Mover)
        return;
    }
    // under ROBIGO_GC_FREEZE=0 the freeze is switched on for this isolate
    // (the tests' switch, before the boundary), so the heap written is a
    // frozen one as a default start's; loading it in that environment is
    // Miss::FreezeOff, checked below
    let freeze_env = cx.freeze_enabled();
    cx.set_freeze_enabled(true);
    cx.scope(|cx, s| {
        // boot-like state: environments and strings bound in base, a
        // string vector in the global environment (the session's)
        let base = s.root(cx, cx.base_env());
        let global = s.root(cx, cx.global_env());
        for i in 0..50 {
            let sym = cx.install_rooted(s, format!("image_test_{i}").as_bytes())?;
            let o = s.out(cx);
            let e = o.root();
            cx.build(o, |cx| cx.new_env(cx.base_env(), true, 0))?;
            cx.define_var(sym, e, base)?;
            let v = s.out(cx);
            let vr = v.root();
            cx.build(v, |cx| cx.mk_string(format!("value {i}").as_bytes(), Encoding::Native))?;
            let inner = cx.install_rooted(s, format!("inner_{i}").as_bytes())?;
            cx.define_var(inner, vr, e)?;
        }
        let gsym = cx.install_rooted(s, b"image_test_global")?;
        let o = s.out(cx);
        let g = o.root();
        cx.build(o, |cx| cx.mk_string(b"in the global environment", Encoding::Native))?;
        cx.define_var(gsym, g, global)?;
        Ok::<(), crate::RError>(())
    })
    .unwrap();
    cx.freeze_boot_heap();
    cx.collect();
    cx.collect();
    assert!(cx.frozen_count() > 0, "the freeze froze nothing");
    let iso_ref = cx.iso();
    // (the default range, which a 32-bit target can name too: a load from
    // memory relocates whatever the range)
    let spec = Spec::new([1; 32], [2; 16]);
    // SAFETY: no other reference into the core or the roots is live, and
    // nothing runs on the isolate meanwhile; the roots are the isolate's
    // (every edge live after the collection); the image loaded is the one
    // just written.
    unsafe {
        let core = iso_ref.core();
        let roots = iso_ref.roots_mut();
        let mut vals = Vec::new();
        roots.trace(&mut Values(&mut vals));
        let want = graph_digest(core, &vals);
        let bytes = core.write_image(roots, &spec).unwrap_or_else(|r| panic!("the isolate's heap is refused: {r}"));
        let l = load_bytes(&bytes, &spec);
        if !freeze_env {
            assert_eq!(l.err(), Some(Miss::FreezeOff), "a frozen heap's image with the freeze off");
            return;
        }
        let mut l = l.unwrap_or_else(|m| panic!("the image loads: {m}"));
        assert_eq!(l.roots.len(), vals.len());
        assert_eq!(graph_digest(&l.core, &l.roots), want);
        assert!(want.frozen > 0 && want.symbols > 50, "{want:?}");
        let mut r = List(l.roots.clone());
        for _ in 0..3 {
            l.core.collect(&mut r);
            assert_eq!(graph_digest(&l.core, &r.0), want);
        }
        eprintln!("isolate image: {} bytes, {want:?}, {:?}", bytes.len(), l.report);
    }
}
