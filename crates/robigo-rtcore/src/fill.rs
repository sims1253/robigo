#![allow(unsafe_code)]

use crate::exit::RResult;
use crate::fresh::FreshVec;
use crate::handle::{Char, Ref, Sym};
use crate::isolate::Cx;
use crate::outcome::{Built, Diag};
use crate::root::{Out, Root};
use robigo_heap::types::{EXPRSXP, STRSXP, VECSXP};
use robigo_heap::{NeedGc, Safepoint, Sexp};
use std::sync::atomic::{AtomicU32, Ordering};

pub type FillPass<'r> = Result<Result<(), Diag<'r>>, NeedGc>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    List,
    Expr,
}

impl ListKind {
    const fn sexptype(self) -> u8 {
        match self {
            ListKind::List => VECSXP,
            ListKind::Expr => EXPRSXP,
        }
    }
}

pub struct Fill<'a> {
    into: Into<'a>,
    start: usize,
    next: usize,
    n: usize,
    poll: &'a AtomicU32,
    cx: &'a Cx,
}

enum Into<'a> {
    Fresh(FreshVec<'a, Char<'a>>),
    Rooted(Sexp),
}

impl<'a> Fill<'a> {
    #[inline(always)]
    pub fn start(&self) -> usize {
        self.start
    }

    #[inline(always)]
    pub fn put(&mut self, i: usize, c: Result<Char<'a>, NeedGc>) -> Result<bool, NeedGc> {
        let c = match c {
            Ok(c) => c,
            Err(e) => return Err(self.refused(i, e)),
        };
        match &mut self.into {
            Into::Fresh(v) => v.set(i, c),
            Into::Rooted(x) => {
                assert!(i < self.n, "robigo: element {i} of {}", self.n);
                let c = c.as_ref().sexp();
                self.cx.iso().check_owns(c);
                // (d) SAFETY: element `i < n` of the live STRSXP read from
                // the result's root this pass, and a live CHARSXP of this
                // heap; the store keeps the barrier and the counts.
                unsafe { x.set_elt(i, c) };
            }
        }
        if self.poll.load(Ordering::Relaxed) != 0 && i + 1 < self.n {
            self.next = i + 1;
            return Ok(true);
        }
        Ok(false)
    }

    #[cold]
    fn refused(&mut self, i: usize, e: NeedGc) -> NeedGc {
        self.next = i;
        e
    }
}

pub struct FillList<'a> {
    into: IntoList<'a>,
    start: usize,
    next: usize,
    n: usize,
    poll: &'a AtomicU32,
    cx: &'a Cx,
}

enum IntoList<'a> {
    Fresh(FreshVec<'a, Ref<'a>>),
    Rooted(Sexp),
}

impl<'a> FillList<'a> {
    #[inline(always)]
    pub fn start(&self) -> usize {
        self.start
    }

    #[inline(always)]
    pub fn put(&mut self, i: usize, v: Result<Ref<'a>, NeedGc>) -> Result<bool, NeedGc> {
        let v = match v {
            Ok(v) => v,
            Err(e) => return Err(self.refused(i, e)),
        };
        match &mut self.into {
            IntoList::Fresh(vec) => vec.set(i, v),
            IntoList::Rooted(x) => {
                assert!(i < self.n, "robigo: element {i} of {}", self.n);
                let s = v.sexp();
                self.cx.iso().check_owns(s);
                // (d) SAFETY: element `i < n` of the live VECSXP/EXPRSXP read
                // from the result's root this pass, and a live object of this
                // heap; `set_elt` maintains the barrier and reference counts.
                unsafe { x.set_elt(i, s) };
            }
        }
        if self.poll.load(Ordering::Relaxed) != 0 && i + 1 < self.n {
            self.next = i + 1;
            return Ok(true);
        }
        Ok(false)
    }

    #[cold]
    fn refused(&mut self, i: usize, e: NeedGc) -> NeedGc {
        self.next = i;
        e
    }
}

pub struct FillPairlist<'a> {
    head: Option<Sexp>,
    tail: Option<Sexp>,
    start: usize,
    done: usize,
    n: usize,
    warning: Option<String>,
    poll_stopped: bool,
    poll: &'a AtomicU32,
    cx: &'a Cx,
}

impl<'a> FillPairlist<'a> {
    #[inline(always)]
    pub fn start(&self) -> usize {
        self.start
    }

