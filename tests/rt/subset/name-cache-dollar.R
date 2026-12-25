# The first exact match wins over earlier prefixes and later duplicates.
options(warnPartialMatchDollar = TRUE)
x <- as.list(1:24)
names(x) <- c("prefix", "pre", "pre", "unique", NA, "", "NA", paste0("v", 8:24))
print(c(x$pre, x$pre, x$pre, x$`NA`))
print(x$un)
print(x$pr)
y <- x
x$pre <- 100L
print(c(x$pre, y$pre, x[[3L]]))
x$`NA` <- 77L
print(c(x[[5L]], x[[7L]], x$`NA`))
x$pre <- NULL
print(c(x$pre, x$v24, x$unique))
x$v12 <- NULL
print(c(x$v13, x$v24, length(x)))
print(x$v12)
names(x)[4L] <- "changed"
print(c(x$changed, x$changed, x$changed))
old <- names(x)
x$new <- 91L
x$nextone <- 92L
print(c(x$new, x$nextone, x$changed, x$v24))
print(c(length(old), length(names(x)), length(y)))
print(y$new)
e <- expression(a=1)
e$b <- 2
print(typeof(e))
v <- integer()
for (k in paste0("k", 1:55)) v[k] <- 1L
v[c("k55", "new", "new", "", NA_character_)] <- 1:5
print(c(length(v), v[["new"]], v[["k55"]]))
dput(names(v)[56:58])
