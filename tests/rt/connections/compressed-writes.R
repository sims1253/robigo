# Compressed connection writes and directory open warnings (#1247).
d <- tempfile("robigo-compressed-writes-")
dir.create(d)
owd <- setwd(d)
on.exit({ setwd(owd); unlink(d, recursive = TRUE) }, add = TRUE)

# 1. xzfile writes CRC32 (header byte 8 = 0x01) matching GNU R byte-for-byte.
con <- xzfile("a.xz", "wb")
writeBin(charToRaw("hello\n"), con)
close(con)
raw_xz <- readBin("a.xz", "raw", 200)
print(raw_xz[8])
print(length(raw_xz))
print(raw_xz)

con <- xzfile("b.xz", "wb", compression = -6)
writeBin(charToRaw("hello\n"), con)
close(con)
print(readBin("b.xz", "raw", 200))

# 2. bzfile writes byte-for-byte identical streams.
x <- sprintf("line %d of some text", 1:200)
con <- bzfile("a.bz2", "wb", compression = 9)
writeLines(x, con)
close(con)
raw_bz <- readBin("a.bz2", "raw", 10000)
cat("bz2 size:", length(raw_bz), "reads:", identical(readLines(bzfile("a.bz2")), x), "\n")
print(raw_bz[1:16])

# 3. gzfile & gzcon round-trip across all levels 0..9; levels 0 and 9 sizes
# match across classic zlib and zlib-ng, while middle-level byte parity with
# system libz is verified in robigo-rt's RawDeflate unit tests.
for (lev in 0:9) {
  f <- sprintf("g%d.gz", lev)
  con <- gzfile(f, "wb", compression = lev)
  writeLines(x, con)
  close(con)
  hdr <- readBin(f, "raw", 10)
  ok <- identical(readLines(f), x)
  if (lev %in% c(0, 9)) {
    cat("gz level", lev, ":", file.size(f), "hdr:", as.character(hdr), "reads:", ok, "\n")
  } else {
    cat("gz level", lev, "hdr:", as.character(hdr), "reads:", ok, "\n")
  }
}
con <- gzcon(file("gc.gz", "wb"), level = 9)
writeLines(x, con)
close(con)
cat("gzcon level 9:", file.size("gc.gz"), "reads:", identical(readLines(gzfile("gc.gz")), x), "\n")

# 4. Opening a directory for writing or reading gives GNU R's exact warning.
dir.create("dd")
for (m in c("wb", "rb")) {
  cat("bz", m, ":", tryCatch(open(bzfile("dd"), m), warning = function(w) conditionMessage(w)), "\n")
  cat("xz", m, ":", tryCatch(open(xzfile("dd"), m), warning = function(w) conditionMessage(w)), "\n")
  cat("gz", m, ":", tryCatch(open(gzfile("dd"), m), warning = function(w) conditionMessage(w)), "\n")
}
