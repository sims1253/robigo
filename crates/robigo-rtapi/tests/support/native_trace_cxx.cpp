/* C++ exceptions around the C API (tests/native_trace.rs): api.c has
 * unwind tables (ROBIGO_NATIVE_TRACE), but its direct calls into package
 * code go through barrier.c, which has none, so an exception thrown there
 * still ends in std::terminate rather than reaching the package's catch
 * across robigo's state. An exception the package throws and catches
 * itself, and an R error through R_UnwindProtect (cpp11's and Rcpp's
 * path), work as before. */
#include <Rinternals.h>

static SEXP nothing(void *) { return R_NilValue; }
static SEXP thrower(void *) { throw 7; }
static void clean_throw(void *, Rboolean) { throw 8; }
static void clean_noop(void *, Rboolean) {}
static SEXP r_error(void *) { Rf_error("an R error under R_UnwindProtect"); }

extern "C" SEXP nx_own_catch(void)
{
    try {
        throw 3;
    } catch (int i) {
        return Rf_ScalarInteger(i);
    }
}

extern "C" SEXP nx_unwind_error(void)
{
    return R_UnwindProtect(r_error, nullptr, clean_noop, nullptr, NULL);
}

extern "C" SEXP nx_body_throws(void)
{
    try {
        return R_withCallingErrorHandler(thrower, nullptr, nullptr, nullptr);
    } catch (int i) {
        return Rf_ScalarInteger(i);
    }
}

extern "C" SEXP nx_cleanup_throws(void)
{
    try {
        return R_UnwindProtect(nothing, nullptr, clean_throw, nullptr, NULL);
    } catch (int i) {
        return Rf_ScalarInteger(i);
    }
}

static SEXP map_throw(SEXP, SEXP, void *) { throw 9; }

extern "C" SEXP nx_map_throws(SEXP x)
{
    try {
        return R_mapAttrib(x, map_throw, nullptr);
    } catch (int i) {
        return Rf_ScalarInteger(i);
    }
}
