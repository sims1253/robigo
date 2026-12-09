dyn.load("region.so")
region <- function(x, i, n) {
    r <- .Call("capi_region", x, i, n)
    cat(typeof(r[[2]]), r[[1]], ":", format(r[[2]]), "\n")
}
hints <- function(x) .Call("capi_hints", x)
cls <- function(x) .Call("capi_class", x)

# plain vectors: the count is min(n, length - i), negative past the end
for (x in list(c(1.5, 2.5, NA, 4.5), c(TRUE, NA, FALSE), as.raw(c(1, 2, 255)),
               complex(real = 1:3, imaginary = -1:-3), 10:13)) {
    region(x, 0, 2)
    region(x, 1, 5)
    region(x, length(x), 2)
    region(x, length(x) + 2, 1)
    region(x, 0, 0)
}

# base's compact sequences, before and after they are expanded
s <- 3:9
region(s, 2, 3)
d <- as.double(1:6)
region(d, 4, 4)
r <- 10:1
region(r, 0, 3)
dr <- as.double(r)
region(dr, 7, 5)
# past the end of an unexpanded compact sequence: at the end, and beyond
region(3:9, 7, 2)
region(3:9, 9, 2)
region(as.double(1:6), 6, 1)
region(as.double(1:6), 8, 3)
print(hints(s)); print(hints(r)); print(hints(d)); print(hints(dr))
print(cls(s)); print(cls(d)); print(cls(c(1, 2)))
d[2] <- 0
region(d, 0, 3)
print(hints(d)); print(cls(d))
# and past the end of expanded ones
region(d, 6, 2)
region(d, 9, 1)
e <- 3:9
e[1] <- 3L
region(e, 7, 1)
region(e, 10, 4)

# a package's classes: Get_region through Elt, the default hints
for (x in list(c(1.5, NA, 3.5), c(NA, TRUE), as.raw(7:9), complex(real = 1, imaginary = 2), 4:6)) {
    a <- .Call("capi_elt_vec", x)
    region(a, 1, 3)
    region(a, 5, 1)
}
a <- .Call("capi_elt_vec", c(3, 1, 2))
print(hints(a))
print(cls(a))
print(hints(.Call("capi_elt_vec", c(TRUE, FALSE))))
st <- .Call("capi_elt_vec", c("b", "a"))
print(hints(st))
print(hints(c("a", "b")))

# a class with Dataptr only: the default Elt reads through the writable
# DATAPTR, as INTEGER(x)[i] does
p <- .Call("capi_dp_int", c(7L, 8L, 9L))
region(p, 1, 2)
region(p, 3, 1)

# a class with its own Get_region (it negates) and hints
h <- .Call("capi_hinted", c(1, 2, 3, 4))
region(h, 1, 2)
region(h, 3, 9)
print(hints(h))
print(cls(h))

# DATAPTR_RW
print(.Call("capi_dataptr_rw", c(1, 2, 3)))
print(.Call("capi_dataptr_rw", 1:3))
print(.Call("capi_dataptr_rw", as.double(5:7)))
