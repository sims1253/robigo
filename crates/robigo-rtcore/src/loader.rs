//! Loader-lock depth tracking for `dlopen` / `dlclose` (`#1266`).
//!
//! While a thread holds glibc's dynamic-loader lock (inside `dyn.load`'s
//! `dlopen` or `dyn.unload`'s `dlclose`), formatting an `errno` through
//! glibc's `strerror` / `strerror_r` invokes `dcgettext` and takes
//! `__libc_setlocale_lock` shared — deadlocking against any other thread that
//! holds `__libc_setlocale_lock` exclusively (e.g., loading a gconv module)
//! and waits for the loader lock.
//!
//! Tracking depth on the thread's `Isolate` (reached through the sole
//! `robigo_cg` thread-local, preserving L6) lets [`crate::clib::strerror_code`]
//! switch to lock-free `strerrordesc_np` whenever code runs under the loader.
//!
//! Invariant: every `dlopen`/`dlclose` entry that can run package constructors
//! or finalizers must wrap the call in [`with_loader`], and every R-reachable
//! OS-error formatter must go through [`crate::clib::strerror`] or
//! [`crate::clib::strerror_code`] rather than displaying `std::io::Error`
//! directly.

#![allow(unsafe_code)]

use crate::isolate::{Cx, Isolate};
use std::ptr::NonNull;

/// Whether the current thread is inside a `dlopen` / `dlclose` loader entry
/// started on its isolate.
#[inline]
pub fn under_loader() -> bool {
    let g = crate::capi::current();
    if g.is_null() {
        return false;
    }
    // SAFETY: a non-null `robigo_cg` points to a live isolate's `CGlobals` on
    // this thread for the duration of the isolate's lifetime or `call_out`.
    let iso = unsafe { &*(*g).isolate.cast::<Isolate>() };
    iso.loader_depth.get() > 0
}

/// Run `f` with this isolate marked as running under glibc's dynamic-loader
/// lock (`dlopen` / `dlclose`). Unwind-safe: decrements depth on drop.
pub fn with_loader<R>(cx: &mut Cx, f: impl FnOnce(&mut Cx) -> R) -> R {
    struct Guard(NonNull<Isolate>);
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: the isolate outlives the `&mut Cx` borrow that created
            // this guard.
            let iso = unsafe { self.0.as_ref() };
            let d = iso.loader_depth.get();
            debug_assert!(d > 0, "robigo: loader_depth underflow");
            iso.loader_depth.set(d.saturating_sub(1));
        }
    }
    // Prime lazy `once_excluding_fork` and `dlsym` caches before entering
    // `dlopen`/`dlclose` (and before `with_env_shared` takes `ENV` shared) so
    // code running under the loader never calls `dlsym` or acquires `FORK`.
    let iso_ptr = cx.iso_ptr();
    // SAFETY: `cx` borrows this live isolate on its thread.
    let iso = unsafe { iso_ptr.as_ref() };
    let d = iso.loader_depth.get();
    if d == 0 {
        crate::clib::prime_loader_caches();
    }
    debug_assert!(d < u32::MAX, "robigo: loader_depth overflow");
    iso.loader_depth.set(d.saturating_add(1));
    let _guard = Guard(iso_ptr);
    f(cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OwnedIsolate;

    #[test]
    fn loader_depth_tracks_nesting_and_unwinds() {
        let mut owned = OwnedIsolate::new();
        let cx = owned.cx();
        assert!(!under_loader());
        with_loader(cx, |cx| {
            assert!(under_loader());
            with_loader(cx, |_| {
                assert!(under_loader());
            });
            assert!(under_loader());
        });
        assert!(!under_loader());

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_loader(cx, |_| {
                assert!(under_loader());
                panic!("simulated unwind");
            });
        }));
        assert!(panicked.is_err());
        assert!(!under_loader());
    }

    #[test]
    fn env_writer_is_refused_under_loader() {
        let mut owned = OwnedIsolate::new();
        // SAFETY: single-isolate test; env_writer should refuse with UnderLoader before touching ENV.
        owned.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
        let cx = owned.cx();
        with_loader(cx, |cx| {
            assert_eq!(crate::clib::env_writer(cx).err(), Some(crate::clib::EnvWriteRefused::UnderLoader));
        });
    }
}
