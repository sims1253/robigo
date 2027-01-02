//! What a `&Cx` phase ends with (docs/g3.md §2.4; the E6 review, change 1):
//! [`Cx::build_with`] runs a closure that reads its inputs and builds a
//! result under `&Cx`, and the closure says how it ended. [`Built::Done`]
//! carries the result and plain data about it (warning flags, counts),
//! which the successful attempt returns to the caller; [`Built::Fail`]
//! carries an error found while reading, a [`Diag`], raised once the read
//! interval has ended (an exit takes `&mut Cx`). So a builtin needs no flag
//! captured from the closure and reset on every attempt, no sentinel
//! result, and no staging buffer to find its error before it allocates; and
//! its warnings, signalled from the returned data, stay in GNU R's order
//! after the computation.
use crate::exit::{RError, RResult};
use crate::handle::Ref;
use crate::isolate::Cx;
use crate::root::{Out, Root};
use robigo_heap::{AllocError, NeedGc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag<'r> {
    call: DiagCall<'r>,
    msg: Vec<u8>,
    /// `warning()`s GNU R gives before it raises the error, in order.
    before: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagCall<'r> {
    Context,
    /// `errorcall(call, ...)`; None is `errorcall(R_NilValue, ...)`.
    Call(Option<Root<'r>>),
}

impl<'r> Diag<'r> {
    pub fn error(msg: impl Into<String>) -> Diag<'r> {
        Diag { call: DiagCall::Context, msg: msg.into().into_bytes(), before: Vec::new() }
    }

    pub fn error_bytes(msg: Vec<u8>) -> Diag<'r> {
        Diag { call: DiagCall::Context, msg, before: Vec::new() }
    }

    pub fn error_call(call: Option<Root<'r>>, msg: impl Into<String>) -> Diag<'r> {
        Diag { call: DiagCall::Call(call), msg: msg.into().into_bytes(), before: Vec::new() }
    }

    pub fn after_warnings(mut self, before: Vec<String>) -> Diag<'r> {
        self.before = before;
        self
    }

    pub fn prepend_warnings(mut self, mut before: Vec<String>) -> Diag<'r> {
        before.extend(self.before);
        self.before = before;
        self
    }

    pub fn message(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.msg)
    }
}

#[derive(Debug)]
pub enum Built<'g, 'r, M> {
    Done(Ref<'g>, M),
    /// An error found while reading the inputs: `build_with` raises it once
    /// the read interval has ended, and writes nothing to `out`.
    Fail(Diag<'r>),
}

impl<'g, 'r> Built<'g, 'r, ()> {
    pub fn done(r: impl Into<Ref<'g>>) -> Self {
        Built::Done(r.into(), ())
    }
}

impl<'g, 'r, M> Built<'g, 'r, M> {
    pub fn with<N>(self, meta: N) -> Built<'g, 'r, N> {
        match self {
            Built::Done(r, _) => Built::Done(r, meta),
            Built::Fail(d) => Built::Fail(d),
        }
    }

    pub fn fail(d: Diag<'r>) -> Self {
        Built::Fail(d)
    }
}

impl Cx {
    /// Raise `d`: its warnings first (one that is an error, under
    /// `options(warn = 2)` or a handler's exit, is raised instead), then
    /// [`Cx::error`] or [`Cx::error_call`].
    pub fn raise(&mut self, d: Diag<'_>) -> RError {
        for w in &d.before {
            if let Err(e) = self.warning(w) {
                return e;
            }
        }
        match d.call {
            DiagCall::Context => self.error_bytes(&d.msg),
            DiagCall::Call(c) => self.error_call_bytes(c, &d.msg),
        }
    }

    /// Build a result under `&Cx` and write it to `out`, or raise the error
    /// the attempt found: `f` reads its inputs (through roots or `Args`)
    /// and returns [`Built::Done`] with the result and any plain data the
    /// caller needs afterwards (warnings to signal, in GNU R's order, once
    /// this returns), or [`Built::Fail`].
    ///
    /// When an allocation in `f` is refused, [`Cx::need_gc`] collects and
    /// `f` runs again from the start; the same request refused again after
    /// that is GNU R's error for the cause the heap noted
    /// ([`Cx::refused_again`]: the vector or node limit, "memory exhausted",
    /// else "cannot allocate vector of size ..."). Re-running `f`
    /// is always allowed: under `&Cx` it can commit no observable effect,
    /// and what it returns comes from the attempt that succeeded, so it
    /// needs no state reset between attempts. (A host effect inside `f`, a
    /// counter or a file write, would repeat: keep those outside.)
    pub fn build_with<'r, M>(
        &mut self,
        out: Out<'_>,
        mut f: impl for<'g> FnMut(&'g Cx) -> Result<Built<'g, 'r, M>, NeedGc>,
    ) -> RResult<M> {
        let mut retried = None;
        #[cfg(feature = "retry-torture")]
        let mut first = self.retry_torture();
        loop {
            let attempt = {
                #[cfg(feature = "retry-torture")]
                let _refuse = self.refuse_once(&mut first);
                f(self)
            };
            match attempt {
                Ok(Built::Done(r, m)) => {
                    out.set(self, r);
                    return Ok(m);
                }
                Ok(Built::Fail(d)) => return Err(self.raise(d)),
                Err(e) if retried == Some(e) => return Err(self.refused_again(e)),
                Err(e) => {
                    self.need_gc(e)?;
                    retried = Some(e);
                }
            }
        }
    }

