use super::helpers::{
    alloc_int_root, alloc_list_root, alloc_real_matrix, alloc_real_root, alloc_real_vec, as_int, as_lgl, as_real,
    coerce_real_vec, get_list_element, install_root, is_na_int, read_int_vec, read_real_vec,
};
use robigo_numerics::NA_REAL;
use robigo_rtcore::types::REALSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// R: stats/src/starma.c:inclu2 & stats/src/arima.c:inclu2
fn inclu2(
    np: usize,
    xnext: &[f64],
    xrow: &mut [f64],
    mut ynext: f64,
    d: &mut [f64],
    rbar: &mut [f64],
    thetab: &mut [f64],
) {
    xrow[..np].copy_from_slice(&xnext[..np]);
    let mut ithisr = 0usize;
    for i in 0..np {
        if xrow[i] != 0.0 {
            let xi = xrow[i];
            let di = d[i];
            let dpi = di + xi * xi;
            d[i] = dpi;
            let cbar = di / dpi;
            let sbar = xi / dpi;
            for k in (i + 1)..np {
                let xk = xrow[k];
                let rbthis = rbar[ithisr];
                xrow[k] = xk - xi * rbthis;
                rbar[ithisr] = cbar * rbthis + sbar * xk;
                ithisr += 1;
            }
            let xk = ynext;
            ynext = xk - xi * thetab[i];
            thetab[i] = cbar * thetab[i] + sbar * xk;
            if di == 0.0 {
                return;
            }
        } else {
            ithisr += np - i - 1;
        }
    }
}

// R: stats/src/pacf.c:partrans & stats/src/arima.c:partrans
fn partrans(cx: &mut Cx, p: usize, raw: &[f64], new: &mut [f64]) -> RResult<()> {
    if p > 100 {
        return Err(cx.error("can only transform 100 pars in arima0"));
    }
    let mut work = [0.0f64; 100];
    for j in 0..p {
        let v = raw[j].tanh();
        work[j] = v;
        new[j] = v;
    }
    for j in 1..p {
        let a = new[j];
        for k in 0..j {
            work[k] -= a * new[j - k - 1];
        }
        new[..j].copy_from_slice(&work[..j]);
    }
    Ok(())
}

// R: stats/src/pacf.c:invpartrans & stats/src/arima.c:invpartrans
fn invpartrans(cx: &mut Cx, p: usize, phi: &[f64], new: &mut [f64]) -> RResult<()> {
    if p > 100 {
        return Err(cx.error("can only transform 100 pars in arima0"));
    }
    let mut work = [0.0f64; 100];
    work[..p].copy_from_slice(&phi[..p]);
    new[..p].copy_from_slice(&phi[..p]);
    for j in (1..p).rev() {
        let a = new[j];
        for k in 0..j {
            work[k] = (new[k] + a * new[j - k - 1]) / (1.0 - a * a);
        }
        new[..j].copy_from_slice(&work[..j]);
    }
    for j in 0..p {
        new[j] = new[j].atanh();
    }
    Ok(())
}

struct StarmaState {
    p: usize,
    q: usize,
    r: usize,
    np: usize,
    nrbar: usize,
    n: usize,
    ncond: usize,
    m: usize,
    trans: i32,
    method: i32,
    nused: usize,
    mp: usize,
    mq: usize,
    msp: usize,
    msq: usize,
    ns: usize,
    delta: f64,
    s2: f64,
    params: Vec<f64>,
    phi: Vec<f64>,
    theta: Vec<f64>,
    a: Vec<f64>,
    p_mat: Vec<f64>,
    v_mat: Vec<f64>,
    thetab: Vec<f64>,
    xnext: Vec<f64>,
    xrow: Vec<f64>,
    rbar: Vec<f64>,
    w: Vec<f64>,
    wkeep: Vec<f64>,
    resid: Vec<f64>,
    reg: Vec<f64>,
}

// R: stats/src/starma.c:starma
fn starma_kernel(g: &mut StarmaState) -> i32 {
    let p = g.p;
    let q = g.q;
    let r = g.r;
    let np = g.np;
    let nrbar = g.nrbar;

    if !(q > 0 || p > 1) {
        g.v_mat[0] = 1.0;
        g.a[0] = 0.0;
        g.p_mat[0] = 1.0 / (1.0 - g.phi[0] * g.phi[0]);
        return 0;
    }

    let mut ifault = 0i32;
    if p == 0 && q == 0 {
        ifault = 4;
    }
    let k = (q + 1).max(p);
    if r != k {
        ifault = 5;
    }
    if np != r * (r + 1) / 2 {
        ifault = 6;
    }
    if nrbar != np * (np - 1) / 2 {
        ifault = 7;
    }
    if r == 1 {
        ifault = 8;
    }
    if ifault != 0 {
        return ifault;
    }

    for i in 1..r {
        g.a[i] = 0.0;
        if i >= p {
            g.phi[i] = 0.0;
        }
        g.v_mat[i] = if i < q + 1 { g.theta[i - 1] } else { 0.0 };
    }
    g.a[0] = 0.0;
    if p == 0 {
        g.phi[0] = 0.0;
    }
    g.v_mat[0] = 1.0;
    let mut ind = r;
    for j in 1..r {
        let vj = g.v_mat[j];
        for i in j..r {
            g.v_mat[ind] = g.v_mat[i] * vj;
            ind += 1;
        }
    }

    if p > 0 {
        g.rbar[..nrbar].fill(0.0);
        g.p_mat[..np].fill(0.0);
        g.thetab[..np].fill(0.0);
        g.xnext[..np].fill(0.0);

        let mut ind = 0usize;
        let mut ind1: isize = -1;
        let npr = np - r;
        let npr1 = npr + 1;
        let mut indj = npr;
        let mut ind2 = npr - 1;
        for j in 0..r {
            let phij = g.phi[j];
            g.xnext[indj] = 0.0;
            indj += 1;
            let mut indi = npr1 + j;
            for i in j..r {
                let ynext = g.v_mat[ind];
                ind += 1;
                let phii = g.phi[i];
                if j != r - 1 {
                    g.xnext[indj] = -phii;
                    if i != r - 1 {
                        g.xnext[indi] -= phij;
                        ind1 += 1;
                        g.xnext[ind1 as usize] = -1.0;
                    }
                }
                g.xnext[npr] = -phii * phij;
                ind2 += 1;
                if ind2 >= np {
                    ind2 = 0;
                }
                g.xnext[ind2] += 1.0;
                inclu2(np, &g.xnext, &mut g.xrow, ynext, &mut g.p_mat, &mut g.rbar, &mut g.thetab);
                g.xnext[ind2] = 0.0;
                if i != r - 1 {
                    g.xnext[indi] = 0.0;
                    indi += 1;
                    g.xnext[ind1 as usize] = 0.0;
                }
            }
        }

        let mut ithisr = nrbar as isize - 1;
        let mut im = np as isize - 1;
        for i in 0..np {
            let mut bi = g.thetab[im as usize];
            let mut jm = np as isize - 1;
            for _ in 0..i {
                bi -= g.rbar[ithisr as usize] * g.p_mat[jm as usize];
                ithisr -= 1;
                jm -= 1;
            }
            g.p_mat[im as usize] = bi;
            im -= 1;
        }

        g.xnext[..r].copy_from_slice(&g.p_mat[npr..npr + r]);
        for i in 0..npr {
            g.p_mat[np - 1 - i] = g.p_mat[npr - 1 - i];
        }
        g.p_mat[..r].copy_from_slice(&g.xnext[..r]);
    } else {
        let mut indn = np;
        let mut ind = np;
        for i in 0..r {
            for j in 0..=i {
                ind -= 1;
                g.p_mat[ind] = g.v_mat[ind];
                if j != 0 {
                    indn -= 1;
                    g.p_mat[ind] += g.p_mat[indn];
                }
            }
        }
    }
    0
}

// R: stats/src/starma.c:karma
fn karma_kernel(g: &mut StarmaState, sumlog: &mut f64, ssq: &mut f64, iupd: i32, nit: &mut usize) {
    let p = g.p;
    let q = g.q;
    let r = g.r;
    let n = g.n;
    let mut nu = 0usize;
    let mut quick_start: Option<usize> = None;

    if *nit == 0 {
        for i in 0..n {
            if iupd != 1 || i > 0 {
                let dt = if r > 1 { g.p_mat[r] } else { 0.0 };
                if dt < g.delta {
                    quick_start = Some(i);
                    break;
                }
                let a1 = g.a[0];
                for j in 0..(r - 1) {
                    g.a[j] = g.a[j + 1];
                }
                g.a[r - 1] = 0.0;
                for j in 0..p {
                    g.a[j] += g.phi[j] * a1;
                }
                if g.p_mat[0] == 0.0 {
                    let mut ind = 0usize;
                    let mut indn = r;
                    for j in 0..r {
                        for l in j..r {
                            g.p_mat[ind] = g.v_mat[ind];
                            if l < r - 1 {
                                g.p_mat[ind] += g.p_mat[indn];
                                indn += 1;
                            }
                            ind += 1;
                        }
                    }
                } else {
                    g.xnext[..r].copy_from_slice(&g.p_mat[..r]);
                    let mut ind = 0usize;
                    let mut indn = r;
                    let dt0 = g.p_mat[0];
                    for j in 0..r {
                        let phij = g.phi[j];
                        let phijdt = phij * dt0;
                        for l in j..r {
                            let mut val = g.v_mat[ind] + g.phi[l] * phijdt;
                            if j < r - 1 {
                                val += g.xnext[j + 1] * g.phi[l];
                            }
                            if l < r - 1 {
                                val += g.xnext[l + 1] * phij + g.p_mat[indn];
                                indn += 1;
                            }
                            g.p_mat[ind] = val;
                            ind += 1;
                        }
                    }
                }
            }

            let ft = g.p_mat[0];
            if !g.w[i].is_nan() {
                let ut = g.w[i] - g.a[0];
                if r > 1 {
                    let mut ind = r;
                    for j in 1..r {
                        let gv = g.p_mat[j] / ft;
                        g.a[j] += gv * ut;
                        for l in j..r {
                            g.p_mat[ind] -= gv * g.p_mat[l];
                            ind += 1;
                        }
                    }
                }
                g.a[0] = g.w[i];
                g.resid[i] = ut / ft.sqrt();
                *ssq += ut * ut / ft;
                *sumlog += ft.ln();
                nu += 1;
                g.p_mat[..r].fill(0.0);
            } else {
                g.resid[i] = NA_REAL;
            }
        }
        if quick_start.is_none() {
            *nit = n;
        }
    } else {
        quick_start = Some(0);
    }

    if let Some(start) = quick_start {
        *nit = start;
        for ii in start..n {
            let mut et = g.w[ii];
            let mut indw = ii as isize;
            for j in 0..p {
                indw -= 1;
                if indw < 0 {
                    break;
                }
                et -= g.phi[j] * g.w[indw as usize];
            }
            for j in 0..ii.min(q) {
                et -= g.theta[j] * g.resid[ii - j - 1];
            }
            g.resid[ii] = et;
            *ssq += et * et;
            nu += 1;
        }
    }
    g.nused = nu;
}

