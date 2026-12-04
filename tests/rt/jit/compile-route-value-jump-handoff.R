# What people write (C1 round 14, Fable's d04): a loop in
# suppressWarnings() or tryCatch() whose complex assignment's value is
# `if (is.na(x[i])) next else …`, in a function whose compile is handed
# off (`id(1, 2)`: cmp.R's check-call note). The `next` leaves the value's
# INCLNKSTK region and is never taken here; the translation refused the
# whole code as malformed ("a stack its own instructions disagree about"),
# so f's calls failed and g's handler hid the error.
options(keep.source = FALSE)
id <- function(v) v
f <- function(x, z = 0) {
  if (z > 99) id(1, 2)
  out <- numeric(length(x))
  suppressWarnings(for (i in seq_along(x)) out[i] <- if (is.na(x[i])) next else sqrt(x[i]))
  out
}
for (k in 1:3) print(tryCatch(f(c(1, 4, 9)), error = function(e) conditionMessage(e)))
g <- function(x, z = 0) {
  if (z > 99) id(1, 2)
  out <- list()
  tryCatch(for (i in seq_along(x)) out[[i]] <- if (is.na(x[i])) next else x[i] * 2, error = function(e) NULL)
  out
}
for (k in 1:3) print(length(g(c(1, 4, 9))))
