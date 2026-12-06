//! Pure-Rust port of GNU R's `tools/src/getfmts.c`: `getfmts`.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};

const MAXLINE: usize = 8192; // MAXELTSIZE
const MAXNARGS: usize = 100;

/// `.Call(C_getfmts, format)`
// R: tools/src/getfmts.c:getfmts
#[cold]
pub(crate) fn getfmts(cx: &mut Cx, s: Scope<'_>, format: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let fmt_res = {
        let r = format.bind(cx);
        if r.sexptype() != STRSXP {
            Err("'fmt' is not a character vector".to_owned())
        } else {
            let v = r.as_vector::<Char<'_>>().unwrap();
            if v.len() != 1 {
                Err("'fmt' must be length 1".to_owned())
            } else {
                let c = v.get(0);
                if c.enc() == Encoding::Utf8 {
                    robigo_rtbuiltins::text::to_utf8(robigo_rtbuiltins::coerce::text(c), cx.locale())
                        .map(|b| b.into_owned())
                        .map_err(|m| m.to_string())
                } else {
                    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                        .map(|b| b.into_owned())
                        .map_err(|m| m.to_string())
                }
            }
        }
    };
    let fmt_bytes = match fmt_res {
        Ok(b) => b,
        Err(m) => return Err(cx.error(&m)),
    };

    let n = fmt_bytes.len();
    if n > MAXLINE {
        return Err(cx.error(&format!("'fmt' length exceeds maximal format length {MAXLINE}")));
    }

    let mut slots: Vec<Vec<u8>> = vec![Vec::new(); MAXNARGS];
    let mut maxlen: usize = 0;
    let mut cur: usize = 0;
    let mut cnt: usize = 0;

    while cur < n {
        if fmt_bytes[cur] == b'%' {
            if cur + 1 < n && fmt_bytes[cur + 1] == b'%' {
                cur += 2;
                continue;
            }
            // strcspn(curFormat + 1, "diosfeEgGxXaAcupn") + 2
            let rest = &fmt_bytes[cur + 1..];
            let offset = rest.iter().position(|b| b"diosfeEgGxXaAcupn".contains(b)).unwrap_or(rest.len());
            let chunk = offset + 2;
            if cur + chunk > n {
                let tail = String::from_utf8_lossy(&fmt_bytes[cur..]);
                return Err(cx.error(&format!("unrecognised format specification '{tail}'")));
            }
            let mut fmt = fmt_bytes[cur..cur + chunk].to_vec();
            cur += chunk;

            // Check for %n$ or %nn$
            let mut nthis: Option<usize> = None;
            if fmt.len() > 3 && (b'1'..=b'9').contains(&fmt[1]) {
                let v = (fmt[1] - b'0') as usize;
                if fmt[2] == b'$' {
                    nthis = Some(v - 1);
                    fmt.drain(1..3);
                } else if fmt[2].is_ascii_digit() && fmt[3] == b'$' {
                    let v = 10 * v + (fmt[2] - b'0') as usize;
                    nthis = Some(v - 1);
                    fmt.drain(1..4);
                }
            }

            // Check for '*'
            if let Some(star_pos) = fmt.iter().position(|&b| b == b'*') {
                let mut nstar: Option<usize> = None;
                let after = &fmt[star_pos..];
                if after.len() > 3 && (b'1'..=b'9').contains(&after[1]) {
                    let v = (after[1] - b'0') as usize;
                    if after[2] == b'$' {
                        nstar = Some(v - 1);
                        fmt.drain(star_pos + 1..star_pos + 3);
                    } else if after[2].is_ascii_digit() && after[3] == b'$' {
                        let v = 10 * v + (after[2] - b'0') as usize;
                        nstar = Some(v - 1);
                        fmt.drain(star_pos + 1..star_pos + 4);
                    }
                }
                let idx = match nstar {
                    Some(i) => i,
                    None => {
                        let i = cnt;
                        cnt += 1;
                        i
                    }
                };
                if fmt[star_pos + 1..].contains(&b'*') {
                    return Err(cx.error("at most one asterisk '*' is supported in each conversion specification"));
                }
                if idx >= MAXNARGS {
                    return Err(cx.error(&format!("only {MAXNARGS} arguments are allowed")));
                }
                maxlen = maxlen.max(idx + 1);
                slots[idx] = b"*".to_vec();
            }

            if fmt.last() != Some(&b'%') {
                let idx = match nthis {
                    Some(i) => i,
                    None => {
                        let i = cnt;
                        cnt += 1;
                        i
                    }
                };
                if idx >= MAXNARGS {
                    return Err(cx.error(&format!("only {MAXNARGS} arguments are allowed")));
                }
                maxlen = maxlen.max(idx + 1);
                slots[idx] = fmt;
            }
        } else {
            let rest = &fmt_bytes[cur..];
            let chunk = rest.iter().position(|&b| b == b'%').unwrap_or(rest.len());
            cur += chunk;
        }
    }

    crate::memory::build(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(maxlen)?;
        for (i, item) in slots.iter().take(maxlen).enumerate() {
            let ch = cx.mk_char(item, Encoding::Native)?;
            out.set(i, ch);
        }
        Ok(out.finish().into())
    })
}
