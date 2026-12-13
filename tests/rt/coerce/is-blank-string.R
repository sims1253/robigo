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

inputs <- list(
  em = "\u2003",
  ideo = "\u3000",
  nbsp = "\u00a0",
  one_em = "1\u2003",
  one_nbsp = "1\u00a0",
  em_one = "\u20031",
  one_ff = "1\xff",
  cplx_em = "1+2i\u2003",
  cplx_ff = "1+2i\xff",
  plus_ff = "1+\xff",
  a_ff = "a\xff",
  ff = "\xff",
  sp_ff_long = " \xffabcdefg"
)

cat("=== coerce ===\n")
for (nm in names(inputs)) {
  x <- inputs[[nm]]
  cat("[", nm, "]\n", sep = "")
  show_res("  int:", run_case(quote(as.integer(x))))
  show_res("  num:", run_case(quote(as.numeric(x))))
  show_res("  cpl:", run_case(quote(as.complex(x))))
  show_res("  raw:", run_case(quote(as.raw(x))))
}

cat("=== list coerce ===\n")
show_res("list_int_em:", run_case(quote(as.integer(list("\u2003", "2\u2003")))))
show_res("list_int_ff:", run_case(quote(as.integer(list("\xff")))))
show_res("list_num_ff:", run_case(quote(as.numeric(list("1\xff")))))
show_res("list_cpl_ff:", run_case(quote(as.complex(list("1+2i\xff")))))

cat("=== type.convert ===\n")
for (nm in c("em", "one_em", "nbsp", "one_nbsp", "ff", "one_ff", "a_ff")) {
  x <- inputs[[nm]]
  show_res(paste0("tc_", nm, ":"), run_case(quote(type.convert(x, as.is = TRUE))))
}
show_res("tc_int_vec:", run_case(quote(type.convert(c("1\u2003", "2"), as.is = TRUE))))
show_res("tc_cplx_vec:", run_case(quote(type.convert(c("1+2i\u2003", "3+4i"), as.is = TRUE))))

cat("=== scan ===\n")
f <- tempfile()
on.exit(unlink(f), add = TRUE)
scan_cases <- list(
  list("real_em", 0, as.raw(c(0xe2, 0x80, 0x83, 0x0a))),
  list("real_one_em", 0, as.raw(c(0x31, 0xe2, 0x80, 0x83, 0x0a))),
  list("real_one_nbsp", 0, as.raw(c(0x31, 0xc2, 0xa0, 0x0a))),
  list("real_one_ff", 0, as.raw(c(0x31, 0xff, 0x0a))),
  list("real_ff", 0, as.raw(c(0xff, 0x0a))),
  list("real_a_ff", 0, as.raw(c(0x61, 0xff, 0x0a))),
  list("cplx_em", 0i, as.raw(c(0xe2, 0x80, 0x83, 0x0a))),
  list("cplx_val_em", 0i, as.raw(c(0x31, 0x2b, 0x32, 0x69, 0xe2, 0x80, 0x83, 0x0a))),
  list("cplx_val_ff", 0i, as.raw(c(0x31, 0x2b, 0x32, 0x69, 0xff, 0x0a))),
  list("raw_em", raw(), as.raw(c(0x31, 0x61, 0xe2, 0x80, 0x83, 0x0a))),
  list("raw_nbsp", raw(), as.raw(c(0x31, 0x61, 0xc2, 0xa0, 0x0a))),
  list("raw_ff", raw(), as.raw(c(0x31, 0x61, 0xff, 0x0a)))
)
for (sc in scan_cases) {
  writeBin(sc[[3]], f)
  w <- sc[[2]]
  res <- run_case(quote(scan(f, what = w, sep = ",", quiet = TRUE)))
  if (!is.null(res$err)) {
    # Print hex of error message when it contains raw non-UTF-8 bytes so output is unambiguous
    raw_err <- charToRaw(res$err)
    if (any(raw_err >= as.raw(0x80))) {
      cat("scan_", sc[[1]], ": ERR_HEX ", paste(as.character(raw_err), collapse = " "), "\n", sep = "")
    } else {
      cat("scan_", sc[[1]], ": ERR ", res$err, "\n", sep = "")
    }
  } else {
    cat("scan_", sc[[1]], ": OK ", paste(format(res$ok), collapse = ","), "\n", sep = "")
  }
}

# na.strings matching invalid bytes must become NA before isBlankString runs
writeBin(as.raw(c(0xff, 0x0a)), f)
show_res("scan_na_ff_real:", run_case(quote(scan(f, what = 0, sep = ",", na.strings = "\xff", quiet = TRUE))))
show_res("scan_na_ff_cplx:", run_case(quote(scan(f, what = 0i, sep = ",", na.strings = "\xff", quiet = TRUE))))
