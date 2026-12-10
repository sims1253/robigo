# After a BZ_DATA_ERROR, connections.c:bzfile_read keeps the BZFILE and the
# next read re-enters BZ2_bzDecompress in the state the error left. Here a
# second stream's coding table is damaged (a code length out of 1..20,
# libbzip2's decompress.c:327): the read that meets it returns what came
# before, silently, and every read after it reads nothing (the table check
# fails again on re-entry). libbz2-rs-sys 0.2.6 saved the wrong state in
# its one-go table read and went on decoding garbage.
f <- tempfile(fileext = ".bz2")
s1 <- memCompress(charToRaw(strrep("hello world\n", 1000L)), "bzip2")
set.seed(2)
s2 <- memCompress(charToRaw(paste(sample(c(letters[1:8], " ", "\n"), 50000L, TRUE), collapse = "")), "bzip2")
s2[251L] <- xor(s2[251L], as.raw(0x55))
writeBin(c(s1, s2), f)
con <- bzfile(f, "rb")
for (i in 1:6) cat(i, length(readBin(con, "raw", 4096L)), "\n")
close(con)
unlink(f)
