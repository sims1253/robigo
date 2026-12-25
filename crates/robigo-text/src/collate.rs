//! GNU R's `Scollate` where it collates with ICU (util.c:Scollate): the
//! collation of a locale's name ([`collation_of`]) and `ucol_strcollIter` of
//! two UTF-8 strings in it ([`strcoll`]), through ICU4X's collator over ICU
//! 76.1's data (`robigo-collate-data`).
//!
//! ICU4X reads its input through NFD and cannot turn that off. ICU with
//! normalization off reads it as it is, which orders text in FCD form (UTN
//! #5; NFC and NFD text are FCD) as NFD does, and other text otherwise: GNU
//! R 4.6.2 says `"a\u0301\u0323" < "a\u0323\u0301"`, two canonically
//! equivalent strings ICU4X calls equal. So [`strcoll`] orders FCD strings
//! only, but in the collations that turn normalization on. A few sequences of
//! single languages it reads otherwise too ([`misread`]).

use std::cmp::Ordering;
use std::sync::{LazyLock, OnceLock};

use icu_collator::options::CollatorOptions;
use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::Locale;
use icu_normalizer::properties::{
    CanonicalCombiningClassMap, CanonicalCombiningClassMapBorrowed, CanonicalDecomposition,
    CanonicalDecompositionBorrowed, Decomposed,
};

/// One of ICU 76.1's default collations: the root one, or a language's.
struct Collation {
    /// The ISO 639 codes ICU opens it for, whatever the region (a script or
    /// a region that chooses another: [`collation_of`]).
    languages: &'static [&'static str],
    /// The locale of its data in `robigo-collate-data`.
    tag: &'static str,
    /// Its `ULOC_ACTUAL_LOCALE`, `icuGetCollate("actual")`.
    actual: &'static str,
    /// `[normalization on]`: ICU reads the strings through FCD, as ICU4X
    /// always does, and orders any string.
    normalizes: bool,
}

