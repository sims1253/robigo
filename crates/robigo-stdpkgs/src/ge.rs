//! Safe Graphics Engine types and [`GraphicsHost`] trait.
//!
//! `robigo-rtapi`'s C-ABI Graphics Engine (`graphics/`) implements
//! [`GraphicsHost`] and installs it in `Cx::ext`, giving `robigo-stdpkgs`'s
//! `grid` and `graphics` packages 100% safe, `#![forbid(unsafe_code)]` access
//! to device geometry, coordinate transforms, drawing primitives, color/line
//! conversion helpers, and axis/contour math without exposing raw pointers or
//! unrooted `Sexp`s.

use robigo_rtcore::{Cx, Encoding, Out, RResult, Root};
use std::ffi::{c_char, c_double, c_int, c_uint};

pub const R_GE_VERSION: c_int = 17;
pub const R_GE_GROUP: c_int = 15;
pub const R_GE_GLYPHS: c_int = 16;
pub const MAX_GRAPHICS_SYSTEMS: usize = 24;
pub const R_MAX_DEVICES: usize = 64;

// GEUnit enum values (R_ext/GraphicsEngine.h)
pub const GE_DEVICE: c_int = 0;
pub const GE_NDC: c_int = 1;
pub const GE_INCHES: c_int = 2;
pub const GE_CM: c_int = 3;

// GEevent enum values (R_ext/GraphicsEngine.h)
pub const GE_INIT_STATE: c_int = 0;
pub const GE_FINALISE_STATE: c_int = 1;
pub const GE_SAVE_STATE: c_int = 2;
pub const GE_COPY_STATE: c_int = 3;
pub const GE_SAVE_SNAPSHOT_STATE: c_int = 4;
pub const GE_RESTORE_SNAPSHOT_STATE: c_int = 5;
pub const GE_RESTORE_STATE: c_int = 6;
pub const GE_CHECK_PLOT: c_int = 7;
pub const GE_SCALE_PS: c_int = 8;

// R_GE_lineend
pub const GE_ROUND_CAP: c_int = 1;
pub const GE_BUTT_CAP: c_int = 2;
pub const GE_SQUARE_CAP: c_int = 3;

// R_GE_linejoin
pub const GE_ROUND_JOIN: c_int = 1;
pub const GE_MITRE_JOIN: c_int = 2;
pub const GE_BEVEL_JOIN: c_int = 3;

// Line types (R_ext/GraphicsEngine.h)
pub const LTY_BLANK: c_int = -1;
pub const LTY_SOLID: c_int = 0;
pub const LTY_DASHED: c_int = 4 + (4 << 4);
pub const LTY_DOTTED: c_int = 1 + (3 << 4);
pub const LTY_DOTDASH: c_int = 1 + (3 << 4) + (4 << 8) + (3 << 12);
pub const LTY_LONGDASH: c_int = 7 + (3 << 4);
pub const LTY_TWODASH: c_int = 2 + (2 << 4) + (6 << 8) + (2 << 12);

pub const R_TRANWHITE: c_uint = 0x00ff_ffff;
pub type Rboolean = c_int;

// cetype_t (Rinternals.h): accepted `enc` values for ge_text / ge_str_*
pub const CE_NATIVE: c_int = 0;
pub const CE_UTF8: c_int = 1;
pub const CE_LATIN1: c_int = 2;
pub const CE_BYTES: c_int = 3;
pub const CE_SYMBOL: c_int = 5;
pub const CE_ANY: c_int = 99;

/// Map a `robigo_rtcore::Encoding` to its GNU R `cetype_t` (`CE_*`) code.
#[inline]
pub const fn encoding_to_ce(enc: Encoding) -> c_int {
    match enc {
        Encoding::Native => CE_NATIVE,
        Encoding::Utf8 => CE_UTF8,
        Encoding::Latin1 => CE_LATIN1,
        Encoding::Bytes => CE_BYTES,
    }
}

#[inline]
pub const fn r_alpha(col: c_int) -> u8 {
    (((col as u32) >> 24) & 0xff) as u8
}

#[inline]
pub const fn r_transparent(col: c_int) -> bool {
    r_alpha(col) == 0
}

