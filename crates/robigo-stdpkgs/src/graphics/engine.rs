//! Base graphics engine, coordinate conversions, layouts, clipping, and drawing
//! primitives (`graphics.c`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/graphics.c`.

use super::gpar::{
    GPar, GUnit, MAX_LAYOUT_COLS, MAX_LAYOUT_ROWS, copy_gpar, gcontext_from_gp, set_base_device, with_bss_mut, with_dp,
    with_dp_gp_mut, with_gp, with_gp_mut,
};
use super::helpers::{is_nil, warn};
use crate::ge::{CE_SYMBOL, GeDevice, LTY_BLANK, LTY_SOLID, R_TRANWHITE, ge_host};
use robigo_rtcore::{Cx, RResult, Root};
use std::ffi::{c_char, c_int, c_uint};

const DEG2RAD: f64 = std::f64::consts::PI / 180.0;
const FLT_EPSILON: f64 = f32::EPSILON as f64;

#[inline]
pub fn r_log10(x: f64) -> f64 {
    if x.is_finite() && x > 0.0 { x.log10() } else { f64::NAN }
}

#[inline]
fn r_exp10(x: f64) -> f64 {
    10.0f64.powf(x)
}

#[inline]
fn ldexp_f64(x: f64, exp: i32) -> f64 {
    x * (2.0f64).powi(exp)
}

// ---- Unit conversions -------------------------------------------------------

#[inline]
fn x_ndc_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x * gp.ndc2dev.bx.abs()
}
#[inline]
fn y_ndc_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y * gp.ndc2dev.by.abs()
}
#[inline]
fn x_nic_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x * gp.inner2dev.bx.abs()
}
#[inline]
fn y_nic_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y * gp.inner2dev.by.abs()
}
#[inline]
fn x_nfc_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x * gp.fig2dev.bx.abs()
}
#[inline]
fn y_nfc_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y * gp.fig2dev.by.abs()
}
#[inline]
fn x_npc_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x_nfc_to_dev_units(x * (gp.plt[1] - gp.plt[0]), gp)
}
#[inline]
fn y_npc_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y_nfc_to_dev_units(y * (gp.plt[3] - gp.plt[2]), gp)
}
#[inline]
fn x_usr_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x_nfc_to_dev_units(x * gp.win2fig.bx, gp)
}
#[inline]
fn y_usr_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y_nfc_to_dev_units(y * gp.win2fig.by, gp)
}
#[inline]
fn x_inch_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev_units(x * gp.x_ndc_per_inch, gp)
}
#[inline]
fn y_inch_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev_units(y * gp.y_ndc_per_inch, gp)
}
#[inline]
fn x_line_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev_units(x * gp.x_ndc_per_line, gp)
}
#[inline]
fn y_line_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev_units(y * gp.y_ndc_per_line, gp)
}
#[inline]
fn x_char_to_dev_units(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev_units(x * gp.cex * gp.x_ndc_per_char, gp)
}
#[inline]
fn y_char_to_dev_units(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev_units(y * gp.cex * gp.y_ndc_per_char, gp)
}

#[inline]
fn x_dev_to_ndc_units(x: f64, gp: &GPar) -> f64 {
    x / gp.ndc2dev.bx.abs()
}
#[inline]
fn y_dev_to_ndc_units(y: f64, gp: &GPar) -> f64 {
    y / gp.ndc2dev.by.abs()
}
#[inline]
fn x_dev_to_nic_units(x: f64, gp: &GPar) -> f64 {
    x / gp.inner2dev.bx.abs()
}
#[inline]
fn y_dev_to_nic_units(y: f64, gp: &GPar) -> f64 {
    y / gp.inner2dev.by.abs()
}
#[inline]
fn x_dev_to_nfc_units(x: f64, gp: &GPar) -> f64 {
    x / gp.fig2dev.bx.abs()
}
#[inline]
fn y_dev_to_nfc_units(y: f64, gp: &GPar) -> f64 {
    y / gp.fig2dev.by.abs()
}
#[inline]
fn x_dev_to_npc_units(x: f64, gp: &GPar) -> f64 {
    x_dev_to_nfc_units(x, gp) / (gp.plt[1] - gp.plt[0])
}
#[inline]
fn y_dev_to_npc_units(y: f64, gp: &GPar) -> f64 {
    y_dev_to_nfc_units(y, gp) / (gp.plt[3] - gp.plt[2])
}
#[inline]
fn x_dev_to_usr_units(x: f64, gp: &GPar) -> f64 {
    x_dev_to_nfc_units(x, gp) / gp.win2fig.bx
}
#[inline]
fn y_dev_to_usr_units(y: f64, gp: &GPar) -> f64 {
    y_dev_to_nfc_units(y, gp) / gp.win2fig.by
}
#[inline]
fn x_dev_to_inch_units(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc_units(x, gp) / gp.x_ndc_per_inch
}
#[inline]
fn y_dev_to_inch_units(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc_units(y, gp) / gp.y_ndc_per_inch
}
#[inline]
fn x_dev_to_line_units(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc_units(x, gp) / gp.x_ndc_per_line
}
#[inline]
fn y_dev_to_line_units(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc_units(y, gp) / gp.y_ndc_per_line
}
#[inline]
fn x_dev_to_char_units(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc_units(x, gp) / (gp.cex * gp.x_ndc_per_char)
}
#[inline]
fn y_dev_to_char_units(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc_units(y, gp) / (gp.cex * gp.y_ndc_per_char)
}

pub fn g_convert_x_units(cx: &mut Cx, x: f64, from: GUnit, to: GUnit, dd: GeDevice) -> RResult<f64> {
    with_gp(cx, dd, |gp| -> Result<f64, &'static str> {
        let dev = match from {
            GUnit::Device => x,
            GUnit::Ndc => x_ndc_to_dev_units(x, gp),
            GUnit::Nic => x_nic_to_dev_units(x, gp),
            GUnit::Nfc => x_nfc_to_dev_units(x, gp),
            GUnit::Npc => x_npc_to_dev_units(x, gp),
            GUnit::User => x_usr_to_dev_units(x, gp),
            GUnit::Inches => x_inch_to_dev_units(x, gp),
            GUnit::Lines => x_line_to_dev_units(x, gp),
            GUnit::Chars => x_char_to_dev_units(x, gp),
            _ => return Err("bad units specified in 'GConvertXUnits'"),
        };
        let res = match to {
            GUnit::Device => dev,
            GUnit::Ndc => x_dev_to_ndc_units(dev, gp),
            GUnit::Nic => x_dev_to_nic_units(dev, gp),
            GUnit::Nfc => x_dev_to_nfc_units(dev, gp),
            GUnit::Npc => x_dev_to_npc_units(dev, gp),
            GUnit::User => x_dev_to_usr_units(dev, gp),
            GUnit::Inches => x_dev_to_inch_units(dev, gp),
            GUnit::Lines => x_dev_to_line_units(dev, gp),
            GUnit::Chars => x_dev_to_char_units(dev, gp),
            _ => return Err("bad units specified in 'GConvertXUnits'"),
        };
        Ok(res)
    })?
    .map_err(|msg| cx.error(msg))
}

pub fn g_convert_y_units(cx: &mut Cx, y: f64, from: GUnit, to: GUnit, dd: GeDevice) -> RResult<f64> {
    with_gp(cx, dd, |gp| -> Result<f64, &'static str> {
        let dev = match from {
            GUnit::Device => y,
            GUnit::Ndc => y_ndc_to_dev_units(y, gp),
            GUnit::Nic => y_nic_to_dev_units(y, gp),
            GUnit::Nfc => y_nfc_to_dev_units(y, gp),
            GUnit::Npc => y_npc_to_dev_units(y, gp),
            GUnit::User => y_usr_to_dev_units(y, gp),
            GUnit::Inches => y_inch_to_dev_units(y, gp),
            GUnit::Lines => y_line_to_dev_units(y, gp),
            GUnit::Chars => y_char_to_dev_units(y, gp),
            _ => return Err("bad units specified in 'GConvertYUnits'"),
        };
        let res = match to {
            GUnit::Device => dev,
            GUnit::Ndc => y_dev_to_ndc_units(dev, gp),
            GUnit::Nic => y_dev_to_nic_units(dev, gp),
            GUnit::Nfc => y_dev_to_nfc_units(dev, gp),
            GUnit::Npc => y_dev_to_npc_units(dev, gp),
            GUnit::User => y_dev_to_usr_units(dev, gp),
            GUnit::Inches => y_dev_to_inch_units(dev, gp),
            GUnit::Lines => y_dev_to_line_units(dev, gp),
            GUnit::Chars => y_dev_to_char_units(dev, gp),
            _ => return Err("bad units specified in 'GConvertYUnits'"),
        };
        Ok(res)
    })?
    .map_err(|msg| cx.error(msg))
}

// ---- Location conversions ---------------------------------------------------

