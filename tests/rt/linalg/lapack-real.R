# Real LAPACK internals: eigen, svd, qr, solve, chol, chol2inv, det, norm, rcond, version/library
A <- matrix(c(4, 2, 2, 3), 2, 2)
dimnames(A) <- list(c("r1", "r2"), c("c1", "c2"))

# La_rs (symmetric eigen)
rs_v <- .Internal(La_rs(A, FALSE))
print(round(rs_v$values, 8))
print(round(abs(rs_v$vectors), 8))
rs_o <- .Internal(La_rs(A, TRUE))
print(names(rs_o))
print(round(rs_o$values, 8))

# La_rg (general real eigen, real and complex eigenvalues)
B <- matrix(c(0, 1, -1, 0), 2, 2)
rg_c <- .Internal(La_rg(B, FALSE))
print(round(rg_c$values, 8))
print(dim(rg_c$vectors))
rg_o <- .Internal(La_rg(A, TRUE))
print(names(rg_o))
print(is.null(rg_o$vectors))
print(round(rg_o$values, 8))

# La_svd
X <- matrix(c(1, 2, 3, 4, 5, 6), 3, 2)
sv <- La.svd(X)
print(round(sv$d, 8))
print(dim(sv$u))
print(dim(sv$vt))

# La_qr, qr_coef_real, qr_qy_real
q <- qr(A, LAPACK = TRUE)
print(names(q))
print(dimnames(q$qr))
print(q$rank)
print(q$pivot)
rhs <- matrix(c(1, 2, 3, 4), 2, 2)
print(round(.Internal(qr_coef_real(q, rhs)), 8))
print(round(.Internal(qr_qy_real(q, rhs, FALSE)), 8))
print(round(.Internal(qr_qy_real(q, rhs, TRUE)), 8))

# La_solve
print(round(solve(A), 8))
print(round(solve(A, c(1, 2)), 8))
print(tryCatch(solve(matrix(c(1, 2, 2, 4), 2, 2)), error = conditionMessage))

# La_chol, La_chol2inv
ch <- chol(A)
print(round(ch, 8))
print(round(chol2inv(ch), 8))
chp <- chol(matrix(c(1, 1, 1, 1), 2, 2), pivot = TRUE)
print(attr(chp, "rank"))
print(attr(chp, "pivot"))

# det_ge_real
print(determinant(A, logarithm = TRUE))
print(determinant(A, logarithm = FALSE))
print(determinant(matrix(c(1, 2, 2, 4), 2, 2), logarithm = FALSE))
print(determinant(matrix(numeric(0), 0, 0), logarithm = TRUE))
print(determinant(matrix(numeric(0), 0, 0), logarithm = FALSE))

# La_dlange, La_dgecon, La_dtrcon, La_dtrcon3
for (tp in c("O", "1", "I", "F", "E", "M")) {
  cat(tp, round(.Internal(La_dlange(A, tp)), 8), "\n")
}
print(round(.Internal(La_dgecon(A, "O")), 8))
print(round(.Internal(La_dgecon(A, "I")), 8))
U <- matrix(c(2, 0, 1, 4), 2, 2)
L <- matrix(c(2, 1, 0, 4), 2, 2)
print(round(.Internal(La_dtrcon(U, "O")), 8))
print(round(.Internal(La_dtrcon3(U, "I", "U")), 8))
print(round(.Internal(La_dtrcon3(L, "O", "L")), 8))

# La_version, La_library
v <- .Internal(La_version())
print(is.character(v) && length(v) == 1L && grepl("^[0-9]+\\.[0-9]+\\.[0-9]+$", v))
lib <- .Internal(La_library())
print(is.character(lib) && length(lib) == 1L && nzchar(lib))

# Error paths
print(tryCatch(.Internal(La_dlange(1:4, "O")), error = conditionMessage))
print(tryCatch(.Internal(La_dlange(A, "Z")), error = conditionMessage))
print(tryCatch(.Internal(La_dtrcon3(A, "O", "X")), error = conditionMessage))
print(tryCatch(.Internal(La_chol(matrix(1:6, 2, 3), 0L, -1)), error = conditionMessage))
print(tryCatch(.Internal(La_chol2inv(A, 0L)), error = conditionMessage))
print(tryCatch(.Internal(det_ge_real(A, NA)), error = conditionMessage))
print(tryCatch(.Internal(det_ge_real(matrix(numeric(0), 0, 0), TRUE)), error = conditionMessage))
print(tryCatch(.Internal(La_rg(matrix(NaN, 2, 2), FALSE)), error = conditionMessage))
print(tryCatch(.Internal(La_rg(matrix(c(NaN, 1, 1, 1), 2, 2), FALSE)), error = conditionMessage))
print(tryCatch(.Internal(La_rg(matrix(c(0, 0, 0, NaN, 1, 1, 0, 1, 1), 3, 3), FALSE)), error = conditionMessage))
print(.Internal(La_rg(matrix(c(1, Inf, 1, 1), 2, 2), TRUE)))
# La_svd writes supplied buffers in place, including when aliased
sbuf <- double(2)
ubuf <- matrix(0, 3, 2)
vtbuf <- matrix(0, 2, 2)
sv2 <- .Internal(La_svd("S", X, sbuf, ubuf, vtbuf))
print(identical(sv2$d, sbuf) && identical(sv2$u, ubuf) && identical(sv2$vt, vtbuf))
s_alias <- matrix(0, 1, 1)
sv_alias <- .Internal(La_svd("N", matrix(7, 1, 1), s_alias, s_alias, s_alias))
print(s_alias)
print(sv_alias$d)
