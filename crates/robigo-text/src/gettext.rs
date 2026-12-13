//! Pure-Rust GNU gettext `.mo` catalog reader, `Plural-Forms` evaluator,
//! and `l10nflist` locale expansion.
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

    /// Look up the complete raw (NUL-separated) translation entry for `msgid`.
    /// Empty `msgid` (the `.mo` header) returns `None`.
    pub fn lookup_raw(&self, msgid: &[u8]) -> Option<&[u8]> {
        if msgid.is_empty() {
            return None;
        }
        self.raw_lookup(msgid)
    }

    /// Look up the complete raw translation entry for `msgid`, including the
    /// `.mo` metadata header when `msgid` is empty (matching C `dgettext(d, "")`).
    pub fn lookup_raw_with_header(&self, msgid: &[u8]) -> Option<&[u8]> {
        self.raw_lookup(msgid)
    }

    /// Evaluate the catalog's `Plural-Forms` expression for `n`, clamped to
    /// `0..nplurals` (defaulting to `0` on out-of-range results).
    pub fn plural_index(&self, n: u64) -> usize {
        let idx = self.plural_expr.eval(n);
        if self.nplurals > 0 && idx < self.nplurals { idx } else { 0 }
    }

    /// Select the `idx`-th NUL-separated plural form from a converted entry,
    /// falling back to form 0 when `idx` exceeds the stored forms.
    pub fn select_form(entry: &[u8], idx: usize) -> &[u8] {
        entry.split(|&b| b == 0).nth(idx).unwrap_or_else(|| entry.split(|&b| b == 0).next().unwrap_or(b""))
    }

    /// Look up a singular `msgid`. Empty `msgid` (the `.mo` header) returns
    /// `None`; a present entry with an empty translation returns `Some(b"")`,
    /// matching GNU gettext.
    pub fn lookup(&self, msgid: &[u8]) -> Option<&[u8]> {
        let tr = self.lookup_raw(msgid)?;
        Some(Self::select_form(tr, 0))
    }

    /// Look up a plural `(msg1, msg2, n)` translation.
    pub fn lookup_plural(&self, msg1: &[u8], _msg2: &[u8], n: u64) -> Option<&[u8]> {
        let tr = self.lookup_raw(msg1)?;
        Some(Self::select_form(tr, self.plural_index(n)))
    }

    /// Read a 32-bit unsigned integer at `off`.
    /// Callers must pass an offset already bounds-checked by [`Self::parse`].
    fn read_u32(&self, off: usize) -> u32 {
        debug_assert!(off.checked_add(4).is_some_and(|end| end <= self.bytes.len()), "read_u32 out of bounds");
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
            if is_c_locale(part.as_bytes()) {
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

// GNU gettext component bitmasks (src/extra/intl/loadinfo.h).
const XPG_NORM_CODESET: u8 = 1;
const XPG_CODESET: u8 = 2;
const XPG_TERRITORY: u8 = 4;
const XPG_MODIFIER: u8 = 8;

/// Normalize a codeset name as GNU gettext's `_nl_normalize_codeset` does
/// (lowercase alphanumeric, prefixed with `"iso"` when all digits).
// R: src/extra/intl/l10nflist.c:_nl_normalize_codeset
fn normalize_codeset(codeset: &str) -> String {
    let mut only_digit = true;
    let mut digits_or_alpha = String::with_capacity(codeset.len());
    for b in codeset.bytes() {
        if b.is_ascii_alphabetic() {
            only_digit = false;
            digits_or_alpha.push((b as char).to_ascii_lowercase());
        } else if b.is_ascii_digit() {
            digits_or_alpha.push(b as char);
        }
    }
    if only_digit { format!("iso{digits_or_alpha}") } else { digits_or_alpha }
}

/// Expand one locale name `lang[_TERRITORY][.codeset][@modifier]` in GNU
/// gettext `_nl_explode_name` / `_nl_make_l10nflist` component-mask priority
/// order (modifier > territory > codeset > normalized codeset).
// R: src/extra/intl/explodename.c:_nl_explode_name, l10nflist.c:_nl_make_l10nflist
fn expand_locale(spec: &str) -> Vec<String> {
    let spec = spec.trim();
    // Reject path separators, NULs, and dot-segments so a locale name from
    // `LANGUAGE` / `LC_MESSAGES` can never traverse outside a bound catalog dir.
    if spec.is_empty() || spec == "." || spec == ".." || spec.contains(['/', '\\', '\0']) {
        return Vec::new();
    }
    let bytes = spec.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && !matches!(bytes[pos], b'_' | b'.' | b'@') {
        pos += 1;
    }
    let (language, territory, codeset, norm_codeset, modifier, mask) = if pos == 0 {
        // No leading language component: use entry verbatim (matches _nl_explode_name).
        (spec, None, None, None, None, 0u8)
    } else {
        let language = &spec[..pos];
        let mut mask = 0u8;
        let mut territory = None;
        let mut codeset = None;
        let mut norm_codeset = None;
        let mut modifier = None;
        if pos < bytes.len() && bytes[pos] == b'_' {
            pos += 1;
            let start = pos;
            while pos < bytes.len() && !matches!(bytes[pos], b'.' | b'@') {
                pos += 1;
            }
            if pos > start {
                territory = Some(&spec[start..pos]);
                mask |= XPG_TERRITORY;
            }
        }
        if pos < bytes.len() && bytes[pos] == b'.' {
            pos += 1;
            let start = pos;
            while pos < bytes.len() && bytes[pos] != b'@' {
                pos += 1;
            }
            if pos > start {
                let cs = &spec[start..pos];
                codeset = Some(cs);
                mask |= XPG_CODESET;
                let norm = normalize_codeset(cs);
                if norm != cs {
                    norm_codeset = Some(norm);
                    mask |= XPG_NORM_CODESET;
                }
            }
        }
        if pos < bytes.len() && bytes[pos] == b'@' {
            pos += 1;
            if pos < bytes.len() {
                modifier = Some(&spec[pos..]);
                mask |= XPG_MODIFIER;
            }
        }
        (language, territory, codeset, norm_codeset, modifier, mask)
    };
    let mut cands = Vec::new();
    for cnt in (0..=mask).rev() {
        if (cnt & !mask) != 0 {
            continue;
        }
        if (cnt & XPG_CODESET) != 0 && (cnt & XPG_NORM_CODESET) != 0 {
            continue;
        }
        let mut s = String::from(language);
        if (cnt & XPG_TERRITORY) != 0
            && let Some(t) = territory
        {
            s.push('_');
            s.push_str(t);
        }
        if (cnt & XPG_CODESET) != 0
            && let Some(cs) = codeset
        {
            s.push('.');
            s.push_str(cs);
        }
        if (cnt & XPG_NORM_CODESET) != 0
            && let Some(ref ncs) = norm_codeset
        {
            s.push('.');
            s.push_str(ncs);
        }
        if (cnt & XPG_MODIFIER) != 0
            && let Some(m) = modifier
        {
            s.push('@');
            s.push_str(m);
        }
        cands.push(s);
    }
    cands
}

// ---- Plural-Forms C expression parser & iterative evaluator ----------------

#[derive(Debug, Clone, Copy)]
enum PluralNode {
    Const(u64),
    N,
    Not(usize),
    Bin(BinOp, usize, usize),
    Ternary(usize, usize, usize),
}

#[derive(Debug, Clone)]
struct PluralExpr {
    nodes: Vec<PluralNode>,
    root: usize,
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
        PluralExpr { nodes: vec![PluralNode::N, PluralNode::Const(1), PluralNode::Bin(BinOp::Ne, 0, 1)], root: 2 }
    }

    fn eval(&self, n: u64) -> usize {
        self.eval_u64(n) as usize
    }

    fn eval_u64(&self, n: u64) -> u64 {
        enum Step {
            Eval(usize),
            Not,
            Bin(BinOp),
            ShortOr(usize),
            ShortAnd(usize),
            Boolify,
            Ternary(usize, usize),
        }
        let mut steps = Vec::with_capacity(32);
        let mut vals: Vec<u64> = Vec::with_capacity(32);
        steps.push(Step::Eval(self.root));
        while let Some(step) = steps.pop() {
            match step {
                Step::Eval(idx) => match self.nodes[idx] {
                    PluralNode::Const(c) => vals.push(c),
                    PluralNode::N => vals.push(n),
                    PluralNode::Not(a) => {
                        steps.push(Step::Not);
                        steps.push(Step::Eval(a));
                    }
                    PluralNode::Bin(BinOp::Or, a, b) => {
                        steps.push(Step::ShortOr(b));
                        steps.push(Step::Eval(a));
                    }
                    PluralNode::Bin(BinOp::And, a, b) => {
                        steps.push(Step::ShortAnd(b));
                        steps.push(Step::Eval(a));
                    }
                    PluralNode::Bin(op, a, b) => {
                        steps.push(Step::Bin(op));
                        steps.push(Step::Eval(b));
                        steps.push(Step::Eval(a));
                    }
                    PluralNode::Ternary(c, t, f) => {
                        steps.push(Step::Ternary(t, f));
                        steps.push(Step::Eval(c));
                    }
                },
                Step::Not => {
                    let a = vals.pop().unwrap_or(0);
                    vals.push(u64::from(a == 0));
                }
                Step::Boolify => {
                    let a = vals.pop().unwrap_or(0);
                    vals.push(u64::from(a != 0));
                }
                Step::ShortOr(rhs) => {
                    let a = vals.pop().unwrap_or(0);
                    if a != 0 {
                        vals.push(1);
                    } else {
                        steps.push(Step::Boolify);
                        steps.push(Step::Eval(rhs));
                    }
                }
                Step::ShortAnd(rhs) => {
                    let a = vals.pop().unwrap_or(0);
                    if a == 0 {
                        vals.push(0);
                    } else {
                        steps.push(Step::Boolify);
                        steps.push(Step::Eval(rhs));
                    }
                }
                Step::Bin(op) => {
                    let b = vals.pop().unwrap_or(0);
                    let a = vals.pop().unwrap_or(0);
                    let r = match op {
                        BinOp::Or => u64::from(a != 0 || b != 0),
                        BinOp::And => u64::from(a != 0 && b != 0),
                        BinOp::Eq => u64::from(a == b),
                        BinOp::Ne => u64::from(a != b),
                        BinOp::Lt => u64::from(a < b),
                        BinOp::Le => u64::from(a <= b),
                        BinOp::Gt => u64::from(a > b),
                        BinOp::Ge => u64::from(a >= b),
                        BinOp::Add => a.wrapping_add(b),
                        BinOp::Sub => a.wrapping_sub(b),
                        BinOp::Mul => a.wrapping_mul(b),
                        BinOp::Div => a.checked_div(b).unwrap_or(0),
                        BinOp::Rem => a.checked_rem(b).unwrap_or(0),
                    };
                    vals.push(r);
                }
                Step::Ternary(t, f) => {
                    let c = vals.pop().unwrap_or(0);
                    steps.push(Step::Eval(if c != 0 { t } else { f }));
                }
            }
        }
        vals.pop().unwrap_or(0)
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
    let mut p = PluralParser { s: src.as_bytes(), i: 0, depth: 0, nodes: Vec::new() };
    let root = p.parse_ternary()?;
    p.skip_ws();
    if p.i != p.s.len() {
        return None;
    }
    Some((np, PluralExpr { nodes: p.nodes, root }))
}

struct PluralParser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
    nodes: Vec<PluralNode>,
}

impl<'a> PluralParser<'a> {
    const MAX_DEPTH: usize = 64;
    const MAX_NODES: usize = 1024;

    fn push(&mut self, node: PluralNode) -> Option<usize> {
        if self.nodes.len() >= Self::MAX_NODES {
            return None;
        }
        let idx = self.nodes.len();
        self.nodes.push(node);
        Some(idx)
    }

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

    fn parse_ternary(&mut self) -> Option<usize> {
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
                self.push(PluralNode::Ternary(cond, t, f))
            } else {
                Some(cond)
            }
        })();
        self.depth -= 1;
        res
    }

    fn parse_or(&mut self) -> Option<usize> {
        let mut lhs = self.parse_and()?;
        while self.eat(b"||") {
            let rhs = self.parse_and()?;
            lhs = self.push(PluralNode::Bin(BinOp::Or, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<usize> {
        let mut lhs = self.parse_eq()?;
        while self.eat(b"&&") {
            let rhs = self.parse_eq()?;
            lhs = self.push(PluralNode::Bin(BinOp::And, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<usize> {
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
            lhs = self.push(PluralNode::Bin(op, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<usize> {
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
            lhs = self.push(PluralNode::Bin(op, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<usize> {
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
            lhs = self.push(PluralNode::Bin(op, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<usize> {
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
            lhs = self.push(PluralNode::Bin(op, lhs, rhs))?;
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<usize> {
        if self.depth >= Self::MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let res = (|| {
            self.skip_ws();
            if self.i < self.s.len() && self.s[self.i] == b'!' && self.s.get(self.i + 1) != Some(&b'=') {
                self.i += 1;
                let inner = self.parse_unary()?;
                return self.push(PluralNode::Not(inner));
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
                return self.push(PluralNode::N);
            }
            if b.is_ascii_digit() {
                let start = self.i;
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    self.i += 1;
                }
                let val: u64 = std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()?;
                return self.push(PluralNode::Const(val));
            }
            None
        })();
        self.depth -= 1;
        res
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
            (b"empty", b""),
            (b"one\0many", b"eins\0"),
            (b"unused argument %s\0unused arguments %s", b"unbenutztes Argument %s\0unbenutzte Argumente %s"),
        ];
        for be in [false, true] {
            let cat = MoCatalog::parse(build_mo(entries, be)).expect("valid mo");
            assert_eq!(cat.charset(), Some("UTF-8"));
            assert_eq!(cat.lookup(b"Error: "), Some(b"Fehler: ".as_slice()));
            assert_eq!(cat.lookup(b""), None);
            assert_eq!(cat.lookup(b"missing"), None);
            // Present empty translations return Some(b""), distinct from missing.
            assert_eq!(cat.lookup(b"empty"), Some(b"".as_slice()));
            assert_eq!(cat.lookup_plural(b"one", b"many", 1), Some(b"eins".as_slice()));
            assert_eq!(cat.lookup_plural(b"one", b"many", 2), Some(b"".as_slice()));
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
        // Deeply nested unary and long binary chains stay bounded and never overflow.
        let deep_unary = format!("nplurals=2; plural={}n;", "!".repeat(100));
        assert!(parse_plural_forms(&deep_unary).is_none());
        let long_chain = format!("nplurals=2; plural={};", vec!["n"; 600].join("+"));
        assert!(parse_plural_forms(&long_chain).is_none());
        let valid_chain = format!("nplurals=2; plural={};", vec!["1"; 100].join("+"));
        let (_, chain_expr) = parse_plural_forms(&valid_chain).unwrap();
        assert_eq!(chain_expr.eval(0), 100);
    }

    #[test]
    fn locale_candidates_posix_and_l10nflist() {
        // C/POSIX locales ignore LANGUAGE.
        assert!(locale_candidates(b"C", Some(b"de")).is_empty());
        assert!(locale_candidates(b"POSIX", Some(b"de")).is_empty());
        assert!(locale_candidates(b"C.UTF-8", Some(b"de")).is_empty());
        assert!(locale_candidates(b"C.utf8", Some(b"de")).is_empty());

        // Non-C locale without LANGUAGE expands LC_MESSAGES in l10nflist order:
        // codeset & normalized codeset included, modifier precedes territory.
        assert_eq!(
            locale_candidates(b"de_DE.UTF-8", None),
            vec!["de_DE.UTF-8", "de_DE.utf8", "de_DE", "de.UTF-8", "de.utf8", "de"]
        );
        assert_eq!(locale_candidates(b"de_DE@foo", None), vec!["de_DE@foo", "de@foo", "de_DE", "de"]);
        assert_eq!(
            locale_candidates(b"en_GB.UTF-8@quot", None),
            vec![
                "en_GB.UTF-8@quot",
                "en_GB.utf8@quot",
                "en_GB@quot",
                "en.UTF-8@quot",
                "en.utf8@quot",
                "en@quot",
                "en_GB.UTF-8",
                "en_GB.utf8",
                "en_GB",
                "en.UTF-8",
                "en.utf8",
                "en",
            ]
        );

        // LANGUAGE overrides LC_MESSAGES and stops at any C/POSIX variant.
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"fr_CA:de:C:es")), vec!["fr_CA", "fr", "de"]);
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"C.UTF-8:de")), Vec::<String>::new());
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"de:POSIX.UTF-8:fr")), vec!["de"]);
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"en@quot")), vec!["en@quot", "en"]);

        // Path-like specs cannot escape a bound catalog directory.
        assert!(locale_candidates(b"en_US.UTF-8", Some(b"/tmp/evil:../de:de/..:a\\b:.:..")).is_empty());
        assert_eq!(locale_candidates(b"en_US.UTF-8", Some(b"../evil:de")), vec!["de"]);
    }
}
