# The JIT's routing: a body symbol whose name is invalid in the native
# encoding ("\xff" in a UTF-8 locale). cmp.R's cmpSym calls is.ddsym, a
# grep that warns on the invalid name (input string 1 is invalid), so
# robigo-rt hands off (warning): cmp.R compiles with the warning shown.
options(keep.source = FALSE, warn = 1)
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(as.name("\xff")) else x + 1L }))
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
cat(typeof(.Internal(bodyCode(f))), "\n")
