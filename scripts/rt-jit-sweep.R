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
# each form's compile, so that the hand-offs after it are the form's, and
# a "#form<TAB>id<TAB>run" line before f(1000L), whose compiles (a top:
# form's loop, a nested function's) are not f's.
options(keep.source = FALSE, warn = 1)
report <- Sys.getenv("ROBIGO_JIT_HANDOFF_REPORT")
mark <- if (nzchar(report)) function(...) cat(paste(c("#form", ...), collapse = "\t"), "\n", sep = "", file = report, append = TRUE) else
    function(...) NULL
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
# the forms by id in an environment, in the order added (a list's `[[<-`
# by name looks the name up: making the sweep's forms took seconds); a
# NULL form or an id added twice is the sweep's mistake
FE <- new.env(hash = TRUE, size = 16384L)
FID <- character(16384L); nf <- 0L
add <- function(id, e) {
    if (is.null(e) || exists(id, envir = FE, inherits = FALSE)) stop("a NULL form, or an id added twice: ", id)
    assign(id, e, envir = FE)
    nf <<- nf + 1L; FID[[nf]] <<- id
}
mk <- function(h, args) as.call(c(list(if (is.character(h)) as.name(h) else h), args))
# robigo-rt's handler of each head (crates/robigo-rt/src/compile/shape.rs,
# Handler::of; scripts/test-rt-ci.py checks that the two agree), one per
# line; a head of none is Default's
HANDLERS <- list(
    Function = c("function"),
    Brace = c("{"),
    If = c("if"),
    AndOr = c("&&", "||"),
    Assign = c("<-", "=", "<<-"),
    Jump = c("break", "next"),
    Repeat = c("repeat"),
    While = c("while"),
    For = c("for"),
    Prim = c("+", "-", "*", "/", "^", "exp", "sqrt", "==", "!=", "<", "<=", ">=", ">", "&", "|", "!", ":", "seq_along", "seq_len"),
    Prim = c("floor", "ceiling", "sign", "expm1", "log1p", "cos", "sin", "tan", "acos", "asin", "atan", "cosh", "sinh", "tanh", "acosh", "asinh", "atanh", "lgamma", "gamma", "digamma", "trigamma", "cospi", "sinpi", "tanpi"),
    Log = c("log"),
    Paren = c("("),
    DotInternal = c(".Internal"),
    Dollar = c("$"),
    Local = c("local"),
    Return = c("return"),
    Is = c("is.character", "is.complex", "is.double", "is.integer", "is.logical", "is.name", "is.null", "is.object", "is.symbol"),
    SimpleInternal = c("atan2", "besselY", "beta", "choose", "drop", "inherits", "is.vector", "lbeta", "lchoose", "nchar", "polyroot", "typeof", "vector", "which.max", "which.min", "is.loaded", "identical", "match", "rep.int", "rep_len"),
    Switch = c("switch"),
    DotCall = c(".Call"),
    MultiColon = c("::", ":::"),
    CallSymFun = c("with", "require"),
    Subset = c("[", "[["),
    Builtin = c("%%", "%/%")
)
handler_of <- function(h) {
    for (i in seq_along(HANDLERS)) if (h %in% HANDLERS[[i]]) return(names(HANDLERS)[i])
    "Default"
}
# functions with no handler of base's (closures, and builtins and specials
# cmp.R leaves to cmpBuiltin and cmpSpecial), from round 5's review's sweep
extra <- setdiff(c("quote", "missing", "length", "names", "list", "invisible", ".External", "standardGeneric",
                   "UseMethod", "on.exit", "Recall", "eval", "substitute", "expression", "nargs", "environment",
                   "stop", "max", "sum", "rep", "is.na", "as.character", "dim", "attr", "attr<-", "names<-", "%in%",
                   "xor", "isTRUE", "paste", "unlist", "is.function", "is.list", "is.environment", "class",
                   "oldClass", "unclass", "t.default", "...elt", "...length", "...names", "nlevels", "abs", "round",
                   "signif", "as.integer", "tryCatch", "lapply", "do.call", "match.arg", "Negate", "bitwAnd", "c"),
                 inline)
