use crate::layout::{altrep, extptr, header, node, promise, sym};
use crate::types::*;
use crate::{Sexp, flags};
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::VecDeque;
use std::marker::PhantomData;

pub trait Visitor {
    fn edge(&mut self, edge: &mut Sexp);
}

/// live object of the heap being collected (the `# Safety` sections of
/// [`crate::Core::collect`] and its siblings). The trait itself is safe:
/// what it promises is checked there, where the roots are known.
///
/// A trace cannot reach the heap (the visitor gives no access to it), so a
/// root set cannot allocate or collect while it is traced.
pub trait Trace {
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V);
    fn trace_freeze<V: Visitor + ?Sized>(&mut self, _v: &mut V) -> bool {
        false
    }
    fn trace_search_path<V: Visitor + ?Sized>(&mut self, _v: &mut V) -> bool {
        false
    }
}

impl Trace for Sexp {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        v.edge(self)
    }
}

macro_rules! no_edges {
    ($($t:ty),* $(,)?) => {
        $(impl Trace for $t {
            #[inline(always)]
            fn trace<V: Visitor + ?Sized>(&mut self, _: &mut V) {}
        })*
    };
}
no_edges!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    String,
    std::ffi::CString,
    std::time::Duration,
    std::time::Instant,
);

impl<T: ?Sized> Trace for PhantomData<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, _: &mut V) {}
}

impl<T: Trace + ?Sized> Trace for &mut T {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        (**self).trace(v)
    }
}

impl<T: Trace + ?Sized> Trace for Box<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        (**self).trace(v)
    }
}

impl<T: Trace> Trace for Option<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        if let Some(x) = self {
            x.trace(v)
        }
    }
}

impl<T: Trace> Trace for [T] {
    #[inline]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in self {
            x.trace(v)
        }
    }
}

impl<T: Trace, const N: usize> Trace for [T; N] {
    #[inline]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.as_mut_slice().trace(v)
    }
}

impl<T: Trace> Trace for Vec<T> {
    #[inline]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.as_mut_slice().trace(v)
    }
}

impl<T: Trace> Trace for VecDeque<T> {
    #[inline]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        for x in self {
            x.trace(v)
        }
    }
}

impl<T: Trace> Trace for Cell<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.get_mut().trace(v)
    }
}

impl<T: Trace + ?Sized> Trace for RefCell<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.get_mut().trace(v)
    }
}

impl<T: Trace + ?Sized> Trace for UnsafeCell<T> {
    #[inline(always)]
    fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
        self.get_mut().trace(v)
    }
}

macro_rules! tuple_trace {
    ($($n:tt $t:ident),+) => {
        impl<$($t: Trace),+> Trace for ($($t,)+) {
            #[inline]
            fn trace<V: Visitor + ?Sized>(&mut self, v: &mut V) {
                $(self.$n.trace(v);)+
            }
        }
    };
}
tuple_trace!(0 A);
tuple_trace!(0 A, 1 B);
tuple_trace!(0 A, 1 B, 2 C);
tuple_trace!(0 A, 1 B, 2 C, 3 D);
tuple_trace!(0 A, 1 B, 2 C, 3 D, 4 E);
tuple_trace!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F);

impl Sexp {
    /// # Safety
    /// As for [`Sexp::trace_fields`]; `self` is an ENVSXP with
    /// `flags::SLOTS`, its capacity and every slot's kind written.
    #[inline]
    unsafe fn trace_slots<V: Visitor + ?Sized>(self, v: &mut V) {
        use crate::slots::*;
        // SAFETY: the caller's contract: the map of `slots` describes the
        // object, and a slot's kind says which of its words are objects.
        unsafe {
            for off in [OFF_OVERFLOW, OFF_ENCLOS, OFF_SHAPE, OFF_VERSION, OFF_CALLER] {
                v.edge(self.edge_at(off));
            }
            let cap = *(self.0.add(OFF_META) as *const u64) as u32 as usize;
            for i in 0..cap {
                let s = OFF_SLOTS + i * SLOT_SIZE;
                let kind = *(self.0.add(s + SLOT_KEY) as *const u64) & KIND_MASK;
                if val_traced(kind) {
                    v.edge(self.edge_at(s + SLOT_VAL));
                }
                if aux_traced(kind) {
                    v.edge(self.edge_at(s + SLOT_AUX));
                }
            }
        }
    }

