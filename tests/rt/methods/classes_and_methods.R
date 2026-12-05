library(utils)
library(methods)

# setClass, new, slot, @, @<-, getClass, setValidity
setClass("Point",
  slots = c(x = "numeric", y = "numeric"),
  prototype = list(x = 0, y = 0)
)
setValidity("Point", function(object) {
  if (length(object@x) != 1L || length(object@y) != 1L)
    "x and y must be length 1"
  else
    TRUE
})

p <- new("Point", x = 3, y = 4)
print(p)
cat("slots:", p@x, slot(p, "y"), "\n")
p@x <- 6
slot(p, "y") <- 8
cat("updated:", p@x, p@y, "\n")
cat("is_Point:", is(p, "Point"), isS4(p), "\n")
cat("valid_err:", tryCatch({ new("Point", x = 1:2, y = 0); "ok" }, error = function(e) "caught"), "\n")
cat("getClass_slots:", names(getClass("Point")@slots), "\n")

# Inheritance, setGeneric, setMethod, callNextMethod, showMethods
setClass("Point3D", contains = "Point", slots = c(z = "numeric"), prototype = list(z = 0))
setGeneric("norm2", function(obj) standardGeneric("norm2"))
setMethod("norm2", "Point", function(obj) obj@x^2 + obj@y^2)
setMethod("norm2", "Point3D", function(obj) callNextMethod() + obj@z^2)

p3 <- new("Point3D", x = 1, y = 2, z = 2)
cat("norm2_Point:", norm2(p), "\n")
cat("norm2_Point3D:", norm2(p3), "\n")
cat("is_Point3D_Point:", is(p3, "Point"), is(p3, "Point3D"), "\n")

# setAs and as()
setAs("Point", "numeric", function(from) c(from@x, from@y))
cat("as_numeric:", as(p, "numeric"), "\n")

# showMethods
sm <- capture.output(showMethods("norm2"))
cat("showMethods_has_Point:", any(grepl("Point", sm)), "\n")
cat("showMethods_has_Point3D:", any(grepl("Point3D", sm)), "\n")

# setRefClass
Counter <- setRefClass("Counter",
  fields = list(n = "numeric"),
  methods = list(
    initialize = function(n = 0) { .self$n <- n },
    inc = function(by = 1) { n <<- n + by; n }
  )
)
ctr <- Counter$new(10)
cat("ref_inc1:", ctr$inc(5), "\n")
cat("ref_inc2:", ctr$inc(), "\n")
cat("ref_n:", ctr$n, "\n")
