//! The libc crate's WASI module and what it leaves out of wasi-libc, as one
//! module that `clib` names `libc` on WASI (so its calls read the same on
//! both targets). Each item is wasi-libc's (wasi-sdk 34,
//! `share/wasi-sysroot/include/wasm32-wasip1`), defined in its `libc.a`:
//! musl's glob, iconv, uname, strftime_l and locale masks. What wasi-libc
//! does not have at all (the password and group databases, user ids,
//! `umask`, signals, `tzset`, `mkdtemp`, `getlogin_r`, `bindtextdomain`,
//! `wcstod_l`) is not declared here: `clib` has a WASI arm for each.

pub use ::libc::*;

// <locale.h>
pub const LC_CTYPE_MASK: c_int = 1 << LC_CTYPE;
pub const LC_NUMERIC_MASK: c_int = 1 << LC_NUMERIC;
pub const LC_TIME_MASK: c_int = 1 << LC_TIME;
pub const LC_COLLATE_MASK: c_int = 1 << LC_COLLATE;
pub const LC_MONETARY_MASK: c_int = 1 << LC_MONETARY;
pub const LC_MESSAGES_MASK: c_int = 1 << LC_MESSAGES;

// <glob.h>
#[repr(C)]
pub struct glob_t {
    pub gl_pathc: size_t,
    pub gl_pathv: *mut *mut c_char,
    pub gl_offs: size_t,
    __dummy1: c_int,
    __dummy2: [*mut c_void; 5],
    __dummy3: c_int,
    __dummy4: [*mut c_void; 5],
}
pub const GLOB_MARK: c_int = 0x02;
pub const GLOB_NOCHECK: c_int = 0x10;
pub const GLOB_APPEND: c_int = 0x20;
pub const GLOB_NOSPACE: c_int = 1;
pub const GLOB_ABORTED: c_int = 2;

// <sys/utsname.h>
#[repr(C)]
pub struct utsname {
    pub sysname: [c_char; 65],
    pub nodename: [c_char; 65],
    pub release: [c_char; 65],
    pub version: [c_char; 65],
    pub machine: [c_char; 65],
    pub domainname: [c_char; 65],
}

// <iconv.h>
#[allow(non_camel_case_types)]
pub type iconv_t = *mut c_void;

unsafe extern "C" {
    // inputs: WASI only, where no start records (robigo_inputs::RECORDS)
    pub fn glob(
        pattern: *const c_char,
        flags: c_int,
        errfunc: Option<extern "C" fn(*const c_char, c_int) -> c_int>,
        pglob: *mut glob_t,
    ) -> c_int;
    pub fn globfree(pglob: *mut glob_t);
    pub fn uname(buf: *mut utsname) -> c_int; // inputs: WASI only, where no start records (robigo_inputs::RECORDS)
    pub fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> iconv_t;
    pub fn iconv(
        cd: iconv_t,
        inbuf: *mut *mut c_char,
        inbytesleft: *mut size_t,
        outbuf: *mut *mut c_char,
        outbytesleft: *mut size_t,
    ) -> size_t;
    pub fn iconv_close(cd: iconv_t) -> c_int;
    pub fn strftime_l(s: *mut c_char, max: size_t, format: *const c_char, tm: *const tm, loc: locale_t) -> size_t;
}
