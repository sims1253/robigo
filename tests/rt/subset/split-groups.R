f <- factor(c(2, NA, 1, 2), levels = 1:3)
x <- 1:8
names(x) <- letters[1:8]
for (v in list(x, as.list(x), as.character(x), as.raw(x), x + 0i, x / 2, x > 3)) {
    z <- split(v, f)
    print(identical(unname(z), list(v[c(3, 7)], v[c(1, 4, 5, 8)], v[integer()])))
}
print(split(x, f, drop = TRUE))
print(split(integer(), f))