#[inline]
fn x_ndc_to_dev(x: f64, gp: &GPar) -> f64 {
    gp.ndc2dev.ax + x * gp.ndc2dev.bx
}
#[inline]
fn y_ndc_to_dev(y: f64, gp: &GPar) -> f64 {
    gp.ndc2dev.ay + y * gp.ndc2dev.by
}
#[inline]
fn x_inch_to_dev(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev(x * gp.x_ndc_per_inch, gp)
}
#[inline]
fn y_inch_to_dev(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev(y * gp.y_ndc_per_inch, gp)
}
#[inline]
fn x_line_to_dev(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev(x * gp.x_ndc_per_line, gp)
}
#[inline]
fn y_line_to_dev(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev(y * gp.y_ndc_per_line, gp)
}
#[inline]
fn x_char_to_dev(x: f64, gp: &GPar) -> f64 {
    x_ndc_to_dev(x * gp.cex * gp.x_ndc_per_char, gp)
}
#[inline]
fn y_char_to_dev(y: f64, gp: &GPar) -> f64 {
    y_ndc_to_dev(y * gp.cex * gp.y_ndc_per_char, gp)
}
#[inline]
fn x_nic_to_dev(x: f64, gp: &GPar) -> f64 {
    gp.inner2dev.ax + x * gp.inner2dev.bx
}
#[inline]
fn y_nic_to_dev(y: f64, gp: &GPar) -> f64 {
    gp.inner2dev.ay + y * gp.inner2dev.by
}
#[inline]
fn x_nfc_to_dev(x: f64, gp: &GPar) -> f64 {
    gp.fig2dev.ax + x * gp.fig2dev.bx
}
#[inline]
fn y_nfc_to_dev(y: f64, gp: &GPar) -> f64 {
    gp.fig2dev.ay + y * gp.fig2dev.by
}
#[inline]
fn x_npc_to_dev(x: f64, gp: &GPar) -> f64 {
    x_nfc_to_dev(gp.plt[0] + x * (gp.plt[1] - gp.plt[0]), gp)
}
#[inline]
fn y_npc_to_dev(y: f64, gp: &GPar) -> f64 {
    y_nfc_to_dev(gp.plt[2] + y * (gp.plt[3] - gp.plt[2]), gp)
}
#[inline]
fn x_usr_to_dev(x: f64, gp: &GPar) -> f64 {
    let x = if gp.xlog != 0 { r_log10(x) } else { x };
    x_nfc_to_dev(gp.win2fig.ax + x * gp.win2fig.bx, gp)
}
#[inline]
fn y_usr_to_dev(y: f64, gp: &GPar) -> f64 {
    let y = if gp.ylog != 0 { r_log10(y) } else { y };
    y_nfc_to_dev(gp.win2fig.ay + y * gp.win2fig.by, gp)
}

#[inline]
pub fn x_dev_to_ndc(x: f64, gp: &GPar) -> f64 {
    (x - gp.ndc2dev.ax) / gp.ndc2dev.bx
}
#[inline]
pub fn y_dev_to_ndc(y: f64, gp: &GPar) -> f64 {
    (y - gp.ndc2dev.ay) / gp.ndc2dev.by
}
#[inline]
fn x_dev_to_inch(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc(x, gp) / gp.x_ndc_per_inch
}
#[inline]
fn y_dev_to_inch(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc(y, gp) / gp.y_ndc_per_inch
}
#[inline]
fn x_dev_to_line(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc(x, gp) / gp.x_ndc_per_line
}
#[inline]
fn y_dev_to_line(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc(y, gp) / gp.y_ndc_per_line
}
#[inline]
fn x_dev_to_char(x: f64, gp: &GPar) -> f64 {
    x_dev_to_ndc(x, gp) / (gp.cex * gp.x_ndc_per_char)
}
#[inline]
fn y_dev_to_char(y: f64, gp: &GPar) -> f64 {
    y_dev_to_ndc(y, gp) / (gp.cex * gp.y_ndc_per_char)
}
#[inline]
fn x_dev_to_nic(x: f64, gp: &GPar) -> f64 {
    (x - gp.inner2dev.ax) / gp.inner2dev.bx
}
#[inline]
fn y_dev_to_nic(y: f64, gp: &GPar) -> f64 {
    (y - gp.inner2dev.ay) / gp.inner2dev.by
}
#[inline]
pub fn x_dev_to_nfc(x: f64, gp: &GPar) -> f64 {
    (x - gp.fig2dev.ax) / gp.fig2dev.bx
}
#[inline]
pub fn y_dev_to_nfc(y: f64, gp: &GPar) -> f64 {
    (y - gp.fig2dev.ay) / gp.fig2dev.by
}
#[inline]
pub fn x_dev_to_npc(x: f64, gp: &GPar) -> f64 {
    (x_dev_to_nfc(x, gp) - gp.plt[0]) / (gp.plt[1] - gp.plt[0])
}
#[inline]
pub fn y_dev_to_npc(y: f64, gp: &GPar) -> f64 {
    (y_dev_to_nfc(y, gp) - gp.plt[2]) / (gp.plt[3] - gp.plt[2])
}
#[inline]
pub fn x_npc_to_usr(x: f64, gp: &GPar) -> f64 {
    if gp.xlog != 0 {
        r_exp10(gp.logusr[0] + x * (gp.logusr[1] - gp.logusr[0]))
    } else {
        gp.usr[0] + ldexp_f64(x * (ldexp_f64(gp.usr[1], -1) - ldexp_f64(gp.usr[0], -1)), 1)
    }
}
#[inline]
pub fn y_npc_to_usr(y: f64, gp: &GPar) -> f64 {
    if gp.ylog != 0 {
        r_exp10(gp.logusr[2] + y * (gp.logusr[3] - gp.logusr[2]))
    } else {
        gp.usr[2] + ldexp_f64(y * (ldexp_f64(gp.usr[3], -1) - ldexp_f64(gp.usr[2], -1)), 1)
    }
}
#[inline]
pub fn x_dev_to_usr(x: f64, gp: &GPar) -> f64 {
    let nfc = x_dev_to_nfc(x, gp);
    if gp.xlog != 0 { r_exp10((nfc - gp.win2fig.ax) / gp.win2fig.bx) } else { (nfc - gp.win2fig.ax) / gp.win2fig.bx }
}
#[inline]
pub fn y_dev_to_usr(y: f64, gp: &GPar) -> f64 {
    let nfc = y_dev_to_nfc(y, gp);
    if gp.ylog != 0 { r_exp10((nfc - gp.win2fig.ay) / gp.win2fig.by) } else { (nfc - gp.win2fig.ay) / gp.win2fig.by }
}

pub fn g_convert(cx: &mut Cx, x: &mut f64, y: &mut f64, from: GUnit, to: GUnit, dd: GeDevice) -> RResult<()> {
    with_gp(cx, dd, |gp| {
        let (devx, devy) = match from {
            GUnit::Device => (*x, *y),
            GUnit::Ndc => (x_ndc_to_dev(*x, gp), y_ndc_to_dev(*y, gp)),
            GUnit::Inches => (x_inch_to_dev(*x, gp), y_inch_to_dev(*y, gp)),
            GUnit::Lines => (x_line_to_dev(*x, gp), y_line_to_dev(*y, gp)),
            GUnit::Chars => (x_char_to_dev(*x, gp), y_char_to_dev(*y, gp)),
            GUnit::Nic => (x_nic_to_dev(*x, gp), y_nic_to_dev(*y, gp)),
            GUnit::Oma1 => (x_nic_to_dev(*x, gp), y_line_to_dev(gp.oma[0] - *y, gp)),
            GUnit::Oma2 => (x_line_to_dev(gp.oma[1] - *y, gp), y_nic_to_dev(*x, gp)),
            GUnit::Oma3 => {
                let ndc = 1.0 - y_dev_to_ndc(y_line_to_dev(gp.oma[2] - *y, gp), gp);
                (x_nic_to_dev(*x, gp), y_ndc_to_dev(ndc, gp))
            }
            GUnit::Oma4 => {
                let ndc = 1.0 - x_dev_to_ndc(x_line_to_dev(gp.oma[3] - *y, gp), gp);
                (x_ndc_to_dev(ndc, gp), y_nic_to_dev(*x, gp))
            }
            GUnit::Nfc => (x_nfc_to_dev(*x, gp), y_nfc_to_dev(*y, gp)),
            GUnit::Npc => (x_npc_to_dev(*x, gp), y_npc_to_dev(*y, gp)),
            GUnit::User => (x_usr_to_dev(*x, gp), y_usr_to_dev(*y, gp)),
            GUnit::Mar1 => {
                let nfc = y_dev_to_nfc_units(y_line_to_dev_units(*y, gp), gp);
                (x_usr_to_dev(*x, gp), y_nfc_to_dev(gp.plt[2] - nfc, gp))
            }
            GUnit::Mar2 => {
                let nfc = x_dev_to_nfc_units(x_line_to_dev_units(*y, gp), gp);
                (x_nfc_to_dev(gp.plt[0] - nfc, gp), y_usr_to_dev(*x, gp))
            }
            GUnit::Mar3 => {
                let nfc = y_dev_to_nfc_units(y_line_to_dev_units(*y, gp), gp);
                (x_usr_to_dev(*x, gp), y_nfc_to_dev(gp.plt[3] + nfc, gp))
            }
            GUnit::Mar4 => {
                let nfc = x_dev_to_nfc_units(x_line_to_dev_units(*y, gp), gp);
                (x_nfc_to_dev(gp.plt[1] + nfc, gp), y_usr_to_dev(*x, gp))
            }
        };
        let (ox, oy) = match to {
            GUnit::Device => (devx, devy),
            GUnit::Ndc => (x_dev_to_ndc(devx, gp), y_dev_to_ndc(devy, gp)),
            GUnit::Inches => (x_dev_to_inch(devx, gp), y_dev_to_inch(devy, gp)),
            GUnit::Lines => (x_dev_to_line(devx, gp), y_dev_to_line(devy, gp)),
            GUnit::Chars => (x_dev_to_char(devx, gp), y_dev_to_char(devy, gp)),
            GUnit::Nic => (x_dev_to_nic(devx, gp), y_dev_to_nic(devy, gp)),
            GUnit::Oma1 => (x_dev_to_nic(devx, gp), gp.oma[0] - y_dev_to_line(devy, gp)),
            GUnit::Oma2 => (y_dev_to_nic(devy, gp), gp.oma[1] - x_dev_to_line(devx, gp)),
            GUnit::Oma3 => {
                let line = (1.0 - y_dev_to_ndc(devy, gp)) / gp.y_ndc_per_line;
                (x_dev_to_nic(devx, gp), gp.oma[2] - line)
            }
            GUnit::Oma4 => {
                let line = (1.0 - x_dev_to_ndc(devx, gp)) / gp.x_ndc_per_line;
                (y_dev_to_nic(devy, gp), gp.oma[3] - line)
            }
            GUnit::Nfc => (x_dev_to_nfc(devx, gp), y_dev_to_nfc(devy, gp)),
            GUnit::Npc => (x_dev_to_npc(devx, gp), y_dev_to_npc(devy, gp)),
            GUnit::User => (x_dev_to_usr(devx, gp), y_dev_to_usr(devy, gp)),
            GUnit::Mar1 => {
                let nfc = gp.plt[2] - y_dev_to_nfc(devy, gp);
                (x_dev_to_usr(devx, gp), y_dev_to_line_units(y_nfc_to_dev_units(nfc, gp), gp))
            }
            GUnit::Mar2 => {
                let nfc = gp.plt[0] - x_dev_to_nfc(devx, gp);
                (y_dev_to_usr(devy, gp), x_dev_to_line_units(x_nfc_to_dev_units(nfc, gp), gp))
            }
            GUnit::Mar3 => {
                let nfc = y_dev_to_nfc(devy, gp) - gp.plt[3];
                (x_dev_to_usr(devx, gp), y_dev_to_line_units(y_nfc_to_dev_units(nfc, gp), gp))
            }
            GUnit::Mar4 => {
                let nfc = x_dev_to_nfc(devx, gp) - gp.plt[1];
                (y_dev_to_usr(devy, gp), x_dev_to_line_units(x_nfc_to_dev_units(nfc, gp), gp))
            }
        };
        *x = ox;
        *y = oy;
    })
}

