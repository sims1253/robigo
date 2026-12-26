# Loops GNU R's JIT leaves to the AST interpreter (local(), a function a
# function made, eval() in a new environment), long enough that robigo
# continues them as byte code: values, conditions and their calls as the
# AST interpreter gives them.
show <- function(expr) {
  r <- tryCatch(expr, error = identity, warning = identity)
  if (inherits(r, "condition"))
    cat(class(r)[1], "|", conditionMessage(r), "|", deparse(conditionCall(r)), "\n")
  else print(r)
}
mk <- function(f) { environment(f) <- new.env(); f }

# values, the loop variable after the loop, sequences of each kind
local({ s <- 0; for (i in 1:3000) s <- s + i * 2; print(c(s, i)) })
local({ s <- 0; for (i in 3000:1) s <- s * 0.5 + i; print(c(s, i)); print(typeof(i)) })
local({ s <- 0; for (x in seq(0.5, 1500, by = 0.5)) s <- s + x; print(c(s, x)) })
local({ n <- 0L; for (ch in rep(c("a", "b", NA), 700)) if (!is.na(ch) && ch == "a") n <- n + 1L; print(n); print(ch) })
local({ n <- 0L; for (l in rep(c(TRUE, FALSE, NA), 700)) if (is.na(l)) n <- n + 1L; print(n); print(l) })
local({ x <- c(a = 1, b = 2); for (i in 1:2000) x[i] <- i; print(length(x)); print(names(x)[1:4]) })
local({ s <- 0; for (e in list(1, 2L)[rep(1:2, 600)]) s <- s + e; print(s) })
local({ s <- 0; for (f in factor(rep(c("u", "v"), 600))) if (f == "u") s <- s + 1; print(s); print(f) })

# nested loops, break and next, while and repeat
local({
  m <- matrix(0, 60, 60)
  for (i in 1:60) for (j in 1:60) { if (j > i) break; if (j == 3) next; m[i, j] <- i * 100 + j }
  print(sum(m)); print(c(i, j)); print(m[60, 1:4])
})
local({ i <- 0L; while (TRUE) { i <- i + 1L; if (i %% 2L == 0L) next; if (i > 5000L) break }; print(i) })
local({ i <- 0; repeat { i <- i + 1; if (i >= 4000) break }; print(i) })
collatz <- mk(function(n) { k <- 0; while (n != 1) { n <- if (n %% 2 == 0) n / 2 else 3 * n + 1; k <- k + 1 }; k })
print(collatz(837799))
print(withVisible(local(for (i in 1:2000) i))$visible)

# conditions: the message, and the call error() and errorcall() report
show(mk(function(n) { x <- 1:3; for (i in 1:n) if (i == n) x[[2]] <- integer(0); x })(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) if (i == n) x[[9]]; x })(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) if (i == n) x[1:2] <- 1:3; x })(2000))
show(mk(function(n) { x <- 2147483000L; for (i in 1:n) x <- x + 1L; x })(2000))
show(mk(function(n) { x <- 1; for (i in 1:n) if (i == n) x <- sqrt(-1); x })(2000))
show(mk(function(n) { x <- 1; for (i in 1:n) if (i == n) x <- x + "a"; x })(2000))
show(mk(function(n) { x <- 1; for (i in 1:n) if (if (i == n) NA else TRUE) x <- i; x })(2000))
show(mk(function(n) { x <- 1; for (i in 1:n) if (i == n) x <- 1:2 + 1:3; x })(2000))
show(mk(function(n) { x <- matrix(1, 2, 2); for (i in 1:n) if (i == n) x[3, 1]; x })(2000))
f <- mk(function(n) { x <- 0; for (i in 1:n) x <- x + as.integer(if (i == n) "z" else "1"); x })
print(withCallingHandlers(f(2000), warning = function(w) { print(conditionCall(w)); print(length(sys.calls()) > 3); invokeRestart("muffleWarning") }))

# what the AST interpreter must see: other operators, classes, active and
# locked bindings, arguments not forced yet
local({ `+` <- function(a, b) a - b; s <- 0; for (i in 1:1000) s <- s + i; print(s) })
local({ x <- structure(1, class = "k"); Ops.k <- function(e1, e2) { n <<- n + 1; 1 }; n <- 0; for (i in 1:1000) x == 1; print(n) })
local({ k <- 0; makeActiveBinding("a", function() { k <<- k + 1; k }, environment()); s <- 0; for (i in 1:1000) s <- s + a; print(c(s, k)) })
show(mk(function(n) { y <- 1; lockBinding("y", environment()); for (i in 1:n) if (i == n) y <- 2; y })(2000))
g <- mk(function(n, late) { s <- 0; for (i in 1:n) if (i > 1500) s <- s + late; s })
print(g(2000, { cat("forced\n"); 2 }))
h <- mk(function(n) { for (i in 1:n) if (i == n) z <- 5; z })
print(h(2000))
u <- mk(function(n) { for (i in 1:n) if (i == n) nosuch; 1 })
show(u(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) if (i == n) x[1:2] = 1:3; x })(2000))
show(mk(function(n) { x <- 1:3; for (i in 1:n) if (i == n) x[as.integer("a")] <- 1L; x })(2000))
# R code a warning runs may rebind the loop's operators
f <- mk(function() { x <- 0; for (i in 1:3000) { if (i == 2000) sqrt(-1); x <- x + 1 }; x })
e <- environment(f)
rebind <- function() assign("+", function(a, b) -100, envir = e)
withCallingHandlers(f(), warning = function(w) { rebind(); invokeRestart("muffleWarning") })
f <- mk(function() { x <- 0; for (i in 1:3000) { if (i == 2000) sqrt(-1); x <- x + 1 }; x })
e <- environment(f)
old <- options(warning.expression = quote(rebind()))
f()
options(old)
