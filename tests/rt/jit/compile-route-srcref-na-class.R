# The JIT's routing: a `{` block's srcref of class NA_character_. GNU R
# names the method for an NA class entry `length.NA` (objects.c:498), so
# extractSrcref's length() runs it. A srcref of any class but GNU R's own
# hands off where the code is scanned (tests/rt/jit-handoffs.txt: srcref).
options(keep.source = FALSE)
length.NA <- function(x) {
  cat("length.NA ran\n")
  0L
}
f <- function(x) { x + 1L }
b <- body(f)
attr(b, "srcref") <- structure(list(NULL, NULL), class = NA_character_)
body(f) <- b
print(f(41L))
print(f(41L))
print(f(41L))
