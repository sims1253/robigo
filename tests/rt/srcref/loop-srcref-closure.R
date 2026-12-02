# INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the 2026-12-02
# tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md): recorded, not
# ratcheted. GNU R passes tryCompile the srcref of the statement running
# (R_compileExpr's R_getCurrentSrcref: R_Srcref, or bcEval's srcrefsIndex);
# robigo-rt passes NULL until S3 lands R_Srcref's writers and readers
# together.
# A top-level loop's promise forced inside a closure with kept source: the
# closure's statement running gives the srcref (line 4), as the AST sets
# it (do_begin, first call), and as bcEval's srcrefsIndex gives it once
# the JIT compiled the closure (second and third calls).
ns <- asNamespace("compiler"); orig <- ns$tryCompile
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("tryCompile's srcref:", if (is.null(srcref)) "NULL" else paste("lines", as.integer(srcref)[1], as.integer(srcref)[3]), "\n")
  orig(e, env, options, srcref)
}, ns)
f14b <- eval(parse(text = "function(x) {\n  1\n  2\n  x\n}", keep.source = TRUE)[[1]])
for (k in 1:3)
  eval(parse(text = "{\n  1\n  f14b(for (i in 1) NULL)\n}", keep.source = TRUE)[[1]])
