# 2026-12-08: `libR.so` and GNU R's embedding API (G6 track B, #285 item 3)

- why: `reticulate`, `rpy2` and other hosts load `libR.so` and call
  `Rf_initEmbeddedR`. Before this change robigo had no `libR.so`: the C
  API lived only in the executable (docs/distribution.md, What remains 3).
- what:
  - `crates/robigo-libr`: GNU R's embedding API. It ports
    `unix/Rembedded.c`, `unix/system.c` (`Rf_initialize_R`), `main.c`
    (`setup_Rmainloop`, `R_dot_Last`), `startup.c` (`R_DefParams`,
    `R_SetParams`), and `sys-std.c` (the console defaults and
    `R_ext/eventloop.h`'s input handlers). It also has the `Rinterface.h`
    globals and callbacks.
  - `R_getEmbeddingDllInfo` and `R_getDllInfo` are in `rdynload.rs`;
    `Rf_elt` and `Rf_lastElt` are in `api.c`.
  - The crate is a staticlib. `scripts/libr.sh` links it into `libR.so`
    with rustc's rust-lld (GNU ld rejects the version script's
    local-before-global order). The link uses the same
    `rtapi-exports.ver` and `rtapi-cold-text.ld` as the executable and
    leaves out the `test_routines` objects.
  - One start module: `robigo_rtapi::boot::begin(Setup)` is what
    `run_main`, the in-process test sessions and `setup_Rmainloop` call.
    The thread that called `Rf_initialize_R` keeps the isolate in host
    mode (`OwnedIsolate::enter_host`).
  - The executable links with `-Wl,-soname,libR.so`. A package built with
    `-lR` (`DT_NEEDED libR.so`) loads in the executable with no second
    runtime: glibc takes the main program for `libR.so`. libR.so has
    static TLS (`STATIC_TLS`, 0xd8 bytes, as the executable has), so it
    loads with `dlopen`, `RTLD_LOCAL` included.
- proof (VM: Colab, 8 cores, Debian trixie chroot, Rust 1.100.0):
  `cargo test --profile quick -p robigo-cli --test embedding` passes all
  3 tests (248 s):
  - GNU R 4.6.2's `tests/Embedding` programs (Rtest, RNamedCall,
    RParseEval, Rpackage, Rerror, Rplot, Rpostscript, tryEval) and our
    `evalargs` and `dlopen` hosts. They match GNU R 4.6.2's stdout,
    stderr and status byte for byte. `tests/embedding/record.sh` recorded
    GNU R's output in the oracle image (`--enable-R-shlib`). As a
    negative control, a corrupted `Rtest.out` makes the test fail.
  - A package linked with `-lR`, installed with `robigo CMD INSTALL`,
    loads in the executable with no `libR.so` mapped.
  - init → eval → R error → C error → end → exit under valgrind memcheck
    gives 0 errors.
- rpy2 3.6.9 (rpy2-rinterface 3.6.7, cffi 2.1.1, Python 3.13) against
  the release `libR.so`:
  - ABI mode passes: `ro.r('1+1')` → `2.0`; a pandas data frame goes to
    R, `summary()` runs, a column is added and it comes back;
    `stop("boom from R")` raises `RRuntimeError`; `R.version.string` is
    `R version 4.6.2 (2026-10-29)`.
  - API mode compiles and links `-lR`, and the same checks pass. It
    needed `R_DefParams`, `R_SetParams`, `R_set_command_line_arguments`,
    the event loop, `R_GlobalContext` (`NULL`: robigo has no `RCNTXT`)
    and `Rf_elt`.
  - The run used a tree with a hand-patched `bin/R` (`RHOME`, `CMD
    config --ldflags/--cppflags`), on the VM only. rpy2 builds API mode
    with `-Wl,-rpath,$R_HOME/`, not `$R_HOME/lib`, so the run set
    `LD_LIBRARY_PATH=$R_HOME/lib`.
