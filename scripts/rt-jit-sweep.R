# The JIT compile of malformed calls (scripts/rt-jit-sweep.py): every
# handler of cmp.R's inline, getter and setter tables (base's), called
# with each shape of its arguments that code can build, each in a closure
# the JIT compiles. A line per form: its id, typeof(bodyCode(f)) after two
# calls ("bytecode" when the compile kept byte code, "language" when it
# left the code uncompiled), f(1L)'s value, and what f(1000L) gives, which
# runs the form ("V:" or "I:" and the value deparsed, or "ERROR:" and the
# message; "-" for a form that may loop, wait or read). Before each form,
# a "#form<TAB>id" line on stderr, so that what a form prints there (a
# warning, at once: warn = 1) is the form's.
#
# ROBIGO_SWEEP_SHARD=i/n runs every n-th form from the i-th (0-based);
# ROBIGO_JIT_HANDOFF_REPORT, when set, gets a "#form<TAB>id" line before
# each form's compile, so that the hand-offs after it are the form's.
options(keep.source = FALSE, warn = 1)
report <- Sys.getenv("ROBIGO_JIT_HANDOFF_REPORT")
mark <- if (nzchar(report)) function(id) cat("#form\t", id, "\n", sep = "", file = report, append = TRUE) else
    function(id) NULL
