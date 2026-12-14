# 2026-12-08: native backtraces for package C code (#202, track D)

`ROBIGO_NATIVE_TRACE` (`crates/robigo-rtapi/src/native_trace`,
`docs/profiling.md`, "Native backtraces"): native frames, to a stream of
their own, when an exit leaves C code through the C API or the process
crashes. Off by default. Base: `main` at `2b3cfff9c`.

## Metric

Not a hill climb: the property is "frames name the package function and,
with `native-trace-dwarf`, its file and line; output unchanged otherwise".
`crates/robigo-rtapi/tests/native_trace.rs`, 13 cases, all pass with the
feature (`cargo test --profile quick --features native-trace-dwarf -p robigo-rtapi --test all -- native_trace::`)
and without it. (#1229 made robigo-rtapi's tests one binary, `all`; this
file is its module `native_trace`.)

## Design and experiments

- **Capture point: one, in `entry::run_export`** (the `entry!` stubs'
  `run`), on the `Err` path only. Kept: every way an exit leaves C through
  an export (`Rf_error`, accessor type errors, `R_signal_protect_error`,
  R errors from `Rf_eval`) passes there; one load of a flag when an export
  exits, none when it returns. `entry::run`'s other callers (grDevices',
  stats' own natives) lay `lo` out otherwise and are robigo's code, so they
  keep plain `run`.
- **Unwinding out of an export.** libgcc stops at the naked stubs, which
  have no unwind tables, and `backtrace()` from inside the body gets
  nothing above them. Fix: a thunk (`capture.rs`, `global_asm!`) whose CFI
  is DWARF expressions over `rbx` = an 8-word register block (r15..rbp, the
  return address, the CFA read from the last word). For an export the
  block is the stub's pushes at `lo` (CFA `lo + 56`). libgcc walks from the
  grabbing function through the thunk into C and only reads the C frames.
  Kept.
- **api.c needed unwind tables**: the first frame above an `Rf_error`
  export is `Rf_error` itself, in api.c, built without tables, and the walk
  stopped there. Measured on the quick build: with `-fasynchronous-unwind-tables`
  the disassembly of api.o (`-O3 -fPIC`) is byte-identical to the build
  without (`cmp` of `objdump -d`), plus 5,880 bytes of `.eh_frame`. Kept.
