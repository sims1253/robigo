//! The observations themselves, unrecorded: what both a recording read
//! and a recomputation ([`crate::record::Entry::recompute`]) ask of the
//! system. Nothing here records, so a recomputation is no input of its
//! own.

#![allow(unsafe_code)]

//! Each observation is made where the platform has it: on unix (Linux and
//! macOS), on WebAssembly (wasm32-wasip1: no user ids, shared libraries,
//! account databases, `glob`, `uname` or child processes) and, for what a
//! recording or a comparison alone needs of glibc (its locale names, its
//! loaded objects, its link maps), on glibc Linux. A start records and
//! compares only there ([`crate::RECORDS`]); elsewhere those observations are
//! [`unrecorded`], which nothing reaches.

#[cfg(unix)]
use crate::record::FileKind;
use crate::record::{Owner, OwnerProbe, Probe, Stat, Test, names_digest};
#[cfg(unix)]
use std::ffi::CStr;
use std::ffi::{CString, OsStr};
#[cfg(unix)]
pub(crate) use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "wasi")]
pub(crate) use std::os::wasi::ffi::OsStrExt;

/// Byte-slice view of `OsStr` on Windows (`as_encoded_bytes()` WTF-8).
/// Note this differs from `std::os::unix::ffi::OsStrExt` (WTF-8 keeps unpaired
/// surrogates, which do not round-trip through `path_of`'s lossy UTF-8 decode)
/// and from `std::os::windows::ffi::OsStrExt` (`encode_wide`). Only used when
/// recording is active (never on Windows) or for `note_*`.
#[cfg(windows)]
pub(crate) trait OsStrExt {
    fn as_bytes(&self) -> &[u8];
}

#[cfg(windows)]
impl OsStrExt for OsStr {
    fn as_bytes(&self) -> &[u8] {
        self.as_encoded_bytes()
    }
}

/// Serializes `capture_received_env` against `set_var` / `remove_var` within
/// this crate (e.g. parallel unit tests that mutate the environment while
/// another test captures `environ`).
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Capture the process's received environment into a single flat byte buffer
/// plus `(name_start, name_end, val_start, val_end)` spans without allocating
/// per-variable `OsString`s.
///
/// Must only be invoked via `ReceivedEnv::capture` / `StartInputs::from_env*`
/// once at process startup, on the main thread, before any `set_var`/`remove_var`
/// or concurrent native `setenv`/`putenv` mutations.
pub(crate) fn capture_received_env() -> (Vec<u8>, Vec<(u32, u32, u32, u32)>) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut buf = Vec::with_capacity(2048);
    let mut spans = Vec::with_capacity(64);
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            static environ: *const *const libc::c_char;
        }
        // SAFETY: `capture_received_env` is called at startup before any
        // external env mutations, and `ENV_LOCK` serializes against `set_var`/`remove_var`.
        unsafe {
            let mut p = environ;
            if !p.is_null() {
                while !(*p).is_null() {
                    let s = CStr::from_ptr(*p).to_bytes();
                    if let Some(eq) = s.iter().position(|&b| b == b'=') {
                        debug_assert!(buf.len() <= u32::MAX as usize);
                        let ks = buf.len() as u32;
                        buf.extend_from_slice(&s[..eq]);
                        debug_assert!(buf.len() <= u32::MAX as usize);
                        let ke = buf.len() as u32;
                        buf.extend_from_slice(&s[eq + 1..]);
                        debug_assert!(buf.len() <= u32::MAX as usize);
                        let ve = buf.len() as u32;
                        spans.push((ks, ke, ke, ve));
                    }
                    p = p.add(1);
                }
            }
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        for (k, v) in std::env::vars_os() {
            let kb = k.as_bytes();
            let vb = v.as_bytes();
            debug_assert!(buf.len() <= u32::MAX as usize);
            let ks = buf.len() as u32;
            buf.extend_from_slice(kb);
            debug_assert!(buf.len() <= u32::MAX as usize);
            let ke = buf.len() as u32;
            buf.extend_from_slice(vb);
            debug_assert!(buf.len() <= u32::MAX as usize);
            let ve = buf.len() as u32;
            spans.push((ks, ke, ke, ve));
        }
    }
    (buf, spans)
}

/// An observation only a recording or a comparison makes, on a platform
/// where neither runs: [`crate::StartInputs::from_env`] turns neither on there, so
/// no call reaches this.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[track_caller]
pub(crate) fn unrecorded() -> ! {
    panic!("robigo: a start's inputs are recorded and compared only on glibc Linux")
}

/// Run `f` without letting any OS calls inside `f` overwrite the thread's
/// `errno` (used by post-call hooks like `note_fopen` whose C callers inspect
/// `errno` after a failure).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn preserving_errno<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: `__errno_location` returns a valid thread-local pointer.
    let saved = unsafe { *libc::__errno_location() };
    let r = f();
    // SAFETY: restoring the thread-local errno captured before `f`.
    unsafe { *libc::__errno_location() = saved };
    r
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn preserving_errno<T>(f: impl FnOnce() -> T) -> T {
    f()
}