/// Opaque handle to a `GEDevDesc` device managed by `robigo-rtapi`.
///
/// Only constructed on the host side via [`GeDevice::from_raw`]; safe callers
/// in `robigo-stdpkgs` cannot forge arbitrary pointers.
///
/// # Validity contract
/// A `GeDevice` handle is only valid within the same synchronous operation
/// that obtained it (e.g. from [`GraphicsHost::current_device`] or a graphics
/// callback) while the device remains open and alive. Closing or destroying
/// the device invalidates any previously obtained handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GeDevice(usize);

impl GeDevice {
    pub const NULL: Self = Self(0);

    /// Host-side constructor wrapping a `*mut GEDevDesc` (`robigo-rtapi` only).
    #[doc(hidden)]
    #[inline]
    pub const fn from_raw(raw: usize) -> Self {
        Self(raw)
    }

    /// Host-side accessor recovering the raw `*mut GEDevDesc` address (`robigo-rtapi` only).
    #[doc(hidden)]
    #[inline]
    pub const fn as_raw(self) -> usize {
        self.0
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }
}

/// Safe, moving-GC-safe mirror of `R_ext/GraphicsEngine.h:R_GE_gcontext`.
#[derive(Clone, Copy)]
pub struct GContext<'a> {
    pub col: c_int,
    pub fill: c_int,
    pub gamma: c_double,
    pub lwd: c_double,
    pub lty: c_int,
    pub lend: c_int,
    pub ljoin: c_int,
    pub lmitre: c_double,
    pub cex: c_double,
    pub ps: c_double,
    pub lineheight: c_double,
    pub fontface: c_int,
    pub fontfamily: [c_char; 201],
    pub pattern_fill: Option<Root<'a>>,
}

impl<'a> GContext<'a> {
    /// R's baseline `R_GE_gcontext` defaults (not all-zero: `gamma = 1.0`,
    /// `lwd = 1.0`, `lty = LTY_SOLID`, round cap/join, `lmitre = 10.0`,
    /// `cex = 1.0`, `ps = 12.0`, `lineheight = 1.2`, `fontface = 1`).
    ///
    /// Single source of truth: `RGeGcontext::zeroed` in `robigo-rtapi` derives
    /// its field defaults directly from here.
    #[inline]
    pub const fn baseline() -> Self {
        Self {
            col: 0,
            fill: 0,
            gamma: 1.0,
            lwd: 1.0,
            lty: LTY_SOLID,
            lend: GE_ROUND_CAP,
            ljoin: GE_ROUND_JOIN,
            lmitre: 10.0,
            cex: 1.0,
            ps: 12.0,
            lineheight: 1.2,
            fontface: 1,
            fontfamily: [0; 201],
            pattern_fill: None,
        }
    }
}

impl Default for GContext<'_> {
    #[inline]
    fn default() -> Self {
        Self::baseline()
    }
}

/// Safe snapshot of `DevDesc` / `GEDevDesc` geometry and capability fields.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevMetrics {
    pub valid: bool,
    pub left: f64,
    pub right: f64,
    pub bottom: f64,
    pub top: f64,
    pub clip_left: f64,
    pub clip_right: f64,
    pub clip_bottom: f64,
    pub clip_top: f64,
    pub x_char_offset: f64,
    pub y_char_offset: f64,
    pub y_line_bias: f64,
    pub ipr: [f64; 2],
    pub cra: [f64; 2],
    pub gamma: f64,
    pub can_clip: bool,
    pub can_change_gamma: bool,
    pub can_h_adj: i32,
    pub startps: f64,
    pub startcol: i32,
    pub startfill: i32,
    pub startlty: i32,
    pub startfont: i32,
    pub startgamma: f64,
    pub has_text_utf8: bool,
    pub want_symbol_utf8: bool,
    pub use_rotated_text_in_contour: bool,
    pub display_list_on: bool,
    pub ask: bool,
    pub record_graphics: bool,
    pub device_version: i32,
    pub has_locator: bool,
}

