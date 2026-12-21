//! PicTeX LaTeX graphics device driver (`PicTeX`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/devPicTeX.c`.

use super::run_native;
use crate::graphics::abi::{DevDesc, RGeGcontext};
use crate::graphics::devices::{add_device_impl, create_dd_impl, create_dev_desc_impl};
use robigo_heap::NA_LOGICAL;
use robigo_rtcore::{CSexp, Cx, RResult, Ref, Sexp};
use std::ffi::{CStr, c_char, c_double, c_int, c_void};
use std::fs::File;
use std::io::{BufWriter, Write};

const DOTS_PER_IN: f64 = 72.27;
const R_GE_DEFINITIONS: c_int = 13;

#[inline]
fn in2dots(x: f64) -> f64 {
    DOTS_PER_IN * x
}

const CHARWIDTH: [[f64; 128]; 4] = [
    [
        0.5416690, 0.8333360, 0.7777810, 0.6111145, 0.6666690, 0.7083380, 0.7222240, 0.7777810, 0.7222240, 0.7777810,
        0.7222240, 0.5833360, 0.5361130, 0.5361130, 0.8138910, 0.8138910, 0.2388900, 0.2666680, 0.5000020, 0.5000020,
        0.5000020, 0.5000020, 0.5000020, 0.6666700, 0.4444460, 0.4805580, 0.7222240, 0.7777810, 0.5000020, 0.8611145,
        0.9722260, 0.7777810, 0.2388900, 0.3194460, 0.5000020, 0.8333360, 0.5000020, 0.8333360, 0.7583360, 0.2777790,
        0.3888900, 0.3888900, 0.5000020, 0.7777810, 0.2777790, 0.3333340, 0.2777790, 0.5000020, 0.5000020, 0.5000020,
        0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.2777790, 0.2777790,
        0.3194460, 0.7777810, 0.4722240, 0.4722240, 0.6666690, 0.6666700, 0.6666700, 0.6388910, 0.7222260, 0.5972240,
        0.5694475, 0.6666690, 0.7083380, 0.2777810, 0.4722240, 0.6944480, 0.5416690, 0.8750050, 0.7083380, 0.7361130,
        0.6388910, 0.7361130, 0.6458360, 0.5555570, 0.6805570, 0.6875050, 0.6666700, 0.9444480, 0.6666700, 0.6666700,
        0.6111130, 0.2888900, 0.5000020, 0.2888900, 0.5000020, 0.2777790, 0.2777790, 0.4805570, 0.5166680, 0.4444460,
        0.5166680, 0.4444460, 0.3055570, 0.5000020, 0.5166680, 0.2388900, 0.2666680, 0.4888920, 0.2388900, 0.7944470,
        0.5166680, 0.5000020, 0.5166680, 0.5166680, 0.3416690, 0.3833340, 0.3611120, 0.5166680, 0.4611130, 0.6833360,
        0.4611130, 0.4611130, 0.4347230, 0.5000020, 1.0000030, 0.5000020, 0.5000020, 0.5000020,
    ],
    [
        0.5805590, 0.9166720, 0.8555600, 0.6722260, 0.7333370, 0.7944490, 0.7944490, 0.8555600, 0.7944490, 0.8555600,
        0.7944490, 0.6416700, 0.5861150, 0.5861150, 0.8916720, 0.8916720, 0.2555570, 0.2861130, 0.5500030, 0.5500030,
        0.5500030, 0.5500030, 0.5500030, 0.7333370, 0.4888920, 0.5652800, 0.7944490, 0.8555600, 0.5500030, 0.9472275,
        1.0694500, 0.8555600, 0.2555570, 0.3666690, 0.5583360, 0.9166720, 0.5500030, 1.0291190, 0.8305610, 0.3055570,
        0.4277800, 0.4277800, 0.5500030, 0.8555600, 0.3055570, 0.3666690, 0.3055570, 0.5500030, 0.5500030, 0.5500030,
        0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.3055570, 0.3055570,
        0.3666690, 0.8555600, 0.5194470, 0.5194470, 0.7333370, 0.7333370, 0.7333370, 0.7027820, 0.7944490, 0.6416700,
        0.6111145, 0.7333370, 0.7944490, 0.3305570, 0.5194470, 0.7638930, 0.5805590, 0.9777830, 0.7944490, 0.7944490,
        0.7027820, 0.7944490, 0.7027820, 0.6111145, 0.7333370, 0.7638930, 0.7333370, 1.0388950, 0.7333370, 0.7333370,
        0.6722260, 0.3430580, 0.5583360, 0.3430580, 0.5500030, 0.3055570, 0.3055570, 0.5250030, 0.5611140, 0.4888920,
        0.5611140, 0.5111140, 0.3361130, 0.5500030, 0.5611140, 0.2555570, 0.2861130, 0.5305590, 0.2555570, 0.8666720,
        0.5611140, 0.5500030, 0.5611140, 0.5611140, 0.3722250, 0.4216690, 0.4041690, 0.5611140, 0.5000030, 0.7444490,
        0.5000030, 0.5000030, 0.4763920, 0.5500030, 1.1000060, 0.5500030, 0.5500030, 0.5500030,
    ],
    [
        0.5416690, 0.8333360, 0.7777810, 0.6111145, 0.6666690, 0.7083380, 0.7222240, 0.7777810, 0.7222240, 0.7777810,
        0.7222240, 0.5833360, 0.5361130, 0.5361130, 0.8138910, 0.8138910, 0.2388900, 0.2666680, 0.5000020, 0.5000020,
        0.5000020, 0.5000020, 0.5000020, 0.7375210, 0.4444460, 0.4805580, 0.7222240, 0.7777810, 0.5000020, 0.8611145,
        0.9722260, 0.7777810, 0.2388900, 0.3194460, 0.5000020, 0.8333360, 0.5000020, 0.8333360, 0.7583360, 0.2777790,
        0.3888900, 0.3888900, 0.5000020, 0.7777810, 0.2777790, 0.3333340, 0.2777790, 0.5000020, 0.5000020, 0.5000020,
        0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.5000020, 0.2777790, 0.2777790,
        0.3194460, 0.7777810, 0.4722240, 0.4722240, 0.6666690, 0.6666700, 0.6666700, 0.6388910, 0.7222260, 0.5972240,
        0.5694475, 0.6666690, 0.7083380, 0.2777810, 0.4722240, 0.6944480, 0.5416690, 0.8750050, 0.7083380, 0.7361130,
        0.6388910, 0.7361130, 0.6458360, 0.5555570, 0.6805570, 0.6875050, 0.6666700, 0.9444480, 0.6666700, 0.6666700,
        0.6111130, 0.2888900, 0.5000020, 0.2888900, 0.5000020, 0.2777790, 0.2777790, 0.4805570, 0.5166680, 0.4444460,
        0.5166680, 0.4444460, 0.3055570, 0.5000020, 0.5166680, 0.2388900, 0.2666680, 0.4888920, 0.2388900, 0.7944470,
        0.5166680, 0.5000020, 0.5166680, 0.5166680, 0.3416690, 0.3833340, 0.3611120, 0.5166680, 0.4611130, 0.6833360,
        0.4611130, 0.4611130, 0.4347230, 0.5000020, 1.0000030, 0.5000020, 0.5000020, 0.5000020,
    ],
    [
        0.5805590, 0.9166720, 0.8555600, 0.6722260, 0.7333370, 0.7944490, 0.7944490, 0.8555600, 0.7944490, 0.8555600,
        0.7944490, 0.6416700, 0.5861150, 0.5861150, 0.8916720, 0.8916720, 0.2555570, 0.2861130, 0.5500030, 0.5500030,
        0.5500030, 0.5500030, 0.5500030, 0.8002530, 0.4888920, 0.5652800, 0.7944490, 0.8555600, 0.5500030, 0.9472275,
        1.0694500, 0.8555600, 0.2555570, 0.3666690, 0.5583360, 0.9166720, 0.5500030, 1.0291190, 0.8305610, 0.3055570,
        0.4277800, 0.4277800, 0.5500030, 0.8555600, 0.3055570, 0.3666690, 0.3055570, 0.5500030, 0.5500030, 0.5500030,
        0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.5500030, 0.3055570, 0.3055570,
        0.3666690, 0.8555600, 0.5194470, 0.5194470, 0.7333370, 0.7333370, 0.7333370, 0.7027820, 0.7944490, 0.6416700,
        0.6111145, 0.7333370, 0.7944490, 0.3305570, 0.5194470, 0.7638930, 0.5805590, 0.9777830, 0.7944490, 0.7944490,
        0.7027820, 0.7944490, 0.7027820, 0.6111145, 0.7333370, 0.7638930, 0.7333370, 1.0388950, 0.7333370, 0.7333370,
        0.6722260, 0.3430580, 0.5583360, 0.3430580, 0.5500030, 0.3055570, 0.3055570, 0.5250030, 0.5611140, 0.4888920,
        0.5611140, 0.5111140, 0.3361130, 0.5500030, 0.5611140, 0.2555570, 0.2861130, 0.5305590, 0.2555570, 0.8666720,
        0.5611140, 0.5500030, 0.5611140, 0.5611140, 0.3722250, 0.4216690, 0.4041690, 0.5611140, 0.5000030, 0.7444490,
        0.5000030, 0.5000030, 0.4763920, 0.5500030, 1.1000060, 0.5500030, 0.5500030, 0.5500030,
    ],
];

