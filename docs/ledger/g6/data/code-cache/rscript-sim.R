# A typical simulation script: a user function with a scalar loop, replicated.
set.seed(2)
walk <- function(n) {
  pos <- 0
  hits <- 0L
  for (i in seq_len(n)) {
    pos <- pos + if (runif(1) < 0.5) -1 else 1
    if (pos == 0) hits <- hits + 1L
  }
  hits
}
r <- vapply(1:40, function(k) walk(500), integer(1))
print(summary(r))
boot <- replicate(200, mean(sample(r, replace = TRUE)))
print(round(quantile(boot, c(0.025, 0.975)), 2))
