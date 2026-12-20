//! Base graphics parameter structures (`GPar`, `GTrans`, `GUnit`, `BaseSystemState`).
//!
//! Ported from GNU R 4.6.2 `src/include/Graphics.h`, `src/include/GraphicsBase.h`,
//! `src/include/Rgraphics.h`, and `src/library/graphics/src/{base.c, graphics.c}`.

use crate::ge::{GContext, GE_ROUND_CAP, GE_ROUND_JOIN, GeDevice, LTY_SOLID, MAX_GRAPHICS_SYSTEMS, Rboolean, ge_host};
use robigo_rtcore::{Cx, RResult};
use std::cell::RefCell;
use std::ffi::{c_char, c_double, c_int, c_uchar, c_uint, c_ushort};

pub const MAX_LAYOUT_ROWS: usize = 200;
pub const MAX_LAYOUT_COLS: usize = 200;
pub const MAX_LAYOUT_CELLS: usize = 10007;

/// `R_RGB(r, g, b)` = `(r) | ((g) << 8) | ((b) << 16) | 0xFF000000`.
pub const fn r_rgb(r: u8, g: u8, b: u8) -> c_uint {
    (r as c_uint) | ((g as c_uint) << 8) | ((b as c_uint) << 16) | 0xff00_0000
}

pub const R_NA_REAL: f64 = robigo_heap::NA_REAL;

/// `Rgraphics.h:GUnit` coordinate systems and units.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GUnit {
    Device = 0,
    Ndc = 1,
    Oma1 = 2,
    Oma2 = 3,
    Oma3 = 4,
    Oma4 = 5,
    Nic = 6,
    Nfc = 7,
    Mar1 = 8,
    Mar2 = 9,
    Mar3 = 10,
    Mar4 = 11,
    User = 12,
    Inches = 13,
    Lines = 14,
    Chars = 15,
    Npc = 16,
}

impl GUnit {
    pub fn from_c_int(v: c_int) -> Option<Self> {
        match v {
            0 => Some(Self::Device),
            1 => Some(Self::Ndc),
            2 => Some(Self::Oma1),
            3 => Some(Self::Oma2),
            4 => Some(Self::Oma3),
            5 => Some(Self::Oma4),
            6 => Some(Self::Nic),
            7 => Some(Self::Nfc),
            8 => Some(Self::Mar1),
            9 => Some(Self::Mar2),
            10 => Some(Self::Mar3),
            11 => Some(Self::Mar4),
            12 => Some(Self::User),
            13 => Some(Self::Inches),
            14 => Some(Self::Lines),
            15 => Some(Self::Chars),
            16 => Some(Self::Npc),
            _ => None,
        }
    }
}

/// `Graphics.h:GTrans`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GTrans {
    pub ax: c_double,
    pub bx: c_double,
    pub ay: c_double,
    pub by: c_double,
}

