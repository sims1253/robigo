# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# The JIT cache holds the byte code R_cmpfun1 made (set_jit_cache_entry). A
# closure of the same body made later, for a matching environment, takes
# that byte code as its body without a compile (R_cmpfun's hit:
# SET_BODY(fun, jit_cache_code(entry))), so cmp.R reads no compilerOptions
# for it; one whose environment does not match is marked NOJIT, keeps its
# source and is never compiled. An active binding on `optimize` counts the
# compiles' reads.
o <- compiler:::compilerOptions
rm("optimize", envir = o)
n <- 0L
makeActiveBinding("optimize", function() { n <<- n + 1L; 2 }, o)
src <- quote(function(x) { for (i in 1:2) NULL; x + 1 })
f1 <- eval(src)
f2 <- eval(src)
f1(1)
r1 <- n
f2(1)
r2 <- n
print(c(r1 > 0L, r2 == r1))
print(c(typeof(.Internal(bodyCode(f1))), typeof(.Internal(bodyCode(f2)))))
g <- local({ z <- 1; eval(src) })
g(1)
g(1)
g(1)
print(n == r2)
print(typeof(.Internal(bodyCode(g))))
