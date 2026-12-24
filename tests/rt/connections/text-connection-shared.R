# textConnectionValue()'s vector is a value of its own (ENSURE_NAMEDMAX)
tc <- textConnection(NULL, "w")
writeLines("first", tc)
x <- textConnectionValue(tc)
x[1] <- "changed"
print(textConnectionValue(tc))
writeLines("second", tc)
print(textConnectionValue(tc))
x
close(tc)
tc <- textConnection("out", "w", local = TRUE)
writeLines(c("a", "b"), tc)
y <- textConnectionValue(tc)
y[2] <- "z"
out
cat("tail", file = tc)
close(tc)
out[1] <- "mine"
out
y
# nothing written yet
con <- textConnection(NULL, "w")
x <- textConnectionValue(con)
attr(x, "foo") <- "bar"
dput(textConnectionValue(con))
close(con)
