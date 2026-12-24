//! Floating-point control environment propagation from the calling thread to
//! pool workers (`docs/spare-cores-council.md`, binding item 2).
//!
//! Captures x87 CW + MXCSR control bits on x86-64 (or FPCR on aarch64) before
//! dispatching a parallel job, applies them on each worker thread if they
//! differ, and asserts exact control-word parity in `debug_assertions`.

#[cfg(all(target_arch = "x86_64", not(miri)))]
const MXCSR_CTRL_MASK: u32 = 0xFFC0;

/// Snapshot of the calling thread's hardware floating-point control words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FpEnv {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    x87_cw: u16,
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    mxcsr_ctrl: u32,
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    fpcr: u64,
}

impl FpEnv {
    /// Capture the current thread's floating-point control words.
    #[inline]
    pub fn capture() -> Self {
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        {
            let mut x87_cw: u16 = 0;
            let mut mxcsr: u32 = 0;
            // SAFETY: `fnstcw` writes 2 bytes to `x87_cw` and `stmxcsr` writes
            // 4 bytes to `mxcsr`; both are live stack locals.
            unsafe {
                core::arch::asm!(
                    "fnstcw [{cw}]",
                    "stmxcsr [{mx}]",
                    cw = in(reg) &mut x87_cw,
                    mx = in(reg) &mut mxcsr,
                    options(nostack, preserves_flags),
                );
            }
            Self { x87_cw, mxcsr_ctrl: mxcsr & MXCSR_CTRL_MASK }
        }
        #[cfg(all(target_arch = "aarch64", not(miri)))]
        {
            let fpcr: u64;
            // SAFETY: reading `fpcr` is an unprivileged architectural register read.
            unsafe {
                core::arch::asm!(
                    "mrs {fpcr}, fpcr",
                    fpcr = out(reg) fpcr,
                    options(nomem, nostack, preserves_flags),
                );
            }
            Self { fpcr }
        }
        #[cfg(not(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri))))]
        {
            Self {}
        }
    }

    /// Apply this floating-point control environment on the current worker
    /// thread and verify exact parity in debug builds.
    #[inline]
    pub fn apply_and_verify(self) {
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        {
            let cur = Self::capture();
            if cur.x87_cw != self.x87_cw {
                let cw = self.x87_cw;
                // SAFETY: `fldcw` loads a valid 16-bit x87 control word captured
                // from the dispatching thread.
                unsafe {
                    core::arch::asm!(
                        "fldcw [{cw}]",
                        cw = in(reg) &cw,
                        options(nostack, preserves_flags),
                    );
                }
            }
            if cur.mxcsr_ctrl != self.mxcsr_ctrl {
                let mx = self.mxcsr_ctrl;
                // SAFETY: `ldmxcsr` loads valid MXCSR control bits (sticky
                // status flags cleared) captured from the dispatching thread.
                unsafe {
                    core::arch::asm!(
                        "ldmxcsr [{mx}]",
                        mx = in(reg) &mx,
                        options(nostack, preserves_flags),
                    );
                }
            }
            debug_assert_eq!(Self::capture(), self, "robigo-kernels: worker FP control environment mismatch");
        }
        #[cfg(all(target_arch = "aarch64", not(miri)))]
        {
            let cur = Self::capture();
            if cur.fpcr != self.fpcr {
                let fpcr = self.fpcr;
                // SAFETY: `msr fpcr` loads a valid FPCR value captured from the
                // dispatching thread.
                unsafe {
                    core::arch::asm!(
                        "msr fpcr, {fpcr}",
                        fpcr = in(reg) fpcr,
                        options(nomem, nostack, preserves_flags),
                    );
                }
            }
            debug_assert_eq!(Self::capture(), self, "robigo-kernels: worker FP control environment mismatch");
        }
        #[cfg(not(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri))))]
        {
            let _ = self;
        }
    }
}
