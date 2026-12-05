//! Pure-Rust port of GNU R 4.6.2 `src/main/sort.c` and `src/main/qsort.c`:
//! `R_isort`, `R_rsort`, `R_csort`, `rsort_with_index`, `revsort`, `Rf_revsort`,
//! `iPsort`, `Rf_iPsort`, `rPsort`, `Rf_rPsort`, `cPsort`, `Rf_cPsort`,
//! `R_qsort`, `R_qsort_int`, `R_qsort_I`, `R_qsort_int_I`.
//!
//! All of these are pure in-place array operations (no R heap allocation, no exit).

use robigo_heap::Rcomplex;
use std::ffi::c_int;

// R: sort.c:icmp
fn icmp(x: i32, y: i32, nalast: bool) -> i32 {
    let (na_x, na_y) = (x == i32::MIN, y == i32::MIN);
    if na_x && na_y {
        return 0;
    }
    if na_x {
        return if nalast { 1 } else { -1 };
    }
    if na_y {
        return if nalast { -1 } else { 1 };
    }
    (x > y) as i32 - (x < y) as i32
}

// R: sort.c:rcmp
fn rcmp(x: f64, y: f64, nalast: bool) -> i32 {
    let (na_x, na_y) = (x.is_nan(), y.is_nan());
    if na_x && na_y {
        return 0;
    }
    if na_x {
        return if nalast { 1 } else { -1 };
    }
    if na_y {
        return if nalast { -1 } else { 1 };
    }
    (x > y) as i32 - (x < y) as i32
}

// R: sort.c:ccmp
fn ccmp(x: Rcomplex, y: Rcomplex, nalast: bool) -> i32 {
    let (na_x, na_y) = (x.r.is_nan(), y.r.is_nan());
    if na_x && na_y {
        return 0;
    }
    if na_x {
        return if nalast { 1 } else { -1 };
    }
    if na_y {
        return if nalast { -1 } else { 1 };
    }
    if x.r < y.r {
        return -1;
    }
    if x.r > y.r {
        return 1;
    }
    let (na_x, na_y) = (x.i.is_nan(), y.i.is_nan());
    if na_x && na_y {
        return 0;
    }
    if na_x {
        return if nalast { 1 } else { -1 };
    }
    if na_y {
        return if nalast { -1 } else { 1 };
    }
    (x.i > y.i) as i32 - (x.i < y.i) as i32
}

// R: sort.c:sort_body (Shell sort, NAs last)
fn shell_sort<T: Copy>(x: &mut [T], cmp: fn(T, T, bool) -> i32) {
    let n = x.len();
    let mut h = 1;
    while h <= n / 9 {
        h = 3 * h + 1;
    }
    while h > 0 {
        for i in h..n {
            let v = x[i];
            let mut j = i;
            while j >= h && cmp(x[j - h], v, true) > 0 {
                x[j] = x[j - h];
                j -= h;
            }
            x[j] = v;
        }
        h /= 3;
    }
}

unsafe fn slice_mut<'a, T>(x: *mut T, n: c_int) -> &'a mut [T] {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    if n <= 0 || x.is_null() { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(x, n as usize) } }
}

/// `R_isort` (`sort.c`).
// R: sort.c:R_isort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_isort(x: *mut c_int, n: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    shell_sort(unsafe { slice_mut(x, n) }, icmp);
}

/// `R_rsort` (`sort.c`).
// R: sort.c:R_rsort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_rsort(x: *mut f64, n: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    shell_sort(unsafe { slice_mut(x, n) }, rcmp);
}

/// `R_csort` (`sort.c`).
// R: sort.c:R_csort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_csort(x: *mut Rcomplex, n: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    shell_sort(unsafe { slice_mut(x, n) }, ccmp);
}

/// `rsort_with_index` (`sort.c`).
// R: sort.c:rsort_with_index
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rsort_with_index(x: *mut f64, indx: *mut c_int, n: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    let (x, ix) = unsafe { (slice_mut(x, n), slice_mut(indx, n)) };
    let n = x.len();
    let mut h = 1;
    while h <= n / 9 {
        h = 3 * h + 1;
    }
    while h > 0 {
        for i in h..n {
            let (v, iv) = (x[i], ix[i]);
            let mut j = i;
            while j >= h && rcmp(x[j - h], v, true) > 0 {
                x[j] = x[j - h];
                ix[j] = ix[j - h];
                j -= h;
            }
            x[j] = v;
            ix[j] = iv;
        }
        h /= 3;
    }
}

