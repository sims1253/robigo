//! The C library's `long double` math functions that nmath uses on
//! `LDOUBLE` values (`expl`, `logl`, `log1pl`), with GNU R's semantics:
//! glibc's implementations, the ones the oracle's GNU R links against.
//!
//! On x86_64 glibc the values go to and from the C library in the x87
//! format, so the results are bit-identical to GNU R's. Elsewhere (no
//! x87, or another C library whose results differ in the last bits) they
//! come from the software port of glibc's code in `ldouble::soft`.

use crate::ldouble::LDouble;

#[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu", not(feature = "soft-ldouble"), not(miri)))]
mod imp {
    use super::LDouble;
    use std::arch::asm;

    unsafe extern "C" {
        #[link_name = "expl"]
        fn c_expl();
        #[link_name = "logl"]
        fn c_logl();
        #[link_name = "log1pl"]
        fn c_log1pl();
    }

    macro_rules! unary {
        ($name:ident, $c:ident) => {
            /// SysV: a `long double` argument is passed in memory (16 bytes),
            /// the result returned in st(0). The output pointer is in a
            /// callee-saved register so that it survives the call.
            pub fn $name(x: &LDouble) -> LDouble {
                let mut out = std::mem::MaybeUninit::<[u8; 10]>::uninit();
                let xp = x.0.as_ptr();
                let op = out.as_mut_ptr().cast::<u8>();
                // SAFETY: the C function of type `long double (long double)`,
                // called with the stack aligned for it (no `nostack`), its
                // argument in place and its result popped into all 10 bytes of `out`.
                unsafe {
                    asm!(
                        "sub rsp, 32",
                        "fld tbyte ptr [{x}]",
                        "fstp tbyte ptr [rsp]",
                        "call {f}",
                        "add rsp, 32",
                        "fstp tbyte ptr [r12]",
                        x = in(reg) xp,
                        in("r12") op,
                        f = sym $c,
                        clobber_abi("C"),
                    );
                    LDouble(out.assume_init())
                }
            }
        };
    }

    unary!(expl, c_expl);
    unary!(logl, c_logl);
    unary!(log1pl, c_log1pl);
}

#[cfg(any(not(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu")), feature = "soft-ldouble", miri))]
mod imp {
    pub use crate::ldouble::soft::{expl, log1pl, logl};
}

/// Compare two long doubles: -1, 0, 1, or 2 for unordered.
#[inline]
pub fn cmp(a: &LDouble, b: &LDouble) -> i32 {
    a.cmp_code(b)
}

/// `expl(x)`.
#[inline]
pub fn expl(x: LDouble) -> LDouble {
    imp::expl(&x)
}

/// `logl(x)`.
#[inline]
pub fn logl(x: LDouble) -> LDouble {
    imp::logl(&x)
}

/// `log1pl(x)`.
#[inline]
pub fn log1pl(x: LDouble) -> LDouble {
    imp::log1pl(&x)
}

/// `powl(10.0, (long double) kp)` as format.c's scientific() calls it for
/// every kp beyond its exact table (|kp| > 27), the same on every target.
///
/// glibc's x87 `powl` runs `f2xm1` and `fyl2x`, whose last bit depends on
/// the processor (ldouble/soft/microcode.rs), so GNU R's own 10^kp, and with
/// it the digits it prints for some numbers past 1e27 or below 1e-27, differ
/// between x86_64 machines. robigo takes them from a table instead: glibc's
/// algorithm on correctly rounded microcode (the soft port's `powl`), which
/// is what x86_64's live `powl` gives for every kp in the table on the
/// processors checked, except the [`POW10L_CPU_DEPENDENT`] one. The table
/// holds every kp a double's printing reaches ([`POW10L_MIN`] to
/// [`POW10L_MAX`]); another falls back to `powl`.
pub fn pow10l(kp: i32) -> LDouble {
    use crate::ldouble::pow10l_table::POW10L;
    if !(POW10L_MIN..=POW10L_MAX).contains(&kp) {
        // Use the deterministic soft port (correctly rounded) rather than
        // live x87 `powl`, whose last bits depend on CPU microcode.
        return crate::ldouble::soft::powl(&LDouble::from_f64(10.0), &LDouble::from_i64(kp as i64));
    }
    let (m, e) = POW10L[(kp - POW10L_MIN) as usize];
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&m.to_le_bytes());
    b[8..10].copy_from_slice(&e.to_le_bytes());
    LDouble::from_bytes(b)
}

/// The kp [`pow10l`]'s table holds: format.c's kp is
/// floor(log10(|x|)) - digits + 1 for 1 <= digits <= 15 (more digits go
/// through sprintf), so a double's printing reaches -338 (digits 15, the
/// smallest subnormal, 4.9e-324) to 308 (digits 1, DBL_MAX, 1.8e308).
pub const POW10L_MIN: i32 = -338;
/// See [`POW10L_MIN`].
pub const POW10L_MAX: i32 = 308;

