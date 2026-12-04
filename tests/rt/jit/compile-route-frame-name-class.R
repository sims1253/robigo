# The JIT's routing: a frame's `name` attribute of a class. getInlineInfo
# compares packFrameName(frame) (cmp.R:1366, sub() keeps the class) with
# the package's name, and `==` dispatches to the class's method, which is
# R code: V2 reads the attribute through cenv's readers, which hand an
# object off (dispatch), so the compile goes to cmp.R. Here the global
# environment's.
options(keep.source = FALSE)
hits <- 0L
`==.framename` <- function(e1, e2) {
  hits <<- hits + 1L
  unclass(e1) == unclass(e2)
}
g <- function(x) x
e <- globalenv()
attr(e, "name") <- structure("R_GlobalEnv", class = "framename")
f <- function(x) g(x) + 1L
hits <- 0L
print(f(41L))
print(f(41L))
print(f(41L))
cat("==.framename ran:", hits > 0L, "\n")
