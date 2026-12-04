# The JIT's routing: options(topLevelEnvironment = E) makes E, the
# closure's environment, its top environment for cmp.R (frameTypes'
# topenv(env), whose default target is the option): g is then found in a
# global frame, and findFunDef's get() runs its active binding at the
# compile (GNU R counts 4 reads of g in three calls). The routing reads the
# option as cmp.R does and hands off at the active binding.
options(keep.source = FALSE)
E <- new.env()
n <- 0L
makeActiveBinding("g", function() { n <<- n + 1L; function(x) x }, E)
f <- function(x) { for (i in 1L) NULL; g(x) + 1L }
environment(f) <- E
options(topLevelEnvironment = E)
print(f(41L))
print(f(41L))
print(f(41L))
cat("reads of g:", n, "\n")
