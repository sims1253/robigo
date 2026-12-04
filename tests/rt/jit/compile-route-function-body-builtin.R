# The JIT's routing: function() with a builtin (sum) as its body. cmp.R
# compiles the body into a code object whose constant is the builtin, and
# MAKECLOSURE accepts any code-object body; the closure deparses with the
# builtin as its body, in every call.
options(keep.source = FALSE)
show <- function(f) for (k in 1:3) cat(tryCatch(deparse(f(1)), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
g <- as.call(list(as.name("function"), NULL, sum))
f1 <- eval(bquote(function(x) .(g)))
f2 <- eval(bquote(function(x) { for (i in 1L) NULL; .(g) }))
show(f1); show(f2)
