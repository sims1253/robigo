# robigo: verification

Everything robigo does is checked against GNU R by a machine. There is one
runtime, G3 (`robigo-heap`, `robigo-rtcore`, `robigo-rtbuiltins`,
`robigo-rt`, `robigo-rtapi`), and one gating oracle, GNU R 4.6.2
(docs/g3.md L3, § Oracles below). `robigo` (`crates/robigo-cli`) and
`robigo-rt` (`-p robigo-rtapi --bin robigo-rt`) are two binaries over the
same front end (`robigo_rtapi::cli::run_main`). Both boot GNU R's way from
an `R_HOME` tree with base's lazy-load database, `.robigo/rt-home-db`, which
`scripts/rt-home-db.sh --robigo-rt BIN` writes; without it a start exits 2
naming that command. This document lists the checks, how to run them, and
the rules that keep results from sliding back.

## Build

```sh
scripts/build.sh          # release build, copied to .robigo/bin/robigo
```

All worktrees share cargo's target directory (`~/.cache/cargo-target`),
so its `release/robigo` belongs to whoever built last. `scripts/build.sh`
builds and copies under a lock; the harnesses below use
`.robigo/bin/robigo` of the current worktree. A workspace crate's
artifacts have the same name in every checkout, so each checkout names
itself to its crates (`ROBIGO_WORKTREE` in `.cargo/config.toml`) and
cargo rebuilds them when another checkout built them last.

Cargo never deletes old artifacts: a unit gets a new hash whenever its
features, flags or dependency versions change, and branches differ in all
of these, so the directory grows. `scripts/prune-target.py` deletes, under
each profile's `.cargo-lock`, the units and incremental caches that no
build has read or written for five days (`-n` lists them, `--days N`
changes the limit). Every build reads the fingerprints of its whole graph,
so a unit in use stays (reads update access times under Linux's default
`relatime`; the script refuses a `noatime` mount); a deleted one costs a
rebuild.
`scripts/test-prune-target.py` checks both of Cargo's build-directory
layouts. Run it by hand or from a timer. Never point `CARGO_TARGET_DIR` at
a directory of your own: each holds several GB. If a task truly needs one
(a build that must not mix with others), delete it before handing back.

A tool's temporary directories come from `scripts/scratch.py`
(`scratch_dir(prefix)`): builtin-diff's `a4-*`, perf.py's `rt-bars-` and
`rt-gnur-`, rast.py's and the C API bench's. A tool removes its own
directories on every exit path, an exception or SIGTERM included (which
first ends its descendants). A run killed by SIGKILL (an OOM kill) still
leaves them; remove those by hand: your own entries with those prefixes in
`/tmp` that are more than six hours old, with nothing in them newer, and
that no process has as its working directory or holds open (`/proc/*/cwd`,
`/proc/*/fd`). `scripts/test-scratch.py` checks the module and each tool;
the conformance runner's test fakes live in cargo's `target/tmp` and are
swept by process id.

## Correctness

| check | command | what it compares |
|---|---|---|
| unit tests | `cargo test --release -p <crate>` | crate-level tests |
| parser oracle | `cargo test --release -p robigo-syntax` | parse trees against GNU R's `parse()` |
| text oracle | `cargo test -p robigo-text` | number and string formatting against GNU R 4.6.2's `format.info()`, `format()`, `encodeString()`, `print()` and `as.character()` in C.UTF-8 and C, and collation against its ICU root collator (`order()` of 10,000 generated strings and the signs of 20,000 pairs, recorded in the oracle image) (`crates/robigo-text/oracle/record.sh` records them); the collation each of 1,300 locale names opens and the order of 200 random strings in each of ICU 76.1's 102 collations, against ICU itself (`oracle/collate-locales.py N` records N) |
| parse corpus | `scripts/parse-corpus.py check` | parse trees and parse errors of the fastr/gnur-tests/gnur-examples corpora and GNU R's own sources against GNU R's dumps (`tests/parse/passing/` ratchets) |
| conformance | `cargo test --release -p robigo-cli --test conformance` | the `robigo` binary on `tests/rt/**/*.R` and the ratcheted `tests/r` cases against GNU R 4.6.2's recordings (`<suite>/R-4.6.2/`), stdout, stderr and exit status as bytes (§ Oracles). The same file's `compiled_matches_interpreted` runs `tests/r/jit`, `tests/r/basics` and `benchmarks/suite/nbody.R` with the native JIT on and off (`ROBIGO_JIT=1` and `0`) and requires the same output. The tests make the binary's database tree themselves (`crates/robigo-rtapi/tests/common/db_tree.rs`) |
| rt conformance | `scripts/rt-home-db.sh --robigo-rt BIN && cargo test --release -p robigo-rtapi --test conformance` | the same cases with the `robigo-rt` binary (`ROBIGO_RT_BIN`), the one `scripts/rt-ci.py`'s conformance steps and modes run, under the default boot (base from `.robigo/rt-home-db`). All 9 base packages with native code (`tools`, `utils`, `methods`, `graphics`, `grDevices`, `grid`, `splines`, `parallel`, `stats`) are compiled into the binary (`BUILTIN_PKGS`, `crates/robigo-rtapi/src/pkgs/mod.rs`); the tree's `library/*/libs/` hold no base-package `.so` (`scripts/rt-home.sh`; an optional `grDevices/libs/cairo.so` is built only where cairo is installed) |
| rt boot from base's database | `scripts/rt-home-db.sh --robigo-rt "$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/robigo-rt" && ROBIGO_RT_HOME_DB=1 cargo test --release -p robigo-rtapi --test boot_db` | robigo-rt's default boot (`ROBIGO_RT_BOOT` unset, or `rdb`): `scripts/rt-home-db.sh` runs base's database rule (`makebasedb.R`, robigo-rt booted from base's source) into a copy of the `R_HOME` tree and installs `baseloader.R` as its base file; the test boots from it (byte-code closures, baseloader.R's symbols and S3 table, base's 1407 names) and pins the system profile's lines that still stop. The rt job runs both after the `R_HOME` tree |
| rt translation cache with source references | `scripts/rt-srcref-tcache.sh --robigo-rt BIN` | a tree built with `R_KEEP_PKG_SOURCE=yes` (about 35 s with its cache): the compiler's functions keep their srcrefs through its database, and the closures `compiler:::make.codeBuf` makes (MAKECLOSURE) get the srcref that is their pool constant (`identical()`), with the translation cache on (hits), off and in verify mode (none differing). The cache reads only the tree's own databases, so no smaller database stands in. A release check, not yet in CI |
| corpora | `scripts/corpus.py run NAME` | below |
| fuzzing | `scripts/fuzz.py parse\|rds` | mutated scripts through `parse()` and mutated RDS files through `readRDS()`: a panic, failed allocation, stack overflow or fatal signal is a finding; reproducers land in `.robigo/fuzz/` |
| builtin differential | `scripts/builtin-diff.py run [--only NAME]` | robigo-rt's builtins against GNU R 4.6.2 on generated inputs, out of process (§ Builtin differential) |
| builtin coverage | `scripts/builtin-coverage.py --check BIN` | the names.c builtins robigo lacks or registers as the wrong kind, and the "not implemented yet" / "not supported" refusals in the sources, against `scripts/builtin-coverage.baseline`: one that is not listed fails (`--update` lists it, and the review sees the diff) |
| README counts | `scripts/readme-claims.py [--robigo BIN]` | the counts README.md claims (ratchet markers in total and per suite, implemented builtins) against the tree and the binary: each is a floor, so a README that claims more than is measured fails and one that lags passes and prints by how much; the names.c total must match exactly. Pull requests do not edit these counts: the nightly bot's marker PR and `--update` (rewrites them in place) do. `--exact` requires every count to equal its measurement. A pattern that matches nothing or twice, or a measurement of 0, fails (`scripts/test-readme-claims.py`, in the lint job) |
| heap images | `cargo test --profile quick -p robigo-heap --test image` (and `--lib -- image::`) | G6 stage 1 (`crates/robigo-heap/src/image`, docs/ledger/g6/2026-12-09-heap-image.md): a heap after the freeze, written and loaded at its link address and relocated (its range taken), is the written graph from the roots (`image::graph_digest`: types, lengths, payloads, attributes, header bits, symbol and CHARSXP cache identity); the loaded heap collects under gctorture with churn, frees its unreachable ordinary objects, never sweeps its frozen ones, and keeps a barrier-logged store's value; a child process of the test binary loads at the link address taking over the image's constants and symbols with no word rewritten; the mover refuses a loaded heap |
| heap images as damaged input | `scripts/heap-image-mutate.py [--runs N] [--rehash-runs N] [--seed S]` | an image (robigo-heap's `heap_image` example, which the script builds) with its header or tables damaged, or its length changed, is a miss with a reason (exit 3), never a load, a signal, a panic or a hang; tables forged under the key (`--rehash-runs`) end the tables' checks as a miss or an accepted table. rt-ci's modes shard runs it (seed 1); `scripts/test-heap-image-mutate.py` (lint job) tests the script |

Everything beyond the gate — valgrind's other tools (memcheck, massif),
sampling (`scripts/samply.sh`), the cargo-fuzz harnesses (`fuzz/`:
`parse`, `rds`, `rtc`), differential eval fuzzing (`scripts/fuzz-eval.py`,
which still carries the old runtime's oracle and tier matrix: see
`docs/profiling.md`), test-case reduction
(`scripts/reduce.py`) and compiler-output inspection — is documented in
`docs/profiling.md`, with
the local-machine setup and this round's findings in
`docs/ledger/perf-tools.md`.

### Builtin differential

`scripts/builtin-diff.py` (A4; `docs/g3.md` §10, §16) compares
robigo-rt's builtins with GNU R 4.6.2's on generated inputs, out of process.

- **Rows:** `tests/builtin-diff/rows.toml` has one table per builtin, by its
  names.c name. An empty table is a valid row; the file's header lists the
  fields. `check-rows` reports a registry builtin that has neither a row nor
  a reason under `[uncovered]`, so a newly ported builtin shows up, and an
  `[uncovered]` name the registry lacks. Both fail (`UNLISTED_FAILS`; they
  were warnings while the builtin PRs queued before A4 drained), so a pull
  request that registers a builtin gives it a row or a reason. A builtin with both a row and a reason always
  fails. A row's `domain` or `typical` key must name one of its arguments
  (gen.R stops otherwise). A wrapper that passes `as.character(x)` names
  nothing, so such a row gives `args`. A special runs when its row says
  `special = true`: its arguments reach it as the case's symbols `a1`,
  `a2`, ..., the same expressions in both runtimes.
- **Cases:** `scripts/builtin-diff/gen.R` makes them, in GNU R alone, from
  one value lattice (version 2, about 70 values with their decorations).
  Two fixture pools are outside `@any`, for the rows that name them:
  - `@env`: environments with bindings, a locked binding, locked, with an
    active binding, empty, base and global;
  - `@fun`: closures that append their arguments to `.a4log` in the global
    environment, plus `sum`.
  The kinds are:
  - every value alone in every position;
  - a greedy pairwise covering set;
  - 200 seeded random tuples;
  - the row's `extra` expressions;
  - for an `.Internal` with a base wrapper, up to 300 calls of the wrapper.

  The primary calls are `.Internal(f(...))` itself, the boundary ports are
  written against. At most 25 generated cases of a row hold a large value
  (one whose serialization is over 64 KiB). The batch holds each value
  once; a case names its values, and the driver gives each case its own
  copy. The same row and seed give a byte-identical batch.
- **Running:** `scripts/builtin-diff/driver.R` runs a batch in both runtimes.
  Before each case it empties the global environment and sets the case's
  RNG state: a Pure row's cases start from Mersenne-Twister seeded 42; an
  Rng row's cycle through the kinds, an absent `.Random.seed` and a corrupt
  one. Each case is a closure `a4case` over a fresh environment that binds
  the arguments `a<i>` and an alias `alias<i>` of each. So `error()` reports
  `a4case()` and `errorcall()` the builtin's call.
- **Records:** each case's record (`saveRDS`, version 3, uncompressed) holds:
  - the value and its visibility;
  - each warning and message in order: message, class, call;
  - the error;
  - each binding after the call: `list(unchanged = TRUE)` when its
    serialization is the same as before the call, else
    `list(unchanged = FALSE, value)`;
  - the global environment's names;
  - `.Random.seed`;
  - `.a4log`: what the fixture closures were called with, in order.

  A big value (the call's, or a changed binding's), one whose
  serialization would be over 16 MiB (`A4_BIG_BYTES`) and holds no
  reference object, is recorded as its summary: type, length, attribute
  names, its first and last 3 elements. The value itself goes to
  `<id>.big<k>.rds` (`saveRDS` version 2, which writes plain vectors, so
  both runtimes write the same bytes), and the harness replaces that by its
  sha256 at once. The driver marks each summary `<id>.big<k>.want`, and a
  case passes only with the same marks on both sides, each with its
  digest, and the digests equal. A value over 1 GiB (`A4_BIG_MAX_BYTES`),
  which an expanded copy might not fit under the address-space cap, stays
  in the record as before (`seq.int(intmax)`, compact in GNU R).

  The records are compared byte for byte. So is what each case printed: the
  driver writes a marker line before each case, and the harness splits
  stdout at them. A case counts as done when its `.ok` marker exists, which
  the driver writes after the record, so a crash while writing the record
  costs that case and no other.

  An External row's cases each run in a process of their own, in a fresh
  directory at the same absolute path (`/tmp/robigo-a4-<uid>-<key>`) in
  GNU R's container and on the host. The environment is made from nothing
  but the one below plus `PATH`, `HOME` and `TMPDIR`, so `Sys.getenv()` and
  the paths a case sees are the same for both runtimes. The files a case
  leaves in its directory are compared too: path, kind, mode, size and
  sha256, the directory's own mode first. Every runtime process runs under
  umask 022, which is part of the key. The record does not hold the process
  environment, so `Sys.setenv` and `Sys.unsetenv` rows read it back in
  their `extra` cases; a zero-length `Sys.getenv` (the whole environment)
  is not generated, because the R_* and harness variables differ. Such rows default to 150 cases. `render.R`, run in any R ≥ 4, names the
  first field that differs, for display only.
- **Environment:** both runtimes run in this environment, which is part of
  the cache key:
  - `LC_ALL=C.UTF-8`, `LANGUAGE=en`, `TZ=UTC`, `R_DEFAULT_PACKAGES=NULL`,
    `--vanilla`;
  - `R_ENABLE_JIT=0`, or 3 for a row with `jit = "both"`, run again as
    `<name>@jit`;
  - a 2 GiB address-space cap per process (`RLIMIT_AS`), 4 jobs;
  - a scratch directory as the working, home and temporary directory;
  - no network: `unshare -rn` where it is allowed, `--network none` for the
    docker side. CI's oracle container refuses unshare, so there the job's
    network is present.
- **Classes:** a case is one of:
  - `pass`;
  - `mismatch`;
  - `not-implemented`: robigo-rt's record has "is not implemented yet";
  - `crash`;
  - `timeout`: 10 s with no record. A crash or a hang costs that case, and
    the driver restarts at the next;
  - `resource`: GNU R reports an allocation failure under the cap.
    Excluded;
  - `oracle-crash`: GNU R itself died or hung, or its two runs of the
    batch gave the case different records. GNU R's side runs every batch
    twice: a raw `.Internal` call with an input its wrapper never passes can
    read memory it should not. Excluded.

  robigo-rt failing to allocate where GNU R did not is a `crash`. A driver
  whose self-test fails stops the run with "driver unusable on <runtime>:
  <what>", and so does a runtime that dies before its first case.
- **The score:** `run --only NAME` prints
  `NAME: pass / total (not-implemented k, crash c, timeout t, resource r excluded, oracle-crash o excluded)`,
  then the mismatches by field and the failing calls (`--show N`, new ones
  first). It exits non-zero on a failure not in the known list. `--seed N`
  generates another set, to which no known list applies.
- **The ratchet:** `tests/builtin-diff/known/<row>.txt` lists the failing
  case ids at seed 0, under a header with the row's key. `run` fails on a
  failure that is not listed. `--update` removes the ids that pass now, and
  writes the list of a row that has none. It never adds to an existing
  list. A changed generator, driver, lattice or row changes the key; the
  lists are then refused until `--regen-known` rewrites them, in a PR
  titled `builtin-diff:` that shows each row's pass/total before and after.
- **The key:** a row's key hashes gen.R, driver.R, the row, the seed, the
  environment above, the JIT setting, and the oracle image's content tag
  (from `scripts/ci-image.sh refs`, so it is the same locally and in CI).
  It also covers GNU R's side's version, which counts the double run.
- **GNU R's side** is cached by key, under `~/.cache/robigo-research/builtin-diff`,
  or `--data` / `ROBIGO_BUILTIN_DIFF_DATA`. A missing row is made in the
  oracle image with docker. In CI, the `builtin-diff-data` job makes the
  records in the oracle image (`oracle --all`) and caches them by
  `builtin-diff.py key`; the rt job restores them.
- **The bar:** `plant --plant-rt BIN` runs the planted rows and a control
  with robigo-rt and with a build with `robigo-rtbuiltins/diff-plant`. That
  build has one wrong behaviour per compared field:
  - `nchar`: a value, and `errorcall` for `error`;
  - `seq_len`: a warning's text;
  - `names`: an attribute written on the shared argument;
  - `abs`: a panic;
  - `set.seed`: one more draw;
  - `nzchar`: printed output;
  - `assign`: a second binding in an environment that is neither the
    global one nor the value;
  - `do.call`: one more call of the function (the log, and the warnings
    a warning fixture gives);
  - `Sys.getenv`: a file left in the working directory.

  A plant on a builtin the driver itself calls (`assign`, `do.call`,
  `Sys.getenv`) trips only on a case's own call, whose first argument is
  the symbol `a1`.

  Each must fail in its own field, the panic must cost only its own cases,
  and the control must not change. `ci`, rt-ci.py's step, runs
  `check-rows`, then `run`, then `plant`; `plant` reuses `run`'s results
  for the planted and control rows, so only the plant binary runs them again.

### Timezone fixtures

A conformance script can have a `.tzdir` sidecar, for example
`tests/r/datetime/zones.tzdir`. It contains one directory path relative to
the script. `scripts/regen-expected.sh` and the conformance runner resolve
it to an absolute path and set `TZDIR` before starting GNU R or robigo,
in every tier and mode. Both clear inherited `TZDIR` for scripts without a
sidecar. A missing fixture directory fails the run.

Named-zone tests use `tests/r/datetime/zoneinfo`, pinned to Debian tzdata
2026e. Its README documents provenance and regeneration. Record in the
4.6.2 oracle image (`scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh
FILE.R`), never with the host's R. The fixture keeps timezone rule updates
from changing expected output or masking runtime regressions.

### Locale fixtures

A conformance script can have a `.locale` sidecar, for example
`tests/rt/platform/locale-c.locale`. It holds the `LC_ALL` the script runs
under instead of `C.UTF-8`; `scripts/regen-expected.sh` and the runner
(`robigo_conformance::command`) both set it.

A locale the machine need not have (en_US.UTF-8, sv_SE.UTF-8) needs the
case's `.requires` to name `glibc-locpath` too. Both then set `LOCPATH` to
the directory `scripts/locale-path.sh` makes, whose locales (it lists
them) are glibc's C.UTF-8 (`/usr/lib/locale/C.utf8`; the script fails
where that is missing, and never falls back to C). Both clear an inherited
`LOCPATH` for every other case. What such a case may record:

