//! In-process, coverage-guided fuzzing of `readRDS()`/`unserialize()`.
//!
//! scripts/fuzz.py mutates an uncompressed RDS file and runs the whole
//! binary per input; this harness feeds raw bytes straight into
//! `robigo_rt::serialize::unserialize_bytes` in one process, with coverage.
//! A bare isolate is enough: unserialize resolves symbols lazily and a
//! malformed stream must end in an error, never a panic.
//!
//!   cargo +nightly fuzz run rds --fork 16 -max_len=65536

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = robigo_rt::rds_fuzz_decode(data);
});