/// The kp in [`POW10L_MIN`]..=[`POW10L_MAX`] whose x87 `powl(10, kp)`
/// differs between processors, with the value [`pow10l`]'s table takes:
/// (kp, significand, biased exponent). At kp 200 the soft port (correctly
/// rounded `f2xm1`/`fyl2x`) and an AMD Zen 3 (Ryzen 9 5900X) are one ulp
/// apart (the Zen 3's is one ulp below); the table takes the Zen 3's, which
/// is what the GNU R 4.6.2 oracle gives on the machine its recordings are
/// made on. (They part at kp 331 too, which printing never reaches.) robigo
/// prints the same on every machine; GNU R prints
/// `print(0x1.268f0899ad33bp703, digits = 12)` as 4.84193413869e+211
/// instead of 4.8419341387e+211 on a processor whose microcode rounds
/// 10^200 like the soft port (tests/rt/print/pow10l-digits.R;
/// docs/ledger/g5/, A2).
#[doc(hidden)]
pub const POW10L_CPU_DEPENDENT: [(i32, u64, u16); 1] = [(200, 0xa738c6bebb12d16c, 0x4297)];

/// `fmax2` on long doubles.
#[inline]
pub fn fmax2l(x: LDouble, y: LDouble) -> LDouble {
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if cmp(&x, &y) < 0 { y } else { x }
}

/// `fmin2` on long doubles.
#[inline]
pub fn fmin2l(x: LDouble, y: LDouble) -> LDouble {
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if cmp(&x, &y) < 0 { x } else { y }
}

/// `(x > y)` for long doubles (false when either is NaN).
#[inline]
pub fn gt(x: LDouble, y: LDouble) -> bool {
    cmp(&x, &y) == 1
}

/// `(x >= y)` for long doubles.
#[inline]
pub fn ge(x: LDouble, y: LDouble) -> bool {
    matches!(cmp(&x, &y), 0 | 1)
}

/// `(x < y)` for long doubles.
#[inline]
pub fn lt(x: LDouble, y: LDouble) -> bool {
    cmp(&x, &y) == -1
}

/// `(x <= y)` for long doubles.
#[inline]
pub fn le(x: LDouble, y: LDouble) -> bool {
    matches!(cmp(&x, &y), 0 | -1)
}

