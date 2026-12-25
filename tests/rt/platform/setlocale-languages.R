# A session started in sv_SE.UTF-8 (setlocale-languages.locale; .requires
# glibc-locpath: only the names are real, as in setlocale-de-de.R), then the
# order each language's ICU collation gives the same words.
x <- c("a", "A", "z", "Z", "\u00e5", "\u00c5", "\u00e4", "\u00f6", "\u00f8", "\u00e6", "\u00fc", "y", "v", "w",
  "n", "\u00f1", "o", "c", "ch", "\u010d", "d", "h", "i", "\u0131", "I", "l", "ll", "\u0142", "s", "\u0161", "\u017c",
  "\u0111", "aa", "cz", "cote", "cot\u00e9", "c\u00f4te", "c\u00f4t\u00e9", "\u0430", "\u0451", "\u0436",
  "\u0905", "\u0915", "\u3042", "\u30a2", "\u4e00", "\u4e8c", "\u963f", "\u0e01", "\u0e40\u0e01", "1", "_", "-")
cat(Sys.getlocale("LC_COLLATE"), "\n")
print(sort(x))
print(c(icuGetCollate(), icuGetCollate("valid")))
for (l in c("cs_CZ", "da_DK", "es_ES", "fr_CA", "hi_IN", "ja_JP", "lt_LT", "mr_IN", "nb_NO", "pl_PL", "ru_RU",
  "sr_RS", "sv_SE", "th_TH", "tr_TR", "vi_VN", "zh_CN", "zh_TW", "de_DE", "en_US")) {
  cat(Sys.setlocale("LC_COLLATE", paste0(l, ".UTF-8")), "")
  s <- sort(x)
  cat(icuGetCollate(), icuGetCollate("valid"), "\n", s, "\n")
}
# back to C, and to the session's own
Sys.setlocale("LC_COLLATE", "C")
print(sort(c("b", "A", "\u00e4", "a")))
Sys.setlocale("LC_COLLATE", "sv_SE.UTF-8")
print(sort(c("b", "\u00f6", "A", "\u00e4", "\u00e5", "a", "z")))
print("\u00e4" > "z")
