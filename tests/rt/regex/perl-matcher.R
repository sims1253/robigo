# perl = TRUE over many strings with one matcher: what a match leaves behind
# must not reach the next string, and positions are characters of each string
# wherever its groups lie.
x <- c("a1 b22", NA, "", "xyz", "h\u00e9llo w\u00f6rld 12", "\u65e5\u672c 34 \u8a9e5",
       "\U{1F600}a1\U{1F600}")
shw <- function(r) {
  cat(r, "|", attr(r, "match.length"), "\n")
  if (!is.null(attr(r, "capture.start"))) {
    print(unname(cbind(attr(r, "capture.start"), attr(r, "capture.length"))))
    print(attr(r, "capture.names"))
  }
}

# groups that are unset, nested, before the match or past it, or out of order
pats <- c("[0-9]+", "([0-9]+)", "(a)|(b)|([0-9])", "(?<l>\\w)(?<d>[0-9])?",
          "(((.).).)", "(?<=(\\w))([0-9])", "(?=(\\w+)(.*))\\w[0-9]",
          "(?=.*?([0-9]))(\\w)", "(?|(a)|(b))", "\\w\\K([0-9])")
for (p in pats) {
  cat("----", p, "\n")
  print(grepl(p, x, perl = TRUE))
  shw(regexpr(p, x, perl = TRUE))
  for (r in gregexpr(p, x, perl = TRUE)) shw(r)
  print(sub(p, "<\\1\\2>", x, perl = TRUE))
  print(gsub(p, "<\\1\\2>", x, perl = TRUE))
  print(gsub(p, "-", x, perl = TRUE))
  print(strsplit(x, p, perl = TRUE))
}

# empty matches step by characters
print(gsub("", "-", x, perl = TRUE))
print(gsub("\\b", "|", x, perl = TRUE))
print(gsub("x*$", "$", x, perl = TRUE))
print(strsplit(x, "(?<=[a-z])", perl = TRUE))

# case changes
for (r in c("\\U\\1\\E\\2", "\\U\\1\\L\\2", "\\L\\2\\U\\1x", "\\1\\", "\\9\\0"))
  print(gsub("(\\w)(\\w*)", r, x, perl = TRUE))

# later matches of gsub are not at the beginning of a line
print(gsub("(?<=^)a", "X", c("aaa", "\u00e9a", "aa\u00e9"), perl = TRUE))
print(gsub("(?<!^)a", "X", c("aaa", "\u00e9a", "aa\u00e9"), perl = TRUE))
print(gsub("(?m)^", "> ", "a\nb\n\u00e9", perl = TRUE))

# bytes, Latin-1 and invalid strings
l1 <- "caf\xe9 12 \xfc3"
Encoding(l1) <- "latin1"
print(gsub("(\\w+)", "<\\1>", c(l1, x), perl = TRUE))
shw(gregexpr("([0-9])", l1, perl = TRUE)[[1]])
bad <- c("a1", "caf\xe9 12", "b2")
shw(regexpr("([0-9]+)", bad, perl = TRUE))
print(grepl("[0-9]", bad, perl = TRUE))
print(tryCatch(gsub("[0-9]", "", bad, perl = TRUE), error = conditionMessage))
shw(regexpr("([0-9]+)", bad, perl = TRUE, useBytes = TRUE))
shw(gregexpr("[\xe9\xfc]", "a\xe9b\xfc", perl = TRUE, useBytes = TRUE)[[1]])
print(charToRaw(gsub("[\\Q\xe9]\\E]", "<\xfc>", "a\xe9]b", perl = TRUE, useBytes = TRUE)))
print(charToRaw(gsub("(\xe9) # c\xfc", "\\1\\1", "a\xe9 # c\xfcb", perl = TRUE, useBytes = TRUE)))
print(charToRaw(gsub("(?x)(\xe9) # c\xfc", "\\1\\1", "a\xe9b", perl = TRUE, useBytes = TRUE)))

# no strings, and one
shw(regexpr("(a)", character(), perl = TRUE))
print(gregexpr("(a)", character(), perl = TRUE))
print(gsub("(a)", "\\1", character(), perl = TRUE))
print(strsplit(character(), "a", perl = TRUE))
print(gsub("(a)", "[\\1]", "banana", perl = TRUE))

# a match error ends one string, not the call
cata <- c("a", paste0(strrep("a", 40), "!"), "aa", "\u00e9")
limited <- "(*LIMIT_MATCH=100)^(a+)+$"
print(grepl(limited, cata, perl = TRUE))
shw(regexpr(limited, cata, perl = TRUE))
print(sub(limited, "<\\1>", cata, perl = TRUE))

# A warning handler can match with the same pattern or unwind the call.
print(withCallingHandlers(gsub(limited, "<\\1>", cata, perl = TRUE),
    warning = function(w) {
        print(gsub(limited, "[\\1]", "aaaa", perl = TRUE))
        invokeRestart("muffleWarning")
    }))
print(tryCatch(withCallingHandlers(grepl(limited, cata, perl = TRUE),
    warning = function(w) stop("interrupted")), error = conditionMessage))
print(gsub(limited, "[\\1]", "aa", perl = TRUE))

# many matches in one long string that is not ASCII
long <- strrep("caf\u00e9 12 ", 5000)
r <- gregexpr("([a-z]+)|([0-9]+)", long, perl = TRUE)[[1]]
print(length(r))
last <- 9997:10000
print(r[last])
print(attr(r, "match.length")[last])
print(unname(attr(r, "capture.start")[last, ]))
print(nchar(gsub("([0-9]+)", "<\\1>", long, perl = TRUE)))
print(table(strsplit(long, " ", perl = TRUE)[[1]]))
