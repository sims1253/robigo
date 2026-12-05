# Fuzzy grep (agrep, agrepl, aregexec, adist), grepRaw, pcre_config

# agrep / agrepl
x <- c(a = "lasy", b = "1 lazy 2", c = "LASY", d = NA_character_, e = "xyz")
print(agrep("laysy", x, max.distance = 2))
print(agrep("laysy", x, max.distance = 2, value = TRUE))
print(agrep("laysy", x, max.distance = 2, ignore.case = TRUE))
print(agrepl("laysy", x, max.distance = 2))
print(agrep(NA_character_, x))

# aregexec (internal directly, since utils::aregexec is in utils package)
print(.Internal(aregexec("laysy", c("1 lazy 2", "xyz", NA_character_), c(2, NA, NA, NA, NA), c(1L, 1L, 1L), FALSE, TRUE, FALSE)))
# unmatched optional capture group reports 0 for position and length
print(.Internal(aregexec("(a)?b", "b", c(0, NA, NA, NA, NA), c(1L, 1L, 1L), FALSE, FALSE, FALSE)))
# bytes-marked second pattern element does not switch mode, raises nchar error
bpat <- "x\xff"
Encoding(bpat) <- "bytes"
print(tryCatch(suppressWarnings(.Internal(aregexec(c("a", bpat), "\u00e9a", c(0, NA, NA, NA, NA), c(1L, 1L, 1L), FALSE, TRUE, FALSE))), error = conditionMessage))

# adist (internal directly, since utils::adist is in utils package)
print(.Internal(adist(
  list(utf8ToInt("kitten"), utf8ToInt("flaw")),
  list(utf8ToInt("sitting"), utf8ToInt("lawn")),
  c(1, 1, 1), TRUE, TRUE, FALSE, FALSE, FALSE
)))
print(.Internal(adist(
  c(p = "abc", q = NA_character_),
  c(u = "xxabcyy", v = "axc"),
  c(1L, 1L, 1L), TRUE, TRUE, TRUE, FALSE, FALSE
)))

# grepRaw
raw_text <- charToRaw("foo bar foo baz foo")
raw_pat <- charToRaw("foo")
print(grepRaw(raw_pat, raw_text, fixed = TRUE))
print(grepRaw(raw_pat, raw_text, fixed = TRUE, all = TRUE))
print(grepRaw(raw_pat, raw_text, fixed = TRUE, value = TRUE))
print(grepRaw(raw_pat, raw_text, fixed = TRUE, value = TRUE, invert = TRUE))
print(grepRaw(raw_pat, raw_text, fixed = TRUE, all = TRUE, value = TRUE, invert = TRUE))
print(grepRaw(charToRaw("f.."), raw_text, all = TRUE))
print(grepRaw(charToRaw("f.."), raw_text, all = TRUE, value = TRUE))
print(grepRaw(charToRaw("FOO"), raw_text, ignore.case = TRUE, all = TRUE))
# Embedded NUL in fixed mode
with_nul <- as.raw(c(0x61, 0x00, 0x62, 0x00, 0x61))
print(grepRaw(as.raw(c(0x00, 0x62)), with_nul, fixed = TRUE))

# pcre_config
print(pcre_config())
