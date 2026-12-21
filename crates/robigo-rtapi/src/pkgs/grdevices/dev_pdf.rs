//! PDF graphics device driver (`PDF`).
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
use flate2::Compression;
use flate2::write::ZlibEncoder;
use robigo_heap::NA_LOGICAL;
use robigo_rtcore::types::NILSXP;
use robigo_rtcore::{CSexp, Cx, RResult, Ref, Root, Sexp};
use std::ffi::{CStr, c_char, c_double, c_int, c_uint, c_void};
use std::io::Write;

const R_GE_GLYPHS: c_int = 16;
const CIRCLE_MAGIC: f64 = 0.552_284_749_830_793_3;

// R_ext/GraphicsEngine.h constants for patterns, masks, rules, compositing, capabilities
const R_GE_LINEAR_GRADIENT_PATTERN: c_int = 1;
const R_GE_RADIAL_GRADIENT_PATTERN: c_int = 2;
const R_GE_TILING_PATTERN: c_int = 3;
const R_GE_PATTERN_EXTEND_PAD: c_int = 1;
const R_GE_PATTERN_EXTEND_REPEAT: c_int = 2;
const R_GE_PATTERN_EXTEND_REFLECT: c_int = 3;
const R_GE_PATTERN_EXTEND_NONE: c_int = 4;
const R_GE_EVEN_ODD_RULE: c_int = 2;
const R_GE_ALPHA_MASK: c_int = 1;
const R_GE_LUMINANCE_MASK: c_int = 2;

const R_GE_CAP_PATTERNS: usize = 6;
const R_GE_CAP_CLIPPING_PATHS: usize = 7;
const R_GE_CAP_MASKS: usize = 8;
const R_GE_CAP_COMPOSITING: usize = 9;
const R_GE_CAP_TRANSFORMATIONS: usize = 10;
const R_GE_CAP_PATHS: usize = 11;
const R_GE_CAP_GLYPHS: usize = 12;

const PDF_COMPOSITING_OPS: [i32; 11] = [15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25];

fn pdf_blend_mode(op: c_int) -> Option<&'static str> {
    match op {
        15 => Some("Multiply"),
        16 => Some("Screen"),
        17 => Some("Overlay"),
        18 => Some("Darken"),
        19 => Some("Lighten"),
        20 => Some("ColorDodge"),
        21 => Some("ColorBurn"),
        22 => Some("HardLight"),
        23 => Some("SoftLight"),
        24 => Some("Difference"),
        25 => Some("Exclusion"),
        _ => None,
    }
}

struct RasterObj {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

enum PdfPatternDef {
    LinearGradient {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stops: Vec<f64>,
        colors: Vec<(f64, f64, f64)>,
        extend: bool,
    },
    RadialGradient {
        cx1: f64,
        cy1: f64,
        r1: f64,
        cx2: f64,
        cy2: f64,
        r2: f64,
        stops: Vec<f64>,
        colors: Vec<(f64, f64, f64)>,
        extend: bool,
    },
    Tiling {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        stream: Vec<u8>,
    },
}

struct PdfMaskDef {
    is_luminance: bool,
    stream: Vec<u8>,
}

struct PdfGroupDef {
    stream: Vec<u8>,
}

struct PdfClipPathDef {
    path_ops: Vec<u8>,
    even_odd: bool,
}

struct PdfPage {
    stream: Vec<u8>,
}

struct PdfDesc {
    dev_id: usize,
    /// `None` for `pdf(NULL)` (null/in-memory PDF device).
    filename: Option<String>,
    /// Pre-opened output sink for the current file/pipe so invalid paths fail at device creation.
    sink: Option<OutputSink>,
    title: String,
    author: String,
    major: i32,
    minor: i32,
    onefile: bool,
    compress: bool,
    timestamp: bool,
    producer: bool,
    use_kern: bool,
    fill_odd_even: bool,
    colormodel: ColorModel,
    width: f64,
    height: f64,
    pagewidth: f64,
    pageheight: f64,
    xoff: f64,
    yoff: f64,
    bg: i32,
    pageno: i32,
    /// Cached graphics state on current page
    col: i32,
    fill: i32,
    lwd: f64,
    lty: i32,
    lend: c_int,
    ljoin: c_int,
    lmitre: f64,
    fontface: i32,
    fontsize: f64,
    in_clip: bool,
    /// When true, drawing ops append only PDF path geometry (`m`/`l`/`c`/`re`/`h`)
    /// without painting (`S`/`f`/`B`), used for clip paths and `stroke`/`fill`/`fillStroke`.
    appending_path: bool,
    /// Distinct alpha values used (0..=255) for ExtGState `/ca` and `/CA`
    stroke_alphas: Vec<u8>,
    fill_alphas: Vec<u8>,
    /// Distinct PDF blend modes used in ExtGState (`/BM`)
    blend_modes: Vec<&'static str>,
    patterns: Vec<PdfPatternDef>,
    clip_paths: Vec<PdfClipPathDef>,
    masks: Vec<PdfMaskDef>,
    current_mask: Option<usize>,
    groups: Vec<PdfGroupDef>,
    rasters: Vec<RasterObj>,
    pages: Vec<PdfPage>,
    current_stream: Vec<u8>,
    family: FontFamily,
}

impl PdfDesc {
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

    fn ensure_stroke_alpha(&mut self, a: u8) -> usize {
        if let Some(pos) = self.stroke_alphas.iter().position(|&x| x == a) {
            pos + 1
        } else {
            self.stroke_alphas.push(a);
            self.stroke_alphas.len()
        }
    }

    fn ensure_fill_alpha(&mut self, a: u8) -> usize {
        if let Some(pos) = self.fill_alphas.iter().position(|&x| x == a) {
            pos + 1
        } else {
            self.fill_alphas.push(a);
            self.fill_alphas.len()
        }
    }

    fn ensure_blend_mode(&mut self, bm: &'static str) -> usize {
        if let Some(pos) = self.blend_modes.iter().position(|&x| x == bm) {
            pos + 1
        } else {
            self.blend_modes.push(bm);
            self.blend_modes.len()
        }
    }

    fn set_stroke_color(&mut self, color: i32) {
        if self.col == color {
            return;
        }
        self.col = color;
        let a = r_alpha(color);
        if a < 255 {
            let idx = self.ensure_stroke_alpha(a);
            let _ = writeln!(self.current_stream, "/GSs{idx} gs");
        } else if !self.stroke_alphas.is_empty() {
            let idx = self.ensure_stroke_alpha(255);
            let _ = writeln!(self.current_stream, "/GSs{idx} gs");
        }
        let r = ((color as u32) & 0xff) as f64 / 255.0;
        let g = (((color as u32) >> 8) & 0xff) as f64 / 255.0;
        let b = (((color as u32) >> 16) & 0xff) as f64 / 255.0;
        match self.colormodel {
            ColorModel::Gray => {
                let _ = writeln!(self.current_stream, "{:.4} G", rgb_to_gray(r, g, b));
            }
            ColorModel::Cmyk => {
                let (c, m, y, k) = rgb_to_cmyk(r, g, b);
                let _ = writeln!(self.current_stream, "{c:.4} {m:.4} {y:.4} {k:.4} K");
            }
            ColorModel::SRgb | ColorModel::Rgb => {
                let _ = writeln!(self.current_stream, "{r:.4} {g:.4} {b:.4} RG");
            }
        }
    }

    fn set_fill_color(&mut self, color: i32) {
        if self.fill == color {
            return;
        }
        self.fill = color;
        let a = r_alpha(color);
        if a < 255 {
            let idx = self.ensure_fill_alpha(a);
            let _ = writeln!(self.current_stream, "/GSf{idx} gs");
        } else if !self.fill_alphas.is_empty() {
            let idx = self.ensure_fill_alpha(255);
            let _ = writeln!(self.current_stream, "/GSf{idx} gs");
        }
        let r = ((color as u32) & 0xff) as f64 / 255.0;
        let g = (((color as u32) >> 8) & 0xff) as f64 / 255.0;
        let b = (((color as u32) >> 16) & 0xff) as f64 / 255.0;
        match self.colormodel {
            ColorModel::Gray => {
                let _ = writeln!(self.current_stream, "{:.4} g", rgb_to_gray(r, g, b));
            }
            ColorModel::Cmyk => {
                let (c, m, y, k) = rgb_to_cmyk(r, g, b);
                let _ = writeln!(self.current_stream, "{c:.4} {m:.4} {y:.4} {k:.4} k");
            }
            ColorModel::SRgb | ColorModel::Rgb => {
                let _ = writeln!(self.current_stream, "{r:.4} {g:.4} {b:.4} rg");
            }
        }
    }

    /// Apply pattern fill if `gc.pattern_fill` is an integer pattern reference; returns true if set.
    /// Called from leaf `DevDesc` callbacks where no `Cx` is active.
    fn apply_pattern_or_fill(&mut self, gc: &RGeGcontext) -> bool {
        let pat_idx = if !gc.pattern_fill.is_null() {
            // SAFETY: check whether `pattern_fill` is an INTSXP holding a pattern index.
            unsafe {
                robigo_rtcore::enter_leaf(|cx| {
                    if gc.pattern_fill == cx.nil().sexp() {
                        return None;
                    }
                    Ref::from_sexp(gc.pattern_fill, cx).as_vector::<i32>().filter(|v| !v.is_empty()).map(|v| v.get(0))
                })
            }
        } else {
            None
        };
        self.apply_pattern_or_fill_idx(pat_idx, gc)
    }

