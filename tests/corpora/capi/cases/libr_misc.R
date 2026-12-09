dyn.load("libr_misc.so")

# GetOptionWidth (options() refuses a width it would warn about)
print(.Call("capi_width"))
op <- options(width = 33)
print(.Call("capi_width"))
options(op)

# setVar: the first binding from rho outwards, else a global one
f <- function() {
    v <- 1
    g <- function() .Call("capi_setvar", quote(v), 2, environment())
    g()
    v
}
print(f())
print(exists("v_new"))
.Call("capi_setvar", quote(v_new), "made", new.env())
print(v_new)
h <- function() .Call("capi_setvar", quote(v_new), "again", environment())
h()
print(v_new)

# copyMatrix: by column (copyVector) or by row, recycling the source
m <- matrix(0L, 2, 3)
print(.Call("capi_copymatrix", m, 1:6, FALSE))
print(.Call("capi_copymatrix", m, 1:6, TRUE))
print(.Call("capi_copymatrix", m, 1:4, TRUE))
print(.Call("capi_copymatrix", matrix("", 3, 2), letters[1:5], TRUE))
print(.Call("capi_copymatrix", matrix(0, 2, 2), c(0.5, 1.5, 2.5), TRUE))
print(.Call("capi_copymatrix", matrix(list(), 2, 2), list(1, "a", TRUE), TRUE))

# log-space sums, log1mexp, pow1p, dpois_raw
for (p in list(c(-1, -2), c(0, -1e-20), c(2, 1), c(-Inf, -Inf), c(3, 0.5)))
    print(.Call("capi_math", p[1], p[2]), digits = 15)
print(.Call("capi_tanpi", 0.25))
print(.Call("capi_tanpi", 1.3), digits = 15)
print(.Call("capi_tanpi", 0.5))
print(withCallingHandlers(.Call("capi_tanpi", Inf),
    warning = function(w) { cat("warning:", conditionMessage(w), "\n"); invokeRestart("muffleWarning") }))
print(.Call("capi_dpsifn", 2.5, 0L, 3L), digits = 15)
print(.Call("capi_dpsifn", -1, 0L, 2L))

# R_atof, R_strtod
for (s in c("3.25", "  -1e3xyz", "0x1Ap2", "NA", "Inf", "abc", "1.5e", ".5"))
{
    r <- .Call("capi_strtod", s)
    cat(r[[1]], r[[2]], dQuote(r[[3]], FALSE), "\n")
}

# R_forceAndCall: the first n arguments forced before the body runs
k <- function(a, b) { cat("body\n"); a + b }
x <- 1
print(.Call("capi_force_and_call", quote(k({ cat("a\n"); x }, { cat("b\n"); 2 })), 1L, environment()))
print(.Call("capi_force_and_call", quote(k({ cat("a\n"); x }, { cat("b\n"); 2 })), 2L, environment()))
print(.Call("capi_force_and_call", quote(sum(1, 2, 3)), 3L, environment()))
print(tryCatch(.Call("capi_force_and_call", quote(k(, 2)), 1L, environment()),
               error = function(e) conditionMessage(e)))

# R_RunWeakRefFinalizer: runs now, once
e <- new.env()
w <- .Call("capi_weakref", e, function(k) cat("R finalizer ran on", class(k), "\n"))
.Call("capi_run_finalizer", w)
.Call("capi_run_finalizer", w)
wc <- .Call("capi_weakref_c", new.env())
.Call("capi_run_finalizer", wc)
print(tryCatch(.Call("capi_run_finalizer", 1), error = function(e) conditionMessage(e)))

# IS_SCALAR
print(.Call("capi_is_scalar", 1L, 13L))
print(.Call("capi_is_scalar", 1:2, 13L))
print(.Call("capi_is_scalar", 1, 13L))
print(.Call("capi_is_scalar", "a", 16L))

# R_NamespaceRegistry
print(identical(.Call("capi_ns_registry"), .Internal(getNamespaceRegistry())))

# the C stack words: what Cstack_info() reports, and a limit C sets is the
# one R checks against (rJava lowers it after the JVM's guard pages)
w <- .Call("capi_cstack")
print(identical(w[1], Cstack_info()[["size"]]))
print(w[2] == Cstack_info()[["direction"]])
print(w[3] == 1L)
if (!is.na(w[1])) {
    old <- .Call("capi_cstack_set", w[1] - 4096L)
    print(Cstack_info()[["size"]] == old - 4096L)
    invisible(.Call("capi_cstack_set", old))
    print(Cstack_info()[["size"]] == old)
} else {
    print(TRUE); print(TRUE)
}
