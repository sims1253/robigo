//! A symbol rule that gives a heap bit is refused before the symbol is made
//! (its own process: the rule is registered once per process).
#![allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
use robigo_heap::types::SYMSXP;
use robigo_heap::{Core, StatsMode, flags, set_symbol_bits};

fn rule(name: &[u8]) -> (u8, u16) {
    if name == b"frozen_by_the_rule" { (flags::FROZEN, 0) } else { (0, 0) }
}

#[test]
#[cfg_attr(not(panic = "unwind"), ignore = "catches a panic: needs unwinding")]
fn a_symbol_rule_with_a_heap_bit_is_refused() {
    set_symbol_bits(rule);
    let mut c = Core::new();
    c.set_stats_mode(StatsMode::Report);
    let symbols = c.census_by_type()[SYMSXP as usize];
    for _ in 0..2 {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.install(b"frozen_by_the_rule").map(|_| ())));
        let msg = r.expect_err("refused");
        let msg = msg.downcast_ref::<String>().map(String::as_str).unwrap_or("");
        assert!(msg.contains("only NO_TRACKREFS is a symbol's"), "{msg}");
    }
    assert_eq!(c.census_by_type()[SYMSXP as usize], symbols, "a refused symbol is not counted");
    // nor noted in the allocation statistics (its name's CHARSXP is made,
    // and noted, before the arena refuses the rule)
    let report = c.stats_report();
    assert!(!report.contains("SYMSXP"), "{report}");
    // the arena's lock was released
    let s = c.install(b"an_ordinary_symbol").unwrap();
    // SAFETY: a published symbol.
    unsafe { assert_eq!(s.flags() & flags::FROZEN, 0) };
}