const FONTNAME: [&str; 4] = ["cmss10", "cmssbx10", "cmssi10", "cmssxi10"];

struct PicTeXDesc {
    out: BufWriter<File>,
    pageno: i32,
    width: f64,
    height: f64,
    clipleft: f64,
    clipright: f64,
    cliptop: f64,
    clipbottom: f64,
    clippedx0: f64,
    clippedy0: f64,
    clippedx1: f64,
    clippedy1: f64,
    lty: i32,
    fontsize: i32,
    fontface: i32,
    debug: bool,
}

impl PicTeXDesc {
    fn set_linetype(&mut self, mut newlty: i32, newlwd: f64) {
        self.lty = newlty;
        if self.lty != 0 {
            let _ = write!(self.out, "\\setdashpattern <");
            for i in 0..8 {
                if (newlty & 15) == 0 {
                    break;
                }
                let lwd = (newlwd as i32).wrapping_mul(newlty);
                let _ = write!(self.out, "{}pt", lwd & 15);
                let templty = newlty >> 4;
                if i + 1 < 8 && (templty & 15) != 0 {
                    let _ = write!(self.out, ", ");
                }
                newlty >>= 4;
            }
            let _ = writeln!(self.out, ">");
        } else {
            let _ = writeln!(self.out, "\\setsolid");
        }
    }