// R: stats/src/starma.c:forkal
fn forkal_kernel(
    cx: &mut Cx,
    g: &mut StarmaState,
    d: usize,
    il: usize,
    delta: &[f64],
    y: &mut [f64],
    amse: &mut [f64],
) -> RResult<i32> {
    let p = g.p;
    let q = g.q;
    let r = g.r;
    let n = g.n;
    let np = g.np;
    let rd = r + d;
    let rz = rd * (rd + 1) / 2;

    let mut store = vec![0.0f64; rd];
    g.a = vec![0.0f64; rd];
    g.p_mat = vec![0.0f64; rz];

    let mut ifault = 0i32;
    if p * p + q * q == 0 {
        ifault = 4;
    }
    if r != p.max(q + 1) {
        ifault = 5;
    }
    if np != r * (r + 1) / 2 {
        ifault = 6;
    }
    if il < 1 {
        ifault = 11;
    }
    if ifault != 0 {
        return Ok(ifault);
    }

    if r == 1 {
        g.a[0] = 0.0;
        g.v_mat[0] = 1.0;
        g.p_mat[0] = 1.0 / (1.0 - g.phi[0] * g.phi[0]);
    } else {
        ifault = starma_kernel(g);
    }

    let nt = n - d;
    if d > 0 {
        for j in 0..d {
            store[j] = g.w[n - j - 2];
            if store[j].is_nan() {
                return Err(cx.error(&format!("missing value in last {d} observations")));
            }
        }
        for i in 0..nt {
            let mut aa = 0.0;
            for k in 0..d {
                aa -= delta[k] * g.w[d + i - k - 1];
            }
            g.w[i] = g.w[i + d] + aa;
        }
    }

    let mut sumlog = 0.0;
    let mut ssq = 0.0;
    let mut nit = 0usize;
    g.n = nt;
    karma_kernel(g, &mut sumlog, &mut ssq, 1, &mut nit);

    let mut sigma2 = 0.0;
    let mut nu = 0usize;
    for j in 0..nt {
        let tmp = g.resid[j];
        if !tmp.is_nan() {
            nu += 1;
            sigma2 += tmp * tmp;
        }
    }
    sigma2 /= nu as f64;

    if d > 0 {
        g.xrow[..np].copy_from_slice(&g.p_mat[..np]);
        g.p_mat[..rz].fill(0.0);
        let mut ind = 0usize;
        for j in 0..r {
            let k_start = j * (rd + 1) - j * (j + 1) / 2;
            for (offset, _) in (j..r).enumerate() {
                g.p_mat[k_start + offset] = g.xrow[ind];
                ind += 1;
            }
        }
        g.a[r..r + d].copy_from_slice(&store[..d]);
    }

    let i45 = 2 * rd + 1;
    let jkl = r * (2 * d + r + 1) / 2;

    for l in 0..il {
        let mut a1 = g.a[0];
        for i in 0..(r - 1) {
            g.a[i] = g.a[i + 1];
        }
        g.a[r - 1] = 0.0;
        for j in 0..p {
            g.a[j] += g.phi[j] * a1;
        }
        if d > 0 {
            for j in 0..d {
                a1 += delta[j] * g.a[r + j];
            }
            for i in ((r + 1)..rd).rev() {
                g.a[i] = g.a[i - 1];
            }
            g.a[r] = a1;
        }

        if d > 0 {
            for i in 0..d {
                store[i] = 0.0;
                for j in 0..d {
                    let ll = i.max(j);
                    let k = i.min(j);
                    let jj = jkl + (ll - k) + k * (2 * d + 1 - k) / 2;
                    store[i] += delta[j] * g.p_mat[jj];
                }
            }
            if d > 1 {
                for j in 0..(d - 1) {
                    let jj = d - j - 1;
                    let lk = (jj - 1) * (2 * d + 2 - jj) / 2 + jkl;
                    let lk1 = jj * (2 * d + 1 - jj) / 2 + jkl;
                    for i in 0..=j {
                        g.p_mat[lk1 + i] = g.p_mat[lk + i];
                    }
                }
                for j in 0..(d - 1) {
                    g.p_mat[jkl + j + 1] = store[j] + g.p_mat[r + j];
                }
            }
            g.p_mat[jkl] = g.p_mat[0];
            for i in 0..d {
                g.p_mat[jkl] += delta[i] * (store[i] + 2.0 * g.p_mat[r + i]);
            }
            store[..d].copy_from_slice(&g.p_mat[r..r + d]);
            for j in 0..r {
                let kk1 = (j + 1) * (2 * rd - j - 2) / 2 + r;
                let k1 = j * (2 * rd - j - 1) / 2 + r;
                for i in 0..d {
                    let kk = kk1 + i;
                    let k = k1 + i;
                    g.p_mat[k] = g.phi[j] * store[i];
                    if j < r - 1 {
                        g.p_mat[k] += g.p_mat[kk];
                    }
                }
            }
            for j in 0..r {
                store[j] = 0.0;
                let kkk = (j + 1) * (i45 - j - 1) / 2 - d;
                for i in 0..d {
                    store[j] += delta[i] * g.p_mat[kkk + i];
                }
            }
            for j in 0..r {
                let mut k = (j + 1) * (rd + 1) - (j + 1) * (j + 2) / 2;
                for _ in 0..(d - 1) {
                    k -= 1;
                    g.p_mat[k] = g.p_mat[k - 1];
                }
            }
            for j in 0..r {
                let k = j * (2 * rd - j - 1) / 2 + r;
                g.p_mat[k] = store[j] + g.phi[j] * g.p_mat[0];
                if j < r - 1 {
                    g.p_mat[k] += g.p_mat[j + 1];
                }
            }
        }

        store[..r].copy_from_slice(&g.p_mat[..r]);
        let mut ind = 0usize;
        let dt = g.p_mat[0];
        for j in 0..r {
            let phij = g.phi[j];
            let phijdt = phij * dt;
            let ind2_start = j * (2 * rd - j + 1) / 2;
            let mut ind1 = (j + 1) * (i45 - j - 1) / 2;
            for (offset, i) in (j..r).enumerate() {
                let phii = g.phi[i];
                let mut val = g.v_mat[ind] + phii * phijdt;
                ind += 1;
                if j < r - 1 {
                    val += store[j + 1] * phii;
                }
                if i < r - 1 {
                    val += store[i + 1] * phij + g.p_mat[ind1];
                    ind1 += 1;
                }
                g.p_mat[ind2_start + offset] = val;
            }
        }

        y[l] = g.a[0];
        for j in 0..d {
            y[l] += g.a[r + j] * delta[j];
        }

        let mut ams = g.p_mat[0];
        if d > 0 {
            for j in 0..d {
                let k = r * (i45 - r) / 2 + j * (2 * d + 1 - j) / 2;
                let tmp = delta[j];
                ams += 2.0 * tmp * g.p_mat[r + j] + g.p_mat[k] * tmp * tmp;
            }
            for j in 0..(d - 1) {
                let k_start = r * (i45 - r) / 2 + 1 + j * (2 * d + 1 - j) / 2;
                for (offset, i) in ((j + 1)..d).enumerate() {
                    ams += 2.0 * delta[i] * delta[j] * g.p_mat[k_start + offset];
                }
            }
        }
        amse[l] = ams * sigma2;
    }
    Ok(ifault)
}

fn dotrans_impl(cx: &mut Cx, g: &StarmaState, raw: &[f64], new: &mut [f64], trans: i32) -> RResult<()> {
    let n = g.mp + g.mq + g.msp + g.msq + g.m;
    new[..n].copy_from_slice(&raw[..n]);
    if trans != 0 {
        partrans(cx, g.mp, &raw[..g.mp], &mut new[..g.mp])?;
        let mut v = g.mp;
        partrans(cx, g.mq, &raw[v..v + g.mq], &mut new[v..v + g.mq])?;
        v += g.mq;
        partrans(cx, g.msp, &raw[v..v + g.msp], &mut new[v..v + g.msp])?;
        v += g.msp;
        partrans(cx, g.msq, &raw[v..v + g.msq], &mut new[v..v + g.msq])?;
    }
    Ok(())
}

struct StarmaSlot {
    generation: usize,
    state: Option<Box<StarmaState>>,
}

struct StarmaTable(std::cell::RefCell<Vec<StarmaSlot>>);
robigo_rtcore::impl_blocking_ext!(StarmaTable);

pub fn has_active_states(cx: &Cx) -> bool {
    cx.ext::<StarmaTable>().is_some_and(|t| t.0.borrow().iter().any(|sl| sl.state.is_some()))
}

// ExtPtr payload layout: `id = (idx + 1) | ((generation & STARMA_GEN_MASK) << STARMA_IDX_BITS)`.
// Note `ExtPtr::addr()` holds this opaque non-zero handle rather than a raw pointer;
// packing the slot generation alongside the 1-based index prevents ABA aliasing if R
// keeps a copy of a freed external pointer and the slot is later recycled.
const STARMA_IDX_BITS: u32 = usize::BITS / 2;
const STARMA_IDX_MASK: usize = (1usize << STARMA_IDX_BITS) - 1;
const STARMA_GEN_MASK: usize = (1usize << (usize::BITS - STARMA_IDX_BITS)) - 1;

fn encode_starma_id(cx: &mut Cx, idx: usize, generation: usize) -> RResult<usize> {
    if idx >= STARMA_IDX_MASK {
        return Err(cx.error("too many active Starma structs"));
    }
    Ok((idx + 1) | ((generation & STARMA_GEN_MASK) << STARMA_IDX_BITS))
}

fn decode_starma_id(id: usize) -> Option<(usize, usize)> {
    let raw_idx = id & STARMA_IDX_MASK;
    if raw_idx == 0 {
        return None;
    }
    Some((raw_idx - 1, (id >> STARMA_IDX_BITS) & STARMA_GEN_MASK))
}

fn starma_table(cx: &mut Cx) -> &StarmaTable {
    if cx.ext::<StarmaTable>().is_none() {
        cx.set_ext(StarmaTable(std::cell::RefCell::new(Vec::new())));
    }
    cx.ext::<StarmaTable>().expect("StarmaTable installed")
}

