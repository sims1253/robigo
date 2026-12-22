//! The C library behind safe functions, for builtins that GNU R implements
//! with it (robigo-rtbuiltins forbids `unsafe`): the clock and broken-down
//! time (`time`, `localtime_r`, `gmtime_r`, which datetime.c calls on Linux),
//! `wcstod` (Rstrptime.h's `%OS`), the password database's home
//! directories (sys-unix.c's `R_ExpandFileName_unix`), `uname`, the login
//! and user names (sys-unix.c's `Sys.info`), `glob` (sysutils.c's
//! `Sys.glob`), libintl's default
//! message directory (errors.c's `bindtextdomain`) and `MB_CUR_MAX`
//! (platform.c's `R_check_locale`). None of them changes the process. The
//! time and number functions read the environment's `TZ` and the C library's
//! locale, which robigo never sets (the isolate's locale is its own,
//! `Locale`); the password lookups read the password database; the message
//! directory is asked of libintl's binding table for a domain no one binds.
//!
//! Like the rest of robigo-rt (version.rs's `platform()`), this module is for
//! Linux with glibc, the one C library robigo-rt builds and is tested on (the
//! macOS lanes build robigo-cli only): `bindtextdomain` is glibc's libc's
//! (on macOS it is libintl's) and `__ctype_get_mb_cur_max` is what glibc's
//! `MB_CUR_MAX` expands to. A port to another C library starts here.
//!
//! The one exception is the process environment (`setenv`, `unsetenv`:
//! sysutils.c's `Sys.setenv`, `Sys.unsetenv`), which is the process's, not an
//! isolate's, in robigo as in GNU R. See [`EnvWriter::set`] for how its readers
//! on other threads are kept safe ([`ENV`], and glibc 2.41 or later,
//! [`MIN_GLIBC`], or a single isolate).

#![allow(unsafe_code)]

// On WASI the libc crate's module and what it leaves out of wasi-libc.
#[cfg(target_os = "wasi")]
#[path = "clib/wasi_libc.rs"]
mod libc;

// On Windows the Win32/CRT backend (no POSIX emulation library required).
#[cfg(target_os = "windows")]
#[path = "clib/win.rs"]
mod win;

/// Target OS Platform Abstraction Layer (`linux_glibc`, `apple_darwin`,
/// `windows_gnu`, `windows_msvc`, `wasm_wasi`; #1274).
#[path = "clib/os_pal.rs"]
pub mod os_pal;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "wasi")]
use std::os::wasi::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use win::OsStrExt;

/// Borrow the underlying OS byte slice of an `OsStr` (raw bytes on Unix/WASI,
/// WTF-8 encoded bytes on Windows).
#[inline]
pub fn os_bytes(s: &std::ffi::OsStr) -> &[u8] {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStrExt::as_bytes(s)
    }
    #[cfg(target_os = "wasi")]
    {
        std::os::wasi::ffi::OsStrExt::as_bytes(s)
    }
    #[cfg(target_os = "windows")]
    {
        s.as_encoded_bytes()
    }
}

/// Convert OS/R path bytes into an `OsStr` (zero-copy on Unix/WASI and for
/// UTF-8 on Windows).
#[inline]
pub fn os_from_bytes(b: &[u8]) -> std::borrow::Cow<'_, std::ffi::OsStr> {
    #[cfg(unix)]
    {
        std::borrow::Cow::Borrowed(std::os::unix::ffi::OsStrExt::from_bytes(b))
    }
    #[cfg(target_os = "wasi")]
    {
        std::borrow::Cow::Borrowed(std::os::wasi::ffi::OsStrExt::from_bytes(b))
    }
    #[cfg(target_os = "windows")]
    {
        match std::str::from_utf8(b) {
            Ok(s) => std::borrow::Cow::Borrowed(std::ffi::OsStr::new(s)),
            Err(_) => std::borrow::Cow::Owned(std::ffi::OsString::from(String::from_utf8_lossy(b).into_owned())),
        }
    }
}

/// Convert OS/R path bytes into a `Path` (zero-copy on Unix/WASI and for
/// UTF-8 on Windows).
#[inline]
pub fn path_from_bytes(b: &[u8]) -> std::borrow::Cow<'_, std::path::Path> {
    match os_from_bytes(b) {
        std::borrow::Cow::Borrowed(s) => std::borrow::Cow::Borrowed(std::path::Path::new(s)),
        std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(std::path::PathBuf::from(s)),
    }
}

/// C's `struct tm` as GNU R reads it (with glibc's `tm_gmtoff` and
/// `tm_zone`, `HAVE_TM_GMTOFF` and `HAVE_TM_ZONE`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tm {
    pub sec: i32,
    pub min: i32,
    pub hour: i32,
    pub mday: i32,
    pub mon: i32,
    pub year: i32,
    pub wday: i32,
    pub yday: i32,
    pub isdst: i32,
    pub gmtoff: i64,
}

#[cfg(not(target_os = "windows"))]
impl Tm {
    /// The C `struct tm` (no `tm_zone`).
    fn to_c(&self) -> libc::tm {
        // SAFETY: a zeroed tm is valid (tm_zone a null pointer).
        let mut t: libc::tm = unsafe { std::mem::zeroed() };
        t.tm_sec = self.sec;
        t.tm_min = self.min;
        t.tm_hour = self.hour;
        t.tm_mday = self.mday;
        t.tm_mon = self.mon;
        t.tm_year = self.year;
        t.tm_wday = self.wday;
        t.tm_yday = self.yday;
        t.tm_isdst = self.isdst;
        set_gmtoff(&mut t, self.gmtoff);
        t
    }

    fn from_c(t: &libc::tm) -> Tm {
        Tm {
            sec: t.tm_sec,
            min: t.tm_min,
            hour: t.tm_hour,
            mday: t.tm_mday,
            mon: t.tm_mon,
            year: t.tm_year,
            wday: t.tm_wday,
            yday: t.tm_yday,
            isdst: t.tm_isdst,
            gmtoff: gmtoff(t),
        }
    }
}

/// `tm_gmtoff` (wasi-libc's `__tm_gmtoff`, an `int`: offsets fit).
#[cfg(not(target_os = "windows"))]
fn gmtoff(t: &libc::tm) -> i64 {
    #[cfg(not(target_os = "wasi"))]
    return t.tm_gmtoff;
    #[cfg(target_os = "wasi")]
    return t.__tm_gmtoff as i64;
}

#[cfg(not(target_os = "windows"))]
fn set_gmtoff(t: &mut libc::tm, off: i64) {
    #[cfg(not(target_os = "wasi"))]
    {
        t.tm_gmtoff = off;
    }
    #[cfg(target_os = "wasi")]
    {
        t.__tm_gmtoff = off as libc::c_int;
    }
}

/// `tm_zone` set (wasi-libc's `__tm_zone`; Darwin's `tm_zone` is `*mut c_char`).
#[cfg(not(target_os = "windows"))]
fn set_zone(t: &mut libc::tm, zone: *const libc::c_char) {
    #[cfg(target_vendor = "apple")]
    {
        t.tm_zone = zone.cast_mut();
    }
    #[cfg(all(not(target_os = "wasi"), not(target_vendor = "apple")))]
    {
        t.tm_zone = zone;
    }
    #[cfg(target_os = "wasi")]
    {
        t.__tm_zone = zone;
    }
}

/// `time(NULL)`, a volatile input of `why` (robigo-inputs).
#[track_caller]
pub fn time_now(why: robigo_inputs::Why) -> i64 {
    robigo_inputs::unix_time(why)
}

/// `localtime_r(&t, &tm)`: `None` when the C library fails (a year that
/// does not fit).
pub fn localtime(t: i64) -> Option<Tm> {
    // localtime_r reads the zone glibc last loaded and writes tzname, so
    // under ENV exclusive, in the process's zone: no other thread's session
    // between its set and its reset
    in_process_zone(tz_lock, || {
        robigo_inputs::note_time_zone();
        // (wasi-libc converts in UTC whatever TZ says; TZ read under ENV,
        // as every read of it is)
        #[cfg(target_os = "wasi")]
        if !wasi_zone_is_utc(robigo_inputs::var_os("TZ").as_deref().map(|v| v.as_bytes())) {
            return None;
        }
        #[cfg(target_os = "windows")]
        {
            win::localtime_raw(t)
        }
        #[cfg(not(target_os = "windows"))]
        {
            #[allow(clippy::disallowed_methods)] // inputs: the zone is recorded by note_time_zone above
            // SAFETY: a zeroed tm is a valid out-argument; localtime_r writes it
            // and tzname, and reads the time zone glibc loaded (no tzset, write
            // or other conversion of robigo's meanwhile: ENV held exclusive).
            let r = unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                if libc::localtime_r(&t, &mut tm).is_null() { None } else { Some(Tm::from_c(&tm)) }
            };
            r
        }
    })
}

/// `gmtime_r(&t, &tm)`: `None` when the C library fails.
///
/// Under [`ENV`] shared. glibc's `__tz_convert(t, 0, tp)` (time/tzset.c,
/// 2.41 to 2.44) runs `tzset_internal(0)`, which returns at once once glibc
/// has read a zone (the first time it reads `TZ` through `getenv`, a reader's
/// call, and writes `tzname` and its rules under its own `tzset_lock`), then
/// `__tzfile_compute(t, 0, ...)`, which writes no `tzname` but reads the
/// loaded zone's leap seconds (a `right/` zone's). So it runs beside other
/// readers, never beside a `tzset` or a local conversion (those hold ENV
/// exclusive), and in the process's zone (no other thread's session, which
/// may have loaded a `right/` zone).
pub fn gmtime(t: i64) -> Option<Tm> {
    in_process_zone(env_read, || {
        robigo_inputs::note_time_zone();
        #[cfg(target_os = "windows")]
        {
            win::gmtime_raw(t)
        }
        #[cfg(not(target_os = "windows"))]
        // SAFETY: a zeroed tm is a valid out-argument; gmtime_r writes it and
        // reads glibc's zone state, which no thread of robigo's writes
        // meanwhile (tzset and local conversions hold ENV exclusive).
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::gmtime_r(&t, &mut tm).is_null() { None } else { Some(Tm::from_c(&tm)) }
        }
    })
}

/// `newlocale(mask, name, NULL)` through `robigo-inputs` on Unix and through
/// `wasi_libc::newlocale` on WASI (no start records on WASI).
#[cfg(not(target_os = "windows"))]
fn newlocale_base(mask: libc::c_int, name: &std::ffi::CStr) -> libc::locale_t {
    #[cfg(target_os = "wasi")]
    {
        #[allow(clippy::disallowed_methods)] // inputs: WASI uses wasi_libc::newlocale; no start records on WASI
        // SAFETY: `name` is a valid NUL-terminated C string and the base locale is null.
        unsafe {
            libc::newlocale(mask, name.as_ptr(), std::ptr::null_mut())
        }
    }
    #[cfg(not(target_os = "wasi"))]
    {
        robigo_inputs::newlocale(mask, name)
    }
}

#[cfg(all(not(target_os = "windows"), target_vendor = "apple"))]
type RawWctype = u32;
#[cfg(all(not(target_os = "windows"), not(target_vendor = "apple")))]
type RawWctype = libc::c_ulong;
#[cfg(all(not(target_os = "windows"), target_vendor = "apple"))]
type RawWint = libc::c_int;
#[cfg(all(not(target_os = "windows"), not(target_vendor = "apple")))]
type RawWint = libc::c_uint;

#[cfg(not(target_os = "windows"))]
unsafe extern "C" {
    #[cfg(not(target_os = "wasi"))]
    fn wcstod_l(nptr: *const libc::wchar_t, endptr: *mut *mut libc::wchar_t, loc: libc::locale_t) -> f64;
    fn wctype_l(property: *const libc::c_char, loc: libc::locale_t) -> RawWctype;
    fn iswctype_l(wc: RawWint, desc: RawWctype, loc: libc::locale_t) -> libc::c_int;
    /// What glibc's and musl's `MB_CUR_MAX` macro calls: the most bytes of
    /// a character in the calling thread's `LC_CTYPE`.
    #[cfg(not(target_vendor = "apple"))]
    fn __ctype_get_mb_cur_max() -> libc::size_t;
    /// POSIX.1-2008 / `<xlocale.h>` `nl_langinfo_l`, not bound in the `libc`
    /// crate on Apple targets.
    #[cfg(target_vendor = "apple")]
    fn nl_langinfo_l(item: libc::nl_item, loc: libc::locale_t) -> *mut libc::c_char;
}

/// Call `nl_langinfo_l(item, loc)` portably across Linux/WASI (`libc`) and
/// Darwin (`extern "C"`).
///
/// # Safety
/// `loc` must be a live `libc::locale_t`.
#[cfg(not(target_os = "windows"))]
unsafe fn raw_nl_langinfo_l(item: libc::nl_item, loc: libc::locale_t) -> *const libc::c_char {
    #[cfg(target_vendor = "apple")]
    // SAFETY: caller guarantees `loc` is live.
    unsafe {
        nl_langinfo_l(item, loc).cast_const()
    }
    #[cfg(not(target_vendor = "apple"))]
    // SAFETY: caller guarantees `loc` is live.
    unsafe {
        libc::nl_langinfo_l(item, loc)
    }
}

/// The calling thread's `errno` pointer (`__error` on Darwin,
/// `__errno_location` on glibc and wasi-libc).
#[cfg(not(target_os = "windows"))]
#[inline]
unsafe fn errno_ptr() -> *mut libc::c_int {
    #[cfg(target_vendor = "apple")]
    // SAFETY: Darwin's thread-local errno pointer.
    unsafe {
        libc::__error()
    }
    #[cfg(not(target_vendor = "apple"))]
    // SAFETY: glibc/wasi-libc's thread-local errno pointer.
    unsafe {
        libc::__errno_location()
    }
}

/// The C library's `C.UTF-8` locale (`C.utf8` in older glibc; `"UTF-8"` /
/// `"en_US.UTF-8"` on macOS where `C.UTF-8` does not exist), made once
/// for the process (an object, not the process's locale, which robigo never
/// sets): GNU R's `LC_CTYPE` in the oracle's environment, with
/// `LC_NUMERIC` "C" (the base), as GNU R always has it. `None` if the C
/// library has neither.
#[cfg(not(target_os = "windows"))]
fn c_utf8() -> Option<libc::locale_t> {
    static LOC: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // (under robigo-heap's FORK: a fork mid-initialization would leave the
    // child waiting)
    let l = *robigo_heap::once_excluding_fork(&LOC, || {
        // newlocale reads LOCPATH through getenv
        let _env = env_read();
        #[cfg(target_vendor = "apple")]
        let candidates = [c"C.UTF-8", c"C.utf8", c"UTF-8", c"en_US.UTF-8"];
        #[cfg(not(target_vendor = "apple"))]
        let candidates = [c"C.UTF-8", c"C.utf8"];
        for name in candidates {
            // (never freed: kept for the process, read only)
            let l = newlocale_base(libc::LC_CTYPE_MASK, name);
            if !l.is_null() {
                return l as usize;
            }
        }
        0
    });
    (l != 0).then_some(l as libc::locale_t)
}

/// The C library's `C` locale (`LC_CTYPE`), made once for the process, as
/// [`c_utf8`]'s.
#[cfg(not(target_os = "windows"))]
fn c_locale() -> Option<libc::locale_t> {
    static LOC: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // (under robigo-heap's FORK: a fork mid-initialization would leave the
    // child waiting)
    let l = *robigo_heap::once_excluding_fork(&LOC, || {
        // (newlocale reads LOCPATH through getenv)
        let _env = env_read();
        let l = newlocale_base(libc::LC_CTYPE_MASK, c"C");
        l as usize
    });
    (l != 0).then_some(l as libc::locale_t)
}

/// `MB_CUR_MAX` in the C library's `C.UTF-8` (`utf8`) or `C` locale, the
/// two `LC_CTYPE`s robigo models (`Locale`). The C library answers for the
/// calling thread's locale, so the object is made this thread's (`uselocale`)
/// for the read only. `None` when the C library has no such locale (or under
/// Miri, which has no C library).
// R: platform.c:R_check_locale (MB_CUR_MAX)
pub fn mb_cur_max(utf8: bool) -> Option<usize> {
    #[cfg(target_os = "windows")]
    {
        return win::mb_cur_max(utf8);
    }
    #[cfg(not(target_os = "windows"))]
    {
        if cfg!(miri) {
            return None;
        }
        let loc = if utf8 { c_utf8()? } else { c_locale()? };
        #[cfg(target_vendor = "apple")]
        {
            // SAFETY: `loc` is a live, process-lifetime `locale_t`.
            unsafe { macos_mb_cur_max_l(loc) }
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            let _this = ThreadLocale::switch(loc)?;
            // SAFETY: no arguments; it reads the calling thread's locale, `loc`
            // until `_this` drops.
            Some(unsafe { __ctype_get_mb_cur_max() })
        }
    }
}

/// The calling thread's locale switched to a locale object (`uselocale`)
/// until the guard drops, which puts back the one it replaced.
#[cfg(not(target_os = "windows"))]
struct ThreadLocale(libc::locale_t);

#[cfg(not(target_os = "windows"))]
impl ThreadLocale {
    /// `None` when the C library refuses the switch (nothing changed).
    fn switch(loc: libc::locale_t) -> Option<ThreadLocale> {
        // SAFETY: `loc` is a live locale object (made once, never freed);
        // uselocale returns the thread's locale it replaces, null on error.
        let old = unsafe { libc::uselocale(loc) };
        (!old.is_null()).then_some(ThreadLocale(old))
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for ThreadLocale {
    fn drop(&mut self) {
        // SAFETY: the locale uselocale returned, live while it is any
        // thread's (LC_GLOBAL_LOCALE or one of this module's).
        unsafe { libc::uselocale(self.0) };
    }
}

#[cfg(unix)]
/// `wcstod(s, &end)` in a UTF-8 locale (white space as `iswspace` reads it
/// there; `.` the decimal point) of the wide characters `s` (a NUL is
/// appended): the number and how many of `s` it read. `None` when the C
/// library has no C.UTF-8 locale: the result never depends on the
/// process's locale.
pub fn wcstod_of(s: &[u32]) -> Option<(f64, usize)> {
    let loc = c_utf8()?;
    let mut buf: Vec<libc::wchar_t> = Vec::with_capacity(s.len() + 1);
    buf.extend(s.iter().map(|&c| c as libc::wchar_t));
    buf.push(0);
    let mut end: *mut libc::wchar_t = std::ptr::null_mut();
    // SAFETY: a NUL-terminated wide string, alive for the call; `end` is set
    // to a position inside it; `loc` is a live locale object.
    let v = unsafe { wcstod_l(buf.as_ptr(), &mut end, loc) };
    // SAFETY: `end` points into `buf` (at its start when nothing was read).
    let used = unsafe { end.offset_from(buf.as_ptr()) } as usize;
    Some((v, used.min(s.len())))
}

#[cfg(target_os = "windows")]
pub fn wcstod_of(s: &[u32]) -> Option<(f64, usize)> {
    win::wcstod_of(s)
}

#[cfg(unix)]
/// The home directory in the password database of `user` (`getpwnam`), or
/// of the process's user (`getpwuid(getuid())`) for `None`; `None` when
/// there is no such entry. (The reentrant lookups, with the buffer grown
/// while they say `ERANGE`, as glibc's `getpwnam` does; recorded by
/// robigo-inputs, which a later start recomputes.)
pub fn passwd_home(user: Option<&[u8]>) -> Option<Vec<u8>> {
    let who = match user {
        Some(u) => robigo_inputs::Account::Name(u),
        None => robigo_inputs::Account::Uid(robigo_inputs::uid()),
    };
    // (the name service's modules may read the environment)
    let _env = env_read();
    robigo_inputs::passwd(who, robigo_inputs::PwField::Dir)
}

#[cfg(target_os = "windows")]
pub fn passwd_home(user: Option<&[u8]>) -> Option<Vec<u8>> {
    win::passwd_home(user)
}

#[cfg(unix)]
/// The user name of `uid` in the password database (`getpwuid(uid)->
/// pw_name`), `None` when there is no such entry.
pub fn passwd_name(uid: u32) -> Option<Vec<u8>> {
    let _env = env_read();
    robigo_inputs::passwd(robigo_inputs::Account::Uid(uid), robigo_inputs::PwField::Name)
}

#[cfg(target_os = "windows")]
pub fn passwd_name(uid: u32) -> Option<Vec<u8>> {
    win::passwd_name(uid)
}

#[cfg(unix)]
/// The group name of `gid` in the group database (`getgrgid(gid)->
/// gr_name`), `None` when there is no such entry.
pub fn group_name(gid: u32) -> Option<Vec<u8>> {
    let _env = env_read();
    robigo_inputs::group_name(gid)
}

#[cfg(target_os = "windows")]
pub fn group_name(gid: u32) -> Option<Vec<u8>> {
    win::group_name(gid)
}

/// `uname(&name)`'s `sysname`, `release`, `version`, `nodename` and
/// `machine` (sys-unix.c's `do_sysinfo` order), `None` when it fails.
pub fn uname() -> Option<[Vec<u8>; 5]> {
    #[cfg(unix)]
    {
        robigo_inputs::uname()
    }
    #[cfg(target_os = "windows")]
    {
        win::uname()
    }
    // (wasi-libc's, which the libc crate does not bind; no start records
    // on WASI: robigo_inputs::RECORDS)
    #[cfg(target_os = "wasi")]
    // SAFETY: a zeroed utsname is a valid out-argument; uname writes
    // NUL-terminated strings into its arrays.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut u) == -1 {
            return None;
        }
        let s = |f: &[libc::c_char]| std::ffi::CStr::from_ptr(f.as_ptr()).to_bytes().to_vec();
        Some([s(&u.sysname), s(&u.release), s(&u.version), s(&u.nodename), s(&u.machine)])
    }
}

