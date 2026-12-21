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
    #[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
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
            assert!(matches!(
                crate::clib::with_tz(cx, b"UTC", |_, _| ()),
                Err(crate::clib::TzError::Refused(crate::clib::EnvWriteRefused::UnderLoader))
            ));
        });
    }

    #[cfg(not(miri))]
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn with_tz_under_loader_does_not_wait_on_active_tz_session() {
        use std::sync::mpsc;

        let (in_session_tx, in_session_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let mut iso = OwnedIsolate::new();
            // SAFETY: test-only grant for verifying TzSessionLock contention.
            iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
            let r = crate::clib::with_tz(iso.cx(), b"UTC", |_, _| {
                in_session_tx.send(()).unwrap();
                let _ = done_rx.recv();
            });
            // On glibc < 2.41 with two isolates `with_tz` may return SeveralIsolates;
            // still notify peer so the test cannot hang either way.
            if r.is_err() {
                let _ = in_session_tx.send(());
            }
        });

        in_session_rx.recv().unwrap();
        let mut iso = OwnedIsolate::new();
        // SAFETY: test-only grant.
        iso.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });
        with_loader(iso.cx(), |cx| {
            assert!(matches!(
                crate::clib::with_tz(cx, b"UTC", |_, _| ()),
                Err(crate::clib::TzError::Refused(crate::clib::EnvWriteRefused::UnderLoader))
            ));
            assert_eq!(crate::clib::env_writer(cx).err(), Some(crate::clib::EnvWriteRefused::UnderLoader));
        });
        let _ = done_tx.send(());
        holder.join().unwrap();
    }

    #[cfg(not(miri))]
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn nested_env_read_under_with_env_shared_bypasses_queued_writer() {
        use std::sync::mpsc;

        let mut owned = OwnedIsolate::new();
        let cx = owned.cx();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (writer_started_tx, writer_started_rx) = mpsc::channel();

        let writer = std::thread::spawn(move || {
            entered_rx.recv().unwrap();
            writer_started_tx.send(()).unwrap();
            // Queue up on `ENV` exclusive while the main thread holds it shared.
            let _w = crate::clib::env_write_lock();
        });

        with_loader(cx, |cx| {
            crate::clib::with_env_shared_for(cx, |cx| {
                entered_tx.send(()).unwrap();
                writer_started_rx.recv().unwrap();
                // Probe across the window in which `writer` queues on
                // `ENV.write()` so reentrant `env_read()`, `with_env_shared()`
                // (used by `native_dgettext`), and nested `with_env_shared_for()`
                // run while a writer is queued and reuse the outer hold instead
                // of deadlocking behind `writer`.
                for _ in 0..20 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    let vars = crate::clib::env_vars();
                    assert!(!vars.is_empty());
                    let via_shared = crate::clib::with_env_shared(|| std::env::var_os("PATH").is_some());
                    let _ = via_shared;
                    let nested = crate::clib::with_env_shared_for(cx, |_| crate::clib::env_vars().len());
                    assert!(nested > 0);
                }
            });
        });

        writer.join().unwrap();
    }

    #[cfg(not(miri))]
    #[test]
    #[cfg_attr(all(target_family = "wasm", not(target_feature = "atomics")), ignore = "spawns a thread")]
    fn non_home_isolate_nested_env_read_bypasses_queued_writer() {
        use std::sync::mpsc;

        // First isolate owns the thread's home `robigo_cg`.
        let mut _home = OwnedIsolate::new();
        // Second isolate is non-home on the same thread; `capi::current()` still
        // names `_home` until `other.cx().call_out` switches it.
        let mut other = OwnedIsolate::new();
        // SAFETY: test-only grant.
        other.grant_env_writes(unsafe { crate::clib::EnvWrites::assume() });

        let (entered_tx, entered_rx) = mpsc::channel();
        let (writer_started_tx, writer_started_rx) = mpsc::channel();

        let writer = std::thread::spawn(move || {
            entered_rx.recv().unwrap();
            writer_started_tx.send(()).unwrap();
            let _w = crate::clib::env_write_lock();
        });

        with_loader(other.cx(), |cx| {
            assert!(cx.under_loader());
            assert_eq!(crate::clib::env_writer(cx).err(), Some(crate::clib::EnvWriteRefused::UnderLoader));
            assert!(matches!(
                crate::clib::with_tz(cx, b"UTC", |_, _| ()),
                Err(crate::clib::TzError::Refused(crate::clib::EnvWriteRefused::UnderLoader))
            ));
            crate::clib::with_env_shared_for(cx, |cx| {
                cx.call_out(|_| {
                    assert!(under_loader());
                    entered_tx.send(()).unwrap();
                    writer_started_rx.recv().unwrap();
                    // Inside `call_out`, `capi::current()` is `other`, whose
                    // `env_shared_depth` is 1; probe across the window while
                    // `writer` queues on `ENV.write()` so `env_read()` and
                    // `with_env_shared()` reuse the hold instead of deadlocking.
                    for _ in 0..20 {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        assert!(!crate::clib::env_vars().is_empty());
                        let _ = crate::clib::with_env_shared(|| std::env::var_os("LANGUAGE"));
                    }
                });
            });
        });

        writer.join().unwrap();
    }
}