pub fn g_convert_x(cx: &mut Cx, x: f64, from: GUnit, to: GUnit, dd: GeDevice) -> RResult<f64> {
    if matches!(from, GUnit::Oma2 | GUnit::Oma4 | GUnit::Mar2 | GUnit::Mar4)
        || matches!(to, GUnit::Oma2 | GUnit::Oma4 | GUnit::Mar2 | GUnit::Mar4)
    {
        return Err(cx.error("bad units specified in 'GConvertX'"));
    }
    let mut xv = x;
    let mut yv = 0.0;
    g_convert(cx, &mut xv, &mut yv, from, to, dd)?;
    Ok(xv)
}

pub fn g_convert_y(cx: &mut Cx, y: f64, from: GUnit, to: GUnit, dd: GeDevice) -> RResult<f64> {
    if matches!(from, GUnit::Oma2 | GUnit::Oma4 | GUnit::Mar2 | GUnit::Mar4)
        || matches!(to, GUnit::Oma2 | GUnit::Oma4 | GUnit::Mar2 | GUnit::Mar4)
    {
        return Err(cx.error("bad units specified in 'GConvertY'"));
    }
    let mut xv = 0.0;
    let mut yv = y;
    g_convert(cx, &mut xv, &mut yv, from, to, dd)?;
    Ok(yv)
}

// ---- Layout calculations ----------------------------------------------------

fn sum_dims(values: &[f64], n: usize, cm_values: &[c_int], cm_sum: bool) -> f64 {
    let mut s = 0.0;
    for i in 0..n {
        if (cm_sum && cm_values[i] != 0) || (!cm_sum && cm_values[i] == 0) {
            s += values[i];
        }
    }
    s
}

fn figure_extent(gp: &GPar, fig_num: c_int) -> (i32, i32, i32, i32) {
    let mut minc = -1i32;
    let mut maxc = -1i32;
    let mut minr = -1i32;
    let mut maxr = -1i32;
    let nr = gp.numrows as usize;
    let nc = gp.numcols as usize;
    for i in 0..nr {
        for j in 0..nc {
            if gp.order[i + j * nr] as c_int == fig_num {
                let ii = i as i32;
                let jj = j as i32;
                if minc == -1 || jj < minc {
                    minc = jj;
                }
                if maxc == -1 || jj > maxc {
                    maxc = jj;
                }
                if minr == -1 || ii < minr {
                    minr = ii;
                }
                if maxr == -1 || ii > maxr {
                    maxr = ii;
                }
            }
        }
    }
    (minc, maxc, minr, maxr)
}

fn sum_regions(regions: &[f64], from: i32, to: i32) -> f64 {
    let mut s = 0.0;
    let mut i = from;
    while i <= to {
        if i >= 0 {
            s += regions[i as usize];
        }
        i += 1;
    }
    s
}

fn alloc_dimension(dims: &mut [f64], sum_dims_v: f64, n: usize, cm_dims: &[c_int], cm_dim: bool) {
    for i in 0..n {
        if (cm_dim && cm_dims[i] != 0) || (!cm_dim && cm_dims[i] == 0) {
            dims[i] /= sum_dims_v;
        }
    }
}

fn modify_dimension(dims: &mut [f64], mult: f64, n: usize, cm_dims: &[c_int]) {
    for i in 0..n {
        if cm_dims[i] == 0 {
            dims[i] *= mult;
        }
    }
}

fn regions_without_respect(widths: &mut [f64], heights: &mut [f64], gp: &GPar) {
    let nc = gp.numcols as usize;
    let nr = gp.numrows as usize;
    let sw = sum_dims(widths, nc, &gp.cm_widths, false);
    let sh = sum_dims(heights, nr, &gp.cm_heights, false);
    alloc_dimension(widths, sw, nc, &gp.cm_widths, false);
    alloc_dimension(heights, sh, nr, &gp.cm_heights, false);
}

fn regions_with_respect(widths: &mut [f64], heights: &mut [f64], cm_w: f64, cm_h: f64, gp: &GPar) {
    let nc = gp.numcols as usize;
    let nr = gp.numrows as usize;
    let layout_ar = sum_dims(heights, nr, &gp.cm_heights, false) / sum_dims(widths, nc, &gp.cm_widths, false);
    let inner_ar = cm_h / cm_w;
    let (cm, rm) = if layout_ar < inner_ar { (1.0, layout_ar / inner_ar) } else { (inner_ar / layout_ar, 1.0) };
    regions_without_respect(widths, heights, gp);
    modify_dimension(widths, cm, nc, &gp.cm_widths);
    modify_dimension(heights, rm, nr, &gp.cm_heights);
}

fn no_cm_regions(widths: &mut [f64], heights: &mut [f64], cm_w: f64, cm_h: f64, gp: &GPar) {
    let nr = gp.numrows as usize;
    let nc = gp.numcols as usize;
    match gp.rspct {
        0 => regions_without_respect(widths, heights, gp),
        1 => regions_with_respect(widths, heights, cm_w, cm_h, gp),
        2 => {
            let sw = sum_dims(&gp.widths, nc, &gp.cm_widths, false);
            let sh = sum_dims(&gp.heights, nr, &gp.cm_heights, false);
            if (cm_h / sh) > (cm_w / sw) {
                // heightsRespectingWidths
                let mut respected = [false; MAX_LAYOUT_ROWS];
                heights[..nr].copy_from_slice(&gp.heights[..nr]);
                for i in 0..nr {
                    for j in 0..nc {
                        if gp.respect[i + j * nr] != 0 && gp.cm_heights[i] == 0 {
                            respected[i] = true;
                        }
                    }
                }
                let mut dis_h = 0.0;
                for i in 0..nr {
                    if !respected[i] {
                        dis_h += gp.heights[i];
                    }
                }
                let h_left = sw * cm_h / cm_w - sh + dis_h;
                for i in 0..nr {
                    if !respected[i] {
                        heights[i] = h_left * heights[i] / dis_h;
                    }
                }
                regions_with_respect(widths, heights, cm_w, cm_h, gp);
            } else {
                // widthsRespectingHeights
                let mut respected = [false; MAX_LAYOUT_COLS];
                widths[..nc].copy_from_slice(&gp.widths[..nc]);
                for i in 0..nr {
                    for j in 0..nc {
                        if gp.respect[i + j * nr] != 0 && gp.cm_widths[j] == 0 {
                            respected[j] = true;
                        }
                    }
                }
                let mut dis_w = 0.0;
                for j in 0..nc {
                    if !respected[j] {
                        dis_w += gp.widths[j];
                    }
                }
                let w_left = sh * cm_w / cm_h - sw + dis_w;
                for j in 0..nc {
                    if !respected[j] {
                        widths[j] = w_left * widths[j] / dis_w;
                    }
                }
                regions_with_respect(widths, heights, cm_w, cm_h, gp);
            }
        }
        _ => {}
    }
}

fn layout_regions(widths: &mut [f64], heights: &mut [f64], cm_w: f64, cm_h: f64, gp: &GPar) {
    let nc = gp.numcols as usize;
    let nr = gp.numrows as usize;
    widths[..nc].copy_from_slice(&gp.widths[..nc]);
    heights[..nr].copy_from_slice(&gp.heights[..nr]);

    let all_cm_w = (0..nc).all(|j| gp.cm_widths[j] != 0);
    let all_cm_h = (0..nr).all(|i| gp.cm_heights[i] != 0);
    let no_cm_w = (0..nc).all(|j| gp.cm_widths[j] == 0);
    let no_cm_h = (0..nr).all(|i| gp.cm_heights[i] == 0);

    if all_cm_w && all_cm_h {
        alloc_dimension(widths, cm_w, nc, &gp.cm_widths, true);
        alloc_dimension(heights, cm_h, nr, &gp.cm_heights, true);
    } else if no_cm_w && no_cm_h {
        no_cm_regions(widths, heights, cm_w, cm_h, gp);
    } else if all_cm_w {
        alloc_dimension(widths, cm_w, nc, &gp.cm_widths, true);
        let sh = sum_dims(&gp.heights, nr, &gp.cm_heights, false);
        let sch = sum_dims(&gp.heights, nr, &gp.cm_heights, true);
        alloc_dimension(heights, sh, nr, &gp.cm_heights, false);
        modify_dimension(heights, (cm_h - sch) / cm_h, nr, &gp.cm_heights);
        alloc_dimension(heights, cm_h, nr, &gp.cm_heights, true);
    } else if all_cm_h {
        alloc_dimension(heights, cm_h, nr, &gp.cm_heights, true);
        let sw = sum_dims(&gp.widths, nc, &gp.cm_widths, false);
        let scw = sum_dims(&gp.widths, nc, &gp.cm_widths, true);
        alloc_dimension(widths, sw, nc, &gp.cm_widths, false);
        modify_dimension(widths, (cm_w - scw) / cm_w, nc, &gp.cm_widths);
        alloc_dimension(widths, cm_w, nc, &gp.cm_widths, true);
    } else {
        let scw = sum_dims(&gp.widths, nc, &gp.cm_widths, true);
        let sch = sum_dims(&gp.heights, nr, &gp.cm_heights, true);
        let new_cm_w = cm_w - scw;
        let new_cm_h = cm_h - sch;
        no_cm_regions(widths, heights, new_cm_w, new_cm_h, gp);
        alloc_dimension(widths, cm_w, nc, &gp.cm_widths, true);
        alloc_dimension(heights, cm_h, nr, &gp.cm_heights, true);
        modify_dimension(widths, new_cm_w / cm_w, nc, &gp.cm_widths);
        modify_dimension(heights, new_cm_h / cm_h, nr, &gp.cm_heights);
    }
}

