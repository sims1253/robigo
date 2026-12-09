# G4 P2: R-level logicals are GNU R's shared values

Track P (`g4-packages`, refs #1190). Branch `track/g4-p-shared-logicals`,
base `main`.

## Why

GNU R has three logical vectors that every `ScalarLogical(x)` returns:
`R_TrueValue`, `R_FalseValue` and `R_LogicalNAValue` (`Rinlinedfuns.h`,
made by `memory.c:InitMemory`). Packages compare pointers with them.
data.table's `setattr` warns and copies when its target is one of them,
because an attribute set in place there would change TRUE for the whole
session; its test 1617 checks `x <- 3 > 0; setattr(x, "foo", "bar")`.
robigo made a new vector for every logical result, so `3 > 0` was never
`R_TrueValue`. The C API's `ScalarLogical` returned a per-isolate copy.

The rule is per C function: a function that calls `ScalarLogical` (or
returns `R_TrueValue` directly) gives the shared value; one that calls
`allocVector(LGLSXP, 1)`, `mkTrue()` or `mkFalse()` gives a new one. The
table at the end lists every GNU R 4.6.2 site and its robigo port.

## What changed

- `robigo-heap/src/shared.rs`: the three values live in the process's
  shared segment with `R_NilValue` and the other constants: immortal,
  behind the write barrier, with the maximum reference count. Debug builds
  map the segment read-only, so a raw store into a payload (`LOGICAL(x)[0]
  = ...` on a shared value) faults at the store. `Core::logical_value`,
  `Cx::scalar_logical`, and the C API's `Rf_ScalarLogical` return them.
- Builtins: every port of a `ScalarLogical` site returns the shared value
  (table). Ports of `allocVector`/`mkTrue` sites stay new.
- `getOption` duplicates the option's value, as `do_getOption` does.
- `balancePOSIXlt` tells a "balanced" (TRUE) or "filled" (NA) attribute by
  pointer, as GNU R does.
- The VM. GNU R's byte code keeps scalar logicals unboxed and boxes them
  with `ScalarLogical` (`GETSTACK_PTR_TAG`, `R_expand_binding_value`), so
  most byte-code results are shared, and robigo's VM now boxes an unboxed
  logical as the shared value (`vm::box_slot`, `Cx::box_in_place`). Some
  byte-code operations compute through a builtin whose result is a new
  vector:
  - a relop with a logical operand (FastRelop2 takes only integer and
    double scalars) or two strings (`string_relop`);
  - `!` of a number (`lunary`);
  - `&` and `|` (FastLogic2 calls `do_logic`, which uses `lbinary`);
  - `missing()` (`do_missing`).
  When that value goes straight into an `if` (the next instruction is the
  `BrFalse` that tests and clears it), only asLogicalNoNA reads it, so a
  new vector and the shared one cannot be told apart, and the VM keeps it
  unboxed. Anywhere else it can escape. `code::build` marks those
  instructions (`G_ESCAPES`, bit 15 of `Ins.g`, above the operator codes),
  and for them the VM takes the builtin's path, which makes the new
  vector; `missing()` allocates it out of line. A per-slot mark, checked
  at boxing and in `set_var`, cost the closure-call rows 0.6% to 1%
  instructions in `vm::run`; the mark on the instruction keeps the arms'
  shape.
  Shared results: a relop of two numbers, `!` of a logical,
  `&&`, `||`, `[`/`[[` of a logical (DO_FAST_VECELT), LDTRUE, LDFALSE.
  LDCONST of a simple logical pushes it unboxed, so robigo's compilers now
  load a logical constant as the shared value under the byte-code profile
  (`Comp::const_value`).
- The `is.*` opcodes (ISNULL, ISLOGICAL, ..., ISOBJECT: DO_ISTEST,
  DO_ISTYPE) give `R_TrueValue`/`R_FalseValue`; the builtin they replace
  (`do_is`) allocates. Both compilers flag the call (`F_ISTEST`, the last
  free bit of `Ins.fl`), and `call_builtin_regs` replaces the value out of
  line. The crosscheck compares the flags, and both compilers set them.
- Evaluated code is unchanged in kind: the parser's constants stay its own
  (`mkTrue`), and evaluated builtins follow their C function.

## In-place writes (audit)

A shared value has the maximum reference count, so `MAYBE_SHARED` is true
for it everywhere robigo decides whether to write in place. The write
barrier and rtcore's `set_object_bit`/`set_s4_bit` refuse it as a backstop.
The capi case checks each R-level writer on a shared value, evaluated and
byte-compiled, and prints TRUE, FALSE and NA after them:

| writer | path | result |
|---|---|---|
| VM `x[i] <- v`, `x[[i]] <- v` | `MAYBE_SHARED` → duplicate | copy; TRUE unchanged |
| `[<-`, `[[<-` (evaluated) | `do_subassign`'s duplicate of a shared `x` | copy |
| `attr<-`, `names<-`, `class<-`, `oldClass<-`, `levels<-`, `dim<-`, `attributes<-`, `is.na<-` | the replacement builtin duplicates a shared object (`do_attrgets`, `do_namesgets`, ...) | copy |
| `storage.mode<-` | `coerceVector`: a new vector | copy |
| JIT | loops and closures commit through `Slot::logical` and `define_scalar`: unboxed, boxed shared on read | no write to the object |
| `SET_ATTRIB`/`setAttrib` from C on a shared value | the barrier panics ("a store into a shared immutable object") | GNU R writes it and changes TRUE for the session; robigo stops. data.table copies first (its 1617 guard), so it never reaches this |
| `SET_LOGICAL_ELT`/`LOGICAL(x)[0] =` from C on a shared value | debug: the read-only segment faults; release: the store happens, as in GNU R | same as GNU R in release |

## Not ported (gaps)

- `memory.c:R_gc_internal` checks at each collection that the three values
  are intact; if not, it restores them and signals "internal TRUE value has
  been modified". robigo has no such check. Debug builds fault at the
  store instead.
- The JIT does not read `G_ESCAPES`. A logical that GNU R made with
  `allocVector` (`a & b`, a relop with a logical operand) and that leaves
  JIT code (a native closure's value, a loop's committed variable) boxes
  as the shared value. Only pointer comparisons see it; the values are the
  same. Inline runs (`inline.rs`) give up on those cases, as they cannot
  allocate.

## Verification

VERIFY-PLACEHOLDER

## Table

Every site in GNU R 4.6.2's sources that names `ScalarLogical`,
`R_TrueValue`, `R_FalseValue`, `R_LogicalNAValue`, `mkTrue` or `mkFalse`,
by function (`allocVector(LGLSXP, 1)` sites are new values everywhere and
not listed). "value" is what GNU R returns there; "robigo" is the port.

| GNU R `file:function` | lines | value | R names | robigo |
|---|---|---|---|---|
| `include/Rinlinedfuns.h:ScalarLogical` | 1015,1018,1019,1020 | shared |  | `Core::logical_value`, `Cx::scalar_logical`; C API `Rf_ScalarLogical` (`rtcore/src/raw.rs`) |
| `include/Rinternals.h:R_compute_identical` | 1108 | shared |  | declaration only |
| `library/grDevices/src/devPS.c:Type1FontInUse` | 1564 | shared |  | `robigo-rtapi/src/pkgs/grdevices/afm.rs` |
| `library/grDevices/src/devPS.c:CIDFontInUse` | 1598 | shared |  | `robigo-rtapi/src/pkgs/grdevices/afm.rs` |
| `library/grDevices/src/devQuartz.c:makeQuartzDefault` | 3605,3621 | shared |  | `robigo-rtapi/src/pkgs/grdevices/cairo_quartz.rs` |
| `library/grDevices/src/devices.c:devcontrol` | 63 | shared |  | `robigo-rtapi/src/pkgs/grdevices/devices.rs` |
| `library/grDevices/src/devices.c:devdisplaylist` | 69 | shared |  | `robigo-rtapi/src/pkgs/grdevices/devices.rs` |
| `library/grDevices/src/init.c:cairoProps` | 38,46 | shared |  | `robigo-rtapi/src/pkgs/grdevices/cairo_quartz.rs` |
| `library/grDevices/src/stubs.c:devAskNewPage` | 109 | shared |  | `robigo-rtapi/src/pkgs/grdevices/stubs.rs` |
| `library/graphics/src/base.c:baseCallback` | 337 | shared |  | `robigo-rtapi/src/pkgs/graphics/base.rs` |
| `library/graphics/src/plot.c:C_identify` | 3349 | shared |  | `robigo-rtapi/src/pkgs/graphics/plot.rs` |
| `library/graphics/src/plot3d.c:C_contourDef` | 1849 | shared |  | `robigo-rtapi/src/pkgs/graphics/plot3d.rs` |
| `library/grid/src/clippath.c:resolveClipPath` | 30,34 | shared |  | `robigo-rtapi/src/pkgs/grid/clippath.rs` |
| `library/grid/src/grid.c:L_clearDefinitions` | 1298 | shared |  | `robigo-rtapi/src/pkgs/grid/grid.rs` |
| `library/grid/src/path.c:L_stroke` | 34,36 | shared |  | `robigo-rtapi/src/pkgs/grid/path.rs` |
| `library/grid/src/path.c:L_fill` | 58,60 | shared |  | `robigo-rtapi/src/pkgs/grid/path.rs` |
| `library/grid/src/path.c:L_fillStroke` | 90,92 | shared |  | `robigo-rtapi/src/pkgs/grid/path.rs` |
| `library/grid/src/state.c:fillGridSystemState` | 129,130,132,141,143,146 | shared |  | `robigo-rtapi/src/pkgs/grid/state.rs` |
| `library/grid/src/state.c:gridCallback` | 304 | shared |  | `robigo-rtapi/src/pkgs/grid/state.rs` |
| `library/methods/src/methods_list_dispatch.c:R_initMethodDispatch` | 176,178 | shared |  | `robigo-rtapi/src/pkgs/methods.rs` |
| `library/methods/src/methods_list_dispatch.c:R_set_method_dispatch` | 1177,1188 | shared |  | `robigo-rtapi/src/pkgs/methods.rs` |
| `library/methods/src/slot.c:R_hasSlot` | 36 | shared |  | `robigo-rtapi/src/pkgs/methods.rs` |
| `library/parallel/src/fork.c:mc_close_fds` | 687 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_send_master` | 788 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_send_child_stdin` | 812 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_select_children` | 954,957,959 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_read_children` | 1084,1086,1099 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_rm_child` | 1106 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_is_child` | 1164 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_kill` | 1174 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/parallel/src/fork.c:mc_interactive` | 1227 | shared |  | `robigo-rtapi/src/pkgs/parallel/fork.rs` |
| `library/stats/src/lm.c:Cdqrls` | 101 | shared |  | `robigo-rtapi/src/pkgs/stats_part2/lm_wishart.rs` |
| `library/stats/src/model.c:modelframe` | 192 | fresh |  | fresh, kept (`rtapi/src/pkgs/stats/model.rs`) |
| `library/stats/src/nls.c:?` | 73 | shared |  | `robigo-rtapi/src/pkgs/stats/nls.rs` |
| `library/stats/src/smooth.c:Rsm` | 301 | shared |  | `robigo-rtapi/src/pkgs/stats/smooth.rs` |
| `library/tcltk/src/tcltk.c:RTcl_ServiceMode` | 794 | shared |  | no tcltk in robigo |
| `library/tools/src/text.c:?` | 173,187 | shared |  | `robigo-rtcore/src/frames.rs` `robigo-rtcore/src/env/promise.rs` |
| `library/utils/src/hashtab.c:remhash_Ext` | 89 | shared |  | `robigo-rtapi/src/pkgs/utils.rs` |
| `library/utils/src/hashtab.c:ishashtab_Ext` | 134 | shared |  | `robigo-rtapi/src/pkgs/utils.rs` |
| `library/utils/src/windows/dataentry.c:processEscapes` | 825 | shared |  | Windows only |
| `library/utils/src/windows/util.c:writeClipboard` | 345 | shared |  | Windows only |
| `main/Rdynload.c:Rf_registerRoutines` | 575 | shared |  | not reached from R (C callers read the int) |
| `main/Rdynload.c:R_cairoCdynload` | 1423,1430 | shared |  | `robigo-rtapi/src/support.rs` |
| `main/Renviron.c:do_readEnviron` | 520 | shared | readRenviron[I] | `robigo-rtbuiltins/src/sysutils.rs` |
| `main/agrep.c:do_aregexec` | 894 | shared | aregexec[I] | `robigo-rtbuiltins/src/grep/agrep.rs` |
| `main/apply.c:do_islistfactor` | 405,410,412,415 | shared | islistfactor[I] | `robigo-rtbuiltins/src/apply.rs` |
| `main/attrib.c:data_part` | 1765 | shared |  | an argument of an internal call; the callee sees TRUE either way |
| `main/bind.c:HasNames` | 182 | shared |  | `robigo-rtbuiltins/src/bind.rs` |
| `main/coerce.c:coerceToExpression` | 819 | shared |  | `rtbuiltins/src/coerce/vector.rs:scalar_elt`, shared |
| `main/coerce.c:coerceToVectorList` | 869 | shared |  | `robigo-rtbuiltins/src/coerce/vector.rs` |
| `main/coerce.c:do_anyNA` | 2496,2505,2506 | shared | anyNA | `robigo-rtbuiltins/src/coerce/builtins.rs` |
| `main/connections.c:do_isatty` | 3259 | shared | isatty[I] | `robigo-rt/src/connections.rs` |
| `main/connections.c:do_isopen` | 4122 | shared | isOpen[I] | `robigo-rt/src/connections/readers.rs` |
| `main/connections.c:do_isincomplete` | 4133 | shared | isIncomplete[I] | `robigo-rt/src/connections/readers.rs` |
| `main/connections.c:do_isseekable` | 4144 | shared | isSeekable[I] | `robigo-rt/src/connections.rs` |
| `main/datetime.c:valid_POSIXlt` | 1130 | shared |  | `robigo-rtbuiltins/src/datetime.rs` |
| `main/datetime.c:balancePOSIXlt` | 1755 | shared |  | `rtbuiltins/src/datetime.rs`: values shared, and the attribute now told by pointer as GNU R does |
| `main/debug.c:do_debug` | 57 | shared | debug[I],undebug[I],isdebugged[I],debugonce[I] | `robigo-rtbuiltins/src/debug.rs` |
| `main/debug.c:do_traceOnOff` | 114 | shared | traceOnOff[I],debugOnOff[I] | `robigo-rtbuiltins/src/debug.rs` |
| `main/dotcode.c:do_isloaded` | 513 | shared | is.loaded[I] | `robigo-rtapi/src/dotcode.rs` |
| `main/envir.c:do_dotsExist` | 1609 | shared | dotsExist[I] | `robigo-rtbuiltins/src/envir.rs` |
| `main/envir.c:do_get` | 2476 | shared | get[I],get0[I],exists[I] | `robigo-rtbuiltins/src/envir.rs` |
| `main/envir.c:do_envIsLocked` | 3756 | shared | environmentIsLocked[I] | `robigo-rtbuiltins/src/envir.rs` |
| `main/envir.c:do_bndIsLocked` | 4058 | shared | bindingIsLocked[I] | `robigo-rtbuiltins/src/envir.rs` |
| `main/envir.c:do_bndIsActive` | 4078 | shared | bindingIsActive[I] | `robigo-rtbuiltins/src/envir.rs` |
| `main/envir.c:do_isNSEnv` | 4204 | fresh | isNamespaceEnv[I] | fresh, kept (`rt/src/ns.rs`) |
| `main/envir.c:do_getRegNS` | 4307 | shared | getRegisteredNamespace[I],isRegisteredNamespace[I] | `robigo-rt/src/cenv.rs` `robigo-rt/src/ns.rs` |
| `main/envir.c:findFunctionForBodyInNamespace` | 5026,5027 | shared |  | arguments of an internal `ls()` call |
| `main/errors.c:do_bindtextdomain` | 1317 | shared | bindtextdomain[I] | `robigo-rtbuiltins/src/errors.rs` |
| `main/errors.c:do_seterrmessage` | 2168 | shared | seterrmessage[I] | `robigo-rt/src/conditions.rs` |
| `main/errors.c:R_tryCatch` | 2502 | shared |  | `robigo-rtapi/src/trycatch.rs` `robigo-rt/src/conditions.rs` |
| `main/eval.c:do_compilepkgs` | 1972 | shared | compilePKGS[I] | `robigo-rt/src/jit.rs` |
| `main/eval.c:do_withVisible` | 4005 | shared | withVisible[I] | `robigo-rt/src/eval.rs` |
| `main/eval.c:R_chooseOpsMethod` | 4341 | shared |  | `robigo-rt/src/dispatch.rs` |
| `main/eval.c:GETSTACK_PTR_TAG` | 4788 | shared |  | `robigo-rt/src/vm.rs` `robigo-rtcore/src/env/promise.rs` |
| `main/eval.c:tryAssignDispatch` | 6224,6229 | shared |  | `robigo-rt/src/bcassign.rs` |
| `main/eval.c:SUBASSIGN_N_PTR` | 6781,6786 | shared |  | the VM keeps the value unboxed: boxed shared (`vm::box_slot`) |
| `main/eval.c:bcEval_loop` | 8052,8053,8347 | shared |  | PUSHTRUEARG/PUSHFALSEARG (`bctrans.rs`), ISINTEGER (`F_ISTEST`) |
| `main/eval.c:do_is_builtin_internal` | 9082,9084 | shared | is.builtin.internal[I] | `robigo-rtbuiltins/src/bytecode.rs` |
| `main/gram.c:KeywordLookup` | 4520,4523 | fresh |  | fresh, kept: the parser's constants (`rt/src/lower.rs`) |
| `main/grep.c:getNc` | 2626,2708,2890 | shared |  | `robigo-rtbuiltins/src/grep/regexpr.rs` |
| `main/grep.c:do_regexpr` | 3106 | shared | regexpr[I],gregexpr[I] | `robigo-rtbuiltins/src/grep/regexpr.rs` |
| `main/grep.c:do_regexec` | 3435,3452 | shared | regexec[I] | `robigo-text/tests/tre.rs` `robigo-rtbuiltins/src/grep/regexpr.rs` |
| `main/identical.c:do_identical` | 94 | shared | identical[I] | `robigo-rtbuiltins/src/identical.rs` |
| `main/internet.c:Rsockclose` | 189 | shared |  | `robigo-rtapi/src/internet.rs` |
| `main/logic.c:do_logic` | 59 | shared | &,/,! | `robigo-rtbuiltins/src/logic.rs` |
| `main/logic.c:do_logic2` | 321 | shared | &&,// | `robigo-rt/src/compile.rs` `robigo-rt/src/vm.rs` |
| `main/logic.c:do_logic3` | 498 | shared | all,any | `robigo-rtbuiltins/src/summary.rs` |
| `main/main.c:do_browser` | 1436,1441 | shared | browser | `robigo-rtcore/src/context.rs` `robigo-rt/src/debug.rs` |
| `main/main.c:removeToplevelHandler` | 1804 | shared |  | `rt/src/task_callbacks.rs`, shared |
| `main/main.c:defineVarInc` | 1941,1942 | shared |  | `rt/src/task_callbacks.rs` (`succeeded`, `visible`), shared |
| `main/memory.c:RunGenCollect` | 1781,1782,1783 | shared |  | immortal: never moved |
| `main/memory.c:do_gctorture` | 2038 | shared | gctorture[I] | `robigo-rt/src/memory.rs` |
| `main/memory.c:do_gcinfo` | 2099 | shared | gcinfo[I] | `robigo-rt/src/memory.rs` |
| `main/memory.c:InitMemory` | 2297,2298,2299,2300,2301,2302,2303 | fresh/shared |  | `heap/src/shared.rs:make` |
| `main/memory.c:R_gc_internal` | 3322,3323,3326,3327,3330,3331,3332 | shared |  | **gap**: the collector's check that the values are intact (see "Not ported") |
| `main/memory.c:R_expand_binding_value` | 4429 | shared |  | `robigo-rtcore/src/env/mod.rs` |
| `main/objects.c:inherits3` | 1044,1050 | fresh |  | fresh, kept (`rt/src/s4.rs:do_inherits`) |
| `main/objects.c:R_check_class_and_super` | 1164,1165 | shared |  | `robigo-rtapi/src/attrib.rs` |
| `main/objects.c:R_isMethodsDispatchOn` | 1249 | shared |  | `rt/src/s4.rs:do_s4on`, shared |
| `main/objects.c:do_S4on` | 1270 | shared | .isMethodsDispatchOn | `robigo-rt/src/s4.rs` |
| `main/objects.c:R_set_prim_method` | 1375 | fresh |  | fresh, kept |
| `main/options.c:InitOptions` | 336,340,344,348,355,359,363,368,387,402,404,410,415,423,427,431,435,439,447 | shared |  | `robigo-rtbuiltins/src/options.rs` |
| `main/options.c:do_options` | 639,673,752,851,857,871,876,891,902,913 | shared | options[I] | `robigo-rtcore/src/hooks.rs` `robigo-rtbuiltins/src/options.rs` |
| `main/platform.c:do_capabilitiesX11` | 2480,2482 | shared | capabilitiesX11[I] | `robigo-rt/src/platform.rs` `robigo-rtbuiltins/src/platform.rs` |
| `main/platform.c:do_dircreate` | 2690,2737,2750,2793,2798 | shared | dir.create[I] | `robigo-rt/src/platform.rs` |
| `main/platform.c:do_l10n_info` | 3299,3300,3301 | shared | l10n_info[I] | `robigo-rtbuiltins/src/sysutils.rs` |
| `main/platform.c:do_mkjunction` | 3583,3604 | shared | mkjunction[I] | Windows only |
| `main/relop.c:?` | 42,43,44,45,46,47 | shared |  | `robigo-rt/src/ops.rs` `robigo-rtbuiltins/src/relop.rs` |
| `main/relop.c:compute_language_relop` | 149,151,164,166,181,183 | shared |  | only for `_R_COMPARE_LANG_OBJECTS` other than the default, which robigo refuses (not implemented); the default deparses: fresh |
| `main/relop.c:do_relop_dflt` | 207,213,222,228 | shared |  | `robigo-rtbuiltins/src/relop.rs` |
| `main/saveload.c:R_RestoreGlobalEnvFromFile` | 2290 | fresh |  | fresh, kept |
| `main/sort.c:do_isunsorted` | 233,262,268,271,280,281,293 | shared | is.unsorted[I] | `robigo-rtbuiltins/src/sort.rs` |
| `main/sort.c:do_sorted_fpass` | 520 | shared | sorted_fpass[I] | `robigo-rtbuiltins/src/sort.rs` |
| `main/subset.c:do_subset_dflt` | 751,795 | shared | .subset | `robigo-rtbuiltins/src/subset.rs` |
| `main/summary.c:fixup_NaRm` | 413 | shared |  | `robigo-rtbuiltins/src/summary.rs` |
| `main/sysutils.c:do_interactive` | 240 | shared | interactive | `robigo-rtbuiltins/src/sysutils.rs` |
| `main/unique.c:Duplicated` | 837 | shared |  | `rtbuiltins/src/unique.rs:do_duplicated` (one element), shared |
| `modules/X11/dataentry.c:processEscapes` | 1073 | shared |  | no X11 data entry in robigo |
| `modules/internet/Rhttpd.c:process_request_` | 584 | shared |  | no httpd in robigo |
| `modules/internet/internet.c:url_open2` | 99 | shared |  | an argument of `makeUserAgent(FALSE)`, which reads the value |
| `modules/internet/internet.c:in_do_download` | 423 | shared |  | `robigo-rtapi/src/internet.rs` |
| `modules/internet/libcurl.c:curlCommon` | 277 | shared |  | as `url_open2` |
| `modules/lapack/Lapack.c:det_ge_real` | 1459 | shared |  | `robigo-rtbuiltins/src/lapack.rs` |