    #[inline(always)]
    pub fn put(
        &mut self,
        i: usize,
        elt: Result<(Ref<'a>, Option<Sym<'a>>, Option<String>), NeedGc>,
    ) -> Result<bool, NeedGc> {
        let (val, tag, warning) = elt?;
        let cell = match tag {
            Some(t) => self.cx.cons_tagged(val, self.cx.nil(), t)?,
            None => self.cx.cons(val, self.cx.nil())?,
        }
        .sexp();
        match self.tail {
            None => {
                self.head = Some(cell);
                self.tail = Some(cell);
            }
            Some(tail) => {
                // SAFETY: `tail` is a live cons cell of this isolate (either
                // made in this pass or read from `tail_root` at pass entry),
                // and `cell` is a fresh cons cell of this isolate; `set_cdr`
                // maintains the write barrier and reference counts.
                unsafe { tail.set_cdr(cell) };
                self.tail = Some(cell);
            }
        }
        self.done = i + 1;
        let poll_due = self.poll.load(Ordering::Relaxed) != 0 && i + 1 < self.n;
        if warning.is_some() || poll_due {
            self.warning = warning;
            self.poll_stopped = poll_due;
            return Ok(true);
        }
        Ok(false)
    }
}

type Stop = Option<(usize, Option<NeedGc>)>;