    /// A new scalar result in one call (GNU R's `ScalarReal(x)`,
    /// `ScalarInteger`, `ScalarRaw`, `ScalarComplex`): `cx.build_scalar(out,
    /// 1.5)`. For a logical it allocates a fresh vector, matching GNU R's
    /// `allocVector(LGLSXP, 1)`; a C function that returns `ScalarLogical(x)`
    /// returns the shared singleton via [`Cx::scalar_logical`].
    pub fn build_scalar<T: crate::Plain>(&mut self, out: Out<'_>, x: T) -> RResult<()> {
        self.build(out, |cx| Ok(cx.alloc_copy(&[x])?.finish().into()))
    }

    /// GNU R's `ScalarLogical(x)` as a result: the shared `R_TrueValue`,
    /// `R_FalseValue` or (`NA_LOGICAL`) `R_LogicalNAValue`
    /// ([`Cx::logical_value`]), allocating nothing. Use only where the GNU R C
    /// function being ported calls `ScalarLogical`; a fresh `allocVector(LGLSXP, 1)`
    /// uses [`Cx::build_scalar`].
    // R: Rinlinedfuns.h:ScalarLogical
    #[inline]
    pub fn scalar_logical(&self, out: Out<'_>, x: i32) -> RResult<()> {
        out.set(self, self.logical_value(x));
        Ok(())
    }

    /// A raw allocation step under `&Cx` (a node, a symbol: what is not a
    /// built result), retried as [`Cx::build_with`] retries: after a
    /// refusal [`Cx::need_gc`] collects and `f` runs again; the same request
    /// refused again is GNU R's error for its cause ([`Cx::refused_again`]),
    /// so a refusal that a collection cannot answer ends instead of looping. The
    /// result is unrooted: the caller stores it before anything can
    /// collect.
    pub fn retry_alloc<T>(&mut self, mut f: impl FnMut(&Cx) -> Result<T, NeedGc>) -> RResult<T> {
        let mut retried = None;
        #[cfg(feature = "retry-torture")]
        let mut first = self.retry_torture();
        loop {
            let attempt = {
                #[cfg(feature = "retry-torture")]
                let _refuse = self.refuse_once(&mut first);
                f(self)
            };
            match attempt {
                Ok(t) => return Ok(t),
                Err(e) if retried == Some(e) => return Err(self.refused_again(e)),
                Err(e) => {
                    self.need_gc(e)?;
                    retried = Some(e);
                }
            }
        }
    }

    pub fn refused_again(&mut self, e: NeedGc) -> RError {
        let a = self.take_refusal().unwrap_or(AllocError::CannotAllocate { vecrecs: e.vecrecs() });
        self.error_call(None, &a.message())
    }
}
