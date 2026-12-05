# S4 runtime builtins: .cache_class, .class2, setS4Object, isS4,
# .isMethodsDispatchOn, standardGeneric, @, @<-

print(.isMethodsDispatchOn())
print(.isMethodsDispatchOn(FALSE))

# .class2
print(.class2(1L))
print(.class2(1.5))
print(.class2(matrix(1:4, 2, 2)))
print(.class2(structure(1, class = c("a", "b"))))

# .cache_class
print(.cache_class("foo", c("foo", "bar")))
print(.cache_class("foo", NULL))
print(tryCatch(.cache_class(1L, "a"), error = conditionMessage))

# setS4Object / asS4 / isS4
x <- structure(list(a = 1), class = "myS4")
print(isS4(x))
sx <- asS4(x, TRUE, FALSE)
print(isS4(sx))
print(isS4(x)) # copy-on-modify
print(.class2(sx))

ux <- asS4(sx, FALSE, 0L)
print(isS4(ux))
print(class(ux))

# complete = 1 with .S3Class
s3obj <- structure(1:3, class = "myS4", .S3Class = c("sub", "base"))
s3obj <- asS4(s3obj, TRUE, FALSE)
conv <- asS4(s3obj, FALSE, 1L)
print(isS4(conv))
print(class(conv))
print(attr(conv, ".S3Class"))

# setS4Object flag validation (asRbool)
print(tryCatch(.Internal(setS4Object(1L, c(TRUE, FALSE), 0L)), error = conditionMessage))
print(tryCatch(.Internal(setS4Object(1L, NA, 0L)), error = conditionMessage))

# standardGeneric error paths (without methods)
print(tryCatch(suppressWarnings(standardGeneric()), error = conditionMessage))
print(tryCatch(suppressWarnings(standardGeneric("")), error = conditionMessage))
print(tryCatch(suppressWarnings(standardGeneric("foo")), error = conditionMessage))
print(tryCatch(suppressWarnings(standardGeneric("sum", sum)), error = conditionMessage))

# @ and @<- on S3 objects and without methods
s3 <- structure(list(a = 10), class = "myAt")
`@.myAt` <- function(object, name) paste0("got:", name)
`@<-.myAt` <- function(object, name, value) { object[[name]] <- value; object }
print(s3@hello)
s3@b <- 20
print(s3$b)

print(tryCatch(sx@a, error = conditionMessage))
print(tryCatch({ sx@a <- 2L; sx }, error = conditionMessage))
