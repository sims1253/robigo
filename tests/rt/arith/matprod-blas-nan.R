# options(matprod = "blas") hands NaN, NA and infinite operands to the
# reference BLAS (array.c's matprod, crossprod and tcrossprod: dgemm,
# dgemv, dsyrk). Of two NaNs the one the oracle's x86-64 build keeps wins,
# and Inf - Inf is x86-64's QNaN indefinite (fff8...), on every target: the
# bits are written out, since GNU R prints every NaN but NA as NaN.
bits <- function(x) paste(writeBin(as.vector(x), raw(), endian = "big"), collapse = " ")
show <- function(label, x) cat(label, ":", bits(x), "\n")
options(matprod = "blas")
A <- matrix(c(NaN, 1, 7, 2, 4, NA), nrow = 3)
B <- matrix(c(3, 1, NA, 2, NaN, 5, 6, 7), nrow = 2)
show("dgemm NN", A %*% B)
show("dgemm TN", crossprod(t(A), B))
show("dgemm NT", tcrossprod(A, t(B)))
I <- matrix(c(Inf, 1, -Inf, 2, NA, 1), nrow = 3)
J <- matrix(c(1, 1, NaN, 1), nrow = 2)
show("dgemm NN inf", I %*% J)
show("dgemm TN inf", crossprod(t(I), J))
# matrix-vector and vector-matrix (dgemv N and T)
show("dgemv N", A %*% c(NaN, NA))
show("dgemv N inf", I %*% c(1, 1))
show("dgemv T", c(NA, NaN, 1) %*% A)
show("dgemv T inf", c(1, 1, 1) %*% I)
# crossprod(x) and tcrossprod(x) (dsyrk T and N)
show("dsyrk T", crossprod(A))
show("dsyrk N", tcrossprod(A))
show("dsyrk T inf", crossprod(I))
show("dsyrk N inf", tcrossprod(I))
