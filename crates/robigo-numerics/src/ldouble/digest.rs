//! The long double digests: every [`LDouble`] operation's results over
//! fixed inputs (a million per operation, random and edge cases from
//! [`super::testgen`]), hashed per block of cases and compared with the
//! digests committed in `digests.txt`, on every platform.
//!
//! The digests of the IEEE operations (`+ - * /`, `sqrt`, `rint`, the
//! conversions both ways, comparisons, the loop kernels) are the x87's
//! results, recorded on x86_64: the FPU's results there are the same on
//! every processor. Every platform checks its own implementation (the x87
//! on x86_64, [`super::soft`] elsewhere) against them, and x86_64 checks
//! `soft` too, so a difference shows on x86_64 before any other machine
//! runs it.
//!
//! The digests of the libm functions GNU R reaches (`expl`, `logl`,
//! `log1pl`, `powl`) are `soft`'s: glibc computes them with the x87's
//! `f2xm1`/`fyl2x`/`fyl2xp1`, whose last bit differs between processors
//! (ldouble.rs's `Tally`), so no x86_64 result is the one truth. These
//! digests hold `soft`'s results the same on every platform; ldouble.rs's
//! `libm_matches_glibc` and `powl_matches_glibc` tie `soft` to glibc.
//!
//! A block that differs is named (operation, block, implementation). Print
//! its cases on two machines and compare them:
//!
//! ```text
//! ROBIGO_LDDIGEST_SHOW=add:3 cargo test -p robigo-numerics ldouble::digest -- --nocapture
//! ```
//!
//! On x86_64 Linux, `ROBIGO_LDDIGEST_WRITE=1` rewrites `digests.txt` (its
//! inputs or operations changed; never to make a failure pass).

use super::testgen::{Rng, edges, gen_f64, gen_ld80, gen_round53, hex};
use super::{LDouble, soft};
use std::fmt::Write as _;

/// Cases per block, blocks per operation.
const BLOCK: u64 = 1 << 16;
const BLOCKS: u64 = 16;
/// The loop kernels' cases are slices (up to 59 elements): fewer per block.
const SLICE_BLOCK: u64 = 1 << 12;

const DIGESTS: &str = include_str!("digests.txt");

/// Where an operation's digest comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// The x87's results (the platform's implementation on x86_64).
    X87,
    /// `soft`'s, on every platform.
    Soft,
}

/// The implementation a check runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    /// [`LDouble`]'s own (the x87 on x86_64, `soft` elsewhere).
    Platform,
    Soft,
}

/// FNV-1a, 64 bits: stable, and every byte of every result counts.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = (self.0 ^ x as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// One case's result, fed to the hash and, in show mode, printed.
struct Out {
    bytes: Vec<u8>,
    text: String,
    show: bool,
}

impl Out {
    fn new(show: bool) -> Self {
        Self { bytes: Vec::new(), text: String::new(), show }
    }
    fn clear(&mut self) {
        self.bytes.clear();
        if self.show {
            self.text.clear();
        }
    }
    fn ld(&mut self, x: &LDouble) {
        // the 10 bytes of the format (the x87 stores no more)
        self.bytes.extend_from_slice(&x.0[..10]);
        if self.show {
            let _ = write!(self.text, " {}", hex(x));
        }
    }
    fn f64(&mut self, x: f64) {
        self.bytes.extend_from_slice(&x.to_bits().to_le_bytes());
        if self.show {
            let _ = write!(self.text, " {:016x}", x.to_bits());
        }
    }
    /// An input: printed, not hashed (the generator makes it again).
    fn arg(&mut self, x: &LDouble) -> LDouble {
        if self.show {
            let _ = write!(self.text, " {}", hex(x));
        }
        *x
    }
    fn arg_f64(&mut self, x: f64) -> f64 {
        if self.show {
            let _ = write!(self.text, " {:016x}", x.to_bits());
        }
        x
    }
    fn arg_i64(&mut self, x: i64) -> i64 {
        if self.show {
            let _ = write!(self.text, " {x}");
        }
        x
    }
    fn arrow(&mut self) {
        if self.show {
            self.text.push_str(" ->");
        }
    }
    fn i32(&mut self, x: i32) {
        self.bytes.extend_from_slice(&x.to_le_bytes());
        if self.show {
            let _ = write!(self.text, " {x}");
        }
    }
}

