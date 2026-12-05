# fifo and pipe connections

# Anonymous temp fifo ("") with w+
f <- fifo("", "w+")
writeLines(c("line1", "line2"), f)
cat("fifo anon:", paste(readLines(f, n = 2), collapse = "|"), "\n")
close(f)

# Named fifo with w+
fp <- tempfile()
f2 <- fifo(fp, "w+")
writeLines("hello fifo", f2)
cat("fifo named:", readLines(f2, n = 1), "\n")
close(f2)
file.remove(fp)

# pipe read
p <- pipe("printf 'one\\ntwo\\n'", "r")
cat("pipe read:", paste(readLines(p), collapse = "|"), "\n")
close(p)

# pipe write
tf <- tempfile()
pw <- pipe(paste("cat >", shQuote(tf)), "w")
writeLines(c("alpha", "beta"), pw)
close(pw)
cat("pipe write:", paste(readLines(tf), collapse = "|"), "\n")
invisible(file.remove(tf))

# pipe exit status (POSIX wait status) and fifo NA blocking
p_exit <- pipe("exit 7", "r")
invisible(readLines(p_exit))
cat("pipe exit status:", close(p_exit), "\n")
cat("fifo NA blocking:", tryCatch(fifo(tempfile(), blocking = NA), error = conditionMessage), "\n")
