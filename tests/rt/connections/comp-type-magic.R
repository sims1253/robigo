# gzfile() and file() pick the decompressor from a file's first ten bytes
# (connections.c:comp_type_from_file). bzip2 needs "BZh", a block size and
# a block or end-of-stream magic (PR#18768), so a text file that starts
# with "BZh" is read as it is; lzop is an error.
setwd(tempdir())
writeLines(c("BZh9 is not bzip2", "second line"), "bzh.txt")
readLines(gzfile("bzh.txt"))
readLines(file("bzh.txt"))
writeBin(charToRaw("BZh91AY&SY"), "short.bz2")  # the magic, then nothing
con <- gzfile("short.bz2", "rb"); length(readBin(con, "raw", 100)); close(con)
writeBin(charToRaw("BZh"), "bzh3")  # fewer than ten bytes: not bzip2
con <- gzfile("bzh3", "rb"); readBin(con, "raw", 100); close(con)
writeBin(c(as.raw(0x89), charToRaw("LZO\n\032\n")), "x.lzo")
tryCatch(gzfile("x.lzo"), error = function(e) conditionMessage(e))
tryCatch(file("x.lzo"), error = function(e) conditionMessage(e))
unlink(c("bzh.txt", "short.bz2", "bzh3", "x.lzo"))

# a file:// URL is a plain file connection: no detection, no stat check
writeBin(c(as.raw(0x89), charToRaw("LZO\n\032\nline")), "u.lzo")
con <- file(paste0("file://", normalizePath("u.lzo"))); summary(con)$class; close(con)
writeBin(memCompress(charToRaw("abc\n"), "bzip2"), "v.bz2")
con <- file(paste0("file://", normalizePath("v.bz2"))); summary(con)$class; close(con)
con <- file(paste0("file://", normalizePath("v.bz2")), "rb"); length(readBin(con, "raw", 100)); close(con)
con <- file(paste0("file://", normalizePath(tempdir()))); summary(con)$class; close(con)
# file() of a compressed file passes compress = 0: bzip2 cannot write it
con <- file("v.bz2"); summary(con)$class
withCallingHandlers(tryCatch(open(con, "w"), error = function(e) cat("error:", conditionMessage(e), "\n")),
  warning = function(w) { cat("warning:", conditionMessage(w), "\n"); invokeRestart("muffleWarning") })
close(con); file.size("v.bz2")
unlink(c("u.lzo", "v.bz2"))
