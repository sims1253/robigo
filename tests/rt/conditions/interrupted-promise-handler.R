# #254: re-forcing a promise whose earlier force was interrupted by an error
# (both inside an error handler closure and across consecutive tryCatch calls)
# restarts evaluation with GNU R's "restarting interrupted promise evaluation"
# warning rather than raising "promise already under evaluation".

f_handler <- function(x) {
  tryCatch(
    x,
    error = function(e) {
      tryCatch(
        x,
        error = function(e2) list(e1 = conditionMessage(e), e2 = conditionMessage(e2))
      )
    }
  )
}

warns <- character()
res1 <- withCallingHandlers(
  f_handler(stop("boom")),
  warning = function(w) {
    warns <<- c(warns, conditionMessage(w))
    invokeRestart("muffleWarning")
  }
)
cat("warns1:", paste(warns, collapse = " | "), "\n")
print(res1)

# Consecutive tryCatch calls on the same promise, where the second force succeeds.
n <- 0L
f_seq <- function(x) {
  a <- tryCatch(x, error = function(e) paste0("err:", conditionMessage(e)))
  b <- x
  list(a = a, b = b)
}
warns2 <- character()
res2 <- withCallingHandlers(
  f_seq({
    n <<- n + 1L
    if (n == 1L) stop("first") else n * 10L
  }),
  warning = function(w) {
    warns2 <<- c(warns2, conditionMessage(w))
    invokeRestart("muffleWarning")
  }
)
cat("warns2:", paste(warns2, collapse = " | "), "\n")
print(res2)
