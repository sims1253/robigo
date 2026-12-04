# The JIT's routing: an attached environment whose `name` attribute has a
# class: getInlineInfo's packFrameName dispatches `==` (cmp.R:1366), so the
# read hands the compile off (dispatch) to cmp.R.
options(keep.source = FALSE)
hits <- 0L
`==.framename` <- function(e1, e2) {
  hits <<- hits + 1L
  unclass(e1) == unclass(e2)
}
e <- attach(NULL, name = "package:mine")
assign("g", function(x) x, e)
attr(e, "name") <- structure("package:mine", class = "framename")
f <- function(x) g(x) + 1L
hits <- 0L
print(f(41L))
print(f(41L))
print(f(41L))
cat("==.framename ran:", hits > 0L, "\n")
