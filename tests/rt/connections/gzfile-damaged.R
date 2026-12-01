# A damaged gzip stream (#1070): R_gzread (gzfile) warns "invalid or
# incomplete compressed data", returns what it decoded, then -1, which each
# reader maps its own way; gzcon_read prints a bad CRC to stderr and goes
# on. Each call shows its warnings (the first few, and how many), then its
# value or its error. The streams that are damaged inside the deflate data
# are made by hand, of stored blocks, so that their bytes do not depend on
# the compressor.
show <- function(expr) {
  nw <- 0L
  r <- tryCatch(withCallingHandlers(expr, warning = function(w) {
    nw <<- nw + 1L
    msg <- gsub(g, "<g>", conditionMessage(w), fixed = TRUE)
    if (nw <= 3L) cat("  warning:", msg, "| call:", deparse(conditionCall(w))[1L], "\n")
    invokeRestart("muffleWarning")
  }), error = function(e) paste("error:", conditionMessage(e), "| call:", deparse(conditionCall(e))[1L]))
  cat("  warnings:", nw, "\n")
  if (is.character(r) && length(r) == 1L && startsWith(r, "error:")) cat(" ", r, "\n")
  else cat("  value:", class(r), length(r), "\n")
  invisible(r)
}
mk <- function(payload, file) { con <- gzfile(file, "wb"); writeBin(payload, con); close(con) }
damage <- function(file, at, mask = 1L) {
  b <- readBin(file, "raw", 1e6)
  i <- if (at > 0) at else length(b) + at
  b[i] <- xor(b[i], as.raw(mask))
  writeBin(b, file)
}
chop <- function(file, k) { b <- readBin(file, "raw", 1e6); writeBin(b[seq_len(length(b) - k)], file) }
le16 <- function(n) as.raw(c(n %% 256, n %/% 256))
# a gzip member of stored blocks holding `data`, none final, then `tail`
stored <- function(data, tail) {
  out <- as.raw(c(0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3))
  for (s in seq(1L, length(data), by = 65535L)) {
    d <- data[s:min(length(data), s + 65534L)]
    out <- c(out, as.raw(0), le16(length(d)), le16(65535L - length(d)), d)
  }
  c(out, tail)
}
bad_block <- c(as.raw(7), raw(16))  # a final block of the invalid type 3

g <- tempfile(fileext = ".gz")

cat("-- the issue: a five-byte payload, one CRC byte flipped\n")
mk(as.raw(1:5), g); damage(g, -7)
con <- gzfile(g, "rb")
print(show(readBin(con, "raw", 100)))
show(readBin(con, "raw", 100))
close(con)
con <- gzfile(g, "r")
print(tryCatch(readLines(con), warning = function(w) conditionMessage(w)))
close(con)

cat("-- a bad trailer after 40000 bytes (more than one block)\n")
big <- as.raw((seq_len(40000) * 7919) %% 251)
mk(big, g); damage(g, -7)
con <- gzfile(g, "rb")
r <- show(readBin(con, "raw", 1e5)); print(identical(r, big))
show(readBin(con, "raw", 1e5)); show(readBin(con, "raw", 1e5))
close(con)
con <- gzfile(g, "rb"); for (i in 1:4) show(readBin(con, "raw", 15000)); close(con)
cat("integers: -1 is SIZE_MAX / 4 elements, so the read goes on\n")
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "integer", 1e5)); close(con)
con <- gzfile(g, "rb"); for (i in 1:3) show(readBin(con, "double", 3000)); close(con)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "double", 30000, size = 4)); close(con)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "complex", 3000)); close(con)

txt <- paste(sprintf("line %05d with some text", 1:3000), collapse = "\n")
cat("-- text, a bad trailer\n")
mk(charToRaw(txt), g); damage(g, -7)
con <- gzfile(g, "rb")
show(nchar(readChar(con, 77990, useBytes = TRUE)))
cat("characters: a byte per read, a failed read a NUL\n")
show(readChar(con, 20)); show(readChar(con, 3)); show(readChar(con, 0))
close(con)
con <- gzfile(g, "rb")
show(nchar(readChar(con, 50000, useBytes = TRUE))); show(nchar(readChar(con, 50000, useBytes = TRUE)))
show(readChar(con, 3, useBytes = TRUE)); show(readChar(con, 0, useBytes = TRUE))
close(con)
con <- gzfile(g, "rb")
show(nchar(readChar(con, c(50000, 50000, 5), useBytes = TRUE)))
close(con)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "character", 1)); close(con)
show(readLines(g))
con <- gzfile(g, "r")
show(readLines(con, 1000)); show(readLines(con)); show(readLines(con))
close(con)
con <- gzfile(g, "rb")
show(readLines(con, 1000)); show(readLines(con)); show(readLines(con))
close(con)
show(scan(g, what = "", sep = "\n", quiet = TRUE))