- Real: the locale names (`Sys.getlocale`), the codeset, R's UTF-8 switch
  (``l10n_info()$`UTF-8` ``), and ICU's choice of collator by the
  `LC_COLLATE` name.
- Not real: every category's data is C.UTF-8's (`LC_TIME`, `LC_MONETARY`
  and `LC_NUMERIC` formats, `strcoll`). A case must not record those.

The runner assumes the tag on a linux-gnu harness. A lane whose binary
under test is no glibc one (a wasm32 robigo-rt run by that harness)
withholds it with `ROBIGO_CONF_WITHHOLD=glibc-locpath`, which removes any
tag of `KNOWN_FEATURES` from what the run has.

### Oracles

GNU R 4.6.2 is the oracle every gate compares with (docs/g3.md L3,
§14.3). `scripts/oracle-versions` is the one list of the pins, in the
format its header states, which `crates/robigo-conformance` (at compile
time), `scripts/corpus.py`, `scripts/regen-expected.sh` and
`scripts/ci-image.sh` read (`scripts/test_corpus.py` checks the readers and
CI's references to them). It holds two names:

- `rt=4.6.2`: the gate. The conformance runner's column `RT` (the one both
  conformance tests use), `scripts/corpus.py run`/`show` and the `passing-rt/`
  ratchets compare with it.
- `gated=4.5.0`: the old runtime's pin, kept as the name of the historical
  recordings that sit beside each script and each corpus's `expected_file`,
  and of the `passing/` markers recorded against them. It is still the
  default of `scripts/regen-expected.sh` and `scripts/corpus.py record`, so
  pass the version when recording (below).

`scripts/r-tarballs.sha256` pins each version's upstream tarball by
sha256; a version not listed there cannot record.

| version | image | built from |
|---|---|---|
| 4.6.2 | the CI image's `oracle-4.6.2` (`select` output `image_oracle_4_6_2`); locally `robigo-oracle:4.6.2` | the pinned tarball, compiled on Debian trixie as Debian's `debian/rules` configures r-base (`.github/ci-image/oracle.Dockerfile`) |
| 4.6.2, package suite | the CI image's `packages` (`image_packages`); locally `robigo-packages:4.6.2` | the 4.6.2 image with the system libraries the pinned packages build against (`tests/packages/suite.Dockerfile`, `apt.txt`) |
| 4.5.0 (historical) | the CI image's `base` (Debian trixie's `r-base-core 4.5.0-3`); locally `robigo-oracle:4.5.0` (`tests/packages/Dockerfile`) | Debian's package; the GNU R of the package suite's historical 4.5.0 recordings |

The 4.6.2 image is a source build because Debian ships 4.6.2 only in
unstable. Unstable moves: a superseded package leaves the archive. It also
has another glibc, and GNU R uses the C library's `sinpi` and friends, so
a different glibc would mix C library changes into the 4.5.0 → 4.6.2
comparison. The image keeps the 4.5.0 oracle's platform (trixie's gcc,
glibc, reference BLAS/LAPACK and tzdata, the same `R_HOME`, library paths
and `capabilities()`) and replaces only R. `scripts/ci-image.sh` hashes
its inputs separately from the CI targets, so a CI image change never
recompiles R.

```sh
scripts/build-oracle.sh --image 4.6.2   # robigo-oracle:4.6.2 + ~/.cache/robigo-oracle/4.6.2/bin/{R,Rscript}
scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh tests/rt/strings/chartr.R
scripts/oracle-run.sh 4.6.2 python3 scripts/corpus.py record gnur-tests --jobs 2
scripts/build-oracle.sh 4.6.2           # a source build on the host, ~/.cache/robigo-research/R-4.6.2
```

`scripts/oracle-run.sh` runs a command in the image, in this checkout,
with `ROBIGO_R_VERSION` set, so `regen-expected.sh` and `corpus.py record`
write 4.6.2's recordings. Record corpora this way. The `R`/`Rscript`
wrappers are for `tests/r` and `tests/rt` only: they mount `$HOME`, which
`scripts/corpus.py` points at each case's temporary directory, so a
corpus case's support files would not be found (and a container per call
is slow). Record `gnur-tests` with `--jobs 2`: its `reg-large` allocates
by the machine's total memory (it is unstable and never scored), and
several copies at once exhaust it. Both turn off docker's seccomp filter. Under the
filter, a syscall that glibc tries fails with ENOSYS. GNU R then reports
that errno, and `system(..., intern = TRUE)` results gain an `errmsg`
attribute (`tests/r/cli/system-intern.R`) that GNU R does not show on a
host. A host build uses the host's glibc, so record with an image.

**Layout.** A case has the same id in every version. The historical
4.5.0 recordings stay where they were; 4.6.2's mirror them under
`R-4.6.2/`:

| suite | 4.6.2 (gated) | 4.5.0 (historical) |
|---|---|---|
| conformance, `tests/r` | `tests/r/R-4.6.2/<area>/<name>.{Rout,Rerr,Rstatus,Rsha}` (`.Rsha`: the script's sha256 when recorded) | `tests/r/<area>/<name>.{Rout,Rerr,Rstatus}` |
| conformance, `tests/rt` | `tests/rt/R-4.6.2/<area>/<name>.{Rout,Rerr,Rstatus,Rsha}` | none: `tests/rt` records 4.6.2 only |
| corpus | `tests/corpora/NAME/R-4.6.2/<expected_file>` | `tests/corpora/NAME/<expected_file>` |

A recording under `R-V/` counts only when all four files are there and
`.Rsha` matches the script: a partial set is an interrupted recording and
another hash a stale one. 4.5.0's recordings predate the rule and need only
`.Rout` (no `.Rerr` means empty, no `.Rstatus` means 0).

**Selecting a version.** `ROBIGO_R_VERSION=V` (also `--r-version V` for
`scripts/corpus.py record|run|show`) selects the recordings. The
conformance runner and `corpus.py run`/`show` default to the `rt` pin,
4.6.2; `regen-expected.sh` and `corpus.py record` default to `gated`, so
record through `scripts/oracle-run.sh 4.6.2` or with
`ROBIGO_R_VERSION=4.6.2` (`regen-expected.sh` also requires the `Rscript`
on `PATH` to be that version, and records `tests/rt` only for 4.6.2). A run
against another version only reports: it checks no ratchet, cannot add
markers (`--update`, `ROBIGO_CONF_UPDATE`, `absorb` refuse), and writes
`NAME.R-V.json`.

```sh
ROBIGO_R_VERSION=4.5.0 ROBIGO_CONF_FILTER=tests/r/strings cargo test -p robigo-cli --test conformance -- --nocapture   # report only
scripts/corpus.py run gnur-tests --r-version 4.5.0                                                                   # report only
```

**The ratchet.** One column, `RT` in `crates/robigo-conformance` (the
crate still defines the old runtime's `OLD`, which no test uses): GNU R
4.6.2's recordings and the `passing-rt/` markers. Both conformance tests
run it, each with its own binary:

| test | binary | binary variable | runs | ratchet |
|---|---|---|---|---|
| `cargo test -p robigo-cli --test conformance` | `robigo` | `ROBIGO_CONF_BIN` (CI's `test` job points it at `dist/robigo`) | all of `tests/rt`; the `tests/r` cases with a `passing-rt/` marker | `tests/rt/passing-rt/`, `tests/r/passing-rt/` |
| `cargo test -p robigo-rtapi --test conformance` | `robigo-rt` | `ROBIGO_RT_BIN` | the same | the same |

```sh
cargo test --release -p robigo-rtapi --test conformance -- --nocapture
ROBIGO_CONF_SWEEP=1 cargo test ...   # also every tests/r case: which pass?
ROBIGO_CONF_UPDATE=1 cargo test ...  # add markers for the cases that pass
```

`ROBIGO_CONF_FILTER`, `ROBIGO_CONF_DIFF`, `ROBIGO_CONF_UPDATE` and
`ROBIGO_R_VERSION` mean the same in both (`crates/robigo-conformance/src/lib.rs`
documents every variable). A gated case without a complete, current
recording fails the run; so does a run against another version that
compared nothing; so does an unfiltered gated run whose ratchet lists
nothing. The binary boots base from its own `R_HOME` tree, base's database
(`scripts/rt-home-db.sh`), and reads no GNU R sources at start-up; making
the tree does (`scripts/rt-home.sh` extracts them through
`scripts/r-src.sh`), and so do the C API cases' support objects, compiled
against the sources' headers (`ROBIGO_RSRC` points at another extracted
tree).

The corpora have the same column: `scripts/corpus.py run NAME` compares
with the `rt` pin's recordings and ratchets into
`tests/corpora/NAME/passing-rt/`. `--runtime rt` (an alias kept for
tooling; both values run G3) runs the `robigo-rt` binary and ranks what
blocks the failing cases (the first stub, "not implemented yet" or unbound
function each one hit). The `passing/` directories beside each
`passing-rt/` are the old runtime's historical markers against 4.5.0:
nothing adds to them, `scripts/ratchet.py check` still checks that each
names a case, and they are never deleted (§ The ratchets).

**What changed between versions.** `scripts/oracle-diff.py` lists the
cases whose recorded output differs between two versions (default 4.5.0
→ 4.6.2), compared the way each harness compares (conformance byte for
byte, corpora after masking). It also counts cases a version lacks or
recorded from an older source:

```sh
scripts/oracle-diff.py                  # per-suite counts
scripts/oracle-diff.py --ids fastr      # the changed cases of one suite
scripts/oracle-diff.py --check          # exit 1 if 4.6.2 lacks a case or recorded a stale one
scripts/oracle-diff.py --check conformance-rt   # tests/rt only (lint runs it)
```

**GNU R's own databases.** `scripts/rt-rdb-roundtrip.sh` copies base's,
compiler's and tools' `.rdb`/`.rdx` out of the 4.6.2 oracle image, with
GNU R's round trip of each record (unserialize, serialize, the
persistent names kept), and runs `crates/robigo-rt/tests/rdb_roundtrip.rs`:
every record must come back from robigo-rt's unserialize and serialize as
GNU R's round trip has it (M3's L1 bar), byte code and base's compact
sequences included. With `ROBIGO_BC_CROSSCHECK=1` it
also runs `crates/robigo-rtapi/tests/rdb_crosscheck.rs`: V3's crosscheck of
every closure of GNU R's base.rdb against the from-source compiler, in a
session with base started GNU R's way (at least 1100 compared).

What GNU R's own build of base, compiler and tools needs (L4):
`scripts/rt-build-reach.sh` runs each R step of the build under GNU R
4.6.2, traced by `scripts/rt-build-reach-trace.R` (`.robigo/build-reach/STEP.keys`),
and `scripts/rt-build-gaps.py --robigo-rt BIN` lists the primitives and
`.Internal`s among them that a robigo-rt binary lacks, by step. Rerun the
second after a merge that adds builtins.

