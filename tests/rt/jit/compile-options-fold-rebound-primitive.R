# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# `+` rebound in base to another primitive (`<<-`): cmp.R's getFoldFun
# reads the binding when its one pass meets `+`("probe", TRUE), after the
# function literal's reads, which print the global `probe`; it is still
# FALSE after the compile.
o <- compiler:::compilerOptions
env <- baseenv()
plus <- base::`+`
unlockBinding("+", env)
probe <- FALSE
rm("optimize", envir = o)
makeActiveBinding("optimize", function() { print(probe); 2 }, o)
assign("+", .Primitive("<<-"), envir = env)
f <- function() {
    for (i in 1:2) NULL
    if (1L == 1L) g <- function() NULL
    if (`+`("probe", TRUE)) NULL
    3
}
r <- f()
assign("+", plus, envir = env)
print(r)
