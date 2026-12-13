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

cat("=== scalar callers (S1) ===\n")
show_res("rawShift_ff:", run_case(quote(rawShift(as.raw(1), "\xff"))))
show_res("vector_len_ff:", run_case(quote(vector("integer", "\xff"))))
show_res("seq_len_ff:", run_case(quote(seq_len("\xff"))))

cat("=== warning precedence before multibyte error (S2 & S4) ===\n")
show_res("atomic_x_ff:", run_case(quote(as.integer(c("x", "\xff")))))
show_res("list_x_ff:", run_case(quote(as.integer(list("x", "\xff")))))
show_res("pairlist_x_ff:", run_case(quote(as.integer(pairlist("x", "\xff")))))
show_res("tc_real_loss_ff:", run_case(quote(type.convert(c("9007199254740993", "\xff"), as.is = TRUE, numerals = "warn.loss"))))
show_res("tc_cplx_loss_ff:", run_case(quote(type.convert(c("9007199254740993+1i", "\xff"), as.is = TRUE, numerals = "warn.loss"))))
old_warn <- options(warn = 2)
show_res("list_x_ff_w2:", tryCatch(list(ok = as.integer(list("x", "\xff"))), error = function(e) list(err = conditionMessage(e))))
show_res("tc_real_loss_ff_w2:", tryCatch(list(ok = type.convert(c("9007199254740993", "\xff"), as.is = TRUE, numerals = "warn.loss")), error = function(e) list(err = conditionMessage(e))))
options(old_warn)

cat("=== Mbrtowc diagnostic state and raw bytes (S3) ===\n")
for (pair in list(
  list("split_3b_n1", as.raw(c(0xff, 0x61, 0x62, 0x63, 0x64, 0xe2, 0x80, 0x83, 0x5a))),
  list("split_3b_n2", as.raw(c(0xff, 0x61, 0x62, 0x63, 0xe2, 0x80, 0x83, 0x5a))),
  list("five_byte", as.raw(c(0xff, 0xf8, 0x88, 0x80, 0x80, 0x80)))
)) {
  x <- rawToChar(pair[[2]])
  err <- tryCatch(as.integer(x), error = function(e) conditionMessage(e))
  cat("mbr_", pair[[1]], ": ", paste(as.character(charToRaw(err)), collapse = " "), "\n", sep = "")
}

cat("=== accuracy-loss raw warning bytes (S5) ===\n")
run_hex <- function(label, expr) {
  err <- tryCatch(
    withCallingHandlers(
      {
        eval(expr)
        NULL
      },
      warning = function(w) {
        cat(label, "_WARN_HEX: ", paste(as.character(charToRaw(conditionMessage(w))), collapse = " "), "\n", sep = "")
        invokeRestart("muffleWarning")
      }
    ),
    error = function(e) conditionMessage(e)
  )
  if (!is.null(err)) {
    cat(label, "_ERR_HEX: ", paste(as.character(charToRaw(err)), collapse = " "), "\n", sep = "")
  }
}
run_hex("tc_real_raw_loss", quote(type.convert(c("1.5", "9007199254740993\xff"), as.is = TRUE, numerals = "warn.loss")))
run_hex("tc_cplx_raw_loss", quote(type.convert(c("1+1i", "9007199254740993\xff"), as.is = TRUE, numerals = "warn.loss")))
old_warn <- options(warn = 2)
err_r <- tryCatch(type.convert(c("1.5", "9007199254740993\xff"), as.is = TRUE, numerals = "warn.loss"), error = function(e) conditionMessage(e))
cat("tc_real_raw_loss_w2_HEX: ", paste(as.character(charToRaw(err_r)), collapse = " "), "\n", sep = "")
err_c <- tryCatch(type.convert(c("1+1i", "9007199254740993\xff"), as.is = TRUE, numerals = "warn.loss"), error = function(e) conditionMessage(e))
cat("tc_cplx_raw_loss_w2_HEX: ", paste(as.character(charToRaw(err_c)), collapse = " "), "\n", sep = "")
options(old_warn)
