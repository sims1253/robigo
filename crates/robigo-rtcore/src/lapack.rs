//! Safe Rust facade over the system LAPACK library (`liblapack.so.3`, or the
//! one `ROBIGO_LAPACK` names; see `open_lapack`), loaded lazily on first use.
//! Every `unsafe` FFI call is audited here so `robigo-rtbuiltins` stays
//! `#![forbid(unsafe_code)]`.
//!
//! All routines validate dimensions, jobs, norms, and slice lengths before
//! calling Fortran so no safe caller can trigger out-of-bounds access or
//! system `XERBLA` process termination.
#![allow(unsafe_code)]
#![allow(clippy::too_many_arguments)]

use crate::Rcomplex;
use std::sync::OnceLock;

type FortranCharLen = usize;

type DgesvFn = unsafe extern "C" fn(
    n: *const i32,
    nrhs: *const i32,
    a: *mut f64,
    lda: *const i32,
    ipiv: *mut i32,
    b: *mut f64,
    ldb: *const i32,
    info: *mut i32,
);

type DgetrfFn =
    unsafe extern "C" fn(m: *const i32, n: *const i32, a: *mut f64, lda: *const i32, ipiv: *mut i32, info: *mut i32);

type DgeconFn = unsafe extern "C" fn(
    norm: *const u8,
    n: *const i32,
    a: *const f64,
    lda: *const i32,
    anorm: *const f64,
    rcond: *mut f64,
    work: *mut f64,
    iwork: *mut i32,
    info: *mut i32,
    norm_len: FortranCharLen,
);

type DlangeFn = unsafe extern "C" fn(
    norm: *const u8,
    m: *const i32,
    n: *const i32,
    a: *const f64,
    lda: *const i32,
    work: *mut f64,
    norm_len: FortranCharLen,
) -> f64;

type DpotrfFn = unsafe extern "C" fn(
    uplo: *const u8,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    info: *mut i32,
    uplo_len: FortranCharLen,
);

type DpotriFn = unsafe extern "C" fn(
    uplo: *const u8,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    info: *mut i32,
    uplo_len: FortranCharLen,
);

type DpstrfFn = unsafe extern "C" fn(
    uplo: *const u8,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    piv: *mut i32,
    rank: *mut i32,
    tol: *const f64,
    work: *mut f64,
    info: *mut i32,
    uplo_len: FortranCharLen,
);

type DsyevrFn = unsafe extern "C" fn(
    jobz: *const u8,
    range: *const u8,
    uplo: *const u8,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    vl: *const f64,
    vu: *const f64,
    il: *const i32,
    iu: *const i32,
    abstol: *const f64,
    m: *mut i32,
    w: *mut f64,
    z: *mut f64,
    ldz: *const i32,
    isuppz: *mut i32,
    work: *mut f64,
    lwork: *const i32,
    iwork: *mut i32,
    liwork: *const i32,
    info: *mut i32,
    jobz_len: FortranCharLen,
    range_len: FortranCharLen,
    uplo_len: FortranCharLen,
);

type DgeevFn = unsafe extern "C" fn(
    jobvl: *const u8,
    jobvr: *const u8,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    wr: *mut f64,
    wi: *mut f64,
    vl: *mut f64,
    ldvl: *const i32,
    vr: *mut f64,
    ldvr: *const i32,
    work: *mut f64,
    lwork: *const i32,
    info: *mut i32,
    jobvl_len: FortranCharLen,
    jobvr_len: FortranCharLen,
);

type DgesddFn = unsafe extern "C" fn(
    jobz: *const u8,
    m: *const i32,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    s: *mut f64,
    u: *mut f64,
    ldu: *const i32,
    vt: *mut f64,
    ldvt: *const i32,
    work: *mut f64,
    lwork: *const i32,
    iwork: *mut i32,
    info: *mut i32,
    jobz_len: FortranCharLen,
);

type Dgeqp3Fn = unsafe extern "C" fn(
    m: *const i32,
    n: *const i32,
    a: *mut f64,
    lda: *const i32,
    jpvt: *mut i32,
    tau: *mut f64,
    work: *mut f64,
    lwork: *const i32,
    info: *mut i32,
);

type DormqrFn = unsafe extern "C" fn(
    side: *const u8,
    trans: *const u8,
    m: *const i32,
    n: *const i32,
    k: *const i32,
    a: *const f64,
    lda: *const i32,
    tau: *const f64,
    c: *mut f64,
    ldc: *const i32,
    work: *mut f64,
    lwork: *const i32,
    info: *mut i32,
    side_len: FortranCharLen,
    trans_len: FortranCharLen,
);

type DtrtrsFn = unsafe extern "C" fn(
    uplo: *const u8,
    trans: *const u8,
    diag: *const u8,
    n: *const i32,
    nrhs: *const i32,
    a: *const f64,
    lda: *const i32,
    b: *mut f64,
    ldb: *const i32,
    info: *mut i32,
    uplo_len: FortranCharLen,
    trans_len: FortranCharLen,
    diag_len: FortranCharLen,
);

type DtrconFn = unsafe extern "C" fn(
    norm: *const u8,
    uplo: *const u8,
    diag: *const u8,
    n: *const i32,
    a: *const f64,
    lda: *const i32,
    rcond: *mut f64,
    work: *mut f64,
    iwork: *mut i32,
    info: *mut i32,
    norm_len: FortranCharLen,
    uplo_len: FortranCharLen,
    diag_len: FortranCharLen,
);

type ZgesvFn = unsafe extern "C" fn(
    n: *const i32,
    nrhs: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    ipiv: *mut i32,
    b: *mut Rcomplex,
    ldb: *const i32,
    info: *mut i32,
);

type ZgetrfFn = unsafe extern "C" fn(
    m: *const i32,
    n: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    ipiv: *mut i32,
    info: *mut i32,
);

type ZgeconFn = unsafe extern "C" fn(
    norm: *const u8,
    n: *const i32,
    a: *const Rcomplex,
    lda: *const i32,
    anorm: *const f64,
    rcond: *mut f64,
    work: *mut Rcomplex,
    rwork: *mut f64,
    info: *mut i32,
    norm_len: FortranCharLen,
);

type ZlangeFn = unsafe extern "C" fn(
    norm: *const u8,
    m: *const i32,
    n: *const i32,
    a: *const Rcomplex,
    lda: *const i32,
    work: *mut f64,
    norm_len: FortranCharLen,
) -> f64;

type ZheevFn = unsafe extern "C" fn(
    jobz: *const u8,
    uplo: *const u8,
    n: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    w: *mut f64,
    work: *mut Rcomplex,
    lwork: *const i32,
    rwork: *mut f64,
    info: *mut i32,
    jobz_len: FortranCharLen,
    uplo_len: FortranCharLen,
);

type ZgeevFn = unsafe extern "C" fn(
    jobvl: *const u8,
    jobvr: *const u8,
    n: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    w: *mut Rcomplex,
    vl: *mut Rcomplex,
    ldvl: *const i32,
    vr: *mut Rcomplex,
    ldvr: *const i32,
    work: *mut Rcomplex,
    lwork: *const i32,
    rwork: *mut f64,
    info: *mut i32,
    jobvl_len: FortranCharLen,
    jobvr_len: FortranCharLen,
);

type ZgesddFn = unsafe extern "C" fn(
    jobz: *const u8,
    m: *const i32,
    n: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    s: *mut f64,
    u: *mut Rcomplex,
    ldu: *const i32,
    vt: *mut Rcomplex,
    ldvt: *const i32,
    work: *mut Rcomplex,
    lwork: *const i32,
    rwork: *mut f64,
    iwork: *mut i32,
    info: *mut i32,
    jobz_len: FortranCharLen,
);

type Zgeqp3Fn = unsafe extern "C" fn(
    m: *const i32,
    n: *const i32,
    a: *mut Rcomplex,
    lda: *const i32,
    jpvt: *mut i32,
    tau: *mut Rcomplex,
    work: *mut Rcomplex,
    lwork: *const i32,
    rwork: *mut f64,
    info: *mut i32,
);

