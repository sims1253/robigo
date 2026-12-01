# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# At optimize 3 GNU R keeps the code, whose unguarded inline of `abs` does
# not see the attached `abs` at the second call.
invisible(compiler::enableJIT(2))
invisible(compiler::setCompilerOptions(optimize = 3))
attach(list(abs = function(x) 99), name = "package:base", warn.conflicts = FALSE)
f <- function(x) abs(x)
print(f(-7))
print(f(-7))
