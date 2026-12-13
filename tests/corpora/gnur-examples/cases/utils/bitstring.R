RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
### Name: bitstring
### Title: Bit-level representation of R atomic vectors
### Aliases: bitstring bitstring.default bitstring.raw bitstring.integer
###   bitstring.numeric format.bitstring print.bitstring
### Keywords: utilities

### ** Examples


x <- bitstring(pi^((-3):3))
x
print(x, sep = "-")

bitstring(seq(-3, 3))
bitstring(seq(-3, 3) |> as.numeric())
bitstring(c(NA_real_, NaN, Inf, -Inf))
bitstring(NA_integer_)
bitstring(charToRaw("bits"))




