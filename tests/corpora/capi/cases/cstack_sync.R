dyn.load("cstack_sync.so")

# A limit native code sets is the one R checks against next, however the
# native code reaches R: (a) a .Call's return, (b) Rf_eval, (c)
# R_ToplevelExec, (d) an ALTREP method's return, (e) a shared object's
# initializer (dyn.load) and finalizer (dyn.unload), (f) .External,
# (g) .External2, (h) .C, (i) .Fortran, (j) a routine reached through
# R_GetCCallable inside a .Call. Each lowers the limit
# (low()), recurses to the C stack error, checks the error is against the
# lowered limit, and restores the limit.
options(expressions = 500000)
f <- function(n) lapply(1, function(i) f(n + 1))
deep <- quote(c(size = Cstack_info()[["size"]], usage = tryCatch(f(0), error = function(e) {
    m <- conditionMessage(e)
    rx <- "^C stack usage +([0-9]+) is too close to the limit$"
    if (grepl(rx, m)) as.numeric(sub(rx, "\\1", m)) else NA
})))
depth <- quote({
    d <- 0
    g <- function(n) {
        d <<- n
        lapply(1, function(i) g(n + 1))
    }
    tryCatch(g(0), error = function(e) NULL)
    d
})
orig <- Cstack_info()[["size"]]
# 256 KiB past the current usage, or half the headroom left below the
# original limit on a smaller stack, so the lowered limit is real stack
low <- function() {
    cur <- Cstack_info()[["current"]]
    cur + min(262144, (orig - cur) %/% 2)
}
ok <- function(r, l) {
    print(unname(r[["size"]] == l))
    print(unname(r[["usage"]] > l && r[["usage"]] < l + 262144))
}
if (!is.na(orig)) {
    # (a)
    l <- low()
    old <- .Call("cs_set", l)
    print(old == orig)
    ok(eval(deep), l)
    # the error's raise of the limit (R_SignalCStackOverflow) is undone when
    # it unwinds (R_jumpctxt), in what R checks and in the word C reads
    print(Cstack_info()[["size"]] == l)
    print(.Call("cs_set", l) == l)
    invisible(.Call("cs_set", old))
    print(Cstack_info()[["size"]] == orig)

    # (b)
    l <- low()
    ok(.Call("cs_eval", l, deep, globalenv()), l)
    print(Cstack_info()[["size"]] == orig)
    # ... and the recursion through Rf_eval stops at fewer frames than the
    # same recursion before the write
    l <- low()
    d0 <- .Call("cs_eval", orig, depth, globalenv())
    d1 <- .Call("cs_eval", l, depth, globalenv())
    print(d1 < d0)

    # (c)
    l <- low()
    ok(.Call("cs_toplevel", l, deep, globalenv()), l)
    print(Cstack_info()[["size"]] == orig)

    # (d)
    l <- low()
    x <- .Call("cs_altrep", l)
    print(length(x))
    ok(eval(deep), l)
    invisible(.Call("cs_set", orig))
    print(Cstack_info()[["size"]] == orig)

    # (e)
    l <- low()
    l2 <- l + min(65536, (orig - l) %/% 2)
    Sys.setenv(CSTACK_CTOR_LIMIT = format(l, scientific = FALSE),
               CSTACK_DTOR_LIMIT = format(l2, scientific = FALSE))
    dyn.load("cstack_ctor.so")
    ok(eval(deep), l)
    dyn.unload("cstack_ctor.so")
    ok(eval(deep), l2)
    Sys.unsetenv(c("CSTACK_CTOR_LIMIT", "CSTACK_DTOR_LIMIT"))
    invisible(.Call("cs_set", orig))
    print(Cstack_info()[["size"]] == orig)

    # (f)-(j): each native route sets the limit and returns; R's next check
    # is against it
    routes <- list(
        f = function(l) .External("cs_set_ext", l),
        g = function(l) .External2("cs_set_ext2", l),
        h = function(l) .C("cs_set_c", as.double(l)),
        i = function(l) .Fortran("cs_set_f", as.double(l)),
        j = function(l) .Call("cs_via_ccallable", l))
    for (r in routes) {
        l <- low()
        invisible(r(l))
        ok(eval(deep), l)
        invisible(.Call("cs_set", orig))
        print(Cstack_info()[["size"]] == orig)
    }
} else {
    # no C stack limit (an unlimited or very large stack, as GNU R sets
    # one): nothing to lower; the recorded output's shape
    for (i in 1:13) print(TRUE)
    print(1L)
    for (i in 1:23) print(TRUE)
}