pub fn current_figure_location(cx: &mut Cx, dd: GeDevice) -> RResult<(c_int, c_int)> {
    with_gp(cx, dd, |gp| {
        if gp.layout != 0 {
            let (minc, _, minr, _) = figure_extent(gp, gp.current_figure);
            (minr, minc)
        } else if gp.mfind != 0 {
            let row = (gp.current_figure - 1) % gp.numrows;
            let col = (gp.current_figure - 1) / gp.numrows;
            (row, col)
        } else {
            let row = (gp.current_figure - 1) / gp.numcols;
            let col = (gp.current_figure - 1) % gp.numcols;
            (row, col)
        }
    })
}

// ---- Mappings & GReset ------------------------------------------------------

pub fn g_map_win2fig(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    with_dp_gp_mut(cx, dd, |dp, gp| {
        if gp.xlog != 0 {
            let bx = (gp.plt[1] - gp.plt[0]) / (gp.logusr[1] - gp.logusr[0]);
            let ax = gp.plt[0] - bx * gp.logusr[0];
            gp.win2fig.bx = bx;
            dp.win2fig.bx = bx;
            gp.win2fig.ax = ax;
            dp.win2fig.ax = ax;
        } else {
            let bx = ldexp_f64((gp.plt[1] - gp.plt[0]) / (ldexp_f64(gp.usr[1], -1) - ldexp_f64(gp.usr[0], -1)), -1);
            let ax = gp.plt[0] - bx * gp.usr[0];
            gp.win2fig.bx = bx;
            dp.win2fig.bx = bx;
            gp.win2fig.ax = ax;
            dp.win2fig.ax = ax;
        }
        if gp.ylog != 0 {
            let by = (gp.plt[3] - gp.plt[2]) / (gp.logusr[3] - gp.logusr[2]);
            let ay = gp.plt[2] - by * gp.logusr[2];
            gp.win2fig.by = by;
            dp.win2fig.by = by;
            gp.win2fig.ay = ay;
            dp.win2fig.ay = ay;
        } else {
            let by = ldexp_f64((gp.plt[3] - gp.plt[2]) / (ldexp_f64(gp.usr[3], -1) - ldexp_f64(gp.usr[2], -1)), -1);
            let ay = gp.plt[2] - by * gp.usr[2];
            gp.win2fig.by = by;
            dp.win2fig.by = by;
            gp.win2fig.ay = ay;
            dp.win2fig.ay = ay;
        }
    })
}

pub fn g_reset(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    let dev = ge_host(cx).dev_metrics(cx, dd);
    with_dp_gp_mut(cx, dd, |dp, gp| {
        gp.mkh = gp.scale * dev.cra[0] * dev.ipr[0];

        // 0: mapNDC2Dev
        let asp = dev.ipr[1] / dev.ipr[0];
        gp.ndc2dev.bx = dev.right - dev.left;
        dp.ndc2dev.bx = gp.ndc2dev.bx;
        gp.ndc2dev.ax = dev.left;
        dp.ndc2dev.ax = gp.ndc2dev.ax;
        gp.ndc2dev.by = dev.top - dev.bottom;
        dp.ndc2dev.by = gp.ndc2dev.by;
        gp.ndc2dev.ay = dev.bottom;
        dp.ndc2dev.ay = gp.ndc2dev.ay;

        gp.x_ndc_per_inch = 1.0 / (gp.ndc2dev.bx * dev.ipr[0]).abs();
        dp.x_ndc_per_inch = gp.x_ndc_per_inch;
        gp.y_ndc_per_inch = 1.0 / (gp.ndc2dev.by * dev.ipr[1]).abs();
        dp.y_ndc_per_inch = gp.y_ndc_per_inch;
        gp.x_ndc_per_char = (gp.cexbase * gp.scale * dev.cra[1] * asp / gp.ndc2dev.bx).abs();
        dp.x_ndc_per_char = gp.x_ndc_per_char;
        gp.y_ndc_per_char = (gp.cexbase * gp.scale * dev.cra[1] / gp.ndc2dev.by).abs();
        dp.y_ndc_per_char = gp.y_ndc_per_char;
        gp.x_ndc_per_line = (gp.mex * gp.cexbase * gp.scale * dev.cra[1] * asp / gp.ndc2dev.bx).abs();
        dp.x_ndc_per_line = gp.x_ndc_per_line;
        gp.y_ndc_per_line = (gp.mex * gp.cexbase * gp.scale * dev.cra[1] / gp.ndc2dev.by).abs();
        dp.y_ndc_per_line = gp.y_ndc_per_line;

        // 1: updateOuterMargins
        match gp.o_units {
            GUnit::Lines => {
                gp.omi[0] = y_dev_to_inch_units(y_line_to_dev_units(gp.oma[0], gp), gp);
                gp.omi[1] = x_dev_to_inch_units(x_line_to_dev_units(gp.oma[1], gp), gp);
                gp.omi[2] = y_dev_to_inch_units(y_line_to_dev_units(gp.oma[2], gp), gp);
                gp.omi[3] = x_dev_to_inch_units(x_line_to_dev_units(gp.oma[3], gp), gp);
                gp.omd[0] = x_dev_to_ndc_units(x_line_to_dev_units(gp.oma[1], gp), gp);
                gp.omd[1] = 1.0 - x_dev_to_ndc_units(x_line_to_dev_units(gp.oma[3], gp), gp);
                gp.omd[2] = y_dev_to_ndc_units(y_line_to_dev_units(gp.oma[0], gp), gp);
                gp.omd[3] = 1.0 - y_dev_to_ndc_units(y_line_to_dev_units(gp.oma[2], gp), gp);
                dp.omi = gp.omi;
                dp.omd = gp.omd;
            }
            GUnit::Inches => {
                gp.oma[0] = y_dev_to_line_units(y_inch_to_dev_units(gp.omi[0], gp), gp);
                gp.oma[1] = x_dev_to_line_units(x_inch_to_dev_units(gp.omi[1], gp), gp);
                gp.oma[2] = y_dev_to_line_units(y_inch_to_dev_units(gp.omi[2], gp), gp);
                gp.oma[3] = x_dev_to_line_units(x_inch_to_dev_units(gp.omi[3], gp), gp);
                gp.omd[0] = x_dev_to_ndc_units(x_inch_to_dev_units(gp.omi[1], gp), gp);
                gp.omd[1] = 1.0 - x_dev_to_ndc_units(x_inch_to_dev_units(gp.omi[3], gp), gp);
                gp.omd[2] = y_dev_to_ndc_units(y_inch_to_dev_units(gp.omi[0], gp), gp);
                gp.omd[3] = 1.0 - y_dev_to_ndc_units(y_inch_to_dev_units(gp.omi[2], gp), gp);
                dp.oma = gp.oma;
                dp.omd = gp.omd;
            }
            GUnit::Ndc => {
                gp.oma[0] = y_dev_to_line_units(y_ndc_to_dev_units(gp.omd[2], gp), gp);
                gp.oma[1] = x_dev_to_line_units(x_ndc_to_dev_units(gp.omd[0], gp), gp);
                gp.oma[2] = y_dev_to_line_units(y_ndc_to_dev_units(1.0 - gp.omd[3], gp), gp);
                gp.oma[3] = x_dev_to_line_units(x_ndc_to_dev_units(1.0 - gp.omd[1], gp), gp);
                gp.omi[0] = y_dev_to_inch_units(y_ndc_to_dev_units(gp.omd[2], gp), gp);
                gp.omi[1] = x_dev_to_inch_units(x_ndc_to_dev_units(gp.omd[0], gp), gp);
                gp.omi[2] = y_dev_to_inch_units(y_ndc_to_dev_units(1.0 - gp.omd[3], gp), gp);
                gp.omi[3] = x_dev_to_inch_units(x_ndc_to_dev_units(1.0 - gp.omd[1], gp), gp);
                dp.oma = gp.oma;
                dp.omi = gp.omi;
            }
            _ => {}
        }

        // mapInner2Dev
        let ix0 = x_line_to_dev(gp.oma[1], gp);
        let iy0 = y_line_to_dev(gp.oma[0], gp);
        let ix1 = x_ndc_to_dev(1.0 - x_dev_to_ndc_units(x_line_to_dev_units(gp.oma[3], gp), gp), gp);
        let iy1 = y_ndc_to_dev(1.0 - y_dev_to_ndc_units(y_line_to_dev_units(gp.oma[2], gp), gp), gp);
        gp.inner2dev.bx = ix1 - ix0;
        gp.inner2dev.ax = ix0;
        gp.inner2dev.by = iy1 - iy0;
        gp.inner2dev.ay = iy0;
        dp.inner2dev = gp.inner2dev;

        // 2: mapFigureRegion
        if gp.default_figure != 0 {
            let (fx0, fx1, fy0, fy1) = if gp.layout != 0 {
                let mut widths = [0.0; MAX_LAYOUT_COLS];
                let mut heights = [0.0; MAX_LAYOUT_ROWS];
                let cm_w = x_dev_to_inch_units(x_nic_to_dev_units(1.0, gp), gp) * 2.54;
                let cm_h = y_dev_to_inch_units(y_nic_to_dev_units(1.0, gp), gp) * 2.54;
                layout_regions(&mut widths, &mut heights, cm_w, cm_h, gp);
                let (minc, maxc, minr, maxr) = figure_extent(gp, gp.current_figure);
                let tw = sum_regions(&widths, 0, gp.numcols - 1);
                let th = sum_regions(&heights, 0, gp.numrows - 1);
                (
                    (0.5 - tw / 2.0) + sum_regions(&widths, 0, minc - 1),
                    (0.5 - tw / 2.0) + sum_regions(&widths, 0, maxc),
                    (0.5 - th / 2.0) + th - sum_regions(&heights, 0, maxr),
                    (0.5 - th / 2.0) + th - sum_regions(&heights, 0, minr - 1),
                )
            } else {
                let (row, col) = if gp.mfind != 0 {
                    let c = (gp.current_figure - 1) / gp.numrows + 1;
                    let r = gp.current_figure - (c - 1) * gp.numrows;
                    (r, c)
                } else {
                    let r = (gp.current_figure - 1) / gp.numcols + 1;
                    let c = gp.current_figure - (r - 1) * gp.numcols;
                    (r, c)
                };
                (
                    (col - 1) as f64 / gp.numcols as f64,
                    col as f64 / gp.numcols as f64,
                    (gp.numrows - row) as f64 / gp.numrows as f64,
                    (gp.numrows - row + 1) as f64 / gp.numrows as f64,
                )
            };
            gp.fig = [fx0, fx1, fy0, fy1];
            dp.fig = gp.fig;
            gp.f_units = GUnit::Nic;
            dp.f_units = GUnit::Nic;
        }

        // updateFigureRegion
        match gp.f_units {
            GUnit::Nic => {
                gp.fin[0] = x_dev_to_inch_units(x_nic_to_dev_units(gp.fig[1] - gp.fig[0], gp), gp);
                gp.fin[1] = y_dev_to_inch_units(y_nic_to_dev_units(gp.fig[3] - gp.fig[2], gp), gp);
                dp.fin = gp.fin;
            }
            GUnit::Inches => {
                let nw = x_dev_to_nic_units(x_inch_to_dev_units(gp.fin[0], gp), gp);
                let nh = y_dev_to_nic_units(y_inch_to_dev_units(gp.fin[1], gp), gp);
                gp.fig[0] = 0.5 - nw / 2.0;
                gp.fig[1] = gp.fig[0] + nw;
                gp.fig[2] = 0.5 - nh / 2.0;
                gp.fig[3] = gp.fig[2] + nh;
                dp.fig = gp.fig;
            }
            _ => {}
        }

        // mapFig2Dev
        let fy0 = y_nic_to_dev(gp.fig[2], gp);
        let fy1 = y_nic_to_dev(gp.fig[3], gp);
        let fx0 = x_nic_to_dev(gp.fig[0], gp);
        let fx1 = x_nic_to_dev(gp.fig[1], gp);
        gp.fig2dev.bx = fx1 - fx0;
        gp.fig2dev.ax = fx0;
        gp.fig2dev.by = fy1 - fy0;
        gp.fig2dev.ay = fy0;
        dp.fig2dev = gp.fig2dev;

        // 3: updateFigureMargins
        match gp.m_units {
            GUnit::Lines => {
                gp.mai[0] = y_dev_to_inch_units(y_line_to_dev_units(gp.mar[0], gp), gp);
                gp.mai[1] = x_dev_to_inch_units(x_line_to_dev_units(gp.mar[1], gp), gp);
                gp.mai[2] = y_dev_to_inch_units(y_line_to_dev_units(gp.mar[2], gp), gp);
                gp.mai[3] = x_dev_to_inch_units(x_line_to_dev_units(gp.mar[3], gp), gp);
                dp.mai = gp.mai;
            }
            GUnit::Inches => {
                gp.mar[0] = y_dev_to_line_units(y_inch_to_dev_units(gp.mai[0], gp), gp);
                gp.mar[1] = x_dev_to_line_units(x_inch_to_dev_units(gp.mai[1], gp), gp);
                gp.mar[2] = y_dev_to_line_units(y_inch_to_dev_units(gp.mai[2], gp), gp);
                gp.mar[3] = x_dev_to_line_units(x_inch_to_dev_units(gp.mai[3], gp), gp);
                dp.mar = gp.mar;
            }
            _ => {}
        }

        // mapPlotRegion
        if gp.default_plot != 0 {
            let mut px0 = x_dev_to_nfc_units(x_line_to_dev_units(gp.mar[1], gp), gp);
            let mut py0 = y_dev_to_nfc_units(y_line_to_dev_units(gp.mar[0], gp), gp);
            let mut px1 = 1.0 - x_dev_to_nfc_units(x_line_to_dev_units(gp.mar[3], gp), gp);
            let mut py1 = 1.0 - y_dev_to_nfc_units(y_line_to_dev_units(gp.mar[2], gp), gp);
            if gp.pty == b's' as c_char {
                let iw = x_dev_to_inch_units(x_nfc_to_dev_units(px1 - px0, gp), gp);
                let ih = y_dev_to_inch_units(y_nfc_to_dev_units(py1 - py0, gp), gp);
                if iw > ih {
                    let w = 0.5 * x_dev_to_nfc_units(x_inch_to_dev_units(ih, gp), gp);
                    let c = 0.5 * (px1 + px0);
                    px0 = c - w;
                    px1 = c + w;
                } else {
                    let h = 0.5 * y_dev_to_nfc_units(y_inch_to_dev_units(iw, gp), gp);
                    let c = 0.5 * (py1 + py0);
                    py0 = c - h;
                    py1 = c + h;
                }
            }
            gp.plt = [px0, px1, py0, py1];
            dp.plt = gp.plt;
            gp.p_units = GUnit::Nfc;
            dp.p_units = GUnit::Nfc;
        }

        // updatePlotRegion
        match gp.p_units {
            GUnit::Nfc => {
                gp.pin[0] = x_dev_to_inch_units(x_nfc_to_dev_units(gp.plt[1] - gp.plt[0], gp), gp);
                gp.pin[1] = y_dev_to_inch_units(y_nfc_to_dev_units(gp.plt[3] - gp.plt[2], gp), gp);
                dp.pin = gp.pin;
            }
            GUnit::Inches => {
                let nw = x_dev_to_nfc_units(x_inch_to_dev_units(gp.pin[0], gp), gp);
                let nh = y_dev_to_nfc_units(y_inch_to_dev_units(gp.pin[1], gp), gp);
                gp.plt[0] = 0.5 - nw / 2.0;
                gp.plt[1] = gp.plt[0] + nw;
                gp.plt[2] = 0.5 - nh / 2.0;
                gp.plt[3] = gp.plt[2] + nh;
                dp.plt = gp.plt;
            }
            _ => {}
        }
    })?;
    g_map_win2fig(cx, dd)
}

