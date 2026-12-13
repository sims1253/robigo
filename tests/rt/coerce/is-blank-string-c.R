library(utils)

run_case <- function(expr) {
  tryCatch(
    withCallingHandlers(
      list(ok = eval(expr)),
      warning = function(w) {
        cat("  WARN:", conditionMessage(w), "\n")
        invokeRestart("muffleWarning")
      }
    ),
    error = function(e) list(err = conditionMessage(e))
  )
}

show_res <- function(label, res) {
  if (!is.null(res$err)) {
    cat(label, "ERR:", res$err, "\n")
  } else {
    v <- res$ok
    cat(label, "OK", typeof(v), paste(format(v), collapse = ","), "\n")
  }
}

# In C locale, non-ASCII bytes (including U+2003 UTF-8 bytes and 0xff) are
# single-byte non-whitespace and never raise invalid multibyte errors.
em_bytes <- rawToChar(as.raw(c(0xe2, 0x80, 0x83)))
one_em <- paste0("1", em_bytes)
ff <- rawToChar(as.raw(0xff))
one_ff <- paste0("1", ff)

for (pair in list(
  list("em", em_bytes),
  list("one_em", one_em),
  list("ff", ff),
  list("one_ff", one_ff)
)) {
  nm <- pair[[1]]
  x <- pair[[2]]
  cat("[", nm, "]\n", sep = "")
  show_res("  int:", run_case(quote(as.integer(x))))
  show_res("  num:", run_case(quote(as.numeric(x))))
  show_res("  cpl:", run_case(quote(as.complex(x))))
  show_res("  tc:", run_case(quote(type.convert(x, as.is = TRUE))))
}

f <- tempfile()
on.exit(unlink(f), add = TRUE)
writeBin(as.raw(c(0x31, 0xff, 0x0a)), f)
res <- run_case(quote(scan(f, what = 0, sep = ",", quiet = TRUE)))
cat("scan_one_ff_c: ERR_HEX ", paste(as.character(charToRaw(res$err)), collapse = " "), "\n", sep = "")