#[cfg(unix)]
/// The name of the user logged in on the process's controlling terminal
/// (`getlogin()`, here its reentrant `getlogin_r`, which glibc's `getlogin`
/// calls), `None` when there is none.
pub fn login_name() -> Option<Vec<u8>> {
    // (glibc looks the login uid up in the password database, whose name
    // service modules may read the environment)
    let _env = env_read();
    robigo_inputs::login_name()
}

#[cfg(target_os = "windows")]
pub fn login_name() -> Option<Vec<u8>> {
    win::login_name()
}

/// What ended [`wait_readable_or`]'s wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// `pending` said there is an interrupt to take.
    Interrupt,
    /// The file has input to read (or its end, or an error).
    Input,
}

#[cfg(unix)]
/// Wait until `fd` has input (or its end, or an error) to read, as
/// `R_checkActivityEx` waits with `select` on the console, unless `pending`
/// says there is an interrupt to take ([`Ready`]). `pending` runs with
/// SIGINT blocked, and `ppoll` unblocks it only for the wait itself. So a
/// SIGINT that arrives after the last check ends the wait (`EINTR`, then
/// `pending` again) and is not left until the next input. (GNU R's handler
/// jumps out of the `select`; ours only notes the signal, so no gap may
/// separate the check from the wait.) An error blocking SIGINT is returned
/// before anything waits, the thread's mask unchanged.
pub fn wait_readable_or(fd: i32, mut pending: impl FnMut() -> bool) -> std::io::Result<Ready> {
    // SAFETY: sigset_t is plain data (an array of words), for which all
    // zeroes is a valid value; sigemptyset then makes `int` the empty set.
    let mut int: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: plain data as above; the zeroes are only a placeholder, which
    // a successful pthread_sigmask below overwrites with the thread's mask.
    let mut old: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: valid sigset_t pointers; SIGINT is a valid signal number.
    let rc = unsafe {
        libc::sigemptyset(&mut int);
        libc::sigaddset(&mut int, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &int, &mut old)
    };
    if rc != 0 {
        // (pthread_sigmask returns the error number; `old` is not the
        // thread's mask, so no restore is armed)
        return Err(std::io::Error::from_raw_os_error(rc));
    }
    // (the mask comes back on every way out, a panic in `pending` included)
    struct Restore(libc::sigset_t);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the mask pthread_sigmask returned above.
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
        }
    }
    let _restore = Restore(old);
    loop {
        if pending() {
            return Ok(Ready::Interrupt);
        }
        #[cfg(target_vendor = "apple")]
        let r = {
            if fd < 0 || (fd as usize) >= libc::FD_SETSIZE as usize {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            }
            // SAFETY: `fd_set` is plain data; `FD_ZERO` and `FD_SET` initialize it for
            // the validated `0 <= fd < FD_SETSIZE`; `pselect` atomically unblocks SIGINT
            // with `&old` for the wait.
            unsafe {
                let mut rfds: libc::fd_set = std::mem::zeroed();
                libc::FD_ZERO(&mut rfds);
                libc::FD_SET(fd, &mut rfds);
                libc::pselect(fd + 1, &mut rfds, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(), &old)
            }
        };
        #[cfg(not(target_vendor = "apple"))]
        let r = {
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd, its count 1, no timeout, and the mask
            // from before the block (SIGINT open unless the caller blocked it).
            unsafe { libc::ppoll(&mut p, 1, std::ptr::null(), &old) }
        };
        if r >= 0 {
            return Ok(Ready::Input);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(target_os = "windows")]
pub fn wait_readable_or(fd: i32, pending: impl FnMut() -> bool) -> std::io::Result<Ready> {
    win::wait_readable_or(fd, pending)
}

/// `read(fd, buf, buf.len())`: the bytes read (0 at the end), or the
/// error (`Interrupted` for a signal, which the caller may retry).
pub fn read_fd(fd: i32, buf: &mut [u8]) -> std::io::Result<usize> {
    #[cfg(target_os = "windows")]
    {
        return win::read_fd(fd, buf);
    }
    #[cfg(not(target_os = "windows"))]
    {
        // SAFETY: `buf` is valid for `buf.len()` bytes of writes.
        let r = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r as usize) }
    }
}

#[cfg(unix)]
/// The process's real user id (`getuid()`), recorded.
pub fn uid() -> u32 {
    robigo_inputs::uid()
}

#[cfg(target_os = "windows")]
pub fn uid() -> u32 {
    win::uid()
}

#[cfg(unix)]
/// The process's effective user id (`geteuid()`), recorded.
pub fn euid() -> u32 {
    robigo_inputs::euid()
}

#[cfg(target_os = "windows")]
pub fn euid() -> u32 {
    win::euid()
}

/// What `glob(3)` returned for one pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobRes {
    /// 0, or `GLOB_NOMATCH`
    Ok,
    /// `GLOB_ABORTED`: a read error
    Aborted,
    /// `GLOB_NOSPACE`: out of memory
    NoSpace,
}

/// A `glob_t` that patterns are matched into, one `glob(3)` call each
/// (`GLOB_APPEND` after the first), as sysutils.c's `do_glob` does; freed
/// (`globfree`) on drop. No flag here expands `~` (`GLOB_TILDE`), so glob
/// reads no password database; its `fnmatch` reads the environment
/// (`POSIXLY_CORRECT`, for a bracket expression).
#[cfg(not(target_os = "windows"))]
pub struct Glob {
    buf: libc::glob_t,
    initialized: bool,
}

#[cfg(target_os = "windows")]
pub struct Glob(win::WinGlob);

impl Default for Glob {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
impl Glob {
    pub fn new() -> Glob {
        Glob(win::WinGlob::new())
    }
    pub fn append(&mut self, pattern: &[u8], mark: bool) -> GlobRes {
        self.0.append(pattern, mark)
    }
    pub fn append_nocheck(&mut self, pattern: &[u8]) -> GlobRes {
        self.0.append_nocheck(pattern)
    }
    pub fn paths(&self) -> Vec<Vec<u8>> {
        self.0.paths()
    }
}

#[cfg(not(target_os = "windows"))]
impl Glob {
    pub fn new() -> Glob {
        // SAFETY: a zeroed glob_t (null gl_pathv, counts 0) is the value
        // glob's first call (no GLOB_APPEND) overwrites.
        Glob { buf: unsafe { std::mem::zeroed() }, initialized: false }
    }

    /// Match `pattern` (`GLOB_MARK`: a `/` after each directory, for
    /// `mark`), appending to the earlier matches.
    pub fn append(&mut self, pattern: &[u8], mark: bool) -> GlobRes {
        self.append_flags(pattern, if mark { libc::GLOB_MARK } else { 0 })
    }

    /// Match `pattern` with `GLOB_NOCHECK` (for `unlink(..., expand = TRUE)`:
    /// an unmatched pattern is kept as-is).
    pub fn append_nocheck(&mut self, pattern: &[u8]) -> GlobRes {
        self.append_flags(pattern, libc::GLOB_NOCHECK)
    }

    fn append_flags(&mut self, pattern: &[u8], extra: libc::c_int) -> GlobRes {
        // a pattern with a NUL in it is C's pattern up to the NUL
        let end = pattern.iter().position(|&b| b == 0).unwrap_or(pattern.len());
        let pat = std::ffi::CString::new(&pattern[..end]).expect("no NUL before end");
        let flags = extra | if self.initialized { libc::GLOB_APPEND } else { 0 };
        let res = {
            // (fnmatch reads POSIXLY_CORRECT)
            let _env = env_read();
            #[cfg(target_os = "wasi")]
            // SAFETY: `buf` is zeroed or what earlier calls left
            // (GLOB_APPEND then), freed in Drop; no start records on WASI.
            unsafe {
                libc::glob(pat.as_ptr(), flags, None, &mut self.buf)
            }
            #[cfg(not(target_os = "wasi"))]
            // SAFETY: `buf` is zeroed or what earlier calls left
            // (GLOB_APPEND then), freed in Drop.
            unsafe {
                robigo_inputs::glob(&pat, flags, &mut self.buf)
            }
        };
        self.initialized = true;
        match res {
            libc::GLOB_ABORTED => GlobRes::Aborted,
            libc::GLOB_NOSPACE => GlobRes::NoSpace,
            _ => GlobRes::Ok,
        }
    }

    /// The matches so far, in glob's order (`gl_pathv`).
    pub fn paths(&self) -> Vec<Vec<u8>> {
        if !self.initialized || self.buf.gl_pathv.is_null() {
            return Vec::new();
        }
        (0..self.buf.gl_pathc)
            .map(|i| {
                // SAFETY: gl_pathv holds gl_pathc NUL-terminated strings
                // (after gl_offs, 0 here), alive until globfree.
                unsafe { std::ffi::CStr::from_ptr(*self.buf.gl_pathv.add(i)) }.to_bytes().to_vec()
            })
            .collect()
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for Glob {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: `buf` is what glob filled in.
            unsafe { libc::globfree(&mut self.buf) };
        }
    }
}

/// Serializes the non-procfs `umask(0); umask(um)` fallback and `umask_set`
/// so two concurrent callers can never leave the process umask at 0.
#[cfg(unix)]
static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(unix)]
/// The process's file mode creation mask, read from `/proc/self/status`
/// (`Umask:`, parsed as raw bytes so non-UTF-8 process names cannot fail)
/// without mutating the process mask; falls back to `umask(0); umask(um)`
/// under `UMASK_LOCK` if `/proc/self/status` is unavailable or omits `Umask:`.
pub fn umask_get() -> u32 {
    if let Some(um) = robigo_inputs::umask() {
        return um;
    }
    let _g = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: umask has no preconditions.
    let um = unsafe { libc::umask(0) };
    // SAFETY: as above.
    unsafe { libc::umask(um) };
    um as u32
}

#[cfg(unix)]
/// Set the process's file mode creation mask (`umask(mode)`), returning the
/// previous mask.
// R: platform.c:do_sysumask
pub fn umask_set(mode: u32) -> u32 {
    let _g = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: umask has no preconditions and cannot fail.
    unsafe { libc::umask(mode as libc::mode_t) as u32 }
}

/// `access(path, modemask)` for R's `file.access(names, mode)` (`mode` is a
/// bitmask of 1=X_OK, 2=W_OK, 4=R_OK; 0=F_OK): returns 0 on success, -1 on
/// failure or if `path` contains a NUL byte.
// R: platform.c:do_fileaccess
pub fn access(path: &[u8], mode: i32) -> i32 {
    #[cfg(not(target_os = "windows"))]
    let mask = {
        let mut mask = libc::F_OK;
        if mode & 1 != 0 {
            mask |= libc::X_OK;
        }
        if mode & 2 != 0 {
            mask |= libc::W_OK;
        }
        if mode & 4 != 0 {
            mask |= libc::R_OK;
        }
        mask
    };
    #[cfg(target_os = "windows")]
    let mask = mode & 7;
    // (recorded as the answer R code sees)
    if robigo_inputs::access(path, mask) { 0 } else { -1 }
}

/// POSIX `EINVAL`, for callers of [`readlink`] (not a symbolic link).
pub const EINVAL: i32 = libc::EINVAL;

/// POSIX `ENOSYS` (function not implemented), for OS facilities absent on a
/// target (e.g., `system()` / `pipe()` on WASI).
pub const ENOSYS: i32 = libc::ENOSYS;

/// `readlink(path, buf, max_len)`: returns `Ok(bytes)` (length `max_len`
/// signals possible truncation, as in GNU R's `do_readlink`), or `Err(errno)`
/// on failure (`EINVAL` when `path` is not a symlink).
// R: platform.c:do_readlink
pub fn readlink(path: &[u8], max_len: usize) -> Result<Vec<u8>, i32> {
    #[cfg(target_os = "windows")]
    {
        return win::readlink(path, max_len);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let Ok(cpath) = std::ffi::CString::new(path) else { return Err(libc::ENOENT) };
        let mut buf = vec![0u8; max_len];
        #[allow(clippy::disallowed_methods)] // inputs: recorded by note_entry below
        // SAFETY: `cpath` is NUL-terminated; `buf` is valid for `max_len` bytes of writes.
        let res = unsafe { libc::readlink(cpath.as_ptr(), buf.as_mut_ptr().cast(), max_len) };
        let r = if res < 0 {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT))
        } else {
            buf.truncate(res as usize);
            Ok(buf)
        };
        if robigo_inputs::recording() {
            robigo_inputs::note_entry(robigo_inputs::Entry::Readlink { path: path.to_vec(), result: r.clone() });
        }
        r
    }
}

/// Create a symbolic link at `to` pointing to `from`.
// R: platform.c:do_filesymlink
pub fn symlink(from: &[u8], to: &[u8]) -> std::io::Result<()> {
    let res = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(path_from_bytes(from).as_ref(), path_from_bytes(to).as_ref())
        }
        #[cfg(windows)]
        {
            let fp_from = path_from_bytes(from);
            let fp_to = path_from_bytes(to);
            if robigo_inputs::is_dir(fp_from.as_ref()) {
                std::os::windows::fs::symlink_dir(fp_from.as_ref(), fp_to.as_ref())
            } else {
                std::os::windows::fs::symlink_file(fp_from.as_ref(), fp_to.as_ref())
            }
        }
        #[cfg(target_os = "wasi")]
        {
            let cfrom = std::ffi::CString::new(from).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            let cto = std::ffi::CString::new(to).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            // SAFETY: `cfrom` and `cto` are valid NUL-terminated C strings.
            if unsafe { libc::symlink(cfrom.as_ptr(), cto.as_ptr()) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        }
        #[cfg(not(any(unix, windows, target_os = "wasi")))]
        {
            let _ = (from, to);
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "symlinks not supported"))
        }
    };
    if res.is_ok() {
        robigo_inputs::note_path_written(path_from_bytes(to).as_ref());
    }
    res
}

/// Create a hard link at `to` pointing to `from`.
// R: platform.c:do_filelink
pub fn hard_link(from: &[u8], to: &[u8]) -> std::io::Result<()> {
    let res = std::fs::hard_link(path_from_bytes(from).as_ref(), path_from_bytes(to).as_ref());
    if res.is_ok() {
        robigo_inputs::note_path_written(path_from_bytes(to).as_ref());
    }
    res
}

/// `utimensat(AT_FDCWD, path, times, 0)` setting both atime and mtime to
/// `(sec, nsec)`: returns `true` on success.
// R: platform.c:do_setFileTime, copyFileTime
pub fn utimensat(path: &[u8], sec: i64, nsec: i64) -> bool {
    #[cfg(target_os = "windows")]
    {
        return win::utimensat(path, sec, nsec);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let Ok(cpath) = std::ffi::CString::new(path) else { return false };
        let ts = libc::timespec { tv_sec: sec as libc::time_t, tv_nsec: nsec as libc::c_long };
        let times = [ts, ts];
        // SAFETY: `cpath` is NUL-terminated; `times` is a valid 2-element timespec array.
        unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0) == 0 }
    }
}

/// POSIX signals for `system(..., timeout = ...)` (`unix/sys-unix.c`).
#[cfg(unix)]
pub const SIGINT: i32 = libc::SIGINT;
#[cfg(unix)]
pub const SIGTERM: i32 = libc::SIGTERM;
#[cfg(unix)]
pub const SIGKILL: i32 = libc::SIGKILL;

#[cfg(unix)]
/// Send `sig` (plus `SIGCONT` when `sig != SIGKILL`) to `pid` and its process
/// group `-pid`, matching `unix/sys-unix.c:timeout_handler`.
// R: unix/sys-unix.c:timeout_handler
pub fn signal_pg(pid: i32, sig: i32) {
    if pid > 0 {
        // SAFETY: signaling a live child and its process group has no memory-safety preconditions.
        unsafe {
            libc::kill(pid, sig);
            libc::kill(-pid, sig);
            if sig != libc::SIGKILL {
                libc::kill(pid, libc::SIGCONT);
                libc::kill(-pid, libc::SIGCONT);
            }
        }
    }
}

