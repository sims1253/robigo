# r<dist>() draw in batches: the stream, the integer results that turn
# double part way, NAs, and .Random.seed afterwards.
library(stats)
set.seed(42)
a <- runif(600); b <- runif(1); set.seed(42); d <- runif(601); print(identical(c(a, b), d))
s <- function(x) { x <- as.double(x); print(c(length(x), sum(is.na(x)))); print(sum(x, na.rm = TRUE), digits = 15); print(.Random.seed[c(2, 5, 600)]) }
s(rexp(700)); s(rnorm(1000, 1:3, 1:2)); s(rgamma(513, 2:4, 3)); s(rbeta(300, 1, 2:3)); s(rchisq(256, 3)); s(rt(257, 5))
s(rcauchy(10)); s(rlogis(10)); s(rweibull(10, 2, 1)); s(rgeom(300, .1)); s(rpois(900, 3)); s(rbinom(900, 10, .3))
s(rhyper(300, 10, 7, 8)); s(rwilcox(300, 5, 6)); s(rsignrank(300, 10)); s(rnbinom(300, 3, .2)); s(rnbinom(300, 3, mu = 2))
x <- rpois(600, c(5, 5, 5, 3e9)); print(typeof(x)); s(x)
x <- rpois(600, c(rep(4, 299), 1e10, NA)); print(typeof(x)); s(x)
x <- rpois(3, c(1, NA, -1)); print(x)
x <- runif(4, 0, c(1, NA, -1, Inf)); print(x)
print(rnorm(0)); print(rpois(0, 1)); print(runif(3, numeric())); print(rpois(2, integer()))
print(tryCatch(rwilcox(3, c(3, 2e9), c(4, 2e9)), error = conditionMessage)); print(runif(1))
print(tryCatch(rnorm(-1), error = conditionMessage)); print(tryCatch(rnorm("a"), error = conditionMessage))
for (k in c("Wichmann-Hill", "Marsaglia-Multicarry", "Super-Duper", "Knuth-TAOCP-2002", "L'Ecuyer-CMRG", "Mersenne-Twister")) {
  RNGkind(k); set.seed(1); print(runif(3), digits = 15); print(rnorm(300)[300], digits = 15)
}
set.seed(1, sample.kind = "Rounding"); .Random.seed[3] <- 5L; print(runif(2))
.Random.seed <- .Random.seed[1:20]; print(tryCatch(runif(1), error = conditionMessage, warning = conditionMessage))
