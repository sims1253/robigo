# The first assignment protects suspended operands. Subsequent fast and
# slow setters must still see them, including after a nested return or error.
exercise <- function() {
    x <- c(1L, 2L)
    update <- function() {
        z <- character(3L)
        for (i in seq_len(3L)) z[i] <- "v"
        z[[2L]] <- "w"
        x[1L] <<- 7L
        x[[2L]] <<- 8L
        return(x)
    }
    print(x + update())
    print(x)
    y <- x
    fail <- function() {
        z <- integer(2L)
        for (i in 1:2) z[i] <- i
        z[stop("index")] <- 9L
    }
    print(tryCatch(x + fail(), error = conditionMessage))
    x[1L] <- 10L
    print(y)
    print(x)
    # The result slot was empty when the link walk started. Decrementing
    # the newly returned vector would let the next write change its alias.
    z <- update()
    z[1L] <- 12L
    print(x)
    print(z)
}
exercise()
exercise()