/// Set or clear `O_NONBLOCK` on an open file descriptor.
#[cfg(not(target_os = "windows"))]
pub fn set_nonblocking(fd: std::os::fd::BorrowedFd<'_>, nonblocking: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let raw = fd.as_raw_fd();
    // SAFETY: `fd` is a live borrowed descriptor; `F_GETFL`/`F_SETFL` have no memory-safety preconditions.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let next = if nonblocking { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
    // SAFETY: `fd` is a live borrowed descriptor; `next` is derived from its `F_GETFL` flags.
    if unsafe { libc::fcntl(raw, libc::F_SETFL, next) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Wait up to `timeout_ms` milliseconds for `fd` to become readable (or reach EOF/hangup).
#[cfg(not(target_os = "windows"))]
pub fn poll_readable(fd: std::os::fd::BorrowedFd<'_>, timeout_ms: i32) {
    use std::os::fd::AsRawFd;
    let mut pfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: `pfd` points to one valid `pollfd` struct for the duration of the call.
    let _ = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
}

/// Sealed marker for Windows child-process pipe handles (`ChildStdout` and
/// `ChildStderr`), the only handles `PeekNamedPipe` works on (calling
/// `PeekNamedPipe` on a non-pipe handle fails and would be reported as EOF).
#[cfg(target_os = "windows")]
pub trait ChildPipeReader: std::io::Read + std::os::windows::io::AsRawHandle + child_pipe_sealed::Sealed {}

#[cfg(target_os = "windows")]
mod child_pipe_sealed {
    pub trait Sealed {}
    impl Sealed for std::process::ChildStdout {}
    impl Sealed for std::process::ChildStderr {}
}

#[cfg(target_os = "windows")]
impl ChildPipeReader for std::process::ChildStdout {}

#[cfg(target_os = "windows")]
impl ChildPipeReader for std::process::ChildStderr {}

/// Non-blocking drain of all bytes currently buffered in a Windows child pipe
/// (`ChildStdout` or `ChildStderr`) via `PeekNamedPipe`, returning `true` when
/// the pipe has reached EOF or been closed by the writer.
#[cfg(target_os = "windows")]
pub fn drain_pipe_nonblocking<P: ChildPipeReader>(pipe: &mut P, buf: &mut Vec<u8>) -> bool {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PeekNamedPipe(
            h_named_pipe: *mut std::ffi::c_void,
            lp_buffer: *mut std::ffi::c_void,
            n_buffer_size: u32,
            lp_bytes_read: *mut u32,
            lp_total_bytes_avail: *mut u32,
            lp_bytes_left_this_message: *mut u32,
        ) -> i32;
    }
    let handle = pipe.as_raw_handle();
    let mut tmp = [0u8; 8192];
    loop {
        let mut avail: u32 = 0;
        // SAFETY: `handle` is a live pipe handle owned by `pipe`; `avail` is a valid out-pointer.
        let ok = unsafe {
            PeekNamedPipe(handle, std::ptr::null_mut(), 0, std::ptr::null_mut(), &raw mut avail, std::ptr::null_mut())
        };
        if ok == 0 {
            return true;
        }
        if avail == 0 {
            return false;
        }
        let want = (avail as usize).min(tmp.len());
        match pipe.read(&mut tmp[..want]) {
            Ok(0) => return true,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return true,
        }
    }
}

/// `getrusage(RUSAGE_SELF)` and `getrusage(RUSAGE_CHILDREN)` in seconds
/// rounded to milliseconds, as `R_getProcTime` computes them
/// (robigo-heap's [`robigo_heap::cpu_times`], which has the WASI arm).
// R: unix/sys-unix.c:R_getProcTime
#[track_caller]
pub fn getrusage_times(why: robigo_inputs::Why) -> (f64, f64, f64, f64) {
    robigo_inputs::volatile(robigo_inputs::Kind::Clock, why);
    if cfg!(miri) {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let [u, s, cu, cs] = robigo_heap::cpu_times();
    (u, s, cu, cs)
}

/// `CHAR_MAX` as `Sys.localeconv()` reports an unspecified field: 127, the
/// value of x86-64's signed `char`, on every target (GNU R on aarch64 Linux,
/// whose `char` is unsigned, prints 255).
const CHAR_MAX: i32 = i8::MAX as i32;

/// The 18 fields of C's `struct lconv` that `Sys.localeconv()` returns.
// R: platform.c:do_localeconv
#[derive(Clone, Debug)]
pub struct LocaleConv {
    pub decimal_point: Vec<u8>,
    pub thousands_sep: Vec<u8>,
    pub grouping: Vec<u8>,
    pub int_curr_symbol: Vec<u8>,
    pub currency_symbol: Vec<u8>,
    pub mon_decimal_point: Vec<u8>,
    pub mon_thousands_sep: Vec<u8>,
    pub mon_grouping: Vec<u8>,
    pub positive_sign: Vec<u8>,
    pub negative_sign: Vec<u8>,
    pub int_frac_digits: i32,
    pub frac_digits: i32,
    pub p_cs_precedes: i32,
    pub p_sep_by_space: i32,
    pub n_cs_precedes: i32,
    pub n_sep_by_space: i32,
    pub p_sign_posn: i32,
    pub n_sign_posn: i32,
}

#[cfg(target_os = "windows")]
pub fn localeconv_for(numeric: &[u8], monetary: &[u8]) -> LocaleConv {
    win::localeconv_for(numeric, monetary)
}

/// Read the 18 `lconv` fields for the isolate's `LC_NUMERIC` and `LC_MONETARY`
/// locale names via thread-safe `newlocale` + `nl_langinfo_l` (never touching
/// glibc's shared static `localeconv()` buffer).
// R: platform.c:do_localeconv
#[cfg(not(target_os = "windows"))]
pub fn localeconv_for(numeric: &[u8], monetary: &[u8]) -> LocaleConv {
    #[cfg(not(target_vendor = "apple"))]
    const fn nl_item(cat: libc::c_int, idx: libc::c_int) -> libc::nl_item {
        ((cat << 16) | idx) as libc::nl_item
    }
    let num_c = std::ffi::CString::new(numeric).unwrap_or_else(|_| c"C".to_owned());
    let mon_c = std::ffi::CString::new(monetary).unwrap_or_else(|_| c"C".to_owned());
    // SAFETY: newlocale/nl_langinfo_l/localeconv_l/freelocale operate on a
    // private locale_t owned exclusively by this call; env_read() guards
    // LOCPATH reads. Per POSIX, newlocale(LC_MONETARY_MASK, mon_c, l) consumes
    // `l` on non-null return and leaves `l` valid and unconsumed when
    // returning null.
    unsafe {
        let loc = {
            let _env = env_read();
            let mut l = newlocale_base(libc::LC_NUMERIC_MASK, &num_c);
            if l.is_null() {
                l = newlocale_base(libc::LC_NUMERIC_MASK, c"C");
            }
            // (the monetary locale's availability recorded by a locale of
            // its own, freed at once: the C library makes the same one on
            // `l` below)
            if robigo_inputs::recording() {
                let probe = newlocale_base(libc::LC_MONETARY_MASK, &mon_c);
                if !probe.is_null() {
                    libc::freelocale(probe);
                }
            }
            #[allow(clippy::disallowed_methods)] // inputs: recorded by the probe above
            let l2 = libc::newlocale(libc::LC_MONETARY_MASK, mon_c.as_ptr(), l);
            if l2.is_null() { l } else { l2 }
        };
        if loc.is_null() {
            let max = CHAR_MAX;
            return LocaleConv {
                decimal_point: b".".to_vec(),
                thousands_sep: Vec::new(),
                grouping: Vec::new(),
                int_curr_symbol: Vec::new(),
                currency_symbol: Vec::new(),
                mon_decimal_point: Vec::new(),
                mon_thousands_sep: Vec::new(),
                mon_grouping: Vec::new(),
                positive_sign: Vec::new(),
                negative_sign: Vec::new(),
                int_frac_digits: max,
                frac_digits: max,
                p_cs_precedes: max,
                p_sep_by_space: max,
                n_cs_precedes: max,
                n_sep_by_space: max,
                p_sign_posn: max,
                n_sign_posn: max,
            };
        }
        #[cfg(target_vendor = "apple")]
        let res = {
            let lc = libc::localeconv_l(loc);
            let s = |p: *mut libc::c_char| -> Vec<u8> {
                if p.is_null() { Vec::new() } else { std::ffi::CStr::from_ptr(p).to_bytes().to_vec() }
            };
            let b = |v: libc::c_char| -> i32 {
                let u = v as u8 as i32;
                if u == 0x7f || u == 0xff { CHAR_MAX } else { u }
            };
            if lc.is_null() {
                let max = CHAR_MAX;
                LocaleConv {
                    decimal_point: b".".to_vec(),
                    thousands_sep: Vec::new(),
                    grouping: Vec::new(),
                    int_curr_symbol: Vec::new(),
                    currency_symbol: Vec::new(),
                    mon_decimal_point: Vec::new(),
                    mon_thousands_sep: Vec::new(),
                    mon_grouping: Vec::new(),
                    positive_sign: Vec::new(),
                    negative_sign: Vec::new(),
                    int_frac_digits: max,
                    frac_digits: max,
                    p_cs_precedes: max,
                    p_sep_by_space: max,
                    n_cs_precedes: max,
                    n_sep_by_space: max,
                    p_sign_posn: max,
                    n_sign_posn: max,
                }
            } else {
                let lc = &*lc;
                LocaleConv {
                    decimal_point: s(lc.decimal_point),
                    thousands_sep: s(lc.thousands_sep),
                    grouping: s(lc.grouping),
                    int_curr_symbol: s(lc.int_curr_symbol),
                    currency_symbol: s(lc.currency_symbol),
                    mon_decimal_point: s(lc.mon_decimal_point),
                    mon_thousands_sep: s(lc.mon_thousands_sep),
                    mon_grouping: s(lc.mon_grouping),
                    positive_sign: s(lc.positive_sign),
                    negative_sign: s(lc.negative_sign),
                    int_frac_digits: b(lc.int_frac_digits),
                    frac_digits: b(lc.frac_digits),
                    p_cs_precedes: b(lc.p_cs_precedes),
                    p_sep_by_space: b(lc.p_sep_by_space),
                    n_cs_precedes: b(lc.n_cs_precedes),
                    n_sep_by_space: b(lc.n_sep_by_space),
                    p_sign_posn: b(lc.p_sign_posn),
                    n_sign_posn: b(lc.n_sign_posn),
                }
            }
        };
        #[cfg(not(target_vendor = "apple"))]
        let res = {
            let s = |cat: libc::c_int, idx: libc::c_int| -> Vec<u8> {
                let p = libc::nl_langinfo_l(nl_item(cat, idx), loc);
                if p.is_null() { Vec::new() } else { std::ffi::CStr::from_ptr(p).to_bytes().to_vec() }
            };
            let b = |cat: libc::c_int, idx: libc::c_int| -> i32 {
                let p = libc::nl_langinfo_l(nl_item(cat, idx), loc);
                if p.is_null() {
                    CHAR_MAX
                } else {
                    // glibc stores 0xff for unspecified monetary fields and
                    // localeconv() reports CHAR_MAX; compare the raw byte so this
                    // does not depend on c_char signedness.
                    let v = *p as u8 as i32;
                    if v == 0xff { CHAR_MAX } else { v }
                }
            };
            LocaleConv {
                decimal_point: s(libc::LC_NUMERIC, 0),
                thousands_sep: s(libc::LC_NUMERIC, 1),
                grouping: s(libc::LC_NUMERIC, 2),
                int_curr_symbol: s(libc::LC_MONETARY, 0),
                currency_symbol: s(libc::LC_MONETARY, 1),
                mon_decimal_point: s(libc::LC_MONETARY, 2),
                mon_thousands_sep: s(libc::LC_MONETARY, 3),
                mon_grouping: s(libc::LC_MONETARY, 4),
                positive_sign: s(libc::LC_MONETARY, 5),
                negative_sign: s(libc::LC_MONETARY, 6),
                int_frac_digits: b(libc::LC_MONETARY, 7),
                frac_digits: b(libc::LC_MONETARY, 8),
                p_cs_precedes: b(libc::LC_MONETARY, 9),
                p_sep_by_space: b(libc::LC_MONETARY, 10),
                n_cs_precedes: b(libc::LC_MONETARY, 11),
                n_sep_by_space: b(libc::LC_MONETARY, 12),
                p_sign_posn: b(libc::LC_MONETARY, 13),
                n_sign_posn: b(libc::LC_MONETARY, 14),
            }
        };
        libc::freelocale(loc);
        res
    }
}

// Target selection and platform-specific C library hooks live behind
// `clib::os_pal`. `linux_glibc`, `apple_darwin` (macOS), `wasm_wasi`, and
// Windows (`windows_gnu` / `windows_msvc`) are ported through `clib`.
#[cfg(not(any(
    all(target_os = "linux", target_env = "gnu"),
    target_os = "macos",
    target_os = "wasi",
    target_os = "windows",
)))]
compile_error!("robigo-rtcore's clib is ported only for linux_glibc, apple_darwin (macOS), windows, and wasm_wasi");

/// The process environment's lock: every wrapper here whose C call reads
/// the environment holds it shared for that call ([`env_read`]: the
/// `C.UTF-8` locale's `newlocale`, [`LcTime`]'s,
/// `passwd_home`, `passwd_name`, `group_name`, `login_name`,
/// `Glob::append` (`glob(3)`), `env_locale`, `c_locale`'s `newlocale`,
/// `default_textdomain_dir`; [`env_vars`]'s listing; and
/// [`with_env_shared`]'s `dlopen` and `dlclose`, whose libraries'
/// initializers and finalizers may read it),
/// and an [`EnvWriter`] holds it
/// exclusive, as do the calls that read or write the C library's time zone
/// state, which a conversion writes too (`tzname`: [`localtime`],
/// [`gmtime`], [`strftime`], [`TzSession`]'s; `tz_lock`). So robigo's own
/// safe wrappers never read while it writes, on
/// any glibc, with or without isolates. Its place in the process's lock
/// order, and the fork handlers that hold it across a `fork`: robigo-heap's
/// `fork.rs`.
static ENV: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// The whole environment, `robigo_inputs::vars_os()` read under [`ENV`]
/// shared: `Sys.getenv()`'s listing, which walks `environ` and so must
/// not overlap an [`EnvWriter`]'s `setenv` (glibc makes only `getenv` safe
/// against it). Never while this thread holds an [`EnvWriter`]: the lock
/// does not nest, and the thread would wait on itself.
pub fn env_vars() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let _r = env_read();
    robigo_inputs::vars_os()
}

/// Snapshot of the process environment under [`ENV`] shared solely for passing
/// to a child process (`system()`), without recording `Entry::EnvAll`.
pub fn env_vars_for_child() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let _r = env_read();
    robigo_inputs::vars_os_for_child()
}

/// `f` with [`ENV`] held shared: for a C call that runs code which may read
/// the environment, `dyn.load`'s `dlopen` and `dyn.unload`'s `dlclose`
/// (rtapi's rdynload.rs), whose library's initializers and finalizers run
/// inside the call. glibc's `dlopen` reads no variable itself
/// (`LD_LIBRARY_PATH` was read at startup), but an initializer may call
/// `getenv`, `setlocale(LC_ALL, "")` or walk `environ`, and another
/// isolate's [`EnvWriter`] must not write meanwhile.
///
/// What `f` must not do, as for every holder of [`ENV`] (the lock does not
/// nest, and comes after `FORK` and `LIVE_ISOLATES` in the process's order:
/// robigo-heap's fork.rs):
/// - take it again, or write the environment ([`env_writer`]);
/// - fork. The fork's `prepare` takes [`ENV`] exclusive, and this thread
///   holds it shared, so it deadlocks. A fork on another thread waits for
///   `f` to return (unless that thread holds the loader's lock: below).
///
/// **The loader's locks come after [`ENV`].** `dlopen` and `dlclose` take
/// glibc's loader locks inside `f`, with [`ENV`] held, so code that runs
/// under a loader lock must not take [`ENV`] or fork: a library's
/// initializer or finalizer (whichever thread's `dlopen` or `dlclose` runs
/// it, wrapped here or not), a `dl_iterate_phdr` callback, a TLS
/// initializer. The process's lock order, of which this is one edge, and
/// why glibc's own calls keep it, is written in one place: robigo-heap's
/// fork.rs.
///
/// **Its scope:** robigo-rt's loads, rtapi's `dyn.load` and `dyn.unload`.
/// The old runtime's C API bridge (robigo-capi's `robigo_dll_open` and
/// `robigo_dll_close`) calls `dlopen` and `dlclose` bare; no rt crate
/// depends on it, so no robigo-rt path reaches that loader.
///
/// **R C API access inside `f`.** `dyn.load` and `dyn.unload` run `dlopen`
/// and `dlclose` inside a native entry (`Cx::call_native6`) wrapped in
/// `loader::with_loader` and `with_env_shared`, so package static initializers
/// and finalizers can call allocating R C API exports (`Rf_install`,
/// `Rf_allocVector`, `Rf_mkChar`, `R_PreserveObject`, `R_ReleaseObject`, as
/// CRAN packages such as `dplyr` do in C++ static initializers) just as in GNU
/// R. `loader::with_loader` primes the lazy locale/version/errno caches before
/// `ENV` is acquired, and [`env_writer`] refuses environment writes with
/// [`EnvWriteRefused::UnderLoader`] while `loader::under_loader()` is true so
/// an initializer cannot deadlock on `ENV` or invert the `FORK -> ENV` lock
/// order. GNU R's place for arbitrary R code remains `R_init_<pkg>`, which
/// runs after `dlopen` returns, outside the lock, as `R_unload_<pkg>` runs
/// before `dlclose`.
/// Run `f` with [`ENV`] held shared, reusing an active [`with_env_shared_for`]
/// hold on this thread's current isolate (`capi::current()`) when present so
/// callers such as `native_dgettext` (`errors.rs`) cannot block behind a queued
/// writer while already inside a loader entry.
pub fn with_env_shared<R>(f: impl FnOnce() -> R) -> R {
    let _r = env_read();
    f()
}

/// Run `f(cx)` with [`ENV`] held shared for the explicitly supplied isolate
/// `cx`, tracking hold depth on that isolate so reentrant [`env_read`] calls
/// (e.g. `Sys.getenv()` from a `dlopen` constructor after `call_native6`
/// switches `robigo_cg` to `cx`) reuse the outer shared hold instead of
/// blocking behind a queued writer.
///
/// Borrowing `cx: &mut Cx` statically guarantees the isolate outlives the
/// depth guard and prevents tracking the hold on the wrong (home) isolate when
/// multiple isolates share a thread. Callers must not invoke `env_read()` or
/// `with_env_shared()` inside `f` before switching `capi::current()` to `cx`
/// (e.g. via `call_native6` / `call_out`), since those thread-current lookups
/// read `env_shared_depth` from `capi::current()`.
pub fn with_env_shared_for<R>(cx: &mut crate::Cx, f: impl FnOnce(&mut crate::Cx) -> R) -> R {
    let iso_ptr = cx.iso_ptr();
    // SAFETY: `cx` borrows this live isolate on its thread for the whole call.
    let iso = unsafe { iso_ptr.as_ref() };
    let depth = iso.env_shared_depth.get();
    // Acquire `ENV` shared only on the outermost hold; drop order guarantees
    // `env_shared_depth` decrements before `_guard` releases `ENV`.
    let _guard = if depth == 0 { Some(env_read_raw()) } else { None };
    struct DepthGuard(std::ptr::NonNull<crate::isolate::Isolate>);
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            // SAFETY: the `&mut Cx` borrow outlives this guard.
            let iso = unsafe { self.0.as_ref() };
            let d = iso.env_shared_depth.get();
            debug_assert!(d > 0, "robigo: env_shared_depth underflow");
            iso.env_shared_depth.set(d.saturating_sub(1));
        }
    }
    debug_assert!(depth < u32::MAX, "robigo: env_shared_depth overflow");
    iso.env_shared_depth.set(depth.saturating_add(1));
    let _depth = DepthGuard(iso_ptr);
    f(cx)
}

/// [`ENV`]'s address, for a fork test's report of a hung child.
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) fn env_lock_addr() -> *const () {
    (&raw const ENV).cast()
}

/// Whether [`ENV`] is free at this moment (taken exclusive and released at
/// once): for tests that check a call holds it, as rtapi's dynload test
/// checks [`with_env_shared`]'s `dlopen` from inside a library's
/// initializer. Never a way to decide whether to write.
#[doc(hidden)]
pub fn env_lock_is_free() -> bool {
    ENV.try_write().is_ok()
}

/// [`ENV`] exclusive, for the fork handlers (`isolate::fork_take`): across
/// a fork no reader is inside a C call and no [`EnvWriter`] inside the C
/// library's `setenv`/`unsetenv`.
pub(crate) fn env_write_lock() -> std::sync::RwLockWriteGuard<'static, ()> {
    ENV.write().unwrap_or_else(|e| e.into_inner())
}

/// [`ENV`] shared, held by a test as a reader in a C call would hold it.
#[cfg(all(test, not(miri), not(target_family = "wasm")))]
pub(crate) fn env_read_for_test() -> std::sync::RwLockReadGuard<'static, ()> {
    env_read_raw()
}

/// Guard for a shared [`ENV`] hold: `None` when reusing an outer
/// [`with_env_shared`] hold on the same thread (avoiding a recursive
/// `RwLock::read()` that would block behind a queued writer such as fork's
/// `prepare` handler).
struct EnvReadGuard(#[allow(dead_code)] Option<std::sync::RwLockReadGuard<'static, ()>>);

/// [`ENV`] shared, for a C call that reads the environment. Reuses an active
/// [`with_env_shared`] hold on this isolate's thread instead of re-acquiring
/// `ENV.read()`.
fn env_read() -> EnvReadGuard {
    let g = crate::capi::current();
    if !g.is_null() {
        // SAFETY: a non-null `robigo_cg` points to a live isolate on this thread.
        let iso = unsafe { &*(*g).isolate.cast::<crate::isolate::Isolate>() };
        if iso.env_shared_depth.get() > 0 {
            return EnvReadGuard(None);
        }
    }
    EnvReadGuard(Some(env_read_raw()))
}

/// Acquire [`ENV`] shared directly (never while this thread holds an
/// [`EnvWriter`]: the lock does not nest).
fn env_read_raw() -> std::sync::RwLockReadGuard<'static, ()> {
    assert_env_not_held();
    ENV.read().unwrap_or_else(|e| e.into_inner())
}

/// The oldest glibc whose `getenv` is safe against a concurrent `setenv`
/// or `unsetenv` on another thread: 2.41, the first release with commit
/// 7a61e7f557a9 ("stdlib: Make getenv thread-safe in more cases",
/// `X-Git-Tag: glibc-2.41~465`), which never frees an environment array
/// that `getenv` may be walking, publishes each new one with a release
/// store, and retries a `getenv` that raced a change.
pub const MIN_GLIBC: (u32, u32) = (2, 41);

/// A glibc version string's major and minor numbers: the leading digits of
/// its first two components ("2.41-vendor" and "2.41.9000" are 2.41);
/// what is not a number is 0, so a string that is not a version is
/// (0, 0), which only ever refuses.
fn parse_glibc_version(v: &[u8]) -> (u32, u32) {
    let mut parts = v.split(|&b| b == b'.').map(|p| {
        p.iter()
            .take_while(|b| b.is_ascii_digit())
            .fold(0u32, |n, &d| n.saturating_mul(10).saturating_add((d - b'0') as u32))
    });
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// The running C library's version string (`gnu_get_libc_version` on
/// `linux_glibc`, `""` on other [`os_pal::OsPal`] backends), read once.
pub fn glibc_version_str() -> &'static str {
    <os_pal::ActivePal as os_pal::OsPal>::c_lib_version_str()
}

/// The running C library's version (`gnu_get_libc_version`), read once.
pub fn glibc_version() -> (u32, u32) {
    static V: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *robigo_heap::once_excluding_fork(&V, || parse_glibc_version(glibc_version_str().as_bytes()))
}

#[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
type StrerrordescNp = unsafe extern "C" fn(libc::c_int) -> *const libc::c_char;

/// Prime lazy `once_excluding_fork` caches (`c_utf8`, `c_locale`,
/// `glibc_version`, and `strerrordesc_np`) before entering `with_env_shared` /
/// `dlopen` so a C++ static initializer calling R C API exports under `ENV`
/// shared never hits a cold `OnceLock` that would acquire `FORK` (#0) while
/// holding `ENV` (#2).
pub(crate) fn prime_loader_caches() {
    #[cfg(not(miri))]
    {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = c_utf8();
            let _ = c_locale();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = win::c_utf8();
            let _ = win::c_locale();
        }
        let _ = glibc_version();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let _ = resolve_strerrordesc_np();
    }
}

/// Resolve glibc 2.32+'s `strerrordesc_np` dynamically without raising the
/// link-time glibc symbol version floor or holding a `OnceLock` across fork
/// (`#1265`, `#1266`).
#[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
pub(crate) fn resolve_strerrordesc_np() -> Option<StrerrordescNp> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const UNSET: usize = usize::MAX;
    static FN: AtomicUsize = AtomicUsize::new(UNSET);

    let mut addr = FN.load(Ordering::Acquire);
    if addr == UNSET {
        // SAFETY: `dlsym` with `RTLD_DEFAULT` and a static NUL-terminated name
        // returns either NULL or the address of `strerrordesc_np`.
        addr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"strerrordesc_np".as_ptr().cast()) } as usize;
        FN.store(addr, Ordering::Release);
    }
    if addr == 0 {
        None
    } else {
        // SAFETY: non-zero `addr` came from `dlsym` for `strerrordesc_np`,
        // whose signature is `const char *strerrordesc_np(int)`.
        Some(unsafe { std::mem::transmute::<usize, StrerrordescNp>(addr) })
    }
}

