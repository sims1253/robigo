# `return` in an index of a complex assignment's getter or setter, which
# makes the getter's or setter's end instruction dead code (cmp.R's
# cmpIndices go on after the RETURN): the translation's plan has the step,
# its index's code up to the dead end, whose RETURN ends the function
# (#1113). `[[<-` and `[<-` setters, `_N` and by the default method
# (`mm[return(2), ]`), an index after others (`y[[1, return(12)]]`), a
# getter (`y[[return(8)]][[1L]]`), `$<-` on a nested place, `names<-`'s
# getter, both arms returning, and a `next` taken first. Each closure runs
# twice (the JIT compiles it), and once more handed off (id(1, 2): cmp.R's
# check-call note).
options(keep.source = FALSE)
id <- function(v) v
r <- function(expr) tryCatch(expr, error = function(e) cat("Error:", conditionMessage(e), "\n"))
f <- function() { y <- list(1, 2); y[[return(5)]] <- 1; 7 }
g1 <- function() { mm <- matrix(0, 2L, 2L); mm[1L, sqrt(return(6))] <- 9; 7 }
g2 <- function() { y <- list(1, list(2)); y[[return(8)]][[1L]] <- 9L; 7 }
g3 <- function() { mm <- matrix(0, 2L, 2L); mm[return(2), ][1L] <- 9L; 7 }
g4 <- function() { y <- list(a = list(1)); y$a[[return(11)]] <- 9L; 7 }
g5 <- function() { y <- list(1, 2); y[[1, return(12)]] <- 9L; 7 }
g6 <- function(c) { y <- list(1, 2); y[[if (c) return(13) else return(14)]] <- 9L; 7 }
g7 <- function() {
  y <- list(1, 2); cat("a\n")
  for (i in 1:3) y[[if (i == 2L) next else 1L]] <- i
  y[[c(cat("b\n"), return(15))]] <- 1; 7
}
g8 <- function() { y <- list(a = 1, b = 2); names(y[[return(16)]])[1L] <- "z"; 7 }
g9 <- function() { mm <- matrix(0, 2L, 2L); mm[return(17), ] <- 9; 7 }
g10 <- function() { y <- list(1, 2); y[[1L]][[return(18)]] <- 9L; 7 }
g11 <- function() { a3 <- array(0, c(2L, 2L, 2L)); a3[1L, 1L, -return(19)] <- 9; 7 }
g12 <- function() { y <- list(1, 2); for (i in 1:3) y[[if (i == 2L) return(i * 10L) else 1L]] <- i; 7 }
h1 <- function(x) { if (x > 99L) id(1, 2); y <- list(1, 2); y[[return(21)]] <- 1; 7 }
h2 <- function(x) { if (x > 99L) id(1, 2); y <- list(1, list(2)); y[[return(22)]][[1L]] <- 9L; 7 }
h3 <- function(x) { if (x > 99L) id(1, 2); mm <- matrix(0, 2L, 2L); mm[1L, return(23)] <- 9; 7 }
for (k in 1:2) {
  r(print(f())); r(print(g1())); r(print(g2())); r(print(g3())); r(print(g4())); r(print(g5()))
  r(print(g6(TRUE))); r(print(g6(FALSE))); r(print(g7())); r(print(g8())); r(print(g9()))
  r(print(g10())); r(print(g11())); r(print(g12()))
  r(print(h1(1L))); r(print(h2(1L))); r(print(h3(1L)))
}
# a loop, `break`, `next`, `switch` and calls in the dead code after the
# `return` in the index (pass 1 walks only the code it reaches; a loop's
# end that only a `break` reaches follows the loop's closing GOTO)
a1 <- function(k = 1L) { x <- list(1, 2); x[[{ return(5); repeat { if (k > 3) break }; k }]] <- 1; 7 }
a2 <- function(k = 1L) { x <- list(1, 2); x[[{ return(6); for (j in 1:3) if (j == 2L) next; k }]] <- 1; 7 }
a3 <- function(k = 1L) { x <- list(1, 2); x[[{ return(7); while (k < 3) { k <- k + 1L; if (k == 2L) next }; k }]] <- 1; 7 }
a4 <- function(k = 1L) { x <- list(1, 2); x[[{ return(8); repeat { switch(k, break, next, 3) }; k }]] <- 1; 7 }
a5 <- function(k = 1L) { x <- list(1, 2); x[[{ return(9); repeat { sqrt(break) }; k }]] <- 1; 7 }
a6 <- function(k = 1L) { x <- list(1, 2); x[[{ return(10); repeat { k <- if (k > 3) break else k + 1L }; k }]] <- 1; 7 }
a7 <- function(k = 1L) { m <- matrix(0, 2, 2); m[1L, { return(11); repeat { if (k > 3) break }; k }] <- 1; 7 }
a8 <- function(k = 1L) { x <- list(1, 2); x[[repeat return(12)]] <- 1; 7 }
a9 <- function(k = 1L) { x <- list(1, 2); x[[{ if (k < 50L) return(13); repeat { if (k > 3) break }; k }]] <- 1; 7 }
# a loop whose closing GOTO nothing reaches (every path `next`s), and
# nested loops sharing a head: the walk finds each loop's end from its
# head (the closing GOTO's expression is the loop's call)
b1 <- function() { y <- list(1, 2); y[[{ return(14); repeat { next }; 1 }]] <- 9; y }
b2 <- function() { y <- list(1, 2); i <- 0L; y[[repeat { i <- i + 1L; if (i > 3L) return(i); next }]] <- 9; y }
b3 <- function() { y <- list(1, 2); y[[repeat repeat return(15)]] <- 9; y }
b4 <- function(k = 1L) { y <- list(1, 2); y[[repeat { repeat { if (k > 0L) return(16) else break }; next }]] <- 9; y }
b5 <- function(k = 1L) { y <- list(1, 2); y[[{ return(17); while (k < 3L) { if (k > 0L) next else next } }]] <- 9; y }
# a dead loop whose last instruction before its end is a `next` out of
# a complex assignment's value (a for's sequence: no loop context of its
# own), inside a loop with a context; and complex assignments nested in
# the dead code
c1 <- function(c = FALSE) { y <- list(1, 2); O <- list(); repeat { if (c) eval(1); y[[{ return(18); repeat { O[[1L]] <- for (i in next) 1 }; 1 }]] <- 9 }; 7 }
c2 <- function() { y <- list(1, 2); y[[{ return(19); y[[repeat next]] <- 1; 1 }]] <- 9; y }
c3 <- function() { y <- list(1, 2); mm <- matrix(0, 2, 2); y[[{ return(20); mm[{ repeat next }, { return(21); repeat next }] <- 1; 1L }]] <- 9; y }
for (k in 1:2) {
  r(print(a1())); r(print(a2())); r(print(a3())); r(print(a4())); r(print(a5()))
  r(print(a6())); r(print(a7())); r(print(a8())); r(print(a9()))
  r(print(b1())); r(print(b2())); r(print(b3())); r(print(b4())); r(print(b5()))
  r(print(c1())); r(print(c2())); r(print(c3()))
}
# every path of the index returns: each arm of a `switch`, and a loop with
# a context inside the index, whose RETURN is RETURNJMP
d1 <- function(x) { y <- list(1, 2, 3); y[[switch(x, a = return(1L), b = return(2L), return(3L))]] <- 3L; 9 }
d2 <- function() { y <- list(1, 2, 3); n <- 0; y[[repeat { n <- n + 1; if (n < 3) id(next); return(n) }]] <- 1; 9 }
d3 <- function() { y <- list(1, 2, 3); y[[for (i in 1:3) { if (i < 2) id(next); return(i * 100) }]] <- 1; 9 }
for (k in 1:2) {
  for (x in c("a", "b", "c")) r(print(d1(x)))
  r(print(d2())); r(print(d3()))
}
# the index's only RETURN dead in cmp.R's byte code (after a loop that
# only an error leaves), and RETURNs that constant folding drops: the
# step owns the code or not as V2 does, which compiles each `return`
e1 <- function() { y <- list(1, 2); n <- 0; y[[{ repeat { n <- n + 1; if (n > 2) stop("out") }; return(99) }]] <- 1; 7 }
e2 <- function(c) { y <- list(1, 2); n <- 0; y[[if (c) 1 else { repeat { n <- n + 1; if (n > 2) stop("out") }; return(99) }]] <- 5; y }
e3 <- function(c) { y <- list(1, 2); y[[{ repeat { for (i in 1:2) break; if (c) stop("s") }; return(5) }]] <- 3; y }
e4 <- function(c) { y <- list(1, 2); y[[{ while (TRUE) { if (c) stop("s") }; return(7) }]] <- 3; y }
e5 <- function() { y <- list(1, 2); y[[if (FALSE) return(5) else 1]] <- 2; y }
e6 <- function() { y <- list(1, 2); y[[if (TRUE) 2 else return(5)]] <- 3; y }
for (k in 1:2) {
  r(print(e1())); r(print(e2(TRUE))); r(print(e2(FALSE))); r(print(e3(TRUE))); r(print(e4(TRUE)))
  r(print(e5())); r(print(e6()))
}
# a `break` first in an index's code (a dead RETURN after it): it carries
# no value, so the index's code begins at its loop and holds the RETURN
mx <- matrix(1:4, 2)
f1 <- function() { y <- list(1, 2); y[[{ repeat { break; return(1) }; 2 }]] <- 2; y }
f2 <- function() { mx[(1), { repeat { break; return(1) }; 2 }] <- 0L; mx }
f3 <- function() { mx[{ repeat { break; return(1) }; 2 }, (1)] <- 0L; mx }
f4 <- function() { y <- list(1, 2); y[[{ repeat { (break); return(1) }; 2 }]] <- 2; y }
f5 <- function() { y <- list(1, 2); y[[{ repeat { if (TRUE) break; return(1) }; 2 }]] <- 2; y }
f6 <- function() { y <- list(1, 2); y[[{ repeat { break; z <- list(1); z[[return(1)]] <- 3 }; 2 }]] <- 2; y }
f7 <- function() { y <- list(list(1), 2); y[[1]][[{ repeat { break; return(1) }; 1 }]] <- 2; y }
f8 <- function() { y <- list(1, 2); y[{ repeat { break; return(1) }; 2 }] <- 2; y }
f9 <- function() { mx[(1), (2), { repeat { break; return(1) }; TRUE }] <- 0L; mx }
f10 <- function() { y <- list(1, 2); for (i in 1:2) y[[{ repeat { break; return(1) }; 2 }]] <- i; y }
for (k in 1:2) {
  r(print(f1())); r(print(f2())); r(print(f3())); r(print(f4())); r(print(f5()))
  r(print(f6())); r(print(f7())); r(print(f8())); r(print(f9())); r(print(f10()))
}
# the value of a complex assignment an index returns: visible, as its
# load left it (bcEval's DECLNKSTK keeps it)
wv <- function(f) r(cat(deparse(withVisible(f())), "\n"))
v1 <- function() { y <- list(1, 2); z <- list(1); y[[return(z[[1]] <- 9)]] <- 5; y }
v2 <- function() { y <- list(1, 2); z <- list(1); y[[return(z$a <- 9)]] <- 5; y }
v3 <- function() { y <- list(1, 2); z <- list(1); y[[return(names(z) <- "a")]] <- 5; y }
v4 <- function() { y <- list(1, 2); z <- list(1); y[[return(attr(z, "a") <- 9)]] <- 5; y }
v5 <- function() { y <- list(1, 2); z <- list(1); y[[return({ invisible(3); z$a <- 9 })]] <- 5; y }
v6 <- function() { y <- list(1, 2); z <- new.env(); y[[return({ invisible(3); z$a <- 9 })]] <- 5; y }
# a builtin getter's or setter's call leaves R_Visible as the builtin
# does (bcEval's GETTER_CALL and SETTER_CALL: no PRIMPRINT)
v7 <- function() { y <- list(1, 2); z <- list(1); y[[return(attr(z, "a") <- invisible(9))]] <- 5; y }
v8 <- function() { y <- list(1, 2); z <- list(1); y[[return(names(z) <- invisible("a"))]] <- 5; y }
v9 <- function() { z <- list(1); return(attr(z, "a") <- invisible(9)) }
v10 <- function() { z <- list(a = list(1)); return(attr(z$a, "b") <- invisible(9)) }
# an index's code sets R_Visible as bcEval's loads and operators do, and
# the builtin getter and setter after it leave it
v11 <- function() { i <- 1L; z <- c(u = 1, v = 2); return(names(z)[i + 0L] <- invisible("a")) }
v12 <- function() { z <- c(u = 1, v = 2); return(names(z)[(1)] <- invisible("a")) }
v13 <- function() { i <- 1L; z <- list(a = c(u = 1)); return(attr(z, "a")[i + 0L] <- invisible(9)) }
v14 <- function() { w <- list(1); z <- list(1, 2); return(z[[names(w) <- "1"]] <- invisible(9)) }
v15 <- function() { i <- 1L; z <- list(1, 2); return(z[[i + 0L]] <- invisible(9)) }
v16 <- function() { m <- matrix(1:4, 2); return(dim(m)[{ 1 }] <- invisible(2L)) }
v17 <- function() { z <- c(u = 1, v = 2); return(names(z)[repeat break] <- invisible("a")) }
v18 <- function() { z <- c(u = 1, v = 2); return(names(z)[switch(1, 1, 2)] <- invisible("a")) }
for (k in 1:3) {
  wv(v1); wv(v2); wv(v3); wv(v4); wv(v5); wv(v6); wv(v7); wv(v8); wv(v9); wv(v10)
  wv(v11); wv(v12); wv(v13); wv(v14); wv(v15); wv(v16); wv(v17); wv(v18)
}
