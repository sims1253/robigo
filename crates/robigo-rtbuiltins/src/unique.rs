//! unique.c: `.Internal(match(x, table, nomatch, incomparables))`
//! (`match5`), `duplicated`, `unique` and `anyDuplicated`
//! (`do_duplicated`), and `.Internal(pmatch(x, table, nomatch,
//! duplicates.ok))`.
//!
//! GNU R's open-addressing hash table: `M` the smallest power of two not
//! below `2n`, keys scattered by Knuth's multiplier, collisions resolved by
//! linear probing. Strings are hashed by their CHARSXP's address unless an
//! element carries a known encoding (latin1 or UTF-8): then by the bytes
//! of their UTF-8 translation (docs/g3.md §7). The table is an INTSXP on
//! the heap, as `HashTableSetup` allocates it, built and read within one
//! `&Cx` interval, which is GNU R's `PROTECT` for it: nothing collects, so
//! neither it nor the keys' addresses move under it.
//!
//! The results do not depend on the hash function (only the probe order
//! does), so the keys are compared exactly as GNU R's `equal` functions
//! do: `NA` and `NaN` apart, `-0 == 0`, strings by `Seql`, list elements
//! by `R_compute_identical`.
use crate::attrib::{self, Attrs};
use crate::coerce::vector::{as_integer, coerce_vector};
use crate::identical::{NotYet, compute_identical};
use crate::util::not_yet;
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Args, Built, Char, Cx, Diag, Encoding, FreshVec, Lgl, NeedGc, Out, RResult, Rcomplex, Ref, Root, View,
};
use std::borrow::Cow;
use std::cell::Cell;

const NIL: i32 = -1;
const NA_INTEGER: i32 = i32::MIN;

struct Table<'g> {
    k: u32,
    m: usize,
    nmax: i64,
    h: &'g mut [i32],
}

struct Full;

impl<'g> Table<'g> {
    // R: unique.c:MKsetup
    fn sized(cx: &'g Cx, n: usize, nmax: Option<usize>) -> Result<Table<'g>, NeedGc> {
        let n = match nmax {
            Some(m) if m != 1 => m,
            _ => n,
        };
        let n2 = 2 * n;
        let (mut m, mut k) = (2usize, 1u32);
        while m < n2 {
            m *= 2;
            k += 1;
        }
        Ok(Table { k, m, nmax: n as i64, h: Self::slots(cx, m)? })
    }

    fn fixed(cx: &'g Cx, m: usize) -> Result<Table<'g>, NeedGc> {
        Ok(Table { k: m.trailing_zeros(), m, nmax: m as i64, h: Self::slots(cx, m)? })
    }

    // R: unique.c:HashTableSetup
    fn slots(cx: &'g Cx, m: usize) -> Result<&'g mut [i32], NeedGc> {
        // (opaque to the optimizer: a loop storing a known all-ones word
        // becomes a `memset` call, which costs several times the
        // vectorized stores of this one)
        let nil = std::hint::black_box(NIL);
        Ok(cx.alloc_with(m, |_| nil)?.into_mut_slice())
    }

    #[inline(always)]
    fn scatter(&self, key: u32) -> usize {
        (3141592653u32.wrapping_mul(key) >> (32 - self.k)) as usize
    }

    // R: unique.c:isDuplicated
    #[inline]
    fn is_dup<K: Keys>(&mut self, x: &K, i: usize) -> Result<bool, Full> {
        let mut p = x.hash(i, self);
        while self.h[p] != NIL {
            let j = self.h[p];
            if j >= 0 && x.eq(j as usize, x, i) {
                return Ok(true);
            }
            p = (p + 1) & (self.m - 1);
        }
        if self.nmax < 0 {
            return Err(Full);
        }
        self.nmax -= 1;
        self.h[p] = i as i32;
        Ok(false)
    }

    // R: unique.c:DEFLOOKUP
    #[inline]
    fn lookup<K: Keys>(&self, table: &K, x: &K, i: usize, nomatch: i32) -> i32 {
        let mut p = x.hash(i, self);
        while self.h[p] != NIL {
            let j = self.h[p];
            if j >= 0 && table.eq(j as usize, x, i) {
                return j + 1;
            }
            p = (p + 1) & (self.m - 1);
        }
        nomatch
    }

    // R: unique.c:removeEntry
    fn remove<K: Keys>(&mut self, table: &K, x: &K, i: usize) {
        let mut p = x.hash(i, self);
        while self.h[p] >= 0 {
            if table.eq(self.h[p] as usize, x, i) {
                self.h[p] = NA_INTEGER;
                return;
            }
            p = (p + 1) & (self.m - 1);
        }
    }
}

trait Keys {
    fn len(&self) -> usize;
    fn hash(&self, i: usize, t: &Table<'_>) -> usize;
    fn eq(&self, i: usize, other: &Self, j: usize) -> bool;
    fn failed(&self) -> Option<NotYet> {
        None
    }
    fn table<'g>(&self, cx: &'g Cx, nmax: Option<usize>) -> Result<Table<'g>, NeedGc> {
        Table::sized(cx, self.len(), nmax)
    }
}

struct LglKeys<'g>(&'g [Lgl]);
struct IntKeys<'g>(&'g [i32]);
struct RealKeys<'g>(&'g [f64]);
struct CplxKeys<'g>(&'g [Rcomplex]);
struct RawKeys<'g>(&'g [u8]);

impl Keys for LglKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    // R: unique.c:lhash, lequal
    fn hash(&self, i: usize, _: &Table<'_>) -> usize {
        let x = self.0[i].0;
        if x == NA_INTEGER { 2 } else { x as usize }
    }
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        self.0[i] == o.0[j]
    }
    fn table<'g>(&self, cx: &'g Cx, _: Option<usize>) -> Result<Table<'g>, NeedGc> {
        Table::fixed(cx, 4)
    }
}

impl Keys for IntKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    // R: unique.c:ihash, iequal
    #[inline(always)]
    fn hash(&self, i: usize, t: &Table<'_>) -> usize {
        let x = self.0[i];
        if x == NA_INTEGER { 0 } else { t.scatter(x as u32) }
    }
    #[inline(always)]
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        self.0[i] == o.0[j]
    }
}

#[inline(always)]
fn real_key(x: f64) -> u64 {
    let t = if x == 0.0 { 0.0 } else { x };
    if robigo_text::is_na(t) {
        robigo_text::NA_REAL.to_bits()
    } else if t.is_nan() {
        f64::NAN.to_bits()
    } else {
        t.to_bits()
    }
}

// R: unique.c:requal
#[inline(always)]
fn real_eq(x: f64, y: f64) -> bool {
    if !x.is_nan() && !y.is_nan() {
        x == y
    } else if robigo_text::is_na(x) && robigo_text::is_na(y) {
        true
    } else {
        !robigo_text::is_na(x) && !robigo_text::is_na(y) && x.is_nan() && y.is_nan()
    }
}

impl Keys for RealKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    // R: unique.c:rhash
    #[inline(always)]
    fn hash(&self, i: usize, t: &Table<'_>) -> usize {
        let b = real_key(self.0[i]);
        t.scatter((b as u32).wrapping_add((b >> 32) as u32))
    }
    #[inline(always)]
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        real_eq(self.0[i], o.0[j])
    }
}

// R: unique.c:cplx_eq
pub fn cplx_eq(x: Rcomplex, y: Rcomplex) -> bool {
    use robigo_text::is_na;
    if !x.r.is_nan() && !x.i.is_nan() && !y.r.is_nan() && !y.i.is_nan() {
        return x.r == y.r && x.i == y.i;
    }
    if is_na(x.r) || is_na(x.i) {
        return is_na(y.r) || is_na(y.i);
    }
    if is_na(y.r) || is_na(y.i) {
        return false;
    }
    ((x.r.is_nan() && y.r.is_nan()) || (!x.r.is_nan() && !y.r.is_nan() && x.r == y.r))
        && ((x.i.is_nan() && y.i.is_nan()) || (!x.i.is_nan() && !y.i.is_nan() && x.i == y.i))
}

impl Keys for CplxKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    // R: unique.c:chash, unify_complex_na
    fn hash(&self, i: usize, t: &Table<'_>) -> usize {
        let z = self.0[i];
        let (mut r, mut im) = (if z.r == 0.0 { 0.0 } else { z.r }, if z.i == 0.0 { 0.0 } else { z.i });
        if robigo_text::is_na(r) || robigo_text::is_na(im) {
            r = robigo_text::NA_REAL;
            im = robigo_text::NA_REAL;
        } else if r.is_nan() || im.is_nan() {
            r = f64::NAN;
            im = f64::NAN;
        }
        let (a, b) = (r.to_bits(), im.to_bits());
        t.scatter((a as u32) ^ ((a >> 32) as u32) ^ (b as u32) ^ ((b >> 32) as u32))
    }
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        cplx_eq(self.0[i], o.0[j])
    }
}

impl Keys for RawKeys<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    // R: unique.c:rawhash, rawequal
    fn hash(&self, i: usize, _: &Table<'_>) -> usize {
        self.0[i] as usize
    }
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        self.0[i] == o.0[j]
    }
    fn table<'g>(&self, cx: &'g Cx, _: Option<usize>) -> Result<Table<'g>, NeedGc> {
        Table::fixed(cx, 256)
    }
}

#[inline(always)]
fn ptrhash(x: Ref<'_>) -> u32 {
    let z = x.sexp().as_ptr() as usize as u64;
    (z as u32) ^ ((z >> 32) as u32)
}

struct StrKeys<'g> {
    v: &'g [Char<'g>],
    na: Char<'g>,
    utf8: Option<Vec<Cow<'g, [u8]>>>,
    cx: &'g Cx,
}

impl<'g> StrKeys<'g> {
    fn new(cx: &'g Cx, v: &'g [Char<'g>], use_utf8: bool) -> StrKeys<'g> {
        let utf8 = use_utf8.then(|| v.iter().map(|&c| utf8_bytes(cx, c)).collect());
        StrKeys { v, na: cx.na_string(), utf8, cx }
    }
}

fn utf8_bytes<'g>(cx: &'g Cx, c: Char<'g>) -> Cow<'g, [u8]> {
    if c.is_ascii() || c.enc() == Encoding::Bytes {
        return Cow::Borrowed(c.bytes());
    }
    crate::text::to_utf8(crate::coerce::text(c), cx.locale()).unwrap_or(Cow::Borrowed(c.bytes()))
}

impl Keys for StrKeys<'_> {
    fn len(&self) -> usize {
        self.v.len()
    }
    // R: unique.c:shash, cshash
    #[inline(always)]
    fn hash(&self, i: usize, t: &Table<'_>) -> usize {
        match &self.utf8 {
            None => t.scatter(ptrhash(self.v[i].as_ref())),
            Some(u) => shash_bytes(&u[i], t.k as i32) as usize,
        }
    }
    // R: unique.c:sequal
    #[inline(always)]
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        let (a, b) = (self.v[i], o.v[j]);
        if a == b {
            return true;
        }
        match (&self.utf8, &o.utf8) {
            // no element carries a known encoding: every CHARSXP is cached
            // and their ENC_KNOWN agree (0), so different CHARSXPs differ
            (None, None) => false,
            _ if a == self.na || b == o.na => false,
            // asUTF8 made both sides UTF-8: equal text is equal bytes
            (Some(x), Some(y)) => x[i] == y[j],
            _ => crate::identical::seql(self.cx, a, b),
        }
    }
}

/// List elements: hashed by `vhash_one`, compared by
/// `R_compute_identical(x, y, 0)`. A comparison robigo cannot make yet is
/// recorded and reported after the loop.
struct ListKeys<'g> {
    v: &'g [Ref<'g>],
    cx: &'g Cx,
    use_utf8: bool,
    err: Cell<Option<NotYet>>,
}

// R: unique.c:scatter
#[inline(always)]
fn scatter_bits(key: u32, k: i32) -> u32 {
    3141592653u32.wrapping_mul(key).wrapping_shr(32u32.wrapping_sub(k as u32))
}

// R: unique.c:shash
#[inline(always)]
fn shash_bytes(p: &[u8], k: i32) -> u32 {
    // GNU R's loop: `while (*p++) k = 11 * k + (unsigned int) *p;`
    // On x86-64 Linux `char` is signed, so bytes >= 0x80 sign-extend before
    // casting to `unsigned int`.
    let mut h: u32 = 0;
    for idx in 0..p.len() {
        if p[idx] == 0 {
            break;
        }
        let next = p.get(idx + 1).copied().unwrap_or(0);
        h = h.wrapping_mul(11).wrapping_add((next as i8) as i32 as u32);
    }
    scatter_bits(h, k)
}

#[inline(always)]
fn mix_key(key: &mut u32, h: u32) {
    *key ^= h;
    *key = key.wrapping_mul(97);
}

#[inline(always)]
fn cplx_hash_bits(z: Rcomplex, k: i32) -> u32 {
    let (mut r, mut im) = (if z.r == 0.0 { 0.0 } else { z.r }, if z.i == 0.0 { 0.0 } else { z.i });
    if robigo_text::is_na(r) || robigo_text::is_na(im) {
        r = robigo_text::NA_REAL;
        im = robigo_text::NA_REAL;
    } else if r.is_nan() || im.is_nan() {
        r = f64::NAN;
        im = f64::NAN;
    }
    let (a, b) = (r.to_bits(), im.to_bits());
    scatter_bits((a as u32) ^ ((a >> 32) as u32) ^ (b as u32) ^ ((b >> 32) as u32), k)
}