/// The implementation's operations, as a table of functions.
struct Imp {
    add: fn(&LDouble, &LDouble) -> LDouble,
    sub: fn(&LDouble, &LDouble) -> LDouble,
    mul: fn(&LDouble, &LDouble) -> LDouble,
    div: fn(&LDouble, &LDouble) -> LDouble,
    cmp: fn(&LDouble, &LDouble) -> i32,
    sqrt: fn(&LDouble) -> LDouble,
    rint: fn(&LDouble) -> LDouble,
    from_f64: fn(f64) -> LDouble,
    to_f64: fn(&LDouble) -> f64,
    from_i64: fn(i64) -> LDouble,
    mul_i64_to_f64: fn(i64, i64) -> f64,
    div_i64_to_f64: fn(i64, i64) -> f64,
    sum_from: fn(&LDouble, &[f64]) -> LDouble,
    prod_from: fn(&LDouble, &[f64]) -> LDouble,
    cumsum_from: fn(&LDouble, &[f64], &mut [f64]) -> LDouble,
    cumprod_from: fn(&LDouble, &[f64], &mut [f64]) -> LDouble,
    sum_dev: fn(&LDouble, &[f64]) -> LDouble,
    sum_sq_dev: fn(&LDouble, &[f64]) -> LDouble,
    sum_cross_dev: fn(&LDouble, &[f64], &LDouble, &[f64]) -> LDouble,
    add_each: fn(&mut [LDouble], &[f64]),
    expl: fn(&LDouble) -> LDouble,
    logl: fn(&LDouble) -> LDouble,
    log1pl: fn(&LDouble) -> LDouble,
    powl: fn(&LDouble, &LDouble) -> LDouble,
}

fn imp(which: Which) -> Imp {
    match which {
        Which::Platform => Imp {
            add: |a, b| *a + *b,
            sub: |a, b| *a - *b,
            mul: |a, b| *a * *b,
            div: |a, b| *a / *b,
            cmp: |a, b| a.cmp_code(b),
            sqrt: |a| a.sqrt(),
            rint: |a| a.rint(),
            from_f64: LDouble::from_f64,
            to_f64: |a| a.to_f64(),
            from_i64: LDouble::from_i64,
            mul_i64_to_f64: LDouble::mul_i64_to_f64,
            div_i64_to_f64: LDouble::div_i64_to_f64,
            sum_from: |a, xs| a.sum_from(xs),
            prod_from: |a, xs| a.prod_from(xs),
            cumsum_from: |a, xs, ys| a.cumsum_from(xs, ys),
            cumprod_from: |a, xs, ys| a.cumprod_from(xs, ys),
            sum_dev: |a, xs| a.sum_dev(xs),
            sum_sq_dev: |a, xs| a.sum_sq_dev(xs),
            sum_cross_dev: |a, xs, b, ys| a.sum_cross_dev(xs, *b, ys),
            add_each: LDouble::add_each,
            expl: |a| crate::ldmath::expl(*a),
            logl: |a| crate::ldmath::logl(*a),
            log1pl: |a| crate::ldmath::log1pl(*a),
            powl: |a, b| a.powl(*b),
        },
        Which::Soft => Imp {
            add: soft::add,
            sub: soft::sub,
            mul: soft::mul,
            div: soft::div,
            cmp: soft::cmp,
            sqrt: soft::sqrt,
            rint: soft::rint,
            from_f64: soft::from_f64,
            to_f64: soft::to_f64,
            from_i64: soft::from_i64,
            mul_i64_to_f64: |a, b| soft::to_f64(&soft::mul(&soft::from_i64(a), &soft::from_i64(b))),
            div_i64_to_f64: |a, b| soft::to_f64(&soft::div(&soft::from_i64(a), &soft::from_i64(b))),
            sum_from: soft::sum_from,
            prod_from: soft::prod_from,
            cumsum_from: soft::cumsum_from,
            cumprod_from: soft::cumprod_from,
            sum_dev: soft::sum_dev,
            sum_sq_dev: soft::sum_sq_dev,
            sum_cross_dev: soft::sum_cross_dev,
            add_each: soft::add_each,
            expl: soft::expl,
            logl: soft::logl,
            log1pl: soft::log1pl,
            powl: soft::powl,
        },
    }
}