The parse oracle (`tests/parse`, the corpora's `parse-dumps.tsv.gz`) has
no per-version files. 4.6.2's `parse()` gives the same dumps as 4.5.0's
for every recorded source (`docs/ledger/g3.md`), so the parse ratchets
(`tests/parse/passing/<corpus>/`) hold for the gated version too.

### Corpora

`tests/corpora/` holds large collections of R code with GNU R's recorded
output (`scripts/corpus.py`, manifest `tests/corpora/corpora.toml`):

| corpus | cases | mode | source |
|---|---|---|---|
| `fastr` | 31,374 | script | FastR's unit-test snippets (GPL-3), one R expression each |
| `gnur-tests` | 59 | echo | GNU R's own `tests/*.R` |
| `gnur-examples` | 1,153 | echo | the examples of every help page of base R's packages |
| `gnur-demos` | 16 | echo | every `demo()` of GNU R's base packages, as `demo(..., echo = TRUE)` runs it |
| `r-intro` | 13 | echo | the runnable code of "An Introduction to R", one script per chapter |
| `cran-purer` | 41 | script | pure-R CRAN examples, demos and standalone tests from five pinned packages |
| `capi` | 20 | script | C cases compiled by each case's `build.sh` (`R CMD SHLIB`), driven from R; built against robigo's headers for `robigo` (`build_corpus`'s `rt`), weighted coverage measured by `scripts/capi-census.py coverage` |

```sh
scripts/corpus.py run fastr --filter 'builtins/TestBuiltin_paste/'   # a slice
scripts/corpus.py show fastr builtins/TestBuiltin_paste/0aefed6423ab410d
scripts/corpus.py run gnur-tests --update   # also record new passes (passing-rt/)
scripts/corpus.py run fastr --runtime rt     # the robigo-rt binary; ranks what blocks the failures
scripts/corpus.py score
scripts/triage.py gnur-demos                # first difference per failing case
scripts/reduce.py --corpus gnur-demos --case ID   # shrink one (triage prints the command)
```

A case passes only if stdout, stderr and the exit status all match GNU
R's (addresses like `<environment: 0x...>` are masked). `script` mode runs
a case like `Rscript --vanilla FILE`; `echo` mode like `R --vanilla -f
FILE`, the transcript R CMD check compares. Cases whose GNU R output
differs between two runs (time, randomness without a seed) are marked
unstable and not scored. A line that differs between the recording's
runs is masked by its index; a line whose value changes by construction
(a timing, the clock) but which the runs may happen to agree on (both
took 0 s) is declared in `tests/corpora/corpora.toml` under
`<corpus>.volatile`: the line before it and the shape it must have, on
both sides, for it to be masked. A declaration that masks nothing in the
recording fails the run, and `record` refuses output that drops one.

`--tier vm` runs the cases in the bytecode VM without the native
Cranelift JIT (`ROBIGO_JIT=0`) against the same expected output and
ratchet, so a VM or JIT change that a corpus case can tell apart fails
there; CI runs every corpus this way too. It extends
`compiled_matches_interpreted` (`tests/r/jit`, `tests/r/basics`) to the
corpora. `--tier jit` is the default made explicit (`ROBIGO_JIT=1`); the
tiers are `corpus.py`'s `TIERS`, the switches
`crates/robigo-rt/src/native_jit/config.rs` reads (the old runtime's
`--tier interp` is gone with it). Tier runs
write `NAME.TIER.json` and never add markers.

```sh
scripts/corpus.py run fastr --tier vm --filter 'TestSimpleVectors'
scripts/corpus.py show fastr library/base/TestSimpleVectors/0b6df291325c0b6c --tier vm
```

After adding or changing cases, record GNU R 4.6.2's output with
`scripts/oracle-run.sh 4.6.2 python3 scripts/corpus.py record NAME`
(`record` alone defaults to the historical `gated` pin);
`scripts/corpus.py import NAME` re-imports a corpus from upstream.

### CRAN packages with compiled code

`scripts/cran-gate.py` installs real CRAN packages from source into
robigo — `robigo CMD INSTALL` through the `R_HOME` tree's `bin/Rcmd` and
GNU R's `INSTALL`, its `include/` and `etc/Makeconf`, against the C API the `robigo` executable
exports itself (`-rdynamic` and `crates/robigo-rtapi/rtapi-exports.ver`;
the tree's `LIBR` is empty, so packages do not link `libR.so`) — and runs their own test files. The manifest
`tests/cran/packages.tsv` is the ratchet: one line per package (name,
version, its tests directory, then optional `runner=`, `needs=PKG@VER,...`
and `env=NAME=VALUE` fields); today `fastmap` 1.2.0, `digest` 0.6.39,
`Rcpp` 1.1.2 and `data.table` 1.18.6.1.
`tests/cran/expected.json` holds GNU R's result for each, recorded in the
oracle image `ROBIGO_ORACLE_IMAGE` names (default `robigo-oracle:4.6.2`,
GNU R built from source, which compiles the packages too). `record` runs
the container as the caller's uid, installs into
`lib-oracle/IMAGE/PKG-VER-KEY/` (one library per image name, package
version and `needs=`, so a package built by another oracle image is not
reused)
and takes `ROBIGO_ORACLE_CPUSET` for `--cpuset-cpus` on a shared machine.
On a machine that is the oracle's environment (CI's oracle image, a Colab
worker's chroot) `ROBIGO_CRAN_NATIVE_ORACLE=1` runs the `R` on the `PATH`
instead of docker, into `lib-oracle/native-VERSION/PKG-VER-KEY/`. `IMAGE`
is the image name and `VERSION` GNU R's `R.version.string`, each with every
character outside `[A-Za-z0-9._-]` made `_` (so the default image's
directory is `robigo-oracle_4.6.2`); `KEY` is a 12-character hash of the
package version and its `needs=`.

```sh
scripts/cran-gate.py run                     # install + test, compare
scripts/cran-gate.py run fastmap --diff      # one package, differing expectations
scripts/cran-gate.py try glue@1.8.1          # explore where a package stops
scripts/cran-gate.py record                  # GNU R in $ROBIGO_ORACLE_IMAGE
```

A package's tests run through one of three runners (`runner=`), each
printing `PKG VERSION: N expectations passed, M failed`:

- `shim` (the default): `tests/cran/shim.R`, a base-R-only
  reimplementation of the tinytest/testthat API that counts expectations
  in the test files of the unpacked tarball. It must behave the same under
  both implementations; it is plain R, so it runs unchanged in the oracle.
- `tinytest`: `tests/cran/tinytest.R`, the real tinytest (installed from
  source first, `needs=tinytest@1.4.3`) on the package's installed tests,
  as `tinytest::test_package()` runs them, one file at a time (a file that
  errors does not stop the rest). It adds one line per test file
  (`= FILE: P passed, F failed`, or `= FILE: error MESSAGE`), so a
  difference names the file. Rcpp runs this way, with
  `env=RunAllRcppTests=yes`: its tests compile C++ at run time
  (`sourceCpp`, `cppFunction`, `R CMD SHLIB` in child R processes, which
  find the library through `R_LIBS`).
- `datatable`: `tests/cran/datatable.R`, data.table's own
  `test.data.table(script=)` on each script its `tests/*.R` run under
  `R CMD check` (`tests.Rraw`, `froll.Rraw`, `mergelist.Rraw`,
  `nafill.Rraw`, `programming.Rraw`, `S4.Rraw`, `types.Rraw`), one line
  per script and one per failing test number. A script that passes is
  counted from the timings `test.data.table()` returns; a failing one from
  its "K errors out of N. Search SCRIPT for test numbers A, B" message. It
  asks for two threads on every machine (`env=OMP_NUM_THREADS=2
  env=OMP_THREAD_LIMIT=2` and `setDTthreads(2)`; some tests need more
  than one) and compares the count it got as a line, `getDTthreads(): N`
  (a build without OpenMP gets one).
  A script that stops outside `test()` is the line `SCRIPT: stopped
  outside test()`; its message and up to 20 lines from the end of its
  output (stdout, then stderr, without blank lines, the runner's own lines
  and echoed R code) are shown as notes with the difference, not compared
  (they carry timings and paths).

`record` is the only writer of `expected.json` and it runs GNU R, never
robigo. It refuses a run that tested another version than the one asked for
(the manifest's, or `record PKG@VER`'s), an outcome where no tests ran,
where a test file or script stopped outside its tests, or where data.table
got a thread count other than two (a one-CPU set): a baseline is of the
tests, not of the machine that recorded them. Failing tests are recorded
like passing ones.

By default, installs and test runs on both sides see no package library
besides the one they are given (`R_LIBS`) and R's own; a manifest `env=`
field applies to the test run only and could add one. `R_LIBS_USER`,
`R_LIBS_SITE` and the user's and site's startup files (`R_ENVIRON_USER`,
`R_PROFILE_USER`, `R_ENVIRON`, `R_PROFILE`) name a path that does not exist
and `R_TESTS` is empty (base's Rprofile sources it even under `--vanilla`),
so no startup file can set a library back, and GNU R's library is one per
package and its `needs=`, as robigo's is. A package installed elsewhere on
the machine, or by an earlier recording, cannot switch on optional tests on
one side only (with these defaults).

A package with no listed differences (below) passes when the version, the
counts, the per-file lines and the failing expectations all match GNU R byte
for byte (the lines as a multiset, in any order). On a failure, `run --diff`
lists each difference that is not listed and each listed one that went away;
on a pass, it prints the listed differences as `known:` lines.

A package that does not match yet is gated at what passes:
`tests/cran/known.tsv` lists its differences from GNU R (`PKG<TAB>LINE`;
LINE is a `robigo only:` or `GNU R only:` line as `run --diff` prints it
for a mismatch, from `robigo` or `GNU R` to the end of the line, trailing
spaces included, indentation after the tab ignored; a line listed twice
is a difference that occurs twice), each group under a comment naming the
cause and the track that owns it. The package passes when its differences
are exactly the listed ones; a new difference fails, and so does a listed
one that went away (`run --diff` names it, `no longer differs`), so the
fix that removes it also removes its line.

A C API bug can show up as a hang, so each robigo install and test step
has a time limit (`ROBIGO_CRAN_INSTALL_TIMEOUT`, default 900 s;
`ROBIGO_CRAN_TEST_TIMEOUT`, default 600 s). A step over its limit has its
whole process group killed; the package's outcome is `timeout`, distinct
from a mismatch or a crash, and the run goes on to the next package.
`scripts/test-cran-gate.py` checks this.

Package sources are downloaded into `$ROBIGO_CRAN_CACHE` (default
`~/.cache/robigo-cran`: `src/`, `build/`, `lib-rt/` for robigo,
`lib-oracle/` for GNU R) and are never committed.

### Embedding (`libR.so`)

`crates/robigo-cli/tests/embedding.rs` (in `cargo test --workspace`, so
CI's `test` job) proves `libR.so` (docs/distribution.md, Run R, In
process). `robigo-libr` is its dev-dependency (`crate-type = ["rlib",
"cdylib"]`), so cargo builds `librobigo_libr.so` directly with the test
and the test stages it as `libR.so`. The cases (`tests/embedding/cases`) are GNU R 4.6.2's own
`tests/Embedding` programs (Rtest, RNamedCall, RParseEval, Rpackage,
Rerror, Rplot, Rpostscript, tryEval), compiled from its sources
(`scripts/r-src.sh`) against the tree's `include/` and linked with `-lR`,
plus three of ours: `evalargs.c`, which loads `tests/embedding/embedpkg` (C
code, `.Call`, an `error()` from C caught by `R_tryEval`) installed with
`robigo CMD INSTALL`, `callbacks.c`, whose `ptr_R_ProcessEvents` calls
back into R (and collects) and whose `ptr_R_FlushConsole` raises an R
error that R code catches, and `dlopen.c`, which loads `libR.so` as rpy2's ABI
mode does (`dlopen` with `RTLD_LOCAL`, everything by `dlsym`, `R_GlobalEnv`
read as data, the console through `ptr_R_WriteConsoleEx`, `R_CStackLimit`
set to `(uintptr_t)-1` before the start, `R_Interactive` written after it,
and the other console callbacks marking their calls). Each case runs
with a terminal as stdin (GNU R refuses a non-interactive start without
`--no-save`) and a deadline (killed and failed with its output past it),
and its stdout, stderr and exit status must be GNU R's
byte for byte. Each runs with `ROBIGO_LIBR_STUB_ABORT=1`, so a host that
reaches one of libR's weak "not implemented yet" stubs aborts there and
the test names the stub, even where the host would catch the R error; and
`hosts_use_no_libr_stub` checks statically that no symbol the hosts import
(or `dlopen.c` looks up) is a stub in `libR.so` (a clean link or `dlopen`
does not prove it, since the stubs define every libR name).
The expected output is `tests/embedding/expected/NAME.out`, recorded by

```sh
scripts/build-oracle.sh --pull 4.6.2   # once
tests/embedding/record.sh              # the oracle image, GNU R --enable-R-shlib
```

which builds the same programs against GNU R's `libR.so` there
(`tests/embedding/run-case.py` runs a case the way the test does). The test
also loads embedpkg, which links `libR.so`, in the `robigo` executable and
checks that no `libR.so` is mapped (the executable's `SONAME` stands in
for it), and, when valgrind is found (`ROBIGO_VALGRIND`, else `PATH`), runs
init, eval, an R error, a C error, end and exit under memcheck (with
uninitialised-value checks off: the collector scans the C stack
conservatively).

### The release tarball

`scripts/dist.sh BIN OUT.tar.gz` makes the release tarball, the install
prefix the nightly publishes (`docs/distribution.md`, Install), and
`scripts/dist-test.py OUT.tar.gz` checks that it installs packages on its
own: unpacked into a new directory, with no `R_HOME`, a new `HOME` and
`TMPDIR`, and a `PATH` of the prefix's `bin/` and the system's commands
without `R` or `Rscript` (a GNU R on the machine is hidden), it runs `R
RHOME`, `Rscript -e`, `R CMD config CC`/`CXX`/`--ldflags`/`--cppflags`, an
unknown variable and `R CMD LINK` (each answer checked), `R CMD INSTALL`
of digest (C), `install.packages("cachem", type = "source")` from a
`file://` CRAN-like repository of the pinned tarballs (its dependencies
fastmap, C++, and rlang, C, come first), then `library()` and a call into
each package's native code, and `R CMD REMOVE`. Then it unpacks the
tarball again three times: behind a symbolic link and read-only (skipped
as root, whom permissions do not stop), each running `R RHOME`, `Rscript`,
`R CMD config CC` and `R CMD INSTALL` of digest into a new library; and
under a directory whose name has a space, where `R RHOME`, `Rscript` and
loading digest must work and `R CMD INSTALL`, `SHLIB`, `COMPILE`,
`config`, `check`, `build` and `install.packages()` must stop with
robigo's one-line error (make cannot use such a path; docs/distribution.md,
Install). The tarballs are
`tests/packages/sources.tsv`'s pins, fetched into the package suite's
cache. The nightly's `build` job runs it on the tarball it publishes; CI's
`cran` job runs it on `scripts/dist.sh --tree .robigo/rt-home-db
dist/robigo`, the build job's binary and tree (nothing built again).
`scripts/test-dist.py` (lint job) tests the pieces without a binary:
`scripts/rhome/configure.py`, `scripts/rhome/robigo-probe` on fake
toolchains (among them C++ compilers that report a chosen `__cplusplus`,
such as GCC 13's 202100L for C++23; and its C++ test programs against GNU
R's `configure`, byte for byte, with GNU R's sources present), `etc/Makeconf` under `make` (with GNU R's sources present),
and dist-test's repository index and `PATH`.

```sh
scripts/dist.sh .robigo/bin/robigo /tmp/robigo-x86_64-unknown-linux-gnu.tar.gz
python3 scripts/dist-test.py /tmp/robigo-x86_64-unknown-linux-gnu.tar.gz   # --keep, --work DIR
```

### Top CRAN packages

The suite runs against GNU R 4.6.2 on libraries built from source. Until
the M7 flip it ran the old runtime on GNU R 4.5.0's PPM binaries; G3 is
source compatible with GNU R's C API, not binary compatible (per-isolate
TLS `robigo_cg`, `docs/g3.md` §11), so robigo loads only what it built
itself. The 4.5.0 ratchets (`tests/packages/passing/`, `smoke/passing/`,
`own-passing/`) are kept as history; the active ratchets are `passing-rt/`
and `smoke/passing-rt/`. The user's own packages (`--own`) are a second
group (#488) with a lock of their own (`own-rv.lock`, the own packages
pinned by commit in `own-pins.tsv`), built from source the same way and
ratcheted in `own-passing-rt/`; they run nightly only.

`scripts/package-suite.py` runs the own test suites of the most used CRAN
packages, the ones with over 900,000 downloads in 30 days and over 500
packages using them (20 at snapshot 2026-11-01), and scores robigo against
GNU R's outcome of every test block. The score and the per-package table are
on the progress page. `tests/packages/README.md` lists the files.

```sh
scripts/package-suite.py run                  # all of them, compare, ratchet
scripts/package-suite.py run magrittr R6      # some of them
scripts/package-suite.py show R6 --file 'test-finalizer'   # what differs, ranked
scripts/package-suite.py sync [--engine gnur]  # the pinned library, built from source
scripts/package-suite.py install              # robigo's library: installs, loads, causes ranked
scripts/package-suite.py install --sweep      # the load sweep: the most depended-on packages, triage
scripts/package-suite.py record [PKG...]      # GNU R, three times
scripts/package-suite.py smoke                # user scripts, transcript-checked
scripts/package-suite.py smoke --record       # GNU R: smoke expected transcripts
```

The smoke tier (`tests/packages/smoke/cases/*.R`) is the block score's
complement: whole user scripts — attach packages, do representative
work, print results — whose stdout, stderr and exit status must equal
GNU R 4.6.2's recorded transcript byte for byte (addresses and temp
paths masked) on the same pinned sources. A script whose point is
that it errors passes by erroring identically; one that hangs where
GNU R exits is a `timeout`, never a pass. Header directives:
`# needs: pkg ...` makes a case `absent` (unscored) where a package
is not in the library — that is how the user's own GitHub-only
packages are carried until they are pinned — and `# timeout: N`.
`smoke --record` runs GNU R only and is the only writer of
`tests/packages/smoke/expected/`; `passing-rt/` markers work as
everywhere else, an unmarked failure is a pending gap listed on the
progress page under "Package scripts as users run them". The tier
runs in minutes on every main run (`.github/workflows/ci.yml`
job `package-gate`), the suite's cases only (`smoke --group cran`, which
prints how many it ran and how many own cases it left out: a green gate says
nothing of those); the own cases (`own-*.R`, on the own group's library) run
in the nightly. The block suites are nightly: PRs get the conformance and
corpus ratchets, main's runs the smoke tier too, the nightly keeps the full
blocks. Case budget: keep scripts small and tightly packed — a case
earns its CI minutes by forcing variable contents across the C
bridge (mask indices, loop counters) or by pinning state that must
survive across calls, not by exercising API breadth.

It runs in the suite's image, `robigo-packages:4.6.2`
(`tests/packages/suite.Dockerfile` on `robigo-oracle:4.6.2`, which
`ROBIGO_ORACLE_IMAGE` names), built on demand; CI's jobs run in the same
definition, the CI image's `packages` target. robigo is `$ROBIGO`
(default `.robigo/bin/robigo`) with its R_HOME tree
(`.robigo/rt-home-db`, or the checkout `ROBIGO_RT_CHECKOUT` names), and it
must run on the image's glibc: build it in CI's `rust` image or on a
Debian trixie machine (the Colab workers are one). `ROBIGO_PKG_ORACLE=1`
runs everything in place, on a machine that is that environment.

**Two libraries from one set of sources.** `tests/packages/rv.lock` pins
the 221 packages of the tree (the selection, its Suggests, their
dependencies) at one PPM snapshot, and `sources.tsv` pins each one's source
tarball by sha256. `scripts/pkglib.py` builds a library from those pins for
one engine: `R CMD INSTALL` for GNU R's, `robigo CMD INSTALL` for robigo's,
the default install (staged, byte-compiled, test-loaded), in dependency
order, several at once. GNU R records on its library and robigo runs on its
own, so a difference comes from the runtime or from what robigo built.

**One store per engine, libraries as views.** Each package is built once
per engine and kept in the engine's store (`pkglib.Store`,
`~/.cache/robigo-packages/store/<engine>`) under an entry key that hashes
its pin, the entries it was built on (each dependency's key and
generation), the install recipe (`pkglib.RECIPE`), the format versions the
executable reports (`pkglib.VERSIONS`: R's version string, the byte-code
version, the header `serialize` writes) and what an install depends on
besides the runtime's behaviour: the image's definition
(`suite.Dockerfile`, `apt.txt`, the oracle's) and, for robigo, the headers
(`crates/robigo-rtapi/include`, `crates/robigo-rtcore/include`),
`scripts/rt-home.sh` (its `Makeconf` and `bin/R`) and
`scripts/rt-home-db.sh`. robigo's exports (`nm -D`) are checked per entry
instead: an installed entry records the runtime symbols its shared objects
import (every ELF shared object in the package, whatever its name) and
holds while each is exported; a failure, or an install whose objects could
not be read, holds while the export list is the one it was built with, so
a new export retries every failure and nothing else. An entry is a
sequence of generations, each written whole and never changed, and a
`current` link, swapped atomically under the entry's lock, names the one it
holds: two builds publishing one key agree on the first, a reader keeps the
generation it resolved, and a build killed before the swap leaves the key
as it was. A library (`lib/<engine>-<key>`) is a view of the store: every
installed package directory hard-linked from its entry's current generation
(an installed package is relocatable on both engines: no RPATH, the build
path only in debug information and srcref metadata). A build links what the
store has, relinks what the store has since replaced (a dependency's new
generation is a new key for its dependents, so they are linked or built
again too), and installs only what it lacks, each install against a library
of its dependencies alone (a package the view holds besides, which a
configure script could probe, is not in the key). A pin bump rebuilds that
package and its dependents, and the suite's, the own packages' and the
sweep's libraries share every package they pin alike. Each build logs
`built N, linked M from the store, kept K, F failure(s) from the store`.
On six CPUs (2026-12-09, main at a285938a1, before #1207 exported
`Rf_match`) the suite's library builds cold in 449 s (150
packages built: 132 install, 18 fail; 71 more wait on those as
dependency-failed), again in 6 s (all kept), from the store into an empty
view in 7 s (132 linked, 18 failures from the store), and with #1207's binary,
which exports one more symbol (`Rf_match`), in 194 s, 132 linked and 42 built: the
18 failures, each recorded against the old export list (3 lacked `Rf_match`
and install now, 15 fail again for other causes), and the 24 of the 71 whose
dependencies now install (16 install, 8 fail). The binary is not in the store
key, so those entries now hold that binary's results: a fresh build with
a285938a1's binary afterwards fails them again and reports them (`194 the same, 27
differ`: the 3 and the 24 they unblocked). The nightly's union build of
both groups (`install --union`, 300 packages) took 394 s on the same six
CPUs with a285938a1's binary, against 664 s for a fresh build per group
(273 s and 391 s): 191 built, `276 the same, 0 differ` (24 had no entry
before it), then the suite's library linked from the store (132 install
and load of 221) and the own group's (111 of 181).
Each package's outcome is kept in its entry and in the view
(`.pkglib/outcomes.json`): `installed`, `install-failed` (with the log's
first error, normalized), `timeout`, or `dependency-failed` (derived each
build, never stored).

Two kinds of runtime change reach what an install writes. One that bumps a
format version (`R.version.string`, `bcVersion()`, the serialization
header) is in every key: the pull request that makes it builds every
package again in its own gate. One that changes install output without a
bump (what the compiler emits within a byte-code version, say) is in no
key; the nightly bounds it to a night: it builds every package again
(`install --fresh`, the canary included), replaces every entry, and reports
where an outcome differs from the night before's (`fresh build against the
store: N the same, M differ`, `.pkglib/cold.json`, each package compared
with the entry its previous dependencies gave it).

CI caches the store (`.github/actions/package-cache`, entries named by
engine and store key, `package-suite.py store --key`). Two kinds of run
write what main's runs restore. The nightly's `library` job saves its fresh
store as a night (`package-store-<key>-n-<run>-<attempt>`); main's push runs
save when their store changed, named by the night they restored it from
(`package-store-<key>-m-<night>-<run>-<attempt>`). A restore lists main's
entries of the store (the REST API from Python, `actions: read`, every page,
sorted by creation so a read between pages moves nothing; the package image
has no gh) and picks by the run
that saved each, never by when the save landed (`package-suite.py store
--pick`): the newest night by run id, then attempt, and the newest main
store built on it, else the night itself; a name that does not parse is
reported and never chosen. Main saves under the night only a store it
restored: a restore that missed the picked entry (or a failed listing, or a
key no night has seen) is a cold build of every package from an empty store,
which main saves as a night's base (`-n-<run>-<attempt>`), so the next run
starts warm and the next night replaces it. So every store main restores descends from the
newest night (a main save built on an older night is never restored again,
and no save rolls a night back), and on one night the newest commit's run
wins: run ids follow push order on main, so an older commit's run that
saves last still loses, and its older binary's results (a failure the newer
binary does not have, say) are never restored. What remains: two runs of
one commit (a rerun) differ only by attempt, with the same binary, so
neither holds a failure the other lacks; a failure the newest commit's own
run produced stands until a newer run or the next night, which is that
binary's own result; an older run's additions are lost and built again,
nothing else. An entry replaced on one night (a new export list, a longer
timeout) is checked again on every use (`StoreBuild` in
scripts/test-pkglib.py restores an older store over a newer view). Pull request runs never save (a pull request's entries are
readable by that pull request alone, and they pushed main's out of the 10
GB once, docs/ledger/test-infra.md); a dispatch on another branch saves
into that branch's scope.

The race this rules out, worked through: night 41 saves `n-41-1`, in
which `a` failed and blocked `b`. A main push run restores it (the newest
`m-41-1-` store, or `n-41-1` itself) and starts its gate. Meanwhile night
42 builds everything fresh, `a` installs, and it saves `n-42-1`. The push
run then saves what it restored plus a new pin, as `m-41-1-<run>-1`. With
one name for every save, restored newest first, that store would win and
the next restore would bring `a`'s failure back for a day; here the next
restore picks night 42 and its `m-42-1-` stores or `n-42-1`, so the push
run's save is never restored and its new pin is built once more on night
42's store. Within night 42, runs 100 and 101 (101 the newer commit) both
build a new pin `p`; 100's older binary fails it, 101's installs it. Saved
in either order, `m-42-1-101-1` is the one restored. With no night in the cache (a new key,
or it was evicted) a run restores nothing; main's run then builds everything
and saves that as a base, as the nightly would; a later night's run id is
higher, so it wins. A pull request's or another branch's cold build is not
saved. Before a save, prune keeps each entry's current
generation if a build used it in the last 14 days and it is not built on a
replaced dependency (no build computes that key again), so the store holds
one generation set. Nothing deletes a replaced cache entry: the jobs that
save run package code (configure scripts, install-time R code, a pull
request's tree), so their token stays read-only. A replaced entry is never
restored again, so GitHub's eviction (least recently used first once the
repository passes 10 GB, and anything unused for 7 days) takes it before
any entry in use. The arithmetic (2026-12-09): the suite's store, 151
entries, measured 159 MB on disk and 82 MB compressed; with the own
packages' 59 more (122 MB under GNU R) a store is at most about 200 MB
compressed. The nightly saves one a night and main one per change of the
store (a pin bump, a new export: a few a day), so at most about 1.5 GB of
replaced entries a day, all gone within 7 days. Entries in use are the
newest of each cache: the Rust caches' (about 2.3 GB) and the store's,
about 2.5 GB of the 10 GB, so the replaced store entries compete only with
the Rust caches' older generations, which are just as unused, and evict
those, not anything a job restores. `package-suite.py
install` loads every installed package in a process of its own and ranks
the causes of what fails by the packages each blocks, through its
dependents.

The load sweep (#201) does the same over a wider list, for triage: the 250
CRAN packages most depended on (Depends, Imports, LinkingTo) at the suite's
snapshot and their hard dependencies, pinned by sha256 in
`tests/packages/sweep.tsv` (`package-suite.py lock-sweep`, which leaves out
what GNU R itself does not install and load in the suite's image, and says
why). `install --sweep` builds robigo's library of it, loads each package in
a process of its own, and ranks the causes (`install-failed`, `timeout`,
`dependency-failed`, `load-error`, `crash`, `load-timeout`) by the packages
each blocks, transitively. Loaded is not passing: a package passes when its
tests match GNU R's. `packages.yml`'s `sweep` job runs it nightly on the
binary the suite measures and
publishes the ranked list (artifact `load-sweep`, a line per cause in the
job summary).

A package robigo cannot install is never unscored: GNU R has it. Its
blocks count as not run, with the install's cause; a smoke case that needs
it fails with state `install`. The canary is installed by the engine that
runs it.

What is measured:

- **Real frameworks.** The tests run under real testthat and tinytest, not the
  counting shim of `tests/cran`, so the numbers of the two are not comparable.
- **Same sources.** Both libraries are built from the pinned tarballs, each
  with its own engine (above). How many packages robigo installs and loads is
  the second number, `install`.
- **One process per test file.** `tests/packages/runner.R` streams events as
  they happen and uses no package that is under test, and a supervisor kills a
  file at 3 GB or at `max(60 s, 20 × GNU R's time)`. A crash costs one file. The
  block running at the time is `interrupted` and the rest `notrun`.
- **No network, snapshots on.** Every worker runs with `NOT_CRAN=true`, `CI=true`,
  a fresh `$HOME` and only a loopback interface. `NOT_CRAN=true` matters: a
  CRAN-style run skips the snapshot tests, which are the ones that compare
  output exactly.
  A package that needs an HTTP test server (curl, `server` in
  `selection.tsv`) gets a pinned httpbin on that loopback, started per test
  file for GNU R and robigo alike (`tests/packages/README.md`, Test servers).

A block **matches** when its pass, fail, error, skip and warning counts and
its skip reasons all equal GNU R's. So an extra warning, a lost expectation
and a skip GNU R did not take are all differences.

- Scored: blocks GNU R runs clean in all three recordings.
- Not scored: blocks GNU R fails, skips, or does not repeat. A block GNU R
  skips that fails on robigo counts as `skip_diverged`.
- A package is **green** when every scored block matches, nothing diverged,
  every file finished, and at least 80% of its blocks are scored. The floor
  is there for what this machine cannot run (a missing Suggests, the
  network). A block GNU R skips steadily for a reason the package's own code
  always takes leaves the floor's denominator: `tests/packages/own-skips.tsv`
  lists those reasons by hand, each with the source line that makes it
  unconditional. Such a block is still a block, and robigo must skip it the
  same way or it diverges. httr is the case: 33 of its 96 blocks call
  `skip("httpbin is not reliable")` or `skip("Currently broken")`.

The headline is the share of scored blocks that match, across all packages,
with the green count beside it. A package at 0/20 green has no gradient; a block
share moves with every fix.

The canary is checked first: `tests/packages/canary` has one test per outcome,
including an unexported function through testthat's cloned namespace and a
snapshot both ways. If it fails, the run is invalid: it cannot update the
ratchet, it sets no score, and the page says so. A bug in how robigo runs
testthat must not look like thousands of failing packages.

`passing-rt/` is a ratchet like the corpora's (`scripts/ratchet.py check`
checks that each marker names a recorded block). A lost marker is retried once, so
a difference that does not repeat is reported as `flaky`, not as a regression.
A failing block is not a gap to record under protocol rule 8 by itself; the
cause it points to is (`docs/workstreams.md`).

The suites take hours, so they run nightly (`.github/workflows/packages.yml`)
and do not gate merges. They measure the binary of the newest commit on main
whose `ci.yml` run passed `build` and `package-gate`, even when another job of
that run failed (`scripts/packages-commit.py`): a red job elsewhere does not
stop the measurement, and the history line records the run's conclusion. When
main's newest fully green run is more than a day old, the job says so in a
warning and the summary. A
`library` job builds robigo's library from nothing, loads it and ranks the
causes (artifact `packages-install`). With the own group it is one fresh
build over both groups' pins (`install --union`: 300 packages, 102 of them
pinned alike by both; a package the two locks pin differently stops the
own group's part), whose fresh report covers every package once, then each
group's library from the store by links only, each loaded and ranked into a
report of its own (`package-install`, `own-package-install`). Never a fresh
build per group: an entry's key names its dependencies' generations, so a
second fresh build of the shared packages re-keys the first group's
packages built on them and prune drops them (`UnionBuild` in
scripts/test-pkglib.py). The own group's failure, unreadable pins or a
crash in its library, is reported and costs the suite nothing. It saves the store under its key and the run, and
four shards run the suites on exactly that library, and one entry the own
group's suites and smoke cases on its library, checked out at the
commit that built the binary. A score is comparable only with scores from the same kind of machine.
Time limits scale with GNU R's recorded times, so a faster machine loses fewer
files to timeouts: the same main binary scores 5,222 blocks on 2 cores and
5,729 on 8. The nightly always runs on the same runner type, so its trend is
consistent; compare a local run with a local run. The result merges into that
commit's line of the history. The `markers` job turns the night's matches into
ratchet markers (`package-suite.py absorb --whole-run`, which absorbs nothing
unless the shards, stamped by `measure`, are one whole run of the measured
commit and library on the current `rv.lock` with every canary held; the own
group is a whole run of its own, `--own` on `own-rv.lock`, so either group's
broken run holds back only its own markers) and proposes them in one pull request from
the branch `bot/package-markers`, updated in place each night and keeping
what it already proposed (`scripts/packages-markers.py`), less any marker
of a block main has since stopped recording, which would fail
`ratchet.py check` (dropping one is a push of its own; a pull request left
with none is closed). The same commit
brings README's marker counts up to date (`readme-claims.py --update`,
measured on main plus the markers it proposes): pull requests leave those
floors alone, and this one moves them. Two optional
switches, both Max's: a `PACKAGES_BOT_TOKEN` secret (a fine-grained token
for this repository with contents and pull requests read and write) makes
the bot push and open the pull request as that token's identity, so its CI
starts by itself. Without it the job's GITHUB_TOKEN does, and the pull
request's CI waits for a maintainer's "Approve workflows to run". With
GITHUB_TOKEN, Settings > Actions > General > "Allow GitHub Actions to create
and approve pull requests" lets it open the pull request; without that the
branch is still pushed and the job warns with the compare URL. Every main run (and a manual dispatch)
runs the smoke tier and the ratcheted blocks (`package-suite.py run
--ratchet-only`) in one job, `package-gate`, on robigo's library restored
from main's cache (`.github/actions/package-cache`; its result is not a
score of the suite), and fails on REGRESSED
markers; a manual run of `packages.yml` can spot-check a few packages. Examples and vignettes are not part of
this metric: examples can follow as a corpus, like `cran-purer`, and vignettes
mostly test pandoc and knitr.

