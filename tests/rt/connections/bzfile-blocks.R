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
