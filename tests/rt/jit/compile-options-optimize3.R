# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# compilerOptions' optimize = 3 inlines base's functions without level 2's
# guard (cmp.R:getInlineInfo, "global" and optimize >= 3), so a sqrt
# defined after the compile is not seen: GNU R calls base's sqrt in the
# compiled closure.
compiler::setCompilerOptions(optimize = 3)
f <- function(x) { for (i in 1:2) NULL; sqrt(x) }
print(f(16))
sqrt <- function(x) "the shadow"
print(f(16))
