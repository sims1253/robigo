# Scollate decides its collator at its first call (util.c's
# collationLocaleSet), reading LC_ALL / LC_COLLATE and R_ICU_LOCALE from the
# environment then: not at startup, and not in operations that make no
# call (numbers, one string, the same CHARSXP behind scmp's or a relop's
# identity test). orderVector1's string sort calls it even for the same
# string (rank's ties).
x <- c("b", "A", "a", "B", "_x", "Z")
old <- Sys.getenv("LC_ALL")
Sys.setenv(LC_ALL = "C")
print(sort(x))
print(icuGetCollate())
Sys.setenv(LC_ALL = old)
print(Sys.setlocale("LC_COLLATE", "C.UTF-8"))
print(order(c(2, 1)))
print(is.unsorted(c(1, 2)))
print(sort("a"))
print(sort(c("a", "a")))
print(max("a"))
print(pmax("a", "a"))
print("a" < "a")
print(icuGetCollate())
print(rank(c("a", "a")))
print(icuGetCollate())
print(Sys.setlocale("LC_COLLATE", "C.UTF-8"))
Sys.setenv(R_ICU_LOCALE = "C")
print(sort(x))
print(icuGetCollate())
Sys.unsetenv("R_ICU_LOCALE")
print(Sys.setlocale("LC_COLLATE", "C.UTF-8"))
print(sort(x))
print(icuGetCollate())
