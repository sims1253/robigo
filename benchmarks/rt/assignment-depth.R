# Run with --vanilla, also with ROBIGO_JIT=0. Allow a 64 MiB C stack
# (ulimit -s 65536) for the deepest recursion on GNU R.
options(expressions = 25000)
one <- function(depth, n) {
    if (depth > 0L) return(one(depth - 1L, n))
    x <- character(n)
    s <- "value"
    for (i in seq_len(n)) x[i] <- s
    x[n]
}
two <- function(depth, n) {
    if (depth > 0L) return(two(depth - 1L, n))
    x <- character(n)
    s <- "value"
    for (i in seq_len(n)) x[[i]] <- s
    x[n]
}
fill <- function(mode, v) {
    x <- vector(mode, 50000L)
    force(v)
    for (i in seq_len(50000L)) x[i] <- v
    x[50000L]
}
read_index <- function(n) {
    z <- 0
    for (i in 1:n) z <- z + i
    z
}
measure <- function(label, f, reps = 1L) {
    cpu <- wall <- numeric(3L)
    for (r in 1:3) {
        start <- proc.time()
        for (k in seq_len(reps)) ans <- f()
        elapsed <- proc.time() - start
        cpu[r] <- elapsed[[1L]] + elapsed[[2L]]
        wall[r] <- elapsed[[3L]]
    }
    cat(label, "result", ans, "ms CPU", sort(cpu)[2L] * 1000 / reps,
        "elapsed", sort(wall)[2L] * 1000 / reps, "\n")
}
invisible(one(1L, 100L))
invisible(two(1L, 100L))
for (depth in c(1L, 50L, 300L, 1000L)) {
    measure(paste("[", depth), function() one(depth, 50000L))
    measure(paste("[[", depth), function() two(depth, 50000L))
}
measure("double", function() fill("double", 2.5), 10L)
measure("integer", function() fill("integer", 2L), 10L)
measure("logical", function() fill("logical", TRUE), 10L)
measure("character", function() fill("character", "s"), 10L)
measure("index", function() read_index(500000L), 5L)