type ZunmqrFn = unsafe extern "C" fn(
    side: *const u8,
    trans: *const u8,
    m: *const i32,
    n: *const i32,
    k: *const i32,
    a: *const Rcomplex,
    lda: *const i32,
    tau: *const Rcomplex,
    c: *mut Rcomplex,
    ldc: *const i32,
    work: *mut Rcomplex,
    lwork: *const i32,
    info: *mut i32,
    side_len: FortranCharLen,
    trans_len: FortranCharLen,
);

type ZtrtrsFn = unsafe extern "C" fn(
    uplo: *const u8,
    trans: *const u8,
    diag: *const u8,
    n: *const i32,
    nrhs: *const i32,
    a: *const Rcomplex,
    lda: *const i32,
    b: *mut Rcomplex,
    ldb: *const i32,
    info: *mut i32,
    uplo_len: FortranCharLen,
    trans_len: FortranCharLen,
    diag_len: FortranCharLen,
);

type ZtrconFn = unsafe extern "C" fn(
    norm: *const u8,
    uplo: *const u8,
    diag: *const u8,
    n: *const i32,
    a: *const Rcomplex,
    lda: *const i32,
    rcond: *mut f64,
    work: *mut Rcomplex,
    rwork: *mut f64,
    info: *mut i32,
    norm_len: FortranCharLen,
    uplo_len: FortranCharLen,
    diag_len: FortranCharLen,
);

type IlaverFn = unsafe extern "C" fn(major: *mut i32, minor: *mut i32, patch: *mut i32);

struct SystemLapack {
    dgesv: DgesvFn,
    dgetrf: DgetrfFn,
    dgecon: DgeconFn,
    dlange: DlangeFn,
    dpotrf: DpotrfFn,
    dpotri: DpotriFn,
    dpstrf: DpstrfFn,
    dsyevr: DsyevrFn,
    dgeev: DgeevFn,
    dgesdd: DgesddFn,
    dgeqp3: Dgeqp3Fn,
    dormqr: DormqrFn,
    dtrtrs: DtrtrsFn,
    dtrcon: DtrconFn,
    zgesv: ZgesvFn,
    zgetrf: ZgetrfFn,
    zgecon: ZgeconFn,
    zlange: ZlangeFn,
    zheev: ZheevFn,
    zgeev: ZgeevFn,
    zgesdd: ZgesddFn,
    zgeqp3: Zgeqp3Fn,
    zunmqr: ZunmqrFn,
    ztrtrs: ZtrtrsFn,
    ztrcon: ZtrconFn,
    ilaver: IlaverFn,
    ilaver_addr: usize,
}

/// Opens the LAPACK library: the one `ROBIGO_LAPACK` names, else the system's,
/// else the bundled `R_HOME/lib/libRlapack.so` shipped in the R_HOME tree.
///
/// `ROBIGO_LAPACK` is the path of a `liblapack.so`, normally the one
/// `scripts/lapack-build.sh` builds: the oracle's reference LAPACK and BLAS,
/// compiled so that every target computes x86_64's bits (no FMA contraction).
/// The aarch64 lanes load it; elsewhere the default tries the system library
/// and falls back to `R_HOME/lib/libRlapack.so` (built from GNU R's
/// `src/modules/lapack` by `scripts/rlapack-build.sh`).
/// A set `ROBIGO_LAPACK` that does not load is an error, never a silent fall
/// back to another library. (GNU R links its LAPACK at build time, libRlapack
/// in R_HOME/lib or the system one; robigo picks at run time instead.)
/// (`named` is `ROBIGO_LAPACK`'s value; `r_home` is `R_HOME`'s value.)
#[cfg(all(unix, not(robigo_no_c)))]
fn open_lapack(
    named: Option<std::ffi::OsString>,
    r_home: Option<std::ffi::OsString>,
) -> Result<*mut libc::c_void, &'static str> {
    #[cfg(target_os = "macos")]
    const NAMES: [&std::ffi::CStr; 4] = [
        c"liblapack.dylib",
        c"libRlapack.dylib",
        c"/System/Library/Frameworks/Accelerate.framework/Versions/A/Frameworks/vecLib.framework/Versions/A/libLAPACK.dylib",
        c"/System/Library/Frameworks/Accelerate.framework/Accelerate",
    ];
    #[cfg(not(target_os = "macos"))]
    const NAMES: [&std::ffi::CStr; 3] = [c"liblapack.so.3", c"liblapack.so", c"libRlapack.so"];
    open_lapack_in(named, r_home, &NAMES)
}

#[cfg(all(windows, not(robigo_no_c)))]
fn open_lapack(
    named: Option<std::ffi::OsString>,
    r_home: Option<std::ffi::OsString>,
) -> Result<*mut libc::c_void, &'static str> {
    const NAMES: [&std::ffi::CStr; 4] = [c"Rlapack.dll", c"libRlapack.dll", c"liblapack.dll", c"libopenblas.dll"];
    open_lapack_in(named, r_home, &NAMES)
}

#[cfg(all(windows, not(robigo_no_c)))]
fn win_load_library(name: &std::ffi::CStr) -> *mut libc::c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(lp_lib_file_name: *const libc::c_char) -> *mut libc::c_void;
    }
    // SAFETY: `name` is a NUL-terminated library path/name.
    unsafe { LoadLibraryA(name.as_ptr()) }
}

#[cfg(all(windows, not(robigo_no_c)))]
fn win_load_library_path(path: &std::path::Path) -> *mut libc::c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExA(
            lp_lib_file_name: *const libc::c_char,
            h_file: *mut libc::c_void,
            dw_flags: u32,
        ) -> *mut libc::c_void;
    }
    // LOAD_WITH_ALTERED_SEARCH_PATH (0x00000008): search the DLL's own
    // directory first so `R_HOME/lib/libRlapack.dll` finds its sibling
    // `R_HOME/lib/libRblas.dll`. Windows requires backslashes with this flag.
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    let bs = path.to_string_lossy().replace('/', "\\");
    let Ok(c_path) = std::ffi::CString::new(bs.as_bytes()) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `c_path` is a NUL-terminated path; `h_file` is reserved NULL.
    let h = unsafe { LoadLibraryExA(c_path.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if !h.is_null() { h } else { win_load_library(&c_path) }
}

#[cfg(all(windows, not(robigo_no_c)))]
unsafe fn win_get_proc(handle: *mut libc::c_void, name: *const libc::c_char) -> *mut libc::c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcAddress(h_module: *mut libc::c_void, lp_proc_name: *const libc::c_char) -> *mut libc::c_void;
    }
    // SAFETY: caller guarantees `handle` is a live HMODULE and `name` is NUL-terminated.
    unsafe { GetProcAddress(handle, name) }
}

#[cfg(all(unix, not(robigo_no_c)))]
const BUNDLED_BLAS_REL: &str = if cfg!(target_os = "macos") { "lib/libRblas.dylib" } else { "lib/libRblas.so" };

#[cfg(not(robigo_no_c))]
const BUNDLED_LAPACK_REL: &str = if cfg!(target_os = "macos") {
    "lib/libRlapack.dylib"
} else if cfg!(target_os = "windows") {
    "lib/libRlapack.dll"
} else {
    "lib/libRlapack.so"
};

#[cfg(all(unix, not(robigo_no_c)))]
fn open_bundled_lapack(r_home: Option<&std::ffi::OsStr>) -> Option<*mut libc::c_void> {
    let home = r_home.filter(|p| !p.is_empty())?;
    let bundled = std::path::Path::new(home).join(BUNDLED_LAPACK_REL);
    let path = std::ffi::CString::new(crate::clib::os_bytes(bundled.as_os_str())).ok()?;
    let h = robigo_inputs::dlopen(&path, libc::RTLD_LAZY | libc::RTLD_GLOBAL);
    (!h.is_null()).then_some(h)
}

