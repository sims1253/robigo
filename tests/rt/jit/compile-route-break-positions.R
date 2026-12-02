# break and next in each place a JIT compile meets them (C1 round 9,
# Fable's l01): cmp.R compiles a GOTO where its loop context lets the jump
# leave (gotoOK: kept through `(`, cmpPrim1's and cmpPrim2's first operand,
# `if`, `switch`, assignments, `return`, a call's function), and a call of
# break (do_break's arity check, the loop's context) in an argument or
# promise context (make.argContext: `&&`, `||`, cmpPrim2's second operand,
# log's base, cmpBuiltinArgs, cmpDispatch's object, `$`, cmpIs, `.Call`'s
# others, cmpSubsetDispatch, promises). Each function runs four times (the
# first calls' AST evaluation, then the compiled code), its value or error
# printed.
options(keep.source = FALSE)
show <- function(tag, expr) cat(tag, tryCatch(paste("value", paste(format(expr), collapse = " ")), error = function(e) paste("ERROR:", conditionMessage(e))), "\n")
id <- function(v) v
fs <- list(
  paren2      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) `(`(break, 2) }; n },
  paren2next  = function() { n <- 0L; for (i in 1:5) { if (i == 2L) `(`(next, 2); n <- n + 1L }; n },
  parendots   = function(...) { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) `(`(break, ...) }; n },
  paren0      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) { `(`(); break } }; n },
  rparen2     = function() { n <- 0L; repeat { n <- n + 1L; if (n > 2L) `(`(break, 2) }; n },
  wparen2     = function() { n <- 0L; while (n < 10L) { n <- n + 1L; if (n > 2L) `(`(break, 2) }; n },
  wcond       = function() { n <- 0L; while (if (n > 2L) `(`(break, 2) else TRUE) n <- n + 1L; n },
  plus2arg    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) 1 + break(1) }; n },
  plus1arg    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) break(1) + 1 }; n },
  neg         = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) -break(1) }; n },
  not         = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) !break(1) }; n },
  andand      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) TRUE && break(1) }; n },
  andand1     = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) break(1) && TRUE }; n },
  oror        = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) FALSE || next(1) }; n },
  cbuiltin    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) c(break(1)) }; n },
  promise     = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) id(break(1)) }; n },
  promise0    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) id(break) }; n },
  subset      = function() { n <- 0L; x <- 1:3; for (i in 1:5) { n <- n + 1L; if (i == 2L) x[break(1)] }; n },
  subsetobj   = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (break(1))[1] }; n },
  subset2     = function() { n <- 0L; x <- 1:3; for (i in 1:5) { n <- n + 1L; if (i == 2L) x[[next(1)]] }; n },
  dollar      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (break(1))$a }; n },
  isnull      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) is.null(break(1)) }; n },
  sqrtm       = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) sqrt(break(1)) }; n },
  log1        = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) log(break(1)) }; n },
  log2        = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) log(2, break(1)) }; n },
  assignv     = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) y <- break(1) }; n },
  cassignv    = function() { n <- 0L; y <- 1:3; for (i in 1:5) { n <- n + 1L; if (i == 2L) y[1] <- break(1) }; n },
  cassigni    = function() { n <- 0L; y <- 1:3; for (i in 1:5) { n <- n + 1L; if (i == 2L) y[break(1)] <- 1L }; n },
  ret         = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) return(break(1)) }; n },
  sw          = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; switch(i, 1, break(1), 3) }; n },
  swexpr      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) switch(break(1), 1, 2) }; n },
  ifcond      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) if (break(1)) 1 }; n },
  brace       = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) { 1; break(1) } }; n },
  paren1      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (break(1)) }; n },
  head        = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (break(1))(2) }; n },
  forseq      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) for (j in break(1)) NULL }; n },
  whcond      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) while (break(1)) NULL }; n },
  dotcall     = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) .Call(break(1)) }; n },
  dotcall2    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) .Call("x", break(1)) }; n },
  internal    = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) .Internal(paste0(list(break(1)), NULL, FALSE)) }; n },
  local1      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) local(break) }; n },
  evalq1      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) evalq(break) }; n },
  evalq2      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) evalq(break(1)) }; n },
  fnbody      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (function() break)() }; n },
  fnbody1     = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) (function() break(1))() }; n },
  nested      = function() { n <- 0L; for (i in 1:3) for (j in 1:3) { n <- n + 1L; if (j == 2L) `(`(break, 2) }; n },
  nested2     = function() { n <- 0L; for (i in 1:3) { for (j in 1:3) { n <- n + 1L; if (j == 2L) break }; if (i == 2L) c(break) }; n },
  nested3     = function() { n <- 0L; for (i in 1:3) { for (j in 1:3) { n <- n + 1L; if (j == 2L) c(next(1)) }; if (i == 2L) break }; n },
  brargs      = function() { n <- 0L; for (i in 1:5) { n <- n + 1L; if (i == 2L) break(1, 2, ) }; n },
  nxargs      = function() { n <- 0L; for (i in 1:5) { if (i == 2L) next(a = 1); n <- n + 1L }; n }
)
for (k in 1:4) for (nm in names(fs)) show(paste(k, nm), fs[[nm]]())
