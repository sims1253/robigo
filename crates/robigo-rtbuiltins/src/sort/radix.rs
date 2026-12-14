//! radixsort.c's `.Internal(radixsort(na.last, decreasing, retgrp,
//! sortstr, ...))`, data.table's `forder`.
//!
//! `forder`'s result is the stable order of its keys, each read through
//! its key function: `icheck` for integers and logicals (NA first, or
//! last as `INT_MAX`), `dtwiddle` for doubles (`-0` is `0`, every NaN one
//! value, first or last; low bytes rounded off when grouping), `StrCmp2`
//! for strings (`strcmp` of the bytes, the same CHARSXP equal, NA first or
//! last), each times the key's `order`; with `na.last = NA` the rows with
//! an NA in a key it reads are dropped.
//!
//! Groups are sorted with O(n) sortedness/reverse shortcuts, counting sort
//! (`icount`) for narrow ranges, 11-bit LSD radix sort on packed
//! `(key, pos)` words for <=32-bit ranges, and MSD radix sort with
//! insertion-sort cutoff for wider 64-bit ranges. All passes are stable
//! and preserve GNU R's exact tie, NA/NaN, and grouping semantics.

use crate::util::{as_bool2, as_logical, not_yet};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Root, View};
use std::cmp::Ordering;
use std::collections::HashMap;

const NA_INTEGER: i32 = i32::MIN;

/// `icheck`, as an order-preserving unsigned key (`icheck` of every value
/// fits in `i32`). With `nalast == 0`, exactly the NAs have key `0`, as
/// `dtwiddle` gives NaN.
// R: radixsort.c:icheck
#[inline(always)]
fn ikey(x: i32, order: i32, nalast: i32) -> u64 {
    let v = if nalast != 1 {
        if x != NA_INTEGER { x.wrapping_mul(order) } else { x }
    } else if x != NA_INTEGER {
        x.wrapping_mul(order).wrapping_sub(1)
    } else {
        i32::MAX
    };
    ((v as u32) ^ 0x8000_0000) as u64
}

/// `dtwiddle(x, i, order)` with `setNumericRounding(dround)`.
// R: radixsort.c:dtwiddle, setNumericRounding
#[inline(always)]
fn dtwiddle(x: f64, order: i32, nalast: i32, dround: u32) -> u64 {
    let (dmask1, dmask2): (u64, u64) =
        if dround > 0 { (1 << (8 * dround - 1), !0u64 << (dround * 8)) } else { (0, !0) };
    let d = order as f64 * x;
    let mut u = d.to_bits();
    if d.is_finite() {
        u = if d != 0.0 { u.wrapping_add((u & dmask1) << 1) } else { 0 };
    } else if d.is_nan() {
        return if nalast == 1 { !0 } else { 0 };
    }
    let mask = if u & 0x8000_0000_0000_0000 != 0 { !0u64 } else { 0x8000_0000_0000_0000 };
    (u ^ mask) & dmask2
}

/// `StrCmp2(x, y)`: the same CHARSXP equal, NA after (`nalast` 1) or
/// before, else `order * strcmp`.
// R: radixsort.c:StrCmp2
fn strcmp2(x: Char<'_>, y: Char<'_>, na: Char<'_>, order: i32, nalast: i32) -> Ordering {
    if x == y {
        return Ordering::Equal;
    }
    // (nalast 0 sorts the NAs first, to drop them)
    let nl = if nalast == 0 { -1 } else { nalast };
    if x == na {
        return if nl > 0 { Ordering::Greater } else { Ordering::Less };
    }
    if y == na {
        return if nl > 0 { Ordering::Less } else { Ordering::Greater };
    }
    let c = x.bytes().cmp(y.bytes());
    if order < 0 { c.reverse() } else { c }
}

/// One key column, read as `forder` reads it.
enum RadixCol<'g> {
    Int(&'g [i32]),
    Real(&'g [f64]),
    /// Strings with `sortStr = TRUE`: checked with `csorted` first, then
    /// ranked via the persistent `Ustr` table (`csort_pre`).
    Str(&'g [Char<'g>]),
    /// Strings grouped by first appearance (`cgroup`, `sortStr = FALSE`).
    Group(&'g [Char<'g>]),
}

