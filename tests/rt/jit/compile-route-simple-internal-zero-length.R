# The JIT's routing: a simple internal's definition whose .Internal call's
# argument is character(0): is.simpleInternal's `icall[[1]]` is out of
# bounds (cmp.R:2553), and the compile stops. The routing hands off
# (stop): cmp.R runs and fails, GNU R leaves f uncompiled, and the
# finalizer runs during that run, before f's value prints.
options(keep.source = FALSE)
ge <- globalenv()
attr(ge, "name") <- "package:base"
atan2 <- function(y, x) NULL
body(atan2) <- as.call(list(as.name(".Internal"), character(0)))
f <- function(a, b) { for (i in 1L) NULL; if (a > 100) atan2(a, b) else a + b }
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1, 2))
cat("after first\n")
print(f(1, 2))
cat("after second\n")
