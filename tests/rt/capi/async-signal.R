# C code that a signal handler runs while R code runs, outside any native
# call, reads the C API's globals: processx's SIGCHLD handler calls
# R_WeakRefKey on a weak reference it preserved and tests the key with
# isNull, whenever a child exits. robigo-rt crashed there (its C API
# thread-local was null between native calls) in callr's and testthat's
# parallel tests. Here an interval timer's SIGALRM interrupts R code.
dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/async_signal.so"))
spin <- function(seconds) {
  # R code only, no native call, until the time is up
  end <- proc.time()[["elapsed"]] + seconds
  n <- 0
  while (proc.time()[["elapsed"]] < end) n <- n + 1
  n > 0
}
key <- new.env()
invisible(.Call("rt_signal_install", key))
invisible(.Call("rt_signal_arm", 3L))
spin(0.5)
.Call("rt_signal_counts")
rm(key)
invisible(gc())
invisible(.Call("rt_signal_arm", 2L))
spin(0.5)
.Call("rt_signal_counts")
invisible(.Call("rt_signal_uninstall"))
