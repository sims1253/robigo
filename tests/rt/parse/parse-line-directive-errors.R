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
# the directive read with the lexer's rules: a number by NumericValue, a
# file only when a `"` follows it (StringValue, escapes decoded); a
# condition's file where the lexer stands; `#line 0` is parseError's
# line 0
for (ks in c(TRUE, FALSE)) {
  t("x <- 1\n#line 7 # \"comment\"\ny <- 1e", ks)
  t("x <- 1\n#line 7L \"a.R\"\ny <- 1e", ks)
  t("x <- 1\n#line 7.5 \"a.R\"\ny <- 1e", ks)
  t("x <- 1\n#line 7 \"a\\\"b.R\"\ny <- 1e", ks)
  t("x <- 1\n#line 7 \"a\\tb.R\"\ny <- '\\q'", ks)
  t("x <- 1\n#line 7 'a.R'\ny <- 1e", ks)
  t("f(1 |> 2\n#line 20 \"B.R\"\n)", ks)
  t("x <- 1\n#line 0 \"a.R\"\ny <- 1e", ks)
  t("x <- 1\n#line 0 \"a.R\"\ny <- 2\nz <- 1e", ks)
  t("x <- 1\n#line 0 \"a.R\"\ny <- '\\q'", ks)
}
x <- parse(text = "#line 7 \"a\\\"b.R\"\nf <- function() 1", keep.source = TRUE)
print(attr(attr(x, "srcref")[[1]], "srcfile")$filename)
# processLineDirective reads in the lexer: SkipSpace (glibc's Unicode
# blanks too), NumericValue as far as it reads (an ERROR included), atoi;
# a bad escape in the file is raised as the lexer reaches the directive
for (s in c("7e", "7e+", "0x", "7.5.5", "7L", "7i", "07", "1e3", "7..", "7abc", "0x1g"))
  cat(s, "|", tryCatch(conditionMessage(tryCatch(parse(text = paste0("#line ", s, " \"a.R\"\n1e"), keep.source = TRUE), error = function(e) e)), error = function(e) "?"), "\n")
print(tryCatch(parse(text="#line 7 \"a.R\"\n1e"), error=function(e) conditionMessage(e)))
print(tryCatch(parse(text="#line 7 \"a.R\"\n1e"), error=function(e) conditionMessage(e)))
print(tryCatch(parse(text="x <- 1\n#line 7 \"a\\q.R\"\n1"), error=function(e) conditionMessage(e)))
print(tryCatch(parse(text="x <- 1\n#line 7 \"a\\q.R\"\n1", keep.source = FALSE), error=function(e) conditionMessage(e)))
x <- parse(text = "#line 7 \"a\\tb.R\"\nf <- function() 1", keep.source = TRUE)
print(attr(attr(x, "srcref")[[1]], "srcfile")$filename)
print(unclass(attr(x, "srcref")[[1]]))
# a number that stops inside a character; an unfinished file string
# (INCOMPLETE_STRING: no file, the line still set); atoi's int, which a
# newline increments past INT_MAX
m <- function(e) cat(class(e)[1], "|", conditionMessage(e), "|", e$lineno, "\n")
t <- function(txt) tryCatch({parse(text = txt); cat("ok\n")}, error = m)
t("#line 7e \"a.R\"\n1e")
t("#line 7  \"a.R\"\n1e")
t('x <- (\n#line 7 "abc')
t('x <- (\n#line 7 "abc\n')
t("#line 4294967297 \"a.R\"\n1e")
t("#line 2147483648 \"a.R\"\n1e")
t("#line 99999999999999999999 \"a.R\"\n1e")
t("#line 2147483647 \"a.R\"\nx\n1e")
t("#line 4294967295 \"a.R\"\nx <- '\\q'")
t("#line 2147483648 \"a.R\"\nx\ny <- 1e")
# invalid UTF-8 where SkipSpace reads: mbcs_get_next raises invalidMBCS, or
# runs out of input at the character's start
pf <- function(bytes) {
  tryCatch({parse(text = rawToChar(as.raw(bytes)), keep.source = FALSE); cat("ok\n")}, error = function(e) m(e))
}
b <- function(s) as.integer(charToRaw(s))
pf(c(b("#line 7 "), 0x80, b("\n1e\n")))
pf(c(b("#line "), 0x80, b(" 7\n1e\n")))
pf(c(b("#line 7"), 0x80, b("\"a.R\"\n1e\n")))
pf(c(b("x <- (\n#line 7 "), 0xe2))
pf(c(b("x <- (\n#line "), 0xe2, 0x80))
pf(c(b("x <- 1\n#line 7 \"a.R\" "), 0xe2))
pf(c(b("{\n#line 7 \"a.R\" "), 0xe2))
# ... before the number: the input ends at the character, as at a token's start
pf(c(b("#line 31 \"prior.R\"\n{\n#line "), 0xe2))
pf(c(b("{\n#line "), 0xe2))
