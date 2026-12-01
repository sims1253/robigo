# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# getInlineInfo compares compilerOptions' optimize at each of its calls,
# so an Ops method of a classed optimize runs at each (three times here).
invisible(compiler::enableJIT(2))
o <- compiler:::compilerOptions
n <- 0L
Ops.level <- function(e1, e2) {
    if (.Generic == ">") {
        n <<- n + 1L
        return(n != 2L)
    }
    TRUE
}
assign("optimize", structure(2, class = "level"), envir = o)
f <- function() 7
print(f())
print(f())
print(n)
assign("optimize", 2, envir = o)
