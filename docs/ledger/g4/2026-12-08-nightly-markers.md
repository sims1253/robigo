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
  and whose binary artifact is still there (its own `expired`: a rerun
  uploads a new one, so the run's age does not decide). Each needed job
  counts as of the latest attempt that ran it (`jobs?filter=all`): a rerun
  of another job leaves it as it was; a rerun of it that failed makes the
  run ineligible, and so does a row of either without an attempt number
  (the API's schema allows one). A test runs every combination of up to
  three attempts of both jobs, in both row orders: a commit is eligible
  exactly when both last ran green. It reads
  at most 3 pages of 100 runs, ordered by creation time, and says when it
  stopped at that bound without finding a commit. It probes (jobs, then
  artifacts) at most 40 completed runs: main's busiest days had about 20
  pushes (2026-12-05..07), and a main red for days must not spend the
  token's 1,000 calls an hour; the warning says how many it probed. A
  failed `gh` exits with gh's own message (a rate limit, say). A run still in progress
  is skipped, not waited for. When main's newest fully green run is more
  than a day old (or none is listed), it writes a `::warning` and a
  summary line.
- `binary` copies that run's binary into the nightly's own run, and every
  job takes the copy: the original can expire while `library` builds.
- `measure` stamps each result with what it measured (`nightly`: the
  commit, the library cache entry `library` saved, and whether it is the
  whole selection). A rerun of the workflow may pick another commit or
  rebuild the library, and `download-artifact` then keeps an earlier
  attempt's shard where this attempt's is missing; the history and `absorb`
  leave out shards stamped otherwise, so such a run is incomplete, not
  mixed. A rerun of failed shards only keeps `library`'s output, so its
  shards still count. The workflow stamps, not the harness: the picked
  commit may predate this change.
- The history line records the run's conclusion (`history.py add
  --ci-conclusion`), and the page says when the commit's run was not green.
- `package-suite.py absorb --whole-run --commit SHA --library KEY` checks
  the whole set before it writes a marker: every shard 1..n exactly once,
  each stamped as a run of the whole selection on SHA and KEY, not
  ratchet-only, on the current `rv.lock`, its canary held (`valid` and
  every canary block passing), every matched block a recorded one.
  Otherwise it absorbs nothing and says why.
- `scripts/packages-markers.py` (`packages.yml`'s `markers` job) proposes
  the markers from one branch, `bot/package-markers`, with at most one open
  pull request into main, updated in place. Each night it rebuilds the
  branch from main, keeps what the open pull request already proposed
  (a block matched once and not tonight is the package gate's to report,
  not the bot's to drop), adds tonight's, and pushes under a lease on what
  it saw. Nothing is pushed when tonight adds nothing to an open pull
  request. It never pushes to main and never merges.

## CI of the markers pull request, with GITHUB_TOKEN only

The job uses only the run's GITHUB_TOKEN (contents and pull requests
write). Main's ruleset requires `Check` and `Agent context budget`
(`gh api repos/sims1253/robigo/rules/branches/main`). GitHub's docs settle
how a bot pull request can meet them:

- A push made with GITHUB_TOKEN starts no run.
- A `workflow_dispatch` run on the branch does start, but "checks reported
  by its jobs do not appear in the pull request's checks section ... they
  do not satisfy a required status check in a branch ruleset" (Troubleshooting
  required status checks, "Checks from some workflow jobs are not
  evaluated"). `Agent context budget` runs on `pull_request` only anyway.
  So the job dispatches nothing.
- A pull request that GITHUB_TOKEN opens or pushes to (`opened`,
  `synchronize`) gets `pull_request` runs "in an approval-required state"; a
  user with write access starts them with "Approve workflows to run" in the
  pull request (GITHUB_TOKEN, "When GITHUB_TOKEN triggers workflow runs").

So with GITHUB_TOKEN each night's new or updated bot pull request waits for
a maintainer to approve its runs; the job summary and the pull request's
body say so. These are pull_request runs, so ci-select narrows them as for
any pull request, and `rt-release-crate-tests` (push and dispatch only, the
job that times out on main today) does not run on them.

## Max's two optional switches

Nothing depends on either; without both the job behaves as above.

1. **`PACKAGES_BOT_TOKEN`**, a repository secret: a fine-grained personal
   access token for this repository only, with
   Contents and Pull requests read and write. When it is set, the bot
   pushes and opens the pull request as that identity, so its CI runs
   start by themselves, with no approval and no need for switch 2. The
   script passes the token to git and gh through the environment only
   (`credentials()`; the checkout persists none), never as an argument or
   in a message; `scripts/test-packages-markers.py` checks which token
   reaches `git push`, `gh api` and `gh pr create` on both paths, and that
   none is printed. Git and gh get an environment built from an
   allow-list (PATH, HOME, LANG, LC_ALL, GITHUB_REPOSITORY, GH_REPO, plus
   the injected token and header), so no inherited variable such as
   `GIT_CURL_VERBOSE` (which traces when merely set) or `GH_DEBUG` reaches
   them, and git's trace targets (`GIT_TRACE*`, `GIT_TRACE2*`) are pinned
   to `0`, which overrides `trace2.*Target` in git config (an empty value
   falls back to it). Everything the script says, writes to the summary or
   raises, `sh()`'s failures and argparse's errors included, has the token
   and its base64 forms (with and without `x-access-token:`, padded and
   unpadded) replaced by `***`. Tests: real git against a local HTTP server
   with tracing switched on in the environment and in its HOME's git config
   (a control run shows that tracing writes the header), asserting on its
   output and every file it could write; a failing child and an exception
   carrying each form, each replaced whole.
2. **The create-PR setting** (used only without the token):
   Settings > Actions > General > "Allow GitHub Actions to create and approve
   pull requests" (off here: `can_approve_pull_request_reviews` is false).
   Without it GitHub refuses `gh pr create` ("GitHub Actions is not permitted
   to create or approve pull requests"). The job then does not fail: the
   branch stays pushed, and a `::warning` plus a summary line give the compare
   URL (`/compare/main...bot/package-markers?expand=1`) and the setting; a
   pull request a person opens there runs CI as usual.
   `scripts/test-packages-markers.py` tests that path with the refusal's
   message as a fixture, and the others: a new pull request, an open one
   updated with its markers kept, nothing new, nothing beyond main, a stale
   branch replaced under its lease, two open pull requests, a failed lookup,
   any other create failure.

To confirm on the first real bot pull request: without the token, that it
shows the approval banner and that the approved runs report `Check` and
`Agent context budget` on it; with it, that those runs start by themselves.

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
