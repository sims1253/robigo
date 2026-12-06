# M8 large live heap benchmark (docs/g3.md §13):
# >4 GB live heap (mix of numeric vectors, pointer-rich list of length-1
# vectors, unique strings, and a hashed environment) with steady short-lived
# allocations triggering repeated GC cycles.
#
# Measures: live heap MiB after build-phase gc(), total wall time, steady-phase
# wall time, steady-phase GC time (gc.time()), exact steady-phase GC count
# (via gcinfo(TRUE)), and per-collection pause distribution (p50/p99/max).

t_start <- proc.time()[3]

# 1. Build >4 GB live heap:
#    - 350 double vectors x 1e6 doubles = 2,800 MB raw numeric payload
#    - 2e7 length-1 integers in a list = ~1,200 MB (20M pointer edges)
#    - 2e6 unique strings = ~200 MB (2M cached CHARSXPs)
#    - hashed environment with 1e5 bindings
big_vecs <- lapply(seq_len(350L), function(i) numeric(1000000L) + as.double(i))
big_list <- as.list(seq_len(20000000L))
big_strs <- paste0("session_key_", seq_len(2000000L))
big_env <- new.env(hash = TRUE, size = 100000L)
for (i in seq_len(100000L)) {
  assign(paste0("k", i), i + 0.5, envir = big_env)
}

g_build <- gc()
live_mib <- sum(g_build[, 2L])
t_built <- proc.time()[3]

# 2. Steady short-lived allocation phase:
#    600 iterations, each allocating ~8 MB of short-lived vectors + small lists
#    (~4.8 GB total churn; well below heap headroom so at most 1 GC runs per
#    iteration). gcinfo(TRUE) reports every collection, including sub-ms ones.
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

# Keep live structures reachable past the steady phase
chk <- big_vecs[[350L]][1L] + big_list[[20000000L]] + nchar(big_strs[[2000000L]]) +
  get("k100000", envir = big_env) + acc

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
