use crate::exit::{RError, RResult};
use crate::handle::Ref;
use crate::isolate::Cx;
use crate::root::{Out, Root};
use robigo_heap::{AllocError, NeedGc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag<'r> {
    call: DiagCall<'r>,
    msg: Vec<u8>,
    before: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagCall<'r> {
    Context,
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

    pub fn build_scalar<T: crate::Plain>(&mut self, out: Out<'_>, x: T) -> RResult<()> {
        self.build(out, |cx| Ok(cx.alloc_copy(&[x])?.finish().into()))
    }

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
