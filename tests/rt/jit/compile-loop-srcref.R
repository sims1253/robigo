# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# R_compileAndExecute passes tryCompile the current srcref
# (R_getCurrentSrcref): eval() of a parsed expression vector kept with its
# source sets R_Srcref to each element's srcref (do_eval), so a top-level
# loop evaluated so is compiled with its own; at the top level of a script
# without kept source it is NULL. A replaced tryCompile shows it.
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
