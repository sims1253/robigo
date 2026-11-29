# Between tokens the lexer skips what gram.y's SkipSpace skips: space, tab,
# form feed and, in a UTF-8 session, glibc's iswblank characters (U+1680,
# U+2000-U+2006, U+2008-U+200A, U+205F, U+3000), not CR and not the no-break
# spaces U+00A0, U+2007, U+202F. A byte token() returns as itself (a control
# character, CR) is bison's undefined token: "unexpected invalid token".
# (#1062)
f <- function(t) cat(deparse(t), "=>", tryCatch(paste(deparse(parse(text = t, keep.source=FALSE)), collapse=" "), error = function(e) sub("\n.*", "", conditionMessage(e))), "\n")
for (b in c(1:8, 11, 13:31, 127)) f(paste0("x ", rawToChar(as.raw(b)), " y"))
f("x   y"); f("x   y"); f("x 　 y"); f("x ​ y")
f("x # c\r\ny")
f("'a\rb'")
f("x <- 1\r")
f("x\r <- 1")
f("x <-\r 1")
f("x\r\ny")
f("{x\r}")
f("1 +\r\n2")
