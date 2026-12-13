RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: replace
### Title: Replace Values in a Vector
### Aliases: replace
### Keywords: manip

### ** Examples

x <- 1:5
replace(x, c(2, 5), c(8, 9))  # returns a modified copy
identical(x, 1:5)             # TRUE, x is not modified