/// Ensures bundled `libRblas` and `libRlapack` under `r_home` are loaded with
/// global symbol visibility (`RTLD_NOW | RTLD_GLOBAL`) so external package
/// shared libraries (e.g. `survey` referencing `dgemm_`) resolve BLAS/LAPACK
/// symbols just as under GNU R, which links them globally.
///
/// Each library's loaded bit is set only after its `dlopen` succeeds, so a
/// first call with a missing or incomplete `r_home` does not prevent later
/// recovery. Non-null handles are intentionally discarded (never `dlclose`d)
/// so both libraries remain resident globally for the process lifetime,
/// matching `open_lapack`.
///
/// Called lazily before the first external `dyn.load` so startups that never
/// load external packages pay zero RSS and instruction cost. Non-fatal if
/// either library is absent; no-op on non-Unix and `robigo_no_c`.
// R: src/main/Makefile.in:101,106-107 (libR links BLAS/LAPACK globally)
#[cfg(all(unix, not(robigo_no_c)))]
pub fn ensure_blas_lapack_global(r_home: &std::path::Path) {
    use std::sync::atomic::{AtomicU8, Ordering};

    const BLAS: u8 = 1 << 0;
    const LAPACK: u8 = 1 << 1;
    const BOTH: u8 = BLAS | LAPACK;
    static STATE: AtomicU8 = AtomicU8::new(0);

    if STATE.load(Ordering::Acquire) == BOTH {
        return;
    }
    // Exclude `fork()` across `dlopen` via `robigo_heap`'s registered `FORK`
    // lock (no private `Mutex` that could deadlock a forked child).
    robigo_heap::excluding_fork(|| {
        let bits = STATE.load(Ordering::Acquire);
        for (bit, rel) in [(BLAS, BUNDLED_BLAS_REL), (LAPACK, BUNDLED_LAPACK_REL)] {
            if bits & bit != 0 {
                continue;
            }
            let path = r_home.join(rel);
            if let Ok(c_path) = std::ffi::CString::new(crate::clib::os_bytes(path.as_os_str())) {
                let h = robigo_inputs::dlopen(&c_path, libc::RTLD_NOW | libc::RTLD_GLOBAL);
                if !h.is_null() {
                    STATE.fetch_or(bit, Ordering::Release);
                }
            }
        }
    });
}

#[cfg(any(not(unix), robigo_no_c))]
pub fn ensure_blas_lapack_global(_r_home: &std::path::Path) {}

#[cfg(all(windows, not(robigo_no_c)))]
fn open_bundled_lapack(r_home: Option<&std::ffi::OsStr>) -> Option<*mut libc::c_void> {
    let home = r_home.filter(|p| !p.is_empty())?;
    for rel in [BUNDLED_LAPACK_REL, "lib/Rlapack.dll", "bin/Rlapack.dll"] {
        let bundled = std::path::Path::new(home).join(rel);
        let h = win_load_library_path(&bundled);
        if !h.is_null() {
            return Some(h);
        }
    }
    None
}

#[cfg(not(robigo_no_c))]
fn open_lapack_in(
    named: Option<std::ffi::OsString>,
    r_home: Option<std::ffi::OsString>,
    names: &[&std::ffi::CStr],
) -> Result<*mut libc::c_void, &'static str> {
    #[cfg(unix)]
    let open = |name: &std::ffi::CStr| robigo_inputs::dlopen(name, libc::RTLD_LAZY | libc::RTLD_LOCAL);
    #[cfg(windows)]
    let open = |name: &std::ffi::CStr| win_load_library(name);
    if let Some(path) = named.filter(|p| !p.is_empty()) {
        let c_path = std::ffi::CString::new(crate::clib::os_bytes(path.as_os_str()))
            .map_err(|_| "ROBIGO_LAPACK contains a NUL byte")?;
        #[cfg(windows)]
        let h = {
            let _ = c_path;
            win_load_library_path(std::path::Path::new(&path))
        };
        #[cfg(unix)]
        let h = open(&c_path);
        return if h.is_null() { Err("LAPACK routines cannot be loaded from ROBIGO_LAPACK") } else { Ok(h) };
    }
    if cfg!(any(target_os = "macos", target_os = "windows"))
        && let Some(h) = open_bundled_lapack(r_home.as_deref())
    {
        return Ok(h);
    }
    for name in names {
        let h = open(name);
        if !h.is_null() {
            return Ok(h);
        }
    }
    if !cfg!(target_os = "macos")
        && let Some(h) = open_bundled_lapack(r_home.as_deref())
    {
        return Ok(h);
    }
    // R: src/main/lapack.c:53 (verbatim error message)
    Err("LAPACK routines cannot be loaded")
}

#[cfg(not(robigo_no_c))]
fn load_system_lapack() -> Result<SystemLapack, &'static str> {
    let handle = open_lapack(robigo_inputs::var_os("ROBIGO_LAPACK"), robigo_inputs::var_os("R_HOME"))?;
    /// # Safety
    /// `handle` is an open library, `name` is NUL-terminated, and `T` is the
    /// function pointer type of the symbol `name`.
    unsafe fn sym<T: Copy>(handle: *mut libc::c_void, name: &[u8]) -> Result<T, &'static str> {
        // SAFETY: the caller's contract; the symbol table is immutable once
        // the library is loaded.
        #[cfg(unix)]
        let p = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
        #[cfg(windows)]
        let p = unsafe { win_get_proc(handle, name.as_ptr().cast()) };
        if p.is_null() {
            return Err("LAPACK routines cannot be accessed in module");
        }
        // SAFETY: the caller's contract: `T` is a function pointer type.
        Ok(unsafe { std::mem::transmute_copy::<*mut libc::c_void, T>(&p) })
    }
    // SAFETY: Fortran LAPACK routines loaded from the library just opened,
    // matching the standard gfortran ABI (pointers + hidden char lengths).
    unsafe {
        let ilaver: IlaverFn = sym(handle, b"ilaver_\0")?;
        #[cfg(unix)]
        let ilaver_addr = libc::dlsym(handle, c"ilaver_".as_ptr()) as usize;
        #[cfg(windows)]
        let ilaver_addr = win_get_proc(handle, c"ilaver_".as_ptr()) as usize;
        Ok(SystemLapack {
            dgesv: sym(handle, b"dgesv_\0")?,
            dgetrf: sym(handle, b"dgetrf_\0")?,
            dgecon: sym(handle, b"dgecon_\0")?,
            dlange: sym(handle, b"dlange_\0")?,
            dpotrf: sym(handle, b"dpotrf_\0")?,
            dpotri: sym(handle, b"dpotri_\0")?,
            dpstrf: sym(handle, b"dpstrf_\0")?,
            dsyevr: sym(handle, b"dsyevr_\0")?,
            dgeev: sym(handle, b"dgeev_\0")?,
            dgesdd: sym(handle, b"dgesdd_\0")?,
            dgeqp3: sym(handle, b"dgeqp3_\0")?,
            dormqr: sym(handle, b"dormqr_\0")?,
            dtrtrs: sym(handle, b"dtrtrs_\0")?,
            dtrcon: sym(handle, b"dtrcon_\0")?,
            zgesv: sym(handle, b"zgesv_\0")?,
            zgetrf: sym(handle, b"zgetrf_\0")?,
            zgecon: sym(handle, b"zgecon_\0")?,
            zlange: sym(handle, b"zlange_\0")?,
            zheev: sym(handle, b"zheev_\0")?,
            zgeev: sym(handle, b"zgeev_\0")?,
            zgesdd: sym(handle, b"zgesdd_\0")?,
            zgeqp3: sym(handle, b"zgeqp3_\0")?,
            zunmqr: sym(handle, b"zunmqr_\0")?,
            ztrtrs: sym(handle, b"ztrtrs_\0")?,
            ztrcon: sym(handle, b"ztrcon_\0")?,
            ilaver,
            ilaver_addr,
        })
    }
}

#[cfg(robigo_no_c)]
fn load_system_lapack() -> Result<SystemLapack, &'static str> {
    Err("robigo: 'LAPACK' is not implemented yet")
}

fn lib() -> Result<&'static SystemLapack, &'static str> {
    static LIB: OnceLock<Result<SystemLapack, &'static str>> = OnceLock::new();
    robigo_heap::once_excluding_fork(&LIB, load_system_lapack).as_ref().map_err(|e| *e)
}

#[inline]
fn to_i32(n: usize) -> Result<i32, &'static str> {
    i32::try_from(n).map_err(|_| "LAPACK dimension exceeds i32::MAX")
}