// ---- GNewPlot, GScale, GSetupAxis -------------------------------------------

fn valid_figure_region(gp: &GPar) -> bool {
    gp.fig[0] > -FLT_EPSILON
        && gp.fig[1] < 1.0 + FLT_EPSILON
        && gp.fig[2] > -FLT_EPSILON
        && gp.fig[3] < 1.0 + FLT_EPSILON
}

fn valid_outer_margins(gp: &GPar) -> bool {
    gp.fig[0] < gp.fig[1] && gp.fig[2] < gp.fig[3]
}

fn valid_plot_region(gp: &GPar) -> bool {
    gp.plt[0] > -FLT_EPSILON
        && gp.plt[1] < 1.0 + FLT_EPSILON
        && gp.plt[2] > -FLT_EPSILON
        && gp.plt[3] < 1.0 + FLT_EPSILON
}

fn valid_figure_margins(gp: &GPar) -> bool {
    gp.plt[0] < gp.plt[1] && gp.plt[2] < gp.plt[3]
}

fn invalid_error(cx: &mut Cx, msg: &str, dd: GeDevice) -> RResult<()> {
    with_dp_gp_mut(cx, dd, |dp, gp| {
        dp.current_figure -= 1;
        if dp.current_figure < 1 {
            dp.current_figure = dp.last_figure;
        }
        gp.current_figure = dp.current_figure;
    })?;
    Err(cx.error(msg))
}

pub fn g_recording(cx: &Cx, call: Root<'_>, dd: GeDevice) -> bool {
    if dd.is_null() {
        return false;
    }
    let rec = ge_host(cx).dev_metrics(cx, dd).record_graphics;
    !is_nil(call.bind(cx)) && !ge_host(cx).is_replaying(cx) && rec
}

pub fn g_new_plot(cx: &mut Cx, recording: bool) -> RResult<GeDevice> {
    let dd = ge_host(cx).current_device(cx)?;
    g_restore(cx, dd)?;
    let (is_new, state) = with_gp(cx, dd, |gp| (gp.new != 0, gp.state))?;
    if !is_new {
        let gc = gcontext_from_gp(cx, dd)?;
        let need_new_page = with_dp_gp_mut(cx, dd, |dp, gp| {
            let need_new_page = gp.current_figure >= gp.last_figure;
            dp.current_figure = dp.current_figure.saturating_add(1);
            gp.current_figure = dp.current_figure;
            need_new_page
        })?;
        if need_new_page {
            if recording {
                ge_host(cx).init_display_list(cx, dd)?;
            }
            ge_host(cx).ge_new_page(cx, &gc, dd)?;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.current_figure = 1;
                gp.current_figure = 1;
            })?;
        }
        g_reset(cx, dd)?;
        g_force_clip(cx, dd)?;
    } else if state == 0 {
        let gc = gcontext_from_gp(cx, dd)?;
        if recording {
            ge_host(cx).init_display_list(cx, dd)?;
        }
        ge_host(cx).ge_new_page(cx, &gc, dd)?;
        with_dp_gp_mut(cx, dd, |dp, gp| {
            dp.current_figure = 1;
            gp.current_figure = 1;
        })?;
        g_reset(cx, dd)?;
        g_force_clip(cx, dd)?;
    }

    with_dp_gp_mut(cx, dd, |dp, gp| {
        dp.valid = 0;
        gp.valid = 0;
    })?;

    let err_msg: Option<&'static str> = with_gp(cx, dd, |gp| {
        if !valid_outer_margins(gp) {
            Some("outer margins too large (figure region too small)")
        } else if !valid_figure_region(gp) {
            Some("figure region too large")
        } else if !valid_figure_margins(gp) {
            Some("figure margins too large")
        } else if !valid_plot_region(gp) {
            Some("plot region too large")
        } else {
            None
        }
    })?;

    if let Some(msg) = err_msg {
        if recording {
            invalid_error(cx, msg, dd)?;
        } else {
            let xpdsaved = with_gp_mut(cx, dd, |gp| {
                let s = gp.xpd;
                gp.xpd = 2;
                s
            })?;
            g_text(cx, 0.5, 0.5, GUnit::Nfc, msg, -1, 0.5, 0.5, 0.0, dd)?;
            with_gp_mut(cx, dd, |gp| gp.xpd = xpdsaved)?;
        }
    } else {
        with_dp_gp_mut(cx, dd, |dp, gp| {
            dp.valid = 1;
            gp.valid = 1;
        })?;
        set_base_device(cx, true, dd)?;
        ge_host(cx).set_dev_dirty(cx, dd);
    }
    Ok(dd)
}

