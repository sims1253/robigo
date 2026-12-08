# Agent briefs

Ready-to-paste task prompts for agents working one track each
(`docs/workstreams.md`). Give an agent `_common.md` followed by one track
file, in its own git worktree checked out from `main`. Before starting a
track, check that nobody else is on it: open PRs (`gh pr list`) and
`docs/workstreams.md`.

The pre-G3 briefs (`perf-vm`, `conformance-*`) targeted the deleted
`robigo-runtime` and GNU R 4.5.0; they are gone with it (`git log` has
them).

| file | track | status when written (2026-12-08, `main` at `c4940e5be`) |
|---|---|---|
| `g3-polish.md` | `robigo-rt` correctness, hardening, C-boundary costs | free |
| `g4-packages.md` | CRAN packages from source, package-suite CI | free |
| `g5-portability.md` | `NumericPolicy` wiring, `aarch64`, `wasm32` | free |
| `g8-perf.md` | the optimizing tier, Spare Cores, vector kernels | free |

`g6-distribution` and `g7-repl-debug` have no brief yet; work from their
sections in `docs/workstreams.md`.