#[inline]
fn checked_extent(rows: usize, cols: usize, ld: usize) -> Result<usize, &'static str> {
    if rows == 0 || cols == 0 {
        return Ok(0);
    }
    if ld < rows {
        return Err("LAPACK leading dimension smaller than rows");
    }
    (cols - 1).checked_mul(ld).and_then(|v| v.checked_add(rows)).ok_or("LAPACK buffer extent overflow")
}

#[inline]
fn checked_mul(a: usize, b: usize) -> Result<usize, &'static str> {
    a.checked_mul(b).ok_or("LAPACK buffer size overflow")
}

fn svd_buf_requirements(job: u8, n: usize, p: usize, ldu: usize, ldvt: usize) -> Result<(usize, usize), &'static str> {
    let k = n.min(p);
    match job {
        b'A' => Ok((checked_extent(n, n, ldu)?, checked_extent(p, p, ldvt)?)),
        b'S' => Ok((checked_extent(n, k, ldu)?, checked_extent(k, p, ldvt)?)),
        b'O' if n >= p => Ok((0, checked_extent(p, p, ldvt)?)),
        b'O' => Ok((checked_extent(n, n, ldu)?, 0)),
        b'N' => Ok((0, 0)),
        _ => Err("invalid LAPACK SVD job"),
    }
}

/// Check whether `DGEBAL`/`ZGEBAL` would call `XERBLA(..., 3)` on a non-finite
/// matrix. Mirrors `dgeev`/`zgeev`'s `ANRM > BIGNUM` `DLASCL` scaling followed
/// by `DGEBAL`/`ZGEBAL`'s row-isolation peel (moved to `L+1..=N`), column-
/// isolation peel (moved to `1..=K-1`), and `DISNAN(C+CA+R+RA)` check over the
/// full `IDAMAX`/`IZAMAX` spans: `A(1..=L, i)` (non-row-isolated rows) and
/// `A(i, K..=N)` (non-col-isolated columns) for each active `i` in `K..=L`.
fn gebal_would_xerbla(n: usize, is_zero: impl Fn(usize, usize) -> bool, is_nan: impl Fn(usize, usize) -> bool) -> bool {
    if n <= 1 {
        return false;
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Active,
        RowIso,
        ColIso,
    }
    let mut state = vec![State::Active; n];
    // 1. Peel rows isolating an eigenvalue (moved to L+1..=N in DGEBAL).
    loop {
        let mut changed = false;
        for i in 0..n {
            if state[i] != State::Active {
                continue;
            }
            if (0..n).all(|j| j == i || state[j] != State::Active || is_zero(i, j)) {
                state[i] = State::RowIso;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // 2. Peel columns isolating an eigenvalue (moved to 1..=K-1 in DGEBAL).
    loop {
        let mut changed = false;
        for j in 0..n {
            if state[j] != State::Active {
                continue;
            }
            if (0..n).all(|i| i == j || state[i] != State::Active || is_zero(i, j)) {
                state[j] = State::ColIso;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let remaining = state.iter().filter(|&&s| s == State::Active).count();
    if remaining <= 1 {
        return false;
    }
    for i in 0..n {
        if state[i] != State::Active {
            continue;
        }
        // IDAMAX(L, A(1..=L, i)): all rows not RowIso.
        for r in 0..n {
            if state[r] != State::RowIso && is_nan(r, i) {
                return true;
            }
        }
        // IDAMAX(N-K+1, A(i, K..=N)): all cols not ColIso.
        for c in 0..n {
            if state[c] != State::ColIso && is_nan(i, c) {
                return true;
            }
        }
    }
    false
}

pub fn ilaver() -> Result<(i32, i32, i32), &'static str> {
    let f = lib()?.ilaver;
    let (mut major, mut minor, mut patch) = (0i32, 0i32, 0i32);
    // SAFETY: three writable i32 locals.
    unsafe { f(&mut major, &mut minor, &mut patch) };
    Ok((major, minor, patch))
}

/// Resolved filesystem path of the bound LAPACK library (via `dladdr` +
/// `realpath`), or `""` if unavailable.
pub fn library_path() -> Result<String, &'static str> {
    let addr = lib()?.ilaver_addr;
    if addr == 0 {
        return Ok(String::new());
    }
    // SAFETY: `addr` is a live function pointer from `dlsym`; `dladdr` writes
    // into `info` and `realpath` writes at most `PATH_MAX + 1` bytes into `buf`.
    #[cfg(all(unix, not(robigo_no_c)))]
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(addr as *const libc::c_void, &mut info) != 0 && !info.dli_fname.is_null() {
            let mut buf = [0 as libc::c_char; (libc::PATH_MAX as usize) + 1];
            #[allow(clippy::disallowed_methods)] // inputs: recorded by note_entry below
            let res = libc::realpath(info.dli_fname, buf.as_mut_ptr());
            if robigo_inputs::recording() {
                let path = std::ffi::CStr::from_ptr(info.dli_fname).to_bytes().to_vec();
                let result = if res.is_null() {
                    Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT))
                } else {
                    Ok(std::ffi::CStr::from_ptr(res).to_bytes().to_vec())
                };
                robigo_inputs::note_entry(robigo_inputs::Entry::Realpath { path, result });
            }
            if !res.is_null() {
                return Ok(std::ffi::CStr::from_ptr(res).to_string_lossy().into_owned());
            }
        }
    }
    #[cfg(all(windows, not(robigo_no_c)))]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleExA(flags: u32, module_name: *const u8, ph_module: *mut *mut libc::c_void) -> i32;
            fn GetModuleFileNameA(h_module: *mut libc::c_void, filename: *mut u8, size: u32) -> u32;
        }
        let mut hmod: *mut libc::c_void = std::ptr::null_mut();
        // SAFETY: queries loader module table for `addr` without refcount change.
        if unsafe { GetModuleHandleExA(0x04 | 0x02, addr as *const u8, &mut hmod) } != 0 && !hmod.is_null() {
            let mut buf = [0u8; 512];
            // SAFETY: `buf` is valid for `buf.len()` bytes of writes.
            let n = unsafe { GetModuleFileNameA(hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n > 0 && n < buf.len() {
                return Ok(String::from_utf8_lossy(&buf[..n]).into_owned());
            }
        }
    }
    Ok(String::new())
}

pub fn dgesv(n: usize, nrhs: usize, a: &mut [f64], ipiv: &mut [i32], b: &mut [f64]) -> Result<i32, &'static str> {
    let (n_i, nrhs_i) = (to_i32(n)?, to_i32(nrhs)?);
    assert!(a.len() >= checked_mul(n, n)? && ipiv.len() >= n && b.len() >= checked_mul(n, nrhs)?);
    let mut info = 0i32;
    let f = lib()?.dgesv;
    // SAFETY: slices validated above for `n x n` A, `n` ipiv, `n x nrhs` B.
    unsafe { f(&n_i, &nrhs_i, a.as_mut_ptr(), &n_i, ipiv.as_mut_ptr(), b.as_mut_ptr(), &n_i, &mut info) };
    Ok(info)
}

pub fn dgetrf(m: usize, n: usize, a: &mut [f64], ipiv: &mut [i32]) -> Result<i32, &'static str> {
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)? && ipiv.len() >= m.min(n));
    let mut info = 0i32;
    let f = lib()?.dgetrf;
    // SAFETY: slices validated above for `m x n` A with LDA = m and `min(m,n)` ipiv.
    unsafe { f(&m_i, &n_i, a.as_mut_ptr(), &m_i, ipiv.as_mut_ptr(), &mut info) };
    Ok(info)
}

pub fn dlange(norm: u8, m: usize, n: usize, a: &[f64]) -> Result<f64, &'static str> {
    let norm = norm.to_ascii_uppercase();
    if !matches!(norm, b'M' | b'1' | b'O' | b'I' | b'F' | b'E') {
        return Err("invalid LAPACK norm type");
    }
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)?);
    let mut work = if norm == b'I' { vec![0.0f64; m.max(1)] } else { Vec::new() };
    let wp = if work.is_empty() { std::ptr::null_mut() } else { work.as_mut_ptr() };
    let f = lib()?.dlange;
    // SAFETY: `norm` is normalized; `a` has at least `m * n` elements; `work` has at least `m` for norm 'I'.
    Ok(unsafe { f(&norm, &m_i, &n_i, a.as_ptr(), &m_i, wp, 1) })
}

