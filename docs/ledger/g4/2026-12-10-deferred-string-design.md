# G4 R3: `deferred_string`, the design before code

Track R3. GNU R 4.6.2's `coerceVector(v, STRSXP)` of an integer or
double vector without attributes returns a `deferred_string` ALTREP
object (coerce.c:1295-1301 → altclasses.c:876 `R_deferred_coerceToString`).
robigo converts at once. Values are equal, so most code cannot tell.
`serialize()` can: GNU R writes the ALTREP form, with the class and its
state `CONS(arg, info)`, while robigo writes a plain STRSXP. So can
`.Internal(inspect())`, which prints `<deferred string conversion>`
(`tests/rt/serialize/deferred-string.R`, no marker; data.table ledger row
754.07). The representation, methods and tests were accepted on
2026-12-09 (foreman LOG 02:31). This note answers the four open points
and the sentinel question.

## What GNU R does (altclasses.c:600-905)

- **Instance:** an ALTREP STRSXP. data1 is the state,
  `CONS(arg, info)`: `arg` is the INTSXP/REALSXP, marked not mutable, and
  `info` is `ScalarInteger(R_print.scipen)`, with an `OutDec` attribute
  when `OutDec != "."`. data2 is the expansion, or R_NilValue.
- **`Elt(x, i)`** (`ExpandDeferredStringElt`):
  - allocates data2 on first use, a STRSXP whose elements are memset to
    C `NULL`;
  - converts element `i` with the saved scipen and OutDec and stores it;
  - keeps the state. It allocates, so it is a safepoint.
- **`Dataptr`** (`expand_deferred_string`): expands every element, then
  clears the state (`CLEAR_DEFERRED_STRING_STATE`). `Set_elt` does the
  same, then writes.
- **`Serialized_state`:** the state while there is one (the ALTREP form),
  else `NULL` (the plain STRSXP). A partly or wholly expanded instance
  serializes in the ALTREP form until something takes its data pointer.
- **`Extract_subset`:** no attributes and state present gives a new
  deferred string of `arg[indx]`. `No_NA` defers to `arg`.
  `Length` comes from `arg` or data2. `Inspect` and `Unserialize` as the
  names say.
- **The NULL marks are safe in GNU R** because `FORWARD_NODE` skips a
  NULL child (memory.c:791, `if (fn__n__ && ...)`).

## 1. The class field and one "package ALTREP" predicate

#1212 pins this contract (`OwnClass::reads_as_compact_seq`): every class
that carries `OWN_ALTREP` (extra bit 2) is a compact sequence. api.c's
`own_seq`/`own_intseq_elt`/`xlength`, `handle.rs`'s length and the JIT's
`loops.rs:681` read data1 as the sequence info on that bit alone. A
deferred string must not carry it.

**Proposal.** A 2-bit own-class field in the vector `extra` bits 5-6,
`extra::vector::OWN_KIND`. Bits 5-6 are free for vectors and code
objects on main and in the X3 cells: the free bits are 0, 5, 6, 8-12 and
14, bit 0 is taken by the h24 cells and bit 8 by code objects.
- 0: none.
- 1: `deferred_string`.
- 2 and 3: reserved for the next non-sequence classes (`wrapper_*`,
  `mmap_*`).

`OWN_ALTREP` stays the compact-sequence bit, unchanged, so #1212's
readers and its const assertion stand. `OwnClass` gains
`DeferredString`, with `reads_as_compact_seq() == false` and a field
value instead of the bit. `own_class(x)` reads the field when bit 2 is
clear. The class object (a RAWSXP with `MAGIC` and the class number)
works as it does today.

**The predicate, one definition per language, pinned:**

- **Rust:** `Ref::is_package_altrep` (handle.rs:131) becomes
  `is_altrep && extra & OWN_ANY == 0`, where
  `OWN_ANY = OWN_ALTREP | OWN_KIND_MASK` is one constant in
  `robigo_heap::extra::vector`.
  - `root.rs:499` and `own.rs` call it, rather than repeating the
    bit test.
  - Every `altrep/mod.rs` entry (`altrep_length`, `altstring_elt`,
    `altvec_dataptr`, `altrep_serialized_state`, `altrep_duplicate`,
    `altrep_to_std_vec`, ...) routes own classes to Rust methods by
    `own_class()` first. A class object of robigo's is no method table.
