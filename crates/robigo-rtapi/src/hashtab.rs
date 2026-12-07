//! Hash table C API (`R_mkhashtab`, `R_gethash`, `R_sethash`, `R_remhash`,
//! `R_numhash`, `R_typhash`, `R_maphash`, `R_clrhash`, `R_asHashtable`,
//! `R_HashtabSEXP`, `R_isHashtable`), ported from GNU R 4.6.2's
//! `src/main/unique.c` for `utils`'s `hashtab.c`.

use crate::entry;
use crate::memory::{alloc, alloc_vector};
use robigo_rtbuiltins::identical::{IDENT_EXTPTR_AS_REF, IDENT_USE_CLOENV, compute_identical};
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Ref, Root, Scope, Sexp, View};
use std::ffi::c_int;
use std::hash::{Hash, Hasher};

// R: Rinternals.h:1193-1194 (`HT_TYPE_IDENTICAL` hashes values + reference-typed
// objects like ENVSXP/EXTPTRSXP by address, so `ht_is_valid` triggers a rehash
// after any moving GC or `unserialize()`).
pub(crate) const HT_TYPE_IDENTICAL: c_int = 0;
pub(crate) const HT_TYPE_ADDRESS: c_int = 1;
// R: unique.c:2374
const HT_META_SIZE: usize = 3;
const HT_META_COUNT: usize = 0;
const HT_META_TYPE: usize = 1;
const HT_META_K: usize = 2;

/// FNV-1a 64-bit hasher for deterministic, fast bucket hashing.
struct FnvHasher(u64);

impl FnvHasher {
    fn new() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

fn hash_f64(v: f64, h: &mut FnvHasher) {
    let bits = if v.is_nan() {
        0x7ff8_0000_0000_0000u64
    } else if v == 0.0 {
        0u64
    } else {
        v.to_bits()
    };
    bits.hash(h);
}

fn hash_ref(cx: &Cx, r: Ref<'_>, h: &mut FnvHasher, depth: usize) {
    let ty = r.sexptype();
    ty.hash(h);
    if depth == 0 {
        return;
    }
    match r.view() {
        View::Null => {}
        View::Sym(sym) => {
            sym.name_bytes().hash(h);
        }
        View::Env(_) | View::ExtPtr(_) | View::WeakRef(_) | View::Special(_) | View::Builtin(_) => {
            (r.sexp().as_ptr() as usize).hash(h);
        }
        View::Char(c) => {
            if r.sexp() == cx.na_string().as_ref().sexp() {
                0xffu8.hash(h);
            } else {
                let loc = cx.locale();
                match robigo_rtbuiltins::text::to_utf8(robigo_rtbuiltins::coerce::text(c), loc) {
                    Ok(cow) => cow.as_ref().hash(h),
                    Err(_) => c.bytes().hash(h),
                }
            }
        }
        View::Lgl(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                v.get(i).0.hash(h);
            }
        }
        View::Int(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                v.get(i).hash(h);
            }
        }
        View::Real(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                hash_f64(v.get(i), h);
            }
        }
        View::Cplx(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                let z = v.get(i);
                hash_f64(z.r, h);
                hash_f64(z.i, h);
            }
        }
        View::Raw(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                v.get(i).hash(h);
            }
        }
        View::Str(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(64) {
                hash_ref(cx, v.get(i).as_ref(), h, depth - 1);
            }
        }
        View::List(v) | View::Expr(v) => {
            let n = v.len();
            n.hash(h);
            for i in 0..n.min(32) {
                hash_ref(cx, v.get(i), h, depth - 1);
            }
        }
        View::Pairlist(_) | View::Lang(_) | View::Dots(_) => {
            let mut cur = r;
            let mut n = 0usize;
            while let Some(c) = cur.as_cons() {
                if n >= 32 {
                    break;
                }
                hash_ref(cx, c.tag(), h, depth - 1);
                hash_ref(cx, c.car(), h, depth - 1);
                cur = c.cdr();
                n += 1;
            }
        }
        _ => {}
    }
}

fn bucket_mask(k: c_int) -> usize {
    let k = if k <= 0 || k > 30 { 3 } else { k as u32 };
    (1usize << k) - 1
}

