# C1: GNU R's node stack fills with a loop's taken jumps out of an assignment's value; robigo-rt's does not (2026-12-04)

## 2026-12-04: the node stack after taken jumps out of a complex assignment's value

#1115's third Low. A `break` or `next` taken out of a complex assignment's
value, in a loop that is an argument (cmp.R's `INCLNKSTK` before the value,
its loop context `gotoOK`), leaves the region's entry on bcEval's node
stack: GNU R's GOTO jumps over the `DECLNKSTK` that pops it (eval.c:bcEval,
GOTO, INCLNKSTK, DECLNKSTK). Nothing pops it until a context jump to the
loop (findcontext restores the node stack's top) or the end of the
activation. Each taken jump leaves one more, and the node stack holds
`R_BCNODESTACKSIZE` (300,000, Defn.h) entries.

The probe (the review's, `~/.cache/robigo-research/sol-c1r14/Z/leak.R`):

```r
options(keep.source = FALSE)
id <- function(v) v
f <- function(n) { if (n < 0L) id(1, 2); O <- list(); i <- 0L; id(repeat { i <- i + 1L; O[[1L]] <- if (i <= n) next else return(i) }); "end" }
for (m in c(201000L, 400000L)) cat(m, tryCatch(paste(deparse(f(m)), collapse = ""), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
```

| | `f(201000L)` | `f(400000L)` |
|---|---|---|
| GNU R 4.6.2 | `201001L` | `ERROR: node stack overflow` |
| robigo-rt (`g3/c1-f13`), `auto` and `always` | `201001L` | `400001L` |

GNU R's limit lies between 299,000 jumps (a value) and 299,900 (the
error), by the review's bisection: the node stack's other entries (the
frames' values) take the rest. The error is an ordinary one; a handler
catches it and the session goes on. With a context `next` every 1,000
iterations GNU R has the value at 400,000 too.

## Why it is not ported

The translation keeps one flag per loop region for these jumps (set at
the jump, cleared where a context jump lands, checked at the loop's step
and end, where GNU R misreads the loop's state and fails:
`bctrans.rs`'s `LINK_REGION_JUMP`). A count in its place could raise
`node stack overflow` (`Cx::check_value_stack`'s condition) once the count
passes a limit. But the limit GNU R meets is its node stack's size less
the entries its frames hold at that point, and robigo-rt's value stack is
not GNU R's node stack: its size and what each frame takes differ. A count
would raise at a different iteration than GNU R's, which no form can check
against GNU R, so the deviation is recorded here instead.

What a port takes: a count of stale entries per loop region (the
translation's flag register, incremented by the regions a jump leaves), and
a model of GNU R's node-stack depth at the jump to compare it with
(`R_BCNodeStackTop`'s use by each bcEval frame: its locals cache, its
arguments, its operands), raising GNU R's `nodeStackOverflowError`
condition.