- **C:** `OWN_ANY` goes through #1212's export table, as
  `ROBIGO_EXTRA_VEC_OWN_ANY`, the way `EXTRA_VEC_OWN_ALTREP` already
  does. api.c gets one `RB_IS_PACKAGE_ALTREP(x)` macro beside
  `own_seq()`.
- **JIT:** `loops.rs` keeps accepting `OWN_ALTREP` only. A deferred
  string is never a loop operand (`loops.rs` has no STRSXP arm). A test
  asserts that the JIT's guard refuses one.
- **Pinning:**
  - a const assertion that `OWN_KIND` and `OWN_ALTREP` are disjoint;
  - the C export of `OWN_ANY`, checked like #1212's constants;
  - one rtcore test that makes each own class and asserts the Rust
    predicate, the C macro (through a capi probe) and the JIT guard
    agree.

This lands after #1212 and extends its `OwnClass` (the ruling). If
#1212 is still open when the code starts, the first commit rebases on it.

## 2. How kernels read one, and where the safepoint is

**Element reads allocate, so they never happen in a token-free view.**

- The `Vector<Char>` views (`handle.rs:291`) keep refusing a deferred
  string unless it is **filled**: every element of data2 converted. A
  header bit, `extra::vector::OWN_FILLED` (bit 9), records that and
  makes it a header test.
- A filled instance's view reads data2 as standard storage. That is the
  common case after the first builtin touches it.
- `Char::OWN` becomes true. `as_vector::<Char>()` accepts
  `!is_package_altrep() && (!is_altrep() || filled)`.

**The safepoint is the builtin entry.**

