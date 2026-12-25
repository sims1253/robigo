# Single-key ordering and name repair. Run with LC_ALL=C.UTF-8.
# Report CPU and elapsed seconds separately on shared build hosts.
set.seed(815)
n <- 200000L
s_rep <- sample(paste0("item", 1:1000), n, TRUE)
s_uniq <- paste0("item", sample.int(n))
x_dbl <- runif(n)
u <- paste0("key", 1:500000)
d <- rep(u[1:1000], 500)
timed <- function(label, f, size = n) {
    cpu <- elapsed <- numeric(3)
    for (i in 1:3) {
        gc()
        start <- proc.time()
        ans <- f()
        t <- proc.time() - start
        stopifnot(length(ans) == size)
        cpu[i] <- t[1L] + t[2L]
        elapsed[i] <- t[3L]
    }
    cat(label, "cpu", cpu, "elapsed", elapsed, "\n")
}
timed("order_rep", function() order(s_rep))
timed("sort_rep", function() sort(s_rep))
timed("order_uniq", function() order(s_uniq))
timed("sort_uniq", function() sort(s_uniq))
timed("factor_uniq", function() factor(s_uniq))
timed("rank_rep", function() rank(s_rep))
timed("rank_dbl", function() rank(x_dbl))
timed("lt", function() s_rep < s_uniq)
timed("unique", function() make.unique(u), length(u))
timed("dups", function() make.unique(d), length(d))
