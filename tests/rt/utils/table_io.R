library(utils)

df <- data.frame(
  i = c(1L, 2L, NA_integer_),
  d = c(1.5, -2.25, 3.0),
  l = c(TRUE, FALSE, NA),
  s = c("a", "b,c", "d\"e"),
  stringsAsFactors = FALSE
)

tf <- tempfile(fileext = ".csv")
write.csv(df, tf, row.names = FALSE)
df2 <- read.csv(tf, stringsAsFactors = FALSE)
print(df2)
cat("identical:", identical(df, df2), "\n")
cat("count.fields:", paste(count.fields(tf, sep = ","), collapse = ","), "\n")
unlink(tf)

# write.table / read.table with dec = "," and sep = ";"
tf2 <- tempfile(fileext = ".txt")
write.table(data.frame(x = c(1.5, 2.5), y = c("p", "q")), tf2,
            sep = ";", dec = ",", row.names = FALSE)
print(readLines(tf2))
print(read.table(tf2, header = TRUE, sep = ";", dec = ","))
unlink(tf2)

# type.convert
print(type.convert(c("1", "2", "NA"), as.is = TRUE))
print(type.convert(c("1.5", "2.5"), as.is = TRUE))
print(type.convert(c("TRUE", "FALSE"), as.is = TRUE))
print(type.convert(c("b", "a", "b"), as.is = FALSE))
# blank string with newline and NBSP (S12)
print(type.convert(c("1", "\n"), as.is = TRUE))
print(type.convert(c("1", "\u00a0"), as.is = TRUE))
# accuracy-loss warning (S13)
w <- tryCatch(
  type.convert("1234567890123456789", as.is = TRUE, numerals = "warn.loss"),
  warning = function(e) conditionMessage(e)
)
cat("warn.loss:", w, "\n")