- `call.rs:materialize_args` (call.rs:1089, specials 359/385,
  bcassign/specials' `materialize_subset_args`) already calls
  `Cx::materialize` on each ALTREP argument: GNU R's `DATAPTR`, under
  `&mut Cx`, with the arguments rooted in their frame.
- For a deferred string, `materialize` **fills** data2: it converts each
  unconverted element as `ExpandDeferredStringElt` does. It may collect,
  and it sets `OWN_FILLED`. It keeps the state (point 3).
- After entry, kernels read the strings through views, token-free, as
  they read a materialized compact sequence today.

**Element reads, with state kept:**

- `Cx::altstring_elt` (altrep/mod.rs:792) routes to a Rust `Elt`:
  convert one element, allocate data2 if needed, no fill bit.
- It is used by C's `STRING_ELT` (api.c:699 → `ALTSTRING_ELT`), the VM's
  `[[` arms (vm.rs:1748, 2825), `subscript.rs:938` and `subset.rs:333`,
  and robigo-rtapi's envir.rs and utils.rs.

**Audit (the point's second half).** A deferred string reaches a
kernel unfilled only by a path that skips builtin entry:

- the `reads_by_element` builtins (call.rs:1294: `length`, `identical`,
  `serialize`, `assign`, `typeof`, the `is.*`, `.Call`/`.External`, ...);
- the VM's and specials' arms that test `is_altrep()` and take the slow
  path;
- values stored without a builtin: a binding, a promise value, or C's
  `SET_VECTOR_ELT`/`setAttrib`.

Every *store* into a container through a builtin (`names<-`, `attr<-`,
`list`, `c`, `[[<-`'s value) fills it first at entry. So attributes and
list elements are filled, except what C stores.

The audit lists each of those exception paths with its read:
- `identical` reads by element → `altstring_elt`;
- `serialize` → state;
- `length` → `Length`;
- `inspect` → `Inspect`;
- C → `STRING_ELT`, or `DATAPTR` with a fill and the state cleared.

It also lists the 237 `is_package_altrep()` sites and the 562
`as_vector::<Char>` sites (114 files). They need no change:
`is_package_altrep()` is false for a deferred string, and every view
refuses an unfilled one. What can still go wrong is a missed site.

**The check that a missed site cannot hide.** In debug builds,
`as_vector::<Char>()` on an unfilled deferred string panics with the
caller's location. The `--shard debug-assertions` conformance run, and
the new cases, then find any site the audit missed. Release keeps
today's `None`, which is the package-ALTREP behaviour.

## 3. The state-clearing rule

GNU R clears the state only in `Dataptr` and `Set_elt`. Since
`Serialized_state` reads it, the rule decides `serialize()`'s bytes.

- **Fill data2, keep the state.** `Cx::materialize` at builtin entry
  fills and does not clear. It stands for GNU R's `STRING_ELT` loops,
  which is how most of GNU R's string builtins read (`do_paste`,
  `do_nchar`, `do_strsplit`, the regex family, `do_match` through
  `STRING_ELT`).
- **Clear the state only where GNU R takes the data pointer:**
  - `altvec_dataptr`/`DATAPTR`/`STRING_PTR(_RO)` from C (api.c:569 → Rust
    `Dataptr`: fill, then clear);
  - `Set_elt`: `altstring_set_elt`, subassign into the object, and
    `SET_STRING_ELT` from C;
  - the robigo builtins whose GNU R counterpart calls `STRING_PTR_RO` or
    `DATAPTR` on the argument. These are found by grepping the GNU R
    sources of the builtins in `names.c` for `STRING_PTR`/`DATAPTR` on
    an argument. The list goes in the ledger: `sort`/`order`'s
    `orderVector1`, `unique`/`duplicated`'s hashing (unique.c's
    `STRING_PTR_RO`), `rev`, `rep`'s fast paths, and so on. Each such
    builtin clears through one `Cx::take_dataptr(x)` call at its entry.
- **Where robigo cannot match.** A builtin GNU R writes against
  `DATAPTR` that robigo reaches by another route (a VM fast path, say)
  keeps the state, so a later `serialize()` writes the ALTREP form where
  GNU R writes the plain one. Each such case gets a case without a
  marker and a ledger line; no guesses.

## 4. Makers only where the result escapes, and the rows

- **The one maker is GNU R's:** `as.vector(x, "character")` /
  `as.character(x)` of an INTSXP/REALSXP without attributes, i.e.
  `coerceVector`'s STRSXP arm (`coerce/vector.rs`), when the result is
  returned to R.
- **Internal coercions convert at once:** `paste`'s, `cat`'s,
  `format`'s and `sprintf`'s per-argument coercions to STRSXP. GNU R
  makes a deferred string there and reads every element straight away.
  The values are the same and the object never escapes. A plain
  conversion is cheaper.
- **Made during boot: plain.** The boot heap's freeze would otherwise
  freeze a data2 that a later fill writes into. So the maker returns a
  plain STRSXP while the isolate boots; whether a GNU R boot leaves any
  deferred string in base's namespace is checked on the oracle before
  code.
- **Rows, measured before the gate against main and GNU R 4.6.2
  (callgrind instructions and wall time):**
  - existing: `e7-paste` (bar), `d0-paste`, `d0-paste0` (guards). These
    must not move: paste takes no maker.
  - new `d0-ascharacter`: `x <- as.character(i)` of a 10^5 integer,
    then `length(x)`. This is where deferral wins: GNU R allocates no
    strings.
  - new `d0-ascharacter-read`: the same, then `nchar(x)`. This bounds
    the fill's cost against today's direct conversion.

## The sentinel: a boot-frozen CHARSXP, not R_NilValue

GNU R marks an unconverted slot with C `NULL`. robigo cannot:

- robigo's trace, mover, freeze and verifier treat every STRSXP element
  as a live edge;
- `Elt for Char` relies on "a STRSXP's elements are live CHARSXPs"
  (handle.rs:503);
- the debug-assertions build checks it.

R_NilValue in a STRSXP breaks that invariant for every check that reads
an element's type.

**Recommendation:** one more immortal constant beside `na_string` and
`blank_string` (gc.rs:1460-1468). It is a CHARSXP the heap makes at init
and the boot freeze freezes. It is not in the CHARSXP cache, so no real
string is ever that object. The trace and mover pass over it as frozen,
the verifier sees a CHARSXP, and the debug checks hold.

**The sentinel cannot escape:**
- only `Elt` and the fill read data2's slots, and they compare against
  it;
- views see data2 only when `OWN_FILLED` is set;
- `Dataptr` fills before it hands out the pointer.

A debug assertion in `Elt for Char`'s view reads, `STRING_ELT`'s
standard path and the serializer's STRSXP arm checks that it is never
read as a string.

## Tests

- **From GNU R**, all recorded on `robigo-oracle:4.6.2`:
  - `tests/rt/serialize/deferred-string.R` gets its marker;
  - cases for `inspect` (deferred, partly expanded, expanded);
  - `serialize()` bytes after `x[1]`, after `nchar(x)` (state kept),
    after `x[1] <- "a"` (cleared) and after C's `STRING_PTR_RO` (cleared);
  - `options(scipen=)` and `options(OutDec=)` changed after the
    coercion, where the saved values win;
  - subset deferral (`x[2:3]` serializes as a deferred string), `anyNA`
    through `No_NA`, and unserialize of GNU R's bytes.
- **Under the GC modes:** each under `ROBIGO_GCTORTURE=1` and moving GC
  (`Elt` and the fill allocate).
- **Unit tests** for the predicate's agreement (point 1) and the
  sentinel's invariants.

## Order

1. #1212 merges.
2. Header field, predicate and routing, with no class yet. The
   predicate test passes for the existing classes.
3. The class: methods, maker, sentinel, fill, `Dataptr`/`Set_elt`
   clearing; its cases.
4. The `DATAPTR` builtins' clears (point 3's list) and the rows. Then
   Sol, the gate, and filing.

