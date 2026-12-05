# textConnection write/append modes and textConnectionValue

# NULL target
tc <- textConnection(NULL, "w")
writeLines(c("alpha", "beta"), tc)
cat("null target:", paste(textConnectionValue(tc), collapse = ","), "\n")
close(tc)

# local env target + binding lock/unlock + incomplete last line
e <- new.env(parent = emptyenv())
tc2 <- textConnection("out", "w", local = TRUE)
cat("hello", file = tc2)
cat("incomplete:", isIncomplete(tc2), "\n")
cat(" world\nsecond\n", file = tc2)
cat("incomplete after nl:", isIncomplete(tc2), "\n")
cat("locked while open:", bindingIsLocked("out", environment()), "\n")
cat("mid value:", paste(textConnectionValue(tc2), collapse = "|"), "\n")
cat("tail", file = tc2)
close(tc2)
cat("locked after close:", bindingIsLocked("out", environment()), "\n")
cat("final out:", paste(out, collapse = "|"), "\n")

# append mode
tc3 <- textConnection("out", "a", local = TRUE)
writeLines("third", tc3)
close(tc3)
cat("after append:", paste(out, collapse = "|"), "\n")

# append mode preserving NA_character_ and names
out_na <- c(first = "keep", second = NA_character_)
tc_na <- textConnection("out_na", "a", local = TRUE)
writeLines("added", tc_na)
close(tc_na)
cat("append NA:", is.na(out_na), "names:", paste(names(out_na), collapse = "|"), "\n")

# sink() into named textConnection updates after print() before sink() pops
tc5 <- textConnection("sink_out", "w", local = TRUE)
sink(tc5)
print(123L)
seen_mid <- sink_out
sink()
close(tc5)
cat("sink print mid:", seen_mid, "\n")

# sink() into textConnection(NULL, "w")
tc4 <- textConnection(NULL, "w")
sink(tc4)
cat("from sink 1\n")
cat("from sink 2\n")
sink()
cat("sink captured:", paste(textConnectionValue(tc4), collapse = "|"), "\n")
close(tc4)
