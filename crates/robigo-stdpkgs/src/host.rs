//! Safe host-inversion callbacks installed into the isolate by `robigo-rtapi`.
//!
//! `robigo-stdpkgs` cannot depend on `robigo-rt` or `robigo-rtapi` (so it
//! compiles in parallel with `robigo-rt` and remains `#![forbid(unsafe_code)]`).
//! Instead, `robigo-rtapi::install()` registers a single `&'static dyn StdPkgsHost`
//! in `Cx::ext`, giving standard-package implementations safe, zero-allocation
//! access to connections, file-path expansion, and the Graphics Engine
//! (`GEDevDesc`) without exposing raw pointers or `Sexp`s.

use robigo_rtcore::{Cx, RResult, Root};

/// Opaque handle to an R connection (`RconnC`) managed by `robigo-rtapi`.
///
/// Only constructed on the host side via [`ConnHandle::from_raw`]; safe callers
/// in `robigo-stdpkgs` cannot forge arbitrary pointers.
///
/// # Validity contract
/// Validity is by contract, not checked: a `ConnHandle` is only meaningful
/// within the same synchronous operation that obtained it from
/// [`StdPkgsHost::conn_get`] (no R evaluation, GC finalization, or connection
/// destroy in between). `con_destroy` drops the underlying `RconnC`, so a
/// stale handle would dangle if retained across operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnHandle(usize);

impl ConnHandle {
    /// Host-side constructor wrapping a `*mut RconnC` (`robigo-rtapi` only).
    #[doc(hidden)]
    #[inline]
    pub const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    /// Host-side accessor recovering the raw `*mut RconnC` address (`robigo-rtapi` only).
    #[doc(hidden)]
    #[inline]
    pub const fn as_raw(self) -> usize {
        self.0
    }
}

/// Safe snapshot of connection state flags queried from `RconnC`.
#[derive(Clone, Debug, Default)]
pub struct ConnInfo {
    pub is_open: bool,
    pub can_read: bool,
    pub can_write: bool,
    pub can_seek: bool,
    pub blocking: bool,
    pub text: bool,
    pub description: String,
}

/// Host callbacks implemented by `robigo-rtapi` and installed in `Cx::ext`.
pub trait StdPkgsHost: Sync {
    /// `R_ExpandFileName(path)`: expand `~` and environment variables.
    fn expand_file_name(&self, cx: &mut Cx, path: &[u8]) -> RResult<Vec<u8>>;

    /// `getConnection(n)`: resolve a connection index to an opaque handle.
    fn conn_get(&self, cx: &mut Cx, idx: i32) -> RResult<ConnHandle>;

    /// Query open/read/write/seek/blocking flags of a connection handle.
    fn conn_info(&self, cx: &Cx, con: ConnHandle) -> ConnInfo;

    /// Set the connection's mode string (e.g. `b"r"` or `b"w"`) before opening.
    fn conn_set_mode(&self, cx: &mut Cx, con: ConnHandle, mode: &[u8]);

    /// Open a connection (`con->open(con)`).
    fn conn_open(&self, cx: &mut Cx, con: ConnHandle) -> RResult<bool>;

    /// Close a connection (`con->close(con)`).
    fn conn_close(&self, cx: &mut Cx, con: ConnHandle) -> RResult<()>;

    /// Read one byte (`Rconn_fgetc(con)`), returning `-1` on EOF.
    fn conn_fgetc(&self, cx: &mut Cx, con: ConnHandle) -> RResult<i32>;

    /// Push back bytes onto a connection (`con_pushback`).
    fn conn_push_back(&self, cx: &mut Cx, con: ConnHandle, new_line: bool, bytes: &[u8]) -> RResult<()>;

    /// Seek on a connection (`con->seek`).
    fn conn_seek(&self, cx: &mut Cx, con: ConnHandle, where_: f64, origin: i32, rw: i32) -> RResult<f64>;

    /// Write raw bytes to a connection (`Rconn_printf` / `c_vfprintf`).
    fn conn_write_bytes(&self, cx: &mut Cx, con: ConnHandle, bytes: &[u8]) -> RResult<()>;

    /// Read a line from the console (`read_console_bytes`).
    fn read_console_bytes(&self, cx: &mut Cx, prompt: &[u8], bufsize: usize) -> RResult<Option<Vec<u8>>>;

    /// In-place sort of an R vector (`Rf_sortVector`).
    fn sort_vector_in_place(&self, cx: &mut Cx, x: Root<'_>, decreasing: bool) -> RResult<()>;
}

struct HostSlot(&'static dyn StdPkgsHost);
robigo_rtcore::impl_rebuilt_ext!(HostSlot);

/// Install the host implementation into `cx`'s isolate.
pub fn install_host(cx: &mut Cx, host: &'static dyn StdPkgsHost) {
    cx.set_ext(HostSlot(host));
}

/// Whether the host implementation has been installed in `cx`'s isolate.
#[inline]
pub fn is_host_installed(cx: &Cx) -> bool {
    cx.ext::<HostSlot>().is_some()
}

/// Retrieve the installed host implementation for `cx`.
#[inline]
pub fn host(cx: &Cx) -> &'static dyn StdPkgsHost {
    cx.ext::<HostSlot>().expect("robigo-stdpkgs: host not installed (robigo_rtapi::install not called)").0
}