    /// Apply pattern fill when the caller already holds an active `Cx`
    /// (e.g. `pdf_fill`, `pdf_fill_stroke` inside `run_native`).
    fn apply_pattern_or_fill_cx(&mut self, cx: &Cx, gc: &RGeGcontext) -> bool {
        let pat_idx = if !gc.pattern_fill.is_null() && gc.pattern_fill != cx.nil().sexp() {
            // SAFETY: `gc.pattern_fill` is a live SEXP from the active isolate.
            unsafe { Ref::from_sexp(gc.pattern_fill, cx) }
                .as_vector::<i32>()
                .filter(|v| !v.is_empty())
                .map(|v| v.get(0))
        } else {
            None
        };
        self.apply_pattern_or_fill_idx(pat_idx, gc)
    }

    fn apply_pattern_or_fill_idx(&mut self, pat_idx: Option<i32>, gc: &RGeGcontext) -> bool {
        if let Some(idx) = pat_idx
            && idx >= 0
            && (idx as usize) < self.patterns.len()
        {
            self.fill = -1;
            let _ = writeln!(self.current_stream, "/Pattern cs /Pat{} scn", idx + 1);
            return true;
        }
        if !r_transparent(gc.fill) {
            self.set_fill_color(gc.fill);
            return true;
        }
        false
    }

    fn apply_active_mask(&mut self) {
        if let Some(idx) = self.current_mask {
            let _ = writeln!(self.current_stream, "/GSm{} gs", idx + 1);
        }
    }

