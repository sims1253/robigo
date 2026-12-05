# tracemem(), untracemem(), retracemem(), tracingState() on copies and coercions.

capture_tracemem <- function(expr) {
  tf <- tempfile()
  sink(tf)
  on.exit(sink(), add = TRUE)
  eval.parent(substitute(expr))
  sink()
  on.exit()
  lines <- readLines(tf)
  gsub("0x[0-9a-f]+", "0xADDR", lines)
}

x <- c(1, 2, 3)
a1 <- tracemem(x)
cat("addr_ok:", grepl("^<0x[0-9a-f]+>$", a1), "\n")
cat("retracemem_same:", identical(retracemem(x), a1), "\n")

# In-place modification of unshared vector: no copy
out_inplace <- capture_tracemem({
  x[1] <- 10
})
cat("inplace_lines:", length(out_inplace), "\n")
cat("same_after_inplace:", identical(retracemem(x), a1), "\n")

# Shared vector modification: copies and propagates RTRACE
y <- x
out_shared <- capture_tracemem({
  y[2] <- 20
})
print(out_shared)
a2 <- retracemem(y)
cat("changed_after_shared_copy:", !identical(a2, a1) && grepl("^<0x[0-9a-f]+>$", a2), "\n")

# Coercion of traced vector: copies and propagates RTRACE
out_coerce <- capture_tracemem({
  z <- as.integer(y)
})
print(out_coerce)
a3 <- retracemem(z)
cat("changed_after_coerce:", !identical(a3, a2) && grepl("^<0x[0-9a-f]+>$", a3), "\n")

# Stack dump includes caller function name
mut_fn <- function(v) {
  v[1] <- 99
  v
}
out_stack <- capture_tracemem({
  z2 <- mut_fn(z)
})
print(out_stack)
untracemem(z2)

# untracemem stops tracing
untracemem(y)
cat("untraced_is_null:", is.null(retracemem(y)), "\n")

# retracemem with previous re-enables tracing and reports
out_retrace <- capture_tracemem({
  r <- retracemem(y, previous = a1)
})
print(out_retrace)
cat("retracemem_prev_was_null:", is.null(r), "\n")
cat("retracemem_now_traced:", grepl("^<0x[0-9a-f]+>$", retracemem(y)), "\n")
untracemem(y)
untracemem(x)
untracemem(z)

# tracingState(FALSE) suppresses tracemem reports
w <- c(1, 2)
aw <- tracemem(w)
out_off <- capture_tracemem({
  old <- tracingState(FALSE)
  w2 <- w
  w2[1] <- 99
  tracingState(old)
})
cat("tracing_off_lines:", length(out_off), "\n")
untracemem(w)
untracemem(w2)

# error cases
tryCatch(tracemem(sum), error = function(e) conditionMessage(e))
tryCatch(tracemem(NULL), error = function(e) conditionMessage(e))
tryCatch(tracemem(new.env()), error = function(e) conditionMessage(e))
tryCatch(untracemem(sum), error = function(e) conditionMessage(e))
tryCatch(retracemem(sum), error = function(e) conditionMessage(e))
tryCatch(retracemem(c(1, 2), previous = 123), error = function(e) conditionMessage(e))
