# R_DEFAULT_PACKAGES=NULL Rscript --vanilla benchmarks/named-indexing.R
# All times are in seconds. Discard the first run to warm up compilation.
time_now <- function() sum(proc.time()[1:2])
bench <- function() {
    r <- paste0("r", 1:2000)
    cols <- paste0("c", 1:2000)
    m <- matrix(1L, 2000L, 2000L, dimnames = list(r, cols))
    idx <- cbind(rep(r, 10L), rep(rev(cols), 10L))
    keys <- paste0("k", 1:5000)
    vecs <- lapply(1:12, function(i) {
        v <- 1:5000
        names(v) <- c(r[i], keys[-1L])
        v
    })
    lst <- as.list(1:2000)
    names(lst) <- paste0("col_", 1:2000)
    wdf <- structure(as.list(1:2000), names = cols, class = "data.frame", row.names = 1L)
    # Construct the 2,000 distinct dollar assignments outside the measurement.
    grow <- lapply(1:2000, function(i) {
        lhs <- as.call(list(as.name("$"), as.name("z"), as.name(r[i])))
        as.call(list(as.name("<-"), lhs, i))
    })

    t <- time_now()
    a <- m[idx]
    cat("matrix-get", time_now() - t, "\n")
    t <- time_now()
    m[idx] <- 0L
    cat("matrix-set", time_now() - t, "\n")
    stopifnot(sum(a) == 20000, sum(m[idx]) == 0)
    for (n in c(4L, 5L, 12L)) {
        t <- time_now()
        for (i in 1:2000) a <- vecs[[i %% n + 1L]][["k5000"]]
        cat("rotate", n, time_now() - t, "\n")
        stopifnot(a == 5000)
    }
    t <- time_now()
    for (i in 1:5000) a <- lst$col_2000
    cat("list-get", time_now() - t, "\n")
    stopifnot(a == 2000)
    t <- time_now()
    for (i in 1:5000) a <- wdf$c2000
    cat("df-get", time_now() - t, "\n")
    stopifnot(a == 2000)
    t <- time_now()
    for (i in 1:5000) lst$col_2000 <- i
    cat("list-set", time_now() - t, "\n")
    stopifnot(lst$col_2000 == 5000)

    z <- list()
    t <- time_now()
    for (expr in grow) eval(expr)
    cat("list-grow", time_now() - t, "\n")
    stopifnot(z$r2000 == 2000, length(z) == 2000)
    x <- numeric()
    t <- time_now()
    for (k in keys) x[k] <- 1
    cat("vector-grow", time_now() - t, "\n")
    stopifnot(length(x) == 5000, x[["k5000"]] == 1)
}
for (iteration in 1:6) bench()