## Performance

`scripts/perf.py` runs the benchmark suites in `benchmarks/benchmarks.toml`
(robigo's own `benchmarks/suite` and Ř's RBenchmarking: Are We Fast Yet,
the shootout, micro-benchmarks, real programs) on robigo and GNU R.

```sh
scripts/perf.py fetch                                   # external suites
scripts/perf.py run --metric instr --filter shootout/   # callgrind counts
scripts/perf.py run --metric time --runtime both        # wall time, idle machine
scripts/perf.py compare before.json after.json          # the gate
```

- **Instructions (callgrind) are the gate.** They are exact and
  repeatable, so a change is judged without wall-clock noise. A change may
  not make any benchmark more than 0.5% slower.
- **Wall time** against GNU R is the headline number, measured on an idle
  machine.
- **`scripts/wall-check.py`** times the small programs of
  `benchmarks/wall.toml` in both and fails when robigo's time is more than
  a case's `ceiling` of GNU R's. It is for what a count cannot show: stalled
  x87 stores and memory mappings once made `cor()` 50 and
  `gsub(perl = TRUE)` 8 times slower than GNU R with ordinary counts. The
  perf job runs it; add a case with each fix of that kind.
- **A wrong answer is not fast.** A program whose output differs from GNU
  R's is reported as wrong and not counted.