impl RadixCol<'_> {
    #[inline(always)]
    fn is_na(&self, i: usize, na: Char<'_>) -> bool {
        match self {
            RadixCol::Int(v) => v[i] == NA_INTEGER,
            RadixCol::Real(v) => v[i].is_nan(),
            RadixCol::Str(s) | RadixCol::Group(s) => s[i] == na,
        }
    }
}

/// Working memory reused across the groups and columns of one sort
/// (radixsort.c's xsub/newo/otmp/xtmp).
#[derive(Default)]
struct RadixScratch {
    keys: Vec<u64>,
    perm: Vec<u32>,
    otmp: Vec<u32>,
    bufs: SortBufs,
}

#[derive(Default)]
struct SortBufs {
    count: Vec<u32>,
    packed: Vec<u64>,
    packed2: Vec<u64>,
    mkeys: Vec<u64>,
    mkeys2: Vec<u64>,
    mpos: Vec<u32>,
    mpos2: Vec<u32>,
}

/// What one pass over a group's keys tells about them.
struct KeyStats {
    lo: u64,
    hi: u64,
    /// Bits in which some key differs from the first one.
    diff: u64,
    /// Non-decreasing.
    asc: bool,
    /// Strictly decreasing.
    desc: bool,
}

fn key_stats(k: &[u64]) -> KeyStats {
    let first = k.first().copied().unwrap_or(0);
    let (mut lo, mut hi, mut diff) = (u64::MAX, 0u64, 0u64);
    for &x in k {
        lo = lo.min(x);
        hi = hi.max(x);
        diff |= x ^ first;
    }
    let (mut asc, mut desc) = (true, k.len() >= 2);
    for w in k.windows(2) {
        asc &= w[1] >= w[0];
        desc &= w[1] < w[0];
        if !(asc || desc) {
            break;
        }
    }
    KeyStats { lo, hi, diff, asc, desc }
}

/// Push the lengths of the runs of equal adjacent keys.
fn push_runs(runs: &mut Vec<u32>, mut keys: impl Iterator<Item = u64>) {
    let Some(mut prev) = keys.next() else { return };
    let mut tt = 1u32;
    for k in keys {
        if k == prev {
            tt += 1;
        } else {
            runs.push(tt);
            tt = 1;
            prev = k;
        }
    }
    runs.push(tt);
}

/// Stable sort of the positions `0..keys.len()` by `keys` into `perm`,
/// pushing the run lengths of equal keys onto `runs`.
fn sort_positions(keys: &[u64], st: &KeyStats, perm: &mut [u32], runs: Option<&mut Vec<u32>>, b: &mut SortBufs) {
    let n = keys.len();
    // Every key minus the smallest is a multiple of 2^tz: sort the
    // quotients (the order is unchanged), as narrow as the keys allow.
    let tz = if st.diff == 0 { 0 } else { st.diff.trailing_zeros() };
    let lo = st.lo;
    let rel = |k: u64| (k - lo) >> tz;
    let range = rel(st.hi);
    if range < 100_000 && range as usize <= n {
        // R: radixsort.c:icount
        let count = &mut b.count;
        count.clear();
        count.resize(range as usize + 1, 0);
        for &k in keys {
            count[rel(k) as usize] += 1;
        }
        let mut sum = 0u32;
        match runs {
            Some(runs) => {
                for c in count.iter_mut() {
                    if *c != 0 {
                        runs.push(*c);
                    }
                    sum += *c;
                    *c = sum;
                }
            }
            None => {
                for c in count.iter_mut() {
                    sum += *c;
                    *c = sum;
                }
            }
        }
        for (i, &k) in keys.iter().enumerate().rev() {
            let c = &mut count[rel(k) as usize];
            *c -= 1;
            perm[*c as usize] = i as u32;
        }
    } else if range <= u32::MAX as u64 {
        // Key and position packed in one word: an unstable sort of the
        // words is a stable sort of the keys.
        let p = &mut b.packed;
        p.clear();
        p.extend(keys.iter().enumerate().map(|(i, &k)| (rel(k) << 32) | i as u64));
        if n <= 256 {
            p.sort_unstable();
        } else {
            lsd_packed(b, 64 - range.leading_zeros());
        }
        let p = &b.packed;
        for (d, &w) in perm.iter_mut().zip(p.iter()) {
            *d = w as u32;
        }
        if let Some(runs) = runs {
            push_runs(runs, p.iter().map(|&w| w >> 32));
        }
    } else {
        b.mkeys.clear();
        b.mkeys.extend(keys.iter().map(|&k| rel(k)));
        b.mpos.clear();
        b.mpos.extend(0..n as u32);
        b.mkeys2.resize(n, 0);
        b.mpos2.resize(n, 0);
        msd_sort(
            &mut b.mkeys,
            &mut b.mpos,
            &mut b.mkeys2[..n],
            &mut b.mpos2[..n],
            64 - range.leading_zeros(),
            &mut b.count,
        );
        perm.copy_from_slice(&b.mpos);
        if let Some(runs) = runs {
            push_runs(runs, b.mkeys.iter().copied());
        }
    }
}

