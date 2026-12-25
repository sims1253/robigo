x <- 1L
a <- as.list(1:40)
names(a) <- paste0("a", 1:40)
attributes(x) <- a
y <- x
attributes(x)$a27 <- 99L
print(identical(attributes(y), a))
print(identical(attributes(x + 1L), attributes(x)))
print(attributes(x)$a27)
print(attributes(data.frame(x = 1:3)))
print(attributes(array(1:2, 2, list(c("x", "y")))))
print(attributes(pairlist(a = 2, 1)))
print(attributes(NULL))
