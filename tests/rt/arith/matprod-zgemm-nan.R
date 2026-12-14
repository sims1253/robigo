# options(matprod = "blas") hands complex NaN, NA and infinite operands to
# reference BLAS zgemm (array.c's matprod, crossprod and tcrossprod: NN, TN,
# NT). Every lane's NaN payload must match the x86-64 oracle's libblas.so.3
# (3.12.1-6) bit for bit on every target (#1253).
f64_from_hex <- function(hex) {
    bytes <- as.raw(strtoi(substring(hex, seq(1, 15, 2), seq(2, 16, 2)), 16L))
    readBin(bytes, numeric(), n = 1L, size = 8L, endian = "big")
}
zbits <- function(x) {
    v <- as.vector(x)
    r <- paste(writeBin(Re(v), raw(), endian = "big"), collapse = " ")
    i <- paste(writeBin(Im(v), raw(), endian = "big"), collapse = " ")
    paste0("re=", r, " | im=", i)
}
show <- function(label, x) cat(label, ":", zbits(x), "\n")

options(matprod = "blas")
P <- f64_from_hex("7ff8000000001234")
M <- f64_from_hex("fff8000000005678")
S <- f64_from_hex("7ff0000000000099")

# Issue #1253 reproducer across NN, TN, NT
A <- matrix(complex(real = c(NA, 1, 2, P, 4, 5, 6, 7),
                    imaginary = c(1, M, 0, 2, NaN, 1, 1, 1)), 4)
B <- matrix(complex(real = c(1, NaN, 2, M),
                    imaginary = c(P, 1, NA, 3)), 2)
show("zgemm NN", A %*% B)
show("zgemm TN", crossprod(t(A), B))
show("zgemm NT", tcrossprod(A, t(B)))
show("zgemm crossprod", crossprod(A))
show("zgemm tcrossprod", tcrossprod(A))

# Signaling NaN + Inf/0 invalid-operation NaNs across NN, TN, NT
I <- matrix(complex(real = c(Inf, S, -Inf, 0, NA, P),
                    imaginary = c(0, Inf, M, NaN, -Inf, S)), nrow = 3)
J <- matrix(complex(real = c(0, 1, Inf, S),
                    imaginary = c(Inf, -Inf, P, NA)), nrow = 2)
show("zgemm NN inf", I %*% J)
show("zgemm TN inf", crossprod(t(I), J))
show("zgemm NT inf", tcrossprod(I, t(J)))

# Eight rows: exercises any vectorized paths with distinct NaN payloads in C vs product
W <- matrix(complex(real = c(rep(P, 8), rep(NA, 8)),
                    imaginary = c(rep(M, 8), rep(NaN, 8))), nrow = 8)
V <- matrix(complex(real = c(NaN, M, 1, P),
                    imaginary = c(P, 1, NA, S)), nrow = 2)
show("zgemm NN 8", W %*% V)
show("zgemm TN 8", crossprod(t(W), V))
show("zgemm NT 8", tcrossprod(W, t(V)))
