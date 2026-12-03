# compile-route-switch-index's shape in a loop compiled at top level and
# in a closure (C1 round 12, Fable's x09)
m <- matrix(0, 2L, 3L); kind <- c("a", "b", "a")
for (j in seq_along(kind)) m[switch(kind[[j]], a = 1L, b = 2L), j] <- j
print(m)
f <- function(kind) { m <- matrix(0, 2L, 3L); for (j in seq_along(kind)) m[switch(kind[[j]], a = 1L, b = 2L), j] <- j; m }
for (k in 1:3) print(f(kind))