/// An integer for the integer conversions: small, at the 2^53 and 2^63
/// edges, or any.
fn gen_i64(rng: &mut Rng) -> i64 {
    match rng.below(5) {
        0 => rng.next() as i64,
        1 => (rng.next() % 2001) as i64 - 1000,
        2 => ((1i64 << 53) + (rng.next() % 64) as i64 - 32) * if rng.next() & 1 == 0 { 1 } else { -1 },
        3 => i64::MAX - (rng.next() % 64) as i64,
        _ => i64::MIN + (rng.next() % 64) as i64,
    }
}

/// A slice element for the loop kernels (as ldouble.rs's loop tests draw).
fn gen_elt(rng: &mut Rng) -> f64 {
    match rng.below(7) {
        // R's NA (a signaling NaN), NaN, a signaling NaN, and the infinities:
        // the loops' NaN rules are the memory operand's (`fadd m64`)
        6 => [
            f64::from_bits(0x7ff0_0000_0000_07a2),
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0x7ff0_0000_0000_0001),
            f64::INFINITY,
            f64::NEG_INFINITY,
        ][rng.below(6) as usize],
        0 => f64::from_bits(rng.next()),
        1 => rng.next() as i32 as f64,
        2 => (rng.next() as f64) / 65536.0 - 32768.0,
        3 => f64::from_bits((rng.next() & 0x800f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000),
        4 => f64::from_bits(rng.next() & 0x800f_ffff_ffff_ffff),
        _ => (rng.next() % 200) as f64 - 100.0,
    }
}

/// An argument of the libm functions `soft` supports: no pseudo-NaN or
/// unnormal encodings (no R computation makes one; the x87 refuses them).
fn libm_arg(rng: &mut Rng, imp: &Imp) -> LDouble {
    loop {
        let m = rng.next() | 0x8000_0000_0000_0000;
        let s = ((rng.next() >> 63) as u16) << 15;
        let x = match rng.below(7) {
            0 => gen_ld80(rng),
            1 => (imp.from_f64)(gen_f64(rng)),
            // exponents near 0 and |x| <= 0.3, which R's uses reach
            2 => super::testgen::ld(s | (0x3ff0 + rng.below(32) as u16), m),
            3 => super::testgen::ld(s | (0x3ffb + rng.below(3) as u16), m),
            // expl near over/underflow, logl/log1pl near 1 and -1
            4 => (imp.from_f64)((rng.next() as f64 / u64::MAX as f64 - 0.5) * 23000.0),
            5 => super::testgen::ld(0x3ffe + rng.below(2) as u16, m),
            _ => super::testgen::ld(0xbffe, m),
        };
        if !matches!(soft::class(&x).0, soft::Class::PseudoNan | soft::Class::Unnormal) {
            return x;
        }
    }
}

/// The operations: name, digest source, cases per block, and one case.
type Case = fn(&mut Rng, &Imp, &mut Out);

