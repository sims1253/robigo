//! Heap images (`robigo_heap::image`, G6 stage 1): a heap after the freeze
//! written, loaded at its link address and elsewhere, and collected.
//!
//! The gates (docs/ledger/g6/2026-12-09-heap-image.md):
//! - a load is the written graph from the roots ([`graph_digest`]: types,
//!   lengths, payloads, attributes, header bits, symbol identity, CHARSXP
//!   cache identity), at the link address and relocated;
//! - the loaded heap collects: churn under gctorture, its ordinary objects
//!   freed when unreachable, its frozen ones never swept, a store into a
//!   frozen object keeping its value alive;
//! - in a fresh process (a child of this test binary) a load at the link
//!   address takes over the image's constants and symbols and rewrites no
//!   word.
//!
//! Each test writes for its own range, since one process's loads keep the
//! process objects they took over.
//!
//! Native targets only: WebAssembly maps no image file (`image::load` is
//! `Miss::NoMappedImages` there); the in-memory seam's tests
//! (`gc::image::tests`, `load_bytes`) run on every target.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start

//!
//! And 64-bit targets only: each test writes for a range of its own at a
//! fixed address above 32 bits (`0x2400_0000_0000`, ...), 4 GiB long.

#![cfg(all(not(target_family = "wasm"), target_pointer_width = "64"))]
#![allow(clippy::undocumented_unsafe_blocks)]

use robigo_heap::image::{self, GraphDigest, Loaded, Miss, NumericPolicy, Spec, graph_digest};
use robigo_heap::types::*;
use robigo_heap::{Core, Safepoint, Sexp, Trace, Visitor, flags};

const KEY: [u8; 16] = *b"image-test-key!!";
const BUILD: [u8; 32] = [0x42; 32];
/// The child process's mode: the image to load and the digest it must be.
const CHILD: &str = "ROBIGO_IMAGE_TEST_CHILD";

fn spec(base: usize) -> Spec {
    Spec { base, span: 1 << 32, build_id: BUILD, key: KEY, numeric: NumericPolicy::Exact }
}

struct Roots(Vec<Sexp>);

impl Trace for Roots {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for r in &mut self.0 {
            v.edge(r);
        }
    }
}

/// A function of this binary that an external pointer names.
#[unsafe(no_mangle)]
pub extern "C" fn robigo_image_test_target() -> i32 {
    42
}

/// Root indexes of [`build`]'s graph.
const FROZEN_VEC: usize = 0;
const ORDINARY: usize = 1;
const EXTPTR: usize = 2;
const DOOMED: usize = 3;
const SYMBOL: usize = 4;

