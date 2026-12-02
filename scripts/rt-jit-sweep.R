# The JIT compile of malformed calls (scripts/rt-jit-sweep.py): every
# handler of cmp.R's inline, getter and setter tables (base's), called
# with each shape of its arguments that code can build, each in a closure
# the JIT compiles. A line per form: its id, typeof(bodyCode(f)) after two
# calls ("bytecode" when the compile kept byte code, "language" when it
# left the code uncompiled), and f(1L)'s value.
#
# ROBIGO_SWEEP_SHARD=i/n runs every n-th form from the i-th (0-based);
# ROBIGO_JIT_HANDOFF_REPORT, when set, gets a "#form<TAB>id" line before
# each form's compile, so that the hand-offs after it are the form's.
options(keep.source = FALSE)
report <- Sys.getenv("ROBIGO_JIT_HANDOFF_REPORT")
mark <- if (nzchar(report)) function(id) cat("#form\t", id, "\n", sep = "", file = report, append = TRUE) else
    function(id) NULL
shard <- as.integer(strsplit(Sys.getenv("ROBIGO_SWEEP_SHARD", "0/1"), "/", fixed = TRUE)[[1L]])
cns <- asNamespace("compiler")
base_names <- function(tab) {
    n <- ls(tab, all.names = TRUE)
    sort(n[vapply(n, function(x) identical(get(x, envir = tab)$package, "base"), NA)])
}
inline <- base_names(cns$inlineHandlers)
getters <- base_names(cns$getterInlineHandlers)
setters <- base_names(cns$setterInlineHandlers)
# the empty argument, held in a list (a variable bound to it is missing)
EL <- list(quote(expr = ))
# the arguments a call is built of, and the kinds of value a handler may
# index, subset or test where it expects a name, a call or a constant
P <- list(quote(x), 1, quote(y), "a", quote(z))
K <- list(null = NULL, lgl = TRUE, na = NA_character_,
          zero = character(0), env = emptyenv(), call0 = quote(g()), call1 = quote(g(1)),
          callfun = quote(g()(1)), strfun = as.call(list("g", quote(y))), numfun = as.call(list(1, 2)),
          dots = quote(...), fun = quote(function(a) a))
# malformed calls that stop cmp.R, for one level of nesting: an argument
# out of bounds, an empty one, one of a kind `.Internal` refuses, `$`'s NA
M <- list(oob = quote(`if`(x)), empty = as.call(c(list(as.name("&&"), quote(x)), EL)),
          kind = quote(.Internal(x)), na = quote(`$`(x, NA_character_)))
forms <- list()
add <- function(id, e) forms[[id]] <<- e
mk <- function(h, args) as.call(c(list(if (is.character(h)) as.name(h) else h), args))
# every head with 0 to 4 arguments, each position empty in turn; each kind
# at each position of one and two arguments; tags
heads <- function(prefix, h) {
    for (n in 0:4) {
        e <- mk(h, P[seq_len(n)])
        add(paste0(prefix, "/", n), e)
        for (i in seq_len(n)) { m <- e; m[i + 1L] <- EL; add(paste0(prefix, "/", n, "/mis", i), m) }
    }
    for (n in 1:2) for (i in seq_len(n)) for (k in names(K)) {
        a <- P[c(1L, 3L)][seq_len(n)]; a[i] <- list(K[[k]])
        add(paste0(prefix, "/", n, "/", k, i), mk(h, a))
    }
    add(paste0(prefix, "/tag1"), mk(h, list(a = quote(x))))
    add(paste0(prefix, "/tag2"), mk(h, list(quote(x), b = 1)))
    add(paste0(prefix, "/tag2mis"), mk(h, c(list(quote(x)), list(b = quote(expr = )))))
}
for (h in inline) heads(h, h)
# functions with no handler of base's (closures, and builtins and specials
# cmp.R leaves to cmpBuiltin and cmpSpecial), from round 5's review's sweep
for (h in setdiff(c("quote", "missing", "length", "names", "list", "invisible", ".External", "standardGeneric",
                    "UseMethod", "on.exit", "Recall", "eval", "substitute", "expression", "nargs", "environment",
                    "stop", "max", "sum", "rep", "is.na", "as.character", "dim", "attr", "attr<-", "names<-", "%in%",
                    "xor", "isTRUE", "paste", "unlist", "is.function", "is.list", "is.environment", "class",
                    "oldClass", "unclass", "t.default", "...elt", "...length", "...names", "nlevels", "abs", "round",
                    "signif", "as.integer", "tryCatch", "lapply", "do.call", "match.arg", "Negate", "bitwAnd", "c"),
                  inline))
    heads(h, h)