shard <- as.integer(strsplit(Sys.getenv("ROBIGO_SWEEP_SHARD", "0/1"), "/", fixed = TRUE)[[1L]])
cns <- asNamespace("compiler")
base_names <- function(tab) {
    n <- ls(tab, all.names = TRUE)
    sort(n[vapply(n, function(x) identical(get(x, envir = tab)$package, "base"), NA)], method = "radix")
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
# kinds at the limits of the names cmp.R makes (as.name's, assign's: 10000
# bytes, translatable), objects that are no call where a handler reads a
# call or a body, and calls with no function (round 6's review's kinds);
# each at the last position of one and of two arguments only
long <- strrep("a", 10001L)
bytes <- local({ s <- "a\xff"; Encoding(s) <- "bytes"; s })
K2 <- list(emptyhead = as.call(EL), emptyhead1 = as.call(c(EL, list(1))), estr = "", str2 = c("a", "b"), long = long,
           bytes = bytes, bad = "\xff", symlong = as.name(strrep("b", 9999L)), symbad = as.name("\xff"),
           calllong = as.call(list(as.name(strrep("b", 9999L)), quote(y))), lst = list(quote(g), 1),
           plist = pairlist(quote(g), 1), expr = expression(g(1)))
# function objects as a body
FO <- list(bi = sum, sp = quote, clo = function(a) a)
# malformed calls that stop cmp.R, for one level of nesting: an argument
# out of bounds, an empty one, one of a kind `.Internal` refuses, `$`'s NA
M <- list(oob = quote(`if`(x)), empty = as.call(c(list(as.name("&&"), quote(x)), EL)),
          kind = quote(.Internal(x)), na = quote(`$`(x, NA_character_)))
forms <- list()
add <- function(id, e) forms[[id]] <<- e
mk <- function(h, args) as.call(c(list(if (is.character(h)) as.name(h) else h), args))
# The cross product of heads, kinds and positions is cut to fit the
# modes shard's budget (scripts/rt-ci.py's BUDGETS), each cut a rotation
# over the heads in their order (`hix`), so that every kind still meets
# every fifth head, at each of its positions in turn, and every head
# meets five kinds:
# - every head with 0 to 4 arguments; each position empty in turn with
#   one or two arguments, one position with three and four (rotating);
# - each kind of K and K2 (25) with the heads hix + k = 0 (mod 5), at one
#   of its positions (K: of one argument, the first or second of two;
#   K2: the last of one or two), rotating;
# - tags: `a = x` and an invalid tag always, `x, b = 1` and `x, b =`
#   alternating; the name as a string.
hix <- 0L
noloop <- character()
KK <- c(K, K2)
heads <- function(prefix, h) {
    hix <<- hix + 1L
    for (n in 0:4) {
        e <- mk(h, P[seq_len(n)])
        add(paste0(prefix, "/", n), e)
        for (i in if (n <= 2L) seq_len(n) else 1L + hix %% n) {
            m <- e; m[i + 1L] <- EL; add(paste0(prefix, "/", n, "/mis", i), m)
        }
    }
    for (ki in seq_along(KK)) {
        if ((hix + ki) %% 5L != 0L) next
        k <- names(KK)[ki]
        # (n, i): the argument count and the kind's position
        at <- if (k %in% names(K)) list(c(1L, 1L), c(2L, 1L), c(2L, 2L)) else list(c(1L, 1L), c(2L, 2L))
        ni <- at[[1L + (hix %/% 5L + ki) %% length(at)]]
        a <- P[c(1L, 3L)][seq_len(ni[1L])]; a[ni[2L]] <- list(KK[[k]])
        add(paste0(prefix, "/", ni[1L], "/", k, ni[2L]), mk(h, a))
    }
    add(paste0(prefix, "/tag1"), mk(h, list(a = quote(x))))
    if (hix %% 2L == 0L) add(paste0(prefix, "/tag2"), mk(h, list(quote(x), b = 1))) else
        add(paste0(prefix, "/tag2mis"), mk(h, c(list(quote(x)), list(b = quote(expr = )))))
    add(paste0(prefix, "/tagbad"), mk(h, structure(list(quote(x)), names = "\xff")))
    # the function's name as a string
    add(paste0(prefix, "/str1"), as.call(c(list(h), P[1L])))
    # (one of its forms also in a closure with no loop, rotating)
    noloop <<- c(noloop, paste0(prefix, "/", c("0", "1", "2", "tag1")[1L + hix %% 4L]))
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
ops <- c("<-", "<<-", "=")
for (op in ops) {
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
            # (each kind of each place under one of the three operators,
            # rotating: a cut, as the heads')
            for (ki in seq_along(K)) if (n >= 1L && (match(op, ops) + match(p, places) + n + ki) %% 3L == 0L) {
                k <- names(K)[ki]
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
# the kinds of round 6's review as a target, a value and an index of a
# place; as a body, `local`'s argument and a `for` variable (also under a
# string head); strings as a call's function
for (k in names(K2)) {
    add(paste0("<-/target:", k), mk("<-", list(K2[[k]], 1)))
    add(paste0("<-/value:", k), mk("<-", list(quote(y), K2[[k]])))
    for (p in c("$", "@", "[", "names")) add(paste0("<-/place:", p, "/idx:", k), mk("<-", list(mk(p, list(quote(y), K2[[k]])), 1)))
    add(paste0("<-/placefun:", k), mk("<-", list(as.call(list(K2[[k]], quote(y))), 1)))
}
for (k in c(names(K), names(K2), names(FO))) {
    v <- c(K, K2, FO)[[k]]
    add(paste0("function/body:", k), mk("function", list(NULL, v)))
    add(paste0("local/body:", k), mk("local", list(v)))
    add(paste0("for/var:", k), mk("for", list(v, 1, 2)))
    add(paste0("for/strvar:", k), as.call(list("for", v, 1, 2)))
}
add("for/strvar:empty", as.call(c(list("for"), EL, list(1, 2))))
SH <- list(estr = "", nastr = NA_character_, long = long, bytes = bytes, bad = "\xff")
for (h in names(SH)) for (n in 0:1) add(paste0("strfun:", h, "/", n), as.call(c(list(SH[[h]]), P[seq_len(n)])))
# .Internal of each kind of argument
for (k in names(K)) add(paste0(".Internal/of:", k), mk(".Internal", list(K[[k]])))
for (e in list(quote(foo(x)), quote(paste0(list("a"), NULL)), quote(switch(1, 2)), quote(atan2(1)),
               quote(paste0(...)), quote(paste0()), quote(.Internal(x)), list(quote(paste0), 1), list())) {
    add(paste0(".Internal/of:", paste(deparse(e), collapse = " ")), mk(".Internal", list(e)))
}
# one level of nesting: a malformed form as an argument of every head (each
# head one of the four forms at one of four positions, rotating: a cut,
# every form meeting every fourth head at each position in turn), and each
# in the places, values and definitions the heads above do not reach
NP <- list(`1` = function(a) list(a), `2` = function(a) list(quote(x), a), `21` = function(a) list(a, quote(x)),
           tag = function(a) list(quote(x), a = a))
nh <- c(inline, "g")
for (hi in seq_along(nh)) {
    m <- names(M)[1L + hi %% 4L]; pos <- names(NP)[1L + (hi %/% 4L) %% 4L]; h <- nh[[hi]]
    add(paste0("nest:", m, "/", h, "/", pos), mk(h, NP[[pos]](M[[m]])))
}
for (m in names(M)) {
    add(paste0("nest:", m, "/default"), mk("function", list(as.pairlist(list(a = M[[m]])), quote(a))))
    for (op in c("<-", "<<-")) {
        add(paste0("nest:", m, "/", op, "/value"), mk(op, list(quote(y), M[[m]])))
        add(paste0("nest:", m, "/", op, "/index"), mk(op, list(mk("[", list(quote(y), M[[m]])), 1)))
        add(paste0("nest:", m, "/", op, "/index2"), mk(op, list(mk("[[", list(mk("[", list(quote(y), M[[m]])), 1)), 1)))
        add(paste0("nest:", m, "/", op, "/fun"), mk(op, list(mk("names", list(quote(y), M[[m]])), 1)))
        add(paste0("nest:", m, "/", op, "/dollar"), mk(op, list(mk("$", list(quote(y), quote(a))), M[[m]])))
    }
}
# one form of each head (heads()'s choice) also in a closure with no loop
# (compiled at its second call, its code with no loop's)
for (id in noloop) add(paste0("noloop:", id), forms[[id]])
ids <- names(forms)
# the forms f(1000L) does not run: those that may loop, wait or read, or
# whose value is a time, whether the form's head or a nested form's call
# (nest:m/repeat/1 is repeat around a malformed call that need not stop it)
skip <- "^(noloop:|nest:[^/]*/)?(repeat|while|Recall|browser|source|require|tryCatch|eval|evalq|with|gc.time|proc.time|Sys.time|gc)(/|$)"
# a value as printable ASCII on one line, at most 300 bytes (a message
# may quote an invalid name's bytes)
ascii <- function(r) {
    r <- charToRaw(as.character(r)[1L])
    rawToChar(replace(r, r < as.raw(32L) | r > as.raw(126L), as.raw(63L))[seq_len(min(length(r), 300L))])
}
cat("forms\t", length(ids), "\n", sep = "")
for (j in seq_along(ids)) {
    if ((j - 1L) %% shard[2L] != shard[1L]) next
    id <- ids[[j]]
    # the form in a branch the first calls do not take: its compile is
    # what they sweep
    f <- if (startsWith(id, "noloop:")) eval(bquote(function(x) if (x > 100L) .(forms[[id]]) else x + 1L)) else
        eval(bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(forms[[id]]) else x + 1L }))
    mark(id)
    cat("#form\t", id, "\n", sep = "", file = stderr())
    v <- ascii(tryCatch({ f(1L); f(1L) }, error = function(e) paste("ERROR:", conditionMessage(e))))
    r <- "-"
    if (!grepl(skip, id)) {
        r <- ascii(tryCatch({
            w <- withVisible(f(1000L))
            paste0(if (w$visible) "V:" else "I:", paste(deparse(w$value, nlines = 2L), collapse = " "))
        }, error = function(e) paste("ERROR:", conditionMessage(e))))
    }
    cat(id, "\t", typeof(.Internal(bodyCode(f))), "\t", v, "\t", r, "\n", sep = "")
}
