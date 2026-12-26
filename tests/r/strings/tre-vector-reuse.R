# Byte offsets in repeated subjects, recycled patterns and translated text.
x <- c(a = "a::b::", b = "a::b::", c = "", d = NA_character_, e = "::a::::")
s <- strsplit(x, "::")
s[[1]][1] <- "changed"
print(s)
print(strsplit(c("aba", "aaaaa", "", NA_character_), "aa", fixed = TRUE))
print(strsplit(c("a1b2", "é1λ2", ""), "(?=[0-9])", perl = TRUE))
print(strsplit(c("αéβé", "a,b;c", "éé", "a;;b"), c("é", "[,;]")))
print(lengths(strsplit(strrep("ab", 2100), character(0))))

# Mix approximate, exact and absent hits across ASCII and wide subjects.
x <- c("brown", "brow", "brøwn", "", "BROWN", "brouwn", NA_character_)
print(agrepl("brown", x))
print(agrep("br[oa]wn", x, fixed = FALSE, ignore.case = TRUE))
print(agrepl("brown", x, costs = list(insertions = 0, deletions = 1, substitutions = 2)))
print(agrep("brown", x, max.distance = 0))

x <- c("zzz7", "zzz", "", "ZZZ3", "azzZ5", NA_character_)
print(grep("^zzz[0-9]+$", x, ignore.case = TRUE, invert = TRUE, value = TRUE))
print(gregexpr("z[0-9]+", x))
print(regexec("(z+)\\1", x))
