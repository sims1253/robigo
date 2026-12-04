# `return(for ...)`'s visibility: ENDFOR leaves R_Visible as the loop's
# last load or call set it (bcEval's LDNULL, LDCONST, GETVAR set it), so
# a loop over NULL or constants returns visibly after an invisible call;
# `while` and `repeat` end in LDNULL (C1 round 9, Fable's e02).
options(keep.source = FALSE)
show <- function(tag, expr) cat(tag, tryCatch({ w <- withVisible(expr); paste(if (w$visible) "V" else "I", paste(deparse(w$value), collapse = " ")) }, error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
inv <- function() invisible(7)
fs <- list(
  v1 = function(x) { inv(); return(for (i in NULL) 3) },
  v2 = function(x) { inv(); return(for (i in 1:2) NULL) },
  v3 = function(x) { y <- 1; return(for (i in 1:2) y <- i) },
  v4 = function(x) { inv(); return(for (i in x) inv()) },
  v5 = function(x) { inv(); return(for (i in integer(0)) inv()) },
  v6 = function(x) { inv(); z <- NULL; return(for (i in z) inv()) },
  v7 = function(x) { inv(); (for (i in NULL) 3) },
  v8 = function(x) { y <- 1; return(for (i in seq_len(0)) y) },
  v9 = function(x) { inv(); return({ for (i in NULL) 3 }) },
  w1 = function(x) { inv(); return(while (FALSE) 3) },
  w2 = function(x) { inv(); return(repeat break) },
  t1 = function(x) { inv(); for (i in NULL) 3 }
)
for (nm in names(fs)) for (k in 1:3) show(paste(nm, k), fs[[nm]](1))
