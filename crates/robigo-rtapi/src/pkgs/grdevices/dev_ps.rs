//! PostScript graphics device driver (`PostScript`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/devPS.c`.

use super::afm::{
    ColorModel, EncodingInfo, FontFamily, OutputSink, default_papersize, extract_fonts_arg, format_page_filename,
    load_encoding, load_font_family, opt_string_arg, paper_size, rgb_to_cmyk, rgb_to_gray, utf8_to_sbcs,
};
use super::run_native;
use super::state::state;
use crate::graphics::abi::{
    DevDesc, GE_BEVEL_JOIN, GE_BUTT_CAP, GE_MITRE_JOIN, GE_ROUND_CAP, GE_ROUND_JOIN, GE_SQUARE_CAP, LTY_BLANK,
    RGeGcontext, r_alpha, r_transparent,
};
use crate::graphics::devices::{add_device_impl, check_device_available_impl, create_dd_impl, create_dev_desc_impl};
use robigo_heap::NA_LOGICAL;
use robigo_rtcore::{CSexp, Cx, RResult, Ref, Sexp};
use std::ffi::{CStr, c_char, c_double, c_int, c_uint, c_void};
use std::io::Write;

const R_GE_GROUP: c_int = 15;

struct PostScriptDesc {
    dev_id: usize,
    filename: String,
    current_file: String,
    title: String,
    printit: bool,
    command: String,
    onefile: bool,
    horizontal: bool,
    use_kern: bool,
    fill_odd_even: bool,
    colormodel: ColorModel,
    width: f64,
    height: f64,
    xoff: f64,
    yoff: f64,
    bg: i32,
    pageno: i32,
    /// Current PostScript state cache
    col: i32,
    fill: i32,
    lwd: f64,
    lty: i32,
    lend: c_int,
    ljoin: c_int,
    lmitre: f64,
    fontface: i32,
    fontsize: f64,
    clipleft: f64,
    clipright: f64,
    clipbottom: f64,
    cliptop: f64,
    family: FontFamily,
    included_families: Vec<String>,
    out: Option<OutputSink>,
}

impl PostScriptDesc {
    /// R: devPS.c:metricInfo / PS_Text — verify `gc.fontfamily` is included in
    /// the postscript() device, raising GNU R's exact error otherwise.
    fn check_family(&self, gc: &RGeGcontext) {
        // SAFETY: `gc.fontfamily` is a NUL-terminated C string buffer.
        let fam_bytes = unsafe { CStr::from_ptr(gc.fontfamily.as_ptr()).to_bytes() };
        if !fam_bytes.is_empty() && !self.included_families.iter().any(|f| f.as_bytes() == fam_bytes) {
            let fam = String::from_utf8_lossy(fam_bytes);
            let msg = format!("family '{fam}' not included in postscript() device");
            // SAFETY: called on the isolate's thread from a graphics device callback.
            unsafe {
                run_native(|cx| Err::<(), _>(cx.error(&msg)));
            }
        }
    }
    fn invalidate(&mut self) {
        self.col = -1;
        self.fill = -1;
        self.lwd = -1.0;
        self.lty = -2;
        self.lend = -1;
        self.ljoin = -1;
        self.lmitre = -1.0;
        self.fontface = -1;
        self.fontsize = -1.0;
    }

