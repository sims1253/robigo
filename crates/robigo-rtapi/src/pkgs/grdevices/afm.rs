//! Shared AFM font metrics, encoding tables, paper sizes, color-model
//! helpers, and `Type1FontInUse` / `CIDFontInUse` for PostScript and PDF.
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/devPS.c`.

use super::run_native;
use super::state::state;
use flate2::read::GzDecoder;
use robigo_rtcore::types::{NILSXP, STRSXP};
use robigo_rtcore::{Char, Cx, Lgl, RResult, Ref, Sexp};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};

/// Paper size dimensions in inches (width, height).
/// Rotated paper types (`a4r`, `usr`) are accepted only by PDF (`allow_rotated = true`).
// R: devPS.c:PSDeviceDriver, PDFDeviceDriver
pub(crate) fn paper_size(
    paper: &str,
    width: f64,
    height: f64,
    default_paper: &str,
    allow_rotated: bool,
) -> Option<(f64, f64)> {
    let p = match paper {
        "Default" | "default" => default_paper,
        _ => paper,
    };
    match p {
        "A4" | "a4" => Some((21.0 / 2.54, 29.7 / 2.54)),
        "A4r" | "a4r" if allow_rotated => Some((29.7 / 2.54, 21.0 / 2.54)),
        "Letter" | "letter" | "US" | "us" => Some((8.5, 11.0)),
        "USr" | "usr" if allow_rotated => Some((11.0, 8.5)),
        "Legal" | "legal" => Some((8.5, 14.0)),
        "Executive" | "executive" => Some((7.25, 10.5)),
        "special" => Some((width, height)),
        "" => Some((8.5, 11.0)),
        _ => None,
    }
}

/// Supported PostScript / PDF color models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorModel {
    SRgb,
    Rgb,
    Gray,
    Cmyk,
}

impl ColorModel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "srgb" => Some(Self::SRgb),
            "rgb" => Some(Self::Rgb),
            "gray" | "grey" => Some(Self::Gray),
            "cmyk" => Some(Self::Cmyk),
            _ => None,
        }
    }
}

/// Convert RGB (0..=1) to CMYK (0..=1).
// R: devPS.c:rgb2cmyk
pub(crate) fn rgb_to_cmyk(r: f64, g: f64, b: f64) -> (f64, f64, f64, f64) {
    let c = 1.0 - r;
    let m = 1.0 - g;
    let y = 1.0 - b;
    let k = c.min(m).min(y);
    if k >= 1.0 {
        (0.0, 0.0, 0.0, 1.0)
    } else {
        let denom = 1.0 - k;
        ((c - k) / denom, (m - k) / denom, (y - k) / denom, k)
    }
}

/// Convert RGB (0..=1) to grayscale luminance (0..=1).
// R: devPS.c:3174, 4115, 6662, 7359, 7407
pub(crate) fn rgb_to_gray(r: f64, g: f64, b: f64) -> f64 {
    0.213 * r + 0.715 * g + 0.072 * b
}

/// Single-byte character metrics from an AFM file (in 1/1000 em units).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CharMetric {
    pub width: f64,
    pub llx: f64,
    pub lly: f64,
    pub urx: f64,
    pub ury: f64,
}

/// Parsed AFM font metrics for one face (plain, bold, italic, bold-italic, symbol).
#[derive(Clone, Debug)]
pub(crate) struct FontMetrics {
    pub font_name: String,
    pub bbox: [f64; 4],
    /// Metrics indexed by single-byte code (0..256) in the active encoding.
    pub chars: [CharMetric; 256],
    /// Kerning pairs: `(code1, code2) -> kern_adjustment` (in 1/1000 em).
    pub kerns: HashMap<(u8, u8), f64>,
}

impl FontMetrics {
    /// Fallback Helvetica-like metrics when an AFM file cannot be found.
    pub fn fallback(font_name: &str) -> Self {
        let mut chars = [CharMetric { width: 556.0, llx: 0.0, lly: 0.0, urx: 556.0, ury: 718.0 }; 256];
        chars[b' ' as usize] = CharMetric { width: 278.0, llx: 0.0, lly: 0.0, urx: 0.0, ury: 0.0 };
        Self { font_name: font_name.to_owned(), bbox: [-166.0, -225.0, 1000.0, 931.0], chars, kerns: HashMap::new() }
    }

    /// Measure string width in points for `size` points (including optional kerning).
    pub fn str_width(&self, bytes: &[u8], size: f64, use_kern: bool) -> f64 {
        let mut w = 0.0;
        let mut prev: Option<u8> = None;
        for &b in bytes {
            w += self.chars[b as usize].width;
            if use_kern
                && let Some(p) = prev
                && let Some(&k) = self.kerns.get(&(p, b))
            {
                w += k;
            }
            prev = Some(b);
        }
        w * size / 1000.0
    }

    /// Metric info (ascent, descent, width) in points for character code `c`.
    pub fn metric_info(&self, c: i32, size: f64) -> (f64, f64, f64) {
        if c == 0 {
            let ascent = self.bbox[3] * size / 1000.0;
            let descent = (-self.bbox[1]) * size / 1000.0;
            let width = (self.bbox[2] - self.bbox[0]) * size / 1000.0;
            return (ascent, descent, width);
        }
        let code = if c < 0 { (-c) as u32 } else { c as u32 };
        if code < 256 {
            let m = self.chars[code as usize];
            (m.ury * size / 1000.0, (-m.lly) * size / 1000.0, m.width * size / 1000.0)
        } else {
            (0.0, 0.0, 0.0)
        }
    }
}

/// Parsed 256-slot encoding vector.
#[derive(Clone, Debug)]
pub(crate) struct EncodingInfo {
    pub glyphs: Vec<String>,
}

impl EncodingInfo {
    pub fn default_isolatin1() -> Self {
        let mut glyphs = vec![".notdef".to_owned(); 256];
        for b in 32u8..=126 {
            glyphs[b as usize] = ascii_glyph_name(b).to_owned();
        }
        Self { glyphs }
    }
}

fn ascii_glyph_name(b: u8) -> &'static str {
    match b {
        b' ' => "space",
        b'!' => "exclam",
        b'"' => "quotedbl",
        b'#' => "numbersign",
        b'$' => "dollar",
        b'%' => "percent",
        b'&' => "ampersand",
        b'\'' => "quoteright",
        b'(' => "parenleft",
        b')' => "parenright",
        b'*' => "asterisk",
        b'+' => "plus",
        b',' => "comma",
        b'-' => "minus",
        b'.' => "period",
        b'/' => "slash",
        b'0' => "zero",
        b'1' => "one",
        b'2' => "two",
        b'3' => "three",
        b'4' => "four",
        b'5' => "five",
        b'6' => "six",
        b'7' => "seven",
        b'8' => "eight",
        b'9' => "nine",
        b':' => "colon",
        b';' => "semicolon",
        b'<' => "less",
        b'=' => "equal",
        b'>' => "greater",
        b'?' => "question",
        b'@' => "at",
        b'[' => "bracketleft",
        b'\\' => "backslash",
        b']' => "bracketright",
        b'^' => "asciicircum",
        b'_' => "underscore",
        b'`' => "quoteleft",
        b'{' => "braceleft",
        b'|' => "bar",
        b'}' => "braceright",
        b'~' => "asciitilde",
        b'A'..=b'Z' | b'a'..=b'z' => {
            // SAFETY: single ASCII letter byte.
            static LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
            let idx = if b.is_ascii_uppercase() { (b - b'A') as usize } else { 26 + (b - b'a') as usize };
            &LETTERS[idx..idx + 1]
        }
        _ => ".notdef",
    }
}