/// `Graphics.h:GPar` — C-compatible field ordering; snapshot bytes are produced and
/// consumed only by `to_snapshot_bytes`/`from_snapshot_bytes` (self-consistent with
/// this runtime, not byte-compatible with GNU R's C `GPar` RAWSXP snapshots).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GPar {
    pub state: c_int,
    pub valid: Rboolean,

    pub adj: c_double,
    pub ann: Rboolean,
    pub bg: c_uint,
    pub bty: c_char,
    pub cex: c_double,
    pub lheight: c_double,
    pub col: c_uint,
    pub crt: c_double,
    pub din: [c_double; 2],
    pub err: c_int,
    pub fg: c_uint,
    pub family: [c_char; 201],
    pub font: c_int,
    pub gamma: c_double,
    pub lab: [c_int; 3],
    pub las: c_int,
    pub lty: c_int,
    pub lwd: c_double,
    pub lend: c_int,
    pub ljoin: c_int,
    pub lmitre: c_double,
    pub mgp: [c_double; 3],
    pub mkh: c_double,
    pub pch: c_int,
    pub ps: c_double,
    pub smo: c_int,
    pub srt: c_double,
    pub tck: c_double,
    pub tcl: c_double,
    pub xaxp: [c_double; 3],
    pub xaxs: c_char,
    pub xaxt: c_char,
    pub xlog: Rboolean,
    pub xpd: c_int,
    pub oldxpd: c_int,
    pub yaxp: [c_double; 3],
    pub yaxs: c_char,
    pub yaxt: c_char,
    pub ylog: Rboolean,

    pub cexbase: c_double,
    pub cexmain: c_double,
    pub cexlab: c_double,
    pub cexsub: c_double,
    pub cexaxis: c_double,

    pub fontmain: c_int,
    pub fontlab: c_int,
    pub fontsub: c_int,
    pub fontaxis: c_int,

    pub colmain: c_uint,
    pub collab: c_uint,
    pub colsub: c_uint,
    pub colaxis: c_uint,

    pub layout: Rboolean,

    pub numrows: c_int,
    pub numcols: c_int,
    pub current_figure: c_int,
    pub last_figure: c_int,
    pub heights: [c_double; MAX_LAYOUT_ROWS],
    pub widths: [c_double; MAX_LAYOUT_COLS],
    pub cm_heights: [c_int; MAX_LAYOUT_ROWS],
    pub cm_widths: [c_int; MAX_LAYOUT_COLS],
    pub order: [c_ushort; MAX_LAYOUT_CELLS],
    pub rspct: c_int,
    pub respect: [c_uchar; MAX_LAYOUT_CELLS],

    pub mfind: c_int,

    pub fig: [c_double; 4],
    pub fin: [c_double; 2],
    pub f_units: GUnit,
    pub plt: [c_double; 4],
    pub pin: [c_double; 2],
    pub p_units: GUnit,
    pub default_figure: Rboolean,
    pub default_plot: Rboolean,

    pub mar: [c_double; 4],
    pub mai: [c_double; 4],
    pub m_units: GUnit,
    pub mex: c_double,
    pub oma: [c_double; 4],
    pub omi: [c_double; 4],
    pub omd: [c_double; 4],
    pub o_units: GUnit,
    pub pty: c_char,

    pub usr: [c_double; 4],
    pub logusr: [c_double; 4],

    pub new: Rboolean,
    pub devmode: c_int,

    pub x_ndc_per_char: c_double,
    pub y_ndc_per_char: c_double,
    pub x_ndc_per_line: c_double,
    pub y_ndc_per_line: c_double,
    pub x_ndc_per_inch: c_double,
    pub y_ndc_per_inch: c_double,

    pub fig2dev: GTrans,
    pub inner2dev: GTrans,
    pub ndc2dev: GTrans,
    pub win2fig: GTrans,

    pub scale: c_double,
}

trait SnapshotField: Sized {
    fn encode(&self, dst: &mut [u8]);
    fn decode(src: &[u8]) -> Option<Self>;
}

impl SnapshotField for c_int {
    fn encode(&self, dst: &mut [u8]) {
        dst[..4].copy_from_slice(&self.to_ne_bytes());
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(src.get(..4)?.try_into().ok()?))
    }
}

impl SnapshotField for c_uint {
    fn encode(&self, dst: &mut [u8]) {
        dst[..4].copy_from_slice(&self.to_ne_bytes());
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(src.get(..4)?.try_into().ok()?))
    }
}

impl SnapshotField for c_double {
    fn encode(&self, dst: &mut [u8]) {
        dst[..8].copy_from_slice(&self.to_ne_bytes());
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(src.get(..8)?.try_into().ok()?))
    }
}

// (i8, not c_char: c_char is u8 on aarch64, c_uchar's impl below; the
// byte is the same either way)
impl SnapshotField for i8 {
    fn encode(&self, dst: &mut [u8]) {
        dst[0] = *self as u8;
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(*src.first()? as i8)
    }
}

