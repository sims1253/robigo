# The JIT's routing: a write in base after unlockBinding counts as a change
# that can alter a compile when the binding's value before or after it is
# function-like. A lazy-load promise of base that has been forced is judged
# by its value: rewriting `letters` after reading it keeps f's compile
# V2's. One not forced yet may hold a function, so writing `month.name`
# without reading it first hands g's compile off (entry-point). GNU R
# prints the same either way.
options(keep.source = FALSE)
f <- function(x) { for (i in 1L) NULL; x + 1L }
v <- get("letters", baseenv())
unlockBinding("letters", baseenv())
assign("letters", v, envir = baseenv())
lockBinding("letters", baseenv())
print(f(41L))
g <- function(x) { for (i in 1L) NULL; x + 2L }
unlockBinding("month.name", baseenv())
assign("month.name", "replaced", envir = baseenv())
lockBinding("month.name", baseenv())
print(g(40L))
print(letters[1:3])