// R: unique.c:vhash_one
fn vhash_one_impl(cx: &Cx, x: Ref<'_>, k: i32, use_utf8: bool, use_clo_env: bool, extptr_as_ref: bool) -> u32 {
    if x.sexptype() == ENVSXP {
        return scatter_bits(ptrhash(x), k);
    }
    let len = crate::coerce::xlength(x) as u32;
    let mut key: u32 = (x.is_object() as u32) + 2 * (x.sexptype() as u32) + 100u32.wrapping_mul(len);
    match x.view() {
        View::Lgl(v) => {
            for i in 0..v.len() {
                let xi = v.get(i).0;
                mix_key(&mut key, if xi == NA_INTEGER { 2 } else { xi as u32 });
            }
        }
        View::Int(v) => {
            for i in 0..v.len() {
                let xi = v.get(i);
                mix_key(&mut key, if xi == NA_INTEGER { 0 } else { scatter_bits(xi as u32, k) });
            }
        }
        View::Real(v) => {
            for i in 0..v.len() {
                let b = real_key(v.get(i));
                mix_key(&mut key, scatter_bits((b as u32).wrapping_add((b >> 32) as u32), k));
            }
        }
        View::Cplx(v) => {
            for i in 0..v.len() {
                mix_key(&mut key, cplx_hash_bits(v.get(i), k));
            }
        }
        View::Str(v) => {
            for i in 0..v.len() {
                let c = v.get(i);
                let h = if use_utf8 {
                    let bytes = utf8_bytes(cx, c);
                    shash_bytes(&bytes, k)
                } else {
                    scatter_bits(ptrhash(c.as_ref()), k)
                };
                mix_key(&mut key, h);
            }
        }
        View::Raw(v) => {
            for i in 0..v.len() {
                mix_key(&mut key, scatter_bits(v.get(i) as u32, k));
            }
        }
        View::List(v) | View::Expr(v) => {
            for i in 0..v.len() {
                mix_key(&mut key, vhash_one_impl(cx, v.get(i), k, use_utf8, use_clo_env, extptr_as_ref));
            }
        }
        View::Lang(_) | View::Pairlist(_) => {
            let mut c = x.as_cons();
            while let Some(cell) = c {
                mix_key(&mut key, vhash_one_impl(cx, cell.car(), k, use_utf8, use_clo_env, extptr_as_ref));
                c = cell.cdr().as_cons();
            }
        }
        View::Closure(c) => {
            mix_key(
                &mut key,
                vhash_one_impl(cx, crate::bytecode::expr(cx, c.body()), k, use_utf8, use_clo_env, extptr_as_ref),
            );
            if use_clo_env {
                mix_key(&mut key, vhash_one_impl(cx, c.env(), k, use_utf8, use_clo_env, extptr_as_ref));
            }
        }
        View::Sym(_) => {
            key = key.wrapping_mul(ptrhash(x));
            key = key.wrapping_mul(97);
        }
        View::Char(_) => {
            if !use_utf8 {
                key = key.wrapping_mul(ptrhash(x));
            }
            key = key.wrapping_mul(97);
        }
        View::ExtPtr(p) => {
            let ptr_h = if extptr_as_ref {
                ptrhash(x)
            } else {
                let z = p.addr() as usize as u64;
                (z as u32) ^ ((z >> 32) as u32)
            };
            key ^= ptr_h;
            key = key.wrapping_mul(97);
        }
        _ => {}
    }
    scatter_bits(key, k)
}

// Rooted `vhash_one` for `do_vhash`: supports all own and package ALTREP
// vectors (via `altrep_length` / `alt*_elt`) and checks the C stack before
// recursing on lists, expressions, calls, and pairlists (`R_CheckStack`).
// R: unique.c:vhash_one
fn vhash_one_mut(
    cx: &mut Cx,
    x: Root<'_>,
    k: i32,
    use_utf8: bool,
    use_clo_env: bool,
    extptr_as_ref: bool,
) -> RResult<u32> {
    let (st, is_obj, is_alt) = {
        let v = x.bind(cx);
        (v.sexptype(), v.is_object(), v.needs_rooted_altrep())
    };
    if st == ENVSXP {
        return Ok(scatter_bits(ptrhash(x.bind(cx)), k));
    }
    let len = if is_alt { cx.altrep_length(x)? } else { crate::coerce::xlength(x.bind(cx)) };
    let mut key: u32 = (is_obj as u32) + 2 * (st as u32) + 100u32.wrapping_mul(len as u32);
    if is_alt {
        match st {
            LGLSXP => {
                for i in 0..len {
                    let xi = cx.altlogical_elt(x, i)?;
                    mix_key(&mut key, if xi == NA_INTEGER { 2 } else { xi as u32 });
                }
            }
            INTSXP => {
                for i in 0..len {
                    let xi = cx.altinteger_elt(x, i)?;
                    mix_key(&mut key, if xi == NA_INTEGER { 0 } else { scatter_bits(xi as u32, k) });
                }
            }
            REALSXP => {
                for i in 0..len {
                    let b = real_key(cx.altreal_elt(x, i)?);
                    mix_key(&mut key, scatter_bits((b as u32).wrapping_add((b >> 32) as u32), k));
                }
            }
            CPLXSXP => {
                for i in 0..len {
                    let z = cx.altcomplex_elt(x, i)?;
                    mix_key(&mut key, cplx_hash_bits(z, k));
                }
            }
            RAWSXP => {
                for i in 0..len {
                    let b = cx.altraw_elt(x, i)?;
                    mix_key(&mut key, scatter_bits(b as u32, k));
                }
            }
            STRSXP => {
                for i in 0..len {
                    let h = cx.scope(|cx, inner| {
                        let ch = inner.capture(cx, |cx, o| cx.altstring_elt_root(x, i, o))?;
                        let cv = ch.bind(cx);
                        let c = cv.as_char().expect("robigo: ALTSTRING_ELT returned CHARSXP");
                        Ok(if use_utf8 {
                            let bytes = utf8_bytes(cx, c);
                            shash_bytes(&bytes, k)
                        } else {
                            scatter_bits(ptrhash(c.as_ref()), k)
                        })
                    })?;
                    mix_key(&mut key, h);
                }
            }
            VECSXP | EXPRSXP => {
                cx.check_c_stack()?;
                for i in 0..len {
                    let h = cx.scope(|cx, inner| {
                        let elem = inner.capture(cx, |cx, o| cx.altlist_elt(x, i, o))?;
                        vhash_one_mut(cx, elem, k, use_utf8, use_clo_env, extptr_as_ref)
                    })?;
                    mix_key(&mut key, h);
                }
            }
            // R: unique.c:vhash_one, altrep.c — all 8 ALTREP vector SEXPTYPEs
            // are handled above; no other SEXPTYPE has ALTREP elements in GNU R.
            _ => {}
        }
        return Ok(scatter_bits(key, k));
    }

    match st {
        LGLSXP => {
            let v = x.bind(cx).as_vector::<Lgl>().unwrap();
            for i in 0..v.len() {
                let xi = v.get(i).0;
                mix_key(&mut key, if xi == NA_INTEGER { 2 } else { xi as u32 });
            }
        }
        INTSXP => {
            let v = x.bind(cx).as_vector::<i32>().unwrap();
            for i in 0..v.len() {
                let xi = v.get(i);
                mix_key(&mut key, if xi == NA_INTEGER { 0 } else { scatter_bits(xi as u32, k) });
            }
        }
        REALSXP => {
            let v = x.bind(cx).as_vector::<f64>().unwrap();
            for i in 0..v.len() {
                let b = real_key(v.get(i));
                mix_key(&mut key, scatter_bits((b as u32).wrapping_add((b >> 32) as u32), k));
            }
        }
        CPLXSXP => {
            let v = x.bind(cx).as_vector::<Rcomplex>().unwrap();
            for i in 0..v.len() {
                mix_key(&mut key, cplx_hash_bits(v.get(i), k));
            }
        }
        STRSXP => {
            let v = x.bind(cx).as_vector::<Char<'_>>().unwrap();
            for i in 0..v.len() {
                let c = v.get(i);
                let h = if use_utf8 {
                    let bytes = utf8_bytes(cx, c);
                    shash_bytes(&bytes, k)
                } else {
                    scatter_bits(ptrhash(c.as_ref()), k)
                };
                mix_key(&mut key, h);
            }
        }
        RAWSXP => {
            let v = x.bind(cx).as_vector::<u8>().unwrap();
            for i in 0..v.len() {
                mix_key(&mut key, scatter_bits(v.get(i) as u32, k));
            }
        }
        VECSXP | EXPRSXP => {
            cx.check_c_stack()?;
            for i in 0..len {
                let h = cx.scope(|cx, inner| {
                    let elem = inner.root(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                    vhash_one_mut(cx, elem, k, use_utf8, use_clo_env, extptr_as_ref)
                })?;
                mix_key(&mut key, h);
            }
        }
        LANGSXP | LISTSXP => {
            cx.check_c_stack()?;
            cx.scope(|cx, s| {
                let mut cur = x;
                loop {
                    let has_next = cx.scope(|cx, inner| {
                        let (car, has_next) = {
                            let v = cur.bind(cx);
                            let Some(cell) = v.as_cons() else { return Ok(None) };
                            (inner.root(cx, cell.car()), cell.cdr().as_cons().is_some())
                        };
                        let h = vhash_one_mut(cx, car, k, use_utf8, use_clo_env, extptr_as_ref)?;
                        mix_key(&mut key, h);
                        Ok(Some(has_next))
                    })?;
                    match has_next {
                        Some(true) => {
                            let next = cur.bind(cx).as_cons().unwrap().cdr();
                            cur = s.root(cx, next);
                        }
                        _ => break,
                    }
                }
                Ok(())
            })?;
        }
        CLOSXP => {
            cx.scope(|cx, s| {
                let (body, clo_env) = {
                    let v = x.bind(cx);
                    let View::Closure(c) = v.view() else { unreachable!("robigo: CLOSXP") };
                    (s.root(cx, crate::bytecode::expr(cx, c.body())), s.root(cx, c.env()))
                };
                let hb = vhash_one_mut(cx, body, k, use_utf8, use_clo_env, extptr_as_ref)?;
                mix_key(&mut key, hb);
                if use_clo_env {
                    let he = vhash_one_mut(cx, clo_env, k, use_utf8, use_clo_env, extptr_as_ref)?;
                    mix_key(&mut key, he);
                }
                Ok(())
            })?;
        }
        SYMSXP => {
            key = key.wrapping_mul(ptrhash(x.bind(cx)));
            key = key.wrapping_mul(97);
        }
        CHARSXP => {
            if !use_utf8 {
                key = key.wrapping_mul(ptrhash(x.bind(cx)));
            }
            key = key.wrapping_mul(97);
        }
        EXTPTRSXP => {
            let v = x.bind(cx);
            let View::ExtPtr(p) = v.view() else { unreachable!("robigo: EXTPTRSXP") };
            let ptr_h = if extptr_as_ref {
                ptrhash(v)
            } else {
                let z = p.addr() as usize as u64;
                (z as u32) ^ ((z >> 32) as u32)
            };
            key ^= ptr_h;
            key = key.wrapping_mul(97);
        }
        _ => {}
    }
    Ok(scatter_bits(key, k))
}

// R: unique.c:hash_identical
fn hash_identical(cx: &mut Cx, x: Root<'_>, k: i32, use_clo_env: bool) -> RResult<i32> {
    // using 31 seems to work reasonably
    let k = if k == 0 || k > 31 { 31 } else { k };
    // Hash all strings (including ASCII/bytes) by UTF-8 content so vhash stays
    // deterministic across copies and robigo's moving GC (uninterned CHARSXPs
    // do not share stable pointer addresses).
    let val = vhash_one_mut(cx, x, k, true, use_clo_env, true)? as i32;
    Ok(if val == NA_INTEGER {
        0
    } else if val < 0 {
        -val
    } else {
        val
    })
}

// R: unique.c:do_vhash
pub fn do_vhash(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // names.c arity is -1; GNU R never calls checkArity here and reads missing
    // arguments as R_NilValue.
    let n = args.len();
    let k = if n >= 2 && args.get(cx, 1).sexptype() != NILSXP {
        crate::coerce::vector::as_integer_warn(cx, args.root(1))?
    } else {
        31
    };
    let use_clo_env = if n >= 3 && args.get(cx, 2).sexptype() != NILSXP {
        crate::util::as_bool2(cx, call, args.root(2))?
    } else {
        true
    };
    let val = cx.scope(|cx, s| {
        let x = if n >= 1 { args.root(0) } else { s.root(cx, cx.nil()) };
        hash_identical(cx, x, k, use_clo_env)
    })?;
    cx.build_scalar(out, val)
}

impl ListKeys<'_> {
    // R: unique.c:vhash_one
    fn vhash_one(&self, x: Ref<'_>, t: &Table) -> u32 {
        vhash_one_impl(self.cx, x, t.k as i32, self.use_utf8, false, false)
    }
}

impl Keys for ListKeys<'_> {
    fn len(&self) -> usize {
        self.v.len()
    }
    fn hash(&self, i: usize, t: &Table<'_>) -> usize {
        self.vhash_one(self.v[i], t) as usize
    }
    fn failed(&self) -> Option<NotYet> {
        self.err.get()
    }
    // R: unique.c:vequal
    fn eq(&self, i: usize, o: &Self, j: usize) -> bool {
        match compute_identical(self.cx, self.v[i], o.v[j], 0) {
            Ok(b) => b,
            Err(e) => {
                self.err.set(Some(e));
                false
            }
        }
    }
}

/// `duplicatedInit`'s `useUTF8`: whether any string of `x` (recursively in
/// lists, calls and closure bodies) carries a known encoding, before the
/// first "bytes" string.
// R: unique.c:duplicatedInit
fn any_known(x: Ref<'_>) -> Option<bool> {
    match x.view() {
        View::Str(v) => {
            let mut known = false;
            for &c in v.as_slice().unwrap() {
                match c.enc() {
                    Encoding::Bytes => return None,
                    Encoding::Latin1 | Encoding::Utf8 => known = true,
                    Encoding::Native => {}
                }
            }
            Some(known)
        }
        View::List(v) | View::Expr(v) => {
            let mut known = false;
            for i in 0..v.len() {
                known |= any_known(v.get(i))?;
            }
            Some(known)
        }
        View::Lang(_) | View::Pairlist(_) => {
            let mut known = false;
            let mut c = x.as_cons();
            while let Some(cell) = c {
                known |= any_known(cell.car())?;
                c = cell.cdr().as_cons();
            }
            Some(known)
        }
        View::Closure(c) => any_known(c.body()),
        _ => Some(false),
    }
}

enum Fail {
    Gc(NeedGc),
    Full,
    NotYet(NotYet),
}

