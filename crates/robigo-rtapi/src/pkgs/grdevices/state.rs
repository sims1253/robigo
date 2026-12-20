//! Per-isolate `grDevices` state (L6: stored lazily in `Cx::ext`).
//!
//! Holds the mutable palette, `incol2name` formatting scratch buffer,
//! Cairo DLL load status, and active PostScript/PDF font usage registry.

use robigo_rtcore::Cx;
use std::cell::{Cell, OnceCell, RefCell, UnsafeCell};
use std::collections::HashSet;
use std::ffi::{c_int, c_void};

pub(crate) const MAX_PALETTE_SIZE: usize = 1024;

/// Default R4 color palette (8 colors: black, #DF536B, #61D04F, #2297E6,
/// #28E2E5, #CD0BBC, #F5C710, gray62).
// R: colors.c:DefaultPalette
pub(crate) const DEFAULT_PALETTE: [u32; 8] =
    [0xff00_0000, 0xff6b_53df, 0xff4f_d061, 0xffe6_9722, 0xffe5_e228, 0xffbc_0bcd, 0xff10_c7f5, 0xff9e_9e9e];

/// Active font family usage entry for `Type1FontInUse` / `CIDFontInUse`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ActiveFontKey {
    pub is_pdf: bool,
    pub is_cid: bool,
    pub name: String,
}

pub(crate) struct GrDevicesState {
    pub palette_size: Cell<usize>,
    pub palette: RefCell<Vec<u32>>,
    pub palette0: RefCell<Vec<u32>>,
    /// Per-isolate NUL-terminated scratch buffer for `incol2name` (`#RRGGBB[AA]`).
    /// Boxed inside `Box<GrDevicesState>` so its address is stable for the
    /// lifetime of the isolate.
    pub col_buf: UnsafeCell<[u8; 10]>,
    /// Cached Cairo DLL initialization status: 0 = uninitialized, -1 = failed, 1 = loaded.
    pub cairo_init: Cell<c_int>,
    /// Resolved function pointers from `cairo.so` (`in_Cairo`, `in_CairoVersion`, `in_PangoVersion`, `in_CairoFT`).
    pub cairo_dev: Cell<*const c_void>,
    pub cairo_version: Cell<*const c_void>,
    pub pango_version: Cell<*const c_void>,
    pub cairo_ft: Cell<*const c_void>,
    /// Reference-counted active Type1 and CID fonts currently used by open PS/PDF devices.
    /// Each open device inserts its device id + font name so closing removes only its entries.
    pub active_fonts: RefCell<HashSet<(usize, ActiveFontKey)>>,
    pub next_device_id: Cell<usize>,
}

impl GrDevicesState {
    fn new() -> Self {
        let mut palette = vec![0u32; MAX_PALETTE_SIZE];
        palette[..8].copy_from_slice(&DEFAULT_PALETTE);
        let palette0 = palette.clone();
        Self {
            palette_size: Cell::new(8),
            palette: RefCell::new(palette),
            palette0: RefCell::new(palette0),
            col_buf: UnsafeCell::new([0u8; 10]),
            cairo_init: Cell::new(0),
            cairo_dev: Cell::new(std::ptr::null()),
            cairo_version: Cell::new(std::ptr::null()),
            pango_version: Cell::new(std::ptr::null()),
            cairo_ft: Cell::new(std::ptr::null()),
            active_fonts: RefCell::new(HashSet::new()),
            next_device_id: Cell::new(1),
        }
    }

    pub fn alloc_device_id(&self) -> usize {
        let id = self.next_device_id.get();
        self.next_device_id.set(id.wrapping_add(1));
        id
    }

    pub fn register_font_in_use(&self, dev_id: usize, is_pdf: bool, is_cid: bool, name: &str) {
        self.active_fonts.borrow_mut().insert((dev_id, ActiveFontKey { is_pdf, is_cid, name: name.to_owned() }));
    }

    pub fn release_device_fonts(&self, dev_id: usize) {
        self.active_fonts.borrow_mut().retain(|(id, _)| *id != dev_id);
    }

    pub fn is_font_in_use(&self, is_pdf: bool, is_cid: bool, name: &str) -> bool {
        self.active_fonts.borrow().iter().any(|(_, k)| k.is_pdf == is_pdf && k.is_cid == is_cid && k.name == name)
    }
}

/// Lazy per-isolate slot (zero startup cost when `grDevices` is not loaded).
struct GrDevicesSlot(OnceCell<Box<GrDevicesState>>);
robigo_rtcore::impl_rebuilt_ext!(GrDevicesSlot);

pub(crate) fn install(cx: &mut Cx) {
    if cx.ext::<GrDevicesSlot>().is_none() {
        cx.set_ext(GrDevicesSlot(OnceCell::new()));
    }
}

pub(crate) fn is_initialized(cx: &Cx) -> bool {
    cx.ext::<GrDevicesSlot>().and_then(|s| s.0.get()).is_some()
}

pub(crate) fn state(cx: &Cx) -> &GrDevicesState {
    cx.ext::<GrDevicesSlot>()
        .expect("robigo-rtapi: pkgs::grdevices::state::install() was not called")
        .0
        .get_or_init(|| Box::new(GrDevicesState::new()))
}