/// A heap after a freeze: a frozen part (a list of vectors, strings,
/// attributes, a call, a large vector), an ordinary part reachable from
/// the roots, an external pointer to a function of this binary, a vector
/// only one root holds, and a symbol.
fn build(c: &mut Core, salt: &str) -> Roots {
    unsafe {
        let nil = c.nil();
        let mut frozen = Vec::new();
        // strings, symbols, attributes
        let names_sym = c.install(b"names").unwrap();
        let f = c.install(format!("f_{salt}").as_bytes()).unwrap();
        for i in 0..400 {
            let sv = c.alloc_vector(STRSXP, 3).unwrap();
            for k in 0..3 {
                let s = c.mk_char(format!("{salt}-s{i}-{k}").as_bytes(), 0).unwrap();
                sv.set_elt(k, s);
            }
            let rv = c.alloc_vector(REALSXP, 1 + i % 37).unwrap();
            for k in 0..(1 + i % 37) {
                *(rv.std_data() as *mut f64).add(k) = i as f64 * 0.5 + k as f64;
            }
            let attr = c.alloc_node(LISTSXP, sv, nil, names_sym).unwrap();
            rv.set_attrib(attr);
            let args = c.alloc_node(LISTSXP, rv, nil, nil).unwrap();
            let call = c.alloc_node(LANGSXP, f, args, nil).unwrap();
            frozen.push(call);
        }
        let big = c.alloc_vector(INTSXP, 40_000).unwrap();
        for k in 0..40_000 {
            *(big.std_data() as *mut i32).add(k) = (k as i32).wrapping_mul(2_654_435_761u32 as i32);
        }
        frozen.push(big);
        let fv = c.alloc_vector(VECSXP, frozen.len() + 1).unwrap();
        for (k, &x) in frozen.iter().enumerate() {
            fv.set_elt(k, x);
        }
        // the ordinary part
        let ov = c.alloc_vector(VECSXP, 200).unwrap();
        for i in 0..200 {
            let iv = c.alloc_vector(INTSXP, i % 11).unwrap();
            for k in 0..i % 11 {
                *(iv.std_data() as *mut i32).add(k) = (i * 100 + k) as i32;
            }
            let s = c.mk_char(format!("{salt}-o{i}").as_bytes(), 0).unwrap();
            let tail = c.alloc_node(LISTSXP, s, nil, nil).unwrap();
            let l = c.alloc_node(LISTSXP, iv, tail, nil).unwrap();
            ov.set_elt(i, l);
        }
        let e = c.alloc_node(EXTPTRSXP, Sexp::NULL, nil, nil).unwrap();
        e.set_extptr_addr(robigo_image_test_target as *const () as *mut u8);
        let doomed = c.alloc_vector(CPLXSXP, 64).unwrap();
        let sym = c.install(format!("sym_{salt}").as_bytes()).unwrap();
        let mut roots = Roots(vec![fv, ov, e, doomed, sym]);
        // a full collection, then the freeze of the frozen part alone
        c.collect(&mut roots);
        let mut part = Roots(vec![fv]);
        let n = c.freeze(&mut part, |_| false);
        assert!(n > frozen.len(), "froze {n}");
        c.collect(&mut roots);
        // a store into a frozen object: logged by the barrier
        let young = c.mk_char(format!("{salt}-stored").as_bytes(), 0).unwrap();
        fv.store(fv.std_data().cast::<Sexp>().add(frozen.len()), young);
        roots
    }
}

/// The heap a test writes, and whether the environment leaves the freeze
/// on; `None` under the moving collector (`ROBIGO_GC_MOVE`), whose heap is
/// never written (`Refusal::Mover`) and which refuses a load
/// (`Miss::Mover`): a test has nothing to load there.
///
/// Under `ROBIGO_GC_FREEZE=0` the freeze is switched on for this heap (the
/// tests' switch, before any boundary is drawn), so the image is a frozen
/// heap's as a default start's would be. Loading it in that environment is
/// then `Miss::FreezeOff`, which [`load`] checks.
fn writer() -> Option<(Box<Core>, bool)> {
    let mut c = Core::new();
    if c.gc_move() {
        return None;
    }
    let freeze = c.freeze_enabled();
    c.set_freeze_enabled(true);
    Some((c, freeze))
}

/// `image::load` of a test's image; with the freeze off in the environment
/// (`freeze` false), the check that it is `Miss::FreezeOff`, the file
/// removed (the test ends there), and `None`.
fn load(path: &std::path::Path, spec: &Spec, freeze: bool) -> Option<Loaded> {
    // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
    let r = unsafe { image::load(path, spec) };
    if !freeze {
        assert_eq!(r.err(), Some(Miss::FreezeOff), "a frozen heap's image with the freeze off");
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(r.unwrap_or_else(|m| panic!("a load: {m}")))
}

fn digest(c: &Core, roots: &[Sexp]) -> GraphDigest {
    unsafe { graph_digest(c, roots) }
}

fn temp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("robigo-heap-image-{}-{name}.img", std::process::id()))
}

/// Make the range at `base` taken, so that a load must go elsewhere. Never
/// over an existing mapping: Linux's `MAP_FIXED_NOREPLACE`; elsewhere
/// (macOS) the address as a hint, which a free range gets.
fn occupy(base: usize, len: usize) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let fixed = libc::MAP_FIXED_NOREPLACE;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let fixed = 0;
    let p = unsafe {
        libc::mmap(
            base as *mut libc::c_void,
            len,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | fixed,
            -1,
            0,
        )
    };
    assert_eq!(p as usize, base, "the range to occupy is free");
}

