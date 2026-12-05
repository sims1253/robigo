# all.names / all.vars
e <- quote(sin(x + y * x) + cos(z))
print(all.names(e))
print(all.names(e, functions = FALSE))
print(all.names(e, unique = FALSE))
print(all.names(e, max.names = 3L))
print(all.names(e, max.names = 0L))
print(all.vars(e))
print(all.names(expression(a + b, c * a)))
print(all.names(1L))

# dump
env <- new.env(parent = baseenv())
env$a <- 1:3
env$b <- list(x = "hi", y = TRUE)
env$`non synt` <- 42L
# dump to stdout
res <- dump(c("a", "b", "non synt"), file = "", envir = env)
print(res)
# dump to file and source back
tf <- tempfile(fileext = ".R")
on.exit(unlink(tf), add = TRUE)
res2 <- dump(c("a", "b"), file = tf, envir = env)
print(res2)
env2 <- new.env(parent = baseenv())
eval(parse(tf), envir = env2)
print(identical(env$a, env2$a))
print(identical(env$b, env2$b))
# missing object warning
w <- NULL
res3 <- withCallingHandlers(
    dump(c("a", "no_such_var"), file = "", envir = env),
    warning = function(cnd) { w <<- conditionMessage(cnd); invokeRestart("muffleWarning") }
)
print(res3)
print(w)
# missing name before existing name (matches GNU R's output loop)
res4 <- suppressWarnings(dump(c("no_such_var", "a"), file = "", envir = env))
print(res4)
# NULL envir is defunct
print(tryCatch(.Internal(dump("c", stdout(), NULL, 0L, TRUE)), error = conditionMessage))

# inspect (verify return value and structural output using base sink)
tf_ins <- tempfile()
on.exit(unlink(tf_ins), add = TRUE)
ins_x <- c(1L, 2L, 3L, 4L, 5L, 6L, 7L)
sink(tf_ins)
ret <- .Internal(inspect(ins_x, -1L, 3L))
sink()
out <- readLines(tf_ins)
print(identical(ret, ins_x))
print(grepl("^@[0-9a-f]+ 13 INTSXP .*\\(len=7, tl=0\\) 1,2,3,\\.\\.\\.$", out[1]))

ins_l <- list(a = 1.5, b = c("hi", "yo"))
sink(tf_ins)
.Internal(inspect(ins_l, 1L, 5L))
sink()
out2 <- readLines(tf_ins)
print(grepl("19 VECSXP", out2[1]))
print(any(grepl("14 REALSXP", out2)))
print(any(grepl("16 STRSXP", out2)))
print(any(grepl("ATTRIB:", out2)))

# compact ALTREP sequence inspection
sink(tf_ins)
.Internal(inspect(1:7))
sink()
out3 <- readLines(tf_ins)
print(grepl("1 : 7 \\(compact\\)$", out3[1]))
