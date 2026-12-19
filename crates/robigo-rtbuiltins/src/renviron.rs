//! Pure parser for GNU R's `Renviron` files (`Renviron.c:process_Renviron`),
//! shared by startup (`robigo-rtapi::renviron`) and `.Internal(readRenviron)`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

/// `fgets`' buffer (`BUF_SIZE`): a line longer than this, less one, is read
/// in pieces.
pub const BUF_SIZE: usize = 100000;
/// The warning's buffer (`MSG_SIZE`).
const MSG_SIZE: usize = 2048;

/// `isspace` in the C locale.
fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `rmspace`: `s` without leading and trailing white space.
// R: Renviron.c:rmspace
pub fn rmspace(s: &[u8]) -> &[u8] {
    let end = s.iter().rposition(|&b| !space(b)).map_or(0, |i| i + 1);
    let s = &s[..end];
    let start = s.iter().position(|&b| !space(b)).unwrap_or(s.len());
    &s[start..]
}

/// `subterm(s)`: a `${...}` term's value: the variable's if set (and, for
/// `:-`, not empty), else the default's, itself expanded so.
// R: Renviron.c:subterm
fn subterm(s: &[u8], get: &dyn Fn(&[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    if !s.starts_with(b"${") || s.last() != Some(&b'}') {
        return s.to_vec();
    }
    let s = rmspace(&s[2..s.len() - 1]);
    if s.is_empty() {
        return Vec::new();
    }
    let (name, rest, colon) = match s.iter().position(|&b| b == b'-') {
        Some(p) if p > 1 && s[p - 1] == b':' => (&s[..p - 1], Some(&s[p + 1..]), true),
        Some(p) => (&s[..p], Some(&s[p + 1..]), false),
        None => (s, None, false),
    };
    match get(name) {
        Some(v) if !colon || !v.is_empty() => v,
        _ => rest.map_or_else(Vec::new, |r| subterm(r, get)),
    }
}

/// `findRbrace(s)`: the `}` that closes the `{` before `s`.
// R: Renviron.c:findRbrace
fn find_rbrace(s: &[u8]) -> Option<usize> {
    let (mut nl, mut nr, mut p) = (0, 0, 0);
    let mut pr = 0;
    while nr <= nl {
        let pl = s[p..].iter().position(|&b| b == b'{').map(|i| p + i);
        pr = s[p..].iter().position(|&b| b == b'}').map(|i| p + i)?;
        match pl {
            Some(l) if l < pr => {
                p = l + 1;
                nl += 1;
            }
            _ => {
                p = pr + 1;
                nr += 1;
            }
        }
    }
    Some(pr)
}

/// `findterm(s)`: `s` with each `${...}` replaced by its value (`s` as it
/// is when the result would pass the buffer).
// R: Renviron.c:findterm
pub fn findterm(s: &[u8], get: &dyn Fn(&[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    let orig = s;
    let mut s = s;
    let mut ans = Vec::new();
    while let Some(p) = s.iter().position(|&b| b == b'$') {
        if s.get(p + 1) != Some(&b'{') {
            break;
        }
        let Some(q) = find_rbrace(&s[p + 2..]).map(|q| p + 2 + q) else { break };
        ans.extend_from_slice(&s[..p]);
        let r2 = subterm(&s[p..=q], get);
        if ans.len() + r2.len() >= BUF_SIZE {
            return orig.to_vec();
        }
        ans.extend_from_slice(&r2);
        s = &s[q + 1..];
    }
    if ans.len() + s.len() >= BUF_SIZE {
        return orig.to_vec();
    }
    ans.extend_from_slice(s);
    ans
}

/// `Putenv(a, b)`'s value: quotes around sections removed (a quote after
/// a backslash kept), outside them a backslash dropped (a doubled one kept
/// once, one before a newline dropped with it), inside them a backslash
/// before the quote character dropped.
// R: Renviron.c:Putenv
pub fn putenv_value(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let (mut inquote, mut quote) = (false, 0u8);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let prev = if i > 0 { b[i - 1] } else { 0 };
        if !inquote && (c == b'"' || c == b'\'') && (i == 0 || prev != b'\\') {
            inquote = true;
            quote = c;
        } else if inquote && c == quote && prev != b'\\' {
            inquote = false;
        } else if !inquote && c == b'\\' {
            match b.get(i + 1) {
                Some(b'\n') => i += 1,
                Some(b'\\') => out.push(c),
                _ => {}
            }
        } else if !(inquote && c == b'\\' && b.get(i + 1) == Some(&quote)) {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// `process_Renviron(filename)`: parse `filename`, calling `get` for `${VAR}`
/// lookups, `set(name, value)` for each binding, and `warn(msg)` for any
/// invalid-line or setenv warnings. Returns `false` if the file could not be
/// opened.
// R: Renviron.c:process_Renviron
pub fn read_renviron(
    filename: &[u8],
    get: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    set: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    warn: &mut dyn FnMut(&[u8]),
) -> bool {
    let Ok(data) = robigo_inputs::read(OsStr::from_bytes(filename)) else { return false };
    let line_prefix: &[u8] = b"\n      ";
    let ignored_msg: &[u8] = b"\n   They were ignored\n";
    let truncated_msg: &[u8] = b"[... truncated]";
    let too_long: &[u8] = b" (too long)";
    let mut msg: Vec<u8> = Vec::new();
    let mut errs = false;
    let mut pos = 0;
    let next = |pos: &mut usize| -> Option<(&[u8], bool)> {
        if *pos >= data.len() {
            return None;
        }
        let rest = &data[*pos..];
        let max = (BUF_SIZE - 1).min(rest.len());
        let n = rest[..max].iter().position(|&b| b == b'\n').map_or(max, |i| i + 1);
        let piece = &rest[..n];
        *pos += n;
        let complete = piece.contains(&b'\n') || (*pos >= data.len() && n < BUF_SIZE - 1);
        Some((piece, complete))
    };
    while let Some((piece, mut complete)) = next(&mut pos) {
        let piece = &piece[..piece.iter().position(|&b| b == 0).unwrap_or(piece.len())];
        let s = rmspace(piece);
        if s.is_empty() || s[0] == b'#' {
            continue;
        }
        let eq = s.iter().position(|&b| b == b'=');
        if eq.is_none() || !complete {
            if !errs {
                errs = true;
                msg = format!("\n   File {} contains invalid line(s)", String::from_utf8_lossy(filename)).into_bytes();
                msg.truncate(MSG_SIZE - 1);
            }
            if msg.len() + line_prefix.len() + s.len() + ignored_msg.len() < MSG_SIZE {
                msg.extend_from_slice(line_prefix);
                msg.extend_from_slice(s);
            } else if msg.len() + line_prefix.len() + 45 + truncated_msg.len() + ignored_msg.len() < MSG_SIZE {
                msg.extend_from_slice(line_prefix);
                msg.extend_from_slice(&s[..s.len().min(45)]);
                msg.extend_from_slice(truncated_msg);
            }
            if !complete {
                if msg.len() + too_long.len() + ignored_msg.len() < MSG_SIZE {
                    msg.extend_from_slice(too_long);
                }
                while !complete {
                    match next(&mut pos) {
                        Some((_, c)) => complete = c,
                        None => break,
                    }
                }
            }
            continue;
        }
        let eq = eq.unwrap();
        let lhs = rmspace(&s[..eq]);
        let rhs = findterm(rmspace(&s[eq + 1..]), get);
        if !lhs.is_empty() && !rhs.is_empty() && !set(lhs, &putenv_value(&rhs)) {
            warn(format!("problem in setting variable '{}' in Renviron", String::from_utf8_lossy(lhs)).as_bytes());
        }
    }
    if errs {
        if msg.len() + ignored_msg.len() < MSG_SIZE {
            msg.extend_from_slice(ignored_msg);
        }
        warn(&msg);
    }
    true
}
