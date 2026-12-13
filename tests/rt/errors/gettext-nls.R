# NLS / LC_MESSAGES / gettext parity with GNU R 4.6.2 (#170).
cat("capabilities(NLS):", capabilities("NLS"), "\n")

err_msg <- function(expr) tryCatch(eval(expr), error = conditionMessage)
warn_msg <- function(expr) {
  out <- character()
  withCallingHandlers(
    eval(expr),
    warning = function(w) {
      out <<- c(out, conditionMessage(w))
      invokeRestart("muffleWarning")
    }
  )
  out
}

cat("=== German (LANGUAGE=de) ===\n")
invisible(Sys.setLanguage("de"))
cat("nonfun:", err_msg(quote(identity(1)("x"))), "\n")
cat("unused1:", err_msg(quote(identity(1, 2))), "\n")
cat("unused2:", err_msg(quote(identity(1, 2, 3))), "\n")
cat("nofun:", err_msg(quote(no_such_fn_170())), "\n")
cat("noobj:", err_msg(quote(no_such_obj_170)), "\n")
cat("binop:", err_msg(quote(1 + "2")), "\n")
cat("no_internal:", err_msg(quote(.Internal(length()))), "\n")
cat("arity_int:", err_msg(quote(.Internal(nchar()))), "\n")
cat("arity_prim:", err_msg(quote(length())), "\n")
cat("coerce_warn:", warn_msg(quote(as.integer("abc"))), "\n")
old_w <- options(warn = 2)
cat("warn2:", err_msg(quote(as.integer("abc"))), "\n")
options(old_w)

# stop/warning with domain = NA must NOT be translated
cat("stop_na:", err_msg(quote(stop("attempt to apply non-function", domain = NA))), "\n")
cat("warn_na:", warn_msg(quote(warning("NAs introduced by coercion", domain = NA))), "\n")

# gettext trim, NA, empty, bytes error, namespace domain
print(gettext(c("Error: ", NA_character_, "", "   ", " Error: \n"), domain = "R"))
print(gettext(c("Error: ", " Error: \n"), domain = "R", trim = FALSE))
s <- "\xe9"
Encoding(s) <- "bytes"
cat("bytes_gt:", err_msg(quote(gettext(s, domain = "R"))), "\n")
cat("bytes_ngt1:", err_msg(quote(ngettext(1, s, "b", domain = "R"))), "\n")
cat("bytes_ngt2:", err_msg(quote(ngettext(1, "a", s, domain = "R"))), "\n")
cat("ngettext1:", ngettext(1, "unused argument %s", "unused arguments %s", domain = "R"), "\n")
cat("ngettext2:", ngettext(2, "unused argument %s", "unused arguments %s", domain = "R"), "\n")

# Namespace domain resolution (R-base vs R-stats)
ns_stats <- asNamespace("stats")
cat("stats_dom:", gettext("incompatible dimensions", domain = "R-stats"), "\n")
f <- function() gettext("incompatible dimensions")
environment(f) <- ns_stats
cat("stats_ns:", f(), "\n")
g <- function() gettext("namespace is already attached")
environment(g) <- .BaseNamespaceEnv
cat("base_ns:", g(), "\n")
environment(g) <- ns_stats
cat("stats_miss:", g(), "\n")

cat("=== French (LANGUAGE=fr) ===\n")
invisible(Sys.setLanguage("fr"))
cat("stopifnot_fr:", err_msg(quote(stopifnot(1 == 0))), "\n")
cat("binop_fr:", err_msg(quote(1 + "2")), "\n")
cat("trim_F:", gettext("Execution halted\n", domain = "R", trim = FALSE), "\n")
cat("trim_T:", gettext("Execution halted\n", domain = "R", trim = TRUE), "\n")

cat("=== POSIX C.UTF-8 ignores LANGUAGE ===\n")
invisible(Sys.setLanguage("de"))
invisible(Sys.setlocale("LC_MESSAGES", "C.UTF-8"))
cat("c_utf8_nonfun:", err_msg(quote(identity(1)("x"))), "\n")
invisible(Sys.setlocale("LC_MESSAGES", "en_US.UTF-8"))
cat("restored_de:", err_msg(quote(identity(1)("x"))), "\n")

cat("=== LC_CTYPE=C transliterates non-ASCII to ? ===\n")
invisible(Sys.setlocale("LC_CTYPE", "C"))
cat("ctype_c_binop:", err_msg(quote(1 + "2")), "\n")
invisible(Sys.setlocale("LC_CTYPE", "en_US.UTF-8"))

cat("=== Deferred compile-time errors, stop() pkg domain, C.UTF-8 stop, validation ===\n")
invisible(Sys.setLanguage("de"))
f_stop <- function() stop("incompatible dimensions")
environment(f_stop) <- ns_stats
cat("stop_stats:", tryCatch(f_stop(), error = conditionMessage), "\n")
cat("val_n:", err_msg(quote(ngettext(-1, "a", "b", domain = "R"))), "\n")
cat("val_dom:", err_msg(quote(gettext("a", domain = 1))), "\n")
cat("val_m1:", err_msg(quote(ngettext(1, 1, "b", domain = "R"))), "\n")
f_dyn <- function() {
  Sys.setLanguage("fr")
  .Internal(lengths())
}
cat("dyn_fr:", tryCatch(f_dyn(), error = conditionMessage), "\n")
g_cmp <- compiler::cmpfun(function() .Internal(lengths()))
invisible(Sys.setLanguage("de"))
cat("cmp_de:", tryCatch(g_cmp(), error = conditionMessage), "\n")
invisible(Sys.setLanguage("fr"))
cat("cmp_fr:", tryCatch(g_cmp(), error = conditionMessage), "\n")
Sys.setenv(LANGUAGE = "C.UTF-8:de")
invisible(bindtextdomain(NULL, NULL))
cat("lang_c_utf8:", gettext("Error: ", domain = "R", trim = FALSE), "\n")
