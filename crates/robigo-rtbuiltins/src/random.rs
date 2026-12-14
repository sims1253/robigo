//! random.c's `.Internal` random variate generators (`do_random1`,
//! `do_random2`, `do_random3`), `do_sample`, and unique.c's `do_sample2`.
//! Backed by `robigo_numerics::rand` and `crate::rng` (`GetRNGstate` /
//! `PutRNGstate`).

use std::collections::HashSet;

use crate::attrib::is_vector;
use crate::builtin::as_vec_size_signed;
use crate::coerce::vector::{as_integer_warn, as_logical, as_real_warn, coerce_vector};
use crate::dist::{clear_nmath, read_reals};
use crate::rng::{get_rng_state, put_rng_state, with_rng};
use crate::util::{is_numeric, not_yet};
use robigo_numerics::hyper::rhyper;
use robigo_numerics::rand as nr;
use robigo_numerics::rng::{Rng, SampleKind};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Cx, Out, RResult, Root};

/// `R_XLEN_T_MAX` (2^52) in GNU R 4.6.2 (`Rinternals.h`).
const R_XLEN_T_MAX: f64 = 4_503_599_627_370_496.0;

/// Parse `CAR(args)` as the sample count `n` in `do_random1/2/3`.
// R: random.c:do_random1/2/3
fn random_count(cx: &mut Cx, sn: Root<'_>) -> RResult<usize> {
    let v = sn.bind(cx);
    if v.needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a random generator with a package ALTREP count"));
    }
    let len = v.len().unwrap_or(0);
    if len == 1 {
        let dn = as_real_warn(cx, sn)?;
        if dn.is_nan() || dn < 0.0 || dn > R_XLEN_T_MAX {
            return Err(cx.error("invalid arguments"));
        }
        Ok(dn as usize)
    } else {
        Ok(len)
    }
}

/// R 4.6.2: nmath/rhyper.c:rhyper large-population branch (`N > INT_MAX || k >= INT_MAX`).
fn rhyper_462(rng: &mut Rng, nn1in: f64, nn2in: f64, kkin: f64) -> f64 {
    if !nn1in.is_finite() || !nn2in.is_finite() || !kkin.is_finite() {
        return f64::NAN;
    }
    let nn1 = robigo_numerics::r_forceint(nn1in);
    let nn2 = robigo_numerics::r_forceint(nn2in);
    let kk = robigo_numerics::r_forceint(kkin);
    let n = nn1 + nn2;
    if nn1 < 0.0 || nn2 < 0.0 || kk < 0.0 || kk > n {
        return f64::NAN;
    }
    if n > i32::MAX as f64 || kk >= i32::MAX as f64 {
        if kk == 1.0 {
            return nr::rbinom(rng, kk, nn1 / n);
        }
        return robigo_numerics::hyper::qhyper(rng.unif_rand(), nn1, nn2, kk, false, false);
    }
    if nn1 == 0.0 || kk == 0.0 {
        return 0.0;
    }
    if nn2 == 0.0 {
        return kk;
    }
    if kk == n {
        return nn1;
    }
    rhyper(rng, nn1in, nn2in, kkin)
}

/// Drain nmath warnings/alloc errors after a random generator loop, and emit
/// `"NAs produced"` if `naflag` is set (matching `random.c`).
fn flush_random(cx: &mut Cx, naflag: bool) -> RResult<()> {
    let alloc_err = robigo_numerics::take_alloc_error();
    let warnings = robigo_numerics::take_warnings();
    for w in warnings {
        cx.warning(w.strip_suffix('\n').unwrap_or(&w))?;
    }
    if let Some(err) = alloc_err {
        return Err(cx.error(&err));
    }
    if naflag {
        cx.warning("NAs produced")?;
    }
    Ok(())
}

