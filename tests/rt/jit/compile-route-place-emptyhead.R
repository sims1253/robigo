# The JIT's routing: an assignment whose place is a call with an empty
# function position. cmp.R's walk meets the empty symbol (mayCallBrowser's
# fun <- e[[1]]) and stops: one rule wherever the body walk meets an empty
# head. GNU R leaves f uncompiled, and the finalizer runs during that run.
options(keep.source = FALSE)
EL <- list(quote(expr = ))
pl <- as.call(c(EL, list(quote(y))))
f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(as.call(list(as.name("<<-"), pl, 1))) else x + 1L }))
invisible(gc())
local({ e <- new.env(); reg.finalizer(e, function(e) cat("finalized\n")); NULL })
cat("before\n")
print(f(1L))
cat("after first\n")
print(f(1L))
cat(typeof(.Internal(bodyCode(f))), "\n")
