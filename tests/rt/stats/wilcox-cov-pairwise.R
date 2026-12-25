# [dpq]wilcox keep one table from element to element, as nmath does, and
# cov/cor on the rows complete for each pair of columns
library(stats)
h <- function(x) cat(sprintf("%a", as.vector(x)), "\n")
h(pwilcox(c(3, 40), c(10, 4), c(10, 30)))
# the table made for 4 and 30 read for 4 and 4
h(pwilcox(c(3, 40, 5), c(20, 4, 4), c(20, 30, 4)))
h(dwilcox(c(100, 5, 8), c(20, 4, 3), c(20, 30, 4)))
h(pwilcox(c(500, 799, 800, 801, 1200, 1600), 40, 40))
h(dwilcox(0:20 * 80, 45, 37))
h(dwilcox(0:20 * 80, 45, 37, TRUE))
h(qwilcox(c(0, 1e-8, .01, .5, .7, .999, 1), 30, 45))
h(qwilcox(log(.3), 12, 9, TRUE, TRUE))
h(dwilcox(0:12, 3, 4))
q <- function(e) withCallingHandlers(h(e), warning = function(w) {
  cat("warning:", conditionMessage(w), "\n")
  invokeRestart("muffleWarning")
})
m <- matrix(((1:120 * 37) %% 101) / 8, 20)
m[c(3, 30, 42)] <- NA
inf <- m
inf[7, 3] <- Inf
const <- cbind(m, 1)
na <- const
na[5, 1:6] <- NA
for (method in c("pearson", "kendall"))
  for (z in list(m, inf, const, na)) {
    q(cor(z, use = "pairwise", method = method))
    q(cor(z[, 1:3], z[, 2:6], use = "pairwise", method = method))
    if (method == "pearson") q(cov(z[, 1:3], z[, 2:6], use = "pairwise"))
    q(cor(z, use = "complete", method = method))
    # a constant column beside ones with an NA
    q(cor(z, method = method))
  }
q(cor(c(1, NA, 3), c(NA, 2, 3), use = "pairwise"))
# the length is converted once, and an error leaves the generator alone
set.seed(1)
withCallingHandlers(rwilcox(2 + 1i, 3, 4), warning = function(w) { print(conditionMessage(w)); invokeRestart("muffleWarning") })
set.seed(1); before <- .Random.seed
tryCatch(rwilcox(3, c(5, 2^31), 4), error = conditionMessage)
identical(before, .Random.seed)
rwilcox(3, c(5, NA), 4)
# the generator's state is read before the parameters are looked at
.Random.seed <- c(10403L, 1L)
tryCatch(rwilcox(1, 2^31, 1), error = conditionMessage)
# a size past INT_MAX is an error, checked after the answers that need no table
for (e in expression(
  dwilcox(1, 2^31, 1), dwilcox(1, 1, Inf), dwilcox(2^31, 1e5, 1e5),
  pwilcox(1, 2^31, 1), pwilcox(c(1, 1), 1, c(2, 2^31)), qwilcox(.5, 2^31, 1), qwilcox(.5, 1, 2^31)))
  print(tryCatch(eval(e), error = identity))
dwilcox(1.5, 2^31, 1)
pwilcox(-1, 2^31, 1)
pwilcox(2^31, 2^31, 1)
qwilcox(0:1, 2^31, 1)
