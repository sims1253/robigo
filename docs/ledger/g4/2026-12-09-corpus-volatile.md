# 2026-12-09: declared volatile lines in the corpora (r-strict-tst)

Track C, G4 (#1190).

## Problem

`gnur-tests/r-strict-tst` is ratcheted and failed at random on robigo-rt
runs: line 43 prints `system.time(rhyper(...))[1]`, the CPU seconds of one
call. GNU R 4.5.0's recording (`expected.jsonl.gz`) masked the line,
because its two recording runs printed different values. GNU R 4.6.2's
(`R-4.6.2/expected.jsonl.gz`, the one robigo-rt runs compare with) has no
mask there: both runs printed `        0 `. robigo-rt printed `    0.001 `
on a slower run, and the case failed.

`record` masks a line only when its own runs disagree, so any line whose
value changes by construction can lose its mask in the next recording.

## Change

`tests/corpora/corpora.toml` declares such lines per case, under
`<corpus>.volatile`:

```toml
[gnur-tests.volatile]
r-strict-tst = [
    { after = 'user\.self ', expect = ' *[0-9]+(\.[0-9]+)? ', reason = "system.time(rhyper(...))[1]: CPU seconds" },
]
```

- `after` and `expect` are regexes for whole normalized lines. A line is
  masked when it matches `expect` and the line before it matches
  `after`. Each side is masked on its own, so a line is masked only where
  both sides have that shape. If either side's line has another shape
  (`NA`, an error, a different label before it), the two sides still
  differ there and the case fails on its own diff.
- The line before is the anchor, not a line number. Between the 4.5.0
  and 4.6.2 recordings, the timing line of `reg-examples2` moved from
  line 2488 to 2441, and the clock lines of `reg-examples1` moved from
  402-409 to 422-429. A number would have to be re-declared each time.
  r-strict-tst's line stayed at 43.
- `corpus.py run` and `show` (and `oracle-diff.py`) apply the declarations
  with the recorded masks. A declared line becomes `<masked>`, the token
  of a recorded mask, so a line masked by index on one side and by
  declaration on the other compares equal.
- Stale entries: the run's control step fails when an entry masks nothing
  in the recording (its line is not there, or the case is not recorded or
  is unstable).
- `record` refuses to write when GNU R's new output for a case no longer
  has a declared line, so a re-recording cannot drop the mask. Nothing is
  written, and the message names the case and the entry.

No ratchet marker changed.

## Audit: masks of 4.5.0 that 4.6.2 lacks

For every case in every corpus, each line that 4.5.0's recording masks
was aligned to 4.6.2's recording by text (`difflib` over the normalized
lines). Lines inside `IGNORE_RDIFF` blocks are not counted, because they
are never compared. A line counts as lost when its aligned line in 4.6.2
is not masked. A comparison by index (the first audit) reported 21
cases, but most of them were shifted lines that were still masked (fastr
tracemem, p-qbeta-strict-tst, reg-S4-examples, datetime3) or lines inside
IGNORE_RDIFF blocks (connections, normalizePath, tools/R).

Declared here, volatile by construction:

| case | lines | value | 4.5.0 | 4.6.2 |
|---|---|---|---|---|
| gnur-tests/r-strict-tst (ratcheted) | 1 | CPU seconds | `    0.001 ` | `        0 ` |
| gnur-tests/reg-examples2 | 2 | `system.time()` of optimize/optim | `  0.002   0.000   0.002 ` | `  0.003   0.000   0.003 ` (one of the two unmasked) |
| gnur-tests/reg-examples1 | 8 | `str(unclass(Sys.time()))`: sec … yday | ` $ min   : int 47` | ` $ min   : int 57` (sec masked, min … yday not) |

reg-examples1's mday, wday and yday differ on any day other than the
recording's. The recording cannot see that, because both of its runs ran
on the same day.

Not declared, reported to the foreman:

| case | what | 4.5.0 | 4.6.2 |
|---|---|---|---|
| gnur-tests/reg-tests-1c | 49 kmeans `QTRAN()` trace lines | ` QTRAN(): istep=20, icoun=6, NCP[1:3]= 34 34 -1` | ` QTRAN(): istep=20, icoun=6, NCP[1:3]= 34 -1 34` |
| gnur-tests/reg-tests-1d | 14 (12 timings, 1 address, 1 proc.time) | `  1.642   0.793   2.739 ` | no such line: 4.6.2's recording stops at line 473, status 1, `Error: length(print(uw <- unique(warnings()))) == 2 is not TRUE` |
| gnur-tests/reg-large | 2 timings | ` 12.362   0.149  12.897 ` | unstable (timeout), not scored |
| gnur-examples/base/Sys.info | 17 (kernel, container nodename, padding) | `"7.3.0-4-cachyos"`, `"0b27ab50b565"` | `"6.18.58.1-microsoft-standard-WSL2"`, `"c971662f91ec"` |
| gnur-examples/parallel/detectCores | 2 | `[1] 12` | `[1] 24` |
| gnur-examples/base/Sys.which | 1 (installed tools) | `""` ×4 | the same text |
| gnur-examples/base/find.package (ratcheted) | 1 (MASS installed or not) | `character(0)` | the same text |

The last four depend on the host. 4.5.0's masks for them came from
`record --mask-against-previous`, and the 4.6.2 recording was made
without that flag.

## Verification

- `python3 scripts/test_corpus.py`: 51 tests, 12 new in `VolatileTests`.
  The new tests cover: masked on both sides; another shape on either side
  still differs; whole-line regexes and every occurrence; a chain of
  anchors; stdout or stderr; entry validation; a stale entry fails the
  run (missing line, unstable case, unrecorded case); `record` keeps
  output with the line and refuses output without it (nothing written);
  and no declaration in corpora.toml is stale against any recording.
- Mutations: not masking, not refusing in `record`, no stale check in
  `control`, `search` for `fullmatch`, and unstable records counted as
  masking, and a token other than `<masked>` for declared lines. Each
  fails at least one test.
- No declaration is stale against the 4.5.0 or the 4.6.2 recordings. The
  hits are: r-strict-tst 43 (4.5.0 and 4.6.2); reg-examples2 2484/2488
  and 2437/2441; reg-examples1 402-409 and 422-429.
- robigo-rt (release, main's runtime code), 10 runs per case. Each run
  is compared with 4.6.2's recording with and without the declarations:

  | case | with | without |
  |---|---|---|
  | r-strict-tst | 10/10 pass | 10/10 pass (robigo printed `0` here, as GNU R did) |
  | reg-examples2 | 10/10 pass | 10/10 fail |

  reg-examples2 failed only on its timing lines. robigo printed
  `      0       0       0 ` there, an all-zero timing that the first
  `expect` (decimals required) did not accept. The run with the fix found
  this. reg-examples2 is now a new pass. Its marker is left for a
  `run --update`, as no marker changes in this PR. reg-examples1 still
  fails on other lines.
- `scripts/corpus.py run gnur-tests --runtime rt --filter
  '^(r-strict-tst|reg-examples2|reg-examples1)$'`: 2/3 pass, 0
  regressions, control passed (no stale declaration).