- shape (M8 §2 columns; release; same VM). `main` is a1652ca9b.

  | | robigo `main` | robigo branch | `libR.so` branch | GNU R 4.6.2 `libR.so` |
  |---|---|---|---|---|
  | size | 98,032,728 | 98,069,200 | 99,758,888 | 13,806,608 |
  | stripped | 20,427,536 | 20,434,144 | 20,159,184 | 3,664,792 |
  | exports | 1,293 | 1,297 | 1,420 | 1,255 |
  | `.dynsym` | 0x9348 | 0x93a8 | 0x9f90 | 0x9eb8 |
  | `.gnu.hash` | 0x2150 | 0x2164 | 0x2bcc | 0x27c8 |
  | `.dynstr` | 0x6c47 | 0x6c84 | 0x7479 | 0x586e |
  | `.rela.dyn` | 0x1908 | 0x1908 | 0x2328 | 0x52ec0 |
  | `.relr.dyn` | 0x2390 | 0x2390 | 0x2458 | — |
  | `.text` | 0x60949c | 0x60aa5c | 0x5d167c | 0x2458ea |
  | `.text.cold` | 0x9eee4e | 0x9eee7e | 0x9d140e | — |
  | PT_TLS memsz | 0xd8 | 0xd8 | 0xd8 | none |

  - The executable's table is unchanged except where expected:
    - 4 new exports: `R_getDllInfo`, `R_getEmbeddingDllInfo`, `Rf_elt`
      and `Rf_lastElt`. `diff` of `nm -D` shows only these.
    - `SONAME` adds 8 bytes of `.dynstr`.
    - `.text` grows by 5,568 bytes: the start refactor and the new
      entries.
    - `.rela.dyn` and `.relr.dyn` are the same.
    - Flags stay `BIND_NOW`, `PIE`.
  - `libR.so` has 123 more exports than the executable: the
    embedding API and `Rinterface.h`'s data. Its `.rela.dyn` is 0x2328,
    against GNU R's 0x52ec0 (37× smaller).
- startup (callgrind, instructions, same VM and tree; two runs each,
  within 0.01%): the executable runs `robigo --silent --no-save -e 1`.
  The host is `evalargs 1`: init, then `R_ParseVector`, `R_tryEval`,
  `PrintValue`, then `Rf_endEmbeddedR`.

  | `R_DEFAULT_PACKAGES` | executable | embedded | Δ |
  |---|---|---|---|
  | `NULL` | 81,067,043 | 83,326,368 | +2.8% |
  | default | 610,063,590 | 623,445,065 | +2.2% |

  `ld.so` adds about 57 k instructions for the larger relocation and
  symbol set. The rest is work inside the library: `check_c_stack_extra`
  +269 k (the host thread's stack bounds), `memchr` +217 k (Renviron),
  and compilation and parsing of the host's call. There is no
  code-generation cost: the same functions cost the same in both.
- kept: `libR.so` from a staticlib and a link script, not a `cdylib`.
  The executable's build is unchanged (no added GOT indirection for the
  runtime), and it keeps its M8 numbers.
- review fixes (2026-12-09):
  - The application's `R_CStackStart` and `R_CStackLimit` reach `begin`
    (`Setup::c_stack`) and apply before base, the profiles and `.First`
    run, as `setup_Rmainloop` does. Before, they applied after the start.
  - `interactive()` reads the application's `R_Interactive` at each use
    (`sysutils::bind_interactive`). Before, a write after
    `setup_Rmainloop` did nothing.
  - `robigo_rtcore::FrontEnd`: the application's callbacks, called where
    GNU R calls them. `R_ShowMessage` goes through `ptr_R_ShowMessage`.
    Reset, flush and clearerr run on an error's jump to the top level, and
    flush also runs in `flush.console()`. `R_Busy` runs in the console
    loop and `browser()`. `R_ProcessEvents` runs at every user-interrupt
    poll and in `process.events()`, through a flag bit, so the
    executable's polls stay on the fast path. `R_CleanUp` runs in
    `quit()`, a halted start and the main loop's end. `R_ReadConsole`
    goes through the application's reader. robigo's own console reads
    refuse an application reader, and so do `file.show()` with a
    `ptr_R_ShowFiles` and `edit()` with a `ptr_R_EditFile`. The
    executable installs none, and its exports are unchanged: `nm -D`
    against a1652ca9b still shows only the 4 new symbols.
  - `dlopen.c` sets `R_CStackLimit = (uintptr_t)-1` and writes a
    `.Rprofile` that prints `Cstack_info()`. It flips `R_Interactive` and
    installs marking callbacks. Before the fix, robigo printed a C stack
    size of 7961395 (GNU R prints `NA`). `interactive()` stayed `TRUE`
    after a write of 0. `R_ShowMessage` went to stderr. No
    reset/flush/clearerr or ProcessEvents callback ran. After the fix
    the case matches GNU R 4.6.2 (re-recorded with `record.sh`).
  - Each case has a deadline: 120 s, or 600 s under valgrind. Past it,
    the case's process group is killed and reaped, and the test fails
    with its output. A temporary `Sys.sleep(3600)` case was killed at
    120 s and reported.
  - Cost (Colab, 8 cores): 219 s on a fresh target directory. Nearly
    all of it is the fixture: the binary's database tree, `libR.so`'s
    link and `CMD INSTALL`. With the fixture built, the cases and the
    valgrind run take 14 s. The fixture's tree is shared with the other
    tests that spawn the binary, so splitting the test would not make
    it cheaper.
