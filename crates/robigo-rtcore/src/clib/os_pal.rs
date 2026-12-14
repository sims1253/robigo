//! Target OS Platform Abstraction Layer (`OsPal`) for `robigo-rtcore`'s C
//! library boundary (`#1274`).
//!
//! Target-specific C library hooks live behind this boundary, with explicit
//! backend modules:
//! - [`linux_glibc`] (`target_os = "linux", target_env = "gnu"`) — complete
//! - [`wasm_wasi`] (`target_os = "wasi"`) — complete
//! - [`apple_darwin`] (`target_vendor = "apple"`) — PAL hooks ready; `clib.rs`'s
//!   glibc-specific items still fail fast until ported
//! - [`windows_msvc`] (`target_os = "windows", target_env = "msvc"`) — PAL
//!   hooks ready; `clib.rs`'s glibc-specific items still fail fast until ported

/// Supported target OS / C-library backends behind [`OsPal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetBackend {
    LinuxGlibc,
    AppleDarwin,
    WindowsMsvc,
    WasmWasi,
}

/// Platform contract for the target C library (`clib.rs`).
pub trait OsPal {
    /// Which explicit backend is active on this target.
    const BACKEND: TargetBackend;
    /// Human-readable backend name for diagnostics.
    const NAME: &'static str;

    /// Running glibc version string (`gnu_get_libc_version`), or `""` on
    /// non-glibc targets.
    fn glibc_version_str() -> &'static str;

    /// The calling process's id (`getpid` / `std::process::id`), or `0` on
    /// targets without processes/fork (`wasm_wasi`).
    fn process_id() -> u32;

    /// Non-zero identifier for the calling thread (`pthread_self` on Unix,
    /// `1` on single-threaded WASI, atomic id on Windows).
    fn this_thread_id() -> usize;
}

/// Linux / glibc backend (`linux_glibc`).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod linux_glibc {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::LinuxGlibc;
        const NAME: &'static str = "linux_glibc";

        fn glibc_version_str() -> &'static str {
            unsafe extern "C" {
                fn gnu_get_libc_version() -> *const libc::c_char;
            }
            static S: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
            robigo_heap::once_excluding_fork(&S, || {
                // SAFETY: glibc returns a static NUL-terminated ASCII version string.
                unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) }.to_str().unwrap_or("")
            })
        }

        fn process_id() -> u32 {
            // SAFETY: `getpid` takes no arguments and returns a positive pid.
            unsafe { libc::getpid() as u32 }
        }

        fn this_thread_id() -> usize {
            // SAFETY: `pthread_self` takes no arguments and returns the calling
            // thread's non-zero handle on glibc.
            unsafe { libc::pthread_self() as usize }
        }
    }
}

/// Apple / Darwin backend (`apple_darwin`: macOS, iOS).
#[cfg(target_vendor = "apple")]
pub mod apple_darwin {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::AppleDarwin;
        const NAME: &'static str = "apple_darwin";

        fn glibc_version_str() -> &'static str {
            ""
        }

        fn process_id() -> u32 {
            // SAFETY: `getpid` takes no arguments and returns a positive pid.
            unsafe { libc::getpid() as u32 }
        }

        fn this_thread_id() -> usize {
            // SAFETY: `pthread_self` takes no arguments.
            unsafe { libc::pthread_self() as usize }
        }
    }
}

/// Windows / MSVC CRT backend (`windows_msvc`).
#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub mod windows_msvc {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::WindowsMsvc;
        const NAME: &'static str = "windows_msvc";

        fn glibc_version_str() -> &'static str {
            ""
        }

        fn process_id() -> u32 {
            std::process::id()
        }

        fn this_thread_id() -> usize {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
            std::thread_local! {
                static ID: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            ID.with(|&id| id)
        }
    }
}

/// WebAssembly / WASI backend (`wasm_wasi`).
#[cfg(target_os = "wasi")]
pub mod wasm_wasi {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::WasmWasi;
        const NAME: &'static str = "wasm_wasi";

        fn glibc_version_str() -> &'static str {
            ""
        }

        fn process_id() -> u32 {
            0
        }

        fn this_thread_id() -> usize {
            1
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub type ActivePal = linux_glibc::Backend;

#[cfg(target_vendor = "apple")]
pub type ActivePal = apple_darwin::Backend;

#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub type ActivePal = windows_msvc::Backend;

#[cfg(target_os = "wasi")]
pub type ActivePal = wasm_wasi::Backend;

#[cfg(not(any(
    all(target_os = "linux", target_env = "gnu"),
    target_vendor = "apple",
    all(target_os = "windows", target_env = "msvc"),
    target_os = "wasi"
)))]
compile_error!(
    "robigo-rtcore OsPal: unsupported target; add an explicit backend module in clib/os_pal.rs (supported: linux_glibc, apple_darwin, windows_msvc, wasm_wasi)"
);

/// The active [`TargetBackend`] selected at compile time.
pub const ACTIVE_BACKEND: TargetBackend = <ActivePal as OsPal>::BACKEND;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_pal_exposes_valid_backend_and_thread_id() {
        assert!(!<ActivePal as OsPal>::NAME.is_empty());
        assert_ne!(<ActivePal as OsPal>::this_thread_id(), 0);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        assert_eq!(ACTIVE_BACKEND, TargetBackend::LinuxGlibc);
        #[cfg(target_os = "wasi")]
        assert_eq!(ACTIVE_BACKEND, TargetBackend::WasmWasi);
    }
}
