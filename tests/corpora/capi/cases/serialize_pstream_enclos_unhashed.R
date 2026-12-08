dyn.load("serialize_pstream.so")

ser <- function(x, type = 2L, version = 3L, hook = 0L, fun = NULL)
    .Call("ps_serialize", x, as.integer(type), as.integer(version), as.integer(hook), fun)
unser <- function(r, type = 0L, hook = 0L, alloc = 0L, fail_at = 0L, which = 0L)
    .Call("ps_unserialize", r, as.integer(type), as.integer(hook), as.integer(alloc),
          as.integer(fail_at), as.integer(which))

x <- list(a = 1:3, b = c(x = 1.5, y = NA), s = c("one", NA, "twö"), f = factor(c("u", "v", "u")),
          r = as.raw(0:5), z = complex(real = 1, imaginary = -2), l = c(TRUE, NA), q = quote(f(x, y = 2)))

# an unhashed environment under a hooked enclosure: the reader cannot
# look past the hook's bytes to see the environment's shape
d <- structure(new.env(), class = "direct")
assign("payload", "data", envir = d)
fun <- function(e) charToRaw(paste0("<", get("payload", envir = e), ">"))
inner <- new.env(hash = FALSE, parent = d)
assign("w", 42L, envir = inner)
r <- ser(list(inner, "tail"), 2L, hook = 2L, fun = fun)
v <- unser(r, hook = 2L)
print(get("w", envir = v[[1]])); print(v[[2]])
