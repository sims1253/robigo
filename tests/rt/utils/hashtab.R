library(utils)

h <- hashtab()
cat("is.hashtab:", is.hashtab(h), is.hashtab(list()), "\n")
cat("typhash:", typhash(h), "\n")

sethash(h, "alpha", 1L)
sethash(h, "beta", 2L)
sethash(h, list(1L, "x"), "nested")
cat("numhash:", numhash(h), "\n")
cat("gethash:", gethash(h, "alpha"), gethash(h, list(1L, "x")), "\n")
cat("nomatch:", gethash(h, "missing", "NONE"), "\n")

# overwrite existing key
sethash(h, "alpha", 10L)
cat("after overwrite:", gethash(h, "alpha"), numhash(h), "\n")

# remhash
cat("remhash hit/miss:", remhash(h, "beta"), remhash(h, "beta"), numhash(h), "\n")

# maphash
keys <- character()
vals <- list()
maphash(h, function(k, v) {
  keys <<- c(keys, paste(deparse(k), collapse = ""))
  vals <<- c(vals, list(v))
})
cat("maphash count:", length(keys), "sorted keys:", paste(sort(keys), collapse = " | "), "\n")

# rehash growth
for (i in 1:50) sethash(h, paste0("k", i), i * 2L)
cat("after 50 inserts:", numhash(h), gethash(h, "k1"), gethash(h, "k50"), "\n")

# clrhash
clrhash(h)
cat("after clrhash:", numhash(h), is.null(gethash(h, "k1")), "\n")

# address hashtab
ha <- hashtab("address")
cat("typhash address:", typhash(ha), "\n")
e1 <- new.env()
e2 <- new.env()
sethash(ha, e1, "env1")
cat("address hit/miss:", gethash(ha, e1), is.null(gethash(ha, e2)), "\n")