/// Format an OS `errno` without Rust's `" (os error N)"` suffix.
///
/// Outside a loader entry (`dlopen`/`dlclose`), this matches GNU R's
/// `strerror(errno)`. Inside a loader entry (`loader::under_loader()`), glibc's
/// `strerror`/`strerror_r` would call `dcgettext` and take
/// `__libc_setlocale_lock` shared — deadlocking against another thread holding
/// `__libc_setlocale_lock` exclusively while waiting on glibc's loader lock
/// (`#1266`). Under the loader we therefore use glibc 2.32+'s lock-free
/// `strerrordesc_np` (resolved dynamically via `dlsym` so older glibc remains
/// link-compatible; untranslated English description; deliberate divergence
/// restricted to static initializers/finalizers).
pub fn strerror_code(errno: libc::c_int) -> String {
    #[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
    if crate::loader::under_loader()
        && let Some(f) = resolve_strerrordesc_np()
    {
        // SAFETY: `strerrordesc_np` accepts any `c_int`, takes no locks, and
        // returns either NULL or a static NUL-terminated ASCII string.
        let p = unsafe { f(errno) };
        return if p.is_null() {
            format!("Unknown error {errno}")
        } else {
            // SAFETY: non-null static NUL-terminated C string from glibc.
            unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
        };
    }
    let s = std::io::Error::from_raw_os_error(errno).to_string();
    match s.rfind(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// Format a `std::io::Error` like GNU R's `strerror(errno)`, switching to the
/// lock-free `strerrordesc_np` path while inside a `dlopen`/`dlclose` loader
/// entry (`#1266`).
pub fn strerror(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => strerror_code(code),
        None => e.to_string(),
    }
}

/// The embedder's grant of the process environment's writes: what lets an
/// isolate's `Sys.setenv`/`Sys.unsetenv` write at all
/// ([`crate::OwnedIsolate::grant_env_writes`]). A safe function cannot
/// know what every thread of the process reads, so the grant is the
/// embedder's `unsafe` statement of it, made once ([`EnvWrites::assume`]).
#[derive(Debug)]
pub struct EnvWrites(());

impl EnvWrites {
    /// The grant.
    ///
    /// # Safety
    ///
    /// For as long as an isolate holds it, no read of the environment can
    /// overlap one of its writes unsynchronized. The writes happen on the
    /// isolate's own thread ([`EnvWriter`] is neither `Send` nor `Sync`),
    /// so:
    /// - a read on that thread is sequential with the writes and allowed,
    ///   whatever reads it (C code included);
    /// - a read on any other thread goes through this module's guarded
    ///   wrappers, or reads one variable through a C library whose `getenv`
    ///   tolerates a concurrent `setenv` (glibc [`MIN_GLIBC`] or later),
    ///   as `std::env::var` does. The writer calls the C library's
    ///   `setenv` directly and does not take std's lock, so std's lock
    ///   gives no exclusion from it;
    /// - nothing walks `environ` on another thread meanwhile: not by hand,
    ///   and not through `std::env::vars`/`vars_os`, which walk it without
    ///   this module's lock. robigo's own listing (`Sys.getenv()`) is
    ///   [`env_vars`], which holds it.
    ///
    /// On a glibc older than [`MIN_GLIBC`] the embedder also assumes that
    /// no other thread reads the environment at all while the isolate may
    /// write, `std::env::var` included: no other isolate runs native code
    /// meanwhile, and no thread started by loaded native code or by the
    /// embedder reads it. (GNU R's rule that R's API belongs to the one
    /// R thread does not cover such threads: a worker can call `getenv`
    /// without touching R's API. This is an assumption, not a consequence.)
    pub unsafe fn assume() -> EnvWrites {
        EnvWrites(())
    }
}

/// Whether the process environment may be written now, the second check
/// [`env_writer`] makes after the grant: always on a glibc `glibc` of at
/// least [`MIN_GLIBC`]; on an older one only while at most one isolate
/// lives.
pub fn env_write_allowed(glibc: (u32, u32), live_isolates: usize) -> bool {
    glibc >= MIN_GLIBC || live_isolates <= 1
}

/// Why the environment was not written.
#[derive(Debug, PartialEq, Eq)]
pub enum EnvWriteRefused {
    /// This isolate was not given the process environment
    /// ([`EnvWrites`]).
    NotGranted,
    /// [`env_write_allowed`] refused: a glibc older than [`MIN_GLIBC`] and
    /// several isolates.
    SeveralIsolates,
    /// Called while this thread is inside a `dlopen`/`dlclose` loader entry
    /// (`loader::under_loader()`), where `ENV` is already held shared by
    /// [`with_env_shared`].
    UnderLoader,
}

/// The permission to write the process environment, for one whole builtin
/// call (`Sys.setenv`, `Sys.unsetenv`) of the isolate `cx` names: while it
/// lives, this thread holds the live-isolate lock (no isolate starts or
/// ends) and [`ENV`] exclusive (no wrapper here reads). The calls made
/// while holding it must not start an isolate or reach a wrapper that
/// takes [`ENV`] (the lock does not nest): only translation and its own
/// methods.
pub struct EnvWriter<'a> {
    // dropped in this order: ENV (with the holder's note), then the live
    // isolates (the reverse of taking them)
    _env: EnvExclusive,
    _live: std::sync::MutexGuard<'static, usize>,
    // the process's time zone session, taken first and released last: a
    // write (of `TZ` or any other) never lands inside another isolate's
    // session, between its `set_tz` and its `reset_tz` (which would
    // convert in the written zone, then overwrite the write)
    _session: TzSessionLock,
    // the isolate whose thread this is, which also makes the writer
    // neither Send nor Sync (`Cx` is neither): the writes stay on that
    // thread, which EnvWrites::assume's contract counts on
    // (tests/ui/env_writer_not_sync.rs)
    _cx: &'a crate::Cx,
}

/// An [`EnvWriter`] for the isolate `cx` (the caller is on its thread:
/// `cx` is its capability), or why not: the isolate holds no
/// [`EnvWrites`], or [`env_write_allowed`] says no for the running glibc
/// and the live isolates. Waits while another isolate is in a time zone
/// session ([`with_tz`]; this thread's own nests).
pub fn env_writer(cx: &crate::Cx) -> Result<EnvWriter<'_>, EnvWriteRefused> {
    if cx.under_loader() {
        return Err(EnvWriteRefused::UnderLoader);
    }
    cx.env_writes().ok_or(EnvWriteRefused::NotGranted)?;
    // first, with no lock held (it may wait for another isolate's session,
    // whose reset takes the locks below)
    let session = TzSessionLock::take();
    // read before `LIVE_ISOLATES`: its first read takes robigo-heap's `FORK`,
    // which comes first in the process's lock order (Sol r5 S10)
    let glibc = glibc_version();
    let live = crate::isolate::live_isolates();
    if !env_write_allowed(glibc, *live) {
        return Err(EnvWriteRefused::SeveralIsolates);
    }
    Ok(EnvWriter { _env: env_exclusive(), _live: live, _session: session, _cx: cx })
}

/// [`ENV`] exclusive, for an [`EnvWriter`] or a time zone call
/// ([`tz_lock`]), with this thread noted in a debug build's
/// `ENV_EXCLUSIVE_HOLDER` until it drops: every taker of [`ENV`] checks the
/// note first ([`assert_env_not_held`]), so a debug build panics, saying
/// why, where the lock would otherwise deadlock (it does not nest).
struct EnvExclusive {
    // dropped in this order: the note cleared, then ENV released
    _holder: ExclusiveHolder,
    _env: std::sync::RwLockWriteGuard<'static, ()>,
}

/// [`EnvExclusive`]'s note, cleared when it drops.
struct ExclusiveHolder;

impl Drop for ExclusiveHolder {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        ENV_EXCLUSIVE_HOLDER.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

fn env_exclusive() -> EnvExclusive {
    assert_env_not_held();
    let env = ENV.write().unwrap_or_else(|e| e.into_inner());
    #[cfg(debug_assertions)]
    ENV_EXCLUSIVE_HOLDER.store(this_thread_id(), std::sync::atomic::Ordering::SeqCst);
    EnvExclusive { _holder: ExclusiveHolder, _env: env }
}

/// In a debug build, a panic when this thread holds [`ENV`] exclusive (an
/// [`EnvWriter`] or a time zone call): taking it again, shared or
/// exclusive, would deadlock. (Shared holders are not noted.)
fn assert_env_not_held() {
    #[cfg(debug_assertions)]
    assert!(
        ENV_EXCLUSIVE_HOLDER.load(std::sync::atomic::Ordering::SeqCst) != this_thread_id(),
        "robigo: the environment's lock taken by a thread that holds it exclusive (an EnvWriter or a time zone \
         call; ENV does not nest: this would deadlock)"
    );
}

#[cfg(unix)]
unsafe extern "C" {
    /// glibc's `tzset(3)`: the time zone read again from `TZ`.
    fn tzset(); // inputs: each call notes the time zone (note_time_zone) first
    /// glibc's `tzname`: the standard and daylight-saving abbreviations of
    /// the time zone `tzset` last read.
    static tzname: [*const libc::c_char; 2];
}

#[cfg(target_os = "windows")]
use win::{current_tzname, tzset};

/// A locale object for one `LC_TIME` (`newlocale(LC_TIME_MASK, name)`):
/// the month and day names, formats and AM/PM strings `strftime` reads,
/// as the isolate's `LC_TIME` names them (robigo-rt's process stays in
/// "C"). Freed when dropped.
#[cfg(not(target_os = "windows"))]
pub struct LcTime {
    loc: libc::locale_t,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(target_os = "windows")]
pub struct LcTime {
    inner: win::LcTimeInner,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(target_os = "windows")]
impl LcTime {
    pub fn new(name: &[u8]) -> Option<LcTime> {
        win::LcTimeInner::new(name).map(|inner| LcTime { inner, _not_send: std::marker::PhantomData })
    }
}

#[cfg(not(target_os = "windows"))]
impl LcTime {
    /// The C library's locale `name` for `LC_TIME`; `None` when it has no
    /// such locale (or a name with a NUL). Not while this thread holds an
    /// [`EnvWriter`]: newlocale reads `LOCPATH` under ENV shared, which does
    /// not nest. (A [`TzSession`] holds no lock.)
    pub fn new(name: &[u8]) -> Option<LcTime> {
        let n = std::ffi::CString::new(name).ok()?;
        let _env = env_read();
        // (a new object, or null, freed once in Drop)
        let loc = newlocale_base(libc::LC_TIME_MASK, &n);
        (!loc.is_null()).then_some(LcTime { loc, _not_send: std::marker::PhantomData })
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for LcTime {
    fn drop(&mut self) {
        // SAFETY: an object newlocale made, freed once, used by no thread
        // now (it never left this handle, which is not Send).
        unsafe { libc::freelocale(self.loc) };
    }
}

/// What one `strftime` of datetime.c's `do_formatPOSIXlt` gives: the bytes
/// written, and whether it returned 0 (which, but for formats that may give
/// nothing, is GNU R's "output string exceeded 2048 bytes").
pub struct Strftime {
    pub bytes: Vec<u8>,
    pub zero: bool,
}

/// `strftime(buff, 2049, fmt, &tm)` of `tm` with `tm_zone` = `zone` (None:
/// a null pointer) and `tm_gmtoff` from `tm`, in `lc`'s `LC_TIME`; first
/// `tm.tm_gmtoff = 0; mktime(&tm)` when `mktime_first` (datetime.c's fix of
/// an NA gmtoff for "%z", which also sets `tm_zone`). The caller holds the
/// environment exclusive ([`tz_lock`]): strftime reads, and mktime (when
/// `mktime_first`) writes, `tzname`.
fn strftime_raw(fmt: &[u8], tm: &Tm, zone: Option<&[u8]>, mktime_first: bool, lc: &LcTime) -> Strftime {
    robigo_inputs::note_time_zone();
    #[cfg(target_os = "windows")]
    {
        win::strftime_raw(fmt, tm, zone, mktime_first, &lc.inner)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let f = std::ffi::CString::new(fmt).unwrap_or_default();
        let z = zone.map(|z| std::ffi::CString::new(z).unwrap_or_default());
        let mut c = tm.to_c();
        set_zone(&mut c, z.as_ref().map_or(std::ptr::null(), |z| z.as_ptr()));
        if mktime_first {
            set_gmtoff(&mut c, 0);
            // SAFETY: a valid tm, written by mktime (tm_zone then points at
            // glibc's own static name); the time zone is held by the caller.
            unsafe { libc::mktime(&mut c) };
        }
        let mut buf = vec![0u8; 2049];
        // SAFETY: a buffer of 2049 bytes, a NUL-terminated format, a valid tm
        // whose tm_zone is null, `z` (alive until the end) or glibc's; `lc` a
        // live locale object.
        let n = unsafe { libc::strftime_l(buf.as_mut_ptr().cast(), buf.len(), f.as_ptr(), &c, lc.loc) };
        buf.truncate(n);
        Strftime { bytes: buf, zero: n == 0 }
    }
}

/// [`strftime_raw`] in the process's time zone (`TZ` as it is), under the
/// environment's lock, exclusive (strftime and mktime may write tzname).
pub fn strftime(fmt: &[u8], tm: &Tm, zone: Option<&[u8]>, mktime_first: bool, lc: &LcTime) -> Strftime {
    in_process_zone(tz_lock, || strftime_raw(fmt, tm, zone, mktime_first, lc))
}

/// The process's time zone set to one for a conversion (datetime.c's
/// `set_tz`), for the closure [`with_tz`] runs; `TZ` is put back when it
/// returns or unwinds (`reset_tz`). In between the session's lock is held
/// (no other isolate sets `TZ` or converts in the process's zone), but not
/// [`ENV`]: R code may run in the closure (a handler of a warning or an
/// error), sees `TZ` as GNU R's would, and may change it, or convert in a
/// session of its own (the lock nests on its thread). Each conversion holds
/// [`ENV`] exclusive for itself (glibc rewrites `tzname` in a conversion),
/// and keeps the `tzname` it left, which [`TzSession::tzname`] gives.
pub struct TzSession {
    /// `tzname` as `set_tz`'s `tzset` or the last conversion left it, and
    /// the two pointers it was copied from: glibc keeps each zone name it
    /// reads for the process at one address, so the same pointers are the
    /// same names, and a conversion copies them only when they changed.
    names: [Vec<u8>; 2],
    ptrs: [*const libc::c_char; 2],
    /// `setenv` failed ("problem with setting timezone").
    pub set_failed: bool,
}

/// Why [`with_tz`] did not run its closure, or could not finish.
#[derive(Debug, PartialEq, Eq)]
pub enum TzError {
    /// The process environment may not be written ([`env_writer`]).
    Refused(EnvWriteRefused),
    /// `TZ` is longer than 1000 bytes: "time zone specification is too
    /// long".
    TooLong,
    /// The closure ran, but `TZ` could not be put back: [`env_writer`]'s
    /// check refused by then (an isolate started meanwhile on a glibc older
    /// than [`MIN_GLIBC`]). The closure's result is dropped: the process's
    /// time zone is now the conversion's for every isolate, which the caller
    /// must report rather than carry on as if the call had ended as GNU R's
    /// does.
    NotRestored(EnvWriteRefused),
    /// The C library has no time zone data to convert in this zone (on
    /// WASI, whose C library knows UTC only: [`with_tz`] refuses any other).
    NoZoneData,
}

impl TzSession {
    /// The `tzname` pointers glibc holds now copied, unless they are the
    /// ones copied last. The caller holds [`ENV`] exclusive (no conversion
    /// or `tzset` of robigo's runs meanwhile).
    fn capture(&mut self) {
        // SAFETY: tzname is written by tzset and by glibc's conversions;
        // every one of robigo's runs under ENV exclusive, which the caller
        // holds. Its entries are NUL-terminated names glibc keeps for the
        // process (never freed or rewritten).
        unsafe {
            let cur = current_tzname();
            if cur == self.ptrs {
                return;
            }
            for (k, &p) in cur.iter().enumerate() {
                self.names[k].clear();
                if !p.is_null() {
                    self.names[k].extend_from_slice(std::ffi::CStr::from_ptr(p).to_bytes());
                }
            }
            self.ptrs = cur;
        }
    }
}

/// glibc's `tzname` now. The caller holds [`ENV`] exclusive.
#[cfg(unix)]
unsafe fn current_tzname() -> [*const libc::c_char; 2] {
    // SAFETY: the caller holds ENV exclusive: no tzset or conversion of
    // robigo's writes tzname meanwhile.
    unsafe { std::ptr::addr_of!(tzname).read() }
}

/// The thread holding [`ENV`] exclusive through an [`EnvExclusive`] (its
/// `pthread_self`), 0 when none: in debug builds [`assert_env_not_held`]
/// refuses, with a message, what would otherwise deadlock.
#[cfg(debug_assertions)]
static ENV_EXCLUSIVE_HOLDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// [`ENV`] exclusive, for a call that reads or writes the C library's time
/// zone state (`tzset`, a conversion, `tzname`). Never while this thread
/// holds [`ENV`] (an [`EnvWriter`], another `tz_lock`): the lock does not
/// nest (a debug build panics saying so).
///
/// **Its cost with several isolates:** every conversion of every isolate
/// takes it, so conversions run one at a time in the process, and a
/// conversion waits for C calls that read the environment (`ENV` shared)
/// on other threads. Uncontended it is one atomic exchange each way. A
/// conversion also waits while another isolate is in a time zone session
/// ([`with_tz`]): [`in_process_zone`].
fn tz_lock() -> EnvExclusive {
    debug_assert!(
        !crate::loader::under_loader(),
        "robigo: tz_lock() cannot run under dlopen/dlclose while ENV is held shared"
    );
    env_exclusive()
}

/// The thread in a time zone session (from [`with_tz`]'s `set_tz` to its
/// `reset_tz`: `TZ` is that session's), 0 when none. Written under
/// `TZ_SESSION_WAIT`; read by conversions outside a session under [`ENV`]
/// (a session sets it before its `set_tz` takes [`ENV`] and clears it after
/// its `reset_tz` released [`ENV`], so a reader holding [`ENV`] that sees 0
/// or itself is in the process's zone).
static TZ_SESSION_OWNER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Taken to change [`TZ_SESSION_OWNER`] and to wait for it to be 0
/// (`TZ_SESSION_FREE`). Held only for those few instructions, never while
/// taking another lock: a leaf, which the fork handlers take last.
static TZ_SESSION_WAIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
static TZ_SESSION_FREE: std::sync::Condvar = std::sync::Condvar::new();
/// How many [`TzSessionLock::take`]s found the session held by another
/// thread and waited (counted before the wait): the fork tests' proof that
/// a call contended for the session rather than ran beside it.
#[cfg(test)]
pub(crate) static TZ_SESSION_WAITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether this thread still holds the session, read under
/// `TZ_SESSION_WAIT`: after a counted wait the waiter releases that mutex
/// only inside the condition variable's wait, with the owner unchanged, so
/// a waiter that took the session instead of waiting shows here (the fork
/// tests' check, after [`TZ_SESSION_WAITS`] grew).
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) fn tz_session_still_mine() -> bool {
    let _g = TZ_SESSION_WAIT.lock().unwrap_or_else(|e| e.into_inner());
    TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst) == this_thread_id()
}

/// How many of [`TzSessionLock`] the owner holds (a session's R code may
/// convert in a session of its own: a handler's `as.POSIXlt`). Read and
/// written only by the owner ([`TZ_SESSION_OWNER`]), or set before a new
/// owner is stored under `TZ_SESSION_WAIT` (the mutex orders it for the
/// next owner).
static TZ_SESSION_DEPTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The process's time zone session, held by one thread at a time and
/// again by that thread (it nests), from before `set_tz` to after
/// `reset_tz`: no other isolate sets `TZ`, `tzset`s or converts in the
/// process's zone meanwhile. Taken with no lock held, and waited for
/// without one; its holder takes the others (`FORK`, the live isolates,
/// [`ENV`]) as any thread does, so a wait for it never blocks one of them.
/// Every [`EnvWriter`] holds it too (a write of `TZ` must not land inside
/// another thread's session).
/// Not `Send`: released on the thread that took it.
struct TzSessionLock {
    // a raw pointer, not `PhantomData<*const ()>`: the type is not `Send`,
    // and a compile-fail test's diagnostic names no std source (which
    // rustc prints only where `rust-src` is installed)
    _not_send: *const (),
}

impl TzSessionLock {
    fn take() -> TzSessionLock {
        let me = this_thread_id();
        if TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst) != me {
            let mut g = TZ_SESSION_WAIT.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            if TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                TZ_SESSION_WAITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            while TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                g = TZ_SESSION_FREE.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            TZ_SESSION_DEPTH.store(1, std::sync::atomic::Ordering::SeqCst);
            TZ_SESSION_OWNER.store(me, std::sync::atomic::Ordering::SeqCst);
        } else {
            TZ_SESSION_DEPTH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        TzSessionLock { _not_send: std::ptr::null() }
    }
}

impl Drop for TzSessionLock {
    fn drop(&mut self) {
        // (this thread is the owner: it holds this lock)
        if TZ_SESSION_DEPTH.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            let g = TZ_SESSION_WAIT.lock().unwrap_or_else(|e| e.into_inner());
            TZ_SESSION_OWNER.store(0, std::sync::atomic::Ordering::SeqCst);
            drop(g);
            TZ_SESSION_FREE.notify_all();
        }
    }
}

/// `f` under `lock` (for [`ENV`]), in the process's time zone: when another
/// thread is in a session ([`TZ_SESSION_OWNER`]), [`ENV`] is released, the
/// session waited for and held through `f`. In the common case (no
/// session, or this thread's) one atomic load more than `lock`.
fn in_process_zone<G, R>(lock: fn() -> G, f: impl FnOnce() -> R) -> R {
    debug_assert!(
        !crate::loader::under_loader(),
        "robigo: process-zone conversion cannot run under dlopen/dlclose while ENV is held shared"
    );
    {
        let _env = lock();
        let owner = TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst);
        if owner == 0 || owner == this_thread_id() {
            return f();
        }
    }
    let _session = TzSessionLock::take();
    let _env = lock();
    f()
}

