//! `R_Serialize` and `WriteItem`, ported.
//!
//! The walk reads the object graph raw, as GNU R's does, under `&mut Cx`
//! but without collecting: a raw `Sexp` it holds stays valid as long as
//! nothing collects. A few points of the walk run code that may collect
//! (GNU R's too): the persistent-name hook (R code), the warning for a
//! package environment, `FRAME()` of a slot frame (it allocates the
//! pairlist GNU R has), a promise's unboxed value (boxed once). Each is an
//! *effect point*: its result is kept, by its position in the walk's
//! sequence of effect points, in a global root. If a collection happened
//! while it ran, the walk's raw pointers may be stale (the moving
//! collector of `ROBIGO_GC_MOVE=1` moves objects, any collection may free
//! a frame snapshot), so the walk starts over from the root object, with
//! an empty output and reference table, and takes the kept results of the
//! effect points it passes again instead of running them again. The walk
//! is deterministic given those results, so every effect happens once, in
//! GNU R's order (the hook is called at every encounter of a hooked
//! object, as `GetPersistentName` is), and the output is what one walk
//! without collections writes.
//!
//! One case differs from GNU R: an effect point whose R code changes the
//! object being serialized (a refhook that assigns into an environment
//! written earlier in the same call) and collects. GNU R has written the
//! earlier parts already and keeps their old contents; the walk that
//! starts over writes them as they are now, and a change to the graph's
//! shape can move later effect points' places. Resuming from rooted walk
//! state instead of starting over would remove it.

#![allow(unsafe_code)]

use super::stream::{NativeOut, OutStream};
use super::*;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Global, Out, RError, RResult, Ref, Root};
use std::collections::HashMap;

type FxHashMap<K, V> = HashMap<K, V, robigo_heap::BuildFx>;

pub(super) enum WErr {
    R(RError),
    Restart,
}

impl From<RError> for WErr {
    fn from(e: RError) -> WErr {
        WErr::R(e)
    }
}

type W<T> = Result<T, WErr>;

use robigo_heap::gp::charsxp::{CACHED as CACHED_MASK, HASHASH as HASHASH_MASK};
use robigo_heap::gp::env::FRAME_LOCK as FRAME_LOCK_MASK;
use robigo_heap::gp::vector::GROWABLE as GROWABLE_MASK;

// R: serialize.c:PackFlags
pub(super) fn pack_flags(t: i32, mut levs: u16, isobj: bool, hasattr: bool, hastag: bool) -> i32 {
    if t == CHARSXP as i32 {
        levs &= !(CACHED_MASK | HASHASH_MASK);
    } else if matches!(t as u8, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP) {
        levs &= !GROWABLE_MASK;
    }
    let mut val = t | ((levs as i32) << 12);
    if isobj {
        val |= IS_OBJECT_BIT_MASK;
    }
    if hasattr {
        val |= HAS_ATTR_BIT_MASK;
    }
    if hastag {
        val |= HAS_TAG_BIT_MASK;
    }
    val
}

pub(super) struct Writer<'h> {
    pub out: OutStream,
    /// The reference table: an object's address and its index (1-based).
    // address-key: cleared at the top of every WErr::Restart pass after any collection
    refs: FxHashMap<usize, i32>,
    count: i32,
    hook: Option<Root<'h>>,
    /// The effect points' results so far, by their position in the walk.
    effects: Vec<Global>,
    /// This pass's closures robigo-rt's JIT compiled, by address, and the
    /// position in `effects` of the R_cmpfun1 result written for each: a
    /// closure the graph reaches again is written from it, not compiled
    /// again (reset with each pass, as `refs` is: a restart may move them).
    /// Only compiles that gave byte code are kept. The position is valid
    /// because [`Writer::cmpfun1`] is exactly one [`Writer::effect`], whose
    /// result `effects` keeps at the walk's position (`seq`) for the whole
    /// call, across restarts (a debug assertion checks the one).
    // address-key: cleared at the top of every WErr::Restart pass after any collection
    jit: FxHashMap<usize, usize>,
    seq: usize,
    depth: usize,
    /// A C API stream's (`R_Serialize(s, stream)`), and how much of the
    /// output it has been given: the bytes and the writes (`out.chunks`).
    /// A walk that starts over writes the same bytes again, and the stream
    /// gets only those past what it has.
    native: Option<&'h mut dyn NativeOut>,
    delivered: usize,
    delivered_chunks: usize,
    /// Where `out.buf` and `out.chunks` start in this pass's output: what
    /// the stream has is dropped from them ([`Writer::deliver`]).
    base: usize,
    chunk_base: usize,
}

/// A walk that started over did not reach the C stream's delivered
/// counts (chunks, and bytes up to them) as it made its writes again: C
/// code (the stream's writes, or a hook) changed the object.
const OBJECT_CHANGED: &str = "robigo: R_Serialize's object changed while a C stream was given its bytes";

/// The bytes a C API stream's writer holds before it gives them to the
/// stream ([`Writer::stream_out`]): GNU R keeps none.
const STREAM_AT: usize = 1 << 16;

/// GNU R's blocks of a vector's elements (`OutIntegerVec`, `OutRealVec`,
/// `OutComplexVec`: 8096 elements; a RAWSXP's `CHUNK_SIZE`, 8096 bytes).
const VEC_BLOCK: usize = 8096;

// R: serialize.c:R_Serialize
pub(super) fn serialize_stream(cx: &mut Cx, s: Root<'_>, out: OutStream, hook: Option<Root<'_>>) -> RResult<OutStream> {
    serialize_to(cx, s, out, hook, None)
}