/// Read `HT_META(h)` (tag of EXTPTRSXP) as `(count, ht_type, k)`.
fn read_meta(cx: &mut Cx, h: Root<'_>) -> RResult<(c_int, c_int, c_int)> {
    let r = h.bind(cx);
    // SAFETY: `h` is a live EXTPTRSXP; its tag is the INTSXP metadata vector.
    let meta = unsafe { Ref::from_sexp(r.sexp().tag(), cx) };
    let res = meta
        .as_vector::<i32>()
        .filter(|v| v.len() == HT_META_SIZE)
        .map(|v| (v.get(HT_META_COUNT), v.get(HT_META_TYPE), v.get(HT_META_K)));
    match res {
        Some(t) => Ok(t),
        None => Err(cx.error("invalid hash table meta data")),
    }
}

/// Write `HT_META(h)[idx] = val`.
fn write_meta(cx: &Cx, h: Root<'_>, idx: usize, val: c_int) {
    let r = h.bind(cx);
    // SAFETY: `h` is a live EXTPTRSXP whose tag is a live INTSXP[3].
    unsafe {
        let meta = r.sexp().tag();
        *meta.std_data().cast::<c_int>().add(idx) = val;
    }
}

/// Read `HT_TABLE(h)` (protected slot = cdr of EXTPTRSXP).
fn ht_table<'g>(cx: &'g Cx, h: Root<'_>) -> Ref<'g> {
    let r = h.bind(cx);
    // SAFETY: `h` is a live EXTPTRSXP; its cdr is the protected VECSXP table.
    unsafe { Ref::from_sexp(r.sexp().cdr(), cx) }
}

/// Read `HT_TABLE(h)` (protected slot = cdr of EXTPTRSXP), validating that it
/// is a non-empty standard `VECSXP` before any raw data access.
fn ht_table_checked(cx: &mut Cx, h: Root<'_>) -> RResult<(Sexp, usize)> {
    let t = ht_table(cx, h);
    if t.sexptype() != VECSXP || t.is_altrep() {
        return Err(cx.error("hash table object is corrupted"));
    }
    let len = t.len().unwrap_or(0);
    if len == 0 {
        return Err(cx.error("hash table object is corrupted"));
    }
    Ok((t.sexp(), len))
}

/// Validate that a bucket entry is `NILSXP` or `LISTSXP`.
fn check_cell(cx: &mut Cx, cell: Sexp) -> RResult<()> {
    // SAFETY: `cell` is a live object of this isolate read from a bucket slot.
    let ty = unsafe { Ref::from_sexp(cell, cx) }.sexptype();
    if ty != NILSXP && ty != LISTSXP {
        return Err(cx.error("hash table object is corrupted"));
    }
    Ok(())
}

/// Encode a GC-move epoch as a non-null odd pointer sentinel for `EXTPTRSXP.car`
/// (deserialized hash tables have `car == NULL`, which never matches; bit 0 is
/// always 1, and wrapping on `2^63` moving GCs is practically unreachable).
#[inline]
fn epoch_ptr(epoch: u64) -> *mut u8 {
    (((epoch as usize) << 1) | 1) as *mut u8
}

/// `HT_IS_VALID(h)`: `R_ExternalPtrAddr(h)` matches the current GC-move epoch
/// (false after `unserialize()`, when `car == NULL`, and false after any
/// moving GC relocated objects since the table was last hashed).
fn ht_is_valid(cx: &Cx, h: Root<'_>) -> bool {
    let r = h.bind(cx);
    // SAFETY: `h` is a live EXTPTRSXP; its car holds the raw epoch sentinel.
    unsafe { r.sexp().car().as_ptr() == epoch_ptr(cx.gc_move_epoch()) }
}

/// `HT_VALIDATE(h)`: record the current GC-move epoch in `R_ExternalPtrAddr(h)`.
fn ht_validate(cx: &Cx, h: Root<'_>) {
    let r = h.bind(cx);
    let ep = epoch_ptr(cx.gc_move_epoch());
    // SAFETY: `h` is a live EXTPTRSXP.
    unsafe { r.sexp().set_extptr_addr(ep) };
}

