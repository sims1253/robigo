//! Thin C-ABI shims and re-exports for `grDevices::afm`.
//!
//! Pure-Rust AFM/encoding/papersize implementation lives in `robigo_stdpkgs::grdevices::afm`.

use super::run_native;
use robigo_rtcore::{CSexp, Cx, RResult, Ref, Sexp};

pub(crate) use robigo_stdpkgs::grdevices::afm::{
    ColorModel, EncodingInfo, FontFamily, FontMetrics, OutputSink, default_papersize, format_page_filename,
    load_encoding, load_font_family, paper_size, rgb_to_cmyk, rgb_to_gray, utf8_to_sbcs,
};

pub(crate) fn opt_string_arg(cx: &Cx, s: Sexp) -> Option<String> {
    if s.is_null() || s == cx.nil().sexp() {
        return None;
    }
    // SAFETY: `s` is a live SEXP.
    let r = unsafe { Ref::from_sexp(s, cx) };
    robigo_stdpkgs::grdevices::afm::opt_string_arg_ref(cx, r)
}

pub(crate) fn extract_fonts_arg(cx: &mut Cx, s: Sexp, call_name: &str) -> RResult<Vec<String>> {
    // SAFETY: `s` is a live SEXP.
    let res = robigo_stdpkgs::grdevices::afm::extract_fonts_arg_ref(unsafe { Ref::from_sexp(s, cx) }, call_name);
    res.map_err(|msg| cx.error(&msg))
}

fn font_in_use_common(name: CSexp, is_pdf: CSexp, is_cid: bool) -> CSexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let nr = s.root(cx, Ref::from_sexp(name.into_sexp(), cx));
                let pr = s.root(cx, Ref::from_sexp(is_pdf.into_sexp(), cx));
                robigo_stdpkgs::grdevices::afm::font_in_use_impl(cx, s, nr, pr, is_cid)
            })
        })
    }
}

/// `.Call(C_Type1FontInUse, name, isPDF)`.
// R: devPS.c:Type1FontInUse
pub(super) extern "C" fn type1_font_in_use(name: CSexp, is_pdf: CSexp) -> CSexp {
    font_in_use_common(name, is_pdf, false)
}

/// `.Call(C_CIDFontInUse, name, isPDF)`.
// R: devPS.c:CIDFontInUse
pub(super) extern "C" fn cid_font_in_use(name: CSexp, is_pdf: CSexp) -> CSexp {
    font_in_use_common(name, is_pdf, true)
}
