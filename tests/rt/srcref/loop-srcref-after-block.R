# INTERIM(S3), step 6 of the council's ruling of 2026-12-01 (the 2026-12-02
# tiebreak; docs/ledger/g3/2026-11-23-srcref-s1.md): recorded, not
# ratcheted. GNU R passes tryCompile the srcref of the statement running
# (R_compileExpr's R_getCurrentSrcref: R_Srcref, or bcEval's srcrefsIndex);
# robigo-rt passes NULL until S3 lands R_Srcref's writers and readers
# together.
# B2 probe f: do_begin leaves R_Srcref R_NilValue when a block ends
# (eval.c:2996); it does not put the old value back. A loop compiled after a
# block has ended, in the same expression-vector element, gets NULL.
options(keep.source = TRUE)
ev <- function(txt) parse(text = txt, keep.source = TRUE)
ns <- asNamespace("compiler"); orig <- ns$tryCompile
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("tryCompile's srcref:", if (is.null(srcref)) "NULL" else paste("line", as.integer(srcref)[1]), "\n")
  orig(e, env, options, srcref)
}, ns)
cat("A after a block in the condition: "); eval(ev("1\nif ({ TRUE }) for (i in 1) NULL"))
cat("B after a block, then in a block: "); eval(ev("{\n  { 1 }\n  for (i in 1) NULL\n}")[[1]])
cat("C a block's last statement:       "); eval(ev("1\n{\n  2\n  for (i in 1) NULL\n}"))
cat("D empty block first:              "); eval(ev("1\nif (is.null({})) for (i in 1) NULL"))