#[cfg(not(windows))]
pub(crate) fn path_of(b: &[u8]) -> std::borrow::Cow<'_, std::path::Path> {
    std::borrow::Cow::Borrowed(std::path::Path::new(OsStr::from_bytes(b)))
}

#[cfg(windows)]
pub(crate) fn path_of(b: &[u8]) -> std::borrow::Cow<'_, std::path::Path> {
    match std::str::from_utf8(b) {
        Ok(s) => std::borrow::Cow::Borrowed(std::path::Path::new(s)),
        Err(_) => std::borrow::Cow::Owned(std::path::PathBuf::from(String::from_utf8_lossy(b).into_owned())),
    }
}

#[cfg(unix)]
/// A `Stat` of `std`'s metadata.
pub(crate) fn stat_of(m: &std::fs::Metadata) -> Stat {
    let t = m.file_type();
    let kind = if t.is_file() {
        FileKind::File
    } else if t.is_dir() {
        FileKind::Dir
    } else if t.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    };
    Stat {
        kind,
        mode: m.mode() & 0o7777,
        size: m.size(),
        mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        ino: m.ino(),
    }
}

#[cfg(unix)]
/// An [`Owner`] of `std`'s metadata, with the access time when `atime`.
pub(crate) fn owner_of(m: &std::fs::Metadata, atime: bool) -> Owner {
    Owner {
        stat: stat_of(m),
        ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
        uid: m.uid(),
        gid: m.gid(),
        atime_ns: atime.then(|| i128::from(m.atime()) * 1_000_000_000 + i128::from(m.atime_nsec())),
    }
}

#[cfg(unix)]
/// `stat` of a path, its [`Owner`].
pub(crate) fn owner(path: &[u8], atime: bool) -> OwnerProbe {
    std::fs::metadata(path_of(path).as_ref()).map(|m| owner_of(&m, atime)).map_err(|e| errno_of(&e))
}

/// `access(path, mode) == 0`; false for a path with a NUL byte.
#[cfg(not(windows))]
pub(crate) fn access(path: &[u8], mode: libc::c_int) -> bool {
    let Ok(c) = CString::new(path) else { return false };
    // SAFETY: a NUL-terminated path; access only reads it.
    unsafe { libc::access(c.as_ptr(), mode) == 0 }
}

/// Windows `_waccess(path, mode) == 0` (`mode`: 0=exists, 2=write, 4=read,
/// 6=read+write; like GNU R's Windows `winAccessW`, `X_OK` (1) always passes
/// for directories and checks `.exe`/`.com`/`.bat`/`.cmd` for regular files).
/// Uses `path_of(path)` so non-ASCII paths resolve identically to
/// `std::fs::metadata`.
#[cfg(windows)]
pub(crate) fn access(path: &[u8], mode: libc::c_int) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    unsafe extern "C" {
        fn _waccess(path: *const libc::wchar_t, mode: libc::c_int) -> libc::c_int;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileAttributesW(lp_file_name: *const libc::wchar_t) -> u32;
    }
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    if path.contains(&0) {
        return false;
    }
    let mut wide: Vec<libc::wchar_t> = path_of(path).as_os_str().encode_wide().collect();
    wide.push(0);
    // Map POSIX bits (X_OK=1, W_OK=2, R_OK=4) to CRT `_waccess` bits (0, 2, 4, 6).
    let win_mode = mode & 6;
    // SAFETY: `wide` is a NUL-terminated UTF-16 path; `_waccess` only reads it.
    if unsafe { _waccess(wide.as_ptr(), win_mode) } != 0 {
        return false;
    }
    // R: gnuwin32/extra.c:winAccessW — check directory-ness directly on the
    // already-built wide path via `GetFileAttributesW`: directories always
    // satisfy X_OK; regular files require an executable extension.
    if mode & 1 != 0 {
        // SAFETY: `wide` is a NUL-terminated UTF-16 path; `GetFileAttributesW` only reads it.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return true;
        }
        let name = path.rsplit(|&b| b == b'/' || b == b'\\').next().unwrap_or(path);
        let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
            return false;
        };
        let ext = &name[dot + 1..];
        return ext.eq_ignore_ascii_case(b"exe")
            || ext.eq_ignore_ascii_case(b"com")
            || ext.eq_ignore_ascii_case(b"bat")
            || ext.eq_ignore_ascii_case(b"cmd");
    }
    true
}

/// The answer to `t` about `path` now: what both a recording read and a
/// recomputation ask.
// R: sysutils.c:R_isWriteableDir (WriteableDir), R_FileExists (Exists)
pub(crate) fn test(t: Test, path: &[u8]) -> bool {
    let p = path_of(path);
    let p = p.as_ref();
    #[cfg(not(windows))]
    const W_OK: libc::c_int = libc::W_OK;
    #[cfg(windows)]
    const W_OK: libc::c_int = 2;
    match t {
        Test::Access(mode) => access(path, mode),
        Test::WriteableDir => std::fs::metadata(p).is_ok_and(|m| m.is_dir()) && access(path, W_OK),
        Test::Exists => std::fs::metadata(p).is_ok(),
        Test::IsFile => std::fs::metadata(p).is_ok_and(|m| m.is_file()),
        Test::IsDir => std::fs::metadata(p).is_ok_and(|m| m.is_dir()),
    }
}

