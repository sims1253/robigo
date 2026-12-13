//! Pure-Rust GNU gettext `.mo` catalog reader, `Plural-Forms` evaluator,
//! `l10nflist` locale expansion, and translated C format-string formatter.
//!
//! Used by `robigo-rtcore`'s per-isolate NLS layer so message translation
//! follows `LC_MESSAGES` and `LANGUAGE` without touching process-global
//! `libintl` state or calling `unsafe` FFI.

use std::cmp::Ordering;

const MO_MAGIC_LE: u32 = 0x9504_12de;
const MO_MAGIC_BE: u32 = 0xde12_0495;

/// A parsed GNU gettext `.mo` message catalog.
#[derive(Debug)]
pub struct MoCatalog {
    bytes: Vec<u8>,
    big_endian: bool,
    nstrings: usize,
    orig_table: usize,
    trans_table: usize,
    nplurals: usize,
    plural_expr: PluralExpr,
    charset: Option<String>,
}

impl MoCatalog {
    /// Parse a GNU `.mo` binary file. Returns `None` if the header or string
    /// tables are malformed or out of bounds.
    pub fn parse(bytes: Vec<u8>) -> Option<MoCatalog> {
        if bytes.len() < 28 {
            return None;
        }
        let magic = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
        let big_endian = match magic {
            MO_MAGIC_LE => false,
            MO_MAGIC_BE => true,
            _ => return None,
        };
        let read_u32 = |off: usize| -> Option<u32> {
            let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
            Some(if big_endian { u32::from_be_bytes(slice) } else { u32::from_le_bytes(slice) })
        };
        let revision = read_u32(4)?;
        if (revision >> 16) > 1 {
            return None;
        }
        let nstrings = read_u32(8)? as usize;
        let orig_table = read_u32(12)? as usize;
        let trans_table = read_u32(16)? as usize;
        let table_bytes = nstrings.checked_mul(8)?;
        if orig_table.checked_add(table_bytes)? > bytes.len() || trans_table.checked_add(table_bytes)? > bytes.len() {
            return None;
        }
        // Validate every entry's byte range once up front so lookups never fail on bounds.
        for i in 0..nstrings {
            let (ol, oo) = (read_u32(orig_table + i * 8)? as usize, read_u32(orig_table + i * 8 + 4)? as usize);
            let (tl, to) = (read_u32(trans_table + i * 8)? as usize, read_u32(trans_table + i * 8 + 4)? as usize);
            if oo.checked_add(ol)? > bytes.len() || to.checked_add(tl)? > bytes.len() {
                return None;
            }
        }
        let mut cat = MoCatalog {
            bytes,
            big_endian,
            nstrings,
            orig_table,
            trans_table,
            nplurals: 2,
            plural_expr: PluralExpr::default_germanic(),
            charset: None,
        };
        if let Some(hdr_str) = cat.raw_lookup(b"").map(|h| String::from_utf8_lossy(h).into_owned()) {
            for line in hdr_str.lines() {
                if let Some(rest) = strip_ascii_ci_prefix(line, "content-type:") {
                    for part in rest.split(';') {
                        if let Some(cs) = strip_ascii_ci_prefix(part.trim(), "charset=") {
                            let cs = cs.trim();
                            if !cs.is_empty() {
                                cat.charset = Some(cs.to_string());
                            }
                        }
                    }
                } else if let Some(rest) = strip_ascii_ci_prefix(line, "plural-forms:")
                    && let Some((np, expr)) = parse_plural_forms(rest)
                {
                    cat.nplurals = np;
                    cat.plural_expr = expr;
                }
            }
        }
        Some(cat)
    }

    /// The catalog's declared `charset=` from its `Content-Type` header, if any.
    pub fn charset(&self) -> Option<&str> {
        self.charset.as_deref()
    }

    /// Look up a singular `msgid`. Empty `msgid` or an empty translation
    /// returns `None` (the caller keeps the original message).
    pub fn lookup(&self, msgid: &[u8]) -> Option<&[u8]> {
        if msgid.is_empty() {
            return None;
        }
        let tr = self.raw_lookup(msgid)?;
        // GNU .mo entries with a plural store `form0\0form1\0...`; singular
        // lookup returns the first NUL-delimited form.
        let first = tr.split(|&b| b == 0).next().unwrap_or(b"");
        (!first.is_empty()).then_some(first)
    }