const OPS: &[(&str, Source, u64, Case)] = &[
    ("from_f64", Source::X87, BLOCK, |r, m, o| {
        let x = o.arg_f64(gen_f64(r));
        o.arrow();
        o.ld(&(m.from_f64)(x))
    }),
    ("to_f64", Source::X87, BLOCK, |r, m, o| {
        let a = if r.next() & 1 == 0 { gen_ld80(r) } else { gen_round53(r) };
        o.arg(&a);
        o.arrow();
        o.f64((m.to_f64)(&a))
    }),
    ("from_i64", Source::X87, BLOCK, |r, m, o| {
        let x = o.arg_i64(gen_i64(r));
        o.arrow();
        o.ld(&(m.from_i64)(x))
    }),
    ("mul_i64_to_f64", Source::X87, BLOCK, |r, m, o| {
        let (a, b) = (o.arg_i64(gen_i64(r)), o.arg_i64(gen_i64(r)));
        o.arrow();
        o.f64((m.mul_i64_to_f64)(a, b))
    }),
    ("div_i64_to_f64", Source::X87, BLOCK, |r, m, o| {
        let (a, b) = (o.arg_i64(gen_i64(r)), o.arg_i64(gen_i64(r)));
        o.arrow();
        o.f64((m.div_i64_to_f64)(a, b))
    }),
    ("add", Source::X87, BLOCK, |r, m, o| binary(r, o, m.add)),
    ("sub", Source::X87, BLOCK, |r, m, o| binary(r, o, m.sub)),
    ("mul", Source::X87, BLOCK, |r, m, o| binary(r, o, m.mul)),
    ("div", Source::X87, BLOCK, |r, m, o| binary(r, o, m.div)),
    ("cmp", Source::X87, BLOCK, |r, m, o| {
        let (a, b) = (o.arg(&gen_ld80(r)), o.arg(&gen_ld80(r)));
        o.arrow();
        o.i32((m.cmp)(&a, &b))
    }),
    ("sqrt", Source::X87, BLOCK, |r, m, o| unary(r, o, m.sqrt)),
    ("rint", Source::X87, BLOCK, |r, m, o| unary(r, o, m.rint)),
    // R's double arithmetic through long double (summary.c's rsum, the
    // nmath LDOUBLE temporaries): two doubles, an operation, rounded back
    // (double rounding at bit 64, then at bit 53)
    ("f64_ops_round_trip", Source::X87, BLOCK, |r, m, o| {
        let (a, b) = ((m.from_f64)(o.arg_f64(gen_f64(r))), (m.from_f64)(o.arg_f64(gen_f64(r))));
        o.arrow();
        o.f64((m.to_f64)(&(m.add)(&a, &b)));
        o.f64((m.to_f64)(&(m.mul)(&a, &b)));
        o.f64((m.to_f64)(&(m.div)(&a, &b)));
        o.f64((m.to_f64)(&(m.sqrt)(&a)));
    }),
    // the operations over the edge values: each case one pair, as the
    // generator's (fully random) draws seldom meet them
    ("edge_pairs", Source::X87, BLOCK, |r, m, o| {
        let e = edges_cached();
        let (a, b) = (&e[r.below(e.len() as u64) as usize], &e[r.below(e.len() as u64) as usize]);
        let (a, b) = (&o.arg(a), &o.arg(b));
        o.arrow();
        o.ld(&(m.add)(a, b));
        o.ld(&(m.sub)(a, b));
        o.ld(&(m.mul)(a, b));
        o.ld(&(m.div)(a, b));
        o.i32((m.cmp)(a, b));
        o.ld(&(m.sqrt)(a));
        o.ld(&(m.rint)(a));
        o.f64((m.to_f64)(a));
    }),
    ("loops", Source::X87, SLICE_BLOCK, |r, m, o| {
        let len = r.below(60) as usize;
        let xs: Vec<f64> = (0..len).map(|_| gen_elt(r)).collect();
        let ys: Vec<f64> = (0..len).map(|_| gen_elt(r)).collect();
        let init = match r.below(4) {
            0 => LDouble::ZERO,
            1 => (m.from_f64)(0.25),
            2 => (m.from_f64)(-1e300),
            _ => (m.from_i64)(7),
        };
        let mean = (m.div)(&(m.from_f64)(gen_elt(r)), &(m.from_f64)(3.0));
        o.ld(&(m.sum_from)(&init, &xs));
        o.ld(&(m.prod_from)(&init, &xs));
        o.ld(&(m.sum_dev)(&mean, &xs));
        o.ld(&(m.sum_sq_dev)(&mean, &xs));
        o.ld(&(m.sum_cross_dev)(&mean, &xs, &init, &ys));
        let mut out = vec![0.0; len];
        o.ld(&(m.cumsum_from)(&init, &xs, &mut out));
        out.iter().for_each(|&y| o.f64(y));
        o.ld(&(m.cumprod_from)(&init, &xs, &mut out));
        out.iter().for_each(|&y| o.f64(y));
        let mut acc: Vec<LDouble> = ys.iter().map(|&y| (m.from_f64)(y)).collect();
        (m.add_each)(&mut acc, &xs);
        acc.iter().for_each(|a| o.ld(a));
    }),
    ("expl", Source::Soft, BLOCK, |r, m, o| libm(r, m, o, m.expl)),
    ("logl", Source::Soft, BLOCK, |r, m, o| libm(r, m, o, m.logl)),
    ("log1pl", Source::Soft, BLOCK, |r, m, o| libm(r, m, o, m.log1pl)),
    ("powl", Source::Soft, BLOCK, |r, m, o| {
        // format.c's powl(10, kp) and pairs from every class
        let (x, y) = match r.below(4) {
            0 => ((m.from_f64)(10.0), (m.from_i64)((r.next() % 701) as i64 - 350)),
            1 => (libm_arg(r, m), (m.from_i64)((r.next() % 15) as i64 - 7)),
            2 => (libm_arg(r, m), (m.from_f64)(gen_f64(r))),
            _ => (libm_arg(r, m), libm_arg(r, m)),
        };
        let (x, y) = (o.arg(&x), o.arg(&y));
        o.arrow();
        o.ld(&(m.powl)(&x, &y))
    }),
];

