//! A heap image driver (`robigo_heap::image`) for the checks that need a
//! process of their own: `scripts/heap-image-mutate.py` (damaged images
//! must be misses) and the loader's measurement under callgrind
//! (docs/ledger/g6/2026-12-09-heap-image.md).
//!
//! ```text
//! heap_image write OUT [--objects N] [--ordinary M] [--base HEX]
//!     a synthetic heap after the freeze (about N frozen objects, R's
//!     boot-heap mix: nodes, strings, small vectors, and M ordinary ones,
//!     64 by default), written to OUT; prints its digest
//! heap_image load IMG [--base HEX] [--occupy] [--expect DIGEST] [--collect]
//!     load it (with --occupy, its range taken first, so the load
//!     relocates); exit 0 with the report and digest on a hit, 3 with
//!     "miss: <reason>" on a miss, 4 with "digest mismatch" when --expect
//!     names another digest. With --collect, then two collections
//!     that allocation makes due, served at a safepoint (`first_collection`
//!     and `second_collection`, for callgrind's --toggle-collect), and the
//!     kind of each
//! heap_image check IMG [--base HEX]
//!     the header's and tables' checks only (exit 0 or 3, as load)

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
//! heap_image reseal IMG
//!     recompute the checksum in place (the forging mode's step)
//! heap_image ranges IMG
//!     the header's and the tables' byte ranges, as `image::checked_ranges`
//!     reads them from the header: "HEADER_LEN TABLES_OFF TABLES_LEN" (the
//!     mutation script checks its own reading against this)
//! ```
//!
//! A bad invocation (an unknown command, a flag without its value, a value
//! that does not parse) exits 2 with the usage. The key and build id are
//! fixed test values. Native 64-bit targets only
//! (its ranges are above 32 bits): on WebAssembly, which maps no image
//! file, and on a 32-bit target it says so and exits 2.

#![allow(clippy::undocumented_unsafe_blocks)]

#[cfg(target_family = "wasm")]
fn main() {
    eprintln!("heap_image: {}", robigo_heap::image::Miss::NoMappedImages);
    std::process::exit(2);
}

#[cfg(all(not(target_family = "wasm"), not(target_pointer_width = "64")))]
fn main() {
    eprintln!("heap_image: its image ranges need a 64-bit address space");
    std::process::exit(2);
}

#[cfg(all(not(target_family = "wasm"), target_pointer_width = "64"))]
fn main() {
    native::main()
}

#[cfg(all(not(target_family = "wasm"), target_pointer_width = "64"))]
mod native {

    use robigo_heap::image::{self, Spec};
    use robigo_heap::types::*;
    use robigo_heap::{Core, Safepoint, Sexp, Trace, Visitor};

    const KEY: [u8; 16] = *b"heap-image-tool!";
    const BUILD: [u8; 32] = [0x17; 32];
    const DEFAULT_BASE: usize = 0x2a00_0000_0000;

    struct Roots(Vec<Sexp>);

