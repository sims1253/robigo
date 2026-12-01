# INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the 2026-12-02
# tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md): recorded, not
# ratcheted. GNU R passes tryCompile the srcref of the statement running
# (R_compileExpr's R_getCurrentSrcref: R_Srcref, or bcEval's srcrefsIndex);
# robigo-rt passes NULL until S3 lands R_Srcref's writers and readers
# together.
# B2 probe e: tryCompile's srcref argument, seen by a replaced
# compiler:::tryCompile (the ruling's point 3 names replaced entry points).
options(keep.source = TRUE)
ev <- function(txt) parse(text = txt, keep.source = TRUE)
ns <- asNamespace("compiler"); orig <- ns$tryCompile
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("tryCompile's srcref:", if (is.null(srcref)) "NULL" else paste("line", as.integer(srcref)[1]), "\n")
  orig(e, env, options, srcref)
}, ns)
cat("A loop, statement 3 of a block: "); eval(ev("{\n  1\n  for (i in 1) NULL\n}")[[1]])
cat("B loop, element 2 of a vector:  "); eval(ev("1\nfor (i in 1) NULL"))
f <- eval(ev("function() {\n  1\n  2\n  while (FALSE) NULL\n}")[[1]])
g <- function() { h <- f; environment(h) <- environment(); h() }
cat("C loop in a closure run as AST: "); g()
cat("D loop in a call's argument:    "); eval(ev("{\n  1\n  identity(for (i in 1) NULL)\n}")[[1]])