# assignments: each kind and each place of a getter or setter (and of
# another function) as the target, with the value empty or not
places <- unique(c(getters, sub("<-$", "", setters), "names", "attr", "g"))
for (op in c("<-", "<<-", "=")) {
    for (k in names(K)) {
        add(paste0(op, "/target:", k), mk(op, list(K[[k]], 1)))
    }
    for (t in list(quote(g(y)), quote(g(h())), quote(base::names(y)), quote(base:::names(y)), quote(y[[1]][[2]]),
                   quote((y)), quote(-y)))
        add(paste0(op, "/target:", deparse(t)), mk(op, list(t, 1)))
    add(paste0(op, "/value:empty"), mk(op, c(list(quote(y)), EL)))
    for (p in places) {
        for (n in 0:3) {
            pl <- mk(p, c(list(quote(y)), P[c(4L, 2L, 5L)][seq_len(n)]))
            add(paste0(op, "/place:", p, "/", n), mk(op, list(pl, 1)))
            for (i in seq_len(n)) {
                m <- pl; m[i + 2L] <- EL
                add(paste0(op, "/place:", p, "/", n, "/mis", i), mk(op, list(m, 1)))
            }
            for (k in names(K)) if (n >= 1L) {
                m <- pl; m[3L] <- list(K[[k]]); add(paste0(op, "/place:", p, "/", n, "/", k), mk(op, list(m, 1)))
            }
            # the place as a getter inside a setter's place
            add(paste0(op, "/inner:", p, "/", n), mk(op, list(mk("$", list(pl, quote(b))), 1)))
            for (i in seq_len(n)) {
                m <- pl; m[i + 2L] <- EL
                add(paste0(op, "/inner:", p, "/", n, "/mis", i), mk(op, list(mk("$", list(m, quote(b))), 1)))
            }
        }
        add(paste0(op, "/place:", p, "/novar"), mk(op, list(mk(p, list()), 1)))
        add(paste0(op, "/place:", p, "/tag"), mk(op, list(mk(p, list(quote(y), i = 1)), 1)))
    }
    for (ns in c("::", ":::")) for (pk in list(quote(base), "base", 1)) for (nm in list(quote(names), "names", 1))
        add(paste0(op, "/place:", ns, ":", deparse(pk), ":", deparse(nm)),
            mk(op, list(as.call(list(mk(ns, list(pk, nm)), quote(y))), 1)))
}
# .Internal of each kind of argument
for (k in names(K)) add(paste0(".Internal/of:", k), mk(".Internal", list(K[[k]])))
for (e in list(quote(foo(x)), quote(paste0(list("a"), NULL)), quote(switch(1, 2)), quote(atan2(1)),
               quote(paste0(...)), quote(paste0()), quote(.Internal(x)), list(quote(paste0), 1), list())) {
    add(paste0(".Internal/of:", paste(deparse(e), collapse = " ")), mk(".Internal", list(e)))
}
# one level of nesting: each malformed form as an argument of every head,
# and in the places, values and definitions the heads above do not reach
for (m in names(M)) {
    for (h in c(inline, "g")) {
        add(paste0("nest:", m, "/", h, "/1"), mk(h, list(M[[m]])))
        add(paste0("nest:", m, "/", h, "/2"), mk(h, list(quote(x), M[[m]])))
        add(paste0("nest:", m, "/", h, "/21"), mk(h, list(M[[m]], quote(x))))
        add(paste0("nest:", m, "/", h, "/tag"), mk(h, list(quote(x), a = M[[m]])))
    }
    add(paste0("nest:", m, "/default"), mk("function", list(as.pairlist(list(a = M[[m]])), quote(a))))
    for (op in c("<-", "<<-")) {
        add(paste0("nest:", m, "/", op, "/value"), mk(op, list(quote(y), M[[m]])))
        add(paste0("nest:", m, "/", op, "/index"), mk(op, list(mk("[", list(quote(y), M[[m]])), 1)))
        add(paste0("nest:", m, "/", op, "/index2"), mk(op, list(mk("[[", list(mk("[", list(quote(y), M[[m]])), 1)), 1)))
        add(paste0("nest:", m, "/", op, "/fun"), mk(op, list(mk("names", list(quote(y), M[[m]])), 1)))
        add(paste0("nest:", m, "/", op, "/dollar"), mk(op, list(mk("$", list(quote(y), quote(a))), M[[m]])))
    }
}
ids <- names(forms)
cat("forms\t", length(ids), "\n", sep = "")
for (j in seq_along(ids)) {
    if ((j - 1L) %% shard[2L] != shard[1L]) next
    id <- ids[[j]]
    # the form in a branch the calls do not take: its compile is what is
    # swept, not its run
    f <- eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(forms[[id]]) else x + 1L }))
    mark(id)
    v <- tryCatch({ f(1L); f(1L) }, error = function(e) paste("ERROR:", conditionMessage(e)))
    cat(id, "\t", typeof(.Internal(bodyCode(f))), "\t", v, "\n", sep = "")
}
