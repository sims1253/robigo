# INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the 2026-12-02
# tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md): recorded, not
# ratcheted. GNU R passes tryCompile the srcref of the statement running
# (R_compileExpr's R_getCurrentSrcref: R_Srcref, or bcEval's srcrefsIndex);
# robigo-rt passes NULL until S3 lands R_Srcref's writers and readers
# together.
# A block whose srcref attribute was removed, in an expression vector kept
# with its source: do_begin sets R_Srcref from the block's own srcrefs
# (getSrcref(getBlockSrcrefs(call), i)), none, so its loop gets NULL, not
# the element's.
ns <- asNamespace("compiler"); orig <- ns$tryCompile
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("tryCompile's srcref:", if (is.null(srcref)) "NULL" else paste("line", as.integer(srcref)[1]), "\n")
  orig(e, env, options, srcref)
}, ns)
ex <- parse(text = "1\n{\n  2\n  for (i in 1) NULL\n}", keep.source = TRUE)
attr(ex[[2]], "srcref") <- NULL
eval(ex)