    fn set_font(&mut self, face: i32, size: i32) {
        let lface = if (1..=4).contains(&face) { face } else { 1 };
        let lsize = if (1..=24).contains(&size) { size } else { 10 };
        if lsize != self.fontsize || lface != self.fontface {
            let _ = writeln!(self.out, "\\font\\picfont {} at {}pt\\picfont", FONTNAME[(lface - 1) as usize], lsize);
            self.fontsize = lsize;
            self.fontface = lface;
        }
    }

    fn clip_line(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        self.clippedx0 = x0;
        self.clippedx1 = x1;
        self.clippedy0 = y0;
        self.clippedy1 = y1;

        if (self.clippedx0 < self.clipleft && self.clippedx1 < self.clipleft)
            || (self.clippedx0 > self.clipright && self.clippedx1 > self.clipright)
            || (self.clippedy0 < self.clipbottom && self.clippedy1 < self.clipbottom)
            || (self.clippedy0 > self.cliptop && self.clippedy1 > self.cliptop)
        {
            self.clippedx0 = self.clippedx1;
            self.clippedy0 = self.clippedy1;
            return;
        }
        // Clipping Left
        if self.clippedx1 >= self.clipleft && self.clippedx0 < self.clipleft {
            self.clippedy0 += ((self.clippedy1 - self.clippedy0) / (self.clippedx1 - self.clippedx0))
                * (self.clipleft - self.clippedx0);
            self.clippedx0 = self.clipleft;
        }
        if self.clippedx1 <= self.clipleft && self.clippedx0 > self.clipleft {
            self.clippedy1 = ((self.clippedy1 - self.clippedy0) / (self.clippedx1 - self.clippedx0))
                * (self.clipleft - self.clippedx0)
                + self.clippedy0;
            self.clippedx1 = self.clipleft;
        }
        // Clipping Right
        if self.clippedx1 >= self.clipright && self.clippedx0 < self.clipright {
            self.clippedy1 = ((self.clippedy1 - self.clippedy0) / (self.clippedx1 - self.clippedx0))
                * (self.clipright - self.clippedx0)
                + self.clippedy0;
            self.clippedx1 = self.clipright;
        }
        if self.clippedx1 <= self.clipright && self.clippedx0 > self.clipright {
            self.clippedy0 += ((self.clippedy1 - self.clippedy0) / (self.clippedx1 - self.clippedx0))
                * (self.clipright - self.clippedx0);
            self.clippedx0 = self.clipright;
        }
        // Clipping Bottom
        if self.clippedy1 >= self.clipbottom && self.clippedy0 < self.clipbottom {
            self.clippedx0 += ((self.clippedx1 - self.clippedx0) / (self.clippedy1 - self.clippedy0))
                * (self.clipbottom - self.clippedy0);
            self.clippedy0 = self.clipbottom;
        }
        if self.clippedy1 <= self.clipbottom && self.clippedy0 > self.clipbottom {
            self.clippedx1 = ((self.clippedx1 - self.clippedx0) / (self.clippedy1 - self.clippedy0))
                * (self.clipbottom - self.clippedy0)
                + self.clippedx0;
            self.clippedy1 = self.clipbottom;
        }
        // Clipping Top
        if self.clippedy1 >= self.cliptop && self.clippedy0 < self.cliptop {
            self.clippedx1 = ((self.clippedx1 - self.clippedx0) / (self.clippedy1 - self.clippedy0))
                * (self.cliptop - self.clippedy0)
                + self.clippedx0;
            self.clippedy1 = self.cliptop;
        }
        if self.clippedy1 <= self.cliptop && self.clippedy0 > self.cliptop {
            self.clippedx0 += ((self.clippedx1 - self.clippedx0) / (self.clippedy1 - self.clippedy0))
                * (self.cliptop - self.clippedy0);
            self.clippedy0 = self.cliptop;
        }
    }