/// Validate `pG` is an `EXTPTRSXP` tagged `STARMA_TAG` and return `(slot_index, generation)`.
fn get_starma_handle(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>) -> RResult<(usize, usize)> {
    let tag_sym = install_root(cx, s, b"STARMA_TAG")?;
    let r = pg.bind(cx);
    let robigo_rtcore::View::ExtPtr(ep) = r.view() else {
        return Err(cx.error("bad Starma struct"));
    };
    if ep.tag() != tag_sym.bind(cx) {
        return Err(cx.error("bad Starma struct"));
    }
    let id = ep.addr() as usize;
    decode_starma_id(id).ok_or_else(|| cx.error("bad Starma struct"))
}

struct SlotGuard<'a> {
    cx: &'a mut Cx,
    idx: usize,
    state: Option<Box<StarmaState>>,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if let Some(st) = self.state.take()
            && let Some(tbl) = self.cx.ext::<StarmaTable>()
            && let Some(slot) = tbl.0.borrow_mut().get_mut(self.idx)
        {
            slot.state = Some(st);
        }
    }
}

fn with_starma<R>(
    cx: &mut Cx,
    s: Scope<'_>,
    pg: Root<'_>,
    f: impl FnOnce(&mut Cx, &mut StarmaState) -> RResult<R>,
) -> RResult<R> {
    let (idx, expected_gen) = get_starma_handle(cx, s, pg)?;
    let st: Option<Box<StarmaState>> = cx.ext::<StarmaTable>().and_then(|tbl| {
        let mut slots = tbl.0.borrow_mut();
        let slot = slots.get_mut(idx)?;
        if slot.generation != expected_gen {
            return None;
        }
        slot.state.take()
    });
    let Some(st) = st else {
        return Err(cx.error("bad Starma struct"));
    };
    let mut guard = SlotGuard { cx, idx, state: Some(st) };
    let res = f(guard.cx, guard.state.as_mut().expect("state present"));
    drop(guard);
    res
}

// R: stats/src/pacf.c:pacf1
pub fn pacf1(cx: &mut Cx, s: Scope<'_>, sacf: Root<'_>, lmax: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let nlag = as_int(cx, lmax)?.max(0) as usize;
    let cor = coerce_real_vec(cx, s, sacf)?;
    let mut p = vec![0.0f64; nlag];
    if nlag > 0 {
        let mut v = vec![0.0f64; nlag];
        let mut w = vec![0.0f64; nlag];
        w[0] = cor[1];
        p[0] = cor[1];
        for ll in 1..nlag {
            let mut a = cor[ll + 1];
            let mut b = 1.0;
            for i in 0..ll {
                a -= w[i] * cor[ll - i];
                b -= w[i] * cor[i + 1];
            }
            let c = a / b;
            p[ll] = c;
            if ll + 1 == nlag {
                break;
            }
            w[ll] = c;
            for i in 0..ll {
                v[ll - i - 1] = w[i];
            }
            for i in 0..ll {
                w[i] -= c * v[i];
            }
        }
    }
    let ans = alloc_real_root(cx, s, &p)?;
    let d = alloc_int_root(cx, s, &[nlag as i32, 1, 1])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, ans, b"dim", d)?;
    Ok(ans.bind(cx).sexp())
}

// R: stats/src/pacf.c:setup_starma
#[allow(clippy::too_many_arguments)]
#[cold]
pub fn setup_starma(
    cx: &mut Cx,
    _s: Scope<'_>,
    na: Root<'_>,
    x: Root<'_>,
    pn: Root<'_>,
    xreg: Root<'_>,
    pm: Root<'_>,
    dt: Root<'_>,
    ptrans: Root<'_>,
    sncond: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let ina = read_int_vec(cx, na)?;
    let rx = read_real_vec(cx, x)?;
    let rxreg = read_real_vec(cx, xreg)?;
    let mp = ina[0].max(0) as usize;
    let mq = ina[1].max(0) as usize;
    let msp = ina[2].max(0) as usize;
    let msq = ina[3].max(0) as usize;
    let ns = ina[4].max(0) as usize;
    let n = as_int(cx, pn)?.max(0) as usize;
    let ncond = as_int(cx, sncond)?.max(0) as usize;
    let m = as_int(cx, pm)?.max(0) as usize;
    let trans = as_int(cx, ptrans)?;
    let delta = as_real(cx, dt)?;

    let ip = ns * msp + mp;
    let iq = ns * msq + mq;
    let ir = ip.max(iq + 1);
    let np = ir * (ir + 1) / 2;
    let nrbar = 1usize.max(np * np.saturating_sub(1) / 2);

    let mut reg = vec![0.0f64; 1 + n * m];
    reg[..n * m].copy_from_slice(&rxreg[..n * m]);

    let state = Box::new(StarmaState {
        p: ip,
        q: iq,
        r: ir,
        np,
        nrbar,
        n,
        ncond,
        m,
        trans,
        method: 0,
        nused: 0,
        mp,
        mq,
        msp,
        msq,
        ns,
        delta,
        s2: 0.0,
        params: vec![0.0; mp + mq + msp + msq + m],
        phi: vec![0.0; ir],
        theta: vec![0.0; ir],
        a: vec![0.0; ir],
        p_mat: vec![0.0; np],
        v_mat: vec![0.0; np],
        thetab: vec![0.0; np],
        xnext: vec![0.0; np],
        xrow: vec![0.0; np],
        rbar: vec![0.0; nrbar],
        w: rx[..n].to_vec(),
        wkeep: rx[..n].to_vec(),
        resid: vec![0.0; n],
        reg,
    });
    let tag_sym = install_root(cx, _s, b"STARMA_TAG")?;
    let (idx, generation) = {
        let tbl = starma_table(cx);
        let mut slots = tbl.0.borrow_mut();
        if let Some(idx) = slots.iter().position(|sl| sl.state.is_none()) {
            let generation = slots[idx].generation;
            slots[idx].state = Some(state);
            (idx, generation)
        } else {
            let idx = slots.len();
            slots.push(StarmaSlot { generation: 0, state: Some(state) });
            (idx, 0)
        }
    };
    let rollback = |cx: &Cx| {
        if let Some(tbl) = cx.ext::<StarmaTable>()
            && let Some(slot) = tbl.0.borrow_mut().get_mut(idx)
        {
            slot.state = None;
            slot.generation = slot.generation.wrapping_add(1) & STARMA_GEN_MASK;
        }
    };
    let id = match encode_starma_id(cx, idx, generation) {
        Ok(id) => id,
        Err(e) => {
            rollback(cx);
            return Err(e);
        }
    };
    let ep = match _s.capture(cx, |cx, o| cx.build(o, |cx| cx.extptr(id, tag_sym.bind(cx), cx.nil()))) {
        Ok(ep) => ep,
        Err(e) => {
            rollback(cx);
            return Err(e);
        }
    };
    Ok(ep.bind(cx).sexp())
}

// R: stats/src/pacf.c:free_starma
#[cold]
pub fn free_starma(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let (idx, expected_gen) = get_starma_handle(cx, s, pg)?;
    let removed = cx.ext::<StarmaTable>().and_then(|tbl| {
        let mut slots = tbl.0.borrow_mut();
        let slot = slots.get_mut(idx)?;
        if slot.generation != expected_gen {
            return None;
        }
        let st = slot.state.take()?;
        slot.generation = slot.generation.wrapping_add(1) & STARMA_GEN_MASK;
        Some(st)
    });
    if removed.is_none() {
        return Err(cx.error("bad Starma struct"));
    }
    cx.clear_extptr_addr(pg);
    Ok(cx.nil().sexp())
}

// R: stats/src/pacf.c:Starma_method
#[cold]
pub fn starma_method(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, method: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let m = as_int(cx, method)?;
    with_starma(cx, s, pg, |_cx, g| {
        g.method = m;
        Ok(())
    })?;
    Ok(cx.nil().sexp())
}

// R: stats/src/pacf.c:Dotrans
pub fn dotrans(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let rx = read_real_vec(cx, x)?;
    let mut y = vec![0.0f64; rx.len()];
    with_starma(cx, s, pg, |cx, g| dotrans_impl(cx, g, &rx, &mut y, 1))?;
    alloc_real_vec(cx, &y)
}

// R: stats/src/pacf.c:set_trans
#[cold]
pub fn set_trans(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, ptrans: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let tr = as_int(cx, ptrans)?;
    with_starma(cx, s, pg, |_cx, g| {
        g.trans = tr;
        Ok(())
    })?;
    Ok(cx.nil().sexp())
}

// R: stats/src/pacf.c:arma0fa
pub fn arma0fa(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, inparams: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let inp = read_real_vec(cx, inparams)?;
    let ans = with_starma(cx, s, pg, |cx, g| {
        let mut new_params = vec![0.0f64; g.params.len()];
        dotrans_impl(cx, g, &inp, &mut new_params, g.trans)?;
        g.params.copy_from_slice(&new_params);

        if g.ns > 0 {
            for i in 0..g.mp {
                g.phi[i] = g.params[i];
            }
            for i in 0..g.mq {
                g.theta[i] = g.params[i + g.mp];
            }
            for i in g.mp..g.p {
                g.phi[i] = 0.0;
            }
            for i in g.mq..g.q {
                g.theta[i] = 0.0;
            }
            for j in 0..g.msp {
                let sp_j = g.params[j + g.mp + g.mq];
                g.phi[(j + 1) * g.ns - 1] += sp_j;
                for i in 0..g.mp {
                    g.phi[(j + 1) * g.ns + i] -= g.params[i] * sp_j;
                }
            }
            for j in 0..g.msq {
                let sq_j = g.params[j + g.mp + g.mq + g.msp];
                g.theta[(j + 1) * g.ns - 1] += sq_j;
                for i in 0..g.mq {
                    g.theta[(j + 1) * g.ns + i] += g.params[i + g.mp] * sq_j;
                }
            }
        } else {
            for i in 0..g.mp {
                g.phi[i] = g.params[i];
            }
            for i in 0..g.mq {
                g.theta[i] = g.params[i + g.mp];
            }
        }

        let streg = g.mp + g.mq + g.msp + g.msq;
        if g.m > 0 {
            for i in 0..g.n {
                let mut tmp = g.wkeep[i];
                for j in 0..g.m {
                    tmp -= g.reg[i + g.n * j] * g.params[streg + j];
                }
                g.w[i] = tmp;
            }
        }

        if g.method == 1 {
            let p = g.mp + g.ns * g.msp;
            let q = g.mq + g.ns * g.msq;
            let mut nu = 0usize;
            let mut ssq = 0.0;
            for i in 0..g.ncond {
                g.resid[i] = 0.0;
            }
            for i in g.ncond..g.n {
                let mut tmp = g.w[i];
                for j in 0..(i - g.ncond).min(p) {
                    tmp -= g.phi[j] * g.w[i - j - 1];
                }
                for j in 0..(i - g.ncond).min(q) {
                    tmp -= g.theta[j] * g.resid[i - j - 1];
                }
                g.resid[i] = tmp;
                if !tmp.is_nan() {
                    nu += 1;
                    ssq += tmp * tmp;
                }
            }
            g.s2 = ssq / nu as f64;
            Ok(0.5 * g.s2.ln())
        } else {
            let ifault = starma_kernel(g);
            if ifault != 0 {
                return Err(cx.error(&format!("starma error code {ifault}")));
            }
            let mut sumlog = 0.0;
            let mut ssq = 0.0;
            let mut it = 0usize;
            karma_kernel(g, &mut sumlog, &mut ssq, 1, &mut it);
            g.s2 = ssq / g.nused as f64;
            Ok(0.5 * ((ssq / g.nused as f64).ln() + sumlog / g.nused as f64))
        }
    })?;
    alloc_real_vec(cx, &[ans])
}

