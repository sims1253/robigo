# Recorded, not ratcheted: a case of the JIT's compiles by cmp.R
# (ROBIGO_RT_COMPILER=always, rt-ci's step, which requires it; the
# council's ruling of 2026-12-01, point 9). At the default
# ROBIGO_RT_COMPILER=v2 robigo-rt's Rust compiler compiles the loop and
# tryCompile is not called.
# R_compileExpr calls tryCompile with four arguments, the expression, its
# environment, NULL options and the current srcref, which is NULL for a
# loop at a script's top level (no kept source) and for an expression
# parsed without it. A replaced tryCompile shows them.
ns <- asNamespace("compiler")
orig <- get("tryCompile", envir = ns)
unlockBinding("tryCompile", ns)
assign("tryCompile", function(e, env, options, srcref) {
  cat("args:", nargs(), "env global:", identical(env, globalenv()),
      "options NULL:", is.null(options), "srcref NULL:", is.null(srcref), "\n")
  orig(e, env, options, srcref)
}, envir = ns)
for (i in 1:2) NULL
eval(parse(text = "for (i in 1:2) NULL", keep.source = FALSE))
