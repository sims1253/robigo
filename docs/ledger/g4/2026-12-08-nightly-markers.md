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
  and whose binary artifact is still there. It reads every page of the
  last 7 days' runs (an older binary has expired) and orders them by
  creation time. A run still in progress is skipped, not waited for. When
  main's newest fully green run is more than a day old (or none is in the
  window), it writes a `::warning` and a summary line.
  `scripts/test-packages-commit.py` covers green, red with build and gate
  green, build red with gate green, gate red, a job named like the gate,
  list order, still running, artifact expired, nothing usable, a green run
  a day old, and a usable run past the first page.
- `binary` copies that run's binary into the nightly's own run, and every
  job takes the copy: the original can expire while `library` builds.
- The shards record the commit they measured (`run --commit`). A rerun of
  the workflow may pick another commit, and `download-artifact` then keeps
  an earlier attempt's shard where this attempt's is missing; the history
  and `absorb` leave out shards of another commit, so such a run is
  incomplete, not mixed.
- The history line records the run's conclusion (`history.py add
  --ci-conclusion`), and the page says when the commit's run was not green.
- `package-suite.py absorb --whole-run --commit SHA` checks the whole set
  before it writes a marker: every shard 1..n exactly once, each a full
  (not ratchet-only) run of SHA on the current `rv.lock`, its canary held
  (`valid` and every canary block passing), every matched block a recorded
  one. Otherwise it absorbs nothing and says why.
- `scripts/packages-markers.py` (`packages.yml`'s `markers` job) proposes
  the markers from one branch, `bot/package-markers`, with at most one open
  pull request into main, updated in place. Each night it rebuilds the
  branch from main, keeps what the open pull request already proposed
  (a block matched once and not tonight is the package gate's to report,
  not the bot's to drop), adds tonight's, and pushes under a lease on what
  it saw. Nothing is pushed when tonight adds nothing to an open pull
  request. It never pushes to main and never merges.

## CI of the markers pull request, with GITHUB_TOKEN only

The job uses only the run's GITHUB_TOKEN (contents, pull requests and
actions write). Pushes made with it start no `push` or `pull_request` run;
`workflow_dispatch` is the documented exception, so after each push the
script runs `gh workflow run ci.yml --ref bot/package-markers`. That run's
`Check` reports on the branch's head commit, which is what the required
check reads. ci-select runs every job on a dispatch (only `pull_request`
narrows), so a markers-only change runs all of CI, at most once a night; it
is not special-cased. A dispatched run is main-shaped: the pull-request-only
jobs and steps (`perf-base` and perf's comparison with it, the PR-only steps
of `Check`) do not run. A markers-only change moves neither.

To confirm on the first real bot pull request: that the required check is
satisfied by the dispatched run. If it is not, a person closes and reopens
the pull request, which starts a `pull_request` run as that person.

Opening the pull request needs one repository setting, Max's decision:
Settings > Actions > General > "Allow GitHub Actions to create and approve
pull requests" (off here: `can_approve_pull_request_reviews` is false).
Without it GitHub refuses `gh pr create` ("GitHub Actions is not permitted
to create or approve pull requests"). The job then does not fail: the
branch stays pushed with CI dispatched, and a `::warning` plus a summary
line give the compare URL (`/compare/main...bot/package-markers?expand=1`)
and the setting. `scripts/test-packages-markers.py` tests that path with
the refusal's message as a fixture, and the others: a new pull request, an
open one updated with its markers kept, nothing new, nothing beyond main, a
stale branch replaced under its lease, two open pull requests, a failed
lookup, any other create failure.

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

- `scripts/test-packages-commit.py`, `test-packages-markers.py`,
  `test-history.py`, `test-package-suite.py`, `test-pkglib.py`,
  `test-ci-select.py`; mutations of the picker, the whole-run check and the
  markers script each fail a test.
- actionlint on `ci.yml` and `packages.yml`.
- A dry run of `packages-commit.py` against the live API picked run
  48147967499 (a1652ca9b, conclusion `cancelled`, build and package-gate
  green).
- The dispatched nightly on main follows once this merges.
