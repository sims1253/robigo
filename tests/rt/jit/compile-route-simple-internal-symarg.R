# The JIT's routing: a simple internal's definition whose .Internal call's
# argument is a symbol: is.simpleInternal's `icall[[1]]` refuses it
# ("object of type 'symbol' is not subsettable", cmp.R:2553), and the
# compile stops. The routing hands off (stop): cmp.R runs and fails, GNU R
# leaves f uncompiled, and the finalizer runs during that run, before f's
# value prints.
options(keep.source = FALSE)
ge <- globalenv()
attr(ge, "name") <- "package:base"
atan2 <- function(y, x) .Internal(y)
f <- function(a, b) { for (i in 1L) NULL; if (a > 100) atan2(a, b) else a + b }
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1, 2))
cat("after first\n")
print(f(1, 2))
cat("after second\n")
