# return()'s operand in parentheses: cmp.R's `(` handler compiles it in
# return()'s non-tail context (make.nonTailCallContext) with no VISIBLE, so
# compiled code returns it as visible as the operand leaves it; the AST's
# `(` makes it visible. (Found by the JIT routing's witness: robigo-rt's
# compiler made it visible.) A closure with a loop is compiled at its first
# call; the others at their second or third.
f1 <- function(v) return((p <- invisible(v)))
f2 <- function(v) { for (i in 1) NULL; return((p <- invisible(v))) }
f3 <- function(v) { for (i in 1) NULL; return((p <- v)) }
f4 <- function(v) { for (i in 1) NULL; return((invisible(v))) }
f5 <- function(v) { for (i in 1) NULL; return(((q <- invisible(v)))) }
for (k in 1:3) {
  print(c(withVisible(f1(1))$visible, withVisible(f2(1))$visible, withVisible(f3(1))$visible,
          withVisible(f4(1))$visible, withVisible(f5(1))$visible))
}
