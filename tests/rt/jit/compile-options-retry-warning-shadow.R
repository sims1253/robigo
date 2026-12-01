# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A warning handler removes a shadow of `quote` in the middle of a compile.
# GNU R finishes the call it is in (all three warnings of the first
# literal, then the second's, each literal's reads after its funEnv's
# warnings). LC_ALL=C: the escaped names do not translate.
invisible(compiler::enableJIT(2))
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
quote <- function(...) NULL
f <- function(x) {
    if (x) quote(function() { "\u4e2d" <- 1 })
    if (x) identity(function() { "\u6587" <- 1 })
    7
}
print(f(FALSE))
withCallingHandlers(print(f(FALSE)), warning = function(w) {
    cat(if (grepl("4E2D", conditionMessage(w))) "first\n" else "second\n")
    if (exists("quote", .GlobalEnv, inherits = FALSE))
        rm("quote", envir = .GlobalEnv)
    invokeRestart("muffleWarning")
})
