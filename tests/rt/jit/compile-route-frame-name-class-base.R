# The JIT's routing: base's environment with a `name` attribute of a class
# (Ops method): getInlineInfo's packFrameName of base dispatches `==`
# (cmp.R:1366), so the read hands the compile off (dispatch) to cmp.R.
options(keep.source = FALSE)
hits <- 0L
Ops.framename <- function(e1, e2) {
  hits <<- hits + 1L
  get(.Generic)(unclass(e1), unclass(e2))
}
e <- baseenv()
attr(e, "name") <- structure("base", class = "framename")
f <- function(x) x + 1L
hits <- 0L
print(f(41L))
print(f(41L))
print(f(41L))
cat("Ops.framename ran:", hits > 0L, "\n")