impl SnapshotField for c_uchar {
    fn encode(&self, dst: &mut [u8]) {
        dst[0] = *self;
    }
    fn decode(src: &[u8]) -> Option<Self> {
        src.first().copied()
    }
}

impl SnapshotField for c_ushort {
    fn encode(&self, dst: &mut [u8]) {
        dst[..2].copy_from_slice(&self.to_ne_bytes());
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(src.get(..2)?.try_into().ok()?))
    }
}

// The snapshot codec stores each `GUnit` field as a 4-byte `c_int` at its
// `repr(C)` offset; pin the size so a repr change cannot corrupt `GPar` snapshots.
const _: () = assert!(std::mem::size_of::<GUnit>() == std::mem::size_of::<c_int>());

impl SnapshotField for GUnit {
    fn encode(&self, dst: &mut [u8]) {
        (*self as c_int).encode(dst);
    }
    fn decode(src: &[u8]) -> Option<Self> {
        GUnit::from_c_int(c_int::decode(src)?)
    }
}

impl SnapshotField for GTrans {
    fn encode(&self, dst: &mut [u8]) {
        self.ax.encode(&mut dst[std::mem::offset_of!(GTrans, ax)..]);
        self.bx.encode(&mut dst[std::mem::offset_of!(GTrans, bx)..]);
        self.ay.encode(&mut dst[std::mem::offset_of!(GTrans, ay)..]);
        self.by.encode(&mut dst[std::mem::offset_of!(GTrans, by)..]);
    }
    fn decode(src: &[u8]) -> Option<Self> {
        Some(Self {
            ax: c_double::decode(src.get(std::mem::offset_of!(GTrans, ax)..)?)?,
            bx: c_double::decode(src.get(std::mem::offset_of!(GTrans, bx)..)?)?,
            ay: c_double::decode(src.get(std::mem::offset_of!(GTrans, ay)..)?)?,
            by: c_double::decode(src.get(std::mem::offset_of!(GTrans, by)..)?)?,
        })
    }
}

impl<T: SnapshotField + Copy, const N: usize> SnapshotField for [T; N] {
    fn encode(&self, dst: &mut [u8]) {
        let stride = std::mem::size_of::<T>();
        for (i, v) in self.iter().enumerate() {
            v.encode(&mut dst[i * stride..(i + 1) * stride]);
        }
    }
    fn decode(src: &[u8]) -> Option<Self> {
        let stride = std::mem::size_of::<T>();
        let mut out = [T::decode(src.get(..stride)?)?; N];
        for (i, slot) in out.iter_mut().enumerate().skip(1) {
            *slot = T::decode(src.get(i * stride..(i + 1) * stride)?)?;
        }
        Some(out)
    }
}

macro_rules! gpar_snapshot_fields {
    ($cb:ident) => {
        $cb!(
            state,
            valid,
            adj,
            ann,
            bg,
            bty,
            cex,
            lheight,
            col,
            crt,
            din,
            err,
            fg,
            family,
            font,
            gamma,
            lab,
            las,
            lty,
            lwd,
            lend,
            ljoin,
            lmitre,
            mgp,
            mkh,
            pch,
            ps,
            smo,
            srt,
            tck,
            tcl,
            xaxp,
            xaxs,
            xaxt,
            xlog,
            xpd,
            oldxpd,
            yaxp,
            yaxs,
            yaxt,
            ylog,
            cexbase,
            cexmain,
            cexlab,
            cexsub,
            cexaxis,
            fontmain,
            fontlab,
            fontsub,
            fontaxis,
            colmain,
            collab,
            colsub,
            colaxis,
            layout,
            numrows,
            numcols,
            current_figure,
            last_figure,
            heights,
            widths,
            cm_heights,
            cm_widths,
            order,
            rspct,
            respect,
            mfind,
            fig,
            fin,
            f_units,
            plt,
            pin,
            p_units,
            default_figure,
            default_plot,
            mar,
            mai,
            m_units,
            mex,
            oma,
            omi,
            omd,
            o_units,
            pty,
            usr,
            logusr,
            new,
            devmode,
            x_ndc_per_char,
            y_ndc_per_char,
            x_ndc_per_line,
            y_ndc_per_line,
            x_ndc_per_inch,
            y_ndc_per_inch,
            fig2dev,
            inner2dev,
            ndc2dev,
            win2fig,
            scale
        )
    };
}

