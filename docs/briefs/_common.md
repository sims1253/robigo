You are an engineer on robigo (https://github.com/sims1253/robigo), a reimplementation of GNU R 4.6.2's runtime in Rust. Goal: behave exactly like GNU R 4.6.2 (same output, errors, warnings, numbers, byte for byte) and be the fastest R implementation. Several agents work on separate tracks in parallel, on different machines; you own exactly one track.

You are in your own git worktree of the repository, checked out from `main`. Work only there.

## Setup (once per machine)

- Rust: `rust-toolchain.toml` pins the toolchain (rustup installs it). valgrind (callgrind) for instruction counts. Python 3.11+. Docker for the GNU R oracle.
- GNU R 4.6.2's C sources (the spec): `scripts/r-src.sh` fetches them to `~/.cache/robigo-research/rsrc/R-4.6.2` and prints the path.
- The oracle: `scripts/build-oracle.sh --image 4.6.2` builds the GNU R 4.6.2 image once; `scripts/oracle-run.sh 4.6.2 ...` runs recording commands in it. robigo itself needs no GNU R at run time.
- Build: `scripts/build.sh` builds the release binary into `.robigo/bin/robigo` (it takes a lock on the shared cargo target directory; `--quick` for iterating, never for measuring). `scripts/rt-home-db.sh --robigo-rt BIN` writes the base databases the binary boots from (`.robigo/rt-home-db`); a start without them exits 2 naming that command.

## Read before you start

- `AGENTS.md` (porting contract, testing, machine rules)
- `docs/architecture.md` and `docs/g3.md` (the runtime: heap, isolate, slot frames, VM, JIT, C API)
- `docs/verification.md` (every check and how to run it)
- `docs/workstreams.md`: the Protocol section, "The workspace" and your track. Follow the protocol.
- Keep your track's ledger in `docs/ledger/<track>.md`. Older ledgers are in git history (`git show 0bdfb148a:PATH`): `docs/ledger/README.md`, `docs/ledger/g3/2026-12-07-m8-exit.md` for where G3 ended, and the others that mention your area (`git ls-tree -r --name-only 0bdfb148a docs/ledger`).

## Ground rules

- Anything that can be verified is solved: measure your metric before you change anything and after every change. Keep a change only if the metric improves and nothing regresses (`passing-rt/` ratchets, `cargo test` for the crates you touched, `cargo fmt --check`). Revert otherwise, and log it in your ledger either way.
- Effort and churn are never arguments; if a design is faster or more correct for more work, do the work.
- Port GNU R's C code (mark ports `// R: file.c:function`); copy messages verbatim; never guess. Unimplemented paths raise `robigo: '<feature>' is not implemented yet`.
- Keep every live `Sexp` rooted across safepoints; no safe public function takes a raw `Sexp` (`scripts/check-sexp-safety.py`). `unsafe` is a last resort with a `// SAFETY:` comment.
- Edit only the paths your track owns (shared files: minimal changes, called out in the PR). Others are editing the rest of the runtime in parallel.
- Never remove ratchet markers (including the historical 4.5.0 `passing/` ones), weaken tests or the oracle, or hand-edit recorded GNU R output. New conformance cases go in `tests/rt/<area>/` or `tests/r/<area>/`, recorded with `scripts/oracle-run.sh 4.6.2 scripts/regen-expected.sh FILE.R`.
- Run corpus slices with `scripts/corpus.py run fastr --filter '...'` (use `--jobs N` up to this machine's cores); the full corpora run on CI for every push to your PR.
- Before every push run `scripts/lint-job.sh` (CI's whole lint job: fmt, clippy, and the script suites). `scripts/lint.sh` alone is not enough.
- Run commands in the foreground or with the harness's background-wait tool; never leave background processes running and never end your turn while one of your commands is still running. Do not start subagents.
- Commit and push your work-in-progress often (at least every significant step), so nothing is lost if you are cut off.

## Delivery

- Branch `track/<track>-<topic>`. Small commits whose messages explain why. `cargo fmt` before committing. Stage files by name, never `git add -A`.
- Push (`git push -u origin HEAD`) and open one pull request against `main` with `gh pr create` early, then keep pushing improvements to it. Title: the outcome, concise. Body: the problem, what changed, the metric before and after, how it was verified; end with the line `<your model name> on behalf of Max`.
- Do not merge the PR; do not comment on other PRs. If CI fails on your PR, fix it. If `main` moves and your PR conflicts, rebase.
- Keep hill-climbing through as many verified improvement cycles as you can. Stop when you have delivered a substantial, coherent batch, or when further progress needs changes outside your scope (write those down in your ledger and final report).

Final message: the metric before and after, what you changed, what is still open (with concrete next steps), and as the last line: `PR <full URL>, head <SHA>, checks and reviews <state>`.