// R: stats/src/pacf.c:get_s2
#[cold]
pub fn get_s2(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let s2 = with_starma(cx, s, pg, |_cx, g| Ok(g.s2))?;
    alloc_real_vec(cx, &[s2])
}

// R: stats/src/pacf.c:get_resid
#[cold]
pub fn get_resid(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let res = with_starma(cx, s, pg, |_cx, g| Ok(g.resid[..g.n].to_vec()))?;
    alloc_real_vec(cx, &res)
}

// R: stats/src/pacf.c:arma0_kfore
#[cold]
pub fn arma0_kfore(
    cx: &mut Cx,
    s: Scope<'_>,
    pg: Root<'_>,
    pd: Root<'_>,
    psd: Root<'_>,
    nahead: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let dd = as_int(cx, pd)?.max(0) as usize;
    let sd = as_int(cx, psd)?.max(0) as usize;
    let il = as_int(cx, nahead)?.max(0) as usize;
    let (x, var) = with_starma(cx, s, pg, |cx, g| {
        let d = dd + g.ns * sd;

        let mut del = vec![0.0f64; d + 1];
        let mut del2 = vec![0.0f64; d + 1];
        del[0] = 1.0;
        for _ in 0..dd {
            del2.copy_from_slice(&del);
            for i in 0..d {
                del[i + 1] -= del2[i];
            }
        }
        for _ in 0..sd {
            del2.copy_from_slice(&del);
            for i in 0..=(d - g.ns) {
                del[i + g.ns] -= del2[i];
            }
        }
        for v in &mut del[1..=d] {
            *v = -*v;
        }

        let mut x = vec![0.0f64; il];
        let mut var = vec![0.0f64; il];
        let ifault = forkal_kernel(cx, g, d, il, &del[1..], &mut x, &mut var)?;
        if ifault != 0 {
            return Err(cx.error(&format!("forkal error code {ifault}")));
        }
        Ok((x, var))
    })?;
    let rx = alloc_real_root(cx, s, &x)?;
    let rvar = alloc_real_root(cx, s, &var)?;
    let res = alloc_list_root(cx, s, &[rx, rvar], None)?;
    Ok(res.bind(cx).sexp())
}

// R: stats/src/pacf.c:ar2ma
#[cold]
pub fn ar2ma(cx: &mut Cx, s: Scope<'_>, ar: Root<'_>, npsi: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let phi = coerce_real_vec(cx, s, ar)?;
    let p = phi.len();
    let ns = as_int(cx, npsi)?.max(0) as usize;
    let ns1 = ns + p + 1;
    let mut psi = vec![0.0f64; ns1];
    psi[..p].copy_from_slice(&phi[..p]);
    for i in 0..(ns1 - p - 1) {
        for j in 0..p {
            psi[i + j + 1] += phi[j] * psi[i];
        }
    }
    alloc_real_vec(cx, &psi[..ns])
}

// R: stats/src/pacf.c:Invtrans
#[cold]
pub fn invtrans(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let raw = read_real_vec(cx, x)?;
    let mut new = vec![0.0f64; raw.len()];
    with_starma(cx, s, pg, |cx, g| {
        let mut v = 0usize;
        invpartrans(cx, g.mp, &raw[v..v + g.mp], &mut new[v..v + g.mp])?;
        v += g.mp;
        invpartrans(cx, g.mq, &raw[v..v + g.mq], &mut new[v..v + g.mq])?;
        v += g.mq;
        invpartrans(cx, g.msp, &raw[v..v + g.msp], &mut new[v..v + g.msp])?;
        v += g.msp;
        invpartrans(cx, g.msq, &raw[v..v + g.msq], &mut new[v..v + g.msq])?;
        let n = g.mp + g.mq + g.msp + g.msq;
        new[n..(n + g.m)].copy_from_slice(&raw[n..(n + g.m)]);
        Ok(())
    })?;
    alloc_real_vec(cx, &new)
}

