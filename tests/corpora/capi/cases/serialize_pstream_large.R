# Vectors past GNU R's blocks through a C stream: the bytes are
# serialize()'s, written by GNU R's OutBytes calls (8096-element blocks, a
# raw vector's CHUNK_SIZE of 8096 bytes) by a writer that hands the stream
# its bytes as it goes, and read back by GNU R's InBytes calls (the same
# blocks) (R: serialize.c:WriteItem, OutIntegerVec, OutRealVec,
# OutComplexVec, InIntegerVec, InRealVec, InComplexVec, ReadItem_Recursive)
dyn.load("serialize_pstream.so")

ser <- function(x, type = 2L, version = 3L, hook = 0L, fun = NULL)
    .Call("ps_serialize", x, as.integer(type), as.integer(version), as.integer(hook), fun)
unser <- function(r, type = 0L, hook = 0L, alloc = 0L, fail_at = 0L, which = 0L)
    .Call("ps_unserialize", r, as.integer(type), as.integer(hook), as.integer(alloc),
          as.integer(fail_at), as.integer(which))

big <- list(as.raw(seq_len(20000L) %% 256L), seq(0.5, by = 1, length.out = 100000L),
            seq_len(30000L) * 2L, complex(real = seq_len(9000L), imaginary = 1), "end")
for (type in 1:3) {
    r <- ser(big, type)
    cat("type", type, ": identical to serialize():",
        identical(r, serialize(big, NULL, ascii = type == 1L, xdr = type != 2L)), "\n")
    print(identical(unser(r), big))
    print(.Call("ps_in_info"))
}

# The same vector in an environment's enclosure: the reader looks ahead
# through the enclosure before it makes the environment, and takes the
# vector by the same blocks
p <- new.env(parent = emptyenv())
assign("v", seq(0.5, by = 1, length.out = 100000L), envir = p)
e <- new.env(parent = p)
assign("w", 1L, envir = e)
for (type in 2:3) {
    x <- unser(ser(e, type))
    print(identical(get("v", envir = parent.env(x)), p$v))
    print(.Call("ps_in_info"))
}