/// Collections with churn under gctorture (freed memory poisoned), then a
/// check that the graph is still the written one.
fn churn(l: &mut Loaded, want: GraphDigest) {
    let mut roots = Roots(l.roots.clone());
    l.core.gc_torture(1, 0);
    for round in 0..12 {
        for k in 0..2_000 {
            // garbage, and a short-lived young object held by a root
            let g = l.core.alloc_vector(INTSXP, k % 50).unwrap();
            if k == 0 {
                roots.0.push(g);
            }
        }
        unsafe { l.core.collect(&mut roots) };
        roots.0.truncate(l.roots.len());
        assert_eq!(digest(&l.core, &roots.0), want, "round {round}");
    }
    l.core.gc_torture(0, 0);
}

fn write(c: &mut Core, roots: &mut Roots, base: usize, name: &str) -> std::path::PathBuf {
    let bytes = unsafe { c.write_image(roots, &spec(base)) }.expect("the heap is written");
    let path = temp(name);
    image::publish(&path, &bytes).unwrap();
    path
}

#[test]
fn a_load_at_the_link_address_and_a_relocated_one_are_the_written_graph() {
    let Some((mut c, freeze)) = writer() else { return };
    let mut roots = build(&mut c, "a");
    let want = digest(&c, &roots.0);
    assert!(want.frozen > 400 && want.objects > want.frozen, "{want:?}");

    // at the link address
    let fixed_base = 0x2400_0000_0000;
    let path = write(&mut c, &mut roots, fixed_base, "fixed");
    let Some(mut fixed) = load(&path, &spec(fixed_base), freeze) else { return };
    assert!(fixed.report.fixed, "{:?}", fixed.report);
    assert_eq!(digest(&fixed.core, &fixed.roots), want);

    // elsewhere: the range taken
    let moved_base = 0x2500_0000_0000;
    let path2 = write(&mut c, &mut roots, moved_base, "moved");
    occupy(moved_base, 1 << 30);
    let mut moved = load(&path2, &spec(moved_base), freeze).expect("a relocated load");
    assert!(!moved.report.fixed && moved.report.words_rewritten > 0, "{:?}", moved.report);
    assert_eq!(digest(&moved.core, &moved.roots), want);
    assert_eq!(moved.report.binary_words, 1);

    // the external pointer names this binary's function in both
    for l in [&fixed, &moved] {
        let p = unsafe { l.roots[EXTPTR].car() }.as_ptr();
        assert_eq!(p as usize, robigo_image_test_target as *const () as usize);
    }
    // the symbol is the process's
    assert_eq!(fixed.roots[SYMBOL], roots.0[SYMBOL]);
    assert_eq!(moved.roots[SYMBOL], roots.0[SYMBOL]);

    // both collect, and stay the graph
    churn(&mut fixed, want);
    churn(&mut moved, want);
    for p in [path, path2] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn a_loaded_heap_frees_its_unreachable_ordinary_objects_and_keeps_its_frozen_ones() {
    let Some((mut c, freeze)) = writer() else { return };
    let mut roots = build(&mut c, "b");
    let base = 0x2600_0000_0000;
    let path = write(&mut c, &mut roots, base, "free");
    let Some(mut l) = load(&path, &spec(base), freeze) else { return };
    let cplx = |c: &Core| c.census_by_type()[CPLXSXP as usize];
    assert_eq!(cplx(&l.core), 1, "the doomed vector is in the image");
    let frozen_vec = l.roots[FROZEN_VEC];
    assert!(unsafe { l.core.is_frozen(frozen_vec) });
    // no root holds the doomed vector, nor the ordinary part: both go
    let mut kept = Roots(l.roots.clone());
    kept.0[ORDINARY] = Sexp::NULL;
    kept.0[DOOMED] = Sexp::NULL;
    let want = digest(&l.core, &kept.0);
    l.core.gc_torture(1, 0);
    for _ in 0..4 {
        unsafe { l.core.collect(&mut kept) };
    }
    assert_eq!(cplx(&l.core), 0, "an unreachable ordinary object of the image is freed");
    // the frozen part (and the logged store's string) survive every sweep,
    // read after freed memory was poisoned
    assert_eq!(digest(&l.core, &kept.0), want);
    unsafe {
        let n = frozen_vec.std_len() as usize;
        let stored = *(frozen_vec.std_data() as *const Sexp).add(n - 1);
        assert_eq!(stored.char_bytes(), b"b-stored");
        // a new store into the frozen vector, its value held only by it
        let fresh = l.core.mk_char(b"b-stored-after-load", 0).unwrap();
        frozen_vec.store((frozen_vec.std_data() as *mut Sexp).add(n - 1), fresh);
        for _ in 0..6 {
            for k in 0..3_000 {
                let _ = l.core.alloc_vector(RAWSXP, k % 200).unwrap();
            }
            l.core.collect(&mut kept);
        }
        let stored = *(frozen_vec.std_data() as *const Sexp).add(n - 1);
        assert_eq!(stored.char_bytes(), b"b-stored-after-load", "a barrier-logged store keeps its value alive");
        assert!(l.core.is_frozen(frozen_vec));
    }
    let _ = std::fs::remove_file(path);
}

/// A collection that is due ([`Core::gc_due`]), served at a safepoint as a
/// builtin's return serves it: the heap picks minor or major itself.
fn due_collection(c: &mut Core, roots: &mut Roots) {
    while !c.gc_due() {
        let _ = c.alloc_vector(REALSXP, 500_000).unwrap();
    }
    assert!(unsafe { c.safepoint(Safepoint::Return, roots) }, "the safepoint served the collection");
}

/// What the first collection of a loaded heap is (the ledger's "Generation
/// on load"): the image's ordinary objects load young (unmarked, their
/// barrier not armed), so the first collection, even one a safepoint
/// serves, is a full one. It frees the unreachable ones and leaves the
/// survivors old: barrier armed, and the next collection may be minor,
/// which keeps them, and a young object stored into one, without tracing
/// them.
#[test]
fn a_loaded_heaps_first_collection_is_full_and_leaves_its_ordinary_survivors_old() {
    let Some((mut c, freeze)) = writer() else { return };
    let mut roots = build(&mut c, "g");
    let base = 0x2b00_0000_0000;
    let path = write(&mut c, &mut roots, base, "first");
    let Some(mut l) = load(&path, &spec(base), freeze) else { return };
    let _ = std::fs::remove_file(&path);
    l.core.set_torture(false);
    let ord = l.roots[ORDINARY];
    let cplx = |c: &Core| c.census_by_type()[CPLXSXP as usize];
    unsafe {
        assert!(!l.core.is_frozen(ord) && ord.flags() & flags::IMMORTAL == 0, "an ordinary object");
        assert!(!ord.has_flag(flags::BARRIER), "an ordinary object loads young: its barrier not armed");
    }
    assert_eq!((l.core.stats.major_collections, l.core.stats.minor_collections), (0, 0));
    let mut kept = Roots(std::mem::take(&mut l.roots));
    kept.0[DOOMED] = Sexp::NULL;
    let want = digest(&l.core, &kept.0);

    due_collection(&mut l.core, &mut kept);
    assert_eq!(
        (l.core.stats.major_collections, l.core.stats.minor_collections),
        (1, 0),
        "a loaded heap's first collection is full, though a safepoint served it"
    );
    assert_eq!(cplx(&l.core), 0, "the first collection frees an unreachable ordinary object");
    assert_eq!(digest(&l.core, &kept.0), want);
    unsafe { assert!(ord.has_flag(flags::BARRIER), "a survivor of the first collection is old: barrier armed") };

    // the next due collection is minor (unless the environment makes every
    // collection full: ROBIGO_GC_GEN=0, or ROBIGO_GC_FREEZE_CHECK's checks
    // over a frozen heap)
    let every_full = std::env::var("ROBIGO_GC_GEN").as_deref() == Ok("0")
        || std::env::var("ROBIGO_GC_FREEZE_CHECK").is_ok_and(|v| !v.is_empty() && v != "0");
    if every_full {
        return;
    }
    let young = l.core.alloc_vector(INTSXP, 3).unwrap();
    unsafe {
        std::ptr::copy_nonoverlapping([7, 8, 9].as_ptr(), young.std_data() as *mut i32, 3);
        // an old ordinary object's store: the barrier logs it
        let cell = (ord.std_data() as *const Sexp).read();
        assert!(cell.has_flag(flags::BARRIER), "old: barrier armed");
        cell.set_car(young);
        assert!(!cell.has_flag(flags::BARRIER), "the store into an old object is logged");
    }
    due_collection(&mut l.core, &mut kept);
    assert_eq!(
        (l.core.stats.major_collections, l.core.stats.minor_collections),
        (1, 1),
        "the second collection is minor: the image's survivors are old"
    );
    unsafe {
        let cell = (ord.std_data() as *const Sexp).read();
        assert_eq!(cell.car(), young, "a young object stored into an old one survives the minor collection");
        assert_eq!(std::slice::from_raw_parts(young.std_data() as *const i32, 3), [7, 8, 9]);
    }
}

#[test]
fn a_damaged_or_foreign_image_is_a_miss() {
    let Some((mut c, _)) = writer() else { return };
    let mut roots = build(&mut c, "c");
    let base = 0x2700_0000_0000;
    let path = write(&mut c, &mut roots, base, "miss");
    let bytes = std::fs::read(&path).unwrap();
    let mut other = spec(base);
    other.key[0] ^= 1;
    // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
    assert_eq!(unsafe { image::load(&path, &other) }.err(), Some(Miss::Checksum));
    other = spec(base);
    other.build_id[0] ^= 1;
    // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
    assert_eq!(unsafe { image::load(&path, &other) }.err(), Some(Miss::Build));
    let short = temp("short");
    image::publish(&short, &bytes[..bytes.len() - 4096]).unwrap();
    // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
    assert_eq!(unsafe { image::load(&short, &spec(base)) }.err(), Some(Miss::Truncated));
    // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
    assert!(matches!(unsafe { image::load(&temp("absent"), &spec(base)) }, Err(Miss::Io(_))));
    for p in [path, short] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn the_mover_refuses_a_loaded_heap() {
    let Some((mut c, freeze)) = writer() else { return };
    let mut roots = build(&mut c, "d");
    let base = 0x2800_0000_0000;
    let path = write(&mut c, &mut roots, base, "mover");
    let Some(mut l) = load(&path, &spec(base), freeze) else { return };
    assert!(l.core.from_image());
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { l.core.set_gc_move(true) }));
    assert!(r.is_err(), "the moving collector on a loaded heap");
    let _ = std::fs::remove_file(path);
}

