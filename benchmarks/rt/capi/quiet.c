/* Compile against each runtime's own headers. The clock excludes time
 * descheduled on a shared builder. Only the C loop is timed. */
#include <R.h>
#include <Rinternals.h>
#include <time.h>

static double cpu_seconds(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_THREAD_CPUTIME_ID, &t))
        Rf_error("cannot read thread CPU clock");
    return t.tv_sec + 1e-9 * t.tv_nsec;
}

#define BENCH(label, n, expr) do {                       \
    double start = cpu_seconds();                        \
    for (int i = 0; i < (n); ++i) { expr; }             \
    double elapsed = cpu_seconds() - start;              \
    Rprintf("%s %.7f\n", label, elapsed);                \
} while (0)

SEXP capi_quiet(SEXP x, SEXP df, SEXP d, SEXP l)
{
    SEXP sym = Rf_install("key"), miss = Rf_install("missing");
    SEXP names = R_NamesSymbol, rows = R_RowNamesSymbol;
    SEXP volatile s;
    volatile int v;
    volatile double r;
    BENCH("interrupt", 10000000, R_CheckUserInterrupt());
    BENCH("hit", 1000000, s = Rf_getAttrib(x, sym));
    BENCH("miss", 1000000, s = Rf_getAttrib(x, miss));
    BENCH("names", 1000000, s = Rf_getAttrib(x, names));
    BENCH("rows", 1000000, s = Rf_getAttrib(df, rows));
    BENCH("integer", 5000000, v = Rf_asInteger(x));
    BENCH("real", 5000000, r = Rf_asReal(d));
    BENCH("logical", 5000000, v = Rf_asLogical(l));
    BENCH("bool", 5000000, v = Rf_asBool(l));
    BENCH("install", 1000000, s = Rf_install("names"));
    BENCH("char", 500000, s = Rf_mkCharLenCE("hello", 5, CE_UTF8));
    BENCH("combined", 1000000, R_CheckUserInterrupt(); s = Rf_getAttrib(x, sym); v = Rf_asInteger(x));
    (void) s;
    (void) v;
    (void) r;
    return R_NilValue;
}