fn unary(r: &mut Rng, o: &mut Out, f: fn(&LDouble) -> LDouble) {
    let a = o.arg(&gen_ld80(r));
    o.arrow();
    o.ld(&f(&a))
}

fn binary(r: &mut Rng, o: &mut Out, f: fn(&LDouble, &LDouble) -> LDouble) {
    let (a, b) = (o.arg(&gen_ld80(r)), o.arg(&gen_ld80(r)));
    o.arrow();
    o.ld(&f(&a, &b))
}

fn libm(r: &mut Rng, m: &Imp, o: &mut Out, f: fn(&LDouble) -> LDouble) {
    let a = o.arg(&libm_arg(r, m));
    o.arrow();
    o.ld(&f(&a))
}

fn edges_cached() -> &'static [LDouble] {
    static E: std::sync::OnceLock<Vec<LDouble>> = std::sync::OnceLock::new();
    E.get_or_init(edges)
}

/// The seed of an operation's block: a block regenerates on its own.
fn seed(op: &str, block: u64) -> u64 {
    let mut h = Fnv::new();
    h.bytes(op.as_bytes());
    h.0 ^ block.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// The hash of one block of an operation under an implementation; with
/// `show`, every case printed: its inputs, `->`, its results.
fn block_hash(op: usize, block: u64, which: Which, show: bool) -> u64 {
    let (name, _, cases, case) = OPS[op];
    let m = imp(which);
    let mut rng = Rng::new(seed(name, block));
    let mut h = Fnv::new();
    let mut o = Out::new(show);
    for i in 0..cases {
        o.clear();
        case(&mut rng, &m, &mut o);
        h.bytes(&o.bytes);
        if show {
            println!("{name}:{block} #{i}{}", o.text);
        }
    }
    h.0
}

/// `digests.txt`'s lines: `op source block hash`.
fn committed() -> std::collections::HashMap<(String, u64), (String, u64)> {
    DIGESTS
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert_eq!(f.len(), 4, "digests.txt: malformed line {l:?}");
            ((f[0].to_string(), f[2].parse().unwrap()), (f[1].to_string(), u64::from_str_radix(f[3], 16).unwrap()))
        })
        .collect()
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::X87 => "x87",
        Source::Soft => "soft",
    }
}

