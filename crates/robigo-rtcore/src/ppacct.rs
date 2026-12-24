use crate::isolate::Cx;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PpSave {
    pub save: i32,
    pub cpp: i32,
}

impl Cx {
    #[inline(always)]
    pub fn pp_excess(&self) -> i32 {
        self.ctxs().pp_excess.get()
    }

    #[inline(always)]
    pub fn set_pp_excess(&self, e: i32) {
        self.ctxs().pp_excess.set(e);
    }

    #[inline]
    pub fn with_pp_excess<R>(&mut self, delta: i32, f: impl FnOnce(&mut Cx) -> R) -> R {
        struct RestorePpExcess {
            iso: std::ptr::NonNull<crate::isolate::Isolate>,
            saved: i32,
        }
        impl Drop for RestorePpExcess {
            #[inline(always)]
            fn drop(&mut self) {
                #[allow(unsafe_code)]
                // SAFETY: `self.iso` stays live for the duration of
                // `with_pp_excess`; re-deriving `&Isolate` here keeps no borrow
                // of `Roots` live across `f`, so `roots_mut()` taken by a
                // collection inside `f` stays exclusive.
                let iso = unsafe { self.iso.as_ref() };
                iso.contexts().pp_excess.set(self.saved);
            }
        }
        let saved = self.pp_excess();
        self.set_pp_excess(saved + delta);
        let _guard = RestorePpExcess { iso: self.iso_ptr(), saved };
        f(self)
    }

    #[inline]
    pub fn pp_save(&self, off: i32) -> PpSave {
        let cpp = self.pp_top();
        PpSave { save: self.eval_depth() + self.pp_excess() + off + cpp, cpp }
    }

    // R: eval.c:check_stack_balance
    #[inline]
    pub fn check_stack_balance(&self, name: &[u8], s: PpSave) {
        let now = self.pp_top();
        if now != s.cpp {
            self.stack_imbalance(name, s.save, s.save + (now - s.cpp));
        }
    }

    #[cold]
    #[inline(never)]
    fn stack_imbalance(&self, name: &[u8], save: i32, now: i32) {
        let mut msg = b"Warning: stack imbalance in '".to_vec();
        msg.extend_from_slice(name);
        msg.extend_from_slice(format!("', {save} then {now}\n").as_bytes());
        self.reprintf(&msg);
    }

    // R: context.c:R_restore_globals
    pub fn pp_restore_innermost(&mut self) {
        let top = self.ctxs().innermost_cstacktop();
        if self.pp_top() != top {
            self.set_pp_top(top);
        }
    }
}