    fn open_sink(&mut self, target: &str) -> Result<(), String> {
        let mut w = if self.printit && target.is_empty() {
            OutputSink::open_pipe(&self.command)?
        } else {
            OutputSink::open(target)?
        };
        self.current_file = target.to_owned();
        let llx = self.xoff.floor() as i32;
        let lly = self.yoff.floor() as i32;
        let urx = (self.xoff + if self.horizontal { self.height } else { self.width } * 72.0).ceil() as i32;
        let ury = (self.yoff + if self.horizontal { self.width } else { self.height } * 72.0).ceil() as i32;
        if self.onefile {
            let _ = writeln!(w, "%!PS-Adobe-3.0");
        } else {
            let _ = writeln!(w, "%!PS-Adobe-3.0 EPSF-3.0");
        }
        let _ = writeln!(w, "%%DocumentNeededResources: font {}", self.family.faces[0].font_name);
        let _ = writeln!(w, "%%+ font {}", self.family.faces[1].font_name);
        let _ = writeln!(w, "%%+ font {}", self.family.faces[2].font_name);
        let _ = writeln!(w, "%%+ font {}", self.family.faces[3].font_name);
        let _ = writeln!(w, "%%+ font {}", self.family.faces[4].font_name);
        let _ = writeln!(w, "%%Title: {}", self.title);
        let _ = writeln!(w, "%%Creator: R Software");
        let _ = writeln!(w, "%%Pages: (atend)");
        if self.horizontal {
            let _ = writeln!(w, "%%Orientation: Landscape");
        } else {
            let _ = writeln!(w, "%%Orientation: Portrait");
        }
        let _ = writeln!(w, "%%BoundingBox: {llx} {lly} {urx} {ury}");
        let _ = writeln!(w, "%%EndComments");
        let _ = writeln!(w, "%%BeginProlog");
        let _ = writeln!(w, "/bp  {{ gs sRGB gs }} def");
        let _ = writeln!(w, "/bg {{ begin");
        let _ = writeln!(
            w,
            "  gs n 0 0 m 0 {:.2} l {:.2} {:.2} l {:.2} 0 l cp c f gr",
            self.height * 72.0,
            self.width * 72.0,
            self.height * 72.0,
            self.width * 72.0
        );
        let _ = writeln!(w, "}} def");
        let _ = writeln!(w, "/ep {{ showpage gr gr }} def");
        let _ = writeln!(w, "/m {{ moveto }} def");
        let _ = writeln!(w, "/l {{ lineto }} def");
        let _ = writeln!(w, "/np {{ newpath }} def");
        let _ = writeln!(w, "/cp {{ closepath }} def");
        let _ = writeln!(w, "/f {{ fill }} def");
        let _ = writeln!(w, "/o {{ stroke }} def");
        let _ = writeln!(w, "/p1 {{ stroke }} def");
        let _ = writeln!(w, "/p2 {{ gsave fill grestore stroke }} def");
        let _ = writeln!(w, "/p3 {{ gsave eofill grestore stroke }} def");
        let _ = writeln!(w, "/gs {{ gsave }} def");
        let _ = writeln!(w, "/gr {{ grestore }} def");
        let _ = writeln!(w, "/cl {{ gr gs np m l l l cp clip np }} def");
        let _ = writeln!(w, "/rgb {{ setrgbcolor }} def");
        let _ = writeln!(
            w,
            "/sRGB {{ [ /CIEBasedABC << /DecodeLMN [ {{ dup 0.03928 le {{12.92321 div}}{{0.055 add 1.055 div 2.4 exp}} ifelse }} bind dup dup ] /MatrixLMN [0.412457 0.212673 0.019334 0.357576 0.715152 0.119192 0.180437 0.072175 0.950301] /WhitePoint [0.9505 1.0 1.0890] >> ] setcolorspace }} def"
        );
        let _ = writeln!(w, "/cmyk {{ setcmykcolor }} def");
        let _ = writeln!(w, "/gray {{ setgray }} def");
        let _ = writeln!(w, "/c {{ 0 360 arc }} def");
        let _ = writeln!(
            w,
            "/r {{ 4 2 roll moveto 1 copy 3 -1 roll exch 0 exch rlineto 0 rlineto -1 mul 0 exch rlineto closepath }} def"
        );
        for (i, face) in self.family.faces.iter().enumerate() {
            let _ = writeln!(w, "/Font{} /{} findfont def", i + 1, face.font_name);
        }
        let _ = writeln!(w, "%%EndProlog");
        let _ = writeln!(w, "%%BeginSetup");
        let _ = writeln!(w, "%%EndSetup");
        self.out = Some(w);
        Ok(())
    }

    fn close_file(&mut self) -> Option<String> {
        if let Some(mut w) = self.out.take() {
            if self.pageno > 0 {
                let _ = writeln!(w, "ep");
            }
            let _ = writeln!(w, "%%Trailer");
            let _ = writeln!(w, "%%Pages: {}", if self.onefile { self.pageno } else { i32::from(self.pageno > 0) });
            let _ = writeln!(w, "%%EOF");
            let _ = w.flush_and_close();
            // R: devPS.c:PostScriptClose: when print.it=TRUE and a named file was
            // written, invoke `<command> <file>` after closing the file.
            if self.printit && !self.current_file.is_empty() && !self.current_file.starts_with('|') {
                let cmdline = format!("{} {}", self.command, self.current_file);
                let ok = robigo_inputs::command(
                    "sh",
                    robigo_inputs::Why::blocks("postscript(print.it = TRUE): the print command"),
                )
                .arg("-c")
                .arg(&cmdline)
                .status()
                .is_ok_and(|s| s.success());
                if !ok {
                    return Some(format!("error from postscript() in running:\n    {cmdline}"));
                }
            }
        }
        None
    }

    fn set_color(&mut self, color: i32) {
        if self.col == color {
            return;
        }
        self.col = color;
        let r = ((color as u32) & 0xff) as f64 / 255.0;
        let g = (((color as u32) >> 8) & 0xff) as f64 / 255.0;
        let b = (((color as u32) >> 16) & 0xff) as f64 / 255.0;
        if let Some(w) = self.out.as_mut() {
            match self.colormodel {
                ColorModel::Gray => {
                    let _ = writeln!(w, "{:.4} gray", rgb_to_gray(r, g, b));
                }
                ColorModel::Cmyk => {
                    let (c, m, y, k) = rgb_to_cmyk(r, g, b);
                    let _ = writeln!(w, "{c:.4} {m:.4} {y:.4} {k:.4} cmyk");
                }
                ColorModel::SRgb | ColorModel::Rgb => {
                    let _ = writeln!(w, "{r:.4} {g:.4} {b:.4} rgb");
                }
            }
        }
    }

