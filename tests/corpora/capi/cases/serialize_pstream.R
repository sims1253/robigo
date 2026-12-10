dyn.load("serialize_pstream.so")

ser <- function(x, type = 2L, version = 3L, hook = 0L, fun = NULL)
    .Call("ps_serialize", x, as.integer(type), as.integer(version), as.integer(hook), fun)
unser <- function(r, type = 0L, hook = 0L, alloc = 0L, fail_at = 0L, which = 0L)
    .Call("ps_unserialize", r, as.integer(type), as.integer(hook), as.integer(alloc),
          as.integer(fail_at), as.integer(which))

x <- list(a = 1:3, b = c(x = 1.5, y = NA), s = c("one", NA, "twö"), f = factor(c("u", "v", "u")),
          r = as.raw(0:5), z = complex(real = 1, imaginary = -2), l = c(TRUE, NA), q = quote(f(x, y = 2)))

# the formats, and the bytes are serialize()'s
for (type in 1:4) {
    r <- ser(x, type)
    cat("type", type, ": identical to serialize():",
        identical(r, serialize(x, NULL, ascii = type %in% c(1L, 4L), xdr = type != 2L)), "\n")
    print(identical(unser(r), x))
}
print(identical(unser(ser(x, 3L, 2L)), x))
print(rawToChar(ser(1L, 1L, 2L)))

# the format the reader is told
print(tryCatch(unser(ser(x, 3L), type = 2L), error = conditionMessage))
print(identical(unser(ser(x, 3L), type = 3L), x))

# a binary stream without InChar (GNU R reads its header by InBytes, so
# a stream without InBytes is never read)
print(identical(unser(ser(x, 3L), which = 1L), x))

# the stream's reads may allocate (and collect)
big <- list(v = seq(0.5, 5000), w = paste0("s", 1:200), e = new.env())
assign("k", 1:10, envir = big$e)
y <- unser(ser(big, 3L), alloc = 1L)
print(identical(y$v, big$v)); print(identical(y$w, big$w)); print(get("k", y$e))
y <- unser(ser(big, 1L), alloc = 1L)
print(identical(y$v, big$v))

# a read's error is the stream's
print(tryCatch(unser(ser(x, 3L), fail_at = 40L), error = conditionMessage))
print(tryCatch(unser(ser(x, 3L)[1:30]), error = conditionMessage))
print(tryCatch(unser(as.raw(c(0x51, 0x0a, 1:20))), error = conditionMessage))

# version and format errors
print(tryCatch(ser(x, 3L, 4L), error = conditionMessage))
print(tryCatch(ser(x, 0L), error = conditionMessage))

# a persistent-name hook that only names (R's refhook done in C)
e1 <- structure(new.env(), class = "named", name = "first")
e2 <- new.env()
obj <- list(e1, e2, e1)
r <- ser(obj, 3L, hook = 1L)
print(identical(r, serialize(obj, NULL, refhook = function(e) if (inherits(e, "named")) attr(e, "name"))))
v <- unser(r, hook = 1L)
print(attr(v[[1]], "restored")); print(identical(v[[1]], v[[3]])); print(class(v[[2]]))
print(tryCatch(unser(r), error = conditionMessage))

# nanonext's hooks: the hook writes and reads the stream itself
d <- structure(new.env(), class = "direct")
assign("payload", "data", envir = d)
fun <- function(e) charToRaw(paste0("<", get("payload", envir = e), ">"))
z <- list(1L, d, "after", d, 2.5)
r <- ser(z, 2L, hook = 2L, fun = fun)
v <- unser(r, hook = 2L)
print(v[c(1L, 3L, 5L)])
print(rawToChar(attr(v[[2]], "payload"))); print(attr(v[[2]], "tag")); print(identical(v[[2]], v[[4]]))

# the stream's calls: ascii words and strings by InChar, the rest by
# InBytes; an "any" stream is given the format it read
invisible(unser(ser(x, 1L))); print(.Call("ps_in_info"))
invisible(unser(ser(x, 3L))); print(.Call("ps_in_info"))
invisible(unser(ser(x, 3L), type = 3L)); print(.Call("ps_in_info"))
print(tryCatch(unser(ser(x, 1L), type = 4L), error = conditionMessage))
print(tryCatch(unser(ser(x, 3L), type = 7L), error = conditionMessage))

# a write's error is the stream's: no write after it
z2 <- list(1:3, "a", d, 2.5, "tail", 7L)
for (n in c(2L, 5L, 12L)) {
    invisible(.Call("ps_out_fail", n))
    print(tryCatch(ser(z2, 3L, hook = 2L, fun = fun), error = conditionMessage))
    print(.Call("ps_out_calls"))
}
invisible(.Call("ps_out_fail", 0L))