    /// Look up a plural `(msg1, msg2, n)` translation.
    pub fn lookup_plural(&self, msg1: &[u8], _msg2: &[u8], n: u64) -> Option<&[u8]> {
        if msg1.is_empty() {
            return None;
        }
        // GNU msgfmt sorts original entries by `strcmp` on the NUL-terminated
        // singular key (`msg1\0msg2` compares equal to `msg1` in `strcmp`).
        let tr = self.raw_lookup(msg1)?;
        if tr.is_empty() {
            return None;
        }
        let idx = self.plural_expr.eval(n);
        let idx = if self.nplurals > 0 && idx < self.nplurals { idx } else { 0 };
        let mut forms = tr.split(|&b| b == 0);
        let chosen = forms.nth(idx).or_else(|| tr.split(|&b| b == 0).next())?;
        (!chosen.is_empty()).then_some(chosen)
    }

    fn read_u32(&self, off: usize) -> u32 {
        let slice: [u8; 4] = self.bytes[off..off + 4].try_into().unwrap();
        if self.big_endian { u32::from_be_bytes(slice) } else { u32::from_le_bytes(slice) }
    }

    fn orig_at(&self, idx: usize) -> &[u8] {
        let off = self.orig_table + idx * 8;
        let len = self.read_u32(off) as usize;
        let pos = self.read_u32(off + 4) as usize;
        &self.bytes[pos..pos + len]
    }

    fn trans_at(&self, idx: usize) -> &[u8] {
        let off = self.trans_table + idx * 8;
        let len = self.read_u32(off) as usize;
        let pos = self.read_u32(off + 4) as usize;
        &self.bytes[pos..pos + len]
    }

    /// Binary search comparing the singular portion (up to the first NUL) of
    /// each `.mo` original string against `key`, matching GNU libintl's `strcmp`.
    fn raw_lookup(&self, key: &[u8]) -> Option<&[u8]> {
        let mut lo = 0usize;
        let mut hi = self.nstrings;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let orig = self.orig_at(mid);
            let singular = orig.split(|&b| b == 0).next().unwrap_or(orig);
            match singular.cmp(key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(self.trans_at(mid)),
            }
        }
        None
    }
}

fn strip_ascii_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Whether `lc_messages` is a POSIX/C locale (`C`, `POSIX`, `C.UTF-8`, `C.utf8`,
/// etc.). POSIX 1003.1-2024 and GNU gettext suppress translation and ignore
/// `LANGUAGE` whenever `LC_MESSAGES` is a C/POSIX locale.
pub fn is_c_locale(lc_messages: &[u8]) -> bool {
    lc_messages.is_empty()
        || lc_messages == b"C"
        || lc_messages == b"POSIX"
        || lc_messages.starts_with(b"C.")
        || lc_messages.starts_with(b"POSIX.")
}

/// Compute the ordered list of message-catalog locale directory names to try
/// for `lc_messages` and optional `LANGUAGE` environment variable, following
/// GNU libintl's `dcigettext` / `l10nflist` priority rules.
///
/// Returns an empty list when `lc_messages` is a C/POSIX locale (even if
/// `LANGUAGE` is set), or when `LANGUAGE` starts with `C`/`POSIX`.
pub fn locale_candidates(lc_messages: &[u8], language_env: Option<&[u8]>) -> Vec<String> {
    if is_c_locale(lc_messages) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push_expanded = |spec: &str| {
        for cand in expand_locale(spec) {
            if !out.contains(&cand) {
                out.push(cand);
            }
        }
    };
    if let Some(lang) = language_env
        && !lang.is_empty()
    {
        let lang_str = String::from_utf8_lossy(lang);
        for part in lang_str.split(':') {
            if part.is_empty() {
                continue;
            }
            if part == "C" || part == "POSIX" {
                break;
            }
            push_expanded(part);
        }
        return out;
    }
    let lc_str = String::from_utf8_lossy(lc_messages);
    push_expanded(&lc_str);
    out
}

/// Expand one locale name `lang[_TERRITORY][.codeset][@modifier]` in glibc
/// `l10nflist` priority order (stripping `.codeset`).
fn expand_locale(spec: &str) -> Vec<String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Vec::new();
    }
    let (before_at, modifier) = match spec.split_once('@') {
        Some((a, m)) if !m.is_empty() => (a, Some(m)),
        Some((a, _)) => (a, None),
        None => (spec, None),
    };
    let base = match before_at.split_once('.') {
        Some((b, _)) => b,
        None => before_at,
    };
    let (lang, terr) = match base.split_once('_') {
        Some((l, t)) if !t.is_empty() => (l, Some(t)),
        Some((l, _)) => (l, None),
        None => (base, None),
    };
    if lang.is_empty() {
        return Vec::new();
    }
    let mut cands = Vec::with_capacity(4);
    if let (Some(t), Some(m)) = (terr, modifier) {
        cands.push(format!("{lang}_{t}@{m}"));
    }
    if let Some(t) = terr {
        cands.push(format!("{lang}_{t}"));
    }
    if let Some(m) = modifier {
        cands.push(format!("{lang}@{m}"));
    }
    cands.push(lang.to_string());
    cands
}

