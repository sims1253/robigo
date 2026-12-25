# Loop indices live in binding cells. Read the current value after a
# write through the environment and use it in single-index replacements.
fill <- function() {
    d <- numeric(4L)
    j <- integer(4L)
    l <- logical(4L)
    s <- character(4L)
    for (i in seq_len(4L)) {
        if (i == 2L) assign("i", 1L)
        d[i] <- 1.5
        j[i] <- i
        l[i] <- TRUE
        s[i] <- "a"
    }
    print(list(d, j, l, s))
    saved <- s
    s[1L] <- "b"
    s[3.9] <- "c"
    print(list(saved, s))
    print(list(s, { s[1L] <- "d"; s }))
    for (v in s) {
        s[4L] <- "changed"
        print(v)
    }
    print(s)
}
fill()
