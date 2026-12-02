# `return` in a loop evaluated in the global environment, which GNU R
# compiles alone (do_for's R_compileAndExecute): cmp.R's RETURN (no
# context) ends the loop's code, and the code after the loop runs;
# RETURNJMP (a promise, a loop with a context) finds eval's context, or
# none (C1 round 10, Fable's n06, n07, n11, n12).
options(keep.source = FALSE)
id <- function(v) v
show <- function(tag, f) for (k in 1:3) cat(tag, tryCatch({ w <- withVisible(f()); paste(if (w$visible) "V" else "I", deparse(w$value)) }, error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
G <- function(e) eval(e, globalenv())
show("r1", function() G(quote({ repeat { return(1) }; 2 })))
show("r2", function() G(quote({ for (i in 1:3) if (i == 2L) return(i); "after" })))
show("r3", function() G(quote({ n <- 0L; while (n < 5L) { n <- n + 1L; if (n == 3L) return(invisible(n)) }; n })))
show("r4", function() G(quote(for (i in 1:3) return(i))))
show("r5", function() G(quote({ for (i in 1:3) { id(1); return(i) }; "after" })))
show("r6", function() G(quote({ for (i in 1:3) { c(if (i > 5L) break); return(i) }; "after" })))
show("r7", function() G(quote({ for (i in 1:3) { eval(quote(1)); return(i) }; "after" })))
show("r8", function() G(quote({ for (i in 1:3) { id(return(i)) }; "after" })))
show("r9", function() G(quote({ for (i in 1:3) { for (k in 1:2) return(k); cat("inner done\n") }; "after" })))
show("r10", function() G(quote({ repeat { (function() return(1))(); break }; "after" })))
show("r11", function() G(quote({ for (i in 1:2) local(return(i)); "after" })))
show("r12", function() G(quote({ for (i in 1:2) tryCatch(return(i), error = function(e) 0); "after" })))
show("r13", function() G(quote({ for (i in 1:2) { x <- return(i) }; "after" })))
show("r14", function() G(quote({ for (i in 1:2) c(return(i)); "after" })))
show("r15", function() G(quote({ for (i in 1:2) if (return(i)) 1; "after" })))
show("r16", function() G(quote({ for (i in return(5)) 1; "after" })))
show("r17", function() G(quote({ for (i in 1:2) return(); "after" })))
show("r18", function() G(quote({ for (i in 1:2) switch(1L, return(i)); "after" })))
show("r19", function() G(quote({ for (i in 1:2) (return(i)); "after" })))
show("r20", function() G(quote({ for (i in 1:2) { on.exit(cat("")); return(i) }; "after" })))
show("r21", function() G(quote({ for (i in 1:2) -return(i); "after" })))
show("r22", function() G(quote({ for (i in 1:2) sqrt(return(i)); "after" })))
show("r23", function() G(quote({ for (i in 1:2) { if (i > 5L) id(break); return(i) }; "after" })))
show("r24", function() G(quote({ while ({ return(3) }) 1; "after" })))
f <- function() eval(quote({ repeat { return(1) }; 2 }), globalenv())
print(f()); print(f()); print(f())
g <- function() evalq({ for (i in 1:3) if (i == 2L) return(i); "after" }, globalenv())
print(g()); print(g()); print(g())
# at the script's top level
for (i in 1:3) { cat("i =", i, "\n"); if (i == 2L) return(invisible()) }
cat("after\n")
