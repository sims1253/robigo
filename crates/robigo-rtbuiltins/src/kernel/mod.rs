pub mod arith;
pub mod complex;
pub mod logic;
pub mod nan;
pub mod relop;

#[inline(always)]
pub fn zip2<A: Copy, B: Copy, T>(xs: &[A], ys: &[B], out: &mut [T], mut f: impl FnMut(A, B) -> T) {
    let (n1, n2, n) = (xs.len(), ys.len(), out.len());
    if n == 0 {
        return;
    }
    debug_assert!(n1 > 0 && n2 > 0 && n == n1.max(n2));
    if n1 == n && n2 == n {
        for ((o, &x), &y) in out.iter_mut().zip(xs).zip(ys) {
            *o = f(x, y);
        }
    } else if n2 == 1 {
        let y = ys[0];
        for (o, &x) in out.iter_mut().zip(xs) {
            *o = f(x, y);
        }
    } else if n1 == 1 {
        let x = xs[0];
        for (o, &y) in out.iter_mut().zip(ys) {
            *o = f(x, y);
        }
    } else {
        let (mut i1, mut i2) = (0, 0);
        for o in out.iter_mut() {
            *o = f(xs[i1], ys[i2]);
            i1 += 1;
            if i1 == n1 {
                i1 = 0;
            }
            i2 += 1;
            if i2 == n2 {
                i2 = 0;
            }
        }
    }
}

#[inline(always)]
pub fn result_len(n1: usize, n2: usize) -> usize {
    if n1 == 0 || n2 == 0 { 0 } else { n1.max(n2) }
}

#[inline(always)]
pub fn mismatch(n1: usize, n2: usize) -> bool {
    n1 > 0 && n2 > 0 && (if n1 > n2 { n1 % n2 } else { n2 % n1 }) != 0
}