/// Safe host-inversion trait for the Graphics Engine, implemented by `robigo-rtapi`.
#[allow(clippy::too_many_arguments)]
pub trait GraphicsHost: Sync {
    // ---- Device lifecycle & state slots ----
    fn current_device(&self, cx: &mut Cx) -> RResult<GeDevice>;
    fn num_devices(&self, cx: &Cx) -> i32;
    fn dev_metrics(&self, cx: &Cx, dev: GeDevice) -> DevMetrics;
    fn dev_size_cm(&self, cx: &mut Cx, dev: GeDevice) -> RResult<(f64, f64)>;
    fn set_dev_ask(&self, cx: &mut Cx, dev: GeDevice, ask: bool);
    fn set_dev_y_line_bias(&self, cx: &mut Cx, dev: GeDevice, bias: f64);
    fn set_dev_record_graphics(&self, cx: &mut Cx, dev: GeDevice, on: bool);
    fn set_dev_dirty(&self, cx: &mut Cx, dev: GeDevice);
    fn dev_is_dirty(&self, cx: &Cx, dev: GeDevice) -> bool;
    fn is_replaying(&self, cx: &Cx) -> bool;
    fn base_register_index(&self, cx: &Cx) -> i32;
    fn set_base_register_index(&self, cx: &Cx, idx: i32);
    fn register_base_system(&self, cx: &mut Cx) -> RResult<i32>;
    fn register_grid_system(&self, cx: &mut Cx) -> RResult<i32>;
    fn unregister_system(&self, cx: &mut Cx, idx: i32);
    fn system_tag(&self, cx: &Cx, dev: GeDevice, reg_idx: i32) -> Option<usize>;
    fn set_system_tag(&self, cx: &Cx, dev: GeDevice, reg_idx: i32, tag: usize) -> bool;
    fn init_display_list(&self, cx: &mut Cx, dev: GeDevice) -> RResult<()>;
    fn record_graphic_op(&self, cx: &mut Cx, op: Root<'_>, args: Root<'_>, dev: GeDevice) -> RResult<()>;
    fn release_device_resources(&self, cx: &mut Cx, dev: GeDevice, clear_groups: bool) -> RResult<()>;
    fn release_pattern_ref(&self, cx: &mut Cx, dev: GeDevice, pat: Root<'_>) -> RResult<()>;
    fn dev_locator(&self, cx: &mut Cx, dev: GeDevice) -> RResult<Option<(f64, f64)>>;

    // ---- Coordinate conversions ----
    fn to_device_x(&self, cx: &Cx, x: f64, from: i32, dev: GeDevice) -> f64;
    fn to_device_y(&self, cx: &Cx, y: f64, from: i32, dev: GeDevice) -> f64;
    fn to_device_width(&self, cx: &Cx, w: f64, from: i32, dev: GeDevice) -> f64;
    fn to_device_height(&self, cx: &Cx, h: f64, from: i32, dev: GeDevice) -> f64;
    fn from_device_x(&self, cx: &Cx, x: f64, to: i32, dev: GeDevice) -> f64;
    fn from_device_y(&self, cx: &Cx, y: f64, to: i32, dev: GeDevice) -> f64;
    fn from_device_width(&self, cx: &Cx, w: f64, to: i32, dev: GeDevice) -> f64;
    fn from_device_height(&self, cx: &Cx, h: f64, to: i32, dev: GeDevice) -> f64;

    // ---- Drawing & measurement primitives ----
    fn ge_mode(&self, cx: &mut Cx, mode: i32, dev: GeDevice) -> RResult<()>;
    fn ge_new_page(&self, cx: &mut Cx, gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_set_clip(&self, cx: &mut Cx, x1: f64, y1: f64, x2: f64, y2: f64, dev: GeDevice) -> RResult<()>;
    fn ge_line(&self, cx: &mut Cx, x1: f64, y1: f64, x2: f64, y2: f64, gc: &GContext<'_>, dev: GeDevice)
    -> RResult<()>;
    fn ge_circle(&self, cx: &mut Cx, x: f64, y: f64, r: f64, gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_rect(&self, cx: &mut Cx, x0: f64, y0: f64, x1: f64, y1: f64, gc: &GContext<'_>, dev: GeDevice)
    -> RResult<()>;
    fn ge_polygon(&self, cx: &mut Cx, x: &mut [f64], y: &mut [f64], gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_polyline(&self, cx: &mut Cx, x: &mut [f64], y: &mut [f64], gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_path(
        &self,
        cx: &mut Cx,
        x: &[f64],
        y: &[f64],
        nper: &[i32],
        winding: bool,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_raster(
        &self,
        cx: &mut Cx,
        raster: &[u32],
        w: i32,
        h: i32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        rot: f64,
        interpolate: bool,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_cap(&self, cx: &mut Cx, dev: GeDevice, out: Out<'_>) -> RResult<()>;
    fn ge_symbol(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        pch: i32,
        size: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_text(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        s: &[u8],
        enc: i32,
        x_justify: f64,
        y_justify: f64,
        rot: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_str_width(&self, cx: &mut Cx, s: &[u8], enc: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64>;
    fn ge_str_height(&self, cx: &mut Cx, s: &[u8], enc: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64>;
    fn ge_str_metric(
        &self,
        cx: &mut Cx,
        s: &[u8],
        enc: i32,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<(f64, f64, f64)>;
    fn ge_metric_info(&self, cx: &mut Cx, c: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<(f64, f64, f64)>;
    fn ge_expr_width(&self, cx: &mut Cx, expr: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64>;
    fn ge_expr_height(&self, cx: &mut Cx, expr: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64>;
    fn ge_expr_metric(&self, cx: &mut Cx, expr: Root<'_>, gc: &GContext<'_>, dev: GeDevice)
    -> RResult<(f64, f64, f64)>;
    fn ge_math_text(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        expr: Root<'_>,
        xc: f64,
        yc: f64,
        rot: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_glyph(
        &self,
        cx: &mut Cx,
        glyph_ids: &[i32],
        x: &[f64],
        y: &[f64],
        font: Root<'_>,
        size: f64,
        colour: i32,
        rot: f64,
        dev: GeDevice,
    ) -> RResult<()>;
    fn ge_fill(&self, cx: &mut Cx, path: Root<'_>, rule: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_stroke(&self, cx: &mut Cx, path: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn ge_fill_stroke(&self, cx: &mut Cx, path: Root<'_>, rule: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<()>;
    fn compute_xspline_points(
        &self,
        cx: &mut Cx,
        x: &[f64],
        y: &[f64],
        s: &[f64],
        open: bool,
        rep_ends: bool,
        draw: bool,
        gc: Option<&GContext<'_>>,
        dev: GeDevice,
    ) -> RResult<(Vec<f64>, Vec<f64>)>;

    // ---- Color, line-style, and axis/contour helpers ----
    fn call_rgb_par3(&self, cx: &mut Cx, x: Root<'_>, i: i32, bg: u32) -> RResult<u32>;
    fn call_col2name(&self, cx: &mut Cx, col: u32) -> RResult<String>;
    fn call_str2col(&self, cx: &mut Cx, s: &[u8]) -> RResult<u32>;
    fn ge_lty_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32>;
    fn ge_lty_get(&self, cx: &mut Cx, lty: i32) -> RResult<String>;
    fn ge_lty_get_str(&self, lty: i32) -> String;
    fn ge_lend_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32>;
    fn ge_lend_get(&self, cx: &mut Cx, lend: i32) -> RResult<String>;
    fn ge_ljoin_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32>;
    fn ge_ljoin_get(&self, cx: &mut Cx, ljoin: i32) -> RResult<String>;
    fn ge_string_to_pch(&self, cx: &mut Cx, x: Root<'_>) -> RResult<i32>;
    fn g_pretty(&self, cx: &mut Cx, lo: &mut f64, up: &mut f64, ndiv: &mut i32) -> RResult<()>;
    fn g_axis_pars(&self, cx: &mut Cx, min: &mut f64, max: &mut f64, n: &mut i32, log: bool, axis: i32) -> RResult<()>;
    fn create_at_vector_vals(
        &self,
        cx: &mut Cx,
        ax: &[f64; 3],
        usr: Option<[f64; 2]>,
        nint: i32,
        logflag: bool,
    ) -> RResult<Vec<f64>>;
    fn grid_atom(&self, z: &[f64]) -> f64;
    fn trace_contour_level(
        &self,
        x: &[f64],
        y: &[f64],
        z: &[f64],
        nx: usize,
        ny: usize,
        level: f64,
        atom: f64,
    ) -> Vec<(Vec<f64>, Vec<f64>)>;
}

struct GeHostSlot(&'static dyn GraphicsHost);
robigo_rtcore::impl_rebuilt_ext!(GeHostSlot);

/// Install the Graphics Engine host implementation into `cx`'s isolate.
pub fn install_ge_host(cx: &mut Cx, host: &'static dyn GraphicsHost) {
    cx.set_ext(GeHostSlot(host));
}

/// Retrieve the installed Graphics Engine host implementation for `cx`.
#[inline]
pub fn ge_host(cx: &Cx) -> &'static dyn GraphicsHost {
    cx.ext::<GeHostSlot>().expect("robigo-stdpkgs: GraphicsHost not installed (robigo_rtapi::install not called)").0
}