// R: stats/src/pacf.c:Gradtrans
#[cold]
pub fn gradtrans(cx: &mut Cx, s: Scope<'_>, pg: Root<'_>, x: Root<'_>) -> RResult<Sexp> {
    const EPS: f64 = 1e-3;
    crate::util::safepoint(cx)?;
    let raw = read_real_vec(cx, x)?;
    let (mp, mq, msp, msq, m) = with_starma(cx, s, pg, |_cx, g| Ok((g.mp, g.mq, g.msp, g.msq, g.m)))?;
    let n = mp + mq + msp + msq + m;
    let dim = raw.len();
    let mut a = vec![0.0f64; dim * dim];
    for i in 0..n {
        a[i + i * n] = 1.0;
    }
    let mut w1 = [0.0f64; 100];
    let mut w2 = [0.0f64; 100];
    let mut w3 = [0.0f64; 100];

    if mp > 0 {
        w1[..mp].copy_from_slice(&raw[..mp]);
        partrans(cx, mp, &w1, &mut w2)?;
        for i in 0..mp {
            w1[i] += EPS;
            partrans(cx, mp, &w1, &mut w3)?;
            for j in 0..mp {
                a[i + j * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    if mq > 0 {
        let v = mp;
        w1[..mq].copy_from_slice(&raw[v..v + mq]);
        partrans(cx, mq, &w1, &mut w2)?;
        for i in 0..mq {
            w1[i] += EPS;
            partrans(cx, mq, &w1, &mut w3)?;
            for j in 0..mq {
                a[i + v + j * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    if msp > 0 {
        let v = mp + mq;
        w1[..msp].copy_from_slice(&raw[v..v + msp]);
        partrans(cx, msp, &w1, &mut w2)?;
        for i in 0..msp {
            w1[i] += EPS;
            partrans(cx, msp, &w1, &mut w3)?;
            for j in 0..msp {
                a[i + v + (j + v) * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    if msq > 0 {
        let v = mp + mq + msp;
        w1[..msq].copy_from_slice(&raw[v..v + msq]);
        partrans(cx, msq, &w1, &mut w2)?;
        for i in 0..msq {
            w1[i] += EPS;
            partrans(cx, msq, &w1, &mut w3)?;
            for j in 0..msq {
                a[i + v + (j + v) * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    let mat = alloc_real_matrix(cx, s, dim, dim, &a)?;
    Ok(mat.bind(cx).sexp())
}

// R: stats/src/pacf.c:ARMAtoMA
pub fn arma_to_ma(cx: &mut Cx, _s: Scope<'_>, ar: Root<'_>, ma: Root<'_>, lag_max: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let phi = read_real_vec(cx, ar)?;
    let theta = read_real_vec(cx, ma)?;
    let m_i = as_int(cx, lag_max)?;
    if m_i <= 0 || is_na_int(m_i) {
        return Err(cx.error("invalid value of lag.max"));
    }
    let m = m_i as usize;
    let p = phi.len();
    let q = theta.len();
    let mut psi = vec![0.0f64; m];
    for i in 0..m {
        let mut tmp = if i < q { theta[i] } else { 0.0 };
        for j in 0..(i + 1).min(p) {
            let prev = if i > j { psi[i - j - 1] } else { 1.0 };
            tmp += phi[j] * prev;
        }
        psi[i] = tmp;
    }
    alloc_real_vec(cx, &psi)
}

#[inline]
fn fallback_real_arg(cx: &mut Cx, x: Root<'_>) -> RResult<Option<Vec<f64>>> {
    let r = x.bind(cx);
    if r.sexptype() != REALSXP {
        return Err(cx.error("REAL() can only be applied to a 'numeric', not a non-numeric"));
    }
    let Some(v) = r.as_vector::<f64>() else {
        return Err(cx.error("REAL() can only be applied to a 'numeric', not a non-numeric"));
    };
    if v.dataptr_or_null().is_some() { Ok(None) } else { Ok(Some(crate::util::copy_vec(v))) }
}

#[inline(always)]
fn borrow_real_arg<'a>(cx: &'a Cx, x: Root<'_>, fb: Option<&'a [f64]>) -> &'a [f64] {
    match fb {
        Some(s) => s,
        None => x.bind(cx).as_vector::<f64>().unwrap().dataptr_or_null().unwrap(),
    }
}

fn require_real_list_elem<'s>(cx: &mut Cx, s: Scope<'s>, list: Root<'_>, name: &[u8]) -> RResult<Root<'s>> {
    let Some(r) = get_list_element(cx, s, list, name) else {
        return Err(cx.error("invalid argument type"));
    };
    if r.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("invalid argument type"));
    }
    Ok(r)
}

fn write_back_real(cx: &mut Cx, target: Root<'_>, vals: &[f64]) -> RResult<()> {
    for (i, &v) in vals.iter().enumerate() {
        cx.set_plain_shared::<f64>(target, i, v)?;
    }
    Ok(())
}

// R: stats/src/arima.c:KalmanLike
pub fn kalman_like(
    cx: &mut Cx,
    s: Scope<'_>,
    sy: Root<'_>,
    smod: Root<'_>,
    sup: Root<'_>,
    op: Root<'_>,
    update: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let lop = as_lgl(cx, op) != 0;
    let do_update = as_lgl(cx, update) != 0;
    let mod_o = s.out(cx);
    let mod_r = mod_o.root();
    cx.duplicate(smod, mod_o)?;

    if sy.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("invalid argument type"));
    }
    let sz = require_real_list_elem(cx, s, mod_r, b"Z")?;
    let sa = require_real_list_elem(cx, s, mod_r, b"a")?;
    let sp = require_real_list_elem(cx, s, mod_r, b"P")?;
    let st = require_real_list_elem(cx, s, mod_r, b"T")?;
    let sv = require_real_list_elem(cx, s, mod_r, b"V")?;
    let spn = require_real_list_elem(cx, s, mod_r, b"Pn")?;
    let sh = get_list_element(cx, s, mod_r, b"h");
    let h = match sh {
        Some(r) => as_real(cx, r)?,
        None => NA_REAL,
    };

    let y_fb = fallback_real_arg(cx, sy)?;
    let z_fb = fallback_real_arg(cx, sz)?;
    let mut a = read_real_vec(cx, sa)?;
    let mut p_mat = read_real_vec(cx, sp)?;
    let t_fb = fallback_real_arg(cx, st)?;
    let v_fb = fallback_real_arg(cx, sv)?;
    let mut pnew = read_real_vec(cx, spn)?;
    let up_thresh = as_int(cx, sup)?;

    let y = borrow_real_arg(cx, sy, y_fb.as_deref());
    let z = borrow_real_arg(cx, sz, z_fb.as_deref());
    let t_mat = borrow_real_arg(cx, st, t_fb.as_deref());
    let v_mat = borrow_real_arg(cx, sv, v_fb.as_deref());

    let n = y.len();
    let p = a.len();
    let mut anew = vec![0.0f64; p];
    let mut m_vec = vec![0.0f64; p];
    let mut mm = vec![0.0f64; p * p];

    let mut resid_out = if lop { vec![0.0f64; n] } else { Vec::new() };
    let mut states_out = if lop { vec![0.0f64; n * p] } else { Vec::new() };

    let mut sumlog = 0.0;
    let mut ssq = 0.0;
    let mut nu = 0usize;

    for l in 0..n {
        for i in 0..p {
            let mut tmp = 0.0;
            for k in 0..p {
                tmp += t_mat[i + p * k] * a[k];
            }
            anew[i] = tmp;
        }
        if (l as i32) > up_thresh {
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = 0.0;
                    for k in 0..p {
                        tmp += t_mat[i + p * k] * p_mat[k + p * j];
                    }
                    mm[i + p * j] = tmp;
                }
            }
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = v_mat[i + p * j];
                    for k in 0..p {
                        tmp += mm[i + p * k] * t_mat[j + p * k];
                    }
                    pnew[i + p * j] = tmp;
                }
            }
        }
        if !y[l].is_nan() {
            nu += 1;
            let mut resid0 = y[l];
            for i in 0..p {
                resid0 -= z[i] * anew[i];
            }
            let mut gain = h;
            for i in 0..p {
                let mut tmp = 0.0;
                for j in 0..p {
                    tmp += pnew[i + j * p] * z[j];
                }
                m_vec[i] = tmp;
                gain += z[i] * tmp;
            }
            ssq += resid0 * resid0 / gain;
            if lop {
                resid_out[l] = resid0 / gain.sqrt();
            }
            sumlog += gain.ln();
            for i in 0..p {
                a[i] = anew[i] + m_vec[i] * resid0 / gain;
            }
            for i in 0..p {
                for j in 0..p {
                    p_mat[i + j * p] = pnew[i + j * p] - m_vec[i] * m_vec[j] / gain;
                }
            }
        } else {
            a.copy_from_slice(&anew);
            p_mat.copy_from_slice(&pnew);
            if lop {
                resid_out[l] = NA_REAL;
            }
        }
        if lop {
            for j in 0..p {
                states_out[l + n * j] = a[j];
            }
        }
    }

    if do_update {
        write_back_real(cx, sa, &a)?;
        write_back_real(cx, sp, &p_mat)?;
        write_back_real(cx, spn, &pnew)?;
    }

    let res = alloc_real_root(cx, s, &[ssq / nu as f64, sumlog / nu as f64])?;
    if lop {
        let r_resid = alloc_real_root(cx, s, &resid_out)?;
        let r_states = alloc_real_matrix(cx, s, n, p, &states_out)?;
        let ans = alloc_list_root(cx, s, &[res, r_resid, r_states], Some(&[b"values", b"resid", b"states"]))?;
        if do_update {
            robigo_rtbuiltins::attrib::set_attrib(cx, ans, b"mod", mod_r)?;
        }
        Ok(ans.bind(cx).sexp())
    } else {
        if do_update {
            robigo_rtbuiltins::attrib::set_attrib(cx, res, b"mod", mod_r)?;
        }
        Ok(res.bind(cx).sexp())
    }
}

// R: stats/src/arima.c:KalmanSmooth
pub fn kalman_smooth(cx: &mut Cx, s: Scope<'_>, sy: Root<'_>, smod: Root<'_>, sup: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if sy.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("invalid argument type"));
    }
    let sz = require_real_list_elem(cx, s, smod, b"Z")?;
    let sa = require_real_list_elem(cx, s, smod, b"a")?;
    let sp = require_real_list_elem(cx, s, smod, b"P")?;
    let st = require_real_list_elem(cx, s, smod, b"T")?;
    let sv = require_real_list_elem(cx, s, smod, b"V")?;
    let spn = require_real_list_elem(cx, s, smod, b"Pn")?;
    let sh = get_list_element(cx, s, smod, b"h");
    let h = match sh {
        Some(r) => as_real(cx, r)?,
        None => NA_REAL,
    };

    let y = read_real_vec(cx, sy)?;
    let z = read_real_vec(cx, sz)?;
    let mut a = read_real_vec(cx, sa)?;
    let mut p_mat = read_real_vec(cx, sp)?;
    let t_mat = read_real_vec(cx, st)?;
    let v_mat = read_real_vec(cx, sv)?;
    let mut pnew = read_real_vec(cx, spn)?;
    let up_thresh = as_int(cx, sup)?;

    let n = y.len();
    let p = a.len();
    let mut anew = vec![0.0f64; p];
    let mut m_vec = vec![0.0f64; p];
    let mut mm = vec![0.0f64; p * p];

    let mut at = vec![0.0f64; n * p];
    let mut nt_arr = vec![0.0f64; n * p * p];
    let mut pt = vec![0.0f64; n * p * p];
    let mut gains = vec![0.0f64; n];
    let mut resids = vec![0.0f64; n];
    let mut mt = vec![0.0f64; n * p];
    let mut l_mat = vec![0.0f64; p * p];

    for l in 0..n {
        for i in 0..p {
            let mut tmp = 0.0;
            for k in 0..p {
                tmp += t_mat[i + p * k] * a[k];
            }
            anew[i] = tmp;
        }
        if (l as i32) > up_thresh {
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = 0.0;
                    for k in 0..p {
                        tmp += t_mat[i + p * k] * p_mat[k + p * j];
                    }
                    mm[i + p * j] = tmp;
                }
            }
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = v_mat[i + p * j];
                    for k in 0..p {
                        tmp += mm[i + p * k] * t_mat[j + p * k];
                    }
                    pnew[i + p * j] = tmp;
                }
            }
        }
        for i in 0..p {
            at[l + n * i] = anew[i];
        }
        for i in 0..(p * p) {
            pt[l + n * i] = pnew[i];
        }
        if !y[l].is_nan() {
            let mut resid0 = y[l];
            for i in 0..p {
                resid0 -= z[i] * anew[i];
            }
            let mut gain = h;
            for i in 0..p {
                let mut tmp = 0.0;
                for j in 0..p {
                    tmp += pnew[i + j * p] * z[j];
                }
                mt[l + n * i] = tmp;
                m_vec[i] = tmp;
                gain += z[i] * tmp;
            }
            gains[l] = gain;
            resids[l] = resid0;
            for i in 0..p {
                a[i] = anew[i] + m_vec[i] * resid0 / gain;
            }
            for i in 0..p {
                for j in 0..p {
                    p_mat[i + j * p] = pnew[i + j * p] - m_vec[i] * m_vec[j] / gain;
                }
            }
        } else {
            a.copy_from_slice(&anew);
            for i in 0..p {
                mt[l + n * i] = 0.0;
            }
            p_mat.copy_from_slice(&pnew);
            gains[l] = NA_REAL;
            resids[l] = NA_REAL;
        }
    }

    let mut rt = vec![0.0f64; n * p];
    for l in (0..n).rev() {
        let gn = if !gains[l].is_nan() {
            let g = 1.0 / gains[l];
            for i in 0..p {
                rt[l + n * i] = z[i] * resids[l] * g;
            }
            g
        } else {
            for i in 0..p {
                rt[l + n * i] = 0.0;
            }
            0.0
        };
        for i in 0..p {
            for j in 0..p {
                nt_arr[l + n * i + n * p * j] = z[i] * z[j] * gn;
            }
        }
        if l < n - 1 {
            for i in 0..p {
                for j in 0..p {
                    mm[i + p * j] = (if i == j { 1.0 } else { 0.0 }) - mt[l + n * i] * z[j] * gn;
                }
            }
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = 0.0;
                    for k in 0..p {
                        tmp += t_mat[i + p * k] * mm[k + p * j];
                    }
                    l_mat[i + p * j] = tmp;
                }
            }
            for i in 0..p {
                let mut tmp = 0.0;
                for j in 0..p {
                    tmp += l_mat[j + p * i] * rt[l + 1 + n * j];
                }
                rt[l + n * i] += tmp;
            }
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = 0.0;
                    for k in 0..p {
                        tmp += l_mat[k + p * i] * nt_arr[l + 1 + n * k + n * p * j];
                    }
                    mm[i + p * j] = tmp;
                }
            }
            for i in 0..p {
                for j in 0..p {
                    let mut tmp = 0.0;
                    for k in 0..p {
                        tmp += mm[i + p * k] * l_mat[k + p * j];
                    }
                    nt_arr[l + n * i + n * p * j] += tmp;
                }
            }
        }
        for i in 0..p {
            let mut tmp = 0.0;
            for j in 0..p {
                tmp += pt[l + n * i + n * p * j] * rt[l + n * j];
            }
            at[l + n * i] += tmp;
        }
    }

    for l in 0..n {
        for i in 0..p {
            for j in 0..p {
                let mut tmp = 0.0;
                for k in 0..p {
                    tmp += pt[l + n * i + n * p * k] * nt_arr[l + n * k + n * p * j];
                }
                mm[i + p * j] = tmp;
            }
        }
        for i in 0..p {
            for j in 0..p {
                let mut tmp = pt[l + n * i + n * p * j];
                for k in 0..p {
                    tmp -= mm[i + p * k] * pt[l + n * k + n * p * j];
                }
                nt_arr[l + n * i + n * p * j] = tmp;
            }
        }
    }

    let r_states = alloc_real_matrix(cx, s, n, p, &at)?;
    let r_sn = alloc_real_root(cx, s, &nt_arr)?;
    let res = alloc_list_root(cx, s, &[r_states, r_sn], Some(&[b"smooth", b"var"]))?;
    Ok(res.bind(cx).sexp())
}

