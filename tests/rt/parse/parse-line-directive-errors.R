# Parse errors after a `#line N "file"` directive (#1023): processLineDirective
# sets xxlineno, so the error's line, the context's line numbers and a
# condition's lineno count from N; a quoted file becomes the parse's file
# (setParseFilename: parseError's prefix, and a condition's filename under
# keep.source); the directive blanks the context buffer, so the context
# starts after it. Only a `#` at column 1 outside a string starts one.
show <- function(e) cat(class(e)[1], "|", conditionMessage(e), "|", e$filename, e$lineno, e$colno, "\n")
t <- function(txt, ks = TRUE) tryCatch({parse(text = txt, keep.source = ks); cat("ok\n")}, error = show)
for (ks in c(TRUE, FALSE)) {
  cat("== keep.source =", ks, "\n")
  t("x <- 1\n#line 7 \"other.R\"\ny <- 1e", ks)
  t("x <- 1\n#line 7\ny <- 1e", ks)
  t("x <- 1\n#line 7 \"other.R\"\ny <- '\\q'", ks)
  t("x <- 1\n#line 7 \"other.R\"\ny <- 2\nz <- 1e", ks)
  t("x <- 1\n#line 7 \"other.R\"\ny <- 2\nw <- 3\nz <- 1e", ks)
  t("x <- 1\n#line 7 \"other.R\" trailing\ny <- 1e", ks)
  t("#line 7 \"a.R\"\nx <- 1\n#line 20 \"b.R\"\ny <- 1e", ks)
  t("#line 7 \"a.R\"\nx <- (1\n#line 20\n+ ) ", ks)
  t("x <- 1 #line 7\ny <- 1e", ks)
  t("{\n#line 7 \"o.R\"\n1 |> 2\n}", ks)
  t("#line 7 \"o.R\"\nf(\n", ks)
}
t("x <- \"\n#line 9\"\ny <- 1e")
t("x <- `\n#line 9 \"q.R\"`\ny <- 1e")
t("x <- 1e\n#line 9 \"q.R\"\ny <- 1")
t("x <- 1\n#line 9 \"q.R\"")
t("x <- 1\n#line 9 \"q.R\"\n")
t("x <- (\n#line 9 \"q.R\"\n")
t("x <- 1\n #line 9 \"q.R\"\ny <- 1e")
t("x <- 1\n#line 9 \"q.R\"\n\ty <- 1e")
t("x <- 1\n#line9 \"q.R\"\ny <- 1e")
t("x <- 1\n#line x \"q.R\"\ny <- 1e")
t("x <- 1\n#line 9 \"q.R\"\ny <- 1 |> 2\n")
t("x <- 1\n#line 9 \"q.R\"\nfunction(a, a) 1\n")
f <- tempfile(fileext = ".R")
writeLines(c("x <- 1", "#line 30 \"z.R\"", "y <- 1e"), f)
tryCatch(parse(f), error = function(e) cat(sub(f, "F", conditionMessage(e), fixed = TRUE), "\n"))
tryCatch(parse(f, keep.source = FALSE), error = function(e) cat(sub(f, "F", conditionMessage(e), fixed = TRUE), "\n"))
str2 <- tryCatch(str2lang("x\n#line 5 \"s.R\"\n1e"), error = function(e) cat(conditionMessage(e), "\n"))
