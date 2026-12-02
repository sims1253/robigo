# The JIT's routing: under options(warnPartialMatchArgs = TRUE), checkCall's
# match.call(def, call) (cmp.R:1244-1262) warns of a partial argument name
# in a call it does not inline, at the compile, so the compile goes to
# cmp.R; the call warns again each time it runs.
options(warnPartialMatchArgs = TRUE, warn = 1)
g <- function(value) value
f <- function() { for (i in 1) NULL; g(val = 1) }
print(f()); print(f())
