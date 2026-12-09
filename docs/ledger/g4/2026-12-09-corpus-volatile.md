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

- `after` and `expect` are regexes for whole normalized lines outside
  IGNORE_RDIFF blocks. A line is masked when it matches `expect` and the
  line before it matches `after`. Each side is masked on its own, with a
  token per declaration, so a line is masked only where both sides have
  the same declared shape. If either side's line has another shape (`NA`,
  an error, a different label before it), the two sides still differ
  there and the case fails on its own diff.
- Each side is compared as a tuple of typed lines: `("text", line)`,
  `("masked",)` for an index mask, and `("volatile", ks)` for the
  declarations ks that match the line (all of them). No output, however
  printed (`writeBin` can write NUL), passes for a masked line. A line
  that two declarations match in robigo's output differs from the
  recording's (which may have one per line). No line left equals one
  empty line, as with `rdiff_ignore`.
- The empty element after a final newline is not a line, so no
  declaration matches it.
- On each side, a declared line is never an index mask, so the
  declaration decides there and the other side's line must match it.
  Before this, an index mask accepted anything (`NA NA NA` for
  reg-examples2's timing).
- IGNORE_RDIFF blocks are dropped by each side's own markers before any
  mask, with `rdiff_ignore`'s rule. A mask on a marker cannot move a
  block.
- Two entries that match one line are an error (the second would mask
  nothing there).
- `count` (default 1): the recording must have exactly that many declared
  lines. reg-examples2 declares 2, so losing one of its two timings fails.
- Profiles cannot set `volatile`. A profile that replaced the corpus's
  declarations could otherwise record into the corpus's expected file
  without them.
- The line before is the anchor, not a line number. Between the 4.5.0
  and 4.6.2 recordings, the timing line of `reg-examples2` moved from
  line 2488 to 2441, and reg-examples1's clock lines from 402-409 to
  422-429. A number would have to be re-declared each time.
  r-strict-tst's line stayed at 43.
- `corpus.py run` and `show` (and `oracle-diff.py`) apply the declarations
  with the recorded masks.
- Stale entries: the run's control step fails when the recording does
  not bear an entry out. That covers a wrong count of lines, and a case
  that is not recorded or is unstable.
- `record` refuses to write when any sample of GNU R's new output lacks a
  declared line, when the declared lines sit at different lines in
  different samples, or when the recording it would write does not bear
  a declaration out (a case left out of it, for example). So a re-recording
  cannot drop the mask. Nothing is written, and the message names the
  case and the entry.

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

Not declared, reported to the foreman:

| case | what | 4.5.0 | 4.6.2 |
|---|---|---|---|
| gnur-tests/reg-examples1 | the date: about 25 lines unmasked in both recordings, which index masks cannot see (both runs ran on the same day); the lost mask is one of them | ` $ min   : int 47`; `[1] "2026-10-28"` after `Dates> (today <- Sys.Date())`; a 10-row `dt2df(Sys.Date() + 0:9)` table | ` $ min   : int 57`; `[1] "2026-11-13"`; `Timestamp: 2026-11-13 08:47:10 UTC`; `Built: R 4.6.2; ...; 2026-11-13 08:46:24 UTC; unix` |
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

## Accepted divergences

Declared lines that differ between GNU R and robigo-rt by design, not by
time or host:

- capi/errors, `R_Reprotect: only N protected item(s), can't reprotect
  index 7`: N is R_PPStackTop. GNU R counts the interpreter's own PROTECTs
  below the C function's (19 at this call); robigo-rt counts only what
  native code protected (0). No package can rely on it, so N is a class;
  the index is the caller's and is compared.

## Verification

- `python3 scripts/test_corpus.py`: 65 tests, 26 new in `VolatileTests`.
  The new tests cover:
  - masked on both sides; another shape on either side still differs,
    including raw `<masked>`, `\0masked` and `\0masked volatile 0`
    lines;
  - a recorded mask does not lift the shape check on either side, and
    two declarations must match the same line; two entries on one line
    are rejected;
  - a mask on an IGNORE_RDIFF marker does not move the block, and the
    comparison drops what `rdiff_ignore` drops (2,000 random marker
    sequences);
  - whole-line regexes, every occurrence, and lines in IGNORE_RDIFF
    blocks (and their END marker) left alone;
  - a chain of anchors, and a clock chain in `str()`'s shape (`sec 1e-05`,
    `60`, `59.9` pass; `sec 60.5`, a duplicated `hour`, `min 99` and
    `hour 24` differ);
  - the end of the output is not a line (in `run`, the control and
    `record`); a line two declarations match only in robigo's output
    differs; an IGNORE_RDIFF block to the end equals no output;
  - stdout or stderr; entry validation (count included); profiles cannot
    set `volatile`;
  - the run fails on a wrong count, an unstable case or an unrecorded
    case;
  - `record` keeps output with the line and refuses (with no write) when
    any sample lacks it, when it moves between samples, or when the case
    would leave the recording;
  - no declaration in corpora.toml fails against any recording.
- `python3 scripts/test-oracle-diff.py`: 2 tests pass.
- Mutations, each failing at least one test:
  - an index mask before a declared line on a side;
  - byte tokens instead of typed lines;
  - IGNORE_RDIFF blocks decided after masking;
  - no check for two entries on one line;
  - the first declaration winning on a line of robigo's output;
  - matching the empty element after a final newline;
  - no line left not equal to one empty line;
  - sec 60.x accepted;
  - the min range widened to 0-99, and no `1e-05` seconds;
  - checking the first sample only;
  - no check that declared lines stay put across samples;
  - no check of the final recording;
  - counting IGNORE_RDIFF lines;
  - `count` as "at least one";
  - profiles allowed to set `volatile`.

  (Earlier rounds also checked: one token for all declarations, not
  masking, not refusing, no stale check in `control`, `search` for
  `fullmatch`, and unstable records counted.)
- Every declaration holds in both the 4.5.0 and the 4.6.2 recordings. The
  hits are: r-strict-tst 43 (both); reg-examples2 2484/2488 and
  2437/2441.
- robigo-rt (release, main's runtime code), three sets of 10 runs per
  case (with rounds 1, 2 and 3's comparison). Each run is compared with
  4.6.2's recording with and without the declarations:

  | case | with | without |
  |---|---|---|
  | r-strict-tst | 30/30 pass | 27/30 pass, 3 fail on stdout (the flake) |
  | reg-examples2 | 30/30 pass | 30/30 fail |

  reg-examples2 failed only on its timing lines. robigo printed
  `      0       0       0 ` there, an all-zero timing that the first
  `expect` (decimals required) did not accept. A run of the first
  version found this. reg-examples2 is now a new pass. Its marker is left
  for a `run --update`, as no marker changes in this PR. reg-examples1
  fails on other lines.
- `scripts/corpus.py run gnur-tests --runtime rt --filter
  '^(r-strict-tst|reg-examples2|reg-examples1)$'`: 2/3 pass, 0
  regressions, control passed (three times).
- `scripts/lint-job.sh`: all 12 checks passed.
