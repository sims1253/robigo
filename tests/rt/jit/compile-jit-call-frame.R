# INTERIM(C1), until the routing of the council's ruling of 2026-12-01
# (its step 3, #1029): recorded, not ratcheted. At the default
# ROBIGO_RT_COMPILER=v2 the JIT's compile is robigo-rt's Rust compiler
# (V2), whose output differs here; with the JIT's compiles cmp.R's
# (ROBIGO_RT_COMPILER=always, rt-ci's step) robigo-rt gives GNU R's.
# The JIT compiles in the call's own record and frame, which the body then
# runs in: R code the compile runs (an active suppressAll binding) finds
# the frame with its argument bound, a promise forced there counts the
# call's one argument and registers its on.exit handler on the call (run
# after the body), and a binding made there is the body's.
y <- 0L
o <- compiler:::compilerOptions
done <- FALSE
rm("suppressAll", envir = o)
makeActiveBinding("suppressAll", function() {
  if (!done) {
    done <<- TRUE
    for (k in rev(seq_along(sys.calls())))
      if (identical(sys.function(k), f)) { env <- sys.frame(k); break }
    print(ls(env))
    assign("y", 7L, envir = env)
    delayedAssign("p", { on.exit(cat("exit handler\n")); nargs() }, eval.env = env, assign.env = env)
    print(get("p", envir = env))
  }
  TRUE
}, o)
f <- function(x) { for (i in 1:2) NULL; cat("body: y =", y, "\n"); x }
print(f(3L))
