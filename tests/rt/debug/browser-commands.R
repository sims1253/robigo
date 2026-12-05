# browser() commands: n, s, c, cont, f, where, help, empty line, browserNLdisabled,
# browserText, browserCondition, browserSetDebug, return(), q() guard, error recovery, Q.

# Basic commands: help, where, eval expr, cont
f <- function(x) {
  y <- x + 1
  browser("hello", condition = "cond1")
  y * 2
}
g <- function(z) f(z)
g(10)
help
where
browserText()
browserCondition()
y
cont

# q() inside browser warns "cannot quit from browser" and stays in browser
h <- function() {
  browser()
  42
}
h()
q("no")
c

# return(val) at browser prompt returns val from browser()
r1 <- function() {
  v <- browser()
  v + 1
}
r1()
return(99)

# error at browser prompt is reported and browser continues
e1 <- function() {
  browser()
  "recovered"
}
e1()
stop("boom")
c

# f finishes loop
lf <- function() {
  s <- 0
  browser()
  for (i in 1:4) {
    s <- s + i
  }
  s
}
lf()
n
n
n
f
c

# browserSetDebug sets debug on caller frame
inner_b <- function() browser()
outer_b <- function() {
  inner_b()
  a <- 1
  a + 2
}
outer_b()
browserSetDebug(1)
c
n
n

# options(browserNLdisabled = TRUE) ignores empty line
op <- options(browserNLdisabled = TRUE)
nl_fn <- function() {
  browser()
  "after_nl"
}
nl_fn()

c
options(op)

# Q quits to top level
q_fn <- function() {
  browser()
  cat("unreachable\n")
}
q_fn()
Q
cat("also unreachable\n")