/// [`serialize_stream`] to a C API stream (`native`), which gets the
/// bytes, by the writes GNU R makes (`out` is chunked), before each call
/// of its hook and at the end.
// R: serialize.c:R_Serialize
pub(super) fn serialize_to<'h>(
    cx: &mut Cx,
    s: Root<'_>,
    out: OutStream,
    hook: Option<Root<'h>>,
    native: Option<&'h mut dyn NativeOut>,
) -> RResult<OutStream> {
    debug_assert!(native.is_none() || out.chunks.is_some(), "a C API stream's output is chunked");
    let mut w = Writer {
        out,
        refs: FxHashMap::default(),
        count: 0,
        hook,
        effects: Vec::new(),
        jit: FxHashMap::default(),
        seq: 0,
        depth: 0,
        native,
        delivered: 0,
        delivered_chunks: 0,
        base: 0,
        chunk_base: 0,
    };
    // (a walk that starts over starts with `R_compile_pkgs` as the first
    // did: it is off while a closure compiled on write is written)
    let compile_pkgs = crate::prims::state(cx).compile_pkgs.get();
    let r = loop {
        crate::prims::state(cx).compile_pkgs.set(compile_pkgs);
        w.out.buf.clear();
        if let Some(c) = &mut w.out.chunks {
            c.clear();
        }
        w.base = 0;
        w.chunk_base = 0;
        w.refs.clear();
        w.jit.clear();
        w.count = 0;
        w.seq = 0;
        w.depth = 0;
        let mut go = || -> W<()> {
            w.header(cx)?;
            let x = s.bind(cx).sexp();
            w.item(cx, x)
        };
        match go() {
            Ok(()) => break Ok(()),
            Err(WErr::R(e)) => break Err(e),
            Err(WErr::Restart) => continue,
        }
    };
    for g in w.effects.drain(..) {
        cx.release_global(g);
    }
    // a walk that started over and ended before what the stream already
    // has: C code changed what it writes ([`Writer::deliver`]'s check)
    let short =
        w.native.is_some() && w.out.chunks.as_ref().is_some_and(|c| w.delivered_chunks > w.chunk_base + c.len());
    if r.is_ok() && short {
        return Err(cx.error(OBJECT_CHANGED));
    }
    // the rest of the output (up to the error: GNU R has streamed it)
    let d = w.deliver(cx);
    // (what is still to deliver precedes the walk's error in the stream)
    d?;
    r?;
    Ok(w.out)
}

pub(super) fn serialize(cx: &mut Cx, s: Root<'_>, out: OutStream, hook: Option<Root<'_>>) -> RResult<Vec<u8>> {
    serialize_stream(cx, s, out, hook).map(|o| o.buf)
}

