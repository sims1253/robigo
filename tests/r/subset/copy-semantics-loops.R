# copy-semantics.R's loops: large loops of replacements run in place, one
# write per iteration (under ROBIGO_NO_INPLACE=1 every write copies its
# target, so the loops are quadratic: `inplace-speed`)
n <- 50000L
big <- numeric(n)
for (i in seq_len(n)) big[i] <- i
big[n]
grow <- integer(0)
for (i in 1:20000) grow[i] <- i
length(grow)
lst2 <- vector("list", 10000)
for (i in seq_along(lst2)) lst2[[i]] <- i
lst2[[10000]]
cnt <- c(a = 0)
for (i in 1:20000) cnt["a"] <- cnt["a"] + 1
cnt
m <- numeric(10000)
dim(m) <- c(100L, 100L)
for (i in 1:100) for (j in 1:100) m[i, j] <- i * j
m[100, 100]
