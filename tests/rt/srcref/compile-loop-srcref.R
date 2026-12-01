# INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the 2026-12-02
# tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md): recorded, not
# ratcheted. GNU R passes tryCompile the srcref of the statement running
# (R_compileExpr's R_getCurrentSrcref: R_Srcref, or bcEval's srcrefsIndex);
# robigo-rt passes NULL until S3 lands R_Srcref's writers and readers
# together.
# eval() of a parsed expression vector kept with its source sets R_Srcref
# to each element's srcref (do_eval), so a top-level loop evaluated so is
# compiled with its own; at the top level of a script without kept source
# it is NULL. A replaced tryCompile shows it.
ns <- asNamespace("compiler")
orig <- get("tryCompile", envir = ns)
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  print(class(srcref))
  if (!is.null(srcref)) print(as.integer(srcref)[c(1L, 3L)])
  orig(e, env, options, srcref)
}, envir = ns)
eval(parse(text = "s <- 0\nfor (i in 1:3) s <- s + i\nprint(s)", keep.source = TRUE))
for (i in 1:2) NULL