impl GPar {
    /// Zeroed `GPar` (pure safe Rust, zero `unsafe`).
    pub fn zeroed() -> Self {
        Self {
            state: 0,
            valid: 0,
            adj: 0.0,
            ann: 0,
            bg: 0,
            bty: 0,
            cex: 0.0,
            lheight: 0.0,
            col: 0,
            crt: 0.0,
            din: [0.0; 2],
            err: 0,
            fg: 0,
            family: [0; 201],
            font: 0,
            gamma: 0.0,
            lab: [0; 3],
            las: 0,
            lty: 0,
            lwd: 0.0,
            lend: 0,
            ljoin: 0,
            lmitre: 0.0,
            mgp: [0.0; 3],
            mkh: 0.0,
            pch: 0,
            ps: 0.0,
            smo: 0,
            srt: 0.0,
            tck: 0.0,
            tcl: 0.0,
            xaxp: [0.0; 3],
            xaxs: 0,
            xaxt: 0,
            xlog: 0,
            xpd: 0,
            oldxpd: 0,
            yaxp: [0.0; 3],
            yaxs: 0,
            yaxt: 0,
            ylog: 0,
            cexbase: 0.0,
            cexmain: 0.0,
            cexlab: 0.0,
            cexsub: 0.0,
            cexaxis: 0.0,
            fontmain: 0,
            fontlab: 0,
            fontsub: 0,
            fontaxis: 0,
            colmain: 0,
            collab: 0,
            colsub: 0,
            colaxis: 0,
            layout: 0,
            numrows: 0,
            numcols: 0,
            current_figure: 0,
            last_figure: 0,
            heights: [0.0; MAX_LAYOUT_ROWS],
            widths: [0.0; MAX_LAYOUT_COLS],
            cm_heights: [0; MAX_LAYOUT_ROWS],
            cm_widths: [0; MAX_LAYOUT_COLS],
            order: [0; MAX_LAYOUT_CELLS],
            rspct: 0,
            respect: [0; MAX_LAYOUT_CELLS],
            mfind: 0,
            fig: [0.0; 4],
            fin: [0.0; 2],
            f_units: GUnit::Device,
            plt: [0.0; 4],
            pin: [0.0; 2],
            p_units: GUnit::Device,
            default_figure: 0,
            default_plot: 0,
            mar: [0.0; 4],
            mai: [0.0; 4],
            m_units: GUnit::Device,
            mex: 0.0,
            oma: [0.0; 4],
            omi: [0.0; 4],
            omd: [0.0; 4],
            o_units: GUnit::Device,
            pty: 0,
            usr: [0.0; 4],
            logusr: [0.0; 4],
            new: 0,
            devmode: 0,
            x_ndc_per_char: 0.0,
            y_ndc_per_char: 0.0,
            x_ndc_per_line: 0.0,
            y_ndc_per_line: 0.0,
            x_ndc_per_inch: 0.0,
            y_ndc_per_inch: 0.0,
            fig2dev: GTrans::default(),
            inner2dev: GTrans::default(),
            ndc2dev: GTrans::default(),
            win2fig: GTrans::default(),
            scale: 0.0,
        }
    }

    /// Encode `GPar` into a zero-initialized byte buffer matching C's `GPar` layout.
    pub fn to_snapshot_bytes(&self) -> Vec<u8> {
        let mut buf = vec![0u8; std::mem::size_of::<Self>()];
        macro_rules! encode_all {
            ($($field:ident),+ $(,)?) => {
                $(
                    self.$field.encode(&mut buf[std::mem::offset_of!(GPar, $field)..]);
                )+
            };
        }
        gpar_snapshot_fields!(encode_all);
        buf
    }