/// The fork handlers' `prepare` for the session's lock: `TZ_SESSION_WAIT`
/// (no thread changes [`TZ_SESSION_OWNER`] across the fork), and the
/// process's id, to tell the child in [`tz_session_fork_release`].
pub(crate) fn tz_session_fork_take() -> (std::sync::MutexGuard<'static, ()>, u32) {
    let g = TZ_SESSION_WAIT.lock().unwrap_or_else(|e| e.into_inner());
    (g, process_id())
}

/// The fork handlers' `parent` and `child`: in the child, a session held by
/// another thread of the parent is dropped (that thread is not in the
/// child; the forking thread's own stays, its depth with it). The child
/// keeps the environment as it was, `TZ` that session's included.
pub(crate) fn tz_session_fork_release(g: std::sync::MutexGuard<'static, ()>, parent: u32) {
    if process_id() != parent {
        let me = this_thread_id();
        if TZ_SESSION_OWNER.load(std::sync::atomic::Ordering::SeqCst) != me {
            TZ_SESSION_DEPTH.store(0, std::sync::atomic::Ordering::SeqCst);
            TZ_SESSION_OWNER.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    }
    drop(g);
}

/// The calling process's id (`getpid`), delegated to [`os_pal::OsPal`].
fn process_id() -> u32 {
    <os_pal::ActivePal as os_pal::OsPal>::process_id()
}

/// The calling thread's id, delegated to [`os_pal::OsPal`] (never 0).
fn this_thread_id() -> usize {
    <os_pal::ActivePal as os_pal::OsPal>::this_thread_id()
}

/// `reset_tz`'s state: what `TZ` was, and whether `set_tz` changed it. Its
/// drop puts `TZ` back if [`TzReset::restore`] did not (a closure that
/// unwinds), taking the locks an [`EnvWriter`] takes itself: the isolate's
/// grant is still held (`with_tz` borrows its `Cx` for as long as this
/// lives). There it cannot raise: a refused restore (an isolate started
/// meanwhile on a glibc older than [`MIN_GLIBC`]) is said once on stderr.
struct TzReset {
    old: Option<Vec<u8>>,
    settz: bool,
    // released after `drop` restored `TZ` (fields drop after it)
    _session: TzSessionLock,
}

impl TzReset {
    /// `reset_tz(&si)`: when `TZ` was set, the previous `TZ` back (or
    /// unset), and `tzset`; refused when [`env_write_allowed`] says no now.
    // R: datetime.c:reset_tz
    fn restore(&mut self) -> Result<(), EnvWriteRefused> {
        if !self.settz {
            return Ok(());
        }
        self.settz = false;
        // (the version read before LIVE_ISOLATES, as env_writer reads it)
        let glibc = glibc_version();
        let live = crate::isolate::live_isolates();
        if !env_write_allowed(glibc, *live) {
            return Err(EnvWriteRefused::SeveralIsolates);
        }
        let _env = tz_lock();
        match &self.old {
            Some(p) => {
                env_set_raw(b"TZ", p);
            }
            None => env_unset_raw(b"TZ"),
        }
        robigo_inputs::note_time_zone();
        // SAFETY: tzset reads TZ and writes tzname, with ENV exclusive.
        unsafe { tzset() };
        Ok(())
    }
}

impl Drop for TzReset {
    fn drop(&mut self) {
        if self.restore().is_err() {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::SeqCst) {
                // (writeln, not eprintln: a failed write must not panic again
                // during an unwind, which would abort)
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "robigo: TZ could not be put back after a time zone conversion that unwound"
                );
            }
        }
    }
}

/// `set_tz(tz, &si)`, then `f`, then `reset_tz(&si)`, also when `f` returns
/// an error (GNU R resets in its context's `cend` on a jump) or unwinds (a
/// panic: the reset runs in a guard's drop). `set_tz`: `TZ` set to `UTC`
/// and `tzset` (so `tzname` is read again), then to `tz`, or for "" to the
/// previous `TZ`, or unset when there was none; `tzset` after. Each write
/// holds the environment's locks for itself only; the session cannot
/// outlive the isolate's grant (`cx` is borrowed throughout).
///
/// **The session's lock** ([`TzSessionLock`]) is held from before `set_tz`
/// to after `reset_tz`, also across `f`, so two isolates' sessions run one
/// after the other, conversions outside a session wait for one on another
/// thread ([`in_process_zone`]), and so do other isolates' environment
/// writes ([`env_writer`]). Its cost: `f` runs R code when a
/// warning or an error is signalled, so while one isolate's handler runs
/// (however long: a handler may wait for input), other isolates' date-time
/// conversions wait. It cannot deadlock through robigo's locks: it is taken
/// first with none held, and its holder takes the others as any thread
/// does. It can only by a wait outside them: `f`'s native code waiting for
/// another isolate that waits for the session. A fork on another thread
/// meanwhile gives a child whose `TZ` is the session's (the child has the
/// parent's environment; the session's lock is dropped there).
// R: datetime.c:set_tz, reset_tz
pub fn with_tz<R>(
    cx: &mut crate::Cx,
    tz: &[u8],
    f: impl FnOnce(&mut crate::Cx, &mut TzSession) -> R,
) -> Result<R, TzError> {
    if cx.under_loader() {
        return Err(TzError::Refused(EnvWriteRefused::UnderLoader));
    }
    // first, with no lock held (it may wait for another isolate's session)
    let session = TzSessionLock::take();
    let (mut sess, mut reset) = {
        let w = env_writer(cx).map_err(TzError::Refused)?;
        let old = w.get(b"TZ");
        if old.as_ref().is_some_and(|p| p.len() > 1000) {
            return Err(TzError::TooLong);
        }
        #[cfg(target_os = "wasi")]
        if !wasi_zone_is_utc(if tz.is_empty() { old.as_deref() } else { Some(tz) }) {
            return Err(TzError::NoZoneData);
        }
        let mut sess = TzSession { names: [Vec::new(), Vec::new()], ptrs: [std::ptr::null(); 2], set_failed: false };
        let mut settz = false;
        // (setenv of TZ=UTC does not fail)
        w.set(b"TZ", b"UTC");
        robigo_inputs::note_time_zone();
        // SAFETY: tzset reads TZ and writes tzname; no thread runs a
        // conversion of robigo's or writes TZ meanwhile (ENV exclusive, held
        // by `w`).
        unsafe { tzset() };
        let target = if tz.is_empty() { old.as_deref() } else { Some(tz) };
        match target {
            // (unsetenv of TZ does not fail)
            None => w.unset(b"TZ"),
            Some(t) => {
                if w.set(b"TZ", t) {
                    settz = true;
                } else {
                    sess.set_failed = true;
                }
            }
        }
        robigo_inputs::note_time_zone();
        // SAFETY: as above.
        unsafe { tzset() };
        sess.capture();
        (sess, TzReset { old, settz, _session: session })
    };
    let r = f(cx, &mut sess);
    reset.restore().map_err(TzError::NotRestored)?;
    Ok(r)
}

impl TzSession {
    /// `localtime_r(&t, &tm)` in the time zone `TZ` names now (the
    /// session's, unless R code changed it), keeping the `tzname` it left.
    pub fn localtime(&mut self, t: i64) -> Option<Tm> {
        let _tz = tz_lock();
        robigo_inputs::note_time_zone();
        #[cfg(target_os = "windows")]
        let r = win::localtime_raw(t);
        #[cfg(not(target_os = "windows"))]
        #[allow(clippy::disallowed_methods)] // inputs: the zone is recorded by note_time_zone above
        // SAFETY: a zeroed tm is a valid out-argument; localtime_r reads the
        // time zone and writes tzname, with ENV exclusive.
        let r = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&t, &mut tm).is_null() { None } else { Some(Tm::from_c(&tm)) }
        };
        self.capture();
        r
    }

    /// `mktime(tm)` in the time zone `TZ` names now: the time, `tm`
    /// normalized as mktime leaves it, and whether `errno` was set (`-1` is
    /// a time too); the `tzname` it left kept.
    pub fn mktime(&mut self, tm: &mut Tm) -> (f64, bool) {
        let _tz = tz_lock();
        robigo_inputs::note_time_zone();
        #[cfg(target_os = "windows")]
        let (r, err) = win::mktime_raw(tm);
        #[cfg(not(target_os = "windows"))]
        let (r, err) = {
            let mut c = tm.to_c();
            // SAFETY: errno is this thread's; mktime reads and writes `c`, the
            // time zone and tzname, with ENV exclusive.
            let (r, errno) = unsafe {
                let ep = errno_ptr();
                *ep = 0;
                let r = libc::mktime(&mut c);
                (r, *ep != 0)
            };
            *tm = Tm::from_c(&c);
            (r as f64, errno)
        };
        self.capture();
        (r, err)
    }

    /// [`strftime`] in the time zone `TZ` names now.
    pub fn strftime(&mut self, fmt: &[u8], tm: &Tm, zone: Option<&[u8]>, mktime_first: bool, lc: &LcTime) -> Strftime {
        let _tz = tz_lock();
        let r = strftime_raw(fmt, tm, zone, mktime_first, lc);
        self.capture();
        r
    }

    /// `R_tzname`: `tzname[0]` and `tzname[1]` as `set_tz`'s `tzset` or the
    /// session's last conversion left them.
    pub fn tzname(&self) -> [&[u8]; 2] {
        [&self.names[0], &self.names[1]]
    }
}

impl<'a> EnvWriter<'a> {
    /// `getenv(name)`, read while this writer holds the environment.
    pub fn get(&self, name: &[u8]) -> Option<Vec<u8>> {
        if name.contains(&0) || name.contains(&b'=') || name.is_empty() {
            return None;
        }
        #[cfg(not(target_os = "windows"))]
        let v = robigo_inputs::var_os(std::ffi::OsStr::from_bytes(name));
        #[cfg(target_os = "windows")]
        let v = robigo_inputs::var_os(win::path_from_bytes(name).as_os_str());
        v.map(|v| v.as_bytes().to_vec())
    }
}

/// [`EnvWriter::set`]'s write, for a caller holding [`ENV`] exclusive under
/// the grant's contract (an [`EnvWriter`], or [`TzSession`]'s reset, which
/// began with one).
fn env_set_raw(name: &[u8], value: &[u8]) -> bool {
    if !env_name_ok(name) || value.contains(&0) {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        return win::env_set_raw(name, value);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (n, v) = (std::ffi::CString::new(name).unwrap(), std::ffi::CString::new(value).unwrap());
        #[allow(clippy::disallowed_methods)] // inputs: a write, recorded by note_env_written below
        // SAFETY: two NUL-terminated strings without inner NULs (checked
        // above), the name without `=`. Concurrent readers as EnvWriter::set's
        // doc says: the grant's contract, ENV held exclusive by the caller, and
        // glibc's getenv for std's.
        let ok = unsafe { libc::setenv(n.as_ptr(), v.as_ptr(), 1) == 0 };
        // Rust std on WASI keeps its own map (copied from WASI's environ at
        // startup) instead of reading wasi-libc's `environ`. WASI has no `fork`
        // (so std's lock cannot deadlock a child), and `ENV` is held exclusive,
        // so mirroring the write keeps `std::env::var_os` / `vars_os` and
        // wasi-libc's `getenv` in lockstep.
        #[cfg(target_os = "wasi")]
        if ok {
            #[allow(clippy::disallowed_methods)] // inputs: WASI env mirror
            // SAFETY: WASI preview 1 is single-threaded and ENV is held exclusive.
            unsafe {
                std::env::set_var(std::ffi::OsStr::from_bytes(name), std::ffi::OsStr::from_bytes(value));
            }
        }
        if ok {
            robigo_inputs::note_env_written(name);
        }
        ok
    }
}

/// [`EnvWriter::unset`]'s write, for a caller as [`env_set_raw`]'s.
fn env_unset_raw(name: &[u8]) {
    if !env_name_ok(name) {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        win::env_unset_raw(name);
        return;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let n = std::ffi::CString::new(name).unwrap();
        #[allow(clippy::disallowed_methods)] // inputs: a write, recorded by note_env_written below
        // SAFETY: as in env_set_raw: a NUL-terminated name without `=`.
        let ok = unsafe { libc::unsetenv(n.as_ptr()) == 0 };
        if ok {
            #[cfg(target_os = "wasi")]
            #[allow(clippy::disallowed_methods)] // inputs: WASI env mirror
            // SAFETY: as in env_set_raw: single-threaded WASI, ENV held exclusive.
            unsafe {
                std::env::remove_var(std::ffi::OsStr::from_bytes(name));
            }
            robigo_inputs::note_env_written(name);
        }
    }
}

/// Whether `name` is one the C library's `setenv`/`unsetenv` accept: not
/// empty and without `=` (else `EINVAL`), and, as a C string, without NUL
/// (an R string has none).
fn env_name_ok(name: &[u8]) -> bool {
    !name.is_empty() && !name.contains(&b'=') && !name.contains(&0)
}

impl EnvWriter<'_> {
    /// `setenv(name, value, 1) == 0`: set the process's environment
    /// variable `name` to `value`; false for a name `setenv` refuses
    /// (`EINVAL`).
    ///
    /// The environment is process-wide: every isolate (each on its own
    /// thread) sees the change, as every part of a GNU R process does.
    /// - Its readers are the embedder's to keep safe, as
    ///   [`EnvWrites::assume`] states.
    /// - This module's C readers hold [`ENV`] shared, which the writer holds
    ///   exclusive.
    /// - std's readers (`std::env::var`, under std's own lock) read through
    ///   glibc's `getenv`, which tolerates this concurrent `setenv` on glibc
    ///   [`MIN_GLIBC`] and later. On an older one no other isolate lives or
    ///   starts while the writer writes.
    ///
    /// The write is the C library's `setenv`, not `std::env::set_var`: std's
    /// lock is never taken for writing, so a child forked while a std
    /// reader held it still writes (robigo-heap's `fork.rs`).
    pub fn set(&self, name: &[u8], value: &[u8]) -> bool {
        env_set_raw(name, value)
    }

    /// `unsetenv(name)`: remove the process's environment variable `name`;
    /// a name `unsetenv` refuses (`EINVAL`) changes nothing. Readers as for
    /// [`EnvWriter::set`].
    pub fn unset(&self, name: &[u8]) {
        env_unset_raw(name)
    }

    /// `getenv(name) != NULL`: whether the environment has `name`, read
    /// while this writer holds it still.
    pub fn has(&self, name: &[u8]) -> bool {
        if name.contains(&0) {
            return false;
        }
        #[cfg(not(target_os = "windows"))]
        {
            robigo_inputs::var_os(std::ffi::OsStr::from_bytes(name)).is_some()
        }
        #[cfg(target_os = "windows")]
        {
            robigo_inputs::var_os(win::path_from_bytes(name).as_os_str()).is_some()
        }
    }
}

/// What `setlocale(category, "")` would set at GNU R's startup, asked of
/// the C library without setting it (robigo-rt's locale is the isolate's,
/// [`crate::Locale`]; the process's stays "C").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLocale {
    /// `nl_langinfo(CODESET)` of the environment's `LC_CTYPE`, or of "C"
    /// when the C library has no such locale ("ANSI_X3.4-1968" in glibc).
    pub codeset: Vec<u8>,
    /// The categories whose locale the C library does not have, in GNU R's
    /// order (main.c's `setlocale` calls): `LC_CTYPE`, `LC_COLLATE`, ...
    pub failed: Vec<&'static str>,
    /// The names `setlocale(category, NULL)` then gives.
    pub names: LocaleNames,
}

/// The C library's locale category numbers (`LocaleNames` takes them).
#[cfg(not(target_os = "windows"))]
pub mod category {
    pub use libc::{LC_ALL, LC_COLLATE, LC_CTYPE, LC_MESSAGES, LC_MONETARY, LC_NUMERIC, LC_TIME, c_int};
    /// glibc's, which GNU R's `Sys.setlocale` takes when the C library has
    /// them (`#ifdef LC_PAPER`); Darwin and wasi-libc (musl) have neither.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub use libc::{LC_MEASUREMENT, LC_PAPER};
}

#[cfg(target_os = "windows")]
pub use win::category;

/// The C library's category numbers (glibc's `__LC_LAST` of them, `LC_ALL`
/// among them) and names, in its order.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const CATEGORIES: [(libc::c_int, &str); 13] = [
    (libc::LC_CTYPE, "LC_CTYPE"),
    (libc::LC_NUMERIC, "LC_NUMERIC"),
    (libc::LC_TIME, "LC_TIME"),
    (libc::LC_COLLATE, "LC_COLLATE"),
    (libc::LC_MONETARY, "LC_MONETARY"),
    (libc::LC_MESSAGES, "LC_MESSAGES"),
    (libc::LC_ALL, "LC_ALL"),
    (libc::LC_PAPER, "LC_PAPER"),
    (libc::LC_NAME, "LC_NAME"),
    (libc::LC_ADDRESS, "LC_ADDRESS"),
    (libc::LC_TELEPHONE, "LC_TELEPHONE"),
    (libc::LC_MEASUREMENT, "LC_MEASUREMENT"),
    (libc::LC_IDENTIFICATION, "LC_IDENTIFICATION"),
];

/// Darwin's and wasi-libc's (musl's) categories: POSIX's six and `LC_ALL`.
/// On Darwin, the non-`LC_ALL` order matches BSD `setlocale(LC_ALL, NULL)`'s
/// slash-separated composite (`LC_COLLATE/LC_CTYPE/LC_MONETARY/LC_NUMERIC/LC_TIME/LC_MESSAGES`).
#[cfg(target_vendor = "apple")]
const CATEGORIES: [(libc::c_int, &str); 7] = [
    (libc::LC_ALL, "LC_ALL"),
    (libc::LC_COLLATE, "LC_COLLATE"),
    (libc::LC_CTYPE, "LC_CTYPE"),
    (libc::LC_MONETARY, "LC_MONETARY"),
    (libc::LC_NUMERIC, "LC_NUMERIC"),
    (libc::LC_TIME, "LC_TIME"),
    (libc::LC_MESSAGES, "LC_MESSAGES"),
];

#[cfg(target_os = "wasi")]
const CATEGORIES: [(libc::c_int, &str); 7] = [
    (libc::LC_CTYPE, "LC_CTYPE"),
    (libc::LC_NUMERIC, "LC_NUMERIC"),
    (libc::LC_TIME, "LC_TIME"),
    (libc::LC_COLLATE, "LC_COLLATE"),
    (libc::LC_MONETARY, "LC_MONETARY"),
    (libc::LC_MESSAGES, "LC_MESSAGES"),
    (libc::LC_ALL, "LC_ALL"),
];

/// The locale's name per category, as the C library's `setlocale` keeps
/// them (`_nl_global_locale.__names`): what `setlocale(category, NULL)`
/// answers. robigo-rt never sets the process's locale; each isolate keeps
/// the names its R session would have set, and asks the C library to
/// resolve a new one ([`LocaleNames::set`]).
#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleNames {
    /// By the C library's category number (the `LC_ALL` slot unused).
    names: Vec<Vec<u8>>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleNames(win::LocaleNamesInner);

#[cfg(target_os = "windows")]
impl Default for LocaleNames {
    fn default() -> LocaleNames {
        LocaleNames(win::LocaleNamesInner::default_utf8())
    }
}

#[cfg(target_os = "windows")]
impl LocaleNames {
    pub fn c() -> LocaleNames {
        LocaleNames(win::LocaleNamesInner::c())
    }
    pub fn collate(&self) -> &[u8] {
        self.0.collate()
    }
    pub fn get(&self, cat: libc::c_int) -> Vec<u8> {
        self.0.get(cat)
    }
    pub fn set(&mut self, cat: libc::c_int, name: &[u8]) -> Option<Vec<u8>> {
        self.0.set(cat, name)
    }
}

#[cfg(not(target_os = "windows"))]
impl Default for LocaleNames {
    /// GNU R's on the oracle (`LANG=C.UTF-8`): `C.UTF-8` for the
    /// categories its startup sets, `C` for the rest. On Darwin (no `C.UTF-8`
    /// locale), `LC_CTYPE` defaults to `UTF-8` and the rest stay `C`.
    fn default() -> LocaleNames {
        let mut n = LocaleNames::c();
        #[cfg(target_vendor = "apple")]
        {
            n.names[libc::LC_CTYPE as usize] = b"UTF-8".to_vec();
        }
        #[cfg(not(target_vendor = "apple"))]
        for cat in STARTUP_CATEGORIES {
            n.names[cat.1 as usize] = b"C.UTF-8".to_vec();
        }
        n
    }
}

/// The categories GNU R's startup sets from the environment, in its
/// order (main.c's `setlocale(<category>, "")` calls; `LC_PAPER` and
/// `LC_MEASUREMENT` where the C library has them).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const STARTUP_CATEGORIES: [(&str, libc::c_int, libc::c_int); 7] = [
    ("LC_CTYPE", libc::LC_CTYPE, libc::LC_CTYPE_MASK),
    ("LC_COLLATE", libc::LC_COLLATE, libc::LC_COLLATE_MASK),
    ("LC_TIME", libc::LC_TIME, libc::LC_TIME_MASK),
    ("LC_MESSAGES", libc::LC_MESSAGES, libc::LC_MESSAGES_MASK),
    ("LC_MONETARY", libc::LC_MONETARY, libc::LC_MONETARY_MASK),
    ("LC_PAPER", libc::LC_PAPER, libc::LC_PAPER_MASK),
    ("LC_MEASUREMENT", libc::LC_MEASUREMENT, libc::LC_MEASUREMENT_MASK),
];