pub fn g_scale(cx: &mut Cx, mut min: f64, mut max: f64, axis: c_int, dd: GeDevice) -> RResult<()> {
    let is_xaxis = axis == 1 || axis == 3;
    let (mut n, style, log) = with_gp(cx, dd, |gp| {
        if is_xaxis {
            (gp.lab[0], gp.xaxs as u8 as char, gp.xlog != 0)
        } else {
            (gp.lab[1], gp.yaxs as u8 as char, gp.ylog != 0)
        }
    })?;
    if log {
        min = min.log10();
        max = max.log10();
    }
    if !min.is_finite() || !max.is_finite() {
        warn(
            cx,
            &format!(
                "nonfinite axis={axis} limits [GScale({min},{max},..); log={}] -- corrected now",
                if log { "TRUE" } else { "F" }
            ),
        )?;
        if log {
            if !min.is_finite() {
                min = if min < 0.0 { -320.0 } else { 308.254715559 };
            }
            if !max.is_finite() {
                max = if max < 0.0 { -320.0 } else { 308.254715559 };
            }
        } else {
            if !min.is_finite() {
                min = 0.45 * if min < 0.0 { -f64::MAX } else { f64::MAX };
            }
            if !max.is_finite() {
                max = 0.45 * if max < 0.0 { -f64::MAX } else { f64::MAX };
            }
        }
    }
    let mut temp = max.abs().max(min.abs());
    if temp == 0.0 {
        min = -1.0;
        max = 1.0;
    } else {
        let mut tf = if temp > 1.0 { (temp * f64::EPSILON) * 16.0 } else { (temp * 16.0) * f64::EPSILON };
        if tf == 0.0 {
            tf = f64::MIN_POSITIVE;
        }
        if (max - min).abs() < tf {
            temp *= if min == max { 0.4 } else { 1e-2 };
            min -= temp;
            max += temp;
        }
    }

    match style {
        'r' => {
            temp = if temp > 100.0 { 0.04 * max - 0.04 * min } else { 0.04 * (max - min) };
            if !log {
                let d0 = min - temp;
                min = if d0.is_finite() {
                    d0
                } else if d0 < 0.0 {
                    -f64::MAX
                } else {
                    f64::MAX
                };
                let d1 = max + temp;
                max = if d1.is_finite() {
                    d1
                } else if d1 < 0.0 {
                    -f64::MAX
                } else {
                    f64::MAX
                };
            } else {
                min -= temp;
                max += temp;
            }
        }
        'i' => {}
        _ => return Err(cx.error(&format!("axis style \"{style}\" unimplemented"))),
    }

    let mut tmp2 = 0.0;
    if log {
        temp = r_exp10(min);
        if temp == 0.0 {
            temp = 1.01 * f64::MIN_POSITIVE;
            min = temp.log10();
        }
        if max >= 308.25035 {
            tmp2 = 0.99 * f64::MAX;
            max = tmp2.log10();
        } else {
            tmp2 = r_exp10(max);
        }
    }

    with_dp_gp_mut(cx, dd, |dp, gp| {
        if is_xaxis {
            if log {
                gp.usr[0] = temp;
                dp.usr[0] = temp;
                gp.usr[1] = tmp2;
                dp.usr[1] = tmp2;
                gp.logusr[0] = min;
                dp.logusr[0] = min;
                gp.logusr[1] = max;
                dp.logusr[1] = max;
            } else {
                gp.usr[0] = min;
                dp.usr[0] = min;
                gp.usr[1] = max;
                dp.usr[1] = max;
            }
        } else if log {
            gp.usr[2] = temp;
            dp.usr[2] = temp;
            gp.usr[3] = tmp2;
            dp.usr[3] = tmp2;
            gp.logusr[2] = min;
            dp.logusr[2] = min;
            gp.logusr[3] = max;
            dp.logusr[3] = max;
        } else {
            gp.usr[2] = min;
            dp.usr[2] = min;
            gp.usr[3] = max;
            dp.usr[3] = max;
        }
    })?;

    ge_host(cx).g_axis_pars(cx, &mut min, &mut max, &mut n, log, axis)?;
    with_dp_gp_mut(cx, dd, |dp, gp| {
        if is_xaxis {
            gp.xaxp = [min, max, n as f64];
            dp.xaxp = gp.xaxp;
        } else {
            gp.yaxp = [min, max, n as f64];
            dp.yaxp = gp.yaxp;
        }
    })
}

pub fn g_setup_axis(cx: &mut Cx, axis: c_int, dd: GeDevice) -> RResult<()> {
    let is_xaxis = axis == 1 || axis == 3;
    let (mut min, mut max, mut n) =
        with_gp(
            cx,
            dd,
            |gp| if is_xaxis { (gp.usr[0], gp.usr[1], gp.lab[0]) } else { (gp.usr[2], gp.usr[3], gp.lab[1]) },
        )?;
    ge_host(cx).g_pretty(cx, &mut min, &mut max, &mut n)?;
    with_dp_gp_mut(cx, dd, |dp, gp| {
        if is_xaxis {
            gp.xaxp = [min, max, n as f64];
            dp.xaxp = gp.xaxp;
        } else {
            gp.yaxp = [min, max, n as f64];
            dp.yaxp = gp.yaxp;
        }
    })
}

// ---- GRestore, GSavePars, GRestorePars, GSetState, GCheckState --------------

pub fn g_restore(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    if ge_host(cx).num_devices(cx) <= 1 {
        return Err(cx.error("no graphics device is active"));
    }
    with_dp_gp_mut(cx, dd, |dp, gp| {
        copy_gpar(dp, gp);
    })
}

pub fn g_save_pars(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    with_bss_mut(cx, dd, |bss| {
        bss.saved_pars = bss.gp;
    })
}

pub fn g_restore_pars(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    with_bss_mut(cx, dd, |bss| {
        let s = bss.saved_pars;
        let gp = &mut bss.gp;
        gp.adj = s.adj;
        gp.ann = s.ann;
        gp.bty = s.bty;
        gp.cex = s.cex;
        gp.lheight = s.lheight;
        gp.cexbase = s.cexbase;
        gp.cexlab = s.cexlab;
        gp.cexmain = s.cexmain;
        gp.cexsub = s.cexsub;
        gp.cexaxis = s.cexaxis;
        gp.col = s.col;
        gp.fg = s.fg;
        gp.bg = s.bg;
        gp.collab = s.collab;
        gp.colmain = s.colmain;
        gp.colsub = s.colsub;
        gp.colaxis = s.colaxis;
        gp.crt = s.crt;
        gp.err = s.err;
        gp.family = s.family;
        gp.font = s.font;
        gp.fontmain = s.fontmain;
        gp.fontlab = s.fontlab;
        gp.fontsub = s.fontsub;
        gp.fontaxis = s.fontaxis;
        gp.lab = s.lab;
        gp.las = s.las;
        gp.lty = s.lty;
        gp.lwd = s.lwd;
        gp.lend = s.lend;
        gp.ljoin = s.ljoin;
        gp.lmitre = s.lmitre;
        gp.mgp = s.mgp;
        gp.mkh = s.mkh;
        gp.pch = s.pch;
        gp.srt = s.srt;
        gp.tck = s.tck;
        gp.tcl = s.tcl;
        gp.xaxp = s.xaxp;
        gp.xaxs = s.xaxs;
        gp.xaxt = s.xaxt;
        gp.xpd = s.xpd;
        gp.yaxp = s.yaxp;
        gp.yaxs = s.yaxs;
        gp.yaxt = s.yaxt;
    })
}

pub fn g_set_state(cx: &mut Cx, newstate: c_int, dd: GeDevice) -> RResult<()> {
    with_dp_gp_mut(cx, dd, |dp, gp| {
        dp.state = newstate;
        gp.state = newstate;
    })
}

pub fn g_check_state(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    let (state, valid) = with_gp(cx, dd, |gp| (gp.state, gp.valid))?;
    if state == 0 {
        return Err(cx.error("plot.new has not been called yet"));
    }
    if valid == 0 {
        return Err(cx.error("invalid graphics state"));
    }
    Ok(())
}

// ---- Clipping & Drawing Primitives ------------------------------------------

fn set_clip_rect(cx: &mut Cx, coords: GUnit, dd: GeDevice) -> RResult<(f64, f64, f64, f64)> {
    let xpd = with_gp(cx, dd, |gp| gp.xpd)?;
    let mut x1 = 0.0;
    let mut y1 = 0.0;
    let mut x2 = 1.0;
    let mut y2 = 1.0;
    let from = match xpd {
        0 => GUnit::Npc,
        1 => GUnit::Nfc,
        _ => GUnit::Ndc,
    };
    g_convert(cx, &mut x1, &mut y1, from, coords, dd)?;
    g_convert(cx, &mut x2, &mut y2, from, coords, dd)?;
    Ok((x1, y1, x2, y2))
}

