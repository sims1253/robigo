# Saving and restoring the full options() list (as mirai::daemons and
# future::evalFuture do) must succeed, including verbose = FALSE and
# rl_word_breaks.

old <- options()
prev <- options(old)
cat("restored_len_matches:", length(prev) == length(old), "\n")
cat("verbose_is_false:", identical(getOption("verbose"), FALSE), "\n")

# Explicit verbose = FALSE and rl_word_breaks round-trip
orig_wb <- getOption("rl_word_breaks")
invisible(options(verbose = FALSE, rl_word_breaks = " \t\n"))
cat("wb_updated:", identical(getOption("rl_word_breaks"), " \t\n"), "\n")
invisible(options(rl_word_breaks = orig_wb))
cat("wb_restored:", identical(getOption("rl_word_breaks"), orig_wb), "\n")

# Validation errors for rl_word_breaks and mandatory deletion
for (expr in list(
  quote(options(rl_word_breaks = 1L)),
  quote(options(rl_word_breaks = c("a", "b"))),
  quote(options(rl_word_breaks = character(0))),
  quote(options(rl_word_breaks = NULL)),
  quote(options(verbose = NULL)),
  quote(options(verbose = 1L))
)) {
  res <- tryCatch(eval(expr), error = function(e) conditionMessage(e))
  cat(deparse(expr), "->", res, "\n")
}