    fn write_textext(&mut self, bytes: &[u8]) {
        let _ = self.out.write_all(b"{");
        for &b in bytes {
            match b {
                b'$' => {
                    let _ = self.out.write_all(b"\\$");
                }
                b'%' => {
                    let _ = self.out.write_all(b"\\%");
                }
                b'{' => {
                    let _ = self.out.write_all(b"\\{");
                }
                b'}' => {
                    let _ = self.out.write_all(b"\\}");
                }
                b'^' => {
                    let _ = self.out.write_all(b"\\^{}");
                }
                _ => {
                    let _ = self.out.write_all(&[b]);
                }
            }
        }
        let _ = self.out.write_all(b"} ");
    }

    fn str_width(&mut self, s: &str, gc: &RGeGcontext) -> f64 {
        let size = (gc.cex * gc.ps + 0.5) as i32;
        self.set_font(gc.fontface, size);
        let fi = (self.fontface - 1).clamp(0, 3) as usize;
        let mut sum = 0.0;
        for ch in s.chars() {
            let cp = ch as u32;
            if cp < 128 {
                sum += CHARWIDTH[fi][cp as usize];
            } else {
                sum += 0.5;
            }
        }
        sum * (self.fontsize as f64)
    }
}

unsafe fn ptd_mut<'a>(dd: *mut DevDesc) -> &'a mut PicTeXDesc {
    // SAFETY: `device_specific` was allocated with `Box::into_raw` by `PicTeXDeviceDriver`.
    unsafe { &mut *((*dd).device_specific.cast::<PicTeXDesc>()) }
}