/// Resolve `<R_HOME>/library/grDevices/<subpath>`.
pub(crate) fn grdevices_data_path(_cx: &Cx, sub: &str, name: &str) -> PathBuf {
    let p = Path::new(name);
    if p.is_absolute() || robigo_inputs::exists(p) {
        return p.to_path_buf();
    }
    let r_home = robigo_inputs::var_os("R_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    r_home.join("library").join("grDevices").join(sub).join(name)
}

/// Output destination for PostScript / PDF: either a regular file or a piped child command.
pub(crate) enum OutputSink {
    File(BufWriter<File>),
    Pipe(Child, Option<BufWriter<ChildStdin>>),
}

impl OutputSink {
    /// Open a regular file or spawn `sh -c <cmd>` when `target` starts with `'|'`.
    pub fn open(target: &str) -> Result<Self, String> {
        if let Some(cmd) = target.strip_prefix('|') {
            Self::open_pipe(cmd)
        } else {
            let f = robigo_inputs::create(target).map_err(|_| format!("cannot open file '{target}'"))?;
            Ok(Self::File(BufWriter::new(f)))
        }
    }

    /// Spawn `sh -c <cmd>` with a piped stdin (used for `|cmd` and `postscript(print.it = TRUE)`).
    pub fn open_pipe(cmd: &str) -> Result<Self, String> {
        let mut child = robigo_inputs::command(
            "sh",
            robigo_inputs::Why::blocks("a graphics device (postscript(), pdf()) writing through a command"),
        )
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| format!("cannot open pipe '{cmd}'"))?;
        let stdin = child.stdin.take().ok_or_else(|| format!("cannot open pipe '{cmd}'"))?;
        Ok(Self::Pipe(child, Some(BufWriter::new(stdin))))
    }

    pub fn flush_and_close(mut self) -> std::io::Result<()> {
        match &mut self {
            Self::File(w) => w.flush(),
            Self::Pipe(child, stdin) => {
                if let Some(mut w) = stdin.take() {
                    let _ = w.flush();
                }
                let _ = child.wait();
                Ok(())
            }
        }
    }
}

