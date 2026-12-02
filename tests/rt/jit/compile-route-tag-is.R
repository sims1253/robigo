# The JIT's tagged arguments for cmpIs's handlers and seq_len/seq_along:
# cmp.R drops the tag, so the compiled call ignores it.
options(keep.source = FALSE)
show <- function(nm, f) { r <- character(); for (k in 1:3) r <- c(r, tryCatch(paste(deparse(f(4)), collapse = ""), error = function(e) paste("ERROR:", conditionMessage(e)))); cat(nm, ":", r[3], "\n") }
show("is.character", function(x) is.character(a = x))
show("is.complex", function(x) is.complex(a = x))
show("is.double", function(x) is.double(a = x))
show("is.integer", function(x) is.integer(a = x))
show("is.logical", function(x) is.logical(a = x))
show("is.name", function(x) is.name(a = x))
show("is.null", function(x) is.null(a = x))
show("is.object", function(x) is.object(a = x))
show("is.symbol", function(x) is.symbol(a = x))
show("seq_len", function(x) seq_len(a = x))
show("seq_along", function(x) seq_along(a = x))
