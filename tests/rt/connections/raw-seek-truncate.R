# rawConnection, rawConnectionValue, open, seek, isSeekable, truncate, isatty, writeChar, readline

# rawConnection write + value + seek + truncate
rc <- rawConnection(raw(0), "wb")
cat("raw seekable:", isSeekable(rc), "\n")
writeBin(as.raw(1:10), rc)
cat("raw pos after write:", seek(rc), "\n")
cat("raw val len:", length(rawConnectionValue(rc)), "\n")
cat("raw seek to 4:", seek(rc, 4), "\n")
truncate(rc)
cat("raw after truncate:", as.integer(rawConnectionValue(rc)), "\n")
close(rc)

# rawConnection read + append + r+b
rc2 <- rawConnection(as.raw(c(10, 20, 30, 40)), "rb")
cat("raw read 2:", as.integer(readBin(rc2, "raw", 2)), "\n")
seek(rc2, 0)
cat("raw read all:", as.integer(readBin(rc2, "raw", 10)), "\n")
close(rc2)

rc3 <- rawConnection(as.raw(c(1, 2)), "ab")
writeBin(as.raw(c(3, 4)), rc3)
cat("raw append:", as.integer(rawConnectionValue(rc3)), "\n")
close(rc3)

# file open, seek, isSeekable, truncate
tf <- tempfile()
con <- file(tf)
cat("file initially open:", isOpen(con), "\n")
open(con, "w+b")
cat("file opened:", isOpen(con), "seekable:", isSeekable(con), "\n")
writeBin(charToRaw("abcdefghij"), con)
seek(con, 0, rw = "read")
cat("read 5:", rawToChar(readBin(con, "raw", 5)), "\n")
seek(con, 5, rw = "write")
truncate(con)
seek(con, 0, rw = "read")
cat("after truncate:", rawToChar(readBin(con, "raw", 20)), "\n")
close(con)
file.remove(tf)

# writeChar to raw vector and to file
raw_wc <- writeChar(c("hello", "world"), raw(), eos = NULL)
cat("writeChar raw:", rawToChar(raw_wc), "\n")
raw_wc2 <- writeChar("abc", raw(), nchars = 5, eos = NULL)
cat("writeChar pad:", as.integer(raw_wc2), "\n")

tf2 <- tempfile()
con2 <- file(tf2, "wb")
writeChar(c("foo", "bar"), con2, eos = "\n")
close(con2)
cat("writeChar file:", paste(readLines(tf2, warn = FALSE), collapse = "|"), "\n")
file.remove(tf2)

# writeChar UTF-8 with useBytes = TRUE still counts characters in UTF-8 locale
raw_wc3 <- writeChar("\u00e9", raw(), nchars = 1, useBytes = TRUE, eos = NULL)
cat("writeChar utf8 useBytes:", as.integer(raw_wc3), "\n")

# isatty (non-interactive script: logical scalar)
cat("isatty type:", typeof(isatty(stdin())), length(isatty(stdin())), "\n")

# readline in non-interactive mode
rl <- readline("prompt> ")
cat("readline:", repr <- if (identical(rl, "")) "EMPTY" else rl, "\n")
