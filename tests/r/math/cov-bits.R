# var, cov, cor and sd to the last bit, with every handling of missing
# values, and x %% y, x %/% y through the long double.
set.seed(3)
library(stats)
h <- function(...) for (x in list(...)) print(sprintf("%a", as.vector(x)))
x <- matrix(c(rnorm(40), rexp(40) * 1e8, runif(40) - 1e6), 40); y <- cbind(rnorm(40), 1:40)
xn <- x; xn[c(3, 50, 51)] <- NA; yn <- y; yn[c(3, 45)] <- NA; xna <- xn; xna[7, 1] <- NaN
h(var(x), cor(x), cov(x, y), cor(x, y), sd(x[, 1]), var(x[, 2]))
for (u in c("everything", "complete.obs", "na.or.complete", "pairwise.complete.obs")) for (m in c("pearson", "kendall", "spearman")) {
  cat(u, m, "\n"); if (m == "pearson" || u != "pairwise.complete.obs") h(cov(xn, use = u, method = m)); h(cor(xn, yn, use = u, method = m))
  # (GNU R reads an uninitialized deviation there)
  if (m != "kendall" || u != "everything") h(cor(xna, use = u, method = m))
}
r <- function(e) print(withCallingHandlers(tryCatch(e, error = conditionMessage), warning = function(w) { cat("W:", conditionMessage(w), "\n"); invokeRestart("muffleWarning") }))
r(cor(cbind(1, 1:3))); r(cor(1, 1)); r(var(1)); r(var(numeric())); r(cov(c(1, NA), c(NA, 1), use = "complete.obs")); r(cov(c(1, NA), c(NA, 1), use = "na.or.complete"))
r(cor(c(1, NA, 2), c(1, 2, NA), use = "pairwise")); r(var(c(1, NA), use = "all.obs")); r(cor(c(1, Inf, 3), 1:3)); r(cor(1:5, c(1, 1, 2, 2, 3), method = "kendall")); r(cor(c(2, 2, 2), 1:3, method = "kendall"))
a <- c(5.5, -5.5, 1e15 + .5, 1e300, .3, -0, 0, Inf, NA, 7, 1e-310, 123456.789)
for (b in c(.1, -.1, 2, -3.7, Inf, -Inf, 0, 1e-5, 1e17, 1e-300)) { r(a %% b); h(suppressWarnings(a %% b), suppressWarnings(a %/% b)) }
v <- runif(2000, -1e4, 1e4); w <- runif(2000, -3, 3); h(sum(v %% w), sum(v %/% w), sum(v %% .1))
