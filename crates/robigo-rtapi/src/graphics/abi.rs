#![allow(dead_code)]
//! Exact C ABI structures for GNU R 4.6.2's Graphics Engine
//! (`R_ext/GraphicsDevice.h`, `R_ext/GraphicsEngine.h`).
//!
//! Compile-time `const` assertions verify `size_of` and key `offset_of` values
//! against GNU R 4.6.2's C compiler layout on x86-64 Linux.

use robigo_rtcore::{CSexp, Sexp};
pub use robigo_stdpkgs::ge::{
    GE_BEVEL_JOIN, GE_BUTT_CAP, GE_CM, GE_COPY_STATE, GE_DEVICE, GE_FINALISE_STATE, GE_INCHES, GE_INIT_STATE,
    GE_MITRE_JOIN, GE_NDC, GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE, GE_ROUND_CAP, GE_ROUND_JOIN,
    GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE, GE_SQUARE_CAP, LTY_BLANK, LTY_DASHED, LTY_DOTDASH, LTY_DOTTED, LTY_LONGDASH,
    LTY_SOLID, LTY_TWODASH, MAX_GRAPHICS_SYSTEMS, R_GE_GLYPHS, R_GE_GROUP, R_GE_VERSION, R_MAX_DEVICES, R_TRANWHITE,
    Rboolean, r_alpha, r_transparent,
};
use std::ffi::{c_char, c_double, c_int, c_uint, c_void};

pub type GEcallback = unsafe extern "C" fn(c_int, *mut GEDevDesc, CSexp) -> CSexp;

/// `R_ext/GraphicsEngine.h`: `R_GE_gcontext`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RGeGcontext {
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
    pub pattern_fill: Sexp,
}

impl RGeGcontext {
    #[inline]
    pub const fn zeroed() -> Self {
        let base = robigo_stdpkgs::ge::GContext::baseline();
        Self {
            col: base.col,
            fill: base.fill,
            gamma: base.gamma,
            lwd: base.lwd,
            lty: base.lty,
            lend: base.lend,
            ljoin: base.ljoin,
            lmitre: base.lmitre,
            cex: base.cex,
            ps: base.ps,
            lineheight: base.lineheight,
            fontface: base.fontface,
            fontfamily: base.fontfamily,
            pattern_fill: Sexp::NULL,
        }
    }
}

/// `R_ext/GraphicsDevice.h`: `struct _DevDesc`.
#[repr(C)]
pub struct DevDesc {
    pub left: c_double,
    pub right: c_double,
    pub bottom: c_double,
    pub top: c_double,

    pub clip_left: c_double,
    pub clip_right: c_double,
    pub clip_bottom: c_double,
    pub clip_top: c_double,

    pub x_char_offset: c_double,
    pub y_char_offset: c_double,
    pub y_line_bias: c_double,

    pub ipr: [c_double; 2],
    pub cra: [c_double; 2],
    pub gamma: c_double,

    pub can_clip: Rboolean,
    pub can_change_gamma: Rboolean,
    pub can_h_adj: c_int,

    pub startps: c_double,
    pub startcol: c_int,
    pub startfill: c_int,
    pub startlty: c_int,
    pub startfont: c_int,
    pub startgamma: c_double,

    pub device_specific: *mut c_void,

    pub display_list_on: Rboolean,

    pub can_gen_mouse_down: Rboolean,
    pub can_gen_mouse_move: Rboolean,
    pub can_gen_mouse_up: Rboolean,
    pub can_gen_keybd: Rboolean,
    pub can_gen_idle: Rboolean,

    pub getting_event: Rboolean,

    pub activate: Option<unsafe extern "C" fn(*mut DevDesc)>,
    pub circle: Option<unsafe extern "C" fn(c_double, c_double, c_double, *const RGeGcontext, *mut DevDesc)>,
    pub clip: Option<unsafe extern "C" fn(c_double, c_double, c_double, c_double, *mut DevDesc)>,
    pub close: Option<unsafe extern "C" fn(*mut DevDesc)>,
    pub deactivate: Option<unsafe extern "C" fn(*mut DevDesc)>,
    pub locator: Option<unsafe extern "C" fn(*mut c_double, *mut c_double, *mut DevDesc) -> Rboolean>,
    pub line: Option<unsafe extern "C" fn(c_double, c_double, c_double, c_double, *const RGeGcontext, *mut DevDesc)>,
    pub metric_info: Option<
        unsafe extern "C" fn(c_int, *const RGeGcontext, *mut c_double, *mut c_double, *mut c_double, *mut DevDesc),
    >,
    pub mode: Option<unsafe extern "C" fn(c_int, *mut DevDesc)>,
    pub new_page: Option<unsafe extern "C" fn(*const RGeGcontext, *mut DevDesc)>,
    pub polygon: Option<unsafe extern "C" fn(c_int, *mut c_double, *mut c_double, *const RGeGcontext, *mut DevDesc)>,
    pub polyline: Option<unsafe extern "C" fn(c_int, *mut c_double, *mut c_double, *const RGeGcontext, *mut DevDesc)>,
    pub rect: Option<unsafe extern "C" fn(c_double, c_double, c_double, c_double, *const RGeGcontext, *mut DevDesc)>,
    pub path: Option<
        unsafe extern "C" fn(
            *mut c_double,
            *mut c_double,
            c_int,
            *mut c_int,
            Rboolean,
            *const RGeGcontext,
            *mut DevDesc,
        ),
    >,
    pub raster: Option<
        unsafe extern "C" fn(
            *mut c_uint,
            c_int,
            c_int,
            c_double,
            c_double,
            c_double,
            c_double,
            c_double,
            Rboolean,
            *const RGeGcontext,
            *mut DevDesc,
        ),
    >,
    pub cap: Option<unsafe extern "C" fn(*mut DevDesc) -> CSexp>,
    pub size: Option<unsafe extern "C" fn(*mut c_double, *mut c_double, *mut c_double, *mut c_double, *mut DevDesc)>,
    pub str_width: Option<unsafe extern "C" fn(*const c_char, *const RGeGcontext, *mut DevDesc) -> c_double>,
    pub text: Option<
        unsafe extern "C" fn(c_double, c_double, *const c_char, c_double, c_double, *const RGeGcontext, *mut DevDesc),
    >,
    pub on_exit: Option<unsafe extern "C" fn(*mut DevDesc)>,
    pub get_event: Option<unsafe extern "C" fn(CSexp, *const c_char) -> CSexp>,
    pub new_frame_confirm: Option<unsafe extern "C" fn(*mut DevDesc) -> Rboolean>,

