dyn.load("serialize_pstream.so")

ser <- function(x, type = 2L, version = 3L, hook = 0L, fun = NULL)
    .Call("ps_serialize", x, as.integer(type), as.integer(version), as.integer(hook), fun)
unser <- function(r, type = 0L, hook = 0L, alloc = 0L, fail_at = 0L, which = 0L)
    .Call("ps_unserialize", r, as.integer(type), as.integer(hook), as.integer(alloc),
          as.integer(fail_at), as.integer(which))
fun <- function(e) charToRaw(paste0("<", get("payload", envir = e), ">"))
sums <- function(r) c(length(r), sum(as.numeric(r) * seq_along(r)) %% 2147483647)

# What robigo restores differently from GNU R (a recorded gap): an
# unhashed function frame whose enclosure holds a hooked object is made
# hashed, because the reader cannot look past the hook's bytes. Its
# bindings and values are GNU R's; its kind is not: it serializes again
# with a HASHTAB where GNU R writes FRAME, and lists in another order.
f <- function() {
    p <- structure(new.env(), class = "direct")
    assign("payload", "data", envir = p)
    g <- function() { x <- 1; y <- 2; z <- 3; w <- 4; function() x }
    h <- g()
    h
}
h0 <- f()
h <- unser(ser(h0, 2L, 2L, hook = 2L, fun = fun), hook = 2L)
print(ls(environment(h), sorted = FALSE))
# (serialized again with no hook: the restored hooked object is a plain
# environment then)
print(sums(ser(environment(h), 2L, 2L)))
