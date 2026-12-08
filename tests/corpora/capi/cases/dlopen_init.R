# A library's initializers read R_NilValue and R_EmptyEnv while dyn.load's
# dlopen runs them (a C++ package's static initializers, Rcpp's barrier.cpp).
dyn.load("dlopen_init.so")
print(.Call("capi_dlopen_init"))
