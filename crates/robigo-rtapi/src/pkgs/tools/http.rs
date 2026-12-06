//! Pure-Rust port of GNU R's `tools/src/http.c`: `startHTTPD`, `stopHTTPD`,
//! and `remove_dot_segments_wrapper`.

use crate::errors::not_yet;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};

/// `.Call(C_startHTTPD, sIP, sPort)`
// R: tools/src/http.c:startHTTPD
#[cold]
pub(crate) fn start_httpd(cx: &mut Cx, _s: Scope<'_>, s_ip: Root<'_>, s_port: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let ip_ref = s_ip.bind(cx);
    if ip_ref.sexptype() != NILSXP && (ip_ref.sexptype() != STRSXP || ip_ref.len() != Some(1)) {
        return Err(cx.error("invalid bind address specification"));
    }
    let port = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, s_port)?;
    if !(0..=65535).contains(&port) {
        return Err(cx.error(&format!("Invalid port number {port}: should be in 0:65535, typically above 1024")));
    }
    Err(not_yet(cx, "the help server (extR_HTTPDCreate)"))
}

/// `.Call(C_stopHTTPD)`
// R: tools/src/http.c:stopHTTPD
#[cold]
pub(crate) fn stop_httpd(cx: &mut Cx, _s: Scope<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    Err(not_yet(cx, "the help server (extR_HTTPDStop)"))
}

/// RFC 3986 §5.2.4 `remove_dot_segments`.
// R: tools/src/http.c:remove_dot_segments
#[cold]
fn remove_dot_segments(input: &[u8]) -> Vec<u8> {
    let buf = input;
    let mut pos = 0usize;
    let mut end = buf.len();
    let mut out = Vec::with_capacity(input.len());

    while pos < end {
        let rest = &buf[pos..end];
        // A. prefix "../" or "./"
        if rest.starts_with(b"../") {
            pos += 3;
            continue;
        }
        if rest.starts_with(b"./") {
            pos += 2;
            continue;
        }
        // B. prefix "/./" or "/." at end
        if rest.starts_with(b"/./") {
            pos += 2;
            continue;
        }
        if rest == b"/." {
            end = pos + 1;
            continue;
        }
        // C. prefix "/../" or "/.." at end
        if rest.starts_with(b"/../") {
            pos += 3;
            while let Some(&last) = out.last() {
                out.pop();
                if last == b'/' {
                    break;
                }
            }
            continue;
        }
        if rest == b"/.." {
            end = pos + 1;
            while let Some(&last) = out.last() {
                out.pop();
                if last == b'/' {
                    break;
                }
            }
            continue;
        }
        // D. entire remaining input is "." or ".."
        if rest == b"." || rest == b".." {
            pos = end;
            continue;
        }
        // E. move first path segment (including initial '/' if any) to out
        if rest[0] == b'/' {
            out.push(b'/');
            pos += 1;
        }
        while pos < end && buf[pos] != b'/' {
            out.push(buf[pos]);
            pos += 1;
        }
    }
    out
}

/// `.Call(C_remove_dot_segments_wrapper, x)`
// R: tools/src/http.c:remove_dot_segments_wrapper
#[cold]
pub(crate) fn remove_dot_segments_wrapper(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character argument"));
    }
    let Some(v) = x.bind(cx).as_vector::<Char<'_>>() else {
        return Err(cx.error("unsupported ALTREP character vector"));
    };
    let n = v.len();
    let mut results: Vec<Option<(Vec<u8>, Encoding)>> = Vec::with_capacity(n);
    {
        let na = cx.na_string();
        for i in 0..n {
            let c = v.get(i);
            if c == na {
                results.push(None);
            } else {
                results.push(Some((remove_dot_segments(c.bytes()), c.enc())));
            }
        }
    }
    crate::memory::build(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, item) in results.iter().enumerate() {
            match item {
                Some((bytes, enc)) => {
                    let ch = cx.mk_char(bytes, *enc)?;
                    out.set(i, ch);
                }
                None => out.set(i, cx.na_string()),
            }
        }
        Ok(out.finish().into())
    })
}