pub fn g_clip(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    let (xpd, oldxpd) = with_gp(cx, dd, |gp| (gp.xpd, gp.oldxpd))?;
    if xpd != oldxpd {
        let (x1, y1, x2, y2) = set_clip_rect(cx, GUnit::Device, dd)?;
        ge_host(cx).ge_set_clip(cx, x1, y1, x2, y2, dd)?;
        with_gp_mut(cx, dd, |gp| gp.oldxpd = xpd)?;
    }
    Ok(())
}

pub fn g_force_clip(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    let (state, xpd) = with_gp(cx, dd, |gp| (gp.state, gp.xpd))?;
    if state == 0 {
        return Ok(());
    }
    let (x1, y1, x2, y2) = set_clip_rect(cx, GUnit::Device, dd)?;
    ge_host(cx).ge_set_clip(cx, x1, y1, x2, y2, dd)?;
    with_gp_mut(cx, dd, |gp| gp.oldxpd = xpd)?;
    Ok(())
}

pub fn g_set_clip_user(cx: &mut Cx, x1: f64, x2: f64, y1: f64, y2: f64, dd: GeDevice) -> RResult<()> {
    let mut dx1 = x1;
    let mut dy1 = y1;
    let mut dx2 = x2;
    let mut dy2 = y2;
    g_convert(cx, &mut dx1, &mut dy1, GUnit::User, GUnit::Device, dd)?;
    g_convert(cx, &mut dx2, &mut dy2, GUnit::User, GUnit::Device, dd)?;
    ge_host(cx).ge_set_clip(cx, dx1, dy1, dx2, dy2, dd)
}

pub fn g_mode(cx: &mut Cx, mode: c_int, dd: GeDevice) -> RResult<()> {
    if ge_host(cx).num_devices(cx) <= 1 {
        return Err(cx.error("no graphics device is active"));
    }
    ge_host(cx).ge_mode(cx, mode, dd)
}