fn ht_hash_ref(cx: &Cx, ht_type: c_int, k: c_int, key: Ref<'_>) -> Result<usize, &'static str> {
    let mask = bucket_mask(k);
    match ht_type {
        HT_TYPE_IDENTICAL => {
            let mut hasher = FnvHasher::new();
            hash_ref(cx, key, &mut hasher, 16);
            Ok((hasher.finish() as usize) & mask)
        }
        HT_TYPE_ADDRESS => {
            let mut hasher = FnvHasher::new();
            (key.sexp().as_ptr() as usize).hash(&mut hasher);
            Ok((hasher.finish() as usize) & mask)
        }
        _ => Err("bad hash table type"),
    }
}

fn ht_hash(cx: &mut Cx, ht_type: c_int, k: c_int, key: Root<'_>) -> RResult<usize> {
    ht_hash_ref(cx, ht_type, k, key.bind(cx)).map_err(|m| cx.error(m))
}

fn ht_equal(cx: &mut Cx, ht_type: c_int, x: Sexp, y: Root<'_>) -> RResult<bool> {
    match ht_type {
        HT_TYPE_IDENTICAL => {
            let flags = IDENT_USE_CLOENV | IDENT_EXTPTR_AS_REF;
            // SAFETY: `x` is a live object of this isolate.
            let xr = unsafe { Ref::from_sexp(x, cx) };
            let r = compute_identical(cx, xr, y.bind(cx), flags);
            r.map_err(|e| cx.error(e.0))
        }
        HT_TYPE_ADDRESS => Ok(x == y.bind(cx).sexp()),
        _ => Err(cx.error("bad hash table type")),
    }
}

// R: unique.c:rehash
fn rehash(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, resize: bool) -> RResult<()> {
    let (_count, ht_type, k) = read_meta(cx, h)?;
    if ht_type != HT_TYPE_IDENTICAL && ht_type != HT_TYPE_ADDRESS {
        return Err(cx.error("bad hash table type"));
    }
    let (old_table_sexp, old_size) = ht_table_checked(cx, h)?;
    // SAFETY: validated live VECSXP of this isolate.
    let old_table = s.root(cx, unsafe { Ref::from_sexp(old_table_sexp, cx) });
    let new_size = if resize { old_size.saturating_mul(2) } else { old_size };
    if new_size > c_int::MAX as usize {
        return Err(cx.error("hash size would exceed limit"));
    }
    let new_k = if resize { k + 1 } else { k };
    let nil = cx.nil().sexp();
    for i in 0..old_size {
        // SAFETY: `i < old_size` on validated standard VECSXP.
        let mut cell = unsafe { old_table.bind(cx).sexp().std_data().cast::<Sexp>().add(i).read() };
        while cell != nil {
            check_cell(cx, cell)?;
            // SAFETY: `cell` is a validated LISTSXP cell.
            cell = unsafe { cell.cdr() };
        }
    }
    // Single allocation (may trigger a moving GC); `old_table` and `h` are rooted.
    let new_table_sexp = alloc_vector(cx, s, VECSXP as u32, new_size as isize)?;
    // Record the post-GC move epoch and relink existing LISTSXP cells with
    // zero further R-heap allocations so no GC can invalidate buckets mid-rehash.
    ht_validate(cx, h);
    // SAFETY: `h` and `new_table_sexp` are live objects of this isolate.
    unsafe { h.bind(cx).sexp().set_cdr(new_table_sexp) };
    if resize {
        write_meta(cx, h, HT_META_K, new_k);
    }
    let mut new_count: c_int = 0;
    let ot_ref = old_table.bind(cx);
    if ot_ref.sexptype() != VECSXP || ot_ref.is_altrep() || ot_ref.len() != Some(old_size) {
        return Err(cx.error("hash table object is corrupted"));
    }
    let ot_sexp = ot_ref.sexp();
    for i in 0..old_size {
        // SAFETY: `i < old_size` on live standard VECSXP; no GC runs in this loop.
        let mut cell = unsafe { ot_sexp.std_data().cast::<Sexp>().add(i).read() };
        while cell != nil {
            // SAFETY: `cell` is a validated LISTSXP cell; no GC runs here.
            let (key_sexp, next) = unsafe { (cell.tag(), cell.cdr()) };
            // SAFETY: `key_sexp` is a live object of this isolate.
            let key_ref = unsafe { Ref::from_sexp(key_sexp, cx) };
            let idx = ht_hash_ref(cx, ht_type, new_k, key_ref).map_err(|m| cx.error(m))? % new_size;
            // SAFETY: `idx < new_size` on live standard VECSXP; write barriers
            // maintained by `set_cdr` and `store`.
            unsafe {
                let slot = new_table_sexp.std_data().cast::<Sexp>().add(idx);
                let head = slot.read();
                cell.set_cdr(head);
                new_table_sexp.store(slot, cell);
            }
            new_count += 1;
            cell = next;
        }
    }
    write_meta(cx, h, HT_META_COUNT, new_count);
    Ok(())
}

// R: unique.c:getcell
fn getcell(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, key: Root<'_>) -> RResult<(Sexp, usize)> {
    if !ht_is_valid(cx, h) {
        rehash(cx, s, h, false)?;
    }
    let (_count, ht_type, k) = read_meta(cx, h)?;
    let (table_sexp, tlen) = ht_table_checked(cx, h)?;
    let idx = ht_hash(cx, ht_type, k, key)? % tlen;
    // SAFETY: `idx < tlen` on validated standard VECSXP.
    let mut chain = unsafe { table_sexp.std_data().cast::<Sexp>().add(idx).read() };
    let nil = cx.nil().sexp();
    while chain != nil {
        check_cell(cx, chain)?;
        // SAFETY: `chain` is a validated LISTSXP cell.
        let tag_sexp = unsafe { chain.tag() };
        if ht_equal(cx, ht_type, tag_sexp, key)? {
            return Ok((chain, idx));
        }
        // SAFETY: `chain` is a validated LISTSXP cell.
        chain = unsafe { chain.cdr() };
    }
    Ok((nil, idx))
}

// R: unique.c:R_sethash
fn sethash_inner(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, key: Root<'_>, value: Root<'_>) -> RResult<Sexp> {
    let (cell, mut idx) = getcell(cx, s, h, key)?;
    let nil = cx.nil().sexp();
    if cell == nil {
        let (count, _, _) = read_meta(cx, h)?;
        let new_count = count + 1;
        let tsize = ht_table(cx, h).len().unwrap_or(0);
        if (new_count as f64) > 0.5 * (tsize as f64) {
            rehash(cx, s, h, true)?;
            let (_, new_idx) = getcell(cx, s, h, key)?;
            idx = new_idx;
        }
        let table = s.root(cx, ht_table(cx, h));
        // SAFETY: `idx < table.len()` on live VECSXP.
        let old_head = unsafe { table.bind(cx).sexp().std_data().cast::<Sexp>().add(idx).read() };
        // SAFETY: `old_head` is a live LISTSXP or R_NilValue of this isolate.
        let old_head_root = s.root(cx, unsafe { Ref::from_sexp(old_head, cx) });
        let chain = alloc(cx, s, |cx| {
            let v = value.bind(cx).sexp();
            let k = key.bind(cx).sexp();
            let oh = old_head_root.bind(cx).sexp();
            // SAFETY: rooted objects of this isolate; `alloc_node_raw` handles refcnt.
            unsafe {
                let n = cx.alloc_node_raw(LISTSXP, v, oh, k)?;
                Ok(Ref::from_sexp(n, cx))
            }
        })?;
        // SAFETY: `table` and `chain` are live; `idx` is in bounds.
        unsafe {
            let ts = table.bind(cx).sexp();
            ts.store(ts.std_data().cast::<Sexp>().add(idx), chain);
        }
        write_meta(cx, h, HT_META_COUNT, new_count);
    } else {
        let v = value.bind(cx).sexp();
        // SAFETY: `cell` and `v` are live objects of this isolate.
        unsafe { cell.set_car(v) };
    }
    Ok(value.bind(cx).sexp())
}

pub(crate) fn mkhashtab_impl(cx: &mut Cx, s: Scope<'_>, ht_type: c_int, k: c_int) -> RResult<Sexp> {
    let k = if !(3..=30).contains(&k) { 3 } else { k };
    let size = 1isize << (k as u32);
    match ht_type {
        HT_TYPE_IDENTICAL | HT_TYPE_ADDRESS => {}
        _ => return Err(cx.error("bad hash table type")),
    }
    let table_sexp = alloc_vector(cx, s, VECSXP as u32, size)?;
    // SAFETY: freshly allocated live VECSXP of this isolate.
    let table = s.root(cx, unsafe { Ref::from_sexp(table_sexp, cx) });
    let meta_sexp = alloc_vector(cx, s, INTSXP as u32, HT_META_SIZE as isize)?;
    // SAFETY: freshly allocated live INTSXP of this isolate.
    let meta = s.root(cx, unsafe { Ref::from_sexp(meta_sexp, cx) });
    let ext = alloc(cx, s, |cx| {
        let nil = cx.nil().sexp();
        let t = meta.bind(cx).sexp();
        let p = table.bind(cx).sexp();
        // SAFETY: rooted objects of this isolate.
        unsafe {
            let x = cx.alloc_node_raw(EXTPTRSXP, nil, p, t)?;
            x.set_extptr_addr(epoch_ptr(cx.gc_move_epoch()));
            Ok(Ref::from_sexp(x, cx))
        }
    })?;
    // SAFETY: freshly allocated live EXTPTRSXP of this isolate.
    let ext_root = s.root(cx, unsafe { Ref::from_sexp(ext, cx) });
    write_meta(cx, ext_root, HT_META_COUNT, 0);
    write_meta(cx, ext_root, HT_META_TYPE, ht_type);
    write_meta(cx, ext_root, HT_META_K, k);
    Ok(ext)
}

fn extract_hashtable_ptr(cx: &Cx, h: Root<'_>) -> Result<Sexp, &'static str> {
    let r = h.bind(cx);
    if r.sexptype() != VECSXP || r.len() != Some(1) || !robigo_rtbuiltins::attrib::inherits(r, b"hashtab") {
        return Err("not a proper hash table object");
    }
    // SAFETY: length-1 VECSXP; element is live in this isolate.
    let p = unsafe { r.sexp().std_data().cast::<Sexp>().read() };
    // SAFETY: `p` is a live element of `h` in this isolate.
    if unsafe { Ref::from_sexp(p, cx) }.sexptype() != EXTPTRSXP {
        return Err("hash table object is corrupted");
    }
    Ok(p)
}

pub(crate) fn as_hashtable_impl(cx: &mut Cx, h: Root<'_>) -> RResult<Sexp> {
    extract_hashtable_ptr(cx, h).map_err(|msg| cx.error(msg))
}

pub(crate) fn is_hashtable_impl(cx: &Cx, h: Root<'_>) -> bool {
    extract_hashtable_ptr(cx, h).is_ok()
}

pub(crate) fn gethash_impl(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, key: Root<'_>, nomatch: Root<'_>) -> RResult<Sexp> {
    let (cell, _) = getcell(cx, s, h, key)?;
    if cell == cx.nil().sexp() {
        Ok(nomatch.bind(cx).sexp())
    } else {
        // SAFETY: `cell` is a live LISTSXP cell.
        Ok(unsafe { cell.car() })
    }
}

pub(crate) fn sethash_impl(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, key: Root<'_>, value: Root<'_>) -> RResult<Sexp> {
    sethash_inner(cx, s, h, key, value)
}

pub(crate) fn remhash_impl(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, key: Root<'_>) -> RResult<bool> {
    let (cell, idx) = getcell(cx, s, h, key)?;
    let nil = cx.nil().sexp();
    if cell == nil {
        return Ok(false);
    }
    let table = ht_table(cx, h).sexp();
    // SAFETY: `idx` is in bounds of `table`; `cell` is a live LISTSXP in bucket `idx`.
    unsafe {
        let slot = table.std_data().cast::<Sexp>().add(idx);
        let head = slot.read();
        if cell == head {
            table.store(slot, cell.cdr());
        } else {
            let mut prev = head;
            while prev.cdr() != cell {
                prev = prev.cdr();
            }
            prev.set_cdr(cell.cdr());
        }
        cell.set_car(nil);
        cell.set_tag(nil);
    }
    let (count, _, _) = read_meta(cx, h)?;
    write_meta(cx, h, HT_META_COUNT, count.saturating_sub(1));
    Ok(true)
}

pub(crate) fn numhash_impl(cx: &mut Cx, h: Root<'_>) -> RResult<c_int> {
    let (count, _, _) = read_meta(cx, h)?;
    Ok(count)
}

pub(crate) fn typhash_impl(cx: &mut Cx, h: Root<'_>) -> RResult<c_int> {
    let (_, ht_type, _) = read_meta(cx, h)?;
    Ok(ht_type)
}

pub(crate) fn maphash_impl(cx: &mut Cx, s: Scope<'_>, h: Root<'_>, fun: Root<'_>) -> RResult<Sexp> {
    let (table_sexp, size) = ht_table_checked(cx, h)?;
    // SAFETY: validated live VECSXP of this isolate.
    let table = s.root(cx, unsafe { Ref::from_sexp(table_sexp, cx) });
    let fun_sym_s = alloc(cx, s, |cx| Ok(cx.install(b"FUN")?.as_ref()))?;
    let key_sym_s = alloc(cx, s, |cx| Ok(cx.install(b"key")?.as_ref()))?;
    let val_sym_s = alloc(cx, s, |cx| Ok(cx.install(b"value")?.as_ref()))?;
    // SAFETY: freshly installed live symbols of this isolate.
    let fun_sym = s.root(cx, unsafe { Ref::from_sexp(fun_sym_s, cx) });
    // SAFETY: freshly installed live symbols of this isolate.
    let key_sym = s.root(cx, unsafe { Ref::from_sexp(key_sym_s, cx) });
    // SAFETY: freshly installed live symbols of this isolate.
    let val_sym = s.root(cx, unsafe { Ref::from_sexp(val_sym_s, cx) });
    let global = s.root(cx, cx.global_env());
    let env_s = alloc(cx, s, |cx| cx.new_env(global.bind(cx), false, 0))?;
    // SAFETY: freshly allocated live ENVSXP of this isolate.
    let env = s.root(cx, unsafe { Ref::from_sexp(env_s, cx) });
    let call_s = alloc(cx, s, |cx| {
        let nil = cx.nil().sexp();
        // SAFETY: rooted objects of this isolate.
        unsafe {
            let c3 = cx.alloc_node_raw(LISTSXP, val_sym.bind(cx).sexp(), nil, nil)?;
            let c2 = cx.alloc_node_raw(LISTSXP, key_sym.bind(cx).sexp(), c3, nil)?;
            let c1 = cx.alloc_node_raw(LANGSXP, fun_sym.bind(cx).sexp(), c2, nil)?;
            Ok(Ref::from_sexp(c1, cx))
        }
    })?;
    // SAFETY: freshly allocated live LANGSXP of this isolate.
    let call_root = s.root(cx, unsafe { Ref::from_sexp(call_s, cx) });
    cx.define_var(fun_sym, fun, env)?;
    let cell = s.root(cx, cx.nil());
    let next_root = s.root(cx, cx.nil());
    for i in 0..size {
        {
            let t = table.bind(cx).sexp();
            // SAFETY: `i < size` on live VECSXP.
            let c = unsafe { t.std_data().cast::<Sexp>().add(i).read() };
            // SAFETY: live LISTSXP or R_NilValue of this isolate.
            cell.reset(cx).set(cx, unsafe { Ref::from_sexp(c, cx) });
        }
        while cell.bind(cx).sexptype() != NILSXP {
            check_cell(cx, cell.bind(cx).sexp())?;
            {
                let c = cell.bind(cx).sexp();
                // SAFETY: `c` is a verified live LISTSXP cell.
                next_root.reset(cx).set(cx, unsafe { Ref::from_sexp(c.cdr(), cx) });
            }
            cx.scope(|cx, s2| {
                let (key, val) = {
                    let c = cell.bind(cx).sexp();
                    // SAFETY: `c` is a live LISTSXP cell.
                    unsafe { (s2.root(cx, Ref::from_sexp(c.tag(), cx)), s2.root(cx, Ref::from_sexp(c.car(), cx))) }
                };
                cx.define_var(key_sym, key, env)?;
                cx.define_var(val_sym, val, env)?;
                let out = s2.out(cx);
                robigo_rt::eval(cx, call_root, env, out)
            })?;
            cell.replace_from(cx, next_root);
        }
    }
    Ok(cx.nil().sexp())
}

pub(crate) fn clrhash_impl(cx: &mut Cx, h: Root<'_>) -> RResult<()> {
    let (tsexp, size) = ht_table_checked(cx, h)?;
    let nil = cx.nil().sexp();
    for i in 0..size {
        // SAFETY: `i < size` on validated standard VECSXP.
        let slot = unsafe { tsexp.std_data().cast::<Sexp>().add(i) };
        // SAFETY: `slot` is in bounds of `tsexp`.
        let mut cell = unsafe { slot.read() };
        while cell != nil {
            check_cell(cx, cell)?;
            // SAFETY: `cell` is a validated LISTSXP cell.
            unsafe {
                let next = cell.cdr();
                cell.set_car(nil);
                cell.set_tag(nil);
                cell = next;
            }
        }
        // SAFETY: `slot` is in bounds of `tsexp`.
        unsafe { tsexp.store(slot, nil) };
    }
    write_meta(cx, h, HT_META_COUNT, 0);
    Ok(())
}

entry! {
    /// `R_mkhashtab(type, K)`.
    // R: unique.c:R_mkhashtab
    [2] fn R_mkhashtab(ht_type: c_int, k: c_int) -> Sexp => |cx, s| {
        mkhashtab_impl(cx, s, ht_type, k)
    }

    /// `R_asHashtable(h)`.
    // R: unique.c:R_asHashtable
    [1] fn R_asHashtable(h: Sexp) -> Sexp => |cx, _s| {
        as_hashtable_impl(cx, h)
    }

    /// `R_HashtabSEXP(h)`.
    // R: unique.c:R_HashtabSEXP
    [1] fn R_HashtabSEXP(h: Sexp) -> Sexp => |cx, _s| {
        Ok(h.bind(cx).sexp())
    }

    /// `R_isHashtable(h)`.
    // R: unique.c:R_isHashtable
    [1] fn R_isHashtable(h: Sexp) -> c_int => |cx, _s| {
        Ok(is_hashtable_impl(cx, h) as c_int)
    }

    /// `R_gethash(h, key, nomatch)`.
    // R: unique.c:R_gethash
    [3] fn R_gethash(h: Sexp, key: Sexp, nomatch: Sexp) -> Sexp => |cx, s| {
        gethash_impl(cx, s, h, key, nomatch)
    }

    /// `R_sethash(h, key, value)`.
    // R: unique.c:R_sethash
    [3] fn R_sethash(h: Sexp, key: Sexp, value: Sexp) -> Sexp => |cx, s| {
        sethash_impl(cx, s, h, key, value)
    }

    /// `R_remhash(h, key)`.
    // R: unique.c:R_remhash
    [2] fn R_remhash(h: Sexp, key: Sexp) -> c_int => |cx, s| {
        Ok(remhash_impl(cx, s, h, key)? as c_int)
    }

    /// `R_numhash(h)`.
    // R: unique.c:R_numhash
    [1] fn R_numhash(h: Sexp) -> c_int => |cx, _s| {
        numhash_impl(cx, h)
    }

    /// `R_typhash(h)`.
    // R: unique.c:R_typhash
    [1] fn R_typhash(h: Sexp) -> c_int => |cx, _s| {
        typhash_impl(cx, h)
    }

    /// `R_maphash(h, FUN)`.
    // R: unique.c:R_maphash
    [2] fn R_maphash(h: Sexp, fun: Sexp) -> Sexp => |cx, s| {
        maphash_impl(cx, s, h, fun)
    }

    /// `R_clrhash(h)`.
    // R: unique.c:R_clrhash
    [1] fn R_clrhash(h: Sexp) -> () => |cx, _s| {
        clrhash_impl(cx, h)
    }
}
