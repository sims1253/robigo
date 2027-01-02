# loops continued as byte code (eval_tier.rs): an assignment inside an index
# of an assignment's target, and the rest of a long sequence of doubles
options(warn = 1)
local({
  x <- numeric(9); y <- c(1, 2); s <- "a"
  for (i in 1:600) { if (i > 500) s <- "2x"; x[{ y[1] <- 1; if (i > 599) as.integer(s) else 1L }] <- 2 }
  print(x)
})
# (2.4 GB if it were made in full)
local({ s <- 0; for (i in (2^31):(2^31 + 3e8)) { s <- s + i; if (i > 2^31 + 2000) break }; print(s); print(typeof(i)); print(i - 2^31) })
local({ s <- 0; for (i in (-2^31):(-2^31 + 900)) s <- s + i; print(s); print(typeof(i)); print(i, digits = 12) })
local({ s <- 0; for (i in (2^31 + 5):(2^31 - 900)) s <- s + i; print(s); print(typeof(i)); print(i, digits = 12) })
local({ s <- 0L; for (i in 900:1) s <- s + i; print(s); print(typeof(i)) })
