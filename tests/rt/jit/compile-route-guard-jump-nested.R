# A guarded call whose operand jumps (sqrt(break)), as the operand of
# another inline call: a break's GOTO leaves the registers reserved for
# the enclosing call behind (dead at the loop's end), and a conditional
# jump's other value begins inside the guarded code, which the guard
# reaches first (C1 round 10, Fable's n02).
options(keep.source = FALSE)
show <- function(tag, f) for (k in 1:3) cat(tag, tryCatch(format(f(1L)), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
id <- function(v) v
fs <- list(
  f0 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) sqrt(break) }; n },
  f1 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !sqrt(break) }; n },
  f2 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) exp(sqrt(break)) }; n },
  f3 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) y <- sqrt(next) + 1 }; n },
  f4 = function(x) { n <- 0L; repeat { n <- n + 1L; if (n == 2L) sqrt(break):3 }; n },
  f5 = function(x) { n <- 0L; while (n < 9L) { n <- n + 1L; if (n == 2L) seq_len(sqrt(break)) }; n },
  c1 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !sqrt(if (x > 0L) break) }; n },
  c2 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) exp(exp(switch(1L, break))) }; n },
  c3 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) is.null(sqrt({ 1; break })) }; n },
  c4 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) log(sqrt(if (x < 0L) 1 else break)) }; n },
  c5 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !sqrt(if (x < 0L) break) }; n },
  # in a function cmp.R compiles at auto too (checkCall's note: a hand-off)
  h1 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !sqrt(break) }; if (x > 99) id(1, 2); n },
  h2 = function(x) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !sqrt(if (x > 0L) break) }; if (x > 99) id(1, 2); n }
)
for (nm in names(fs)) show(nm, fs[[nm]])