/// `do_random1`: 1-parameter random variate generators (`rchisq`, `rexp`,
/// `rgeom`, `rpois`, `rt`, `rsignrank`).
// R: random.c:do_random1
pub fn do_random1<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let (row, f): (&crate::registry::Builtin, fn(&mut Rng, f64) -> f64) = match CODE {
        0 => (crate::row!("rchisq", true), nr::rchisq),
        1 => (crate::row!("rexp", true), nr::rexp),
        2 => (crate::row!("rgeom", true), nr::rgeom),
        3 => (crate::row!("rpois", true), nr::rpois),
        4 => (crate::row!("rt", true), nr::rt),
        5 => (crate::row!("rsignrank", true), nr::rsignrank),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    let (sn, sa) = (args.root(0), args.root(1));
    if !is_vector(sn.bind(cx)) || !is_numeric(sa.bind(cx)) {
        return Err(cx.error("invalid arguments"));
    }
    let n = random_count(cx, sn)?;
    let ans = out.root();
    {
        let r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        out.set(c, r.finish());
    }
    if n == 0 {
        return Ok(());
    }
    if sa.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a random generator with a package ALTREP parameter"));
    }
    let na = sa.bind(cx).len().unwrap_or(0);
    if na < 1 {
        {
            let mut u = cx.owned_mut::<f64>(ans)?;
            u.as_mut_slice().fill(robigo_text::NA_REAL);
        }
        cx.warning("NAs produced")?;
        return Ok(());
    }
    let a = read_reals(cx, sa)?;
    get_rng_state(cx)?;
    clear_nmath();
    let mut vals = Vec::new();
    if vals.try_reserve_exact(n).is_err() {
        return Err(cx.error("cannot allocate memory for random variates"));
    }
    let mut naflag = false;
    with_rng(cx, |rng| {
        let mut ia = 0;
        for _ in 0..n {
            let v = f(rng, a[ia]);
            if v.is_nan() {
                naflag = true;
            }
            vals.push(v);
            ia += 1;
            if ia == na {
                ia = 0;
            }
        }
    });
    {
        let mut u = cx.owned_mut::<f64>(ans)?;
        u.as_mut_slice().copy_from_slice(&vals);
    }
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

/// R 4.6.2: nmath/wilcox.c:rwilcox with `m + n > INT_MAX` check.
fn rwilcox_462(rng: &mut Rng, m: f64, n: f64) -> Result<f64, String> {
    if m.is_nan() || n.is_nan() {
        return Ok(m + n);
    }
    let mf = robigo_numerics::r_forceint(m);
    let nf = robigo_numerics::r_forceint(n);
    if mf < 0.0 || nf < 0.0 {
        return Ok(f64::NAN);
    }
    if mf == 0.0 || nf == 0.0 {
        return Ok(0.0);
    }
    if mf + nf > i32::MAX as f64 {
        return Err(format!("m+n({}) > INT_MAX", robigo_numerics::fmt_g(mf + nf)));
    }
    Ok(nr::rwilcox(rng, m, n))
}