/// Every default collation of ICU 76.1 (tests/collate-locales.rs has ICU's
/// own answer for each language code and locale).
#[rustfmt::skip]
const COLLATIONS: &[Collation] = &[
    Collation { languages: &[], tag: "und", actual: "root", normalizes: false },
    Collation { languages: &["af", "afr"], tag: "af", actual: "af", normalizes: false },
    Collation { languages: &["am", "amh"], tag: "am", actual: "am", normalizes: false },
    Collation { languages: &["ar", "ara", "ars"], tag: "ar", actual: "ar", normalizes: false },
    Collation { languages: &["as", "asm"], tag: "as", actual: "as", normalizes: true },
    Collation { languages: &["az", "aze"], tag: "az", actual: "az", normalizes: false },
    Collation { languages: &["be", "bel"], tag: "be", actual: "be", normalizes: false },
    Collation { languages: &["bg", "bul"], tag: "bg", actual: "bg", normalizes: false },
    Collation { languages: &["bn", "ben"], tag: "bn", actual: "bn", normalizes: true },
    Collation { languages: &["bo", "bod"], tag: "bo", actual: "bo", normalizes: true },
    Collation { languages: &["br", "bre"], tag: "br", actual: "br", normalizes: false },
    Collation { languages: &["bs", "bos"], tag: "bs", actual: "bs", normalizes: false },
    Collation { languages: &["ceb"], tag: "ceb", actual: "ceb", normalizes: false },
    Collation { languages: &["chr"], tag: "chr", actual: "chr", normalizes: false },
    Collation { languages: &["cs", "ces"], tag: "cs", actual: "cs", normalizes: false },
    Collation { languages: &["cy", "cym"], tag: "cy", actual: "cy", normalizes: false },
    Collation { languages: &["da", "dan"], tag: "da", actual: "da", normalizes: false },
    Collation { languages: &["dsb"], tag: "dsb", actual: "dsb", normalizes: false },
    Collation { languages: &["ee", "ewe"], tag: "ee", actual: "ee", normalizes: false },
    Collation { languages: &["el", "ell"], tag: "el", actual: "el", normalizes: true },
    Collation { languages: &["eo", "epo"], tag: "eo", actual: "eo", normalizes: false },
    Collation { languages: &["es", "spa"], tag: "es", actual: "es", normalizes: false },
    Collation { languages: &["et", "est"], tag: "et", actual: "et", normalizes: false },
    Collation { languages: &["fa", "fas"], tag: "fa", actual: "fa", normalizes: true },
    Collation { languages: &["fi", "fin"], tag: "fi", actual: "fi", normalizes: false },
    Collation { languages: &["fil"], tag: "fil", actual: "fil", normalizes: false },
    Collation { languages: &["fo", "fao"], tag: "fo", actual: "fo", normalizes: false },
    Collation { languages: &["fy", "fry"], tag: "fy", actual: "fy", normalizes: false },
    Collation { languages: &["gl", "glg"], tag: "gl", actual: "gl", normalizes: false },
    Collation { languages: &["gu", "guj"], tag: "gu", actual: "gu", normalizes: true },
    Collation { languages: &["ha", "hau"], tag: "ha", actual: "ha", normalizes: false },
    Collation { languages: &["haw"], tag: "haw", actual: "haw", normalizes: false },
    Collation { languages: &["he", "heb", "iw"], tag: "he", actual: "he", normalizes: true },
    Collation { languages: &["hi", "hin"], tag: "hi", actual: "hi", normalizes: true },
    Collation { languages: &["hr", "hrv"], tag: "hr", actual: "hr", normalizes: false },
    Collation { languages: &["hsb"], tag: "hsb", actual: "hsb", normalizes: false },
    Collation { languages: &["hu", "hun"], tag: "hu", actual: "hu", normalizes: false },
    Collation { languages: &["hy", "hye"], tag: "hy", actual: "hy", normalizes: false },
    Collation { languages: &["ig", "ibo"], tag: "ig", actual: "ig", normalizes: true },
    Collation { languages: &["is", "isl"], tag: "is", actual: "is", normalizes: false },
    Collation { languages: &["ja", "jpn"], tag: "ja", actual: "ja", normalizes: false },
    Collation { languages: &["ka", "kat"], tag: "ka", actual: "ka", normalizes: false },
    Collation { languages: &["kk", "kaz"], tag: "kk", actual: "kk", normalizes: false },
    Collation { languages: &["kl", "kal"], tag: "kl", actual: "kl", normalizes: false },
    Collation { languages: &["km", "khm"], tag: "km", actual: "km", normalizes: true },
    Collation { languages: &["kn", "kan"], tag: "kn", actual: "kn", normalizes: true },
    Collation { languages: &["ko", "kor"], tag: "ko", actual: "ko", normalizes: false },
    Collation { languages: &["kok"], tag: "kok", actual: "kok", normalizes: true },
    Collation { languages: &["ku", "kur"], tag: "ku", actual: "ku", normalizes: false },
    Collation { languages: &["ky", "kir"], tag: "ky", actual: "ky", normalizes: false },
    Collation { languages: &["lkt"], tag: "lkt", actual: "lkt", normalizes: false },
    Collation { languages: &["ln", "lin"], tag: "ln", actual: "ln", normalizes: false },
    Collation { languages: &["lo", "lao"], tag: "lo", actual: "lo", normalizes: false },
    Collation { languages: &["lt", "lit"], tag: "lt", actual: "lt", normalizes: false },
    Collation { languages: &["lv", "lav"], tag: "lv", actual: "lv", normalizes: false },
    Collation { languages: &["mk", "mkd"], tag: "mk", actual: "mk", normalizes: false },
    Collation { languages: &["ml", "mal"], tag: "ml", actual: "ml", normalizes: false },
    Collation { languages: &["mn", "mon"], tag: "mn", actual: "mn", normalizes: false },
    Collation { languages: &["mr", "mar"], tag: "mr", actual: "mr", normalizes: true },
    Collation { languages: &["mt", "mlt"], tag: "mt", actual: "mt", normalizes: false },
    Collation { languages: &["my", "mya"], tag: "my", actual: "my", normalizes: true },
    Collation { languages: &["ne", "nep"], tag: "ne", actual: "ne", normalizes: false },
    Collation { languages: &["no", "nb", "nn", "nob", "nno", "nor"], tag: "no", actual: "no", normalizes: false },
    Collation { languages: &["nso"], tag: "nso", actual: "nso", normalizes: false },
    Collation { languages: &["om", "orm"], tag: "om", actual: "om", normalizes: false },
    Collation { languages: &["or", "ori"], tag: "or", actual: "or", normalizes: true },
    Collation { languages: &["pa", "pan"], tag: "pa", actual: "pa", normalizes: true },
    Collation { languages: &["pl", "pol"], tag: "pl", actual: "pl", normalizes: false },
    Collation { languages: &["ps", "pus"], tag: "ps", actual: "ps", normalizes: true },
    Collation { languages: &["ro", "ron", "mo", "mol"], tag: "ro", actual: "ro", normalizes: false },
    Collation { languages: &["ru", "rus"], tag: "ru", actual: "ru", normalizes: false },
    Collation { languages: &["se", "sme"], tag: "se", actual: "se", normalizes: false },
    Collation { languages: &["si", "sin"], tag: "si", actual: "si", normalizes: true },
    Collation { languages: &["sk", "slk"], tag: "sk", actual: "sk", normalizes: false },
    Collation { languages: &["sl", "slv"], tag: "sl", actual: "sl", normalizes: false },
    Collation { languages: &["smn"], tag: "smn", actual: "smn", normalizes: false },
    Collation { languages: &["sq", "sqi"], tag: "sq", actual: "sq", normalizes: false },
    Collation { languages: &["sr", "srp"], tag: "sr", actual: "sr", normalizes: false },
    Collation { languages: &["sv", "swe"], tag: "sv", actual: "sv", normalizes: false },
    Collation { languages: &["ta", "tam"], tag: "ta", actual: "ta", normalizes: true },
    Collation { languages: &["te", "tel"], tag: "te", actual: "te", normalizes: true },
    Collation { languages: &["th", "tha"], tag: "th", actual: "th", normalizes: true },
    Collation { languages: &["tk", "tuk"], tag: "tk", actual: "tk", normalizes: false },
    Collation { languages: &["tn", "tsn"], tag: "tn", actual: "tn", normalizes: false },
    Collation { languages: &["to", "ton"], tag: "to", actual: "to", normalizes: false },
    Collation { languages: &["tr", "tur"], tag: "tr", actual: "tr", normalizes: false },
    Collation { languages: &["ug", "uig"], tag: "ug", actual: "ug", normalizes: false },
    Collation { languages: &["uk", "ukr"], tag: "uk", actual: "uk", normalizes: false },
    Collation { languages: &["ur", "urd"], tag: "ur", actual: "ur", normalizes: false },
    Collation { languages: &["uz", "uzb"], tag: "uz", actual: "uz", normalizes: false },
    Collation { languages: &["vi", "vie"], tag: "vi", actual: "vi", normalizes: true },
    Collation { languages: &["wo", "wol"], tag: "wo", actual: "wo", normalizes: true },
    Collation { languages: &["yi", "yid"], tag: "yi", actual: "yi", normalizes: true },
    Collation { languages: &["yo", "yor"], tag: "yo", actual: "yo", normalizes: true },
    Collation { languages: &[], tag: "bs-Cyrl", actual: "bs_Cyrl", normalizes: false },
    Collation { languages: &[], tag: "en-US-posix", actual: "en_US_POSIX", normalizes: false },
    Collation { languages: &[], tag: "fa-AF", actual: "fa_AF", normalizes: true },
    Collation { languages: &[], tag: "ff-Adlm", actual: "ff_Adlm", normalizes: false },
    Collation { languages: &[], tag: "fr-CA", actual: "fr_CA", normalizes: false },
    Collation { languages: &[], tag: "sr-Latn", actual: "sr_Latn", normalizes: false },
    Collation { languages: &[], tag: "und-Hans", actual: "zh", normalizes: false },
    Collation { languages: &[], tag: "und-Hant", actual: "zh@collation=stroke", normalizes: false },
];

