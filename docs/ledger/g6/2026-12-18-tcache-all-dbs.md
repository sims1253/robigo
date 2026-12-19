# G6 #1211: a translation cache for every database, and for installed packages

Follows `2026-12-08-code-cache-measurements.md` (#377): there, the fresh
byte-code translations no `.rtc` covered were stats4's, parallel's and
splines' (the tree has their databases but no cache), every installed
package's (`R CMD INSTALL` wrote none), and byte code made at run time.
The design is C1's (`docs/ledger/g3/2026-11-22-c1-translation-cache.md`);
this changes where entries come from, not the format or the key.

## What changed

- **The tree's writer covers every package's code database.**
  `scripts/rt-home-db.sh` loads every package with an `R/<pkg>.rdb`
  (`rtc_pkgs`; a database the tree gains without a cache fails the build),
  and `compile::translate_for_cache` translates every closure of every
  tree namespace the session read, not only base's and the compiler's.
  Before, the other packages' files held only what the writer's own start
  happened to run (graphics.rtc 150 bytes, stats.rtc 1.7 KB).
- **Promise codes are written for the frame they are forced in.** With
  each closure body and function literal, the writer translates the
  promise codes its byte code makes (`MAKEPROM` constants, and theirs in
  turn) for the call's frame shape, the body code's own
  (`code::shape`). That is the shape a force translates them for
  (`bytecode_code`), so the key matches. A promise forced in another
  shape's frame (a method's) misses as before.