cat("-- a warning that leaves the read leaves the stream at its end\n")
con <- gzfile(g, "r")
print(tryCatch(readLines(con), warning = function(w) conditionMessage(w)))
show(readLines(con))
close(con)
mk(big, g); damage(g, -7)
con <- gzfile(g, "rb")
print(tryCatch(readBin(con, "raw", 1e5), warning = function(w) conditionMessage(w)))
show(readBin(con, "raw", 1e5))
close(con)
con <- gzfile(g, "rb")
op <- options(warn = 2)
print(tryCatch(readBin(con, "raw", 1e5), error = function(e) conditionMessage(e)))
options(op)
show(readBin(con, "raw", 1e5))
close(con)

cat("-- a corrupt deflate stream\n")
writeBin(stored(charToRaw(txt), bad_block), g)
con <- gzfile(g, "rb"); for (i in 1:3) show(readBin(con, "raw", 30000)); close(con)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "integer", 30000)); close(con)
con <- gzfile(g, "r"); show(readLines(con, 1000)); show(readLines(con)); close(con)

cat("-- a truncated stream: no warning, then nothing\n")
writeBin(stored(charToRaw(txt), raw(0)), g); chop(g, 2000)
con <- gzfile(g, "rb"); for (i in 1:3) show(readBin(con, "raw", 30000)); close(con)
con <- gzfile(g, "r"); show(readLines(con, 1000, warn = FALSE)); show(readLines(con, warn = FALSE)); close(con)
cat("cut in the length: all the data, then an error\n")
mk(charToRaw(txt), g); chop(g, 2)
con <- gzfile(g, "rb"); for (i in 1:3) show(readBin(con, "raw", 50000)); close(con)
cat("cut in the CRC\n")
mk(charToRaw(txt), g); chop(g, 6)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "raw", 1e5)); close(con)

cat("-- a bad header\n")
mk(charToRaw(txt), g); damage(g, 3, 255L)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "raw", 10)); close(con)

cat("-- readRDS, unserialize and load\n")
r <- tempfile(fileext = ".rds")
x <- strsplit(txt, "\n")[[1L]]
saveRDS(x, r); damage(r, -7)
show(readRDS(r))
con <- gzfile(r, "rb"); show(unserialize(con)); show(unserialize(con)); close(con)
l <- tempfile(fileext = ".rda")
save(x, file = l); damage(l, -7)
e <- new.env(); show(load(l, e)); print(length(e$x))
writeBin(stored(serialize(x, NULL)[1:20000], bad_block), r)
show(readRDS(r))
save(x, file = l, compress = FALSE)
writeBin(stored(readBin(l, "raw", 1e6)[1:20000], bad_block), l)
show(load(l, e))

cat("-- gzcon: a bad CRC goes to stderr, and the reads go on\n")
mk(charToRaw(txt), g); damage(g, -7)
con <- gzcon(file(g, "rb")); for (i in 1:4) show(readBin(con, "raw", 30000)); close(con)
con <- gzcon(file(g, "rb")); for (i in 1:2) show(nchar(readChar(con, 50000, useBytes = TRUE))); close(con)
con <- gzcon(file(r, "rb")); show(readRDS(con)); close(con)
writeBin(stored(charToRaw(txt), bad_block), g)
con <- gzcon(file(g, "rb")); for (i in 1:4) show(readBin(con, "raw", 30000)); close(con)
cat("trailing content\n")
mk(charToRaw(txt), g)
cat("junk", file = g, append = TRUE)
con <- gzcon(file(g, "rb")); for (i in 1:3) show(readBin(con, "raw", 50000)); close(con)
con <- gzfile(g, "rb"); for (i in 1:2) show(readBin(con, "raw", 50000)); close(con)