all_heads <- c(inline, extra)
# each head's handler, and its place among its handler's heads (0-based)
hclass <- vapply(all_heads, handler_of, "")
hsize <- table(hclass)
# (base's ave(), without stats)
pos_in <- function(cls) {
    r <- integer(length(cls))
    for (u in unique(cls)) r[cls == u] <- seq_len(sum(cls == u)) - 1L
    r
}
hpos <- pos_in(hclass)
names(hpos) <- all_heads
# The handlers' arity: the most arguments one reads (`e[[k]]` in its
# code, k - 1; 3 in R 4.6.2: for's, function's, if's), so that a handler
# reading another argument adds its position.
handler_reads <- function(x) {
    if (is.function(x)) return(handler_reads(body(x)))
    if (!is.call(x)) return(integer())
    r <- if (identical(x[[1L]], as.name("[[")) && length(x) == 3L && identical(x[[2L]], as.name("e")) &&
             is.numeric(x[[3L]])) as.integer(x[[3L]]) - 1L
    c(r, unlist(lapply(as.list(x)[-1L], handler_reads)))
}
ARITY <- max(unlist(lapply(c("inlineHandlers", "getterInlineHandlers", "setterInlineHandlers"), function(tab) {
    t <- cns[[tab]]
    lapply(base_names(t), function(h) handler_reads(get(h, envir = t)$handler))
})))
# The kinds (K and K2, 25) at their positions (K: each of 1 to ARITY
# arguments; K2: the last of 1 to ARITY): 111 (kind, arity, position)
# triples at ARITY 3.
KK <- c(K, K2)
TRIPLES <- do.call(rbind, lapply(seq_along(KK), function(ki) {
    at <- do.call(rbind, lapply(seq_len(ARITY), function(n) cbind(n, if (names(KK)[ki] %in% names(K)) seq_len(n) else n)))
    cbind(ki, at)
}))
# (handler, triple) pairs met, and (handler, shape, jump), (handler, loop)
# of the loop forms below: each must be met once at least (checked after)
met <- new.env()
meet <- function(...) assign(paste(..., sep = "\r"), TRUE, envir = met)
# The cross product of heads, kinds and positions is cut to fit the
# modes shard's budget (scripts/rt-ci.py's BUDGETS), each cut a rotation
# over the heads in their order (`hix`) or over a handler's heads (c of
# h), so that every triple meets every handler:
# - every head with 0 to 4 arguments; each position empty in turn with
#   one or two arguments, one position with three and four (rotating);
# - a head alone in its handler meets every triple; another the triples
#   t = c (mod h) and two more, (2 hix + 0..1) mod the count (rotating);
# - tags: `a = x` and an invalid tag always, `x, b = 1` and `x, b =`
#   alternating; the name as a string.
hix <- 0L
noloop <- character()
heads <- function(prefix, h) {
    hix <<- hix + 1L
    for (n in 0:4) {
        e <- mk(h, P[seq_len(n)])
        add(paste0(prefix, "/", n), e)
        for (i in if (n <= 2L) seq_len(n) else 1L + hix %% n) {
            m <- e; m[i + 1L] <- EL; add(paste0(prefix, "/", n, "/mis", i), m)
        }
    }
    cl <- hclass[[h]]; size <- hsize[[cl]]; ci <- hpos[[h]]
    t <- seq_len(nrow(TRIPLES)) - 1L
    sel <- if (size == 1L) t else sort(union(t[t %% size == ci], (2L * hix + 0:1) %% nrow(TRIPLES)))
    for (j in sel + 1L) {
        k <- names(KK)[TRIPLES[j, 1L]]; ni <- TRIPLES[j, 2:3]
        a <- rep_len(P[c(1L, 3L, 5L)], ni[1L]); a[ni[2L]] <- list(KK[[k]])
        add(paste0(prefix, "/", ni[1L], "/", k, ni[2L]), mk(h, a))
        meet("kind", cl, j)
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
for (h in all_heads) heads(h, h)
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
# break and next as an argument of every head's call, in the loop that
# runs them (for, repeat, while, and a for inside another): cmp.R
# compiles a GOTO where its context lets the jump leave the loop
# (gotoOK), else a call of break (round 7's review's bsweep2). The
# (shape, jump) pairs, 42, are cut as the kinds are: a head alone in its
# handler meets them all, another the pairs p = c (mod h), so that each
# handler meets each pair once; the loop rotates. Each loop form also
# runs evaluated in the global environment ("top:"), where GNU R compiles
# the loop alone (do_for's R_compileAndExecute) and a `return` cmp.R
# compiles as RETURN ends the loop's code (round 8's review's csweep).
# guard, guard2: a guarded call (sqrt's) with the jump as its operand, the
# operand of the head's call (`!sqrt(break)`, `sqrt(break) + 1`).
.xid <- function(v) v
shapes <- function(B, BA) list(
    a1 = list(B), a2 = list(B, 2), b2 = list(2, B), xb = list(quote(x), B), bx = list(B, quote(x)),
    tag = list(a = B), b3 = list(2, 3, B), paren = list(call("(", B)), brace = list(call("{", 1, B)),
    ifb = list(call("if", quote(x > 0L), B)), arg1 = list(BA), arg2 = list(2, BA), argb = list(BA, 2),
    argparen = list(call("(", BA)), argif = list(call("if", quote(x > 0L), BA)),
    neg = list(call("-", B)), sum2 = list(call("+", 1, B)), idx = list(call("[", quote(x), B)),
    prom = list(call(".xid", B)), guard = list(call("sqrt", B)), guard2 = list(call("sqrt", B), 1))
NSHAPES <- length(shapes(NULL, NULL))
in_loop <- function(lp, F) switch(lp,
    `for` = bquote({ n <- 0L; for (i in 1:4) { n <- n + 1L; if (i == 2L) .(F); n <- n + 10L }; n }),
    `repeat` = bquote({ n <- 0L; repeat { n <- n + 1L; if (n > 40L) return("runaway"); if (n == 2L) .(F); n <- n + 10L }; n }),
    `while` = bquote({ n <- 0L; while (n < 40L) { n <- n + 1L; if (n == 2L) .(F); n <- n + 10L }; n }),
    inner = bquote({ n <- 0L; for (j in 1:2) { for (i in 1:4) { n <- n + 1L; if (i == 2L) .(F); n <- n + 10L }; n <- n + 100L }; n }))
top <- character()
lheads <- setdiff(c(all_heads, "identity", ".xid", "evalq", "suppressWarnings", "try", "force", "print"),
                  c("repeat", "while", "Recall", "browser", "source", "require", "gc", "q", "quit", "readline",
                    "Sys.sleep", "function"))
lclass <- vapply(lheads, handler_of, "")
lsize <- table(lclass)
lpos <- pos_in(lclass)
LOOPS <- c("for", "repeat", "while", "inner")
for (hi in seq_along(lheads)) {
    h <- lheads[[hi]]; cl <- lclass[[hi]]; size <- lsize[[cl]]; ci <- lpos[[hi]]
    for (b in c("break", "next")) {
        B <- as.call(list(as.name(b))); BA <- as.call(list(as.name(b), 1))
        SHAPES <- shapes(B, BA)
        for (si in seq_along(SHAPES)) {
            p <- 2L * (si - 1L) + (b == "next")
            if (size != 1L && p %% size != ci) next
            lp <- LOOPS[[1L + (hi + p %/% 2L + (b == "next")) %% 4L]]
            F <- as.call(c(list(as.name(h)), SHAPES[[si]]))
            id <- paste0("loop:", h, "/", b, "/", names(SHAPES)[si], "/", lp)
            add(id, in_loop(lp, F))
            top <- c(top, id)
            meet("shape", cl, si, b)
            meet("loop", cl, lp, b)
        }
    }
}
# every handler met every triple, and in the loops every (shape, jump) and
# every (loop, jump)
local({
    want <- c(unlist(lapply(names(hsize), function(cl) paste("kind", cl, seq_len(nrow(TRIPLES)), sep = "\r"))),
              unlist(lapply(names(lsize), function(cl) c(
                  outer(paste("shape", cl, seq_len(NSHAPES), sep = "\r"), c("break", "next"), paste, sep = "\r"),
                  outer(paste("loop", cl, LOOPS, sep = "\r"), c("break", "next"), paste, sep = "\r")))))
    miss <- c(setdiff(want, ls(met, all.names = TRUE)), setdiff(unlist(HANDLERS), all_heads))
    if (length(miss)) stop("the sweep's cut misses ", length(miss), ": ", paste(gsub("\r", " ", miss[1:min(5L, length(miss))], fixed = TRUE), collapse = "; "))
})
# one form of each head (heads()'s choice) also in a closure with no loop
# (compiled at its second call, its code with no loop's)
for (id in noloop) add(paste0("noloop:", id), FE[[id]])
# `return` reached in each loop, the loop's value then changed: cmp.R's
# RETURN (no context: ends a closure's body, or the loop's code at top
# level) or RETURNJMP (in a promise, or a loop with a context), in a
# closure and evaluated in the global environment, where the two differ
# (round 8's review's finding 1)
RP <- list(stmt = quote(return(n)), inv = quote(return(invisible(n))), none = quote(return()),
           brace = quote({ return(n) }), paren = quote((return(n))), ifr = quote(if (x > 0L) return(n) else 1),
           neg = quote(-return(n)), guard = quote(sqrt(return(n))), prom = quote(.xid(return(n))),
           sw = quote(switch("a", a = return(n))), brk = quote(if (x > 0L) return(n) else .xid(break)))
for (lp in LOOPS) for (r in names(RP)) {
    id <- paste0("ret:", r, "/", lp)
    add(id, bquote({ .(in_loop(lp, RP[[r]])); n + 1000L }))
    top <- c(top, id)
}
# `return(for ...)`'s visibility, the last operation's in the body (the
# fixture compile-route-loop-visible-body's)
VF <- list(b1 = quote(return(for (i in 1:3) { invisible(7); if (i == 2) break })),
           b2 = quote(return(for (i in 1:3) { invisible(7); x; break })),
           a2 = quote(return(for (i in 1:2) z <- invisible(7))),
           o2 = quote(return(for (i in 1:2) { invisible(7); i + 1 })))
for (v in names(VF)) add(paste0("vis:", v), VF[[v]])
# jumps two operators deep (round 9's review's rsweep): each jump (break,
# next, return; bare, conditional, in `&&` and `||`, in a switch's arm and
# fall, in an inner loop) under an outer operation of the 39 and an inner
# of the 15, in a loop, where the translation's stacks meet at the jump's
# label. The 56,160 forms (jump x outer x inner x loop) are cut to one
# per (jump, outer), the inner and the loop rotating, so that every
# (jump, outer), (jump, inner), (outer, inner), (jump, loop) and (outer,
# loop) pair is met (checked after); `x[[x[[return(i)]]]]` (the fixture
# compile-route-index-dispatch-return's) is one more. But (ret, subi):
# `y[[w(return(i))]] <- 1` is follow-up f13, cmp.R's complex assignment
# whose setter is dead code after the RETURN, which the translation does
# not take yet (the JIT's compile by cmp.R stops on it, and the witness
# says untranslated); it joins the cut when f13 is done, with the places'
# pairs below that f13 holds out (a getter's end dead too:
# `y[[return(i)]][[1L]] <- 9L`, which the translation refuses at
# ENDASSIGN rather than plan the assignment without its getter and setter).
# The msweep cut's `ret` forms below have those refusals where V2 hands the
# compile off; here V2 keeps it.
JA <- alist(
    brk = break, nxt = next, ifb = if (i == 2L) break, ifn = if (i == 2L) next, ifbe = if (i == 2L) break else 4,
    ifne = if (i != 2L) 4 else next, brb = { if (i == 2L) break; 4 }, andb = i == 2L && break, orn = i != 2L || next,
    andb2 = (i == 2L && break) && TRUE, swb = switch(i, 4, break, 9), swn = switch(i, 4, next, 9),
    swfall = switch(c("a", "b", "c")[i], a = , b = break, 9), swdflt = switch("z", a = 4, if (i == 2L) next else 9),
    swnone = switch(i + 5L, 4, break), ret = return(i), ifr = if (i == 2L) return(-i),
    ifbn = if (i == 2L) break else if (i == 3L) next else 4, sqb = sqrt(if (i == 2L) break else 4),
    sqsq = sqrt(sqrt(if (i == 3L) next else 16)), inner = { for (k in 1:2) if (k == 2L) break; 4 },
    innern = { for (k in 1:3) { if (k == 2L) next; m <- m + k }; 4 },
    whileb = { while (TRUE) break; if (i == 2L) break; 4 }, chain = i == 1L || (i == 2L && break) || i == 3L)
JW <- list(
    sqrt = function(X) bquote(sqrt(.(X))), not = function(X) bquote(!.(X)), neg = function(X) bquote(-.(X)),
    exp = function(X) bquote(exp(.(X))), add1 = function(X) bquote(.(X) + 1), add2 = function(X) bquote(1 + .(X)),
    addn = function(X) bquote(n + .(X)), colon = function(X) bquote(.(X):3), c1 = function(X) bquote(c(.(X))),
    c2 = function(X) bquote(c(1, .(X))), c3 = function(X) bquote(c(n, .(X), 2)), isnull = function(X) bquote(is.null(.(X))),
    and1 = function(X) bquote(.(X) && TRUE), and2 = function(X) bquote(TRUE && .(X)), or1 = function(X) bquote(.(X) || FALSE),
    or2 = function(X) bquote(FALSE || .(X)), ifc = function(X) bquote(if (.(X)) 1 else 2),
    ift = function(X) bquote(if (n > 0L) .(X) else 2), ife = function(X) bquote(if (n < 0L) 2 else .(X)),
    paren = function(X) bquote((.(X))), brace = function(X) bquote({ 1; .(X) }), idx = function(X) bquote(x[[.(X)]]),
    idx1 = function(X) bquote(x[.(X)]), log1 = function(X) bquote(log(.(X), 2)), log2 = function(X) bquote(log(2, .(X))),
    max = function(X) bquote(max(.(X), 1)), sum3 = function(X) bquote(sum(1, .(X), 2)), sw = function(X) bquote(switch(.(X), 1, 2)),
    swarm = function(X) bquote(switch(2L, 1, .(X))), swfall = function(X) bquote(switch("a", a = , b = .(X), 3)),
    asg = function(X) bquote(z <- .(X)), lt = function(X) bquote(.(X) < 1), seqlen = function(X) bquote(seq_len(.(X))),
    abs = function(X) bquote(abs(.(X))), subv = function(X) bquote(y[[1L]] <- .(X)), subi = function(X) bquote(y[[.(X)]] <- 1),
    prom = function(X) bquote(.xid(.(X))), ret = function(X) bquote(return(.(X))), mul = function(X) bquote(.(X) * .(X)))
JIN <- c("sqrt", "not", "neg", "add1", "add2", "c2", "and2", "or1", "ifc", "paren", "idx", "log2", "sum3", "swarm", "mul")
JL <- list(
    `for` = function(P) bquote({ n <- 0L; m <- 0L; x <- 1:3; y <- list(1, 2); for (i in 1:4) { n <- n + 1L; .(P); n <- n + 10L }; n }),
    `repeat` = function(P) bquote({ n <- 0L; m <- 0L; x <- 1:3; i <- 0L; y <- list(1, 2)
        repeat { i <- i + 1L; if (i > 4L) break; n <- n + 1L; .(P); n <- n + 10L }; n }),
    nest = function(P) bquote({ n <- 0L; m <- 0L; x <- 1:3; y <- list(1, 2)
        for (j in 1:2) { for (i in 1:4) { n <- n + 1L; .(P); n <- n + 10L }; n <- n + 100L }; n }),
    arg = function(P) bquote({ n <- 0L; m <- 0L; x <- 1:3; y <- list(1, 2); for (i in 1:4) n <- n + sum(1L, .(P) > -99); n }))
for (ai in seq_along(JA)) for (wi in seq_along(JW)) {
    w2 <- JIN[[1L + (ai + wi) %% length(JIN)]]; lp <- names(JL)[[1L + (ai + wi) %% length(JL)]]
    a <- names(JA)[[ai]]; w1 <- names(JW)[[wi]]
    if (a == "ret" && w1 == "subi") next
    add(paste("jump:", a, w1, w2, lp, sep = "/"), JL[[lp]](JW[[wi]](JW[[w2]](JA[[ai]]))))
    meet("jump", "aw", a, w1); meet("jump", "ai", a, w2); meet("jump", "wi", w1, w2); meet("jump", "al", a, lp)
    meet("jump", "wl", w1, lp)
}
add("jump:/ret/idx/idx/for", JL$`for`(quote(x[[x[[return(i)]]]])))
# each jump in the index of a complex assignment's place (round 10's
# review's ssweep): of the inner place of two (`y[[X]][[1L]] <- 9L`, its
# getter's and its setter's index), of the outer (`y[[1L]][[X]]`), a
# replacement function's place, and a matrix's first index, alone or in
# the inner subset of another's (`mm[mm[X, 1L], 2L]`), so a switch is an
# index another follows (`m[switch(…), j] <- v`). One form per (jump,
# place), the loop rotating. But `return` itself in a getter's or a
# setter's index makes its end instruction dead code: follow-up f13, which
# the translation refuses (untranslated), so those pairs (JPF13) wait for
# it; in an inner plain subset (mxx) the end is reached by its dispatch's
# jump, and the form is in.
JP <- list(
    vv = function(X) bquote({ y[[.(X)]][[1L]] <- 9L; sum(unlist(y)) }),
    vs = function(X) bquote({ y[.(X)][[1L]] <- 9L; sum(unlist(y)) }),
    nm = function(X) bquote({ names(y[[.(X)]])[1L] <- "z"; length(unlist(lapply(y, names))) }),
    at = function(X) bquote({ attr(y[[.(X)]], "u") <- 2; length(unlist(lapply(y, attributes))) }),
    d2 = function(X) bquote({ y[[1L]][[.(X)]] <- 9L; sum(unlist(y)) }),
    mx = function(X) bquote({ mm <- matrix(0, 2L, 2L); mm[.(X), 1L] <- 9; sum(mm) }),
    mxx = function(X) bquote({ mm <- matrix(1:4, 2L); mm[mm[.(X), 1L], 2L] <- 9L; sum(mm) }))
JPF13 <- c("vv", "vs", "nm", "at", "d2", "mx")
# (f13's: the jump is `return` itself and an index of one of the place's
# `[` or `[[` calls, the target's chain from the variable out)
f13 <- function(A, P) {
    for (e in as.list(P(A))[-1L]) if (is.call(e) && identical(e[[1L]], quote(`<-`))) {
        p <- e[[2L]]
        while (is.call(p)) {
            if (as.character(p[[1L]]) %in% c("[", "[[") && any(vapply(as.list(p)[-(1:2)], identical, NA, quote(return(i)))))
                return(TRUE)
            p <- p[[2L]]
        }
    }
    FALSE
}
held <- character()
for (ai in seq_along(JA)) for (qi in seq_along(JP)) {
    lp <- names(JL)[[1L + (ai + qi) %% length(JL)]]
    a <- names(JA)[[ai]]; pl <- names(JP)[[qi]]
    if (f13(JA[[ai]], JP[[qi]])) {
        held <- c(held, paste(a, pl))
        next
    }
    add(paste("place:", a, pl, lp, sep = "/"), JL[[lp]](JP[[qi]](JA[[ai]])))
    meet("jump", "ap", a, pl); meet("jump", "pl", pl, lp)
}
# a switch with no jump as an index another follows: `[`, `[[`, three
# indices, a character switch
MS <- list(sw1 = quote(mm[switch(i, 2L, 1L, 1L, 2L), 1L] <- 9), sw2 = quote(mm[[switch(i, 2L, 1L, 1L, 2L), 1L]] <- 9),
           sw3 = quote(ma[switch(i, 2L, 1L, 1L, 2L), 1L, 2L] <- 9),
           swc = quote(mm[switch(c("a", "b", "c", "d")[i], a = 2L, b = 1L, 2L), 1L] <- 9))
for (v in names(MS))
    add(paste0("place:/", v, "/for"), JL$`for`(bquote({ mm <- matrix(0, 2L, 2L); ma <- array(0, c(2L, 2L, 2L)); .(MS[[v]])
        n <- n + sum(mm) + sum(ma) })))
# a value that reaches the end of an index by a jump (round 11's review's
# msweep): `&&` and `||`, `if`, `switch`, a guarded inline call, an inner
# subset, an inner loop, with a `return` making the path that falls in
# dead (MX, 37 atoms), as a first, middle or last index of subsets and
# subassignments, getters and setters, plain and classed objects (MP, 32
# places), in a loop, a loop whose compile is handed off (`.xid(1, 2)`:
# cmp.R's check-call note), a promise, a nested function, a repeat, and a
# loop at top level (MW, 6 wrappers). The 7,104 forms are cut to one per
# (place, atom), the wrapper rotating, so that every (place, atom) and
# (atom, wrapper) pair is met (checked after, with the atom `return`
# itself, below, and the pairs it holds out). GNU R's value of each run
# is recorded (tests/rt/jit-sweep-gnu.txt's run lines): always's must be
# GNU R's (auto's is always's), so a silent wrong value is a problem here
# even where the compile is handed off and the witness watches nothing.
`[.msw` <- function(x, i, j, ...) { .mc <<- .mc + 1; unclass(x)[i, j] }
`[<-.msw` <- function(x, i, j, ..., value) { .mc <<- .mc + 100; y <- unclass(x); y[i, j] <- value; structure(y, class = "msw") }
.mc <- 0
MX <- alist(
    p = i %% 2L + 1L, andr = (i > 1L) && return(-i), orr = (i < 2L) || return(-i), andb = { (i > 1L) && return(-i) },
    and3 = (i > 0L) && (i > 1L) && return(-i), andn = (i > 1L) && (i > 2L || return(-i)),
    dbl = ((i > 1L) && return(-i)) || return(-7L), tern = (if (i > 1L) return(-i) else TRUE) && return(-8L),
    sq = sqrt(return(-i)), sqif = sqrt(if (i > 1L) return(-i) else 1), cr = c(return(-i)), lenr = length(return(-i)),
    maxr = max(1L, return(-i)), ifr1 = if (i > 1L) return(-i) else 1L, ifr2 = if (i < 2L) 1L else return(-i),
    ifand = if (i > 2L) return(-9L) else ((i > 1L) && return(-i)), ifand2 = if (i < 2L) 1L else ((i > 2L) && return(-i)),
    ifno = if (i > 1L) return(-i), ifsq = if (i > 1L) sqrt(return(-i)) else 1L,
    swr = switch(i, 1L, return(-i), 2L), swand = switch(i, 2L, (i > 5L) || return(-i), 1L),
    swsq = switch(i, 2L, sqrt(return(-i)), 1L), andsw = (i > 1L) && switch(i, 1L, return(-i)),
    sub = mm[return(-i), 1L], sub2 = mm[(i > 1L) && return(-i), 1L], subl = O[[(i > 1L) && return(-i)]],
    rep = { repeat break; 1L }, rep2 = repeat break, rep3 = { repeat { if (i > 1L) return(-i); break }; 1L },
    forb = { for (j in 1:2) break; 1L }, whl = { while (TRUE) break; 2L }, andnx = (i > 1L) && next,
    plus = 1L + ((i > 1L) && return(-i)), neg = !((i > 1L) && return(-i)), call = .xid(return(-i)),
    andq = (i > 1L) && sqrt(return(-i)), orif = (i > 2L) || if (i > 1L) return(-i) else TRUE)
MP <- list(
    m1 = function(X, Y) bquote(mm[.(X), 1L] <- 9L), m2 = function(X, Y) bquote(mm[1L, .(X)] <- 9L),
    m11 = function(X, Y) bquote(mm[.(X), .(Y)] <- 9L), a1 = function(X, Y) bquote(a3[.(X), 1L, 1L] <- 9L),
    a2 = function(X, Y) bquote(a3[1L, .(X), 1L] <- 9L), a3 = function(X, Y) bquote(a3[1L, 1L, .(X)] <- 9L),
    a12 = function(X, Y) bquote(a3[.(X), .(Y), 1L] <- 9L), mm1 = function(X, Y) bquote(mm[[.(X), 1L]] <- 9L),
    mm2 = function(X, Y) bquote(mm[[1L, .(X)]] <- 9L), v = function(X, Y) bquote(O[[.(X)]] <- 9L),
    v1 = function(X, Y) bquote(O[.(X)] <- 9L), g1 = function(X, Y) bquote(LM[[1L]][.(X), 1L] <- 9L),
    g2 = function(X, Y) bquote(LM[[.(X)]][1L, 1L] <- 9L), g3 = function(X, Y) bquote(LM[[1L]][1L, .(X)] <- 9L),
    gg = function(X, Y) bquote(mm[.(X), 1L][1L] <- 9L), gg2 = function(X, Y) bquote(mm[1L, .(X)][1L] <- 9L),
    gg3 = function(X, Y) bquote(a3[.(X), 1L, 1L][1L] <- 9L), nm = function(X, Y) bquote(names(O)[.(X)] <- "z"),
    e1 = function(X, Y) bquote(mm[.(X), ] <- 9L), e2 = function(X, Y) bquote(mm[, .(X)] <- 9L),
    in1 = function(X, Y) bquote(mm[mm[.(X), 1L], 2L] <- 9L), in2 = function(X, Y) bquote(mm[1L, mm[.(X), 1L]] <- 9L),
    in3 = function(X, Y) bquote(mm[mm[1L, .(X)], 2L] <- 9L), r1 = function(X, Y) bquote(r <- mm[.(X), 1L]),
    r2 = function(X, Y) bquote(r <- mm[1L, .(X)]), r3 = function(X, Y) bquote(r <- a3[1L, .(X), 1L]),
    c1 = function(X, Y) bquote(cm[.(X), 1L] <- 9L), c2 = function(X, Y) bquote(cm[1L, .(X)] <- 9L),
    c3 = function(X, Y) bquote(r <- cm[.(X), 1L]), c4 = function(X, Y) bquote(cm[.(X), 1L][1L] <- 9L),
    sup = function(X, Y) bquote(.msm[.(X), 1L] <<- 9L), val = function(X, Y) bquote(mm[1L, 1L] <- .(X)))
# (a form's start and its value are calls to these, evaluated where the
# form runs: inline, they were most of each form's compile, which no
# (place, atom) pair needs; the globals, `<<-`'s target included, set at
# the start: what a form left there is no later one's, in any shard)
.mi <- function(e) {
    .mc <<- 0; .msm <<- matrix(1:6, 2L)
    list2env(list(n = 0L, r = NULL, O = list(a = c(1L, 2L, 3L), b = 2L, c = 3L), mm = matrix(1:6, 2L),
                  a3 = array(1:8, c(2L, 2L, 2L)), LM = list(matrix(1:4, 2L), 2L),
                  cm = structure(matrix(1:6, 2L), class = "msw")), e)
    invisible()
}
.mr <- function(e) evalq(paste(c(n, .mc, length(r), r, unlist(O), names(O), mm, a3, unlist(LM), unclass(cm), .msm),
                               collapse = " "), e)
MI <- quote(.mi(environment()))
MR <- quote(.mr(environment()))
MW <- list(
    `for` = function(P) bquote({ .(MI); for (i in 1:3) { n <- n + 1L; .(P); n <- n + 10L }; .(MR) }),
    ho = function(P) bquote({ .(MI); if (n > 99L) .xid(1, 2); for (i in 1:3) { n <- n + 1L; .(P); n <- n + 10L }; .(MR) }),
    prom = function(P) bquote({ .(MI); .xid(for (i in 1:3) { n <- n + 1L; .(P); n <- n + 10L }); .(MR) }),
    fn = function(P) bquote({ .(MI); h <- function(i) { n <- n + 1L; .(P); .(MR) }; paste(h(1L), h(2L), h(3L)) }),
    rpt = function(P) bquote({ .(MI); i <- 0L; repeat { i <- i + 1L; if (i > 3L) break; n <- n + 1L; .(P); n <- n + 10L }
        .(MR) }),
    top = function(P) bquote({ .(MI); for (i in 1:3) { n <- n + 1L; .(P); n <- n + 10L }; .(MR) }))
for (mi in seq_along(MP)) for (xi in seq_along(MX)) {
    w <- names(MW)[[1L + (mi + xi) %% length(MW)]]
    p <- names(MP)[[mi]]; x <- names(MX)[[xi]]
    # (the second index: another atom, as msweep's)
    y <- MX[[1L + (xi + mi) %% length(MX)]]
    add(paste0(if (w == "top") "top:", "m:", p, "/", x, "/", w), MW[[w]](MP[[mi]](MX[[xi]], y)))
    meet("msw", "px", p, x); meet("msw", "xw", x, w)
}
# `return` itself as the index (follow-up f13's pairs, which the jump cut
# holds out): where it is a getter's or a setter's, their end instruction
# is dead code, and the translation refuses the assignment at ENDASSIGN
# rather than plan it without them (rt-jit-sweep.py's KNOWN_RUNS, loudly;
# a plan made anyway is a wrong value, silently). Its forms are those whose
# compile V2 hands off, in a closure (ho) and at top level, the wrapper
# rotating: in the other four V2 keeps the compile, and the witness says
# untranslated (MWF13 holds those pairs out, each named)
MWF13 <- c("for", "prom", "fn", "rpt")
for (mi in seq_along(MP)) {
    w <- c("ho", "top")[[1L + mi %% 2L]]
    p <- names(MP)[[mi]]
    add(paste0(if (w == "top") "top:", "m:", p, "/ret/", w),
        MW[[w]](MP[[mi]](quote(return(-i)), MX[[1L + mi %% length(MX)]])))
    meet("msw", "px", p, "ret"); meet("msw", "xw", "ret", w)
}
local({
    pairs <- function(tag, u, v) paste("msw", tag, outer(u, v, paste, sep = "\r"), sep = "\r")
    atoms <- c(names(MX), "ret")
    out <- paste("msw\rxw\rret", MWF13, sep = "\r")
    want <- c(pairs("px", names(MP), atoms), pairs("xw", atoms, names(MW)))
    have <- ls(met, all.names = TRUE)
    miss <- setdiff(setdiff(want, out), have)
    if (length(miss)) stop("the msweep cut misses ", length(miss), ": ", paste(gsub("\r", " ", miss[1:min(5L, length(miss))], fixed = TRUE), collapse = "; "))
    if (length(intersect(out, have)) || !all(out %in% want))
        stop("the msweep cut's f13 pairs are not what it holds out: ", paste(MWF13, collapse = ", "))
})
# A `next` taken in a complex assignment's value, in a `while` or `repeat`
# that is an argument (round 13's review's x1.R): cmp.R's GOTO leaves
# INCLNKSTK's entry on bcEval's stack, which only the loop's own end
# reads; the loop left by `return` or an error, GNU R has the value. Each
# form forces the hand-off (`.xid(1, 2)`), so the translation runs it.
# 8 carriers, 5 shapes of the jump, 4 loops, 2 ways out: each of the 320
# met once, the value (2) and the loop's wrapper (6) rotating, so that
# every (wrapper, way out) and (value, carrier) pair is met (checked
# after). GNU R's value of each run is recorded, as msweep's.
XC <- list(
    ll  = list(quote(O <- list()), quote(O[[i]] <- X)), vec = list(quote(O <- integer(0)), quote(O[i] <- X)),
    dol = list(quote(O <- list(a = 0L)), quote(O$a <- X)),
    nam = list(quote(O <- c(a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7)), quote(names(O)[i] <- X)),
    mat = list(quote(O <- matrix(0L, 7L, 2L)), quote(O[i, 1L] <- X)), att = list(quote(O <- 1L), quote(attr(O, "k") <- X)),
    nst = list(quote(O <- list(list(), 2L)), quote(O[[1L]][[i]] <- X)), sup = list(quote(O <- list()), quote(O[[i]] <<- X)))
XJ <- alist(ifn = if (i %% 2L == 0L) next else V, ifn2 = if (i %% 2L == 1L) V else next,
            swn = switch(2L - i %% 2L, V, next), brn = { if (i %% 2L == 0L) next; V },
            and = if (i %% 2L == 0L && TRUE) next else V)
XV <- alist(int = i * 10L, chr = paste0("v", i))
XL <- alist(rep = repeat { i <- i + 1L; EXIT; ASG }, whl = while (TRUE) { i <- i + 1L; EXIT; ASG },
            whc = while (i < 100L) { i <- i + 1L; EXIT; ASG }, rp2 = repeat { i <- i + 1L; ASG; EXIT })
XE <- alist(ret = if (i > n) return(O), stp = if (i > n) stop("out"))
XW <- alist(id = .xid(LOOP), tc = tryCatch(LOOP, error = function(e) NULL), sw = suppressWarnings(LOOP),
            inv = invisible(LOOP), loc = local(LOOP, environment()),
            wch = withCallingHandlers(LOOP, warning = function(w) NULL))
local({
    sub <- function(e, l) do.call(substitute, list(e, l))
    k <- 0L
    for (c in names(XC)) for (j in names(XJ)) for (l in names(XL)) for (e in names(XE)) {
        v <- names(XV)[[1L + (k %/% 2L) %% length(XV)]]
        w <- names(XW)[[1L + (k %/% 2L) %% length(XW)]]
        k <- k + 1L
        asg <- sub(XC[[c]][[2L]], list(X = sub(XJ[[j]], list(V = XV[[v]]))))
        call <- sub(XW[[w]], list(LOOP = sub(XL[[l]], list(EXIT = XE[[e]], ASG = asg))))
        add(paste0("x:", paste(c, j, v, l, e, w, sep = "/")), if (e == "stp")
            bquote({ n <- 5L; if (n > 99L) .xid(1, 2); .(XC[[c]][[1L]]); i <- 0L; tryCatch(.(call), error = function(e) NULL); O })
        else bquote({ n <- 5L; if (n > 99L) .xid(1, 2); .(XC[[c]][[1L]]); i <- 0L; .(call); "end" }))
        meet("x1", "cjle", c, j, l, e); meet("x1", "we", w, e); meet("x1", "vc", v, c)
    }
    want <- c(paste("x1\rcjle", do.call(paste, c(expand.grid(names(XC), names(XJ), names(XL), names(XE),
                                                            stringsAsFactors = FALSE), sep = "\r")), sep = "\r"),
              paste("x1\rwe", outer(names(XW), names(XE), paste, sep = "\r"), sep = "\r"),
              paste("x1\rvc", outer(names(XV), names(XC), paste, sep = "\r"), sep = "\r"))
    miss <- setdiff(want, ls(met, all.names = TRUE))
    if (length(miss)) stop("the x1 cut misses ", length(miss), ": ", paste(gsub("\r", " ", miss[1:min(5L, length(miss))], fixed = TRUE), collapse = "; "))
})
local({
    pairs <- function(tag, u, v) paste("jump", tag, outer(u, v, paste, sep = "\r"), sep = "\r")
    want <- c(pairs("aw", names(JA), names(JW)), pairs("ai", names(JA), JIN), pairs("wi", names(JW), JIN),
              pairs("al", names(JA), names(JL)), pairs("wl", names(JW), names(JL)),
              pairs("ap", names(JA), names(JP)), pairs("pl", names(JP), names(JL)))
    # (the pairs f13 holds out, each named, and no more)
    out <- c("jump\raw\rret\rsubi", paste("jump\rap\rret", JPF13, sep = "\r"))
    have <- ls(met, all.names = TRUE)
    miss <- setdiff(setdiff(want, out), have)
    if (length(miss)) stop("the jump cut misses ", length(miss), ": ", paste(gsub("\r", " ", miss[1:min(5L, length(miss))], fixed = TRUE), collapse = "; "))
    if (!identical(held, paste("ret", JPF13)) || length(intersect(out, have)) || !all(out %in% want))
        stop("the jump cut's f13 pairs are not what it holds out: ", paste(held, collapse = ", "))
})
# the loop forms evaluated in the global environment, x bound there
for (id in top) add(paste0("top:", id), FE[[id]])
ids <- FID[seq_len(nf)]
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
# (a process keeps its shard's forms alone, and drops each once made into
# its closure: each compile that fails ends in a full collection, GNU R's
# R_cmpfun1's R_gc, which traces what is live)
rm(list = ids[(seq_along(ids) - 1L) %% shard[2L] != shard[1L]], envir = FE)
rm(FID, met)
# (the driver's loop in a function's frame: a jump a top: form leaves
# unhandled looks for a loop of the global environment's, as GNU R's
# findcontext does, and must not end the sweep)
local(for (j in seq_along(ids)) {
    if ((j - 1L) %% shard[2L] != shard[1L]) next
    id <- ids[[j]]
    form <- FE[[id]]
    rm(list = id, envir = FE)
    # the form in a branch the first calls do not take: its compile is
    # what they sweep
    f <- eval(if (startsWith(id, "noloop:")) bquote(function(x) if (x > 100L) .(form) else x + 1L) else
        if (startsWith(id, "top:")) bquote(function(x) {
            for (i in 1L) NULL
            if (x > 100L) { assign("x", x, globalenv()); eval(quote(.(form)), globalenv()) } else x + 1L
        }) else
        bquote(function(x) { for (i in 1L) NULL; if (x > 100L) .(form) else x + 1L }), globalenv())
    mark(id)
    cat("#form\t", id, "\n", sep = "", file = stderr())
    v <- ascii(tryCatch({ f(1L); f(1L) }, error = function(e) paste("ERROR:", conditionMessage(e))))
    r <- "-"
    if (!grepl(skip, id)) {
        mark(id, "run")
        r <- ascii(tryCatch({
            w <- withVisible(f(1000L))
            paste0(if (w$visible) "V:" else "I:", paste(deparse(w$value, nlines = 2L), collapse = " "))
        }, error = function(e) paste("ERROR:", conditionMessage(e))))
    }
    cat(id, "\t", typeof(.Internal(bodyCode(f))), "\t", v, "\t", r, "\n", sep = "")
})