impl From<NeedGc> for Fail {
    fn from(e: NeedGc) -> Fail {
        Fail::Gc(e)
    }
}

macro_rules! with_keys {
    ($cx:expr, $x:expr, $utf8:expr, |$k:ident| $body:expr) => {{
        let cx: &Cx = $cx;
        match $x.view() {
            View::Lgl(v) => {
                let $k = LglKeys(v.as_slice().unwrap());
                $body
            }
            View::Int(v) => {
                let $k = IntKeys(v.as_slice().unwrap());
                $body
            }
            View::Real(v) => {
                let $k = RealKeys(v.as_slice().unwrap());
                $body
            }
            View::Cplx(v) => {
                let $k = CplxKeys(v.as_slice().unwrap());
                $body
            }
            View::Raw(v) => {
                let $k = RawKeys(v.as_slice().unwrap());
                $body
            }
            View::Str(v) => {
                let $k = StrKeys::new(cx, v.as_slice().unwrap(), $utf8);
                $body
            }
            View::List(v) | View::Expr(v) => {
                let $k = ListKeys { v: v.as_slice().unwrap(), cx, use_utf8: $utf8, err: Cell::new(None) };
                $body
            }
            _ => unreachable!("robigo: a vector"),
        }
    }};
}

// R: unique.c:duplicated3
fn duplicated_flags<'g, K: Keys>(
    cx: &'g Cx,
    x: &K,
    incomp: Option<&K>,
    from_last: bool,
    nmax: Option<usize>,
) -> Result<FreshVec<'g, Lgl>, Fail> {
    let n = x.len();
    let mut t = x.table(cx, nmax)?;
    let mut ans = if from_last {
        let mut ans = cx.alloc_vector::<Lgl>(n)?;
        let v = ans.as_mut_slice();
        for i in (0..n).rev() {
            v[i] = Lgl(t.is_dup(x, i).map_err(|_| Fail::Full)? as i32);
        }
        ans
    } else {
        // each flag written once, in order, as the vector is made (GNU R's
        // allocVector does not clear it either)
        // (a full table ends the fill: no more lookups)
        cx.alloc_try_with(n, |i| t.is_dup(x, i).map(|d| Lgl(d as i32)))?.map_err(|_| Fail::Full)?
    };
    let v = ans.as_mut_slice();
    if let Some(inc) = incomp {
        for i in 0..n {
            if v[i].0 != 0 && (0..inc.len()).any(|j| x.eq(i, inc, j)) {
                v[i] = Lgl(0);
            }
        }
    }
    if let Some(e) = x.failed() {
        return Err(Fail::NotYet(e));
    }
    Ok(ans)
}

fn any_duplicated<K: Keys>(cx: &Cx, x: &K, incomp: Option<&K>, from_last: bool) -> Result<usize, Fail> {
    let n = x.len();
    let mut t = x.table(cx, None)?;
    for k in 0..n {
        let i = if from_last { n - 1 - k } else { k };
        if t.is_dup(x, i).map_err(|_| Fail::Full)? {
            let excluded = incomp.is_some_and(|inc| (0..inc.len()).any(|j| x.eq(i, inc, j)));
            if !excluded {
                return Ok(i + 1);
            }
        }
    }
    if let Some(e) = x.failed() {
        return Err(Fail::NotYet(e));
    }
    Ok(0)
}

// R: unique.c:duplicated
pub fn duplicated(cx: &mut Cx, x: Root<'_>, from_last: bool, out: Out<'_>) -> RResult<()> {
    let n = crate::coerce::xlength(x.bind(cx));
    if n == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<Lgl>(0)?.finish().into()));
    }
    if !attrib::is_vector(x.bind(cx)) {
        return Err(cx.error("duplicated() applies only to vectors"));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, "duplicated() of a package ALTREP vector"));
    }
    if x.bind(cx).is_altrep() {
        cx.materialize(x)?;
    }
    cx.build_with(out, |cx| {
        let xv = x.bind(cx);
        let utf8 = any_known(xv).unwrap_or(false);
        let res: Result<Ref<'_>, Fail> =
            (|| Ok(with_keys!(cx, xv, utf8, |k| duplicated_flags(cx, &k, None, from_last, None))?.finish().into()))();
        match res {
            Ok(r) => Ok(Built::done(r)),
            Err(Fail::Gc(e)) => Err(e),
            Err(Fail::Full) => Ok(Built::fail(Diag::error("hash table is full"))),
            Err(Fail::NotYet(e)) => Ok(Built::fail(Diag::error(format!("robigo: {} is not implemented yet", e.0)))),
        }
    })
}

/// `.Internal(duplicated(x, incomparables, fromLast, nmax))` (`CODE` 0),
/// `unique(...)` (1), `anyDuplicated(x, incomparables, fromLast)` (2).
// R: unique.c:do_duplicated
pub fn do_duplicated<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = [crate::row!("duplicated", true), crate::row!("unique", true), crate::row!("anyDuplicated", true)]
        [CODE as usize];
    row.check_arity(cx, call, args)?;
    let name = row.name;
    let (x, incomp) = (args.root(0), args.root(1));
    if crate::coerce::xlength(args.get(cx, 2)) < 1 {
        return Err(cx.error("'fromLast' must be length 1"));
    }
    let fl = crate::util::as_logical(cx, args.get(cx, 2));
    if fl == i32::MIN {
        return Err(cx.error("'fromLast' must be TRUE or FALSE"));
    }
    let from_last = fl != 0;
    let n = crate::coerce::xlength(x.bind(cx));
    if n == 0 {
        let t = x.bind(cx).sexptype();
        return cx.build(out, |cx| {
            Ok(match CODE {
                0 => cx.alloc_vector::<Lgl>(0)?.finish().into(),
                1 => empty_of(cx, t)?,
                _ => cx.alloc_copy(&[0i32])?.finish().into(),
            })
        });
    }
    if !attrib::is_vector(x.bind(cx)) {
        return Err(cx.error(&format!("{name}() applies only to vectors")));
    }
    // Parse and validate `nmax` before the `n == 1` fast path so invalid
    // `nmax` still errors on length-1 input (R: unique.c:do_duplicated).
    let mut nmax = None;
    if CODE <= 1 {
        let (v, w) = as_integer(cx, args.get(cx, 3)).map_err(|m| cx.error_bytes(&m))?;
        crate::coerce::vector::coercion_warning(cx, w)?;
        if v != NA_INTEGER {
            if v <= 0 {
                return Err(cx.error("'nmax' must be positive"));
            }
            nmax = Some(v as usize);
        }
    }
    if x.bind(cx).needs_rooted_altrep() || incomp.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), &format!("{name}() of a package ALTREP vector")));
    }
    let use_incomp = {
        let inc = incomp.bind(cx);
        let len = crate::coerce::xlength(inc);
        len > 0 && !(inc.sexptype() == LGLSXP && len == 1 && inc.as_vector::<Lgl>().is_some_and(|v| v.get(0).0 == 0))
    };
    // Duplicated's one element: ScalarLogical(FALSE), the shared value
    // R: unique.c:Duplicated
    if CODE == 0 && !use_incomp && n == 1 {
        return cx.scalar_logical(out, 0);
    }
    // R: unique.c:any_duplicated / sorted_any_duplicated — O(1) for compact
    // sequences and O(n) linear scan (zero hash table) for sorted vectors.
    if CODE == 2 && !use_incomp {
        if let Some(ind) = fast_any_duplicated(x.bind(cx), from_last) {
            return cx.build(out, |cx| {
                Ok(if ind > i32::MAX as usize {
                    cx.alloc_copy(&[ind as f64])?.finish().into()
                } else {
                    cx.alloc_copy(&[ind as i32])?.finish().into()
                })
            });
        }
    }
    if x.bind(cx).is_altrep() {
        // R: unique.c:duplicated allocates the LGLSXP(n) flag vector before
        // expanding/hashing `x` (so huge compact sequences fail with LGLSXP's size).
        if CODE <= 1 && n > (1 << 24) {
            cx.scope(|cx, s| {
                let o = s.out(cx);
                cx.build(o, |cx| Ok(cx.alloc_vector::<Lgl>(n)?.finish().into()))
            })?;
        }
        cx.materialize(x)?;
    }
    if incomp.bind(cx).is_altrep() {
        cx.materialize(incomp)?;
    }
    let run_dup = |cx: &mut Cx, inc_root: Option<Root<'_>>, out: Out<'_>| -> RResult<()> {
        cx.build_with(out, |cx| {
            let xv = x.bind(cx);
            let utf8 = any_known(xv).unwrap_or(false);
            let inc = inc_root.map(|r| r.bind(cx));
            let res: Result<Ref<'_>, Fail> = (|| {
                if CODE == 2 {
                    let ind = match inc {
                        None => with_keys!(cx, xv, utf8, |k| any_duplicated(cx, &k, None, from_last))?,
                        Some(iv) => with_keys!(cx, xv, utf8, |k| {
                            with_same_keys(cx, iv, &k, utf8, |kk| any_duplicated(cx, &k, Some(kk), from_last))
                        })?,
                    };
                    return Ok(if ind > i32::MAX as usize {
                        cx.alloc_copy(&[ind as f64])?.finish().into()
                    } else {
                        cx.alloc_copy(&[ind as i32])?.finish().into()
                    });
                }
                let dup = match inc {
                    None => with_keys!(cx, xv, utf8, |k| duplicated_flags(cx, &k, None, from_last, nmax))?,
                    Some(iv) => with_keys!(cx, xv, utf8, |k| {
                        with_same_keys(cx, iv, &k, utf8, |kk| duplicated_flags(cx, &k, Some(kk), from_last, nmax))
                    })?,
                };
                if CODE == 0 {
                    return Ok(dup.finish().into());
                }
                Ok(keep_unique(cx, xv, dup.as_slice())?)
            })();
            match res {
                Ok(r) => Ok(Built::done(r)),
                Err(Fail::Gc(e)) => Err(e),
                Err(Fail::Full) => Ok(Built::fail(Diag::error("hash table is full"))),
                Err(Fail::NotYet(e)) => Ok(Built::fail(Diag::error(format!("robigo: {} is not implemented yet", e.0)))),
            }
        })
    };
    if use_incomp && incomp.bind(cx).sexptype() != x.bind(cx).sexptype() {
        let xv_ty = x.bind(cx).sexptype();
        return cx.scope(|cx, s| {
            let inc = s.capture(cx, |cx, o| coerce_vector(cx, incomp, xv_ty, o))?;
            run_dup(cx, Some(inc), out)
        });
    }
    run_dup(cx, use_incomp.then_some(incomp), out)
}

// R: unique.c:any_duplicated
pub fn any_duplicated_of(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    any_duplicated_c(cx, x, false)
}

// R: unique.c:any_duplicated
pub fn any_duplicated_c(cx: &mut Cx, x: Root<'_>, from_last: bool) -> RResult<usize> {
    any_duplicated_with(cx, x, None, from_last)
}

// R: unique.c:any_duplicated3
pub fn any_duplicated3_c(cx: &mut Cx, x: Root<'_>, incomp: Root<'_>, from_last: bool) -> RResult<usize> {
    if !attrib::is_vector(x.bind(cx)) {
        return Err(cx.error("'duplicated' applies only to vectors"));
    }
    if crate::coerce::xlength(incomp.bind(cx)) == 0 {
        return Err(cx.error("any_duplicated3(., <0-length incomp>)"));
    }
    if incomp.bind(cx).sexptype() != x.bind(cx).sexptype() {
        let xv_ty = x.bind(cx).sexptype();
        return cx.scope(|cx, s| {
            let inc = s.capture(cx, |cx, o| coerce_vector(cx, incomp, xv_ty, o))?;
            any_duplicated_with(cx, x, Some(inc), from_last)
        });
    }
    any_duplicated_with(cx, x, Some(incomp), from_last)
}

fn fast_any_duplicated(x: Ref<'_>, from_last: bool) -> Option<usize> {
    // Compact sequences with nonzero increment in exact integer range have no duplicates (O(1)).
    if x.is_compact_seq() {
        let (n, n1, inc) = x.compact_info();
        if n <= 1 {
            return Some(0);
        }
        if x.sexptype() == INTSXP && inc != 0.0 {
            return Some(0);
        }
        if x.sexptype() == REALSXP && inc != 0.0 {
            let last = n1 + inc * (n - 1) as f64;
            // Below 2^53 every integer double is exact, so consecutive values differ by |inc| >= 1.
            if inc.abs() >= 1.0 && n1.abs() < 9_007_199_254_740_992.0 && last.abs() < 9_007_199_254_740_992.0 {
                return Some(0);
            }
        }
    }
    let srt = x.known_sorted()?;
    if !matches!(srt, -2 | -1 | 1 | 2) {
        return None;
    }
    // R: unique.c:sorted_any_duplicated — linear scan of adjacent elements, zero hash table.
    match x.view() {
        View::Int(v) => {
            let s = v.dataptr_or_null()?;
            if s.len() <= 1 {
                return Some(0);
            }
            if from_last {
                for i in (0..s.len() - 1).rev() {
                    if s[i] == s[i + 1] {
                        return Some(i + 1);
                    }
                }
            } else {
                for i in 1..s.len() {
                    if s[i] == s[i - 1] {
                        return Some(i + 1);
                    }
                }
            }
            Some(0)
        }
        View::Real(v) => {
            let s = v.dataptr_or_null()?;
            let n = s.len();
            if n <= 1 {
                return Some(0);
            }
            let na1st = matches!(srt, 2 | -2);
            let numnas = if na1st {
                s.iter().take_while(|x| x.is_nan()).count()
            } else {
                s.iter().rev().take_while(|x| x.is_nan()).count()
            };
            let napivot = n - numnas;
            let scan_nans = |start: usize, count: usize, rev: bool| -> usize {
                if count <= 1 {
                    return 0;
                }
                let (mut seen_na, mut seen_nan) = (false, false);
                if rev {
                    for i in (start..start + count).rev() {
                        if robigo_text::is_na(s[i]) {
                            if seen_na {
                                return i + 1;
                            }
                            seen_na = true;
                        } else {
                            if seen_nan {
                                return i + 1;
                            }
                            seen_nan = true;
                        }
                    }
                } else {
                    for (off, &val) in s[start..start + count].iter().enumerate() {
                        if robigo_text::is_na(val) {
                            if seen_na {
                                return start + off + 1;
                            }
                            seen_na = true;
                        } else {
                            if seen_nan {
                                return start + off + 1;
                            }
                            seen_nan = true;
                        }
                    }
                }
                0
            };
            let scan_nonnans = |start: usize, count: usize, rev: bool| -> usize {
                if count <= 1 {
                    return 0;
                }
                if rev {
                    for i in (start..start + count - 1).rev() {
                        if s[i] == s[i + 1] {
                            return i + 1;
                        }
                    }
                } else {
                    for i in start + 1..start + count {
                        if s[i] == s[i - 1] {
                            return i + 1;
                        }
                    }
                }
                0
            };
            let ind = if from_last {
                if na1st {
                    let r = scan_nonnans(numnas, napivot, true);
                    if r != 0 { r } else { scan_nans(0, numnas, true) }
                } else {
                    let r = scan_nans(napivot, numnas, true);
                    if r != 0 { r } else { scan_nonnans(0, napivot, true) }
                }
            } else if na1st {
                let r = scan_nans(0, numnas, false);
                if r != 0 { r } else { scan_nonnans(numnas, napivot, false) }
            } else {
                let r = scan_nonnans(0, napivot, false);
                if r != 0 { r } else { scan_nans(napivot, numnas, false) }
            };
            Some(ind)
        }
        _ => None,
    }
}