/// In a fresh process (no shared constants, no symbols), a load at the
/// link address takes over the image's process objects with their ids and
/// rewrites no object word.
#[test]
fn a_fresh_process_loads_at_the_link_address_without_relocating() {
    if let Ok(arg) = std::env::var(CHILD) {
        // the child: nothing of robigo-heap has run in this process
        let (path, want) = arg.split_once(';').unwrap();
        let base = 0x2900_0000_0000;
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        let mut l = unsafe { image::load(std::path::Path::new(path), &spec(base)) }.expect("the child's load");
        let r = l.report.clone();
        assert!(r.fixed && r.shared_adopted && r.symbols_existing == 0 && !r.ids_changed, "{r:?}");
        assert_eq!(r.words_rewritten, 0, "{r:?}");
        let d = digest(&l.core, &l.roots);
        assert_eq!(format!("{d:?}"), want);
        // Exercise the in-body tables directly (lookup + post-load mutation).
        unsafe {
            assert_eq!(l.core.install(b"sym_e").unwrap(), l.roots[SYMBOL]);
            assert_eq!(l.core.printname(l.roots[SYMBOL]).char_bytes(), b"sym_e");
            let fresh_sym = l.core.install(b"post_load_fresh_symbol").unwrap();
            assert_eq!(l.core.printname(fresh_sym).char_bytes(), b"post_load_fresh_symbol");
            assert_eq!(l.core.install(b"post_load_fresh_symbol").unwrap(), fresh_sym);
            let existing_str = l.core.mk_char(b"e-s0-0", 0).unwrap();
            assert_eq!(existing_str.char_bytes(), b"e-s0-0");
            let fresh_str = l.core.mk_char(b"post_load_fresh_string", 0).unwrap();
            assert_eq!(l.core.mk_char(b"post_load_fresh_string", 0).unwrap(), fresh_str);
            assert!(l.core.frozen_count() > 400);
        }
        churn(&mut l, d);
        println!("child: {r:?}");
        return;
    }
    let Some((mut c, freeze)) = writer() else { return };
    let mut roots = build(&mut c, "e");
    let base = 0x2900_0000_0000;
    let path = write(&mut c, &mut roots, base, "fresh");
    let want = digest(&c, &roots.0);
    if !freeze {
        // (the child would miss the same way: Miss::FreezeOff)
        assert!(load(&path, &spec(base), freeze).is_none());
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_fresh_process_loads_at_the_link_address_without_relocating",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, format!("{};{want:?}", path.display()))
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("child: "), "the child failed:\n{text}");
}