    fn set_line_style(&mut self, gc: &RGeGcontext) {
        let lwd = gc.lwd * 0.75;
        if (self.lwd - lwd).abs() > 1e-6 {
            self.lwd = lwd;
            let _ = writeln!(self.current_stream, "{lwd:.2} w");
        }
        if self.lty != gc.lty {
            self.lty = gc.lty;
            if gc.lty <= 0 {
                let _ = writeln!(self.current_stream, "[] 0 d");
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
                let _ = writeln!(self.current_stream, "[ {} ] 0 d", parts.join(" "));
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
            let _ = writeln!(self.current_stream, "{cap} J");
        }
        if self.ljoin != gc.ljoin {
            self.ljoin = gc.ljoin;
            let join = match gc.ljoin {
                GE_ROUND_JOIN => 1,
                GE_MITRE_JOIN => 0,
                GE_BEVEL_JOIN => 2,
                _ => 1,
            };
            let _ = writeln!(self.current_stream, "{join} j");
        }
        if (self.lmitre - gc.lmitre).abs() > 1e-6 && gc.lmitre >= 1.0 {
            self.lmitre = gc.lmitre;
            let _ = writeln!(self.current_stream, "{:.2} M", gc.lmitre);
        }
    }

    fn finish_current_page(&mut self) -> Result<(), String> {
        if self.pageno == 0 {
            return Ok(());
        }
        if self.in_clip {
            let _ = writeln!(self.current_stream, "Q");
            self.in_clip = false;
        }
        let _ = writeln!(self.current_stream, "Q");
        let stream = std::mem::take(&mut self.current_stream);
        self.pages.push(PdfPage { stream });
        if !self.onefile {
            if let Some(sink) = self.sink.take() {
                self.write_pdf_to_sink(sink)?;
            } else if let Some(ref tmpl) = self.filename.clone() {
                let target = if tmpl.starts_with('|') { tmpl.clone() } else { format_page_filename(tmpl, self.pageno) };
                let sink = OutputSink::open(&target)?;
                self.write_pdf_to_sink(sink)?;
            }
            self.pages.clear();
            self.rasters.clear();
            self.patterns.clear();
            self.masks.clear();
            self.groups.clear();
            self.current_mask = None;
        }
        Ok(())
    }

    fn face_metrics(&self, face: i32) -> &super::afm::FontMetrics {
        let idx = if (1..=5).contains(&face) { (face - 1) as usize } else { 0 };
        &self.family.faces[idx]
    }

    fn write_pdf_to_sink(&self, mut w: OutputSink) -> Result<(), String> {
        let mut offsets: Vec<usize> = Vec::new();
        let mut pos: usize = 0;

        let write_bytes = |w: &mut OutputSink, pos: &mut usize, data: &[u8]| -> Result<(), String> {
            w.write_all(data).map_err(|e| format!("PDF write failed: {}", robigo_rtcore::clib::strerror(&e)))?;
            *pos += data.len();
            Ok(())
        };

        let header = format!("%PDF-{}.{}\n", self.major, self.minor);
        write_bytes(&mut w, &mut pos, header.as_bytes())?;
        write_bytes(&mut w, &mut pos, b"%\xe2\xe3\xcf\xd3\n")?;

        // Object numbering:
        // 1: Catalog
        // 2: Info
        // 3: Pages
        // 4: Resources
        // 5..=9: Fonts F1..F5
        // next: ExtGState objects (stroke_alphas, fill_alphas, blend_modes, masks)
        // next: Mask Form XObjects
        // next: Group Form XObjects
        // next: Pattern / Shading / Function objects
        // next: Raster XObjects (and SMasks)
        // next: Page + Contents pairs
        let n_fonts = 5usize;
        let first_font_obj = 5usize;
        let first_gs_obj = first_font_obj + n_fonts;
        let n_stroke_gs = self.stroke_alphas.len();
        let n_fill_gs = self.fill_alphas.len();
        let n_bm_gs = self.blend_modes.len();
        let first_mask_gs_obj = first_gs_obj + n_stroke_gs + n_fill_gs + n_bm_gs;
        let n_masks = self.masks.len();
        let first_mask_form_obj = first_mask_gs_obj + n_masks;
        let first_group_obj = first_mask_form_obj + n_masks;
        let n_groups = self.groups.len();
        let mut next_id = first_group_obj + n_groups;

        // Pattern object IDs: gradients take 3 objs (Function, Shading, Pattern); tiling takes 1 obj (Pattern)
        let mut pattern_ids: Vec<(usize, Option<(usize, usize)>)> = Vec::with_capacity(self.patterns.len());
        for pat in &self.patterns {
            match pat {
                PdfPatternDef::LinearGradient { .. } | PdfPatternDef::RadialGradient { .. } => {
                    let fn_id = next_id;
                    let sh_id = next_id + 1;
                    let pat_id = next_id + 2;
                    next_id += 3;
                    pattern_ids.push((pat_id, Some((fn_id, sh_id))));
                }
                PdfPatternDef::Tiling { .. } => {
                    let pat_id = next_id;
                    next_id += 1;
                    pattern_ids.push((pat_id, None));
                }
            }
        }

        let mut raster_ids: Vec<(usize, Option<usize>)> = Vec::with_capacity(self.rasters.len());
        for r in &self.rasters {
            let img_id = next_id;
            next_id += 1;
            let mask_id = if r.alpha.is_some() {
                let m = next_id;
                next_id += 1;
                Some(m)
            } else {
                None
            };
            raster_ids.push((img_id, mask_id));
        }

        let mut page_obj_ids = Vec::with_capacity(self.pages.len());
        for _ in 0..self.pages.len() {
            page_obj_ids.push(next_id);
            next_id += 2;
        }

        // Obj 1: Catalog
        offsets.push(pos);
        write_bytes(&mut w, &mut pos, b"1 0 obj\n<< /Type /Catalog /Pages 3 0 R >>\nendobj\n")?;

        // Obj 2: Info
        offsets.push(pos);
        let mut info = String::from("2 0 obj\n<< ");
        info.push_str(&format!("/Title ({}) ", escape_pdf_str(&self.title)));
        if self.producer {
            info.push_str("/Producer (R 4.6.2) /Creator (R) ");
        }
        if !self.author.is_empty() {
            info.push_str(&format!("/Author ({}) ", escape_pdf_str(&self.author)));
        }
        if self.timestamp {
            info.push_str("/CreationDate (D:20260101000000) /ModDate (D:20260101000000) ");
        }
        info.push_str(">>\nendobj\n");
        write_bytes(&mut w, &mut pos, info.as_bytes())?;

        // Obj 3: Pages (R: devPS.c:7238, 7911 — paperwidth/paperheight truncated to whole points)
        offsets.push(pos);
        let pw_pt = (self.pagewidth * 72.0) as i32;
        let ph_pt = (self.pageheight * 72.0) as i32;
        let kids: Vec<String> = page_obj_ids.iter().map(|id| format!("{id} 0 R")).collect();
        let pages_obj = format!(
            "3 0 obj\n<< /Type /Pages /Kids [ {} ] /Count {} /MediaBox [0 0 {pw_pt} {ph_pt}] >>\nendobj\n",
            kids.join(" "),
            self.pages.len(),
        );
        write_bytes(&mut w, &mut pos, pages_obj.as_bytes())?;

        // Obj 4: Resources
        offsets.push(pos);
        let mut res = String::from("4 0 obj\n<< /ProcSet [/PDF /Text /ImageC]\n  /Font << ");
        for i in 0..n_fonts {
            res.push_str(&format!("/F{} {} 0 R ", i + 1, first_font_obj + i));
        }
        res.push_str(">>\n");
        if n_stroke_gs + n_fill_gs + n_bm_gs + n_masks > 0 {
            res.push_str("  /ExtGState << ");
            for i in 0..n_stroke_gs {
                res.push_str(&format!("/GSs{} {} 0 R ", i + 1, first_gs_obj + i));
            }
            for i in 0..n_fill_gs {
                res.push_str(&format!("/GSf{} {} 0 R ", i + 1, first_gs_obj + n_stroke_gs + i));
            }
            for i in 0..n_bm_gs {
                res.push_str(&format!("/GSbm{} {} 0 R ", i + 1, first_gs_obj + n_stroke_gs + n_fill_gs + i));
            }
            for i in 0..n_masks {
                res.push_str(&format!("/GSm{} {} 0 R ", i + 1, first_mask_gs_obj + i));
            }
            res.push_str(">>\n");
        }
        if !pattern_ids.is_empty() {
            res.push_str("  /Pattern << ");
            for (i, &(pat_id, _)) in pattern_ids.iter().enumerate() {
                res.push_str(&format!("/Pat{} {pat_id} 0 R ", i + 1));
            }
            res.push_str(">>\n");
        }
        if !raster_ids.is_empty() || n_groups > 0 {
            res.push_str("  /XObject << ");
            for (i, (img_id, _)) in raster_ids.iter().enumerate() {
                res.push_str(&format!("/Im{} {} 0 R ", i + 1, img_id));
            }
            for i in 0..n_groups {
                res.push_str(&format!("/Grp{} {} 0 R ", i + 1, first_group_obj + i));
            }
            res.push_str(">>\n");
        }
        res.push_str(">>\nendobj\n");
        write_bytes(&mut w, &mut pos, res.as_bytes())?;

        // Obj 5..=9: Fonts
        for (i, face) in self.family.faces.iter().enumerate() {
            offsets.push(pos);
            let enc_part = if i == 4 { "" } else { " /Encoding /WinAnsiEncoding" };
            let fobj = format!(
                "{} 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /{}{} >>\nendobj\n",
                first_font_obj + i,
                face.font_name,
                enc_part
            );
            write_bytes(&mut w, &mut pos, fobj.as_bytes())?;
        }

        // ExtGState objects: stroke alphas, fill alphas, blend modes, soft masks
        for (i, &a) in self.stroke_alphas.iter().enumerate() {
            offsets.push(pos);
            let gobj =
                format!("{} 0 obj\n<< /Type /ExtGState /CA {:.4} >>\nendobj\n", first_gs_obj + i, (a as f64) / 255.0);
            write_bytes(&mut w, &mut pos, gobj.as_bytes())?;
        }
        for (i, &a) in self.fill_alphas.iter().enumerate() {
            offsets.push(pos);
            let gobj = format!(
                "{} 0 obj\n<< /Type /ExtGState /ca {:.4} >>\nendobj\n",
                first_gs_obj + n_stroke_gs + i,
                (a as f64) / 255.0
            );
            write_bytes(&mut w, &mut pos, gobj.as_bytes())?;
        }
        for (i, &bm) in self.blend_modes.iter().enumerate() {
            offsets.push(pos);
            let gobj = format!(
                "{} 0 obj\n<< /Type /ExtGState /BM /{bm} >>\nendobj\n",
                first_gs_obj + n_stroke_gs + n_fill_gs + i,
            );
            write_bytes(&mut w, &mut pos, gobj.as_bytes())?;
        }
        for (i, mask) in self.masks.iter().enumerate() {
            offsets.push(pos);
            let subtype = if mask.is_luminance { "Luminosity" } else { "Alpha" };
            let mobj = format!(
                "{} 0 obj\n<< /Type /ExtGState /SMask << /Type /Mask /S /{subtype} /G {} 0 R >> >>\nendobj\n",
                first_mask_gs_obj + i,
                first_mask_form_obj + i,
            );
            write_bytes(&mut w, &mut pos, mobj.as_bytes())?;
        }

        // Mask Form XObjects
        let bbox = format!("[0 0 {pw_pt} {ph_pt}]");
        for (i, mask) in self.masks.iter().enumerate() {
            offsets.push(pos);
            let (data, filt) = self.maybe_compress(&mask.stream);
            let hdr = format!(
                "{} 0 obj\n<< /Type /XObject /Subtype /Form /BBox {bbox} /Group << /Type /Group /S /Transparency /CS /DeviceRGB >> /Resources 4 0 R{filt} /Length {} >>\nstream\n",
                first_mask_form_obj + i,
                data.len()
            );
            write_bytes(&mut w, &mut pos, hdr.as_bytes())?;
            write_bytes(&mut w, &mut pos, &data)?;
            write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;
        }

        // Group Form XObjects
        for (i, grp) in self.groups.iter().enumerate() {
            offsets.push(pos);
            let (data, filt) = self.maybe_compress(&grp.stream);
            let hdr = format!(
                "{} 0 obj\n<< /Type /XObject /Subtype /Form /BBox {bbox} /Group << /Type /Group /S /Transparency /CS /DeviceRGB >> /Resources 4 0 R{filt} /Length {} >>\nstream\n",
                first_group_obj + i,
                data.len()
            );
            write_bytes(&mut w, &mut pos, hdr.as_bytes())?;
            write_bytes(&mut w, &mut pos, &data)?;
            write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;
        }

        // Pattern / Shading / Function objects
        for (pat, &(pat_id, grad_ids)) in self.patterns.iter().zip(pattern_ids.iter()) {
            match pat {
                PdfPatternDef::LinearGradient { x1, y1, x2, y2, stops, colors, extend } => {
                    let (fn_id, sh_id) = grad_ids.unwrap();
                    let (c0, c1) = gradient_endpoints(colors);
                    let _ = stops;
                    offsets.push(pos);
                    let fobj = format!(
                        "{fn_id} 0 obj\n<< /FunctionType 2 /Domain [0 1] /C0 [{:.4} {:.4} {:.4}] /C1 [{:.4} {:.4} {:.4}] /N 1 >>\nendobj\n",
                        c0.0, c0.1, c0.2, c1.0, c1.1, c1.2
                    );
                    write_bytes(&mut w, &mut pos, fobj.as_bytes())?;
                    offsets.push(pos);
                    let ext = if *extend { "true true" } else { "false false" };
                    let shobj = format!(
                        "{sh_id} 0 obj\n<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [{x1:.2} {y1:.2} {x2:.2} {y2:.2}] /Extend [{ext}] /Function {fn_id} 0 R >>\nendobj\n"
                    );
                    write_bytes(&mut w, &mut pos, shobj.as_bytes())?;
                    offsets.push(pos);
                    let pobj =
                        format!("{pat_id} 0 obj\n<< /Type /Pattern /PatternType 2 /Shading {sh_id} 0 R >>\nendobj\n");
                    write_bytes(&mut w, &mut pos, pobj.as_bytes())?;
                }
                PdfPatternDef::RadialGradient { cx1, cy1, r1, cx2, cy2, r2, stops, colors, extend } => {
                    let (fn_id, sh_id) = grad_ids.unwrap();
                    let (c0, c1) = gradient_endpoints(colors);
                    let _ = stops;
                    offsets.push(pos);
                    let fobj = format!(
                        "{fn_id} 0 obj\n<< /FunctionType 2 /Domain [0 1] /C0 [{:.4} {:.4} {:.4}] /C1 [{:.4} {:.4} {:.4}] /N 1 >>\nendobj\n",
                        c0.0, c0.1, c0.2, c1.0, c1.1, c1.2
                    );
                    write_bytes(&mut w, &mut pos, fobj.as_bytes())?;
                    offsets.push(pos);
                    let ext = if *extend { "true true" } else { "false false" };
                    let shobj = format!(
                        "{sh_id} 0 obj\n<< /ShadingType 3 /ColorSpace /DeviceRGB /Coords [{cx1:.2} {cy1:.2} {r1:.2} {cx2:.2} {cy2:.2} {r2:.2}] /Extend [{ext}] /Function {fn_id} 0 R >>\nendobj\n"
                    );
                    write_bytes(&mut w, &mut pos, shobj.as_bytes())?;
                    offsets.push(pos);
                    let pobj =
                        format!("{pat_id} 0 obj\n<< /Type /Pattern /PatternType 2 /Shading {sh_id} 0 R >>\nendobj\n");
                    write_bytes(&mut w, &mut pos, pobj.as_bytes())?;
                }
                PdfPatternDef::Tiling { x, y, width, height, stream } => {
                    offsets.push(pos);
                    let (data, filt) = self.maybe_compress(stream);
                    let w_step = width.abs().max(1.0);
                    let h_step = height.abs().max(1.0);
                    let hdr = format!(
                        "{pat_id} 0 obj\n<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [{x:.2} {y:.2} {:.2} {:.2}] /XStep {w_step:.2} /YStep {h_step:.2} /Resources 4 0 R{filt} /Length {} >>\nstream\n",
                        x + w_step,
                        y + h_step,
                        data.len()
                    );
                    write_bytes(&mut w, &mut pos, hdr.as_bytes())?;
                    write_bytes(&mut w, &mut pos, &data)?;
                    write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;
                }
            }
        }

        // Raster XObjects
        for (r, &(img_id, mask_id)) in self.rasters.iter().zip(raster_ids.iter()) {
            offsets.push(pos);
            let (data, filt) = self.maybe_compress(&r.rgb);
            let smask = mask_id.map(|m| format!(" /SMask {m} 0 R")).unwrap_or_default();
            let hdr = format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8{smask}{filt} /Length {} >>\nstream\n",
                r.w,
                r.h,
                data.len()
            );
            write_bytes(&mut w, &mut pos, hdr.as_bytes())?;
            write_bytes(&mut w, &mut pos, &data)?;
            write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;

            if let (Some(m_id), Some(alpha)) = (mask_id, &r.alpha) {
                offsets.push(pos);
                let (adata, afilt) = self.maybe_compress(alpha);
                let mhdr = format!(
                    "{m_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8{afilt} /Length {} >>\nstream\n",
                    r.w,
                    r.h,
                    adata.len()
                );
                write_bytes(&mut w, &mut pos, mhdr.as_bytes())?;
                write_bytes(&mut w, &mut pos, &adata)?;
                write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;
            }
        }

        // Page + Contents objects
        for (page, &pid) in self.pages.iter().zip(page_obj_ids.iter()) {
            let cid = pid + 1;
            offsets.push(pos);
            let pobj =
                format!("{pid} 0 obj\n<< /Type /Page /Parent 3 0 R /Contents {cid} 0 R /Resources 4 0 R >>\nendobj\n");
            write_bytes(&mut w, &mut pos, pobj.as_bytes())?;

            offsets.push(pos);
            let (data, filt) = self.maybe_compress(&page.stream);
            let chdr = format!("{cid} 0 obj\n<<{filt} /Length {} >>\nstream\n", data.len());
            write_bytes(&mut w, &mut pos, chdr.as_bytes())?;
            write_bytes(&mut w, &mut pos, &data)?;
            write_bytes(&mut w, &mut pos, b"\nendstream\nendobj\n")?;
        }

        // Cross-reference table
        let xref_pos = pos;
        let n_objs = offsets.len() + 1;
        write_bytes(&mut w, &mut pos, format!("xref\n0 {n_objs}\n0000000000 65535 f \n").as_bytes())?;
        for off in &offsets {
            write_bytes(&mut w, &mut pos, format!("{off:010} 00000 n \n").as_bytes())?;
        }
        let trailer = format!("trailer\n<< /Size {n_objs} /Root 1 0 R /Info 2 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n");
        write_bytes(&mut w, &mut pos, trailer.as_bytes())?;
        w.flush_and_close().map_err(|e| format!("PDF flush failed: {}", robigo_rtcore::clib::strerror(&e)))
    }

