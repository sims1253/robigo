# A guarded call whose value a statement drops, and `ok || break`: the
# BASEGUARD's label after the inlined code (the witness's guard class
# matches the generic call of the guard's own constant, also with the
# value dropped; C1 round 9, Fable's l04).
options(keep.source = FALSE)
d <- list(a = 1)
f1 <- function(d) { s <- 0; for (i in 1:2) { if (i == 2L) with(d, a); s <- s + i }; s }
f2 <- function(d) { s <- 0; for (i in 1:2) { with(d, a); s <- s + i }; s }
f3 <- function(d) { s <- 0; for (i in 1:2) s <- s + with(d, a); s }
f4 <- function(d) { if (length(d)) with(d, a); 2 }
f5 <- function(d, ok) { for (i in 1:3) { ok || break }; i }
f6 <- function(d, ok) { for (i in 1:3) { if (i > 1L) ok || next; d$a <- i }; d$a }
for (k in 1:3) { print(f1(d)); print(f2(d)); print(f3(d)); print(f4(d)); print(f5(d, FALSE)); print(f6(d, FALSE)) }
