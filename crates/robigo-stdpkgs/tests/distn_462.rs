use robigo_rtcore::{Cx, OwnedIsolate, Ref, Root, Scope, Sexp};
use robigo_stdpkgs::stats::distn::{do_dbeta, do_df, do_dhyper, do_phyper};
use robigo_stdpkgs::stats_part2::exact_tests::d2x2xk;

fn mk_real<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[f64]) -> Root<'s> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(vals)?.finish().into()))).unwrap()
}

fn mk_int<'s>(cx: &mut Cx, s: Scope<'s>, v: i32) -> Root<'s> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))).unwrap()
}

#[allow(unsafe_code)]
fn real_slice(cx: &Cx, v: Sexp) -> Vec<f64> {
    // SAFETY: `v` was returned inside the active `Scope` without a subsequent
    // GC safepoint, so the `Sexp` points to a live `REALSXP` owned by `cx`.
    let r = unsafe { Ref::from_sexp(v, cx) };
    r.as_vector::<f64>().unwrap().dataptr_or_null().unwrap().to_vec()
}

// Issue #1415: stats bindings for df, dbeta, dhyper, phyper, and d2x2xk must
// match GNU R 4.6.2 bit for bit.
#[test]
fn stats_distn_462_bit_parity() {
    let mut iso = OwnedIsolate::new();
    let cx = iso.cx();
    cx.scope(|cx, s| {
        let f0 = mk_int(cx, s, 0);
        let t1 = mk_int(cx, s, 1);

        // df(2, 3, 8)
        let x = mk_real(cx, s, &[2.0]);
        let m = mk_real(cx, s, &[3.0]);
        let n = mk_real(cx, s, &[8.0]);
        let res = do_df(cx, s, x, m, n, f0).unwrap();
        assert_eq!(real_slice(cx, res)[0].to_bits(), 0x3fc2_d89e_cd9d_4a95);

        // dbeta(0.5, 10, 3)
        let x = mk_real(cx, s, &[0.5]);
        let a = mk_real(cx, s, &[10.0]);
        let b = mk_real(cx, s, &[3.0]);
        let res = do_dbeta(cx, s, x, a, b, f0).unwrap();
        assert_eq!(real_slice(cx, res)[0].to_bits(), 0x3fd4_9fff_ffff_fff4);

        // dhyper(1, 10, 8, 5)
        let x = mk_real(cx, s, &[1.0]);
        let r = mk_real(cx, s, &[10.0]);
        let b = mk_real(cx, s, &[8.0]);
        let k = mk_real(cx, s, &[5.0]);
        let res = do_dhyper(cx, s, x, r, b, k, f0).unwrap();
        assert_eq!(real_slice(cx, res)[0].to_bits(), 0x3fb4_ea3f_94ea_3f99);

        // phyper(1, 10, 8, 5, lower.tail = TRUE, log.p = FALSE)
        let res = do_phyper(cx, s, x, r, b, k, t1, f0).unwrap();
        assert_eq!(real_slice(cx, res)[0].to_bits(), 0x3fb6_9696_9696_969b);

        // d2x2xk (single stratum m=10, n=8, t=5): entry 1 matches normalized dhyper(1, 10, 8, 5).
        let k1 = mk_int(cx, s, 1);
        let rn = mk_int(cx, s, 6);
        let res = d2x2xk(cx, s, k1, r, b, k, rn).unwrap();
        let got = real_slice(cx, res);
        let raw: Vec<f64> = (0..=5).map(|j| robigo_numerics::hyper::dhyper(j as f64, 10.0, 8.0, 5.0, false)).collect();
        let sum: f64 = raw.iter().sum();
        assert_eq!(got.len(), 6);
        for (j, (&g, &w)) in got.iter().zip(&raw).enumerate() {
            assert_eq!(g.to_bits(), (w / sum).to_bits(), "d2x2xk[{j}]");
        }
    });
}