/// `(x == y)` for long doubles.
#[inline]
pub fn eq(x: LDouble, y: LDouble) -> bool {
    cmp(&x, &y) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ld(x: f64) -> LDouble {
        LDouble::from_f64(x)
    }

    /// 10^kp by the soft port's `powl` (glibc's algorithm, correctly rounded
    /// microcode), as (significand, biased exponent).
    fn soft_pow10l(kp: i32) -> (u64, u16) {
        let b = crate::ldouble::soft::powl(&LDouble::from_f64(10.0), &LDouble::from_i64(kp as i64)).to_bytes();
        (u64::from_le_bytes(b[..8].try_into().unwrap()), u16::from_le_bytes([b[8], b[9]]))
    }

    /// The table [`pow10l`] reads: the soft port's value, but the
    /// [`POW10L_CPU_DEPENDENT`] ones.
    fn pow10l_table() -> Vec<(i32, u64, u16)> {
        (POW10L_MIN..=POW10L_MAX)
            .map(|kp| match POW10L_CPU_DEPENDENT.iter().find(|c| c.0 == kp) {
                Some(&c) => c,
                None => {
                    let (m, e) = soft_pow10l(kp);
                    (kp, m, e)
                }
            })
            .collect()
    }

    /// The generator of ldouble/pow10l_table.rs:
    /// `cargo test -p robigo-numerics --lib regenerate_pow10l_table -- --ignored`
    #[test]
    #[ignore]
    fn regenerate_pow10l_table() {
        use std::fmt::Write;
        let rows = pow10l_table();
        let mut out = String::new();
        out.push_str("// @generated by ldmath.rs's regenerate_pow10l_table test: do not edit by hand.\n");
        out.push_str("//! 10^kp for kp in ldmath's POW10L_MIN..=POW10L_MAX as x87 80-bit long doubles,\n");
        out.push_str("//! (significand, biased exponent): glibc's x87 `powl(10, kp)`, computed by\n");
        out.push_str("//! the soft port, but the processor-dependent kp (`ldmath::pow10l`).\n\n");
        out.push_str("#[rustfmt::skip]\n");
        out.push_str("pub(crate) static POW10L: [(u64, u16); (crate::ldmath::POW10L_MAX - crate::ldmath::POW10L_MIN + 1) as usize] = [\n");
        for (kp, m, e) in rows {
            writeln!(out, "    ({m:#018x}, {e:#06x}), // 1e{kp}").unwrap();
        }
        out.push_str("];\n");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ldouble/pow10l_table.rs");
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn the_pow10l_table_is_the_soft_powl_but_the_cpu_dependent_kp() {
        use crate::ldouble::pow10l_table::POW10L;
        for (kp, m, e) in pow10l_table() {
            assert_eq!(POW10L[(kp - POW10L_MIN) as usize], (m, e), "1e{kp}: rerun regenerate_pow10l_table");
        }
        // the override is where the soft port and the Zen 3 part, by one ulp
        for &(kp, m, e) in &POW10L_CPU_DEPENDENT {
            let (sm, se) = soft_pow10l(kp);
            assert_eq!(se, e, "1e{kp}");
            assert_eq!(sm.abs_diff(m), 1, "1e{kp}");
        }
    }

    /// On x86_64, `pow10l(kp)` agrees with live glibc x87 `powl(10, kp)` on
    /// almost every exponent and stays within one ulp on the handful of
    /// exponents whose x87 `f2xm1`/`fyl2x` microcode differs across CPUs (e.g.
    /// kp = 200 on AMD Zen 3; kp = -79, -48, 176 on Intel Xeon 6975P-C). A
    /// wrongly-generated correctly-rounded table differs at 57 exponents.
    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "gnu",
        not(feature = "soft-ldouble"),
        not(miri)
    ))]
    #[test]
    fn the_pow10l_table_matches_live_x87_powl_within_microcode_ulp() {
        assert_eq!(POW10L_CPU_DEPENDENT.map(|c| c.0), [200]);
        let mut one_ulp = vec![];
        let mut big = vec![];
        for kp in POW10L_MIN..=POW10L_MAX {
            let tab = pow10l(kp).to_bytes();
            let live = LDouble::from_f64(10.0).powl(LDouble::from_i64(kp as i64)).to_bytes();
            if tab[..10] != live[..10] {
                let mt = u64::from_le_bytes(tab[0..8].try_into().unwrap());
                let et = u16::from_le_bytes(tab[8..10].try_into().unwrap());
                let ml = u64::from_le_bytes(live[0..8].try_into().unwrap());
                let el = u16::from_le_bytes(live[8..10].try_into().unwrap());
                if et == el && mt.abs_diff(ml) == 1 {
                    one_ulp.push(kp);
                } else {
                    big.push((kp, (mt, et), (ml, el)));
                }
            }
        }
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|c| c.lines().find(|l| l.starts_with("model name")).map(str::to_owned))
            .unwrap_or_default();
        assert!(big.is_empty(), "x87 powl(10, kp) differs from the table by >1 ulp at {big:?} on {cpu}");
        assert!(
            one_ulp.len() <= 10,
            "x87 powl(10, kp) differs from the table at {} exponents ({one_ulp:?}) on {cpu}",
            one_ulp.len()
        );
    }

    #[test]
    fn logl_expl() {
        assert_eq!(logl(ld(2.0)).to_f64(), 2.0f64.ln());
        assert_eq!(expl(ld(1.0)).to_f64(), std::f64::consts::E);
        assert_eq!(expl(logl(ld(10.0))).to_f64(), 10.0);
        assert_eq!(log1pl(ld(1e-30)).to_f64(), 1e-30f64.ln_1p());
        assert_eq!(log1pl(ld(-0.5)).to_f64(), 0.5f64.ln());
        assert_eq!(expl(ld(0.0)).to_f64(), 1.0);
        assert_eq!(logl(ld(1.0)).to_f64(), 0.0);
    }

    #[test]
    fn comparisons() {
        assert!(gt(ld(2.0), ld(1.0)));
        assert!(!gt(ld(1.0), ld(1.0)));
        assert!(ge(ld(1.0), ld(1.0)));
        assert!(lt(ld(1.0), ld(2.0)));
        assert!(le(ld(1.0), ld(1.0)));
        assert!(eq(ld(1.0), ld(1.0)));
        assert!(!gt(ld(f64::NAN), ld(1.0)));
        assert!(!lt(ld(f64::NAN), ld(1.0)));
        assert_eq!(fmax2l(ld(1.0), ld(2.0)).to_f64(), 2.0);
        assert_eq!(fmin2l(ld(1.0), ld(2.0)).to_f64(), 1.0);
    }

    #[test]
    fn exact_glibc_bits() {
        // The 80-bit results glibc gives for these inputs (printed by C as
        // the raw significand/exponent words).
        fn bits(x: LDouble) -> [u16; 5] {
            std::array::from_fn(|k| u16::from_le_bytes([x.0[2 * k], x.0[2 * k + 1]]))
        }
        // expl(1.0L) = 2.71828182845904523536028747135266249776L
        assert_eq!(bits(expl(ld(1.0))), [0x4a9b, 0xa2bb, 0x5458, 0xadf8, 0x4000]);
        // logl(2.0L) = 0.693147180559945309417232121458176568076L
        assert_eq!(bits(logl(ld(2.0))), [0x79ac, 0xd1cf, 0x17f7, 0xb172, 0x3ffe]);
    }
}
