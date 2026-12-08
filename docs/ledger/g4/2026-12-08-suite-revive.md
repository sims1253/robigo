# G4 S1: the package suite on GNU R 4.6.2, from source

Track S (`g4-packages`, #1190 item 1), with #311. Branch
`track/g4-suite-revive`, base `main` at 2b3cfff9c.

## Why

The package suite, its smoke tier and CI's `smoke`, `package-gate` and the
scheduled `packages.yml` ran the old runtime on GNU R 4.5.0's PPM binaries.
G3 is source compatible with GNU R's C API, not binary compatible, so since
the M7 flip none of it ran (`docs/ledger/g3/2026-12-07-m8-exit.md` §6).

## What changed

- `scripts/pkglib.py`: a pinned library built from source for one engine
  (`R CMD INSTALL` or `robigo CMD INSTALL`): dependency-ordered parallel
  installs with a time limit, outcomes kept per package
  (`installed`, `install-failed` with the normalized first error, `timeout`,
  `dependency-failed`), loads in fresh processes, causes ranked by the
  packages each blocks. Cached by a key over the pins, the engine's install
  inputs (the image's definition; robigo: headers, the symbols its binary
  exports, `rt-home.sh`, `rt-home-db.sh`, the tarball pin) and the install
  recipe. One build of a library at a time (a file lock); a dependent is
  classified once all its dependencies settle. `scripts/test-pkglib.py`.
- `scripts/package-suite.py` records on GNU R's library and runs robigo on
  its own; a package robigo cannot install fails its blocks with the cause;
  `install` is the install/load triage; `key` prints a library's key.
  `sources.tsv` pins all 221 tarballs by sha256.
- #311: `runner.R` streams tinytest results per expectation (tinytest's
  `output()` constructor wrapped in its namespace; `ignore()` streams `drop`).
- Image: `tests/packages/suite.Dockerfile` (oracle 4.6.2 + `apt.txt`, now the
  `-dev` packages source builds need); CI's `packages` target.
- CI: `package-gate` (smoke, then the ratcheted blocks) in `ci.yml`;
  `packages.yml` scheduled again with a `library` job that builds robigo's
  library from nothing, which the shards take from the same run;
  `.github/actions/package-cache` keyed on the library and the run, newest
  restored. `history.py` leaves the gate's ratchet-only result out of the
  package score.
- Ratchets: `passing-rt/`, `smoke/passing-rt/` active and checked by
  `scripts/ratchet.py check`; the 4.5.0 `passing/`, `smoke/passing/`,
  `own-passing/` kept and counted.

## Measurements

Install/load of the 221-package tree from source, Colab `g4-s` (Debian
trixie oracle chroot, 8 vCPU), commit 66dee73c7 (main 2b3cfff9c + this
branch's harness, no runtime change):

| engine | installs | loads | wall |
|---|---|---|---|
| GNU R 4.6.2 | 221 | 221 | 16 min |
| robigo | 132 | 132 | 4.7 min (failures cut the tree) |

robigo: 18 install-failed, 71 dependency-failed, 0 load errors after an
install. Causes by packages blocked: `Rf_match` undefined (40; data.table,
proxy, vctrs), lazydata `load()` "error reading from connection" (14),
Rcpp segfault in the install's test-load (13), Matrix's missing
`R_ext/Print.h` (7), `GEfromDeviceWidth` (4), pak's "not set up to install
source packages" (2), `R_InitInPStream` (2), `R_atof` (2),
`STRING_IS_SORTED` (2), `GEaddDevice2`, `R_InputHandlers`,
`R_tryEvalSilent` (1 each). Sent to the foreman, routed to tracks A, R2, R3.

## Experiments

- Key over `pkglib.py`'s text: rejected. Any edit of the module (the cause
  normalizer) rebuilt both libraries; the key now holds `pkglib.RECIPE`,
  bumped when the install command, environment or order changes.
- Test runs on the Colab worker: impossible to do validly. The chroot has
  no CAP_NET_ADMIN and no user namespaces, so a worker's network namespace
  has its loopback down. Installs run there; recordings and robigo's test
  runs run locally in docker (`--cap-add NET_ADMIN`). The harness probes
  `unshare -n`, then `-rn`, and stops when neither gives a loopback.