#[cfg(all(not(target_os = "windows"), not(all(target_os = "linux", target_env = "gnu"))))]
const STARTUP_CATEGORIES: [(&str, libc::c_int, libc::c_int); 5] = [
    ("LC_CTYPE", libc::LC_CTYPE, libc::LC_CTYPE_MASK),
    ("LC_COLLATE", libc::LC_COLLATE, libc::LC_COLLATE_MASK),
    ("LC_TIME", libc::LC_TIME, libc::LC_TIME_MASK),
    ("LC_MESSAGES", libc::LC_MESSAGES, libc::LC_MESSAGES_MASK),
    ("LC_MONETARY", libc::LC_MONETARY, libc::LC_MONETARY_MASK),
];

/// Map a single `LC_*` category number (never `LC_ALL`) to its `LC_*_MASK`
/// bit for `newlocale` / `querylocale`. On Darwin, `LC_MESSAGES` (6) does not
/// match `LC_MESSAGES_MASK` (`1 << 2`), so shifting `1 << cat` is invalid.
#[cfg(not(target_os = "windows"))]
fn category_mask(cat: libc::c_int) -> Option<libc::c_int> {
    Some(match cat {
        libc::LC_CTYPE => libc::LC_CTYPE_MASK,
        libc::LC_NUMERIC => libc::LC_NUMERIC_MASK,
        libc::LC_TIME => libc::LC_TIME_MASK,
        libc::LC_COLLATE => libc::LC_COLLATE_MASK,
        libc::LC_MONETARY => libc::LC_MONETARY_MASK,
        libc::LC_MESSAGES => libc::LC_MESSAGES_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_PAPER => libc::LC_PAPER_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_NAME => libc::LC_NAME_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_ADDRESS => libc::LC_ADDRESS_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_TELEPHONE => libc::LC_TELEPHONE_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_MEASUREMENT => libc::LC_MEASUREMENT_MASK,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        libc::LC_IDENTIFICATION => libc::LC_IDENTIFICATION_MASK,
        _ => return None,
    })
}

/// glibc's `_NL_LOCALE_NAME(category)`: the `nl_langinfo` item of a
/// locale object's name for the category.
#[cfg(all(not(target_os = "windows"), not(target_vendor = "apple")))]
fn nl_locale_name(cat: libc::c_int) -> libc::nl_item {
    (cat << 16) | 0xffff
}

/// Query a category's resolved locale name from a live `locale_t`.
///
/// # Safety
/// `l` must be a valid, non-null `libc::locale_t` alive for this call.
#[cfg(not(target_os = "windows"))]
unsafe fn locale_name_of(cat: libc::c_int, l: libc::locale_t) -> Option<Vec<u8>> {
    #[cfg(target_vendor = "apple")]
    {
        let mask = category_mask(cat)?;
        // SAFETY: `l` is live and `mask` is a single valid `LC_*_MASK`.
        let p = unsafe { libc::querylocale(mask, l) };
        if p.is_null() {
            return None;
        }
        // SAFETY: non-null NUL-terminated name owned by `l`.
        let b = unsafe { std::ffi::CStr::from_ptr(p) }.to_bytes();
        Some(if b == b"POSIX" { b"C".to_vec() } else { b.to_vec() })
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        // SAFETY: `l` is live; `nl_langinfo_l` reads the category's name.
        let p = unsafe { libc::nl_langinfo_l(nl_locale_name(cat), l) };
        (!p.is_null()).then(|| {
            // SAFETY: non-null NUL-terminated name owned by `l`.
            unsafe { std::ffi::CStr::from_ptr(p) }.to_bytes().to_vec()
        })
    }
}

#[cfg(not(target_os = "windows"))]
impl LocaleNames {
    /// Every category "C" (a process's names before any `setlocale`).
    pub fn c() -> LocaleNames {
        LocaleNames { names: vec![b"C".to_vec(); CATEGORIES.len()] }
    }

    /// The `LC_COLLATE` category name.
    pub fn collate(&self) -> &[u8] {
        &self.names[libc::LC_COLLATE as usize]
    }

    /// `setlocale(cat, NULL)`: the category's name; for `LC_ALL` the one
    /// name when every category has it, else glibc's composite
    /// `LC_CTYPE=...;LC_NUMERIC=...;...` (on Darwin, BSD's slash-separated
    /// `LC_COLLATE/LC_CTYPE/LC_MONETARY/LC_NUMERIC/LC_TIME/LC_MESSAGES`).
    // (glibc: setlocale.c:new_composite_name; Darwin: Libc setlocale.c)
    pub fn get(&self, cat: libc::c_int) -> Vec<u8> {
        assert!(CATEGORIES.iter().any(|c| c.0 == cat), "robigo: locale category {cat} is not the C library's");
        if cat != libc::LC_ALL {
            return self.names[cat as usize].clone();
        }
        let first = &self.names[libc::LC_CTYPE as usize];
        let same = CATEGORIES.iter().filter(|c| c.0 != libc::LC_ALL).all(|c| self.names[c.0 as usize] == *first);
        if same {
            return if first == b"POSIX" { b"C".to_vec() } else { first.clone() };
        }
        let mut s = Vec::new();
        #[cfg(target_vendor = "apple")]
        {
            for (c, _) in CATEGORIES.iter().filter(|c| c.0 != libc::LC_ALL) {
                s.extend_from_slice(&self.names[*c as usize]);
                s.push(b'/');
            }
            s.pop();
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            for (c, name) in CATEGORIES.iter().filter(|c| c.0 != libc::LC_ALL) {
                s.extend_from_slice(name.as_bytes());
                s.push(b'=');
                s.extend_from_slice(&self.names[*c as usize]);
                s.push(b';');
            }
            s.pop();
        }
        s
    }

    /// `setlocale(cat, name)` for one category (not `LC_ALL`): the name the
    /// C library resolves `name` to (the environment's for "", "C" for
    /// "POSIX"), set and returned; `None`, nothing set, when it has no such
    /// locale.
    pub fn set(&mut self, cat: libc::c_int, name: &[u8]) -> Option<Vec<u8>> {
        let new = resolve(cat, name)?;
        self.names[cat as usize] = new.clone();
        Some(new)
    }
}

/// In wasi-libc (musl), `newlocale` accepts `"C.UTF-8"`/`"C.utf8"` for every
/// category, but musl only tracks a distinct locale struct for `LC_CTYPE` and
/// leaves `LC_COLLATE`/`LC_TIME`/`LC_MONETARY`/`LC_MESSAGES` pointing at the
/// null `"C"` slot, so `nl_langinfo_l(_NL_LOCALE_NAME(cat), l)` reports `"C"`.
/// Preserve `"C.UTF-8"` when `newlocale` accepted `"C.UTF-8"`/`"C.utf8"` so
/// `Sys.getlocale()` matches POSIX and pure-Rust ICU root collation (`robigo-text`)
/// activates under `C.UTF-8` just as on glibc.
#[cfg(target_os = "wasi")]
fn wasi_preserve_c_utf8(cat: libc::c_int, requested: &[u8], resolved: Vec<u8>) -> Vec<u8> {
    if resolved != b"C" {
        return resolved;
    }
    // Callers hold `ENV` shared across both `newlocale(mask, "")` and this
    // lookup, while WASI env writers (`env_set_raw`/`env_unset_raw`) mirror
    // `libc::setenv` into `std::env` under exclusive `ENV` (single-threaded
    // WASI preview 1), so these reads match what `newlocale` saw.
    let effective = if !requested.is_empty() {
        Some(requested.to_vec())
    } else {
        let cat_env = CATEGORIES.iter().find(|c| c.0 == cat).map(|c| c.1);
        let get = |k: &str| robigo_inputs::var_os(k).filter(|v| !v.is_empty()).map(|v| v.as_encoded_bytes().to_vec());
        get("LC_ALL").or_else(|| cat_env.and_then(get)).or_else(|| get("LANG"))
    };
    if matches!(effective.as_deref(), Some(b"C.UTF-8" | b"C.utf8")) { b"C.UTF-8".to_vec() } else { resolved }
}

/// The name a `newlocale` of the category for `name` has (`None` when the
/// C library has no such locale).
#[cfg(not(target_os = "windows"))]
fn resolve(cat: libc::c_int, name: &[u8]) -> Option<Vec<u8>> {
    let mask = category_mask(cat).expect("robigo: locale category is not one of the C library's");
    // (newlocale reads a composite `LC_CTYPE=...;...` for any mask, which
    // setlocale of one category refuses)
    if name.contains(&b';') {
        return None;
    }
    let req = name;
    let name = std::ffi::CString::new(name).ok()?;
    // newlocale(mask, "") reads the environment
    let _env = env_read();
    let l = newlocale_base(mask, &name);
    // SAFETY: `l` is a new object made from a NUL-terminated name and no
    // base; locale_name_of reads its name, copied before the object is freed.
    unsafe {
        if l.is_null() {
            return None;
        }
        let r = locale_name_of(cat, l);
        libc::freelocale(l);
        #[cfg(target_os = "wasi")]
        let r = r.map(|v| wasi_preserve_c_utf8(cat, req, v));
        #[cfg(not(target_os = "wasi"))]
        let _ = req;
        r
    }
}

/// On macOS, probe `MB_CUR_MAX_L(l)` (via `capi.c`'s `robigo_rtcore_mb_cur_max_l`)
/// when `nl_langinfo_l(CODESET, l)` returns `""` so `normalize_codeset` can
/// identify UTF-8 locales (`MB_CUR_MAX == 4 | 6`).
///
/// # Safety
/// `l` must be a valid, non-null `libc::locale_t` owned by the caller;
/// `MB_CUR_MAX_L` only reads the locale object and does not retain it.
#[cfg(target_os = "macos")]
unsafe fn macos_mb_cur_max_l(l: libc::locale_t) -> Option<usize> {
    unsafe extern "C" {
        fn robigo_rtcore_mb_cur_max_l(loc: libc::locale_t) -> libc::c_int;
    }
    // SAFETY: caller guarantees `l` is a valid, live `locale_t`.
    usize::try_from(unsafe { robigo_rtcore_mb_cur_max_l(l) }).ok()
}

/// Normalize a locale's `CODESET` string: on macOS, GNU R (`platform.c:R_check_locale`)
/// treats an empty `CODESET` with `MB_CUR_MAX == 4` or `6` as UTF-8.
// R: platform.c:R_check_locale
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn normalize_codeset(cs: Vec<u8>, mb_cur_max: Option<usize>) -> Vec<u8> {
    if cs.is_empty() && matches!(mb_cur_max, Some(4 | 6)) { b"UTF-8".to_vec() } else { cs }
}

/// An `LC_COLLATE` locale of the C library, for `strcoll` in it
/// (`strcoll_l`) without setting the process's locale: what GNU R's
/// `Scollate` compares with when no ICU collator is in use.
#[cfg(not(target_os = "windows"))]
pub struct CollateLocale(libc::locale_t);

#[cfg(target_os = "windows")]
pub struct CollateLocale(win::CollateLocaleInner);

#[cfg(target_os = "windows")]
impl CollateLocale {
    pub fn new(name: &[u8]) -> Option<CollateLocale> {
        win::CollateLocaleInner::new(name).map(CollateLocale)
    }
    pub fn strcoll(&self, a: &[u8], b: &[u8]) -> std::cmp::Ordering {
        self.0.strcoll(a, b)
    }
}

// POSIX.1-2008's strcoll_l (glibc's string.h), which the libc crate does
// not bind for Linux.
#[cfg(not(target_os = "windows"))]
unsafe extern "C" {
    fn strcoll_l(a: *const libc::c_char, b: *const libc::c_char, l: libc::locale_t) -> libc::c_int;
}

#[cfg(not(target_os = "windows"))]
impl CollateLocale {
    /// The `LC_COLLATE` locale `name` (`None` when the C library has no
    /// such locale, or for a composite name, which one category refuses).
    pub fn new(name: &[u8]) -> Option<CollateLocale> {
        if name.contains(&b';') {
            return None;
        }
        let name = std::ffi::CString::new(name).ok()?;
        // newlocale(mask, "") reads the environment
        let _env = env_read();
        // (a new object from a NUL-terminated name and no base, owned here
        // and freed in Drop)
        let l = newlocale_base(libc::LC_COLLATE_MASK, &name);
        (!l.is_null()).then_some(CollateLocale(l))
    }

    /// `strcoll(a, b)` in this locale (`a` and `b` without NULs, as a
    /// CHARSXP's bytes are). A sort calls it O(n log n) times, so strings
    /// shorter than [`NUL_BUF`] get their terminating NUL in a stack
    /// buffer, not a heap allocation (GNU R's `Scollate` passes the
    /// CHARSXP's own NUL-terminated bytes).
    pub fn strcoll(&self, a: &[u8], b: &[u8]) -> std::cmp::Ordering {
        with_nul(a, |a| {
            with_nul(b, |b| {
                // SAFETY: two NUL-terminated strings and a live locale
                // object owned by `self`; strcoll_l only reads them.
                unsafe { strcoll_l(a.as_ptr(), b.as_ptr(), self.0) }.cmp(&0)
            })
        })
    }
}

/// The stack buffer [`with_nul`] uses for a string shorter than this.
#[cfg_attr(target_os = "windows", allow(dead_code))]
const NUL_BUF: usize = 256;