## Ruling, 2026-12-10, and the source lists it asked for

Approved in the order above, sentinel included, with four conditions:
- makers wherever GNU R makes one, cited;
- the clear list from a grep, cited;
- the debug panic kept, and the debug-assertions shard runs the new
  cases;
- the class-field PR small and separate.

The two lists follow. Both come from the GNU R 4.6.2 sources
(`scripts/r-src.sh`), grepped as shown. They replace point 3's list and
point 4's maker rule above, which were written from memory and were
partly wrong.

### Makers: every site where GNU R makes one

There is one maker: `R_deferred_coerceToString` (altclasses.c:876).
GNU R calls it from two places:

- **coerce.c:1295-1301, `coerceVector(v, STRSXP)`.** The condition is
  `ATTRIB(v) == R_NilValue` and `TYPEOF(v)` INTSXP or REALSXP. This
  covers names, dim and class alike: any attribute at all makes it
  convert plainly.
- **altclasses.c:832, `Extract_subset`.** It makes a new deferred string
  of `arg[indx]` and reuses `info`.

What `R_deferred_coerceToString(v, NULL)` captures (altclasses.c:882-891):
- `PrintDefaults()`, then `info = ScalarInteger(R_print.scipen)`;
- an `OutDec` attribute on `info`, holding `GetOption1(OutDec)`, only
  when `strcmp(OutDec, ".")`;
- `MARK_NOT_MUTABLE(v)` on the argument.

`R_print.digits` is not captured. Elt uses `DBL_DIG` (15) whatever
`options(digits)` is.

So the rule is whatever `coerceVector` does. `grep -rn
"coerceVector([^;]*STRSXP)" src/main src/library/*/src` finds 38 literal
call sites. Those in base R, with whether the result reaches R:

| GNU R site | function | result |
|---|---|---|
| coerce.c:1383 `ascommon` | `as.character`, `as.vector(, "character")` | returned |
| attrib.c:1005, 1011 | `namesgets` (`names<-`) | stored as names |
| attrib.c:1106 `as_char_simpl` | `dimnames<-` | stored as dimnames |
| coerce.c:3018 `R_set_class` | `class<-` of a numeric value | stored |
| subassign.c:387, 395 `SubassignTypeFix` | `x[i] <- "a"` on an int/double `x` | the new `x`, cleared at once by `SET_STRING_ELT` (Set_elt), still an ALTREP object: `inspect` shows `<expanded string conversion>` |
| paste.c:159, 370 | `paste`, `paste0`, `file.path` args that are not objects | internal (read by `STRING_ELT`) |
| relop.c:364-365 | `==` etc. of string vs number | internal |
| bind.c:253, 1294, 1571 | `c`/`unlist` StringAnswer, `cbind`, `rbind` | internal (copied by `STRING_ELT`) |
| character.c:127, 319 | `nzchar`, `nchar` | internal |
| unique.c:1393 (`coerceVector(x, type)`, type STRSXP) | `match`, `%in%` | internal |
| errors.c:1362, 1394 | `stop`, `warning` args | internal |
| builtin.c:795, dcf.c:103/108, source.c:215/260, saveload.c:1981, scan.c:1045 | `vector`, `read.dcf`, `parse(text=)`, `readline` prompt, ... | internal |
| `Rf_coerceVector` from package C | any | returned to the package |

