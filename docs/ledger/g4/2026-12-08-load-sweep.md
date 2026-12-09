# G4 S: the load sweep (#201)

Track S (`g4-packages`, #1190), branch `track/g4-suite-sweep`, base `main`
at a1652ca9b (#1203).

## Why

The package suite scores the selected packages' tests. A wider question,
"which fix unlocks the most CRAN packages", needs installs and loads only,
over many more packages, with each failure traced to the package that
causes it.

## What changed

- `package-suite.py lock-sweep` (run by hand when the list is refreshed;
  no CI job runs it) writes `tests/packages/sweep.tsv`. The list holds the
  250 CRAN packages with the most reverse hard dependencies (Depends,
  Imports, LinkingTo) at the suite's snapshot, plus their hard dependencies,
  each pinned by sha256, with the snapshot on a line of its own.
- lock-sweep builds the list with GNU R 4.6.2 in a library of its own. It
  leaves out what GNU R does not install and load, and anything that needs
  such a package through any hard dependency. The file says why for each one
  left out, so whatever fails in robigo is robigo's failure.
- `install --sweep` builds robigo's library of the list (`scripts/pkglib.py`),
  loads each installed package in a process of its own, and ranks the causes
  by the packages each blocks, transitively. It writes a JSON report.
- `packages.yml`'s `sweep` job runs it nightly on the binary the suite
  measures. It runs only once the chosen commit has `sweep.tsv`.
- Cause extraction: `configure: error:` is its own cause (with the next
  sentence when the error is a word or two, as rJava's "absent" is). make's
  "No rule to make target" is one cause across packages, at any recursion
  level.
- Fixes from #1203's review, landed here:
  - a download cut mid-body, or failing while the scheduler reads the
    DESCRIPTIONs, is a non-final `fetch:` outcome; it is not a traceback,
    and dependents derive from it;
  - the package cache saves only a library whose full build finished
    (`.pkglib/complete`), and a restored entry without that stamp is no hit;
  - `show` cites an install log only where one was written;
  - a test checks that each workflow's `--add-host` covers SERVERS;
  - `ratchet.py` validates the own group's active ratchet against
    `own-expected`.

## Measurements

The Colab VM `g4-s`, in CI's GNU R 4.6.2 oracle root (8 vCPUs, shared with
another track; `ROBIGO_PKG_JOBS=4`), robigo built at eee4893e6.

| step | result | time |
|---|---|---|
| lock-sweep (GNU R control build of the candidates) | 436 pinned; 5 left out | 56.0 min |
| install --sweep, fresh library, at 9dea045cf | 239 of 436 install and load | 11.8 min |
| fetching the 221 tarballs of the suite's tree, one at a time (workstation) | 189 MB | 104 s |

Left out because GNU R itself does not install them in the suite's image (a
missing system library): gsl (and copula through it), magick, rjags, rJava.

robigo's ranked causes (packages blocked, the packages that fail with that
cause themselves):

| blocks | cause | fails in |
|---:|---|---|
| 101 | undefined symbol: Rf_match | data.table, proxy, vctrs |
| 82 | crash: Segmentation fault (ERROR: loading failed) | Rcpp |
| 53 | compile error: R_ext/Print.h: No such file or directory | Matrix |
| 37 | error reading from connection | bigD, fontawesome, lubridate, wk |
| 13 | undefined symbol: GEfromDeviceWidth | systemfonts |
| 7 | undefined symbol: STRING_IS_SORTED | checkmate |
| 6 | undefined symbol: i1mach_ | mclust |
| 4 | make: No rule to make target '<file>.o', needed by '<pkg>.so' | deldir, tseries |
| 3 | This version of R is not set up to install source packages | pak |
| 3 | undefined symbol: R_atof | foreign |
| 3 | undefined symbol: R_tryEvalSilent | gert |
| 3 | undefined symbol: qsort3_ | lmom |
| 2 | undefined symbol: Rf_logspace_sub | truncnorm |
| 1 | undefined symbol: IS_SCALAR | nleqslv |

The causes went to their owners:
- Rf_match, Print.h, pak and the missing symbols to track A;
- Rcpp to R2;
- "error reading from connection" to R1;
- deldir and tseries: robigo's `etc/Makeconf`, which `scripts/rt-home.sh`
  writes, has GNU R's `.f.o` rule but not its `.f90.o` and `.f95.o` rules.

The sweep job's timeout follows rt-ci's rule from the fresh run plus the
cold tarballs: 13.6 min, a budget of 17, a timeout of 34. Recompute it from
the first nightly's time on a 4-vCPU runner.
