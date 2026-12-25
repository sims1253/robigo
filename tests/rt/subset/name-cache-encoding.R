# Translation for $, NonNullStringMatch for $<-, and match() for matrices.
u <- "\u00e9"
Encoding(u) <- "UTF-8"
l <- rawToChar(as.raw(233))
Encoding(l) <- "latin1"
b <- l
Encoding(b) <- "bytes"
nm <- c(l, u, paste0("n", 3:20))
x <- as.list(1:20)
names(x) <- nm
print(c(x$é, x$é, x$é))
x$é <- 81L
print(c(x[[1]], x[[2]]))
names(x)[3] <- b
print(x$é)
print(tryCatch(x$n20, error = conditionMessage))
x$n20 <- 88L
print(x[[20L]])
v <- 1:20
names(v) <- nm
v[u] <- 30L
v[b] <- 40L
print(unname(c(v[1:2], length(v), v[[21L]])))
m <- matrix(1:40, 20, dimnames = list(nm, c("a","b")))
i <- cbind(c(u,l,u,l), c("a","a","b","b"))
print(m[i])
m[i] <- -1L
print(unname(m[1:2,1]))
rownames(m)[3] <- b
i[,1] <- c(u,l,b,b)
print(m[i])
m[i] <- 0L
print(m[i])