pub fn g_line(
    cx: &mut Cx,
    mut x1: f64,
    mut y1: f64,
    mut x2: f64,
    mut y2: f64,
    coords: GUnit,
    dd: GeDevice,
) -> RResult<()> {
    let gc = gcontext_from_gp(cx, dd)?;
    if gc.lty == LTY_BLANK {
        return Ok(());
    }
    g_convert(cx, &mut x1, &mut y1, coords, GUnit::Device, dd)?;
    g_convert(cx, &mut x2, &mut y2, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    if x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() {
        ge_host(cx).ge_line(cx, x1, y1, x2, y2, &gc, dd)?;
    }
    Ok(())
}

pub fn g_polygon(
    cx: &mut Cx,
    x: &[f64],
    y: &[f64],
    coords: GUnit,
    bg: c_uint,
    mut fg: c_uint,
    dd: GeDevice,
) -> RResult<()> {
    let n = x.len().min(y.len());
    if n == 0 {
        return Ok(());
    }
    let mut gc = gcontext_from_gp(cx, dd)?;
    if gc.lty == LTY_BLANK {
        fg = R_TRANWHITE;
    }
    let mut xx = vec![0.0; n];
    let mut yy = vec![0.0; n];
    for i in 0..n {
        let mut xi = x[i];
        let mut yi = y[i];
        g_convert(cx, &mut xi, &mut yi, coords, GUnit::Device, dd)?;
        xx[i] = xi;
        yy[i] = yi;
    }
    g_clip(cx, dd)?;
    gc.col = fg as c_int;
    gc.fill = bg as c_int;
    ge_host(cx).ge_polygon(cx, &mut xx, &mut yy, &gc, dd)
}

pub fn g_polyline(cx: &mut Cx, x: &[f64], y: &[f64], coords: GUnit, dd: GeDevice) -> RResult<()> {
    let n = x.len().min(y.len());
    if n == 0 {
        return Ok(());
    }
    let gc = gcontext_from_gp(cx, dd)?;
    let mut xx = vec![0.0; n];
    let mut yy = vec![0.0; n];
    for i in 0..n {
        let mut xi = x[i];
        let mut yi = y[i];
        g_convert(cx, &mut xi, &mut yi, coords, GUnit::Device, dd)?;
        xx[i] = xi;
        yy[i] = yi;
    }
    g_clip(cx, dd)?;
    ge_host(cx).ge_polyline(cx, &mut xx, &mut yy, &gc, dd)
}

pub fn g_circle(
    cx: &mut Cx,
    mut x: f64,
    mut y: f64,
    coords: GUnit,
    radius: f64,
    bg: c_uint,
    mut fg: c_uint,
    dd: GeDevice,
) -> RResult<()> {
    let mut gc = gcontext_from_gp(cx, dd)?;
    let ipr0 = ge_host(cx).dev_metrics(cx, dd).ipr[0];
    let mut ir = radius / ipr0;
    if ir <= 0.0 {
        ir = 1.0;
    }
    if gc.lty == LTY_BLANK {
        fg = R_TRANWHITE;
    }
    g_convert(cx, &mut x, &mut y, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    gc.col = fg as c_int;
    gc.fill = bg as c_int;
    ge_host(cx).ge_circle(cx, x, y, ir, &gc, dd)
}

pub fn g_rect(
    cx: &mut Cx,
    mut x0: f64,
    mut y0: f64,
    mut x1: f64,
    mut y1: f64,
    coords: GUnit,
    bg: c_uint,
    mut fg: c_uint,
    dd: GeDevice,
) -> RResult<()> {
    let mut gc = gcontext_from_gp(cx, dd)?;
    if gc.lty == LTY_BLANK {
        fg = R_TRANWHITE;
    }
    g_convert(cx, &mut x0, &mut y0, coords, GUnit::Device, dd)?;
    g_convert(cx, &mut x1, &mut y1, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    gc.col = fg as c_int;
    gc.fill = bg as c_int;
    ge_host(cx).ge_rect(cx, x0, y0, x1, y1, &gc, dd)
}

pub fn g_path(
    cx: &mut Cx,
    x: &mut [f64],
    y: &mut [f64],
    nper: &mut [c_int],
    winding: bool,
    bg: c_uint,
    mut fg: c_uint,
    dd: GeDevice,
) -> RResult<()> {
    let mut gc = gcontext_from_gp(cx, dd)?;
    if gc.lty == LTY_BLANK {
        fg = R_TRANWHITE;
    }
    g_clip(cx, dd)?;
    gc.col = fg as c_int;
    gc.fill = bg as c_int;
    ge_host(cx).ge_path(cx, x, y, nper, winding, &gc, dd)
}

#[allow(clippy::too_many_arguments)]
pub fn g_raster(
    cx: &mut Cx,
    image: &mut [c_uint],
    w: c_int,
    h: c_int,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    angle: f64,
    interpolate: bool,
    dd: GeDevice,
) -> RResult<()> {
    let gc = gcontext_from_gp(cx, dd)?;
    g_clip(cx, dd)?;
    ge_host(cx).ge_raster(cx, image, w, h, x0, y0, x1, y1, angle, interpolate, &gc, dd)
}

pub fn g_str_width(cx: &mut Cx, s: &str, enc: c_int, units: GUnit, dd: GeDevice) -> RResult<f64> {
    let gc = gcontext_from_gp(cx, dd)?;
    let use_enc = if gc.fontface == 5 { CE_SYMBOL } else { enc };
    let mut w = ge_host(cx).ge_str_width(cx, s.as_bytes(), use_enc, &gc, dd)?;
    if units != GUnit::Device {
        w = g_convert_x_units(cx, w, GUnit::Device, units, dd)?;
    }
    Ok(w)
}

pub fn g_str_height(cx: &mut Cx, s: &str, enc: c_int, units: GUnit, dd: GeDevice) -> RResult<f64> {
    let gc = gcontext_from_gp(cx, dd)?;
    let use_enc = if gc.fontface == 5 { CE_SYMBOL } else { enc };
    let mut h = ge_host(cx).ge_str_height(cx, s.as_bytes(), use_enc, &gc, dd)?;
    if units != GUnit::Device {
        h = g_convert_y_units(cx, h, GUnit::Device, units, dd)?;
    }
    Ok(h)
}

#[allow(clippy::too_many_arguments)]
pub fn g_text(
    cx: &mut Cx,
    mut x: f64,
    mut y: f64,
    coords: GUnit,
    s: &str,
    enc: c_int,
    xc: f64,
    yc: f64,
    rot: f64,
    dd: GeDevice,
) -> RResult<()> {
    let gc = gcontext_from_gp(cx, dd)?;
    g_convert(cx, &mut x, &mut y, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    let use_enc = if gc.fontface == 5 { CE_SYMBOL } else { enc };
    ge_host(cx).ge_text(cx, x, y, s.as_bytes(), use_enc, xc, yc, rot, &gc, dd)
}

pub fn g_metric_info(cx: &mut Cx, c: c_int, units: GUnit, dd: GeDevice) -> RResult<(f64, f64, f64)> {
    let gc = gcontext_from_gp(cx, dd)?;
    let (ascent, descent, width) = ge_host(cx).ge_metric_info(cx, c, &gc, dd)?;
    if units != GUnit::Device {
        let a = g_convert_y_units(cx, ascent, GUnit::Device, units, dd)?;
        let d = g_convert_y_units(cx, descent, GUnit::Device, units, dd)?;
        let w = g_convert_x_units(cx, width, GUnit::Device, units, dd)?;
        Ok((a, d, w))
    } else {
        Ok((ascent, descent, width))
    }
}

pub fn g_locator(cx: &mut Cx, coords: GUnit, dd: GeDevice) -> RResult<Option<(f64, f64)>> {
    if let Some((mut x, mut y)) = ge_host(cx).dev_locator(cx, dd)? {
        g_convert(cx, &mut x, &mut y, GUnit::Device, coords, dd)?;
        Ok(Some((x, y)))
    } else {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn g_arrow(
    cx: &mut Cx,
    xfrom: f64,
    yfrom: f64,
    xto: f64,
    yto: f64,
    coords: GUnit,
    length: f64,
    angle_deg: f64,
    code: c_int,
    dd: GeDevice,
) -> RResult<()> {
    g_line(cx, xfrom, yfrom, xto, yto, coords, dd)?;
    let mut xfrom_in = xfrom;
    let mut yfrom_in = yfrom;
    let mut xto_in = xto;
    let mut yto_in = yto;
    g_convert(cx, &mut xfrom_in, &mut yfrom_in, coords, GUnit::Inches, dd)?;
    g_convert(cx, &mut xto_in, &mut yto_in, coords, GUnit::Inches, dd)?;
    if (code & 3) == 0 || length == 0.0 {
        return Ok(());
    }
    if (xfrom_in - xto_in).hypot(yfrom_in - yto_in) < 1e-3 {
        warn(cx, "zero-length arrow is of indeterminate angle and so skipped")?;
        return Ok(());
    }
    let angle = angle_deg * DEG2RAD;
    if (code & 1) != 0 {
        let rot = (yto_in - yfrom_in).atan2(xto_in - xfrom_in);
        let x = [xfrom_in + length * (rot + angle).cos(), xfrom_in, xfrom_in + length * (rot - angle).cos()];
        let y = [yfrom_in + length * (rot + angle).sin(), yfrom_in, yfrom_in + length * (rot - angle).sin()];
        g_polyline(cx, &x, &y, GUnit::Inches, dd)?;
    }
    if (code & 2) != 0 {
        let rot = (yfrom_in - yto_in).atan2(xfrom_in - xto_in);
        let x = [xto_in + length * (rot + angle).cos(), xto_in, xto_in + length * (rot - angle).cos()];
        let y = [yto_in + length * (rot + angle).sin(), yto_in, yto_in + length * (rot - angle).sin()];
        g_polyline(cx, &x, &y, GUnit::Inches, dd)?;
    }
    Ok(())
}

pub fn g_box(cx: &mut Cx, which: c_int, dd: GeDevice) -> RResult<()> {
    let (plt, bty, col) = with_gp(cx, dd, |gp| (gp.plt, gp.bty as u8 as char, gp.col))?;
    let mut x = [0.0; 7];
    let mut y = [0.0; 7];
    if which == 1 {
        x[0] = plt[0];
        y[0] = plt[2];
        x[1] = plt[1];
        y[1] = plt[2];
        x[2] = plt[1];
        y[2] = plt[3];
        x[3] = plt[0];
        y[3] = plt[3];
        x[4] = x[0];
        y[4] = y[0];
        x[5] = x[1];
        y[5] = y[1];
        x[6] = x[2];
        y[6] = y[2];
    } else {
        x[0] = 0.0;
        y[0] = 0.0;
        x[1] = 1.0;
        y[1] = 0.0;
        x[2] = 1.0;
        y[2] = 1.0;
        x[3] = 0.0;
        y[3] = 1.0;
    }
    match which {
        1 => match bty {
            'o' | 'O' => g_polygon(cx, &x[0..4], &y[0..4], GUnit::Nfc, R_TRANWHITE, col, dd)?,
            'l' | 'L' => g_polyline(cx, &x[3..6], &y[3..6], GUnit::Nfc, dd)?,
            '7' => g_polyline(cx, &x[1..4], &y[1..4], GUnit::Nfc, dd)?,
            'c' | 'C' | '[' => g_polyline(cx, &x[2..6], &y[2..6], GUnit::Nfc, dd)?,
            ']' => g_polyline(cx, &x[0..4], &y[0..4], GUnit::Nfc, dd)?,
            'u' | 'U' => g_polyline(cx, &x[3..7], &y[3..7], GUnit::Nfc, dd)?,
            'n' | 'N' => {}
            _ => {
                warn(cx, &format!("invalid par(\"bty\") = '{bty}'; no box() drawn"))?;
            }
        },
        2 => g_polygon(cx, &x[0..4], &y[0..4], GUnit::Nfc, R_TRANWHITE, col, dd)?,
        3 => g_polygon(cx, &x[0..4], &y[0..4], GUnit::Nic, R_TRANWHITE, col, dd)?,
        4 => g_polygon(cx, &x[0..4], &y[0..4], GUnit::Ndc, R_TRANWHITE, col, dd)?,
        _ => return Err(cx.error("invalid argument to GBox")),
    }
    Ok(())
}

pub fn g_symbol(cx: &mut Cx, mut x: f64, mut y: f64, coords: GUnit, pch: c_int, dd: GeDevice) -> RResult<()> {
    let dev = ge_host(cx).dev_metrics(cx, dd);
    let dp_scale = with_dp(cx, dd, |dp| dp.scale)?;
    let gp_cex = with_gp(cx, dd, |gp| gp.cex)?;
    let gstr0 = dp_scale * dev.cra[1] * 0.5 * dev.ipr[1] * gp_cex;
    let mut size = g_convert_y_units(cx, gstr0, GUnit::Inches, GUnit::Device, dd)?;
    let mut gc = gcontext_from_gp(cx, dd)?;
    g_convert(cx, &mut x, &mut y, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    gc.lty = LTY_SOLID;
    if pch == 46 {
        size = gp_cex;
    }
    ge_host(cx).ge_symbol(cx, x, y, pch, size, &gc, dd)
}

#[allow(clippy::too_many_arguments)]
pub fn g_mtext(
    cx: &mut Cx,
    s: &str,
    enc: c_int,
    side: c_int,
    mut line: f64,
    outer: bool,
    at: f64,
    las: c_int,
    yadj: f64,
    dd: GeDevice,
) -> RResult<()> {
    let (xadj, mex) = with_gp(cx, dd, |gp| (gp.adj, gp.mex))?;
    let y_line_bias = ge_host(cx).dev_metrics(cx, dd).y_line_bias;
    let coords = if outer {
        match side {
            1 => GUnit::Oma1,
            2 => GUnit::Oma2,
            3 => GUnit::Oma3,
            _ => GUnit::Oma4,
        }
    } else {
        match side {
            1 => GUnit::Mar1,
            2 => GUnit::Mar2,
            3 => GUnit::Mar3,
            _ => GUnit::Mar4,
        }
    };
    let angle = match side {
        1 => {
            if las == 2 || las == 3 {
                90.0
            } else {
                line += (1.0 / mex) * (1.0 - y_line_bias);
                0.0
            }
        }
        2 => {
            if las == 1 || las == 2 {
                0.0
            } else {
                line += (1.0 / mex) * y_line_bias;
                90.0
            }
        }
        3 => {
            if las == 2 || las == 3 {
                90.0
            } else {
                line += (1.0 / mex) * y_line_bias;
                0.0
            }
        }
        _ => {
            if las == 1 || las == 2 {
                0.0
            } else {
                line += (1.0 / mex) * (1.0 - y_line_bias);
                90.0
            }
        }
    };
    g_text(cx, at, line, coords, s, enc, xadj, yadj, angle, dd)
}

pub fn g_expression_width(cx: &mut Cx, expr: Root<'_>, units: GUnit, dd: GeDevice) -> RResult<f64> {
    let gc = gcontext_from_gp(cx, dd)?;
    let w = ge_host(cx).ge_expr_width(cx, expr, &gc, dd)?;
    if units == GUnit::Device { Ok(w) } else { g_convert_x_units(cx, w, GUnit::Device, units, dd) }
}

pub fn g_expression_height(cx: &mut Cx, expr: Root<'_>, units: GUnit, dd: GeDevice) -> RResult<f64> {
    let gc = gcontext_from_gp(cx, dd)?;
    let h = ge_host(cx).ge_expr_height(cx, expr, &gc, dd)?;
    if units == GUnit::Device { Ok(h) } else { g_convert_y_units(cx, h, GUnit::Device, units, dd) }
}

#[allow(clippy::too_many_arguments)]
pub fn g_math_text(
    cx: &mut Cx,
    mut x: f64,
    mut y: f64,
    coords: GUnit,
    expr: Root<'_>,
    xc: f64,
    yc: f64,
    rot: f64,
    dd: GeDevice,
) -> RResult<()> {
    let gc = gcontext_from_gp(cx, dd)?;
    g_convert(cx, &mut x, &mut y, coords, GUnit::Device, dd)?;
    g_clip(cx, dd)?;
    ge_host(cx).ge_math_text(cx, x, y, expr, xc, yc, rot, &gc, dd)
}

#[allow(clippy::too_many_arguments)]
pub fn g_mmath_text(
    cx: &mut Cx,
    expr: Root<'_>,
    side: c_int,
    mut line: f64,
    outer: bool,
    at: f64,
    las: c_int,
    yadj: f64,
    dd: GeDevice,
) -> RResult<()> {
    let (a, d, w) = g_metric_info(cx, b'M' as c_int, GUnit::Device, dd)?;
    if a == 0.0 && d == 0.0 && w == 0.0 {
        return Err(cx.error("metric information not available for this device"));
    }
    let (xadj, mex) = with_gp(cx, dd, |gp| (gp.adj, gp.mex))?;
    let y_line_bias = ge_host(cx).dev_metrics(cx, dd).y_line_bias;
    let coords = if outer {
        match side {
            1 => GUnit::Oma1,
            2 => GUnit::Oma2,
            3 => GUnit::Oma3,
            _ => GUnit::Oma4,
        }
    } else {
        match side {
            1 => GUnit::Mar1,
            2 => GUnit::Mar2,
            3 => GUnit::Mar3,
            _ => GUnit::Mar4,
        }
    };
    let angle = match side {
        1 => {
            if las == 2 || las == 3 {
                90.0
            } else {
                line += (1.0 / mex) * (1.0 - y_line_bias);
                0.0
            }
        }
        2 => {
            if las == 1 || las == 2 {
                0.0
            } else {
                line += (1.0 / mex) * y_line_bias;
                90.0
            }
        }
        3 => {
            if las == 2 || las == 3 {
                90.0
            } else {
                line += (1.0 / mex) * y_line_bias;
                0.0
            }
        }
        _ => {
            if las == 1 || las == 2 {
                0.0
            } else {
                line += (1.0 / mex) * (1.0 - y_line_bias);
                90.0
            }
        }
    };
    g_math_text(cx, at, line, coords, expr, xadj, yadj, angle, dd)
}
