# Run with Rscript --vanilla or .robigo/bin/robigo --vanilla --slave -f.
# Elapsed milliseconds per call. Time batches for short operations and
# take the minimum after warm-up to reduce interference on shared hosts.
n <- 20000L
x <- paste0("abc", seq_len(n), "def", rev(seq_len(n)))
x8 <- paste0("\u00e9bc", seq_len(n), "d\u00ebf", rev(seq_len(n)))
s8 <- strrep("caf\u00e9 12 ", 8000)
s1 <- strrep("cafe 12 ", 8000)
b <- function(name, expr) {
  f <- eval(call("function", NULL, substitute(expr)), parent.frame())
  f()
  one <- system.time(f())[[3]]
  k <- max(1L, min(50L, as.integer(ceiling(0.02 / max(one, 0.0004)))))
  runs <- if (one > 0.3) 2L else 5L
  t <- vapply(seq_len(runs), function(i) {
    system.time(for (j in seq_len(k)) f())[[3]] / k
  }, 0)
  cat(sprintf("%s\t%.3f\n", name, 1000 * min(t)))
}

b("grepl [0-9]+", grepl("[0-9]+", x, perl = TRUE))
b("regexpr [0-9]+", regexpr("[0-9]+", x, perl = TRUE))
b("regexpr (named groups)", regexpr("(?<a>[a-z]+)(?<d>[0-9]+)", x, perl = TRUE))
b("regexpr utf8", regexpr("([0-9]+)", x8, perl = TRUE))
b("gregexpr [0-9]+", gregexpr("[0-9]+", x, perl = TRUE))
b("gregexpr ([0-9]+)", gregexpr("([0-9]+)", x, perl = TRUE))
b("gregexpr utf8 ([0-9]+)", gregexpr("([0-9]+)", x8, perl = TRUE))
b("sub [0-9]+ literal", sub("[0-9]+", "X", x, perl = TRUE))
b("sub case", sub("([a-z])([a-z]+)", "\\U\\1\\E\\L\\2", x, perl = TRUE))
b("sub ([0-9]+)", sub("([0-9]+)", "<\\1>", x, perl = TRUE))
b("gsub [0-9]+ literal", gsub("[0-9]+", "X", x, perl = TRUE))
b("gsub ([0-9]+)", gsub("([0-9]+)", "<\\1>", x, perl = TRUE))
b("gsub \\U\\1", gsub("([a-z]+)", "\\U\\1", x, perl = TRUE))
b("gsub \\U\\1\\E\\L\\2 utf8", gsub("(\\w)(\\w*)", "\\U\\1\\E\\L\\2", x8, perl = TRUE))
b("strsplit d", strsplit(x, "d[a-z]", perl = TRUE))
b("long utf8 gsub", gsub("[0-9]+", "X", s8, perl = TRUE))
b("long utf8 gsub \\1", gsub("([0-9]+)", "<\\1>", s8, perl = TRUE))
b("long utf8 gregexpr", gregexpr("[0-9]+", s8, perl = TRUE))
b("long utf8 gregexpr ()", gregexpr("([a-z]+)|([0-9]+)", s8, perl = TRUE))
b("long utf8 strsplit", strsplit(s8, " ", perl = TRUE))
b("long ascii gregexpr ()", gregexpr("([0-9]+)", s1, perl = TRUE))
b("long ascii gsub \\1", gsub("([0-9]+)", "<\\1>", s1, perl = TRUE))
one <- "abc12"
b("1000x one-element gsub", for (i in 1:1000) gsub("([0-9]+)", "<\\1>", one, perl = TRUE))
b("1000x one-element regexpr", for (i in 1:1000) regexpr("([0-9]+)", one, perl = TRUE))
b("fixed gsub (control)", gsub("bc", "X", x, fixed = TRUE))
b("TRE gsub (control)", gsub("([0-9]+)", "<\\1>", x[1:4000]))