impl Drop for OutputSink {
    fn drop(&mut self) {
        if let Self::Pipe(child, stdin) = self {
            if let Some(mut w) = stdin.take() {
                let _ = w.flush();
            }
            let _ = child.wait();
        }
    }
}

impl Write for OutputSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::File(w) => w.write(buf),
            Self::Pipe(_, Some(w)) => w.write(buf),
            Self::Pipe(_, None) => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::File(w) => w.flush(),
            Self::Pipe(_, Some(w)) => w.flush(),
            Self::Pipe(_, None) => Ok(()),
        }
    }
}

/// Load a `.enc` encoding file from `<R_HOME>/library/grDevices/enc/`.
/// Matches GNU R: warns `"failed to load encoding file '<name>'"` and errors
/// with the caller's device-specific `err_msg` if unreadable.
// R: devPS.c:LoadEncoding
pub(crate) fn load_encoding(cx: &mut Cx, enc_name: &str, err_msg: &str) -> RResult<EncodingInfo> {
    let fname = if enc_name.ends_with(".enc") {
        enc_name.to_owned()
    } else if enc_name.is_empty() || enc_name == "default" {
        "ISOLatin1.enc".to_owned()
    } else {
        format!("{enc_name}.enc")
    };
    let path = grdevices_data_path(cx, "enc", &fname);
    let Ok(text) = robigo_inputs::read_to_string(&path) else {
        cx.warning(&format!("failed to load encoding file '{enc_name}'"))?;
        return Err(cx.error(err_msg));
    };
    let mut glyphs = Vec::with_capacity(256);
    let mut in_array = false;
    for line in text.lines() {
        let stripped = line.split('%').next().unwrap_or("");
        for tok in stripped.split_whitespace() {
            if !in_array {
                if tok == "[" {
                    in_array = true;
                }
            } else if tok == "]" {
                break;
            } else if let Some(g) = tok.strip_prefix('/') {
                glyphs.push(g.to_owned());
            }
        }
    }
    while glyphs.len() < 256 {
        glyphs.push(".notdef".to_owned());
    }
    glyphs.truncate(256);
    Ok(EncodingInfo { glyphs })
}

/// Best-effort encoding load for internal symbol font metrics (never fails).
pub(crate) fn load_encoding_or_default(cx: &Cx, enc_name: &str) -> EncodingInfo {
    let path = grdevices_data_path(cx, "enc", enc_name);
    let Ok(text) = robigo_inputs::read_to_string(&path) else {
        return EncodingInfo::default_isolatin1();
    };
    let mut glyphs = Vec::with_capacity(256);
    let mut in_array = false;
    for line in text.lines() {
        let stripped = line.split('%').next().unwrap_or("");
        for tok in stripped.split_whitespace() {
            if !in_array {
                if tok == "[" {
                    in_array = true;
                }
            } else if tok == "]" {
                break;
            } else if let Some(g) = tok.strip_prefix('/') {
                glyphs.push(g.to_owned());
            }
        }
    }
    while glyphs.len() < 256 {
        glyphs.push(".notdef".to_owned());
    }
    glyphs.truncate(256);
    EncodingInfo { glyphs }
}

