# cmp.R's checkSkipLoopCntxt (cmp.R:1943) walks a call whose function is
# not a symbol whole, its function included (checkSkipLoopCntxtList(e, ...),
# not e[-1]): a `break` in the function's expression gives the loop a
# context. A string as the function is no name there: a hand-built
# "next"(f()) gives none. V2 decides both as cmp.R does (cenv.rs
# skip_loop_context); the witness (ROBIGO_JIT_WITNESS) compares the two
# compilers' code of each.
options(keep.source = FALSE)
f1 <- function() {
    i <- 0L
    repeat (if (i > 2L) break else function(x) i <<- i + x)(1L)
    i
}
print(f1())
print(f1())
# (a call parsed as "next"(f()) has the symbol `next` as its function:
# the string is put in by hand)
f2 <- function(n) {
    if (n < 0L) repeat g(f())
    n + 1L
}
b <- body(f2)
b[[2L]][[3L]][[2L]] <- as.call(list("next", quote(f())))
body(f2) <- b
print(body(f2)[[2L]])
print(f2(1L))
print(f2(2L))