- **Pull requests run only the benchmarks their changed paths can
  affect** (see below); `main` runs all of them.
- **Creep on main.** The gate allows 0.5% per benchmark per pull request,
  so small regressions can add up. After each main run,
  `scripts/history.py check` compares robigo's counts with the median of
  the 7 main runs before it and with the newest run at least a week older
  (the anchor: counts barely vary between runs, so one old run is a fair
  reference, and it catches a creep whose steps each stay inside the
  band). A benchmark regressed when it is above by more than 1% or three
  times the spread its window shows (1.4826 × the median absolute
  deviation), the geometric mean by more than 0.5%; a benchmark whose GNU
  R count moved as much changed itself (its program or input) and is not
  compared. A regression the run before did not show opens an issue
  labelled `perf-regression` (or comments on the open one), with the pull
  request that raised each count most. Main stays green.
  Locally: `git fetch origin progress-data && git show
  origin/progress-data:history.jsonl > h.jsonl && scripts/history.py check
  h.jsonl [--commit SHA]`; `scripts/test-history.py` tests it.
- `scripts/idiom-vs-r.py` and `scripts/callgrind-diff.py` measure single
  idioms and where instructions go. GNU R is a rival, not the target:
  `idiom-vs-r.py --idioms` reports each idiom against its floor too, the
  instructions of a plain C version of the same work
  (`benchmarks/idioms.toml`), and `callgrind-diff.py --bench NAME --causes`
  splits a benchmark's instructions by cause (`benchmarks/causes.toml`).
  `callgrind-diff.py --gnur WORK.R BASE.R N --causes` profiles a GNU R
  build instead (`RSCRIPT_BIN`, `R_HOME_DIR`), by GNU R's source file
  (`benchmarks/causes-gnur.toml`), to compare two builds
  (`docs/ledger/g3/2026-11-16-a0-oracle-gap.md`). `scripts/test-callgrind-diff.py`
  tests both causes files. See `docs/profiling.md`, "Floors and causes".
- G3's measurements (`docs/ledger/g3.md`): `idiom-vs-r.py --rows
  benchmarks/rt/calls-rows.toml [--cycles] [--json OUT] --robigo BIN
  [--robigo-env ROBIGO_JIT=0]` gives instructions (and estimated cycles)
  per iteration of each row, N against 2N, so a runtime that loads less of
  base is compared fairly (the two scripts write N zero-padded to one
  width, `loop_count`, so they are the same length and both runs allocate
  the same until the loop starts); the rows are calls.R's lines, fib, binarytrees,
  E7's string loops and D2s's microbench, without floors.
  `scripts/rss.py FILE.R ...` gives the median peak RSS of whole programs
  in robigo and GNU R: each run's `VmHWM` at its exit stop under ptrace,
  address randomization off. Before the measured runs, the program's own
  mapped files (its executable, its trees or R_HOME) are dropped from the
  page cache, checked empty with `cachestat` and `mincore` (the drop tried
  up to 10 times, since one can leave pages; a file still cached is
  refused, naming the processes that map it, and a file on overlayfs, where
  `cachestat` sees no page, is refused outright: in a container, unpack
  trees under a bind-mounted `TMPDIR`;
  `docs/ledger/g3/2026-12-02-h6-rss-prepare-flake.md`), and
  faulted back in by one discarded run: their cache state otherwise moves
  the peak by 2% and more
  (`docs/ledger/g3/2026-12-02-h6-premise2-closed.md`). It refuses a reading that is not at least 4
  times `/bin/true`'s, measured the same way (`scripts/test-rss.py`, in
  perf-rt). Before 2026-12-02 it read `wait4`'s `ru_maxrss`, which starts
  at the measuring process's own RSS: readings below about 26 MiB were that
  floor (`docs/ledger/g3/2026-12-02-h6-premise2-amendment.md`). The memory
  benchmarks are `benchmarks/suite/binarytrees.R` and `benchmarks/rt/mem/`.
- `scripts/rivals.py` compares wall time with every other R: GNU R, Ř and
  FastR, run in containers with the clock inside (`rivals.py setup` builds
  them). It reports one fresh process, startup included, and the fastest
  warmed-up batch; only batches of 50 ms or more count, so programs that
  take microseconds are still timed to about 2%. This is the finish line
  of "the fastest R", which instruction counts against GNU R cannot be.
- **robigo-rt's wall time, under docs/g3.md §13's rule** (A3):
  - **The build:** robigo-rt's shipped build is profile-guided.
    `scripts/pgo-build.sh -p robigo-rtapi profile` trains an instrumented
    build on perf-rt's rows (`benchmarks/rt/calls-rows.toml`), E1's
    programs, the boot and `tests/rt`, and writes
    `.robigo/pgo-rt/robigo-rt.profdata`. `pgo-build.sh -p robigo-rtapi use
    FILE` builds with it. Pull requests' perf gates stay without PGO, as
    robigo's do.
  - **The comparison:** `scripts/wall13.py --robigo-rt BIN` times that
    binary against GNU R 4.6.2 (the oracle image) and, with `--impls`, Ř
    and FastR, for each program `--filter` selects from
    `benchmarks/benchmarks.toml`.
  - **The rule:** each sample is a batch of processes run until they took
    50 ms; at least 10 interleaved rounds, rotated; medians compared;
    within 2% is a tie, which does not count as faster. Every runtime
    starts with base alone (`R_DEFAULT_PACKAGES=NULL`), since robigo-rt
    attaches none yet.
  - **What it records:** the machine (CPU model and signature) and
    robigo-rt's binary identity. `--report FILE [--markdown]` prints a run.
  - **Where it runs:** by hand on the 5900X desktop and on m0pad. There is
    no CI job: GitHub's runners vary too much for a 2% tie, and the
    self-hosted runners were removed.

### Path-scoped perf gate

The perf job is most of a pull request's CI time, and most pull requests
touch no hot code. `scripts/perf-select.py` maps the paths a pull request
changes to the benchmarks that exercise them; the mapping is data in
`benchmarks/selection.toml` (groups of benchmark-name regexes, and rules
from path globs to groups; the first rule matching a file wins).

- **Paths.** The diff of GitHub's test merge commit against its first
  parent, main's commit (`git diff HEAD^1 HEAD`; the job checks out with
  `fetch-depth: 2`). The same commit is the baseline, so the compared set
  is exactly the PR's. The `perf-base` job builds it, as `build` builds the
  candidate, and `perf` measures both on one runner with the same filter.
  It no longer waits for main's run of that commit (a median 23 minutes on
  2026-11-18, cut off at 50 for 31 of 73 jobs, which were then compared
  with an ancestor). GNU R's records, its answers and its counts for the
  ratio, come from a cache per oracle image, CPU signature, libc6 and
  valgrind packages and measurement inputs. Main's run saves it, and a
  pull request measures GNU R itself when the cache is missing or does not
  cover its selection (`scripts/perf-gnur.py`).
- **What runs.** `perf.py run --filter <union of the selected groups>`. The
  gate is unchanged: instruction counts, 0.5%, paired confirmation. The
  compare steps treat baseline benchmarks outside the run's recorded
  `selection` as not compared (one line, not `REMOVED`); a selected
  benchmark that vanished is still reported.
- **Fail-safe.** The full suite runs unless the event is `pull_request`, the
  diff could be listed and *every* changed file matches a rule. An unmatched
  path (a new directory, a new crate, ...), an unreadable diff, an empty diff
  or a malformed mapping runs everything. Build (`crates/*/Cargo.toml`,
  `crates/*/build.rs`), toolchain, `benchmarks/`, the perf scripts,
  `ci.yml`, the bytecode VM and its compiler (`crates/robigo-rt/src/vm.rs`,
  `compile.rs`, `compile/**`, `ir.rs`, `lower.rs`: every closure runs on
  it) and the numerics core (`%%`, long double sums, the RNG) are explicit
  `all` rules. Only paths that cannot change an instruction
  count (docs, tests, the other workflows) select `none`: the job then
  records that in its summary, skips both measurements, and passes.
- **`main`** (and `workflow_dispatch`) always runs the full suite and
  uploads `perf-main`, the history's and the scoreboard's numbers, and saves
  GNU R's records for its CPU signature. Narrowed pull-request runs upload
  `perf`, which nothing consumes.
- **Dry run.** Nothing needs CI to see a decision:

  ```sh
  scripts/perf-select.py --list --changed crates/robigo-rt/src/native_jit/closures.rs
  git diff --name-only origin/main... | scripts/perf-select.py --paths-from - --list
  scripts/perf-select.py --base origin/main --head HEAD       # your branch's diff
  ```

  `scripts/test-perf-select.py` (run by the job before selecting) pins
  realistic path sets (VM, builtins, parser, numerics, docs-only, mixed,
  unknown), checks that every group matches benchmarks, every group is used
  and every rule pattern matches a tracked file, and that the fail-safes
  hold.
- **Changing the mapping.** Add a path to a rule only when you can say which
  benchmarks exercise it; to add a benchmark to the set a path selects, add
  its name to a group. A new directory needs no entry: until it has one it
  runs everything. Weigh the cost by instruction counts: four programs
  (`knucleotide_brute*`, `flexclust_kcca`) are ~75% of the suite's
  callgrind time, so a rule that keeps them out saves far more than one
  that trims many small programs.

## The ratchets

- The active ratchets are `tests/r/passing-rt/`, `tests/rt/passing-rt/`,
  `tests/corpora/*/passing-rt/` (G3 against GNU R 4.6.2) and
  `tests/parse/passing/<corpus>/` (parse trees): one empty marker file per
  case that must keep passing, named `<case>.pass`
  (`tests/r/passing-rt/<path relative to tests/r>.pass`,
  `tests/corpora/NAME/passing-rt/<case id>.pass`). One file per case means
  two branches that ratchet different cases add different files and never
  conflict; the single `passing.txt` lists they replaced conflicted on
  every addition. A marker that names no script or case fails the run
  (the old lists let a dangling entry do nothing, silently).
- `tests/r/passing/` and `tests/corpora/*/passing/` are the historical
  record of the old runtime against GNU R 4.5.0. Nothing gates on them or
  adds to them any more, but `scripts/ratchet.py check` still requires each
  marker to name a case, and they are never deleted. The same holds for the
  package suite's historical 4.5.0 `tests/packages/passing/`,
  `smoke/passing/` and `own-passing/`, which are counted, not checked
  against the 4.6.2 recordings (§ Top CRAN packages).
- A failing ratcheted case is a regression and fails CI. Never remove a
  marker to make a run pass; fix the regression.
- New passes are added with `--update` (locally) or `scripts/corpus.py
  absorb` on CI's result files (artifacts `corpus-*`); both create
  markers. `absorb --from-run [ID]` fetches those artifacts itself with
  `gh`: the newest completed push run on main that has any, or run ID,
  which must be a push to main. It skips a profile's or a tier's results
  and the conformance runner's. Run it with `--dry-run` first and run the
  listed cases locally, because a CI pass can depend on CI's environment
  (gnur-examples' `base/system.file` passes there, not on a workstation).
  `ROBIGO_CONF_UPDATE=1` marks conformance scripts.
- `scripts/ratchet.py check` lists the ratchets and fails if a marker
  names no case; `scripts/ratchet.py migrate` converts a legacy
  `passing.txt` (still read, for branches that predate the markers).
- Positive controls: a gate that cannot fail looks exactly like a clean
  run, so each checks first that it can. The conformance test fails when a
  marker of a script it selected matches no script that ran (ids spelled
  differently would require nothing). `scripts/corpus.py run` fails when a
  changed stdout compares equal or a ratcheted case's masks erase all of
  its stdout. `scripts/ratchet.py
  check` fails on an empty conformance ratchet, `scripts/parse-corpus.py
  check` on a ratchet it has no records to check, and
  `scripts/builtin-coverage.py --check` when it does not see `c` and
  `paste0` on both sides or extracts no refusal message.
- Performance: CI compares every pull request's instruction counts with
  those of the merge's base, built and measured beside it (`perf-base`; the
  benchmarks its paths select), and `perf-rt`'s rows with main's binary
  of that base.

### `.requires` tags: what each case needs and why

A `.requires` file holds only tags; the harness splits it on whitespace and
rejects an unknown token, so it cannot hold a reason. The reasons are here,
one row per tagged case. A case is tagged only when its recording depends on
what the mode gives up, never because it fails there (a case that gives a
different value under a mode whose change is unobservable is a finding).
The one other reason is cost: a cost tag (`volume`, `inplace-speed`) keeps
a case out of a mode that multiplies the cost of each step past the case
timeout, its values unchanged; the work it names lives in a case of its
own, so the rest of the assertions still run there.
The tags with no table yet (`volume`, `default-vsize`, `promise-identity`,
`bytecode-fidelity`, `r-home-tools`, `pcre2-pre-10-49`, `arch-x86_64`,
`arch-aarch64`) are described by
`robigo_conformance::KNOWN_FEATURES`.

**`inplace-identity`**: the recording depends on GNU R writing an object in
place. The case is not run under `ROBIGO_NO_INPLACE=1`.

| case | why the recording needs in-place writes |
|---|---|
| tests/r/conditions/replacement-rebind-in-handler.R | `class<-` writes the target in place before the handler sees it (0023e17f2) |
| tests/r/conditions/replacement-warning-binding.R | `class<-`/`storage.mode<-` clear the class of the target's own value before the coercion warns, so the handler prints it declassed; when the target is shared, applydefine's `evalseq` → `EnsureLocal` first rebinds it to a duplicate, which is then written in place (#1026) |
| tests/r/lang/replacement-chain-root.R | the inner `$<-` of `a[[i]]$c <- v` updates `a[["b"]]` in place, so the index, evaluated again for the outer setter, reads the new value; with the inner list shared GNU R prints the old one (#1026) |
| tests/rt/assign/link-walk.R | a builtin's arguments hold no link while it runs, so a pending value is written in place (eval.c's node stack, INCLNK_stack_commit) |
| tests/rt/assign/link-walk-eval-call.R | `eval` of a call that rewrites itself: the call, referenced only by its binding, is written in place and `{` evaluates the new element |
| tests/rt/assign/link-walk-subset.R | `[[`'s default runs a calling handler that writes the list it reads; the write is made in place and `[[` reads it |
| tests/rt/capi/inplace-identity.R | a native observer compares the object bound before and after each write (`rt_assign_copies`) |
| tests/rt/capi/dispatch-inplace.R | the same observer on a method's write to an argument only the generic's promise references |
| tests/rt/capi/link-lifetime.R | the same observer on when stack links end (STARTASSIGN, INCLNKSTK) |

**`inplace-speed`**: the case's loops write a large object in place, once
per iteration. Its recording does not depend on that, but under
`ROBIGO_NO_INPLACE=1` every write copies its target, so the loops are
quadratic and the case outlasts its timeout there; it does not run in that
mode. Keep such loops in a case of their own, so the rest of the
assertions still run under the mode.

| case | the loops |
|---|---|
| tests/r/subset/copy-semantics-loops.R | `big[i] <- i` over 50,000 doubles, then growing, list, named and matrix loops of 10,000 to 20,000 writes: about 93 s under the mode against the 20 s timeout, 0.15 s in the default mode (#1026) |

**`collection-schedule`**: the recording depends on where collections
happen. The case is not run under gctorture (`ROBIGO_GCTORTURE=1`, a
collection at every allocation) or retry torture
(`ROBIGO_RETRY_TORTURE=1`, one at every build).

| case | why the recording depends on collections |
|---|---|
| tests/rt/memory/gcinfo-on.R | collections between the two `gcinfo` calls report on stderr |
| tests/rt/alloc/near-vector-limit.R | which limit error ends the requests depends on GNU R's collection schedule: a collection moves AdjustHeapSize's heap growth (also `volume`, `default-vsize`) |
| tests/r/cli/exit-warnings.R | an unreferenced environment's exit finalizer warns at exit after `.Last()`; a collection before exit runs it earlier, so its warning comes first (GNU R 4.6.2 under `gctorture(TRUE)` prints that order too) |
| tests/r/memory/gctorture.R | `gctorture()` returns the previous torture state, which the mode itself has turned on |

**`glibc-locpath`**: the case runs under a locale its `.locale` names that
`scripts/locale-path.sh` makes for `LOCPATH` (Locale fixtures, above). It
runs where the harness is a linux-gnu one and the lane has not withheld the
tag (`ROBIGO_CONF_WITHHOLD`).

| case | why it needs the locale |
|---|---|
| tests/rt/platform/setlocale-en-us.R | a session started in en_US.UTF-8: `Sys.setlocale` to C and back to the startup names, ICU's collator chosen by the English name |
| tests/rt/platform/setlocale-de-de.R | the same started in de_DE.UTF-8, whose ICU collation is the root one |
| tests/rt/platform/setlocale-languages.R | a session started in sv_SE.UTF-8, and the order of twenty languages' collations |

## Unsafe code

`docs/architecture.md` has the rules; the compiler and clippy enforce them
through `scripts/lint.sh`, and `scripts/check-sexp-safety.py` keeps raw
`Sexp`s out of the runtime crates' safe public functions. CI's `miri` job
runs G3's object API and the heap's layout under Miri, on the pinned
nightly `.github/workflows/ci.yml` installs:

```
rustup toolchain install nightly-2026-11-02 --profile minimal --component miri,rust-src
cargo +nightly-2026-11-02 miri nextest run --locked -p robigo-rtcore   # (or `miri test`: no nextest, one CPU)
cargo +nightly-2026-11-02 miri test --locked -p robigo-rtcore --doc
cargo +nightly-2026-11-02 miri nextest run --locked -p robigo-heap --lib -- 'layout::' 'heap::bitmap_tests' 'heap::medium_tests' 'arena::' 'gc::freeze' 'image::'
```

The first covers the isolate's cells, scopes, roots, re-entry and the
heap's allocation (not the value stack's mmap, for which an allocator
stands in, or collections); the second the heap's tests that call no C:
the layout's definitions and `#[repr(C)]` views, the block bitmaps, the
size classes, the symbol arena, the boot heap's freeze, and heap images'
format, writer and relocating loader through their in-memory seam
(`image::load_bytes`, no `mmap`).

## Start inputs

`ROBIGO_START_INPUTS=FILE` makes a start write every outside input it
read, at each boundary (after `.OptRequireMethods`, then after the whole
start); `ROBIGO_START_INPUTS_COMPARE=FILE` makes a start recompute a
record's inputs before it boots and print, per boundary, `same`, `differ`
(with each changed input) or `cannot be snapshotted` (G6 stage 0, #1219;
the format is `crates/robigo-inputs/src/record.rs`'s, version 1).
`crates/robigo-rtapi/tests/start_inputs.rs` holds the three canonical
starts to that and makes each change that must be seen.

The record belongs to the start: the front end makes it
(`robigo_inputs::StartInputs`) before any other read and hands it to the
start's isolate, and it holds the reads made on the start's thread, never
another isolate's. It is complete because the runtime cannot read the
machine any other way: `crates/robigo-inputs` is the only gateway
(environment, files, directories, the clock, the pid, random seeds,
locales, `dlopen`, the terminal, `uname`, the password and group
databases, `glob`, child processes), and each runtime crate's
`clippy.toml` disallows the `std` and `libc` functions it wraps. The
published crates (robigo-syntax, robigo-numerics, robigo-text) do not
depend on robigo-inputs, which is not published: robigo-numerics takes
the clock and the process id it seeds from as arguments, and
robigo-syntax reads the environment through the reader the runtime
installs (`robigo_syntax::set_env_reader`). A site that keeps one names why on its
`#[allow(clippy::disallowed_methods)] // inputs: REASON`.
`scripts/check-start-inputs.py`, run by `scripts/lint.sh`, keeps that gate
whole: every runtime crate has its `clippy.toml` with the full list, no
crate-wide allow outside tests, build scripts and examples, every allow has
a reason, the C sources (a vendored library's aside) call no file or environment function without
an `/* inputs: REASON */` note, and no Rust source declares such a
function itself in an `extern "C"` block without a `// inputs:` note.
`docs/ledger/g6/2026-12-09-start-inputs.md` has the three records, an
strace cross-check, and the cost (off: within noise; on: +6%). `scripts/test-check-start-inputs.py` tests
the check.