fn any_duplicated_with(cx: &mut Cx, x: Root<'_>, incomp: Option<Root<'_>>, from_last: bool) -> RResult<usize> {
    if !attrib::is_vector(x.bind(cx)) {
        return Err(cx.error("'duplicated' applies only to vectors"));
    }
    if x.bind(cx).needs_rooted_altrep() || incomp.is_some_and(|inc| inc.bind(cx).needs_rooted_altrep()) {
        return Err(not_yet(cx, None, "any_duplicated() of a package ALTREP vector"));
    }
    if crate::coerce::xlength(x.bind(cx)) == 0 {
        return Ok(0);
    }
    if incomp.is_none()
        && let Some(ind) = fast_any_duplicated(x.bind(cx), from_last)
    {
        return Ok(ind);
    }
    if x.bind(cx).is_altrep() {
        cx.materialize(x)?;
    }
    if let Some(inc) = incomp
        && inc.bind(cx).is_altrep()
    {
        cx.materialize(inc)?;
    }
    let mut retried = None;
    loop {
        let r = {
            let cx = &*cx;
            let xv = x.bind(cx);
            let utf8 = any_known(xv).unwrap_or(false);
            match incomp.map(|r| r.bind(cx)) {
                None => with_keys!(cx, xv, utf8, |k| any_duplicated(cx, &k, None, from_last)),
                Some(iv) => with_keys!(cx, xv, utf8, |k| {
                    with_same_keys(cx, iv, &k, utf8, |kk| any_duplicated(cx, &k, Some(kk), from_last))
                }),
            }
        };
        match r {
            Ok(i) => return Ok(i),
            Err(Fail::Gc(e)) if retried != Some(e) => {
                cx.need_gc(e)?;
                retried = Some(e);
            }
            Err(Fail::Gc(e)) => return cx.retry_alloc(|_| Err::<usize, _>(e)),
            Err(Fail::Full) => return Err(cx.error("hash table is full")),
            Err(Fail::NotYet(e)) => return Err(not_yet(cx, None, e.0)),
        }
    }
}

fn with_same_keys<'g, K: Keys + SameKind<'g>, R>(
    cx: &'g Cx,
    v: Ref<'g>,
    _like: &K,
    utf8: bool,
    f: impl FnOnce(&K) -> R,
) -> R {
    let kk = K::of(cx, v, utf8);
    f(&kk)
}

trait SameKind<'g>: Sized {
    fn of(cx: &'g Cx, v: Ref<'g>, utf8: bool) -> Self;
}

impl<'g> SameKind<'g> for LglKeys<'g> {
    fn of(_: &'g Cx, v: Ref<'g>, _: bool) -> Self {
        LglKeys(v.as_vector::<Lgl>().unwrap().as_slice().unwrap())
    }
}
impl<'g> SameKind<'g> for IntKeys<'g> {
    fn of(_: &'g Cx, v: Ref<'g>, _: bool) -> Self {
        IntKeys(v.as_ints().unwrap())
    }
}
impl<'g> SameKind<'g> for RealKeys<'g> {
    fn of(_: &'g Cx, v: Ref<'g>, _: bool) -> Self {
        RealKeys(v.as_vector::<f64>().unwrap().as_slice().unwrap())
    }
}
impl<'g> SameKind<'g> for CplxKeys<'g> {
    fn of(_: &'g Cx, v: Ref<'g>, _: bool) -> Self {
        CplxKeys(v.as_vector::<Rcomplex>().unwrap().as_slice().unwrap())
    }
}
impl<'g> SameKind<'g> for RawKeys<'g> {
    fn of(_: &'g Cx, v: Ref<'g>, _: bool) -> Self {
        RawKeys(v.as_vector::<u8>().unwrap().as_slice().unwrap())
    }
}
impl<'g> SameKind<'g> for StrKeys<'g> {
    fn of(cx: &'g Cx, v: Ref<'g>, utf8: bool) -> Self {
        StrKeys::new(cx, v.as_vector::<Char<'g>>().unwrap().as_slice().unwrap(), utf8)
    }
}
impl<'g> SameKind<'g> for ListKeys<'g> {
    fn of(cx: &'g Cx, v: Ref<'g>, utf8: bool) -> Self {
        ListKeys { v: v.as_vector::<Ref<'g>>().unwrap().as_slice().unwrap(), cx, use_utf8: utf8, err: Cell::new(None) }
    }
}

fn empty_of(cx: &Cx, t: u8) -> Result<Ref<'_>, NeedGc> {
    Ok(match t {
        LGLSXP => cx.alloc_vector::<Lgl>(0)?.finish().into(),
        INTSXP => cx.alloc_vector::<i32>(0)?.finish().into(),
        REALSXP => cx.alloc_vector::<f64>(0)?.finish().into(),
        CPLXSXP => cx.alloc_vector::<Rcomplex>(0)?.finish().into(),
        RAWSXP => cx.alloc_vector::<u8>(0)?.finish().into(),
        STRSXP => cx.alloc_vector::<Char<'_>>(0)?.finish().into(),
        VECSXP => cx.alloc_vector::<Ref<'_>>(0)?.finish().into(),
        EXPRSXP => cx.alloc_expression(0)?.finish().into(),
        // NULL and the other zero-length objects: allocVector(NILSXP, 0)
        _ => cx.nil(),
    })
}

// R: unique.c:do_duplicated
fn keep_unique<'g>(cx: &'g Cx, x: Ref<'g>, dup: &[Lgl]) -> Result<Ref<'g>, NeedGc> {
    let k = dup.iter().filter(|d| d.0 == 0).count();
    // the kept indices, in order (GNU R's loop over `dup`)
    let kept = || dup.iter().enumerate().filter(|(_, d)| d.0 == 0).map(|(i, _)| i);
    let none = Attrs::new();
    macro_rules! plain {
        ($t:ty, $v:expr) => {{
            let v = $v.as_slice().unwrap();
            let mut r: FreshVec<'g, $t> = cx.alloc_vector(k)?;
            for (o, i) in r.as_mut_slice().iter_mut().zip(kept()) {
                *o = v[i];
            }
            none.apply(cx, &mut r)?;
            r.finish().into()
        }};
    }
    Ok(match x.view() {
        View::Lgl(v) => plain!(Lgl, v),
        View::Int(v) => plain!(i32, v),
        View::Real(v) => plain!(f64, v),
        View::Cplx(v) => plain!(Rcomplex, v),
        View::Raw(v) => plain!(u8, v),
        View::Str(v) => {
            let mut r = cx.alloc_vector::<Char<'g>>(k)?;
            for (j, i) in kept().enumerate() {
                r.set(j, v.get(i));
            }
            r.finish().into()
        }
        View::List(v) | View::Expr(v) => {
            let mut r = if x.sexptype() == EXPRSXP { cx.alloc_expression(k)? } else { cx.alloc_vector::<Ref<'g>>(k)? };
            for (j, i) in kept().enumerate() {
                r.set(j, v.get(i));
            }
            r.finish().into()
        }
        _ => unreachable!("robigo: a vector"),
    })
}

// R: unique.c:match_transform
fn match_transform(cx: &mut Cx, s: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sv = s.bind(cx);
    if !sv.is_object() {
        out.set(cx, sv);
        return Ok(());
    }
    if attrib::inherits(sv, b"factor") {
        return cx.build_with(out, |cx| match crate::coerce::vector::as_character_factor(cx, s.bind(cx))? {
            Ok(v) => Ok(Built::done(v)),
            Err(m) => Ok(Built::fail(Diag::error(m))),
        });
    }
    cx.scope(|cx, sc| {
        let call = sc.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let sym = cx.install(b"mtfrm")?;
                cx.lang2(sym.into(), s.bind(cx))
            })
        })?;
        let r = out.root();
        cx.eval(call, env, out)?;
        expand_operands(cx, &[r])
    })
}

/// [`match5`]'s operands that did not come through `.Internal(match())`'s
/// argument list (which delivers them expanded): the C API's and what an
/// `mtfrm()` method returns. The key readers take slices, so own compact
/// vectors are expanded (GNU R's INTEGER_RO/REAL_RO expand an ALTREP's
/// data the same way) and a package's class is refused.
fn expand_operands(cx: &mut Cx, ops: &[Root<'_>]) -> RResult<()> {
    for &v in ops {
        if v.bind(cx).own_class().is_some() {
            cx.materialize(v)?;
        }
        if v.bind(cx).needs_rooted_altrep() {
            return Err(not_yet(cx, None, "match() of a package ALTREP vector"));
        }
    }
    Ok(())
}

// R: unique.c:match5
fn match5(
    cx: &mut Cx,
    itable: Root<'_>,
    ix: Root<'_>,
    nmatch: i32,
    incomp: Option<Root<'_>>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let n = crate::coerce::xlength(ix.bind(cx));
    if n == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
    }
    if crate::coerce::xlength(itable.bind(cx)) == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_with(n, |_| nmatch)?.finish().into()));
    }
    // Hot path: non-objects already of the same non-coerced type (`<= STRSXP`)
    // and no incomparables — skip scope/coercion overhead completely.
    let (ix_obj, it_obj, ix_ty, it_ty) = {
        let (a, b) = (ix.bind(cx), itable.bind(cx));
        (a.is_object(), b.is_object(), a.sexptype(), b.sexptype())
    };
    if !ix_obj && !it_obj && ix_ty == it_ty && ix_ty <= STRSXP && incomp.is_none() {
        return match5_lookup(cx, itable, ix, ix_ty, n, nmatch, None, out);
    }
    let date_x_char_t = ix_obj && attrib::inherits(ix.bind(cx), b"Date") && is_valid_string(itable.bind(cx));
    let char_x_date_t = it_obj && attrib::inherits(itable.bind(cx), b"Date") && is_valid_string(ix.bind(cx));
    cx.scope(|cx, s| {
        let (x, table) = if date_x_char_t {
            let t_date = s.capture(cx, |cx, o| {
                let c = s.capture(cx, |cx, co| {
                    cx.build(co, |cx| {
                        let f = cx.install(b"as.Date.character")?;
                        let mut fmt = cx.alloc_vector::<Char<'_>>(1)?;
                        fmt.set(0, cx.mk_char(b"%Y-%m-%d", Encoding::Native)?);
                        cx.lang3(f.as_ref(), itable.bind(cx), fmt.finish().into())
                    })
                })?;
                cx.eval(c, env, o)
            })?;
            let t = s.capture(cx, |cx, o| match_transform(cx, t_date, env, o))?;
            let x = s.capture(cx, |cx, o| match_transform(cx, ix, env, o))?;
            (x, t)
        } else if char_x_date_t {
            let x_date = s.capture(cx, |cx, o| {
                let c = s.capture(cx, |cx, co| {
                    cx.build(co, |cx| {
                        let f = cx.install(b"as.Date.character")?;
                        let mut fmt = cx.alloc_vector::<Char<'_>>(1)?;
                        fmt.set(0, cx.mk_char(b"%Y-%m-%d", Encoding::Native)?);
                        cx.lang3(f.as_ref(), ix.bind(cx), fmt.finish().into())
                    })
                })?;
                cx.eval(c, env, o)
            })?;
            let x = s.capture(cx, |cx, o| match_transform(cx, x_date, env, o))?;
            let t = s.capture(cx, |cx, o| match_transform(cx, itable, env, o))?;
            (x, t)
        } else {
            let x = if ix_obj { s.capture(cx, |cx, o| match_transform(cx, ix, env, o))? } else { ix };
            let table = if it_obj { s.capture(cx, |cx, o| match_transform(cx, itable, env, o))? } else { itable };
            (x, table)
        };
        let (tx, tt) = (x.bind(cx).sexptype(), table.bind(cx).sexptype());
        let ty = if tx >= STRSXP || tt >= STRSXP { STRSXP } else { tx.max(tt) };
        let x = if tx == ty { x } else { s.capture(cx, |cx, o| coerce_vector(cx, x, ty, o))? };
        let table = if tt == ty { table } else { s.capture(cx, |cx, o| coerce_vector(cx, table, ty, o))? };
        // Recompute lengths after `match_transform` / `coerce_vector` (e.g. a
        // POSIXlt list has 11 fields before `mtfrm()` transforms it to N keys).
        let n = crate::coerce::xlength(x.bind(cx));
        if n == 0 {
            return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
        }
        if x.bind(cx).sexptype() == NILSXP || crate::coerce::xlength(table.bind(cx)) == 0 {
            return cx.build(out, |cx| Ok(cx.alloc_with(n, |_| nmatch)?.finish().into()));
        }
        let inc = match incomp {
            None => None,
            Some(i) if i.bind(cx).sexptype() == ty => Some(i),
            Some(i) => Some(s.capture(cx, |cx, o| coerce_vector(cx, i, ty, o))?),
        };
        match5_lookup(cx, table, x, ty, n, nmatch, inc, out)
    })
}

