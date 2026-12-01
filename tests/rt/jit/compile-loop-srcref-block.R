# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# The srcref a top-level loop's compile gets (R_compileExpr's
# R_getCurrentSrcref, which a replaced tryCompile prints) is R_Srcref's:
# each statement's of a block (do_begin), through nested blocks, the
# block's statement for a loop inside an `if`, each element's of an
# expression vector (do_eval), and NULL at a script's top level and for an
# expression parsed without its source, also after an error left an
# eval() of a block.
ns <- asNamespace("compiler")
orig <- get("tryCompile", envir = ns)
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("srcref:", if (is.null(srcref)) "NULL" else as.integer(srcref)[c(1L, 3L)], "\n")
  orig(e, env, options, srcref)
}, envir = ns)
code <- "{
  for (i in 1:2) NULL
  while (FALSE) NULL
  {
    x <- 1
    repeat break
  }
  if (TRUE)
    for (j in 1) NULL
}
for (k in 1:2) NULL"
eval(parse(text = code, keep.source = TRUE))
r <- try(eval(parse(text = "{\n  stop(\"leave\")\n}", keep.source = TRUE)), silent = TRUE)
cat(class(r), "\n")
for (i in 1:2) NULL
eval(parse(text = "for (i in 1:2) NULL", keep.source = FALSE))