impl Writer<'_> {
    /// `WriteBC(s)`: byte code, after the number of its language cells
    /// that are reached more than once (`ScanForCircles`) plus one; those
    /// are written once as `BCREPDEF` and then as `BCREPREF`.
    ///
    /// # Safety
    /// `s` is a live BCODESXP reachable from the rooted object, and nothing
    /// has collected since it was read.
    // R: serialize.c:WriteBC
    unsafe fn bc(&mut self, cx: &mut Cx, s: Sexp) -> W<()> {
        // address-key: dropped and rebuilt on every WErr::Restart pass after any collection
        // SAFETY: the caller's contract.
        let mut reps = unsafe { scan_for_circles(cx, s) };
        self.out.integer(reps.len() as i32 + 1);
        let mut next = 0;
        // SAFETY: the caller's contract.
        unsafe { self.bc1(cx, s, &mut reps, &mut next) }
    }

    /// `WriteBC1(s)`: the code, decoded (`R_bcDecode`: robigo-rt keeps it
    /// decoded, so a plain integer vector of the same ints, written as one
    /// without allocating it), then the constants, byte code and language
    /// cells among them in their own representation.
    ///
    /// # Safety
    /// As for [`Writer::bc`].
    // R: serialize.c:WriteBC1, eval.c:R_bcDecode
    unsafe fn bc1(
        &mut self,
        cx: &mut Cx,
        s: Sexp,
        // address-key: scoped to one pass; dropped and rebuilt on WErr::Restart
        reps: &mut FxHashMap<usize, Option<i32>>,
        next: &mut i32,
    ) -> W<()> {
        // SAFETY: the caller's contract: a live BCODESXP, its CAR the code
        // (an INTSXP, or R_NilValue for empty code) and CDR the constants.
        unsafe {
            let code = s.car();
            let ints: &[i32] = if code.typ() == INTSXP {
                std::slice::from_raw_parts(code.std_data() as *const i32, code.std_len() as usize)
            } else {
                &[]
            };
            self.out.integer(pack_flags(INTSXP as i32, 0, false, false, false));
            self.write_length(ints.len());
            self.out.ints(ints);
            let consts = s.cdr();
            let n = if consts.typ() == VECSXP { consts.std_len() as usize } else { 0 };
            self.out.integer(n as i32);
            for i in 0..n {
                let c = *(consts.std_data() as *const Sexp).add(i);
                match c.typ() {
                    BCODESXP => {
                        self.out.integer(BCODESXP as i32);
                        self.bc1(cx, c, reps, next)?;
                    }
                    LANGSXP | LISTSXP => self.bc_lang(cx, c, reps, next)?,
                    t => {
                        self.out.integer(t as i32);
                        self.item(cx, c)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `WriteBCLang(s)`: a language or pairlist cell (its type, `ATTR...`
    /// with attributes, then the attributes, TAG, and CAR and CDR the same
    /// way), `BCREPDEF` the first time a shared one is written and
    /// `BCREPREF` after; anything else a pad and the item.
    ///
    /// # Safety
    /// As for [`Writer::bc`], `s` any object reachable from it.
    // R: serialize.c:WriteBCLang
    unsafe fn bc_lang(
        &mut self,
        cx: &mut Cx,
        s: Sexp,
        // address-key: scoped to one pass; dropped and rebuilt on WErr::Restart
        reps: &mut FxHashMap<usize, Option<i32>>,
        next: &mut i32,
    ) -> W<()> {
        cx.check_c_stack()?;
        // SAFETY: the caller's contract.
        unsafe {
            let t = s.typ();
            if !matches!(t, LANGSXP | LISTSXP) {
                self.out.integer(0);
                return self.item(cx, s);
            }
            if let Some(r) = reps.get_mut(&s.addr()) {
                match *r {
                    None => {
                        let i = *next;
                        *next += 1;
                        *r = Some(i);
                        self.out.integer(BCREPDEF);
                        self.out.integer(i);
                    }
                    Some(i) => {
                        self.out.integer(BCREPREF);
                        self.out.integer(i);
                        return Ok(());
                    }
                }
            }
            let nil = cx.nil().sexp();
            let attr = s.attrib_raw();
            let ty = match (t, attr != nil) {
                (LANGSXP, true) => ATTRLANGSXP,
                (LISTSXP, true) => ATTRLISTSXP,
                _ => t as i32,
            };
            self.out.integer(ty);
            if attr != nil {
                self.item(cx, attr)?;
            }
            self.item(cx, s.tag())?;
            self.bc_lang(cx, s.car(), reps, next)?;
            self.bc_lang(cx, s.cdr(), reps, next)
        }
    }

    // R: serialize.c:OutFormat, R_Serialize
    fn header(&mut self, cx: &mut Cx) -> W<()> {
        match self.out.fmt {
            Format::Ascii | Format::AsciiHex => self.out.bytes(b"A\n"),
            Format::Binary => self.out.bytes(b"B\n"),
            Format::Xdr => self.out.bytes(b"X\n"),
            Format::Any => return Err(cx.error("must specify ascii, binary, or xdr format").into()),
        }
        match self.out.version {
            2 => {
                self.out.integer(2);
                self.out.integer(R_VERSION);
                self.out.integer(r_version(2, 3, 0));
            }
            3 => {
                self.out.integer(3);
                self.out.integer(R_VERSION);
                self.out.integer(r_version(3, 5, 0));
                let enc = native_encoding(cx);
                self.out.integer(enc.len() as i32);
                self.out.string(enc.as_bytes());
            }
            v => return Err(cx.error(&format!("version {v} not supported")).into()),
        }
        Ok(())
    }

    /// Run the effect point `f` (or take its kept result): its result,
    /// raw, or a restart if it collected.
    fn effect(&mut self, cx: &mut Cx, f: impl FnOnce(&mut Cx, Out<'_>) -> RResult<()>) -> W<Sexp> {
        if self.seq < self.effects.len() {
            let x = self.effects[self.seq].bind(cx).sexp();
            self.seq += 1;
            return Ok(x);
        }
        let before = cx.gc_stats().collections;
        let g = cx.scope(|cx, s| {
            let r = s.capture(cx, f)?;
            Ok::<_, RError>(cx.global(r.bind(cx)))
        })?;
        self.effects.push(g);
        self.seq += 1;
        if cx.gc_stats().collections != before {
            return Err(WErr::Restart);
        }
        Ok(self.effects[self.seq - 1].bind(cx).sexp())
    }

    /// Give the C API stream the writes made since it was last given
    /// some ([`Writer::native`]); a walk that started over and has not yet
    /// written them again has none to give.
    /// A write that fails ends the stream's writes: GNU R's longjmp leaves
    /// the stream there, with no write after it.
    /// What the stream has is then dropped from the buffer (`base`,
    /// `chunk_base`: the counts stay absolute, so a walk that started over
    /// drops its writes up to `delivered` as it makes them again).
    fn deliver(&mut self, cx: &mut Cx) -> RResult<()> {
        let Some(native) = self.native.as_deref_mut() else { return Ok(()) };
        let Some(chunks) = &mut self.out.chunks else { return Ok(()) };
        // a walk that started over has made the stream's writes again: the
        // same bytes, unless C code changed what it writes in between
        let skip = self.delivered_chunks - self.chunk_base;
        if skip <= chunks.len() && self.base + chunks[..skip].iter().sum::<usize>() != self.delivered {
            self.native = None;
            return Err(cx.error(OBJECT_CHANGED));
        }
        let mut r = Ok(());
        while self.delivered_chunks < self.chunk_base + chunks.len() {
            let len = chunks[self.delivered_chunks - self.chunk_base];
            let at = self.delivered - self.base;
            self.delivered += len;
            self.delivered_chunks += 1;
            r = native.write(cx, &self.out.buf[at..at + len]);
            if r.is_err() {
                break;
            }
        }
        if r.is_err() {
            self.native = None;
        }
        // the stream's writes, or a replay's writes it already has
        let k = (self.delivered_chunks - self.chunk_base).min(chunks.len());
        let bytes: usize = chunks[..k].iter().sum();
        chunks.drain(..k);
        self.out.buf.drain(..bytes);
        self.chunk_base += k;
        self.base += bytes;
        r
    }

    /// Give a C API stream what has been written once there is
    /// [`STREAM_AT`] of it, as GNU R streams each write; its writes run C
    /// code, so a collection in them starts the walk over.
    #[inline]
    fn stream_out(&mut self, cx: &mut Cx) -> W<()> {
        if self.native.is_none() || self.out.buf.len() < STREAM_AT {
            return Ok(());
        }
        let before = cx.gc_stats().collections;
        self.deliver(cx)?;
        if cx.gc_stats().collections != before {
            return Err(WErr::Restart);
        }
        Ok(())
    }

    /// `put(out, xs)`, or for a C API stream block by block
    /// ([`VEC_BLOCK`] elements: GNU R's writes), each given to the stream
    /// ([`Writer::stream_out`]) before the next.
    /// Each block is borrowed only while it is encoded: the stream's
    /// writes run C code, which may collect and move the vector (then
    /// the walk starts over, before `data` is read again).
    ///
    /// # Safety
    /// `data` points to `n` elements of a live vector the walk holds.
    unsafe fn put_blocks<T>(
        &mut self,
        cx: &mut Cx,
        data: *const T,
        n: usize,
        per: usize,
        put: fn(&mut OutStream, &[T]),
    ) -> W<()> {
        if self.native.is_none() {
            // SAFETY: the caller's; nothing runs before it is encoded.
            put(&mut self.out, unsafe { std::slice::from_raw_parts(data, n) });
            return Ok(());
        }
        for at in (0..n).step_by(per) {
            // SAFETY: the caller's, `at..` in range; the vector has not
            // moved (a collection would have restarted the walk).
            put(&mut self.out, unsafe { std::slice::from_raw_parts(data.add(at), per.min(n - at)) });
            self.stream_out(cx)?;
        }
        Ok(())
    }

    fn hash_add(&mut self, x: Sexp) {
        self.count += 1;
        self.refs.insert(x.addr(), self.count);
    }

    // R: serialize.c:OutRefIndex
    fn out_ref_index(&mut self, i: i32) {
        if i > MAX_PACKED_INDEX {
            self.out.integer(REFSXP);
            self.out.integer(i);
        } else {
            self.out.integer((i << 8) | REFSXP);
        }
    }

    // R: serialize.c:WriteLENGTH
    fn write_length(&mut self, n: usize) {
        if n > i32::MAX as usize {
            let n64 = n as u64;
            self.out.integer(-1);
            self.out.integer((n64 / 4_294_967_296) as i32);
            self.out.integer((n64 % 4_294_967_296) as u32 as i32);
        } else {
            self.out.integer(n as i32);
        }
    }

    // R: serialize.c:OutStringVec
    fn out_string_vec(&mut self, cx: &mut Cx, s: Sexp) -> W<()> {
        // SAFETY: a live STRSXP (checked by the caller); its elements are
        // CHARSXPs, written without collecting.
        unsafe {
            let n = s.std_len() as usize;
            self.out.integer(0);
            self.write_length(n);
            for i in 0..n {
                let c = *(s.std_data() as *const Sexp).add(i);
                self.item(cx, c)?;
            }
        }
        Ok(())
    }

    /// Whether `s` is a closure `R_compile_pkgs` compiles as it is written:
    /// its body not byte code, byte code not disabled, and not a reference
    /// class method or a default binding function (an S4 object of those
    /// classes), whose byte code would be dropped.
    ///
    /// # Safety
    /// `s` is live, reachable from the rooted object, and nothing has
    /// collected since it was read.
    // R: serialize.c:WriteItem
    unsafe fn compile_on_write(cx: &Cx, s: Sexp) -> bool {
        let st = crate::prims::state(cx);
        // SAFETY: the caller's contract; a closure's body is its CDR.
        unsafe {
            if st.compile_pkgs.get() == 0
                || s.typ() != CLOSXP
                || s.cdr().typ() == BCODESXP
                || st.jit.get().disable_bytecode
            {
                return false;
            }
            let x = Ref::from_sexp(s, cx);
            !x.is_s4()
                || !(robigo_rtbuiltins::attrib::inherits(x, b"refMethodDef")
                    || robigo_rtbuiltins::attrib::inherits(x, b"defaultBindingFunction"))
        }
    }

    /// Whether `s` is a closure robigo-rt's JIT has compiled (its own
    /// code, no BCODESXP for its body): GNU R's JIT has installed
    /// `R_cmpfun1`'s byte code as its BODY by now (eval.c:R_cmpfun), and
    /// serialize writes that, `R_disable_bytecode` or not: that setting
    /// stops byte code running, not an installed body being written. Not
    /// one marked NOJIT: the compiler declined it (R_cmpfun), and GNU R
    /// never offers a NOJIT closure to the JIT's compile again.
    ///
    /// # Safety
    /// As for [`Self::compile_on_write`].
    unsafe fn jit_compiled(s: Sexp) -> bool {
        // SAFETY: the caller's contract; a closure's body is its CDR.
        unsafe {
            s.typ() == CLOSXP
                && crate::jit::compiled(s)
                && s.gp() & crate::jit::NOJIT_MASK == 0
                && s.cdr().typ() != BCODESXP
        }
    }

    fn cmpfun1(&mut self, cx: &mut Cx, s: Sexp) -> W<Sexp> {
        let f = cx.global(
            // SAFETY: live, reachable from the rooted object.
            unsafe { Ref::from_sexp(s, cx) },
        );
        let r = self.effect(cx, |cx, out| {
            cx.scope(|cx, sc| {
                let fr = sc.root(cx, f.bind(cx));
                crate::jit::cmpfun1(cx, fr, out)
            })
        });
        cx.release_global(f);
        r
    }

    // R: serialize.c:GetPersistentName, CallHook
    fn persistent_name(&mut self, cx: &mut Cx, s: Sexp) -> W<Sexp> {
        let native_hook = self.native.as_ref().is_some_and(|n| n.has_hook());
        if self.hook.is_none() && !native_hook {
            return Ok(cx.nil().sexp());
        }
        // SAFETY: a live object.
        let t = unsafe { s.typ() };
        match t {
            WEAKREFSXP | EXTPTRSXP => {}
            ENVSXP => {
                if special_env(cx, s) || is_namespace_env(cx, s) || is_package_env(cx, s) {
                    return Ok(cx.nil().sexp());
                }
            }
            _ => return Ok(cx.nil().sexp()),
        }
        if native_hook {
            // the stream has every byte before the hook's own (a hook
            // replayed after a restart was given them the first time)
            if self.seq >= self.effects.len() {
                let before = cx.gc_stats().collections;
                self.deliver(cx)?;
                if cx.gc_stats().collections != before {
                    return Err(WErr::Restart);
                }
            }
            let obj = cx.global(
                // SAFETY: live, reachable from the rooted object.
                unsafe { Ref::from_sexp(s, cx) },
            );
            let mut native = self.native.take();
            let r = self.effect(cx, |cx, out| {
                cx.scope(|cx, sc| {
                    let x = sc.root(cx, obj.bind(cx));
                    native.as_deref_mut().expect("a C API stream").persist(cx, x, out)
                })
            });
            self.native = native;
            cx.release_global(obj);
            return r;
        }
        let Some(hook) = self.hook else { return Ok(cx.nil().sexp()) };
        let obj = cx.global(
            // SAFETY: live, reachable from the rooted object.
            unsafe { Ref::from_sexp(s, cx) },
        );
        let r = self.effect(cx, |cx, out| {
            cx.scope(|cx, sc| {
                let call = sc.out(cx);
                let c = call.root();
                cx.build(call, |cx| cx.lang2(hook.bind(cx), obj.bind(cx)))?;
                let g = sc.root(cx, cx.global_env());
                cx.eval(c, g, out)
            })
        });
        cx.release_global(obj);
        r
    }

    // R: serialize.c:WriteItem
    pub(super) fn item(&mut self, cx: &mut Cx, mut s: Sexp) -> W<()> {
        self.depth += 1;
        if self.depth.is_multiple_of(64) {
            cx.check_c_stack()?;
        }
        let r = (|| -> W<()> {
            // SAFETY: `s` is reachable from the rooted object and nothing
            // has collected since it was read (an effect point that
            // collected restarts the walk).
            unsafe {
                loop {
                    // a closure robigo-rt's JIT compiled: GNU R's JIT has made
                    // its BODY R_cmpfun1's byte code (so WriteItem's compile
                    // on write passes it over), and the same compile now
                    // writes what GNU R writes (the closure cmpfun makes: the
                    // formals, the code, the environment and attributes; no
                    // JIT bits, as R_CheckJIT cleared MAYBEJIT)
                    if Self::jit_compiled(s) {
                        let new_s = match self.jit.get(&s.addr()) {
                            Some(&k) => self.effects[k].bind(cx).sexp(),
                            None => {
                                // (cmpfun1 is one effect point: its result is
                                // kept at the position the walk is at now)
                                let k = self.seq;
                                let new_s = self.cmpfun1(cx, s)?;
                                debug_assert_eq!(self.seq, k + 1, "robigo: R_cmpfun1 is not one effect point");
                                // (a decline is not kept: the closure is NOJIT
                                // from here, so the walk never asks again)
                                if new_s.typ() == CLOSXP && new_s.cdr().typ() == BCODESXP {
                                    self.jit.insert(s.addr(), k);
                                }
                                new_s
                            }
                        };
                        if new_s.typ() == CLOSXP && new_s.cdr().typ() == BCODESXP {
                            return self.item(cx, new_s);
                        }
                        // R_cmpfun: the compiler declined, so GNU R's JIT left
                        // the source and set NOJIT, which no later write
                        // offers to the compiler again (below, the source
                        // as GNU R writes it: compiled on write under
                        // R_compile_pkgs, as it is otherwise)
                        s.set_gp(s.gp() | crate::jit::NOJIT_MASK);
                    }
                    if Self::compile_on_write(cx, s) {
                        // R_compile_pkgs off while the compiled closure is
                        // written (its environment's closures are written
                        // as they are), then TRUE; an error leaves it off
                        let st = crate::prims::state(cx);
                        st.compile_pkgs.set(0);
                        let new_s = self.cmpfun1(cx, s)?;
                        self.item(cx, new_s)?;
                        crate::prims::state(cx).compile_pkgs.set(1);
                        return Ok(());
                    }
                    if s.is_altrep() {
                        if !s.is_compact_seq() {
                            // Package ALTREP: R: serialize.c:WriteItem (ALTREP).
                            // Route callbacks and materialization through `self.effect` so
                            // any GC restarts the writer with fresh post-GC pointers and
                            // invokes each callback at most once.
                            let s_g = cx.global(Ref::from_sexp(s, cx));
                            if self.out.version >= 3 {
                                let st = self.effect(cx, |cx, out| {
                                    cx.scope(|cx, sc| {
                                        let sr = sc.root(cx, s_g.bind(cx));
                                        let so = sc.out(cx);
                                        let sr_out = so.root();
                                        if cx.altrep_serialized_state(sr, so)? {
                                            out.set(cx, sr_out.bind(cx));
                                        } else {
                                            out.set(cx, cx.unbound());
                                        }
                                        Ok(())
                                    })
                                });
                                cx.release_global(s_g);
                                let st = st?;
                                if st != cx.unbound().sexp() {
                                    self.out.integer(pack_flags(ALTREP_SXP, s.gp(), s.is_object(), false, false));
                                    self.item(cx, s.tag().attrib_raw())?;
                                    self.item(cx, st)?;
                                    return self.item(cx, s.attrib_raw());
                                }
                                // Serialized_state returned NULL: fall back to standard vector.
                                let s_g2 = cx.global(Ref::from_sexp(s, cx));
                                let mat = self.effect(cx, |cx, out| {
                                    cx.scope(|cx, sc| {
                                        let sr = sc.root(cx, s_g2.bind(cx));
                                        let m = sc.capture(cx, |cx, o| cx.altrep_to_std_vec(sr, false, o))?;
                                        let cur = sr.bind(cx).sexp();
                                        let ms = m.bind(cx).sexp();
                                        if cur.attrib_raw() != cx.nil().sexp() {
                                            let ar = sc.root(cx, Ref::from_sexp(cur.attrib_raw(), cx));
                                            cx.set_attrib_list(m, ar);
                                        }
                                        cx.set_object_bit(m, cur.is_object());
                                        ms.set_gp(cur.gp());
                                        out.set(cx, m.bind(cx));
                                        Ok(())
                                    })
                                });
                                cx.release_global(s_g2);
                                return self.item(cx, mat?);
                            }
                            let mat = self.effect(cx, |cx, out| {
                                cx.scope(|cx, sc| {
                                    let sr = sc.root(cx, s_g.bind(cx));
                                    let m = sc.capture(cx, |cx, o| cx.altrep_to_std_vec(sr, false, o))?;
                                    let cur = sr.bind(cx).sexp();
                                    let ms = m.bind(cx).sexp();
                                    if cur.attrib_raw() != cx.nil().sexp() {
                                        let ar = sc.root(cx, Ref::from_sexp(cur.attrib_raw(), cx));
                                        cx.set_attrib_list(m, ar);
                                    }
                                    cx.set_object_bit(m, cur.is_object());
                                    ms.set_gp(cur.gp());
                                    out.set(cx, m.bind(cx));
                                    Ok(())
                                })
                            });
                            cx.release_global(s_g);
                            return self.item(cx, mat?);
                        }
                        // one of robigo's classes: ALTREP_SERIALIZED_CLASS
                        // (the class object's ATTRIB) and _STATE (a compact
                        // sequence's info, data1); before version 3 the
                        // standard form below, its elements read by element
                        if self.out.version >= 3 {
                            self.out.integer(pack_flags(ALTREP_SXP, s.gp(), s.is_object(), false, false));
                            self.item(cx, s.tag().attrib_raw())?;
                            self.item(cx, s.car())?;
                            return self.item(cx, s.attrib_raw());
                        }
                    }
                    let t = s.typ();
                    let pn = if matches!(t, WEAKREFSXP | EXTPTRSXP | ENVSXP) {
                        self.persistent_name(cx, s)?
                    } else {
                        cx.nil().sexp()
                    };
                    if pn != cx.nil().sexp() {
                        if pn.typ() != STRSXP || pn.std_len() <= 0 {
                            return Err(cx.error("robigo: a persistent name hook's value that is not a non-empty character vector is not implemented yet").into());
                        }
                        self.hash_add(s);
                        self.out.integer(PERSISTSXP);
                        return self.out_string_vec(cx, pn);
                    }
                    if let Some(i) = save_special_hook(cx, s) {
                        self.out.integer(i);
                        return Ok(());
                    }
                    if matches!(t, SYMSXP | ENVSXP | EXTPTRSXP | WEAKREFSXP)
                        && let Some(&i) = self.refs.get(&s.addr())
                    {
                        self.out_ref_index(i);
                        return Ok(());
                    }
                    if t == SYMSXP {
                        self.hash_add(s);
                        self.out.integer(SYMSXP as i32);
                        // the isolate's PRINTNAME (H5), with its encoding
                        let pname = cx.printname_raw(s);
                        return self.item(cx, pname);
                    }
                    if t == ENVSXP {
                        self.hash_add(s);
                        return self.env(cx, s);
                    }
                    let nil = cx.nil().sexp();
                    let hastag = match t {
                        LISTSXP | LANGSXP | PROMSXP | DOTSXP => s.tag() != nil,
                        CLOSXP => true,
                        _ => false,
                    };
                    let hasattr = t != CHARSXP && s.attrib_raw() != nil;
                    if t == PROMSXP
                        && s.extra() & robigo_heap::extra::promise::BYTECODE != 0
                        && s.cdr().typ() != BCODESXP
                    {
                        return Err(cx
                            .error("robigo: serializing a promise of byte code is not implemented yet")
                            .into());
                    }
                    let flags = pack_flags(t as i32, s.gp(), s.is_object(), hasattr, hastag);
                    self.out.integer(flags);
                    match t {
                        LISTSXP | LANGSXP | PROMSXP | DOTSXP => {
                            if hasattr {
                                self.item(cx, s.attrib_raw())?;
                            }
                            if s.tag() != nil {
                                self.item(cx, s.tag())?;
                            }
                            let car =
                                if t == PROMSXP && s.promise_tag() != 0 { self.boxed_value(cx, s)? } else { s.car() };
                            self.item(cx, car)?;
                            s = s.cdr();
                            continue;
                        }
                        CLOSXP => {
                            if hasattr {
                                self.item(cx, s.attrib_raw())?;
                            }
                            self.item(cx, s.tag())?;
                            self.item(cx, s.car())?;
                            s = s.cdr();
                            continue;
                        }
                        EXTPTRSXP => {
                            self.hash_add(s);
                            self.item(cx, s.cdr())?;
                            self.item(cx, s.tag())?;
                        }
                        WEAKREFSXP => self.hash_add(s),
                        SPECIALSXP | BUILTINSXP => {
                            let name = crate::prims::prim_name(cx, Ref::from_sexp(s, cx)).unwrap_or("");
                            self.out.integer(name.len() as i32);
                            self.out.string(name.as_bytes());
                        }
                        CHARSXP => {
                            if s == cx.na_string().as_ref().sexp() {
                                self.out.integer(-1);
                            } else {
                                let b = s.char_bytes();
                                self.out.integer(b.len() as i32);
                                self.out.string(b);
                            }
                        }
                        INTSXP if s.is_altrep() => {
                            let n = robigo_rtcore::Ref::from_sexp(s, cx).len().unwrap_or(0);
                            self.write_length(n);
                            for at in (0..n).step_by(VEC_BLOCK) {
                                let end = (at + VEC_BLOCK).min(n);
                                let xs: Vec<i32> =
                                    (at..end).map(|i| robigo_rtcore::altrep::own::intseq_elt(s, i)).collect();
                                self.out.ints(&xs);
                                self.stream_out(cx)?;
                            }
                        }
                        REALSXP if s.is_altrep() => {
                            let n = robigo_rtcore::Ref::from_sexp(s, cx).len().unwrap_or(0);
                            self.write_length(n);
                            for at in (0..n).step_by(VEC_BLOCK) {
                                let end = (at + VEC_BLOCK).min(n);
                                let xs: Vec<f64> =
                                    (at..end).map(|i| robigo_rtcore::altrep::own::realseq_elt(s, i)).collect();
                                self.out.reals(&xs);
                                self.stream_out(cx)?;
                            }
                        }
                        LGLSXP | INTSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            self.put_blocks(cx, s.std_data() as *const i32, n, VEC_BLOCK, OutStream::ints)?;
                        }
                        REALSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            self.put_blocks(cx, s.std_data() as *const f64, n, VEC_BLOCK, OutStream::reals)?;
                        }
                        CPLXSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            self.put_blocks(
                                cx,
                                s.std_data() as *const f64,
                                2 * n,
                                2 * VEC_BLOCK,
                                OutStream::complexes,
                            )?;
                        }
                        STRSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            let na = cx.na_string().as_ref().sexp();
                            let data = s.std_data() as *const Sexp;
                            for i in 0..n {
                                let e = *data.add(i);
                                if e.typ() == CHARSXP {
                                    let flags = pack_flags(CHARSXP as i32, e.gp(), e.is_object(), false, false);
                                    self.out.integer(flags);
                                    if e == na {
                                        self.out.integer(-1);
                                    } else {
                                        let b = e.char_bytes();
                                        self.out.integer(b.len() as i32);
                                        self.out.string(b);
                                    }
                                } else {
                                    self.item(cx, e)?;
                                }
                                self.stream_out(cx)?;
                            }
                        }
                        VECSXP | EXPRSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            for i in 0..n {
                                let e = *(s.std_data() as *const Sexp).add(i);
                                self.item(cx, e)?;
                                self.stream_out(cx)?;
                            }
                        }
                        BCODESXP => self.bc(cx, s)?,
                        RAWSXP => {
                            let n = s.std_len() as usize;
                            self.write_length(n);
                            let data = s.std_data() as *const u8;
                            match self.out.fmt {
                                // R: serialize.c:WriteItem (RAWSXP: CHUNK_SIZE)
                                Format::Xdr | Format::Binary => {
                                    self.put_blocks(cx, data, n, VEC_BLOCK, OutStream::bytes)?
                                }
                                _ => {
                                    for at in (0..n).step_by(VEC_BLOCK) {
                                        for &b in std::slice::from_raw_parts(data.add(at), VEC_BLOCK.min(n - at)) {
                                            self.out.byte(b);
                                        }
                                        self.stream_out(cx)?;
                                    }
                                }
                            }
                        }
                        OBJSXP => {}
                        _ => return Err(cx.error(&format!("WriteItem: unknown type {t}")).into()),
                    }
                    if hasattr {
                        self.item(cx, s.attrib_raw())?;
                    }
                    return Ok(());
                }
            }
        })();
        self.depth -= 1;
        r
    }

    /// A promise's unboxed PRVALUE, boxed (an effect point: it allocates).
    fn boxed_value(&mut self, cx: &mut Cx, p: Sexp) -> W<Sexp> {
        // SAFETY: live, reachable from the rooted object.
        let g = cx.global(unsafe { Ref::from_sexp(p, cx) });
        let r = self.effect(cx, |cx, out| {
            cx.scope(|cx, s| {
                let p = s.root(cx, g.bind(cx));
                cx.promise_value(p, out).map(|_| ())
            })
        });
        cx.release_global(g);
        r
    }

    // R: serialize.c:WriteItem (ENVSXP)
    fn env(&mut self, cx: &mut Cx, s: Sexp) -> W<()> {
        if is_package_env(cx, s) {
            // SAFETY: live, reachable from the rooted object.
            let name = unsafe { package_env_name(cx, s) };
            let shown = String::from_utf8_lossy(&name_text(cx, name)).into_owned();
            self.effect(cx, |cx, out| {
                cx.warning(&format!("'{shown}' may not be available when loading"))?;
                out.set(cx, cx.nil());
                Ok(())
            })?;
            // SAFETY: as above (the effect did not collect).
            let name = unsafe { package_env_name(cx, s) };
            self.out.integer(PACKAGESXP);
            return self.out_string_vec(cx, name);
        }
        if is_namespace_env(cx, s) {
            // SAFETY: live, reachable from the rooted object.
            let spec = unsafe { namespace_env_spec(cx, s) };
            self.out.integer(NAMESPACESXP);
            return self.out_string_vec(cx, spec);
        }
        self.out.integer(ENVSXP as i32);
        // SAFETY: a live environment reachable from the rooted object.
        unsafe {
            self.out.integer((s.gp() & FRAME_LOCK_MASK != 0) as i32);
            self.item(cx, robigo_heap::env::enclos(s))?;
            let r = Ref::from_sexp(s, cx);
            if cx.env_is_hashed(r) {
                self.item(cx, robigo_heap::env::frame(s))?;
            } else if s.has_flag(robigo_heap::slots::SLOTS) {
                self.write_slot_frame(cx, s)?;
            } else {
                self.item(cx, robigo_heap::env::frame(s))?;
            }
            let table = cx.env_hashtab(Ref::from_sexp(s, cx)).sexp();
            self.item(cx, table)?;
            self.item(cx, s.attrib_raw())?;
        }
        Ok(())
    }

    /// Emit an unhashed slot frame directly as `LISTSXP` cells (matching
    /// [`Cx::frame_snapshot`]'s exact listing order, binding flags, unboxed
    /// scalars, and promise slots) without allocating a pairlist or triggering
    /// `self.effect` / `WErr::Restart`. Falls back to `frame_snapshot` only if
    /// an active S3-dispatch `ALIAS` slot is present.
    ///
    /// # Safety
    /// `s` is a live slot-frame `ENVSXP` reachable from the rooted object, and
    /// nothing has collected since it was read.
    #[inline(never)]
    unsafe fn write_slot_frame(&mut self, cx: &mut Cx, s: Sexp) -> W<()> {
        use robigo_heap::gp::cell::{ACTIVE_BINDING, ASSIGNMENT_PENDING, BINDING_LOCK};
        use robigo_heap::slots::*;

        struct SlotEntry {
            stamp: u32,
            kind: u64,
            sym: Sexp,
            val: Sexp,
            val_bits: u64,
            aux: Sexp,
            meta: u64,
        }

        // SAFETY: the caller's contract.
        unsafe {
            let nil = cx.nil().sexp();
            let cap = *(s.as_ptr().add(OFF_META) as *const u64) as u32 as usize;
            let overflow = s.sexp_at(OFF_OVERFLOW);
            let ov_used =
                if overflow != nil { (*(overflow.as_ptr().add(OFF_META) as *const u64) >> 32) as usize } else { 0 };
            if cap == 0 && ov_used == 0 {
                self.out.integer(NILVALUE_SXP);
                return Ok(());
            }
            let mut entries = Vec::with_capacity(cap + ov_used);
            let mut has_alias = false;
            for (owner, n) in [(s, cap), (overflow, ov_used)] {
                if n == 0 {
                    continue;
                }
                for index in 0..n {
                    let base = owner.as_ptr().add(OFF_SLOTS + index * SLOT_SIZE);
                    let key = *(base.add(SLOT_KEY) as *const u64);
                    let kind = key & KIND_MASK;
                    if kind == UNBOUND {
                        continue;
                    }
                    if kind == ALIAS {
                        has_alias = true;
                        break;
                    }
                    let sym = Sexp::from_ptr((key & !KIND_MASK) as usize as *mut u8);
                    let val_bits = *(base.add(SLOT_VAL) as *const u64);
                    let val = *(base.add(SLOT_VAL) as *const Sexp);
                    let aux = *(base.add(SLOT_AUX) as *const Sexp);
                    let meta = *(base.add(SLOT_META) as *const u64);
                    entries.push(SlotEntry { stamp: meta as u32, kind, sym, val, val_bits, aux, meta });
                }
                if has_alias {
                    break;
                }
            }
            if has_alias {
                let g = cx.global(Ref::from_sexp(s, cx));
                let f = self.effect(cx, |cx, out| {
                    cx.scope(|cx, sc| {
                        let e = sc.root(cx, g.bind(cx));
                        cx.frame_snapshot(e, out)
                    })
                });
                cx.release_global(g);
                return self.item(cx, f?);
            }
            if entries.is_empty() {
                self.out.integer(NILVALUE_SXP);
                return Ok(());
            }
            if entries.len() > 1 {
                entries.sort_unstable_by_key(|e| std::cmp::Reverse(e.stamp));
            }
            let caller = s.sexp_at(OFF_CALLER);
            for (idx, e) in entries.iter().enumerate() {
                if idx & 63 == 0 {
                    cx.check_c_stack()?;
                }
                let gp = if e.kind == CELL {
                    e.val.gp() & (ACTIVE_BINDING | BINDING_LOCK | ASSIGNMENT_PENDING | 15)
                } else {
                    let mut b = ((e.meta >> META_MISSING_SHIFT) & 3) as u16;
                    if e.kind == ACTIVE {
                        b |= ACTIVE_BINDING;
                    }
                    if e.meta & META_LOCKED != 0 {
                        b |= BINDING_LOCK;
                    }
                    if e.meta & META_PENDING != 0 {
                        b |= ASSIGNMENT_PENDING;
                    }
                    b
                };
                self.out.integer(pack_flags(LISTSXP as i32, gp, false, false, true));
                self.item(cx, e.sym)?;
                match e.kind {
                    VALUE | ACTIVE => self.item(cx, e.val)?,
                    CELL => self.item(cx, e.val.car())?,
                    REAL => {
                        self.out.integer(pack_flags(REALSXP as i32, 0, false, false, false));
                        self.write_length(1);
                        self.out.reals(&[f64::from_bits(e.val_bits)]);
                    }
                    INT => {
                        self.out.integer(pack_flags(INTSXP as i32, 0, false, false, false));
                        self.write_length(1);
                        self.out.ints(&[e.val_bits as u32 as i32]);
                    }
                    LGL => {
                        self.out.integer(pack_flags(LGLSXP as i32, 0, false, false, false));
                        self.write_length(1);
                        self.out.ints(&[e.val_bits as u32 as i32]);
                    }
                    DELAYED => {
                        if e.meta & META_BYTECODE != 0 && e.aux.typ() != BCODESXP {
                            return Err(cx
                                .error("robigo: serializing a promise of byte code is not implemented yet")
                                .into());
                        }
                        let prseen = ((e.meta >> META_PRSEEN_SHIFT) & 3) as u16;
                        let penv = if e.meta & META_ORIGIN_SELF != 0 { s } else { caller };
                        let phastag = penv != nil;
                        self.out.integer(pack_flags(PROMSXP as i32, prseen, false, false, phastag));
                        if phastag {
                            self.item(cx, penv)?;
                        }
                        self.out.integer(UNBOUNDVALUE_SXP);
                        self.item(cx, e.aux)?;
                    }
                    FORCED => {
                        self.out.integer(pack_flags(PROMSXP as i32, 0, false, false, false));
                        self.item(cx, e.val)?;
                        self.item(cx, e.aux)?;
                    }
                    k => unreachable!("robigo: write_slot_frame on slot of kind {k}"),
                }
                self.stream_out(cx)?;
            }
            self.out.integer(NILVALUE_SXP);
            Ok(())
        }
    }
}

fn name_text(cx: &Cx, name: Sexp) -> Vec<u8> {
    // SAFETY: a live STRSXP of at least one element.
    unsafe {
        let c = *(name.std_data() as *const Sexp);
        let c = Ref::from_sexp(c, cx).as_char().unwrap();
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
            .map(|b| b.into_owned())
            .unwrap_or_else(|_| c.bytes().to_vec())
    }
}

/// `ScanForCircles(s)`: the language and pairlist cells reached more than
/// once from byte code `s` (through CAR and CDR, and the constants of byte
/// code), each with no index yet. A cell is entered once and descended
/// into the first time it is reached, so which cells are found does not
/// depend on the order of the walk: an explicit stack walks long lists.
///
/// # Safety
/// `s` is live, and nothing collects while the walk runs (it allocates
/// nothing on the heap).
// R: serialize.c:ScanForCircles, ScanForCircles1, AddCircleHash
// address-key: returned map is scoped to one pass and rebuilt on WErr::Restart
unsafe fn scan_for_circles(cx: &Cx, s: Sexp) -> FxHashMap<usize, Option<i32>> {
    let mut seen: FxHashMap<Ref<'_>, bool> = FxHashMap::default();
    let mut stack = vec![s];
    while let Some(x) = stack.pop() {
        // SAFETY: the caller's contract: everything reached is live.
        unsafe {
            match x.typ() {
                LANGSXP | LISTSXP => {
                    let key = Ref::from_sexp(x, cx);
                    match seen.get_mut(&key) {
                        Some(twice) => *twice = true,
                        None => {
                            seen.insert(key, false);
                            stack.push(x.cdr());
                            stack.push(x.car());
                        }
                    }
                }
                BCODESXP => {
                    let consts = x.cdr();
                    if consts.typ() == VECSXP {
                        for i in (0..consts.std_len() as usize).rev() {
                            stack.push(*(consts.std_data() as *const Sexp).add(i));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    seen.into_iter().filter(|&(_, twice)| twice).map(|(r, _)| (r.sexp().addr(), None)).collect()
}
