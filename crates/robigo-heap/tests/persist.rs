//! `Persist` and `#[derive(Persist)]` without a heap: round-trip encoding,
//! `#[persist(rebuild = ...)]`, `#[persist(skip = ...)]`, `#[persist(with = ...)]`,
//! `Sexp` root collection, and `PersistDiff` path reporting. No FFI: Miri runs
//! this file.

#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_heap::{Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError, Sexp};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

fn obj(n: usize) -> Sexp {
    // SAFETY: fake aligned non-null addresses, never dereferenced in this test.
    unsafe { Sexp::from_word(std::ptr::without_provenance_mut(n * 16)) }
}

mod custom_u16 {
    use robigo_heap::{Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError};

    pub fn encode(v: &u16, enc: &mut PersistEncoder) {
        enc.write_u32(u32::from(*v) ^ 0x55aa);
    }

    pub fn decode(dec: &mut PersistDecoder<'_>) -> Result<u16, PersistError> {
        let w = dec.read_u32()? ^ 0x55aa;
        u16::try_from(w).map_err(|_| PersistError::Invalid("custom_u16 overflow"))
    }

    pub fn diff(a: &u16, b: &u16, cmp: &mut PersistDiff) {
        a.persist_diff(b, cmp);
    }
}

fn rebuilt_marker() -> u64 {
    0xdead_beef
}

#[derive(Debug, PartialEq, Persist)]
enum State {
    Empty,
    One(Sexp, i32),
    Pair { left: Sexp, right: Option<Sexp>, name: String },
}

#[derive(Debug, Persist)]
struct Sample {
    count: u32,
    flag: Cell<bool>,
    items: RefCell<Vec<Sexp>>,
    map: HashMap<String, i64>,
    set: HashSet<u8>,
    state: State,
    #[persist(with = "custom_u16")]
    tagged: u16,
    #[persist(rebuild = "rebuilt_marker()")]
    rebuilt: u64,
    #[persist(skip = "transient cache for test")]
    skipped: Vec<u8>,
}

fn sample() -> Sample {
    let mut map = HashMap::new();
    map.insert("alpha".to_string(), 10);
    map.insert("beta".to_string(), -20);
    let mut set = HashSet::new();
    set.insert(3);
    set.insert(7);
    Sample {
        count: 42,
        flag: Cell::new(true),
        items: RefCell::new(vec![obj(1), Sexp::NULL, obj(2)]),
        map,
        set,
        state: State::Pair { left: obj(3), right: Some(obj(4)), name: "hello".into() },
        tagged: 0x1234,
        rebuilt: 123,
        skipped: vec![9, 8, 7],
    }
}

#[test]
fn persist_round_trip_and_rebuild_skip() {
    let a = sample();
    let mut enc = PersistEncoder::new();
    a.persist_encode(&mut enc);
    let (bytes, roots) = enc.into_parts();
    assert_eq!(roots, vec![obj(1), Sexp::NULL, obj(2), obj(3), obj(4)]);

    // Simulate relocation on load: shift every non-null root address by +0x1000.
    let relocated: Vec<Sexp> =
        roots.iter().map(|s| if s.is_null() { Sexp::NULL } else { obj(s.addr() / 16 + 0x100) }).collect();
    // SAFETY: `relocated` holds aligned placeholder addresses never dereferenced here.
    let mut dec = unsafe { PersistDecoder::new(&bytes, &relocated) };
    let b = Sample::persist_decode(&mut dec).expect("decode");
    dec.finish().expect("no trailing bytes");

    assert_eq!(b.count, 42);
    assert!(b.flag.get());
    assert_eq!(*b.items.borrow(), vec![obj(0x101), Sexp::NULL, obj(0x102)]);
    assert_eq!(b.map, a.map);
    assert_eq!(b.set, a.set);
    assert_eq!(b.state, State::Pair { left: obj(0x103), right: Some(obj(0x104)), name: "hello".into() });
    assert_eq!(b.tagged, 0x1234);
    assert_eq!(b.rebuilt, 0xdead_beef, "rebuild expr must run on decode");
    assert!(b.skipped.is_empty(), "skipped field must decode to Default");
}

