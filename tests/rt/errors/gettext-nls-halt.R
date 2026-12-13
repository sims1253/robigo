# Top-level uncaught error framing and Execution halted under LANGUAGE=de (#170).
invisible(Sys.setLanguage("de"))
f <- function(a) a
f(1, 2)