pub fn dgecon(norm: u8, n: usize, a: &[f64], anorm: f64) -> Result<(f64, i32), &'static str> {
    let norm = norm.to_ascii_uppercase();
    if !matches!(norm, b'1' | b'O' | b'I') {
        return Err("invalid LAPACK condition norm");
    }
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut rcond = 0.0f64;
    let mut work = vec![0.0f64; checked_mul(4, n)?.max(1)];
    let mut iwork = vec![0i32; n.max(1)];
    let mut info = 0i32;
    let f = lib()?.dgecon;
    // SAFETY: `a` has `n * n` elements, `work` has `4 * n`, `iwork` has `n`.
    unsafe {
        f(&norm, &n_i, a.as_ptr(), &n_i, &anorm, &mut rcond, work.as_mut_ptr(), iwork.as_mut_ptr(), &mut info, 1);
    }
    Ok((rcond, info))
}

pub fn dtrcon(norm: u8, uplo: u8, n: usize, a: &[f64]) -> Result<(f64, i32), &'static str> {
    let norm = norm.to_ascii_uppercase();
    let uplo = uplo.to_ascii_uppercase();
    if !matches!(norm, b'1' | b'O' | b'I') || !matches!(uplo, b'U' | b'L') {
        return Err("invalid LAPACK triangular condition arguments");
    }
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut rcond = 0.0f64;
    let mut work = vec![0.0f64; checked_mul(3, n)?.max(1)];
    let mut iwork = vec![0i32; n.max(1)];
    let mut info = 0i32;
    let f = lib()?.dtrcon;
    // SAFETY: `a` has `n * n` elements, `work` has `3 * n`, `iwork` has `n`.
    unsafe {
        f(
            &norm,
            &uplo,
            &b'N',
            &n_i,
            a.as_ptr(),
            &n_i,
            &mut rcond,
            work.as_mut_ptr(),
            iwork.as_mut_ptr(),
            &mut info,
            1,
            1,
            1,
        );
    }
    Ok((rcond, info))
}

pub fn dpotrf_upper(n: usize, a: &mut [f64]) -> Result<i32, &'static str> {
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut info = 0i32;
    let f = lib()?.dpotrf;
    // SAFETY: `a` has `n * n` elements with LDA = n.
    unsafe { f(&b'U', &n_i, a.as_mut_ptr(), &n_i, &mut info, 1) };
    Ok(info)
}

pub fn dpotri_upper(n: usize, a: &mut [f64]) -> Result<i32, &'static str> {
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut info = 0i32;
    let f = lib()?.dpotri;
    // SAFETY: `a` has `n * n` elements with LDA = n.
    unsafe { f(&b'U', &n_i, a.as_mut_ptr(), &n_i, &mut info, 1) };
    Ok(info)
}

pub fn dpstrf_upper(n: usize, a: &mut [f64], piv: &mut [i32], tol: f64) -> Result<(i32, i32), &'static str> {
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)? && piv.len() >= n);
    let mut work = vec![0.0f64; checked_mul(2, n)?.max(1)];
    let mut rank = 0i32;
    let mut info = 0i32;
    let f = lib()?.dpstrf;
    // SAFETY: `a` has `n * n`, `piv` has `n`, `work` has `2 * n`.
    unsafe {
        f(&b'U', &n_i, a.as_mut_ptr(), &n_i, piv.as_mut_ptr(), &mut rank, &tol, work.as_mut_ptr(), &mut info, 1);
    }
    Ok((rank, info))
}

pub fn dsyevr(
    jobv: u8,
    n: usize,
    a: &mut [f64],
    values: &mut [f64],
    z: Option<&mut [f64]>,
) -> Result<i32, &'static str> {
    let jobv = jobv.to_ascii_uppercase();
    let n_i = to_i32(n)?;
    let nn = checked_mul(n, n)?;
    assert!(a.len() >= nn && values.len() >= n);
    let zp = match (jobv, z) {
        (b'V', Some(buf)) => {
            assert!(buf.len() >= nn);
            buf.as_mut_ptr()
        }
        (b'N', _) => std::ptr::null_mut(),
        _ => return Err("invalid LAPACK dsyevr job or missing eigenvector buffer"),
    };
    let mut isuppz = vec![0i32; checked_mul(2, n)?.max(1)];
    let mut m = 0i32;
    let mut info = 0i32;
    let mut tmp = 0.0f64;
    let mut itmp = 0i32;
    let f = lib()?.dsyevr;
    // SAFETY: workspace query with lwork = liwork = -1; job and buffers validated above.
    unsafe {
        f(
            &jobv,
            &b'A',
            &b'L',
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            &0.0,
            &0.0,
            &0,
            &0,
            &0.0,
            &mut m,
            values.as_mut_ptr(),
            zp,
            &n_i,
            isuppz.as_mut_ptr(),
            &mut tmp,
            &-1,
            &mut itmp,
            &-1,
            &mut info,
            1,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp as i32).max(1);
    let liwork = itmp.max(1);
    let mut work = vec![0.0f64; lwork as usize];
    let mut iwork = vec![0i32; liwork as usize];
    // SAFETY: workspace allocated to the sizes returned by the query.
    unsafe {
        f(
            &jobv,
            &b'A',
            &b'L',
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            &0.0,
            &0.0,
            &0,
            &0,
            &0.0,
            &mut m,
            values.as_mut_ptr(),
            zp,
            &n_i,
            isuppz.as_mut_ptr(),
            work.as_mut_ptr(),
            &lwork,
            iwork.as_mut_ptr(),
            &liwork,
            &mut info,
            1,
            1,
            1,
        );
    }
    Ok(info)
}

pub fn dgeev(
    jobvr: u8,
    n: usize,
    a: &mut [f64],
    wr: &mut [f64],
    wi: &mut [f64],
    vr: Option<&mut [f64]>,
) -> Result<i32, &'static str> {
    let jobvr = jobvr.to_ascii_uppercase();
    let n_i = to_i32(n)?;
    let nn = checked_mul(n, n)?;
    assert!(a.len() >= nn && wr.len() >= n && wi.len() >= n);
    let vrp = match (jobvr, vr) {
        (b'V', Some(buf)) => {
            assert!(buf.len() >= nn);
            buf.as_mut_ptr()
        }
        (b'N', _) => std::ptr::null_mut(),
        _ => return Err("invalid LAPACK dgeev job or missing eigenvector buffer"),
    };
    if a[..nn].iter().any(|x| !x.is_finite()) {
        let has_nan = a[..nn].iter().any(|x| x.is_nan());
        let would_fail = if has_nan {
            gebal_would_xerbla(n, |i, j| a[i + j * n] == 0.0, |i, j| a[i + j * n].is_nan())
        } else {
            // ANRM == Inf: DLASCL scales finite entries to 0 and Inf to NaN.
            gebal_would_xerbla(n, |i, j| a[i + j * n].is_finite(), |i, j| !a[i + j * n].is_finite())
        };
        if would_fail {
            return Err("BLAS/LAPACK routine 'DGEBAL' gave error code -3");
        }
    }
    let mut info = 0i32;
    let mut tmp = 0.0f64;
    let f = lib()?.dgeev;
    // SAFETY: workspace query with lwork = -1; job and buffers validated above.
    unsafe {
        f(
            &b'N',
            &jobvr,
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            wr.as_mut_ptr(),
            wi.as_mut_ptr(),
            std::ptr::null_mut(),
            &n_i,
            vrp,
            &n_i,
            &mut tmp,
            &-1,
            &mut info,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp as i32).max(1);
    let mut work = vec![0.0f64; lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &b'N',
            &jobvr,
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            wr.as_mut_ptr(),
            wi.as_mut_ptr(),
            std::ptr::null_mut(),
            &n_i,
            vrp,
            &n_i,
            work.as_mut_ptr(),
            &lwork,
            &mut info,
            1,
            1,
        );
    }
    Ok(info)
}

