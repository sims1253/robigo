# All .Internal r* generators (do_random1/2/3), sample, and sample2:
# deterministic streams under set.seed, recycling, zero-length, NAs produced,
# Walker's alias method, large n > 2^31, and error messages.

set.seed(12345)
print(.Internal(rchisq(4, 3)))
print(.Internal(rexp(4, 2)))
print(.Internal(rgeom(4, 0.3)))
print(.Internal(rpois(4, 2.5)))
print(.Internal(rt(4, 5)))
print(.Internal(rsignrank(4, 5)))

print(.Internal(rbeta(4, 2, 3)))
print(.Internal(rbinom(4, 10, 0.4)))
print(.Internal(rcauchy(4, 0, 1)))
print(.Internal(rf(4, 3, 5)))
print(.Internal(rgamma(4, 2, 1.5)))
print(.Internal(rlnorm(4, 0, 1)))
print(.Internal(rlogis(4, 0, 1)))
print(.Internal(rnbinom(4, 5, 0.4)))
print(.Internal(rnbinom_mu(4, 5, 7.5)))
print(.Internal(rnchisq(4, 3, 2)))
print(.Internal(rnorm(4, 0, 1)))
print(.Internal(runif(4, 0, 1)))
print(.Internal(rweibull(4, 2, 1.5)))
print(.Internal(rwilcox(4, 4, 5)))
print(.Internal(rhyper(4, 5, 7, 4)))
# Large-population rhyper (N > INT_MAX, R 4.6.2) and N == INT_MAX empty group
set.seed(1)
print(.Internal(rhyper(5, 1.2e9, 1.2e9, 2)))
s0 <- .Random.seed
print(.Internal(rhyper(1, 2147483647, 0, 2)))
print(identical(s0, .Random.seed))
print(.Internal(rhyper(1, 2147483648, 0, 2)))
print(identical(s0, .Random.seed))
set.seed(12345)

# Recycling, vector-length n, zero-length n, empty param, invalid param
print(.Internal(rnorm(c(10, 20, 30), c(0, 10), 1)))
print(.Internal(rnorm(0, 0, 1)))
print(.Internal(rhyper(0, "ignored", "ignored", "ignored")))
print(.Internal(rnorm(3, numeric(0), 1)))
print(.Internal(rnorm(2, 0, -1)))

# sample & sample2
set.seed(99)
print(.Internal(sample(10, 5, FALSE, NULL)))
print(.Internal(sample(10, 5, TRUE, NULL)))
print(.Internal(sample(5, 4, TRUE, c(1, 2, 3, 4, 5))))
print(.Internal(sample(5, 3, FALSE, c(1, 2, 3, 4, 5))))
# Walker's alias (> 200 elements with n*p > 0.1)
print(.Internal(sample(250, 8, TRUE, rep(1, 250))))
# Large n > 2^31
print(.Internal(sample(1e12, 4, TRUE, NULL)))
print(.Internal(sample2(100, 5)))
print(.Internal(sample2(1e12, 5)))

# Error paths
print(tryCatch(.Internal(rnorm(-1, 0, 1)), error = conditionMessage))
print(tryCatch(.Internal(runif(5e15, 0, 1)), error = conditionMessage))
print(tryCatch(.Internal(rwilcox(1, 2147483648, 1)), error = conditionMessage))
print(tryCatch(.Internal(rnorm(1, "a", 1)), error = conditionMessage))
print(tryCatch(.Internal(sample(5, 6, FALSE, NULL)), error = conditionMessage))
print(tryCatch(.Internal(sample(5, 2, TRUE, c(1, -1, 1, 1, 1))), error = conditionMessage))
print(tryCatch(.Internal(sample(5, 2, TRUE, c(1, 2))), error = conditionMessage))
print(tryCatch(.Internal(sample2(10, 6)), error = conditionMessage))
