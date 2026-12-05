# A closure's body code run bare, before and after the closure runs:
# `do.call` of `.Internal(bodyCode(f))` (the value an argument), `eval` of
# it, a promise of it, a call holding it, and compiled code closed over
# as a function's body. bcEval's RETURN in the index ends the bcEval that
# runs the code, whatever runs it: the translation runs the assignment's
# plan in a record that RETURN ends, with or without the closure's formals.
options(keep.source = FALSE)
y <- list(1, 2)
f2 <- compiler::cmpfun(function() { y <- list(1, 2); y[[return(6)]] <- 1; 7 })
b2 <- .Internal(bodyCode(f2))
h2 <- function() { v <- do.call(identity, list(b2)); v + 100 }
print(h2()); print(h2())
print(f2()); print(f2())
print(h2()); print(h2())
print(do.call(identity, list(b2)))
for (k in 1:2) { v <- eval(b2); cat("k", k, "v", v, "\n") }
h3 <- function() { do.call(delayedAssign, list("p", b2)); v <- p; v + 200 }
print(h3()); print(h3())
h4 <- function() { cl <- as.call(list(as.name("identity"), b2)); v <- eval(cl); v + 300 }
print(h4()); print(h4())
fi <- compiler::cmpfun(function(k) { y <- list(1, 2); y[[if (k == 2L) return(invisible(k)) else 1L]] <- 1; k + 10L })
print(withVisible(fi(1L))); print(withVisible(fi(2L)))
bi <- .Internal(bodyCode(fi))
hi <- function(k) withVisible(do.call(identity, list(bi)))
print(hi(1L)); print(hi(2L))
bc <- compiler::compile(quote({ y <- list(1, 2); y[[return(8)]] <- 1; 7 }))
print(do.call(identity, list(bc)))
g3 <- .Internal(bcClose(NULL, bc, globalenv()))
print(g3()); print(g3())
print(do.call(identity, list(bc)))
w <- function() { on.exit(cat("w exit\n")); v <- g3(); v + 1000 }
print(w()); print(w())
cat("end\n")
