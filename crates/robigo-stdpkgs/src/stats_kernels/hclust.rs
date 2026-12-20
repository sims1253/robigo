//! Pure-Rust port of GNU R 4.6.2's `src/library/stats/src/hclust.f`.
//!
//! Hierarchical clustering (`hclust`, all 8 agglomeration methods 1..=8) and
//! dendrogram merge/order conversion (`hcass2`).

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
#[cold]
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
        dmin = INF;
        for k in 1..=n {
            if flag[k - 1] && k != i2 {
                let ind1 = if i2 < k { ioffst0(n, i2, k) } else { ioffst0(n, k, i2) };
                let ind2 = if j2 < k { ioffst0(n, j2, k) } else { ioffst0(n, k, j2) };
                let d12 = diss[ioffst0(n, i2, j2)];

                if is_ward {
                    diss[ind1] = (membr[i2 - 1] + membr[k - 1]) * diss[ind1]
                        + (membr[j2 - 1] + membr[k - 1]) * diss[ind2]
                        - membr[k - 1] * d12;
                    diss[ind1] /= membr[i2 - 1] + membr[j2 - 1] + membr[k - 1];
                } else if iopt == 2 {
                    diss[ind1] = diss[ind1].min(diss[ind2]);
                } else if iopt == 3 {
                    diss[ind1] = diss[ind1].max(diss[ind2]);
                } else if iopt == 4 {
                    diss[ind1] =
                        (membr[i2 - 1] * diss[ind1] + membr[j2 - 1] * diss[ind2]) / (membr[i2 - 1] + membr[j2 - 1]);
                } else if iopt == 5 {
                    diss[ind1] = (diss[ind1] + diss[ind2]) / 2.0;
                } else if iopt == 6 {
                    diss[ind1] = ((diss[ind1] + diss[ind2]) - d12 / 2.0) / 2.0;
                } else if iopt == 7 {
                    let denom = membr[i2 - 1] + membr[j2 - 1];
                    diss[ind1] = (membr[i2 - 1] * diss[ind1] + membr[j2 - 1] * diss[ind2]
                        - membr[i2 - 1] * membr[j2 - 1] * d12 / denom)
                        / denom;
                }

                if i2 < k {
                    if diss[ind1] < dmin {
                        dmin = diss[ind1];
                        jj = k;
                    }
                } else if diss[ind1] < disnn[k - 1] {
                    disnn[k - 1] = diss[ind1];
                    nn[k - 1] = i2 as i32;
                }
            }
        }
        membr[i2 - 1] += membr[j2 - 1];
        disnn[i2 - 1] = dmin;
        nn[i2 - 1] = jj as i32;

        // Update list of NNs insofar as this is required.
        for i in 1..n {
            if flag[i - 1] && (nn[i - 1] == i2 as i32 || nn[i - 1] == j2 as i32) {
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
/// `(iia, iib)` and dendrogram leaf order `iorder` (`hclust.f:HCASS2`).
// R: hclust.f:HCASS2
#[cold]
pub fn hcass2(n: usize, ia: &[i32], ib: &[i32], iorder: &mut [i32], iia: &mut [i32], iib: &mut [i32]) {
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
