use std::collections::HashSet;

use crate::attrib::is_vector;
use crate::builtin::as_vec_size_signed;
use crate::coerce::vector::{as_integer_warn, as_logical, as_real_warn, coerce_vector};
use crate::dist::{clear_nmath, read_reals};
use crate::rng::{get_rng_state, put_rng_state, with_rng_output};
use crate::util::{is_numeric, not_yet};
use robigo_numerics::hyper::rhyper;
use robigo_numerics::rand as nr;
use robigo_numerics::rng::{Rng, SampleKind};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Cx, Out, RResult, Root};

const R_XLEN_T_MAX: f64 = 4_503_599_627_370_496.0;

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
    let naflag = with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
        let mut naflag = false;
        if na == 1 {
            for slot in dst {
                *slot = f(rng, a[0]);
                naflag |= slot.is_nan();
            }
        } else {
            let mut ia = a.iter().copied().cycle();
            for slot in dst {
                *slot = f(rng, ia.next().unwrap());
                naflag |= slot.is_nan();
            }
        }
        naflag
    })?;
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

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
    let naflag = with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
        let mut naflag = false;
        if CODE == 9 && na == 1 && nb == 1 {
            return Ok(nr::runif_fill(rng, [a[0], b[0]], dst));
        }
        let draw = |rng: &mut Rng, a, b| if CODE == 11 { rwilcox_462(rng, a, b) } else { Ok(f(rng, a, b)) };
        if na == 1 && nb == 1 {
            for slot in dst {
                *slot = draw(rng, a[0], b[0])?;
                naflag |= slot.is_nan();
            }
        } else {
            let mut ia = a.iter().copied().cycle();
            let mut ib = b.iter().copied().cycle();
            for slot in dst {
                *slot = draw(rng, ia.next().unwrap(), ib.next().unwrap())?;
                naflag |= slot.is_nan();
            }
        }
        Ok::<_, String>(naflag)
    })?
    .map_err(|e| cx.error(&e))?;
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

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
    let naflag = with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
        let mut naflag = false;
        if na == 1 && nb == 1 && nc == 1 {
            for slot in dst {
                *slot = rhyper_462(rng, a[0], b[0], c[0]);
                naflag |= slot.is_nan();
            }
        } else {
            let mut ia = a.iter().copied().cycle();
            let mut ib = b.iter().copied().cycle();
            let mut ic = c.iter().copied().cycle();
            for slot in dst {
                *slot = rhyper_462(rng, ia.next().unwrap(), ib.next().unwrap(), ic.next().unwrap());
                naflag |= slot.is_nan();
            }
        }
        naflag
    })?;
    flush_random(cx, naflag)?;
    put_rng_state(cx)?;
    Ok(())
}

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

// R: random.c:ProbSampleReplace
fn prob_sample_replace(rng: &mut Rng, p: &mut [f64], ans: &mut [i32]) {
    let n = p.len();
    let mut perm: Vec<i32> = (1..=n as i32).collect();
    revsort(p, &mut perm);
    for i in 1..n {
        p[i] += p[i - 1];
    }
    let nm1 = n - 1;
    for slot in ans {
        let ru = rng.unif_rand();
        let mut j = 0;
        while j < nm1 {
            if ru <= p[j] {
                break;
            }
            j += 1;
        }
        *slot = perm[j];
    }
}

// R: random.c:walker_ProbSampleReplace
fn walker_prob_sample_replace(rng: &mut Rng, p: &[f64], ans: &mut [i32]) {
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
    let index = Rng::index_sampler(n as f64);
    for slot in ans {
        let (k, ru);
        if rng.sample_kind == SampleKind::Rounding {
            let r = rng.unif_rand() * n as f64;
            k = r as i32 as usize;
            ru = r;
        } else {
            k = index(rng) as i32 as usize;
            ru = k as f64 + rng.unif_rand();
        }
        *slot = if ru < q[k] { k as i32 + 1 } else { a[k] + 1 };
    }
}

// R: random.c:ProbSampleNoReplace
fn prob_sample_no_replace(rng: &mut Rng, p: &mut [f64], ans: &mut [i32]) {
    let n = p.len();
    let mut perm: Vec<i32> = (1..=n as i32).collect();
    revsort(p, &mut perm);
    let mut totalmass = 1.0;
    let mut n1 = n as i64 - 1;
    for slot in ans {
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
        *slot = perm[j];
        totalmass -= p[j];
        let mut k = j;
        while (k as i64) < n1 {
            p[k] = p[k + 1];
            perm[k] = perm[k + 1];
            k += 1;
        }
        n1 -= 1;
    }
}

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
        with_rng_output(cx, ans, |rng, dst| {
            if replace {
                let nc = p.iter().filter(|&&v| n as f64 * v > 0.1).count();
                if nc > 200 { walker_prob_sample_replace(rng, &p, dst) } else { prob_sample_replace(rng, &mut p, dst) }
            } else {
                prob_sample_no_replace(rng, &mut p, dst)
            }
        })?;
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
            if replace {
                with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
                    let index = Rng::index_sampler(dn);
                    for slot in dst {
                        *slot = index(rng) + 1.0;
                    }
                })?;
            } else {
                let mut n = dn as usize;
                let mut x = Vec::new();
                if x.try_reserve_exact(n).is_err() {
                    return Err(cx.error("cannot allocate memory for sample"));
                }
                for i in 0..n {
                    x.push(i as f64);
                }
                with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
                    for slot in dst {
                        let j = rng.unif_index(n as f64) as usize;
                        *slot = x[j] + 1.0;
                        n -= 1;
                        x[j] = x[n];
                    }
                })?;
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
            if replace || k_usize < 2 {
                with_rng_output(cx, ans, |rng, dst: &mut [i32]| {
                    let index = Rng::index_sampler(n as f64);
                    for slot in dst {
                        *slot = (index(rng) + 1.0) as i32;
                    }
                })?;
            } else {
                let mut x = Vec::new();
                if x.try_reserve_exact(n).is_err() {
                    return Err(cx.error("cannot allocate memory for sample"));
                }
                for i in 0..n {
                    x.push(i as i32);
                }
                with_rng_output(cx, ans, |rng, dst: &mut [i32]| {
                    for slot in dst {
                        let j = rng.unif_index(n as f64) as usize;
                        *slot = x[j] + 1;
                        n -= 1;
                        x[j] = x[n];
                    }
                })?;
            }
        }
    }
    put_rng_state(cx)?;
    Ok(())
}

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
        let mut seen = HashSet::with_capacity(k_usize);
        with_rng_output(cx, ans, |rng, dst: &mut [f64]| {
            let index = Rng::index_sampler(dn);
            for slot in dst {
                let mut v = 0.0;
                for _ in 0..100 {
                    v = index(rng) + 1.0;
                    if seen.insert(v.to_bits()) {
                        break;
                    }
                }
                *slot = v;
            }
        })?;
    } else {
        let ans = out.root();
        {
            let r = cx.alloc_rooted::<i32>(k_usize)?;
            let c = r.cx();
            out.set(c, r.finish());
        }
        let mut seen = HashSet::with_capacity(k_usize);
        with_rng_output(cx, ans, |rng, dst: &mut [i32]| {
            let index = Rng::index_sampler(dn);
            for slot in dst {
                let mut v = 0i32;
                for _ in 0..100 {
                    v = (index(rng) + 1.0) as i32;
                    if seen.insert(v) {
                        break;
                    }
                }
                *slot = v;
            }
        })?;
    }
    put_rng_state(cx)?;
    Ok(())
}
