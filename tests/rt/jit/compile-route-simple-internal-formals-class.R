# The JIT's routing: a simple internal's definition (safeBaseInternals'
# atan2, found in a frame named package:base) whose formals list has a
# class: simpleFormals calls names() and as.list() on formals(def)
# (cmp.R:2515), so the class's names method runs while cmp.R compiles f's
# call of it. The routing hands off (dispatch) where cmp.R reads them.
options(keep.source = FALSE)
seen <- character()
via <- function() {
  for (cl in sys.calls()) if (identical(cl[[1L]], quote(simpleFormals))) return(TRUE)
  FALSE
}
names.myformals <- function(x) {
  if (via()) seen <<- c(seen, "names")
  names(unclass(x))
}
ge <- globalenv()
attr(ge, "name") <- "package:base"
fm <- as.pairlist(alist(y = , x = ))
class(fm) <- "myformals"
atan2 <- eval(call("function", fm, quote(.Internal(atan2(y, x)))))
f <- function(a, b) { for (i in 1L) NULL; atan2(a, b) }
print(f(1, 2))
print(f(1, 2))
print(f(1, 2))
cat("simpleFormals dispatched:", paste(unique(seen), collapse = " "), "\n")
