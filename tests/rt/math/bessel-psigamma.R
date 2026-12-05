# Bessel functions, psigamma, beta/lbeta, choose/lchoose:
# values, scaling, recycling, attributes, warnings, and errors.

print(besselJ(c(0, 1, 5, NA, NaN), c(0, 1)))
print(besselY(c(0.5, 1, 5), c(0, 1)))
print(besselI(c(0, 1, 5), c(0, 1), expon.scaled = FALSE))
print(besselI(c(0, 1, 5), c(0, 1), expon.scaled = TRUE))
print(besselK(c(0.5, 1, 5), c(0, 1), expon.scaled = FALSE))
print(besselK(c(0.5, 1, 5), c(0, 1), expon.scaled = TRUE))

print(psigamma(c(1, 2, 5, NA, NaN), deriv = 0))
print(psigamma(c(1, 2, 5), deriv = 1))
print(psigamma(c(1, 2, 5), deriv = 2))

# Attributes and empty vectors
x <- c(a = 1, b = 2)
print(besselJ(x, 0))
print(attributes(besselI(structure(numeric(0), tag = "z"), 1)))

# Large/infinite orders (R 4.6.2 bounds)
print(besselI(1, Inf))
print(besselK(1, Inf))
print(besselI(1, 2e9))
print(besselK(1, 2e9))
print(besselJ(1, 10000001))
print(besselY(1, -10000000.5))
print(besselY(1, 10000001))

# Warnings and errors
print(besselY(-1, 0))
print(psigamma(-1, 0))
print(tryCatch(besselJ("a", 1), error = conditionMessage))
print(tryCatch(besselJ(1 + 0i, 1), error = conditionMessage))
print(tryCatch(psigamma(1 + 0i, 0), error = conditionMessage))
print(tryCatch(besselI("a", 1), error = conditionMessage))