/// Which of ICU's collations a locale opens: an index into [`COLLATIONS`],
/// small enough to keep where the decision is cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollationId(u8);

impl CollationId {
    pub const ROOT: CollationId = CollationId(0);
    /// How many there are ([`CollationId::index`] is below it).
    pub const COUNT: usize = COLLATIONS.len();

    pub fn index(self) -> u8 {
        self.0
    }

    /// The collation of an index [`CollationId::index`] gave.
    pub fn from_index(i: u8) -> CollationId {
        assert!((i as usize) < Self::COUNT, "robigo: no collation {i}");
        CollationId(i)
    }

    /// `icuGetCollate("actual")`.
    pub fn actual(self) -> &'static str {
        COLLATIONS[self.0 as usize].actual
    }

    // (an index fits the id's u8)
    const FITS: () = assert!(COLLATIONS.len() <= u8::MAX as usize);

    fn of_tag(tag: &str) -> CollationId {
        const { Self::FITS };
        let i = COLLATIONS.iter().position(|c| c.tag == tag).expect("robigo: a tag of COLLATIONS");
        CollationId(i as u8)
    }
}

/// Standard POSIX `@modifier`s (from glibc `SUPPORTED`), which choose no
/// other ICU collation. Any other `@...` (`@collation=...` above all) is not
/// known here.
const SAFE_POSIX_MODIFIERS: &[&str] = &["abegede", "cyrillic", "devanagari", "euro", "iqtelif", "latin", "valencia"];