/// Substitute sequential (`%s`, `%d`, `%ld`, ...) or POSIX positional
/// (`%1$s`, `%2$d`, ...) format specifiers in a translated C message template
/// with pre-formatted byte slices. Unmatched or out-of-range specifiers are
/// emitted verbatim so a malformed catalog can never panic.
pub fn format_c_template(fmt: &[u8], args: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(fmt.len() + args.iter().map(|a| a.len()).sum::<usize>());
    let mut i = 0;
    let mut next_arg = 0usize;
    while i < fmt.len() {
        if fmt[i] != b'%' {
            out.push(fmt[i]);
            i += 1;
            continue;
        }
        if i + 1 >= fmt.len() {
            out.push(b'%');
            break;
        }
        if fmt[i + 1] == b'%' {
            out.push(b'%');
            i += 2;
            continue;
        }
        let start = i;
        i += 1;
        // Optional positional index: digits followed by '$'.
        let mut pos_idx: Option<usize> = None;
        let dstart = i;
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            i += 1;
        }
        if i > dstart && i < fmt.len() && fmt[i] == b'$' {
            if let Ok(n) = std::str::from_utf8(&fmt[dstart..i]).unwrap_or("").parse::<usize>()
                && n >= 1
            {
                pos_idx = Some(n - 1);
            }
            i += 1;
        } else {
            i = dstart;
        }
        // Optional flags, width, precision, length modifiers.
        while i < fmt.len() && matches!(fmt[i], b'-' | b'+' | b' ' | b'#' | b'0') {
            i += 1;
        }
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            i += 1;
        }
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                i += 1;
            }
        }
        while i < fmt.len() && matches!(fmt[i], b'l' | b'h' | b'z' | b't' | b'j') {
            i += 1;
        }
        if i < fmt.len() && matches!(fmt[i], b's' | b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'f' | b'g' | b'e' | b'c')
        {
            i += 1;
            let idx = pos_idx.unwrap_or_else(|| {
                let cur = next_arg;
                next_arg += 1;
                cur
            });
            if let Some(arg) = args.get(idx) {
                out.extend_from_slice(arg);
            } else {
                out.extend_from_slice(&fmt[start..i]);
            }
        } else {
            out.extend_from_slice(&fmt[start..i]);
        }
    }
    out
}

// ---- Plural-Forms C expression parser & evaluator --------------------------

