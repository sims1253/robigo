# Natives of six and more integer-class arguments: their machine entries
# store the argument registers and read the rest from C's stack (x86-64
# SysV: six registers, AAPCS64: eight), entry.rs's entry_spilled!.
library(datasets)
library(stats)

# .Call, six SEXPs (all in registers on both)
print(phyper(0:3, 5, 7, 4))
print(phyper(2, 5, 7, 4, lower.tail = FALSE, log.p = TRUE))
print(runmed(c(1, 5, 2, 8, 3, 9, 4, 7, 6), 3))
print(runmed(c(4, 1, 3, 9, 2, 8, 7), 5, algorithm = "Stuetzle"))
f <- function(a, b) a * exp(b * (1:4))
r <- numericDeriv(quote(f(a, b)), c("a", "b"), list2env(list(a = 2, b = 0.5)))
print(round(attr(r, "gradient"), 6))

# r2dtable runs rcont2's kernel directly; the rcont2 entry itself (eight
# integer arguments, two on x86-64's stack) is called by robigo-rtapi's
# stats_part1 test through call_stats_rcont2_stub_for_test
set.seed(1)
print(r2dtable(2, c(3, 2, 4), c(5, 4)))

# .C with 24 pointer arguments (loess_raw: 18 on x86-64's stack, 16 on
# aarch64's)
fit <- loess(dist ~ speed, data = cars)
print(round(predict(fit, data.frame(speed = c(5, 10, 15, 20))), 6))

# .Fortran with six pointers (setppr) and the ppr fit after it
pp <- ppr(mpg ~ wt + hp, data = mtcars, nterms = 1)
print(round(pp$alpha, 6))
