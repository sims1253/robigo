# return(<empty>) and return(...) are cmpSpecial's (CALLSPECIAL, do_return):
# in a promise's code, in a loop with a context, and plain; the operand's
# evaluation stops first (C1 round 11, Fable's w05, w15, w16).
options(keep.source = FALSE)
id <- function(v) v
RE <- as.call(c(list(as.name("return")), list(quote(expr = ))))
mk <- function(b) eval(call("function", as.pairlist(alist(x = , ... = )), b))
fs <- list(
  prom   = mk(call("id", RE)),
  dots   = mk(quote(id(return(...)))),
  ctx    = mk(call("for", quote(i), quote(1:2), call("{", quote(if (FALSE) id(break)), RE))),
  plain  = mk(RE),
  loop   = mk(call("for", quote(i), quote(1:2), RE)),
  two    = mk(quote(id(return(1, 2)))),
  none   = mk(quote(id(return()))),
  nonectx = mk(quote({ for (i in 1:2) { if (FALSE) id(break); return() }; 1 })),
  arg    = mk(quote(id(return(x))))
)
for (n in names(fs)) for (k in 1:3)
    cat(n, k, ":", tryCatch({ w <- withVisible(fs[[n]](1)); paste(w$visible, format(w$value)) }, error = function(e) conditionMessage(e)), "\n")
