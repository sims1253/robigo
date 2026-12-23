# The package suite

The most used CRAN packages' own test suites, on robigo, against GNU R
4.6.2. Both run on a library built from the same pinned sources, each with
its own `CMD INSTALL` (`scripts/pkglib.py`). See `docs/verification.md` for
the metric; `scripts/package-suite.py` is the tool.

| file | what | written by |
|---|---|---|
| `selection.tsv` | the packages, with the figures that selected them; `framework`, `filter` and `env` mirror each package's own test entry point, and `server` names the local test server its tests talk to | `select`, plus hand edits of those four columns |
| `rproject.toml`, `rv.lock` | the selection and its Suggests, resolved at one PPM snapshot: the versions of the tree | `lock` |
| `sources.tsv` | every locked package's source tarball at the snapshot, with its sha256: what both libraries are built from (`rv.lock` carries no checksums) | `lock` |
| `sweep.tsv` | the load sweep's list (#201): the 250 most depended-on packages at the snapshot and their hard dependencies, with sha256s, less what GNU R does not load (listed with the reason) | `lock-sweep` |
| `expected/<pkg>.jsonl.gz` | GNU R 4.6.2's outcome of every test file and block, recorded three times | `record`, which runs GNU R only |
| `passing-rt/<pkg>/<file>/<id>.pass` | the ratchet: one empty marker per block that matches | `run --update`, `absorb`; the nightly's `markers` job proposes them as a pull request |
| `passing/`, `smoke/passing/`, `own-passing/` | the historical 4.5.0 ratchets of the old runtime on PPM binaries: kept, never written | |
| `own-skips.tsv` | skip reasons a package's own code always takes, each citing its source line; such blocks leave the green floor's denominator | by hand |
| `smoke/cases/*.R` | user-level scripts, transcript-checked (`package-suite.py smoke`) | by hand |
| `smoke/expected/<case>.{stdout,stderr,status}` | GNU R 4.6.2's transcript of a smoke case, masked as runs compare | `smoke --record`, GNU R only |
| `smoke/passing-rt/<case>.pass` | the smoke ratchet | `smoke --update` |
| `runner.R` | runs one test file in one process and streams events (tinytest's too, one per expectation as it is collected) | |
| `canary/` | a package with one test per outcome, to check the harness on robigo | |
| `suite.Dockerfile`, `apt.txt` | `robigo-packages:4.6.2`: the GNU R 4.6.2 oracle image with the system libraries the pinned packages build against, and the pinned test servers (CI's `packages` image) | |
| `Dockerfile` | `robigo-oracle:4.5.0`, the historical oracle of the 4.5.0 recordings | |

A package enters the selection above 900,000 downloads in 30 days and 500
packages using it (distinct packages naming it under Depends, Imports or
LinkingTo, the R Observatory's "Used by"), and leaves only below 810,000 or
450, so a package at the line does not flap. The list is regenerated from
CRAN's index at the snapshot and cranlogs, because the Observatory's paged
listing refuses scripts and its data release is a 770 MB download. The
selection of snapshot 2026-11-01 was checked against that release: the same
20 packages.

## Test servers

The tests never reach the internet. A package whose tests need an HTTP
server gets one on the loopback of each test file's own network namespace,
started before R and killed with the file, the same for GNU R and robigo:

| `server` | what | the tests find it by |
|---|---|---|
| `httpbin` | `python3-httpbin` 0.10.2 (Debian trixie, pinned in `apt.txt`) on `127.0.0.1:80`, as `httpbin.org` | `HTTPBIN_TEST_SERVER=http://httpbin.org` |

curl uses it. Its helper reads `HTTPBIN_TEST_SERVER`, but through
`Sys.getenv("HTTPBIN_TEST_SERVER", find_test_server())`, and `Sys.getenv`
forces its default: the helper probes its fallback list whatever the
variable says, and stops when none of them answers. The last of the list is
`http://httpbin.org`, so that is the server's name. The name resolves to
127.0.0.1 in the whole oracle (`docker run --add-host`, and the options of
the CI container in `.github/workflows/packages.yml`); an `/etc/hosts` of each
worker's own would need a mount, which Docker's AppArmor profile refuses. A
worker without the server has nothing listening there, so the name still
leads nowhere, and the harness stops when the name does not resolve to the
loopback. Tests that name a host of the internet themselves
(`https://httpbin.org`, `https://google.com`) still find no network: GNU R
fails or skips them, so they are not scored. httr's tests are such: most of
them call `skip("httpbin is not reliable")` before anything else, and the rest
name their hosts, so httr runs without a server. A new server is an entry of
`SERVERS` in `scripts/package-suite.py` and a pinned package in `apt.txt`;
its responses are part of the recorded outcomes, so changing its version
means recording its packages again.

## Skips of the package's own

A package is green only when at least 80% of its blocks are scored, so that a
package whose tests mostly skip here (a missing Suggests, no network) does not
look done. Some skips have nothing to do with the machine: httr's
`skip_httpbin()` is `skip("httpbin is not reliable")`, called unconditionally.
`own-skips.tsv` lists such reasons for each package and version. A block GNU R
records as skipped, steadily and only for listed reasons, leaves the floor's
denominator. It is still scored as a block that robigo must skip the same way.
An entry needs a comment citing the line of the package's source that makes
the skip unconditional. `skip_on_ci()`, `skip_if_not_installed()`,
`skip_if_offline()` and tests of internet hosts are never listed: those are
exactly what the floor is for. The unit tests check that every entry has its
comment, matches the selection's version and appears in the recording, so a
new snapshot has to check the entries again.

## Moving to a new snapshot

New package versions bring new tests, so a snapshot is an epoch of the
metric: it changes only on purpose, in its own pull request.

```sh
scripts/package-suite.py select --snapshot DATE
scripts/package-suite.py lock --snapshot DATE
scripts/package-suite.py lock --own   # at the suite's snapshot: the packages both pin stay alike
scripts/package-suite.py record
scripts/package-suite.py record --own
scripts/package-suite.py run --update
scripts/package-suite.py run --own --update
```

Run the old and the new snapshot on the same robigo commit and put both
numbers in the pull request, so that the step on the chart is explained.
Delete `passing-rt/` before the `--update`: its block ids are hashes of the
old tests, and `scripts/ratchet.py check` fails on a marker that names no
block of the recording. This is the one case where markers go away; the
historical 4.5.0 `passing/` is another epoch's and stays untouched.

## Libraries

`scripts/package-suite.py sync` builds robigo's library (`--engine gnur`:
GNU R's) under `~/.cache/robigo-packages/lib/<engine>-<key>`, a view of the
engine's store (`store/<engine>`: each package built once, under a key of
its pin, its dependencies' keys and what an install depends on besides the
runtime's behaviour); `install` also loads every package and ranks the
causes of what fails. A build links what the store has, installs only what
it lacks, and says which (`built N, linked M from the store`). CI restores
main's store (`package-suite.py store --key`), and the nightly builds every
package again and reports where that differs from the store. Locally, robigo must be a
build that runs on Debian trixie's glibc, with its R_HOME tree:

```sh
ROBIGO=/path/to/trixie/robigo ROBIGO_RT_CHECKOUT=/its/checkout scripts/package-suite.py sync
```

## Own R packages (dogfooding)

The user's own R packages (github.com/sims1253) run as a separate group
(`--own`), scored and ratcheted like the CRAN selection but never mixed into
its numbers. They are pinned by git commit (each commit's source tree
hashed), their dependencies by the CRAN selection's snapshot, and their
library is built from source in the package store like the suite's (#488).

| file | what | written by |
|---|---|---|
| `own-selection.tsv` | the packages, pinned commits, test framework/filter, and exclusion reasons | by hand |
| `own-rproject.toml`, `own-rv.lock` | the non-excluded own packages and their dependencies, resolved from the CRAN snapshot plus git sources | `lock --own` |
| `own-pins.tsv` | each own package's commit, its date, its version and the sha256 of its source tree, checked whenever it is built | `lock --own` |
| `own-sources.tsv` | the sha256 of each CRAN tarball of the own closure (174, 102 of them pinned alike by the suite) | `lock --own` |
| `own-expected/<pkg>.jsonl.gz` | GNU R's outcome of every test file and block | `record --own`, which runs GNU R only |
| `own-passing-rt/<pkg>/<file>/<id>.pass` | the ratchet (`own-passing/` is GNU R 4.5.0's, kept as history) | `run --own --update`, the nightly's markers pull request |
| `smoke/cases/own-*.R` | user-level README/example scripts per own package | by hand |

```sh
scripts/package-suite.py lock --own
scripts/package-suite.py record --own [PKG...]
scripts/package-suite.py run --own [PKG...] [--update]
scripts/package-suite.py show --own PKG [--file PAT] [--all]
scripts/package-suite.py smoke own-dagriculture   # transcript-checked user scripts
```

Packages whose dependency tree is impractical in CI are listed in
`own-selection.tsv` with `reason_excluded` and are not run; they still get a
smoke case (absent until their dependencies are available). A filter drops
a test file only when GNU R itself cannot run it within the budget or it
dominates the nightly; docs/ledger/packages.md gives the measured time of
every file a filter drops. bayesfam keeps 8 files (33 s under GNU R, against
3,679 s and seven unfinished files unfiltered) and bayesgrove drops two
(245 s against 1,166 s). The nightly builds the group with the suite's, in
one fresh build over both groups' pins (`install --union`; never
`install --own --fresh` after the suite's, which re-keys the suite's
packages built on the ones both pin), and runs all seven and the own smoke
cases; ci.yml runs none of them (package-gate, on main, runs
`smoke --group cran`).
