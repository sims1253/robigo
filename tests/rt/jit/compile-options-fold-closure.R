# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# A fold whose function is a closure bound in base in place of the
# primitive (it prints for 999L + 999L): its evaluation can be seen, so it
# comes after the earlier branch's function literal's reads, as in cmp.R's
# one pass.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { cat("read\n"); 2 }, o)
plus <- base::`+`
env <- baseenv()
unlockBinding("+", env)
assign("+", function(e1, e2) { if (identical(e1, 999L) && identical(e2, 999L)) { cat("fold\n"); FALSE } else plus(e1, e2) }, envir = env)
f <- function() {
    for (i in 1:2) NULL
    if (1 == 1) g <- function() NULL
    if (999L + 999L) NULL
    3
}
print(f())
assign("+", plus, envir = env)