    /// Decode and validate a `GPar` from a C-layout snapshot byte buffer.
    /// Returns `None` if the length mismatches or any enum field (`GUnit`) is out of range.
    pub fn from_snapshot_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != std::mem::size_of::<Self>() {
            return None;
        }
        macro_rules! decode_all {
            ($($field:ident),+ $(,)?) => {
                Self {
                    $(
                        $field: SnapshotField::decode(bytes.get(std::mem::offset_of!(GPar, $field)..)?)?,
                    )+
                }
            };
        }
        let gp = gpar_snapshot_fields!(decode_all);
        // `family` is read as a C string via `CStr::from_ptr(dp.family.as_ptr())`
        // when querying `par("family")`, so restored snapshots must be NUL-terminated.
        if !gp.family.contains(&0) {
            return None;
        }
        if gp.numrows < 1
            || gp.numcols < 1
            || gp.last_figure < 1
            || gp.last_figure == i32::MAX
            || gp.current_figure < 1
            || gp.current_figure > gp.last_figure + 1
        {
            return None;
        }
        if gp.layout != 0
            && (gp.numrows as usize > MAX_LAYOUT_ROWS
                || gp.numcols as usize > MAX_LAYOUT_COLS
                || (gp.numrows as usize).saturating_mul(gp.numcols as usize) > MAX_LAYOUT_CELLS
                || gp.last_figure as usize > MAX_LAYOUT_CELLS)
        {
            return None;
        }
        Some(gp)
    }
}

/// `GraphicsBase.h:baseSystemState`, plus per-device `saved_pars` for `GSavePars`/`GRestorePars`
/// (replaces GNU R's process-global `static` save variables so multi-isolate stays clean).
#[repr(C)]
pub struct BaseSystemState {
    pub dp: GPar,
    pub gp: GPar,
    pub dp_saved: GPar,
    pub base_device: Rboolean,
    pub saved_pars: GPar,
}

/// `graphics.c:GInit(GPar *dp)`.
// R: graphics.c:GInit
pub fn g_init(dp: &mut GPar) {
    dp.state = 0;
    dp.valid = 0;

    dp.ann = 1;
    dp.err = 0;
    dp.bty = b'o' as c_char;

    dp.mkh = 0.001;
    dp.cex = 1.0;
    dp.lheight = 1.0;
    dp.cexbase = 1.0;
    dp.cexmain = 1.2;
    dp.cexlab = 1.0;
    dp.cexsub = 1.0;
    dp.cexaxis = 1.0;

    dp.col = r_rgb(0, 0, 0);
    dp.colmain = r_rgb(0, 0, 0);
    dp.collab = r_rgb(0, 0, 0);
    dp.colsub = r_rgb(0, 0, 0);
    dp.colaxis = r_rgb(0, 0, 0);
    dp.gamma = 1.0;

    dp.scale = 1.0;
    dp.family = [0; 201];
    dp.font = 1;
    dp.fontmain = 2;
    dp.fontlab = 1;
    dp.fontsub = 1;
    dp.fontaxis = 1;

    dp.pch = 1;
    dp.lty = LTY_SOLID;
    dp.lend = GE_ROUND_CAP;
    dp.ljoin = GE_ROUND_JOIN;
    dp.lmitre = 10.0;
    dp.smo = 1;

    dp.adj = 0.5;
    dp.crt = 0.0;
    dp.srt = 0.0;

    dp.mgp = [3.0, 1.0, 0.0];

    dp.lab = [5, 5, 7];
    dp.las = 0;
    dp.tck = R_NA_REAL;
    dp.tcl = -0.5;
    dp.xaxp = [0.0, 1.0, 5.0];
    dp.xaxs = b'r' as c_char;
    dp.xaxt = b's' as c_char;
    dp.xlog = 0;
    dp.xpd = 0;
    dp.oldxpd = -99;
    dp.yaxp = [0.0, 1.0, 5.0];
    dp.yaxs = b'r' as c_char;
    dp.yaxt = b's' as c_char;
    dp.ylog = 0;

    dp.mex = 1.0;
    dp.oma = [0.0; 4];
    dp.o_units = GUnit::Lines;
    dp.fig = [0.0, 1.0, 0.0, 1.0];
    dp.f_units = GUnit::Nic;
    dp.default_figure = 1;
    dp.p_units = GUnit::Nfc;
    dp.default_plot = 1;

    dp.mar = [5.1, 4.1, 4.1, 2.1];
    dp.m_units = GUnit::Lines;

    dp.layout = 0;
    dp.mfind = 0;

    dp.numrows = 1;
    dp.numcols = 1;
    dp.current_figure = 1;
    dp.last_figure = 1;
    dp.heights[0] = 1.0;
    dp.widths[0] = 1.0;
    dp.cm_heights[0] = 0;
    dp.cm_widths[0] = 0;
    dp.order[0] = 1;
    dp.rspct = 0;
    dp.respect[0] = 0;

    dp.new = 0;
    dp.devmode = -99;
    dp.pty = b'm' as c_char;
    dp.lwd = 1.0;

    dp.usr = [0.0, 1.0, 0.0, 1.0];
}