/// A locale name as ICU's `uloc_setDefault` splits it.
struct Name {
    /// The language code, lower case.
    language: String,
    /// The subtags after it, lower case, without the codeset.
    rest: Vec<String>,
    /// The last subtag carried a codeset or a modifier (`fr_CA.UTF-8`): ICU
    /// takes those for part of the subtag, so it is no region or script it
    /// has data for.
    loose: bool,
}

impl Name {
    fn parse(locale: &[u8]) -> Option<Name> {
        let s = std::str::from_utf8(locale).ok()?;
        if !s.is_ascii() || s.contains('=') {
            return None;
        }
        let (s, modifier) = s.split_once('@').map_or((s, None), |(a, m)| (a, Some(m)));
        if modifier.is_some_and(|m| !SAFE_POSIX_MODIFIERS.iter().any(|k| m.eq_ignore_ascii_case(k))) {
            return None;
        }
        let (base, codeset) = s.split_once('.').map_or((s, None), |(a, c)| (a, Some(c)));
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
        if codeset.is_some_and(|c| c.is_empty() || !c.bytes().all(word)) {
            return None;
        }
        let mut parts = base.split(['_', '-']).map(|p| p.to_ascii_lowercase());
        let language = parts.next()?;
        let rest: Vec<String> = parts.collect();
        // (a single-letter subtag starts an extension, `-u-co-...`)
        if language.is_empty()
            || !language.bytes().all(|c| c.is_ascii_alphabetic())
            || rest.iter().any(|p| p.len() < 2 || !p.bytes().all(|c| c.is_ascii_alphanumeric()))
        {
            return None;
        }
        Some(Name { language, rest, loose: codeset.is_some() || modifier.is_some() })
    }

    /// The subtags ICU has data for.
    fn exact(&self) -> &[String] {
        &self.rest[..self.rest.len() - usize::from(self.loose && !self.rest.is_empty())]
    }

    fn has(&self, subtag: &str) -> bool {
        self.exact().iter().any(|p| p == subtag)
    }

    /// Chinese in traditional characters: by the script, else the region.
    fn traditional(&self) -> bool {
        if self.has("hant") || self.has("hans") {
            return self.has("hant");
        }
        let region = |rs: &[&str]| self.rest.iter().any(|p| rs.contains(&p.as_str()));
        if self.language == "yue" { !region(&["cn"]) } else { region(&["tw", "hk", "mo"]) }
    }
}

