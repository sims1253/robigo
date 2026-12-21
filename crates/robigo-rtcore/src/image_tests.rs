//! A heap image (robigo-heap's `image`, G6 stage 1) of an isolate after
//! the boot heap's freeze: its whole root set written, loaded into a new
//! heap (relocated, through the in-memory seam), and the same graph from
//! the same roots there, before and after collections of the loaded heap.
//! The isolate's state itself (stage 2) is not rebuilt from the image: the
//! check is that everything an isolate holds can be written and comes back.

#![allow(unsafe_code)]

use crate::{Encoding, OwnedIsolate};
use robigo_heap::image::{Miss, Refusal, Spec, graph_digest, load_bytes, scan_body};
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
    // (the default range, which a 32-bit target can name too: a load from
    // memory relocates whatever the range; the isolate's numeric policy)
    let spec = Spec::new([1; 32], [2; 16], cx.numeric_policy());
    // SAFETY: one read of the core.
    if unsafe { cx.iso().core() }.gc_move() {
        // ROBIGO_GC_MOVE: a mover's heap is never written (and a load is
        // Miss::Mover). The writer refuses before it walks anything.
        let iso_ref = cx.iso();
        // SAFETY: no other reference into the core or the roots is live,
        // and nothing runs on the isolate meanwhile.
        let refused = unsafe { iso_ref.core().write_image(iso_ref.roots_mut(), &spec) };
        assert_eq!(refused.err(), Some(Refusal::Mover), "a mover's heap is never written");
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
        // an external pointer stamped with the move epoch, as the C
        // API's R_hashtab stamps its table (HT_VALIDATE), bound in the
        // global environment: the writer takes the tag as it is (the
        // graph digest hashes the word and the extra bits as written)
        let tsym = cx.install_rooted(s, b"image_test_hashtab")?;
        let o = s.out(cx);
        let t = o.root();
        cx.build(o, |cx| cx.extptr(0, cx.nil(), cx.nil()))?;
        // SAFETY: a live EXTPTRSXP of this isolate.
        unsafe { t.bind(cx).sexp().set_extptr_epoch(cx.gc_move_epoch()) };
        cx.define_var(tsym, t, global)?;
        Ok::<(), crate::RError>(())
    })
    .unwrap();
    cx.freeze_boot_heap();
    cx.collect();
    cx.collect();
    assert!(cx.frozen_count() > 0, "the freeze froze nothing");
    let epoch = cx.gc_move_epoch();
    let iso_ref = cx.iso();
    let mut vals = Vec::new();
    // SAFETY: no other reference into the roots is live, and nothing runs
    // on the isolate meanwhile.
    unsafe { iso_ref.roots_mut() }.trace(&mut Values(&mut vals));
    // SAFETY: as above, for the core too; the roots are the isolate's,
    // every edge live after the collection.
    let want = unsafe { graph_digest(iso_ref.core(), &vals) };
    // SAFETY: as above.
    let audit = unsafe { iso_ref.core().audit_image(iso_ref.roots_mut(), &spec) }
        .unwrap_or_else(|r| panic!("the isolate's heap is refused: {r}"));
    assert!(audit.body.untraced.is_empty(), "untraced words: {:?}", audit.body.untraced);
    // On 32-bit linear memory (wasm32), writer heap chunk addresses (~2-4 MiB)
    // overlap with 3-byte ASCII CHARSXP payloads such as "..." (0x002e2e2e) and
    // "$<-" (0x002d3c24), producing writer-heap atomic-payload hits that
    // byte-only `scan_body` does not see.
    let scanned = scan_body(&audit.bytes, &spec).unwrap();
    #[cfg(target_pointer_width = "64")]
    {
        assert!(audit.body.atomic_payload_hits.is_empty(), "payload hits: {:?}", audit.body.atomic_payload_hits);
        assert_eq!(scanned, audit.body);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert!(scanned.atomic_payload_hits.is_empty(), "image-range payload hits: {:?}", scanned.atomic_payload_hits);
        assert_eq!(scanned.objects, audit.body.objects);
        assert_eq!(scanned.words_scanned, audit.body.words_scanned);
        assert_eq!(scanned.bitmap_words, audit.body.bitmap_words);
        assert_eq!(scanned.binary_words, audit.body.binary_words);
        assert_eq!(scanned.untraced, audit.body.untraced);
    }
    assert!(audit.stale_writer_words.is_empty(), "stale writer words: {:?}", audit.stale_writer_words);
    let bytes = audit.bytes;
    // SAFETY: the image just written.
    let l = unsafe { load_bytes(&bytes, &spec) };
    if !freeze_env {
        assert_eq!(l.err(), Some(Miss::FreezeOff), "a frozen heap's image with the freeze off");
        return;
    }
    let mut l = l.unwrap_or_else(|m| panic!("the image loads: {m}"));
    assert_eq!(l.roots.len(), vals.len());
    // SAFETY: the loaded heap's roots, every edge an object of it or the
    // process's.
    assert_eq!(unsafe { graph_digest(&l.core, &l.roots) }, want);
    assert!(want.frozen > 0 && want.symbols > 50, "{want:?}");
    // the stamp came back as written (the digest), and the load started a
    // new epoch (every object is at another address than in the writer's
    // heap), so the stamp no longer validates: the table rehashes at its
    // first use
    assert_eq!(l.core.move_epoch(), epoch + 1);
    let mut r = List(l.roots.clone());
    for _ in 0..3 {
        // SAFETY: the loaded heap's roots, as above.
        unsafe {
            l.core.collect(&mut r);
            assert_eq!(graph_digest(&l.core, &r.0), want);
        }
    }
    eprintln!("isolate image: {} bytes, {want:?}, {:?}", bytes.len(), l.report);
}
