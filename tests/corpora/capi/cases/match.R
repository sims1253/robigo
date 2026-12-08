dyn.load("match.so")
m <- function(table, x, nomatch = NA_integer_) .Call("capi_match", table, x, nomatch)

# same type: integer, double (NA, NaN, -0), character, logical, complex, raw
print(m(c(3L, 1L, 2L, 1L), c(1L, 2L, 5L, NA)))
print(m(c(1.5, NA, NaN, 0), c(NaN, NA, -0, 1.5, 2)))
print(m(c("b", "a", NA, "a"), c("a", NA, "z", "b")))
print(m(c(TRUE, NA), c(FALSE, NA, TRUE)))
print(m(c(1+2i, NA), c(NA, 1+2i, 3i)))
print(m(as.raw(c(1, 255)), as.raw(c(255, 0))))
# a scalar x
print(m(10:1, 4L))
print(m(letters, "q"))
# nomatch
print(m(1:3, 0:4, 0L))
print(m(1:3, 0:4, -7L))
# zero-length x and table
print(m(1:3, integer()))
print(m(integer(), 1:3))
print(m(NULL, c("a", "b"), 9L))
# coercion to the common type
print(m(c(1, 2.5, 3), 1:3))
print(m(1:3, c(2, 2.5)))
print(m(c("1", "2", "TRUE"), c(2L, 1L)))
print(m(c("1", "2", "TRUE"), c(TRUE, FALSE)))
print(m(list(1, "a", 2L), c("a", "2", "1")))
# factors match by their labels
f <- factor(c("lo", "hi", "mid"), levels = c("mid", "lo", "hi"))
print(m(f, c("hi", "lo", "x")))
print(m(c("mid", "hi"), f))
print(m(f, factor(c("lo", "lo"))))
# Date against character
d <- as.Date(c("2024-01-01", "2024-02-29"))
print(m(d, c("2024-02-29", "2023-01-01")))
print(m(c("2024-02-29", "x"), d))
# an object goes through mtfrm()
print(m(as.POSIXlt(c("2020-01-01", "2021-06-30"), tz = "UTC"),
        as.POSIXlt("2021-06-30", tz = "UTC")))
# long vectors with repeats (the hash path)
x <- c(seq(1, 1000, by = 3), NA, 5000)
print(sum(m(seq(1000, 1, by = -1), x), na.rm = TRUE))
print(m(seq(1000, 1, by = -1), x)[c(1:5, 333:336)])
# the result is a fresh unclassed integer vector without names
r <- m(c(a = 1, b = 2), c(x = 2))
print(r)
print(attributes(r))

# Rf_matchE: mtfrm() is looked up from the environment given
mE <- function(table, x, env) .Call("capi_matchE", table, x, NA_integer_, env)
print(mE(1:5, c(5L, 9L), globalenv()))
mtfrm.ver <- function(x) paste0("v", unclass(x))
v <- structure(c(1, 2, 3), class = "ver")
print(mE(v, c("v2", "v9"), globalenv()))
e <- new.env()
local(mtfrm.ver2 <- function(x) as.character(-unclass(x)), envir = e)
w <- structure(c(1, 2), class = "ver2")
print(mE(w, c("-2", "2"), e))
# compact sequences, also as what an mtfrm() method returns: Rf_match
# dispatches from the base environment and does not see this method,
# Rf_matchE given the global environment does
print(m(10:1, 3:12))
mtfrm.seq <- function(x) seq_len(length(unclass(x)))
q <- structure(c(5, 6, 7), class = "seq")
print(m(q, 2:4))
print(mE(q, 2:4, globalenv()))
print(mE(2:3, q, globalenv()))