    impl Trace for Roots {
        fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
            for r in &mut self.0 {
                v.edge(r);
            }
        }
    }

    fn spec(base: usize) -> Spec {
        Spec { base, span: 1 << 32, build_id: BUILD, key: KEY, numeric: image::NumericPolicy::Exact }
    }

    /// A deterministic generator (xorshift).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// About `n` objects in R's boot-heap mix (the default start's freeze:
    /// mostly pairlist and call nodes, then strings and short vectors; 57
    /// bytes an object on average), frozen, plus a few ordinary ones.
    fn synthetic(c: &mut Core, n: usize, n_ordinary: usize) -> Roots {
        unsafe {
            let nil = c.nil();
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
            let mut pool: Vec<Sexp> = Vec::with_capacity(n);
            let syms: Vec<Sexp> = (0..n / 40).map(|i| c.install(format!("sym{i}").as_bytes()).unwrap()).collect();
            let pick = |rng: &mut Rng, pool: &[Sexp]| if pool.is_empty() { nil } else { pool[rng.below(pool.len())] };
            while pool.len() < n {
                let k = rng.below(100);
                let x = if k < 62 {
                    // a node: a call or pairlist cell over earlier objects
                    let t = if k < 30 { LANGSXP } else { LISTSXP };
                    let car = if k.is_multiple_of(3) { pick(&mut rng, &syms) } else { pick(&mut rng, &pool) };
                    let tag = if k.is_multiple_of(5) { pick(&mut rng, &syms) } else { nil };
                    let cdr = pick(&mut rng, &pool);
                    c.alloc_node(t, car, cdr, tag).unwrap()
                } else if k < 80 {
                    // (distinct: the cache would fold equal strings)
                    let len = rng.below(32);
                    let s: String = format!("s{}", pool.len())
                        + &(0..len).map(|i| (b'a' + ((i * 7 + pool.len()) % 26) as u8) as char).collect::<String>();
                    c.mk_char(s.as_bytes(), 0).unwrap()
                } else if k < 92 {
                    let t = if k.is_multiple_of(2) { INTSXP } else { REALSXP };
                    let v = c.alloc_vector(t, 1 + rng.below(8)).unwrap();
                    for b in 0..v.std_len() as usize * robigo_heap::elt_size(t) {
                        *v.std_data().add(b) = rng.next() as u8;
                    }
                    v
                } else {
                    let t = if k.is_multiple_of(2) { STRSXP } else { VECSXP };
                    let len = 1 + rng.below(6);
                    let v = c.alloc_vector(t, len).unwrap();
                    for e in 0..len {
                        let x = pick(&mut rng, &pool);
                        let x = if t == STRSXP && x.typ() != CHARSXP { c.blank_string() } else { x };
                        v.set_elt(e, x);
                    }
                    v
                };
                pool.push(x);
            }
            // one vector reaches them all (the "namespace"), frozen
            let all = c.alloc_vector(VECSXP, pool.len()).unwrap();
            for (i, &x) in pool.iter().enumerate() {
                all.set_elt(i, x);
            }
            let ordinary = c.alloc_vector(VECSXP, n_ordinary).unwrap();
            for i in 0..n_ordinary {
                // (half short vectors, half pairlist cells over them)
                let v = c.alloc_vector(INTSXP, i % 64).unwrap();
                let v = if i % 2 == 1 { c.alloc_node(LISTSXP, v, nil, nil).unwrap() } else { v };
                ordinary.set_elt(i, v);
            }
            let mut roots = Roots(vec![all, ordinary]);
            c.collect(&mut roots);
            c.freeze(&mut Roots(vec![all]), |_| false);
            c.collect(&mut roots);
            roots
        }
    }

    fn usage() -> ! {
        eprintln!("usage: heap_image write|load|check|reseal IMG [options] (the module's doc has them)");
        std::process::exit(2)
    }

    /// The value after flag `name`; a flag without one is a usage error.
    fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
        let i = args.iter().position(|a| a == name)?;
        Some(args.get(i + 1).map(String::as_str).unwrap_or_else(|| usage()))
    }

    fn number(args: &[String], name: &str, default: usize) -> usize {
        arg(args, name).map_or(default, |s| s.parse().unwrap_or_else(|_| usage()))
    }

    fn base_of(args: &[String]) -> usize {
        arg(args, "--base")
            .map_or(DEFAULT_BASE, |h| usize::from_str_radix(h.trim_start_matches("0x"), 16).unwrap_or_else(|_| usage()))
    }

    fn miss(m: image::Miss) -> ! {
        println!("miss: {m}");
        std::process::exit(3)
    }

    /// A loaded heap's first collection (callgrind's `--toggle-collect`).
    #[inline(never)]
    fn first_collection(c: &mut Core, roots: &mut Roots) {
        assert!(unsafe { c.safepoint(Safepoint::Return, roots) }, "no collection was served");
    }

    /// Its second (callgrind's `--toggle-collect`).
    #[inline(never)]
    fn second_collection(c: &mut Core, roots: &mut Roots) {
        assert!(unsafe { c.safepoint(Safepoint::Return, roots) }, "no collection was served");
    }

    /// The load the measurement counts (callgrind's `--toggle-collect`).
    #[inline(never)]
    fn timed_load(path: &std::path::Path, s: &Spec) -> Result<image::Loaded, image::Miss> {
        // SAFETY: the image is `write_image`'s of this build, unchanged (or it fails the keyed checksum, a miss).
        unsafe { image::load(path, s) }
    }

    pub(crate) fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let cmd = args.first().map(String::as_str).unwrap_or("");
        let path = std::path::PathBuf::from(args.get(1).unwrap_or_else(|| usage()));
        let base = base_of(&args);
        match cmd {
            "write" => {
                // (the default: the default start's boot heap's 276,320 objects, less
                // the two vectors the roots hold)
                let n = number(&args, "--objects", 276_318);
                let m = number(&args, "--ordinary", 64);
                let mut c = Core::new();
                if c.gc_move() {
                    eprintln!("heap_image: {}", image::Refusal::Mover);
                    std::process::exit(2);
                }
                // (as the tests' writer(): a frozen heap's image whatever
                // ROBIGO_GC_FREEZE says, so the bytes and digest do not
                // depend on the environment; before any allocation)
                c.set_freeze_enabled(true);
                let mut roots = synthetic(&mut c, n, m);
                let d = unsafe { image::graph_digest(&c, &roots.0) };
                let bytes =
                    unsafe { c.write_image(&mut roots, &spec(base)) }.unwrap_or_else(|r| panic!("refused: {r}"));
                image::publish(&path, &bytes).unwrap();
                println!("wrote {} bytes; digest {d:?}", bytes.len());
            }
            "load" => {
                if args.iter().any(|a| a == "--occupy") {
                    // (never over a mapping: Linux's NOREPLACE, else the
                    // address as a hint, which a free range gets)
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    let fixed = libc::MAP_FIXED_NOREPLACE;
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    let fixed = 0;
                    let p = unsafe {
                        libc::mmap(
                            base as *mut libc::c_void,
                            1 << 30,
                            libc::PROT_NONE,
                            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | fixed,
                            -1,
                            0,
                        )
                    };
                    assert_eq!(p as usize, base, "the range to occupy is free");
                }
                let mut l = timed_load(&path, &spec(base)).unwrap_or_else(|m| miss(m));
                let d = unsafe { image::graph_digest(&l.core, &l.roots) };
                println!("hit: {:?}", l.report);
                println!("digest {d:?}");
                if args.iter().any(|a| a == "--collect") {
                    let mut roots = Roots(std::mem::take(&mut l.roots));
                    l.core.set_torture(false);
                    let kind = |c: &Core| (c.stats.major_collections, c.stats.minor_collections);
                    // (the same garbage before each: the difference is the
                    // image's ordinary objects, traced or not)
                    while !l.core.gc_due() {
                        let _ = l.core.alloc_vector(REALSXP, 4096).unwrap();
                    }
                    first_collection(&mut l.core, &mut roots);
                    println!("first collection: (major, minor) = {:?}", kind(&l.core));
                    while !l.core.gc_due() {
                        let _ = l.core.alloc_vector(REALSXP, 4096).unwrap();
                    }
                    second_collection(&mut l.core, &mut roots);
                    println!("second collection: (major, minor) = {:?}", kind(&l.core));
                }
                if let Some(want) = arg(&args, "--expect")
                    && format!("{d:?}") != want
                {
                    println!("digest mismatch");
                    std::process::exit(4);
                }
            }
            "check" => {
                let bytes = std::fs::read(&path).unwrap();
                image::check_bytes(&bytes, &spec(base)).unwrap_or_else(|m| miss(m));
                println!("ok");
            }
            "reseal" => {
                let mut bytes = std::fs::read(&path).unwrap();
                assert!(image::reseal(&mut bytes, &KEY), "too short to reseal");
                std::fs::write(&path, &bytes).unwrap();
            }
            "ranges" => {
                let bytes = std::fs::read(&path).unwrap();
                let Some((h, off, len)) = image::checked_ranges(&bytes) else { miss(image::Miss::Truncated) };
                println!("{h} {off} {len}");
            }
            _ => usage(),
        }
    }
}
