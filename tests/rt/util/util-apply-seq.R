# Util, apply, seq builtins: crc64, icuGetCollate/icuSetCollate, pretty, rapply, sequence

# crc64
print(.Internal(crc64("")))
print(.Internal(crc64("hello world")))
print(.Internal(crc64(NA_character_)))
print(tryCatch(.Internal(crc64(123)), error = conditionMessage))

# icuGetCollate / icuSetCollate
print(icuGetCollate())
invisible("a" < "b")
print(icuGetCollate())
icuSetCollate(locale = "ASCII")
print(icuGetCollate())
icuSetCollate(locale = "none")
print(icuGetCollate())
icuSetCollate(locale = "default")
print(icuGetCollate())
icuSetCollate(locale = "C")
print(icuGetCollate())
print("a" < "B")
print(tryCatch(icuSetCollate("ASCII"), error = conditionMessage))

# pretty (test .Internal(pretty(...)) directly; base::pretty.default calls range())
print(.Internal(pretty(1, 15, 5L, 2L, 0.75, c(1.5, 2.75, 20), 0L, TRUE)))
print(.Internal(pretty(1, 15, 10L, 3L, 0.75, c(1.5, 2.75, 20), 0L, TRUE)))
print(.Internal(pretty(0, 0, 5L, 2L, 0.75, c(1.5, 2.75, 20), 0L, TRUE)))
print(.Internal(pretty(0, 10, 5L, 2L, 0.75, c(1.5, 2.75, 20), 0L, FALSE)))
print(.Internal(pretty(0, 10, 5L, 2L, 0.75, c(1.5, 2.75, 20), 1L, TRUE)))
print(.Internal(pretty(0, .Machine$double.xmax, 5L, 2L, 0.75, c(1.5, 2.75, 20), 2L, TRUE)))
# Overflowing range triggers both warnings without panicking
print(suppressWarnings(.Internal(pretty(-.Machine$double.xmax, .Machine$double.xmax, 1L, 0L, 0.75, c(1.5, 2.75, 20), 0L, TRUE))))

# rapply
X <- list(a = 1L, b = list(c = 2.5, d = "hi", e = list(f = 3L)), g = TRUE)
print(rapply(X, function(z) z * 10, classes = c("integer", "numeric"), how = "replace"))
print(rapply(X, function(z) z * 10, classes = "integer", how = "list", deflt = -1))
print(rapply(X, function(z, k) z + k, classes = "integer", how = "unlist", k = 100L))

# sequence (R 4.6.2 4-arg internal with recycle)
print(sequence(c(3L, 2L)))
print(sequence(c(3L, 2L), from = c(10L, 20L), by = c(2L, -1L)))
print(sequence(3L, from = c(1L, 10L), recycle = TRUE))
print(sequence(integer(0)))
print(sequence(c(2L, 3L), from = integer(0), recycle = TRUE))
print(tryCatch(sequence(c(2L, 3L), from = integer(0), recycle = FALSE), error = conditionMessage))
print(tryCatch(sequence(c(2L, -1L)), error = conditionMessage))
# warn=2: warning never returns, so once-per-session flag stays unset
ow <- options(warn = 2)
print(tryCatch(sequence(1L, from = 1:2), error = conditionMessage))
print(tryCatch(sequence(1L, from = 1:2), error = conditionMessage))
options(ow)