/// `Rf_revsort` (`R_ext/Utils.h` remapping of `revsort`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_revsort(a: *mut f64, ib: *mut c_int, n: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { revsort(a, ib, n) };
}

/// `revsort`: heapsort into descending order, permuting `ib` alongside (`sort.c`).
// R: sort.c:revsort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn revsort(a: *mut f64, ib: *mut c_int, n: c_int) {
    if n <= 1 {
        return;
    }
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe {
        let a = a.sub(1);
        let ib = ib.sub(1);
        let mut l = ((n >> 1) + 1) as isize;
        let mut ir = n as isize;
        loop {
            let (ra, ii);
            if l > 1 {
                l -= 1;
                ra = *a.offset(l);
                ii = *ib.offset(l);
            } else {
                ra = *a.offset(ir);
                ii = *ib.offset(ir);
                *a.offset(ir) = *a.offset(1);
                *ib.offset(ir) = *ib.offset(1);
                ir -= 1;
                if ir == 1 {
                    *a.offset(1) = ra;
                    *ib.offset(1) = ii;
                    return;
                }
            }
            let mut i = l;
            let mut j = l << 1;
            while j <= ir {
                if j < ir && *a.offset(j) > *a.offset(j + 1) {
                    j += 1;
                }
                if ra > *a.offset(j) {
                    *a.offset(i) = *a.offset(j);
                    *ib.offset(i) = *ib.offset(j);
                    i = j;
                    j += i;
                } else {
                    j = ir + 1;
                }
            }
            *a.offset(i) = ra;
            *ib.offset(i) = ii;
        }
    }
}

// R: sort.c:psort_body
fn psort<T: Copy>(x: &mut [T], k: usize, cmp: fn(T, T, bool) -> i32) {
    if x.is_empty() || k >= x.len() {
        return;
    }
    let (mut l, mut r) = (0isize, x.len() as isize - 1);
    let k = k as isize;
    while l < r {
        let v = x[k as usize];
        let (mut i, mut j) = (l, r);
        while i <= j {
            while cmp(x[i as usize], v, true) < 0 {
                i += 1;
            }
            while cmp(v, x[j as usize], true) < 0 {
                j -= 1;
            }
            if i <= j {
                x.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
            }
        }
        if j < k {
            l = i;
        }
        if k < i {
            r = j;
        }
    }
}

/// `iPsort` (`sort.c`).
// R: sort.c:iPsort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iPsort(x: *mut c_int, n: c_int, k: c_int) {
    if k >= 0 {
        // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
        psort(unsafe { slice_mut(x, n) }, k as usize, icmp);
    }
}

/// `Rf_iPsort` (`sort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_iPsort(x: *mut c_int, n: c_int, k: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { iPsort(x, n, k) };
}

/// `rPsort` (`sort.c`).
// R: sort.c:rPsort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rPsort(x: *mut f64, n: c_int, k: c_int) {
    if k >= 0 {
        // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
        psort(unsafe { slice_mut(x, n) }, k as usize, rcmp);
    }
}

/// `Rf_rPsort` (`sort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_rPsort(x: *mut f64, n: c_int, k: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { rPsort(x, n, k) };
}

/// `cPsort` (`sort.c`).
// R: sort.c:cPsort
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cPsort(x: *mut Rcomplex, n: c_int, k: c_int) {
    if k >= 0 {
        // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
        psort(unsafe { slice_mut(x, n) }, k as usize, ccmp);
    }
}

/// `Rf_cPsort` (`sort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_cPsort(x: *mut Rcomplex, n: c_int, k: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { cPsort(x, n, k) };
}

