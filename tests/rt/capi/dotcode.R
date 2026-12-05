dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/dotcode_s4.so"))

# is.loaded
print(is.loaded("c_add_int"))
print(is.loaded("c_add_int", PACKAGE = "dotcode_s4", type = "C"))
print(is.loaded("c_add_int", PACKAGE = "dotcode_s4", type = "Fortran"))
print(is.loaded("f_sum_dbl", PACKAGE = "dotcode_s4", type = "Fortran"))
print(is.loaded("call_gr_echo", PACKAGE = "dotcode_s4", type = "Call"))
print(is.loaded("ext_gr_echo", PACKAGE = "dotcode_s4", type = "External"))
print(is.loaded("no_such_symbol"))

# .C: int, double, logical normalization, raw, complex, string, single, list
x <- c(10L, 20L, 30L)
r_int <- .C("c_add_int", x = x, n = length(x), out = 0L, PACKAGE = "dotcode_s4")
print(r_int)
print(x) # copy-on-modify preserved

d <- c(1.5, 2.5, 3.5)
attr(d, "tag") <- "keep"
r_dbl <- .C("c_scale_dbl", d, length(d), 2.0, PACKAGE = "dotcode_s4")
print(r_dbl[[1]])
print(attr(r_dbl[[1]], "tag"))
print(d)

l <- c(TRUE, FALSE, NA)
r_lgl <- .C("c_flip_lgl", l, length(l), NAOK = TRUE, PACKAGE = "dotcode_s4")
print(r_lgl[[1]])

rw <- as.raw(c(1L, 10L, 255L))
print(.C("c_inc_raw", rw, length(rw), PACKAGE = "dotcode_s4")[[1]])

z <- c(1 + 2i, 3 - 4i)
print(.C("c_conj_cplx", z, length(z), PACKAGE = "dotcode_s4")[[1]])

s <- c("hello", "world", "")
print(.C("c_upper_str", s, length(s), PACKAGE = "dotcode_s4")[[1]])
print(s)

sg <- as.single(c(1.5, 2.5))
print(.C("c_single_dbl", sg, length(sg), PACKAGE = "dotcode_s4")[[1]])

lst <- list(1:3, letters[1:2])
print(.C("c_list_len", lst, length(lst), 0L, PACKAGE = "dotcode_s4")[[3]])

# NAOK = FALSE rejects NA
print(tryCatch(.C("c_add_int", c(1L, NA_integer_), 2L, 0L, PACKAGE = "dotcode_s4"), error = conditionMessage))

# Wrong registered argument type
print(tryCatch(.C("c_add_int", c(1.0, 2.0), 2L, 0L, PACKAGE = "dotcode_s4"), error = conditionMessage))

# Wrong argument count
print(tryCatch(.C("c_add_int", 1L, 1L, PACKAGE = "dotcode_s4"), error = conditionMessage))

# NativeSymbolInfo
sym <- getNativeSymbolInfo("c_add_int", "dotcode_s4")
print(.C(sym, c(1L, 2L, 3L), 3L, 0L)[[3]])

# .Fortran (case-insensitive symbol name)
print(.Fortran("F_SUM_DBL", c(1.5, 2.5, 6.0), 3L, 0.0, PACKAGE = "dotcode_s4")[[3]])
print(suppressWarnings(.Fortran("f_upper_str", "abc", PACKAGE = "dotcode_s4")[[1]]))

# .Call.graphics, .External.graphics, recordGraphics without an active device
print(tryCatch(.Call.graphics("call_gr_echo", 42L, PACKAGE = "dotcode_s4"), error = conditionMessage))
print(tryCatch(.External.graphics("ext_gr_echo", a = 1L, b = 2L, PACKAGE = "dotcode_s4"), error = conditionMessage))
env <- new.env(parent = baseenv())
print(tryCatch(.Internal(recordGraphics(quote(1L), list(), env)), error = conditionMessage))
options(device = function() NULL)
print(tryCatch(.Internal(recordGraphics(quote(1L), list(), env)), error = conditionMessage))
options(device = NULL)

# S4 C API slots
obj <- structure(1L, class = "myS4")
obj <- asS4(obj, TRUE, FALSE)
print(.Call("s4_test_slots", obj, "a", 99L, PACKAGE = "dotcode_s4"))
print(.Call("s4_test_slots", obj, "nilslot", NULL, PACKAGE = "dotcode_s4"))
