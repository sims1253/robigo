/// Map 1-based row `i` and column `j` (`i < j`) of the upper-triangular
/// dissimilarity matrix onto a 0-based index into `diss`.
// R: hclust.f:IOFFST
#[inline]
fn ioffst0(n: usize, i: usize, j: usize) -> usize {
    // 1-based: j + (i - 1) * n - i * (i + 1) / 2
    // 0-based: subtract 1
    let n8 = n as u64;
    let i8 = i as u64;
    let j8 = j as u64;
    (j8 + (i8 - 1) * n8 - (i8 * (i8 + 1)) / 2 - 1) as usize
}

/// Hierarchical clustering (`hclust.f:HCLUST`).
///
/// - `n`: number of points being clustered (`>= 2`).
/// - `len`: length of `diss`, `n * (n - 1) / 2`.
/// - `iopt`: agglomeration method (`1` = ward.D, `2` = single, `3` = complete,
///   `4` = average, `5` = mcquitty, `6` = median, `7` = centroid, `8` = ward.D2).
/// - `ia`, `ib`, `crit`: agglomeration history (length `>= n`, first `n - 1`
///   entries populated; 1-based cluster indices).
/// - `membr`: cluster cardinalities (length `>= n`; caller initializes, usually
///   to `1.0`).
/// - `nn`, `disnn`: scratch vectors of length `>= n`.
/// - `diss`: lower-triangle dissimilarities of length `>= len` (modified in
///   place).
// R: hclust.f:HCLUST
#[allow(clippy::too_many_arguments)]
pub fn hclust(
    n: usize,
    len: usize,
    iopt: i32,
    ia: &mut [i32],
    ib: &mut [i32],
    crit: &mut [f64],
    membr: &mut [f64],
    nn: &mut [i32],
    disnn: &mut [f64],
    diss: &mut [f64],
) {
    if n < 2 {
        return;
    }
    const INF: f64 = 1.0e300;
    let mut flag = vec![true; n];
    let mut im: usize = 0;
    let mut jj: usize = 0;
    let mut jm: usize = 0;
    let mut ncl = n;

    if iopt == 8 {
        // Ward "D2" uses squared distances
        for d in diss.iter_mut().take(len) {
            *d *= *d;
        }
    }

    // Create initial list of nearest neighbours to the right of I.
    for i in 1..n {
        let mut dmin = INF;
        for j in (i + 1)..=n {
            let ind = ioffst0(n, i, j);
            if dmin > diss[ind] {
                dmin = diss[ind];
                jm = j;
            }
        }
        nn[i - 1] = jm as i32;
        disnn[i - 1] = dmin;
    }

    let is_ward = iopt == 1 || iopt == 8;

    loop {
        // Determine least dissimilarity using list of NNs.
        let mut dmin = INF;
        for i in 1..n {
            if flag[i - 1] && disnn[i - 1] < dmin {
                dmin = disnn[i - 1];
                im = i;
                jm = nn[i - 1] as usize;
            }
        }
        ncl -= 1;

        // Carry out agglomeration.
        let i2 = im.min(jm);
        let j2 = im.max(jm);
        let step = n - ncl; // 1..=n-1
        ia[step - 1] = i2 as i32;
        ib[step - 1] = j2 as i32;
        if iopt == 8 {
            dmin = dmin.sqrt();
        }
        crit[step - 1] = dmin;
        flag[j2 - 1] = false;

        // Update dissimilarities from new cluster.
        let d12 = diss[ioffst0(n, i2, j2)];
        let mi = membr[i2 - 1];
        let mj = membr[j2 - 1];
        let mij = mi + mj;
        dmin = INF;
        for k in 1..=n {
            if flag[k - 1] && k != i2 {
                let ind1 = if i2 < k { ioffst0(n, i2, k) } else { ioffst0(n, k, i2) };
                let ind2 = if j2 < k { ioffst0(n, j2, k) } else { ioffst0(n, k, j2) };
                let d1 = diss[ind1];
                let d2 = diss[ind2];

                let new_d = if is_ward {
                    let mk = membr[k - 1];
                    ((mi + mk) * d1 + (mj + mk) * d2 - mk * d12) / (mij + mk)
                } else if iopt == 2 {
                    d1.min(d2)
                } else if iopt == 3 {
                    d1.max(d2)
                } else if iopt == 4 {
                    (mi * d1 + mj * d2) / mij
                } else if iopt == 5 {
                    (d1 + d2) / 2.0
                } else if iopt == 6 {
                    ((d1 + d2) - d12 / 2.0) / 2.0
                } else if iopt == 7 {
                    (mi * d1 + mj * d2 - mi * mj * d12 / mij) / mij
                } else {
                    d1
                };
                diss[ind1] = new_d;

                if i2 < k {
                    if new_d < dmin {
                        dmin = new_d;
                        jj = k;
                    }
                } else if new_d < disnn[k - 1] {
                    disnn[k - 1] = new_d;
                    nn[k - 1] = i2 as i32;
                }
            }
        }
        membr[i2 - 1] = mij;
        disnn[i2 - 1] = dmin;
        nn[i2 - 1] = jj as i32;

        // Update list of NNs insofar as this is required.
        let i2_i32 = i2 as i32;
        let j2_i32 = j2 as i32;
        for i in 1..n {
            if flag[i - 1] && (nn[i - 1] == i2_i32 || nn[i - 1] == j2_i32) {
                let mut dmin_i = INF;
                for j in (i + 1)..=n {
                    if flag[j - 1] {
                        let ind = ioffst0(n, i, j);
                        if diss[ind] < dmin_i {
                            dmin_i = diss[ind];
                            jj = j;
                        }
                    }
                }
                nn[i - 1] = jj as i32;
                disnn[i - 1] = dmin_i;
            }
        }

        if ncl <= 1 {
            break;
        }
    }
}