pub fn dgesdd(
    jobz: u8,
    n: usize,
    p: usize,
    a: &mut [f64],
    s: &mut [f64],
    u: &mut [f64],
    ldu: usize,
    vt: &mut [f64],
    ldvt: usize,
) -> Result<i32, &'static str> {
    let jobz = jobz.to_ascii_uppercase();
    let (n_i, p_i, ldu_i, ldvt_i) = (to_i32(n)?, to_i32(p)?, to_i32(ldu)?, to_i32(ldvt)?);
    let k = n.min(p);
    let (u_need, vt_need) = svd_buf_requirements(jobz, n, p, ldu, ldvt)?;
    assert!(a.len() >= checked_mul(n, p)? && s.len() >= k && u.len() >= u_need && vt.len() >= vt_need);
    let mut iwork = vec![0i32; checked_mul(8, k)?.max(1)];
    let mut info = 0i32;
    let mut tmp = 0.0f64;
    let f = lib()?.dgesdd;
    // SAFETY: `a`, `s`, `u`, `vt` sizes validated above for `jobz`; workspace query first.
    unsafe {
        f(
            &jobz,
            &n_i,
            &p_i,
            a.as_mut_ptr(),
            &n_i,
            s.as_mut_ptr(),
            u.as_mut_ptr(),
            &ldu_i,
            vt.as_mut_ptr(),
            &ldvt_i,
            &mut tmp,
            &-1,
            iwork.as_mut_ptr(),
            &mut info,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp as i32).max(1);
    let mut work = vec![0.0f64; lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &jobz,
            &n_i,
            &p_i,
            a.as_mut_ptr(),
            &n_i,
            s.as_mut_ptr(),
            u.as_mut_ptr(),
            &ldu_i,
            vt.as_mut_ptr(),
            &ldvt_i,
            work.as_mut_ptr(),
            &lwork,
            iwork.as_mut_ptr(),
            &mut info,
            1,
        );
    }
    Ok(info)
}

pub fn dgeqp3(m: usize, n: usize, a: &mut [f64], jpvt: &mut [i32], tau: &mut [f64]) -> Result<i32, &'static str> {
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)? && jpvt.len() >= n && tau.len() >= m.min(n));
    let mut info = 0i32;
    let mut tmp = 0.0f64;
    let f = lib()?.dgeqp3;
    // SAFETY: buffers validated above; workspace query first.
    unsafe {
        f(&m_i, &n_i, a.as_mut_ptr(), &m_i, jpvt.as_mut_ptr(), tau.as_mut_ptr(), &mut tmp, &-1, &mut info);
    }
    if info < 0 {
        return Ok(info);
    }
    let lwork = (tmp as i32).max(1);
    let mut work = vec![0.0f64; lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(&m_i, &n_i, a.as_mut_ptr(), &m_i, jpvt.as_mut_ptr(), tau.as_mut_ptr(), work.as_mut_ptr(), &lwork, &mut info);
    }
    Ok(info)
}

pub fn dormqr_left(
    trans: u8,
    m: usize,
    n: usize,
    k: usize,
    a: &[f64],
    tau: &[f64],
    c: &mut [f64],
) -> Result<(i32, bool), &'static str> {
    let trans = trans.to_ascii_uppercase();
    if !matches!(trans, b'N' | b'T') {
        return Err("invalid LAPACK dormqr trans");
    }
    let (m_i, n_i, k_i) = (to_i32(m)?, to_i32(n)?, to_i32(k)?);
    assert!(a.len() >= checked_mul(m, k)? && tau.len() >= k && c.len() >= checked_mul(m, n)?);
    let mut info = 0i32;
    let mut tmp = 0.0f64;
    let f = lib()?.dormqr;
    // SAFETY: buffers validated above; workspace query first.
    unsafe {
        f(
            &b'L',
            &trans,
            &m_i,
            &n_i,
            &k_i,
            a.as_ptr(),
            &m_i,
            tau.as_ptr(),
            c.as_mut_ptr(),
            &m_i,
            &mut tmp,
            &-1,
            &mut info,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok((info, true));
    }
    let lwork = (tmp as i32).max(1);
    let mut work = vec![0.0f64; lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &b'L',
            &trans,
            &m_i,
            &n_i,
            &k_i,
            a.as_ptr(),
            &m_i,
            tau.as_ptr(),
            c.as_mut_ptr(),
            &m_i,
            work.as_mut_ptr(),
            &lwork,
            &mut info,
            1,
            1,
        );
    }
    Ok((info, false))
}

pub fn dtrtrs_upper(
    k: usize,
    nrhs: usize,
    a: &[f64],
    lda: usize,
    b: &mut [f64],
    ldb: usize,
) -> Result<i32, &'static str> {
    let (k_i, nrhs_i, lda_i, ldb_i) = (to_i32(k)?, to_i32(nrhs)?, to_i32(lda)?, to_i32(ldb)?);
    assert!(k <= lda && k <= ldb);
    assert!(a.len() >= checked_mul(lda, k)? && b.len() >= checked_mul(ldb, nrhs)?);
    let mut info = 0i32;
    let f = lib()?.dtrtrs;
    // SAFETY: `a` holds at least `lda * k`, `b` holds at least `ldb * nrhs`.
    unsafe {
        f(&b'U', &b'N', &b'N', &k_i, &nrhs_i, a.as_ptr(), &lda_i, b.as_mut_ptr(), &ldb_i, &mut info, 1, 1, 1);
    }
    Ok(info)
}

pub fn zgesv(
    n: usize,
    nrhs: usize,
    a: &mut [Rcomplex],
    ipiv: &mut [i32],
    b: &mut [Rcomplex],
) -> Result<i32, &'static str> {
    let (n_i, nrhs_i) = (to_i32(n)?, to_i32(nrhs)?);
    assert!(a.len() >= checked_mul(n, n)? && ipiv.len() >= n && b.len() >= checked_mul(n, nrhs)?);
    let mut info = 0i32;
    let f = lib()?.zgesv;
    // SAFETY: slices validated above; Rcomplex is #[repr(C)] matching DOUBLE COMPLEX.
    unsafe { f(&n_i, &nrhs_i, a.as_mut_ptr(), &n_i, ipiv.as_mut_ptr(), b.as_mut_ptr(), &n_i, &mut info) };
    Ok(info)
}

pub fn zgetrf(m: usize, n: usize, a: &mut [Rcomplex], ipiv: &mut [i32]) -> Result<i32, &'static str> {
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)? && ipiv.len() >= m.min(n));
    let mut info = 0i32;
    let f = lib()?.zgetrf;
    // SAFETY: slices validated above.
    unsafe { f(&m_i, &n_i, a.as_mut_ptr(), &m_i, ipiv.as_mut_ptr(), &mut info) };
    Ok(info)
}

pub fn zlange(norm: u8, m: usize, n: usize, a: &[Rcomplex]) -> Result<f64, &'static str> {
    let norm = norm.to_ascii_uppercase();
    if !matches!(norm, b'M' | b'1' | b'O' | b'I' | b'F' | b'E') {
        return Err("invalid LAPACK norm type");
    }
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)?);
    let mut work = if norm == b'I' { vec![0.0f64; m.max(1)] } else { Vec::new() };
    let wp = if work.is_empty() { std::ptr::null_mut() } else { work.as_mut_ptr() };
    let f = lib()?.zlange;
    // SAFETY: `norm` is normalized; `a` has at least `m * n` elements; `work` has at least `m` for norm 'I'.
    Ok(unsafe { f(&norm, &m_i, &n_i, a.as_ptr(), &m_i, wp, 1) })
}

pub fn zgecon(norm: u8, n: usize, a: &[Rcomplex], anorm: f64) -> Result<(f64, i32), &'static str> {
    let norm = norm.to_ascii_uppercase();
    if !matches!(norm, b'1' | b'O' | b'I') {
        return Err("invalid LAPACK condition norm");
    }
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut rcond = 0.0f64;
    let mut work = vec![Rcomplex::default(); checked_mul(2, n)?.max(1)];
    let mut rwork = vec![0.0f64; checked_mul(2, n)?.max(1)];
    let mut info = 0i32;
    let f = lib()?.zgecon;
    // SAFETY: `a` has `n * n` elements, `work` has `2 * n`, `rwork` has `2 * n`.
    unsafe {
        f(&norm, &n_i, a.as_ptr(), &n_i, &anorm, &mut rcond, work.as_mut_ptr(), rwork.as_mut_ptr(), &mut info, 1);
    }
    Ok((rcond, info))
}

