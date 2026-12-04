# compile-route-switch-index's shape in a closure whose compile the
# routing hands to cmp.R (id(1, 2): cmp.R's check-call note), so that the
# default mode runs the translation of cmp.R's code (C1 round 12, Fable's
# x06: on main V2 compiles it; before the fix, a hand-off made it fail)
id <- function(v) v
fill <- function(kind) {
  if (length(kind) > 99L) id(1, 2)
  m <- matrix(0, 2L, 3L)
  for (j in seq_along(kind)) m[switch(kind[[j]], a = 1L, b = 2L), j] <- j
  m
}
for (k in 1:3) print(tryCatch(fill(c("a", "b", "a")), error = function(e) conditionMessage(e)))
