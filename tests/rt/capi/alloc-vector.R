# allocVector and ScalarInteger/ScalarReal/ScalarLogical from package C
# (#1191: robigo-rt makes small vectors without a machine entry): each type
# at the lengths around the small-slot limit (224 bytes of payload), what a
# character vector and a list start with, the scalars and the shared
# logical values, the errors, and many small vectors kept across
# collections.
dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/alloc_vector.so"))
make <- function(type, n) .Call("rt_av_make", type, n)
# LGLSXP 10, INTSXP 13, REALSXP 14, CPLXSXP 15, STRSXP 16, VECSXP 19, RAWSXP 24
for (n in c(0, 1, 2, 14, 15, 28, 29, 56, 57, 224, 225, 1000)) {
    for (t in c(10L, 13L, 14L, 15L, 16L, 19L, 24L)) {
        x <- make(t, n)
        cat(t, n, typeof(x), length(x), is.null(attributes(x)), "")
        if (n > 0) {
            last <- x[[length(x)]]
            cat(format(if (is.list(x)) is.null(last) else last), "")
            cat(format(sum(if (t == 24L) as.integer(x) else if (t == 16L) nchar(x) else if (t == 19L) lengths(x) else x)))
        }
        cat("\n")
    }
}
x <- make(16L, 3)
print(x)
x[2] <- "b"
print(x)
y <- make(19L, 2)
print(y)
print(make(0L, 3))
print(make(2L, 2))
print(.Call("rt_av_scalars", c(0, 1, -7, 2.5, NA, NaN, 1e9)))
print(.Call("rt_av_logical_shared"))
print(tryCatch(make(14L, -1), error = conditionMessage))
print(tryCatch(make(99L, 1), error = conditionMessage))
print(tryCatch(make(3L, 1), error = conditionMessage))
print(tryCatch(make(9L, 1), error = conditionMessage))
for (t in c(13L, 14L, 16L, 19L)) print(.Call("rt_av_many", t, 2000L))
