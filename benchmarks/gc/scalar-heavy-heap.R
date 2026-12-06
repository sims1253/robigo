# M8 scalar-heavy live heap benchmark (docs/g3.md §13, X3 reopening row):
# Large live heap made almost entirely of length-1 vectors (5e7 scalar
# integers in a list: ~3.5 GB live) with steady short-lived scalar/vector
# allocations triggering repeated GC cycles.

t_start <- proc.time()[3]

# 1. Build ~3.5 GB scalar-heavy live heap (50 million length-1 vectors)
scalars <- as.list(seq_len(50000000L))

g_build <- gc()
live_mib <- sum(g_build[, 2L])
t_built <- proc.time()[3]

# 2. Steady short-lived allocation phase:
#    600 iterations allocating short-lived vectors + scalars (~4.8 GB churn).
#    gcinfo(TRUE) reports every collection, including sub-ms ones.
gc.time(TRUE)
g0 <- gc.time()[3]
t0 <- proc.time()[3]

pauses <- numeric(600L)
n_pos <- 0L
g_prev <- g0
acc <- 0.0

invisible(gcinfo(TRUE))
for (iter in seq_len(600L)) {
  tmp_v <- numeric(1000000L) + iter
  tmp_l <- as.list(seq_len(2000L))
  acc <- acc + tmp_v[1L] + tmp_l[[2000L]]
  g_now <- gc.time()[3]
  if (g_now > g_prev) {
    n_pos <- n_pos + 1L
    pauses[n_pos] <- (g_now - g_prev) * 1000.0
    g_prev <- g_now
  }
}
invisible(gcinfo(FALSE))

t1 <- proc.time()[3]
g1 <- gc.time()[3]

chk <- scalars[[1L]] + scalars[[50000000L]] + acc

pos_str <- if (n_pos > 0L) paste(sprintf("%.3f", pauses[seq_len(n_pos)]), collapse = ",") else ""
cat(sprintf("PAUSES_MS %s\n", pos_str))
cat(sprintf(
  "RESULT live_mib=%.1f build_s=%.3f steady_s=%.3f total_s=%.3f gc_s=%.3f chk=%.1f\n",
  live_mib,
  t_built - t_start,
  t1 - t0,
  t1 - t_start,
  g1 - g0,
  chk
))
