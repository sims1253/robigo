# The JIT's routing: a `{` body whose srcref attribute is a classed list.
# cmp.R's srcref reads take its length, which dispatches on the class, so
# the compile goes to cmp.R (tests/rt/jit-handoffs.txt: srcref) and the
# method runs once, as in GNU R.
options(keep.source = FALSE)
f <- function(x) { x + 1L; x + 2L }
b <- body(f)
attr(b, "srcref") <- structure(list(NULL, NULL, NULL), class = "review_block")
body(f) <- b
length.review_block <- function(x) { cat("length.review_block\n"); length(unclass(x)) }
for (i in 1:3) print(f(i))