/// Load and parse an AFM (or `.afm.gz`) font metric file, mapping glyph names
/// through `enc` (or using raw AFM `C` codes when `use_raw_codes` is true, e.g. Symbol).
pub(crate) fn load_afm(cx: &Cx, afm_name: &str, enc: &EncodingInfo, use_raw_codes: bool) -> FontMetrics {
    let candidates = [
        grdevices_data_path(cx, "afm", afm_name),
        grdevices_data_path(cx, "afm", &format!("{afm_name}.gz")),
        grdevices_data_path(cx, "afm", &format!("{afm_name}.afm.gz")),
        grdevices_data_path(cx, "afm", &format!("{afm_name}.afm")),
    ];
    let mut raw_text = String::new();
    for path in &candidates {
        if let Ok(f) = robigo_inputs::open(path) {
            if path.extension().and_then(|e| e.to_str()) == Some("gz") {
                let mut gz = GzDecoder::new(f);
                if gz.read_to_string(&mut raw_text).is_ok() {
                    break;
                }
            } else {
                let mut reader = BufReader::new(f);
                if reader.read_to_string(&mut raw_text).is_ok() {
                    break;
                }
            }
        }
    }
    if raw_text.is_empty() {
        return FontMetrics::fallback(afm_name);
    }

    let mut font_name = afm_name.to_owned();
    let mut bbox = [-166.0, -225.0, 1000.0, 931.0];
    let mut by_name: HashMap<String, CharMetric> = HashMap::new();
    let mut by_code: [CharMetric; 256] = [CharMetric::default(); 256];
    let mut kpx_names: Vec<(String, String, f64)> = Vec::new();

    for line in raw_text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("FontName ") {
            font_name = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("FontBBox ") {
            let nums: Vec<f64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if nums.len() >= 4 {
                bbox = [nums[0], nums[1], nums[2], nums[3]];
            }
        } else if line.starts_with("C ") || line.starts_with("CH ") {
            let mut code: i32 = -1;
            let mut wx: f64 = 0.0;
            let mut gname = String::new();
            let mut cm = CharMetric::default();
            for part in line.split(';') {
                let toks: Vec<&str> = part.split_whitespace().collect();
                if toks.len() >= 2 {
                    match toks[0] {
                        "C" => code = toks[1].parse().unwrap_or(-1),
                        "WX" | "W0X" => wx = toks[1].parse().unwrap_or(0.0),
                        "N" => gname = toks[1].to_owned(),
                        "B" if toks.len() >= 5 => {
                            cm.llx = toks[1].parse().unwrap_or(0.0);
                            cm.lly = toks[2].parse().unwrap_or(0.0);
                            cm.urx = toks[3].parse().unwrap_or(0.0);
                            cm.ury = toks[4].parse().unwrap_or(0.0);
                        }
                        _ => {}
                    }
                }
            }
            cm.width = wx;
            if !gname.is_empty() {
                by_name.insert(gname, cm);
            }
            if (0..256).contains(&code) {
                by_code[code as usize] = cm;
            }
        } else if let Some(rest) = line.strip_prefix("KPX ") {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            if toks.len() >= 3
                && let Ok(k) = toks[2].parse::<f64>()
            {
                kpx_names.push((toks[0].to_owned(), toks[1].to_owned(), k));
            }
        }
    }

    let mut chars = [CharMetric::default(); 256];
    let mut name_to_code: HashMap<&str, u8> = HashMap::new();
    if use_raw_codes {
        chars = by_code;
    } else {
        for (i, gname) in enc.glyphs.iter().enumerate() {
            if let Some(&m) = by_name.get(gname) {
                chars[i] = m;
                name_to_code.entry(gname.as_str()).or_insert(i as u8);
            }
        }
    }
    let mut kerns = HashMap::new();
    for (n1, n2, k) in &kpx_names {
        if let (Some(&c1), Some(&c2)) = (name_to_code.get(n1.as_str()), name_to_code.get(n2.as_str())) {
            kerns.insert((c1, c2), *k);
        }
    }

    FontMetrics { font_name, bbox, chars, kerns }
}

/// 5-face font family (plain, bold, italic, bold-italic, symbol).
#[derive(Clone, Debug)]
pub(crate) struct FontFamily {
    pub faces: [FontMetrics; 5],
}