/// An I/O error's `errno` (`EIO` when it has none).
pub(crate) fn errno_of(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

#[cfg(unix)]
/// `stat` (`follow`) or `lstat` of a path.
pub(crate) fn probe(path: &[u8], follow: bool) -> Probe {
    let p = path_of(path);
    let m = if follow { std::fs::metadata(p.as_ref()) } else { std::fs::symlink_metadata(p.as_ref()) };
    m.as_ref().map(stat_of).map_err(errno_of)
}

/// A directory's names, counted and digested.
pub(crate) fn listing(path: &[u8]) -> Result<(usize, u64), i32> {
    let rd = std::fs::read_dir(path_of(path).as_ref()).map_err(|e| errno_of(&e))?;
    let names = rd.filter_map(Result::ok).map(|e| e.file_name().as_bytes().to_vec()).collect();
    Ok(names_digest(names))
}

pub(crate) fn cwd() -> Option<Vec<u8>> {
    std::env::current_dir().ok().map(|p| p.into_os_string().into_encoded_bytes())
}

pub(crate) fn exe() -> Option<Vec<u8>> {
    std::env::current_exe().ok().map(|p| p.into_os_string().into_encoded_bytes())
}

pub(crate) fn realpath(path: &[u8]) -> Result<Vec<u8>, i32> {
    std::fs::canonicalize(path_of(path).as_ref())
        .map(|p| {
            #[allow(unused_mut)]
            let mut b = p.into_os_string().into_encoded_bytes();
            #[cfg(windows)]
            {
                // Strip Win32 verbatim prefixes (`\\?\UNC\server\share` ->
                // `\\server\share`; `\\?\X:\...` -> `X:\...`).
                if b.starts_with(b"\\\\?\\UNC\\") {
                    b.drain(2..8);
                } else if b.len() >= 6 && b.starts_with(b"\\\\?\\") && b[5] == b':' {
                    b.drain(..4);
                }
            }
            b
        })
        .map_err(|e| errno_of(&e))
}

pub(crate) fn readlink(path: &[u8]) -> Result<Vec<u8>, i32> {
    std::fs::read_link(path_of(path).as_ref())
        .map(|p| p.into_os_string().into_encoded_bytes())
        .map_err(|e| errno_of(&e))
}

pub(crate) fn isatty(fd: i32) -> bool {
    #[cfg(not(windows))]
    // SAFETY: isatty takes any integer and only asks the kernel about it.
    unsafe {
        libc::isatty(fd) == 1
    }
    #[cfg(windows)]
    {
        // UCRT `_isatty` invokes the invalid-parameter handler (aborting the
        // process by default) on closed or invalid fds, unlike POSIX `isatty`
        // which returns EBADF. Runtime callers only probe stdio fds `0..=2`,
        // so query via `std::io::IsTerminal` without CRT fd validation.
        use std::io::IsTerminal;
        match fd {
            0 => std::io::stdin().is_terminal(),
            1 => std::io::stdout().is_terminal(),
            2 => std::io::stderr().is_terminal(),
            _ => false,
        }
    }
}

#[cfg(unix)]
pub(crate) fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(unix)]
pub(crate) fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
pub(crate) fn gid() -> u32 {
    // SAFETY: getgid has no preconditions and cannot fail.
    unsafe { libc::getgid() }
}

#[cfg(unix)]
/// The supplementary group ids (`getgroups`), sorted, `,`-joined.
pub(crate) fn groups() -> Vec<u8> {
    // SAFETY: getgroups(0, NULL) only counts; then it fills at most `n`
    // ids into a buffer of `n`.
    let mut v = unsafe {
        let n = libc::getgroups(0, std::ptr::null_mut());
        if n < 0 {
            return b"?".to_vec();
        }
        let mut v = vec![0 as libc::gid_t; n as usize];
        let m = libc::getgroups(n, v.as_mut_ptr());
        if m < 0 {
            return b"?".to_vec();
        }
        v.truncate(m as usize);
        v
    };
    v.sort_unstable();
    v.dedup();
    v.iter().map(u32::to_string).collect::<Vec<_>>().join(",").into_bytes()
}

pub(crate) fn pid() -> u32 {
    #[cfg(target_os = "wasi")]
    {
        0
    }
    #[cfg(not(target_os = "wasi"))]
    {
        std::process::id()
    }
}

