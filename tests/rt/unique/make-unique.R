# Reserve names later in the input before choosing suffixes.
print(make.unique(c("a", "a", "a.1", "a.3", "a", "a.1", "a.1.1")))
print(make.unique(c("a", "a.1", "a", "a")))
print(make.unique(c("", "", ".1", "a", "a", "a2", "a1"), sep = ""))
print(make.unique(c(NA, NA, "NA", "NA", "NA__1", NA), sep = "__"))
print(make.unique(c("a", "a", "aNA1"), sep = NA_character_))
print(make.unique(c("\u00e9", "a", "\u00e9"), sep = "-"))
b <- "\xff"
Encoding(b) <- "bytes"
print(tryCatch(make.unique(c("a", b)), error = conditionMessage))
