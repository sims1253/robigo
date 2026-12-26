#!/usr/bin/env bash
# What CI's lint job checks: clippy on every target of every crate, with the
# features CI builds, warnings being errors. Cargo.toml lists the allowed lints.
# Then the rules no lint has: no safe public function of the runtime crates
# takes a raw Sexp (scripts/check-sexp-safety.py, #736), no map/set keys
# by raw Sexp or object address without a justification (scripts/check-address-keys.py),
# and every read of the outside world goes through robigo-inputs, the start's
# input record (scripts/check-start-inputs.py, #1219; clippy enforces it with
# each gated crate's clippy.toml, which this keeps whole), and the export
# allowlists match `scripts/gen-exports.py` byte-for-byte, are structurally
# valid, and leak no unintended `robigo_*` or Rust internal symbols
# (scripts/check-exports.py, #1275).
set -euo pipefail
cd "$(dirname "$0")/.."
# Run the four independent Python static checks concurrently before clippy.
python3 scripts/check-sexp-safety.py & p1=$!
python3 scripts/check-address-keys.py & p2=$!
python3 scripts/check-start-inputs.py & p3=$!
python3 scripts/check-exports.py & p4=$!
rc=0
for p in "$p1" "$p2" "$p3" "$p4"; do
  wait "$p" || rc=1
done
[ "$rc" -eq 0 ]
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