/// `f` of `s` with a terminating NUL: in a stack buffer when it fits, in a
/// `CString` otherwise. `s` has no NUL (a CHARSXP's bytes).
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn with_nul<R>(s: &[u8], f: impl FnOnce(&std::ffi::CStr) -> R) -> R {
    if s.len() < NUL_BUF {
        let mut buf = [0u8; NUL_BUF];
        buf[..s.len()].copy_from_slice(s);
        f(std::ffi::CStr::from_bytes_with_nul(&buf[..=s.len()]).expect("a CHARSXP has no NUL"))
    } else {
        f(&std::ffi::CString::new(s).expect("a CHARSXP has no NUL"))
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for CollateLocale {
    fn drop(&mut self) {
        // SAFETY: the object newlocale returned, freed once.
        unsafe {
            libc::freelocale(self.0);
        }
    }
}

/// `nl_langinfo(CODESET)` of the `LC_CTYPE` locale `name` (`None` when the
/// C library has no such locale): what `R_check_locale` reads after a
/// `setlocale(LC_CTYPE, name)` (on macOS an empty one with `MB_CUR_MAX`
/// 4 or 6 is UTF-8, as [`env_locale`]'s).
pub fn ctype_codeset(name: &[u8]) -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    {
        return win::ctype_codeset(name);
    }
    #[cfg(not(target_os = "windows"))]
    {
        // (as `resolve`: no composite name for one category)
        if name.contains(&b';') {
            return None;
        }
        let name = std::ffi::CString::new(name).ok()?;
        // newlocale(mask, "") reads the environment
        let _env = env_read();
        // SAFETY: newlocale makes a new object from a NUL-terminated name and no
        // base; nl_langinfo_l reads its codeset, copied before the object is freed.
        unsafe {
            let l = newlocale_base(libc::LC_CTYPE_MASK, &name);
            if l.is_null() {
                return None;
            }
            let p = raw_nl_langinfo_l(libc::CODESET, l);
            let r = (!p.is_null()).then(|| {
                let cs = std::ffi::CStr::from_ptr(p).to_bytes().to_vec();
                #[cfg(target_os = "macos")]
                let mb = if cs.is_empty() { macos_mb_cur_max_l(l) } else { None };
                #[cfg(not(target_os = "macos"))]
                let mb = None;
                normalize_codeset(cs, mb)
            });
            libc::freelocale(l);
            r
        }
    }
}

/// [`EnvLocale`] of the process's environment.
// R: main.c:setup_Rmainloop (the setlocale calls), platform.c:R_check_locale
pub fn env_locale() -> EnvLocale {
    #[cfg(target_os = "windows")]
    {
        return win::env_locale();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut failed = Vec::new();
        let mut codeset = None;
        let mut names = LocaleNames::c();
        // newlocale(mask, "") reads LC_ALL, LC_* and LANG through getenv
        let _env = env_read();
        for (name, cat, mask) in STARTUP_CATEGORIES {
            // SAFETY: newlocale makes a new object from a NUL-terminated name
            // (the environment's, "") and no base; nl_langinfo_l and (on macOS)
            // macos_mb_cur_max_l read its codeset, max multibyte width, and name
            // while `l` is alive, each string copied before `freelocale(l)` frees
            // it once.
            unsafe {
                let l = newlocale_base(mask, c"");
                if l.is_null() {
                    failed.push(name);
                    continue;
                }
                if mask == libc::LC_CTYPE_MASK {
                    let p = raw_nl_langinfo_l(libc::CODESET, l);
                    if !p.is_null() {
                        let cs = std::ffi::CStr::from_ptr(p).to_bytes().to_vec();
                        #[cfg(target_os = "macos")]
                        let mb = if cs.is_empty() { macos_mb_cur_max_l(l) } else { None };
                        #[cfg(not(target_os = "macos"))]
                        let mb = None;
                        codeset = Some(normalize_codeset(cs, mb));
                    }
                }
                if let Some(resolved) = locale_name_of(cat, l) {
                    #[cfg(target_os = "wasi")]
                    let resolved = wasi_preserve_c_utf8(cat, b"", resolved);
                    names.names[cat as usize] = resolved;
                }
                libc::freelocale(l);
            }
        }
        let codeset = codeset.unwrap_or_else(|| {
            // SAFETY: "C" always exists; read (including macOS `macos_mb_cur_max_l`
            // while `l` is alive) and freed as above.
            unsafe {
                let l = newlocale_base(libc::LC_CTYPE_MASK, c"C");
                if l.is_null() {
                    b"ANSI_X3.4-1968".to_vec()
                } else {
                    let p = raw_nl_langinfo_l(libc::CODESET, l);
                    let v = if p.is_null() {
                        b"ANSI_X3.4-1968".to_vec()
                    } else {
                        std::ffi::CStr::from_ptr(p).to_bytes().to_vec()
                    };
                    #[cfg(target_os = "macos")]
                    let mb = if v.is_empty() { macos_mb_cur_max_l(l) } else { None };
                    #[cfg(not(target_os = "macos"))]
                    let mb = None;
                    libc::freelocale(l);
                    normalize_codeset(v, mb)
                }
            }
        });
        EnvLocale { codeset, failed, names }
    }
}

/// A conversion descriptor of the C library's `iconv(3)` (glibc's, which
/// GNU R's `Riconv_open` and `Riconv` call on Linux). Closed when dropped.
/// Not `Send`: a descriptor carries conversion state.
#[cfg(not(target_os = "windows"))]
pub struct Iconv {
    cd: libc::iconv_t,
    /// The `LC_CTYPE` the conversions run in (the isolate's: `C.UTF-8` or
    /// `C`), which glibc's transliteration (`//TRANSLIT`) reads: a locale
    /// object made once and never freed.
    loc: libc::locale_t,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(target_os = "windows")]
pub struct Iconv {
    inner: win::WinIconv,
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Why [`Iconv::open`] made no descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconvOpenError {
    /// `iconv_open` failed (any errno: GNU R's `Riconv_open` callers report
    /// every failure as an unsupported conversion), or a name holds a NUL
    /// (which no R string does).
    Unsupported,
    /// The C library has no locale object for the conversions' `LC_CTYPE`
    /// (robigo's own failure: GNU R converts in its process's locale).
    NoLocale,
}

/// Why a call of [`Iconv::iconv`] stopped before the end of its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconvStop {
    /// `E2BIG`: no room left in the output.
    TooBig,
    /// `EILSEQ`: an invalid sequence, or one the target cannot represent.
    Illegal,
    /// `EINVAL`: an incomplete sequence at the end of the input.
    Incomplete,
}

#[cfg(target_os = "macos")]
#[link(name = "iconv")]
unsafe extern "C" {
    fn iconv_open(tocode: *const libc::c_char, fromcode: *const libc::c_char) -> libc::iconv_t;
    fn iconv(
        cd: libc::iconv_t,
        inbuf: *mut *mut libc::c_char,
        inbytesleft: *mut libc::size_t,
        outbuf: *mut *mut libc::c_char,
        outbytesleft: *mut libc::size_t,
    ) -> libc::size_t;
    fn iconv_close(cd: libc::iconv_t) -> libc::c_int;
}

#[cfg(target_os = "windows")]
impl Iconv {
    pub fn open(to: &[u8], from: &[u8], utf8: bool) -> Result<Iconv, IconvOpenError> {
        win::WinIconv::open(to, from, utf8).map(|inner| Iconv { inner, _not_send: std::marker::PhantomData })
    }
    pub fn iconv(&mut self, input: Option<&[u8]>, out: &mut [u8]) -> (usize, usize, Option<IconvStop>) {
        self.inner.iconv(input, out)
    }
}

#[cfg(not(target_os = "windows"))]
impl Iconv {
    /// `iconv_open(to, from)` with the calling thread in the `LC_CTYPE`
    /// `utf8` names (`C.UTF-8`, else `C`), as GNU R's process is in its
    /// locale: None when the C library has no such conversion. (It may load
    /// a gconv module, whose search reads GCONV_PATH: under the
    /// environment's shared lock.)
    pub fn open(to: &[u8], from: &[u8], utf8: bool) -> Result<Iconv, IconvOpenError> {
        use IconvOpenError::*;
        let cstr = |b: &[u8]| std::ffi::CString::new(b).map_err(|_| Unsupported);
        let (t, f) = (cstr(to)?, cstr(from)?);
        // (the locale first: its one-time newlocale takes the environment's
        // lock itself, which does not nest)
        let loc = if utf8 { c_utf8() } else { c_locale() }.ok_or(NoLocale)?;
        let _loc = ThreadLocale::switch(loc).ok_or(NoLocale)?;
        let _env = env_read();
        #[cfg(target_os = "macos")]
        // SAFETY: two NUL-terminated strings; iconv_open returns a new
        // descriptor or (iconv_t)-1.
        let cd = unsafe { iconv_open(t.as_ptr(), f.as_ptr()) };
        #[cfg(not(target_os = "macos"))]
        // SAFETY: two NUL-terminated strings; iconv_open returns a new
        // descriptor or (iconv_t)-1.
        let cd = unsafe { libc::iconv_open(t.as_ptr(), f.as_ptr()) };
        if cd as isize == -1 {
            return Err(Unsupported);
        }
        Ok(Iconv { cd, loc, _not_send: std::marker::PhantomData })
    }

    /// `iconv(cd, &inbuf, &inb, &outbuf, &outb)` with the input `input`
    /// (None: NULL, the reset to the initial state, whose shift sequence
    /// it writes) and the output `out` (its length is `outb`): the bytes
    /// read and written, and why it stopped when it returned -1.
    pub fn iconv(&mut self, input: Option<&[u8]>, out: &mut [u8]) -> (usize, usize, Option<IconvStop>) {
        // (uselocale fails only for an invalid locale object, and `open`
        // switched to this one)
        let _loc = ThreadLocale::switch(self.loc).expect("robigo: uselocale refused a locale it took before");
        let mut op = out.as_mut_ptr().cast::<libc::c_char>();
        let mut ol = out.len();
        let (r, read) = match input {
            None => {
                #[cfg(target_os = "macos")]
                // SAFETY: a live descriptor; a NULL input asks for the
                // reset; the output is `ol` writable bytes from `op`.
                let r = unsafe { iconv(self.cd, std::ptr::null_mut(), std::ptr::null_mut(), &mut op, &mut ol) };
                #[cfg(not(target_os = "macos"))]
                // SAFETY: a live descriptor; a NULL input asks for the
                // reset; the output is `ol` writable bytes from `op`.
                let r = unsafe { libc::iconv(self.cd, std::ptr::null_mut(), std::ptr::null_mut(), &mut op, &mut ol) };
                (r, 0)
            }
            Some(inp) => {
                let mut ip = inp.as_ptr().cast::<libc::c_char>().cast_mut();
                let mut il = inp.len();
                #[cfg(target_os = "macos")]
                // SAFETY: a live descriptor; the input is `il` readable
                // bytes from `ip` (iconv does not write through it), the
                // output `ol` writable bytes from `op`.
                let r = unsafe { iconv(self.cd, &mut ip, &mut il, &mut op, &mut ol) };
                #[cfg(not(target_os = "macos"))]
                // SAFETY: a live descriptor; the input is `il` readable
                // bytes from `ip` (iconv does not write through it), the
                // output `ol` writable bytes from `op`.
                let r = unsafe { libc::iconv(self.cd, &mut ip, &mut il, &mut op, &mut ol) };
                (r, inp.len() - il)
            }
        };
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        let written = out.len() - ol;
        if r != usize::MAX {
            return (read, written, None);
        }
        let stop = match errno {
            libc::E2BIG => IconvStop::TooBig,
            libc::EILSEQ => IconvStop::Illegal,
            libc::EINVAL => IconvStop::Incomplete,
            // (iconv(3) documents only the three above)
            _ => {
                debug_assert!(false, "robigo: iconv() failed with errno {errno}");
                IconvStop::Incomplete
            }
        };
        (read, written, Some(stop))
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for Iconv {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        // SAFETY: a descriptor iconv_open made, closed once.
        unsafe {
            iconv_close(self.cd);
        }
        #[cfg(not(target_os = "macos"))]
        // SAFETY: a descriptor iconv_open made, closed once.
        unsafe {
            libc::iconv_close(self.cd);
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn bindtextdomain(domainname: *const libc::c_char, dirname: *const libc::c_char) -> *mut libc::c_char;
}

#[cfg(unix)]
/// The C library's default directory of message catalogues
/// (`_nl_default_dirname`): what `bindtextdomain(domain, NULL)` gives for a
/// domain nothing has bound (glibc: `LOCALEDIR`, e.g. "/usr/share/locale");
/// `None` if the C library answers NULL (or on macOS where libSystem has no
/// libintl). Only asked, never set: robigo keeps its own bindings per isolate.
pub fn default_textdomain_dir() -> Option<Vec<u8>> {
    // a domain name no one else can have bound: the process's id and this
    // function's address
    let name = std::ffi::CString::new(format!(
        "robigo-unbound-{}-{:x}",
        robigo_inputs::pid(robigo_inputs::Why::process(
            "a text domain name nothing binds",
            "a lookup's key, never kept"
        )),
        default_textdomain_dir as fn() -> Option<Vec<u8>> as usize
    ))
    .unwrap();
    // (libintl may read the environment)
    let _env = env_read();
    // SAFETY: prefer libc's bindtextdomain via RTLD_NEXT so interposition in
    // robigo-rtapi never recurses, falling back to the linked symbol on glibc
    // when no interposer is present (e.g. unit tests); with a NULL dirname,
    // bindtextdomain only reads its table and returns a string it owns.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"bindtextdomain".as_ptr());
        let p = if !next.is_null() {
            let f: unsafe extern "C" fn(*const libc::c_char, *const libc::c_char) -> *mut libc::c_char =
                std::mem::transmute(next);
            f(name.as_ptr(), std::ptr::null())
        } else {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            {
                bindtextdomain(name.as_ptr(), std::ptr::null())
            }
            #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
            {
                std::ptr::null_mut()
            }
        };
        (!p.is_null()).then(|| std::ffi::CStr::from_ptr(p).to_bytes().to_vec())
    }
}

// ---- the session's temporary directory (R_TempDir) --------------------------

/// `R_CleanTempDir()`'s removal of the session's temporary directory
/// `dir` (its isolate's, [`crate::Cx::clean_temp_dir`]: R_CleanUp's, on
/// every orderly end of robigo-rt, or the isolate's drop; not after a panic
/// past the session's reset or an abort).
// R: platform.c:R_CleanTempDir
pub fn remove_temp_dir(dir: &[u8]) {
    remove_tree(dir);
}

/// `R_CleanTempDir`'s removal of `dir`: `R_unlink(dir, recursive = TRUE,
/// force = TRUE)`. (GNU R runs `rm -Rf '<dir>'` through `/bin/sh` when the
/// name allows, for the speed some file systems give it; the result is the
/// same, and a shell would add its own messages on stderr, which depend on
/// which shell `/bin/sh` is: bash warns of an `LC_ALL` it cannot set, dash
/// does not.)
// R: platform.c:R_CleanTempDir
fn remove_tree(dir: &[u8]) {
    #[cfg(not(target_os = "windows"))]
    let p = std::path::Path::new(std::ffi::OsStr::from_bytes(dir));
    #[cfg(target_os = "windows")]
    let owned = win::path_from_bytes(dir);
    #[cfg(target_os = "windows")]
    let p = owned.as_path();
    r_unlink(p, true, true);
}

/// `chmod(path, mode | bits)` of `path`, whose `lstat` is `m`, its failure
/// ignored (`R_unlink`'s `force`). WASI's files have no permission bits;
/// on Windows clear the read-only attribute.
fn add_mode(path: &std::path::Path, m: &std::fs::Metadata, bits: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(m.permissions().mode() | bits));
    }
    #[cfg(target_os = "windows")]
    {
        let _ = bits;
        let mut perms = m.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    #[cfg(target_os = "wasi")]
    let _ = (path, m, bits);
}

/// `R_unlink(name, recursive, force)`: the number of entries it could not
/// remove (0 also when `name` did not exist).
// R: platform.c:R_unlink
pub fn r_unlink(name: &std::path::Path, recursive: bool, force: bool) -> usize {
    if name.as_os_str() == "." || name.as_os_str() == ".." {
        return 0;
    }
    // lstat: a broken symbolic link is still removed
    let md = robigo_inputs::symlink_metadata(name);
    if let Ok(m) = &md
        && force
    {
        add_mode(name, m, 0o200);
    }
    if let Ok(m) = &md
        && recursive
        && m.file_type().is_dir()
    {
        let mut ans = 0;
        match robigo_inputs::read_dir(name) {
            Ok(entries) => {
                for e in entries.flatten() {
                    let p = e.path();
                    match robigo_inputs::symlink_metadata(&p) {
                        Ok(sm) if sm.file_type().is_dir() => {
                            if force {
                                add_mode(&p, &sm, 0o300);
                            }
                            ans += r_unlink(&p, recursive, force);
                        }
                        sm => {
                            if force && let Ok(sm) = sm {
                                add_mode(&p, &sm, 0o200);
                            }
                            ans += robigo_inputs::remove_file(&p).is_err() as usize;
                        }
                    }
                }
            }
            // we were unable to read a dir
            Err(_) => ans += 1,
        }
        ans += std::fs::remove_dir(name).is_err() as usize;
        return ans;
    }
    // (unlink: 0 if it succeeded or `name` did not exist)
    let r = robigo_inputs::remove_file(name);
    (r.is_err() && md.is_ok()) as usize
}

/// `R_isWriteableDir(path)`: an existing directory this user may write
/// (`stat`, then `access(path, W_OK)`); false for None.
// R: sysutils.c:R_isWriteableDir
pub fn is_writeable_dir(path: Option<&[u8]>) -> bool {
    path.is_some_and(robigo_inputs::writeable_dir)
}

/// The C library's `errno` (the thread's).
pub fn errno() -> i32 {
    #[cfg(target_os = "windows")]
    {
        win::errno()
    }
    #[cfg(not(target_os = "windows"))]
    // SAFETY: errno_ptr gives the calling thread's errno, valid for
    // the thread's life.
    unsafe {
        *errno_ptr()
    }
}

/// Set the C library's `errno` (the thread's): what a C function robigo
/// ports leaves there, for C code that reads it after calling back into
/// robigo (glibc's stdio, connections/stdio.rs).
pub fn set_errno(e: i32) {
    #[cfg(target_os = "windows")]
    {
        win::set_errno(e);
    }
    #[cfg(not(target_os = "windows"))]
    // SAFETY: as for `errno`.
    unsafe {
        *errno_ptr() = e;
    }
}

/// What `fstat(2)` says of an open file (glibc's `_IO_file_stat`, which
/// GNU R's `isDir` and `shouldBuffer` call too): Rust's `File::metadata`
/// is `statx`, with probes and a fallback of its own.
pub struct FileStat {
    pub is_reg: bool,
    pub is_chr: bool,
    pub is_dir: bool,
    pub blksize: u64,
    pub size: u64,
}

/// `fstat(fd)` of `f`'s descriptor.
pub fn fstat(f: &std::fs::File) -> std::io::Result<FileStat> {
    #[cfg(target_os = "windows")]
    {
        return win::fstat(f);
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a zeroed `struct stat` is valid (plain integers).
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstat writes `st` for an open descriptor, which `f` holds for
        // the call.
        if unsafe { libc::fstat(f.as_raw_fd(), &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fmt = st.st_mode & libc::S_IFMT;
        Ok(FileStat {
            is_reg: fmt == libc::S_IFREG,
            is_chr: fmt == libc::S_IFCHR,
            is_dir: fmt == libc::S_IFDIR,
            blksize: st.st_blksize as u64,
            size: st.st_size as u64,
        })
    }
}

/// `close(fd)` of `f`'s descriptor, with its result: a dropped `File`
/// closes without one (glibc's `fclose` returns `close`'s failure,
/// libio/fileops.c `_IO_new_file_close_it`).
pub fn close_file(f: std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        return win::close_file(f);
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::fd::IntoRawFd;
        let fd = f.into_raw_fd();
        // SAFETY: `into_raw_fd` gave up the descriptor, which nothing else owns,
        // so closing it here is its one close.
        if unsafe { libc::close(fd) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
}

#[cfg(unix)]
/// `mkdtemp(template)`: the directory made from `template` (its trailing
/// `XXXXXX` replaced), or None when it could not be.
#[track_caller]
pub fn mkdtemp(template: &[u8], why: robigo_inputs::Why) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    robigo_inputs::volatile(robigo_inputs::Kind::TempDir, why);
    let mut buf = std::ffi::CString::new(template).ok()?.into_bytes_with_nul();
    #[allow(clippy::disallowed_methods)] // inputs: recorded as volatile above
    // SAFETY: a writable NUL-terminated buffer, which mkdtemp rewrites in
    // place (the same length).
    let r = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) };
    if r.is_null() {
        return None;
    }
    buf.pop();
    robigo_inputs::note_path_written(std::path::Path::new(std::ffi::OsStr::from_bytes(&buf)));
    Some(buf)
}

#[cfg(target_os = "windows")]
#[track_caller]
pub fn mkdtemp(template: &[u8], why: robigo_inputs::Why) -> Option<Vec<u8>> {
    win::mkdtemp(template, why)
}

/// The C library's `srand(seed)`: the process's `rand()` sequence seeded.
pub fn srand(seed: u32) {
    // SAFETY: srand takes the C library's own lock for its state.
    unsafe { libc::srand(seed) }
}

/// The C library's `rand()` (its lock held for its state), a volatile
/// input of `why`.
#[track_caller]
pub fn rand(why: robigo_inputs::Why) -> i32 {
    robigo_inputs::volatile(robigo_inputs::Kind::Random, why);
    #[allow(clippy::disallowed_methods)] // inputs: recorded as volatile above
    // SAFETY: as for srand.
    let r = unsafe { libc::rand() };
    r
}

/// POSIX `wctype_l(name, loc)` in the isolate's `LC_CTYPE` (`C.UTF-8` or `C`),
/// independent of the ambient process/thread locale.
pub fn wctype_in_locale(name: &std::ffi::CStr, utf8: bool) -> libc::c_ulong {
    #[cfg(target_os = "windows")]
    {
        return win::wctype_in_locale(name, utf8);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let Some(loc) = (if utf8 { c_utf8() } else { c_locale() }) else {
            return 0;
        };
        // SAFETY: `name` is a NUL-terminated C string and `loc` is a live `locale_t`.
        (unsafe { wctype_l(name.as_ptr(), loc) }) as libc::c_ulong
    }
}

/// POSIX `iswctype_l(wc, desc, loc)` in the isolate's `LC_CTYPE` (`C.UTF-8` or
/// `C`), independent of the ambient process/thread locale.
///
/// # Safety
/// `desc` must be `0` or a descriptor previously returned by
/// [`wctype_in_locale`] for the same `utf8` locale.
pub unsafe fn iswctype_in_locale(wc: u32, desc: libc::c_ulong, utf8: bool) -> libc::c_int {
    #[cfg(target_os = "windows")]
    // SAFETY: caller's contract.
    return unsafe { win::iswctype_in_locale(wc, desc, utf8) };
    #[cfg(not(target_os = "windows"))]
    {
        if desc == 0 {
            return 0;
        }
        let Some(loc) = (if utf8 { c_utf8() } else { c_locale() }) else {
            return 0;
        };
        // SAFETY: caller guarantees `desc` came from `wctype_in_locale` for `loc`,
        // and `loc` is a live `locale_t`.
        unsafe { iswctype_l(wc as RawWint, desc as RawWctype, loc) }
    }
}

// WASI (wasi-libc): what its C library does not have. It has no password or
// group database, no user ids, no `umask`, no signals, no processes to
// signal, no `mkdtemp`, no libintl and no time zones but UTC; each arm says
// what GNU R built without the feature does, or answers as that C library
// would.

/// The zone `TZ` names (None: unset) is UTC to wasi-libc, the only zone it
/// converts in, under the name it gives (`tzname` "UTC",
/// [`current_tzname`]): unset or empty (no system zone: UTC), and the
/// spellings that GNU R 4.6.2 with glibc and tzdata converts with offset 0
/// and names "UTC" (`format(x, "%Z")`). Those it names otherwise ("GMT",
/// "Etc/GMT", "GMT0", "UCT", "Zulu", "Universal", "Greenwich", ...) are
/// refused: converted here they would print "UTC".
#[cfg(target_os = "wasi")]
fn wasi_zone_is_utc(tz: Option<&[u8]>) -> bool {
    matches!(tz, None | Some(b"" | b"UTC" | b"UTC0" | b"Etc/UTC" | b"Etc/UCT" | b"Etc/Zulu" | b"Etc/Universal"))
}

/// WASI has no `tzset`: wasi-libc's zone is UTC whatever `TZ` says
/// ([`wasi_zone_is_utc`] keeps every conversion to UTC).
#[cfg(target_os = "wasi")]
unsafe fn tzset() {}

/// UTC's `tzname`, the only zone wasi-libc has (static names, so the same
/// pointers each time).
#[cfg(target_os = "wasi")]
unsafe fn current_tzname() -> [*const libc::c_char; 2] {
    [c"UTC".as_ptr(), c"UTC".as_ptr()]
}

/// WASI has no password database: no entry (`R_ExpandFileName_unix` then
/// keeps `~` as it is, as GNU R does when `getpwnam` finds none).
#[cfg(target_os = "wasi")]
pub fn passwd_home(_user: Option<&[u8]>) -> Option<Vec<u8>> {
    None
}

/// WASI has no password database: no entry ("unknown" in `Sys.info()`, as
/// GNU R built without `getpwuid`).
#[cfg(target_os = "wasi")]
pub fn passwd_name(_uid: u32) -> Option<Vec<u8>> {
    None
}

/// WASI has no group database: no entry.
#[cfg(target_os = "wasi")]
pub fn group_name(_gid: u32) -> Option<Vec<u8>> {
    None
}

/// WASI has no login name.
#[cfg(target_os = "wasi")]
pub fn login_name() -> Option<Vec<u8>> {
    None
}

/// WASI has no user ids: `(uid_t)-1`, POSIX's "no user", which no database
/// entry has ([`passwd_name`] has none on WASI anyway).
#[cfg(target_os = "wasi")]
pub fn uid() -> u32 {
    u32::MAX
}

/// See [`uid`].
#[cfg(target_os = "wasi")]
pub fn euid() -> u32 {
    u32::MAX
}

/// Whether the C library has `umask` (GNU R's `HAVE_UMASK`): Unix only.
/// Without it `Sys.umask` warns "insufficient OS support on this platform"
/// and gives 0, and `Sys.chmod` masks with 0 (platform.c).
pub const HAVE_UMASK: bool = cfg!(unix);

/// No `umask` on WASI or Windows ([`HAVE_UMASK`]): 0, GNU R's value without it.
#[cfg(not(unix))]
pub fn umask_get() -> u32 {
    0
}

/// No `umask` on WASI or Windows ([`HAVE_UMASK`]): nothing set, 0 returned.
#[cfg(not(unix))]
pub fn umask_set(_mode: u32) -> u32 {
    0
}

/// POSIX's signal numbers, for [`signal_pg`]'s callers on non-Unix targets.
#[cfg(not(unix))]
pub const SIGINT: i32 = 2;
#[cfg(not(unix))]
pub const SIGTERM: i32 = 15;
#[cfg(not(unix))]
pub const SIGKILL: i32 = 9;

/// Non-Unix targets have no POSIX process-group `kill(2)`: no-op.
#[cfg(not(unix))]
pub fn signal_pg(_pid: i32, _sig: i32) {}

/// [`wait_readable_or`] without signals: WASI delivers none, so no SIGINT
/// can arrive during the wait; `pending` is asked before it.
#[cfg(target_os = "wasi")]
pub fn wait_readable_or(fd: i32, mut pending: impl FnMut() -> bool) -> std::io::Result<Ready> {
    if pending() {
        return Ok(Ready::Interrupt);
    }
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    loop {
        // SAFETY: one valid pollfd, its count 1, no timeout.
        if unsafe { libc::poll(&mut p, 1, -1) } >= 0 {
            return Ok(Ready::Input);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// `mkdtemp(template)` as musl's (wasi-libc has none): the trailing
/// `XXXXXX` replaced by six letters and digits, the directory made, tried
/// again on `EEXIST`, up to 100 times. musl makes it 0700; WASI files have
/// no permission bits, so there is no mode to give.
// (musl: src/misc/mkdtemp.c, src/temp/__randname.c)
#[cfg(target_os = "wasi")]
pub fn mkdtemp(template: &[u8], _why: robigo_inputs::Why) -> Option<Vec<u8>> {
    let n = template.len();
    if n < 6 || &template[n - 6..] != b"XXXXXX" || template.contains(&0) {
        set_errno(libc::EINVAL);
        return None;
    }
    let mut buf = template.to_vec();
    for _ in 0..100 {
        // musl's __randname: the clock's seconds and nanoseconds (and the
        // thread's id times 65537: one thread, 0), then six of 'A'..'P'
        // and 'a'..'p'
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        #[allow(clippy::disallowed_methods)] // inputs: WASI mkdtemp seed
        // SAFETY: clock_gettime writes the timespec it is given.
        unsafe {
            libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts)
        };
        let mut r = (ts.tv_sec as u64).wrapping_add(ts.tv_nsec as u64);
        for b in &mut buf[n - 6..] {
            *b = b'A' + (r & 15) as u8 + (r & 16) as u8 * 2;
            r >>= 5;
        }
        match robigo_inputs::create_dir(std::ffi::OsStr::from_bytes(&buf)) {
            Ok(()) => return Some(buf),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                set_errno(e.raw_os_error().unwrap_or(libc::EIO));
                return None;
            }
        }
    }
    set_errno(libc::EEXIST);
    None
}

/// WASI and Windows have no libintl: no default message directory.
#[cfg(not(unix))]
pub fn default_textdomain_dir() -> Option<Vec<u8>> {
    None
}

/// [`wcstod_of`] with the thread's locale switched (wasi-libc has no
/// `wcstod_l`; it reads the thread's locale, `C.UTF-8` for the call).
#[cfg(target_os = "wasi")]
pub fn wcstod_of(s: &[u32]) -> Option<(f64, usize)> {
    let _this = ThreadLocale::switch(c_utf8()?)?;
    let mut buf: Vec<libc::wchar_t> = Vec::with_capacity(s.len() + 1);
    buf.extend(s.iter().map(|&c| c as libc::wchar_t));
    buf.push(0);
    let mut end: *mut libc::wchar_t = std::ptr::null_mut();
    // SAFETY: a NUL-terminated wide string, alive for the call; `end` is set
    // to a position inside it.
    let v = unsafe { wcstod(buf.as_ptr(), &mut end) };
    // SAFETY: `end` points into `buf` (at its start when nothing was read).
    let used = unsafe { end.offset_from(buf.as_ptr()) } as usize;
    Some((v, used.min(s.len())))
}

#[cfg(target_os = "wasi")]
unsafe extern "C" {
    fn wcstod(nptr: *const libc::wchar_t, endptr: *mut *mut libc::wchar_t) -> f64;
}

#[cfg(test)]
mod tests {
    /// `with_nul` hands `f` the string's bytes and one NUL, from the stack
    /// buffer below [`super::NUL_BUF`] and from a `CString` at and above it
    /// (pure Rust, so Miri runs it).
    #[test]
    fn with_nul_terminates_short_and_long_strings_alike() {
        for n in [0, 1, super::NUL_BUF - 2, super::NUL_BUF - 1, super::NUL_BUF, super::NUL_BUF + 1, 1000] {
            let s: Vec<u8> = (0..n).map(|i| b'a' + (i % 26) as u8).collect();
            let got = super::with_nul(&s, |c| c.to_bytes_with_nul().to_vec());
            assert_eq!(&got[..n], &s[..], "len {n}");
            assert_eq!(got.len(), n + 1, "len {n}");
            assert_eq!(got[n], 0, "len {n}");
        }
    }

    /// `strcoll` in C is `strcmp`, through the stack buffer and
    /// through the heap path alike, and at the boundary between them.
    #[test]
    #[cfg_attr(miri, ignore)] // (newlocale and strcoll_l are not Miri's)
    fn strcoll_terminates_short_and_long_strings_alike() {
        use std::cmp::Ordering::*;
        let l = super::CollateLocale::new(b"C").expect("every C library has C");
        for n in [0, 1, super::NUL_BUF - 2, super::NUL_BUF - 1, super::NUL_BUF, 1000] {
            let a = vec![b'a'; n];
            let mut b = a.clone();
            b.push(b'b');
            assert_eq!(l.strcoll(&a, &a), Equal, "len {n}");
            assert_eq!(l.strcoll(&a, &b), Less, "len {n}");
            assert_eq!(l.strcoll(&b, &a), Greater, "len {n}");
        }
    }

    /// `with_env_shared` holds ENV shared for its whole call: a writer
    /// cannot take it meanwhile (dyn.load's dlopen with its
    /// library's initializers, which may read the environment).
    #[test]
    fn with_env_shared_holds_the_environment_lock_for_the_call() {
        let busy = super::with_env_shared(|| super::ENV.try_write().is_err());
        assert!(busy, "a writer took ENV while with_env_shared held it");
        // (not "free after": another test may hold it shared meanwhile)
        // the call's value comes back
        assert_eq!(super::with_env_shared(|| 7), 7);
    }

    /// `wait_readable_or` takes a pending interrupt without waiting, and
    /// otherwise waits for input, checking again after a signal.
    #[test]
    #[cfg_attr(miri, ignore)] // (ppoll and the signal mask are not Miri's)
    #[cfg(unix)] // (POSIX pipe/ppoll/pthread_sigmask)
    fn wait_readable_or_checks_before_it_waits() {
        use std::os::fd::{FromRawFd, OwnedFd};
        let mut fds = [0; 2];
        // SAFETY: a valid array of two fds for pipe to fill.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // closed however the test ends
        // SAFETY: both fds were just opened by pipe and are owned here only.
        let _guard = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // nothing to read: a pending interrupt is taken, not waited past
        assert_eq!(super::wait_readable_or(fds[0], || true).unwrap(), super::Ready::Interrupt);
        // input: the wait ends with it, after at least one check
        let w = fds[1];
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            // SAFETY: `w` is the pipe's open write end; one byte from a
            // valid buffer.
            assert_eq!(unsafe { libc::write(w, b"x".as_ptr().cast(), 1) }, 1);
        });
        let mut checks = 0;
        let ready = super::wait_readable_or(fds[0], || {
            checks += 1;
            false
        });
        // (the writer joined first: it writes to an fd the guard owns)
        t.join().unwrap();
        assert_eq!(ready.unwrap(), super::Ready::Input);
        assert!(checks >= 1);
        // a panicking check: the thread's mask comes back all the same
        let r = std::panic::catch_unwind(|| super::wait_readable_or(fds[0], || panic!("check")));
        assert!(r.is_err());
        // SAFETY: a sigset_t for pthread_sigmask to fill in.
        let mut now: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: a null new mask only reads the current one into `now`.
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut now) };
        // SAFETY: `now` was filled in above.
        assert_eq!(unsafe { libc::sigismember(&now, libc::SIGINT) }, 0);
    }

    use super::wcstod_of;

    // (the C library's locale objects are not Miri's)
    #[test]
    #[cfg_attr(miri, ignore)]
    fn locale_names_are_glibc_s() {
        use super::{LocaleNames, category as lc};
        let mut n = LocaleNames::c();
        assert_eq!(n.get(lc::LC_ALL), b"C");
        // POSIX is C, and every category the same is the one name
        assert_eq!(n.set(lc::LC_TIME, b"POSIX"), Some(b"C".to_vec()));
        assert_eq!(n.get(lc::LC_ALL), b"C");
        if cfg!(target_os = "wasi") {
            // musl's newlocale takes any name (its behaviour C.UTF-8's),
            // and we preserve "C.UTF-8" across non-LC_CTYPE categories so
            // Sys.getlocale() matches POSIX and pure-Rust ICU root collation
            // activates under C.UTF-8.
            assert_eq!(n.set(lc::LC_TIME, b"xx_NOWHERE"), Some(b"xx_NOWHERE".to_vec()));
            assert_eq!(
                n.get(lc::LC_ALL),
                b"LC_CTYPE=C;LC_NUMERIC=C;LC_TIME=xx_NOWHERE;LC_COLLATE=C;LC_MONETARY=C;LC_MESSAGES=C"
            );
            assert_eq!(n.set(lc::LC_TIME, b"C.UTF-8"), Some(b"C.UTF-8".to_vec()));
            assert_eq!(n.set(lc::LC_COLLATE, b"C.UTF-8"), Some(b"C.UTF-8".to_vec()));
            assert_eq!(n.set(lc::LC_CTYPE, b"C.UTF-8"), Some(b"C.UTF-8".to_vec()));
            return;
        }
        if cfg!(target_os = "windows") {
            assert_eq!(n.set(lc::LC_TIME, b"C.UTF-8"), Some(b"C.UTF-8".to_vec()));
            return;
        }
        assert_eq!(n.set(lc::LC_TIME, b"xx_NOWHERE"), None);
        assert_eq!(n.get(lc::LC_TIME), b"C");
        if cfg!(target_os = "macos") {
            if n.set(lc::LC_TIME, b"en_US.UTF-8").is_some() {
                assert_eq!(n.get(lc::LC_ALL), b"C/C/C/C/en_US.UTF-8/C");
            }
            return;
        }
        if n.set(lc::LC_TIME, b"C.UTF-8").is_some() {
            assert_eq!(
                n.get(lc::LC_ALL),
                b"LC_CTYPE=C;LC_NUMERIC=C;LC_TIME=C.UTF-8;LC_COLLATE=C;LC_MONETARY=C;LC_MESSAGES=C;\
                  LC_PAPER=C;LC_NAME=C;LC_ADDRESS=C;LC_TELEPHONE=C;LC_MEASUREMENT=C;LC_IDENTIFICATION=C"
            );
        }
    }

    /// WASI's arms: the zones wasi-libc converts in, `mkdtemp`'s port, and
    /// the databases it does not have.
    #[cfg(target_os = "wasi")]
    #[test]
    fn wasi_answers_as_its_c_library() {
        use super::OsStrExt;
        use super::wasi_zone_is_utc as utc;
        // what GNU R 4.6.2 converts with offset 0 and names "UTC"
        for z in [&b""[..], b"UTC", b"UTC0", b"Etc/UTC", b"Etc/UCT", b"Etc/Zulu", b"Etc/Universal"] {
            assert!(utc(Some(z)), "{}", String::from_utf8_lossy(z));
        }
        assert!(utc(None));
        // other zones, and offset 0 under another name
        for z in
            [&b"Europe/Berlin"[..], b"GMT", b"Etc/GMT", b"GMT0", b"UCT", b"Zulu", b"Universal", b"Greenwich", b"utc"]
        {
            assert!(!utc(Some(z)), "{}", String::from_utf8_lossy(z));
        }
        // a conversion in UTC, and its names
        let t = super::gmtime(86_400 * 365 + 3600).unwrap();
        assert_eq!((t.year, t.yday, t.hour, t.gmtoff), (71, 0, 1, 0));
        // mkdtemp: six letters replace the X's, the directory exists, and
        // a template without them is EINVAL
        // (in the working directory, which the runner preopens: WASI's
        // std has no temp_dir)
        let base = std::path::Path::new("robigo-mkdtemp-XXXXXX");
        let why = robigo_inputs::Why::rebuilt("the temporary directory", "made by the front end");
        let d = super::mkdtemp(base.as_os_str().as_bytes(), why).expect("mkdtemp");
        assert_eq!(d.len(), base.as_os_str().len());
        assert!(d[d.len() - 6..].iter().all(|b| b.is_ascii_alphabetic()) && &d[d.len() - 6..] != b"XXXXXX");
        assert!(std::fs::metadata(std::ffi::OsStr::from_bytes(&d)).unwrap().is_dir());
        std::fs::remove_dir(std::ffi::OsStr::from_bytes(&d)).unwrap();
        assert_eq!(super::mkdtemp(b"no-x's", why), None);
        assert_eq!(super::errno(), super::EINVAL);
        assert_eq!((super::passwd_home(None), super::passwd_name(0), super::login_name()), (None, None, None));
        assert_eq!((super::umask_get(), super::HAVE_UMASK), (0, false));
        // symlink / readlink round-trip in the preopened working directory
        let link = b"robigo-wasi-test-symlink";
        let _ = std::fs::remove_file(std::ffi::OsStr::from_bytes(link));
        super::symlink(b"target-name", link).expect("symlink");
        assert_eq!(super::readlink(link, 256), Ok(b"target-name".to_vec()));
        std::fs::remove_file(std::ffi::OsStr::from_bytes(link)).unwrap();
    }

    /// On WASI a conversion in a zone other than UTC is refused before
    /// `TZ` is written; UTC's runs, with UTC's names.
    #[cfg(target_os = "wasi")]
    #[test]
    fn wasi_converts_in_utc_only() {
        let mut iso = crate::OwnedIsolate::new();
        // SAFETY: one thread; the test writes TZ only through with_tz.
        iso.grant_env_writes(unsafe { super::EnvWrites::assume() });
        let before = std::env::var_os("TZ");
        let r = super::with_tz(iso.cx(), b"Europe/Berlin", |_, _| ());
        assert_eq!(r.err(), Some(super::TzError::NoZoneData));
        assert_eq!(std::env::var_os("TZ"), before, "TZ untouched");
        let r =
            super::with_tz(iso.cx(), b"UTC", |_, s| (s.localtime(0).map(|t| t.hour), s.tzname().map(|n| n.to_vec())));
        assert_eq!(r, Ok((Some(0), [b"UTC".to_vec(), b"UTC".to_vec()])));
        assert_eq!(std::env::var_os("TZ"), before, "TZ put back");
        // the process's zone: UTC unless TZ names another, which refuses
        assert_eq!(super::localtime(0).map(|t| t.hour), Some(0));
        {
            let w = super::env_writer(iso.cx()).unwrap();
            assert!(w.set(b"TZ", b"Europe/Berlin"));
            assert_eq!(w.get(b"TZ").as_deref(), Some(&b"Europe/Berlin"[..]));
        }
        assert_eq!(super::localtime(0), None);
        assert_eq!(super::with_tz(iso.cx(), b"", |_, _| ()).err(), Some(super::TzError::NoZoneData));
        {
            let w = super::env_writer(iso.cx()).unwrap();
            match &before {
                Some(v) => assert!(w.set(b"TZ", super::OsStrExt::as_bytes(v.as_os_str()))),
                None => w.unset(b"TZ"),
            }
        }
        assert_eq!(super::localtime(0).map(|t| t.hour), Some(0));
    }

    // the rule setenv/unsetenv keep, on both sides of the glibc floor
    // and with one isolate or several
    #[test]
    fn the_environment_is_written_on_a_new_glibc_or_with_one_isolate() {
        use super::{MIN_GLIBC, env_write_allowed};
        for glibc in [MIN_GLIBC, (MIN_GLIBC.0, MIN_GLIBC.1 + 3), (3, 0)] {
            assert!(env_write_allowed(glibc, 0) && env_write_allowed(glibc, 1) && env_write_allowed(glibc, 2));
        }
        for glibc in [(MIN_GLIBC.0, MIN_GLIBC.1 - 1), (2, 39), (1, 99)] {
            assert!(env_write_allowed(glibc, 0) && env_write_allowed(glibc, 1));
            assert!(!env_write_allowed(glibc, 2) && !env_write_allowed(glibc, 8));
        }
    }

    // an isolate the embedder gave no grant cannot write
    #[test]
    #[cfg_attr(miri, ignore)]
    fn an_isolate_without_the_grant_cannot_write() {
        let mut iso = crate::OwnedIsolate::new();
        assert_eq!(super::env_writer(iso.cx()).err(), Some(super::EnvWriteRefused::NotGranted));
    }

    // while a writer lives the live-isolate lock is held, so no isolate
    // starts. (The probe sees only that the lock is held; other tests'
    // isolates hold it just for a count's update, so a free lock would be
    // this writer's failure.) On a glibc older than MIN_GLIBC with other
    // tests' isolates alive the writer is instead refused for that. (The C
    // library is not Miri's.)
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_writer_holds_the_isolate_registration() {
        let mut iso = crate::OwnedIsolate::new();
        // SAFETY: this test process reads the environment only through
        // std::env and clib, and the writer below writes nothing.
        iso.grant_env_writes(unsafe { super::EnvWrites::assume() });
        match super::env_writer(iso.cx()) {
            Ok(w) => {
                assert!(crate::isolate::live_isolates_try_lock().is_none(), "the registration lock is free");
                drop(w);
            }
            Err(e) => {
                assert_eq!(e, super::EnvWriteRefused::SeveralIsolates);
                assert!(super::glibc_version() < super::MIN_GLIBC);
            }
        }
    }

    // a granted writer sets, reads and unsets a variable
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_granted_writer_sets_and_unsets() {
        let mut iso = crate::OwnedIsolate::new();
        // SAFETY: this test process reads the environment only through
        // std::env and clib, and only this test uses the variable below.
        iso.grant_env_writes(unsafe { super::EnvWrites::assume() });
        let name = b"ROBIGO_CLIB_GRANTED_WRITER_TEST";
        match super::env_writer(iso.cx()) {
            Ok(w) => {
                assert!(!w.has(name));
                assert!(w.set(name, b"1"));
                assert!(w.has(name));
                assert!(!w.set(b"A=B", b"1") && !w.set(b"", b"1"));
                w.unset(name);
                assert!(!w.has(name));
            }
            // (an old glibc with other tests' isolates alive)
            Err(e) => assert_eq!(e, super::EnvWriteRefused::SeveralIsolates),
        }
    }

    #[test]
    fn a_glibc_version_is_its_leading_numbers() {
        use super::parse_glibc_version as p;
        assert_eq!(p(b"2.41"), (2, 41));
        assert_eq!(p(b"2.41-vendor"), (2, 41));
        assert_eq!(p(b"2.41.9000"), (2, 41));
        assert_eq!(p(b"2.39"), (2, 39));
        assert_eq!(p(b"garbage"), (0, 0));
        assert_eq!(p(b""), (0, 0));
        assert_eq!(p(b"x.y.z"), (0, 0));
    }

    // (the C library's message catalogue table is not Miri's)
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_default_message_directory_is_an_absolute_path() {
        if !cfg!(unix) {
            // (no libintl on WASI / Windows)
            assert_eq!(super::default_textdomain_dir(), None);
            return;
        }
        if cfg!(target_os = "macos") {
            // macOS libSystem has no libintl; if an embedder loaded one it
            // returns an absolute path, otherwise None.
            if let Some(d) = super::default_textdomain_dir() {
                assert!(d.starts_with(b"/"), "{}", String::from_utf8_lossy(&d));
            }
            return;
        }
        let d = super::default_textdomain_dir().expect("libintl answers for an unbound domain");
        assert!(d.starts_with(b"/"), "{}", String::from_utf8_lossy(&d));
    }

    fn w(s: &str) -> Vec<u32> {
        s.chars().map(|c| c as u32).collect()
    }

    // (the C library's locale objects are not Miri's)
    #[test]
    #[cfg_attr(miri, ignore)]
    fn mb_cur_max_is_the_c_librarys() {
        #[cfg(not(target_os = "windows"))]
        // SAFETY: a null argument only queries the thread's locale.
        let before = unsafe { libc::uselocale(std::ptr::null_mut()) };
        // glibc's (the oracle image's): 6 in C.UTF-8, 1 in C; macOS: 4 or 6 in UTF-8, 1 in C
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            assert_eq!(super::mb_cur_max(true), Some(6));
        } else if cfg!(target_os = "macos") {
            assert!(matches!(super::mb_cur_max(true), Some(4 | 6)));
        }
        assert_eq!(super::mb_cur_max(false), Some(1));
        #[cfg(not(target_os = "windows"))]
        // the thread's locale is as it was
        // SAFETY: as above.
        assert_eq!(unsafe { libc::uselocale(std::ptr::null_mut()) }, before);
    }

    /// WASI takes `normalize_codeset`'s non-macOS arm (no `MB_CUR_MAX`
    /// probe): wasi-libc's (musl's) `nl_langinfo_l(CODESET)` is never empty,
    /// "UTF-8" or "ASCII", so the macOS fallback has nothing to decide there.
    #[test]
    #[cfg(target_os = "wasi")]
    fn the_wasi_codeset_is_never_empty() {
        let cs = super::env_locale().codeset;
        assert!(matches!(&cs[..], b"UTF-8" | b"ASCII"), "{:?}", String::from_utf8_lossy(&cs));
    }

    #[test]
    fn normalize_codeset_macos_utf8_fallback() {
        assert_eq!(super::normalize_codeset(Vec::new(), Some(4)), b"UTF-8");
        assert_eq!(super::normalize_codeset(Vec::new(), Some(6)), b"UTF-8");
        assert_eq!(super::normalize_codeset(Vec::new(), Some(1)), b"");
        assert_eq!(super::normalize_codeset(Vec::new(), None), b"");
        assert_eq!(super::normalize_codeset(b"ANSI_X3.4-1968".to_vec(), Some(6)), b"ANSI_X3.4-1968");
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn wcstod_reads_c_utf8_numbers_whatever_the_process_locale() {
        // '.' is the decimal point, ',' ends the number
        assert_eq!(wcstod_of(&w("1.5x")), Some((1.5, 3)));
        assert_eq!(wcstod_of(&w("1,5")), Some((1.0, 1)));
        assert_eq!(wcstod_of(&w(" \t2.5!")), Some((2.5, 5)));
        // C.UTF-8's Unicode white space (an em space) is skipped on glibc/musl;
        // Apple libc's UTF-8 LC_CTYPE does not classify U+2003 as iswspace.
        #[cfg(not(target_vendor = "apple"))]
        assert_eq!(wcstod_of(&w("\u{2003}2.5!")), Some((2.5, 4)));
        assert_eq!(wcstod_of(&w("x")), Some((0.0, 0)));
        #[cfg(not(target_os = "windows"))]
        // a ',' decimal locale set for the process changes nothing
        // SAFETY: the test thread sets LC_NUMERIC and restores "C"; no
        // other test reads the process locale.
        unsafe {
            let de = libc::setlocale(libc::LC_NUMERIC, c"de_DE.UTF-8".as_ptr());
            assert_eq!(wcstod_of(&w("1.5")), Some((1.5, 3)));
            if !de.is_null() {
                libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
            }
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
    fn strerror_uses_lock_free_strerrordesc_under_loader() {
        let mut owned = crate::OwnedIsolate::new();
        let cx = owned.cx();
        assert_eq!(super::strerror_code(libc::ENOENT), "No such file or directory");
        assert_eq!(super::strerror(&std::io::Error::from_raw_os_error(libc::EINVAL)), "Invalid argument");
        crate::loader::with_loader(cx, |_| {
            assert!(crate::loader::under_loader());
            assert_eq!(super::strerror_code(libc::ENOENT), "No such file or directory");
            assert_eq!(super::strerror_code(libc::EACCES), "Permission denied");
            assert_eq!(super::strerror_code(-1), "Unknown error -1");
            assert_eq!(super::strerror(&std::io::Error::from_raw_os_error(libc::EPERM)), "Operation not permitted");
        });
        assert!(!crate::loader::under_loader());
    }
}
