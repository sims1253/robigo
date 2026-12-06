//! Pure-Rust port of GNU R's `tools/src/pdscan.c`: `package_dependencies_scan`.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};

#[cold]
fn scan_one(bytes: &[u8], enc: Encoding, out: &mut Vec<(Vec<u8>, Encoding)>) {
    let mut save = false;
    let mut q = 0u8;
    let mut beg = 0usize;
    for (i, &c) in bytes.iter().enumerate() {
        if save {
            if !c.is_ascii_alphanumeric() && c != b'.' {
                save = false;
                if !(q == b'R' && beg == i - 1) {
                    out.push((bytes[beg..i].to_vec(), enc));
                }
            }
        } else if c.is_ascii_alphabetic() {
            save = true;
            q = c;
            beg = i;
        }
    }
    if save && !(q == b'R' && beg == bytes.len() - 1) {
        out.push((bytes[beg..].to_vec(), enc));
    }
}

/// `.Call(C_package_dependencies_scan, x)`
// R: tools/src/pdscan.c:package_dependencies_scan
#[cold]
pub(crate) fn package_dependencies_scan(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character argument"));
    }
    let mut items: Vec<(Vec<u8>, Encoding)> = Vec::new();
    {
        let Some(v) = x.bind(cx).as_vector::<Char<'_>>() else {
            return Err(cx.error("unsupported ALTREP character vector"));
        };
        let na = cx.na_string();
        for i in 0..v.len() {
            let c = v.get(i);
            if c == na {
                continue;
            }
            scan_one(c.bytes(), c.enc(), &mut items);
        }
    }
    crate::memory::build(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(items.len())?;
        for (i, (bytes, enc)) in items.iter().enumerate() {
            let ch = cx.mk_char(bytes, *enc)?;
            out.set(i, ch);
        }
        Ok(out.finish().into())
    })
}