    pub has_text_utf8: Rboolean,
    pub text_utf8: Option<
        unsafe extern "C" fn(c_double, c_double, *const c_char, c_double, c_double, *const RGeGcontext, *mut DevDesc),
    >,
    pub str_width_utf8: Option<unsafe extern "C" fn(*const c_char, *const RGeGcontext, *mut DevDesc) -> c_double>,
    pub want_symbol_utf8: Rboolean,
    pub use_rotated_text_in_contour: Rboolean,

    pub event_env: Sexp,
    pub event_helper: Option<unsafe extern "C" fn(*mut DevDesc, c_int)>,
    pub holdflush: Option<unsafe extern "C" fn(*mut DevDesc, c_int) -> c_int>,

    pub have_transparency: c_int,
    pub have_transparent_bg: c_int,
    pub have_raster: c_int,
    pub have_capture: c_int,
    pub have_locator: c_int,

    pub set_pattern: Option<unsafe extern "C" fn(CSexp, *mut DevDesc) -> CSexp>,
    pub release_pattern: Option<unsafe extern "C" fn(CSexp, *mut DevDesc)>,
    pub set_clip_path: Option<unsafe extern "C" fn(CSexp, CSexp, *mut DevDesc) -> CSexp>,
    pub release_clip_path: Option<unsafe extern "C" fn(CSexp, *mut DevDesc)>,
    pub set_mask: Option<unsafe extern "C" fn(CSexp, CSexp, *mut DevDesc) -> CSexp>,
    pub release_mask: Option<unsafe extern "C" fn(CSexp, *mut DevDesc)>,

    pub device_version: c_int,
    pub device_clip: Rboolean,

    pub define_group: Option<unsafe extern "C" fn(CSexp, c_int, CSexp, *mut DevDesc) -> CSexp>,
    pub use_group: Option<unsafe extern "C" fn(CSexp, CSexp, *mut DevDesc)>,
    pub release_group: Option<unsafe extern "C" fn(CSexp, *mut DevDesc)>,
    pub stroke: Option<unsafe extern "C" fn(CSexp, *const RGeGcontext, *mut DevDesc)>,
    pub fill: Option<unsafe extern "C" fn(CSexp, c_int, *const RGeGcontext, *mut DevDesc)>,
    pub fill_stroke: Option<unsafe extern "C" fn(CSexp, c_int, *const RGeGcontext, *mut DevDesc)>,
    pub capabilities: Option<unsafe extern "C" fn(CSexp) -> CSexp>,
    pub glyph: Option<
        unsafe extern "C" fn(
            c_int,
            *mut c_int,
            *mut c_double,
            *mut c_double,
            CSexp,
            c_double,
            c_int,
            c_double,
            *mut DevDesc,
        ),
    >,

    pub reserved: [c_char; 64],
}

/// `R_ext/GraphicsEngine.h`: `GESystemDesc`.
#[repr(C)]
pub struct GESystemDesc {
    pub system_specific: *mut c_void,
    pub callback: Option<GEcallback>,
}

/// `R_ext/GraphicsEngine.h`: `struct _GEDevDesc`.
#[repr(C)]
pub struct GEDevDesc {
    pub dev: *mut DevDesc,
    pub display_list_on: Rboolean,
    pub display_list: Sexp,
    pub dl_last_elt: Sexp,
    pub saved_snapshot: Sexp,
    pub dirty: Rboolean,
    pub record_graphics: Rboolean,
    pub lock: Rboolean,
    pub gesd: [*mut GESystemDesc; MAX_GRAPHICS_SYSTEMS],
    pub ask: Rboolean,
    pub appending: Rboolean,
}

// Compile-time ABI checks against GNU R 4.6.2 C layout on 64-bit targets.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<RGeGcontext>() == 288);
    assert!(offset_of!(RGeGcontext, pattern_fill) == 280);
    assert!(size_of::<DevDesc>() == 656);
    assert!(offset_of!(DevDesc, activate) == 216);
    assert!(offset_of!(DevDesc, has_text_utf8) == 392);
    assert!(offset_of!(DevDesc, event_env) == 424);
    assert!(offset_of!(DevDesc, device_version) == 520);
    assert!(offset_of!(DevDesc, glyph) == 584);
    assert!(offset_of!(DevDesc, reserved) == 592);
    assert!(size_of::<GESystemDesc>() == 16);
    assert!(size_of::<GEDevDesc>() == 256);
    assert!(offset_of!(GEDevDesc, gesd) == 56);
    assert!(offset_of!(GEDevDesc, appending) == 252);
};