#[inline]
pub fn copy_gpar(src: &GPar, dst: &mut GPar) {
    *dst = *src;
}

/// Per-isolate storage for `BaseSystemState` instances keyed by 1-based tags
/// stored in `GESystemDesc::system_specific`.
struct BaseGraphicsTable(RefCell<Vec<Option<Box<BaseSystemState>>>>);
robigo_rtcore::impl_blocking_ext!(BaseGraphicsTable);

pub fn alloc_bss(cx: &mut Cx, bss: Box<BaseSystemState>) -> usize {
    if cx.ext::<BaseGraphicsTable>().is_none() {
        cx.set_ext(BaseGraphicsTable(RefCell::new(Vec::new())));
    }
    let tbl = cx.ext::<BaseGraphicsTable>().expect("BaseGraphicsTable installed");
    let mut slots = tbl.0.borrow_mut();
    for (i, slot) in slots.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(bss);
            return i + 1;
        }
    }
    slots.push(Some(bss));
    slots.len()
}

pub fn free_bss(cx: &Cx, tag: usize) {
    if tag == 0 {
        return;
    }
    if let Some(tbl) = cx.ext::<BaseGraphicsTable>() {
        let mut slots = tbl.0.borrow_mut();
        if let Some(slot) = slots.get_mut(tag - 1) {
            *slot = None;
        }
    }
}

fn bss_slot_idx(cx: &mut Cx, dd: GeDevice) -> RResult<usize> {
    let idx = ge_host(cx).base_register_index(cx);
    if idx < 0 || (idx as usize) >= MAX_GRAPHICS_SYSTEMS {
        return Err(cx.error("the base graphics system is not registered"));
    }
    if dd.is_null() {
        return Err(cx.error("no graphics device is active"));
    }
    let Some(tag) = ge_host(cx).system_tag(cx, dd, idx) else {
        return Err(cx.error("the base graphics system is not registered"));
    };
    if tag == 0 {
        return Err(cx.error("the base graphics system is not registered"));
    }
    Ok(tag - 1)
}

#[inline]
pub fn with_bss<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&BaseSystemState) -> R) -> RResult<R> {
    let slot = bss_slot_idx(cx, dd)?;
    let out = {
        let Some(tbl) = cx.ext::<BaseGraphicsTable>() else {
            return Err(cx.error("the base graphics system is not registered"));
        };
        let guard = tbl.0.borrow();
        guard.get(slot).and_then(|o| o.as_deref()).map(f)
    };
    out.ok_or_else(|| cx.error("the base graphics system is not registered"))
}