    fn set_line_style(&mut self, gc: &RGeGcontext) {
        let lwd = gc.lwd * 0.75;
        if (self.lwd - lwd).abs() > 1e-6 {
            self.lwd = lwd;
            if let Some(w) = self.out.as_mut() {
                let _ = writeln!(w, "{lwd:.2} setlinewidth");
            }
        }
        if self.lty != gc.lty {
            self.lty = gc.lty;
            if let Some(w) = self.out.as_mut() {
                if gc.lty <= 0 {
                    let _ = writeln!(w, "[] 0 setdash");
                } else {
                    let mut lty = gc.lty;
                    let mut parts = Vec::new();
                    for _ in 0..8 {
                        let d = lty & 15;
                        if d == 0 {
                            break;
                        }
                        parts.push(format!("{:.2}", (d as f64) * lwd.max(0.75)));
                        lty >>= 4;
                    }
                    let _ = writeln!(w, "[ {} ] 0 setdash", parts.join(" "));
                }
            }
        }
        if self.lend != gc.lend {
            self.lend = gc.lend;
            let cap = match gc.lend {
                GE_ROUND_CAP => 1,
                GE_BUTT_CAP => 0,
                GE_SQUARE_CAP => 2,
                _ => 1,
            };
            if let Some(w) = self.out.as_mut() {
                let _ = writeln!(w, "{cap} setlinecap");
            }
        }
        if self.ljoin != gc.ljoin {
            self.ljoin = gc.ljoin;
            let join = match gc.ljoin {
                GE_ROUND_JOIN => 1,
                GE_MITRE_JOIN => 0,
                GE_BEVEL_JOIN => 2,
                _ => 1,
            };
            if let Some(w) = self.out.as_mut() {
                let _ = writeln!(w, "{join} setlinejoin");
            }
        }
        if (self.lmitre - gc.lmitre).abs() > 1e-6 && gc.lmitre >= 1.0 {
            self.lmitre = gc.lmitre;
            if let Some(w) = self.out.as_mut() {
                let _ = writeln!(w, "{:.2} setmiterlimit", gc.lmitre);
            }
        }
    }

    fn set_font(&mut self, face: i32, size: f64) {
        let f = if (1..=5).contains(&face) { face } else { 1 };
        if self.fontface != f || (self.fontsize - size).abs() > 1e-6 {
            self.fontface = f;
            self.fontsize = size;
            if let Some(w) = self.out.as_mut() {
                let _ = writeln!(w, "Font{f} {size:.2} scalefont setfont");
            }
        }
    }

    fn face_metrics(&self, face: i32) -> &super::afm::FontMetrics {
        let idx = if (1..=5).contains(&face) { (face - 1) as usize } else { 0 };
        &self.family.faces[idx]
    }
}

fn write_ps_string(w: &mut OutputSink, bytes: &[u8]) {
    let _ = w.write_all(b"(");
    for &b in bytes {
        match b {
            b'(' | b')' | b'\\' => {
                let _ = w.write_all(&[b'\\', b]);
            }
            32..=126 => {
                let _ = w.write_all(&[b]);
            }
            _ => {
                let _ = write!(w, "\\{b:03o}");
            }
        }
    }
    let _ = w.write_all(b")");
}

unsafe fn pd_mut<'a>(dd: *mut DevDesc) -> &'a mut PostScriptDesc {
    // SAFETY: `device_specific` was created by `Box::into_raw` in `ps_device_driver`.
    unsafe { &mut *((*dd).device_specific.cast::<PostScriptDesc>()) }
}

unsafe extern "C" fn ps_size(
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

unsafe extern "C" fn ps_clip(x0: c_double, x1: c_double, y0: c_double, y1: c_double, dd: *mut DevDesc) {
    // SAFETY: valid `dd`.
    let pd = unsafe { pd_mut(dd) };
    pd.clipleft = x0;
    pd.clipright = x1;
    pd.clipbottom = y0;
    pd.cliptop = y1;
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "{x0:.2} {y0:.2} {x1:.2} {y0:.2} {x1:.2} {y1:.2} {x0:.2} {y1:.2} cl");
    }
    pd.invalidate();
}