pub fn ztrcon(norm: u8, uplo: u8, n: usize, a: &[Rcomplex]) -> Result<(f64, i32), &'static str> {
    let norm = norm.to_ascii_uppercase();
    let uplo = uplo.to_ascii_uppercase();
    if !matches!(norm, b'1' | b'O' | b'I') || !matches!(uplo, b'U' | b'L') {
        return Err("invalid LAPACK triangular condition arguments");
    }
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)?);
    let mut rcond = 0.0f64;
    let mut work = vec![Rcomplex::default(); checked_mul(2, n)?.max(1)];
    let mut rwork = vec![0.0f64; n.max(1)];
    let mut info = 0i32;
    let f = lib()?.ztrcon;
    // SAFETY: `a` has `n * n`, `work` has `2 * n`, `rwork` has `n`.
    unsafe {
        f(
            &norm,
            &uplo,
            &b'N',
            &n_i,
            a.as_ptr(),
            &n_i,
            &mut rcond,
            work.as_mut_ptr(),
            rwork.as_mut_ptr(),
            &mut info,
            1,
            1,
            1,
        );
    }
    Ok((rcond, info))
}

pub fn zheev(jobv: u8, n: usize, a: &mut [Rcomplex], values: &mut [f64]) -> Result<i32, &'static str> {
    let jobv = jobv.to_ascii_uppercase();
    if !matches!(jobv, b'N' | b'V') {
        return Err("invalid LAPACK zheev job");
    }
    let n_i = to_i32(n)?;
    assert!(a.len() >= checked_mul(n, n)? && values.len() >= n);
    let rwork_len = if n >= 1 { checked_mul(3, n)?.saturating_sub(2).max(1) } else { 1 };
    let mut rwork = vec![0.0f64; rwork_len];
    let mut info = 0i32;
    let mut tmp = Rcomplex::default();
    let f = lib()?.zheev;
    // SAFETY: workspace query with lwork = -1; buffers validated above.
    unsafe {
        f(
            &jobv,
            &b'L',
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            values.as_mut_ptr(),
            &mut tmp,
            &-1,
            rwork.as_mut_ptr(),
            &mut info,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp.r as i32).max(1);
    let mut work = vec![Rcomplex::default(); lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &jobv,
            &b'L',
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            values.as_mut_ptr(),
            work.as_mut_ptr(),
            &lwork,
            rwork.as_mut_ptr(),
            &mut info,
            1,
            1,
        );
    }
    Ok(info)
}

pub fn zgeev(
    jobvr: u8,
    n: usize,
    a: &mut [Rcomplex],
    w: &mut [Rcomplex],
    vr: Option<&mut [Rcomplex]>,
) -> Result<i32, &'static str> {
    let jobvr = jobvr.to_ascii_uppercase();
    let n_i = to_i32(n)?;
    let nn = checked_mul(n, n)?;
    assert!(a.len() >= nn && w.len() >= n);
    let vrp = match (jobvr, vr) {
        (b'V', Some(buf)) => {
            assert!(buf.len() >= nn);
            buf.as_mut_ptr()
        }
        (b'N', _) => std::ptr::null_mut(),
        _ => return Err("invalid LAPACK zgeev job or missing eigenvector buffer"),
    };
    if a[..nn].iter().any(|z| !z.r.is_finite() || !z.i.is_finite()) {
        let has_nan = a[..nn].iter().any(|z| z.r.is_nan() || z.i.is_nan());
        let would_fail = if has_nan {
            gebal_would_xerbla(
                n,
                |i, j| {
                    let z = a[i + j * n];
                    z.r == 0.0 && z.i == 0.0
                },
                |i, j| {
                    let z = a[i + j * n];
                    z.r.is_nan() || z.i.is_nan()
                },
            )
        } else {
            // ANRM == Inf: ZLASCL scales finite entries to 0 and Inf to NaN.
            gebal_would_xerbla(
                n,
                |i, j| {
                    let z = a[i + j * n];
                    z.r.is_finite() && z.i.is_finite()
                },
                |i, j| {
                    let z = a[i + j * n];
                    !z.r.is_finite() || !z.i.is_finite()
                },
            )
        };
        if would_fail {
            return Err("BLAS/LAPACK routine 'ZGEBAL' gave error code -3");
        }
    }
    let mut rwork = vec![0.0f64; checked_mul(2, n)?.max(1)];
    let mut info = 0i32;
    let mut tmp = Rcomplex::default();
    let f = lib()?.zgeev;
    // SAFETY: workspace query with lwork = -1; job and buffers validated above.
    unsafe {
        f(
            &b'N',
            &jobvr,
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            w.as_mut_ptr(),
            std::ptr::null_mut(),
            &n_i,
            vrp,
            &n_i,
            &mut tmp,
            &-1,
            rwork.as_mut_ptr(),
            &mut info,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp.r as i32).max(1);
    let mut work = vec![Rcomplex::default(); lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &b'N',
            &jobvr,
            &n_i,
            a.as_mut_ptr(),
            &n_i,
            w.as_mut_ptr(),
            std::ptr::null_mut(),
            &n_i,
            vrp,
            &n_i,
            work.as_mut_ptr(),
            &lwork,
            rwork.as_mut_ptr(),
            &mut info,
            1,
            1,
        );
    }
    Ok(info)
}

pub fn zgesdd(
    jobz: u8,
    n: usize,
    p: usize,
    a: &mut [Rcomplex],
    s: &mut [f64],
    u: &mut [Rcomplex],
    ldu: usize,
    vt: &mut [Rcomplex],
    ldvt: usize,
) -> Result<i32, &'static str> {
    let jobz = jobz.to_ascii_uppercase();
    let (n_i, p_i, ldu_i, ldvt_i) = (to_i32(n)?, to_i32(p)?, to_i32(ldu)?, to_i32(ldvt)?);
    let mn0 = n.min(p);
    let mn1 = n.max(p);
    let (u_need, vt_need) = svd_buf_requirements(jobz, n, p, ldu, ldvt)?;
    assert!(a.len() >= checked_mul(n, p)? && s.len() >= mn0 && u.len() >= u_need && vt.len() >= vt_need);
    let mut iwork = vec![0i32; checked_mul(8, mn0)?.max(1)];
    let lrwork = if jobz != b'N' {
        let f1 = checked_mul(5, mn1)?.checked_add(7).ok_or("LAPACK workspace overflow")?;
        let f2 = checked_mul(2, mn1)?
            .checked_add(checked_mul(2, mn0)?)
            .and_then(|v| v.checked_add(1))
            .ok_or("LAPACK workspace overflow")?;
        checked_mul(f1.max(f2), mn0)?.max(1)
    } else {
        checked_mul(7, mn0)?.max(1)
    };
    let mut rwork = vec![0.0f64; lrwork];
    let mut info = 0i32;
    let mut tmp = Rcomplex::default();
    let f = lib()?.zgesdd;
    // SAFETY: `a`, `s`, `u`, `vt` sizes validated above for `jobz`; workspace query first.
    unsafe {
        f(
            &jobz,
            &n_i,
            &p_i,
            a.as_mut_ptr(),
            &n_i,
            s.as_mut_ptr(),
            u.as_mut_ptr(),
            &ldu_i,
            vt.as_mut_ptr(),
            &ldvt_i,
            &mut tmp,
            &-1,
            rwork.as_mut_ptr(),
            iwork.as_mut_ptr(),
            &mut info,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp.r as i32).max(1);
    let mut work = vec![Rcomplex::default(); lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &jobz,
            &n_i,
            &p_i,
            a.as_mut_ptr(),
            &n_i,
            s.as_mut_ptr(),
            u.as_mut_ptr(),
            &ldu_i,
            vt.as_mut_ptr(),
            &ldvt_i,
            work.as_mut_ptr(),
            &lwork,
            rwork.as_mut_ptr(),
            iwork.as_mut_ptr(),
            &mut info,
            1,
        );
    }
    Ok(info)
}

