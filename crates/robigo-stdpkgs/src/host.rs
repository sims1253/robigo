use robigo_rtcore::{Cx, RResult, Root};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnHandle(usize);

impl ConnHandle {
    #[doc(hidden)]
    #[inline]
    pub const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    #[doc(hidden)]
    #[inline]
    pub const fn as_raw(self) -> usize {
        self.0
    }
}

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

pub trait StdPkgsHost: Sync {
    fn expand_file_name(&self, cx: &mut Cx, path: &[u8]) -> RResult<Vec<u8>>;

    fn conn_get(&self, cx: &mut Cx, idx: i32) -> RResult<ConnHandle>;

    fn conn_info(&self, cx: &Cx, con: ConnHandle) -> ConnInfo;

    fn conn_set_mode(&self, cx: &mut Cx, con: ConnHandle, mode: &[u8]);

    fn conn_open(&self, cx: &mut Cx, con: ConnHandle) -> RResult<bool>;

    fn conn_close(&self, cx: &mut Cx, con: ConnHandle) -> RResult<()>;

    fn conn_fgetc(&self, cx: &mut Cx, con: ConnHandle) -> RResult<i32>;

    fn conn_push_back(&self, cx: &mut Cx, con: ConnHandle, new_line: bool, bytes: &[u8]) -> RResult<()>;

    fn conn_seek(&self, cx: &mut Cx, con: ConnHandle, where_: f64, origin: i32, rw: i32) -> RResult<f64>;

    fn conn_write_bytes(&self, cx: &mut Cx, con: ConnHandle, bytes: &[u8]) -> RResult<()>;

    fn read_console_bytes(&self, cx: &mut Cx, prompt: &[u8], bufsize: usize) -> RResult<Option<Vec<u8>>>;

    fn sort_vector_in_place(&self, cx: &mut Cx, x: Root<'_>, decreasing: bool) -> RResult<()>;
}

struct HostSlot(&'static dyn StdPkgsHost);
robigo_rtcore::impl_rebuilt_ext!(HostSlot);

pub fn install_host(cx: &mut Cx, host: &'static dyn StdPkgsHost) {
    cx.set_ext(HostSlot(host));
}

#[inline]
pub fn is_host_installed(cx: &Cx) -> bool {
    cx.ext::<HostSlot>().is_some()
}

#[inline]
pub fn host(cx: &Cx) -> &'static dyn StdPkgsHost {
    cx.ext::<HostSlot>().expect("robigo-stdpkgs: host not installed (robigo_rtapi::install not called)").0
}