/// The collation ICU 76.1 opens for `locale` as GNU R's `Scollate` does
/// (`uloc_setDefault(locale)`, `ucol_open(NULL)`). `None` for a name whose
/// keywords or extensions choose another than its language's default, which
/// robigo does not have.
// R: util.c:Scollate
pub fn collation_of(locale: &[u8]) -> Option<CollationId> {
    let n = Name::parse(locale)?;
    // a codeset on the language itself makes it one ICU does not know
    if n.loose && n.rest.is_empty() {
        return Some(CollationId::ROOT);
    }
    let tag = match n.language.as_str() {
        "zh" | "zho" | "yue" => {
            if n.traditional() {
                "und-Hant"
            } else {
                "und-Hans"
            }
        }
        "sr" | "srp" if n.has("latn") => "sr-Latn",
        "sh" => "sr-Latn",
        "bs" | "bos" if n.has("cyrl") => "bs-Cyrl",
        "en" | "eng" if n.has("us") && n.has("posix") => "en-US-posix",
        "fa" | "fas" if n.has("af") => "fa-AF",
        "ff" | "ful" if n.has("adlm") => "ff-Adlm",
        "fr" | "fra" if n.has("ca") => "fr-CA",
        l => {
            let i = COLLATIONS.iter().position(|c| c.languages.contains(&l));
            return Some(i.map_or(CollationId::ROOT, |i| CollationId(i as u8)));
        }
    };
    Some(CollationId::of_tag(tag))
}

/// `icuGetCollate("valid")` for `locale`, whose collation is `id`: the
/// `ULOC_VALID_LOCALE` ICU 76.1 reports.
pub fn valid_locale(locale: &[u8], id: CollationId) -> String {
    if id == CollationId::ROOT {
        return String::from_utf8_lossy(root_valid_locale(locale)).into_owned();
    }
    let Some(n) = Name::parse(locale) else { return id.actual().to_string() };
    let region = |rs: &[&'static str]| rs.iter().copied().find(|r| n.has(&r.to_ascii_lowercase()));
    let with = |base: &str, r: Option<&str>| r.map_or(base.to_string(), |r| format!("{base}_{r}"));
    match (COLLATIONS[id.0 as usize].tag, n.language.as_str()) {
        ("ar", "ars") => "ar_SA".to_string(),
        ("ar", _) => with("ar", region(&["SA"])),
        ("he", _) => with("he", region(&["IL"])),
        ("no", "nn" | "nno") => "nn".to_string(),
        ("no", "nb") => with("nb", region(&["NO"])),
        ("no", _) => "nb".to_string(),
        ("pa", _) if n.has("guru") => with("pa_Guru", region(&["IN"])),
        ("pa", _) if n.has("in") => "pa_Guru_IN".to_string(),
        ("pa", _) if n.rest.iter().any(|p| p == "in") => "pa_Guru".to_string(),
        ("sr", _) if n.rest.is_empty() => "sr".to_string(),
        ("sr", _) => with("sr_Cyrl", region(&["BA", "ME", "RS"])),
        ("sr-Latn", "sr" | "srp") => with("sr_Latn", region(&["BA", "RS"])),
        ("und-Hans", "yue") => "zh_Hans".to_string(),
        ("und-Hant", "yue") => "zh_Hant".to_string(),
        ("und-Hans", _) => with("zh_Hans", region(&["CN", "SG"])),
        ("und-Hant", _) => with("zh_Hant", region(&["HK", "MO", "TW"])),
        _ => id.actual().to_string(),
    }
}

/// The `ULOC_VALID_LOCALE` string ICU 76.1 reports (`icuGetCollate("valid")`)
/// when its default collator for `locale` is the root collator.
///
/// Verified against ICU 76.1 (`libicui18n.so.76`) across every available ICU
/// locale and glibc `SUPPORTED` locale whose actual collation is `root`.
fn root_valid_locale(locale: &[u8]) -> &'static [u8] {
    let Ok(s) = std::str::from_utf8(locale) else {
        return b"root";
    };
    let has_at = s.contains('@');
    let before_at = s.split_once('@').map_or(s, |(b, _)| b);
    let mut parts = before_at.split(['_', '-']);
    let Some(first) = parts.next() else {
        return b"root";
    };
    // ICU treats a codeset directly on the language tag (e.g. "de.UTF-8") as
    // an unknown language and falls back to "root".
    if first.contains('.') || first.len() > 8 {
        return b"root";
    }
    let mut lang_buf = [0u8; 8];
    for (dst, src) in lang_buf.iter_mut().zip(first.bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let lang = match std::str::from_utf8(&lang_buf[..first.len()]).unwrap_or("") {
        "ca" | "cat" => "ca",
        "de" | "deu" => "de",
        "dz" | "dzo" => "dz",
        "en" | "eng" => "en",
        "ff" | "ful" => "ff",
        "fr" | "fra" => "fr",
        "ga" | "gle" => "ga",
        "id" | "in" | "ind" => "id",
        "it" | "ita" => "it",
        "lb" | "ltz" => "lb",
        "lij" => "lij",
        "ms" | "msa" => "ms",
        "nl" | "nld" => "nl",
        "pt" | "por" => "pt",
        "sa" | "san" => "sa",
        "st" | "sot" => "st",
        "sw" | "swa" => "sw",
        "wae" => "wae",
        "xh" | "xho" => "xh",
        "zu" | "zul" => "zu",
        _ => return b"root",
    };
    if let Some(second) = parts.next() {
        let has_more = parts.next().is_some();
        if !second.contains('.') && (!has_at || has_more) {
            if lang == "de" && second.eq_ignore_ascii_case("AT") {
                return b"de_AT";
            }
            if lang == "en" && second.eq_ignore_ascii_case("US") {
                return b"en_US";
            }
            if lang == "id" && second.eq_ignore_ascii_case("ID") {
                return b"id_ID";
            }
        }
    }
    lang.as_bytes()
}

/// Why [`strcoll`] cannot order a string as ICU does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unordered {
    /// It is not in FCD form, and the collation does not normalize.
    NotFcd,
    /// It holds a sequence ICU4X reads as other collation elements
    /// ([`misread`]).
    Misread,
}

