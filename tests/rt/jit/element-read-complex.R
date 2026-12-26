# x[i] and x[[i]] of complex vectors in interpreted code (apply.rs, `element`)
z <- complex(real = 1:3, imaginary = c(0.5, NA, -1)); names(z) <- c("a", "b", "c")
u <- unname(z)
f <- function() function(x) for (i in 1:4) { print(x[i]); if (i < 4) print(x[[i]]) }
f()(u); f()(z); local(for (k in 1:3) print(identical(u[k], u[[k]]))); print(attributes(u[2]))
try(local(u[[4]]))