/// Non-pristine load with overlapping symbol names interned in a reversed,
/// id-colliding order before `image::load`: `core.syms` must map every
/// installed slot to the process's canonical symbol (matching the rebuilt
/// `core.printnames`), `adopt_symbol` must agree on identity, and markers
/// must stay out of `core.syms`.
#[test]
fn a_non_pristine_load_with_reordered_overlapping_symbols_matches_printnames_and_syms() {
    const REORDER_CHILD: &str = "ROBIGO_IMAGE_TEST_REORDER_CHILD";
    let base = 0x2c00_0000_0000;
    if let Ok(arg) = std::env::var(REORDER_CHILD) {
        let (path, want) = arg.split_once(';').unwrap();
        // Pre-populate the process arena with dummy names and the image's
        // overlapping names in reverse order so their ids are both shifted
        // and inverted relative to the image's ids.
        let mut pre = Core::new();
        let _d0 = pre.install(b"reorder_dummy_0").unwrap();
        let _d1 = pre.install(b"reorder_dummy_1").unwrap();
        let pre_z = pre.install(b"reorder_sym_z").unwrap();
        let pre_y = pre.install(b"reorder_sym_y").unwrap();
        let pre_x = pre.install(b"reorder_sym_x").unwrap();
        // SAFETY: image written by parent of this build, unchanged.
        let mut l = unsafe { image::load(std::path::Path::new(path), &spec(base)) }.expect("child load");
        assert!(!l.report.shared_adopted && l.report.symbols_existing >= 3, "{:?}", l.report);
        assert_eq!(format!("{:?}", digest(&l.core, &l.roots)), want);
        unsafe {
            assert_eq!(l.core.install(b"reorder_sym_x").unwrap(), pre_x);
            assert_eq!(l.core.install(b"reorder_sym_y").unwrap(), pre_y);
            assert_eq!(l.core.install(b"reorder_sym_z").unwrap(), pre_z);
            assert_eq!(l.core.printname(pre_x).char_bytes(), b"reorder_sym_x");
            assert_eq!(l.core.printname(pre_y).char_bytes(), b"reorder_sym_y");
            assert_eq!(l.core.printname(pre_z).char_bytes(), b"reorder_sym_z");
            l.core.adopt_symbol(pre_x).unwrap();
            l.core.adopt_symbol(pre_y).unwrap();
            l.core.adopt_symbol(pre_z).unwrap();
            let only_img = l.core.install(b"reorder_only_in_img").unwrap();
            assert_eq!(only_img, l.roots[3]);
            assert_eq!(l.core.printname(only_img).char_bytes(), b"reorder_only_in_img");
            // The marker was never inserted into `core.syms`, and keeps blank printname.
            let marker = l.roots[4];
            assert_eq!(l.core.printname(marker), l.core.blank_string());
            let empty_sym = l.core.install(b"").unwrap();
            assert_ne!(empty_sym, marker);
        }
        println!("reorder-child: {:?}", l.report);
        return;
    }
    let Some((mut c, freeze)) = writer() else { return };
    let sx = c.install(b"reorder_sym_x").unwrap();
    let sy = c.install(b"reorder_sym_y").unwrap();
    let sz = c.install(b"reorder_sym_z").unwrap();
    let only = c.install(b"reorder_only_in_img").unwrap();
    let marker = c.new_marker_symbol().unwrap();
    let mut roots = Roots(vec![sx, sy, sz, only, marker]);
    let want = digest(&c, &roots.0);
    let path = write(&mut c, &mut roots, base, "reorder");
    if !freeze {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_non_pristine_load_with_reordered_overlapping_symbols_matches_printnames_and_syms",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(REORDER_CHILD, format!("{};{want:?}", path.display()))
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("reorder-child: "), "the reorder child failed:\n{text}");
}
