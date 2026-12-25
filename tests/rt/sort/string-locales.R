# The glibc locale fixture selects English ICU by name. Exercise the
# large-vector path on entirely ASCII inputs that change order by locale.
x <- rep(c("ch", "c", "h", "i", "a", "A", "A ", "aB", "", "_", "2", NA), 4L)
show <- function() {
    print(c(x[5] < x[6], x[1] < x[3], x[5] < x[2]))
    print(order(x, na.last = FALSE, decreasing = TRUE, method = "shell"))
    print(match(sort(x, method = "shell"), x))
    print(rank(x, na.last = "keep")[1:12])
    print(match(levels(factor(x)), x))
}
show()
invisible(Sys.setlocale("LC_COLLATE", "C"))
show()
invisible(Sys.setlocale("LC_COLLATE", "en_US.UTF-8"))
show()
# Czech has a contraction for "ch" after "h". Neither the contraction
# nor the configured case order may use root ASCII primary keys.
icuSetCollate(locale = "cs", case_first = "upper")
show()
# The trailing space is part of the name in GNU R's util.c ATtable.
icuSetCollate(strength = "primary ")
show()
print(order(x, method = "radix"))
print(match(sort(x, method = "radix", na.last = TRUE), x))