- **Installed packages.** `lazyLoadDBinsertValue` (R CMD INSTALL's
  lazy-load step, `tools:::makeLazyLoading`, so `install.packages()` too)
  reads each record it appends to a `<lib>/<pkg>/R/<pkg>.rdb` back with its
  key (offset, a checksum of the stored bytes, ordinals as a load numbers
  them), with `env::<n>` references read as the empty environment, and
  translates its closures as the tree's writer does. When the session ends
  well (`repl::exit`, status 0), each such database gets
  `<lib>/<pkg>/R/.<pkg>.rtc`. The hook is in the runtime, so GNU R's own
  install scripts (#1251) and robigo's front end both reach it.
  - **Where:** beside the database, so it moves with the package out of a
    staged install's `00LOCK-<pkg>/00new`. A dot file: `list.files()` and
    `dir()` show what GNU R's do.
  - **Trust, by the tree's rules:** the binary's build ID, then a stamp:
    the tree's `.rt-home-db` plus the checksum and length of the package's
    `.rdx`, which `makeLazyLoadDB` writes last. A package installed again,
    or under another tree, ignores the old file whole. Per entry, the
    record checksum and the keyed checksum as before. Whoever can write
    `.<pkg>.rtc` can write `<pkg>.rdb` beside it, which already runs code,
    so a forged entry grants nothing new (C1's argument).
  - A database with no byte code gets no file. `ROBIGO_TRANSLATION_CACHE=0`
    turns the writer off too, and the tree's writer never writes package
    files.
- **The verifier refuses an out-of-range operator code** in `Arith`,
  `Arith1` and `Relop` (`code.rs` `op_code_ok`, in both `check` and
  `ins_typed_ok`), which the VM's scalar paths decode with a panic on
  anything else. The translator never writes one. A forged entry did:
  `scripts/rt-tcache-mutate.py --rehash` on an installed package's cache,
  whose every entry a start runs (base's forged runs almost never reach a
  used entry).

## Measurements

Release binary (`scripts/build.sh`), callgrind (`~/.cache/rr-tools/bin/valgrind`),
`scripts/code-cache-census.py --no-suites` (perf.py's environment,
`R_DEFAULT_PACKAGES=utils,stats`), on this branch's binary, a 2-core VM.
The census has two new columns: `fresh` (`Comp::translate`) and `rtchit`
(`tcache::decode_resolve_body`); `transl` includes hits. glue 1.8.1 was
installed with this binary (`robigo CMD INSTALL`, byte-compiled) from the
local CRAN source cache.

"Base and compiler only" is this binary with the other packages' `.rtc`
files and `.glue.rtc` moved away: main's coverage, less the thin files of
main's writer start. Against the earlier ledger's main numbers (another
machine, glue 1.8.0) the falls are the same, to 0.

| workload | fresh, base and compiler only | fresh, every cache | instructions, base and compiler only | every cache |
|---|---:|---:|---:|---:|
| `-e 1` | 6.64M | 0 | 226.4M | 220.9M |
| `library(stats4)` | 33.58M | **0** (−100%) | 724.7M | 698.0M (−3.7%) |
| `library(glue)` | 12.13M | **0** (−100%) | 534.9M | 525.1M (−1.8%) |
| `library(splines)` | 6.64M | 0 | 240.7M | 235.4M |
| `library(parallel)` | 7.94M | 0 | 303.4M | 297.0M |

- The earlier ledger's main: stats4 28.58M fresh, glue 5.90M; both gates
  (−80%) hold against it too.
- **Without the promise codes** (the first build of this branch), stats4
  left 0.79M fresh and glue 1.42M, 1.31M of glue's in promise codes: glue
  would have fallen 76% from main's 5.90M, short of the gate.
- `ROBIGO_TRANSLATION_CACHE_STATS=1`, `library(glue)` with every cache:
  hit 1,430, no stub 0, no entry 4. Under `ROBIGO_TRANSLATION_CACHE=verify`,
  43,878 hits verified, 0 differing.
- **The tree's cache:** 74,194 entries, 24 MB (was 2,048 useful entries,
  2.3 MB of base and compiler plus the thin rest). The tree build takes
  about 7 minutes here, the writer and verify steps included; its verify
  pass finds 0 differing. glue's `.glue.rtc`: 360 entries, 82 KB.
- **The rdb start** (`--vanilla -e 1`, `R_DEFAULT_PACKAGES=NULL`, JIT on):
  66.68M instructions with the cache, 81.65M with it off. Peak RSS 18,552
  KiB against 18,196 with it off (+2%, the files' pages, file-backed), minor
  faults 2,418 against 2,544 (medians of 7).

### Byte code made at run time (item 3): not built

The S4 benchmarks (`--filter s4-`), which the earlier ledger found
translating 42–53M fresh (4.9–7.4%), mostly methods' generics:

| program | instructions | fresh | `.rtc` hits |
|---|---:|---:|---:|
| s4-generic | 821.2M | 3.37M (0.41%) | 10.12M |
| s4-new | 731.7M | 3.29M (0.45%) | 8.00M |
| s4-portfolio | 678.4M | 4.48M (0.66%) | 11.40M |
| s4-slot-read | 555.4M | 3.28M (0.59%) | 8.00M |
| s4-slot-write | 592.9M | 3.28M (0.55%) | 8.00M |
| s4-valid | 719.7M | 3.29M (0.46%) | 8.00M |

Methods' generics now come from `methods.rtc`. A content-keyed cache for
the rest would save at most 0.4–0.7% a run, less its hashing and a hit's
materialization (here about 40% of a fresh translation's cost per entry), so
it is not built.

## Checks

- `scripts/rt-tcache-mutate.py` takes `--pkg stats4` (under a start that
  uses it) and `--pkg installed` (a small package installed into a scratch
  library with the binary). rt-ci's `modes` shard runs both, 150 damaged
  starts each. Locally, 30 each: all the same output. `--rehash`, 30 each:
  one panic (installed, seed 2: `not an ARITHOP_TYPE`) before the
  operator-code check; after it, seeds 2–5 on both: crashed 0, hang 0,
  other output 0 (stats4 R error 0–3, installed 0–1, from forged entries
  whose checksums `--rehash` recomputes).
- `crates/robigo-rtapi/tests/boot_db.rs`:
  `an_installed_package_s_database_gets_its_translation_cache` writes a
  database with `tools:::makeLazyLoadDB`, checks the dot file, and loads it
  with the cache, verified (0 differing), and without it (same output, at
  least 4 fewer hits).
- `cargo clippy -p robigo-rt --all-targets -- -D warnings`: clean.
