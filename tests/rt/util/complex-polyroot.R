# Complex functions (Re, Im, Mod, Arg, Conj), polyroot, and Cstack_info

z <- c(a = 3 + 4i, b = -1 + 0i, c = 0 - 2i, d = NA_complex_)
print(Re(z))
print(Im(z))
print(Mod(z))
print(Arg(z))
print(Conj(z))

# Numeric (real, integer, logical) inputs
x <- c(p = -2.5, q = 0.0, r = 3.5, s = NA_real_)
print(Re(x))
print(Im(x))
print(Mod(x))
print(Arg(x))
print(Conj(x))
print(Re(c(a = 1L, b = -2L, c = NA_integer_)))
print(Arg(c(TRUE, FALSE, NA)))
print(tryCatch(Re("a"), error = conditionMessage))

# Complex group generic dispatch
Complex.mybox <- function(z) paste0(.Generic, ":", unclass(z))
obj <- structure(5, class = "mybox")
print(Re(obj))
print(Conj(obj))

# polyroot
r1 <- polyroot(c(-6, 11, -6, 1))
print(round(Re(sort(r1)), 10))
print(round(Im(sort(r1)), 10))
print(polyroot(c(1, 0, 1)))
print(polyroot(c(5, 0, 0)))
print(polyroot(numeric(0)))
print(tryCatch(polyroot(c(1, NA, 1)), error = conditionMessage))

# Cstack_info (check structure, not machine-specific stack address)
cs <- Cstack_info()
print(names(cs))
print(typeof(cs))
print(cs[["direction"]] %in% c(-1L, 1L))
print(cs[["eval_depth"]] >= 0L)
