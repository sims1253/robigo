# Complex LAPACK internals: rs_cmplx, rg_cmplx, svd_cmplx, qr_cmplx,
# qr_coef_cmplx, qr_qy_cmplx, solve_cmplx, zlange, zgecon, ztrcon, ztrcon3
H <- matrix(complex(real = c(4, 1, 1, 3), imaginary = c(0, -1, 1, 0)), 2, 2)
dimnames(H) <- list(c("r1", "r2"), c("c1", "c2"))

# La_rs_cmplx
rsc <- .Internal(La_rs_cmplx(H, FALSE))
print(round(rsc$values, 8))
print(dim(rsc$vectors))
rsc_o <- .Internal(La_rs_cmplx(H, TRUE))
print(names(rsc_o))
print(round(rsc_o$values, 8))

# La_rg_cmplx
rgc <- .Internal(La_rg_cmplx(H, FALSE))
print(round(rgc$values, 8))
print(dim(rgc$vectors))
rgc_o <- .Internal(La_rg_cmplx(H, TRUE))
print(names(rgc_o))

# La_svd_cmplx
sv <- La.svd(H)
print(round(sv$d, 8))
print(dim(sv$u))
print(dim(sv$vt))

# La_qr_cmplx, qr_coef_cmplx, qr_qy_cmplx
q <- .Internal(La_qr_cmplx(H))
print(names(q))
print(dimnames(q$qr))
print(q$rank)
print(q$pivot)
rhs <- matrix(complex(real = c(1, 2), imaginary = c(0.5, -0.5)), 2, 1)
print(round(.Internal(qr_coef_cmplx(q, rhs + 0)), 8))
print(round(.Internal(qr_qy_cmplx(q, rhs + 0, FALSE)), 8))
print(round(.Internal(qr_qy_cmplx(q, rhs + 0, TRUE)), 8))

# La_solve_cmplx
print(round(.Internal(La_solve_cmplx(H, rhs, 1e-12)), 8))
print(round(.Internal(La_solve_cmplx(H, c(1+0i, 2+0i), 1e-12)), 8))

# La_zlange, La_zgecon, La_ztrcon, La_ztrcon3
for (tp in c("O", "1", "I", "F", "E", "M")) {
  cat(tp, round(.Internal(La_zlange(H, tp)), 8), "\n")
}
print(round(.Internal(La_zgecon(H, "O")), 8))
print(round(.Internal(La_zgecon(H, "I")), 8))
U <- matrix(complex(real = c(2, 0, 1, 4), imaginary = c(1, 0, -1, 2)), 2, 2)
L <- matrix(complex(real = c(2, 1, 0, 4), imaginary = c(1, -1, 0, 2)), 2, 2)
print(round(.Internal(La_ztrcon(U, "O")), 8))
print(round(.Internal(La_ztrcon3(U, "I", "U")), 8))
print(round(.Internal(La_ztrcon3(L, "O", "L")), 8))

# Error paths
print(tryCatch(.Internal(La_zlange(matrix(1:4, 2, 2), "O")), error = conditionMessage))
print(tryCatch(.Internal(La_zgecon(matrix(complex(real = 1:6), 2, 3), "O")), error = conditionMessage))
print(tryCatch(.Internal(La_ztrcon3(U, "O", "X")), error = conditionMessage))
print(tryCatch(.Internal(La_rg_cmplx(matrix(complex(real = NaN, imaginary = 0), 2, 2), FALSE)), error = conditionMessage))
print(tryCatch(.Internal(La_rg_cmplx(matrix(complex(real = c(NaN, 1, 1, 1), imaginary = 0), 2, 2), FALSE)), error = conditionMessage))
print(tryCatch(.Internal(La_rg_cmplx(matrix(complex(real = c(0, 0, 0, NaN, 1, 1, 0, 1, 1), imaginary = 0), 3, 3), FALSE)), error = conditionMessage))
