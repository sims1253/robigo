# A session started in en_US.UTF-8 (setlocale-en-us.locale; .requires
# glibc-locpath: scripts/locale-path.sh's en_US.UTF-8 is glibc's C.UTF-8,
# so only the names, the codeset, R's UTF-8 switch and ICU's choice of
# collator by name are real; no category's data is recorded here). The
# session first, then Sys.setlocale to C and back to the startup names:
# Scollate's collator (ICU's root, English's, then strcoll under "C"), R's
# UTF-8 switch, and a locale the C library does not have.
cat(Sys.getlocale("LC_CTYPE"), l10n_info()$`UTF-8`, "\n")
x <- c("b", "A", "a", "B", "_x", "Z")
show <- function() print(c(sort(x), icuGetCollate()))
show()
print(Sys.setlocale("LC_COLLATE", "C"))
show()
print(Sys.setlocale("LC_COLLATE", "en_US.UTF-8"))
show()
print(Sys.setlocale("LC_CTYPE", "C"))
print(l10n_info()$`UTF-8`)
print(Sys.setlocale("LC_CTYPE", "en_US.UTF-8"))
print(l10n_info()$`UTF-8`)
print(Sys.setlocale("LC_ALL", "C"))
show()
print(l10n_info()$`UTF-8`)
print(Sys.setlocale("LC_ALL", ""))
show()
print(l10n_info()$`UTF-8`)
print(Sys.getlocale())
print(suppressWarnings(Sys.setlocale("LC_COLLATE", "xx_NOWHERE.UTF-8")))
print(tryCatch(Sys.setlocale("LC_TIME", "xx_NOWHERE.UTF-8"), warning = conditionMessage))
# no collator in en_US.UTF-8 (the environment's LC_ALL "C", then
# icuSetCollate's "none"): strcoll in that locale, for sort and for a
# factor's levels (sortVector). Only a, b and c: their order is the same
# in every locale's strcoll, so nothing here reads the C.UTF-8 data behind
# LOCPATH's en_US.UTF-8 (and nothing tells strcoll from strcmp; the CLI
# test front_end::icu_none_collates_with_strcoll does, with real data).
y <- c("b", "c", "a")
old <- Sys.getenv("LC_ALL")
Sys.setenv(LC_ALL = "C")
print(Sys.setlocale("LC_COLLATE", "en_US.UTF-8"))
print(c(sort(y), icuGetCollate()))
print(levels(utils::type.convert(y, as.is = FALSE)))
Sys.setenv(LC_ALL = old)
print(Sys.setlocale("LC_COLLATE", "en_US.UTF-8"))
invisible(icuSetCollate(locale = "none"))
print(c(sort(y), icuGetCollate()))
print(levels(utils::type.convert(y, as.is = FALSE)))
invisible(icuSetCollate(locale = "ASCII"))
print(c(sort(y), icuGetCollate()))