/// Whether `s` holds a sequence whose collation elements in the collation
/// of `tag` ICU4X does not find, or orders where ICU does not:
///
/// - a contraction of a letter, a virama and a letter or a joiner (Marathi
///   क्ष): ICU4X's matching of a contraction ends at the virama, a combining
///   character, when what follows it is a starter;
/// - Northern Sami's o with ogonek and another accent, which ICU reads as
///   the accented o with an ogonek;
/// - in Thai, whose punctuation is ignored with the marks after it, a mark
///   of combining class 0 there: ICU compares the marks all the same when
///   the punctuation is the end of a common prefix;
/// - two overlapping contractions of Tibetan, whose letters contract a
///   syllable at a time: more than four letters without the mark (U+0F0B)
///   that ends a syllable, anything on the third of three plain
///   ones, or a vowel on another script's letter.
///
/// (Found by sorting a million random strings of the collations' own
/// characters, oracle/icu-collate.c.)
fn misread(tag: &str, s: &[u8]) -> bool {
    if s.is_ascii() {
        return false;
    }
    let s = String::from_utf8_lossy(s);
    let any = |seqs: &[&str]| seqs.iter().any(|q| s.contains(q));
    let pair = |f: fn(char, char) -> bool| s.chars().zip(s.chars().skip(1)).any(|(a, b)| f(a, b));
    match tag {
        "as" => any(&["\u{995}\u{9cd}\u{9b7}", "\u{9a4}\u{9cd}\u{200d}"]),
        "bo" => {
            // the letters of the syllable, and those since its last sign
            let (mut letters, mut bare, mut before) = (0, 0, false);
            s.chars().any(|c| {
                let tibetan = ('\u{f40}'..='\u{fbc}').contains(&c);
                let stray = c >= '\u{f71}' && tibetan && !before;
                before = tibetan;
                if stray {
                    return true;
                }
                if (tibetan && letters == 4) || ((tibetan || ('\u{300}'..='\u{36f}').contains(&c)) && bare == 3) {
                    return true;
                }
                match c {
                    '\u{f40}'..='\u{f6c}' => (letters, bare) = (letters + 1, bare + 1),
                    _ if tibetan => bare = 0,
                    _ => (letters, bare) = (0, 0),
                }
                false
            })
        }
        "kok" => any(&["\u{915}\u{94d}\u{937}"]),
        "mr" => any(&["\u{915}\u{94d}\u{937}", "\u{91c}\u{94d}\u{91e}"]),
        "or" => any(&["\u{b15}\u{b4d}\u{b37}"]),
        "ml" => any(&["\u{d4d}\u{200d}"]),
        "se" => pair(|a, b| matches!(a, '\u{1ea}' | '\u{1eb}' | '\u{328}') && ('\u{300}'..='\u{36f}').contains(&b)),
        "th" => pair(|a, b| {
            matches!(b, '\u{e47}' | '\u{e4c}'..='\u{e4e}')
                && (!a.is_alphanumeric() || matches!(a, '\u{e2f}' | '\u{e46}'))
        }),
        _ => false,
    }
}