    fn maybe_compress(&self, raw: &[u8]) -> (Vec<u8>, &'static str) {
        if self.compress {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            if enc.write_all(raw).is_ok()
                && let Ok(z) = enc.finish()
            {
                return (z, " /Filter /FlateDecode");
            }
        }
        (raw.to_vec(), "")
    }
}

fn gradient_endpoints(colors: &[(f64, f64, f64)]) -> ((f64, f64, f64), (f64, f64, f64)) {
    let first = colors.first().copied().unwrap_or((0.0, 0.0, 0.0));
    let last = colors.last().copied().unwrap_or(first);
    (first, last)
}

fn escape_pdf_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn write_pdf_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'(');
    for &b in bytes {
        match b {
            b'(' | b')' | b'\\' => {
                out.push(b'\\');
                out.push(b);
            }
            32..=126 => out.push(b),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out.push(b')');
}

/// Evaluate an R zero-argument callback function (such as a clip path, mask,
/// tiling pattern, or group drawing closure) while capturing the emitted PDF stream.
fn eval_pdf_callback(cx: &mut Cx, dd: *mut DevDesc, fun: Root<'_>, append_only: bool) -> RResult<Vec<u8>> {
    // SAFETY: `dd` is live on this isolate's thread.
    let (saved_stream, saved_append) = unsafe {
        let pd = pd_mut(dd);
        let prev_append = pd.appending_path;
        pd.appending_path = append_only;
        (std::mem::take(&mut pd.current_stream), prev_append)
    };
    let res = cx.scope(|cx, s| {
        let call_o = s.out(cx);
        let call_r = call_o.root();
        cx.build(call_o, |cx| cx.lang1(fun.bind(cx)))?;
        let env = s.root(cx, cx.base_env());
        let out = s.out(cx);
        robigo_rt::eval(cx, call_r, env, out)
    });
    // SAFETY: `dd` is still live; always restore stream and `appending_path` even on error.
    let captured = unsafe {
        let pd = pd_mut(dd);
        pd.appending_path = saved_append;
        std::mem::replace(&mut pd.current_stream, saved_stream)
    };
    res?;
    Ok(captured)
}

unsafe fn pd_mut<'a>(dd: *mut DevDesc) -> &'a mut PdfDesc {
    // SAFETY: `device_specific` was created by `Box::into_raw` in `pdf_device_driver`.
    unsafe { &mut *((*dd).device_specific.cast::<PdfDesc>()) }
}

unsafe extern "C" fn pdf_size(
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

unsafe extern "C" fn pdf_clip(x0: c_double, x1: c_double, y0: c_double, y1: c_double, dd: *mut DevDesc) {
    // SAFETY: valid `dd`.
    let pd = unsafe { pd_mut(dd) };
    if pd.appending_path {
        return;
    }
    if pd.in_clip {
        let _ = writeln!(pd.current_stream, "Q");
    }
    let _ = writeln!(
        pd.current_stream,
        "q {:.2} {:.2} {:.2} {:.2} re W n",
        x0.min(x1),
        y0.min(y1),
        (x1 - x0).abs(),
        (y1 - y0).abs()
    );
    pd.in_clip = true;
    pd.invalidate();
}

unsafe extern "C" fn pdf_new_page(gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    if pd.pageno > 0
        && let Err(msg) = pd.finish_current_page()
    {
        // SAFETY: called on isolate's thread.
        unsafe {
            run_native(|cx| Err::<(), _>(cx.error(&msg)));
        }
    }
    pd.pageno += 1;
    pd.in_clip = false;
    pd.invalidate();
    let _ = writeln!(pd.current_stream, "q");
    if pd.xoff != 0.0 || pd.yoff != 0.0 {
        let _ = writeln!(pd.current_stream, "1 0 0 1 {:.2} {:.2} cm", pd.xoff, pd.yoff);
    }
    let bg = if !r_transparent(gc.fill) { gc.fill } else { pd.bg };
    if !r_transparent(bg) {
        pd.set_fill_color(bg);
        let _ = writeln!(pd.current_stream, "0 0 {:.2} {:.2} re f", pd.width * 72.0, pd.height * 72.0);
    }
}

unsafe extern "C" fn pdf_close(dd: *mut DevDesc) {
    // SAFETY: `device_specific` was created by `Box::into_raw`.
    unsafe {
        if !(*dd).device_specific.is_null() {
            let mut pd = Box::from_raw((*dd).device_specific.cast::<PdfDesc>());
            (*dd).device_specific = std::ptr::null_mut();
            let dev_id = pd.dev_id;
            let mut err_msg: Option<String> = None;
            if pd.pageno > 0
                && let Err(m) = pd.finish_current_page()
            {
                err_msg = Some(m);
            }
            if pd.onefile {
                if let Some(sink) = pd.sink.take() {
                    if let Err(m) = pd.write_pdf_to_sink(sink) {
                        err_msg = Some(m);
                    }
                } else if let Some(ref path) = pd.filename {
                    match OutputSink::open(path).and_then(|s| pd.write_pdf_to_sink(s)) {
                        Ok(()) => {}
                        Err(m) => err_msg = Some(m),
                    }
                }
            }
            robigo_rtcore::enter_leaf(|cx| {
                state(cx).release_device_fonts(dev_id);
            });
            if let Some(msg) = err_msg {
                run_native(|cx| {
                    cx.warning(&msg)?;
                    Ok(())
                });
            }
        }
    }
}

unsafe extern "C" fn pdf_line(
    x1: c_double,
    y1: c_double,
    x2: c_double,
    y2: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    if pd.appending_path {
        let _ = writeln!(pd.current_stream, "{x1:.2} {y1:.2} m {x2:.2} {y2:.2} l");
        return;
    }
    if r_transparent(gc.col) || gc.lty == LTY_BLANK {
        return;
    }
    pd.set_stroke_color(gc.col);
    pd.set_line_style(gc);
    pd.apply_active_mask();
    let _ = writeln!(pd.current_stream, "{x1:.2} {y1:.2} m {x2:.2} {y2:.2} l S");
}

unsafe extern "C" fn pdf_polyline(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 1 {
        return;
    }
    // SAFETY: valid pointers and slices of length `n`.
    let (pd, gc, xs, ys) = unsafe {
        (pd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    if pd.appending_path {
        let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[0], ys[0]);
        for i in 1..(n as usize) {
            let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[i], ys[i]);
        }
        return;
    }
    if r_transparent(gc.col) || gc.lty == LTY_BLANK {
        return;
    }
    pd.set_stroke_color(gc.col);
    pd.set_line_style(gc);
    pd.apply_active_mask();
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[0], ys[0]);
    for i in 1..(n as usize) {
        let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[i], ys[i]);
    }
    let _ = writeln!(pd.current_stream, "S");
}

