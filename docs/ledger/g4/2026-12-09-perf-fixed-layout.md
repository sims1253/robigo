# 2026-12-09: rt-bars runs both binaries with one argv and one environment

Track C (`g4-packages`, #1190). Branch `fix/g4-perf-fixed-layout`, on
`main` at 903793cb3 (the measurements below ran on 811f56721; main has
touched none of this branch's files since).

## Why

`perf.py rt-bars` measured one binary at two medians for d0-paste. R2 made
4 whole local rt-bars runs (binary dt-robigo-rt, release, data.table
stack); 2 of them moved only the binary measured as "new", to a d0-paste
median of 11,489.6 (range max 11,592.8, +0.82%, over the gate's limit)
and 11,815.8 (range max 11,928.6, +3.69%). The other binary stayed at
11,395.6. In 20 runs of the same binary outside rt-bars, every shift
stayed within 0.4 instructions. In R2's two runs the binaries were passed
by paths of different lengths (12 against 18 and 12 against 19
characters as given, made absolute by idiom-vs-r.py).

## What it is

The measured run's argv holds the binary's path and the row's script
(`idiom-vs-r.py` writes it under `mkdtemp(prefix="idiom-")`, which follows
$TMPDIR), and robigo-rt also exports its own path at start
(`std::env::current_exe()` into ROBIGO_RT_BIN and ROBIGO,
crates/robigo-rtapi/src/cli.rs). Strings of those lengths are copied into
malloc'd memory at start, and where glibc's heap lies then decides whether
a malloc/free pair that `paste()` makes every call takes the tcache fast
path. The heap shifts (`ADDRESS_SHIFTS`, k R strings before the row) move
robigo's own heap, not malloc's, so they do not sample this.

d0-paste of dt-robigo-rt (sha256 182c933ccf967e52), one trees home, the
script under a 19-character /tmp/idiom-XXXXXXXX, by hard links of the
binary at each path length (shifts 0 / 300 / 1000 / 3000 / 5000):

| binary's path length | per-shift instructions per iteration | median |
|---|---|---:|
| 53..121, 129..137 | 11,382.7 / 11,385.7 / 11,395.6 / 11,508.4 / 11,489.6 | 11,395.6 |
| 122..128 | 11,592.7 / 11,595.7 / 11,605.6 / 11,718.4 / 11,699.6 | 11,605.6 |
| 138..140 | 11,382.7 / 11,595.7 / 11,605.6 / 11,718.4 / 11,699.6 | 11,605.6 |

So two bands of path lengths cost +210: 122..128 (7 lengths) and one from
138 (the sweep ended at 140), none in 53..121. A band's edge depends on the
shift. R2's first excursion is shift 0 alone in the band:
{11,592.7, 11,385.7, 11,395.6, 11,508.4, 11,489.6} has median 11,489.6 and
maximum 11,592.7. The second, 11,815.8 with maximum 11,928.6, is two +210
steps over 11,395.6 / 11,508.4. The script's directory moves the band too:
with the script in a longer directory, both 121 and 122 measured 11,382.8.
At path length 58, far from either band's edge, the environment's size did
not move it: 97 runs with one variable of 0..64 and 128..4096 bytes all
read the baseline. Nearer an edge it does (Verification, below).

Where the 210 go (callgrind, d0-paste shift 0, path 122 minus path 121, per
iteration): glibc's allocator only. Self: free +79, malloc +10, two
unnamed glibc functions +103 (called from malloc) and +18. Inclusive: all
under `robigo_rtbuiltins::paste::do_paste::<0>`. The runtime side (that
per-call temporary off malloc) is queued to track P; the report with the
binaries, commands and profiles is in
`~/.cache/robigo-research/g4-c/paste/REPORT-paste-210.md`.

Not the cause: whole rt-bars runs themselves (6 more on one slot, dt and
the rcppstack binary each measured first three times: 0 of 12 moved),
load (from 7.7 to 15.3 during them), and a stale tree (every rt-bars run
builds each binary's trees afresh, stamped with the binary's sha256, and
the translation cache is written by the same binary).

## The change

- `perf.rt_instr` runs every binary by one path: `measured_binary()` hard
  links it (a copy across file systems) at `<scratch>/measured/robigo-rt`,
  replacing the one before. Never a symbolic link: robigo-rt exports
  `current_exe()`, which for a symbolic link is the target's path. The
  bytes are the binary's, so its sha256 (the trees' stamp) and its build ID
  (the translation cache's key, read from /proc/self/exe) are unchanged.
- Each group of rows gets `--work <scratch>/work/<i>` for its scripts, the
  same string for both binaries (the grouping depends on the rows and
  --jobs only). `idiom-vs-r.py --work DIR` is new: the run makes the
  directory (one that exists is refused, so no two runs share one) and
  removes it at the end, as mkdtemp's was; with --keep it is refused.
- The measured runs' environment is `perf.MEASURED_ENV` (PATH, HOME, the
  locale, language, time zone, no user Renviron or profile,
  R_DEFAULT_PACKAGES) and the run's own variables, nothing of the caller's;
  idiom-vs-r.py records it in its JSON (`meta.measured_env`, with
  `meta.work`). GNU R's LD_LIBRARY_PATH is its own lib only. The
  uncounted runs of a row (the collections check, --allocs) get the same
  environment, so a caller's ROBIGO_* variable reaches none of them; a
  setting goes by --robigo-env. The caller's ROBIGO_* and R_* variables
  the runs will not get (other than the ones the tool reads itself) are
  named in one stderr line, so a ROBIGO_JIT=0 in the shell is not
  silently ignored; a note, not an error. valgrind is found on the
  caller's PATH first (by its absolute path, or a refusal naming
  VALGRIND), since the measured runs' PATH is the system's.
- Each binary's trees home is in its runs' environment
  (ROBIGO_RT_CHECKOUT): rt-bars refuses homes of different lengths. They
  are equal in length, not in bytes (two `new_home()` names).
- Estimated cycles' pinned cache model goes by `--cache-model pinned`, not
  by VALGRIND_OPTS in the environment.

So the measured process of each row gets this argv in rt-bars, for either
binary: `<scratch>/measured/robigo-rt <scratch>/work/<i>/idiom-<k>.R`,
under valgrind, with MEASURED_ENV and its --robigo-env. The scratch
directory is rt-bars' own (`scratch_dir("rt-bars-")`), one per invocation.

This does not remove the allocator dependence: the absolute counts still
depend on the one argv every binary now gets, and a different scratch
path (another machine, CI against local) can put both binaries in the
band. Nor does one argv give two binaries one layout: a change that adds
or removes an allocation at start, or changes one's size, can put new and
main on opposite sides of a band, a +210 step on d0-paste (+1.8%) with no
regression in the row. Only the runtime change (the per-call temporary
off malloc, queued to P) removes that. New against main is compared
under the same argv; numbers from different scratch paths are not
comparable to the instruction.

`rt-startup.py` is unchanged: its starts already run with a fixed
environment (`clean_env()`) and average over 15 layouts (home lengths
with malloc's top_pad, docs/ledger/g3/2026-11-23-startup-layout.md).
`rss.py` measures memory, not instructions.

## CI's exposure

CI passes `dist/robigo-rt` and `dist/robigo-rt-main`, which idiom-vs-r.py
makes absolute: paths 5 characters apart, with the same script directory.
On #1214 (job 148062851500) and #1229 (job 148004932164) both binaries
landed in the same class (d0-paste 11,558.6 against 11,558.7, and
+0.00%; ranges equal). Whether 5 characters can split them depends on
where the band's edges fall in CI's environment; nothing showed it there,
and after this change both binaries get one path.

## Open: a median over argv layouts (for Max)

The heap shifts make the address-sensitive rows' counts a median over 5
layouts of robigo's heap. The same could be done for malloc's: measure
each such row under a few argv lengths (a padding argument of k bytes) and
take the median, so that the absolute numbers no longer depend on which
class the one fixed path lands in. Not built: it changes what the
absolute bars mean (their GNU R ratios, and the [gnur] numbers measured
the same way), which is Max's decision.

## Watch: listgrow's peak RSS against GNU R's cap (2026-12-10)

Over the 21 perf-rt jobs completed on 2026-12-09 (06:26-20:34Z, main pushes
and PRs), listgrow.R's peak RSS was 1.3-2.2% under GNU R's cap as CI
measures it (54,052-54,168 KiB in perf-rt's image; robigo-rt 52,988-53,468).
Main's binary grew it by 348 KiB (+0.65%) in 13 hours, from f1fec010b
(53,120) to dbac2d4bc (53,468). Within one commit CI's reading moves about
4 KiB. The owner is whoever's PR next moves it past 1% under the cap.
Local runs on the host read 1.2-2% above CI's numbers and were judged
against m1-bars.toml's cap instead; they are not CI's verdict. Since
perf/g4-local-rss-bars (2026-12-10), an `rt-bars` run without `--gnur`
prints the caps as not comparable on this host and judges peak RSS
against main's binary only.

## Verification

The proof: one binary (dt-robigo-rt) by hard links of 121 and 122
characters, `perf.rt_instr(link, ["d0-paste", "d0-paste0"], 2, ...)` with
one trees home, through main's scripts (811f56721) and this branch's, in
one local slot (`~/.cache/robigo-research/g4-c/paste/verify-fix.py`):

| scripts | path | d0-paste median | its shift range | d0-paste0 median | its shift range |
|---|---:|---:|---|---:|---|
| main | 121 | 11,606.1 | 11,382.9–11,718.5 | 10,654.9 | 10,432.2–10,769.7 |
| main | 122 | 11,606.1 | 11,592.9–11,718.5 | 10,654.9 | 10,642.2–10,769.7 |
| this branch | 121 | 11,395.9 | 11,383.0–11,508.4 | 10,444.8 | 10,432.2–10,559.7 |
| this branch | 122 | 11,395.9 | 11,383.0–11,508.4 | 10,444.8 | 10,432.2–10,559.7 |

With main's scripts the two paths differ by 210 at shift 0. Their medians
happen to agree in this run, both in the band: here the slot wrapper's
environment reached the measured run too, which put the 121 path in the
band (the sweep, from a plain shell, had it outside). So it is the argv
and environment together that place a run, not one length. With this
branch's, every count is the same for both paths: the measured run's
argv and environment no longer hold them.

Script suites: `scripts/test-perf-rt-bars.py` (92 tests, 9 new in
`FixedLayout`, one in `EveryRunNamesItsBoot`), `scripts/test-rt-startup.py`.
Each of these mutations fails `test-perf-rt-bars.py`: rt_instr passing the
binary itself, no `--work`, a symbolic link in measured_binary, VALGRIND_OPTS
in the environment again, `refs()` over os.environ, the collections and
--allocs runs over os.environ (each of the three), GNU R's LD_LIBRARY_PATH
from the caller, `--work` taking a directory that exists, `--work`
ignored, `--work` with `--keep` allowed, a bare valgrind name passed on,
the boot hint read from os.environ, `meta.measured_env` dropped, HOME from
the caller, homes of different lengths allowed, valgrind not looked up
on the caller's PATH, a relative valgrind path passed on, a failing row
not naming its binary, the stderr note naming variables given by
--robigo-env / --gnur-env, naming ones equal to what the runs get, or not
printed, and a symbolic link linked itself (no realpath:
the test checks the path given to os.link, since on Python 3.14 os.link
follows the link anyway; the measured binary is then a symbolic link
under Python 3.13, CI's, run in
ghcr.io/sims1253/robigo-ci:base-af47f92e26d65fe9).
GNU R still runs with MEASURED_ENV
(idiom-vs-r.py --no-robigo on `plain`, the host's R).