unsafe extern "C" fn pictex_metric_info(
    _c: c_int,
    _gc: *const RGeGcontext,
    ascent: *mut c_double,
    descent: *mut c_double,
    width: *mut c_double,
    _dd: *mut DevDesc,
) {
    // SAFETY: valid out pointers.
    unsafe {
        *ascent = 0.0;
        *descent = 0.0;
        *width = 0.0;
    }
}

unsafe extern "C" fn pictex_size(
    left: *mut c_double,
    right: *mut c_double,
    bottom: *mut c_double,
    top: *mut c_double,
    dd: *mut DevDesc,
) {
    // SAFETY: valid pointers.
    unsafe {
        *left = (*dd).left;
        *right = (*dd).right;
        *bottom = (*dd).bottom;
        *top = (*dd).top;
    }
}

unsafe extern "C" fn pictex_clip(x0: c_double, x1: c_double, y0: c_double, y1: c_double, dd: *mut DevDesc) {
    // SAFETY: valid `dd`.
    let ptd = unsafe { ptd_mut(dd) };
    if ptd.debug {
        let _ = writeln!(ptd.out, "% Setting Clip Region to {x0:.2} {y0:.2} {x1:.2} {y1:.2}");
    }
    ptd.clipleft = x0;
    ptd.clipright = x1;
    ptd.clipbottom = y0;
    ptd.cliptop = y1;
}

unsafe extern "C" fn pictex_new_page(_gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd`.
    let ptd = unsafe { ptd_mut(dd) };
    if ptd.pageno != 0 {
        let _ = writeln!(ptd.out, "\\endpicture\n}}\n\n");
        let _ = writeln!(ptd.out, "\\hbox{{\\beginpicture");
        let _ = writeln!(ptd.out, "\\setcoordinatesystem units <1pt,1pt>");
        let _ = writeln!(
            ptd.out,
            "\\setplotarea x from 0 to {:.2}, y from 0 to {:.2}",
            in2dots(ptd.width),
            in2dots(ptd.height)
        );
        let _ = writeln!(ptd.out, "\\setlinear");
        let _ = writeln!(ptd.out, "\\font\\picfont cmss10\\picfont");
    }
    ptd.pageno += 1;
    let face = ptd.fontface;
    let size = ptd.fontsize;
    ptd.fontface = 0;
    ptd.fontsize = 0;
    ptd.set_font(face, size);
}

unsafe extern "C" fn pictex_close(dd: *mut DevDesc) {
    // SAFETY: `device_specific` was created by `Box::into_raw`.
    unsafe {
        if !(*dd).device_specific.is_null() {
            let mut ptd = Box::from_raw((*dd).device_specific.cast::<PicTeXDesc>());
            (*dd).device_specific = std::ptr::null_mut();
            let _ = writeln!(ptd.out, "\\endpicture\n}}");
            let _ = ptd.out.flush();
        }
    }
}

unsafe extern "C" fn pictex_line(
    x1: c_double,
    y1: c_double,
    x2: c_double,
    y2: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd` and `gc`.
    let (ptd, gc) = unsafe { (ptd_mut(dd), &*gc) };
    if x1 != x2 || y1 != y2 {
        ptd.set_linetype(gc.lty, gc.lwd);
        if ptd.debug {
            let _ = writeln!(ptd.out, "% Drawing line from {x1:.2}, {y1:.2} to {x2:.2}, {y2:.2}");
        }
        ptd.clip_line(x1, y1, x2, y2);
        if ptd.debug {
            let _ = writeln!(
                ptd.out,
                "% Drawing clipped line from {:.2}, {:.2} to {:.2}, {:.2}",
                ptd.clippedx0, ptd.clippedy0, ptd.clippedx1, ptd.clippedy1
            );
        }
        let _ = writeln!(
            ptd.out,
            "\\plot {:.2} {:.2} {:.2} {:.2} /",
            ptd.clippedx0, ptd.clippedy0, ptd.clippedx1, ptd.clippedy1
        );
    }
}