/// Standard AFM file names for built-in Base14 families.
pub(crate) fn standard_family_afms(family: &str) -> [&'static str; 5] {
    match family {
        "Times" | "serif" => ["tir_____.afm", "tib_____.afm", "tii_____.afm", "tibi____.afm", "sy______.afm"],
        "Courier" | "mono" => ["com_____.afm", "cob_____.afm", "coo_____.afm", "cobo____.afm", "sy______.afm"],
        "AvantGarde" => ["agw_____.afm", "agd_____.afm", "agwo____.afm", "agdo____.afm", "sy______.afm"],
        "Bookman" => ["bkl_____.afm", "bkd_____.afm", "bkli____.afm", "bkdi____.afm", "sy______.afm"],
        "NewCenturySchoolbook" => ["ncr_____.afm", "ncb_____.afm", "nci_____.afm", "ncbi____.afm", "sy______.afm"],
        "Palatino" => ["por_____.afm", "pob_____.afm", "poi_____.afm", "pobi____.afm", "sy______.afm"],
        _ => ["hv______.afm", "hvb_____.afm", "hvo_____.afm", "hvbo____.afm", "sy______.afm"],
    }
}

/// Standard PostScript/PDF Base14 font names for a family.
pub(crate) fn standard_family_ps_names(family: &str) -> [&'static str; 5] {
    match family {
        "Times" | "serif" => ["Times-Roman", "Times-Bold", "Times-Italic", "Times-BoldItalic", "Symbol"],
        "Courier" | "mono" => ["Courier", "Courier-Bold", "Courier-Oblique", "Courier-BoldOblique", "Symbol"],
        "AvantGarde" => {
            ["AvantGarde-Book", "AvantGarde-Demi", "AvantGarde-BookOblique", "AvantGarde-DemiOblique", "Symbol"]
        }
        "Bookman" => ["Bookman-Light", "Bookman-Demi", "Bookman-LightItalic", "Bookman-DemiItalic", "Symbol"],
        "NewCenturySchoolbook" => [
            "NewCenturySchlbk-Roman",
            "NewCenturySchlbk-Bold",
            "NewCenturySchlbk-Italic",
            "NewCenturySchlbk-BoldItalic",
            "Symbol",
        ],
        "Palatino" => ["Palatino-Roman", "Palatino-Bold", "Palatino-Italic", "Palatino-BoldItalic", "Symbol"],
        _ => ["Helvetica", "Helvetica-Bold", "Helvetica-Oblique", "Helvetica-BoldOblique", "Symbol"],
    }
}

/// Load a 5-face font family from AFM names (or standard family fallback).
pub(crate) fn load_font_family(
    cx: &Cx,
    family: &str,
    custom_afms: Option<&[String; 5]>,
    enc: &EncodingInfo,
) -> FontFamily {
    let sym_enc = load_encoding_or_default(cx, "AdobeSym.enc");
    let defaults = standard_family_afms(family);
    let ps_names = standard_family_ps_names(family);
    let afm_names: [String; 5] = match custom_afms {
        Some(a) => a.clone(),
        None => [
            defaults[0].to_owned(),
            defaults[1].to_owned(),
            defaults[2].to_owned(),
            defaults[3].to_owned(),
            defaults[4].to_owned(),
        ],
    };
    let load_one = |idx: usize, is_sym: bool| -> FontMetrics {
        let mut fm = load_afm(cx, &afm_names[idx], if is_sym { &sym_enc } else { enc }, is_sym);
        if fm.font_name == afm_names[idx] {
            fm.font_name = ps_names[idx].to_owned();
        }
        fm
    };
    let faces = [load_one(0, false), load_one(1, false), load_one(2, false), load_one(3, false), load_one(4, true)];
    FontFamily { faces }
}

/// Convert UTF-8 string to single-byte encoding (ISO-8859-1 / Latin1 approximation).
pub(crate) fn utf8_to_sbcs(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        if cp < 256 {
            out.push(cp as u8);
        } else {
            // Common typographic / minus / dash fallbacks
            match ch {
                '\u{2212}' => out.push(b'-'),
                '\u{2013}' | '\u{2014}' => out.push(b'-'),
                '\u{2018}' | '\u{2019}' => out.push(b'\''),
                '\u{201C}' | '\u{201D}' => out.push(b'"'),
                _ => out.push(b'.'),
            }
        }
    }
    out
}