// R: stats/src/arima.c:KalmanFore
pub fn kalman_fore(cx: &mut Cx, s: Scope<'_>, nahead: Root<'_>, smod: Root<'_>, update: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let do_update = as_lgl(cx, update) != 0;
    let mod_o = s.out(cx);
    let mod_r = mod_o.root();
    cx.duplicate(smod, mod_o)?;

    let sz = require_real_list_elem(cx, s, mod_r, b"Z")?;
    let sa = require_real_list_elem(cx, s, mod_r, b"a")?;
    let sp = require_real_list_elem(cx, s, mod_r, b"P")?;
    let st = require_real_list_elem(cx, s, mod_r, b"T")?;
    let sv = require_real_list_elem(cx, s, mod_r, b"V")?;
    let sh = get_list_element(cx, s, mod_r, b"h");
    let h = match sh {
        Some(r) => as_real(cx, r)?,
        None => NA_REAL,
    };

    let n = as_int(cx, nahead)?.max(0) as usize;
    let z = read_real_vec(cx, sz)?;
    let mut a = read_real_vec(cx, sa)?;
    let mut p_mat = read_real_vec(cx, sp)?;
    let t_mat = read_real_vec(cx, st)?;
    let v_mat = read_real_vec(cx, sv)?;
    let p = a.len();

    let mut anew = vec![0.0f64; p];
    let mut pnew = vec![0.0f64; p * p];
    let mut mm = vec![0.0f64; p * p];
    let mut forecasts = vec![0.0f64; n];
    let mut se = vec![0.0f64; n];

    for l in 0..n {
        let mut fc = 0.0;
        for i in 0..p {
            let mut tmp = 0.0;
            for k in 0..p {
                tmp += t_mat[i + p * k] * a[k];
            }
            anew[i] = tmp;
            fc += tmp * z[i];
        }
        a.copy_from_slice(&anew);
        forecasts[l] = fc;

        for i in 0..p {
            for j in 0..p {
                let mut tmp = 0.0;
                for k in 0..p {
                    tmp += t_mat[i + p * k] * p_mat[k + p * j];
                }
                mm[i + p * j] = tmp;
            }
        }
        for i in 0..p {
            for j in 0..p {
                let mut tmp = v_mat[i + p * j];
                for k in 0..p {
                    tmp += mm[i + p * k] * t_mat[j + p * k];
                }
                pnew[i + p * j] = tmp;
            }
        }
        let mut tmp = h;
        for i in 0..p {
            for j in 0..p {
                p_mat[i + j * p] = pnew[i + j * p];
                tmp += z[i] * z[j] * p_mat[i + j * p];
            }
        }
        se[l] = tmp;
    }

    if do_update {
        write_back_real(cx, sa, &a)?;
        write_back_real(cx, sp, &p_mat)?;
    }

    let r_fc = alloc_real_root(cx, s, &forecasts)?;
    let r_se = alloc_real_root(cx, s, &se)?;
    let res = alloc_list_root(cx, s, &[r_fc, r_se], Some(&[b"pred", b"var"]))?;
    if do_update {
        robigo_rtbuiltins::attrib::set_attrib(cx, res, b"mod", mod_r)?;
    }
    Ok(res.bind(cx).sexp())
}

// R: stats/src/arima.c:ARIMA_undoPars
pub fn arima_undo_pars(cx: &mut Cx, _s: Scope<'_>, sin: Root<'_>, sarma: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let arma = read_int_vec(cx, sarma)?;
    let mp = arma[0].max(0) as usize;
    let mq = arma[1].max(0) as usize;
    let msp = arma[2].max(0) as usize;
    let inp = read_real_vec(cx, sin)?;
    let mut params = inp.clone();
    if mp > 0 {
        partrans(cx, mp, &inp[..mp], &mut params[..mp])?;
    }
    let v = mp + mq;
    if msp > 0 {
        partrans(cx, msp, &inp[v..v + msp], &mut params[v..v + msp])?;
    }
    alloc_real_vec(cx, &params)
}

// R: stats/src/arima.c:ARIMA_transPars
pub fn arima_trans_pars(cx: &mut Cx, s: Scope<'_>, sin: Root<'_>, sarma: Root<'_>, strans: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let arma = read_int_vec(cx, sarma)?;
    let trans = as_lgl(cx, strans) != 0;
    let mp = arma[0].max(0) as usize;
    let mq = arma[1].max(0) as usize;
    let msp = arma[2].max(0) as usize;
    let msq = arma[3].max(0) as usize;
    let ns = arma[4].max(0) as usize;
    let p = mp + ns * msp;
    let q = mq + ns * msq;

    let inp = read_real_vec(cx, sin)?;
    let params = if trans {
        let n = mp + mq + msp + msq;
        let mut pr = inp[..n].to_vec();
        if mp > 0 {
            partrans(cx, mp, &inp[..mp], &mut pr[..mp])?;
        }
        let v = mp + mq;
        if msp > 0 {
            partrans(cx, msp, &inp[v..v + msp], &mut pr[v..v + msp])?;
        }
        pr
    } else {
        inp
    };

    let mut phi = vec![0.0f64; p];
    let mut theta = vec![0.0f64; q];
    if ns > 0 {
        phi[..mp].copy_from_slice(&params[..mp]);
        theta[..mq].copy_from_slice(&params[mp..mp + mq]);
        for j in 0..msp {
            let sp_j = params[j + mp + mq];
            phi[(j + 1) * ns - 1] += sp_j;
            for i in 0..mp {
                phi[(j + 1) * ns + i] -= params[i] * sp_j;
            }
        }
        for j in 0..msq {
            let sq_j = params[j + mp + mq + msp];
            theta[(j + 1) * ns - 1] += sq_j;
            for i in 0..mq {
                theta[(j + 1) * ns + i] += params[i + mp] * sq_j;
            }
        }
    } else {
        phi[..mp].copy_from_slice(&params[..mp]);
        theta[..mq].copy_from_slice(&params[mp..mp + mq]);
    }

    let r_phi = alloc_real_root(cx, s, &phi)?;
    let r_theta = alloc_real_root(cx, s, &theta)?;
    let res = alloc_list_root(cx, s, &[r_phi, r_theta], None)?;
    Ok(res.bind(cx).sexp())
}

// R: stats/src/arima.c:ARIMA_Invtrans
pub fn arima_invtrans(cx: &mut Cx, _s: Scope<'_>, sin: Root<'_>, sarma: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let arma = read_int_vec(cx, sarma)?;
    let mp = arma[0].max(0) as usize;
    let mq = arma[1].max(0) as usize;
    let msp = arma[2].max(0) as usize;
    let raw = read_real_vec(cx, sin)?;
    let mut new = raw.clone();
    if mp > 0 {
        invpartrans(cx, mp, &raw[..mp], &mut new[..mp])?;
    }
    let v = mp + mq;
    if msp > 0 {
        invpartrans(cx, msp, &raw[v..v + msp], &mut new[v..v + msp])?;
    }
    alloc_real_vec(cx, &new)
}