## CI

`.github/workflows/ci.yml`, on every push and pull request:

1. **select** (pull requests): `scripts/ci-select.py` maps the changed paths
   to a mode (`scripts/ci-selection.toml`; the first rule matching a file
   wins). `light` covers only files no CI job reads: docs, top-level
   `*.md`, repo metadata and hooks. It skips the build-dependent heavy jobs
   (build, test, corpora, fuzz, cran, perf) and the `rt` jobs; lint still
   runs. Everything else is `full`: the runtime (`crates/**`,
   `Cargo.toml`, `Cargo.lock`, `rust-toolchain*`), test scripts, corpora,
   ratchet markers and expected outputs (`tests/**`, because a wrong marker
   or expectation can pass CI and break `main`), the scripts, benchmarks and
   CI. `main` and other events always run everything. Fail-safe: an
   unmatched path or an unreadable diff runs everything.
   **Main-only jobs:** miri, package-gate, rt-crate-torture, rt-gctorture,
   rt-feature-builds, rt-release-crate-tests and the corpora's `vm` tier run
   on main's pushes and on a manual dispatch, never on a pull request
   (`scripts/ci-check.py`'s `MAIN_ONLY`; docs/ledger/test-infra.md,
   2026-12-23). They were the longest jobs and over half of a pull request's
   runner minutes, and rarely the only one to fail. A failure only they see
   shows on main after the merge, so **a change to the collector, rooting,
   `&Cx` builds, the C API's object lifetimes or one of these jobs runs them
   first: `gh workflow run ci.yml --ref BRANCH`** (every job, on the branch).
   `scripts/test-ci-select.py` checks the mapping. A stacked pull request
   (base not `main`) runs only select, lint, rt (with rdb-data) and
   agent-context. `select` also makes sure the CI image for this tree
   exists (below) and hands its references to the other jobs.
