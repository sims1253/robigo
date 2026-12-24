#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetBackend {
    LinuxGlibc,
    AppleDarwin,
    WindowsGnu,
    WindowsMsvc,
    WasmWasi,
}

pub trait OsPal {
    const BACKEND: TargetBackend;
    const NAME: &'static str;

    fn c_lib_version_str() -> &'static str;

    fn process_id() -> u32;

    fn this_thread_id() -> usize;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod linux_glibc {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::LinuxGlibc;
        const NAME: &'static str = "linux_glibc";

        fn c_lib_version_str() -> &'static str {
            unsafe extern "C" {
                fn gnu_get_libc_version() -> *const libc::c_char;
            }
            static S: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
            robigo_heap::once_excluding_fork(&S, || {
                // SAFETY: glibc returns a static NUL-terminated ASCII version string.
                unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) }.to_str().unwrap_or("")
            })
        }

        #[allow(clippy::disallowed_methods)] // inputs: the fork handlers' own check of which process they run in, never R-visible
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

#[cfg(target_vendor = "apple")]
pub mod apple_darwin {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::AppleDarwin;
        const NAME: &'static str = "apple_darwin";

        fn c_lib_version_str() -> &'static str {
            ""
        }

        #[allow(clippy::disallowed_methods)] // inputs: the fork handlers' own check of which process they run in, never R-visible
        fn process_id() -> u32 {
            // SAFETY: `getpid` takes no arguments and returns a positive pid.
            unsafe { libc::getpid() as u32 }
        }

        fn this_thread_id() -> usize {
            // SAFETY: `pthread_self` takes no arguments and returns the calling
            // thread's non-zero handle on Darwin; `0` is reserved as the
            // "no holder" sentinel by `this_thread_id`'s callers.
            unsafe { libc::pthread_self() as usize }
        }
    }
}

#[cfg(all(target_os = "windows", target_env = "gnu"))]
pub mod windows_gnu {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::WindowsGnu;
        const NAME: &'static str = "windows_gnu";

        fn c_lib_version_str() -> &'static str {
            ""
        }

        #[allow(clippy::disallowed_methods)] // inputs: the fork handlers' own check of which process they run in, never R-visible
        fn process_id() -> u32 {
            std::process::id()
        }

        fn this_thread_id() -> usize {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetCurrentThreadId() -> u32;
            }
            // SAFETY: `GetCurrentThreadId` takes no arguments and returns the
            // calling thread's non-zero Win32 thread id without adding a TLS
            // slot (honoring docs/g3.md L6).
            unsafe { GetCurrentThreadId() as usize }
        }
    }
}

#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub mod windows_msvc {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::WindowsMsvc;
        const NAME: &'static str = "windows_msvc";

        fn c_lib_version_str() -> &'static str {
            ""
        }

        #[allow(clippy::disallowed_methods)] // inputs: the fork handlers' own check of which process they run in, never R-visible
        fn process_id() -> u32 {
            std::process::id()
        }

        fn this_thread_id() -> usize {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetCurrentThreadId() -> u32;
            }
            // SAFETY: `GetCurrentThreadId` takes no arguments and returns the
            // calling thread's non-zero Win32 thread id without adding a TLS
            // slot (honoring docs/g3.md L6).
            unsafe { GetCurrentThreadId() as usize }
        }
    }
}

#[cfg(target_os = "wasi")]
pub mod wasm_wasi {
    use super::{OsPal, TargetBackend};

    pub struct Backend;

    impl OsPal for Backend {
        const BACKEND: TargetBackend = TargetBackend::WasmWasi;
        const NAME: &'static str = "wasm_wasi";

        fn c_lib_version_str() -> &'static str {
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

#[cfg(all(target_os = "windows", target_env = "gnu"))]
pub type ActivePal = windows_gnu::Backend;

#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub type ActivePal = windows_msvc::Backend;

#[cfg(target_os = "wasi")]
pub type ActivePal = wasm_wasi::Backend;

#[cfg(not(any(
    all(target_os = "linux", target_env = "gnu"),
    target_vendor = "apple",
    all(target_os = "windows", any(target_env = "gnu", target_env = "msvc")),
    target_os = "wasi"
)))]
compile_error!(
    "robigo-rtcore OsPal: unsupported target; add an explicit backend module in clib/os_pal.rs (supported: linux_glibc, apple_darwin, windows_gnu, windows_msvc, wasm_wasi)"
);

#[cfg(any(
    all(target_os = "linux", target_env = "gnu"),
    target_vendor = "apple",
    all(target_os = "windows", any(target_env = "gnu", target_env = "msvc")),
    target_os = "wasi"
))]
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
        #[cfg(target_vendor = "apple")]
        assert_eq!(ACTIVE_BACKEND, TargetBackend::AppleDarwin);
        #[cfg(target_os = "wasi")]
        assert_eq!(ACTIVE_BACKEND, TargetBackend::WasmWasi);
    }
}
