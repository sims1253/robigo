# `return(for ...)`'s visibility through the body: the last operation that
# set R_Visible, a break's condition, a nested loop's, an assignment's
# value, an operator's, a function or quote (C1 round 9).
options(keep.source = FALSE)
show <- function(tag, expr) cat(tag, tryCatch({ w <- withVisible(expr); paste(if (w$visible) "V" else "I", paste(deparse(w$value), collapse = " ")) }, error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
inv <- function() invisible(7)
fs <- list(
  b1 = function(x) { return(for (i in 1:3) { inv(); if (i == 2) break }) },
  b2 = function(x) { return(for (i in 1:3) { inv(); x; break }) },
  b3 = function(x) { return(for (i in 1:3) { x; inv(); break }) },
  b4 = function(x) { return(for (i in 1:3) { inv(); if (i > 1) next; inv() }) },
  b5 = function(x) { return(for (i in 1:3) { inv(); if (x && i == 3) break }) },
  b6 = function(x) { return(for (i in 1:3) { inv(); if (!x) break }) },
  n1 = function(x) { return(for (i in 1:2) for (j in 1:2) inv()) },
  n2 = function(x) { return(for (i in 1:2) { for (j in 1:2) inv(); j }) },
  n3 = function(x) { return(for (i in 1:2) { inv(); while (FALSE) 1 }) },
  n4 = function(x) { return(for (i in 1:2) { inv(); repeat break }) },
  a1 = function(x) { y <- 1:3; return(for (i in 1:2) y[i] <- inv()) },
  a2 = function(x) { return(for (i in 1:2) z <- inv()) },
  a3 = function(x) { return(y <- for (i in 1:2) inv()) },
  a4 = function(x) { y <- 1:3; return(for (i in 1:2) { inv(); y[i] <- 5 }) },
  f1 = function(x) { return(for (i in 1:2) { inv(); function() 1 }) },
  q1 = function(x) { return(for (i in 1:2) { inv(); quote(a) }) },
  m1 = function(x) { return(for (i in 1:2) { inv(); missing(x) }) },
  s1 = function(x) { return(for (i in 1:2) { inv(); switch("a", a = , b = inv()) }) },
  s2 = function(x) { return(for (i in 1:2) { inv(); switch("c", a = 1) }) },
  i1 = function(x) { return(for (i in 1:2) { inv(); if (FALSE) 1 }) },
  i2 = function(x) { return(for (i in 1:2) if (i == 1) inv() else -i) },
  o1 = function(x) { return(for (i in 1:2) { inv(); x[[1]] }) },
  o2 = function(x) { return(for (i in 1:2) { inv(); i + 1 }) },
  o3 = function(x) { return(for (i in 1:2) { inv(); -i }) },
  o4 = function(x) { return(for (i in 1:2) { inv(); sqrt(i) }) },
  o5 = function(x) { return(for (i in 1:2) { inv(); is.null(i) }) },
  o6 = function(x) { return(for (i in 1:2) { inv(); (i) }) },
  o7 = function(x) { return(for (i in 1:2) { inv(); c(i) }) },
  q2 = function(x) { return(for (i in inv()) 1) },
  q3 = function(x) { inv(); return(for (i in if (x) NULL) 1) },
  c1 = function(x) { return(for (i in 1:3) { inv(); g <- function() break; if (i == 2) f(break) }) },
  c2 = function(x) { return(for (i in 1:3) { inv(); identity(if (i == 2) break) }) },
  t1 = function(x) { inv(); (for (i in 1:2) inv()) },
  t2 = function(x) { inv(); return((for (i in 1:2) inv())) }
)
f <- function(a) a
for (nm in names(fs)) for (k in 1:3) show(paste(nm, k), fs[[nm]](TRUE))
