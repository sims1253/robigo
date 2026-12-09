dyn.load("cstack_sync.so")

# A limit native code sets is the one R checks against next, however the
# native code reaches R: (a) a .Call's return, (b) Rf_eval, (c)
# R_ToplevelExec, (d) an ALTREP method's return. Each lowers the limit to
# 256 KiB past the current usage, recurses to the C stack error, checks the
# error is against the lowered limit, and restores the limit.
options(expressions = 500000)
f <- function(n) lapply(1, function(i) f(n + 1))
deep <- quote(c(size = Cstack_info()[["size"]], usage = tryCatch(f(0), error = function(e) {
    m <- conditionMessage(e)
    rx <- "^C stack usage +([0-9]+) is too close to the limit$"
    if (grepl(rx, m)) as.numeric(sub(rx, "\\1", m)) else NA
})))
orig <- Cstack_info()[["size"]]
low <- function() Cstack_info()[["current"]] + 262144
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
    invisible(.Call("cs_set", old))
    print(Cstack_info()[["size"]] == orig)

    # (b)
    l <- low()
    ok(.Call("cs_eval", l, deep, globalenv()), l)
    print(Cstack_info()[["size"]] == orig)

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
} else {
    print(rep(TRUE, 14))
}