/// `do_random2`: 2-parameter random variate generators.
// R: random.c:do_random2
pub fn do_random2<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let (row, f): (&crate::registry::Builtin, fn(&mut Rng, f64, f64) -> f64) = match CODE {
        0 => (crate::row!("rbeta", true), nr::rbeta),
        1 => (crate::row!("rbinom", true), nr::rbinom),
        2 => (crate::row!("rcauchy", true), nr::rcauchy),
        3 => (crate::row!("rf", true), nr::rf),
        4 => (crate::row!("rgamma", true), nr::rgamma),
        5 => (crate::row!("rlnorm", true), nr::rlnorm),
        6 => (crate::row!("rlogis", true), nr::rlogis),
        7 => (crate::row!("rnbinom", true), nr::rnbinom),
        8 => (crate::row!("rnorm", true), nr::rnorm),
        9 => (crate::row!("runif", true), nr::runif),
        10 => (crate::row!("rweibull", true), nr::rweibull),
        11 => (crate::row!("rwilcox", true), nr::rwilcox),
        12 => (crate::row!("rnchisq", true), nr::rnchisq),
        13 => (crate::row!("rnbinom_mu", true), nr::rnbinom_mu),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    let (sn, sa, sb) = (args.root(0), args.root(1), args.root(2));
    if !is_vector(sn.bind(cx)) || !is_numeric(sa.bind(cx)) || !is_numeric(sb.bind(cx)) {
        return Err(cx.error("invalid arguments"));
    }
    let n = random_count(cx, sn)?;
    let ans = out.root();
    {
        let r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        out.set(c, r.finish());
    }
    if n == 0 {
        return Ok(());
    }
    if sa.bind(cx).needs_rooted_altrep() || sb.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a random generator with a package ALTREP parameter"));
    }
    let na = sa.bind(cx).len().unwrap_or(0);
    let nb = sb.bind(cx).len().unwrap_or(0);
    if na < 1 || nb < 1 {
        {
            let mut u = cx.owned_mut::<f64>(ans)?;
            u.as_mut_slice().fill(robigo_text::NA_REAL);
        }
        cx.warning("NAs produced")?;
        return Ok(());
    }
    let a = read_reals(cx, sa)?;
    let b = read_reals(cx, sb)?;
    get_rng_state(cx)?;
    clear_nmath();
    let mut vals = Vec::new();
    if vals.try_reserve_exact(n).is_err() {
        return Err(cx.error("cannot allocate memory for random variates"));
    }
    let mut naflag = false;
    let mut err: Option<String> = None;
    with_rng(cx, |rng| {
        let (mut ia, mut ib) = (0, 0);
        for _ in 0..n {
            let v = if CODE == 11 {
                match rwilcox_462(rng, a[ia], b[ib]) {
                    Ok(v) => v,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            } else {
                f(rng, a[ia], b[ib])
            };
            if v.is_nan() {
                naflag = true;
            }
            vals.push(v);
            ia += 1;
            if ia == na {
                ia = 0;
            }
            ib += 1;
            if ib == nb {
                ib = 0;
            }
        }
    });
    if let Some(e) = err {
        return Err(cx.error(&e));
    }
    {
        let mut u = cx.owned_mut::<f64>(ans)?;
        u.as_mut_slice().copy_from_slice(&vals);
    }
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

/// `do_random3`: 3-parameter random variate generator (`rhyper`).
// R: random.c:do_random3
pub fn do_random3(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("rhyper", true).check_arity(cx, call, args)?;
    let (sn, sa, sb, sc) = (args.root(0), args.root(1), args.root(2), args.root(3));
    if !is_vector(sn.bind(cx)) {
        return Err(cx.error("invalid arguments"));
    }
    let n = random_count(cx, sn)?;
    let ans = out.root();
    {
        let r = cx.alloc_rooted::<f64>(n)?;
        let c = r.cx();
        out.set(c, r.finish());
    }
    if n == 0 {
        return Ok(());
    }
    if !is_numeric(sa.bind(cx)) || !is_numeric(sb.bind(cx)) || !is_numeric(sc.bind(cx)) {
        return Err(cx.error("invalid arguments"));
    }
    if sa.bind(cx).needs_rooted_altrep() || sb.bind(cx).needs_rooted_altrep() || sc.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a random generator with a package ALTREP parameter"));
    }
    let na = sa.bind(cx).len().unwrap_or(0);
    let nb = sb.bind(cx).len().unwrap_or(0);
    let nc = sc.bind(cx).len().unwrap_or(0);
    if na < 1 || nb < 1 || nc < 1 {
        {
            let mut u = cx.owned_mut::<f64>(ans)?;
            u.as_mut_slice().fill(robigo_text::NA_REAL);
        }
        cx.warning("NAs produced")?;
        return Ok(());
    }
    let a = read_reals(cx, sa)?;
    let b = read_reals(cx, sb)?;
    let c = read_reals(cx, sc)?;
    get_rng_state(cx)?;
    clear_nmath();
    let mut vals = Vec::new();
    if vals.try_reserve_exact(n).is_err() {
        return Err(cx.error("cannot allocate memory for random variates"));
    }
    let mut naflag = false;
    with_rng(cx, |rng| {
        let (mut ia, mut ib, mut ic) = (0, 0, 0);
        for _ in 0..n {
            let v = rhyper_462(rng, a[ia], b[ib], c[ic]);
            if v.is_nan() {
                naflag = true;
            }
            vals.push(v);
            ia += 1;
            if ia == na {
                ia = 0;
            }
            ib += 1;
            if ib == nb {
                ib = 0;
            }
            ic += 1;
            if ic == nc {
                ic = 0;
            }
        }
    });
    {
        let mut u = cx.owned_mut::<f64>(ans)?;
        u.as_mut_slice().copy_from_slice(&vals);
    }
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

// ----------------------------------------------------------------------
// sample (random.c) and sample2 (unique.c)

/// `revsort(a, ib, n)`: sort `a` decreasingly, permuting `ib` alongside.
// R: sort.c:revsort
fn revsort(a: &mut [f64], ib: &mut [i32]) {
    let n = a.len();
    if n <= 1 {
        return;
    }
    let mut l = (n >> 1) + 1;
    let mut ir = n;
    loop {
        let (ra, ii);
        if l > 1 {
            l -= 1;
            ra = a[l - 1];
            ii = ib[l - 1];
        } else {
            ra = a[ir - 1];
            ii = ib[ir - 1];
            a[ir - 1] = a[0];
            ib[ir - 1] = ib[0];
            ir -= 1;
            if ir == 1 {
                a[0] = ra;
                ib[0] = ii;
                return;
            }
        }
        let mut i = l;
        let mut j = l << 1;
        while j <= ir {
            if j < ir && a[j - 1] > a[j] {
                j += 1;
            }
            if ra > a[j - 1] {
                a[i - 1] = a[j - 1];
                ib[i - 1] = ib[j - 1];
                i = j;
                j += j;
            } else {
                j = ir + 1;
            }
        }
        a[i - 1] = ra;
        ib[i - 1] = ii;
    }
}

/// Unequal probability sampling with replacement.
// R: random.c:ProbSampleReplace
fn prob_sample_replace(rng: &mut Rng, p: &mut [f64], nans: usize) -> Vec<i32> {
    let n = p.len();
    let mut perm: Vec<i32> = (1..=n as i32).collect();
    revsort(p, &mut perm);
    for i in 1..n {
        p[i] += p[i - 1];
    }
    let nm1 = n - 1;
    let mut ans = Vec::with_capacity(nans);
    for _ in 0..nans {
        let ru = rng.unif_rand();
        let mut j = 0;
        while j < nm1 {
            if ru <= p[j] {
                break;
            }
            j += 1;
        }
        ans.push(perm[j]);
    }
    ans
}

/// Unequal probability sampling with replacement (Walker's alias method).
// R: random.c:walker_ProbSampleReplace
fn walker_prob_sample_replace(rng: &mut Rng, p: &[f64], nans: usize) -> Vec<i32> {
    let n = p.len();
    let mut a = vec![0i32; n];
    let mut hl = vec![0usize; n];
    let mut q = vec![0.0f64; n];
    let mut h = 0usize; // HL[0..h) : q < 1
    let mut l = n; // HL[l..n) : q >= 1
    for i in 0..n {
        q[i] = p[i] * n as f64;
        if q[i] < 1.0 {
            hl[h] = i;
            h += 1;
        } else {
            l -= 1;
            hl[l] = i;
        }
    }
    if h > 0 && l < n {
        for &i in &hl[..n - 1] {
            let j = hl[l];
            a[i] = j as i32;
            q[j] += q[i] - 1.0;
            if q[j] < 1.0 {
                l += 1;
            }
            if l >= n {
                break;
            }
        }
    }
    for (i, qi) in q.iter_mut().enumerate() {
        *qi += i as f64;
    }
    let mut ans = Vec::with_capacity(nans);
    for _ in 0..nans {
        let (k, ru);
        if rng.sample_kind == SampleKind::Rounding {
            let r = rng.unif_rand() * n as f64;
            k = r as i32 as usize;
            ru = r;
        } else {
            k = rng.unif_index(n as f64) as i32 as usize;
            ru = k as f64 + rng.unif_rand();
        }
        ans.push(if ru < q[k] { k as i32 + 1 } else { a[k] + 1 });
    }
    ans
}

/// Unequal probability sampling without replacement.
// R: random.c:ProbSampleNoReplace
fn prob_sample_no_replace(rng: &mut Rng, p: &mut [f64], nans: usize) -> Vec<i32> {
    let n = p.len();
    let mut perm: Vec<i32> = (1..=n as i32).collect();
    revsort(p, &mut perm);
    let mut totalmass = 1.0;
    let mut ans = Vec::with_capacity(nans);
    let mut n1 = n as i64 - 1;
    for _ in 0..nans {
        let rt = totalmass * rng.unif_rand();
        let mut mass = 0.0;
        let mut j = 0usize;
        while (j as i64) < n1 {
            mass += p[j];
            if rt <= mass {
                break;
            }
            j += 1;
        }
        ans.push(perm[j]);
        totalmass -= p[j];
        let mut k = j;
        while (k as i64) < n1 {
            p[k] = p[k + 1];
            perm[k] = perm[k + 1];
            k += 1;
        }
        n1 -= 1;
    }
    ans
}

/// Validate and normalize probability weights.
// R: random.c:FixupProb
fn fixup_prob(cx: &mut Cx, p: &mut [f64], require_k: i32, replace: bool) -> RResult<()> {
    let mut sum = 0.0;
    let mut npos = 0;
    for &v in p.iter() {
        if !v.is_finite() {
            return Err(cx.error("NA in probability vector"));
        }
        if v < 0.0 {
            return Err(cx.error("negative probability"));
        }
        if v > 0.0 {
            npos += 1;
            sum += v;
        }
    }
    if npos == 0 || (!replace && require_k > npos) {
        return Err(cx.error("too few positive probabilities"));
    }
    for v in p.iter_mut() {
        *v /= sum;
    }
    Ok(())
}

/// `.Internal(sample(n, size, replace, prob))`
// R: random.c:do_sample
pub fn do_sample(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("sample", true).check_arity(cx, call, args)?;
    let (sn, sk, sreplace, prob) = (args.root(0), args.root(1), args.root(2), args.root(3));
    if crate::builtin::length_mut(cx, sk)? != Some(1) {
        return Err(cx.error("invalid 'size' argument"));
    }
    if crate::builtin::length_mut(cx, sreplace)? != Some(1) {
        return Err(cx.error("invalid 'replace' argument"));
    }
    let replace = as_logical(cx, sreplace.bind(cx));
    if replace == i32::MIN {
        return Err(cx.error("invalid 'replace' argument"));
    }
    let replace = replace != 0;
    get_rng_state(cx)?;

    if prob.bind(cx).sexptype() != NILSXP {
        let n = as_integer_warn(cx, sn)?;
        let k = as_integer_warn(cx, sk)?;
        if n == i32::MIN || n < 0 || (k > 0 && n == 0) {
            return Err(cx.error("invalid first argument"));
        }
        if k == i32::MIN || k < 0 {
            return Err(cx.error("invalid 'size' argument"));
        }
        if !replace && k > n {
            return Err(cx.error("cannot take a sample larger than the population when 'replace = FALSE'"));
        }
        let ans = out.root();
        {
            let r = cx.alloc_rooted::<i32>(k as usize)?;
            let c = r.cx();
            out.set(c, r.finish());
        }
        let mut p = cx.scope(|cx, s| {
            let co = s.capture(cx, |cx, o| coerce_vector(cx, prob, REALSXP, o))?;
            read_reals(cx, co)
        })?;
        if p.len() != n as usize {
            return Err(cx.error("incorrect number of probabilities"));
        }
        fixup_prob(cx, &mut p, k, replace)?;
        let k_usize = k as usize;
        let sampled = with_rng(cx, |rng| {
            if replace {
                let nc = p.iter().filter(|&&v| n as f64 * v > 0.1).count();
                if nc > 200 {
                    walker_prob_sample_replace(rng, &p, k_usize)
                } else {
                    prob_sample_replace(rng, &mut p, k_usize)
                }
            } else {
                prob_sample_no_replace(rng, &mut p, k_usize)
            }
        });
        {
            let mut u = cx.owned_mut::<i32>(ans)?;
            u.as_mut_slice().copy_from_slice(&sampled);
        }
    } else {
        // uniform sampling
        let dn = as_real_warn(cx, sn)?;
        let k = match as_vec_size_signed(cx, args, 1)? {
            Ok(v) => v,
            Err(msg) => return Err(cx.error(msg)),
        };
        if !dn.is_finite() || dn < 0.0 || dn > 4.5e15 || (k > 0 && dn == 0.0) {
            return Err(cx.error("invalid first argument"));
        }
        if k < 0 {
            return Err(cx.error("invalid 'size' argument"));
        }
        if !replace && (k as f64) > dn {
            return Err(cx.error("cannot take a sample larger than the population when 'replace = FALSE'"));
        }
        if dn > i32::MAX as f64 || k > i32::MAX as i64 {
            let k_usize = k as usize;
            let ans = out.root();
            {
                let r = cx.alloc_rooted::<f64>(k_usize)?;
                let c = r.cx();
                out.set(c, r.finish());
            }
            let mut vals = Vec::new();
            if vals.try_reserve_exact(k_usize).is_err() {
                return Err(cx.error("cannot allocate memory for sample"));
            }
            if replace {
                with_rng(cx, |rng| {
                    for _ in 0..k_usize {
                        vals.push(rng.unif_index(dn) + 1.0);
                    }
                });
            } else {
                let mut n = dn as usize;
                let mut x = Vec::new();
                if x.try_reserve_exact(n).is_err() {
                    return Err(cx.error("cannot allocate memory for sample"));
                }
                for i in 0..n {
                    x.push(i as f64);
                }
                with_rng(cx, |rng| {
                    for _ in 0..k_usize {
                        let j = rng.unif_index(n as f64) as usize;
                        vals.push(x[j] + 1.0);
                        n -= 1;
                        x[j] = x[n];
                    }
                });
            }
            {
                let mut u = cx.owned_mut::<f64>(ans)?;
                u.as_mut_slice().copy_from_slice(&vals);
            }
        } else {
            let mut n = dn as usize;
            let k_usize = k as usize;
            let ans = out.root();
            {
                let r = cx.alloc_rooted::<i32>(k_usize)?;
                let c = r.cx();
                out.set(c, r.finish());
            }
            let mut vals = Vec::new();
            if vals.try_reserve_exact(k_usize).is_err() {
                return Err(cx.error("cannot allocate memory for sample"));
            }
            if replace || k_usize < 2 {
                with_rng(cx, |rng| {
                    for _ in 0..k_usize {
                        vals.push((rng.unif_index(n as f64) + 1.0) as i32);
                    }
                });
            } else {
                let mut x = Vec::new();
                if x.try_reserve_exact(n).is_err() {
                    return Err(cx.error("cannot allocate memory for sample"));
                }
                for i in 0..n {
                    x.push(i as i32);
                }
                with_rng(cx, |rng| {
                    for _ in 0..k_usize {
                        let j = rng.unif_index(n as f64) as usize;
                        vals.push(x[j] + 1);
                        n -= 1;
                        x[j] = x[n];
                    }
                });
            }
            {
                let mut u = cx.owned_mut::<i32>(ans)?;
                u.as_mut_slice().copy_from_slice(&vals);
            }
        }
    }
    put_rng_state(cx)?;
    Ok(())
}

/// `.Internal(sample2(n, size))`
// R: unique.c:do_sample2
pub fn do_sample2(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("sample2", true).check_arity(cx, call, args)?;
    let (sn, sk) = (args.root(0), args.root(1));
    let dn = as_real_warn(cx, sn)?;
    if crate::builtin::length_mut(cx, sk)? != Some(1) {
        return Err(cx.error("invalid 'size' argument"));
    }
    let k = as_integer_warn(cx, sk)?;
    if crate::builtin::length_mut(cx, sn)? != Some(1)
        || !dn.is_finite()
        || dn < 0.0
        || dn > 4.5e15
        || (k > 0 && dn == 0.0)
    {
        return Err(cx.error("invalid first argument"));
    }
    if k < 0 {
        return Err(cx.error("invalid 'size' argument"));
    }
    if (k as f64) > dn / 2.0 {
        return Err(cx.error("This algorithm is for size <= n/2"));
    }
    let k_usize = k as usize;
    get_rng_state(cx)?;
    if dn > i32::MAX as f64 {
        let ans = out.root();
        {
            let r = cx.alloc_rooted::<f64>(k_usize)?;
            let c = r.cx();
            out.set(c, r.finish());
        }
        let mut vals = Vec::new();
        if vals.try_reserve_exact(k_usize).is_err() {
            return Err(cx.error("cannot allocate memory for sample2"));
        }
        let mut seen = HashSet::with_capacity(k_usize);
        with_rng(cx, |rng| {
            for _ in 0..k_usize {
                let mut v = 0.0;
                for _ in 0..100 {
                    v = rng.unif_index(dn) + 1.0;
                    if seen.insert(v.to_bits()) {
                        break;
                    }
                }
                vals.push(v);
            }
        });
        {
            let mut u = cx.owned_mut::<f64>(ans)?;
            u.as_mut_slice().copy_from_slice(&vals);
        }
    } else {
        let ans = out.root();
        {
            let r = cx.alloc_rooted::<i32>(k_usize)?;
            let c = r.cx();
            out.set(c, r.finish());
        }
        let mut vals = Vec::new();
        if vals.try_reserve_exact(k_usize).is_err() {
            return Err(cx.error("cannot allocate memory for sample2"));
        }
        let mut seen = HashSet::with_capacity(k_usize);
        with_rng(cx, |rng| {
            for _ in 0..k_usize {
                let mut v = 0i32;
                for _ in 0..100 {
                    v = (rng.unif_index(dn) + 1.0) as i32;
                    if seen.insert(v) {
                        break;
                    }
                }
                vals.push(v);
            }
        });
        {
            let mut u = cx.owned_mut::<i32>(ans)?;
            u.as_mut_slice().copy_from_slice(&vals);
        }
    }
    put_rng_state(cx)?;
    Ok(())
}
