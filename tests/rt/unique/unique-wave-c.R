# Unique & matching builtins: charmatch, .bincode, findInterval, merge, rowsum

# charmatch
print(charmatch(c("m", "me", "med", "mean", "z", ""), c("mean", "median", "mode")))
print(charmatch("a", c("ab", "ac"), nomatch = -99L))
print(charmatch(c("caf", "caf\u00e9"), c("caf\u00e9", "cafe")))

# .bincode
x <- c(-1, 0, 0.5, 1, 1.5, 2, 3, NA)
print(.bincode(x, c(0, 1, 2), right = TRUE, include.lowest = FALSE))
print(.bincode(x, c(0, 1, 2), right = TRUE, include.lowest = TRUE))
print(.bincode(x, c(0, 1, 2), right = FALSE, include.lowest = FALSE))
print(.bincode(x, c(0, 1, 2), right = FALSE, include.lowest = TRUE))
print(tryCatch(.bincode(1, c(2, 1)), error = conditionMessage))

# findInterval
v <- c(0, 1, 2, 3)
q <- c(-1, 0, 0.5, 1, 2, 3, 4, NA)
print(findInterval(q, v))
print(findInterval(q, v, rightmost.closed = TRUE))
print(findInterval(q, v, all.inside = TRUE))
print(findInterval(q, v, left.open = TRUE))
print(findInterval(q, v, left.open = TRUE, rightmost.closed = TRUE))

# merge
d1 <- data.frame(k = c("b", "a", "a", "c"), v1 = 1:4)
d2 <- data.frame(k = c("a", "d", "b"), v2 = c(10, 20, 30))
print(merge(d1, d2, by = "k"))
print(merge(d1, d2, by = "k", all.x = TRUE))
print(merge(d1, d2, by = "k", all.y = TRUE))
print(merge(d1, d2, by = "k", all = TRUE))

# rowsum (matrix & data.frame)
m <- matrix(c(1, 2, NA, 4, 5, 6), nrow = 3, dimnames = list(c("r1", "r2", "r3"), c("c1", "c2")))
print(rowsum(m, c("b", "a", "b")))
print(rowsum(m, c("b", "a", "b"), na.rm = TRUE))
mi <- matrix(c(1L, 2L, 3L, 4L), nrow = 2)
print(rowsum(mi, c("x", "x")))
df <- data.frame(a = c(1.5, 2.5, NA), b = c(10L, 20L, 30L))
print(rowsum(df, c("g1", "g2", "g1")))
print(rowsum(df, c("g1", "g2", "g1"), na.rm = TRUE))
# Classed group and zero-length rowsum
print(rowsum(1:3, structure(c(1L, 1L, 2L), class = "g"), reorder = FALSE))
print(dimnames(rowsum(numeric(), character())))
