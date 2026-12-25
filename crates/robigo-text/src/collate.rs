//! GNU R's `Scollate` where its ICU collator is the root one (the oracle's
//! `C.UTF-8`; util.c:Scollate): `ucol_strcollIter` of two UTF-8 strings
//! with ICU's default attributes (tertiary strength, non-ignorable, no case
//! level, normalization off), through ICU4X's collator over ICU 76.1's root
//! data (`robigo-collate-data`).
//!
//! ICU4X reads its input through NFD and cannot turn that off. ICU with
//! normalization off reads it as it is, which orders text in FCD form (UTN
//! #5; NFC and NFD text are FCD) as NFD does, and other text otherwise: GNU
//! R 4.6.2 says `"a\u0301\u0323" < "a\u0323\u0301"`, two canonically
//! equivalent strings ICU4X calls equal. So [`root_strcoll`] orders FCD
//! strings only.

use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::options::CollatorOptions;
use icu_collator::{Collator, CollatorBorrowed};
use icu_normalizer::properties::{
    CanonicalCombiningClassMap, CanonicalCombiningClassMapBorrowed, CanonicalDecomposition,
    CanonicalDecompositionBorrowed, Decomposed,
};

/// A string [`root_strcoll`] cannot order as ICU does: it is not in FCD form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotFcd;

/// The root collator and the NFD data its FCD check reads, built once.
struct Root {
    collator: CollatorBorrowed<'static>,
    decomposition: CanonicalDecompositionBorrowed<'static>,
    ccc: CanonicalCombiningClassMapBorrowed<'static>,
}

static ROOT: LazyLock<Root> = LazyLock::new(|| {
    let data = robigo_collate_data::Root;
    // the owned values hold references to the baked data; leaked once, they
    // lend 'static borrows
    let collator = Collator::try_new_unstable(&data, Default::default(), CollatorOptions::default())
        .expect("robigo-collate-data holds the root collation");
    let decomposition = CanonicalDecomposition::try_new_unstable(&data).expect("robigo-collate-data holds NFD");
    let ccc = CanonicalCombiningClassMap::try_new_unstable(&data).expect("robigo-collate-data holds NFD");
    Root {
        collator: Box::leak(Box::new(collator)).as_borrowed(),
        decomposition: Box::leak(Box::new(decomposition)).as_borrowed(),
        ccc: Box::leak(Box::new(ccc)).as_borrowed(),
    }
});

/// Initialize the root collator so callers that hold a fork-exclusion lock can
/// ensure [`ROOT`] is never initialized concurrently with a `fork()`.
pub fn prime() {
    let _ = &*ROOT;
}

// ICU 76.1 root, in increasing primary order. ASCII has no contractions,
// all secondaries agree, and only case distinguishes equal primaries.
// Zero marks a completely ignorable control, not a string terminator.
const ASCII_PRIMARY: [u8; 128] = {
    let order = b"\t\n\x0b\x0c\r _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";
    let mut weights = [0; 128];
    let mut i = 0;
    while i < order.len() {
        let c = order[i];
        weights[c as usize] = i as u8 + 1;
        weights[c.to_ascii_uppercase() as usize] = i as u8 + 1;
        i += 1;
    }
    weights
};

#[inline]
fn elements(s: &[u8]) -> impl Iterator<Item = (u8, u8)> {
    s.iter().filter_map(|&c| {
        let p = ASCII_PRIMARY[c as usize];
        (p != 0).then_some((p, c))
    })
}

/// The first nine primary weights of an ASCII string, packed high first
/// (seven bits each). A difference decides root order. On a tie compare
/// the full strings, including case, with [`root_strcoll`].
///
/// # Panics
/// The input must be ASCII.
pub fn root_ascii_prefix(s: &[u8]) -> u64 {
    let mut key = 0;
    for ((p, _), shift) in elements(s).zip((0..=56).rev().step_by(7)) {
        key |= u64::from(p) << shift;
    }
    key
}

/// Root collation for callers that already know both inputs are ASCII.
///
/// # Panics
/// A non-ASCII byte can index past the weight table.
pub fn root_ascii_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let mut a = elements(a);
    let mut b = elements(b);
    let mut case = Ordering::Equal;
    loop {
        match (a.next(), b.next()) {
            (Some((p, x)), Some((q, y))) if p == q => {
                if case.is_eq() && x != y {
                    // Lowercase before uppercase, the reverse of byte order.
                    case = y.cmp(&x);
                }
            }
            (Some((p, _)), Some((q, _))) => return p.cmp(&q),
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return case,
        }
    }
}