pub fn zgeqp3(
    m: usize,
    n: usize,
    a: &mut [Rcomplex],
    jpvt: &mut [i32],
    tau: &mut [Rcomplex],
) -> Result<i32, &'static str> {
    let (m_i, n_i) = (to_i32(m)?, to_i32(n)?);
    assert!(a.len() >= checked_mul(m, n)? && jpvt.len() >= n && tau.len() >= m.min(n));
    let mut rwork = vec![0.0f64; checked_mul(2, n)?.max(1)];
    let mut info = 0i32;
    let mut tmp = Rcomplex::default();
    let f = lib()?.zgeqp3;
    // SAFETY: buffers validated above; workspace query first.
    unsafe {
        f(
            &m_i,
            &n_i,
            a.as_mut_ptr(),
            &m_i,
            jpvt.as_mut_ptr(),
            tau.as_mut_ptr(),
            &mut tmp,
            &-1,
            rwork.as_mut_ptr(),
            &mut info,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp.r as i32).max(1);
    let mut work = vec![Rcomplex::default(); lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &m_i,
            &n_i,
            a.as_mut_ptr(),
            &m_i,
            jpvt.as_mut_ptr(),
            tau.as_mut_ptr(),
            work.as_mut_ptr(),
            &lwork,
            rwork.as_mut_ptr(),
            &mut info,
        );
    }
    Ok(info)
}

pub fn zunmqr_left(
    trans: u8,
    m: usize,
    n: usize,
    k: usize,
    a: &[Rcomplex],
    tau: &[Rcomplex],
    c: &mut [Rcomplex],
) -> Result<i32, &'static str> {
    let trans = trans.to_ascii_uppercase();
    if !matches!(trans, b'N' | b'C') {
        return Err("invalid LAPACK zunmqr trans");
    }
    let (m_i, n_i, k_i) = (to_i32(m)?, to_i32(n)?, to_i32(k)?);
    assert!(a.len() >= checked_mul(m, k)? && tau.len() >= k && c.len() >= checked_mul(m, n)?);
    let mut info = 0i32;
    let mut tmp = Rcomplex::default();
    let f = lib()?.zunmqr;
    // SAFETY: buffers validated above; workspace query first.
    unsafe {
        f(
            &b'L',
            &trans,
            &m_i,
            &n_i,
            &k_i,
            a.as_ptr(),
            &m_i,
            tau.as_ptr(),
            c.as_mut_ptr(),
            &m_i,
            &mut tmp,
            &-1,
            &mut info,
            1,
            1,
        );
    }
    if info != 0 {
        return Ok(info);
    }
    let lwork = (tmp.r as i32).max(1);
    let mut work = vec![Rcomplex::default(); lwork as usize];
    // SAFETY: workspace allocated to the size returned by the query.
    unsafe {
        f(
            &b'L',
            &trans,
            &m_i,
            &n_i,
            &k_i,
            a.as_ptr(),
            &m_i,
            tau.as_ptr(),
            c.as_mut_ptr(),
            &m_i,
            work.as_mut_ptr(),
            &lwork,
            &mut info,
            1,
            1,
        );
    }
    Ok(info)
}

pub fn ztrtrs_upper(
    k: usize,
    nrhs: usize,
    a: &[Rcomplex],
    lda: usize,
    b: &mut [Rcomplex],
    ldb: usize,
) -> Result<i32, &'static str> {
    let (k_i, nrhs_i, lda_i, ldb_i) = (to_i32(k)?, to_i32(nrhs)?, to_i32(lda)?, to_i32(ldb)?);
    assert!(k <= lda && k <= ldb);
    assert!(a.len() >= checked_mul(lda, k)? && b.len() >= checked_mul(ldb, nrhs)?);
    let mut info = 0i32;
    let f = lib()?.ztrtrs;
    // SAFETY: `a` holds at least `lda * k`, `b` holds at least `ldb * nrhs`.
    unsafe {
        f(&b'U', &b'N', &b'N', &k_i, &nrhs_i, a.as_ptr(), &lda_i, b.as_mut_ptr(), &ldb_i, &mut info, 1, 1, 1);
    }
    Ok(info)
}

#[cfg(all(test, not(any(miri, robigo_no_c))))]
mod tests {
    use super::{open_lapack, open_lapack_in};

    #[test]
    fn a_named_library_that_does_not_load_is_an_error_not_the_systems() {
        let missing = std::ffi::OsString::from("/nonexistent/robigo/liblapack.so.3");
        assert_eq!(open_lapack(Some(missing), None).err(), Some("LAPACK routines cannot be loaded from ROBIGO_LAPACK"));
        let nul = std::ffi::OsString::from("lib\0lapack");
        assert_eq!(open_lapack(Some(nul), None).err(), Some("ROBIGO_LAPACK contains a NUL byte"));
    }

    #[test]
    fn an_empty_name_is_the_system_library() {
        // (where the system has one: the system's own error otherwise)
        let named = open_lapack(Some(std::ffi::OsString::new()), None);
        let system = open_lapack(None, None);
        assert_eq!(named.is_ok(), system.is_ok());
        assert_eq!(named.err(), system.err());
    }

    #[test]
    fn falls_back_to_r_home_bundled_lib_rlapack_when_system_absent() {
        // With no system candidates, a missing R_HOME/lib/libRlapack.so fails cleanly.
        let missing_home = std::ffi::OsString::from("/nonexistent/robigo/rhome");
        assert_eq!(open_lapack_in(None, Some(missing_home), &[]).err(), Some("LAPACK routines cannot be loaded"));
        let probe = [
            "/lib/x86_64-linux-gnu/libm.so.6",
            "/lib/aarch64-linux-gnu/libm.so.6",
            "/lib64/libm.so.6",
            "/usr/lib/libm.so.6",
            "/usr/lib/libz.dylib",
        ]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists());
        #[cfg(unix)]
        if let Some(probe) = probe {
            let dir = std::env::temp_dir().join(format!("robigo-lapack-fallback-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("lib")).unwrap();
            std::os::unix::fs::symlink(probe, dir.join(super::BUNDLED_LAPACK_REL)).unwrap();
            let res = open_lapack_in(None, Some(dir.as_os_str().to_os_string()), &[]);
            let _ = std::fs::remove_dir_all(&dir);
            assert!(res.is_ok(), "expected R_HOME/{} fallback to succeed: {res:?}", super::BUNDLED_LAPACK_REL);
        } else {
            eprintln!("SKIPPED bundled libRlapack dlopen check: no probe library found on host");
        }
        #[cfg(not(unix))]
        let _ = probe;
    }

    #[cfg(unix)]
    #[test]
    fn ensure_blas_lapack_global_exposes_dgemm_and_retries_after_miss() {
        let cached_blas = std::env::var_os("ROBIGO_RESEARCH_CACHE")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache/robigo-research")))
            .map(|c| c.join("rlapack"))
            .and_then(|dir| {
                let target_name = if cfg!(target_os = "macos") { "libRblas.dylib" } else { "libRblas.so" };
                std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
                    let p = entry.path().join(target_name);
                    p.exists().then_some(p)
                })
            });
        let probe = cached_blas.or_else(|| {
            [
                "/usr/lib/x86_64-linux-gnu/libblas.so.3",
                "/usr/lib/aarch64-linux-gnu/libblas.so.3",
                "/usr/lib64/libblas.so.3",
                "/usr/lib/libblas.so.3",
            ]
            .into_iter()
            .map(std::path::PathBuf::from)
            .find(|p| p.exists())
        });
        let Some(probe) = probe else {
            eprintln!("SKIPPED global BLAS dgemm_ check: no libRblas/libblas found on host");
            return;
        };

        // First call with a missing directory must not latch failure.
        let missing = std::path::Path::new("/nonexistent/robigo/rhome");
        super::ensure_blas_lapack_global(missing);

        struct RemoveDir<'a>(&'a std::path::Path);
        impl Drop for RemoveDir<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("robigo-blas-global-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let _cleanup = RemoveDir(&dir);
        std::os::unix::fs::symlink(&probe, dir.join(super::BUNDLED_BLAS_REL)).unwrap();

        super::ensure_blas_lapack_global(&dir);
        super::ensure_blas_lapack_global(&dir);
        // SAFETY: `RTLD_DEFAULT` is valid and `c"dgemm_"` is a NUL-terminated literal.
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"dgemm_".as_ptr()) };
        assert!(!sym.is_null(), "expected dgemm_ to be globally visible via RTLD_DEFAULT");
    }
}
