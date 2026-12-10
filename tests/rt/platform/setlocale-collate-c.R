# Scollate's collator in a session started with LC_ALL=C
# (setlocale-collate-c.locale): strcoll, also after Sys.setlocale names
# C.UTF-8, since the environment's LC_ALL takes precedence; R's UTF-8
# switch follows LC_CTYPE.
x <- c("b", "A", "a", "B", "_x", "Z")
show <- function() print(c(sort(x), icuGetCollate()))
show()
print(Sys.setlocale("LC_COLLATE", "C.UTF-8"))
show()
print(Sys.setlocale("LC_COLLATE", "C"))
show()
print(Sys.setlocale("LC_ALL", "C.UTF-8"))
show()
print(l10n_info()$`UTF-8`)
print(Sys.setlocale("LC_ALL", "C"))
show()
print(l10n_info()$`UTF-8`)