/// C API `matchE(itable, ix, nmatch, env)` (`Rf_matchE`; `Rf_match` passes
/// the base environment): [`match5`] without incomparables. Unlike
/// `.Internal(match())` it neither checks for vector arguments nor coerces
/// `nmatch`.
// R: unique.c:matchE
pub fn match_e(cx: &mut Cx, itable: Root<'_>, ix: Root<'_>, nmatch: i32, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    expand_operands(cx, &[itable, ix])?;
    match5(cx, itable, ix, nmatch, None, env, out)
}

#[allow(clippy::too_many_arguments)]
fn match5_lookup(
    cx: &mut Cx,
    table: Root<'_>,
    x: Root<'_>,
    ty: u8,
    n: usize,
    nmatch: i32,
    inc: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    cx.build_with(out, |cx| {
        let (table, x) = (table.bind(cx), x.bind(cx));
        let inc = inc.map(|r| r.bind(cx));
        if x.sexptype() == NILSXP {
            // both NULL-typed (lengths checked above): nothing to match
            return Ok(Built::done(cx.alloc_with(n, |_| nmatch)?.finish()));
        }
        // the scalar case, for speed only
        if n == 1 && inc.is_none() {
            let val = scalar_match(cx, table, x, nmatch)?;
            return Ok(Built::done(cx.alloc_copy(&[val])?.finish()));
        }
        // useBytes / useUTF8 over x, then the table
        let utf8 = if ty == STRSXP {
            let mut use_bytes = false;
            let mut use_utf8 = false;
            for v in [x, table] {
                if use_bytes {
                    break;
                }
                for &c in v.as_vector::<Char<'_>>().unwrap().as_slice().unwrap() {
                    match c.enc() {
                        Encoding::Bytes => {
                            use_bytes = true;
                            use_utf8 = false;
                            break;
                        }
                        Encoding::Latin1 | Encoding::Utf8 => use_utf8 = true,
                        Encoding::Native => {}
                    }
                }
            }
            use_utf8
        } else {
            false
        };
        let mut ans = cx.alloc_vector::<i32>(n)?;
        {
            let out = ans.as_mut_slice();
            macro_rules! run {
                ($k:ty) => {{
                    let tk = <$k>::of(cx, table, utf8);
                    let xk = <$k>::of(cx, x, utf8);
                    let mut t = tk.table(cx, None)?;
                    for i in 0..tk.len() {
                        let _ = t.is_dup(&tk, i);
                    }
                    if let Some(iv) = inc {
                        let ik = <$k>::of(cx, iv, utf8);
                        for i in 0..ik.len() {
                            t.remove(&tk, &ik, i);
                        }
                    }
                    for (i, o) in out.iter_mut().enumerate() {
                        *o = t.lookup(&tk, &xk, i, nmatch);
                    }
                    if let Some(e) = tk.failed().or(xk.failed()) {
                        return Ok(Built::fail(Diag::error(format!("robigo: {} is not implemented yet", e.0))));
                    }
                }};
            }
            match ty {
                LGLSXP => run!(LglKeys<'_>),
                INTSXP => run!(IntKeys<'_>),
                REALSXP => run!(RealKeys<'_>),
                CPLXSXP => run!(CplxKeys<'_>),
                RAWSXP => run!(RawKeys<'_>),
                STRSXP => run!(StrKeys<'_>),
                _ => run!(ListKeys<'_>),
            }
        }
        Ok(Built::done(ans.finish()))
    })
}

fn is_valid_string(x: Ref<'_>) -> bool {
    x.as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty())
}

/// `match5`'s scalar case: a linear scan of the table.
// (out of line, as when match5 called it too: inlined into match5_lookup's
// build closure it costs about 24 instructions more per call, callgrind)
#[inline(never)]
fn scalar_match(cx: &Cx, table: Ref<'_>, x: Ref<'_>, nmatch: i32) -> Result<i32, NeedGc> {
    let pos = match (x.view(), table.view()) {
        (View::Str(a), View::Str(t)) => {
            let xv = a.get(0);
            t.as_slice().unwrap().iter().position(|&c| crate::identical::seql(cx, c, xv))
        }
        (View::Lgl(a), View::Lgl(t)) => t.as_slice().unwrap().iter().position(|&c| c == a.get(0)),
        (View::Int(a), View::Int(t)) => t.as_slice().unwrap().iter().position(|&c| c == a.get(0)),
        (View::Real(a), View::Real(t)) => {
            let xv = a.get(0);
            let xv = if xv == 0.0 { 0.0 } else { xv };
            let tp = t.as_slice().unwrap();
            if robigo_text::is_na(xv) {
                tp.iter().position(|&c| robigo_text::is_na(c))
            } else if xv.is_nan() {
                tp.iter().position(|&c| c.is_nan() && !robigo_text::is_na(c))
            } else {
                tp.iter().position(|&c| c == xv)
            }
        }
        (View::Cplx(a), View::Cplx(t)) => t.as_slice().unwrap().iter().position(|&c| cplx_eq(c, a.get(0))),
        (View::Raw(a), View::Raw(t)) => t.as_slice().unwrap().iter().position(|&c| c == a.get(0)),
        // a list (VECSXP) scalar: no fast case in GNU R's switch
        (View::List(_), View::List(_)) | (View::Expr(_), View::Expr(_)) => {
            let tk = ListKeys::of(cx, table, false);
            let xk = ListKeys::of(cx, x, false);
            let mut t = tk.table(cx, None)?;
            for i in 0..tk.len() {
                let _ = t.is_dup(&tk, i);
            }
            return Ok(t.lookup(&tk, &xk, 0, nmatch));
        }
        _ => None,
    };
    Ok(pos.map_or(nmatch, |p| p as i32 + 1))
}

// R: unique.c:do_match
pub fn do_match(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("match", true).check_arity(cx, call, args)?;
    let ok = |x: Ref<'_>| x.is_object() || attrib::is_vector(x) || x.sexptype() == NILSXP;
    if !ok(args.get(cx, 0)) || !ok(args.get(cx, 1)) {
        return Err(cx.error("'match' requires vector arguments"));
    }
    if args.get(cx, 0).needs_rooted_altrep() || args.get(cx, 1).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "match() of a package ALTREP vector"));
    }
    let (nomatch, w) = as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    let incomp = args.root(3);
    let use_incomp = {
        let inc = incomp.bind(cx);
        !(inc.sexptype() == NILSXP
            || (crate::coerce::xlength(inc) == 1
                && inc.sexptype() == LGLSXP
                && inc.as_vector::<Lgl>().is_some_and(|v| v.get(0).0 == 0)))
    };
    let (x, table) = (args.root(0), args.root(1));
    match5(cx, table, x, nomatch, use_incomp.then_some(incomp), env, out)
}

// R: unique.c:do_pmatch, do_charmatch. A single bytes string switches
// both vectors to byte comparison. Otherwise translate only when some
// string has a known encoding. Native and already UTF-8 bytes stay borrowed.
fn match_strings<'g>(
    cx: &'g Cx,
    input: &[Char<'g>],
    target: &[Char<'g>],
) -> (bool, impl Fn(Char<'g>) -> Cow<'g, [u8]>) {
    let mut utf8 = false;
    for c in input.iter().chain(target) {
        match c.enc() {
            Encoding::Bytes => {
                utf8 = false;
                break;
            }
            Encoding::Latin1 | Encoding::Utf8 => utf8 = true,
            Encoding::Native => {}
        }
    }
    (utf8, move |c| if utf8 { utf8_bytes(cx, c) } else { Cow::Borrowed(c.bytes()) })
}

// R: unique.c:do_pmatch
pub fn do_pmatch(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("pmatch", true).check_arity(cx, call, args)?;
    let (no_match, w) = as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    let dups_ok = crate::util::as_logical(cx, args.get(cx, 3));
    if dups_ok == i32::MIN {
        return Err(cx.error("invalid 'duplicates.ok' argument"));
    }
    let no_dups = dups_ok == 0;
    let (input, target) = (args.get(cx, 0), args.get(cx, 1));
    if input.sexptype() != STRSXP || target.sexptype() != STRSXP {
        return Err(cx.error("argument is not of mode character"));
    }
    if input.needs_rooted_altrep() || target.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "pmatch() of a package ALTREP vector"));
    }
    let (input, target) = (args.root(0), args.root(1));
    cx.build(out, |cx| {
        let iv = input.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
        let tv = target.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
        let (n_input, n_target) = (iv.len(), tv.len());
        let (use_utf8, tr) = match_strings(cx, iv, tv);
        let inp: Vec<_> = iv.iter().copied().map(&tr).collect();
        let tar: Vec<_> = tv.iter().copied().map(&tr).collect();
        let mut used = vec![false; n_target];
        let mut ians = vec![0i32; n_input];
        let mut nexact = 0;
        if n_input <= 100 || n_target <= 100 {
            for i in 0..n_input {
                if inp[i].is_empty() {
                    continue;
                }
                for j in 0..n_target {
                    if no_dups && used[j] {
                        continue;
                    }
                    if inp[i] == tar[j] {
                        ians[i] = j as i32 + 1;
                        if no_dups {
                            used[j] = true;
                        }
                        nexact += 1;
                        break;
                    }
                }
            }
        } else {
            let tk = StrKeys::new(cx, tv, use_utf8);
            let xk = StrKeys::new(cx, iv, use_utf8);
            let mut t = tk.table(cx, None)?;
            for j in 0..n_target {
                let _ = t.is_dup(&tk, j);
            }
            for i in 0..n_input {
                if inp[i].is_empty() {
                    continue;
                }
                let j = t.lookup(&tk, &xk, i, 0);
                if j == 0 || (no_dups && used[j as usize - 1]) {
                    continue;
                }
                if no_dups {
                    used[j as usize - 1] = true;
                }
                ians[i] = j;
                nexact += 1;
            }
        }
        if nexact < n_input {
            for i in 0..n_input {
                if ians[i] != 0 || inp[i].is_empty() {
                    continue;
                }
                let (mut mtch, mut count) = (0, 0);
                for j in 0..n_target {
                    if no_dups && used[j] {
                        continue;
                    }
                    if tar[j].starts_with(&inp[i]) {
                        mtch = j + 1;
                        count += 1;
                        if count == 2 {
                            break;
                        }
                    }
                }
                if mtch > 0 && count == 1 {
                    if no_dups {
                        used[mtch - 1] = true;
                    }
                    ians[i] = mtch as i32;
                }
            }
            for a in ians.iter_mut() {
                if *a == 0 {
                    *a = no_match;
                }
            }
        }
        Ok(cx.alloc_copy(&ians)?.finish().into())
    })
}

// ---- match.call ----------------------------------------------------------------

// R: unique.c:do_matchcall, subDots, ExpandDots, StripUnmatched
pub fn do_matchcall(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    use robigo_rtcore::Sym;
    crate::row!("match.call", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let funcall = {
            let f = args.get(cx, 1);
            let f = match f.view() {
                View::Expr(v) if !v.is_empty() => v.get(0),
                _ => f,
            };
            s.root(cx, f)
        };
        if funcall.bind(cx).sexptype() != LANGSXP {
            return Err(cx.error("invalid 'call' argument"));
        }
        if args.get(cx, 0).sexptype() != CLOSXP {
            return Err(cx.error("invalid 'definition' argument"));
        }
        let sysp = args.root(3);
        if sysp.bind(cx).sexptype() != ENVSXP {
            return Err(cx.error("'envir' must be an environment"));
        }
        if cx.has_frame_event_hook() {
            // `match.call()` is typically invoked from inside a closure whose
            // own call is being matched (`sys.call(sys.parent())`); attribute
            // to both `sysp` (if it's an active frame) and the calling closure.
            cx.emit_frame_event(robigo_rtcore::FrameEvent::ExprInspect {
                env: sysp.bind(cx),
                sym: None,
                op: robigo_rtcore::ExprInspectOp::MatchCall,
            });
            let caller_env = cx.global_context().sysparent();
            if caller_env != sysp.bind(cx) {
                cx.emit_frame_event(robigo_rtcore::FrameEvent::ExprInspect {
                    env: caller_env,
                    sym: None,
                    op: robigo_rtcore::ExprInspectOp::MatchCall,
                });
            }
        }
        let expdots = crate::util::as_logical(cx, args.get(cx, 2));
        if expdots == NA_INTEGER {
            return Err(cx.error("invalid 'expand.dots' argument"));
        }
        // the actuals, `...` replaced by envir's dots (subDots)
        let mut vals: Vec<Root<'_>> = Vec::new();
        let mut tags: Vec<Option<Root<'_>>> = Vec::new();
        let has_dots = {
            let mut c = funcall.bind(cx).as_cons().unwrap().cdr().as_cons();
            let mut found = false;
            while let Some(cell) = c {
                found |= cell.car().as_sym().is_some_and(|y| y.name_bytes() == b"...");
                c = cell.cdr().as_cons();
            }
            found
        };
        let dots_items: Option<Vec<(Root<'_>, Option<Root<'_>>)>> = if has_dots {
            let sym = s.root(cx, cx.sym(RSym::Dots));
            let d = s.capture(cx, |cx, o| cx.find_var(sym, sysp, o))?;
            let dv = d.bind(cx);
            if dv == cx.unbound() {
                return Err(cx.error("... used in a situation where it does not exist"));
            }
            if dv == cx.missing_arg() {
                None
            } else {
                if !matches!(dv.sexptype(), LISTSXP | DOTSXP | NILSXP) {
                    return Err(cx.error("... is not a pairlist"));
                }
                let mut items = Vec::new();
                let mut i = 0;
                let mut c = dv.as_cons();
                let mut raw = Vec::new();
                while let Some(cell) = c {
                    i += 1;
                    let mut t = cell.car();
                    // (PREXPR: byte code's source for a promise of
                    // compiled code)
                    while let View::Promise(p) = t.view() {
                        t = crate::bytecode::expr(cx, p.code());
                    }
                    let ddval = t.sexptype() == SYMSXP || matches!(t.sexptype(), LANGSXP | NILSXP);
                    raw.push((i, ddval, s.root(cx, t), cell.tag().as_sym().map(|t| s.root(cx, t))));
                    c = cell.cdr().as_cons();
                }
                for (i, ddval, t, tg) in raw {
                    let v = if ddval {
                        let name = format!("..{i}");
                        s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name.as_bytes())?.into())))?
                    } else {
                        t
                    };
                    items.push((v, tg));
                }
                Some(items)
            }
        } else {
            None
        };
        {
            let elems: Vec<(Ref<'_>, Option<Ref<'_>>)> = {
                let mut v = Vec::new();
                let mut c = funcall.bind(cx).as_cons().unwrap().cdr().as_cons();
                while let Some(cell) = c {
                    v.push((cell.car(), cell.tag().as_sym().map(Ref::from)));
                    c = cell.cdr().as_cons();
                }
                v
            };
            let mut spliced = false;
            for (e, t) in elems {
                if !spliced && e.as_sym().is_some_and(|y| y.name_bytes() == b"...") {
                    spliced = true;
                    if let Some(items) = &dots_items {
                        for (v, tg) in items {
                            vals.push(*v);
                            tags.push(*tg);
                        }
                    }
                    continue;
                }
                vals.push(s.root(cx, e));
                tags.push(t.map(|t| s.root(cx, t)));
            }
        }
        // matchArgs over the formals
        let formals: Vec<(Root<'_>, Root<'_>)> = {
            let mut v = Vec::new();
            let mut c = args.get(cx, 0).as_cons();
            let f = match args.get(cx, 0).view() {
                View::Closure(cl) => cl.formals(),
                _ => unreachable!("robigo: checked"),
            };
            let _ = &mut c;
            let mut c = f.as_cons();
            let mut raw = Vec::new();
            while let Some(cell) = c {
                raw.push((cell.tag(), cell.car()));
                c = cell.cdr().as_cons();
            }
            for (t, d) in raw {
                v.push((s.root(cx, t), s.root(cx, d)));
            }
            v
        };
        let fnames: Vec<String> = formals
            .iter()
            .map(|(t, _)| String::from_utf8_lossy(t.bind(cx).as_sym().unwrap().name_bytes()).into_owned())
            .collect();
        let fnames_ref: Vec<&str> = fnames.iter().map(String::as_str).collect();
        let a = {
            let v: Vec<Ref<'_>> = vals.iter().map(|r| r.bind(cx)).collect();
            let n: Vec<Option<Sym<'_>>> = tags.iter().map(|t| t.and_then(|t| t.bind(cx).as_sym())).collect();
            let named = n.iter().any(Option::is_some);
            s.args(cx, &v, named.then_some(&n[..]))
        };
        let m = crate::util::match_args(cx, call, &fnames_ref, a)?;
        let fun = s.root(cx, funcall.bind(cx).as_cons().unwrap().car());
        cx.build(out, |cx| {
            let missing = cx.missing_arg();
            // (value, tag) in order, back to front
            let mut parts: Vec<(Ref<'_>, Option<Sym<'_>>)> = Vec::new();
            for (k, name) in fnames.iter().enumerate() {
                let ftag = formals[k].0.bind(cx).as_sym();
                if name == "..." {
                    if m.dots.is_empty() {
                        continue;
                    }
                    if expdots != 0 {
                        for &j in &m.dots {
                            // expanded dots elements are kept even if empty
                            parts.push((a.get(cx, j), a.name(cx, j)));
                        }
                    } else {
                        let mut l = cx.nil();
                        for &j in m.dots.iter().rev() {
                            l = match a.name(cx, j) {
                                Some(t) => cx.cons_tagged(a.get(cx, j), l, t)?,
                                None => cx.cons(a.get(cx, j), l)?,
                            };
                        }
                        parts.push((l, ftag));
                    }
                    continue;
                }
                match m.formals[k] {
                    Some(j) if a.get(cx, j) != missing => {
                        let v = a.get(cx, j);
                        if v.as_sym().is_some_and(|y| y.name_bytes() == b"...") {
                            continue;
                        }
                        parts.push((v, ftag));
                    }
                    _ => {}
                }
            }
            let mut l = cx.nil();
            for (v, t) in parts.iter().rev() {
                l = match t {
                    Some(t) => cx.cons_tagged(*v, l, *t)?,
                    None => cx.cons(*v, l)?,
                };
            }
            cx.lcons(fun.bind(cx), l)
        })
    })
}

