# Base has every name GNU R 4.6.2 binds in base (baseloader.R's ..lazyLoad
# from base.rdb, the system profile's, the start's): each a closure, a value
# or a primitive (or the stub of one robigo-rt does not implement yet).
# Listing them forces none.
x <- ls(baseenv(), all.names = TRUE)
cat(length(x), "\n")
cat(sort(x, method = "radix"), sep = "\n")