#[cfg(unix)]
/// The facts [`crate::record::Entry::Fact`] knows how to observe.
pub(crate) fn fact(key: &str) -> Option<Vec<u8>> {
    match key {
        "uid" => Some(uid().to_string().into_bytes()),
        "euid" => Some(euid().to_string().into_bytes()),
        "gid" => Some(gid().to_string().into_bytes()),
        "groups" => Some(groups()),
        k if k.starts_with("sysconf:") => {
            k["sysconf:".len()..].parse().ok().map(|n| sysconf(n).to_string().into_bytes())
        }
        "umask" => umask().map(|u| format!("{u:o}").into_bytes()),
        "uname" => Some(uname_fact(uname().as_ref())),
        "login" => Some(maybe(login_name().as_deref())),
        k if k.starts_with("pw-name:") => {
            let u = k["pw-name:".len()..].parse().ok()?;
            Some(maybe(passwd(Account::Uid(u), PwField::Name).as_deref()))
        }
        k if k.starts_with("pw-dir:") => {
            let u = k["pw-dir:".len()..].parse().ok()?;
            Some(maybe(passwd(Account::Uid(u), PwField::Dir).as_deref()))
        }
        k if k.starts_with("pw-dir-of:") => {
            Some(maybe(passwd(Account::Name(&k.as_bytes()["pw-dir-of:".len()..]), PwField::Dir).as_deref()))
        }
        k if k.starts_with("pw-name-of:") => {
            Some(maybe(passwd(Account::Name(&k.as_bytes()["pw-name-of:".len()..]), PwField::Name).as_deref()))
        }
        k if k.starts_with("gr-name:") => {
            let g = k["gr-name:".len()..].parse().ok()?;
            Some(maybe(group_name(g).as_deref()))
        }
        _ => None,
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The C library's locale categories that `newlocale` masks name, with
/// the variables `setlocale(category, "")` reads for them.
pub(crate) const CATEGORIES: [(libc::c_int, &str); 12] = [
    (libc::LC_CTYPE, "LC_CTYPE"),
    (libc::LC_NUMERIC, "LC_NUMERIC"),
    (libc::LC_TIME, "LC_TIME"),
    (libc::LC_COLLATE, "LC_COLLATE"),
    (libc::LC_MONETARY, "LC_MONETARY"),
    (libc::LC_MESSAGES, "LC_MESSAGES"),
    (libc::LC_PAPER, "LC_PAPER"),
    (libc::LC_NAME, "LC_NAME"),
    (libc::LC_ADDRESS, "LC_ADDRESS"),
    (libc::LC_TELEPHONE, "LC_TELEPHONE"),
    (libc::LC_MEASUREMENT, "LC_MEASUREMENT"),
    (libc::LC_IDENTIFICATION, "LC_IDENTIFICATION"),
];

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// glibc's `nl_item` encoding: `(category << 16) | index`.
const fn nl_item(cat: libc::c_int, idx: libc::c_int) -> libc::nl_item {
    ((cat << 16) | idx) as libc::nl_item
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// glibc's `_NL_LOCALE_NAME(category)`.
fn nl_locale_name(cat: libc::c_int) -> libc::nl_item {
    nl_item(cat, 0xffff)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The categories of a `newlocale` mask (glibc's `LC_x_MASK` is `1 << LC_x`).
pub(crate) fn mask_categories(mask: libc::c_int) -> impl Iterator<Item = (libc::c_int, &'static str)> {
    CATEGORIES.into_iter().filter(move |(c, _)| mask & (1 << c) != 0)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// Digest the `nl_langinfo_l` / `localeconv` values R code observes for `cat`
/// from `l`, so an in-place change to a locale definition is caught even if
/// the locale's name did not change.
///
/// # Safety
/// `l` is a live locale object.
unsafe fn cat_values_suffix(l: libc::locale_t, cat: libc::c_int, out: &mut Vec<u8>) {
    let feed_str = |item: libc::nl_item, h: &mut u64| {
        // SAFETY: `l` is live; nl_langinfo_l returns a NUL-terminated string or NULL.
        let p = unsafe { libc::nl_langinfo_l(item, l) };
        let b = if p.is_null() {
            b""
        } else {
            // SAFETY: `p` is non-null and points to a NUL-terminated string owned by `l`.
            unsafe { CStr::from_ptr(p).to_bytes() }
        };
        *h = crate::record::fnv(b, *h);
        *h = crate::record::fnv(b"\0", *h);
    };
    let feed_byte = |item: libc::nl_item, h: &mut u64| {
        // SAFETY: `l` is live; glibc stores single-byte lconv flags as a 1-byte pointer.
        let p = unsafe { libc::nl_langinfo_l(item, l) };
        let b = if p.is_null() {
            0xffu8
        } else {
            // SAFETY: `p` is non-null and points to a 1-byte flag stored in `l`.
            unsafe { *p as u8 }
        };
        *h = crate::record::fnv(&[b], *h);
    };
    match cat {
        libc::LC_CTYPE => {
            // SAFETY: `l` is live.
            let p = unsafe { libc::nl_langinfo_l(libc::CODESET, l) };
            if !p.is_null() {
                out.push(b'/');
                // SAFETY: `p` is non-null and points to a NUL-terminated codeset string owned by `l`.
                out.extend_from_slice(unsafe { CStr::from_ptr(p).to_bytes() });
            }
        }
        libc::LC_NUMERIC => {
            let mut h = crate::record::FNV_OFFSET;
            for idx in 0..=2 {
                feed_str(nl_item(libc::LC_NUMERIC, idx), &mut h);
            }
            out.extend_from_slice(format!("/{h:016x}").as_bytes());
        }
        libc::LC_MONETARY => {
            let mut h = crate::record::FNV_OFFSET;
            for idx in 0..=6 {
                feed_str(nl_item(libc::LC_MONETARY, idx), &mut h);
            }
            for idx in 7..=14 {
                feed_byte(nl_item(libc::LC_MONETARY, idx), &mut h);
            }
            out.extend_from_slice(format!("/{h:016x}").as_bytes());
        }
        libc::LC_TIME => {
            let mut h = crate::record::FNV_OFFSET;
            for item in [
                libc::D_T_FMT,
                libc::D_FMT,
                libc::T_FMT,
                libc::T_FMT_AMPM,
                libc::AM_STR,
                libc::PM_STR,
                libc::DAY_1,
                libc::DAY_2,
                libc::DAY_3,
                libc::DAY_4,
                libc::DAY_5,
                libc::DAY_6,
                libc::DAY_7,
                libc::ABDAY_1,
                libc::ABDAY_2,
                libc::ABDAY_3,
                libc::ABDAY_4,
                libc::ABDAY_5,
                libc::ABDAY_6,
                libc::ABDAY_7,
                libc::MON_1,
                libc::MON_2,
                libc::MON_3,
                libc::MON_4,
                libc::MON_5,
                libc::MON_6,
                libc::MON_7,
                libc::MON_8,
                libc::MON_9,
                libc::MON_10,
                libc::MON_11,
                libc::MON_12,
                libc::ABMON_1,
                libc::ABMON_2,
                libc::ABMON_3,
                libc::ABMON_4,
                libc::ABMON_5,
                libc::ABMON_6,
                libc::ABMON_7,
                libc::ABMON_8,
                libc::ABMON_9,
                libc::ABMON_10,
                libc::ABMON_11,
                libc::ABMON_12,
            ] {
                feed_str(item, &mut h);
            }
            out.extend_from_slice(format!("/{h:016x}").as_bytes());
        }
        _ => {}
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The names and observed `nl_langinfo`/`localeconv` summaries of a made
/// locale's categories in `mask`, `;`-joined.
///
/// # Safety
/// `l` is a live locale object.
pub(crate) unsafe fn names_of(l: libc::locale_t, mask: libc::c_int) -> Vec<u8> {
    let mut out = Vec::new();
    for (cat, _) in mask_categories(mask) {
        if !out.is_empty() {
            out.push(b';');
        }
        // SAFETY: the caller's contract; the string is copied at once.
        unsafe {
            let p = libc::nl_langinfo_l(nl_locale_name(cat), l);
            if !p.is_null() {
                out.extend_from_slice(CStr::from_ptr(p).to_bytes());
            }
            cat_values_suffix(l, cat, &mut out);
        }
    }
    out
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// `newlocale(mask, name)`, its category names; `None` when the C library
/// has no such locale. Nothing is kept.
pub(crate) fn locale_names(mask: libc::c_int, name: &[u8]) -> Option<Vec<u8>> {
    let n = CString::new(name).ok()?;
    // SAFETY: a new locale object from a NUL-terminated name and no base,
    // read and freed here.
    unsafe {
        let l = libc::newlocale(mask, n.as_ptr(), std::ptr::null_mut());
        if l.is_null() {
            return None;
        }
        let r = names_of(l, mask);
        libc::freelocale(l);
        Some(r)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// [`locale_names`] of each category of `mask` made from the name
/// `name_for` gives it, `;`-joined as one `newlocale` of them all would
/// give them; `None` when one has no locale.
pub(crate) fn locale_names_with(mask: libc::c_int, name_for: impl Fn(&str) -> Vec<u8>) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for (cat, var) in mask_categories(mask) {
        let n = locale_names(1 << cat, &name_for(var))?;
        if !out.is_empty() {
            out.push(b';');
        }
        out.extend_from_slice(&n);
    }
    Some(out)
}

#[cfg(unix)]
/// `newlocale(mask, name, NULL)` as the C library has it.
pub(crate) fn newlocale(mask: libc::c_int, name: &CStr) -> libc::locale_t {
    // SAFETY: a new locale object from a NUL-terminated name and no base;
    // its owner frees it.
    unsafe { libc::newlocale(mask, name.as_ptr(), std::ptr::null_mut()) }
}

#[cfg(unix)]
/// Where `addr` is: the file of the loaded object whose mapping holds it
/// (`dladdr`), or `None` for memory no object maps (the C heap, a stack).
pub(crate) fn object_of(addr: usize) -> Option<Vec<u8>> {
    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: dladdr only reads the dynamic linker's tables and writes the
    // info it is given; any address may be asked about.
    unsafe {
        if libc::dladdr(addr as *const libc::c_void, info.as_mut_ptr()) == 0 {
            return None;
        }
        let info = info.assume_init();
        if info.dli_fname.is_null() {
            return Some(Vec::new());
        }
        Some(CStr::from_ptr(info.dli_fname).to_bytes().to_vec())
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The files of the shared objects the dynamic linker has loaded (not the
/// executable, not the vDSO).
pub(crate) fn loaded_objects() -> Vec<Vec<u8>> {
    unsafe extern "C" fn each(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the dynamic linker passes a valid info for the call, and
        // `data` is the Vec `loaded_objects` passed, alive through it.
        unsafe {
            let out = &mut *(data as *mut Vec<Vec<u8>>);
            let name = (*info).dlpi_name;
            if !name.is_null() {
                let b = CStr::from_ptr(name).to_bytes();
                if b.first() == Some(&b'/') {
                    out.push(b.to_vec());
                }
            }
        }
        0
    }
    let mut out: Vec<Vec<u8>> = Vec::new();
    // SAFETY: the callback only reads each info and pushes to `out`,
    // which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(each), &mut out as *mut Vec<Vec<u8>> as *mut libc::c_void) };
    out
}

/// The process's file mode creation mask, from `/proc/self/status`
/// (`Umask:`), which reads it without changing it; `None` when the kernel
/// does not say.
pub(crate) fn umask() -> Option<u32> {
    #[cfg(not(windows))]
    {
        let bytes = std::fs::read("/proc/self/status").ok()?;
        bytes.split(|&b| b == b'\n').find_map(|line| {
            let rest = line.strip_prefix(b"Umask:")?;
            u32::from_str_radix(std::str::from_utf8(rest).ok()?.trim(), 8).ok()
        })
    }
    #[cfg(windows)]
    {
        None
    }
}

pub(crate) fn sysconf(name: libc::c_int) -> libc::c_long {
    #[cfg(not(windows))]
    // SAFETY: sysconf takes any name and only answers (-1 for an unknown one).
    unsafe {
        libc::sysconf(name)
    }
    #[cfg(windows)]
    {
        let _ = name;
        -1
    }
}

#[cfg(unix)]
/// `dlopen(name, flags)`.
pub(crate) fn dlopen(name: &CStr, flags: libc::c_int) -> *mut libc::c_void {
    // SAFETY: a NUL-terminated name; loading runs the object's constructors,
    // which is what the caller asks for.
    unsafe { libc::dlopen(name.as_ptr(), flags) }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The file of a loaded object's handle, empty when the dynamic linker
/// does not say. glibc's handle is the object's `struct link_map`, whose
/// second field is its file's name.
pub(crate) fn handle_path(h: *mut libc::c_void) -> Vec<u8> {
    if h.is_null() {
        return Vec::new();
    }
    // SAFETY: `h` is a live handle dlopen returned, which glibc makes the
    // object's link map; the dynamic linker keeps its name while the
    // object is loaded, and it is copied at once.
    unsafe {
        let lm = h as *const LinkMap;
        if (*lm).l_name.is_null() {
            return Vec::new();
        }
        CStr::from_ptr((*lm).l_name).to_bytes().to_vec()
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// The head of glibc's `struct link_map` (link.h): the fields up to the name.
#[repr(C)]
#[allow(dead_code)] // (l_addr is read by no one: it places l_name)
struct LinkMap {
    l_addr: usize,
    l_name: *const libc::c_char,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
/// What `dlopen(name, RTLD_LAZY)` finds now: the file, or `None`. The
/// object is closed again (its constructors and destructors run, as at any
/// load).
pub(crate) fn dlopen_found(name: &[u8]) -> Option<Vec<u8>> {
    let n = CString::new(name).ok()?;
    let h = dlopen(&n, libc::RTLD_LAZY | libc::RTLD_LOCAL);
    if h.is_null() {
        return None;
    }
    let p = handle_path(h);
    // SAFETY: the handle this function opened, closed once.
    unsafe { libc::dlclose(h) };
    Some(p)
}

// ---- the host and the account databases ---------------------------------

#[cfg(unix)]
/// `uname(&name)`'s `sysname`, `release`, `version`, `nodename` and
/// `machine` (sys-unix.c's `do_sysinfo` order), `None` when it fails.
pub(crate) fn uname() -> Option<[Vec<u8>; 5]> {
    // SAFETY: a zeroed utsname is a valid out-argument; uname writes
    // NUL-terminated strings into its arrays.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut u) == -1 {
            return None;
        }
        let s = |f: &[libc::c_char]| CStr::from_ptr(f.as_ptr()).to_bytes().to_vec();
        Some([s(&u.sysname), s(&u.release), s(&u.version), s(&u.nodename), s(&u.machine)])
    }
}

#[cfg(unix)]
// (POSIX's, in glibc's libc; the libc crate does not declare it)
unsafe extern "C" {
    fn getlogin_r(name: *mut libc::c_char, size: libc::size_t) -> libc::c_int;
}

#[cfg(unix)]
/// A reentrant lookup that fills `buf` and says `ERANGE` while it is too
/// small: called again with the buffer doubled, as glibc's own
/// non-reentrant wrappers do.
fn grown<T>(mut f: impl FnMut(&mut [libc::c_char]) -> Result<T, libc::c_int>) -> Option<T> {
    let mut buf = vec![0 as libc::c_char; 16384];
    loop {
        match f(&mut buf) {
            Ok(v) => return Some(v),
            Err(libc::ERANGE) => {
                let n = buf.len().checked_mul(2)?;
                buf.resize(n, 0);
            }
            Err(_) => return None,
        }
    }
}

#[cfg(unix)]
/// The name of the user logged in on the process's controlling terminal
/// (`getlogin_r`), `None` when there is none.
pub(crate) fn login_name() -> Option<Vec<u8>> {
    grown(|buf| {
        // SAFETY: getlogin_r writes at most `buf.len()` bytes, NUL included.
        let rc = unsafe { getlogin_r(buf.as_mut_ptr(), buf.len()) };
        if rc != 0 {
            return Err(rc);
        }
        // SAFETY: on success `buf` holds a NUL-terminated name.
        Ok(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_bytes().to_vec())
    })
}

#[cfg(unix)]
/// Which password database entry: the process's user's, a uid's or a
/// user name's.
#[derive(Clone, Copy, Debug)]
pub enum Account<'a> {
    Uid(u32),
    Name(&'a [u8]),
}

#[cfg(unix)]
/// A field of a password database entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PwField {
    Name,
    Dir,
}

#[cfg(unix)]
/// `getpwuid_r`/`getpwnam_r`'s `field` of `who`, `None` when there is no
/// such entry.
pub(crate) fn passwd(who: Account<'_>, field: PwField) -> Option<Vec<u8>> {
    let name = match who {
        Account::Name(n) => Some(CString::new(n).ok()?),
        Account::Uid(_) => None,
    };
    grown(|buf| {
        // SAFETY: a zeroed passwd is a valid out-argument; the lookups write
        // it and `result`, whose strings point into `buf`, alive for the
        // read below; `name` is NUL-terminated.
        unsafe {
            let mut pw: libc::passwd = std::mem::zeroed();
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = match (&name, who) {
                (Some(n), _) => libc::getpwnam_r(n.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut result),
                (None, Account::Uid(u)) => libc::getpwuid_r(u, &mut pw, buf.as_mut_ptr(), buf.len(), &mut result),
                (None, Account::Name(_)) => unreachable!(),
            };
            let p = match field {
                PwField::Name => pw.pw_name,
                PwField::Dir => pw.pw_dir,
            };
            if rc != 0 {
                return Err(rc);
            }
            if result.is_null() || p.is_null() {
                return Err(libc::ENOENT);
            }
            Ok(CStr::from_ptr(p).to_bytes().to_vec())
        }
    })
}

#[cfg(unix)]
/// `getgrgid_r`'s group name of `gid`, `None` when there is no such entry.
pub(crate) fn group_name(gid: u32) -> Option<Vec<u8>> {
    grown(|buf| {
        // SAFETY: a zeroed group is a valid out-argument; getgrgid_r writes
        // it and `result`, whose strings point into `buf`, alive for the
        // read below.
        unsafe {
            let mut gr: libc::group = std::mem::zeroed();
            let mut result: *mut libc::group = std::ptr::null_mut();
            let rc = libc::getgrgid_r(gid, &mut gr, buf.as_mut_ptr(), buf.len(), &mut result);
            if rc != 0 {
                return Err(rc);
            }
            if result.is_null() || gr.gr_name.is_null() {
                return Err(libc::ENOENT);
            }
            Ok(CStr::from_ptr(gr.gr_name).to_bytes().to_vec())
        }
    })
}

#[cfg(unix)]
/// A lookup's value as a fact records it: `=VALUE`, or `-` for none.
pub(crate) fn maybe(v: Option<&[u8]>) -> Vec<u8> {
    match v {
        Some(v) => [b"=".as_slice(), v].concat(),
        None => b"-".to_vec(),
    }
}

#[cfg(unix)]
/// `uname`'s five fields as one fact, separated by newlines.
pub(crate) fn uname_fact(u: Option<&[Vec<u8>; 5]>) -> Vec<u8> {
    maybe(u.map(|u| u.join(&b'\n')).as_deref())
}

#[cfg(unix)]
/// The paths of `buf`'s matches from `from` on (`gl_pathv`, `gl_offs` 0).
///
/// # Safety
/// `buf` is what `glob` filled in (or zeroed: no matches).
pub(crate) unsafe fn glob_paths(buf: &libc::glob_t, from: usize) -> Vec<Vec<u8>> {
    if buf.gl_pathv.is_null() {
        return Vec::new();
    }
    (from..buf.gl_pathc)
        // SAFETY: gl_pathv holds gl_pathc NUL-terminated strings, alive
        // until globfree (the caller's contract).
        .map(|i| unsafe { CStr::from_ptr(*buf.gl_pathv.add(i)) }.to_bytes().to_vec())
        .collect()
}

#[cfg(unix)]
/// `glob(pattern, flags)` into a buffer of its own: its matches' count and
/// digest, or the error it returned (no match is no error).
pub(crate) fn glob_matches(pattern: &[u8], flags: libc::c_int) -> Result<(usize, u64), i32> {
    let pat = CString::new(pattern).map_err(|_| libc::EINVAL)?;
    // SAFETY: a zeroed glob_t is what glob's first call (no GLOB_APPEND)
    // overwrites; `pat` is NUL-terminated; no error callback; the buffer
    // is read, then freed once.
    unsafe {
        let mut buf: libc::glob_t = std::mem::zeroed();
        let rc = libc::glob(pat.as_ptr(), flags & !libc::GLOB_APPEND, None, &mut buf);
        let r = match rc {
            0 | libc::GLOB_NOMATCH => Ok(names_digest(glob_paths(&buf, 0))),
            e => Err(e),
        };
        libc::globfree(&mut buf);
        r
    }
}

#[cfg(unix)]
/// `/bin/sh -c cmd` as `system()` runs it (`sh` its argv[0], the given
/// environment, nothing inherited but stdin from /dev/null here), unstarted.
pub(crate) fn shell(cmd: &[u8]) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new("/bin/sh");
    c.arg0("sh").arg("-c").arg(OsStr::from_bytes(cmd));
    c
}

#[cfg(unix)]
/// `system(cmd, intern)` run again for a comparison, in `env`: its status
/// (`intern`: the exit code, else the code or the raw wait status) and,
/// when `intern`, its output's length and digest. A command that cannot
/// be run has status 127, as `system()` reports it.
pub(crate) fn run_command(cmd: &[u8], intern: bool, env: &[(Vec<u8>, Vec<u8>)]) -> (i32, (usize, u64)) {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    let mut c = shell(cmd);
    c.env_clear()
        .envs(env.iter().map(|(n, v)| (OsStr::from_bytes(n), OsStr::from_bytes(v))))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(if intern { Stdio::piped() } else { Stdio::null() });
    match c.output() {
        // (killed by a signal is not a success: keep the raw wait status,
        // as the non-intern branch does)
        Ok(o) if intern => {
            (o.status.code().unwrap_or_else(|| o.status.into_raw()), crate::record::bytes_digest(&o.stdout))
        }
        Ok(o) => (o.status.code().unwrap_or_else(|| o.status.into_raw()), (0, 0)),
        Err(_) => (127, (0, 0)),
    }
}

// ---- what a platform without them has in their place --------------------

/// See the glibc [`loaded_objects`].
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn loaded_objects() -> Vec<Vec<u8>> {
    unrecorded()
}

/// See the glibc [`locale_names`] (whose category names are glibc's
/// `_NL_LOCALE_NAME`).
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn locale_names(_mask: libc::c_int, _name: &[u8]) -> Option<Vec<u8>> {
    unrecorded()
}

/// See the glibc [`locale_names_with`].
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn locale_names_with(_mask: libc::c_int, _name_for: impl Fn(&str) -> Vec<u8>) -> Option<Vec<u8>> {
    unrecorded()
}

/// See the glibc [`dlopen_found`] (which reads glibc's link map).
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn dlopen_found(_name: &[u8]) -> Option<Vec<u8>> {
    unrecorded()
}

/// See the glibc [`handle_path`].
#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
pub(crate) fn handle_path(_h: *mut libc::c_void) -> Vec<u8> {
    unrecorded()
}

/// See the glibc [`mask_categories`] (whose masks are glibc's).
#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
pub(crate) fn mask_categories(_mask: libc::c_int) -> std::iter::Empty<(libc::c_int, &'static str)> {
    unrecorded()
}

/// See the glibc [`names_of`].
///
/// # Safety
/// None: it reads nothing.
#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
pub(crate) unsafe fn names_of(_l: libc::locale_t, _mask: libc::c_int) -> Vec<u8> {
    unrecorded()
}

/// See the unix [`stat_of`]: WASI and Windows do not record starts.
#[cfg(not(unix))]
pub(crate) fn stat_of(_m: &std::fs::Metadata) -> Stat {
    unrecorded()
}

/// See the unix [`owner_of`].
#[cfg(not(unix))]
pub(crate) fn owner_of(_m: &std::fs::Metadata, _atime: bool) -> Owner {
    unrecorded()
}

/// See the unix [`owner`].
#[cfg(not(unix))]
pub(crate) fn owner(_path: &[u8], _atime: bool) -> OwnerProbe {
    unrecorded()
}

/// See the unix [`probe`].
#[cfg(not(unix))]
pub(crate) fn probe(_path: &[u8], _follow: bool) -> Probe {
    unrecorded()
}

/// See the unix [`fact`].
#[cfg(not(unix))]
pub(crate) fn fact(_key: &str) -> Option<Vec<u8>> {
    unrecorded()
}

/// See the unix [`object_of`].
#[cfg(not(unix))]
pub(crate) fn object_of(_addr: usize) -> Option<Vec<u8>> {
    unrecorded()
}

/// See the unix [`glob_matches`].
#[cfg(not(unix))]
pub(crate) fn glob_matches(_pattern: &[u8], _flags: libc::c_int) -> Result<(usize, u64), i32> {
    unrecorded()
}

/// See the unix [`run_command`].
#[cfg(not(unix))]
pub(crate) fn run_command(_cmd: &[u8], _intern: bool, _env: &[(Vec<u8>, Vec<u8>)]) -> (i32, (usize, u64)) {
    unrecorded()
}