/// The NFD data the FCD check reads.
struct Fcd {
    decomposition: CanonicalDecompositionBorrowed<'static>,
    ccc: CanonicalCombiningClassMapBorrowed<'static>,
}

// The owned values below hold references to the baked data; leaked once,
// they lend 'static borrows.
static FCD: LazyLock<Fcd> = LazyLock::new(|| {
    let data = robigo_collate_data::Root;
    let decomposition = CanonicalDecomposition::try_new_unstable(&data).expect("robigo-collate-data holds NFD");
    let ccc = CanonicalCombiningClassMap::try_new_unstable(&data).expect("robigo-collate-data holds NFD");
    Fcd { decomposition: Box::leak(Box::new(decomposition)).as_borrowed(), ccc: Box::leak(Box::new(ccc)).as_borrowed() }
});

/// The collators opened so far, each at its first comparison.
static COLLATORS: [OnceLock<CollatorBorrowed<'static>>; CollationId::COUNT] =
    [const { OnceLock::new() }; CollationId::COUNT];

fn collator(id: CollationId) -> &'static CollatorBorrowed<'static> {
    COLLATORS[id.0 as usize].get_or_init(|| {
        let tag = COLLATIONS[id.0 as usize].tag;
        let locale: Locale = tag.parse().expect("robigo: a locale of COLLATIONS");
        let c = Collator::try_new_unstable(&robigo_collate_data::Root, (&locale).into(), CollatorOptions::default())
            .unwrap_or_else(|e| panic!("robigo-collate-data holds the collation of {tag}: {e}"));
        Box::leak(Box::new(c)).as_borrowed()
    })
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
/// the full strings, including case, with [`strcoll`].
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

/// Opens the collator of `id` so callers that hold a fork-exclusion lock can
/// ensure it is never initialized concurrently with a `fork()`.
pub fn prime(id: CollationId) {
    let _ = &*FCD;
    collator(id);
}

/// `ucol_strcollIter(collator, a, b)` for UTF-8 `a` and `b`, ill-formed
/// sequences read as U+FFFD (as ICU's UTF-8 iterator and ICU4X read them),
/// or why ICU4X cannot say what ICU does.
// R: util.c:Scollate
pub fn strcoll(id: CollationId, a: &[u8], b: &[u8]) -> Result<Ordering, Unordered> {
    if id == CollationId::ROOT && a.is_ascii() && b.is_ascii() {
        return Ok(root_ascii_cmp(a, b));
    }
    // ICU compares a string equal to itself, whatever its form
    if a == b {
        return Ok(Ordering::Equal);
    }
    let c = &COLLATIONS[id.0 as usize];
    if !c.normalizes && !(FCD.is_fcd(a) && FCD.is_fcd(b)) {
        return Err(Unordered::NotFcd);
    }
    if id != CollationId::ROOT && (misread(c.tag, a) || misread(c.tag, b)) {
        return Err(Unordered::Misread);
    }
    Ok(collator(id).compare_utf8(a, b))
}

impl Fcd {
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
    use super::{
        CollationId, FCD, Unordered, collation_of, collator, root_ascii_cmp, root_ascii_prefix, root_valid_locale,
        strcoll,
    };
    use std::cmp::Ordering::{Equal, Greater, Less};

    #[test]
    fn names_that_choose_a_collation_robigo_does_not_have() {
        for l in ["de_DE@collation=phonebook", "de-u-co-phonebk", "und-u-co-emoji", "de_DE@unknown", "", "de_DE."] {
            assert_eq!(collation_of(l.as_bytes()), None, "{l:?}");
        }
    }

    #[test]
    fn root_valid_locale_cases() {
        for (loc, want) in [
            ("C.UTF-8", "root"),
            ("C.utf8", "root"),
            ("en_US.UTF-8", "en"),
            ("en_US", "en_US"),
            ("en_GB.UTF-8", "en"),
            ("de_DE.UTF-8", "de"),
            ("de_AT.UTF-8", "de"),
            ("de_AT", "de_AT"),
            ("de_AT@euro", "de"),
            ("de_CH.UTF-8", "de"),
            ("fr_FR.UTF-8", "fr"),
            ("it_IT.UTF-8", "it"),
            ("nl_NL.UTF-8", "nl"),
            ("pt_BR.UTF-8", "pt"),
            ("id_ID", "id_ID"),
            ("id_ID.UTF-8", "id"),
            ("in_ID", "id_ID"),
            ("eu_ES.UTF-8", "root"),
            ("de.UTF-8", "root"),
        ] {
            assert_eq!(root_valid_locale(loc.as_bytes()), want.as_bytes(), "{loc:?}");
        }
    }

    #[test]
    fn orders_as_the_root_collator() {
        let s = |a: &str, b: &str| strcoll(CollationId::ROOT, a.as_bytes(), b.as_bytes());
        assert_eq!(s("a", "B"), Ok(Less));
        assert_eq!(s("B", "b"), Ok(Greater));
        assert_eq!(s("", "a"), Ok(Less));
        assert_eq!(s("e\u{301}", "\u{e9}"), Ok(Equal));
        assert_eq!(s("\u{1100}\u{1161}", "\u{ac00}"), Ok(Equal));
        // #705: decomposing starter + decomposing nonstarter (panicked in icu_collator <= 2.4.0 debug builds)
        assert_eq!(s("\u{0f57}\u{0344}", "\u{0f57}\u{0344}x"), Ok(Less));
        assert_eq!(strcoll(CollationId::ROOT, b"\xff\xfe", "\u{fffd}\u{fffd}".as_bytes()), Ok(Equal));
        assert_eq!(strcoll(CollationId::ROOT, b"\xe2\x82", "\u{fffd}".as_bytes()), Ok(Equal));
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
        let expected = collator(CollationId::ROOT).compare_utf8(a, b);
        assert_eq!(root_ascii_cmp(a, b), expected, "{a:?} vs {b:?}");
        assert_eq!(strcoll(CollationId::ROOT, a, b), Ok(expected), "{a:?} vs {b:?}");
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
            assert_eq!(
                strcoll(CollationId::ROOT, a, b),
                Ok(collator(CollationId::ROOT).compare_utf8(a, b)),
                "{a:?} vs {b:?}"
            );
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
        let s = |a: &str, b: &str| strcoll(CollationId::ROOT, a.as_bytes(), b.as_bytes());
        // a mark of class 220 after one of 230, bare or in a precomposed letter
        assert_eq!(s("a\u{301}\u{323}", "a\u{323}\u{301}"), Err(Unordered::NotFcd));
        assert_eq!(s("a\u{323}\u{301}", "\u{e1}\u{323}"), Err(Unordered::NotFcd));
        // ... but the same string is equal to itself
        assert_eq!(s("a\u{301}\u{323}", "a\u{301}\u{323}"), Ok(Equal));
        // FCD: classes that do not decrease, and U+1EA1's trailing 220 before 230
        assert_eq!(s("\u{1ea1}\u{301}", "a\u{323}\u{301}"), Ok(Equal));
        // the Tibetan composite vowels (U+0F73: classes 129 then 130) are
        // never FCD to ICU's collation; U+0344's classes are 230 and 230
        let r = &*FCD;
        assert!(r.is_fcd("\u{f71}\u{f72}".as_bytes()));
        for v in ["\u{f73}", "\u{f75}", "\u{f81}", "\u{f40}\u{f73}"] {
            assert!(!r.is_fcd(v.as_bytes()), "{v:?}");
        }
        assert!(r.is_fcd("a\u{344}".as_bytes()));
        assert!(r.is_fcd(b"\xcc\xff\x81"));
    }
}