unsafe extern "C" fn ps_new_page(gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    if pd.pageno > 0 {
        if pd.onefile {
            if let Some(w) = pd.out.as_mut() {
                let _ = writeln!(w, "ep");
            }
        } else if let Some(warn_msg) = pd.close_file() {
            // SAFETY: called from graphics engine on isolate's thread.
            unsafe {
                run_native(|cx| {
                    cx.warning(&warn_msg)?;
                    Ok(())
                });
            }
        }
    }
    pd.pageno += 1;
    if !pd.onefile && pd.out.is_none() {
        let target = if pd.filename.starts_with('|') {
            pd.filename.clone()
        } else {
            format_page_filename(&pd.filename, pd.pageno)
        };
        if let Err(msg) = pd.open_sink(&target) {
            // SAFETY: called from graphics engine on isolate's thread.
            unsafe {
                run_native(|cx| Err::<(), _>(cx.error(&msg)));
            }
        }
    }
    let page_in_file = if pd.onefile { pd.pageno } else { 1 };
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "%%Page: {page_in_file} {page_in_file}");
        let _ = writeln!(w, "bp");
        if pd.horizontal {
            let _ = writeln!(w, "{:.2} {:.2} translate 90 rotate", pd.xoff + pd.height * 72.0, pd.yoff);
        } else if pd.xoff != 0.0 || pd.yoff != 0.0 {
            let _ = writeln!(w, "{:.2} {:.2} translate", pd.xoff, pd.yoff);
        }
    }
    pd.invalidate();
    let bg = if !r_transparent(gc.fill) { gc.fill } else { pd.bg };
    if !r_transparent(bg) {
        pd.set_color(bg);
        let w_pt = pd.width * 72.0;
        let h_pt = pd.height * 72.0;
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np 0 0 {w_pt:.2} {h_pt:.2} r f");
        }
    }
}

unsafe extern "C" fn ps_close(dd: *mut DevDesc) {
    // SAFETY: `device_specific` was created by `Box::into_raw`.
    unsafe {
        if !(*dd).device_specific.is_null() {
            let mut pd = Box::from_raw((*dd).device_specific.cast::<PostScriptDesc>());
            (*dd).device_specific = std::ptr::null_mut();
            let dev_id = pd.dev_id;
            let warn_msg = pd.close_file();
            robigo_rtcore::enter_leaf(|cx| {
                state(cx).release_device_fonts(dev_id);
            });
            if let Some(msg) = warn_msg {
                run_native(|cx| {
                    cx.warning(&msg)?;
                    Ok(())
                });
            }
        }
    }
}

unsafe extern "C" fn ps_line(
    x1: c_double,
    y1: c_double,
    x2: c_double,
    y2: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    if r_transparent(gc.col) || gc.lty == LTY_BLANK {
        return;
    }
    pd.set_color(gc.col);
    pd.set_line_style(gc);
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "np {x1:.2} {y1:.2} m {x2:.2} {y2:.2} l o");
    }
}

unsafe extern "C" fn ps_polyline(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 1 {
        return;
    }
    // SAFETY: valid `dd`, `gc`, and slices of length `n`.
    let (pd, gc, xs, ys) = unsafe {
        (pd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    if r_transparent(gc.col) || gc.lty == LTY_BLANK {
        return;
    }
    pd.set_color(gc.col);
    pd.set_line_style(gc);
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "np {:.2} {:.2} m", xs[0], ys[0]);
        for i in 1..(n as usize) {
            let _ = writeln!(w, "{:.2} {:.2} l", xs[i], ys[i]);
        }
        let _ = writeln!(w, "o");
    }
}

unsafe extern "C" fn ps_polygon(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 0 {
        return;
    }
    // SAFETY: valid `dd`, `gc`, and slices of length `n`.
    let (pd, gc, xs, ys) = unsafe {
        (pd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    let do_fill = !r_transparent(gc.fill);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    if do_fill {
        pd.set_color(gc.fill);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {:.2} {:.2} m", xs[0], ys[0]);
            for i in 1..(n as usize) {
                let _ = writeln!(w, "{:.2} {:.2} l", xs[i], ys[i]);
            }
            let _ = writeln!(w, "cp {}", if pd.fill_odd_even { "eofill" } else { "f" });
        }
    }
    if do_stroke {
        pd.set_color(gc.col);
        pd.set_line_style(gc);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {:.2} {:.2} m", xs[0], ys[0]);
            for i in 1..(n as usize) {
                let _ = writeln!(w, "{:.2} {:.2} l", xs[i], ys[i]);
            }
            let _ = writeln!(w, "cp o");
        }
    }
}

