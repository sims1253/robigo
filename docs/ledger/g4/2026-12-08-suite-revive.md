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

The same tree locally (robigo-packages:4.6.2 in docker, 6 CPUs, tarballs
cached), robigo binary from the worker (trixie build of 66dee73c7):

| step | result | wall |
|---|---|---|
| GNU R library (`sync --engine gnur`) | 221 installed | 13.5 min |
| GNU R recording (`record`, 3 runs, 20 packages) | 8,694 blocks | 17.4 min |
| smoke recording | 8 cases, transcripts unchanged from 4.5.0's | 8 s |
| robigo library (`install`) | 132 install and load | 4.1 min |
| robigo `run --update` | canary 9/9; 2,797 of 8,694 blocks; 4 of 20 green | 3.0 min |
| robigo `smoke --update` | 2 of 8 (6 pending on failed installs) | 3 s |
| `run --ratchet-only` (the gate) | 2,796 of 2,833; 0 regressed | 2.5 min |

Ranked with every failed dependency counted (a dependent names all of its
blocked dependencies): `Rf_match` 46, lazydata connection 21, Rcpp 15,
Matrix 9, `GEfromDeviceWidth` 5, `STRING_IS_SORTED` 3, the rest as above.
Packages at 0 blocks are install failures, scored with their cause:
ggplot2, Rcpp, dplyr, tibble, RcppEigen, purrr, stringr, tidyr, tidyselect.

One seeded marker was dropped before commit: `cli/test-progress-c/232ab54ab310`
("c api #1") matched in the seeding run and failed in both runs of the next
one. Its file compiles C against cli's progress API and crashes under
robigo in some runs (7 crashed files in one run, 4 in the next), so a single
match was luck. The markers come from one seeding run; the gate's two-run
check is what separates flakiness from a regression afterwards.

Libraries built before the key took the image definition and RECIPE 2
(`R_LIBS_USER`/`R_LIBS_SITE` = `NULL`) were renamed to the new keys, not
rebuilt: in the suite image the user and site library paths are empty, so
the change does not alter what was built there.

CI's `package-gate` on ae8ee57d2 (#1203's first run, cold cache, 4-vCPU
runner): 10.2 min in all. Library from nothing 396 s (132 installs), smoke
3 s, ratcheted blocks 159 s, checkout/setup/unit tests/upload about 55 s.
With every one of the 221 installing (the install step × 221/132, 663 s)
it is about 14.7 min: by the rt-ci budget rule a budget of 18 min and a
timeout of 36, under the job's 150, which stays.

Canary: 12 tests, adding #214 (a failure, then the test goes on) and #190
(`setClass`/`new` inside `describe()`/`it()`). Both engines score 12/12;
`describe()` reports as an empty block of its own and the `it()` block as
`"S4 in a test / pass: setClass and new inside it()"`.

## Experiments

- Key over `pkglib.py`'s text: rejected. Any edit of the module (the cause
  normalizer) rebuilt both libraries; the key now holds `pkglib.RECIPE`,
  bumped when the install command, environment or order changes.
- Test runs on the Colab worker: impossible to do validly. The chroot has
  no CAP_NET_ADMIN and no user namespaces, so a worker's network namespace
  has its loopback down. Installs run there; recordings and robigo's test
  runs run locally in docker (`--cap-add NET_ADMIN`). The harness probes
  `unshare -n`, then `-rn`, and stops when neither gives a loopback.
