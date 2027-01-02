# qwilcox() with a size per element: the table made for one size serves the
# next, filled as far as the quantile was and no further
library(stats)
h <- function(x) cat(sprintf("%a", x), "\n")
h(qwilcox(log(c(0.013, 0.38, 0.33, 0.952, 0.55, 0.215)), c(6, 9, 4, 16, 10, 7), c(13, 6, 13, 2, 5, 5), TRUE, TRUE))
set.seed(42)
for (k in 1:150) {
  m <- sample(25, 8, TRUE); n <- sample(25, 8, TRUE); p <- runif(8)
  h(qwilcox(p, m, n, k %% 2 == 0))
}
# and what a quantile leaves for the other two
for (i in 1:3) h(.Call(stats:::C_qwilcox, c(.1, .5, .02), c(20, 4, 6), c(20, 30, 9), TRUE, FALSE))
h(.Call(stats:::C_pwilcox, c(150, 40, 30), c(20, 4, 6), c(20, 30, 9), TRUE, FALSE))
h(.Call(stats:::C_dwilcox, c(150, 60, 27), c(20, 4, 6), c(20, 30, 9), FALSE))
invisible(.External(stats:::C_wilcox_free))
h(qwilcox(c(.1, .5, .02), c(20, 4, 6), c(20, 30, 9)))