#[test]
fn persist_diff_reports_exact_field_path_and_ignores_rebuilt() {
    let a = sample();
    let mut b = sample();
    // Differences in `rebuilt` and `skipped` are intentionally ignored.
    b.rebuilt = 9999;
    b.skipped = vec![1, 2];

    let mut cmp = PersistDiff::new("sample");
    a.persist_diff(&b, &mut cmp);
    assert_eq!(cmp.first_diff(), None);
    assert_eq!(cmp.sexp_pairs().len(), 5, "3 items (incl NULL) + left + right");

    // Mutate a nested field and verify the reported path.
    b.state = State::Pair { left: obj(3), right: Some(obj(4)), name: "world".into() };
    let mut cmp = PersistDiff::new("sample");
    a.persist_diff(&b, &mut cmp);
    let diff = cmp.first_diff().expect("must catch nested mismatch");
    assert!(diff.contains("sample.state.Pair.name"), "unexpected diff: {diff}");

    // Mutate a `with` field.
    let mut c = sample();
    c.tagged = 0x4321;
    let mut cmp = PersistDiff::new("sample");
    a.persist_diff(&c, &mut cmp);
    let diff = cmp.first_diff().expect("must catch with-field mismatch");
    assert!(diff.contains("sample.tagged"), "unexpected diff: {diff}");
}

#[test]
fn persist_decode_rejects_truncated_and_trailing() {
    let a = sample();
    let mut enc = PersistEncoder::new();
    a.persist_encode(&mut enc);
    let (mut bytes, roots) = enc.into_parts();

    // Truncated buffer fails cleanly.
    let short = &bytes[..bytes.len() / 2];
    // SAFETY: placeholder roots never dereferenced.
    let mut dec = unsafe { PersistDecoder::new(short, &roots) };
    assert!(matches!(Sample::persist_decode(&mut dec), Err(PersistError::Truncated)));

    // Trailing garbage fails `finish()`.
    bytes.push(0xff);
    // SAFETY: placeholder roots never dereferenced.
    let mut dec = unsafe { PersistDecoder::new(&bytes, &roots) };
    let _ = Sample::persist_decode(&mut dec).expect("body decodes");
    assert!(matches!(dec.finish(), Err(PersistError::TrailingBytes)));
}

#[deny(unreachable_patterns)]
#[derive(Debug, PartialEq, Persist)]
enum SingleVariant {
    Only(u32),
}

#[test]
fn enum_invalid_tag_discriminant_diff_and_single_variant() {
    // Invalid tag reports both type name and observed u32 tag.
    let mut enc = PersistEncoder::new();
    enc.write_u32(7);
    let (bytes, roots) = enc.into_parts();
    // SAFETY: empty root slice.
    let mut dec = unsafe { PersistDecoder::new(&bytes, &roots) };
    assert_eq!(State::persist_decode(&mut dec), Err(PersistError::InvalidTag { what: "State", got: 7 }));

    // Multi-variant enum diff reports both variant names.
    let mut cmp = PersistDiff::new("state");
    State::Empty.persist_diff(&State::One(obj(1), 5), &mut cmp);
    let diff = cmp.first_diff().expect("variant mismatch must be recorded");
    assert!(diff.contains("enum variants differ (State): Empty vs One"), "unexpected diff: {diff}");

    // Single-variant enum compiles cleanly under #[deny(unreachable_patterns)] and round-trips/diffs.
    let mut enc = PersistEncoder::new();
    SingleVariant::Only(9).persist_encode(&mut enc);
    let (bytes, roots) = enc.into_parts();
    // SAFETY: empty root slice.
    let mut dec = unsafe { PersistDecoder::new(&bytes, &roots) };
    assert_eq!(SingleVariant::persist_decode(&mut dec).unwrap(), SingleVariant::Only(9));
    let mut cmp = PersistDiff::new("single");
    SingleVariant::Only(9).persist_diff(&SingleVariant::Only(10), &mut cmp);
    assert!(cmp.first_diff().unwrap().contains("single.Only.0"));
}