#[derive(Debug, Clone)]
enum PluralExpr {
    Const(u64),
    N,
    Not(Box<PluralExpr>),
    Bin(BinOp, Box<PluralExpr>, Box<PluralExpr>),
    Ternary(Box<PluralExpr>, Box<PluralExpr>, Box<PluralExpr>),
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl PluralExpr {
    fn default_germanic() -> PluralExpr {
        PluralExpr::Bin(BinOp::Ne, Box::new(PluralExpr::N), Box::new(PluralExpr::Const(1)))
    }

    fn eval(&self, n: u64) -> usize {
        self.eval_u64(n) as usize
    }

    fn eval_u64(&self, n: u64) -> u64 {
        match self {
            PluralExpr::Const(c) => *c,
            PluralExpr::N => n,
            PluralExpr::Not(e) => u64::from(e.eval_u64(n) == 0),
            PluralExpr::Bin(op, a, b) => match op {
                BinOp::Or => u64::from(a.eval_u64(n) != 0 || b.eval_u64(n) != 0),
                BinOp::And => u64::from(a.eval_u64(n) != 0 && b.eval_u64(n) != 0),
                BinOp::Eq => u64::from(a.eval_u64(n) == b.eval_u64(n)),
                BinOp::Ne => u64::from(a.eval_u64(n) != b.eval_u64(n)),
                BinOp::Lt => u64::from(a.eval_u64(n) < b.eval_u64(n)),
                BinOp::Le => u64::from(a.eval_u64(n) <= b.eval_u64(n)),
                BinOp::Gt => u64::from(a.eval_u64(n) > b.eval_u64(n)),
                BinOp::Ge => u64::from(a.eval_u64(n) >= b.eval_u64(n)),
                BinOp::Add => a.eval_u64(n).wrapping_add(b.eval_u64(n)),
                BinOp::Sub => a.eval_u64(n).wrapping_sub(b.eval_u64(n)),
                BinOp::Mul => a.eval_u64(n).wrapping_mul(b.eval_u64(n)),
                BinOp::Div => a.eval_u64(n).checked_div(b.eval_u64(n)).unwrap_or(0),
                BinOp::Rem => a.eval_u64(n).checked_rem(b.eval_u64(n)).unwrap_or(0),
            },
            PluralExpr::Ternary(c, t, f) => {
                if c.eval_u64(n) != 0 {
                    t.eval_u64(n)
                } else {
                    f.eval_u64(n)
                }
            }
        }
    }
}

fn parse_plural_forms(header_val: &str) -> Option<(usize, PluralExpr)> {
    let mut nplurals: Option<usize> = None;
    let mut plural_src: Option<&str> = None;
    for part in header_val.split(';') {
        let part = part.trim();
        if let Some(v) = strip_ascii_ci_prefix(part, "nplurals=") {
            nplurals = v.trim().parse().ok();
        } else if let Some(v) = strip_ascii_ci_prefix(part, "plural=") {
            plural_src = Some(v.trim());
        }
    }
    let np = nplurals?;
    let src = plural_src?;
    let mut p = PluralParser { s: src.as_bytes(), i: 0, depth: 0 };
    let expr = p.parse_ternary()?;
    p.skip_ws();
    if p.i != p.s.len() {
        return None;
    }
    Some((np, expr))
}

struct PluralParser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

impl<'a> PluralParser<'a> {
    const MAX_DEPTH: usize = 64;

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, tok: &[u8]) -> bool {
        self.skip_ws();
        if self.s[self.i..].starts_with(tok) {
            self.i += tok.len();
            true
        } else {
            false
        }
    }

    fn parse_ternary(&mut self) -> Option<PluralExpr> {
        if self.depth >= Self::MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let res = (|| {
            let cond = self.parse_or()?;
            if self.eat(b"?") {
                let t = self.parse_ternary()?;
                if !self.eat(b":") {
                    return None;
                }
                let f = self.parse_ternary()?;
                Some(PluralExpr::Ternary(Box::new(cond), Box::new(t), Box::new(f)))
            } else {
                Some(cond)
            }
        })();
        self.depth -= 1;
        res
    }