unsafe extern "C" fn pdf_polygon(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if n <= 0 {
        return;
    }
    // SAFETY: valid pointers and slices of length `n`.
    let (pd, gc, xs, ys) = unsafe {
        (pd_mut(dd), &*gc, std::slice::from_raw_parts(x, n as usize), std::slice::from_raw_parts(y, n as usize))
    };
    if pd.appending_path {
        let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[0], ys[0]);
        for i in 1..(n as usize) {
            let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[i], ys[i]);
        }
        let _ = writeln!(pd.current_stream, "h");
        return;
    }
    let do_fill = pd.apply_pattern_or_fill(gc);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    if do_stroke {
        pd.set_stroke_color(gc.col);
        pd.set_line_style(gc);
    }
    pd.apply_active_mask();
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[0], ys[0]);
    for i in 1..(n as usize) {
        let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[i], ys[i]);
    }
    let op = match (do_fill, do_stroke, pd.fill_odd_even) {
        (true, true, true) => "b*",
        (true, true, false) => "b",
        (true, false, true) => "h f*",
        (true, false, false) => "h f",
        (false, true, _) => "s",
        (false, false, _) => "n",
    };
    let _ = writeln!(pd.current_stream, "{op}");
}

unsafe extern "C" fn pdf_path(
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
    // SAFETY: valid coordinate arrays.
    let (xs, ys) = unsafe { (std::slice::from_raw_parts(x, total), std::slice::from_raw_parts(y, total)) };
    if pd.appending_path {
        let mut idx = 0usize;
        for &c in counts {
            let cnt = c.max(0) as usize;
            if cnt > 0 {
                let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[idx], ys[idx]);
                for k in 1..cnt {
                    let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[idx + k], ys[idx + k]);
                }
                let _ = writeln!(pd.current_stream, "h");
                idx += cnt;
            }
        }
        return;
    }
    let do_fill = pd.apply_pattern_or_fill(gc);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    if do_stroke {
        pd.set_stroke_color(gc.col);
        pd.set_line_style(gc);
    }
    pd.apply_active_mask();
    let mut idx = 0usize;
    for &c in counts {
        let cnt = c.max(0) as usize;
        if cnt > 0 {
            let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", xs[idx], ys[idx]);
            for k in 1..cnt {
                let _ = writeln!(pd.current_stream, "{:.2} {:.2} l", xs[idx + k], ys[idx + k]);
            }
            let _ = writeln!(pd.current_stream, "h");
            idx += cnt;
        }
    }
    let op = match (do_fill, do_stroke, winding != 0) {
        (true, true, true) => "B",
        (true, true, false) => "B*",
        (true, false, true) => "f",
        (true, false, false) => "f*",
        (false, true, _) => "S",
        (false, false, _) => "n",
    };
    let _ = writeln!(pd.current_stream, "{op}");
}

unsafe extern "C" fn pdf_rect(
    x0: c_double,
    y0: c_double,
    x1: c_double,
    y1: c_double,
    gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    if pd.appending_path {
        let _ = writeln!(pd.current_stream, "{x0:.2} {y0:.2} {:.2} {:.2} re", x1 - x0, y1 - y0);
        return;
    }
    let do_fill = pd.apply_pattern_or_fill(gc);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    if do_stroke {
        pd.set_stroke_color(gc.col);
        pd.set_line_style(gc);
    }
    pd.apply_active_mask();
    let op = match (do_fill, do_stroke) {
        (true, true) => "B",
        (true, false) => "f",
        (false, true) => "S",
        (false, false) => "n",
    };
    let _ = writeln!(pd.current_stream, "{x0:.2} {y0:.2} {:.2} {:.2} re {op}", x1 - x0, y1 - y0);
}

