# enc2utf8() / enc2native() translating more strings than the value stack
# has slots (2^20): one root per translated string overflowed it (data.table's
# test suite, fread of a latin1 file).
x <- rep("caf\xe9", 1100000L)
Encoding(x) <- "latin1"
y <- enc2utf8(x)
length(y)
table(Encoding(y))
identical(y[1100000L], "café")
z <- enc2native(y)
table(Encoding(z))