unsafe extern "C" fn ps_path(
    x: *mut c_double,
    y: *mut c_double,
    npoly: c_int,
    nper: *mut c_int,
    winding: c_int,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if npoly <= 0 {
        return;
    }
    // SAFETY: valid pointers.
    let (pd, gc, counts) = unsafe { (pd_mut(dd), &*gc, std::slice::from_raw_parts(nper, npoly as usize)) };
    let total: usize = counts.iter().map(|&c| c.max(0) as usize).sum();
    if total == 0 {
        return;
    }
    // SAFETY: valid coordinate arrays of length `total`.
    let (xs, ys) = unsafe { (std::slice::from_raw_parts(x, total), std::slice::from_raw_parts(y, total)) };
    let do_fill = !r_transparent(gc.fill);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    let write_subpaths = |w: &mut OutputSink| {
        let _ = writeln!(w, "np");
        let mut idx = 0usize;
        for &c in counts {
            let cnt = c.max(0) as usize;
            if cnt > 0 {
                let _ = writeln!(w, "{:.2} {:.2} m", xs[idx], ys[idx]);
                for k in 1..cnt {
                    let _ = writeln!(w, "{:.2} {:.2} l", xs[idx + k], ys[idx + k]);
                }
                let _ = writeln!(w, "cp");
                idx += cnt;
            }
        }
    };
    if do_fill {
        pd.set_color(gc.fill);
        if let Some(w) = pd.out.as_mut() {
            write_subpaths(w);
            let _ = writeln!(w, "{}", if winding != 0 { "f" } else { "eofill" });
        }
    }
    if do_stroke {
        pd.set_color(gc.col);
        pd.set_line_style(gc);
        if let Some(w) = pd.out.as_mut() {
            write_subpaths(w);
            let _ = writeln!(w, "o");
        }
    }
}

unsafe extern "C" fn ps_rect(
    x0: c_double,
    y0: c_double,
    x1: c_double,
    y1: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    let do_fill = !r_transparent(gc.fill);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if do_fill {
        pd.set_color(gc.fill);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {x0:.2} {y0:.2} {:.2} {:.2} r f", x1 - x0, y1 - y0);
        }
    }
    if do_stroke {
        pd.set_color(gc.col);
        pd.set_line_style(gc);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {x0:.2} {y0:.2} {:.2} {:.2} r o", x1 - x0, y1 - y0);
        }
    }
}

unsafe extern "C" fn ps_circle(x: c_double, y: c_double, r: c_double, gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    let do_fill = !r_transparent(gc.fill);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if do_fill {
        pd.set_color(gc.fill);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {x:.2} {y:.2} {r:.2} c f");
        }
    }
    if do_stroke {
        pd.set_color(gc.col);
        pd.set_line_style(gc);
        if let Some(w) = pd.out.as_mut() {
            let _ = writeln!(w, "np {x:.2} {y:.2} {r:.2} c o");
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn ps_raster(
    raster: *mut c_uint,
    w_px: c_int,
    h_px: c_int,
    x: c_double,
    y: c_double,
    width: c_double,
    height: c_double,
    rot: c_double,
    interpolate: c_int,
    _gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if raster.is_null() || w_px <= 0 || h_px <= 0 {
        return;
    }
    // SAFETY: valid `dd` and `raster` of length `w_px * h_px`.
    let (pd, pixels) = unsafe { (pd_mut(dd), std::slice::from_raw_parts(raster, (w_px * h_px) as usize)) };
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "gs");
        let _ = writeln!(w, "{x:.2} {y:.2} translate");
        if rot != 0.0 {
            let _ = writeln!(w, "{rot:.2} rotate");
        }
        let _ = writeln!(w, "{width:.2} {height:.2} scale");
        let _ = writeln!(w, "/DeviceRGB setcolorspace");
        let _ = writeln!(w, "<<");
        let _ = writeln!(w, "  /ImageType 1");
        let _ = writeln!(w, "  /Width {w_px} /Height {h_px}");
        let _ = writeln!(w, "  /BitsPerComponent 8");
        let _ = writeln!(w, "  /Decode [0 1 0 1 0 1]");
        let _ = writeln!(w, "  /ImageMatrix [{w_px} 0 0 -{h_px} 0 {h_px}]");
        let _ = writeln!(w, "  /Interpolate {}", if interpolate != 0 { "true" } else { "false" });
        let _ = writeln!(w, "  /DataSource currentfile /ASCIIHexDecode filter");
        let _ = writeln!(w, ">> image");
        for (idx, &pix) in pixels.iter().enumerate() {
            let _ = write!(w, "{:02X}{:02X}{:02X}", pix & 0xff, (pix >> 8) & 0xff, (pix >> 16) & 0xff);
            if idx % 12 == 11 {
                let _ = writeln!(w);
            }
        }
        let _ = writeln!(w, ">");
        let _ = writeln!(w, "gr");
    }
    let _ = r_alpha(0);
}

unsafe extern "C" fn ps_str_width(str_ptr: *const c_char, gc: *const RGeGcontext, dd: *mut DevDesc) -> c_double {
    // SAFETY: valid `dd`, `gc`, and NUL-terminated `str_ptr`.
    let (pd, gc, bytes) =
        unsafe { (pd_mut(dd), &*gc, if str_ptr.is_null() { &[][..] } else { CStr::from_ptr(str_ptr).to_bytes() }) };
    pd.check_family(gc);
    let size = (gc.cex * gc.ps + 0.5).floor();
    pd.face_metrics(gc.fontface).str_width(bytes, size, pd.use_kern)
}