unsafe extern "C" fn pdf_circle(x: c_double, y: c_double, r: c_double, gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: valid `dd` and `gc`.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    let c = r * CIRCLE_MAGIC;
    if pd.appending_path {
        let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", x + r, y);
        let _ =
            writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x + r, y + c, x + c, y + r, x, y + r);
        let _ =
            writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x - c, y + r, x - r, y + c, x - r, y);
        let _ =
            writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x - r, y - c, x - c, y - r, x, y - r);
        let _ = writeln!(
            pd.current_stream,
            "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c h",
            x + c,
            y - r,
            x + r,
            y - c,
            x + r,
            y
        );
        return;
    }
    let do_fill = pd.apply_pattern_or_fill(gc);
    let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
    if !do_fill && !do_stroke {
        return;
    }
    if do_stroke {
        pd.set_stroke_color(gc.col);
        pd.set_line_style(gc);
    }
    pd.apply_active_mask();
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} m", x + r, y);
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x + r, y + c, x + c, y + r, x, y + r);
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x - c, y + r, x - r, y + c, x - r, y);
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x - r, y - c, x - c, y - r, x, y - r);
    let _ = writeln!(pd.current_stream, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", x + c, y - r, x + r, y - c, x + r, y);
    let op = match (do_fill, do_stroke) {
        (true, true) => "b",
        (true, false) => "h f",
        (false, true) => "s",
        (false, false) => "n",
    };
    let _ = writeln!(pd.current_stream, "{op}");
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn pdf_raster(
    raster: *mut c_uint,
    w_px: c_int,
    h_px: c_int,
    x: c_double,
    y: c_double,
    width: c_double,
    height: c_double,
    rot: c_double,
    _interpolate: c_int,
    _gc: *const RGeGcontext,
    dd: *mut DevDesc,
) {
    if raster.is_null() || w_px <= 0 || h_px <= 0 {
        return;
    }
    // SAFETY: valid `dd` and `raster` of length `w_px * h_px`.
    let (pd, pixels) = unsafe { (pd_mut(dd), std::slice::from_raw_parts(raster, (w_px * h_px) as usize)) };
    if pd.appending_path {
        return;
    }
    let mut rgb = Vec::with_capacity(pixels.len() * 3);
    let mut has_alpha = false;
    let mut alpha = Vec::with_capacity(pixels.len());
    for &pix in pixels {
        rgb.push((pix & 0xff) as u8);
        rgb.push(((pix >> 8) & 0xff) as u8);
        rgb.push(((pix >> 16) & 0xff) as u8);
        let a = ((pix >> 24) & 0xff) as u8;
        if a < 255 {
            has_alpha = true;
        }
        alpha.push(a);
    }
    pd.rasters.push(RasterObj { w: w_px as usize, h: h_px as usize, rgb, alpha: has_alpha.then_some(alpha) });
    let im_idx = pd.rasters.len();
    pd.apply_active_mask();
    let _ = writeln!(pd.current_stream, "q");
    if rot != 0.0 {
        let rad = rot.to_radians();
        let (s, c) = rad.sin_cos();
        let _ = writeln!(pd.current_stream, "1 0 0 1 {x:.2} {y:.2} cm");
        let _ = writeln!(pd.current_stream, "{c:.4} {s:.4} {:.4} {c:.4} 0 0 cm", -s);
        let _ = writeln!(pd.current_stream, "{width:.2} 0 0 {height:.2} 0 0 cm");
    } else {
        let _ = writeln!(pd.current_stream, "{width:.2} 0 0 {height:.2} {x:.2} {y:.2} cm");
    }
    let _ = writeln!(pd.current_stream, "/Im{im_idx} Do");
    let _ = writeln!(pd.current_stream, "Q");
}

unsafe extern "C" fn pdf_str_width(str_ptr: *const c_char, gc: *const RGeGcontext, dd: *mut DevDesc) -> c_double {
    // SAFETY: valid pointers.
    let (pd, gc, bytes) =
        unsafe { (pd_mut(dd), &*gc, if str_ptr.is_null() { &[][..] } else { CStr::from_ptr(str_ptr).to_bytes() }) };
    let size = (gc.cex * gc.ps + 0.5).floor();
    pd.face_metrics(gc.fontface).str_width(bytes, size, pd.use_kern)
}

unsafe extern "C" fn pdf_str_width_utf8(str_ptr: *const c_char, gc: *const RGeGcontext, dd: *mut DevDesc) -> c_double {
    // SAFETY: valid pointers.
    let (pd, gc, s) = unsafe {
        (pd_mut(dd), &*gc, if str_ptr.is_null() { "" } else { CStr::from_ptr(str_ptr).to_str().unwrap_or("") })
    };
    let sbcs = utf8_to_sbcs(s);
    let size = (gc.cex * gc.ps + 0.5).floor();
    pd.face_metrics(gc.fontface).str_width(&sbcs, size, pd.use_kern)
}

unsafe extern "C" fn pdf_metric_info(
    c: c_int,
    gc: *const RGeGcontext,
    ascent: *mut c_double,
    descent: *mut c_double,
    width: *mut c_double,
    dd: *mut DevDesc,
) {
    // SAFETY: valid pointers.
    let (pd, gc) = unsafe { (pd_mut(dd), &*gc) };
    let size = (gc.cex * gc.ps + 0.5).floor();
    let (a, d, w) = pd.face_metrics(gc.fontface).metric_info(c, size);
    // SAFETY: valid out pointers.
    unsafe {
        *ascent = a;
        *descent = d;
        *width = w;
    }
}

fn pdf_draw_text(pd: &mut PdfDesc, x: f64, y: f64, bytes: &[u8], rot: f64, hadj: f64, gc: &RGeGcontext) {
    if pd.appending_path || bytes.is_empty() || r_transparent(gc.col) {
        return;
    }
    let size = (gc.cex * gc.ps + 0.5).floor();
    let face = if (1..=5).contains(&gc.fontface) { gc.fontface } else { 1 };
    pd.set_fill_color(gc.col);
    pd.apply_active_mask();
    let w_text = if hadj != 0.0 { pd.face_metrics(face).str_width(bytes, size, pd.use_kern) } else { 0.0 };
    let rad = rot.to_radians();
    let (s, c) = rad.sin_cos();
    let tx = x - hadj * w_text * c;
    let ty = y - hadj * w_text * s;
    let _ = writeln!(pd.current_stream, "BT");
    let _ = writeln!(pd.current_stream, "/F{face} {size:.2} Tf");
    if rot != 0.0 {
        let _ = writeln!(pd.current_stream, "{c:.4} {s:.4} {:.4} {c:.4} {tx:.2} {ty:.2} Tm", -s);
    } else {
        let _ = writeln!(pd.current_stream, "{tx:.2} {ty:.2} Td");
    }
    write_pdf_bytes(&mut pd.current_stream, bytes);
    let _ = writeln!(pd.current_stream, " Tj");
    let _ = writeln!(pd.current_stream, "ET");
}

unsafe extern "C" fn pdf_text(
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
    pdf_draw_text(pd, x, y, bytes, rot, hadj, gc);
}

unsafe extern "C" fn pdf_text_utf8(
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
    pdf_draw_text(pd, x, y, &sbcs, rot, hadj, gc);
}

// ---- R_GE_definitions / R_GE_group PDF callbacks ---------------------------

fn pattern_real(cx: &Cx, pat: Root<'_>, idx: usize) -> f64 {
    pat.bind(cx)
        .as_vector::<Ref<'_>>()
        .and_then(|lv| (idx < lv.len()).then(|| lv.get(idx)))
        .and_then(|e| e.as_vector::<f64>())
        .filter(|rv| !rv.is_empty())
        .map_or(0.0, |rv| rv.get(0))
}

fn pattern_int(cx: &Cx, pat: Root<'_>, idx: usize) -> i32 {
    pat.bind(cx)
        .as_vector::<Ref<'_>>()
        .and_then(|lv| (idx < lv.len()).then(|| lv.get(idx)))
        .and_then(|e| e.as_vector::<i32>())
        .filter(|iv| !iv.is_empty())
        .map_or(0, |iv| iv.get(0))
}

fn pattern_colors_and_stops(
    cx: &mut Cx,
    pat: Root<'_>,
    stops_idx: usize,
    cols_idx: usize,
) -> RResult<(Vec<f64>, Vec<(f64, f64, f64)>)> {
    let stops: Vec<f64> = pat
        .bind(cx)
        .as_vector::<Ref<'_>>()
        .and_then(|lv| (stops_idx < lv.len()).then(|| lv.get(stops_idx)))
        .and_then(|e| e.as_vector::<f64>())
        .map(|rv| (0..rv.len()).map(|i| rv.get(i)).collect())
        .unwrap_or_default();
    let cols_opt = pat.bind(cx).as_vector::<Ref<'_>>().and_then(|lv| (cols_idx < lv.len()).then(|| lv.get(cols_idx)));
    let mut rgb_cols = Vec::new();
    if let Some(cols_ref) = cols_opt {
        let n = cols_ref.len().unwrap_or(0);
        let cols_sexp = cols_ref.sexp();
        for i in 0..n {
            let c = crate::graphics::colors_patterns::call_rgb_par3(cx, cols_sexp, i as c_int, 0xff00_0000)?;
            rgb_cols.push((
                (c & 0xff) as f64 / 255.0,
                ((c >> 8) & 0xff) as f64 / 255.0,
                ((c >> 16) & 0xff) as f64 / 255.0,
            ));
        }
    }
    Ok((stops, rgb_cols))
}

fn resolve_gradient_extend(cx: &mut Cx, extend_mode: i32) -> RResult<bool> {
    match extend_mode {
        R_GE_PATTERN_EXTEND_PAD => Ok(true),
        R_GE_PATTERN_EXTEND_REPEAT | R_GE_PATTERN_EXTEND_REFLECT => {
            cx.warning("Repeat or reflect pattern not supported on PDF device")?;
            Ok(false)
        }
        R_GE_PATTERN_EXTEND_NONE => Ok(false),
        _ => Ok(false),
    }
}

// R: devPS.c:PDF_setPattern
unsafe extern "C" fn pdf_set_pattern(pattern: CSexp, dd: *mut DevDesc) -> CSexp {
    // SAFETY: called on isolate's thread with live `dd` and `pattern`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let pat_r = s.root(cx, Ref::from_sexp(pattern.into_sexp(), cx));
                if pat_r.bind(cx).sexptype() == NILSXP {
                    return Ok(cx.nil().sexp());
                }
                let ptype = pattern_int(cx, pat_r, 0);
                let def = match ptype {
                    R_GE_LINEAR_GRADIENT_PATTERN => {
                        let x1 = pattern_real(cx, pat_r, 1);
                        let y1 = pattern_real(cx, pat_r, 2);
                        let x2 = pattern_real(cx, pat_r, 3);
                        let y2 = pattern_real(cx, pat_r, 4);
                        let (stops, colors) = pattern_colors_and_stops(cx, pat_r, 5, 6)?;
                        let extend = resolve_gradient_extend(cx, pattern_int(cx, pat_r, 7))?;
                        PdfPatternDef::LinearGradient { x1, y1, x2, y2, stops, colors, extend }
                    }
                    R_GE_RADIAL_GRADIENT_PATTERN => {
                        let cx1 = pattern_real(cx, pat_r, 1);
                        let cy1 = pattern_real(cx, pat_r, 2);
                        let r1 = pattern_real(cx, pat_r, 3);
                        let cx2 = pattern_real(cx, pat_r, 4);
                        let cy2 = pattern_real(cx, pat_r, 5);
                        let r2 = pattern_real(cx, pat_r, 6);
                        let (stops, colors) = pattern_colors_and_stops(cx, pat_r, 7, 8)?;
                        let extend = resolve_gradient_extend(cx, pattern_int(cx, pat_r, 9))?;
                        PdfPatternDef::RadialGradient { cx1, cy1, r1, cx2, cy2, r2, stops, colors, extend }
                    }
                    R_GE_TILING_PATTERN => {
                        let fun_r = pat_r
                            .bind(cx)
                            .as_vector::<Ref<'_>>()
                            .and_then(|lv| (1 < lv.len()).then(|| s.root(cx, lv.get(1))));
                        let x = pattern_real(cx, pat_r, 2);
                        let y = pattern_real(cx, pat_r, 3);
                        let width = pattern_real(cx, pat_r, 4);
                        let height = pattern_real(cx, pat_r, 5);
                        let stream = match fun_r {
                            Some(f) if f.bind(cx).sexptype() != NILSXP => eval_pdf_callback(cx, dd, f, false)?,
                            _ => Vec::new(),
                        };
                        PdfPatternDef::Tiling { x, y, width, height, stream }
                    }
                    _ => return Ok(cx.nil().sexp()),
                };
                let pd = pd_mut(dd);
                let idx = pd.patterns.len() as i32;
                pd.patterns.push(def);
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[idx])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

// R: devPS.c:PDF_setClipPath
unsafe extern "C" fn pdf_set_clip_path(path: CSexp, ref_s: CSexp, dd: *mut DevDesc) -> CSexp {
    // SAFETY: called on isolate's thread with live `dd`, `path`, `ref_s`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let path_r = s.root(cx, Ref::from_sexp(path.into_sexp(), cx));
                let ref_r = s.root(cx, Ref::from_sexp(ref_s.into_sexp(), cx));
                let idx = if ref_r.bind(cx).sexptype() == NILSXP {
                    let even_odd = robigo_rtbuiltins::attrib::get_value(path_r.bind(cx), b"rule")
                        .and_then(|r| r.as_vector::<i32>())
                        .filter(|v| !v.is_empty())
                        .is_some_and(|v| v.get(0) == R_GE_EVEN_ODD_RULE);
                    let path_ops = if path_r.bind(cx).sexptype() == NILSXP {
                        Vec::new()
                    } else {
                        eval_pdf_callback(cx, dd, path_r, true)?
                    };
                    let pd = pd_mut(dd);
                    let i = pd.clip_paths.len();
                    pd.clip_paths.push(PdfClipPathDef { path_ops, even_odd });
                    i
                } else {
                    ref_r.bind(cx).as_vector::<i32>().filter(|v| !v.is_empty()).map_or(0, |v| v.get(0).max(0) as usize)
                };
                let pd = pd_mut(dd);
                if let Some(cp) = pd.clip_paths.get(idx) {
                    let ops = cp.path_ops.clone();
                    let eo = cp.even_odd;
                    if pd.in_clip {
                        let _ = writeln!(pd.current_stream, "Q");
                    }
                    let _ = writeln!(pd.current_stream, "q");
                    if !ops.is_empty() {
                        let _ = pd.current_stream.write_all(&ops);
                        let _ = writeln!(pd.current_stream, "{}", if eo { "W* n" } else { "W n" });
                    }
                    pd.in_clip = true;
                    pd.invalidate();
                }
                if ref_r.bind(cx).sexptype() != NILSXP {
                    return Ok(ref_r.bind(cx).sexp());
                }
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[idx as i32])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

// R: devPS.c:PDF_setMask
unsafe extern "C" fn pdf_set_mask(mask: CSexp, ref_s: CSexp, dd: *mut DevDesc) -> CSexp {
    // SAFETY: called on isolate's thread with live `dd`, `mask`, `ref_s`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let mask_r = s.root(cx, Ref::from_sexp(mask.into_sexp(), cx));
                let ref_r = s.root(cx, Ref::from_sexp(ref_s.into_sexp(), cx));
                if mask_r.bind(cx).sexptype() == NILSXP {
                    pd_mut(dd).current_mask = None;
                    return Ok(cx.nil().sexp());
                }
                let idx = if ref_r.bind(cx).sexptype() == NILSXP {
                    let is_luminance = robigo_rtbuiltins::attrib::get_value(mask_r.bind(cx), b"type")
                        .and_then(|t| t.as_vector::<i32>())
                        .filter(|v| !v.is_empty())
                        .is_some_and(|v| v.get(0) == R_GE_LUMINANCE_MASK);
                    let stream = eval_pdf_callback(cx, dd, mask_r, false)?;
                    let pd = pd_mut(dd);
                    let i = pd.masks.len();
                    pd.masks.push(PdfMaskDef { is_luminance, stream });
                    i
                } else {
                    ref_r.bind(cx).as_vector::<i32>().filter(|v| !v.is_empty()).map_or(0, |v| v.get(0).max(0) as usize)
                };
                pd_mut(dd).current_mask = Some(idx);
                if ref_r.bind(cx).sexptype() != NILSXP {
                    return Ok(ref_r.bind(cx).sexp());
                }
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[idx as i32])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

// R: devPS.c:PDF_defineGroup
unsafe extern "C" fn pdf_define_group(source: CSexp, op: c_int, destination: CSexp, dd: *mut DevDesc) -> CSexp {
    // SAFETY: called on isolate's thread with live `dd`, `source`, `destination`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let src_r = s.root(cx, Ref::from_sexp(source.into_sexp(), cx));
                let dst_r = s.root(cx, Ref::from_sexp(destination.into_sexp(), cx));
                let mut stream = Vec::new();
                if dst_r.bind(cx).sexptype() != NILSXP {
                    let dst_ops = eval_pdf_callback(cx, dd, dst_r, false)?;
                    stream.extend_from_slice(&dst_ops);
                }
                if let Some(bm) = pdf_blend_mode(op) {
                    let bm_idx = pd_mut(dd).ensure_blend_mode(bm);
                    let _ = writeln!(stream, "/GSbm{bm_idx} gs");
                }
                if src_r.bind(cx).sexptype() != NILSXP {
                    let src_ops = eval_pdf_callback(cx, dd, src_r, false)?;
                    stream.extend_from_slice(&src_ops);
                }
                let pd = pd_mut(dd);
                let idx = pd.groups.len() as i32;
                pd.groups.push(PdfGroupDef { stream });
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[idx])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

// R: devPS.c:PDF_useGroup
unsafe extern "C" fn pdf_use_group(ref_s: CSexp, trans: CSexp, dd: *mut DevDesc) {
    // SAFETY: called on isolate's thread with live `dd`, `ref_s`, `trans`.
    unsafe {
        run_native(|cx| {
            let pd = pd_mut(dd);
            if pd.appending_path {
                return Ok(());
            }
            let idx = Ref::from_sexp(ref_s.into_sexp(), cx)
                .as_vector::<i32>()
                .filter(|v| !v.is_empty())
                .map_or(-1, |v| v.get(0));
            if idx < 0 || (idx as usize) >= pd.groups.len() {
                return Ok(());
            }
            pd.apply_active_mask();
            let tr_ref = Ref::from_sexp(trans.into_sexp(), cx);
            let has_trans = tr_ref.sexptype() != NILSXP;
            if has_trans && let Some(rv) = tr_ref.as_vector::<f64>().filter(|v| v.len() >= 6) {
                let _ = writeln!(pd.current_stream, "q");
                let _ = writeln!(
                    pd.current_stream,
                    "{} {} {} {} {} {} cm",
                    rv.get(0),
                    rv.get(3),
                    rv.get(1),
                    rv.get(4),
                    rv.get(2),
                    rv.get(5)
                );
            }
            let _ = writeln!(pd.current_stream, "/Grp{} Do", idx + 1);
            if has_trans {
                let _ = writeln!(pd.current_stream, "Q");
            }
            Ok(())
        });
    }
}

// R: devPS.c:PDF_stroke
unsafe extern "C" fn pdf_stroke(path: CSexp, gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: called on isolate's thread with live `dd`, `path`, `gc`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let path_r = s.root(cx, Ref::from_sexp(path.into_sexp(), cx));
                let ops = eval_pdf_callback(cx, dd, path_r, true)?;
                let (pd, gc) = (pd_mut(dd), &*gc);
                if !r_transparent(gc.col) && gc.lty != LTY_BLANK && !ops.is_empty() {
                    pd.set_stroke_color(gc.col);
                    pd.set_line_style(gc);
                    pd.apply_active_mask();
                    let _ = pd.current_stream.write_all(&ops);
                    let _ = writeln!(pd.current_stream, "S");
                }
                Ok(())
            })
        });
    }
}

