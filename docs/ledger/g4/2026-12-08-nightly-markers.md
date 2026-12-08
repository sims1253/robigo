# G4 S: the nightly's commit, its markers, and two timeouts (#489)

Track S (`g4-packages`, #1190), branch `track/g4-suite-bot`, base `main`.

## Why

- The nightly measured the newest main commit whose `ci.yml` run was green.
  Since 2026-12-07 every main run has failed in `rt-release-crate-tests`
  (a timeout, track C's), so the nightly had no commit to measure
  (run 48148079650 failed in `binary`). A red job that is not the build or
  the package gate says nothing about the binary the suite measures.
- The ratchet markers a nightly earns (`tests/packages/passing-rt/`) reached
  the tree only when someone downloaded the shards and ran `absorb` by hand.
- `package-gate`'s timeout (150) and the sweep's (34) were not set by the
  rt-ci rule on the full tree.

## What changed

- `scripts/packages-commit.py` picks the commit: the newest completed
  `ci.yml` push run on main whose `build` and `package-gate` jobs succeeded
  and whose binary artifact is still there. A run still in progress is
  skipped, not waited for. When main's newest fully green run is more than a
  day old (or none is among the runs listed), it writes a `::warning` and a
  summary line. `scripts/test-packages-commit.py` covers green, red with
  build and gate green, build or gate red, still running, artifact expired,
  nothing usable, and a green run a day old.
- The history line records the run's conclusion (`history.py add
  --ci-conclusion`), and the page says when the commit's run was not green.
- `package-suite.py absorb --whole-run` absorbs only a complete night: every
  shard 1..n present and valid, each run on the current `rv.lock`. Otherwise
  it absorbs nothing and says why. Four tests cover it.
- `packages.yml`'s `markers` job runs it on the night's shards and, when
  markers changed, pushes them to `bot/package-markers` and opens a pull
  request if none is open.

Two repository settings only Max can change decide whether that pull
request appears and gets CI:

1. Settings → Actions → General → "Allow GitHub Actions to create and
   approve pull requests". Without it `gh pr create` fails with the job's
   token.
2. A `PACKAGES_BOT_TOKEN` secret (a fine-grained token with contents and
   pull-requests write). A push made with the job's own `GITHUB_TOKEN`
   starts no workflow, so the markers' pull request would get no CI. The job
   falls back to `GITHUB_TOKEN` when the secret is absent.

## Timeouts, by rt-ci's rule

budget = ⌈measured × 1.2⌉, timeout = 2 × budget, measured on the full tree.

- `package-gate`, from the slower of two cold runs: ae8ee57d2 (library
  396 s for 132 installs, smoke 3 s, ratcheted blocks 159 s for 2,833, the
  rest 55 s) and a1652ca9b on main (345, 2, 137, 63). Every pin installing:
  396 × 221/132 = 663 s. Every recorded block ratcheted: 159 × 8,694/2,833 =
  488 s. 663 + 488 + 3 + 55 = 1,209 s = 20.1 min: budget 25, timeout 50
  (was 150).
- `sweep`, from the fresh sweep (11.8 min, 239 of 436 installed): every pin
  installing, 11.8 × 436/239 = 21.5 min, plus fetching the tarballs (205 s)
  = 24.9 min: budget 30, timeout 60 (was 34).

## Verification

- `scripts/test-packages-commit.py`, `test-history.py`,
  `test-package-suite.py`, `test-pkglib.py`, `test-ci-select.py`.
- actionlint on `ci.yml` and `packages.yml`.
- A dry run of `packages-commit.py` against the live API picked run
  48147967499 (a1652ca9b, conclusion `cancelled`, build and package-gate
  green).
- The dispatched nightly on main follows once this merges.
