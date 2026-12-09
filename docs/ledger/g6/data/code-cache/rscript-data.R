# A typical data script: build a table, write and read CSV, aggregate, merge, model.
set.seed(1)
n <- 2000
d <- data.frame(id = 1:n, g = sample(letters[1:8], n, TRUE), x = rnorm(n), y = runif(n))
d$z <- 2 * d$x + 0.5 * d$y + rnorm(n, sd = 0.1)
f <- tempfile(fileext = ".csv")
write.csv(d, f, row.names = FALSE)
e <- read.csv(f)
a <- aggregate(cbind(x, z) ~ g, data = e, FUN = mean)
m <- merge(e, a, by = "g", suffixes = c("", ".mean"))
fit <- lm(z ~ x + y, data = m)
print(round(coef(fit), 3))
print(summary(m$z - m$z.mean))
print(table(cut(e$x, breaks = c(-Inf, -1, 0, 1, Inf))))
