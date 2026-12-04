# The JIT's loop contexts and inlined break/next (checkSkipLoopCntxt,
# cmp.R:1943; findLocals): a name findLocals makes local (an assignment,
# a for variable, a formal, also under a string head or behind a branch
# not taken) is not inlined, so `break` and `next` are calls and the loop
# needs its context; a quoted form or a nested function's does not count.
# Each form runs three times (the first call's AST evaluation, then the
# compiled code), its value or error printed.
options(keep.source = FALSE)
mk <- function(h, args) as.call(c(list(if (is.character(h)) as.name(h) else h), args))
show <- function(id, f) {
    r <- vapply(1:3, function(k) tryCatch(paste(deparse(f(1L)), collapse = " "),
                                          error = function(e) paste("ERROR:", conditionMessage(e))), "")
    cat(id, ":", r, "\n")
}
for (nm in c("break", "next")) {
    jmp <- as.call(list(as.name(nm)))
    L <- bquote(for (j in 1:5) { if (j == 3L) .(jmp); n <- n + 1L })
    R <- bquote(repeat { n <- n + 1L; if (n < 3L) .(jmp); if (n > 2L) break })
    forms <- list(
        plain = bquote({ n <- 0L; .(L); n }),
        forcall = bquote({ n <- 0L; .(L); if (n > 99L) .(as.call(list(as.name("for"), jmp, NULL, 2))); n }),
        strforcall = bquote({ n <- 0L; .(L); if (n > 99L) .(as.call(list("for", jmp, NULL, 2))); n }),
        `forcall-repeat` = bquote({ n <- 0L; .(R); if (n > 99L) .(as.call(list(as.name("for"), jmp, NULL, 2))); n }),
        `forcall-quoted` = bquote({ n <- 0L; .(L); quote(.(as.call(list(as.name("for"), jmp, NULL, 2)))); n }),
        assign = bquote({ n <- 0L; .(L); if (n > 99L) assign(.(nm), 1); n }),
        delayed = bquote({ n <- 0L; .(L); if (n > 99L) delayedAssign(.(nm), 1); n }),
        backtick = bquote({ n <- 0L; .(as.name(nm)) <- 1; .(L); n }),
        strassign = bquote({ n <- 0L; .(nm) <- 1; .(L); n }),
        forvar = bquote({ n <- 0L; .(as.call(list(as.name("for"), as.name(nm), 1, NULL))); .(L); n }),
        forstr = bquote({ n <- 0L; .(L); if (n > 99L) .(as.call(list(as.name("for"), nm, NULL, 2))); n }),
        nested = bquote({ if (x < 0L) assign(.(nm), 1); (function() { n <- 0L; .(L); n })() }),
        `nested-forcall` = bquote({ if (x < 0L) .(as.call(list(as.name("for"), jmp, NULL, 2))); (function() { n <- 0L; .(L); n })() }),
        formal = as.call(list(mk("function", list(as.pairlist(structure(list(1), names = nm)), bquote({ n <- 0L; .(L); n })))))
    )
    for (id in names(forms)) show(paste0(nm, "/", id), eval(bquote(function(x) .(forms[[id]]))))
}
