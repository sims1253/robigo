# The JIT's routing: a class on the formals list of the closure being
# compiled. function() takes the pairlist as it is, and cmp.R's funEnv
# calls names(forms) and c(forms, body) on it (cmp.R:388), so the class's
# names method runs at the compile. The routing's scan of the code takes
# the formals list itself, and hands off (dispatch).
options(keep.source = FALSE)
hits <- 0L
names.myformals <- function(x) {
  hits <<- hits + 1L
  names(unclass(x))
}
fm <- as.pairlist(alist(x = ))
class(fm) <- "myformals"
f <- eval(call("function", fm, quote(x + 1L)))
hits <- 0L
print(f(41L))
print(f(41L))
print(f(41L))
cat("names.myformals ran:", hits > 0L, "\n")
