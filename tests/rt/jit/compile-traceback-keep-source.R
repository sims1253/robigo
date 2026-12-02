# .Internal(traceback()) from a call evaluated by eval() of an expression
# kept with its source, the JIT off: the calls of the records (eval's own
# and the function's), as R_GetTraceback lists them (Sol's round-2 probe:
# a store of R_Srcref before S3 made robigo-rt refuse it). Required with
# the JIT's compiles by cmp.R too.
compiler::enableJIT(0L)
f <- function() length(.Internal(traceback(0L)))
print(eval(parse(text = "f()", keep.source = TRUE)))
g <- function() .Internal(traceback(0L))[[1L]]
print(eval(parse(text = "g()", keep.source = TRUE)))