/// Helper: format a printf-style filename template with page number (for `onefile = FALSE`).
pub(crate) fn format_page_filename(template: &str, pageno: i32) -> String {
    if let Some(pos) = template.find('%') {
        let rest = &template[pos + 1..];
        let mut end = 0;
        let bytes = rest.as_bytes();
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'-' || bytes[end] == b'+') {
            end += 1;
        }
        if end < bytes.len() && matches!(bytes[end], b'd' | b'i' | b'u') {
            let spec = &rest[..end];
            let width: usize = spec.trim_start_matches('0').parse().unwrap_or(0);
            let zero_pad = spec.starts_with('0');
            let num = if zero_pad && width > 0 {
                format!("{pageno:0width$}")
            } else if width > 0 {
                format!("{pageno:width$}")
            } else {
                format!("{pageno}")
            };
            return format!("{}{}{}", &template[..pos], num, &rest[end + 1..]);
        }
    }
    template.to_owned()
}

/// Helper: extract a single R string argument (returns `None` on `NULL` or `NA`).
pub(crate) fn opt_string_arg(cx: &Cx, s: Sexp) -> Option<String> {
    if s.is_null() || s == cx.nil().sexp() {
        return None;
    }
    // SAFETY: `s` is a live SEXP.
    let r = unsafe { Ref::from_sexp(s, cx) };
    let v = r.as_vector::<Char<'_>>()?;
    if v.is_empty() {
        return None;
    }
    let c = v.get(0);
    if c == cx.na_string() {
        return None;
    }
    Some(String::from_utf8_lossy(c.bytes()).into_owned())
}

/// Read `getOption("papersize")` from the current isolate, falling back
/// directly to `"a4"` when unset, `NA_character_`, or `""` (matching GNU R's `devPS.c`).
// R: devPS.c:PaperSize
pub(crate) fn default_papersize(cx: &mut Cx) -> String {
    let opt = cx.scope(|cx, s| -> RResult<Option<String>> {
        let v = robigo_rtbuiltins::options::get_option(cx, s, b"papersize")?;
        let r = v.bind(cx);
        let s = r
            .as_vector::<Char<'_>>()
            .filter(|v| !v.is_empty())
            .map(|v| v.get(0))
            .filter(|&c| c != cx.na_string())
            .map(|c| String::from_utf8_lossy(c.bytes()).into_owned())
            .filter(|s| !s.is_empty());
        Ok(s)
    });
    if let Ok(Some(p)) = opt {
        return p;
    }
    "a4".to_owned()
}

// ---- Type1FontInUse / CIDFontInUse .Call entry points ----------------------

fn font_in_use_common(name: Sexp, is_pdf: Sexp, is_cid: bool) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let nr = Ref::from_sexp(name, cx);
            if nr.sexptype() != STRSXP || nr.len().unwrap_or(0) > 1 {
                return Err(cx.error("invalid font name or more than one font name"));
            }
            let font_name = if nr.len().unwrap_or(0) == 0 {
                String::new()
            } else {
                let c = nr.as_vector::<Char<'_>>().unwrap().get(0);
                String::from_utf8_lossy(c.bytes()).into_owned()
            };
            let pdf_flag = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(is_pdf, cx)) != 0;
            let in_use = state(cx).is_font_in_use(pdf_flag, is_cid, &font_name);
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(i32::from(in_use))])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.Call(C_Type1FontInUse, name, isPDF)`.
// R: devPS.c:Type1FontInUse
pub(super) extern "C" fn type1_font_in_use(name: Sexp, is_pdf: Sexp) -> Sexp {
    font_in_use_common(name, is_pdf, false)
}

/// `.Call(C_CIDFontInUse, name, isPDF)`.
// R: devPS.c:CIDFontInUse
pub(super) extern "C" fn cid_font_in_use(name: Sexp, is_pdf: Sexp) -> Sexp {
    font_in_use_common(name, is_pdf, true)
}

/// Validate `fonts` argument (`NULL` or character vector) and extract font names.
pub(crate) fn extract_fonts_arg(cx: &mut Cx, s: Sexp, call_name: &str) -> RResult<Vec<String>> {
    // SAFETY: `s` is a live SEXP.
    let r = unsafe { Ref::from_sexp(s, cx) };
    if r.sexptype() == NILSXP {
        return Ok(Vec::new());
    }
    if r.sexptype() != STRSXP {
        return Err(cx.error(&format!("invalid 'fonts' parameter in {call_name}")));
    }
    let v = r.as_vector::<Char<'_>>().unwrap();
    Ok((0..v.len()).map(|i| String::from_utf8_lossy(v.get(i).bytes()).into_owned()).collect())
}
