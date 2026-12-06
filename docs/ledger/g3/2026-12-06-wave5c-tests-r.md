# Wave 5C-1: `tests/r/` conformance burn-down on `robigo-rt`

- **Date:** 2026-12-06
- **Branch:** `g3/m5-wave5c-tests-r`
- **Base:** `ab9846483` (`main`)

## Summary

Ratcheted **+53** non-debug `tests/r/` cases into `tests/r/passing-rt/` (`526 → 579` total markers; `tests/r/passing/ - tests/r/passing-rt/` reduced from `103 → 50`, of which `19` are out-of-scope debug/trace cases owned by PR #1145 — `13` under `tests/r/debug/` plus `6` outside it: `capi/tracemem-twins.R`, `jit/loop-inline-traced.R`, `lang/memory-trace-validation.R`, `lang/tailcall-debug.R`, `lang/trace.R`, and `s4/trace.R` — leaving `31` non-debug cases, down from `84`).

Five areas reached **100%** non-debug parity with `tests/r/passing/`:
- `basics` (non-trace: 45/45)
- `math` (32/32)
- `matrix` (3/3)
- `s4` (non-trace: 28/28)
- `vec` (45/45)

### Area-by-area before / after (non-debug `passing - passing-rt`)

| Area | Before missing | Newly ratcheted | After missing |
|---|---:|---:|---:|
| `basics` | 4 | 3 | 1 (PR #1145) |
| `capi` | 5 | 1 | 4 (old ABI) |
| `compiler` | 1 | 0 | 1 (PR #1145) |
| `env` | 5 | 2 | 3 |
| `graphics` | 1 | 0 | 1 |
| `io` | 12 | 6 | 6 |
| `jit` | 2 | 1 | 1 (PR #1145) |
| `lang` | 17 | 9 | 8 (3 PR #1145) |
| `math` | 5 | 5 | 0 |
| `matrix` | 1 | 1 | 0 |
| `packages` | 5 | 4 | 1 |
| `s4` | 10 | 10 | 0 |
| `strings` | 11 | 8 | 3 (1 PCRE2 ver) |
| `subset` | 1 | 0 | 1 (4.5→4.6 UB) |
| `vec` | 2 | 2 | 0 |
| `vectors` | 2 | 1 | 1 |
| **Total (non-debug)** | **84** | **53** | **31** |

## Remaining 31 non-debug cases (§14.3 accounting)

### 1. Blocked on PR #1145 (`debug` / `trace` / `tracemem`) — 6 cases

These cases are outside `tests/r/debug/` but invoke `.primTrace`, `.primUntrace`, `tracemem`, or `.Internal(traceOnOff())` (owned by PR #1145):

- `basics/builtin-arg-checks.R` (`.primUntrace(42)`, `.primTrace(list())`)
- `compiler/simple-internals-contexts.R` (`trace()` → `.Internal(traceOnOff())`)
- `jit/native-closures.R` (`trace(tr)`)
- `lang/complex-assign-inplace.R` (`tracemem(a$x)`)
- `lang/match-arg-fast.R` (`trace()` → `.primTrace(what)`)
- `lang/prim-argchecks.R` (`tracemem(y = 1)`)

### 2. Intentional 4.5.0 → 4.6.2, old-runtime ABI, or host library differences — 6 cases

- **`subset/pairlist-matrix-assign.R`** (GNU R 4.5.0 → 4.6.2 UB difference):
  Line 43 runs `` `[[<-`(pairlist(1), value = 3) `` (no subscripts). In GNU R `subassign.c`, this reads an uninitialized local `offset`. Under the 4.5.0 oracle it failed with an error (`is.character(...) == TRUE`), whereas under the 4.6.2 oracle it silently returns `pairlist(3)` (`is.character(...) == FALSE`):
  ```sh
  scripts/oracle-run.sh 4.6.2 Rscript -e 'print(`[[<-`(pairlist(1), value = 3))'
  # [[1]]
  # [1] 3
  ```
  `robigo-rt` intentionally rejects the missing subscript rather than reproducing uninitialized stack memory UB.

- **`capi/finalizer-key.R`, `capi/gctorture.R`, `capi/weak-keys-collections.R`, `capi/write-back-running.R`** (old single-global C ABI):
  All four compile inline C that hand-declares `extern SEXP R_NilValue;` instead of `#include <Rinternals.h>`. In `robigo-rtapi`'s multi-isolate C API (`crates/robigo-rtapi/include/Rinternals.h:14`), `R_NilValue` is `#define R_NilValue (robigo_cg->R_NilValue)` with no process-global symbol, so `dyn.load()` fails with `undefined symbol: R_NilValue`.

- **`strings/regex-errors.R`** (host `libpcre2-8` version difference):
  The GNU R 4.6.2 oracle links PCRE2 10.46, while `pcre2-sys` dynamically links the host's `libpcre2-8.so.0` (10.49), where `erroffset` for `*a` and `a)` differs by 1 byte (`at 'a'` vs `at '*a'`, `at ''` vs `at ')'`).

### 3. Remaining unimplemented `robigo-rt` features (follow-up wave) — 19 cases

- **Connection re-encoding & `parse(n = )` on non-file connections (5):**
  `io/gzfile-text-mode.R`, `io/open-bad-encoding.R`, `lang/parse-connection-encoding.R`, `lang/parse-connection-encoding-c-locale.R`, `lang/parse-connection-unread.R`.
- **Connection finalizer auto-close, text seek readahead, and `xzfile` edge warnings (4):**
  `io/conn-autoclose.R`, `io/seek-text-readahead.R`, `io/xzfile-read-exact.R`, `io/xzfile-read-warnings.R`.
- **Duplicate tags in `eval(expr, list(...))` frames (3):**
  `env/rm-exposes-function.R`, `env/rm-exposes-missing.R`, `env/rm-order.R`.
- **Parser `parseData` & `sys.calls()` srcrefs (2):**
  `lang/parse_data.R`, `lang/syscalls-srcref.R`.
- **ICU locale collation & non-UTF-8 PCRE patterns (2):**
  `strings/icu-collate.R`, `strings/regex-bytes-mode.R`.
- **Lazy compact sequence allocation order & negative subscript OOM (1):**
  `vectors/compact-seq-lazy.R`.
- **`.External2(C_edit)` (1):**
  `packages/utils-edit.R`.
- **Cairo graphics device module & `capabilities()` (1):**
  `graphics/cairo-devices.R`.