2. **lint:** `scripts/lint-job.sh`, the job's only command: `cargo fmt
   --check`, `scripts/lint.sh` (clippy, the Sexp rule, the address-key rule, the start-inputs gate, and the export-allowlist gate), and the tooling's
   script suites (test_corpus, test-oracle-diff, test-check-sexp-safety,
   test-check-address-keys, test-check-start-inputs, test-check-exports, test-wall13, test-pgo-build,
   test-prune-target, test-scratch, test-rt-bc-mutate, test-heap-image-mutate,
   test-readme-claims, test-script-modes,
   test-platform-report, test-wasi-conformance, test-publish-crates, test-dist). It also runs
   `scripts/oracle-diff.py --check conformance-rt`: every tests/rt script
   is recorded for 4.6.2, and none changed after its recording (`.Rsha`),
   which only a conformance run found before (#1237). And it runs
   `scripts/publish-crates.py check`, the crates.io gate: every workspace
   member not marked `publish = false` (the set `publish.yml` publishes)
   is packaged with `cargo package` and built from its `.crate` out of the
   tree, so a dependency on an unpublished member, a missing version, or a
   `build.rs` or `include!` that reads outside the crate fails here, not at
   release (#1270, `docs/distribution.md`).
   A tracked file under `scripts/` that starts with `#!` is executable and
   an executable one starts with `#!`, test suites included, so every
   script the docs show as a command runs as one (`scripts/test-script-modes.py`).
   **Before pushing, run `scripts/lint-job.sh`**: a green run is a green lint
   job. `scripts/test-rt-ci.py` checks that the workflow runs the script and
   nothing else, and that this list names every suite the script runs.
   **miri:** G3's object API and the heap's layout (§ Unsafe code). Lint
   and miri do not depend on the release binary. Lint runs on every pull
   request; miri on main only.
   **rdb-data, builtin-diff-data:** GNU R 4.6.2's side, made in the oracle
   image and cached by key: its own base, compiler and tools databases with
   their round trip (`scripts/rt-rdb-roundtrip.sh --data-only`) and the
   builtin differential's records (§ Builtin differential).
   **rt, rt-jit, rt-crate-torture, rt-gctorture, rt-feature-builds,
   rt-builtin-diff, rt-debug-assertions, rt-release-crate-tests:** G3's
   runtime crates (`scripts/rt-ci.py`), its steps in eight parallel jobs, one
   shard each (`--shard modes|jit|crate-torture|gctorture|feature-builds|builtin-diff|debug-assertions|release-crate-tests`,
   rt-ci.py's `SHARDS`, which says what each runs). Without `--shard` a
   local run is every step but those two last shards', which build apart:
   `--shard debug-assertions` (debug assertions on, in the target directory
   plus `-debug-assertions`) and `--shard release-crate-tests` (the crates'
   tests on the full release profile, as main's push runs do; pull requests
   skip that job). **The crates' own tests build in the `quick` profile**
   (release's opt-level, no LTO, 256 codegen units: about 7 times faster to
   build, the same run time); everything that judges the binary users get
   stays on `--release`: every conformance step and mode, the boot_db step,
   lazyload, the scripts that run the binary, the builtin differential, perf
   (the crate tests that spawn the binary, alloc, front_end, sigint, cli,
   spawn the quick one). **robigo-rt's, robigo-rtapi's and
   robigo-rtbuiltins' integration tests are one test binary per crate**
   (`tests/all.rs`, a `#[path]` module per file, `autotests = false`):
   under release's thin LTO each test binary is a whole-program link, so
   one per file made the release-crate-tests build outgrow its timeout
   (docs/ledger/g4/2026-12-08-release-crate-tests.md). A new test file gets
   a `mod` line in its crate's `tests/all.rs`; one that needs a process of
   its own (it sets the environment, counts isolates, or a script runs it
   alone) gets a `[[test]]` of its own with the reason above it.
   `scripts/test-rt-ci.py` fails on a file that is in neither. A
   crate-test failure that only release's codegen shows is found on main,
   within one main run of its merge. Each job builds what its steps need
   and prints its steps' times at the end of its log, against its budget
   (rt-ci.py's `BUDGETS`: a measured time plus 20%, with a warning at 90%);
   its timeout is twice the budget (at least `TIMEOUT_FLOOR`), and `Check`
   needs all eight (the main-only ones on main). A budget is measured on a slow-class run: hosted
   runners come in at least two speeds, told apart by the job's home-db
   tree step (`scripts/rt-home-db.sh`: about 0.9 min on the fast kind,
   1.2-2.0 on the slow), and a budget taken from a fast run fails honest
   slow ones. Every
   conformance step also writes each case's wall time (the runner's
   `ROBIGO_CONF_TIMES_REPORT`, a file per step under `RT_CI_TIMES_DIR`, kept
   as the job's `rt-case-times-*` artifact) and lists the cases over half
   their limit, report-only: such a case is named with an allowance and its
   time, or made smaller. rt-ci.py stops at its start, exit 2, when cargo's
   target directory or TMPDIR has under 8 GB free (`RT_CI_MIN_FREE_GB`
   overrides it; 0 turns it off). **Local runs share one machine-wide
   pool of case slots** (`ROBIGO_CONF_SLOTS_DIR`, one per CPU or
   `ROBIGO_CONF_SLOTS`; `scripts/conf_slots.py`): every local rt-ci run of
   the user, and every builtin-diff run, uses
   `$XDG_RUNTIME_DIR/robigo-conf-slots` (else
   `/tmp/robigo-conf-slots-<uid>`). The caller's own value wins, empty
   means no pool, and CI has none. A conformance case and a builtin-diff
   robigo-rt driver process each hold a slot from before they start until they end,
   and their time limits count from then, so a wait for a slot is never a
   case's time. A crate-test step takes one slot, then whatever else is
   free, and runs with that many `--test-threads`, but never fewer than 4
   (rt-ci.py's `CRATE_TEST_MIN_THREADS`; it does not wait for more slots). Not pooled: builtin-diff's
   GNU R side (in its container), perf.py,
   corpus.py, and cargo tests run by hand. Together
   they run every step: the crates' `cargo test`
   and the same under `ROBIGO_GCTORTURE=1`, with robigo-rt's conformance
   (§ Oracles) as a step of its own between them, and again
   under each observation mode (`docs/g3.md` §15.3 E5, §16):
   `ROBIGO_NO_INPLACE=1` (every in-place write copies) and
   `ROBIGO_MATERIALIZE=1` (every argument a PROMSXP at call entry, GNU R's
   representation). The jit slice (`tests/rt/jit`) runs once more with the
   JIT's compiles by cmp.R (`ROBIGO_RT_COMPILER=always`, `docs/g3.md`
   §9.1), every `compile-*` case required to pass whether marked or not
   (the runner's `ROBIGO_CONF_REQUIRE`), with every S3 dispatch cmp.R makes
   logged (`ROBIGO_DISPATCH_LOG`, `crates/robigo-rt/src/dispatch_log.rs`)
   and checked against `tests/rt/cmp-dispatch.txt`, the closed table of
   (generic, class) pairs cmp.R dispatches on, whose `watch` rows are the
   method names the routing watches (`purity::WATCHED_METHODS`, held equal
   by a unit test), and whose `object` rows name the cmp.R function at
   whose site a hand-off covers an object of an explicit class: a pair the
   table does not list, or an object at a function its rows do not name,
   fails the step. A step
   of its own (`scripts/rt-cmp-dispatch.py --robigo-rt BIN`) does the same
   for cmp.R's compile of every closure of base and the compiler. Another
   (`scripts/rt-jit-sweep.py --robigo-rt BIN`) compiles malformed calls of
   every handler of cmp.R's inline, getter and setter tables
   (`scripts/rt-jit-sweep.R`: each count of arguments, each empty in turn,
   each kind of value where a handler indexes or tests one, names at
   `as.name`'s limits, objects that are no call where a call or body is
   read, tags, assignment places, `for` variables and bodies, one level of
   nesting, `break` and `next` in each argument shape of every head inside
   a loop that runs them (a guarded call's operand among them), each such
   loop also evaluated in the global environment, where GNU R compiles the
   loop alone, `return` in each loop, and `return(for ...)`'s visibility;
   the cross product cut to the modes shard's budget
   by rotations over the heads, the script says which, so that every
   handler of `shape.rs` (the script's `HANDLERS`, checked against it by
   `scripts/test-rt-ci.py`, each of them a head of the sweep) meets every
   kind at each position up to the most arguments a handler of cmp.R reads
   (its `e[[k]]`) and every argument shape with each jump: a head alone in
   its handler meets them all, and the script stops when the cut misses
   one) under `always` and
   under the routing, witnessed: each outcome and value must be GNU R's
   (`tests/rt/jit-sweep-gnu.txt`, recorded with `--record RSCRIPT`), the
   routing's the same, every call cmp.R stops on handed off, and a `stop`
   hand-off only for one (`crates/robigo-rt/src/compile/shape.rs` states
   each handler's shape); each form is also run (`f(1000L)`, but for one
   that may loop, wait or read, or gives a time), and the routing's value,
   visibility or error and what it printed must be `always`'s, and a plain
   run of the routing's (no witness) must print what the witnessed run
   printed, so that the witness checks what a plain run runs. The forms
   of a value that reaches an index's end by a jump (`&&`, `||`, `if`,
   `switch`, a guarded call, an inner subset or loop, with a `return`;
   32 places by 37 atoms, cut to one per pair, the wrapper rotating over
   a loop, a handed-off loop, a promise, a nested function, a `repeat`
   and a loop at top level; and `return` itself as the index, in the
   handed-off loop and at top level), and the forms of a `next` taken out
   of a complex assignment's value in a `while` or `repeat` that is an
   argument, handed off (8 carriers, 5 shapes of the jump, 4 loops, 2 ways
   out: each of the 320 once, the value and the wrapper rotating), also
   have GNU R's run recorded, and
   `always`'s run must be it: a silent wrong value is the same in both
   modes, and where the compile is handed off no witness watches it. A
   form of the script's `KNOWN_STOPS` (GNU R stops in a runtime function
   cmp.R calls where robigo-rt's goes on, in both modes), and a run of
   its `KNOWN_RUNS` (a loud refusal, with the form's value where a
   closure is refused at each call; none now), is excused, each pattern
   while it excuses a run. The
   conformance runs once more
   with the JIT's routing witnessed (`ROBIGO_JIT_WITNESS`,
   `crates/robigo-rt/src/witness.rs`): at each compile the routing keeps
   for robigo-rt's compiler, cmp.R compiles the same closure or loop under
   watch, and the step fails on any closure applied that is not an
   original definition from base's or the compiler's lazy-load database
   (by provenance: a mark set as they are installed, so a user's method
   registered in base's table or given base as its environment counts as
   the user's), method a dispatch finds that is neither the compiler's nor
   what base's environment or S3 methods table bound under its name as
   base was locked, handler table that binds other values than when the
   routing armed it, condition signalled, promise forced that is not a
   lazy-load fetch, or outcome or translated IR that differs, and on a run that
   watched fewer than `WITNESS_FLOOR` compiles; its hand-offs
   (`ROBIGO_JIT_HANDOFF_REPORT`, case and reason) must be exactly
   `tests/rt/jit-handoffs.txt`'s. A mode run compares with the production recordings and
   leaves out the cases whose `.requires` names the identity the mode gives
   up (`inplace-identity`, `promise-identity`); it never adds markers. An
   observer compares the addresses of live objects only: under the moving
   collector a new object can take a dead one's address, so a copy is
   seen with the original held (`rt_assign_copies` in
   `tests/rt/capi/support/identity.c`, #709). Then
   the crates' tests under `ROBIGO_NO_INPLACE=1` and robigo-rt's under
   `ROBIGO_MATERIALIZE=1` (the tests that read addresses or counts pin
   production and check the mode's side themselves; robigo-rt's
   `tests/inline.rs` compares each program's values, visibility, evaluation
   counts and depth limit with pure-closure inlining off, the switch
   `ROBIGO_NO_INLINE=1` turns off), the crates' tests and the conformance
   under `ROBIGO_FRAME_QUARANTINE=1` (D5's frame recycling: a frame that
   would be recycled is poisoned and held back, so a frame that escaped
   without its ESCAPED bit fails where it is used next), and M1's collection
   criteria (`docs/g3.md` §15.3): the conformance again under gctorture and
   under the moving collector (E3, `ROBIGO_CONF_TIMEOUT` lets a case run
   longer there; a case whose `.requires` names `volume` is left out, for a
   smaller one that covers its paths; under gctorture the boot heap's
   freeze is checked with `ROBIGO_GC_FREEZE_CHECK=16,16,524288`: the direct
   loop at every 16th collection for a process's first 524,288 collections
   and every 64th after (leaving 973 of 976 slice cases at their full rate
   and cutting only the three >1M-collection outliers), a full check, I2, I3
   and the comparison with the independent trace, at each process's freezing
   collection and every 16th check after, the step failing if none ran; the check names a
   marking defect only at a full check, so an E3 failure with an
   unexplained error under the freeze is rerun with
   `ROBIGO_GC_FREEZE_CHECK=1` before anything else: a child marked but not
   traced, planted under the interim boot, failed 37 of 40 cases there and
   the check named none, docs/ledger/g3/2026-11-21-h-boot-freeze-check.md's
   note of 2026-11-24). Those steps, and the retry torture's,
   torture each case but not its start: `ROBIGO_TORTURE_AFTER_START=1` holds
   gctorture, `ROBIGO_GC_MOVE`'s moves and `ROBIGO_RETRY_TORTURE` until the
   start is over. That variable is a test hook, not a GNU R setting: GNU R
   reads `R_GCTORTURE` in InitMemory and tortures its whole start, and
   robigo-rt refuses the variable at its start when no torture mode is set.
   On main those steps have a budget, `ROBIGO_TORTURE_BUDGET=20000,61`
   (rt-ci.py's `BUDGET`): a process's first 20,000 forced collections, or
   refused builds, all run, then every 61st. The nightly's
   `rt-full-torture` runs the three shards without it (`rt-ci.py --shard
   NAME --full-torture`), so rerun a failure of a torture step that way.
   The start keeps a step of its own, the rdb boot under `ROBIGO_GC_MOVE=1`
   and gctorture from the heap's creation. Then
   `scripts/rt-stress.sh` (E3: the stress script in fresh
   processes; the ledger's runs take 30 per profile),
   `scripts/rt-overshoot.py` (E4: every slice's overshoot against max(32
   MiB, 10% of the live heap)), the conformance under a small vector limit
   and `scripts/rt-fail-alloc.py` (E9: `ROBIGO_FAIL_ALLOC_AT=n` refuses the
   script's `n`th allocation once; the output must not change; its scripts
   are `tests/rt/alloc/effects.R`, for unserialize
   `tests/rt/serialize-closures/unserialize-e9.R`, and for on.exit code
   run during unwinds `conditions/onexit-unwind.R`,
   `conditions/trycatch-finally.R`, `capi/e8-unwind.R`,
   `tests/r/lang/on-exit.R` and `parse/file.R`), and, last, the conformance
   under `ROBIGO_RETRY_TORTURE=1` (E9's refusal at every build: the first
   allocation of every `&Cx` build refused once, so each build's retry
   runs), in a build with robigo-rtcore's `retry-torture` feature made for
   the last steps alone, so every step before them tests the binary users get
   (`docs/ledger/g3/2026-11-17-retry-torture-ci.md`; with the moving
   collector as well it is a run by hand, `docs/g3.md` §16); in the same
   build, robigo-rt's tests and the conformance under
   `ROBIGO_POISON_DEAD=1` (C1-PZ: a dead slot, a register after its last
   use or a slot a scope's restore freed, holds a poison naming where it
   died, and a read of it panics; `tests/poison.rs` plants an early clear
   and checks that it is caught). After them, the conformance of robigo-rt
   built without its `jit` feature (`--no-default-features`: no Cranelift,
   the VM the top tier, as on wasm32), on the same recordings with its own
   binary and tree: the build without the native tier runs as `ROBIGO_JIT=0`
   does. Every main run runs all of it; a pull request but a docs-only one
   runs it without the gctorture, retry-torture, poison-dead and no-`jit`
   steps (§ CI, main-only jobs).

   The modes of `docs/g3.md` §16 add steps here.

   **M1's loader is gone** (2026-11-30,
   `docs/ledger/g3/2026-11-30-l5-m1-deleted.md`): every step, test and
   start boots GNU R's way, and `ROBIGO_RT_BOOT` is `rdb` (the default) or
   `stage0`. A Rust test that needs base runs alone in a child process of
   its test binary, which starts base GNU R's way from base's database tree
   of cargo's robigo-rt (robigo-rtapi's `tests/common`, `booted` and
   `Session::new`; the council's ruling 3: the start writes the process
   environment, which no test may do beside others). The nightly's `--freeze-check` runs the default boot: the
   check's direct loop at every collection and its full check at every 16th
   (`ROBIGO_GC_FREEZE_CHECK=1,16`). The full check at every collection over
   rdb's 42k frozen objects ran over 100 minutes without finishing the
   slice (3.7M full checks, none failing), past the job's 120; at `1,16`
   the slice took 35.8 minutes, no check failing, one ratcheted case
   (`tests/r/lang/exec-tail-frames.R`) killed at 600 s, now given 1,200
   (241 s alone) (M1's loader at every collection: 29.6).

   **The moving steps and the frozen boot heap.** The young:16 step and the
   nightly's `--full-move` run under the default boot with the boot heap
   frozen (`docs/ledger/g3/2026-11-29-h-mover-freeze.md`, the council's
   ruling): the frozen objects, base and the compiler, stay where they are
   and everything else moves. The conformance slice under young:16 took
   8.0 minutes so (7.3 under M1's loader with the freeze off), `--full-move`
   66.6 minutes. The freeze's check is refused under a mover.

   **The boot objects moved after the start.** The nightly's `--boot-move`
   runs `--full-move`'s slice with the freeze off, so that base and the
   compiler move after the start too (one collection after the start moves
   42,727 objects there, 339 with the freeze on: a step before the slice
   checks that it moves at least 40,000, its witness), and a stale pointer
   into one is caught. The start-torture steps move them during the start, the
   crates' `ROBIGO_GC_MOVE` step in the crates' tests. With every collection
   moving the 42k boot objects, 18 ratcheted cases did not finish in their
   time (the flip's branch e7e91b767, load 28-38: 29.4 minutes in all, 765
   of 794 passing, none with a wrong output):
   `tests/r/memory/finalizers-self-ref-envs.R` at its 1,200 s allowance and
   17 at 600 s; on main 7e97e9f9a (2026-11-29, load 8-30) nine cases
   ratcheted since did not either (50.9 minutes in all, 992 of 1011
   passing). `--boot-move` does not run these 27 (`scripts/rt-ci.py`'s
   `BOOT_MOVE_SKIP`, through the runner's `ROBIGO_CONF_SKIP`); each still
   runs in `--full-move`. The list may only shrink.

   E4's `benchmarks/rt/mem/strings1e6.R` ran under M1's loader as well
   until paste0's string loop collected (#1038).

3. **build:** `cargo build --release --locked --workspace`, then the
   `R_HOME` trees for the `robigo` binary (`scripts/rt-startup.py
   --pack-trees dist/rt-trees.tar`: `.robigo/rt-home` and
   `.robigo/rt-home-db`, unpacked by the later jobs in a fraction of a
   second), uploaded with the binary as the `robigo` artifact. The ratchet
   markers (`scripts/ratchet.py check`), the parse-corpus ratchet and the
   builtin coverage baseline (`scripts/builtin-coverage.py --check`) are
   checked against it, and README's counts against both
   (`scripts/readme-claims.py --robigo`: floors, see the table above). **perf-base** (pull requests) builds the merge's
   base, `HEAD^1`, and its trees the same way; **release-tests** runs
   `robigo-heap`'s tests on the release profile (the conservative stack
   scan depends on frame layout).
4. **test:** `cargo test --profile quick --workspace` (unit tests, the
   parser oracle, both conformance tests and `compiled_matches_interpreted`),
   with the release binary as `ROBIGO_CONF_BIN` and the tests' own database
   tree made first (`scripts/rt-test-tree.sh`); then `robigo-heap` under
   `ROBIGO_GCTORTURE=1` and the bytecode fixtures
   (`tests/r/serialize/bytecode_*`) under `ROBIGO_JIT=0`. The conformance
   results go to the progress page.
5. **corpora:** each corpus against its `passing-rt/` ratchet with the
   `robigo` binary, once as robigo runs by default and once with `--tier
   vm`: FastR in four shards, the six small corpora together in one job
   per tier (`group: small`; each alone spent as long on setup as on its
   cases), with `--net-fixture`. Results are artifacts; the summary shows
   pass counts. FastR's shards split by a hash of the case id: on
   2026-11-12 they held 7,754-7,919 cases each and the slowest 1% of cases
   took 2% of a shard's time, so a split by recorded duration would gain
   nothing (docs/ledger/test-infra.md).
6. **fuzz:** `scripts/fuzz.py parse` and `rds` against the `robigo` binary,
   one minute each, seed 0 on pull requests and the run id on main, and
   `scripts/test-reduce.py` (the reducer, the parse-tree mutator and EMI
   with a robigo stand-in; its oracle test needs a GNU R 4.5.0 `Rscript`,
   which the job's `base` image has, and is skipped without one).
7. **cran:** `scripts/test-cran-gate.py`, then the manifest
   `tests/cran/packages.tsv` (`fastmap`, `digest`, `Rcpp`) installed from source with `robigo CMD INSTALL`
   against the G3 `R_HOME`
   tree and compared with GNU R's recorded result (§ CRAN packages with
   compiled code).
   **package-gate:** the package suite's smoke scripts and ratcheted blocks
   on robigo's source-built library (§ Top CRAN packages).
8. **perf:** instruction counts of every benchmark; on pull requests only
    the benchmarks the changed paths can affect (§ Path-scoped perf gate),
    compared with the merge's base measured beside them (fails if slower by
    more than 0.5% or newly wrong); on `main` all of them, and also GNU R's
    counts.
    - **perf-rt** is the same gate for robigo-rt, on every pull request the
      `rt` job runs for, beside it: `scripts/perf.py rt-bars` measures the
      M1 bars' rows (callgrind instructions, N against 2N, as the bars tool
      does) and their peak RSS (`scripts/rss.py`).
      - **Two jobs:** `perf-rt-build` builds the binaries on rt's cargo
        cache, and `perf-rt` measures them in the 4.6.2 oracle image.
      - **The CPU:** the job prints the runner's CPU model and signature
        (`perf.py`'s `cpu_signature`, a hash of what glibc's CPU dispatch
        reads).
      - **GNU R's side** of every bar is measured on that signature
        (`perf.py rt-gnur`), never taken from another machine. It is cached
        per (oracle image, CPU signature, valgrind, measurement inputs), so
        a runner class pays for it once. On a miss the job measures it, in
        about a minute.
      - **The rival** is GNU R's literal default build of the rt pin:
        static libR, unhardened, from the pinned tarball, in the oracle
        image's toolchain (`scripts/gnur-stock.sh`; the lead's F2,
        `docs/ledger/g3/2026-11-17-a0b-stock-rival.md`). It is not the image's
        own Debian-flag build. It is built only when GNU R's side is not
        cached, and cached itself per image and build script.
      - **Estimated cycles** under a pinned cache model
        (`--LL=33554432,16,64`) are a report-only column. They never fail
        (`docs/ledger/g3/2026-11-16-cycles-study.md`).
      - **Address-sensitive rows** (`address_sensitive = true` in
        `calls-rows.toml`: e7-match, whose string hash is by address, as
        GNU R's) are measured as the median over heap shifts,
        k ∈ {0, 300, 1000, 3000, 5000} unrelated strings before the setup
        (`perf.py`'s `ADDRESS_SHIFTS`, `idiom-vs-r.py --shifts`). Both
        binaries, and GNU R's side, get the same shifts. The 0.5% rule
        applies to the median, and the report gives the range over the
        shifts (`docs/ledger/g3/2026-11-17-address-rows.md`).
      - **The rows' boot:** CI's rows and peak-RSS runs measure both
        binaries under `--boot rdb`, the default boot, each from the trees
        its own build wrote: `perf.py rt-bars --trees`/`--main-trees` (the
        tarballs perf-rt-build packs), through `rt-startup.py`'s
        `trees_home`, the one function `rt-starts` uses. Without them
        (locally) each binary's trees are built from this checkout's
        sources. A binary whose trees lack its boot's tree (`BOOT_TREES`)
        is refused by name before anything is measured.
      - **Peak RSS against its caps:** each row's margin under every cap
        is printed, and a margin under 5% (`RSS_MARGIN_WARN`) is warned
        of, never failed: the next change that grows it fails the bar.
      - **The starts** (`[[startup]]` in `m1-bars.toml`, `perf.py rt-starts`, a
        step of its own in perf-rt with its own JSON):
        - each robigo-rt start (rdb-jit, the default, and the others), with its boot named for both binaries, is measured at 15
          heap layouts: a home path 35 to 133 characters long, with glibc
          malloc's `top_pad`, the same for both binaries;
        - instructions are the mean over them, in a fixed environment (`scripts/rt-startup.py`,
          `docs/ledger/g3/2026-11-23-startup-layout.md`);
        - against main: instructions +0.5%; memory as the peak of malloc'd
          bytes (DHAT's t-gmax, exact; robigo-heap's chunks included; one
          run at the first shift) +max(0.5%, 16 KiB); peak RSS +5%.
          The anonymous peak (physical pages, which glibc's placement moves
          by tens of KiB) and robigo-heap's own peak in use are reported
          only.

        Tables built at a start are pre-sized; a start that steps by ~80k
        instructions is realloc/memcpy until shown otherwise.
        `scripts/rt-startup.py --robigo-rt BIN --trees --reallocs [--starts
        rdb-jit,rdb-nojit]` lists each start's top growth reallocs (callgrind
        `--separate-callers`, realloc's inclusive cost by the function that
        grew the buffer, as a share of the start): the functions to
        pre-size.
      - **No collection in a row's window:** every row runs once at N and
        once at 2N before it is measured, and robigo-rt must collect 0
        times in both. A row whose work collects by design is marked
        `collects = true` (the jit rows), and `rt-bars` warns when such a
        row's counts differ from main's. An allocating row sizes the heap
        of both sides with `heap = { R_VSIZE = "..." }`. GNU R's counts
        are reported beside robigo-rt's, not enforced
        (`docs/ledger/g3/2026-11-23-row-collections.md`).
      - **No failing row:** the same runs refuse a row whose script exits
        non-zero or prints an R error (a line starting `Error`) on either
        side, by name, before anything is measured, `collects = true` or
        not.
      - **The binaries:** `rt-bars`, `idiom-vs-r.py` and `rss.py` name every
        binary they measure, in the report and the JSON: its sha256, GNU
        build ID and modification time, and the checkout's `git describe`
        (`perf.py`'s `binary_identity`). They warn when the binary is older
        than the last commit to the crates it is built from, or than an
        uncommitted edit to them. Then it is not a build of the checkout:
        `cargo build -p robigo-rt` builds only the library, and the
        robigo-rt binary comes from `-p robigo-rtapi`. A plain `cp` resets
        the mtime, so for a copy the sha256 and build ID are the record.
      - **One argv and one environment:** the measured process's argv and
        environment are copied into malloc'd memory at start, and their
        lengths move glibc's heap (d0-paste +210 instructions per
        iteration in some bands). So `rt-bars` runs every binary by one
        hard link, `<scratch>/measured/robigo-rt`, with each group's
        scripts in one `--work` directory, and the runs get
        `perf.MEASURED_ENV` and `--robigo-env` / `--gnur-env` only, not the
        caller's environment (idiom-vs-r.py names in one stderr line the
        caller's ROBIGO_* and R_* variables they do not get). The two
        binaries' trees homes must be of equal length. Absolute counts
        still depend on that one argv: compare new and main from one run,
        not numbers from different scratch paths
        (`docs/ledger/g4/2026-12-09-perf-fixed-layout.md`).
    - It fails when a bar marked met in `benchmarks/rt/m1-bars.toml`
      breaks. The bars compare with GNU R as measured on the gating runner,
      and with today's robigo's committed numbers. The gate refuses to run
      when the rt pin moves, or when GNU R's numbers come from another CPU
      signature or another GNU R.
    - It also fails when a row is more than 0.5% slower than with main's
      binary of the merge's base (peak RSS: 2%). The job builds that binary
      too, on the same cache, and measures both on the same runner, since
      instruction counts differ between CPUs.
    - A bar not met yet (`met = false`: fib and the accepted paste
      regression) only blocks regressions, and the gate says when it is
      met.
    - A regression the lead accepted (`accepted`, the ledger record) also
      has a `ceiling`, a ratio to the bar's reference, and the gate fails
      above it: e7-paste holds at or below 2.0x today's robigo. The gate
      refuses a bars file whose acceptance is incomplete or inconsistent.
9. **progress** (main only): appends the commit's numbers (instruction
    counts of every benchmark, passing cases of every corpus and of the
    `tests/r` conformance scripts, the failing case ids of every corpus
    with at most a few hundred — the open gaps —, builtins implemented)
    as one line to `history.jsonl` on the orphan branch
    `progress-data`, then publishes the charts, badges and a page with
    every benchmark and corpus on GitHub Pages
    (https://sims1253.github.io/robigo/); the README embeds them. Nothing
    is committed to `main`, so the repository does not grow by an image
    per merge. `scripts/history.py sync` also records main runs the
    history lacks (a cancelled run, a failed push) from their artifacts,
    for as long as those exist; `scripts/history.py render HISTORY --out
    DIR` draws the site locally. The charts render one continuous series
    across the M7 flip (pre-flip points against GNU R 4.5.0, post-flip
    against GNU R 4.6.2); `scripts/history.py` still prints GNU R 4.5.0
    chart/page labels and counts builtins against `scripts/names-4.5.0.tsv`
    until the dashboard script is updated. Main always runs every job and
    still records everything it records today. Then it checks for slow perf
    creep (§ Performance) and opens or comments on a `perf-regression`
    issue; that never fails the run.
10. **Check:** the one check the `main` ruleset requires (with
    `agent-context`'s, below). `scripts/ci-check.py` passes when every job
    above passed or was skipped for a reason `select` gave, and fails on a
    failure, a cancel or any other skip (GitHub counts a skipped required
    check as passing), so it runs `always()`, in a cancelled run too. A
    pull request's runs share the concurrency group `ci-pr-<number>` with
    `cancel-in-progress`, so a new push cancels the older run at once (the
    cancelled run's `Check` fails); main's push runs share `ci-main`, which
    keeps the run in progress and at most one pending (the workflow's
    header says why). On a stacked pull request (base not `main`)
    only select, lint and rt (with rdb-data) run, and `Check` fails: a
    retarget starts no run. A new gating
    job goes into its `needs`; `scripts/test-ci-check.py` fails until it
    does.

Caches are saved by `main` only (rust-cache `save-if`,
`actions/cache/save`, `.github/actions/package-cache`); pull requests
restore them. A pull request's own entries are readable by that pull
request alone, and they had filled half of the 10 GB the repository gets,
evicting `main`'s.

Other workflows on pull requests: **agent-context** fails when `AGENTS.md`,
which every agent session reads in full, is over its cap of 10,240 bytes
(`CAP` in `agent-context.yml`); below the cap it may grow. **pr-delta** labels the pull request by
size (`size:XS` ... `size:XXL`, changed lines outside tests) and comments
its test delta: conformance scripts, ratchet markers per suite (removed
markers called out), Rust and Python tests (`scripts/pr-delta.py`).

**`aarch64` Linux coverage policy (#1329):** CI splits `aarch64` verification
into three tiers so pull requests stay fast while full 7-corpus parity is
enforced continuously on `main`:

1. **Per-PR and `main` gate (`ci.yml` `rt-aarch64`):** builds natively on
   `ubuntu-24.04-arm` (`debian:trixie`) with reference LAPACK 3.12.1
   (`-ffp-contract=off`, `scripts/lapack-build.sh`) and gates `robigo-numerics`,
   `robigo-heap`, and `robigo-rtcore` crate tests, the full byte-for-byte
   `rt_conformance` suite (`tests/rt` + ratcheted `tests/r`), `r-intro`, and a
   filtered FastR linear-algebra and builtins slice.
2. **Recurring nightly full 7-corpus sweep (`nightly.yml`
   `rt-aarch64-corpora`):** whenever `main` moves, runs all seven corpora
   (`gnur-tests`, `gnur-examples`, `gnur-demos`, `r-intro`, `cran-purer`,
   `capi`, `fastr`) in both the default JIT tier and `--tier vm` against the
   same `passing-rt/` ratchets on `ubuntu-24.04-arm` (`debian:trixie` +
   reference LAPACK 3.12.1), without blocking nightly tarball publication.
3. **On-demand full platform parity (`platforms.yml` `-f runner=ubuntu-24.04-arm -f suite=full`):**
   runs every `rt-ci.py` shard, workspace tests, and all seven corpora in both
   tiers on any branch before merging risky architecture-specific changes.

**`wasm32-wasip1` (WASI) Wasmtime lane (#1328):** `ci.yml`'s gating `rt-wasm32`
job builds and verifies the VM-only `wasm32-wasip1` target on every non-docs PR
and `main` push using pinned `wasmtime` `v51.0.2` and `wasi-sdk` `34.0`:

1. Runs `cargo clippy --target wasm32-wasip1 --no-default-features -- -D warnings`
   across all nine runtime crates (`robigo-heap`, `robigo-inputs`,
   `robigo-rtcore`, `robigo-rtbuiltins`, `robigo-rt`, `robigo-stdpkgs`,
   `robigo-session`, `robigo-rtapi`, `robigo-cli`) and verifies that neither
   `robigo-libr` nor `cranelift` enters the WASI dependency closure.
2. Runs Wasmtime unit tests across `robigo-heap`, `robigo-inputs`,
   `robigo-rtcore`, `robigo-stdpkgs`, `robigo-session`, `robigo-rtbuiltins`,
   and `robigo-rt`.
3. Builds VM-only `robigo.wasm`, precompiles `robigo.cwasm` with
   `wasmtime compile`, mounts the `build` job's prebuilt `R_HOME` database tree
   (`dist/rt-trees.tar`, `ROBIGO_RT_PREBUILT_TREE=1`), and runs:
   - Byte-for-byte conformance (`scripts/wasi-conformance.py` via
     `scripts/wasm-robigo.sh`) across all ratcheted `tests/rt/` and `tests/r/`
     scripts with explicit per-category accounting in
     `tests/wasi-conformance-skip.txt` for WASI-unsupported OS capabilities
     (never removing any `passing-rt/` ratchet marker).
   - Corpora ratchets under Wasmtime (`r-intro` and the FastR builtins slice).

**platforms** is the on-demand (and path-triggered PR) lane for macOS,
Windows, and full-suite Linux runs: `gh workflow run platforms.yml --ref BRANCH -f
runner=macos-15 -f packages="robigo-numerics robigo-syntax"` (its default
crates). On a Linux runner `-f suite=full` runs CI's
checks in one job, in CI's platform (Debian trixie, set up as
`.github/actions/setup` does): `scripts/rt-ci.py --keep-going` (every step
to its end), its debug-assertions and release-crate-tests shards, the
workspace's tests and the corpora in both tiers (`-f parts=...` picks
some). Its artifact `platform-report-<runner>` holds each part's log and
`scripts/platform-report.py`'s report: per step the conformance cases
passing, the failing cases ranked by how many steps they fail in, the
failing crate tests, and each failing case's diff in a file of its own.

Every job runs in a `debian:trixie` container on GitHub's `ubuntu-24.04`
runners. In `ci.yml` that container is the CI image,
`ghcr.io/sims1253/robigo-ci` (`.github/ci-image/Dockerfile`): `base`
(Debian's `r-base-core 4.5.0-3`, the historical oracle, and the harnesses'
tools) and `rust` (base and the pinned toolchain), plus the GNU R 4.6.2
oracle image (`oracle-4.6.2`, § Oracles) that rdb-data, builtin-diff-data,
perf and perf-rt run in, and `packages` (`tests/packages/suite.Dockerfile`
on that oracle, with `tests/packages/apt.txt`) that package-gate and
`packages.yml` run in. All of them share trixie's C library (GNU R uses glibc's
`sinpi` and friends when they exist, so builds on another glibc can differ
in the last bit). `scripts/ci-image.sh` tags
each by a hash of its inputs and `select` builds and pushes a missing tag,
so a pull request that changes an input tests its own image.
`.github/actions/setup` installs nothing inside it and stays the way the
other workflows set up a plain `debian:trixie`. Self-hosted runners were tried (#479) and removed: each
job needed its own Docker daemon, and `docker:dind` runs privileged, so a
job escaping it would be root on the host.
