# The JIT's routing: attr(f, "srcref") in cmp.R partly matches a
# "srcref_suffix" attribute (attr's unique prefix match) and takes its
# value as the srcref, warning or not. robigo-rt's compiler does not read
# it so, so f's compile goes to cmp.R (tests/rt/jit-handoffs.txt: srcref);
# g's body is a `{`, whose own srcref cmp.R reads instead, so g's compile
# stays robigo-rt's.
options(keep.source = FALSE)
f <- function(x) x + 1L
attr(f, "srcref_suffix") <- 1:8
print(f(1L))
print(f(2L))
print(f(3L))
g <- function(x) { x + 1L; x + 2L }
attr(g, "srcref_suffix") <- 1:8
print(g(1L))
print(g(2L))
