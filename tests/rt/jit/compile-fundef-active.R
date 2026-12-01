# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# findFunDef's get() runs an active binding of the called name at the
# compile, the notes suppressed or not.
invisible(compiler::enableJIT(2))
makeActiveBinding("myfun", function() {
    cat("active\n")
    function() 9
}, .GlobalEnv)
f <- function(x) { if (x) myfun(); 7 }
print(f(FALSE))
print(f(FALSE))
