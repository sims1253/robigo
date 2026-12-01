# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A literal's funEnv warnings come before a later force that fails (GNU R
# gives each warning when it occurs; the compile's error, a failed force,
# is tryCmpfun's, silent). LC_ALL=C: the escaped name does not translate.
invisible(compiler::enableJIT(2))
delayedAssign("myfun", { cat("force\n"); stop("boom") })
f <- function(x) {
    if (x) identity(function() { "\u4e2d" <- 1 })
    if (x) myfun()
    7
}
print(f(FALSE))
withCallingHandlers(print(f(FALSE)), warning = function(w) {
    cat("warning\n")
    invokeRestart("muffleWarning")
})
