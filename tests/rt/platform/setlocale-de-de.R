# A session started in de_DE.UTF-8 (setlocale-de-de.locale; .requires
# glibc-locpath: scripts/locale-path.sh's de_DE.UTF-8 is glibc's C.UTF-8,
# so only the names, the codeset, R's UTF-8 switch and ICU's choice of
# collator by name are real; no category's data is recorded here).
# ICU 76.1's default ("standard") collation for German is untailored root
# (only de@collation=phonebook tailors), so sort()/order()/ls()/comparisons
# use ICU's root collator with valid locale "de".
cat(Sys.getlocale("LC_CTYPE"), Sys.getlocale("LC_COLLATE"), l10n_info()$`UTF-8`, "\n")
x <- c(
  "a", "A", "ä", "Ä", "ae",
  "b", "B",
  "o", "O", "ö", "Ö", "oe",
  "u", "U", "ü", "Ü", "ue",
  "ss", "ß", "Strasse", "Straße",
  "z", "Z",
  "_x", "-x", ".x", "a b", "a-b", "ab", "1", "10", "2"
)
print(sort(x))
print(order(x))
print(c(icuGetCollate(), icuGetCollate("valid")))

# ls() sorts binding names with Scollate
e <- new.env(parent = emptyenv())
for (nm in x) assign(nm, 1L, envir = e)
print(ls(e, all.names = TRUE))

# relational comparisons on umlauts, ß, mixed case and punctuation
print(c(
  "a" < "A",
  "A" < "ä",
  "ä" < "Ä",
  "Ä" < "ae",
  "ä" < "b",
  "ss" < "ß",
  "ß" < "st",
  "Strasse" < "Straße",
  "_" < "-",
  "-" < "1",
  "a b" < "a-b",
  "a-b" < "ab",
  "ä" == "ä",
  "ß" == "ss"
))
print(x < "b")
print(x <= "ß")

# Sys.setlocale to C and back to de_DE.UTF-8
y <- c("b", "A", "a", "B", "ä", "ß", "ss", "_x")
print(Sys.setlocale("LC_COLLATE", "C"))
print(c(sort(y), icuGetCollate()))
print(Sys.setlocale("LC_COLLATE", "de_DE.UTF-8"))
print(c(sort(y), icuGetCollate(), icuGetCollate("valid")))
print(Sys.setlocale("LC_ALL", "C"))
print(l10n_info()$`UTF-8`)
print(Sys.setlocale("LC_ALL", ""))
print(l10n_info()$`UTF-8`)
print(c(sort(y), icuGetCollate(), icuGetCollate("valid")))
