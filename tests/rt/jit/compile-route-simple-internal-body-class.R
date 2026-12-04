# The JIT's routing: a simple internal's definition (safeBaseInternals'
# atan2, found in a frame named package:base) whose body has a class:
# is.simpleInternal calls length() and [[ on body(def) (cmp.R:2545), so
# the class's length method runs while cmp.R compiles f's call of it. The
# routing hands off (dispatch) where cmp.R reads the body.
options(keep.source = FALSE)
seen <- character()
via <- function() {
  for (cl in sys.calls()) if (identical(cl[[1L]], quote(is.simpleInternal))) return(TRUE)
  FALSE
}
length.mybody <- function(x) {
  if (via()) seen <<- c(seen, "length")
  length(unclass(x))
}
ge <- globalenv()
attr(ge, "name") <- "package:base"
atan2 <- function(y, x) .Internal(atan2(y, x))
b <- body(atan2)
class(b) <- "mybody"
body(atan2) <- b
f <- function(a, b) { for (i in 1L) NULL; atan2(a, b) }
print(f(1, 2))
print(f(1, 2))
print(f(1, 2))
cat("is.simpleInternal dispatched:", paste(unique(seen), collapse = " "), "\n")