    fn parse_or(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_and()?;
        while self.eat(b"||") {
            let rhs = self.parse_and()?;
            lhs = PluralExpr::Bin(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_eq()?;
        while self.eat(b"&&") {
            let rhs = self.parse_eq()?;
            lhs = PluralExpr::Bin(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_rel()?;
        loop {
            let op = if self.eat(b"==") {
                BinOp::Eq
            } else if self.eat(b"!=") {
                BinOp::Ne
            } else {
                break;
            };
            let rhs = self.parse_rel()?;
            lhs = PluralExpr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = if self.eat(b"<=") {
                BinOp::Le
            } else if self.eat(b">=") {
                BinOp::Ge
            } else if self.eat(b"<") {
                BinOp::Lt
            } else if self.eat(b">") {
                BinOp::Gt
            } else {
                break;
            };
            let rhs = self.parse_add()?;
            lhs = PluralExpr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = if self.eat(b"+") {
                BinOp::Add
            } else if self.eat(b"-") {
                BinOp::Sub
            } else {
                break;
            };
            let rhs = self.parse_mul()?;
            lhs = PluralExpr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<PluralExpr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = if self.eat(b"*") {
                BinOp::Mul
            } else if self.eat(b"/") {
                BinOp::Div
            } else if self.eat(b"%") {
                BinOp::Rem
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            lhs = PluralExpr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<PluralExpr> {
        self.skip_ws();
        if self.i < self.s.len() && self.s[self.i] == b'!' && self.s.get(self.i + 1) != Some(&b'=') {
            self.i += 1;
            return Some(PluralExpr::Not(Box::new(self.parse_unary()?)));
        }
        if self.eat(b"(") {
            let inner = self.parse_ternary()?;
            if !self.eat(b")") {
                return None;
            }
            return Some(inner);
        }
        self.skip_ws();
        let b = *self.s.get(self.i)?;
        if b == b'n' {
            self.i += 1;
            return Some(PluralExpr::N);
        }
        if b.is_ascii_digit() {
            let start = self.i;
            while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                self.i += 1;
            }
            let val: u64 = std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()?;
            return Some(PluralExpr::Const(val));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_mo(entries: &[(&[u8], &[u8])], big_endian: bool) -> Vec<u8> {
        let mut sorted: Vec<(&[u8], &[u8])> = entries.to_vec();
        sorted.sort_by(|a, b| {
            let sa = a.0.split(|&c| c == 0).next().unwrap_or(a.0);
            let sb = b.0.split(|&c| c == 0).next().unwrap_or(b.0);
            sa.cmp(sb)
        });
        let n = sorted.len() as u32;
        let orig_off = 28u32;
        let trans_off = orig_off + n * 8;
        let mut data_off = trans_off + n * 8;
        let mut orig_meta = Vec::new();
        let mut trans_meta = Vec::new();
        let mut strings = Vec::new();
        for (k, _) in &sorted {
            orig_meta.push((k.len() as u32, data_off));
            strings.extend_from_slice(k);
            strings.push(0);
            data_off += k.len() as u32 + 1;
        }
        for (_, v) in &sorted {
            trans_meta.push((v.len() as u32, data_off));
            strings.extend_from_slice(v);
            strings.push(0);
            data_off += v.len() as u32 + 1;
        }
        let mut out = Vec::new();
        let push_u32 = |out: &mut Vec<u8>, v: u32| {
            if big_endian {
                out.extend_from_slice(&v.to_be_bytes());
            } else {
                out.extend_from_slice(&v.to_le_bytes());
            }
        };
        push_u32(&mut out, MO_MAGIC_LE);
        push_u32(&mut out, 0);
        push_u32(&mut out, n);
        push_u32(&mut out, orig_off);
        push_u32(&mut out, trans_off);
        push_u32(&mut out, 0);
        push_u32(&mut out, 0);
        for (l, o) in orig_meta {
            push_u32(&mut out, l);
            push_u32(&mut out, o);
        }
        for (l, o) in trans_meta {
            push_u32(&mut out, l);
            push_u32(&mut out, o);
        }
        out.extend_from_slice(&strings);
        out
    }

    #[test]
    fn mo_parse_lookup_le_and_be() {
        let hdr = b"Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=2; plural=(n != 1);\n";
        let entries: &[(&[u8], &[u8])] = &[
            (b"", hdr),
            (b"Error: ", b"Fehler: "),
            (b"unused argument %s\0unused arguments %s", b"unbenutztes Argument %s\0unbenutzte Argumente %s"),
        ];
        for be in [false, true] {
            let cat = MoCatalog::parse(build_mo(entries, be)).expect("valid mo");
            assert_eq!(cat.charset(), Some("UTF-8"));
            assert_eq!(cat.lookup(b"Error: "), Some(b"Fehler: ".as_slice()));
            assert_eq!(cat.lookup(b""), None);
            assert_eq!(cat.lookup(b"missing"), None);
            assert_eq!(
                cat.lookup_plural(b"unused argument %s", b"unused arguments %s", 1),
                Some(b"unbenutztes Argument %s".as_slice())
            );
            assert_eq!(
                cat.lookup_plural(b"unused argument %s", b"unused arguments %s", 2),
                Some(b"unbenutzte Argumente %s".as_slice())
            );
            assert_eq!(
                cat.lookup_plural(b"unused argument %s", b"unused arguments %s", 0),
                Some(b"unbenutzte Argumente %s".as_slice())
            );
        }
    }

    #[test]
    fn plural_forms_all_gnu_r_variants() {
        // Arabic (6 forms)
        let (np, ar) = parse_plural_forms(
            "nplurals=6; plural=n==0 ? 0 : n==1 ? 1 : n==2 ? 2 : n%100>=3 && n%100<=10 ? 3 : n%100>=11 ? 4 : 5;",
        )
        .unwrap();
        assert_eq!(np, 6);
        assert_eq!(ar.eval(0), 0);
        assert_eq!(ar.eval(1), 1);
        assert_eq!(ar.eval(2), 2);
        assert_eq!(ar.eval(5), 3);
        assert_eq!(ar.eval(11), 4);
        assert_eq!(ar.eval(100), 5);
        // Polish / Russian (3 forms)
        let (np, ru) = parse_plural_forms(
            "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);",
        )
        .unwrap();
        assert_eq!(np, 3);
        assert_eq!(ru.eval(1), 0);
        assert_eq!(ru.eval(2), 1);
        assert_eq!(ru.eval(5), 2);
        assert_eq!(ru.eval(11), 2);
        assert_eq!(ru.eval(21), 0);
        assert_eq!(ru.eval(22), 1);
        // French (n > 1, no space after ';')
        let (np, fr) = parse_plural_forms("nplurals=2;plural=(n > 1);").unwrap();
        assert_eq!(np, 2);
        assert_eq!(fr.eval(0), 0);
        assert_eq!(fr.eval(1), 0);
        assert_eq!(fr.eval(2), 1);
    }

    #[test]
    fn locale_candidates_posix_and_l10nflist() {
        // C/POSIX locales ignore LANGUAGE.
        assert!(locale_candidates(b"C", Some(b"de")).is_empty());
        assert!(locale_candidates(b"POSIX", Some(b"de")).is_empty());
        assert!(locale_candidates(b"C.UTF-8", Some(b"de")).is_empty());
        assert!(locale_candidates(b"C.utf8", Some(b"de")).is_empty());

        // Non-C locale without LANGUAGE expands LC_MESSAGES.
        assert_eq!(locale_candidates(b"de_DE.UTF-8", None), vec!["de_DE", "de"]);
        assert_eq!(locale_candidates(b"en_GB.UTF-8@quot", None), vec!["en_GB@quot", "en_GB", "en@quot", "en"]);

        // LANGUAGE overrides LC_MESSAGES and stops at C/POSIX.
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"fr_CA:de:C:es")), vec!["fr_CA", "fr", "de"]);
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"en@quot")), vec!["en@quot", "en"]);
    }

    #[test]
    fn format_c_template_positional_and_sequential() {
        assert_eq!(
            format_c_template(b"Objekt '%s' mit Modus '%s' nicht gefunden", &[b"x", b"function"]),
            b"Objekt 'x' mit Modus 'function' nicht gefunden"
        );
        assert_eq!(format_c_template(b"%2$s needs %1$d (100%%)", &[b"3", b"foo"]), b"foo needs 3 (100%)");
    }
}