// R: qsort.c / qsort-body.c (Singleton's CACM #347 quicksort, 1-indexed i..=j)
unsafe fn qsort_body<T: Copy + PartialOrd>(v: *mut T, idx: *mut c_int, mut i: isize, mut j: isize) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe {
        let mut il = [0isize; 40];
        let mut iu = [0isize; 40];
        let mut r = 0.375f64;
        let v = v.sub(1);
        let has_idx = !idx.is_null();
        let idx = if has_idx { idx.sub(1) } else { idx };
        let ii = i;
        let mut m = 1usize;

        #[derive(PartialEq, Eq)]
        enum Step {
            L10,
            L20,
            L80,
            L100,
        }
        let mut step = Step::L10;
        loop {
            match step {
                Step::L10 => {
                    if i < j {
                        if r < 0.5898437 {
                            r += 0.0390625;
                        } else {
                            r -= 0.21875;
                        }
                        step = Step::L20;
                    } else {
                        step = Step::L80;
                    }
                }
                Step::L20 => {
                    let mut k = i;
                    let ij = i + ((j - i) as f64 * r) as isize;
                    let mut it = if has_idx { *idx.offset(ij) } else { 0 };
                    let mut vt = *v.offset(ij);
                    if *v.offset(i) > vt {
                        if has_idx {
                            *idx.offset(ij) = *idx.offset(i);
                            *idx.offset(i) = it;
                            it = *idx.offset(ij);
                        }
                        *v.offset(ij) = *v.offset(i);
                        *v.offset(i) = vt;
                        vt = *v.offset(ij);
                    }
                    let mut l = j;
                    if *v.offset(j) < vt {
                        if has_idx {
                            *idx.offset(ij) = *idx.offset(j);
                            *idx.offset(j) = it;
                            it = *idx.offset(ij);
                        }
                        *v.offset(ij) = *v.offset(j);
                        *v.offset(j) = vt;
                        vt = *v.offset(ij);
                        if *v.offset(i) > vt {
                            if has_idx {
                                *idx.offset(ij) = *idx.offset(i);
                                *idx.offset(i) = it;
                            }
                            *v.offset(ij) = *v.offset(i);
                            *v.offset(i) = vt;
                            vt = *v.offset(ij);
                        }
                    }
                    loop {
                        loop {
                            l -= 1;
                            if !(*v.offset(l) > vt) {
                                break;
                            }
                        }
                        let tt = if has_idx { *idx.offset(l) } else { 0 };
                        let vtt = *v.offset(l);
                        loop {
                            k += 1;
                            if !(*v.offset(k) < vt) {
                                break;
                            }
                        }
                        if k > l {
                            break;
                        }
                        if has_idx {
                            *idx.offset(l) = *idx.offset(k);
                            *idx.offset(k) = tt;
                        }
                        *v.offset(l) = *v.offset(k);
                        *v.offset(k) = vtt;
                    }
                    m += 1;
                    if l - i <= j - k {
                        il[m] = k;
                        iu[m] = j;
                        j = l;
                    } else {
                        il[m] = i;
                        iu[m] = l;
                        i = k;
                    }
                    if j - i > 10 {
                        step = Step::L20;
                    } else if i == ii {
                        step = Step::L10;
                    } else {
                        i -= 1;
                        step = Step::L100;
                    }
                }
                Step::L80 => {
                    if m == 1 {
                        return;
                    }
                    i = il[m];
                    j = iu[m];
                    m -= 1;
                    if j - i > 10 {
                        step = Step::L20;
                    } else if i == ii {
                        step = Step::L10;
                    } else {
                        i -= 1;
                        step = Step::L100;
                    }
                }
                Step::L100 => loop {
                    i += 1;
                    if i == j {
                        step = Step::L80;
                        break;
                    }
                    let it = if has_idx { *idx.offset(i + 1) } else { 0 };
                    let vt = *v.offset(i + 1);
                    if !(*v.offset(i) <= vt) {
                        let mut k = i;
                        loop {
                            if has_idx {
                                *idx.offset(k + 1) = *idx.offset(k);
                            }
                            *v.offset(k + 1) = *v.offset(k);
                            k -= 1;
                            if !(vt < *v.offset(k)) {
                                break;
                            }
                        }
                        if has_idx {
                            *idx.offset(k + 1) = it;
                        }
                        *v.offset(k + 1) = vt;
                        break;
                    }
                },
            }
        }
    }
}

/// `R_qsort` (`qsort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_qsort(v: *mut f64, i: usize, j: usize) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { qsort_body(v, std::ptr::null_mut(), i as isize, j as isize) };
}

/// `R_qsort_int` (`qsort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_qsort_int(v: *mut c_int, i: usize, j: usize) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { qsort_body(v, std::ptr::null_mut(), i as isize, j as isize) };
}

/// `R_qsort_I` (`qsort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_qsort_I(v: *mut f64, idx: *mut c_int, i: c_int, j: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { qsort_body(v, idx, i as isize, j as isize) };
}

/// `R_qsort_int_I` (`qsort.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_qsort_int_I(v: *mut c_int, idx: *mut c_int, i: c_int, j: c_int) {
    // SAFETY: caller guarantees valid pointers and lengths per R_ext/Utils.h.
    unsafe { qsort_body(v, idx, i as isize, j as isize) };
}