// R: stats/src/arima.c:ARIMA_Gradtrans
pub fn arima_gradtrans(cx: &mut Cx, s: Scope<'_>, sin: Root<'_>, sarma: Root<'_>) -> RResult<Sexp> {
    const EPS: f64 = 1e-3;
    crate::util::safepoint(cx)?;
    let arma = read_int_vec(cx, sarma)?;
    let mp = arma[0].max(0) as usize;
    let mq = arma[1].max(0) as usize;
    let msp = arma[2].max(0) as usize;
    let raw = read_real_vec(cx, sin)?;
    let n = raw.len();
    let mut a = vec![0.0f64; n * n];
    for i in 0..n {
        a[i + i * n] = 1.0;
    }
    let mut w1 = [0.0f64; 100];
    let mut w2 = [0.0f64; 100];
    let mut w3 = [0.0f64; 100];
    if mp > 0 {
        w1[..mp].copy_from_slice(&raw[..mp]);
        partrans(cx, mp, &w1, &mut w2)?;
        for i in 0..mp {
            w1[i] += EPS;
            partrans(cx, mp, &w1, &mut w3)?;
            for j in 0..mp {
                a[i + j * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    if msp > 0 {
        let v = mp + mq;
        w1[..msp].copy_from_slice(&raw[v..v + msp]);
        partrans(cx, msp, &w1, &mut w2)?;
        for i in 0..msp {
            w1[i] += EPS;
            partrans(cx, msp, &w1, &mut w3)?;
            for j in 0..msp {
                a[i + v + (j + v) * n] = (w3[j] - w2[j]) / EPS;
            }
            w1[i] -= EPS;
        }
    }
    let mat = alloc_real_matrix(cx, s, n, n, &a)?;
    Ok(mat.bind(cx).sexp())
}

#[allow(clippy::too_many_arguments)]
fn arima_like_loop(
    y: &[f64],
    phi: &[f64],
    theta: &[f64],
    delta: &[f64],
    a: &mut [f64],
    p_mat: &mut [f64],
    pnew: &mut [f64],
    anew: &mut [f64],
    m_vec: &mut [f64],
    mm: &mut [f64],
    up_thresh: i32,
    mut rs_resid: Option<&mut [f64]>,
) -> (f64, f64, usize) {
    let n = y.len();
    let rd = a.len();
    let p = phi.len();
    let q = theta.len();
    let d = delta.len();
    let r = rd - d;

    let mut sumlog = 0.0;
    let mut ssq = 0.0;
    let mut nu = 0usize;

    for (l, &yl) in y.iter().enumerate() {
        for i in 0..r {
            let mut tmp = if i < r - 1 { a[i + 1] } else { 0.0 };
            if i < p {
                tmp += phi[i] * a[0];
            }
            anew[i] = tmp;
        }
        if d > 0 {
            anew[(r + 1)..rd].copy_from_slice(&a[r..(rd - 1)]);
            let mut tmp = a[0];
            for i in 0..d {
                tmp += delta[i] * a[r + i];
            }
            anew[r] = tmp;
        }
        if (l as i32) > up_thresh {
            if d == 0 {
                let p0 = p_mat[0];
                for i in 0..r {
                    let vi = if i == 0 {
                        1.0
                    } else if i - 1 < q {
                        theta[i - 1]
                    } else {
                        0.0
                    };
                    let phi_i = if i < p { phi[i] } else { 0.0 };
                    for j in 0..r {
                        let mut tmp = if j == 0 {
                            vi
                        } else if j - 1 < q {
                            vi * theta[j - 1]
                        } else {
                            0.0
                        };
                        if i < p && j < p {
                            tmp += phi_i * phi[j] * p0;
                        }
                        if i < r - 1 && j < r - 1 {
                            tmp += p_mat[i + 1 + r * (j + 1)];
                        }
                        if i < p && j < r - 1 {
                            tmp += phi_i * p_mat[j + 1];
                        }
                        if j < p && i < r - 1 {
                            tmp += phi[j] * p_mat[i + 1];
                        }
                        pnew[i + r * j] = tmp;
                    }
                }
            } else {
                for i in 0..r {
                    for j in 0..rd {
                        let mut tmp = 0.0;
                        if i < p {
                            tmp += phi[i] * p_mat[rd * j];
                        }
                        if i < r - 1 {
                            tmp += p_mat[i + 1 + rd * j];
                        }
                        mm[i + rd * j] = tmp;
                    }
                }
                for j in 0..rd {
                    let mut tmp = p_mat[rd * j];
                    for k in 0..d {
                        tmp += delta[k] * p_mat[r + k + rd * j];
                    }
                    mm[r + rd * j] = tmp;
                }
                for i in 1..d {
                    for j in 0..rd {
                        mm[r + i + rd * j] = p_mat[r + i - 1 + rd * j];
                    }
                }

                for i in 0..r {
                    for j in 0..rd {
                        let mut tmp = 0.0;
                        if i < p {
                            tmp += phi[i] * mm[j];
                        }
                        if i < r - 1 {
                            tmp += mm[rd * (i + 1) + j];
                        }
                        pnew[j + rd * i] = tmp;
                    }
                }
                for j in 0..rd {
                    let mut tmp = mm[j];
                    for k in 0..d {
                        tmp += delta[k] * mm[rd * (r + k) + j];
                    }
                    pnew[rd * r + j] = tmp;
                }
                for i in 1..d {
                    for j in 0..rd {
                        pnew[rd * (r + i) + j] = mm[rd * (r + i - 1) + j];
                    }
                }
                for i in 0..=q {
                    let vi = if i == 0 { 1.0 } else { theta[i - 1] };
                    for j in 0..=q {
                        let vj = if j == 0 { 1.0 } else { theta[j - 1] };
                        pnew[i + rd * j] += vi * vj;
                    }
                }
            }
        }

        if !yl.is_nan() {
            let mut resid = yl - anew[0];
            if d == 0 {
                m_vec[..rd].copy_from_slice(&pnew[..rd]);
                let gain = m_vec[0];
                if gain < 1e4 {
                    nu += 1;
                    ssq += resid * resid / gain;
                    sumlog += gain.ln();
                }
                if let Some(res_out) = rs_resid.as_deref_mut() {
                    res_out[l] = resid / gain.sqrt();
                }
                for i in 0..rd {
                    a[i] = anew[i] + m_vec[i] * resid / gain;
                }
                for j in 0..rd {
                    let mj = m_vec[j];
                    let base = j * rd;
                    for i in 0..rd {
                        p_mat[i + base] = pnew[i + base] - m_vec[i] * mj / gain;
                    }
                }
            } else {
                for i in 0..d {
                    resid -= delta[i] * anew[r + i];
                }
                for i in 0..rd {
                    let mut tmp = pnew[i];
                    for j in 0..d {
                        tmp += pnew[i + (r + j) * rd] * delta[j];
                    }
                    m_vec[i] = tmp;
                }
                let mut gain = m_vec[0];
                for j in 0..d {
                    gain += delta[j] * m_vec[r + j];
                }
                if gain < 1e4 {
                    nu += 1;
                    ssq += resid * resid / gain;
                    sumlog += gain.ln();
                }
                if let Some(res_out) = rs_resid.as_deref_mut() {
                    res_out[l] = resid / gain.sqrt();
                }
                for i in 0..rd {
                    a[i] = anew[i] + m_vec[i] * resid / gain;
                }
                for j in 0..rd {
                    let mj = m_vec[j];
                    let base = j * rd;
                    for i in 0..rd {
                        p_mat[i + base] = pnew[i + base] - m_vec[i] * mj / gain;
                    }
                }
            }
        } else {
            a.copy_from_slice(anew);
            p_mat.copy_from_slice(pnew);
            if let Some(res_out) = rs_resid.as_deref_mut() {
                res_out[l] = NA_REAL;
            }
        }
    }
    let _ = n;
    (ssq, sumlog, nu)
}

// R: stats/src/arima.c:ARIMA_Like
pub fn arima_like(
    cx: &mut Cx,
    s: Scope<'_>,
    sy: Root<'_>,
    smod: Root<'_>,
    sup: Root<'_>,
    give_resid: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let sphi = require_real_list_elem(cx, s, smod, b"phi")?;
    let stheta = require_real_list_elem(cx, s, smod, b"theta")?;
    let sdelta = require_real_list_elem(cx, s, smod, b"Delta")?;
    let sa = require_real_list_elem(cx, s, smod, b"a")?;
    let sp = require_real_list_elem(cx, s, smod, b"P")?;
    let spn = require_real_list_elem(cx, s, smod, b"Pn")?;

    let y_fb = fallback_real_arg(cx, sy)?;
    let phi_fb = fallback_real_arg(cx, sphi)?;
    let theta_fb = fallback_real_arg(cx, stheta)?;
    let delta_fb = fallback_real_arg(cx, sdelta)?;
    let a_fb = fallback_real_arg(cx, sa)?;
    let p_fb = fallback_real_arg(cx, sp)?;
    let pn_fb = fallback_real_arg(cx, spn)?;
    let up_thresh = as_int(cx, sup)?;
    let use_resid = as_lgl(cx, give_resid) == 1;

    let (n, rd, d) = {
        let y = borrow_real_arg(cx, sy, y_fb.as_deref());
        let a_in = borrow_real_arg(cx, sa, a_fb.as_deref());
        let delta = borrow_real_arg(cx, sdelta, delta_fb.as_deref());
        (y.len(), a_in.len(), delta.len())
    };

    const SMALL_RD: usize = 16;
    let mut rs_resid = if use_resid { vec![0.0f64; n] } else { Vec::new() };

    let (ssq, sumlog, nu) = if rd <= SMALL_RD {
        let mut a_buf = [0.0f64; SMALL_RD];
        let mut p_buf = [0.0f64; SMALL_RD * SMALL_RD];
        let mut pn_buf = [0.0f64; SMALL_RD * SMALL_RD];
        let mut anew_buf = [0.0f64; SMALL_RD];
        let mut m_buf = [0.0f64; SMALL_RD];
        let mut mm_buf = [0.0f64; SMALL_RD * SMALL_RD];
        let rd2 = rd * rd;
        let res = {
            let y = borrow_real_arg(cx, sy, y_fb.as_deref());
            let phi = borrow_real_arg(cx, sphi, phi_fb.as_deref());
            let theta = borrow_real_arg(cx, stheta, theta_fb.as_deref());
            let delta = borrow_real_arg(cx, sdelta, delta_fb.as_deref());
            a_buf[..rd].copy_from_slice(&borrow_real_arg(cx, sa, a_fb.as_deref())[..rd]);
            p_buf[..rd2].copy_from_slice(&borrow_real_arg(cx, sp, p_fb.as_deref())[..rd2]);
            pn_buf[..rd2].copy_from_slice(&borrow_real_arg(cx, spn, pn_fb.as_deref())[..rd2]);
            arima_like_loop(
                y,
                phi,
                theta,
                delta,
                &mut a_buf[..rd],
                &mut p_buf[..rd2],
                &mut pn_buf[..rd2],
                &mut anew_buf[..rd],
                &mut m_buf[..rd],
                &mut mm_buf[..rd2],
                up_thresh,
                if use_resid { Some(&mut rs_resid) } else { None },
            )
        };
        // Mutate mod's a, P, Pn in place just like GNU R
        write_back_real(cx, sa, &a_buf[..rd])?;
        write_back_real(cx, sp, &p_buf[..rd2])?;
        write_back_real(cx, spn, &pn_buf[..rd2])?;
        res
    } else {
        let mut a = read_real_vec(cx, sa)?;
        let mut p_mat = read_real_vec(cx, sp)?;
        let mut pnew = read_real_vec(cx, spn)?;
        let mut anew = vec![0.0f64; rd];
        let mut m_vec = vec![0.0f64; rd];
        let mut mm = if d > 0 { vec![0.0f64; rd * rd] } else { Vec::new() };
        let res = {
            let y = borrow_real_arg(cx, sy, y_fb.as_deref());
            let phi = borrow_real_arg(cx, sphi, phi_fb.as_deref());
            let theta = borrow_real_arg(cx, stheta, theta_fb.as_deref());
            let delta = borrow_real_arg(cx, sdelta, delta_fb.as_deref());
            arima_like_loop(
                y,
                phi,
                theta,
                delta,
                &mut a,
                &mut p_mat,
                &mut pnew,
                &mut anew,
                &mut m_vec,
                &mut mm,
                up_thresh,
                if use_resid { Some(&mut rs_resid) } else { None },
            )
        };
        // Mutate mod's a, P, Pn in place just like GNU R
        write_back_real(cx, sa, &a)?;
        write_back_real(cx, sp, &p_mat)?;
        write_back_real(cx, spn, &pnew)?;
        res
    };

    if use_resid {
        let nres = alloc_real_root(cx, s, &[ssq, sumlog, nu as f64])?;
        let r_res = alloc_real_root(cx, s, &rs_resid)?;
        let nil = s.root(cx, cx.nil());
        let res = alloc_list_root(cx, s, &[nres, r_res, nil], None)?;
        Ok(res.bind(cx).sexp())
    } else {
        alloc_real_vec(cx, &[ssq, sumlog, nu as f64])
    }
}

// R: stats/src/arima.c:ARIMA_CSS
#[allow(clippy::too_many_arguments)]
pub fn arima_css(
    cx: &mut Cx,
    s: Scope<'_>,
    sy: Root<'_>,
    sarma: Root<'_>,
    sphi: Root<'_>,
    stheta: Root<'_>,
    sncond: Root<'_>,
    give_resid: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let arma = read_int_vec(cx, sarma)?;
    let phi_fb = fallback_real_arg(cx, sphi)?;
    let theta_fb = fallback_real_arg(cx, stheta)?;
    let ncond = as_int(cx, sncond)?.max(0) as usize;
    let use_resid = as_lgl(cx, give_resid) == 1;

    let needs_diff = arma[5] > 0 || arma[6] > 0;
    let mut w_owned = if needs_diff { Some(read_real_vec(cx, sy)?) } else { fallback_real_arg(cx, sy)? };
    if needs_diff {
        let w = w_owned.as_mut().unwrap();
        let n = w.len();
        for _ in 0..arma[5] {
            for l in (1..n).rev() {
                w[l] -= w[l - 1];
            }
        }
        let ns = arma[4].max(0) as usize;
        for _ in 0..arma[6] {
            for l in (ns..n).rev() {
                w[l] -= w[l - ns];
            }
        }
    }

    let (ssq, nu, resid_opt) = {
        let w = borrow_real_arg(cx, sy, w_owned.as_deref());
        let phi = borrow_real_arg(cx, sphi, phi_fb.as_deref());
        let theta = borrow_real_arg(cx, stheta, theta_fb.as_deref());
        let n = w.len();
        let p = phi.len();
        let q = theta.len();
        let mut nu = 0usize;
        let mut ssq = 0.0;
        if !use_resid && q <= 32 {
            let mut ring = [0.0f64; 32];
            for l in ncond..n {
                let mut tmp = w[l];
                for j in 0..p {
                    tmp -= phi[j] * w[l - j - 1];
                }
                for j in 0..(l - ncond).min(q) {
                    tmp -= theta[j] * ring[(l - j - 1) & 31];
                }
                ring[l & 31] = tmp;
                if !tmp.is_nan() {
                    nu += 1;
                    ssq += tmp * tmp;
                }
            }
            (ssq, nu, None)
        } else {
            let mut resid = vec![0.0f64; n];
            for l in ncond..n {
                let mut tmp = w[l];
                for j in 0..p {
                    tmp -= phi[j] * w[l - j - 1];
                }
                for j in 0..(l - ncond).min(q) {
                    tmp -= theta[j] * resid[l - j - 1];
                }
                resid[l] = tmp;
                if !tmp.is_nan() {
                    nu += 1;
                    ssq += tmp * tmp;
                }
            }
            (ssq, nu, if use_resid { Some(resid) } else { None })
        }
    };

    if let Some(resid) = resid_opt {
        let r_val = alloc_real_root(cx, s, &[ssq / nu as f64])?;
        let r_res = alloc_real_root(cx, s, &resid)?;
        let res = alloc_list_root(cx, s, &[r_val, r_res], None)?;
        Ok(res.bind(cx).sexp())
    } else {
        alloc_real_vec(cx, &[ssq / nu as f64])
    }
}

// R: stats/src/arima.c:TSconv
pub fn ts_conv(cx: &mut Cx, s: Scope<'_>, sa: Root<'_>, sb: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let ra = coerce_real_vec(cx, s, sa)?;
    let rb = coerce_real_vec(cx, s, sb)?;
    let na = ra.len();
    let nb = rb.len();
    let nab = (na + nb).saturating_sub(1);
    let mut rab = vec![0.0f64; nab];
    for i in 0..na {
        for j in 0..nb {
            rab[i + j] += ra[i] * rb[j];
        }
    }
    alloc_real_vec(cx, &rab)
}

// R: stats/src/arima.c:getQ0bis
pub fn get_q0_bis(cx: &mut Cx, s: Scope<'_>, sphi: Root<'_>, stheta: Root<'_>, stol: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let phi = read_real_vec(cx, sphi)?;
    let theta = read_real_vec(cx, stheta)?;
    let p = phi.len();
    let q = theta.len();
    let r = p.max(q + 1);
    let mut p_mat = vec![0.0f64; r * r];

    let mut ttheta = vec![0.0f64; q + 1];
    ttheta[0] = 1.0;
    ttheta[1..].copy_from_slice(&theta);

    if p > 0 {
        let r2 = (p + q).max(p + 1);
        let mut gam = vec![0.0f64; r2 * r2];
        let mut g = vec![0.0f64; r2];
        let mut tphi = vec![0.0f64; p + 1];
        tphi[0] = 1.0;
        for i in 1..=p {
            tphi[i] = -phi[i - 1];
        }
        for j in 0..r2 {
            for i in j..r2 {
                if i - j < p + 1 {
                    gam[j * r2 + i] += tphi[i - j];
                } else {
                    break;
                }
            }
        }
        for i in 0..r2 {
            for j in 1..r2 {
                if i + j < p + 1 {
                    gam[j * r2 + i] += tphi[i + j];
                } else {
                    break;
                }
            }
        }
        g[0] = 1.0;

        let sgam = alloc_real_matrix(cx, s, r2, r2, &gam)?;
        let sg = alloc_real_root(cx, s, &g)?;
        let solve_sym = install_root(cx, s, b"solve.default")?;
        let call_root = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let c4 = cx.cons(stol.bind(cx), cx.nil())?;
                let c3 = cx.cons(sg.bind(cx), c4)?;
                let c2 = cx.cons(sgam.bind(cx), c3)?;
                cx.lcons(solve_sym.bind(cx), c2)
            })
        })?;
        let base_env = s.root(cx, cx.base_env());
        let su_o = s.out(cx);
        let su_r = su_o.root();
        cx.eval(call_root, base_env, su_o)?;
        let u = read_real_vec(cx, su_r)?;

        for i in 0..r {
            for j in i..r {
                for k in 0..p.saturating_sub(i) {
                    for l in k..(k + q + 1) {
                        for m in 0..p.saturating_sub(j) {
                            for n_idx in m..(m + q + 1) {
                                let d_ln = l.abs_diff(n_idx);
                                p_mat[r * i + j] +=
                                    phi[i + k] * phi[j + m] * ttheta[l - k] * ttheta[n_idx - m] * u[d_ln];
                            }
                        }
                    }
                }
            }
        }

        let mut rrz = vec![0.0f64; q];
        for i in 0..q {
            rrz[i] = ttheta[i];
            let j_start = i.saturating_sub(p);
            for j in j_start..i {
                rrz[i] -= rrz[j] * tphi[i - j];
            }
        }
        for i in 0..r {
            for j in i..r {
                for k in 0..p.saturating_sub(i) {
                    for l in (k + 1)..(q + 1).saturating_sub(j) {
                        p_mat[r * i + j] += phi[i + k] * ttheta[j + l] * rrz[l - k - 1];
                    }
                }
                for k in 0..p.saturating_sub(j) {
                    for l in (k + 1)..(q + 1).saturating_sub(i) {
                        p_mat[r * i + j] += phi[j + k] * ttheta[i + l] * rrz[l - k - 1];
                    }
                }
            }
        }
    }

    for i in 0..r {
        for j in i..r {
            for k in 0..(q + 1).saturating_sub(j) {
                p_mat[r * i + j] += ttheta[i + k] * ttheta[j + k];
            }
        }
    }
    for i in 0..r {
        for j in (i + 1)..r {
            p_mat[r * j + i] = p_mat[r * i + j];
        }
    }

    let mat = alloc_real_matrix(cx, s, r, r, &p_mat)?;
    Ok(mat.bind(cx).sexp())
}