/// LSD radix sort of `b.packed` (keys in the high 32 bits, `bits` wide)
/// in 11-bit digits, skipping digits that all keys share.
fn lsd_packed(b: &mut SortBufs, bits: u32) {
    const W: u32 = 11;
    const B: usize = 1 << W;
    let n = b.packed.len();
    let passes = bits.div_ceil(W).max(1) as usize;
    let hist = &mut b.count;
    hist.clear();
    hist.resize(passes * B, 0);
    for &w in &b.packed {
        let k = w >> 32;
        for p in 0..passes {
            hist[p * B + ((k >> (p as u32 * W)) as usize & (B - 1))] += 1;
        }
    }
    b.packed2.resize(n, 0);
    for p in 0..passes {
        let shift = 32 + p as u32 * W;
        let h = &mut hist[p * B..(p + 1) * B];
        if h[(b.packed[0] >> shift) as usize & (B - 1)] as usize == n {
            continue;
        }
        let mut sum = 0u32;
        for c in h.iter_mut() {
            let t = *c;
            *c = sum;
            sum += t;
        }
        let (src, dst) = (&b.packed, &mut b.packed2);
        for &w in src.iter() {
            let c = &mut h[(w >> shift) as usize & (B - 1)];
            dst[*c as usize] = w;
            *c += 1;
        }
        std::mem::swap(&mut b.packed, &mut b.packed2);
    }
}

/// MSD radix sort of `k` (all below `2^bits`, equal above) carrying the
/// positions `p`, stable; `k2`/`p2` are scratch of the same length.
fn msd_sort(k: &mut [u64], p: &mut [u32], k2: &mut [u64], p2: &mut [u32], bits: u32, count: &mut Vec<u32>) {
    let n = k.len();
    if n <= 32 {
        // Insertion sort: stable, and the positions arrive increasing.
        for i in 1..n {
            let (key, pos) = (k[i], p[i]);
            let mut j = i;
            while j > 0 && k[j - 1] > key {
                k[j] = k[j - 1];
                p[j] = p[j - 1];
                j -= 1;
            }
            k[j] = key;
            p[j] = pos;
        }
        return;
    }
    let mut bits = bits;
    loop {
        if bits == 0 {
            return;
        }
        // About one bucket per key, at most 2^11 of them.
        let w = (usize::BITS - n.leading_zeros()).clamp(4, 11).min(bits);
        let shift = bits - w;
        let mask = (1usize << w) - 1;
        let digit = |x: u64| (x >> shift) as usize & mask;
        count.clear();
        count.resize(mask + 1, 0);
        for &x in k.iter() {
            count[digit(x)] += 1;
        }
        bits = shift;
        if count[digit(k[0])] as usize == n {
            // A digit all keys share.
            continue;
        }
        let mut sum = 0u32;
        for c in count.iter_mut() {
            let t = *c;
            *c = sum;
            sum += t;
        }
        for (&x, &q) in k.iter().zip(p.iter()) {
            let c = &mut count[digit(x)];
            k2[*c as usize] = x;
            p2[*c as usize] = q;
            *c += 1;
        }
        k.copy_from_slice(k2);
        p.copy_from_slice(p2);
        break;
    }
    let shift = bits;
    if shift == 0 {
        return;
    }
    let mut s = 0;
    while s < n {
        let top = k[s] >> shift;
        let mut e = s + 1;
        while e < n && k[e] >> shift == top {
            e += 1;
        }
        if e - s > 1 {
            msd_sort(&mut k[s..e], &mut p[s..e], &mut k2[s..e], &mut p2[s..e], shift, count);
        }
        s = e;
    }
}