- **barrier.c.** With tables, a C++ exception could cross api.c's frames
  into a package's `catch`. api.c calls package code directly in four
  places (`R_withCallingErrorHandler`'s body, `R_UnwindProtect`'s `fun`
  when `cont` is `R_NilValue` and its cleanup, `R_mapAttrib`'s `FUN`,
  which Sol's first round found); they now go through barrier.c, built
  without tables. `objdump -d` of api.o shows no indirect call left
  (before the `R_mapAttrib` fix, its `call *%r14` was the only one). Mutation check: with the body called
  directly again, a C++ `catch` around `R_withCallingErrorHandler` took
  the exception ("Warning: stack imbalance in '.Call', 8 then 9", `[1] 7`).
  With the barrier it terminates (status 134), as it did on main. Pinned by
  `cxx_exceptions_stop_at_the_barrier`.
- **Crash handler**: SEGV/BUS/ILL/ABRT on a 1 MiB alternate stack, then
  the previous disposition is put back and the signal re-raised where
  returning would not re-raise it. robigo installs no other handler of
  these signals. Rust's std SIGSEGV handler (the stack-overflow report) is
  the previous one and still runs: a package C stack overflow prints its
  64 frames, then "thread 'main' has overflowed its stack", status 134, the
  same as with the variable unset.
- **File and line in a crash**: allocation is not allowed in a handler, so
  a `_Fork` child reads the DWARF; the parent waits at most 10 s and falls
  back to the `dladdr` record. Kept.
- **Default stream**: `1` = `robigo-native-trace.<pid>.log` in the working
  directory (stderr is GNU R's); `fd:N`; or a path. O_APPEND, one `write`
  per record.
- **The feature stays off in CI and release builds**: `addr2line` (0.27.1)
  adds gimli, object, ruzstd and others. CI's lint job compiles and lints
  it with `--all-features`.

## Review, round 1 (Sol twice cut off by its content filter; Fable 5.2 high)

- S1 (kept): a call through a bad function pointer gave the handler's own
  frames (null pc) or no record (libgcc's signal-frame check read the code
  at a pc in no object and faulted). Now: if the pc is in no object, the
  walk starts from the return address at `rsp`; if the pc is not among
  the walked frames, the pc alone. Test `a_call_through_a_null_pointer_is_traced`.
- S2 (kept): a fault inside an export (a bad `SEXP` passed to
  `Rf_getAttrib`) ended at the stub; S3 (kept): an error in an
  `R_UnwindProtect` callback ended at the heap trampoline, so the
  package code around the API call was missing (cpp11's pattern). One fix
  for both: the thunk takes an 8-word register block (CFA from a slot), and
  `capture::segments` walks every export running from the isolate's chain
  of closed C segments (`robigo_rtcore::closed_scan_segments`, which reads
  it through `ScanSegment::walk_chain`), an `entry!` stub recognised by its epilogue
  bytes at `lo - 16` (stats' and grDevices' own natives lay `lo` out
  otherwise and are skipped). Tests `a_fault_inside_the_api_shows_the_package_call`,
  `a_callbacks_error_shows_the_code_around_the_api_call`.
- S4 (kept): the DWARF cache is keyed by path and file identity (dev,
  inode, mtime), for a `dyn.unload`, rebuild and `dyn.load` loop.
- S5 (kept): the file is opened at the first record; start only checks it
  could be created. Test `no_record_no_file`.
- S6 (kept): the tests select trace files by name (core files).
- S7 (kept): `si_code <= 0` alone (abort's tgkill is `SI_TKILL`).

## Review, round 2 (Fable 5.2 high)

- S1, S2, S4-S7 resolved. S3 still open (nit) for the calls through
  barrier.c: no export sits between the barrier and its caller. Documented
  in docs/profiling.md as a limit, not fixed.
- S8 (should, kept): a relative path was opened at the first record, after
  `setwd()`; now made absolute at start. Test `a_relative_file_is_where_the_run_started`.
- S9 (nit, kept): a grDevices `run_native` segment (lo = its node) is
  skipped before the epilogue check (a stale word could match).
- S10 (nit, kept): the walk from the caller is taken on a fault fetching
  the instruction (`si_addr == pc`), not on "pc in no object" (JIT code).
- S11 (nit, kept): this ledger's stale text.

## Gate

- rt-ci's `pool.R` (rt-bc-mutate's fixed start under gctorture, 120 s
  limit) ran past its limit on the Colab VM while the other slot ran a gate:
  103 s alone on the quick binary locally, so close to the limit under load.
- `scripts/package-suite.py key` hashes the executable's dynamic symbols;
  barrier.c's three functions were exported, so they are hidden
  (`visibility("hidden")`), and the export list is main's.

## Bot review on #1241 (12 threads, at 2dd399de3)

- High (taken, at the source): the chain is read in a fault handler and
  can be half updated, but `stub_block` and the chain walk read its words
  on trust; a second fault lost the record. `ScanSegment::walk_chain`
  (robigo-heap) reads a node only if it is 8-aligned and whole inside the
  live stack, from the caller's or the interrupted `rsp` to the stack's top,
  and above the node before it (nodes go outward; a cycle is cut). It keeps
  a `lo` only if it is 8-aligned in that range, and stops at the first node
  that fails. `closed_scan_segments` returns the range, and `stub_block`
  reads only inside it. Unit test `a_damaged_scan_chain_is_cut_not_read`.
- A truncated record ends with a `CUT` line: past 64 frames, or a chain not
  walked to its end (the stack-overflow test).
- The tests drop rt-ci's mode variables (`db_tree::without_modes`), which
  makes 2dd399de3's GC-report filter dead; it is gone.
- Crash handler: the four signals are blocked while it runs; the DWARF
  child exits nonzero when it did not write the whole record; after
  SIGKILL the child is polled at most a second; the docs give the alternate
  stack's scope (the R thread), the re-raise's siginfo, and the loader lock.
- Tests: a `TraceTo` enum in place of `Option<&str>`; directories removed
  before the assertions; a note on the link flags.
- Review of the delta (Fable 5.2 high; Sol was cut off twice on this PR by
  its content filter): APPROVE, three nits taken. `Frames::cut` folded into
  `push(CUT)`; the signal-mask claim scoped to the reporting thread; the
  SAFETY comment names the guard page an overflow's rsp may be in.

## Bot review on #1241, round 2 (8 threads, at 2e4663e2e)

- A pipe sink with no reader no longer kills the process. `write_all`
  blocks SIGPIPE around the write loop and notes whether one was already
  pending. After an EPIPE that it raised itself, it consumes the signal
  (`sigtimedwait`, zero timeout) and then restores the mask. Test:
  `a_closed_pipe_sink_kills_nothing`. A crash still dies of its own
  signal, and an export's error still exits 1. Each of two mutations makes
  the crash case die of SIGPIPE (13): no mask, and no consume.
- The stub epilogue's 15 bytes are read only if `capture::readable` finds
  them inside one loaded PT_LOAD segment (`dl_iterate_phdr`). `dladdr`
  proves less. glibc's `_dl_find_dso_for_object` accepts any address in
  `[l_map_start, l_map_end)` of a shared object (`l_contiguous` is set for
  every ET_DYN object), and the holes between segments are mapped
  `PROT_NONE`. A return address in such a hole passed `dladdr` and then
  faulted on the read.
- `render::place` copies the loader's strings into stack buffers right
  after `dladdr1`. This narrows the window for another thread's `dlclose`
  but does not close it; only the loader lock would.
- A record keeps all 64 frames and marks the cut in a 65th slot.
- `walk_chain` reads the node with raw `addr_of!` reads, not through a
  reference. `barrier.c`'s functions are `noinline` (LTO). An `sp` above
  the stack gives an empty, ordered range.
- Review of the delta: see the PR body.

## Open

- The S3 limit above (barrier calls' callers).

- A `tryCatch`-caught `Rf_error` is reported as a `jump` without its
  message (the exit record of a handler's jump carries no message string).
- Without the feature, names come from the dynamic symbol table only, so a
  `static` function shows as the preceding export.
- The file sink is checked at start (`access(W_OK)`) but opened at the
  first record. If that open fails later (the file's directory removed, no
  descriptors left), every record is dropped without a word. An export's
  exit, which runs outside a signal handler, could say so once on stderr.
  Follow-up (bot round 2 on #1241).