// R: stats/src/arima.c:getQ0
pub fn get_q0(cx: &mut Cx, s: Scope<'_>, sphi: Root<'_>, stheta: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let phi = read_real_vec(cx, sphi)?;
    let theta = read_real_vec(cx, stheta)?;
    let p = phi.len();
    let q = theta.len();
    let r = p.max(q + 1);
    if r > 350 {
        return Err(cx.error("maximum supported lag is 350"));
    }
    let np = r * (r + 1) / 2;
    let nrbar = np * np.saturating_sub(1) / 2;

    let mut v_mat = vec![0.0f64; np];
    let mut ind = 0usize;
    for j in 0..r {
        let vj = if j == 0 {
            1.0
        } else if j - 1 < q {
            theta[j - 1]
        } else {
            0.0
        };
        for i in j..r {
            let vi = if i == 0 {
                1.0
            } else if i - 1 < q {
                theta[i - 1]
            } else {
                0.0
            };
            v_mat[ind] = vi * vj;
            ind += 1;
        }
    }

    let mut p_mat = vec![0.0f64; r * r];
    if r == 1 {
        p_mat[0] = if p == 0 { 1.0 } else { 1.0 / (1.0 - phi[0] * phi[0]) };
        let mat = alloc_real_matrix(cx, s, r, r, &p_mat)?;
        return Ok(mat.bind(cx).sexp());
    }

    if p > 0 {
        let mut xnext = vec![0.0f64; np];
        let mut xrow = vec![0.0f64; np];
        let mut rbar = vec![0.0f64; nrbar];
        let mut thetab = vec![0.0f64; np];

        let mut ind = 0usize;
        let mut ind1: isize = -1;
        let npr = np - r;
        let npr1 = npr + 1;
        let mut indj = npr;
        let mut ind2 = npr - 1;
        for j in 0..r {
            let phij = if j < p { phi[j] } else { 0.0 };
            xnext[indj] = 0.0;
            indj += 1;
            let mut indi = npr1 + j;
            for i in j..r {
                let ynext = v_mat[ind];
                ind += 1;
                let phii = if i < p { phi[i] } else { 0.0 };
                if j != r - 1 {
                    xnext[indj] = -phii;
                    if i != r - 1 {
                        xnext[indi] -= phij;
                        ind1 += 1;
                        xnext[ind1 as usize] = -1.0;
                    }
                }
                xnext[npr] = -phii * phij;
                ind2 += 1;
                if ind2 >= np {
                    ind2 = 0;
                }
                xnext[ind2] += 1.0;
                inclu2(np, &xnext, &mut xrow, ynext, &mut p_mat, &mut rbar, &mut thetab);
                xnext[ind2] = 0.0;
                if i != r - 1 {
                    xnext[indi] = 0.0;
                    indi += 1;
                    xnext[ind1 as usize] = 0.0;
                }
            }
        }

        let mut ithisr = nrbar as isize - 1;
        let mut im = np as isize - 1;
        for i in 0..np {
            let mut bi = thetab[im as usize];
            let mut jm = np as isize - 1;
            for _ in 0..i {
                bi -= rbar[ithisr as usize] * p_mat[jm as usize];
                ithisr -= 1;
                jm -= 1;
            }
            p_mat[im as usize] = bi;
            im -= 1;
        }

        xnext[..r].copy_from_slice(&p_mat[npr..npr + r]);
        for i in 0..npr {
            p_mat[np - 1 - i] = p_mat[npr - 1 - i];
        }
        p_mat[..r].copy_from_slice(&xnext[..r]);
    } else {
        let mut indn = np;
        let mut ind = np;
        for i in 0..r {
            for j in 0..=i {
                ind -= 1;
                p_mat[ind] = v_mat[ind];
                if j != 0 {
                    indn -= 1;
                    p_mat[ind] += p_mat[indn];
                }
            }
        }
    }

    let mut ind = np;
    for i in (1..r).rev() {
        for j in (i..r).rev() {
            ind -= 1;
            p_mat[r * i + j] = p_mat[ind];
        }
    }
    for i in 0..(r - 1) {
        for j in (i + 1)..r {
            p_mat[i + r * j] = p_mat[j + r * i];
        }
    }

    let mat = alloc_real_matrix(cx, s, r, r, &p_mat)?;
    Ok(mat.bind(cx).sexp())
}