The foreman's paste question: `paste`'s R code does not call
`as.character()` (base/R/paste.R:19-22 is `.Internal(paste(list(...),
...))`). `do_paste` dispatches `as.character` only for `OBJECT` args
(paste.c:151-153). For plain int/double args it calls `coerceVector`
(paste.c:159), and that does make a deferred string.

**The maker goes inside robigo's `coerce_vector_with`**
(rtbuiltins/src/coerce/vector.rs:600, the port of `coerceVector`). Its
131 callers then make one exactly where the GNU R code they port does,
and `Rf_coerceVector` with them. No per-site makers.

The only effect an internal site's deferred string has outside that
site is `MARK_NOT_MUTABLE(arg)`. That is observable: after
`x <- 1:3; paste(x)`, a later `x[1] <- 0L` copies `x`, which
`tracemem` and `inspect` show. Robigo must match it at every site.

If measurement shows `e7-paste`/`d0-paste` regressing against main
because of the extra node, state cons and info scalar, an internal site
may take a plain conversion that still marks the argument not mutable,
with one comment per site citing the C line above that shows the value
cannot escape. That is the only exception, and it is taken only on a
measured regression.

### Clears: every site where GNU R takes a string's data pointer

Command: `grep -rn "STRING_PTR_RO\|STRING_PTR(\|DATAPTR_RO(\|DATAPTR("
src/main src/library/*/src`, plus the callers of the helpers it finds
(`EncodeElement*`, `orderVector1*`, `sortVector`, `Psort0`,
`formatString`). Of the 15 direct uses outside memory.c, altrep.c and
altclasses.c, these can reach a deferred string that R code holds and
so clear its state:

| GNU R site | reached from | clears the argument? |
|---|---|---|
| printutils.c:868 `EncodeElement0` (STRSXP arm) | `cat` (builtin.c:660, 691); `deparse`/`dput` (deparse.c:1680-1817); `write.table` (utils io.c:1032 via `EncodeElement2`) | yes |
| sort.c:1170 `orderVector1`, sort.c:1308 `orderVector1l` | `order(method = "shell")` (sort.c:1458, 1466); `rank` (sort.c:1548, 1571) | yes |
| radixsort.c:1627, 1721 `do_radixsort` | `order`/`sort.list(method = "radix")`, which is `order`'s default for most inputs | yes |
| printarray.c:131, 290 | printing a string matrix or its row labels | only a dimnames element: a matrix has attributes, so it is never deferred |
| printvector.c:266 | `print` of a string vector | no: `DATAPTR_OR_NULL` returns NULL while the state exists |
| sort.c:651, 750 | `sort`, `psort` | no: both run on `duplicate(x)` (sort.c:430, 824), and duplicating an ALTREP string without a Duplicate method copies through `STRING_ELT` (duplicate.c:356-363) |
| dotcode.c:1917 | `.C` | no: guarded by `!ALTREP(s)` |
| envir.c:3309/3397/3547, options.c:516, platform.c:1636/1732 | `ls`, `options`, `list.files` | no: their own fresh vectors |

The clearing builtins are `cat`, `deparse` (so `dput` and
`print(quote(...))` paths), `write.table`, `order`, `sort.list` and
`rank`, each through one `Cx::take_dataptr` on the argument. The other
paths are `Set_elt`/`SET_STRING_ELT`, subassignment, and
`DATAPTR`/`STRING_PTR(_RO)` from package C.

My earlier list (`sort`, `unique`/`duplicated`, `rev`, `rep`) was
wrong. `unique` hashes through `STRING_ELT`, `sort` works on a
duplicate, and `rev`/`rep` copy element by element. The cases check
`serialize` bytes after each listed builtin, and after `sort`, `unique`,
`print` and `paste`, where the state stays.

### Conditions 3 and 4

- **The debug panic stays.** The new cases go in `tests/rt/altrep/` and
  `tests/rt/serialize/`, which the debug-assertions shard runs
  (`rt-ci.py --shard debug-assertions` covers `tests/rt/**`). The PR's
  Verification section shows them in that shard's output.
- **The field PR carries no class:** the 2-bit field, `OWN_ANY`, the
  predicate, the `#1212` C-table export and the agreement test, nothing
  else. It is filed after `#1212` merges. The class code is written
  meanwhile against `pull/1212/head`, locally.