    /// # Safety
    /// `self` must be live and `off` a pointer-sized field of its body; the
    /// reference must not outlive the object or overlap another to the
    /// same field.
    #[inline(always)]
    unsafe fn edge_at<'a>(self, off: usize) -> &'a mut Sexp {
        // SAFETY: the caller's contract; objects are 16-byte aligned, so a
        // field at a multiple of 8 is aligned for a pointer.
        unsafe { &mut *(self.0.add(off) as *mut Sexp) }
    }

    /// # Safety
    /// `self` must be a live object whose traced fields are null or live
    /// objects (the rules of the raw setters), and `v` must not reach this
    /// object's fields by another path while it runs.
    #[inline(always)]
    pub unsafe fn trace_fields<V: Visitor + ?Sized>(self, v: &mut V) {
        // SAFETY: the caller's contract. Each body is read as what its type
        // and flags say it is, and the order matters: a CHARSXP has its hash
        // where attributes go, an ALTREP object of a vector type has no
        // length.
        unsafe {
            let t = self.typ();
            if t == CHARSXP {
                return;
            }
            v.edge(self.edge_at(header::OFF_ATTRIB));
            if self.flags() & flags::ALTREP != 0 {
                // data1, data2, class, and the 4th word
                for off in [altrep::OFF_DATA1, altrep::OFF_DATA2, altrep::OFF_CLASS, node::OFF_AUX] {
                    v.edge(self.edge_at(off));
                }
                return;
            }
            match t {
                STRSXP | VECSXP | EXPRSXP => {
                    let n = self.std_len() as usize;
                    let d = self.std_data() as *mut Sexp;
                    for i in 0..n {
                        v.edge(&mut *d.add(i));
                    }
                }
                // fields are the weak-reference pass's
                WEAKREFSXP => {}
                EXTPTRSXP | BUILTINSXP | SPECIALSXP => {
                    const _: () = assert!(extptr::OFF_PROT == node::OFF_CDR && extptr::OFF_TAG == node::OFF_TAG);
                    for off in [node::OFF_CDR, node::OFF_TAG] {
                        v.edge(self.edge_at(off));
                    }
                    if node::has_aux(t) {
                        v.edge(self.edge_at(node::OFF_AUX));
                    }
                }
                SYMSXP => {
                    for off in [sym::OFF_PRINTNAME, sym::OFF_VALUE, sym::OFF_INTERNAL] {
                        v.edge(self.edge_at(off));
                    }
                }
                ENVSXP if self.flags() & flags::SLOTS != 0 => self.trace_slots(v),
                PROMSXP if self.promise_tag() != 0 => {
                    for off in [promise::OFF_CODE, promise::OFF_ENV] {
                        v.edge(self.edge_at(off));
                    }
                    if node::has_aux(t) {
                        v.edge(self.edge_at(node::OFF_AUX));
                    }
                }
                // car, cdr, tag and the 4th word (of the types that have it)
                LISTSXP | LANGSXP | DOTSXP | CLOSXP | ENVSXP | PROMSXP | BCODESXP | OBJSXP => {
                    for off in [node::OFF_CAR, node::OFF_CDR, node::OFF_TAG] {
                        v.edge(self.edge_at(off));
                    }
                    if node::has_aux(t) {
                        v.edge(self.edge_at(node::OFF_AUX));
                    }
                }
                _ => {}
            }
        }
    }
}