// R: devPS.c:PDF_fill
unsafe extern "C" fn pdf_fill(path: CSexp, rule: c_int, gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: called on isolate's thread with live `dd`, `path`, `gc`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let path_r = s.root(cx, Ref::from_sexp(path.into_sexp(), cx));
                let ops = eval_pdf_callback(cx, dd, path_r, true)?;
                let (pd, gc) = (pd_mut(dd), &*gc);
                if !ops.is_empty() && pd.apply_pattern_or_fill_cx(cx, gc) {
                    pd.apply_active_mask();
                    let _ = pd.current_stream.write_all(&ops);
                    let _ = writeln!(pd.current_stream, "{}", if rule == R_GE_EVEN_ODD_RULE { "f*" } else { "f" });
                }
                Ok(())
            })
        });
    }
}

// R: devPS.c:PDF_fillStroke
unsafe extern "C" fn pdf_fill_stroke(path: CSexp, rule: c_int, gc: *const RGeGcontext, dd: *mut DevDesc) {
    // SAFETY: called on isolate's thread with live `dd`, `path`, `gc`.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let path_r = s.root(cx, Ref::from_sexp(path.into_sexp(), cx));
                let ops = eval_pdf_callback(cx, dd, path_r, true)?;
                let (pd, gc) = (pd_mut(dd), &*gc);
                if ops.is_empty() {
                    return Ok(());
                }
                let do_fill = pd.apply_pattern_or_fill_cx(cx, gc);
                let do_stroke = !r_transparent(gc.col) && gc.lty != LTY_BLANK;
                if !do_fill && !do_stroke {
                    return Ok(());
                }
                if do_stroke {
                    pd.set_stroke_color(gc.col);
                    pd.set_line_style(gc);
                }
                pd.apply_active_mask();
                let _ = pd.current_stream.write_all(&ops);
                let eo = rule == R_GE_EVEN_ODD_RULE;
                let op = match (do_fill, do_stroke, eo) {
                    (true, true, true) => "B*",
                    (true, true, false) => "B",
                    (true, false, true) => "f*",
                    (true, false, false) => "f",
                    (false, true, _) => "S",
                    (false, false, _) => "n",
                };
                let _ = writeln!(pd.current_stream, "{op}");
                Ok(())
            })
        });
    }
}

unsafe extern "C" fn pdf_noop_rel(_r: CSexp, _dd: *mut DevDesc) {}

