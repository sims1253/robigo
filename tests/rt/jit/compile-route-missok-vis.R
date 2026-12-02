# GETVAR_MISSOK (a subset's index) sets R_Visible as GETVAR does, which
# `return(for ...)` observes (C1 round 10, Fable's n10).
options(keep.source = FALSE)
f <- function(x) return(for (i in x) x[i])
g <- function(x) return(for (i in x) { x[[i]]; invisible(i) })
h <- function(x) return(for (i in x) { invisible(i); x[i] })
for (k in 1:3) { print(withVisible(f(1:2))$visible); print(withVisible(g(1:2))$visible); print(withVisible(h(1:2))$visible) }
