# Load an installed package with compiled code and use it: glue.
library(glue)
name <- c("alpha", "beta", "gamma")
x <- glue("Item {name} has {nchar(name)} letters")
print(x)
rows <- vapply(1:500, function(i) as.character(glue("row {i}: {i^2}")), "")
print(tail(rows, 2))
print(glue_collapse(name, sep = ", ", last = " and "))
print(glue_data(list(a = 1:3, b = 4:6), "{a}+{b}={a + b}"))