// R: devPS.c:PDF_capabilities
unsafe extern "C" fn pdf_capabilities(cap: CSexp) -> CSexp {
    // SAFETY: called on isolate's thread with live capabilities list SEXP.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let cap_r = s.root(cx, Ref::from_sexp(cap.into_sexp(), cx));
                let set_ints = |cx: &mut Cx, idx: usize, vals: &[i32]| -> RResult<()> {
                    cx.scope(|cx, s2| {
                        let o = s2.out(cx);
                        let vr = o.root();
                        cx.build(o, |cx| Ok(cx.alloc_copy(vals)?.finish().into()))?;
                        cx.set_vector_elt_shared(cap_r, idx, vr)?;
                        Ok(())
                    })
                };
                set_ints(
                    cx,
                    R_GE_CAP_PATTERNS,
                    &[R_GE_LINEAR_GRADIENT_PATTERN, R_GE_RADIAL_GRADIENT_PATTERN, R_GE_TILING_PATTERN],
                )?;
                set_ints(cx, R_GE_CAP_CLIPPING_PATHS, &[1])?;
                set_ints(cx, R_GE_CAP_MASKS, &[R_GE_ALPHA_MASK, R_GE_LUMINANCE_MASK])?;
                set_ints(cx, R_GE_CAP_COMPOSITING, &PDF_COMPOSITING_OPS)?;
                set_ints(cx, R_GE_CAP_TRANSFORMATIONS, &[1])?;
                set_ints(cx, R_GE_CAP_PATHS, &[1])?;
                set_ints(cx, R_GE_CAP_GLYPHS, &[1])?;
                Ok(cap_r.bind(cx).sexp())
            })
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn pdf_device_driver(
    cx: &mut Cx,
    dd: *mut DevDesc,
    file: Option<&str>,
    paper: &str,
    family_name: &str,
    custom_afms: Option<&[String; 5]>,
    encoding_name: &str,
    bg: &str,
    fg: &str,
    mut width: f64,
    mut height: f64,
    ps: f64,
    onefile: bool,
    pagecentre: bool,
    title: &str,
    extra_fonts: &[String],
    major: i32,
    minor: i32,
    colormodel_str: &str,
    use_kern: bool,
    fill_odd_even: bool,
    compress: bool,
    timestamp: bool,
    producer: bool,
    author: &str,
) -> RResult<bool> {
    let cm = ColorModel::parse(colormodel_str)
        .ok_or_else(|| cx.error(&format!("invalid color model '{colormodel_str}'")))?;
    let def_paper = default_papersize(cx);
    let (pw, ph) = paper_size(paper, width, height, &def_paper, true)
        .ok_or_else(|| cx.error(&format!("invalid page type '{paper}' (PDF)")))?;
    if width <= 0.0 {
        width = pw - 0.5;
    }
    if height <= 0.0 {
        height = ph - 0.5;
    }
    let (xoff, yoff) = if pagecentre { ((pw - width) * 36.0, (ph - height) * 36.0) } else { (0.0, 0.0) };

    let bg_col = crate::graphics::colors_patterns::call_str2col_str(cx, bg)?;
    let fg_col = crate::graphics::colors_patterns::call_str2col_str(cx, fg)?;
    let enc: EncodingInfo = load_encoding(cx, encoding_name, "failed to load default encoding")?;
    let fam: FontFamily = load_font_family(cx, family_name, custom_afms, &enc);

    let mut onefile = onefile;
    let (expanded_path, initial_sink) = match file {
        Some(f) => {
            if f.starts_with('|') && !onefile {
                cx.warning("file = \"|cmd\" implies 'onefile = TRUE'")?;
                onefile = true;
            }
            let s = if f.starts_with('|') {
                f.to_owned()
            } else {
                let exp = robigo_rt::connections::r_expand_file_name(cx, f.as_bytes())?;
                String::from_utf8_lossy(&exp).into_owned()
            };
            // Open initial output destination (page 1 when onefile=FALSE) up-front so
            // invalid paths fail immediately at device creation, matching GNU R.
            let initial_target = if onefile || s.starts_with('|') { s.clone() } else { format_page_filename(&s, 1) };
            let sink = OutputSink::open(&initial_target).map_err(|msg| cx.error(&msg))?;
            (Some(s), Some(sink))
        }
        None => (None, None),
    };

    let st = state(cx);
    let dev_id = st.alloc_device_id();
    st.register_font_in_use(dev_id, true, false, family_name);
    for ef in extra_fonts {
        st.register_font_in_use(dev_id, true, false, ef);
    }

    let startps = if !(6.0..=24.0).contains(&ps) { 12.0 } else { ps.round() };
    let pd = Box::new(PdfDesc {
        dev_id,
        filename: expanded_path,
        sink: initial_sink,
        title: title.to_owned(),
        author: author.to_owned(),
        major,
        minor,
        onefile,
        compress,
        timestamp,
        producer,
        use_kern,
        fill_odd_even,
        colormodel: cm,
        width,
        height,
        pagewidth: pw,
        pageheight: ph,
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
        in_clip: false,
        appending_path: false,
        stroke_alphas: Vec::new(),
        fill_alphas: Vec::new(),
        blend_modes: Vec::new(),
        patterns: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        current_mask: None,
        groups: Vec::new(),
        rasters: Vec::new(),
        pages: Vec::new(),
        current_stream: Vec::new(),
        family: fam,
    });

    // SAFETY: `dd` was allocated by `create_dd_impl`.
    unsafe {
        (*dd).startps = startps;
        (*dd).startcol = fg_col as c_int;
        (*dd).startfill = bg_col as c_int;
        (*dd).startlty = 0;
        (*dd).startfont = 1;
        (*dd).startgamma = 1.0;

        (*dd).close = Some(pdf_close);
        (*dd).clip = Some(pdf_clip);
        (*dd).size = Some(pdf_size);
        (*dd).new_page = Some(pdf_new_page);
        (*dd).line = Some(pdf_line);
        (*dd).text = Some(pdf_text);
        (*dd).str_width = Some(pdf_str_width);
        (*dd).rect = Some(pdf_rect);
        (*dd).circle = Some(pdf_circle);
        (*dd).polygon = Some(pdf_polygon);
        (*dd).polyline = Some(pdf_polyline);
        (*dd).path = Some(pdf_path);
        (*dd).raster = Some(pdf_raster);
        (*dd).metric_info = Some(pdf_metric_info);
        (*dd).has_text_utf8 = 1;
        (*dd).text_utf8 = Some(pdf_text_utf8);
        (*dd).str_width_utf8 = Some(pdf_str_width_utf8);
        (*dd).use_rotated_text_in_contour = 1;

        (*dd).set_pattern = Some(pdf_set_pattern);
        (*dd).release_pattern = Some(pdf_noop_rel);
        (*dd).set_clip_path = Some(pdf_set_clip_path);
        (*dd).release_clip_path = Some(pdf_noop_rel);
        (*dd).set_mask = Some(pdf_set_mask);
        (*dd).release_mask = Some(pdf_noop_rel);
        (*dd).define_group = Some(pdf_define_group);
        (*dd).use_group = Some(pdf_use_group);
        (*dd).release_group = Some(pdf_noop_rel);
        (*dd).stroke = Some(pdf_stroke);
        (*dd).fill = Some(pdf_fill);
        (*dd).fill_stroke = Some(pdf_fill_stroke);
        (*dd).capabilities = Some(pdf_capabilities);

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
        (*dd).have_transparency = 2;
        (*dd).have_transparent_bg = 3;
        (*dd).have_raster = 2;
        (*dd).display_list_on = 0;
        (*dd).device_version = R_GE_GLYPHS;
        (*dd).device_specific = Box::into_raw(pd).cast::<c_void>();
    }
    Ok(true)
}

/// `.External(C_PDF, ...)` (23 arguments).
// R: devPS.c:PDF
pub(super) extern "C" fn pdf(args: CSexp) -> CSexp {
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
            let file = if file_s == cx.nil().sexp() { None } else { opt_string_arg(cx, file_s) };
            let paper = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "special".to_owned());
            let fam_s = next(&mut cur);
            let fam_r = Ref::from_sexp(fam_s, cx);
            let (family, custom_afms) = match fam_r.len().unwrap_or(0) {
                1 => (opt_string_arg(cx, fam_s).unwrap_or_else(|| "Helvetica".to_owned()), None),
                5 => {
                    let Some(v) = fam_r.as_vector::<robigo_rtcore::Char<'_>>() else {
                        return Err(cx.error("invalid 'family' parameter in PDF"));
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
                _ => return Err(cx.error("invalid 'family' parameter in PDF")),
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
            let ps = robigo_rtbuiltins::coerce::vector::as_real(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let onefile = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx)) != 0;
            let pagecentre = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx)) != 0;
            let title = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "R Graphics Output".to_owned());
            let extra_fonts = extract_fonts_arg(cx, next(&mut cur), "PDF")?;
            let major = robigo_rtbuiltins::coerce::vector::as_integer(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let minor = robigo_rtbuiltins::coerce::vector::as_integer(cx, Ref::from_sexp(next(&mut cur), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            let colormodel = opt_string_arg(cx, next(&mut cur)).unwrap_or_else(|| "srgb".to_owned());
            let _dingbats = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            let use_kern_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            let use_kern = use_kern_i != 0;
            let fill_oe_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            if fill_oe_i == NA_LOGICAL {
                return Err(cx.error("invalid value of 'fillOddEven'"));
            }
            let fill_odd_even = fill_oe_i != 0;
            let compress_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            if compress_i == NA_LOGICAL {
                return Err(cx.error("invalid value of 'useCompression'"));
            }
            let compress = compress_i != 0;
            let timestamp_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            if timestamp_i == NA_LOGICAL {
                return Err(cx.error("invalid value of 'timestamp'"));
            }
            let timestamp = timestamp_i != 0;
            let producer_i = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(next(&mut cur), cx));
            if producer_i == NA_LOGICAL {
                return Err(cx.error("invalid value of 'producer'"));
            }
            let producer = producer_i != 0;
            let author = opt_string_arg(cx, next(&mut cur)).unwrap_or_default();

            check_device_available_impl(cx)?;
            let dev = create_dd_impl(cx)?;
            let res = pdf_device_driver(
                cx,
                dev,
                file.as_deref(),
                &paper,
                &family,
                custom_afms.as_ref(),
                &encoding,
                &bg,
                &fg,
                width,
                height,
                ps,
                onefile,
                pagecentre,
                &title,
                &extra_fonts,
                major,
                minor,
                &colormodel,
                use_kern,
                fill_odd_even,
                compress,
                timestamp,
                producer,
                &author,
            );
            match res {
                Ok(true) => {}
                Ok(false) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(cx.error("unable to start pdf() device"));
                }
                Err(e) => {
                    crate::graphics::devices::GEfreeDD(dev);
                    return Err(e);
                }
            }
            let gdd = create_dev_desc_impl(cx, dev)?;
            add_device_impl(cx, gdd, "pdf".to_owned(), file)?;
            Ok(cx.nil().sexp())
        })
    }
}
