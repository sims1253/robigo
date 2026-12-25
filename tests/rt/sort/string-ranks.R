# Repeated ASCII strings, with ties past the ninth primary weight.
x <- rep(c("aA", "Aa", "a", "A", "A ", "ab", "aB", "", "2", "10",
           "long-prefix-a", "long-prefix-A", "long-prefix-b", NA), 3L)
print(sort(x, index.return = TRUE)$ix)
print(order(x, na.last = FALSE, decreasing = TRUE))
print(rank(x, ties.method = "min", na.last = "keep"))
print(as.integer(factor(x)))
print(match(.Internal(sort(x, TRUE)), x))
# Distinct strings with the same collation retain order()'s stable ties
# but sort() moves them according to its Shell increments.
y <- rep(c("a", "a\001", "A", "\177a", "b", "e\u0301", "\u00e9", "e"), 6L)
print(order(y))
print(rank(y))
print(match(sort(y), y))
print(match(sort(y, decreasing = TRUE), y))
# Even identical bytes strings go through Scollate under orderVector1.
b <- "\xff"
Encoding(b) <- "bytes"
print(tryCatch(order(rep(b, 40L)), error = conditionMessage))
