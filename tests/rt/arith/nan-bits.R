# The NaN each arithmetic operation makes, bit for bit (GNU R prints every
# NaN as NaN, so the bits are written out): x86-64's on every target. An
# invalid operation gives x86-64's QNaN indefinite (fff8...), and of two NaN
# operands the one x86-64's compiled code keeps wins, where aarch64's
# hardware gives the positive default NaN (7ff8...) and lets a signalling
# NaN (R's NA) win wherever it is.
bits <- function(x) paste(writeBin(x, raw(), endian = "big"), collapse = "")
show <- function(label, x) cat(label, ":", vapply(as.list(x), bits, ""), "\n")

# integer / integer
show("int /", c(0L, 1L, NA) / c(0L, 1L, 0L))
show("lgl /", c(FALSE, TRUE) / c(FALSE, TRUE))
# ^ through libm's pow
show("^ dbl", c(-8, -1.5, -0.5) ^ c(1 / 3, 0.5, 2.5))
show("^ int", c(-1L, -2L, -3L) ^ 0.5)
# %% and %/%
show("%% inf", c(Inf, -Inf, 1) %% c(Inf, Inf, 0))
show("%/% inf", c(Inf, 0, -Inf) %/% c(Inf, 0, Inf))
show("%/% nan", c(NaN, NaN, NA, NaN) %/% c(NA_real_, 3, NaN, 3L))
show("%/% int", c(0, 2) %/% c(0L, 0L))
# complex ^ (glibc's cexp of an infinite real part)
show("cplx ^", c((1 + 0i) ^ complex(real = Inf), complex(real = Inf) ^ (1 + 0i), (2 + 0i) ^ complex(real = Inf)))
# complex %*% (array.c's simple loop for non-finite operands)
show("cplx %*%", c(matrix(NA_complex_) %*% matrix(Inf + 0i), matrix(NaN + 0i) %*% matrix(1 + 2i),
                   matrix(Inf + 0i) %*% matrix(NA_complex_), matrix(0 + 0i) %*% matrix(complex(real = Inf, imaginary = 1))))

# a loop the JIT compiles (its back edge taken more than 16 times): its
# + - * / on doubles
loop <- function(a, b) {
    r <- numeric(4)
    for (i in 1:100) {
        r[1] <- a + b
        r[2] <- a - b
        r[3] <- a * b
        r[4] <- a / b
    }
    r
}
show("jit inf", loop(Inf, Inf))
show("jit zero", loop(0, 0))
show("jit na nan", loop(NA_real_, NaN))
show("jit nan na", loop(NaN, NA_real_))
show("jit inf zero", loop(Inf, 0))