/// First positions of interned CHARSXPs, including NA_STRING. Like Table,
/// valid only within one read interval. The caller owns the strings and
/// supplies the lookup, so a hit never copies or scans the string's bytes.
pub(crate) struct CharIndex {
    slots: Vec<usize>,
    shift: u32,
}

impl CharIndex {
    pub(crate) fn new(n: usize) -> Self {
        let size = (n.max(1) * 2).next_power_of_two();
        Self { slots: vec![0; size], shift: usize::BITS - size.trailing_zeros() }
    }

    /// Return the first position of `c`, inserting `i` if absent.
    #[inline]
    pub(crate) fn insert<'g>(&mut self, c: Char<'g>, i: usize, get: impl Fn(usize) -> Char<'g>) -> usize {
        let address = c.as_ref().sexp().as_ptr() as usize;
        let mut p = address.wrapping_mul(0x9e3779b97f4a7c15u64 as usize) >> self.shift;
        loop {
            let slot = self.slots[p];
            if slot == 0 {
                self.slots[p] = i + 1;
                return i;
            }
            if get(slot - 1) == c {
                return slot - 1;
            }
            p = (p + 1) & (self.slots.len() - 1);
        }
    }
}

/// `.Internal(make.unique(names, sep))`: each string equal to an earlier
/// one gets `sep` and the first count from 1 that makes it new; the counts
/// tried go on from the last one used for the same first occurrence.
// R: unique.c:do_makeunique
pub fn do_make_unique(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("make.unique", true).check_arity(cx, call, args)?;
    let names = args.root(0);
    if names.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("'names' must be a character vector"));
    }
    let sep = args.get(cx, 1);
    if names.bind(cx).needs_rooted_altrep() || sep.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "make.unique() of a package ALTREP vector"));
    }
    if sep.sexptype() != STRSXP || sep.len() != Some(1) {
        return Err(cx.error("'sep' must be a character string"));
    }
    let n = names.bind(cx).len().unwrap();
    let loc = cx.locale();
    let bytes_error = || Built::fail(Diag::error("translating strings with \"bytes\" encoding is not allowed"));
    cx.build_with(out, |cx| {
        use std::io::Write;
        let sep = args.get(cx, 1).as_vector::<Char<'_>>().unwrap().get(0);
        let Ok(csep) = crate::text::to_native(crate::coerce::text(sep), loc) else {
            return Ok(bytes_error());
        };
        let src = names.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut ans = cx.alloc_vector::<Char<'_>>(n)?;
        let mut first = CharIndex::new(n);
        let mut duplicates = Vec::new();
        // R: unique.c:duplicated2 skips duplicatedInit, so hash by
        // CHARSXP even for mixed marks. As before, distinct cache entries
        // stay distinct (GNU R can equate them if probe paths intersect).
        for i in 0..n {
            let c = src.get(i);
            // translateChar checks even names that never need a suffix.
            if c.enc() == Encoding::Bytes && !c.is_ascii() {
                return Ok(bytes_error());
            }
            ans.set(i, c);
            let j = first.insert(c, i, |j| src.get(j));
            if j != i {
                duplicates.push((i, j));
            }
        }
        if duplicates.is_empty() {
            return Ok(Built::done(ans.finish()));
        }

        // All original names are reserved before trying the first suffix.
        // Generated names are interned in this same interval, so a retry
        // after GC rebuilds the index with the new addresses.
        let mut next = vec![1usize; n];
        let mut buf = Vec::new();
        for (i, j) in duplicates {
            let Ok(name) = crate::text::to_native(crate::coerce::text(src.get(i)), loc) else {
                return Ok(bytes_error());
            };
            buf.clear();
            buf.extend_from_slice(&name);
            buf.extend_from_slice(&csep);
            let prefix = buf.len();
            loop {
                buf.truncate(prefix);
                write!(buf, "{}", next[j]).unwrap();
                next[j] += 1;
                let candidate = cx.mk_char_joined(&buf, buf.is_ascii(), Encoding::Native)?;
                if first.insert(candidate, i, |k| ans.get(k)) == i {
                    ans.set(i, candidate);
                    break;
                }
            }
        }
        Ok(Built::done(ans.finish()))
    })
}

// R: unique.c:do_charmatch
pub fn do_charmatch(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("charmatch", true).check_arity(cx, call, args)?;
    let input = args.root(0);
    let target = args.root(1);
    if input.bind(cx).sexptype() != STRSXP || target.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("argument is not of mode character"));
    }
    let (no_match, w) = as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;

    if input.bind(cx).needs_rooted_altrep() || target.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "charmatch() of a package ALTREP vector"));
    }
    cx.build(out, |cx| {
        let iv = input.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
        let tv = target.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
        let (_, tr) = match_strings(cx, iv, tv);
        let targets: Vec<_> = tv.iter().copied().map(&tr).collect();
        if tv.len() <= 100 || iv.len() <= 8 {
            return Ok(cx
                .alloc_with(iv.len(), |i| {
                    let key = tr(iv[i]);
                    let mut exact = None;
                    let mut partial = None;
                    for (j, t) in targets.iter().enumerate() {
                        if *t == key {
                            if exact.is_some() {
                                return 0;
                            }
                            exact = Some((j + 1) as i32);
                        } else if t.starts_with(&key) {
                            partial = Some(if partial.is_some() { 0 } else { (j + 1) as i32 });
                        }
                    }
                    exact.or(partial).unwrap_or(no_match)
                })?
                .finish()
                .into());
        }

        // Exact matches outrank every prefix. Build the sorted index only
        // on the first miss. Equal prefixes are contiguous, so two hits
        // at the lower bound suffice to establish ambiguity.
        let mut exact = std::collections::HashMap::with_capacity(tv.len());
        for (j, t) in targets.iter().enumerate() {
            exact.entry(t.as_ref()).and_modify(|v| *v = 0).or_insert((j + 1) as i32);
        }
        let mut sorted = None;
        Ok(cx
            .alloc_with(iv.len(), |i| {
                let key = tr(iv[i]);
                if let Some(&j) = exact.get(key.as_ref()) {
                    return j;
                }
                let order = sorted.get_or_insert_with(|| {
                    let mut order: Vec<_> = (0..targets.len()).collect();
                    order.sort_unstable_by(|&a, &b| targets[a].cmp(&targets[b]));
                    order
                });
                let pos = order.partition_point(|&j| targets[j] < key);
                match &order[pos..] {
                    [_, k, ..] if targets[*k].starts_with(&key) => 0,
                    [j, ..] if targets[*j].starts_with(&key) => (*j + 1) as i32,
                    _ => no_match,
                }
            })?
            .finish()
            .into())
    })
}

// R: sort.c:isort_with_index
fn isort_with_index(x: &mut [i32], indx: &mut [i32]) {
    let n = x.len();
    let mut h = 1usize;
    while h <= n / 9 {
        h = 3 * h + 1;
    }
    while h > 0 {
        for i in h..n {
            let v = x[i];
            let iv = indx[i];
            let mut j = i;
            while j >= h && x[j - h] > v {
                x[j] = x[j - h];
                indx[j] = indx[j - h];
                j -= h;
            }
            x[j] = v;
            indx[j] = iv;
        }
        h /= 3;
    }
}

// R: util.c:do_merge
pub fn do_merge(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("merge", true).check_arity(cx, call, args)?;
    let is_int = |r: Ref<'_>| r.sexptype() == INTSXP && !attrib::inherits(r, b"factor");
    let xr = args.get(cx, 0);
    if !is_int(xr) || xr.as_vector::<i32>().unwrap().is_empty() {
        return Err(cx.error("invalid 'xinds' argument"));
    }
    let yr = args.get(cx, 1);
    if !is_int(yr) || yr.as_vector::<i32>().unwrap().is_empty() {
        return Err(cx.error("invalid 'yinds' argument"));
    }
    let all_x = {
        let a = args.get(cx, 2);
        let l = if crate::coerce::xlength(a) == 0 { i32::MIN } else { crate::util::as_logical(cx, a) };
        if l == i32::MIN {
            return Err(cx.error("'all.x' must be TRUE or FALSE"));
        }
        l != 0
    };
    let all_y = {
        let a = args.get(cx, 3);
        let l = if crate::coerce::xlength(a) == 0 { i32::MIN } else { crate::util::as_logical(cx, a) };
        if l == i32::MIN {
            return Err(cx.error("'all.y' must be TRUE or FALSE"));
        }
        l != 0
    };

    let xv = args.get(cx, 0).as_vector::<i32>().unwrap();
    let yv = args.get(cx, 1).as_vector::<i32>().unwrap();
    let nx = xv.len();
    let ny = yv.len();
    let mut xi: Vec<i32> = (0..nx).map(|i| xv.get(i)).collect();
    let mut yi: Vec<i32> = (0..ny).map(|i| yv.get(i)).collect();
    let mut ix: Vec<i32> = (1..=nx as i32).collect();
    let mut iy: Vec<i32> = (1..=ny as i32).collect();
    isort_with_index(&mut xi, &mut ix);
    isort_with_index(&mut yi, &mut iy);

    let nx_lone = xi.iter().position(|&v| v > 0).unwrap_or(nx);
    let ny_lone = yi.iter().position(|&v| v > 0).unwrap_or(ny);

    let mut groups = Vec::new();
    let (mut i, mut j) = (nx_lone, ny_lone);
    let mut dnans = 0.0f64;
    while i < nx {
        let tmp = xi[i];
        let mut nnx = i;
        while nnx < nx && xi[nnx] == tmp {
            nnx += 1;
        }
        while j < ny && yi[j] < tmp {
            j += 1;
        }
        let mut nny = j;
        while nny < ny && yi[nny] == tmp {
            nny += 1;
        }
        dnans += ((nnx - i) as f64) * ((nny - j) as f64);
        groups.push((i, nnx, j, nny));
        i = nnx;
        j = nny;
    }
    if dnans > i32::MAX as f64 {
        return Err(cx.error("number of rows in the result exceeds maximum vector length"));
    }
    let nans = dnans as usize;

    cx.scope(|cx, s| {
        let mut ansx = cx.alloc_rooted::<i32>(nans)?;
        {
            let bx = ansx.as_mut_slice();
            let mut k = 0usize;
            for &(i, nnx, j, nny) in &groups {
                for i0 in i..nnx {
                    for _j0 in j..nny {
                        bx[k] = ix[i0];
                        k += 1;
                    }
                }
            }
        }
        let rx = s.root(ansx.cx(), ansx.finish());
        let mut ansy = cx.alloc_rooted::<i32>(nans)?;
        {
            let by = ansy.as_mut_slice();
            let mut k = 0usize;
            for &(i, nnx, j, nny) in &groups {
                for _i0 in i..nnx {
                    for j0 in j..nny {
                        by[k] = iy[j0];
                        k += 1;
                    }
                }
            }
        }
        let ry = s.root(ansy.cx(), ansy.finish());
        let r_xlone = if all_x {
            let mut v = cx.alloc_rooted::<i32>(nx_lone)?;
            v.as_mut_slice().copy_from_slice(&ix[..nx_lone]);
            let c = v.cx();
            Some(s.root(c, v.finish()))
        } else {
            None
        };
        let r_ylone = if all_y {
            let mut v = cx.alloc_rooted::<i32>(ny_lone)?;
            v.as_mut_slice().copy_from_slice(&iy[..ny_lone]);
            let c = v.cx();
            Some(s.root(c, v.finish()))
        } else {
            None
        };
        cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Ref<'_>>(4)?;
            ans.set(0, rx.bind(cx));
            ans.set(1, ry.bind(cx));
            ans.set(2, r_xlone.map_or_else(|| cx.nil(), |r| r.bind(cx)));
            ans.set(3, r_ylone.map_or_else(|| cx.nil(), |r| r.bind(cx)));
            let mut nms = cx.alloc_vector::<Char<'_>>(4)?;
            for (idx, nm) in [b"xi".as_slice(), b"yi", b"x.alone", b"y.alone"].iter().enumerate() {
                nms.set(idx, cx.mk_char(nm, Encoding::Native)?);
            }
            let mut a = crate::attrib::Attrs::new();
            a.install(crate::attrib::Attr { tag: cx.sym(RSym::Names), value: nms.finish().into() });
            a.apply(cx, &mut ans)?;
            Ok(ans.finish().into())
        })
    })
}

