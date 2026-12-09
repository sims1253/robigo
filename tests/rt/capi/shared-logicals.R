# R-level logical results that GNU R returns as its shared values
# (ScalarLogical: R_TrueValue, R_FalseValue, R_LogicalNAValue) and those it
# makes new (allocVector, mkTrue), per C function, evaluated (top level) and
# byte-compiled (compiler::cmpfun: bcEval's own opcodes). NA results in each
# group. data.table's setattr compares the pointer (its test 1617).
dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/shared_lgl.so"))
w <- function(x) .Call("rt_lgl_which", x)
cf <- compiler::cmpfun

# the parser's constants are its own (mkTrue, mkFalse, allocVector), and
# evaluation returns them as they are; byte code loads them shared (LDTRUE,
# LDCONST's unboxed logical)
w(TRUE); w(NA); k <- FALSE; w(k)
w(cf(function() TRUE)()); w(cf(function() NA)())
# evaluated: do_relop_dflt's simple-scalar case is ScalarLogical, the
# general case (a logical or string operand) allocVector
w(3 > 0); w(1L == 2L); w(NA_real_ < 1)
w(TRUE == TRUE); w("a" == "a"); w(NA == 1)
# lnot of a logical scalar, lunary of a number; lbinary
w(!TRUE); w(!NA); w(!0)
w(TRUE & TRUE); w(NA | FALSE)
# do_logic2 (&&, ||), do_logic3 (any, all)
w(TRUE && NA); w(FALSE || TRUE)
w(any(TRUE)); w(all(logical(0))); w(any(NA))
# do_is (allocVector), and builtins that return ScalarLogical
w(is.null(1)); w(identical(1, 1)); w(anyNA(1)); w(interactive())
w(is.unsorted(1:3)); w(1 %in% 1); w(withVisible(1)$visible)
# (do_getOption duplicates the option's shared value)
w(getOption("keep.source"))
# `[`'s scalar case (ScalarLogical), `[[`'s allocVector
x <- c(TRUE, NA)
w(x[1]); w(x[2]); w(x[[2]])
# list elements (coerceToVectorList, bind.c's ListAnswer), Duplicated
w(as.list(x)[[2]]); w(c(list(), x)[[1]]); w(duplicated(1)); w(duplicated(1:2)[1])
# (coerceToPairList allocates each element)
w(as.pairlist(x)[[1]]); w(as.pairlist(x)[[2]])

# byte code: FastRelop2 for numbers, do_relop for logicals and strings
gt <- cf(function(a, b) a > b); eq <- cf(function(a, b) a == b)
w(gt(3, 0)); w(gt(NA_real_, 1)); w(gt(TRUE, FALSE)); w(eq("a", "a")); w(eq(NA, TRUE))
# NOT: lnot or lunary; AND/OR (FastLogic2 → do_logic); AND1ST/AND2ND
nt <- cf(function(a) !a); an <- cf(function(a, b) a & b); aa <- cf(function(a, b) a && b)
w(nt(TRUE)); w(nt(NA)); w(nt(0)); w(an(TRUE, TRUE)); w(an(NA, TRUE)); w(aa(TRUE, NA)); w(aa(TRUE, TRUE))
# ISNULL, ISLOGICAL, ...: R_TrueValue/R_FalseValue; missing(): allocVector
isn <- cf(function(a) is.null(a)); isl <- cf(function(a) is.logical(a)); ms <- cf(function(a) missing(a))
w(isn(NULL)); w(isn(1)); w(isl(TRUE)); w(ms()); w(ms(1))
# a local bound to each kind keeps it (cmp.R folds `TRUE & TRUE` to LDTRUE)
l1 <- cf(function() { y <- 3 > 0; y }); l2 <- cf(function(a) { y <- a & TRUE; y })
l3 <- cf(function() { y <- TRUE & TRUE; y })
w(l1()); w(l2(TRUE)); w(l3())
# a value passed on as an argument keeps its kind; one an `if` tests is
# read by asLogicalNoNA only (its NA is the condition's error)
w2 <- cf(function(a) w(a & TRUE)); w3 <- cf(function(a) w(a > 0))
w2(TRUE); w2(NA); w3(1)
ib <- cf(function(a, b) if (a == b) "y" else "n")
ib("a", "a"); ib("a", "b")
tryCatch(ib(NA_character_, "a"), error = conditionMessage)
# DO_FAST_VECELT: `[` and `[[` alike
s1 <- cf(function(v) v[2]); s2 <- cf(function(v) v[[2]])
w(s1(x)); w(s2(x)); w(s2(c(FALSE, FALSE)))

# copy-on-modify: an attribute on a shared value goes to a copy
y <- 3 > 0
attr(y, "foo") <- "bar"
w(y); y; 3 > 0
z <- !FALSE
names(z) <- "a"
w(z); z; w(!FALSE)

# every replacement function on a shared value writes a copy: TRUE itself
# is unchanged after each (evaluated, then byte-compiled)
y <- 3 > 0; y[1] <- FALSE; w(y); y
y <- 3 > 0; y[[1]] <- NA; w(y); y
y <- 3 > 0; class(y) <- "k"; w(y); unclass(y)
y <- 3 > 0; oldClass(y) <- "k"; w(y)
y <- 3 > 0; dim(y) <- 1L; w(y); y
y <- 3 > 0; storage.mode(y) <- "integer"; w(y); y
y <- 1 > 0; levels(y) <- "a"; w(y); y
y <- NA > 1; is.na(y) <- 1; w(y); y
y <- 3 > 0; attributes(y) <- list(a = 1); w(y); y
w(3 > 0); 3 > 0; w(NA > 1); NA > 1; w(0 > 1); 0 > 1
cw <- cf(function() {
  y <- 3 > 0; y[1] <- FALSE; a <- y
  y <- 3 > 0; attr(y, "foo") <- "bar"; b <- y
  y <- 3 > 0; names(y) <- "n"; d <- y
  y <- 3 > 0; class(y) <- "k"; e <- y
  y <- 3 > 0; dim(y) <- 1L; f <- y
  y <- 3 > 0; storage.mode(y) <- "double"; g <- y
  y <- 3 > 0; levels(y) <- "a"; h <- y
  list(a, b, d, e, f, g, h, 3 > 0)
})
r <- cw(); vapply(r, w, ""); r
