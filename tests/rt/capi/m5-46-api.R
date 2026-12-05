# M5 wave 1: GNU R 4.6.2 C APIs (resizable vectors, binding types, dots,
# R_mapAttrib / R_getAttribCount / R_getAttribNames / R_hasAttrib,
# namespaces, closures, scalars, element accessors, numeric leaves).
dyn.load(paste0(Sys.getenv("RT_CAPI_LIBS"), "/m5_46_api.so"))

print(.Call("rt_m5_resizable"))
print(tryCatch(.Call("rt_m5_resize_err", 1:3, 2L), error = conditionMessage))
print(tryCatch(.Call("rt_m5_resize_err", 1:3, -1L), error = conditionMessage))

e <- new.env(parent = baseenv())
print(.Call("rt_m5_bindings", e, quote(1L + 2L), function(v) 77L))
print(e$b_del)
print(e$b_frc)
print(e$b_act)

f <- function(...) .Call("rt_m5_dots", environment())
print(f(a = 10L, b = 20L))
g <- function() .Call("rt_m5_dots", environment())
print(g())

x <- structure(1:2, a = 10L, b = "hello")
print(.Call("rt_m5_attrib", x))

print(.Call("rt_m5_misc"))