// R: util.c:do_bincode
pub fn do_bincode(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("bincode", true).check_arity(cx, call, args)?;
    if crate::coerce::xlength(args.get(cx, 1)) > i32::MAX as usize {
        return Err(cx.error("long vector 'breaks' is not supported"));
    }
    cx.scope(|cx, s| {
        let x = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, args.root(0), REALSXP, o))?;
        let breaks = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, args.root(1), REALSXP, o))?;
        let n = x.bind(cx).as_vector::<f64>().unwrap().len();
        let nb = breaks.bind(cx).as_vector::<f64>().unwrap().len();
        let sr = crate::util::as_logical(cx, args.get(cx, 2));
        let sl = crate::util::as_logical(cx, args.get(cx, 3));
        if nb < 2 || nb > i32::MAX as usize {
            return Err(cx.error("invalid 'breaks' argument"));
        }
        if sr == i32::MIN {
            return Err(cx.error("invalid 'right' argument"));
        }
        if sl == i32::MIN {
            return Err(cx.error("invalid 'include.lowest' argument"));
        }
        let bvals: Vec<f64> = {
            let bv = breaks.bind(cx).as_vector::<f64>().unwrap();
            (0..nb).map(|i| bv.get(i)).collect()
        };
        for i in 1..nb {
            if bvals[i - 1] > bvals[i] {
                return Err(cx.error("'breaks' is not sorted"));
            }
        }
        let lft = sr == 0;
        let include_border = sl != 0;
        let nb1 = nb - 1;
        let mut dst = cx.alloc_rooted::<i32>(n)?;
        let c = dst.cx();
        let xv = x.bind(c).as_vector::<f64>().unwrap();
        let code = dst.as_mut_slice();
        for (i, slot) in code.iter_mut().enumerate() {
            let xi = xv.get(i);
            if xi.is_nan() {
                *slot = i32::MIN;
                continue;
            }
            let mut lo = 0usize;
            let mut hi = nb1;
            if xi < bvals[lo] || bvals[hi] < xi || (xi == bvals[if lft { hi } else { lo }] && !include_border) {
                *slot = i32::MIN;
            } else {
                while hi - lo >= 2 {
                    let mid = (hi + lo) / 2;
                    if xi > bvals[mid] || (lft && xi == bvals[mid]) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                *slot = (lo + 1) as i32;
            }
        }
        let c = dst.cx();
        out.set(c, dst.finish());
        Ok(())
    })
}

// R: appl/interv.c:findInterval2
fn find_interval2(xt: &[f64], x: f64, rightmost_closed: bool, all_inside: bool, left_open: bool, mut ilo: i32) -> i32 {
    let n = xt.len() as i32;
    if n == 0 {
        return 0;
    }
    let xt1 = |k: i32| xt[(k - 1) as usize];
    let x_grtr = |v: f64| x > v || (!left_open && x >= v);
    let x_smlr = |v: f64| x < v || (left_open && x <= v);
    let left_boundary = || if all_inside || (rightmost_closed && x == xt1(1)) { 1 } else { 0 };
    let right_boundary = || if all_inside || (rightmost_closed && x == xt1(n)) { n - 1 } else { n };

    if ilo <= 0 {
        if x_smlr(xt1(1)) {
            return left_boundary();
        }
        ilo = 1;
    }
    let mut ihi = ilo + 1;
    if ihi >= n {
        if x_grtr(xt1(n)) {
            return right_boundary();
        }
        if n <= 1 {
            return left_boundary();
        }
        ilo = n - 1;
        ihi = n;
    }

    let mut narrow = false;
    if x_smlr(xt1(ihi)) {
        if x_grtr(xt1(ilo)) {
            return ilo;
        }
        let mut istep = 1i32;
        loop {
            ihi = ilo;
            ilo = ihi - istep;
            if ilo <= 1 {
                break;
            }
            if (!left_open && x >= xt1(ilo)) || (left_open && x > xt1(ilo)) {
                narrow = true;
                break;
            }
            istep = istep.saturating_mul(2);
        }
        if !narrow {
            ilo = 1;
            if x_smlr(xt1(1)) {
                return left_boundary();
            }
        }
    } else {
        let mut istep = 1i32;
        loop {
            ilo = ihi;
            ihi = ilo.saturating_add(istep);
            if ihi >= n {
                break;
            }
            if (!left_open && x < xt1(ihi)) || (left_open && x <= xt1(ihi)) {
                narrow = true;
                break;
            }
            istep = istep.saturating_mul(2);
        }
        if !narrow {
            if x_grtr(xt1(n)) {
                return right_boundary();
            }
            ihi = n;
        }
    }

    if !left_open {
        loop {
            let middle = (ilo + ihi) / 2;
            if middle == ilo {
                return ilo;
            }
            if x >= xt1(middle) {
                ilo = middle;
            } else {
                ihi = middle;
            }
        }
    } else {
        loop {
            let middle = (ilo + ihi) / 2;
            if middle == ilo {
                return ilo;
            }
            if x > xt1(middle) {
                ilo = middle;
            } else {
                ihi = middle;
            }
        }
    }
}

// R: util.c:do_findinterval
pub fn do_findinterval(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("findInterval", true).check_arity(cx, call, args)?;
    let xt_r = args.get(cx, 0);
    let x_r = args.get(cx, 1);
    if xt_r.sexptype() != REALSXP || x_r.sexptype() != REALSXP {
        return Err(cx.error("invalid input"));
    }
    let n = xt_r.as_vector::<f64>().unwrap().len();
    if n > i32::MAX as usize {
        return Err(cx.error("long vector 'vec' is not supported"));
    }
    let nx = x_r.as_vector::<f64>().unwrap().len();
    let sr = crate::util::as_bool2(cx, call, args.root(2))?;
    let si = crate::util::as_bool2(cx, call, args.root(3))?;
    let lo = crate::util::as_bool2(cx, call, args.root(4))?;

    let xt: Vec<f64> = {
        let v = args.get(cx, 0).as_vector::<f64>().unwrap();
        (0..n).map(|i| v.get(i)).collect()
    };
    let mut dst = cx.alloc_rooted::<i32>(nx)?;
    let c = dst.cx();
    let xv = args.get(c, 1).as_vector::<f64>().unwrap();
    let buf = dst.as_mut_slice();
    let mut ii = 1i32;
    for (i, slot) in buf.iter_mut().enumerate() {
        let xi = xv.get(i);
        if xi.is_nan() {
            ii = i32::MIN;
        } else {
            ii = find_interval2(&xt, xi, sr, si, lo, ii);
        }
        *slot = ii;
    }
    let c = dst.cx();
    out.set(c, dst.finish());
    Ok(())
}