/// Convert raw agglomeration sequence `(ia, ib)` into R's `hclust$merge`
/// `(iia, iib)` (negative entries are leaves) and dendrogram leaf order
/// `iorder` (`hclust.f:HCASS2`). All indices are 1-based.
// R: hclust.f:HCASS2
pub fn hcass2(n: usize, ia: &[i32], ib: &[i32], iorder: &mut [i32], iia: &mut [i32], iib: &mut [i32]) {
    if n < 2 {
        if n == 1 {
            iorder[0] = 1;
        }
        return;
    }

    // O(N) cluster-representative tracking: `last_merge[r]` stores the latest
    // 1-based merge step whose representative `min(ia, ib)` was `r`, or `-r`
    // if `r` is still an unmerged leaf.
    let mut last_merge = vec![0i32; n + 1];
    for r in 1..=n {
        last_merge[r] = -(r as i32);
    }

    for step in 0..(n - 1) {
        let a = ia[step];
        let b = ib[step];
        let mut ma = if a >= 1 && (a as usize) <= n { last_merge[a as usize] } else { -a };
        let mut mb = if b >= 1 && (b as usize) <= n { last_merge[b as usize] } else { -b };

        if ma > 0 && mb < 0 {
            std::mem::swap(&mut ma, &mut mb);
        }
        if ma > 0 && mb > 0 && ma > mb {
            std::mem::swap(&mut ma, &mut mb);
        }
        iia[step] = ma;
        iib[step] = mb;

        let k = a.min(b);
        if k >= 1 && (k as usize) <= n {
            last_merge[k as usize] = (step + 1) as i32;
        }
    }
    iia[n - 1] = ia[n - 1];
    iib[n - 1] = ib[n - 1];

    // O(N) iterative left-to-right DFS of the merge tree rooted at merge `n - 1`,
    // matching `HCASS2`'s in-place replacement of each internal node `i` by
    // `(iia[i - 1], iib[i - 1])` followed by negating leaves.
    let mut stack = Vec::with_capacity(n);
    stack.push(iib[n - 2]);
    stack.push(iia[n - 2]);
    let mut out = 0usize;
    while let Some(node) = stack.pop() {
        if node < 0 {
            if out < n {
                iorder[out] = -node;
                out += 1;
            }
        } else {
            let idx = (node - 1) as usize;
            stack.push(iib[idx]);
            stack.push(iia[idx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{hcass2, hclust};

    fn hcass2_ref(n: usize, ia: &[i32], ib: &[i32], iorder: &mut [i32], iia: &mut [i32], iib: &mut [i32]) {
        if n < 2 {
            if n == 1 {
                iorder[0] = 1;
            }
            return;
        }
        iia[..n].copy_from_slice(&ia[..n]);
        iib[..n].copy_from_slice(&ib[..n]);
        for i in 1..=(n.saturating_sub(2)) {
            let k = ia[i - 1].min(ib[i - 1]);
            for j in (i + 1)..=(n - 1) {
                if ia[j - 1] == k {
                    iia[j - 1] = -(i as i32);
                }
                if ib[j - 1] == k {
                    iib[j - 1] = -(i as i32);
                }
            }
        }
        for i in 0..(n - 1) {
            iia[i] = -iia[i];
            iib[i] = -iib[i];
        }
        for i in 0..(n - 1) {
            if iia[i] > 0 && iib[i] < 0 {
                std::mem::swap(&mut iia[i], &mut iib[i]);
            }
            if iia[i] > 0 && iib[i] > 0 {
                let k1 = iia[i].min(iib[i]);
                let k2 = iia[i].max(iib[i]);
                iia[i] = k1;
                iib[i] = k2;
            }
        }
        iorder[0] = iia[n - 2];
        iorder[1] = iib[n - 2];
        let mut loc: usize = 2;
        for i in (1..=(n.saturating_sub(2))).rev() {
            let cur_loc = loc;
            for j in 1..=cur_loc {
                if iorder[j - 1] == i as i32 {
                    iorder[j - 1] = iia[i - 1];
                    if j == cur_loc {
                        loc += 1;
                        iorder[loc - 1] = iib[i - 1];
                    } else {
                        loc += 1;
                        for k in ((j + 2)..=loc).rev() {
                            iorder[k - 1] = iorder[k - 2];
                        }
                        iorder[j] = iib[i - 1];
                    }
                    break;
                }
            }
        }
        for v in iorder.iter_mut().take(n) {
            *v = -*v;
        }
    }

    #[test]
    fn hcass2_linear_matches_reference_for_all_methods() {
        for &n in &[1usize, 2, 3, 12, 80] {
            let len = n * n.saturating_sub(1) / 2;
            for iopt in 1..=8 {
                let mut diss: Vec<f64> =
                    (0..len).map(|k| ((k * 37 + iopt as usize * 11 + 5) % 97) as f64 / 19.0 + 0.1).collect();
                let mut ia = vec![0i32; n];
                let mut ib = vec![0i32; n];
                let mut crit = vec![0.0; n];
                let mut membr = vec![1.0; n];
                let mut nn = vec![0i32; n];
                let mut disnn = vec![0.0; n];
                hclust(n, len, iopt, &mut ia, &mut ib, &mut crit, &mut membr, &mut nn, &mut disnn, &mut diss);

                let (mut o1, mut a1, mut b1) = (vec![0i32; n], vec![0i32; n], vec![0i32; n]);
                let (mut o2, mut a2, mut b2) = (vec![0i32; n], vec![0i32; n], vec![0i32; n]);
                hcass2(n, &ia, &ib, &mut o1, &mut a1, &mut b1);
                hcass2_ref(n, &ia, &ib, &mut o2, &mut a2, &mut b2);
                assert_eq!(a1, a2, "iia mismatch n={n} iopt={iopt}");
                assert_eq!(b1, b2, "iib mismatch n={n} iopt={iopt}");
                assert_eq!(o1, o2, "iorder mismatch n={n} iopt={iopt}");
            }
        }
    }
}
