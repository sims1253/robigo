//! Inputs for the long double tests: a seeded generator and the 80-bit
//! and binary64 patterns they draw from (every class, weighted to the edges
//! and the rounding boundaries). Shared by the x87-against-soft property
//! tests (x86_64) and the digests every platform checks ([`super::digest`]).

use super::LDouble;

pub(crate) struct Rng(u64);
impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    pub(crate) fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub(crate) fn ld(se: u16, m: u64) -> LDouble {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&m.to_le_bytes());
    b[8..10].copy_from_slice(&se.to_le_bytes());
    LDouble(b)
}

pub(crate) fn hex(x: &LDouble) -> String {
    let (se, m) = (u16::from_le_bytes([x.0[8], x.0[9]]), u64::from_le_bytes(x.0[..8].try_into().unwrap()));
    format!("{se:04x}:{m:016x}")
}

/// Random 80-bit patterns from every class, weighted to the edges.
pub(crate) fn gen_ld80(rng: &mut Rng) -> LDouble {
    let m = rng.next();
    let se = match rng.below(12) {
        0 => rng.next() as u16, // fully random
        1 => 0x0000,            // denormal / zero
        2 => 0x0001,
        3 => 0x7ffe,                       // max exponent
        4 => 0x7fff,                       // inf / nan
        5 => 0x03ff + rng.below(8) as u16, // near 1
        6 => 0x3ffe + rng.below(4) as u16,
        7 => 0x43ff + rng.below(8) as u16,  // near 2^64
        8 => 0x403e + rng.below(4) as u16,  // near 2^63
        9 => (rng.next() % 0x7fff) as u16,  // random exponent
        10 => 0xc000 + rng.below(2) as u16, // tiny denormal exponents unused; near-zero normals
        _ => 0x0000,
    };
    let mant = match rng.below(4) {
        0 => m,
        1 => m | 0x8000_0000_0000_0000,                           // integer bit set
        2 => 0x8000_0000_0000_0000 | (m & 0xffff_ffff_ffff_f000), // trailing zeros (ties)
        _ => 0x8000_0000_0000_0000 | (m & 1) | (m & 0xff00_0000_0000_0000),
    };
    ld(se | ((m >> 63) as u16) << 15, mant)
}

/// Interesting 80-bit values: class edges, rounding boundaries.
pub(crate) fn edges() -> Vec<LDouble> {
    let mut v = vec![
        ld(0x0000, 0),
        ld(0x8000, 0),
        ld(0x7fff, 0x8000_0000_0000_0000),
        ld(0xffff, 0x8000_0000_0000_0000),
        ld(0x7fff, 0xc000_0000_0000_0000), // indefinite
        ld(0x7fff, 0x8000_0000_0000_0001),
        ld(0x7fff, 0x8000_0000_0000_07a2), // NA_real_-like payload
        ld(0x7fff, 0xa000_0000_0000_07a2),
        ld(0x3fff, 0x8000_0000_0000_0000), // 1
        ld(0xbfff, 0x8000_0000_0000_0000), // -1
        ld(0x0000, 1),                     // min denormal
        ld(0x8000, 1),
        ld(0x0000, 0xffff_ffff_ffff_ffff), // max denormal
        ld(0x0000, 0x8000_0000_0000_0000), // pseudo-denormal = 2^-16382
        ld(0x0001, 0x8000_0000_0000_0000), // min normal
        ld(0x7ffe, 0xffff_ffff_ffff_ffff), // max finite
        ld(0x7ffe, 0x8000_0000_0000_0000), // 2^16383
        ld(0x43ff, 0x8000_0000_0000_0000), // 2^64
        ld(0x43fe, 0xffff_ffff_ffff_ffff), // 2^64 - 1
        ld(0x403e, 0x8000_0000_0000_0000), // 2^63
        ld(0x3ffe, 0x8000_0000_0000_0000), // 0.5
        ld(0x0002, 0x8000_0000_0000_0000), // 2^-16381
        ld(0x0001, 0x8000_0000_0000_0001),
        ld(0x0001, 0xc000_0000_0000_0000),
        ld(0x0001, 0xffff_ffff_ffff_ffff),
    ];
    // every exponent with round-to-even-stressing mantissas
    for e in [0u16, 1, 2, 3, 0x3fbf, 0x3fc0, 0x43fe, 0x43ff, 0x4400, 0x7ffd, 0x7ffe] {
        for m in [
            0x8000_0000_0000_0000u64,
            0x8000_0000_0000_0001,
            0xffff_ffff_ffff_ffff,
            0x8000_0000_0000_0002,
            0x8000_7fff_ffff_ffff,
            0x8000_0000_0000_0000 | 1,
        ] {
            v.push(ld(e, m));
            v.push(ld(e | 0x8000, m));
        }
    }
    v
}

/// Random f64s from every class.
pub(crate) fn gen_f64(rng: &mut Rng) -> f64 {
    let b = match rng.below(8) {
        0 => rng.next(),
        1 => (rng.next() & 0x800f_ffff_ffff_ffff) | 0x0010_0000_0000_0000, // tiny exponent
        2 => rng.next() & 0x800f_ffff_ffff_ffff,                           // denormals
        3 => (rng.next() & 0x800f_ffff_ffff_ffff) | 0x7fe0_0000_0000_0000, // huge
        4 => (rng.next() & 0x8010_ffff_ffff_ffff) | 0x7ff0_0000_0000_0000, // NaN
        5 => rng.next() & 0x7fff_ffff_ffff_ffff,                           // [0, 2)
        6 => (rng.next() & 0x8007_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000, // near 1
        _ => (rng.next() & 0x800f_ffff_ffff_ffff) | 0x43e0_0000_0000_0000, // near 2^63
    };
    f64::from_bits(b)
}

/// 80-bit values at binary64's rounding boundaries: the 11 bits below a
/// double's last place at, just below and just above the tie (double
/// rounding), in the normal and subnormal double ranges and at overflow.
pub(crate) fn gen_round53(rng: &mut Rng) -> LDouble {
    let low = [0x3ffu64, 0x400, 0x401, 0x000, 0x001, 0x7ff, 0x200, 0x600][rng.below(8) as usize];
    let m = 0x8000_0000_0000_0000 | (rng.next() & 0x7fff_ffff_ffff_f800) | low;
    let e = match rng.below(5) {
        0 => 0x3c01 + rng.below(0x800) as u16,  // normal doubles
        1 => 0x3bcd + rng.below(0x34) as u16,   // subnormal doubles (2^-1074 .. 2^-1022)
        2 => 0x3bc8 + rng.below(8) as u16,      // under the smallest subnormal
        3 => 0x43fc + rng.below(4) as u16,      // the largest doubles and overflow
        _ => 0x3fff - 8 + rng.below(16) as u16, // near 1
    };
    ld(e | ((rng.next() >> 63) as u16) << 15, m)
}