unsafe extern "C" fn pictex_polyline(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 1 {
        return;
    }
    // SAFETY: valid slices of length `n`.
    let (ptd, gc, xs, ys) = unsafe {
        (ptd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    ptd.set_linetype(gc.lty, gc.lwd);
    let mut x1 = xs[0];
    let mut y1 = ys[0];
    for i in 1..(n as usize) {
        let x2 = xs[i];
        let y2 = ys[i];
        ptd.clip_line(x1, y1, x2, y2);
        let _ = writeln!(
            ptd.out,
            "\\plot {:.2} {:.2} {:.2} {:.2} /",
            ptd.clippedx0, ptd.clippedy0, ptd.clippedx1, ptd.clippedy1
        );
        x1 = x2;
        y1 = y2;
    }
}

unsafe extern "C" fn pictex_polygon(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 0 {
        return;
    }
    // SAFETY: valid slices of length `n`.
    let (ptd, gc, xs, ys) = unsafe {
        (ptd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    ptd.set_linetype(gc.lty, gc.lwd);
    let mut x1 = xs[0];
    let mut y1 = ys[0];
    for i in 1..(n as usize) {
        let x2 = xs[i];
        let y2 = ys[i];
        ptd.clip_line(x1, y1, x2, y2);
        let _ = writeln!(
            ptd.out,
            "\\plot {:.2} {:.2} {:.2} {:.2} /",
            ptd.clippedx0, ptd.clippedy0, ptd.clippedx1, ptd.clippedy1
        );
        x1 = x2;
        y1 = y2;
    }
    ptd.clip_line(x1, y1, xs[0], ys[0]);
    let _ = writeln!(
        ptd.out,
        "\\plot {:.2} {:.2} {:.2} {:.2} /",
        ptd.clippedx0, ptd.clippedy0, ptd.clippedx1, ptd.clippedy1
    );
}

unsafe extern "C" fn pictex_rect(
    x0: c_double,
    y0: c_double,
    x1: c_double,
    y1: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    let mut xs = [x0, x0, x1, x1];
    let mut ys = [y0, y1, y1, y0];
    // SAFETY: valid arrays of length 4.
    unsafe { pictex_polygon(4, xs.as_mut_ptr(), ys.as_mut_ptr(), gc, dd) };
}

unsafe extern "C" fn pictex_circle(x: c_double, y: c_double, r: c_double, _gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd`.
    let ptd = unsafe { ptd_mut(dd) };
    let _ = writeln!(ptd.out, "\\circulararc 360 degrees from {:.2} {:.2} center at {:.2} {:.2}", x, y + r, x, y);
}

unsafe extern "C" fn pictex_str_width(str_ptr: *const c_char, gc: *const RGeGcontext, dd: *mut DevDesc) -> c_double {
    // SAFETY: valid `dd`, `gc`, and NUL-terminated `str_ptr`.
    let (ptd, gc, s) = unsafe {
        (ptd_mut(dd), &*gc, if str_ptr.is_null() { "" } else { CStr::from_ptr(str_ptr).to_str().unwrap_or("") })
    };
    ptd.str_width(s, gc)
}

unsafe extern "C" fn pictex_text(
    x: c_double,
    y: c_double,
    str_ptr: *const c_char,
    rot: c_double,
    _hadj: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd`, `gc`, and NUL-terminated `str_ptr`.
    let (ptd, gc, bytes) =
        unsafe { (ptd_mut(dd), &*gc, if str_ptr.is_null() { &[][..] } else { CStr::from_ptr(str_ptr).to_bytes() }) };
    let size = (gc.cex * gc.ps + 0.5) as i32;
    ptd.set_font(gc.fontface, size);
    if ptd.debug {
        let w = ptd.str_width(&String::from_utf8_lossy(bytes), gc);
        let _ = writeln!(ptd.out, "% Writing string of length {w:.2}, at {x:.2} {y:.2}, xc = 0.00 yc = 0.00");
    }
    if rot == 90.0 {
        let _ = write!(ptd.out, "\\put {{\\rotatebox{{{}}}", rot as i32);
        ptd.write_textext(bytes);
        let _ = write!(ptd.out, "}} [rB] <0.00pt,0.00pt>");
    } else {
        let _ = write!(ptd.out, "\\put ");
        ptd.write_textext(bytes);
        let _ = write!(ptd.out, " [lB] <0.00pt,0.00pt>");
    }
    let _ = writeln!(ptd.out, " at {x:.2} {y:.2}");
}

unsafe extern "C" fn pictex_nil_pattern(_p: CSexp, _dd: *mut DevDesc) -> CSexp {
    // SAFETY: leaf return of R_NilValue on isolate thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

unsafe extern "C" fn pictex_nil_2(_a: CSexp, _b: CSexp, _dd: *mut DevDesc) -> CSexp {
    // SAFETY: leaf return of R_NilValue on isolate thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

unsafe extern "C" fn pictex_noop_release(_r: CSexp, _dd: *mut DevDesc) {}

fn string_arg(cx: &Cx, s: Sexp) -> Option<String> {
    // SAFETY: `s` is a live SEXP.
    let r = unsafe { Ref::from_sexp(s, cx) };
    let v = r.as_vector::<robigo_rtcore::Char<'_>>()?;
    if v.is_empty() {
        return None;
    }
    let c = v.get(0);
    if c == cx.na_string() {
        return None;
    }
    Some(String::from_utf8_lossy(c.bytes()).into_owned())
}

fn pictex_driver(
    cx: &mut Cx,
    dd: *mut DevDesc,
    filename: &str,
    bg: &str,
    fg: &str,
    width: f64,
    height: f64,
    debug: bool,
) -> RResult<bool> {
    let expanded = robigo_rt::connections::r_expand_file_name(cx, filename.as_bytes())?;
    let path_str = String::from_utf8_lossy(&expanded).into_owned();
    let Ok(file) = robigo_inputs::create(&path_str) else {
        return Ok(false);
    };
    let bg_col = crate::graphics::colors_patterns::call_str2col_str(cx, bg)?;
    let fg_col = crate::graphics::colors_patterns::call_str2col_str(cx, fg)?;

    let mut ptd = Box::new(PicTeXDesc {
        out: BufWriter::new(file),
        pageno: 0,
        width,
        height,
        clipleft: 0.0,
        clipright: in2dots(width),
        cliptop: in2dots(height),
        clipbottom: 0.0,
        clippedx0: 0.0,
        clippedy0: 0.0,
        clippedx1: 0.0,
        clippedy1: 0.0,
        lty: 1,
        fontsize: 0,
        fontface: 0,
        debug: false,
    });

    let _ = writeln!(ptd.out, "\\hbox{{\\beginpicture");
    let _ = writeln!(ptd.out, "\\setcoordinatesystem units <1pt,1pt>");
    let _ = writeln!(ptd.out, "\\setplotarea x from 0 to {:.2}, y from 0 to {:.2}", in2dots(width), in2dots(height));
    let _ = writeln!(ptd.out, "\\setlinear");
    let _ = writeln!(ptd.out, "\\font\\picfont cmss10\\picfont");
    ptd.set_font(1, 10);
    ptd.debug = debug;

    // SAFETY: `dd` was allocated by `create_dd_impl`.
    unsafe {
        (*dd).startfill = bg_col as c_int;
        (*dd).startcol = fg_col as c_int;
        (*dd).startps = 10.0;
        (*dd).startlty = 0;
        (*dd).startfont = 1;
        (*dd).startgamma = 1.0;

        (*dd).close = Some(pictex_close);
        (*dd).clip = Some(pictex_clip);
        (*dd).size = Some(pictex_size);
        (*dd).new_page = Some(pictex_new_page);
        (*dd).line = Some(pictex_line);
        (*dd).text = Some(pictex_text);
        (*dd).str_width = Some(pictex_str_width);
        (*dd).rect = Some(pictex_rect);
        (*dd).circle = Some(pictex_circle);
        (*dd).polygon = Some(pictex_polygon);
        (*dd).polyline = Some(pictex_polyline);
        (*dd).metric_info = Some(pictex_metric_info);
        (*dd).has_text_utf8 = 0;
        (*dd).use_rotated_text_in_contour = 0;
        (*dd).set_pattern = Some(pictex_nil_pattern);
        (*dd).release_pattern = Some(pictex_noop_release);
        (*dd).set_clip_path = Some(pictex_nil_2);
        (*dd).release_clip_path = Some(pictex_noop_release);
        (*dd).set_mask = Some(pictex_nil_2);
        (*dd).release_mask = Some(pictex_noop_release);

        (*dd).left = 0.0;
        (*dd).right = in2dots(width);
        (*dd).bottom = 0.0;
        (*dd).top = in2dots(height);
        (*dd).clip_left = (*dd).left;
        (*dd).clip_right = (*dd).right;
        (*dd).clip_bottom = (*dd).bottom;
        (*dd).clip_top = (*dd).top;

        (*dd).cra[0] = 9.0;
        (*dd).cra[1] = 12.0;
        (*dd).x_char_offset = 0.0;
        (*dd).y_char_offset = 0.0;
        (*dd).y_line_bias = 0.0;
        (*dd).ipr[0] = 1.0 / DOTS_PER_IN;
        (*dd).ipr[1] = 1.0 / DOTS_PER_IN;

        (*dd).can_clip = 1;
        (*dd).can_h_adj = 0;
        (*dd).can_change_gamma = 0;
        (*dd).have_transparency = 1;
        (*dd).have_transparent_bg = 2;
        (*dd).display_list_on = 0;
        (*dd).device_version = R_GE_DEFINITIONS;
        (*dd).device_specific = Box::into_raw(ptd).cast::<c_void>();
    }
    Ok(true)
}

/// `.External(C_PicTeX, file, bg, fg, width, height, debug)`.
// R: devPicTeX.c:PicTeX
pub(super) extern "C" fn pictex(args: CSexp) -> CSexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let nil = cx.nil().sexp();
            let mut cur = args.into_sexp().cdr();
            let next = |cur: &mut Sexp| -> Sexp {
                if cur.is_null() || *cur == nil {
                    return nil;
                }
                let val = cur.car();
                *cur = cur.cdr();
                val
            };
            let file_s = next(&mut cur);
            let Some(file) = string_arg(cx, file_s) else {
                return Err(cx.error("invalid 'file' parameter in pictex"));
            };
            let bg = string_arg(cx, next(&mut cur)).unwrap_or_else(|| "white".to_owned());
            let fg = string_arg(cx, next(&mut cur)).unwrap_or_else(|| "black".to_owned());
            let width = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let height = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let debug_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            let debug = debug_i != 0 && debug_i != NA_LOGICAL;

            crate::graphics::devices::check_device_available_impl(cx)?;
            let dev = create_dd_impl(cx)?;
            match pictex_driver(cx, dev, &file, &bg, &fg, width, height, debug) {
                Ok(true) => {}
                Ok(false) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(cx.error("unable to start pictex() device"));
                }
                Err(e) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(e);
                }
            }
            let gdd = create_dev_desc_impl(cx, dev)?;
            add_device_impl(cx, gdd, "pictex".to_owned(), Some(file))?;
            Ok(cx.nil().sexp())
        })
    }
}