// R: unique.c:do_rowsum
pub fn do_rowsum<const IS_DF: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = if IS_DF { crate::row!("rowsum_df", true) } else { crate::row!("rowsum_matrix", true) };
    row.check_arity(cx, call, args)?;
    let x = args.root(0);
    let g = args.root(1);
    let uniqueg = args.root(2);
    let rn = args.root(4);
    let narm_i = crate::util::as_logical(cx, args.get(cx, 3));
    if narm_i == i32::MIN {
        return Err(cx.error("'na.rm' must be TRUE or FALSE"));
    }
    let narm = narm_i != 0;
    let n = crate::coerce::xlength(g.bind(cx));
    let ng = crate::coerce::xlength(uniqueg.bind(cx));

    cx.scope(|cx, s| {
        // R: unique.c:rowsum — calls HashTableSetup(uniqueg) directly before DoHashing/HashLookup
        let ty = uniqueg.bind(cx).sexptype();
        if !matches!(ty, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP) {
            return Err(cx.error(&format!(
                "unimplemented type '{}' in 'HashTableSetup'\n",
                crate::util::type_to_char(uniqueg.bind(cx))
            )));
        }
        let matches = s.capture(cx, |cx, o| {
            if g.bind(cx).sexptype() == ty {
                match5_lookup(cx, uniqueg, g, ty, n, 0, None, o)
            } else {
                match5(cx, uniqueg, g, 0, None, env, o)
            }
        })?;
        let pmatches: Vec<i32> = {
            let mv = matches.bind(cx).as_vector::<i32>().unwrap();
            (0..mv.len()).map(|i| mv.get(i)).collect()
        };

        if !IS_DF {
            // rowsum_matrix
            let p: usize = match attrib::get_attrib(cx, x.bind(cx), b"dim") {
                Ok(Some(d)) if d.sexptype() == INTSXP && d.as_vector::<i32>().is_some_and(|v| v.len() == 2) => {
                    d.as_vector::<i32>().unwrap().get(1).max(0) as usize
                }
                _ => 1,
            };
            let total = ng.checked_mul(p).ok_or_else(|| cx.error("vector is too large"))?;
            let ans = out.root();
            match x.bind(cx).sexptype() {
                REALSXP => {
                    let mut dst = cx.alloc_rooted::<f64>(total)?;
                    let c = dst.cx();
                    let xv = x.bind(c).as_vector::<f64>().unwrap();
                    let pa = dst.as_mut_slice();
                    pa.fill(0.0);
                    for i in 0..p {
                        let offset = i * n;
                        let offsetg = i * ng;
                        for j in 0..n {
                            let m = pmatches[j];
                            if m >= 1 && (m as usize) <= ng && j + offset < xv.len() {
                                let xj = xv.get(j + offset);
                                if !narm || !xj.is_nan() {
                                    pa[(m - 1) as usize + offsetg] += xj;
                                }
                            }
                        }
                    }
                    let c = dst.cx();
                    out.set(c, dst.finish());
                }
                INTSXP => {
                    let mut dst = cx.alloc_rooted::<i32>(total)?;
                    let c = dst.cx();
                    let xv = x.bind(c).as_vector::<i32>().unwrap();
                    let pa = dst.as_mut_slice();
                    pa.fill(0);
                    for i in 0..p {
                        let offset = i * n;
                        let offsetg = i * ng;
                        for j in 0..n {
                            let m = pmatches[j];
                            if m >= 1 && (m as usize) <= ng && j + offset < xv.len() {
                                let xj = xv.get(j + offset);
                                let idx = (m - 1) as usize + offsetg;
                                if xj == i32::MIN {
                                    if !narm {
                                        pa[idx] = i32::MIN;
                                    }
                                } else if pa[idx] != i32::MIN {
                                    let dtmp = pa[idx] as f64 + xj as f64;
                                    if dtmp < i32::MIN as f64 || dtmp > i32::MAX as f64 {
                                        pa[idx] = i32::MIN;
                                    } else {
                                        pa[idx] += xj;
                                    }
                                }
                            }
                        }
                    }
                    let c = dst.cx();
                    out.set(c, dst.finish());
                }
                _ => return Err(cx.error("non-numeric matrix in rowsum(): this should not happen")),
            }
            if rn.bind(cx).sexptype() != STRSXP {
                return Err(cx.error("row names are not character"));
            }
            let attrs = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let dim: Ref<'_> = cx.alloc_copy(&[ng as i32, p as i32])?.finish().into();
                    let mut dn = cx.alloc_vector::<Ref<'_>>(2)?;
                    dn.set(0, rn.bind(cx));
                    let col_dn = attrib::get_attrib(cx, x.bind(cx), b"dimnames")?
                        .and_then(|d| d.as_vector::<Ref<'_>>())
                        .filter(|v| v.len() >= 2)
                        .map(|v| v.get(1))
                        .unwrap_or_else(|| cx.nil());
                    dn.set(1, col_dn);
                    let tail = cx.cons_tagged(dn.finish().into(), cx.nil(), cx.sym(RSym::DimNames))?;
                    cx.cons_tagged(dim, tail, cx.sym(RSym::Dim))
                })
            })?;
            cx.set_attrib_list(ans, attrs);
            Ok(())
        } else {
            // rowsum_df
            let p = match x.bind(cx).view() {
                View::List(v) => v.len(),
                _ => return Err(cx.error("non-numeric data frame in rowsum")),
            };
            let mut cols = Vec::with_capacity(p);
            for i in 0..p {
                let xcol_r = {
                    let v = x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i);
                    s.root(cx, v)
                };
                if !crate::util::is_numeric(xcol_r.bind(cx)) {
                    return Err(cx.error("non-numeric data frame in rowsum"));
                }
                match xcol_r.bind(cx).sexptype() {
                    REALSXP => {
                        let mut dst = cx.alloc_rooted::<f64>(ng)?;
                        let c = dst.cx();
                        let xv = xcol_r.bind(c).as_vector::<f64>().unwrap();
                        let pa = dst.as_mut_slice();
                        pa.fill(0.0);
                        for j in 0..n {
                            let m = pmatches[j];
                            if m >= 1 && (m as usize) <= ng && j < xv.len() {
                                let xj = xv.get(j);
                                if !narm || !xj.is_nan() {
                                    pa[(m - 1) as usize] += xj;
                                }
                            }
                        }
                        let c = dst.cx();
                        cols.push(s.root(c, dst.finish()));
                    }
                    INTSXP => {
                        let mut dst = cx.alloc_rooted::<i32>(ng)?;
                        let c = dst.cx();
                        let xv = xcol_r.bind(c).as_vector::<i32>().unwrap();
                        let pa = dst.as_mut_slice();
                        pa.fill(0);
                        for j in 0..n {
                            let m = pmatches[j];
                            if m >= 1 && (m as usize) <= ng && j < xv.len() {
                                let xj = xv.get(j);
                                let idx = (m - 1) as usize;
                                if xj == i32::MIN {
                                    if !narm {
                                        pa[idx] = i32::MIN;
                                    }
                                } else if pa[idx] != i32::MIN {
                                    let dtmp = pa[idx] as f64 + xj as f64;
                                    if dtmp < i32::MIN as f64 || dtmp > i32::MAX as f64 {
                                        pa[idx] = i32::MIN;
                                    } else {
                                        pa[idx] += xj;
                                    }
                                }
                            }
                        }
                        let c = dst.cx();
                        cols.push(s.root(c, dst.finish()));
                    }
                    _ => return Err(cx.error("this cannot happen")),
                }
            }
            let ans = out.root();
            cx.build(out, |cx| {
                let mut v = cx.alloc_vector::<Ref<'_>>(p)?;
                for (i, c) in cols.iter().enumerate() {
                    v.set(i, c.bind(cx));
                }
                Ok(v.finish().into())
            })?;
            let xnames = s.capture(cx, |cx, o| {
                cx.build(o, |cx| Ok(attrib::get_attrib(cx, x.bind(cx), b"names")?.unwrap_or_else(|| cx.nil())))
            })?;
            attrib::set::set_attrib(cx, ans, b"names", xnames)?;
            if rn.bind(cx).sexptype() != STRSXP {
                return Err(cx.error("row names are not character"));
            }
            attrib::set::set_attrib(cx, ans, b"row.names", rn)?;
            let cls = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, cx.mk_char(b"data.frame", Encoding::Native)?);
                    Ok(v.finish().into())
                })
            })?;
            attrib::set::set_attrib(cx, ans, b"class", cls)?;
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{OwnedIsolate, Scope};

    fn invoke_vhash(cx: &mut Cx, s: Scope<'_>, args: &[Root<'_>]) -> Result<i32, String> {
        let b = crate::registry::lookup("vhash", true).unwrap();
        let env = s.root(cx, cx.global_env());
        let call = s.root(cx, cx.nil());
        let refs: Vec<Ref<'_>> = args.iter().map(|r| r.bind(cx)).collect();
        let a = s.args(cx, &refs, None);
        let out = s.out(cx);
        let res = out.root();
        match b.invoke(cx, call, a, env, out) {
            Ok(()) => {
                let v = res.bind(cx).as_vector::<i32>().unwrap().get(0);
                assert!(v >= 0 && v != NA_INTEGER, "vhash returned invalid value {v}");
                Ok(v)
            }
            Err(e) => {
                let mo = s.out(cx);
                let mr = mo.root();
                cx.resolve_exit(e, Some(mo));
                Err(String::from_utf8_lossy(mr.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes()).into_owned())
            }
        }
    }

    fn mk_str<'s>(cx: &mut Cx, s: Scope<'s>, bytes: &[u8]) -> Root<'s> {
        s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, cx.mk_char(bytes, Encoding::Utf8)?);
                Ok(v.finish().into())
            })
        })
        .unwrap()
    }

    #[test]
    fn vhash_registry_and_missing_args() {
        let b = crate::registry::lookup("vhash", true).unwrap();
        assert_eq!((b.eval, b.arity), (11, -1));
        assert_eq!(b.visibility(), crate::registry::Visibility::On);

        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            let k31 = s.capture(cx, |cx, o| cx.build_scalar(o, 31i32)).unwrap();
            let t = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(1))).unwrap();

            let h0 = invoke_vhash(cx, s, &[]).unwrap();
            let h1 = invoke_vhash(cx, s, &[nil]).unwrap();
            let h3 = invoke_vhash(cx, s, &[nil, k31, t]).unwrap();
            let h4 = invoke_vhash(cx, s, &[nil, k31, t, k31]).unwrap();
            assert_eq!(h0, h1);
            assert_eq!(h1, h3);
            assert_eq!(h3, h4);
        });
    }

    #[test]
    fn vhash_k_clamping_and_special_values() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let x = s.capture(cx, |cx, o| cx.build_scalar(o, 42i32)).unwrap();
            let k0 = s.capture(cx, |cx, o| cx.build_scalar(o, 0i32)).unwrap();
            let k8 = s.capture(cx, |cx, o| cx.build_scalar(o, 8i32)).unwrap();
            let k31 = s.capture(cx, |cx, o| cx.build_scalar(o, 31i32)).unwrap();
            let k32 = s.capture(cx, |cx, o| cx.build_scalar(o, 32i32)).unwrap();
            let k100 = s.capture(cx, |cx, o| cx.build_scalar(o, 100i32)).unwrap();
            let kna = s.capture(cx, |cx, o| cx.build_scalar(o, NA_INTEGER)).unwrap();
            let nil = s.root(cx, cx.nil());

            let h31 = invoke_vhash(cx, s, &[x, k31]).unwrap();
            assert_eq!(invoke_vhash(cx, s, &[x, nil]).unwrap(), h31);
            assert_eq!(invoke_vhash(cx, s, &[x, k0]).unwrap(), h31);
            assert_eq!(invoke_vhash(cx, s, &[x, k32]).unwrap(), h31);
            assert_eq!(invoke_vhash(cx, s, &[x, k100]).unwrap(), h31);
            assert!((0..256).contains(&invoke_vhash(cx, s, &[x, k8]).unwrap()));
            let _ = invoke_vhash(cx, s, &[x, kna]).unwrap();

            // Negative, positive, NA integers; +0.0 == -0.0; NA/NaN reals.
            let pos = s.capture(cx, |cx, o| cx.build_scalar(o, 7i32)).unwrap();
            let neg = s.capture(cx, |cx, o| cx.build_scalar(o, -7i32)).unwrap();
            let ina = s.capture(cx, |cx, o| cx.build_scalar(o, NA_INTEGER)).unwrap();
            assert_ne!(invoke_vhash(cx, s, &[pos]).unwrap(), invoke_vhash(cx, s, &[neg]).unwrap());
            let _ = invoke_vhash(cx, s, &[ina]).unwrap();

            let p0 = s.capture(cx, |cx, o| cx.build_scalar(o, 0.0f64)).unwrap();
            let n0 = s.capture(cx, |cx, o| cx.build_scalar(o, -0.0f64)).unwrap();
            assert_eq!(invoke_vhash(cx, s, &[p0]).unwrap(), invoke_vhash(cx, s, &[n0]).unwrap());
            let rna = s.capture(cx, |cx, o| cx.build_scalar(o, robigo_text::NA_REAL)).unwrap();
            let rnan = s.capture(cx, |cx, o| cx.build_scalar(o, f64::NAN)).unwrap();
            assert_ne!(invoke_vhash(cx, s, &[rna]).unwrap(), invoke_vhash(cx, s, &[rnan]).unwrap());
        });
    }

    #[test]
    fn vhash_strings_are_content_stable_and_lists_work() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let a1 = mk_str(cx, s, b"a");
            let a2 = mk_str(cx, s, b"a");
            assert_eq!(invoke_vhash(cx, s, &[a1]).unwrap(), invoke_vhash(cx, s, &[a2]).unwrap());

            let ab = mk_str(cx, s, b"ab");
            let ac = mk_str(cx, s, b"ac");
            let ab2 = mk_str(cx, s, b"ab");
            assert_eq!(invoke_vhash(cx, s, &[ab]).unwrap(), invoke_vhash(cx, s, &[ab2]).unwrap());
            assert_ne!(invoke_vhash(cx, s, &[ab]).unwrap(), invoke_vhash(cx, s, &[ac]).unwrap());

            let l1 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(2)?;
                        v.set(0, ab.bind(cx));
                        v.set(1, cx.alloc_copy(&[1i32, 2])?.finish().into());
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            let l2 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(2)?;
                        v.set(0, ab2.bind(cx));
                        v.set(1, cx.alloc_copy(&[1i32, 2])?.finish().into());
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            assert_eq!(invoke_vhash(cx, s, &[l1]).unwrap(), invoke_vhash(cx, s, &[l2]).unwrap());
        });
    }

    #[test]
    fn vhash_honors_use_clo_env_and_validates_bool() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            let body = s.capture(cx, |cx, o| cx.build_scalar(o, 1i32)).unwrap();
            let e1 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), false, 0))).unwrap();
            let e2 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.empty_env(), false, 0))).unwrap();
            let f1 =
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.closure(nil.bind(cx), body.bind(cx), e1.bind(cx)))).unwrap();
            let f2 =
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.closure(nil.bind(cx), body.bind(cx), e2.bind(cx)))).unwrap();
            let k31 = s.capture(cx, |cx, o| cx.build_scalar(o, 31i32)).unwrap();
            let l_false = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(0))).unwrap();
            let l_true = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(1))).unwrap();
            let l_na = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl::NA)).unwrap();
            let l_two =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(1), Lgl(0)])?.finish().into()))).unwrap();

            assert_eq!(
                invoke_vhash(cx, s, &[f1, k31, l_false]).unwrap(),
                invoke_vhash(cx, s, &[f2, k31, l_false]).unwrap()
            );
            assert_ne!(
                invoke_vhash(cx, s, &[f1, k31, l_true]).unwrap(),
                invoke_vhash(cx, s, &[f2, k31, l_true]).unwrap()
            );
            assert_ne!(invoke_vhash(cx, s, &[f1]).unwrap(), invoke_vhash(cx, s, &[f2]).unwrap());

            assert_eq!(invoke_vhash(cx, s, &[f1, k31, l_na]).unwrap_err(), "NA in coercion to boolean");
            assert_eq!(invoke_vhash(cx, s, &[f1, k31, l_two]).unwrap_err(), "'length = 2' in coercion to 'logical(1)'");
        });
    }

    #[test]
    fn vhash_shash_sign_extends_utf8_bytes() {
        // GNU R 4.6.2 unique.c:shash casts signed char `*p` to unsigned int on x86-64 Linux.
        let e_acute = "é".as_bytes();
        assert_eq!(shash_bytes(e_acute, 31), 2_133_952_787);

        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let x = mk_str(cx, s, e_acute);
            // key = 0 + 2*16 + 100*1 = 132; scatter(((132 ^ 2133952787) * 97), 31) = 1743018565
            assert_eq!(invoke_vhash(cx, s, &[x]).unwrap(), 1_743_018_565);
        });
    }

    #[test]
    fn vhash_handles_altrep_deferred_strings() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let src3 =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 2, 3])?.finish().into()))).unwrap();
            let src4 =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 2, 3, 4])?.finish().into()))).unwrap();
            let ds3 = s.capture(cx, |cx, o| cx.new_deferred_string(src3, o)).unwrap();
            let ds4 = s.capture(cx, |cx, o| cx.new_deferred_string(src4, o)).unwrap();
            let plain3 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Char<'_>>(3)?;
                        v.set(0, cx.mk_char(b"1", Encoding::Native)?);
                        v.set(1, cx.mk_char(b"2", Encoding::Native)?);
                        v.set(2, cx.mk_char(b"3", Encoding::Native)?);
                        Ok(v.finish().into())
                    })
                })
                .unwrap();

            assert_eq!(invoke_vhash(cx, s, &[ds3]).unwrap(), invoke_vhash(cx, s, &[plain3]).unwrap());
            assert_ne!(invoke_vhash(cx, s, &[ds3]).unwrap(), invoke_vhash(cx, s, &[ds4]).unwrap());

            let list_of = |cx: &mut Cx, elem: Root<'_>| {
                s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(1)?;
                        l.set(0, elem.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap()
            };
            let l_ds3 = list_of(cx, ds3);
            let l_ds4 = list_of(cx, ds4);
            let l_plain3 = list_of(cx, plain3);
            assert_eq!(invoke_vhash(cx, s, &[l_ds3]).unwrap(), invoke_vhash(cx, s, &[l_plain3]).unwrap());
            assert_ne!(invoke_vhash(cx, s, &[l_ds3]).unwrap(), invoke_vhash(cx, s, &[l_ds4]).unwrap());
        });
    }

    #[test]
    fn vhash_checks_c_stack_on_nested_lists() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let mut cur = s.capture(cx, |cx, o| cx.build_scalar(o, 1i32)).unwrap();
            for _ in 0..8 {
                cur = s
                    .capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let mut l = cx.alloc_vector::<Ref<'_>>(1)?;
                            l.set(0, cur.bind(cx));
                            Ok(l.finish().into())
                        })
                    })
                    .unwrap();
            }
            let prev = cx.set_cstack_limit(Some(1));
            let err = invoke_vhash(cx, s, &[cur]).unwrap_err();
            cx.set_cstack_limit(prev);
            assert!(err.contains("C stack usage") && err.contains("too close to the limit"), "unexpected error: {err}");
        });
    }
}