unsafe extern "C" fn ps_str_width_utf8(str_ptr: *const c_char, gc: *const RGeGcontext, dd: *mut DevDesc) -> c_double {
    // SAFETY: valid `dd`, `gc`, and NUL-terminated `str_ptr`.
    let (pd, gc, s) = unsafe {
        (pd_mut(dd), &*gc, if str_ptr.is_null() { "" } else { CStr::from_ptr(str_ptr).to_str().unwrap_or("") })
    };
    pd.check_family(gc);
    let sbcs = utf8_to_sbcs(s);
    let size = (gc.cex * gc.ps + 0.5).floor();
    pd.face_metrics(gc.fontface).str_width(&sbcs, size, pd.use_kern)
}

unsafe extern "C" fn ps_metric_info(
    c: c_int,
    gc: *const RGeGcontext,
    ascent: *mut c_double,
    descent: *mut c_double,
    width: *mut c_double,
    dd: *mut DevDesc,
) {
    // SAFETY: valid pointers.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    pd.check_family(gc);
    let size = (gc.cex * gc.ps + 0.5).floor();
    let (a, d, w) = pd.face_metrics(gc.fontface).metric_info(c, size);
    // SAFETY: valid out pointers.
    unsafe {
        *ascent = a;
        *descent = d;
        *width = w;
    }
}

fn ps_draw_text(pd: &mut PostScriptDesc, x: f64, y: f64, bytes: &[u8], rot: f64, hadj: f64, gc: &RGeGcontext) {
    pd.check_family(gc);
    if bytes.is_empty() || r_transparent(gc.col) {
        return;
    }
    let size = (gc.cex * gc.ps + 0.5).floor();
    pd.set_color(gc.col);
    pd.set_font(gc.fontface, size);
    let w_text = if hadj != 0.0 { pd.face_metrics(gc.fontface).str_width(bytes, size, pd.use_kern) } else { 0.0 };
    if let Some(w) = pd.out.as_mut() {
        let _ = writeln!(w, "gs {x:.2} {y:.2} translate");
        if rot != 0.0 {
            let _ = writeln!(w, "{rot:.2} rotate");
        }
        let _ = write!(w, "{:.2} 0 m ", -hadj * w_text);
        write_ps_string(w, bytes);
        let _ = writeln!(w, " show gr");
    }
}

unsafe extern "C" fn ps_text(
    x: c_double,
    y: c_double,
    str_ptr: *const c_char,
    rot: c_double,
    hadj: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid pointers.
    let (pd, gc, bytes) =
        unsafe { (pd_mut(dd), &*gc, if str_ptr.is_null() { &[][..] } else { CStr::from_ptr(str_ptr).to_bytes() }) };
    ps_draw_text(pd, x, y, bytes, rot, hadj, gc);
}

unsafe extern "C" fn ps_text_utf8(
    x: c_double,
    y: c_double,
    str_ptr: *const c_char,
    rot: c_double,
    hadj: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid pointers.
    let (pd, gc, s) = unsafe {
        (pd_mut(dd), &*gc, if str_ptr.is_null() { "" } else { CStr::from_ptr(str_ptr).to_str().unwrap_or("") })
    };
    let sbcs = utf8_to_sbcs(s);
    ps_draw_text(pd, x, y, &sbcs, rot, hadj, gc);
}