#[inline]
pub fn with_bss_mut<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&mut BaseSystemState) -> R) -> RResult<R> {
    let slot = bss_slot_idx(cx, dd)?;
    let out = {
        let Some(tbl) = cx.ext::<BaseGraphicsTable>() else {
            return Err(cx.error("the base graphics system is not registered"));
        };
        let mut guard = tbl.0.borrow_mut();
        guard.get_mut(slot).and_then(|o| o.as_deref_mut()).map(f)
    };
    out.ok_or_else(|| cx.error("the base graphics system is not registered"))
}

#[inline]
pub fn with_gp<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&GPar) -> R) -> RResult<R> {
    with_bss(cx, dd, |bss| f(&bss.gp))
}

#[inline]
pub fn with_gp_mut<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&mut GPar) -> R) -> RResult<R> {
    with_bss_mut(cx, dd, |bss| f(&mut bss.gp))
}

#[inline]
pub fn with_dp<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&GPar) -> R) -> RResult<R> {
    with_bss(cx, dd, |bss| f(&bss.dp))
}

#[inline]
pub fn with_dp_gp_mut<R>(cx: &mut Cx, dd: GeDevice, f: impl FnOnce(&mut GPar, &mut GPar) -> R) -> RResult<R> {
    with_bss_mut(cx, dd, |bss| f(&mut bss.dp, &mut bss.gp))
}

pub fn set_base_device(cx: &mut Cx, val: bool, dd: GeDevice) -> RResult<()> {
    with_bss_mut(cx, dd, |bss| {
        bss.base_device = val as Rboolean;
    })
}

/// `graphics.c:gcontextFromGP(pGEcontext gc, pGEDevDesc dd)`.
// R: graphics.c:gcontextFromGP
pub fn gcontext_from_gp(cx: &mut Cx, dd: GeDevice) -> RResult<GContext<'static>> {
    with_gp(cx, dd, |gp| GContext {
        col: gp.col as c_int,
        fill: gp.bg as c_int,
        gamma: gp.gamma,
        lwd: gp.lwd * gp.scale,
        lty: gp.lty,
        lend: gp.lend,
        ljoin: gp.ljoin,
        lmitre: gp.lmitre,
        cex: gp.cex,
        ps: gp.ps * gp.scale,
        lineheight: gp.lheight,
        fontface: gp.font,
        fontfamily: gp.family,
        pattern_fill: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpar_snapshot_validation_boundaries() {
        let mut gp = GPar::zeroed();
        g_init(&mut gp);
        let bytes = gp.to_snapshot_bytes();
        assert!(GPar::from_snapshot_bytes(&bytes).is_some());

        // Zeroed numrows/numcols rejected
        let zero = vec![0u8; std::mem::size_of::<GPar>()];
        assert!(GPar::from_snapshot_bytes(&zero).is_none());

        // Invalid GUnit discriminant rejected
        let bad_unit = vec![0xffu8; std::mem::size_of::<GPar>()];
        assert!(GPar::from_snapshot_bytes(&bad_unit).is_none());

        // mfrow = c(201, 1) with layout == 0 accepted
        let mut mf = gp;
        mf.layout = 0;
        mf.numrows = 201;
        mf.numcols = 1;
        mf.last_figure = 201;
        mf.current_figure = 202;
        assert!(GPar::from_snapshot_bytes(&mf.to_snapshot_bytes()).is_some());

        // layout == 1 with numrows > MAX_LAYOUT_ROWS rejected
        let mut bad_layout = mf;
        bad_layout.layout = 1;
        assert!(GPar::from_snapshot_bytes(&bad_layout.to_snapshot_bytes()).is_none());

        // Figure counter overflow boundary (last_figure == i32::MAX) rejected
        let mut max_fig = gp;
        max_fig.layout = 0;
        max_fig.last_figure = i32::MAX;
        max_fig.current_figure = i32::MAX;
        assert!(GPar::from_snapshot_bytes(&max_fig.to_snapshot_bytes()).is_none());
    }
}
