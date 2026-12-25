//! `robigo_text::collate`'s choice of a collation for a locale, and the
//! order it gives, against ICU 76.1 itself (`oracle/icu-collate.c`, run by
//! `oracle/record.sh`):
//!
//! - `data/collate-locales.tsv`: the actual and valid locale of every
//!   language code that has a collation of its own, of glibc's locales and
//!   of ICU's;
//! - `data/collate-order.txt`: random strings of each collation's own
//!   characters, sorted. `ROBIGO_COLLATE_ORDER` names a longer one to check
//!   instead.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_text::collate::{CollationId, Unordered, collation_of, strcoll, valid_locale};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

const LOCALES: &str = include_str!("data/collate-locales.tsv");

fn locales() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    LOCALES.lines().map(|l| {
        let mut f = l.split('\t');
        (f.next().unwrap(), f.next().unwrap(), f.next().unwrap())
    })
}

#[test]
fn a_locale_opens_the_collation_icu_opens() {
    let mut bad = Vec::new();
    for (name, actual, valid) in locales() {
        let id = collation_of(name.as_bytes());
        let got = id.map(|id| (id.actual().to_string(), valid_locale(name.as_bytes(), id)));
        if got != Some((actual.to_string(), valid.to_string())) {
            bad.push(format!("{name}: robigo {got:?}, ICU {:?}", (actual, valid)));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn a_language_code_icu_has_no_collation_for_is_root() {
    let tailored: BTreeSet<&str> = locales().filter(|l| l.1 != "root").map(|l| l.0).collect();
    let letters = || (b'a'..=b'z').map(char::from);
    let two = letters().flat_map(|a| letters().map(move |b| format!("{a}{b}")));
    let three = letters().flat_map(|a| letters().flat_map(move |b| letters().map(move |c| format!("{a}{b}{c}"))));
    for l in two.chain(three).filter(|l| !tailored.contains(l.as_str())) {
        assert_eq!(collation_of(l.as_bytes()), Some(CollationId::ROOT), "{l}");
    }
}

#[test]
fn strings_sort_as_icu_sorts_them() {
    let text = match std::env::var_os("ROBIGO_COLLATE_ORDER") {
        Some(p) => std::fs::read_to_string(p).unwrap(),
        None => include_str!("data/collate-order.txt").to_string(),
    };
    let (mut name, mut actual, mut last) = ("", "", "");
    let (mut bad, mut seen): (BTreeMap<&str, Vec<String>>, BTreeSet<&str>) = Default::default();
    for l in text.lines() {
        let (mark, x) = l.split_at(2);
        if mark == "# " {
            (name, last) = (x, "\0");
            actual = collation_of(name.as_bytes()).unwrap().actual();
            seen.insert(actual);
            continue;
        }
        let want = if mark == "= " { Ordering::Equal } else { Ordering::Less };
        let got = strcoll(collation_of(name.as_bytes()).unwrap(), last.as_bytes(), x.as_bytes());
        // (the first string: nothing before it)
        let refused =
            got == Err(Unordered::Misread) && ["as", "bo", "kok", "mr", "or", "ml", "se", "th"].contains(&actual);
        if last != "\0" && got != Ok(want) && !refused {
            bad.entry(name).or_default().push(format!("{last:?} vs {x:?}: robigo {got:?}, ICU {want:?}"));
        }
        last = x;
    }
    let n: usize = bad.values().map(Vec::len).sum();
    let show = |(l, b): (&&str, &Vec<String>)| format!("{l}: {}\n  {}", b.len(), b[..b.len().min(4)].join("\n  "));
    assert!(bad.is_empty(), "{n} differ:\n{}", bad.iter().map(show).collect::<Vec<_>>().join("\n"));
    assert_eq!(seen.len(), CollationId::COUNT, "a collation has no strings");
}
