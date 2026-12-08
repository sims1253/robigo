# Load an installed (byte-compiled) package and use it: R6 classes.
library(R6)
Counter <- R6Class("Counter",
  public = list(
    n = 0,
    add = function(k = 1) { self$n <- self$n + k; invisible(self) },
    get = function() self$n
  )
)
Stack <- R6Class("Stack", inherit = Counter,
  public = list(
    items = NULL,
    push = function(x) { self$items <- c(self$items, x); self$add(); invisible(self) }
  )
)
objs <- lapply(1:300, function(i) Counter$new())
for (o in objs) o$add(2)$add(3)
print(sum(vapply(objs, function(o) o$get(), numeric(1))))
s <- Stack$new()
for (i in 1:200) s$push(i)
print(c(s$get(), length(s$items)))