/// R: radixsort.c:isort/dsort/csort, preceded by isorted/dsorted/csorted:
/// sort one group `o` (its rows; with `identity`, `o` is `0..n`, the
/// first column) by `key` of each row.
fn sort_by_keys(
    o: &mut [u32],
    identity: bool,
    nalast: i32,
    runs: Option<&mut Vec<u32>>,
    sc: &mut RadixScratch,
    key: impl Fn(usize) -> u64,
) {
    let n = o.len();
    sc.keys.clear();
    if identity {
        sc.keys.extend((0..n).map(&key));
    } else {
        sc.keys.extend(o.iter().map(|&r| key(r as usize)));
    }
    let st = key_stats(&sc.keys);
    if nalast == 0 && st.lo == 0 && (st.hi == 0 || n == 2) {
        // All NA (isorted's -2), or isort's n == 2 case with one NA: the
        // order is kept as it is.
        if let Some(runs) = runs {
            if st.hi == 0 {
                runs.push(n as u32);
            } else {
                runs.extend([1, 1]);
            }
        }
        return;
    }
    // With NAs and `nalast == 0` R sorts even sorted input; a stable sort
    // of it changes nothing, so the shortcuts apply all the same.
    if st.asc {
        if let Some(runs) = runs {
            push_runs(runs, sc.keys.iter().copied());
        }
        return;
    }
    if st.desc {
        o.reverse();
        if let Some(runs) = runs {
            runs.extend(std::iter::repeat_n(1, n));
        }
        return;
    }
    if identity {
        sort_positions(&sc.keys, &st, o, runs, &mut sc.bufs);
    } else {
        sc.perm.clear();
        sc.perm.resize(n, 0);
        sort_positions(&sc.keys, &st, &mut sc.perm, runs, &mut sc.bufs);
        sc.otmp.clear();
        sc.otmp.extend_from_slice(o);
        for (d, &p) in o.iter_mut().zip(&sc.perm) {
            *d = sc.otmp[p as usize];
        }
    }
}