/// `ucol_strcollIter(root, a, b)` for UTF-8 `a` and `b`, ill-formed
/// sequences read as U+FFFD (as ICU's UTF-8 iterator and ICU4X read them),
/// or [`NotFcd`] when either is not in FCD form.
// R: util.c:Scollate
pub fn root_strcoll(a: &[u8], b: &[u8]) -> Result<Ordering, NotFcd> {
    if a.is_ascii() && b.is_ascii() {
        return Ok(root_ascii_cmp(a, b));
    }
    // ICU compares a string equal to itself, whatever its form
    if a == b {
        return Ok(Ordering::Equal);
    }
    let r = &*ROOT;
    if !r.is_fcd(a) || !r.is_fcd(b) {
        return Err(NotFcd);
    }
    Ok(r.collator.compare_utf8(a, b))
}

impl Root {
    /// `s` is in FCD form as ICU's collation reads it (collationfcd.h): no
    /// code point whose decomposition starts with a nonzero combining class
    /// follows one whose decomposition ends with a greater one, and none
    /// starts with a nonzero class and ends with another (the Tibetan
    /// composite vowels U+0F73, U+0F75 and U+0F81, which ICU decomposes even
    /// in FCD text because Tibetan contractions start inside them: GNU R
    /// says `"\u0f71\u0f81" < "\u0f71\u0f71\u0f80"`, canonically equivalent
    /// strings). An ill-formed sequence is U+FFFD, a starter.
    fn is_fcd(&self, s: &[u8]) -> bool {
        // below U+0300 (lead bytes below 0xCC) every decomposition starts
        // with a starter
        if s.iter().all(|&b| b < 0xCC) {
            return true;
        }
        let mut trail = 0;
        for chunk in s.utf8_chunks() {
            for c in chunk.valid().chars() {
                let (lead, t) = self.lead_trail_ccc(c);
                if lead != 0 && (trail > lead || t != lead) {
                    return false;
                }
                trail = t;
            }
            if !chunk.invalid().is_empty() {
                trail = 0;
            }
        }
        true
    }

    /// The combining classes of the first and the last code point of `c`'s
    /// canonical decomposition.
    fn lead_trail_ccc(&self, c: char) -> (u8, u8) {
        if (c as u32) < 0xC0 {
            return (0, 0);
        }
        match self.decomposition.decompose(c) {
            Decomposed::Default => {
                let k = self.ccc.get32_u8(c as u32);
                (k, k)
            }
            Decomposed::Singleton(d) => self.lead_trail_ccc(d),
            Decomposed::Expansion(a, b) => (self.lead_trail_ccc(a).0, self.lead_trail_ccc(b).1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NotFcd, ROOT, root_ascii_cmp, root_ascii_prefix, root_strcoll};
    use std::cmp::Ordering::{Equal, Greater, Less};

    #[test]
    fn orders_as_the_root_collator() {
        let s = |a: &str, b: &str| root_strcoll(a.as_bytes(), b.as_bytes());
        assert_eq!(s("a", "B"), Ok(Less));
        assert_eq!(s("B", "b"), Ok(Greater));
        assert_eq!(s("", "a"), Ok(Less));
        assert_eq!(s("e\u{301}", "\u{e9}"), Ok(Equal));
        assert_eq!(s("\u{1100}\u{1161}", "\u{ac00}"), Ok(Equal));
        // #705: decomposing starter + decomposing nonstarter (panicked in icu_collator <= 2.4.0 debug builds)
        assert_eq!(s("\u{0f57}\u{0344}", "\u{0f57}\u{0344}x"), Ok(Less));
        assert_eq!(root_strcoll(b"\xff\xfe", "\u{fffd}\u{fffd}".as_bytes()), Ok(Equal));
        assert_eq!(root_strcoll(b"\xe2\x82", "\u{fffd}".as_bytes()), Ok(Equal));
    }

    #[test]
    fn ascii_primary_weights_match_icu() {
        // A tertiary-only test would miss assigning distinct primaries
        // to 'a' and 'A' in the correct case order. Such keys would
        // incorrectly decide "aZ" vs "Aa" before reaching the suffix.
        let mut options = super::CollatorOptions::default();
        options.strength = Some(icu_collator::options::Strength::Primary);
        let collator =
            super::Collator::try_new_unstable(&robigo_collate_data::Root, Default::default(), options).unwrap();
        let primary = collator.as_borrowed();
        for x in 0..128 {
            let key = root_ascii_prefix(&[x]);
            assert_eq!(key.cmp(&0), primary.compare_utf8(&[x], b""), "{x}");
            for y in 0..128 {
                assert_eq!(key.cmp(&root_ascii_prefix(&[y])), primary.compare_utf8(&[x], &[y]), "{x} vs {y}");
            }
        }
    }

    fn check_ascii(a: &[u8], b: &[u8]) {
        let expected = ROOT.collator.compare_utf8(a, b);
        assert_eq!(root_ascii_cmp(a, b), expected, "{a:?} vs {b:?}");
        assert_eq!(root_strcoll(a, b), Ok(expected), "{a:?} vs {b:?}");
        let prefix = root_ascii_prefix(a).cmp(&root_ascii_prefix(b));
        assert_eq!(prefix.then_with(|| root_ascii_cmp(a, b)), expected, "{a:?} vs {b:?}");
    }

    #[test]
    fn ascii_matches_icu() {
        for x in 0..128 {
            check_ascii(&[x], b"");
            for y in 0..128 {
                check_ascii(&[x], &[y]);
                check_ascii(&[x, y], &[x.to_ascii_uppercase(), y.to_ascii_lowercase()]);
                check_ascii(&[x, 0, y], &[x, y]);
            }
        }
        // Verify the ordering and equivalence classes of *all* two-byte
        // strings. Adjacent comparisons suffice since ICU is transitive.
        let mut pairs: Vec<_> = (0..128).flat_map(|x| (0..128).map(move |y| [x, y])).collect();
        pairs.sort_unstable_by(|a, b| root_ascii_cmp(a, b));
        for w in pairs.windows(2) {
            check_ascii(&w[0], &w[1]);
        }
        let cases: &[&[u8]] = &[
            b"",
            b"aA",
            b"Aa",
            b"ab",
            b"aB",
            b"a",
            b"A",
            b"a ",
            b" a",
            b" a ",
            b"\t",
            b"\n",
            b"\x7f",
            b"\x01",
            b"_",
            b"-",
            b"!",
            b"9",
            b"10",
            b"12345678",
            b"123456789",
            b"1234567890",
            b"123456789A",
            b"123456789a",
            b"12345678\0\x7f9a",
            b"a12345678z",
            b"A12345678a",
        ];
        for a in cases {
            for b in cases {
                check_ascii(a, b);
            }
        }
        let mut seed = 42u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 25) as u8
        };
        for _ in 0..10_000 {
            let a: Vec<_> = (0..random() % 32).map(|_| random()).collect();
            let mut b = a.to_ascii_uppercase();
            check_ascii(&a, &b);
            b.truncate(random() as usize % 32);
            b.extend((0..random() % 16).map(|_| random()));
            check_ascii(&a, &b);
        }
    }