/// The implementations checked against an operation's digest here.
fn checked(source: Source) -> Vec<Which> {
    match (source, cfg!(all(target_arch = "x86_64", not(feature = "soft-ldouble"), not(miri)))) {
        (Source::X87, true) => vec![Which::Platform, Which::Soft],
        // elsewhere — and on x86_64 with `soft-ldouble` or under Miri — Platform is soft
        (Source::X87, false) => vec![Which::Platform],
        (Source::Soft, _) => vec![Which::Soft],
    }
}

#[test]
fn every_operation_matches_its_digest() {
    if let Ok(spec) = std::env::var("ROBIGO_LDDIGEST_SHOW") {
        let (op, block) = spec.split_once(':').expect("ROBIGO_LDDIGEST_SHOW=op:block");
        let i = OPS.iter().position(|o| o.0 == op).unwrap_or_else(|| panic!("no operation {op}"));
        let which = match OPS[i].1 {
            Source::Soft => Which::Soft,
            Source::X87 => Which::Platform,
        };
        block_hash(i, block.parse().expect("a block number"), which, true);
        return;
    }
    if std::env::var_os("ROBIGO_LDDIGEST_WRITE").is_some() {
        write_digests();
        return;
    }
    let want = committed();
    let mut fails = Vec::new();
    let mut n = 0;
    for (i, &(name, source, _, _)) in OPS.iter().enumerate() {
        for block in 0..BLOCKS {
            let Some((src, hash)) = want.get(&(name.to_string(), block)) else {
                fails.push(format!("{name}:{block}: no digest (ROBIGO_LDDIGEST_WRITE=1 on x86_64 Linux)"));
                continue;
            };
            assert_eq!(src, source_name(source), "{name}: digests.txt's source");
            for which in checked(source) {
                n += 1;
                let got = block_hash(i, block, which, false);
                if got != *hash {
                    fails.push(format!(
                        "{name}:{block} ({which:?}): {got:016x}, the digest ({src}) {hash:016x} \
                         (ROBIGO_LDDIGEST_SHOW={name}:{block} prints its cases)"
                    ));
                }
            }
        }
    }
    assert_eq!(
        want.len() as u64,
        OPS.len() as u64 * BLOCKS,
        "digests.txt has lines for operations that no longer exist"
    );
    assert!(fails.is_empty(), "{} of {n} blocks differ from their digest:\n{}", fails.len(), fails.join("\n"));
}

/// Rewrite digests.txt from this machine (x86_64 Linux: the x87's results
/// for the IEEE operations, soft's for the libm functions).
fn write_digests() {
    if !cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "gnu",
        not(feature = "soft-ldouble"),
        not(miri)
    )) {
        panic!("the digests are the x87's: write them on x86_64 Linux, without --features soft-ldouble or Miri");
    }
    let mut out = String::from(
        "# robigo-numerics' long double digests (src/ldouble/digest.rs): one line per\n\
         # block of cases, `operation source block fnv1a64`; written by\n\
         # ROBIGO_LDDIGEST_WRITE=1 cargo test -p robigo-numerics ldouble::digest on x86_64 Linux.\n",
    );
    for (i, &(name, source, _, _)) in OPS.iter().enumerate() {
        let which = match source {
            Source::X87 => Which::Platform,
            Source::Soft => Which::Soft,
        };
        for block in 0..BLOCKS {
            let _ = writeln!(out, "{name} {} {block} {:016x}", source_name(source), block_hash(i, block, which, false));
        }
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ldouble/digests.txt");
    std::fs::write(path, out).unwrap();
    eprintln!("wrote {path}");
}