- not done (follow-ups):
  - `R_ReplDLLinit` and `R_ReplDLLdo1`, and a program's own
    `ptr_R_ReadConsole` in `run_Rmainloop` and robigo's console reads.
    These need the console loop to run one statement at a time.
  - robigo's internal fatal errors do not go through `ptr_R_Suicide`.
    `ptr_R_ShowFiles` and `ptr_R_EditFile` are refused, not called.
  - `R_SetParams` with sizes other than the defaults.
  - The byte-code cache keys on `/proc/self/exe` and always misses in a
    host.
  - Staging `libR.so` in the tarball, and `Makeconf`'s `LIBR` and the
    `bin/R` wrapper, which are owned by `scripts/rt-home.sh`.

## 2026-12-18: rebased onto main after G4 (#1289, #1291)

- what:
  - Front-end callbacks are bounded `Host` transitions (#1289's
    `Cx::transition_host`), not `call_out`, which is now a `Leaf`
    transition with no C segment: a callback that called back into R
    aborted in `enter_export`. `FrontEnd`'s callbacks are `HostFn`s,
    `embed.c`'s dispatchers themselves (one data word in, one out), so no
    Rust frame lies between the trampoline and the application's code. An
    R error a callback raises lands at the call and is the evaluator's
    `Err` (`Cx::process_events`, `r_flush_console`, `r_busy`,
    `reset_console`, `front_end_clean_up` and `front_end_show_message`
    return `RResult`); `R_ReadConsole` reaches the application's reader the
    same way. The C entry points (`R_ProcessEvents`, `R_FlushConsole`,
    `R_Busy`, `R_ClearerrConsole`) still call the dispatcher directly: C
    calling C, with no capability held.
  - Where a host-driven session's top level lives: `enter_host` puts the
    isolate in `NativeTransition::Host` mode at the application's boundary
    (`Cx::native_transition` reports it). Each export the application
    calls runs as its own top level; an exit lands on a record the
    application made through the API (`R_tryEval`, `R_ToplevelExec`,
    `R_UnwindProtect`) or, with none, aborts (unchanged: #1246's item).
    `enter_host` now checks its invariants before changing anything, and
    `leave_host` checks that the token is this isolate's.
  - The C stack words are #1291's: `embed.c` no longer defines
    `R_CStackLimit`/`R_CStackStart` (two strong definitions would not
    link). `Rf_initialize_R` writes the process words while no isolate
    holds them, `setup_Rmainloop` reads the application's values before
    `begin` makes the isolate (which takes the words over), and
    `Cx::set_cstack_limit`/`set_cstack_start` write through the holder's
    word, so the application reads the adjusted limit with no write-back.
  - Interrupts: `boot::Setup::process_runtime` claims
    `ProcessRuntime` in `begin` for the executable and `libR.so` (not the
    in-process tests), so `embed.c`'s `R_SelectEx`/`R_checkActivity` read
    and write the session's `R_interrupts_pending`/`R_interrupts_suspended`.
  - Weak stubs: a hit with `ROBIGO_LIBR_STUB_ABORT` set (read once, in
    `boot::begin`, never on the thread a stub runs on) aborts with the
    stub's name (`api.c`). The embedding cases set it and fail naming the
    stub; `hosts_use_no_libr_stub` checks statically that no symbol the
    hosts import (or `dlopen.c` looks up) is still a stub in `libR.so`.
  - New case `callbacks.c`: `ptr_R_ProcessEvents` evaluates R code
    through the API and allocates enough to collect; `ptr_R_FlushConsole`
    raises `Rf_error`, which R's `tryCatch` catches. Recorded with
    `record.sh` in the local oracle image (the other ten `expected/*.out`
    re-recorded byte-identical).
- not done: `has_pending_interrupt` still reads `FRONT_END_EVENTS` (#1238),
  so in an embedded session every poll now takes a host transition
  (a record and a trampoline call) where it took `call_out`: measure with
  #1238. GNU R's `handleInterrupt` sets `R_interrupts_pending`; robigo's
  notes the SIGINT in its own flag, so C that reads `R_interrupts_pending`
  before a poll (`embed.c`'s `R_checkActivityEx`) does not see a SIGINT
  that no poll took yet (`R_SelectEx`'s own handler still catches one
  during `select`).

## 2026-12-19: review round (OpenCodeReview, second pass)

- `R_Suicide` while R starts (base's file missing, `BindDomain`, the
  JIT's start) now reaches an application's `ptr_R_CleanUp` with
  `SA_SUICIDE`, status 2, as GNU R's `Rstd_Suicide` does
  (`repl::suicide_clean_up`). Checked by hand with a host that sets
  `ptr_R_CleanUp`, under a home without `library/base/R/base`: GNU R
  4.6.2's libR.so and robigo's print the same "Fatal error: unable to
  open the base package" and call the host with `saveact 6, status 2,
  runLast 0`. Not an embedding case: it needs a broken home for each
  runner.
- `R_Busy(0)` stays where GNU R has it: `Rf_ReplIteration` calls it only
  before `R_ReadConsole` (main.c:206), not after the eval; robigo's
  `read_console_raw` does the same for the REPL and the browser.
- The embedding test and its dev-dependencies are Linux-only
  (`scripts/libr.sh` links an ELF `libR.so`).

## 2026-12-19: last review round (OpenCodeReview, third pass)

- Fixed: the start's halt also falls back to robigo's clean-up when the
  application's `ptr_R_CleanUp` raises instead of ending the process
  (`repl::start_clean_up`); `R_ShowMessage(NULL)` reaches the
  application's callback; `leave_host` reads the C stack words back;
  console writes longer than `INT_MAX` go in pieces; `addInputHandler`
  checks the descriptor before it allocates (GNU R's order leaks the
  node); `boot::start` is crate-private; `libr.sh`'s profile directories,
  option arity and temporary file; the embedding test's last unbounded
  run and its `waitid` errors.
- Declined with GNU R 4.6.2's source: the console callbacks' priority
  (unix/system.c:77-78 prefers `ptr_R_WriteConsole`), `-g`/`--gui`
  parsing and the messages' newlines (system.c:353-382, 459-463),
  `--help`/`--default-packages` (the shell front end's), `SA_TYPE`,
  `elt`, `lastElt`, the DLL limit's backtick.
- Left for later: a layout check between `embed.c`'s argument structs and
  rtcore's `#[repr(C)]` ones, and an aborting `Drop` for `Hosted`.

## 2026-12-19: C's entry points to the front end (OpenCodeReview, fourth pass)

- `R_FlushConsole`, `R_ClearerrConsole`, `R_ProcessEvents` and `R_Busy`
  called the application's callback directly from C's entry point,
  outside the bounded host transition `HostFn`'s contract names. With a
  front end each now goes through an export (`robigo_rtapi_fe_*`) and
  `Cx::front_end_call`, as `R_ReadConsole` and `R_ShowMessage` do;
  without one (the executable) none enters the isolate but
  `R_FlushConsole`'s flush, as before. `callbacks.c` reaches both callbacks
  from `.Call` routines too (a re-entry through `R_ProcessEvents`, an
  `Rf_error` through `R_FlushConsole` caught around the `.Call`); its
  expected output was re-recorded with GNU R 4.6.2's libR.so from the
  local rig install (the oracle image was not on the machine), the first
  half byte-identical to the image's recording.
- `CAR(R_NilValue)` is `R_NilValue` (robigo-heap's nil points at itself),
  so `Rf_elt(l, length(l))` is `R_NilValue`, as GNU R's: a host printing
  `Rf_elt` at -1..4 and `Rf_lastElt` of a three-element list gives the
  same lines with GNU R's libR.so and robigo's.
