# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A function literal that may call browser() is declined by the
# `function` handler (mayCallBrowser), and cmpCall then compiles the call
# as a call: findFunDef's check and the arguments' code, the literal's
# body included, where `myfun`'s lazy binding is forced.
invisible(compiler::enableJIT(2))
delayedAssign("myfun", { cat("forced\n"); function() 9 })
f <- function(x) {
    if (x) identity(function() { browser(); myfun() })
    7
}
print(f(FALSE))
print(f(FALSE))
