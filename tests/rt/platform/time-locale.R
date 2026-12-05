# Time, locale, and time-limit builtins: Sys.sleep, Sys.localeconv, date,
# proc.time, setTimeLimit, setSessionTimeLimit.

# Sys.sleep
print(withVisible(Sys.sleep(0)))
print(withVisible(Sys.sleep(0.01)))
print(tryCatch(Sys.sleep(-1), error = function(e) conditionMessage(e)))
print(tryCatch(Sys.sleep(NA), error = function(e) conditionMessage(e)))

# Sys.localeconv
print(Sys.localeconv())

# date
d <- date()
print(is.character(d) && length(d) == 1L && nchar(d) == 24L)
print(grepl("^[A-Z][a-z]{2} [A-Z][a-z]{2} [ 0-9][0-9] [0-9]{2}:[0-9]{2}:[0-9]{2} [0-9]{4}$", d))

# proc.time
pt <- proc.time()
print(class(pt))
print(names(pt))
print(is.double(pt) && length(pt) == 5L)
print(all(pt >= 0))

# setTimeLimit (elapsed limit triggers error, then clears)
err <- tryCatch({
  setTimeLimit(elapsed = 0.1, transient = TRUE)
  repeat { x <- 1 + 1 }
  "no error"
}, error = function(e) conditionMessage(e))
setTimeLimit()
print(err)

# setSessionTimeLimit (clear with Inf)
print(withVisible(setSessionTimeLimit(cpu = Inf, elapsed = Inf)))