    #[test]
    fn non_ascii_boundaries_match_icu() {
        let check = |a: &[u8], b: &[u8]| {
            assert_eq!(root_strcoll(a, b), Ok(ROOT.collator.compare_utf8(a, b)), "{a:?} vs {b:?}");
        };
        // Include invalid UTF-8 at either edge and beyond the packed
        // prefix. ICU reads each isolated high byte as U+FFFD.
        for x in 128..=255 {
            check(&[x, b'a'], b"A");
            check(b"a", &[b'A', x]);
            let mut s = *b"123456789!";
            s[9] = x;
            check(&s, "123456789\u{fffd}".as_bytes());
        }
        for a in ["A", "a", "e", "é", "e\u{301}", "ß", "ss", "中", "🦀"] {
            for b in ["a ", "e", "é", "SS", "z", "中", "🦀"] {
                check(a.as_bytes(), b.as_bytes());
            }
        }
    }

    #[test]
    fn refuses_what_is_not_fcd() {
        let s = |a: &str, b: &str| root_strcoll(a.as_bytes(), b.as_bytes());
        // a mark of class 220 after one of 230, bare or in a precomposed letter
        assert_eq!(s("a\u{301}\u{323}", "a\u{323}\u{301}"), Err(NotFcd));
        assert_eq!(s("a\u{323}\u{301}", "\u{e1}\u{323}"), Err(NotFcd));
        // ... but the same string is equal to itself
        assert_eq!(s("a\u{301}\u{323}", "a\u{301}\u{323}"), Ok(Equal));
        // FCD: classes that do not decrease, and U+1EA1's trailing 220 before 230
        assert_eq!(s("\u{1ea1}\u{301}", "a\u{323}\u{301}"), Ok(Equal));
        // the Tibetan composite vowels (U+0F73: classes 129 then 130) are
        // never FCD to ICU's collation; U+0344's classes are 230 and 230
        let r = &*ROOT;
        assert!(r.is_fcd("\u{f71}\u{f72}".as_bytes()));
        for v in ["\u{f73}", "\u{f75}", "\u{f81}", "\u{f40}\u{f73}"] {
            assert!(!r.is_fcd(v.as_bytes()), "{v:?}");
        }
        assert!(r.is_fcd("a\u{344}".as_bytes()));
        assert!(r.is_fcd(b"\xcc\xff\x81"));
    }
}