unsafe extern "C" fn ps_nil_1(_a: CSexp, _dd: *mut DevDesc) -> CSexp {
    // SAFETY: leaf return on isolate thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

unsafe extern "C" fn ps_nil_2(_a: CSexp, _b: CSexp, _dd: *mut DevDesc) -> CSexp {
    // SAFETY: leaf return on isolate thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

unsafe extern "C" fn ps_nil_group(_s: CSexp, _op: c_int, _d: CSexp, _dd: *mut DevDesc) -> CSexp {
    // SAFETY: leaf return on isolate thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

unsafe extern "C" fn ps_noop_rel(_r: CSexp, _dd: *mut DevDesc) {}
unsafe extern "C" fn ps_noop_use(_r: CSexp, _t: CSexp, _dd: *mut DevDesc) {}
unsafe extern "C" fn ps_noop_stroke(_p: CSexp, _gc: *const RGeGcontext, _dd: *mut DevDesc) {}
unsafe extern "C" fn ps_noop_fill(_p: CSexp, _r: c_int, _gc: *const RGeGcontext, _dd: *mut DevDesc) {}
unsafe extern "C" fn ps_capabilities(cap: CSexp) -> CSexp {
    cap
}

#[allow(clippy::too_many_arguments)]
fn ps_device_driver(
    cx: &mut Cx,
    dd: *mut DevDesc,
    file: &str,
    paper: &str,
    family_name: &str,
    custom_afms: Option<&[String; 5]>,
    encoding_name: &str,
    bg: &str,
    fg: &str,
    mut width: f64,
    mut height: f64,
    horizontal: bool,
    ps: f64,
    onefile: bool,
    pagecentre: bool,
    printit: bool,
    cmd: &str,
    title: &str,
    extra_fonts: &[String],
    colormodel_str: &str,
    use_kern: bool,
    fill_odd_even: bool,
) -> RResult<bool> {
    let cm = ColorModel::parse(colormodel_str)
        .ok_or_else(|| cx.error(&format!("invalid color model '{colormodel_str}'")))?;
    let def_paper = default_papersize(cx);
    let (pw, ph) = paper_size(paper, width, height, &def_paper, false)
        .ok_or_else(|| cx.error(&format!("invalid page type '{paper}' (postscript)")))?;
    if width <= 0.0 {
        width = if horizontal { ph - 0.5 } else { pw - 0.5 };
    }
    if height <= 0.0 {
        height = if horizontal { pw - 0.5 } else { ph - 0.5 };
    }
    let (xoff, yoff) = if pagecentre {
        if horizontal {
            ((pw - height) * 36.0, (ph - width) * 36.0)
        } else {
            ((pw - width) * 36.0, (ph - height) * 36.0)
        }
    } else {
        (0.0, 0.0)
    };

    if printit && cmd.is_empty() {
        return Err(cx.error("'postscript(print.it=TRUE)' used with an empty 'print' command"));
    }
    let bg_col = crate::graphics::colors_patterns::call_str2col_str(cx, bg)?;
    let fg_col = crate::graphics::colors_patterns::call_str2col_str(cx, fg)?;
    let enc: EncodingInfo = load_encoding(cx, encoding_name, "failed to load encoding file in postscript()")?;
    let fam: FontFamily = load_font_family(cx, family_name, custom_afms, &enc);

    let path_str = if file.starts_with('|') || file.is_empty() {
        file.to_owned()
    } else {
        let expanded = robigo_rt::connections::r_expand_file_name(cx, file.as_bytes())?;
        String::from_utf8_lossy(&expanded).into_owned()
    };

    let st = state(cx);
    let dev_id = st.alloc_device_id();
    st.register_font_in_use(dev_id, false, false, family_name);
    for ef in extra_fonts {
        st.register_font_in_use(dev_id, false, false, ef);
    }

    let mut included_families = Vec::with_capacity(1 + extra_fonts.len());
    included_families.push(family_name.to_owned());
    for ef in extra_fonts {
        included_families.push(ef.clone());
    }
    let startps = if ps < 6.0 || ps > 24.0 { 12.0 } else { ps.round() };
    let mut pd = Box::new(PostScriptDesc {
        dev_id,
        filename: path_str.clone(),
        current_file: String::new(),
        title: title.to_owned(),
        printit,
        command: cmd.to_owned(),
        onefile,
        horizontal,
        use_kern,
        fill_odd_even,
        colormodel: cm,
        width,
        height,
        xoff,
        yoff,
        bg: bg_col as i32,
        pageno: 0,
        col: -1,
        fill: -1,
        lwd: -1.0,
        lty: -2,
        lend: -1,
        ljoin: -1,
        lmitre: -1.0,
        fontface: -1,
        fontsize: -1.0,
        clipleft: 0.0,
        clipright: width * 72.0,
        clipbottom: 0.0,
        cliptop: height * 72.0,
        family: fam,
        included_families,
        out: None,
    });

    // Open the initial output destination immediately (for onefile=FALSE, page 1)
    // so invalid paths fail at device creation, matching GNU R.
    let initial_target =
        if onefile || path_str.starts_with('|') { path_str } else { format_page_filename(&path_str, 1) };
    if let Err(msg) = pd.open_sink(&initial_target) {
        st.release_device_fonts(dev_id);
        return Err(cx.error(&msg));
    }

    // SAFETY: `dd` was allocated by `create_dd_impl`.
    unsafe {
        (*dd).startps = startps;
        (*dd).startcol = fg_col as c_int;
        (*dd).startfill = bg_col as c_int;
        (*dd).startlty = 0;
        (*dd).startfont = 1;
        (*dd).startgamma = 1.0;

        (*dd).close = Some(ps_close);
        (*dd).clip = Some(ps_clip);
        (*dd).size = Some(ps_size);
        (*dd).new_page = Some(ps_new_page);
        (*dd).line = Some(ps_line);
        (*dd).text = Some(ps_text);
        (*dd).str_width = Some(ps_str_width);
        (*dd).rect = Some(ps_rect);
        (*dd).circle = Some(ps_circle);
        (*dd).polygon = Some(ps_polygon);
        (*dd).polyline = Some(ps_polyline);
        (*dd).path = Some(ps_path);
        (*dd).raster = Some(ps_raster);
        (*dd).metric_info = Some(ps_metric_info);
        (*dd).has_text_utf8 = 1;
        (*dd).text_utf8 = Some(ps_text_utf8);
        (*dd).str_width_utf8 = Some(ps_str_width_utf8);
        (*dd).use_rotated_text_in_contour = 1;

        (*dd).set_pattern = Some(ps_nil_1);
        (*dd).release_pattern = Some(ps_noop_rel);
        (*dd).set_clip_path = Some(ps_nil_2);
        (*dd).release_clip_path = Some(ps_noop_rel);
        (*dd).set_mask = Some(ps_nil_2);
        (*dd).release_mask = Some(ps_noop_rel);
        (*dd).define_group = Some(ps_nil_group);
        (*dd).use_group = Some(ps_noop_use);
        (*dd).release_group = Some(ps_noop_rel);
        (*dd).stroke = Some(ps_noop_stroke);
        (*dd).fill = Some(ps_noop_fill);
        (*dd).fill_stroke = Some(ps_noop_fill);
        (*dd).capabilities = Some(ps_capabilities);

        (*dd).left = 0.0;
        (*dd).right = width * 72.0;
        (*dd).bottom = 0.0;
        (*dd).top = height * 72.0;
        (*dd).clip_left = 0.0;
        (*dd).clip_right = width * 72.0;
        (*dd).clip_bottom = 0.0;
        (*dd).clip_top = height * 72.0;

        (*dd).x_char_offset = 0.4900;
        (*dd).y_char_offset = 0.3333;
        (*dd).y_line_bias = 0.2;
        (*dd).cra[0] = 0.9 * startps;
        (*dd).cra[1] = 1.2 * startps;
        (*dd).ipr[0] = 1.0 / 72.0;
        (*dd).ipr[1] = 1.0 / 72.0;

        (*dd).can_clip = 1;
        (*dd).can_h_adj = 2;
        (*dd).can_change_gamma = 0;
        (*dd).have_transparency = 1;
        (*dd).have_transparent_bg = 2;
        (*dd).have_raster = 3;
        (*dd).display_list_on = 0;
        (*dd).device_version = R_GE_GROUP;
        (*dd).device_specific = Box::into_raw(pd).cast::<c_void>();
    }
    Ok(true)
}

/// `.External(C_PostScript, ...)` (19 arguments).
// R: devPS.c:PostScript
pub(super) extern "C" fn postscript(args: CSexp) -> CSexp {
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
            let Some(file) = opt_string_arg(cx, next(&mut cur)) else {
                return Err(cx.error("invalid 'file' parameter in postscript"));
            };
            let paper = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "default".to_owned());
            let fam_s = next(&mut cur);
            let fam_r = Ref::from_sexp(fam_s, cx);
            let (family, custom_afms) = match fam_r.len().unwrap_or(0) {
                1 => (opt_string_arg(cx, fam_s).unwrap_or_else(|| "Helvetica".to_owned()), None),
                5 => {
                    let Some(v) = fam_r.as_vector::<robigo_rtcore::Char<'_>>() else {
                        return Err(cx.error("invalid 'family' parameter in postscript"));
                    };
                    let afms = [
                        String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
                        String::from_utf8_lossy(v.get(1).bytes()).into_owned(),
                        String::from_utf8_lossy(v.get(2).bytes()).into_owned(),
                        String::from_utf8_lossy(v.get(3).bytes()).into_owned(),
                        String::from_utf8_lossy(v.get(4).bytes()).into_owned(),
                    ];
                    ("User".to_owned(), Some(afms))
                }
                _ => return Err(cx.error("invalid 'family' parameter in postscript")),
            };
            let encoding = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "default".to_owned());
            let bg = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "transparent".to_owned());
            let fg = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "black".to_owned());
            let width = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let height = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let horiz_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            let horizontal = horiz_i != 0;
            let ps = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let onefile = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx)) != 0;
            let pagecentre = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx)) != 0;
            let printit = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx)) != 0;
            let cmd = opt_string_arg(cx, next(&mut cur)).unwrap_or_default();
            let title = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "R Graphics Output".to_owned());
            let extra_fonts = extract_fonts_arg(cx, next(&mut cur), "postscript")?;
            let colormodel = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "srgb".to_owned());
            let use_kern_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            let use_kern = use_kern_i != 0;
            let fill_oe_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            if fill_oe_i == NA_LOGICAL {
                return Err(cx.error("invalid value of 'fillOddEven'"));
            }
            let fill_odd_even = fill_oe_i != 0;

            check_device_available_impl(cx)?;
            let dev = create_dd_impl(cx)?;
            let res = ps_device_driver(
                cx,
                dev,
                &file,
                &paper,
                &family,
                custom_afms.as_ref(),
                &encoding,
                &bg,
                &fg,
                width,
                height,
                horizontal,
                ps,
                onefile,
                pagecentre,
                printit,
                &cmd,
                &title,
                &extra_fonts,
                &colormodel,
                use_kern,
                fill_odd_even,
            );
            match res {
                Ok(true) => {}
                Ok(false) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(cx.error("unable to start postscript() device"));
                }
                Err(e) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(e);
                }
            }
            let gdd = create_dev_desc_impl(cx, dev)?;
            add_device_impl(cx, gdd, "postscript".to_owned(), Some(file))?;
            Ok(cx.nil().sexp())
        })
    }
}