impl Cx {
    pub fn fill_strings<'r>(
        &mut self,
        out: Out<'_>,
        n: usize,
        mut f: impl for<'a> FnMut(&'a Cx, &mut Fill<'a>) -> FillPass<'r>,
    ) -> RResult<()> {
        // (a) the result's slot, read again after every serve
        let res = out.root();
        let stop: Stop = self.build_with(out, |cx| {
            // (c) "" in every element until it is filled
            let v = cx.alloc_vector::<Char<'_>>(n)?;
            let mut fill = Fill { into: Into::Fresh(v), start: 0, next: n, n, poll: &cx.iso().poll, cx };
            let pass = f(cx, &mut fill);
            let next = fill.next;
            let Into::Fresh(v) = fill.into else { unreachable!() };
            let v = v.finish().into();
            Ok(match pass {
                Ok(Ok(())) if next >= n => Built::Done(v, None),
                // stopped by `put`: the partial result goes to `out`
                Ok(Ok(())) => Built::Done(v, Some((next, None))),
                Ok(Err(d)) => Built::fail(d),
                Err(e) => Built::Done(v, Some((if next >= n { 0 } else { next }, Some(e)))),
            })
        })?;
        match stop {
            None => Ok(()),
            Some(s) => self.fill_strings_resume(res, n, &mut f, s),
        }
    }

    #[cold]
    #[inline(never)]
    fn fill_strings_resume<'r>(
        &mut self,
        res: Root<'_>,
        n: usize,
        f: &mut impl for<'a> FnMut(&'a Cx, &mut Fill<'a>) -> FillPass<'r>,
        mut stop: (usize, Option<NeedGc>),
    ) -> RResult<()> {
        // the refusal served last, while no element has been made since
        let mut refused: Option<NeedGc> = None;
        loop {
            let (start, e) = stop;
            match e {
                Some(e) if refused == Some(e) => return Err(self.refused_again(e)),
                Some(e) => {
                    self.need_gc(e)?;
                    refused = Some(e);
                }
                None => self.safepoint(Safepoint::Loop)?,
            }
            let (pass, next) = {
                let cx = &*self;
                // (a) the result read again through its root
                let x = res.bind(cx);
                debug_assert!(x.sexptype() == STRSXP && x.len() == Some(n));
                let mut fill = Fill { into: Into::Rooted(x.sexp()), start, next: n, n, poll: &cx.iso().poll, cx };
                let pass = f(cx, &mut fill);
                let next = match pass {
                    // (a refusal `put` did not see: the pass again)
                    Err(_) if fill.next >= n => start,
                    _ => fill.next,
                };
                (pass, next)
            };
            if next > start {
                refused = None;
            }
            match pass {
                Ok(Ok(())) if next >= n => return Ok(()),
                Ok(Ok(())) => stop = (next, None),
                Ok(Err(d)) => return Err(self.raise(d)),
                Err(e) => stop = (next, Some(e)),
            }
        }
    }

    pub fn fill_list<'r>(
        &mut self,
        out: Out<'_>,
        kind: ListKind,
        n: usize,
        mut f: impl for<'a> FnMut(&'a Cx, &mut FillList<'a>) -> FillPass<'r>,
    ) -> RResult<()> {
        let res = out.root();
        let stop: Stop = self.build_with(out, |cx| {
            // (c) R_NilValue (immortal) in every element until it is filled
            let v = match kind {
                ListKind::List => cx.alloc_vector::<Ref<'_>>(n)?,
                ListKind::Expr => cx.alloc_expression(n)?,
            };
            let mut fill = FillList { into: IntoList::Fresh(v), start: 0, next: n, n, poll: &cx.iso().poll, cx };
            let pass = f(cx, &mut fill);
            let next = fill.next;
            let IntoList::Fresh(v) = fill.into else { unreachable!() };
            let v = v.finish().into();
            Ok(match pass {
                Ok(Ok(())) if next >= n => Built::Done(v, None),
                Ok(Ok(())) => Built::Done(v, Some((next, None))),
                Ok(Err(d)) => Built::fail(d),
                Err(e) => Built::Done(v, Some((if next >= n { 0 } else { next }, Some(e)))),
            })
        })?;
        match stop {
            None => Ok(()),
            Some(s) => self.fill_list_resume(res, kind, n, &mut f, s),
        }
    }

    #[cold]
    #[inline(never)]
    fn fill_list_resume<'r>(
        &mut self,
        res: Root<'_>,
        kind: ListKind,
        n: usize,
        f: &mut impl for<'a> FnMut(&'a Cx, &mut FillList<'a>) -> FillPass<'r>,
        mut stop: (usize, Option<NeedGc>),
    ) -> RResult<()> {
        let mut refused: Option<NeedGc> = None;
        loop {
            let (start, e) = stop;
            match e {
                Some(e) if refused == Some(e) => return Err(self.refused_again(e)),
                Some(e) => {
                    self.need_gc(e)?;
                    refused = Some(e);
                }
                None => self.safepoint(Safepoint::Loop)?,
            }
            let (pass, next) = {
                let cx = &*self;
                let x = res.bind(cx);
                debug_assert!(x.sexptype() == kind.sexptype() && x.len() == Some(n));
                let mut fill =
                    FillList { into: IntoList::Rooted(x.sexp()), start, next: n, n, poll: &cx.iso().poll, cx };
                let pass = f(cx, &mut fill);
                let next = match pass {
                    Err(_) if fill.next >= n => start,
                    _ => fill.next,
                };
                (pass, next)
            };
            if next > start {
                refused = None;
            }
            match pass {
                Ok(Ok(())) if next >= n => return Ok(()),
                Ok(Ok(())) => stop = (next, None),
                Ok(Err(d)) => return Err(self.raise(d)),
                Err(e) => stop = (next, Some(e)),
            }
        }
    }

    pub fn fill_pairlist<'r>(
        &mut self,
        out: Out<'_>,
        n: usize,
        mut f: impl for<'a> FnMut(&'a Cx, &mut FillPairlist<'a>) -> FillPass<'r>,
    ) -> RResult<()> {
        if n == 0 {
            out.set(self, self.nil());
            return Ok(());
        }
        self.scope(|cx, s| {
            let head_root = s.root(cx, cx.nil());
            let tail_root = s.root(cx, cx.nil());
            let mut start = 0usize;
            let mut refused: Option<NeedGc> = None;
            #[cfg(feature = "retry-torture")]
            let mut first = cx.retry_torture();
            loop {
                let (pass, new_head, new_tail, done, warning, poll_stopped) = {
                    #[cfg(feature = "retry-torture")]
                    let _refuse = cx.refuse_once(&mut first);
                    let cx = &*cx;
                    let nil = cx.nil().sexp();
                    let h = head_root.bind(cx).sexp();
                    let t = tail_root.bind(cx).sexp();
                    let mut fill = FillPairlist {
                        head: (h != nil).then_some(h),
                        tail: (t != nil).then_some(t),
                        start,
                        done: start,
                        n,
                        warning: None,
                        poll_stopped: false,
                        poll: &cx.iso().poll,
                        cx,
                    };
                    let pass = f(cx, &mut fill);
                    (pass, fill.head, fill.tail, fill.done, fill.warning, fill.poll_stopped)
                };
                // Fast path: finished all `n` cells with no warning and no stop.
                if matches!(pass, Ok(Ok(()))) && done >= n && warning.is_none() {
                    let h = new_head.expect("robigo: non-empty pairlist fill ended without head");
                    // SAFETY: `h` is a live cons cell of this isolate and
                    // nothing has collected since the pass returned.
                    out.set(cx, unsafe { Ref::from_sexp(h, cx) });
                    return Ok(());
                }
                if let Some(h) = new_head {
                    let o = head_root.reset(cx);
                    // SAFETY: `h` is a live cons cell of this isolate and
                    // nothing has collected since the pass returned.
                    o.set(cx, unsafe { Ref::from_sexp(h, cx) });
                }
                if let Some(t) = new_tail {
                    let o = tail_root.reset(cx);
                    // SAFETY: as above.
                    o.set(cx, unsafe { Ref::from_sexp(t, cx) });
                }
                if done > start {
                    refused = None;
                }
                match pass {
                    Ok(Ok(())) => {
                        if let Some(msg) = warning {
                            cx.warning(&msg)?;
                        }
                        if done >= n {
                            out.set(cx, head_root.bind(cx));
                            return Ok(());
                        }
                        if poll_stopped || cx.gc_due() {
                            cx.safepoint(Safepoint::Loop)?;
                        }
                        start = done;
                    }
                    Ok(Err(d)) => return Err(cx.raise(d)),
                    Err(e) if refused == Some(e) => return Err(cx.refused_again(e)),
                    Err(e) => {
                        cx.need_gc(e)?;
                        refused = Some(e);
                        start = done;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{Diag, Hooks, OwnedIsolate};
    use robigo_heap::types::NILSXP;

    #[test]
    fn fill_pairlist_builds_front_to_back_and_handles_empty() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let empty = s.out(cx);
            let er = empty.root();
            cx.fill_pairlist(empty, 0, |_cx, _fill| unreachable!()).unwrap();
            assert_eq!(er.bind(cx).sexptype(), NILSXP);

            let out = s.out(cx);
            let r = out.root();
            cx.fill_pairlist(out, 3, |cx, fill| {
                for i in fill.start()..3 {
                    let v = cx.alloc_copy(&[i as i32 + 10])?.finish().into();
                    let tag = if i == 1 { None } else { Some(cx.install(format!("k{i}").as_bytes())?) };
                    if fill.put(i, Ok((v, tag, None)))? {
                        return Ok(Ok(()));
                    }
                }
                Ok(Ok(()))
            })
            .unwrap();

            let mut cur = r.bind(cx).as_cons();
            let mut got = Vec::new();
            while let Some(c) = cur {
                let n = c.car().as_scalar::<i32>().unwrap();
                let t = c.tag().as_sym().map(|sym| sym.name_bytes().to_vec());
                got.push((t, n));
                cur = c.cdr().as_cons();
            }
            assert_eq!(got, vec![(Some(b"k0".to_vec()), 10), (None, 11), (Some(b"k2".to_vec()), 12)]);
        });
    }

    #[test]
    fn fill_pairlist_warning_stops_and_unwind_leaves_out_unpublished() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();

        // Two warnings (one mid-chain, one on the final element): both fire in order.
        cx.scope(|cx, s| {
            let out = s.out(cx);
            let r = out.root();
            cx.fill_pairlist(out, 3, |cx, fill| {
                for i in fill.start()..3 {
                    let v = cx.alloc_copy(&[i as i32])?.finish().into();
                    let w = (i == 0 || i == 2).then(|| format!("warn {i}"));
                    if fill.put(i, Ok((v, None, w)))? {
                        return Ok(Ok(()));
                    }
                }
                Ok(Ok(()))
            })
            .unwrap();
            let mut vals = Vec::new();
            let mut cur = r.bind(cx).as_cons();
            while let Some(c) = cur {
                vals.push(c.car().as_scalar::<i32>().unwrap());
                cur = c.cdr().as_cons();
            }
            assert_eq!(vals, vec![0, 1, 2]);
        });
        let got: Vec<String> =
            cx.collected_warnings().into_iter().map(|(_, m)| String::from_utf8_lossy(m.bytes()).into_owned()).collect();
        assert_eq!(got, vec!["warn 0", "warn 2"]);
        cx.clear_warnings();

        // Handler error on second warning unwinds cleanly with `out` still empty (NULL).
        cx.install_hooks(Hooks {
            warning: |cx, call, msg| {
                if msg == b"warn 1" {
                    return Err(cx.error("handler boom"));
                }
                cx.collect_warning(call, msg)
            },
            ..Hooks::default()
        });
        cx.scope(|cx, s| {
            let out = s.out(cx);
            let r = out.root();
            let res = cx.fill_pairlist(out, 3, |cx, fill| {
                for i in fill.start()..3 {
                    let v = cx.alloc_copy(&[i as i32])?.finish().into();
                    let w = Some(format!("warn {i}"));
                    if fill.put(i, Ok((v, None, w)))? {
                        return Ok(Ok(()));
                    }
                }
                Ok(Ok(()))
            });
            let err = res.unwrap_err();
            assert_eq!(r.bind(cx).sexptype(), NILSXP);
            let _ = cx.take_exit(err);
        });
        let got: Vec<String> =
            cx.collected_warnings().into_iter().map(|(_, m)| String::from_utf8_lossy(m.bytes()).into_owned()).collect();
        assert_eq!(got, vec!["warn 0"]);

        // Diagnostic error mid-fill leaves `out` untouched.
        cx.scope(|cx, s| {
            let out = s.out(cx);
            let r = out.root();
            let res = cx.fill_pairlist(out, 2, |cx, fill| {
                for i in fill.start()..2 {
                    if i == 1 {
                        return Ok(Err(Diag::error("bad bytes")));
                    }
                    let v = cx.alloc_copy(&[i as i32])?.finish().into();
                    if fill.put(i, Ok((v, None, None)))? {
                        return Ok(Ok(()));
                    }
                }
                Ok(Ok(()))
            });
            let err = res.unwrap_err();
            assert_eq!(r.bind(cx).sexptype(), NILSXP);
            let _ = cx.take_exit(err);
        });
    }
}