/// R: radixsort.c:csorted + cgroup (`sortStr = FALSE`): sorted input is
/// kept, strictly reversed input reversed, anything else grouped by first
/// appearance. Returns `true` when `cgroup` ran (which keeps NAs under
/// `na.last = NA`).
fn cgroup(
    x: &[Char<'_>],
    o: &mut [u32],
    na: Char<'_>,
    order: i32,
    nalast: i32,
    runs: Option<&mut Vec<u32>>,
    sc: &mut RadixScratch,
) -> bool {
    let n = o.len();
    let at = |k: usize| x[o[k] as usize];
    let mut grouped = false;
    if nalast == 0 {
        let na_cnt = o.iter().filter(|&&r| x[r as usize] == na).count();
        if na_cnt == n {
            if let Some(runs) = runs {
                runs.push(n as u32);
            }
            return false;
        }
        grouped = na_cnt != 0;
    }
    if !grouped {
        let c = |a: usize, b: usize| strcmp2(at(a), at(b), na, order, nalast);
        if n >= 2 && c(1, 0) == Ordering::Less {
            if (2..n).all(|k| c(k, k - 1) == Ordering::Less) {
                o.reverse();
                if let Some(runs) = runs {
                    runs.extend(std::iter::repeat_n(1, n));
                }
                return false;
            }
            grouped = true;
        } else if (1..n).all(|k| c(k, k - 1) != Ordering::Less) {
            if let Some(runs) = runs {
                let mut tt = 1u32;
                for k in 1..n {
                    if c(k, k - 1) == Ordering::Equal {
                        tt += 1;
                    } else {
                        runs.push(tt);
                        tt = 1;
                    }
                }
                runs.push(tt);
            }
            return false;
        } else {
            grouped = true;
        }
    }
    debug_assert!(grouped);
    // A counting sort by the index of first appearance.
    let mut ids: HashMap<Char<'_>, u32> = HashMap::new();
    let counts = &mut sc.bufs.count;
    counts.clear();
    sc.perm.clear();
    for &r in o.iter() {
        let next = ids.len() as u32;
        let id = *ids.entry(x[r as usize]).or_insert(next);
        if id == next {
            counts.push(0);
        }
        counts[id as usize] += 1;
        sc.perm.push(id);
    }
    if let Some(runs) = runs {
        runs.extend_from_slice(counts);
    }
    let mut sum = 0u32;
    for c in counts.iter_mut() {
        let t = *c;
        *c = sum;
        sum += t;
    }
    sc.otmp.clear();
    sc.otmp.extend_from_slice(o);
    for (&r, &id) in sc.otmp.iter().zip(&sc.perm) {
        let c = &mut counts[id as usize];
        o[*c as usize] = r;
        *c += 1;
    }
    true
}

/// R: radixsort.c:csorted shortcut for `sortStr = TRUE`. Returns `true` if
/// the group was handled (all-NA, already sorted, or strictly reversed).
fn csorted_shortcut(
    x: &[Char<'_>],
    o: &mut [u32],
    na: Char<'_>,
    order: i32,
    nalast: i32,
    runs: Option<&mut Vec<u32>>,
) -> bool {
    let n = o.len();
    let at = |k: usize| x[o[k] as usize];
    if nalast == 0 {
        let na_cnt = o.iter().filter(|&&r| x[r as usize] == na).count();
        if na_cnt == n {
            if let Some(runs) = runs {
                runs.push(n as u32);
            }
            return true;
        }
        if na_cnt != 0 {
            return false;
        }
    }
    let c = |a: usize, b: usize| strcmp2(at(a), at(b), na, order, nalast);
    if n >= 2 && c(1, 0) == Ordering::Less {
        if (2..n).all(|k| c(k, k - 1) == Ordering::Less) {
            o.reverse();
            if let Some(runs) = runs {
                runs.extend(std::iter::repeat_n(1, n));
            }
            return true;
        }
        return false;
    }
    if (1..n).all(|k| c(k, k - 1) != Ordering::Less) {
        if let Some(runs) = runs {
            let mut tt = 1u32;
            for k in 1..n {
                if c(k, k - 1) == Ordering::Equal {
                    tt += 1;
                } else {
                    runs.push(tt);
                    tt = 1;
                }
            }
            runs.push(tt);
        }
        return true;
    }
    false
}

/// Persistent sorted table of distinct `CHARSXP`s carried across character
/// columns of a `radixsort` call (GNU R's `ustr` + `csort_pre`).
// R: radixsort.c:csort_pre
#[derive(Default)]
struct Ustr<'g> {
    list: Vec<Char<'g>>,
    ranks: HashMap<Char<'g>, i32>,
}

impl<'g> Ustr<'g> {
    fn pre(&mut self, x: &[Char<'g>], na: Char<'g>) {
        let old = self.list.len();
        for &s in x {
            if s != na && !self.ranks.contains_key(&s) {
                self.list.push(s);
                self.ranks.insert(s, 0);
            }
        }
        if self.list.len() == old {
            return;
        }
        // Stable sort preserves first-appearance order for distinct CHARSXPs
        // with identical bytes (matching GNU R's `cradix_r` + `SET_TRLEN`).
        self.list.sort_by(|a, b| a.bytes().cmp(b.bytes()));
        for (i, &s) in self.list.iter().enumerate() {
            self.ranks.insert(s, i as i32);
        }
    }

    #[inline(always)]
    fn rank(&self, s: Char<'g>, na: Char<'g>) -> i32 {
        if s == na { NA_INTEGER } else { self.ranks[&s] }
    }
}

/// `.Internal(radixsort(na.last, decreasing, retgrp, sortstr, ...))`.
// R: radixsort.c:do_radixsort
pub fn do_radixsort(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // CAR, CADR, ... of the arguments: R_NilValue past the end (asLogical
    // NA, asBool2's error)
    if args.len() < 4 {
        if args.len() >= 3 {
            // nalast, decreasing and retGrp read
            as_bool2(cx, call, args.root(2))?;
        }
        return cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            as_bool2(cx, call, nil).map(drop)
        });
    }
    let nalast = match as_logical(cx, args.get(cx, 0)) {
        NA_INTEGER => 0,
        1 => 1,
        _ => -1,
    };
    let ret_grp = as_bool2(cx, call, args.root(2))?;
    let sort_str = as_bool2(cx, call, args.root(3))?;
    let dround = if ret_grp { 2 } else { 0 };
    if args.len() == 4 {
        return cx.build(out, |cx| Ok(cx.nil()));
    }
    let nkeys = args.len() - 4;
    let first = args.get(cx, 4);
    let nl = if crate::attrib::is_vector(first) { Some(crate::coerce::xlength(first)) } else { None };
    for k in 0..nkeys {
        let x = args.get(cx, 4 + k);
        if !crate::attrib::is_vector(x) {
            return Err(cx.error(&format!("argument {} is not a vector", k + 1)));
        }
        if Some(crate::coerce::xlength(x)) != nl {
            return Err(cx.error("argument lengths differ"));
        }
    }
    let dec = args.get(cx, 1);
    let decreasing: Vec<i32> = match dec.view() {
        View::Lgl(v) => v.as_slice().unwrap_or(&[]).iter().map(|l| l.0).collect(),
        View::Int(v) => v.as_slice().unwrap_or(&[]).to_vec(),
        _ if crate::coerce::xlength(dec) != nkeys => Vec::new(),
        _ => return Err(not_yet(cx, Some(call), "radixsort() with a 'decreasing' that is not logical")),
    };
    if decreasing.len() != nkeys {
        return Err(cx.error("length(decreasing) must match the number of order arguments"));
    }
    if decreasing.contains(&NA_INTEGER) {
        return Err(cx.error("'decreasing' elements must be TRUE or FALSE"));
    }
    let n = nl.unwrap_or(0);
    if n > i32::MAX as usize {
        return Err(cx.error("long vectors not supported"));
    }
    for k in 0..nkeys {
        if args.get(cx, 4 + k).needs_rooted_altrep() {
            return Err(not_yet(cx, Some(call), "radixsort() of a package ALTREP vector"));
        }
        if args.get(cx, 4 + k).is_altrep() {
            cx.materialize(args.root(4 + k))?;
        }
    }
    let x0 = args.get(cx, 4);
    if x0.sexptype() == STRSXP {
        // checkEncodings: the first string that is not NA
        let na = cx.na_string();
        let v = x0.as_vector::<Char<'_>>().unwrap();
        if let Some(c) = (0..v.len()).map(|i| v.get(i)).find(|&c| c != na) {
            if !c.is_ascii() && c.enc() == robigo_rtcore::Encoding::Native {
                return Err(cx.error("Character encoding must be UTF-8, Latin-1 or bytes"));
            }
        }
    }
    match x0.sexptype() {
        INTSXP | LGLSXP | REALSXP | STRSXP => {}
        _ => {
            let t = crate::util::type_to_char(x0);
            return Err(cx.error(&format!("First arg is type '{t}', not yet supported")));
        }
    }
    // Fast path: single integer/logical key without group return or NA dropping.
    // Avoids allocating `o: Vec<u32>` and `keys: Vec<u64>` by scanning `&[i32]`
    // directly and writing 1-based indices straight into the output INTSXP.
    if nkeys == 1
        && !ret_grp
        && nalast != 0
        && matches!(x0.sexptype(), INTSXP | LGLSXP)
        && let Some(xs) = x0.as_ints()
    {
        if n == 0 {
            return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
        }
        let order = if decreasing[0] != 0 { -1 } else { 1 };
        let (mut lo, mut hi, mut has_na) = (i32::MAX, i32::MIN, false);
        for &v in xs {
            if v == NA_INTEGER {
                has_na = true;
            } else {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if !has_na {
            let (mut asc, mut strict_asc, mut desc) = (true, true, true);
            for w in xs.windows(2) {
                asc &= w[1] >= w[0];
                strict_asc &= w[1] > w[0];
                desc &= w[1] < w[0];
                if !(asc || desc) {
                    break;
                }
            }
            if (order > 0 && asc) || (order < 0 && desc) {
                return cx.build(out, |cx| {
                    let mut v = cx.alloc_vector::<i32>(n)?;
                    for (i, slot) in v.as_mut_slice().iter_mut().enumerate() {
                        *slot = i as i32 + 1;
                    }
                    Ok(v.finish().into())
                });
            }
            if (order > 0 && desc) || (order < 0 && asc && strict_asc) {
                return cx.build(out, |cx| {
                    let mut v = cx.alloc_vector::<i32>(n)?;
                    for (i, slot) in v.as_mut_slice().iter_mut().enumerate() {
                        *slot = (n - i) as i32;
                    }
                    Ok(v.finish().into())
                });
            }
            let range = (hi as i64 - lo as i64) as u64;
            if range < 100_000 && range as usize <= n {
                let rlen = range as usize + 1;
                let mut count = vec![0u32; rlen];
                if order > 0 {
                    for &v in xs {
                        count[(v as i64 - lo as i64) as usize] += 1;
                    }
                } else {
                    for &v in xs {
                        count[(hi as i64 - v as i64) as usize] += 1;
                    }
                }
                let mut sum = 0u32;
                for c in count.iter_mut() {
                    sum += *c;
                    *c = sum;
                }
                return cx.build(out, |cx| {
                    let mut out_v = cx.alloc_vector::<i32>(n)?;
                    let dst = out_v.as_mut_slice();
                    // Slot 4 is the same INT/LGL key validated by `x0.as_ints()` above;
                    // `build`'s `for<'g>` bound prevents capturing the outer slice.
                    let xs = args.get(cx, 4).as_ints().expect("slot 4 is the validated INT/LGL key");
                    if order > 0 {
                        for (i, &v) in xs.iter().enumerate().rev() {
                            let p = &mut count[(v as i64 - lo as i64) as usize];
                            *p -= 1;
                            dst[*p as usize] = i as i32 + 1;
                        }
                    } else {
                        for (i, &v) in xs.iter().enumerate().rev() {
                            let p = &mut count[(hi as i64 - v as i64) as usize];
                            *p -= 1;
                            dst[*p as usize] = i as i32 + 1;
                        }
                    }
                    Ok(out_v.finish().into())
                });
            }
        }
    }
    let na = cx.na_string();
    let mut o: Vec<u32> = (0..n as u32).collect();
    let mut drop: Vec<bool> = if nalast == 0 { vec![false; n] } else { Vec::new() };
    // the groups so far (lengths of runs in `o`), refined key by key
    let mut groups: Vec<u32> = if n > 0 { vec![n as u32] } else { Vec::new() };
    let mut next: Vec<u32> = Vec::new();
    let mut sc = RadixScratch::default();
    let mut ustr = Ustr::default();
    let mut col_err: Option<String> = None;
    for k in 0..nkeys {
        if k > 0 && groups.len() == n && nalast != 0 {
            break;
        }
        let x = args.get(cx, 4 + k);
        let order = if decreasing[k] != 0 { -1 } else { 1 };
        let col = match x.sexptype() {
            LGLSXP | INTSXP => RadixCol::Int(x.as_ints().unwrap_or(&[])),
            REALSXP => RadixCol::Real(x.as_vector::<f64>().and_then(|v| v.as_slice()).unwrap_or(&[])),
            STRSXP if sort_str => {
                let s = x.as_vector::<Char<'_>>().and_then(|v| v.as_slice()).unwrap_or(&[]);
                if k > 0 {
                    // R: radixsort.c:1746 — later character columns populate
                    // `ustr` before the group loop and its `csorted` shortcuts.
                    ustr.pre(s, na);
                }
                RadixCol::Str(s)
            }
            STRSXP => RadixCol::Group(x.as_vector::<Char<'_>>().and_then(|v| v.as_slice()).unwrap_or(&[])),
            _ => {
                let t = crate::util::type_to_char(x);
                col_err = Some(format!("Arg {} is type '{t}', not yet supported", k + 1));
                break;
            }
        };
        // R: stackgrps: group sizes are only needed by a later column or for ret_grp
        let stack = k + 1 < nkeys || ret_grp;
        next.clear();
        let mut start = 0usize;
        for &g_len in &groups {
            let g_len = g_len as usize;
            let end = start + g_len;
            let g = &mut o[start..end];
            if nalast == 0 && drop[g[0] as usize] && g.iter().all(|&i| drop[i as usize]) {
                // R: radixsort.c — rows already dropped by an earlier key with
                // na.last = NA remain in one group and are not split by later keys.
                if stack {
                    next.push(g_len as u32);
                }
                start = end;
                continue;
            }
            if g_len == 1 {
                if stack {
                    next.push(1);
                }
                if nalast == 0 && col.is_na(g[0] as usize, na) {
                    drop[g[0] as usize] = true;
                }
                start = end;
                continue;
            }
            let mut runs = if stack { Some(&mut next) } else { None };
            let keep_na = match &col {
                RadixCol::Int(v) => {
                    sort_by_keys(g, k == 0, nalast, runs, &mut sc, |r| ikey(v[r], order, nalast));
                    false
                }
                RadixCol::Str(s) => {
                    if !csorted_shortcut(s, g, na, order, nalast, runs.as_deref_mut()) {
                        if k == 0 {
                            // R: radixsort.c:1686 — first column populates
                            // `ustr` only when `csorted` did not shortcut.
                            ustr.pre(s, na);
                        }
                        sort_by_keys(g, k == 0, nalast, runs, &mut sc, |r| ikey(ustr.rank(s[r], na), order, nalast));
                    }
                    false
                }
                RadixCol::Real(v) => {
                    sort_by_keys(g, k == 0, nalast, runs, &mut sc, |r| dtwiddle(v[r], order, nalast, dround));
                    false
                }
                RadixCol::Group(v) => cgroup(v, g, na, order, nalast, runs, &mut sc),
            };
            if nalast == 0 && !keep_na {
                for &i in g.iter() {
                    if col.is_na(i as usize, na) {
                        drop[i as usize] = true;
                    }
                }
            }
            start = end;
        }
        if stack {
            std::mem::swap(&mut groups, &mut next);
        }
    }
    if let Some(m) = col_err {
        return Err(cx.error(&m));
    }
    if !ret_grp {
        return cx.build(out, |cx| {
            if nalast != 0 {
                let mut v = cx.alloc_vector::<i32>(o.len())?;
                for (d, &r) in v.as_mut_slice().iter_mut().zip(&o) {
                    *d = r as i32 + 1;
                }
                Ok(v.finish().into())
            } else {
                let keep = o.iter().filter(|&&i| !drop[i as usize]).count();
                let mut v = cx.alloc_vector::<i32>(keep)?;
                let dst = v.as_mut_slice();
                let mut j = 0;
                for &r in &o {
                    if !drop[r as usize] {
                        dst[j] = r as i32 + 1;
                        j += 1;
                    }
                }
                Ok(v.finish().into())
            }
        });
    }
    // R: radixsort.c:1894-1915: retGrp keeps dropped entries as 0
    let mut gends: Vec<i32> = Vec::with_capacity(groups.len());
    let mut maxgrpn = if groups.is_empty() { NA_INTEGER } else { 0 };
    let mut acc = 0i32;
    for &g in &groups {
        let gi = g as i32;
        maxgrpn = maxgrpn.max(gi);
        acc += gi;
        gends.push(acc);
    }
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<i32>(o.len())?;
        if nalast != 0 {
            for (d, &r) in v.as_mut_slice().iter_mut().zip(&o) {
                *d = r as i32 + 1;
            }
        } else {
            for (d, &r) in v.as_mut_slice().iter_mut().zip(&o) {
                *d = if drop[r as usize] { 0 } else { r as i32 + 1 };
            }
        }
        let mut a = crate::attrib::Attrs::new();
        a.install(crate::attrib::Attr { tag: cx.install(b"ends")?, value: cx.alloc_copy(&gends)?.finish().into() });
        a.install(crate::attrib::Attr {
            tag: cx.install(b"maxgrpn")?,
            value: cx.alloc_copy(&[maxgrpn])?.finish().into(),
        });
        let mut cl = cx.alloc_vector::<Char<'_>>(2)?;
        cl.set(0, cx.mk_char(b"grouping", robigo_rtcore::Encoding::Native)?);
        cl.set(1, cx.mk_char(b"integer", robigo_rtcore::Encoding::Native)?);
        a.install(crate::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Class), value: cl.finish().into() });
        a.apply(cx, &mut v)?;
        Ok(v.finish().into())
    })
}
