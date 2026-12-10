dyn.load("serialize_pstream.so")

ser <- function(x, type = 2L, version = 3L, hook = 0L, fun = NULL)
    .Call("ps_serialize", x, as.integer(type), as.integer(version), as.integer(hook), fun)
unser <- function(r, type = 0L, hook = 0L, alloc = 0L, fail_at = 0L, which = 0L)
    .Call("ps_unserialize", r, as.integer(type), as.integer(hook), as.integer(alloc),
          as.integer(fail_at), as.integer(which))
fun <- function(e) charToRaw(paste0("<", get("payload", envir = e), ">"))
sums <- function(r) c(length(r), sum(as.numeric(r) * seq_along(r)) %% 2147483647)

# a function's frame below a frame that holds a hooked object (nanonext's
# direct hook, as serial_config's): h's environment is g's frame
# (unhashed), its enclosure f's frame, which holds p and refers back to h;
# the reader cannot look past p's bytes when it makes g's frame
f <- function() {
    p <- structure(new.env(), class = "direct")
    assign("payload", "data", envir = p)
    g <- function() { x <- 1; function() x }
    h <- g()
    h
}
r <- ser(f(), 2L, hook = 2L, fun = fun)
h <- unser(r, hook = 2L)
print(h())
print(get("x", envir = environment(h)))
p <- get("p", envir = parent.env(environment(h)))
print(rawToChar(attr(p, "payload")))
print(identical(get("h", envir = parent.env(environment(h))), h))

# the control, an R6-shaped object: its enclosure the empty environment,
# the hooked object in its own frame, which the look-ahead never skips;
# it stays unhashed, so it serializes again (no hook) as GNU R's does
obj <- new.env(hash = FALSE, parent = emptyenv())
q <- structure(new.env(), class = "direct")
assign("payload", "ptr", envir = q)
assign("ptr", q, envir = obj)
assign("val", 5, envir = obj)
o <- unser(ser(obj, 2L, 2L, hook = 2L, fun = fun), hook = 2L)
print(get("val", envir = o))
print(rawToChar(attr(get("ptr", envir = o), "payload")))
print(sums(ser(o, 2L, 2L)))
