// A library initializer that reads the C API's globals while dlopen runs it,
// before R_init_<pkg>: what a C++ package's static initializers do, e.g.
// Rcpp's `static SEXP Rcpp_cache = R_NilValue;` (src/barrier.cpp).
// R: unix/dynload.c:loadLibrary (dlopen runs the initializers)
#include <R.h>
#include <Rinternals.h>

static SEXP nil_at_load, empty_at_load;
static int initialized;

__attribute__((constructor)) static void capi_dlopen_init_ctor(void) {
    nil_at_load = R_NilValue;
    empty_at_load = R_EmptyEnv;
    initialized = 1;
}

// whether the initializer ran and saw the session's R_NilValue and R_EmptyEnv
SEXP capi_dlopen_init(void) {
    SEXP out = PROTECT(allocVector(LGLSXP, 3));
    LOGICAL(out)[0] = initialized;
    LOGICAL(out)[1] = nil_at_load == R_NilValue;
    LOGICAL(out)[2] = empty_at_load == R_EmptyEnv;
    UNPROTECT(1);
    return out;
}
