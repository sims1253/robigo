## Shows how two of A4's records differ (scripts/builtin-diff.py): read by any
## R >= 4.0, since it only reads and prints them; the comparison itself is of
## their bytes.
##   Rscript render.R LIST          # LIST: lines "id<TAB>gnur.rds<TAB>rt.rds"
##                                  # out:  "id<TAB>field<TAB>GNU R's<TAB>robigo-rt's"
##   Rscript render.R --full A B    # both records, field by field
##   Rscript render.R --same-without NAMES LIST
##                                  # the ids whose records are the same once
##                                  # the value's elements NAMES (comma-separated)
##                                  # are dropped: base's platform bindings
local({
    args <- commandArgs(TRUE)
    rd <- function(f) tryCatch(readRDS(f), error = function(e) list(unreadable = conditionMessage(e)))
    short <- function(x) {
        s <- tryCatch(paste(deparse(x, width.cutoff = 100L, nlines = 4L), collapse = " "),
                      error = function(e) paste("<", class(x)[[1L]], ">"))
        s <- gsub("[\t\n]", " ", s)
        if (nchar(s, "bytes") > 200L) paste0(substr(s, 1L, 197L), "...") else s
    }
    same <- function(a, b) identical(serialize(a, NULL), serialize(b, NULL))
    ## Where in two different values the first difference is: down through
    ## lists of the same length and names (an env2list() of base, a
    ## structure) and to the element of a vector, so a report names the
    ## element ("value$R.version$platform") rather than its container.
    locate <- function(a, b, path = "") {
        if (same(a, b)) return(NULL)
        key <- function(n) if (make.names(n) == n) paste0(path, "$", n) else paste0(path, "$`", n, "`")
        if (is.list(a) && is.list(b) && !is.null(names(a)) && !is.null(names(b)) &&
            !identical(names(a), names(b))) {
            ## a binding on one side only
            only <- c(setdiff(names(a), names(b)), setdiff(names(b), names(a)))
            only <- only[!is.na(only) & nzchar(only)]
            if (length(only)) {
                n <- only[[1L]]
                return(list(key(n), if (n %in% names(a)) a[[n]] else quote(`<absent>`),
                            if (n %in% names(b)) b[[n]] else quote(`<absent>`)))
            }
        }
        if (!identical(typeof(a), typeof(b)) || length(a) != length(b) ||
            !(is.list(a) || is.atomic(a)) || !same(attributes(a), attributes(b)))
            return(list(path, a, b))
        for (i in seq_along(a)) {
            n <- names(a)[i]
            sub <- if (is.null(n) || is.na(n) || !nzchar(n)) paste0(path, "[[", i, "]]") else key(n)
            if (is.atomic(a)) sub <- if (length(a) == 1L) path else paste0(path, "[", i, "]")
            ai <- if (is.list(a)) a[[i]] else a[i]
            bi <- if (is.list(b)) b[[i]] else b[i]
            if (!same(ai, bi)) return(if (is.list(a)) locate(ai, bi, sub) else list(sub, ai, bi))
        }
        list(path, a, b)
    }
    first_diff <- function(a, b) {
        for (f in union(names(a), names(b))) if (!same(a[[f]], b[[f]])) return(f)
        ## every field the same once read back: the bytes differ in how they
        ## were written (a hashed environment's table, a reference's order)
        "(serialization only)"
    }
    if (identical(args[[1L]], "--same-without")) {
        drop <- strsplit(args[[2L]], ",", fixed = TRUE)[[1L]]
        cut <- function(r) {
            if (is.list(r$value) && !is.null(names(r$value))) r$value <- r$value[!names(r$value) %in% drop]
            r
        }
        for (line in readLines(args[[3L]])) {
            p <- strsplit(line, "\t", fixed = TRUE)[[1L]]
            if (same(cut(rd(p[[2L]])), cut(rd(p[[3L]])))) cat(p[[1L]], "\n")
        }
        return(invisible())
    }
    if (identical(args[[1L]], "--full")) {
        a <- rd(args[[2L]]); b <- rd(args[[3L]])
        for (f in union(names(a), names(b))) {
            cat(if (same(a[[f]], b[[f]])) "  " else "* ", f, "\n", sep = "")
            if (!same(a[[f]], b[[f]])) {
                cat("  GNU R:\n"); print(a[[f]])
                cat("  robigo-rt:\n"); print(b[[f]])
            }
        }
        return(invisible())
    }
    for (line in readLines(args[[1L]])) {
        p <- strsplit(line, "\t", fixed = TRUE)[[1L]]
        a <- rd(p[[2L]]); b <- rd(p[[3L]])
        f <- first_diff(a, b)
        at <- locate(a[[f]], b[[f]])
        if (is.null(at)) at <- list("", a[[f]], b[[f]])
        cat(p[[1L]], "\t", f, at[[1L]], "\t", short(at[[2L]]), "\t", short(at[[3L]]), "\n", sep = "")
    }
})
