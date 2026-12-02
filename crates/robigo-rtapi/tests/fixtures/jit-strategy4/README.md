# jit-strategy4

`version-recheck.R` with GNU R 4.6.2's output under `R_JIT_STRATEGY=4`
(`.Rout`, `.Rerr`, `.Rstatus`), for robigo-rtapi's `tests/jit_strategy.rs`,
which runs robigo-rt on it with `ROBIGO_RT_COMPILER=always` and
`R_JIT_STRATEGY=4` and compares the three. A conformance case cannot set a
variable before R starts, so this one is a crate test; the conformance
runner does not scan this directory. Its default-strategy twin is the
conformance case `tests/rt/jit/compile-version-recheck.R`.

Recorded from the checkout's root with the GNU R 4.6.2 oracle image, the
environment the conformance runner gives a case plus the strategy:

```sh
scripts/oracle-run.sh 4.6.2 sh -c 'cd crates/robigo-rtapi/tests/fixtures/jit-strategy4 && env R_JIT_STRATEGY=4 R_DEFAULT_PACKAGES=NULL LANGUAGE=en LC_ALL=C.UTF-8 TZ=UTC Rscript --vanilla version-recheck.R > version-recheck.Rout 2> version-recheck.Rerr; echo $? > version-recheck.Rstatus'
```

Record it again whenever `version-recheck.R` changes.
