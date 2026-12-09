# A bzip2 stream decodes a block at a time, and connections.c:bzfile_read
# loops BZ2_bzRead until the request is filled. A read that stopped at a
# block's end gave readBin a short count and made serialize.c:InBytesConn
# fail with "error reading from connection": load() of a bzip2 sysdata.rda
# or data/*.rda in R CMD INSTALL (bigD, fontawesome, lubridate, wk).
f <- tempfile(fileext = ".bz2")
set.seed(1)
x <- as.raw(sample.int(256L, 250000L, TRUE) - 1L)  # 100k-byte blocks, input past one buffer
con <- bzfile(f, "wb", compression = 1)
writeBin(x, con)
close(con)

lens <- function(con) {
  on.exit(close(con))
  out <- integer()
  repeat {
    b <- readBin(con, "raw", 120000)
    if (!length(b)) break
    out <- c(out, length(b))
  }
  out
}
lens(bzfile(f, "rb"))
lens(gzfile(f, "rb"))
con <- bzfile(f, "rb"); identical(readBin(con, "raw", 3e5), x); close(con)

# two streams, one after the other
z <- readBin(f, "raw", file.size(f))
f2 <- tempfile(fileext = ".bz2")
writeBin(c(z, z), f2)
lens(bzfile(f2, "rb"))
con <- bzfile(f2, "rb"); identical(readBin(con, "raw", 6e5), c(x, x)); close(con)

# what R CMD INSTALL does with a bzip2 .rda: load() through gzfile
big <- list(r = rep(x, 5L), i = seq_len(60000L) * 3L)  # past one block
rda <- tempfile(fileext = ".rda")
save(big, file = rda, compress = "bzip2")
e <- new.env()
load(rda, e)
identical(e$big, big)
rds <- tempfile(fileext = ".rds")
saveRDS(big, rds, compress = "bzip2")
identical(readRDS(rds), big)
unlink(c(f, f2, rda, rds))

# Damaged input: bzfile_read's loop over BZ2_bzRead, whose stream has
# consumed the bad bytes when it fails and goes on from there at the next
# read. Bytes after a stream that start no other warn (BZ_DATA_ERROR_MAGIC)
# for as long as bad bytes are left, keeping what the read decoded before
# them; other errors read nothing for that request, silently.
setwd(tempdir())
rd <- function(f, n, times) {
  con <- bzfile(f, "rb")
  on.exit(close(con))
  for (i in seq_len(times)) {
    k <- withCallingHandlers(length(readBin(con, "raw", n)),
      warning = function(w) { cat("warning:", conditionMessage(w), "\n"); invokeRestart("muffleWarning") })
    cat(f, n, ":", k, "\n")
  }
}
z <- memCompress(as.raw(1:200), "bzip2")
junk <- as.raw(c(1:9, 250))
writeBin(c(z, junk), "trail.bz2")
rd("trail.bz2", 1e6, 3); rd("trail.bz2", 100, 4)
writeBin(c(z, as.raw(7)), "byte.bz2")
rd("byte.bz2", 1e6, 3)
writeBin(c(z, as.raw(7), z), "between.bz2")
rd("between.bz2", 1e6, 4); rd("between.bz2", 150, 5)
writeBin(c(z, z, junk), "two.bz2")
rd("two.bz2", 150, 5)
writeBin(junk, "garbage.bz2")
rd("garbage.bz2", 1e6, 2)
writeBin(c(z[1:4], as.raw(7), z[-(1:4)]), "header.bz2")
rd("header.bz2", 1e6, 3)
writeBin(z[seq_len(length(z) %/% 2)], "half.bz2")
rd("half.bz2", 1e6, 2)
writeBin(z[-length(z)], "last.bz2")
rd("last.bz2", 1e6, 2); rd("last.bz2", 100, 3)
unlink(c("trail.bz2", "byte.bz2", "between.bz2", "two.bz2", "garbage.bz2", "header.bz2", "half.bz2", "last.bz2"))
